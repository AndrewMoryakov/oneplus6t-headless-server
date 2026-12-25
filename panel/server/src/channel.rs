//! One SSH session with the agent running on the phone.
use crate::config::{Config, Target};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// The phone-side program, built first and carried inside this one.
const AGENT: &[u8] = include_bytes!(env!("AGENT_BIN"));

static AGENT_SUM: LazyLock<String> =
    LazyLock::new(|| Sha256::digest(AGENT).iter().map(|b| format!("{b:02x}")).collect());

pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// What the phone runs: keep the agent if it is already there and intact,
/// otherwise receive it, then start it. Contains no single quote, so it can
/// travel as one quoted argument. As root it lives where only root can write.
pub fn remote_command(sum: &str, size: usize, root: bool) -> String {
    let dir = if root { "/run/phone-panel" } else { "$HOME/.cache/phone-panel" };
    let script = format!(
        "d=\"{dir}\"; f=\"$d/pp-agent.{tag}\"; \
         if [ \"$(sha256sum \"$f\" 2>/dev/null | cut -d\" \" -f1)\" = \"{sum}\" ]; then echo HAVE; \
         else m=$(umask); umask 077; mkdir -p \"$d\" || exit 9; rm -f \"$d\"/pp-agent.*; echo NEED; t=\"$d/incoming.$$\"; head -c {size} > \"$t\"; \
         [ \"$(sha256sum \"$t\" | cut -d\" \" -f1)\" = \"{sum}\" ] || {{ rm -f \"$t\"; exit 9; }}; chmod 700 \"$t\"; mv \"$t\" \"$f\"; umask \"$m\"; fi; \
         exec \"$f\"",
        tag = &sum[..12],
    );
    let prefix = if root { "sudo -k -S -p '' " } else { "" };
    format!("{prefix}sh -c '{script}'")
}

type Waiting = Arc<Mutex<HashMap<u64, Sender<Value>>>>;

pub struct Channel {
    pub target: Target,
    child: Mutex<Child>,
    stdin: Mutex<ChildStdin>,
    waiting: Waiting,
    /// when the last answer came, or when the wait of a channel with nothing to do began
    heard: Arc<Mutex<Instant>>,
    counter: AtomicU64,
    alive: Arc<AtomicBool>,
}

fn last(errors: &Mutex<VecDeque<String>>) -> String {
    let held = lock(errors);
    let skip = held.len().saturating_sub(3);
    held.iter().skip(skip).cloned().collect::<Vec<_>>().join(" ")
}

/// What sudo-rs and sudo say to a wrong password.
pub fn refused_password(text: &str) -> bool {
    text.contains("uthentication failed") || text.contains("incorrect") || text.contains("Sorry, try again")
}

impl Channel {
    pub fn open(config: &Config, target: &Target, password: Option<&str>) -> Result<Channel, String> {
        let mut command = Command::new(&config.ssh);
        command.args([
            "-T",
            "-o", "BatchMode=yes",
            "-o", "ConnectTimeout=8",
            "-o", "ServerAliveInterval=5",
            "-o", "ServerAliveCountMax=3",
            "-o", "LogLevel=ERROR",
            // every channel is its own sign-in, which the confirm step relies on
            "-o", "ControlMaster=no",
            "-o", "ControlPath=none",
        ]);
        if let Some(file) = &config.known_hosts {
            command.args(["-o", &format!("UserKnownHostsFile={file}"), "-o", "StrictHostKeyChecking=accept-new"]);
        }
        if let Some(key) = &config.identity {
            command.args(["-i", key, "-o", "IdentitiesOnly=yes"]);
        }
        for option in config.ssh_options.iter().chain(&target.ssh_options) {
            command.args(["-o", option]);
        }
        command.arg(&target.host).arg(remote_command(&AGENT_SUM, AGENT.len(), password.is_some()));
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("cannot start ssh: {e}"))?;
        let stdin = child.stdin.take().ok_or("no pipe to ssh")?;
        let stdout = child.stdout.take().ok_or("no pipe from ssh")?;
        let stderr = child.stderr.take().ok_or("no pipe from ssh")?;

        let errors: Arc<Mutex<VecDeque<String>>> = Default::default();
        let sink = errors.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).split(b'\n').map_while(Result::ok) {
                let mut held = lock(&sink);
                held.push_back(String::from_utf8_lossy(&line).trim().to_string());
                if held.len() > 20 {
                    held.pop_front();
                }
            }
        });

        let channel = Channel {
            target: target.clone(),
            child: Mutex::new(child),
            stdin: Mutex::new(stdin),
            waiting: Default::default(),
            heard: Arc::new(Mutex::new(Instant::now())),
            counter: AtomicU64::new(0),
            alive: Arc::new(AtomicBool::new(true)),
        };

        // answers go to whoever waits for them, everything else to the greeting
        let (greet, greeting) = mpsc::channel::<String>();
        let (waiting, alive) = (channel.waiting.clone(), channel.alive.clone());
        let heard = channel.heard.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).split(b'\n').map_while(Result::ok) {
                let line = String::from_utf8_lossy(&line).into_owned();
                let message: Option<Value> = serde_json::from_str(&line).ok();
                match message.as_ref().and_then(|m| m["id"].as_u64()) {
                    Some(id) => {
                        *lock(&heard) = Instant::now();
                        if let (Some(slot), Some(message)) = (lock(&waiting).remove(&id), message) {
                            let _ = slot.send(message);
                        }
                    }
                    None => {
                        let _ = greet.send(line);
                    }
                }
            }
            alive.store(false, Ordering::SeqCst);
            for (_, slot) in lock(&waiting).drain() {
                let _ = slot.send(json!({"ok": false, "error": "connection lost"}));
            }
        });

        if let Some(password) = password {
            channel.send(format!("{password}\n").as_bytes())?;
        }
        match greet_line(&greeting, &errors, 14)?.as_str() {
            "HAVE" => {}
            "NEED" => channel.send(AGENT)?,
            _ => return Err(failure(&errors)),
        }
        if !greet_line(&greeting, &errors, 40)?.contains("\"ready\"") {
            return Err(failure(&errors));
        }
        Ok(channel)
    }

    fn send(&self, data: &[u8]) -> Result<(), String> {
        let mut stdin = lock(&self.stdin);
        stdin.write_all(data).and_then(|_| stdin.flush()).map_err(|_| "connection lost".to_string())
    }

    pub fn alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst) && matches!(lock(&self.child).try_wait(), Ok(None))
    }

    pub fn call(&self, method: &str, params: &Value, seconds: u64) -> Result<Value, String> {
        let number = self.counter.fetch_add(1, Ordering::SeqCst) + 1;
        let (slot, answer) = mpsc::channel();
        {
            let mut waiting = lock(&self.waiting);
            if waiting.is_empty() {
                *lock(&self.heard) = Instant::now();
            }
            waiting.insert(number, slot);
        }
        let request = json!({"id": number, "method": method, "params": params});
        if let Err(e) = self.send(format!("{request}\n").as_bytes()) {
            lock(&self.waiting).remove(&number);
            return Err(e);
        }
        match answer.recv_timeout(Duration::from_secs(seconds)) {
            Ok(mut message) if message["ok"] == true => Ok(message["result"].take()),
            Ok(message) => Err(message["error"].as_str().unwrap_or("failed").to_string()),
            Err(RecvTimeoutError::Timeout) => {
                lock(&self.waiting).remove(&number);
                Err("the phone did not answer in time".into())
            }
            Err(RecvTimeoutError::Disconnected) => Err("connection lost".into()),
        }
    }

    /// Give up on a channel after a reading that got no answer in time, unless another call still waits on it: a big
    /// picture is only slow, and closing would lose it. Not for ever: with no answer to anything for `patience` it goes
    /// all the same. A link that is really dead ssh ends by itself (ServerAliveInterval). True when it was closed.
    pub fn close_if_stuck(&self, patience: Duration) -> bool {
        let wait = !lock(&self.waiting).is_empty() && lock(&self.heard).elapsed() < patience;
        if !wait {
            self.close();
        }
        !wait
    }

    pub fn close(&self) {
        let mut child = lock(&self.child);
        let _ = child.kill();
        let _ = child.wait();
        self.alive.store(false, Ordering::SeqCst);
    }
}

impl Drop for Channel {
    fn drop(&mut self) {
        self.close();
    }
}

fn failure(errors: &Mutex<VecDeque<String>>) -> String {
    std::thread::sleep(Duration::from_millis(300));
    let text = last(errors);
    if text.is_empty() { "connection closed".into() } else { text }
}

/// The next line of the greeting, giving up early when sudo rejected the password:
/// it would sit waiting for another one.
fn greet_line(lines: &Receiver<String>, errors: &Mutex<VecDeque<String>>, seconds: u64) -> Result<String, String> {
    let deadline = Instant::now() + Duration::from_secs(seconds);
    loop {
        match lines.recv_timeout(Duration::from_millis(200)) {
            Ok(line) => return Ok(line.trim().to_string()),
            Err(RecvTimeoutError::Disconnected) => return Err(failure(errors)),
            Err(RecvTimeoutError::Timeout) => {
                let text = last(errors);
                if refused_password(&text) {
                    return Err(text);
                }
                if Instant::now() > deadline {
                    return Err(format!("no answer: {text}"));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_agent_starts_with_the_umask_the_session_had() {
        let home = std::env::temp_dir().join(format!("pp-launch-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let agent = b"#!/bin/sh\numask\n";
        let sum: String = Sha256::digest(agent).iter().map(|b| format!("{b:02x}")).collect();
        let command = format!("umask 022; {}", remote_command(&sum, agent.len(), false));
        // first the agent is uploaded, the second time it is already there
        for greeting in ["NEED", "HAVE"] {
            let mut child = Command::new("sh")
                .args(["-c", &command])
                .env("HOME", &home)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let _ = child.stdin.take().unwrap().write_all(agent);
            let out = String::from_utf8(child.wait_with_output().unwrap().stdout).unwrap();
            assert_eq!(out, format!("{greeting}\n0022\n"));
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_late_reading_leaves_a_channel_another_call_waits_on() {
        // stands in for ssh and a phone that greets and then answers nothing
        let ssh = std::env::temp_dir().join(format!("pp-mute-{}", std::process::id()));
        // written by another process, so that no test running alongside holds it open for writing
        assert!(Command::new("sh").args(["-c", "printf '%s\\n' '#!/bin/sh' 'echo HAVE' \"echo '{\\\"ready\\\":true}'\" 'exec sleep 30' > \"$0\" && chmod 700 \"$0\""])
            .arg(&ssh).status().unwrap().success());
        let config = Config::parse(&json!({"targets": [{"host": "phone"}], "ssh": ssh}), ".".into()).unwrap();
        let open = || Channel::open(&config, &config.targets[0], None).unwrap();
        let (channel, long) = (open(), Duration::from_secs(60));
        std::thread::scope(|scope| {
            let picture = scope.spawn(|| channel.call("camera_photo", &json!({}), 3));
            std::thread::sleep(Duration::from_millis(300));
            assert!(channel.call("metrics", &json!({}), 1).is_err());
            assert!(!channel.close_if_stuck(long) && channel.alive());
            assert_eq!(picture.join().unwrap().unwrap_err(), "the phone did not answer in time");
        });
        // nobody else waits now
        assert!(channel.close_if_stuck(long) && !channel.alive());
        // and waiting others do not hold it open for ever
        let channel = open();
        std::thread::scope(|scope| {
            let picture = scope.spawn(|| channel.call("camera_photo", &json!({}), 3));
            std::thread::sleep(Duration::from_millis(300));
            assert!(channel.close_if_stuck(Duration::from_millis(100)));
            assert_eq!(picture.join().unwrap().unwrap_err(), "connection lost");
        });
        let _ = std::fs::remove_file(&ssh);
    }

    #[test]
    fn the_remote_script_is_one_quoted_argument() {
        for root in [false, true] {
            let command = remote_command(&"ab".repeat(32), 10, root);
            assert_eq!(command.matches('\'').count(), if root { 4 } else { 2 });
            assert_eq!(command.starts_with("sudo "), root);
        }
        assert!(remote_command(&"ab".repeat(32), 10, true).contains("d=\"/run/phone-panel\""));
    }
}
