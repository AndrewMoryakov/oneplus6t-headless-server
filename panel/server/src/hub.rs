//! Keeps the connection up, collects history, holds sign-ins and the optional
//! root session, and runs the background checks.
use crate::channel::{lock, refused_password, Channel};
use crate::config::Config;
use crate::watch::Watch;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// seconds without an admin action before the root session closes
const ADMIN_IDLE: u64 = 600;
const SESSION_IDLE: Duration = Duration::from_secs(2 * 3600);
const SESSION_MAX: Duration = Duration::from_secs(24 * 3600);
/// wrong sudo passwords in a row before no more are tried, and for how long
const SUDO_TRIES: u32 = 5;
const SUDO_PAUSE: Duration = Duration::from_secs(600);
/// how long a channel others are waiting on may stay silent before a late reading closes it after all
const PATIENCE: Duration = Duration::from_secs(90);
/// signing in has its own requests, these cannot be asked for by name
const PRIVATE: [&str; 3] = ["auth_status", "auth_check", "auth_change"];

fn slow(method: &str) -> u64 {
    match method {
        "package_action" | "mirror_set" => 320,
        "camera_shoot" => 230,
        // the way back of a mobile change may wait a minute for the modem
        "mobile_set" | "mobile_apn" | "mobile_revert" => 120,
        "mobile_slot" | "mobile_network" | "mobile_radio" => 110,
        "mobile_connect" | "mobile_pin" | "mobile_numbers" => 60,
        "camera_thumb" => 40,
        "mirror_restore" => 200,
        "service_action" | "app_save" | "app_action" | "app_remove" => 100,
        "run_command" => 75,
        "wifi_connect" | "ssh_info" => 70,
        "camera_photo" | "packages" | "logs" | "ssh_apply" | "ssh_key_remove" | "port_open" | "port_close" => 60,
        "wifi_scan" | "find_phone" | "mirror_test" | "battery_history" | "apps" => 40,
        _ => 25,
    }
}

#[derive(Default)]
struct State {
    user: Option<Arc<Channel>>,
    root: Option<Arc<Channel>>,
    root_used: Option<Instant>,
    /// the sign-in that entered the sudo password: the rights are its alone
    root_owner: String,
    error: Option<String>,
    history: VecDeque<Value>,
    sequence: u64,
    watched: Option<Instant>,
    /// someone is at the sign-in screen
    wanted: Option<Instant>,
    sessions: HashMap<String, (Instant, Instant)>,
    latest: Value,
    info: Value,
    latency: Option<u64>,
}

pub struct Hub {
    pub config: Config,
    state: Mutex<State>,
    auth: Mutex<()>,
    /// wrong sudo passwords in a row, and until when no more are tried
    guesses: Mutex<(u32, Option<Instant>)>,
    watch: Mutex<Watch>,
}

fn recent(moment: Option<Instant>) -> bool {
    moment.is_some_and(|m| m.elapsed() < Duration::from_secs(15))
}

fn epoch() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// One point of the graphs on the overview.
fn point(sample: &Value, number: u64) -> Value {
    let zones = sample["thermal"].as_array().into_iter().flatten().filter_map(|z| z[1].as_f64());
    let net = |key: &str| -> f64 {
        sample["net"].as_object().into_iter().flatten().filter_map(|(_, v)| v[key].as_f64()).sum()
    };
    let total = sample["mem"]["total"].as_f64().unwrap_or(0.0).max(1.0);
    let available = sample["mem"]["available"].as_f64().unwrap_or(0.0);
    json!({
        "n": number,
        "t": sample["time"],
        "cpu": sample["cpu"][0].as_f64().unwrap_or(0.0),
        "mem": 100.0 * (1.0 - available / total),
        "temp": zones.fold(None, |m: Option<f64>, t| Some(m.map_or(t, |m| m.max(t)))),
        "rx": net("rx_rate"),
        "tx": net("tx_rate"),
        "wifi": sample["wifi"]["signal"].as_i64().unwrap_or(0),
    })
}

impl Hub {
    pub fn start(config: Config) -> Arc<Hub> {
        let watch = Mutex::new(Watch::new(config.notify.clone()));
        let state = State { error: Some("connecting".into()), ..Default::default() };
        let hub = Arc::new(Hub { config, state: Mutex::new(state), auth: Mutex::new(()), guesses: Default::default(), watch });
        let worker = hub.clone();
        std::thread::spawn(move || worker.run());
        hub
    }

    fn connect(&self) -> Option<Arc<Channel>> {
        let mut errors = Vec::new();
        for target in &self.config.targets {
            let attempt = Channel::open(&self.config, target, None)
                .and_then(|c| c.call("info", &json!({}), 25).map(|info| (c, info)));
            match attempt {
                Ok((channel, info)) => {
                    lock(&self.state).info = info;
                    return Some(Arc::new(channel));
                }
                Err(e) => {
                    let name = if target.name.is_empty() { &target.host } else { &target.name };
                    errors.push(format!("{name}: {e}"));
                }
            }
        }
        lock(&self.state).error = Some(errors.join("; "));
        None
    }

    fn run(&self) {
        let mut sampled: Option<Instant> = None;
        let mut checked: Option<Instant> = None;
        loop {
            self.close_stale();
            let (watched, wanted, user, unknown) = {
                let state = lock(&self.state);
                (recent(state.watched), recent(state.wanted), state.user.clone(), state.info.is_null())
            };
            let every = Duration::from_secs(self.config.notify.every);
            let is_due = |last: Option<Instant>| self.config.notify.enabled && last.is_none_or(|t| t.elapsed() >= every);
            let due = is_due(checked);
            let user = match user.filter(|u| u.alive()) {
                Some(user) => user,
                None => {
                    lock(&self.state).latest = Value::Null;
                    let found = if watched || wanted || unknown || due { self.connect() } else { None };
                    let Some(user) = found else {
                        // asked again: trying to connect can itself take most of an interval
                        if is_due(checked) {
                            checked = Some(Instant::now());
                            lock(&self.watch).check(epoch(), None);
                        }
                        lock(&self.state).user = None;
                        std::thread::sleep(Duration::from_secs(3));
                        continue;
                    };
                    let mut state = lock(&self.state);
                    state.user = Some(user.clone());
                    state.error = None;
                    user
                }
            };
            if due {
                checked = Some(Instant::now());
                let health = user.call("health", &json!({}), 15);
                lock(&self.watch).check(epoch(), health.as_ref().ok());
                if health.is_err() {
                    user.close_if_stuck(PATIENCE);
                    continue;
                }
            }
            if watched && sampled.is_none_or(|t| t.elapsed() >= Duration::from_secs(2)) {
                let started = Instant::now();
                sampled = Some(started);
                match user.call("metrics", &json!({}), 15) {
                    Ok(sample) => {
                        let mut state = lock(&self.state);
                        state.latency = Some(started.elapsed().as_millis() as u64);
                        state.sequence += 1;
                        let entry = point(&sample, state.sequence);
                        state.history.push_back(entry);
                        if state.history.len() > 300 {
                            state.history.pop_front();
                        }
                        state.latest = sample;
                        state.error = None;
                    }
                    // a channel that stays open for a slow picture is still connected
                    Err(e) => {
                        if user.close_if_stuck(PATIENCE) {
                            lock(&self.state).error = Some(e);
                        }
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// Admin rights nobody should have any more: idle, broken, or their sign-in is over
    /// (signed out, expired, another PIN).
    fn close_stale(&self) {
        // taken out under the state lock, closed after it
        let _closed = {
            let mut state = lock(&self.state);
            let idle = state.root_used.is_none_or(|t| t.elapsed() > Duration::from_secs(ADMIN_IDLE));
            let orphan = self.config.auth && !state.sessions.contains_key(&state.root_owner);
            if state.root.as_ref().is_some_and(|r| idle || orphan || !r.alive()) { state.root.take() } else { None }
        };
    }

    /// Without a PIN there are no sign-ins to tell apart.
    fn owns(&self, state: &State, token: &str) -> bool {
        !self.config.auth || state.root_owner == token
    }

    fn admin_left(state: &State) -> u64 {
        match (&state.root, state.root_used) {
            (Some(root), Some(used)) if root.alive() => ADMIN_IDLE.saturating_sub(used.elapsed().as_secs()),
            _ => 0,
        }
    }

    pub fn state(&self, since: u64, token: &str) -> Value {
        let notify = lock(&self.watch).json();
        let mut state = lock(&self.state);
        state.watched = Some(Instant::now());
        let connected = state.user.as_ref().is_some_and(|u| u.alive()) && state.error.is_none();
        json!({
            "connected": connected,
            "error": state.error,
            "latency": state.latency,
            "target": state.user.as_ref().map(|u| u.target.name.clone()).unwrap_or_default(),
            "admin": if self.owns(&state, token) { Hub::admin_left(&state) } else { 0 },
            "info": state.info,
            "metrics": state.latest,
            "history": state.history.iter().filter(|h| h["n"].as_u64() > Some(since)).collect::<Vec<_>>(),
            "sequence": state.sequence,
            "notify": notify,
        })
    }

    fn phone(&self) -> Result<Arc<Channel>, String> {
        lock(&self.state).user.clone().filter(|u| u.alive()).ok_or_else(|| "the phone is not connected".into())
    }

    fn root(&self, token: &str) -> Option<Arc<Channel>> {
        let state = lock(&self.state);
        state.root.clone().filter(|r| self.owns(&state, token) && r.alive())
    }

    pub fn unlock(&self, password: &str, token: &str) -> Result<(), String> {
        if password.contains(['\n', '\r']) {
            return Err("sudo did not accept the password".into());
        }
        // held for the whole attempt, so that requests side by side cannot get past the count
        let mut guesses = lock(&self.guesses);
        if let Some(left) = guesses.1.and_then(|until| until.checked_duration_since(Instant::now())) {
            return Err(format!("too many wrong sudo passwords, try again in {} min", left.as_secs() / 60 + 1));
        }
        let target = self.phone()?.target.clone();
        // rights that are open stay open until a new password has been accepted
        let channel = Channel::open(&self.config, &target, Some(password)).map_err(|e| {
            eprintln!("root session: {e}");
            // a phone that did not answer says nothing about the password
            if !refused_password(&e) {
                return "could not open a root session, the panel's log says why".to_string();
            }
            guesses.0 += 1;
            if guesses.0 >= SUDO_TRIES {
                *guesses = (0, Some(Instant::now() + SUDO_PAUSE));
            }
            "sudo did not accept the password".to_string()
        })?;
        guesses.0 = 0;
        if channel.call("whoami", &json!({}), 25)?["root"] != true {
            return Err("could not get root".into());
        }
        // whoever had the rights loses them; a call still running there finishes first
        let _previous = {
            let mut state = lock(&self.state);
            state.root_owner = token.to_string();
            state.root_used = Some(Instant::now());
            state.root.replace(Arc::new(channel))
        };
        Ok(())
    }

    /// The Lock button and signing out close the rights only if they are the caller's.
    pub fn lock_session(&self, token: &str) {
        let root = {
            let mut state = lock(&self.state);
            if self.owns(&state, token) { state.root.take() } else { None }
        };
        if let Some(root) = root {
            root.close();
        }
    }

    pub fn lock_admin(&self) {
        // taken out first, closed outside the state lock
        let root = lock(&self.state).root.take();
        if let Some(root) = root {
            root.close();
        }
    }

    // -- signing in: the PIN, its counter and the lock are kept by the phone

    pub fn auth_status(&self) -> Result<Value, String> {
        lock(&self.state).wanted = Some(Instant::now());
        let Ok(phone) = self.phone() else { return Ok(json!({"connected": false})) };
        let mut status = phone.call("auth_status", &json!({}), 25)?;
        status["connected"] = json!(true);
        Ok(status)
    }

    pub fn sign_in(&self, pin: &str) -> Result<Value, String> {
        let mut result = {
            let _one = lock(&self.auth);
            self.phone()?.call("auth_check", &json!({"pin": pin}), 30)?
        };
        if result["locked"] == true {
            self.drop_everyone();
        }
        if result["ok"] == true {
            let mut bytes = [0u8; 32];
            getrandom::getrandom(&mut bytes).map_err(|e| e.to_string())?;
            let token = URL_SAFE_NO_PAD.encode(bytes);
            let now = Instant::now();
            lock(&self.state).sessions.insert(token.clone(), (now, now));
            result["token"] = json!(token);
        }
        Ok(result)
    }

    pub fn signed_in(&self, token: &str) -> bool {
        let mut state = lock(&self.state);
        match state.sessions.get_mut(token) {
            Some(entry) if entry.0.elapsed() <= SESSION_MAX && entry.1.elapsed() <= SESSION_IDLE => {
                entry.1 = Instant::now();
                true
            }
            _ => {
                state.sessions.remove(token);
                false
            }
        }
    }

    pub fn sign_out(&self, token: &str) {
        lock(&self.state).sessions.remove(token);
        self.lock_session(token);
    }

    pub fn change_pin(&self, old: &str, new: &str, token: &str) -> Result<Value, String> {
        let result = {
            let _one = lock(&self.auth);
            self.phone()?.call("auth_change", &json!({"pin": old, "new_pin": new}), 30)?
        };
        if result["locked"] == true {
            self.drop_everyone();
        } else if result["ok"] == true {
            // other browsers have to enter the new one
            lock(&self.state).sessions.retain(|k, _| k == token);
        }
        Ok(result)
    }

    fn drop_everyone(&self) {
        lock(&self.state).sessions.clear();
        self.lock_admin();
    }

    // -- calls

    fn prove_sign_in(&self) -> Result<(), String> {
        let target = self.phone()?.target.clone();
        Channel::open(&self.config, &target, None)
            .and_then(|fresh| fresh.call("whoami", &json!({}), 25))
            .map(|_| ())
            .map_err(|e| format!("a new sign-in to the phone failed ({e}), the previous settings will return on their own"))
    }

    pub fn call(&self, method: &str, params: &Value, token: &str) -> Result<Value, String> {
        if PRIVATE.contains(&method) {
            return Err("unknown method".into());
        }
        let root = self.root(token);
        let needs_proof = matches!(method, "ssh_confirm" | "port_confirm" | "mobile_confirm");
        if (needs_proof || method == "run_command") && root.is_none() {
            return Err("needs-root".into());
        }
        let user = self.phone()?;
        let as_root = if method == "run_command" {
            lock(&self.state).root_used = Some(Instant::now());
            params["as_root"] == true
        } else {
            if needs_proof {
                self.prove_sign_in()?;
            }
            // the root session is preferred while open: same methods, more access. Small pictures
            // are kept in the user's home, which only the user's own agent writes into
            !matches!(method, "metrics" | "processes" | "camera_thumb")
        };
        let (channel, is_root) = match root {
            Some(root) if as_root => (root, true),
            _ => (user.clone(), false),
        };
        let reads = crate::READS.contains(&method);
        let result = match channel.call(method, params, slow(method)) {
            // the rights were closed under a read: the ordinary session answers it
            Err(_) if is_root && reads && !channel.alive() => user.call(method, params, slow(method)),
            answer => answer,
        }?;
        // reading does not count, or an open page would keep the rights for ever
        if is_root && !reads {
            let mut state = lock(&self.state);
            if self.owns(&state, token) {
                state.root_used = Some(Instant::now());
            }
        }
        Ok(result)
    }

    pub fn shutdown(&self) {
        self.lock_admin();
        let user = lock(&self.state).user.take();
        if let Some(user) = user {
            user.close();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_graph_point_from_one_sample() {
        let sample = json!({"time": 5.0, "cpu": [12.5, 1.0], "mem": {"total": 100, "available": 25},
            "thermal": [["a", 30.0], ["b", 41.0]], "net": {"wlan0": {"rx_rate": 2.0, "tx_rate": 1.0},
            "usb0": {"rx_rate": 3.0, "tx_rate": 0.0}}, "wifi": null});
        let p = point(&sample, 7);
        assert_eq!((p["mem"].as_f64(), p["temp"].as_f64(), p["rx"].as_f64()), (Some(75.0), Some(41.0), Some(5.0)));
        assert_eq!((p["n"].as_u64(), p["wifi"].as_i64()), (Some(7), Some(0)));
        assert_eq!(point(&json!({}), 1)["temp"], Value::Null);
    }

    /// Stands in for ssh and the phone behind it, and answers whether it runs as root.
    const PHONE: &str = r#"#!/bin/sh
for command; do :; done
root=false
case $command in sudo*)
    read -r password
    case $password in
        right) root=true ;;
        mute) echo "ssh: connect to host phone port 22: No route to host" >&2; exit 255 ;;
        *) echo "sudo: Authentication failed, try again." >&2; exec sleep 5 ;;
    esac ;;
esac
echo HAVE
echo '{"ready":true}'
while read -r line; do
    id=${line#*'"id":'}
    case $root$line in true*'"logs"'*) sleep 1 ;; esac
    echo "{\"id\":${id%%,*},\"ok\":true,\"result\":{\"root\":$root}}"
done
"#;

    #[test]
    fn admin_rights_belong_to_one_sign_in() {
        let ssh = std::env::temp_dir().join(format!("pp-ssh-{}", std::process::id()));
        // written by another process, so that no test running alongside holds it open for writing
        let mut writer = std::process::Command::new("sh")
            .args(["-c", "cat > \"$0\" && chmod 700 \"$0\""])
            .arg(&ssh)
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        std::io::Write::write_all(&mut writer.stdin.take().unwrap(), PHONE.as_bytes()).unwrap();
        assert!(writer.wait().unwrap().success());
        let config = Config::parse(&json!({"targets": [{"host": "phone"}], "ssh": ssh}), ".".into()).unwrap();
        let watch = Mutex::new(Watch::new(config.notify.clone()));
        let hub = Hub { config, state: Default::default(), auth: Default::default(), guesses: Default::default(), watch };
        let user = Channel::open(&hub.config, &hub.config.targets[0], None).unwrap();
        lock(&hub.state).user = Some(Arc::new(user));
        for token in ["a", "b"] {
            lock(&hub.state).sessions.insert(token.into(), (Instant::now(), Instant::now()));
        }
        let root = |method: &str, token: &str| hub.call(method, &json!({}), token).unwrap()["root"] == true;

        hub.unlock("right", "a").unwrap();
        assert!(root("services", "a") && !root("services", "b"));
        assert!(root("camera", "a") && !root("camera_thumb", "a"));
        assert!(hub.state(0, "a")["admin"].as_u64() > Some(0) && hub.state(0, "b")["admin"] == 0);
        // reading leaves the idle count alone, a change starts it again
        let used = lock(&hub.state).root_used;
        assert!(root("services", "a"));
        assert_eq!(lock(&hub.state).root_used, used);
        assert!(root("service_action", "a"));
        assert!(lock(&hub.state).root_used > used);

        // another sign-in's mistakes and its Lock button leave the rights alone
        for _ in 0..4 {
            assert!(hub.unlock("wrong", "b").unwrap_err().starts_with("sudo did not"));
        }
        assert!(hub.unlock("mute", "b").unwrap_err().starts_with("could not open"));
        hub.lock_session("b");
        assert!(root("services", "a"));
        // the fifth wrong one in a row, and then even the right one is not tried
        assert!(hub.unlock("wrong", "b").is_err());
        assert!(hub.unlock("right", "b").unwrap_err().starts_with("too many wrong"));
        assert!(root("services", "a"));

        // rights closed in the middle of a read: the ordinary session answers
        std::thread::scope(|scope| {
            let reading = scope.spawn(|| root("logs", "a"));
            std::thread::sleep(Duration::from_millis(300));
            hub.sign_out("a");
            assert!(!reading.join().unwrap());
        });
        assert!(lock(&hub.state).root.is_none());

        // a sign-in that is gone, after another PIN for one, takes its rights with it
        lock(&hub.guesses).1 = None;
        hub.unlock("right", "b").unwrap();
        hub.close_stale();
        assert!(lock(&hub.state).root.is_some());
        lock(&hub.state).sessions.remove("b");
        hub.close_stale();
        assert!(lock(&hub.state).root.is_none());
        let _ = std::fs::remove_file(&ssh);
    }
}
