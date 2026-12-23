//! Keeps the connection up, collects history, holds sign-ins and the optional
//! root session, and runs the background checks.
use crate::channel::{lock, Channel};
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
/// signing in has its own requests, these cannot be asked for by name
const PRIVATE: [&str; 3] = ["auth_status", "auth_check", "auth_change"];

fn slow(method: &str) -> u64 {
    match method {
        "package_action" | "mirror_set" => 320,
        "camera_shoot" => 230,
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
        let hub = Arc::new(Hub { config, state: Mutex::new(state), auth: Mutex::new(()), watch });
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
            {
                let mut state = lock(&self.state);
                let idle = state.root_used.is_none_or(|t| t.elapsed() > Duration::from_secs(ADMIN_IDLE));
                if state.root.as_ref().is_some_and(|r| idle || !r.alive()) {
                    state.root = None;
                }
            }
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
                    user.close();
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
                    Err(e) => {
                        lock(&self.state).error = Some(e);
                        user.close();
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    fn admin_left(state: &State) -> u64 {
        match (&state.root, state.root_used) {
            (Some(root), Some(used)) if root.alive() => ADMIN_IDLE.saturating_sub(used.elapsed().as_secs()),
            _ => 0,
        }
    }

    pub fn state(&self, since: u64) -> Value {
        let notify = lock(&self.watch).json();
        let mut state = lock(&self.state);
        state.watched = Some(Instant::now());
        let connected = state.user.as_ref().is_some_and(|u| u.alive()) && state.error.is_none();
        json!({
            "connected": connected,
            "error": state.error,
            "latency": state.latency,
            "target": state.user.as_ref().map(|u| u.target.name.clone()).unwrap_or_default(),
            "admin": Hub::admin_left(&state),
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

    fn root(&self) -> Option<Arc<Channel>> {
        lock(&self.state).root.clone().filter(|r| r.alive())
    }

    pub fn unlock(&self, password: &str) -> Result<(), String> {
        let target = self.phone()?.target.clone();
        self.lock_admin();
        if password.contains(['\n', '\r']) {
            return Err("sudo did not accept the password".into());
        }
        let channel = Channel::open(&self.config, &target, Some(password)).map_err(|e| {
            eprintln!("root session: {e}");
            "sudo did not accept the password".to_string()
        })?;
        if channel.call("whoami", &json!({}), 25)?["root"] != true {
            return Err("could not get root".into());
        }
        let mut state = lock(&self.state);
        state.root = Some(Arc::new(channel));
        state.root_used = Some(Instant::now());
        Ok(())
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
        self.lock_admin();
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

    pub fn call(&self, method: &str, params: &Value) -> Result<Value, String> {
        if PRIVATE.contains(&method) {
            return Err("unknown method".into());
        }
        let root = self.root();
        let needs_proof = method == "ssh_confirm" || method == "port_confirm";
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
            // the root session is preferred while open: same methods, more access
            method != "metrics" && method != "processes"
        };
        let (channel, is_root) = match root {
            Some(root) if as_root => (root, true),
            _ => (user, false),
        };
        let result = channel.call(method, params, slow(method))?;
        if is_root {
            lock(&self.state).root_used = Some(Instant::now());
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
}
