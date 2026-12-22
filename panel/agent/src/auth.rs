//! Signing in to the panel. The PIN hash, the attempt counter and the lock live
//! on the phone, so a lock can only be lifted by someone who can log in to it.
use crate::util::*;
use serde_json::{json, Value};
use sha2::Sha256;
use std::io::{BufRead, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

const TRIES: u64 = 3;
const PIN_LENGTH: usize = 8;
const ROUNDS: u32 = 200_000;

static LOCKING: Mutex<()> = Mutex::new(());

fn dir() -> String {
    format!("{}/.config/phone-panel", home())
}
fn auth_file() -> String {
    format!("{}/auth.json", dir())
}
pub fn lock_file() -> String {
    format!("{}/locked", dir())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if text.len() % 2 != 0 || !text.is_ascii() {
        return None;
    }
    (0..text.len()).step_by(2).map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok()).collect()
}

pub fn pin_hash(pin: &str, salt: &[u8]) -> String {
    let mut out = [0u8; 32];
    pbkdf2::pbkdf2_hmac::<Sha256>(pin.as_bytes(), salt, ROUNDS, &mut out);
    hex(&out)
}

/// Compare without stopping at the first difference.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

struct Stored {
    salt: Vec<u8>,
    hash: String,
    failures: u64,
}

fn load() -> R<Option<Stored>> {
    let damaged = || "the PIN file on the phone is damaged, set a new PIN".to_string();
    let content = match std::fs::read(auth_file()) {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(damaged()),
    };
    let data: Value = serde_json::from_slice(&content).map_err(|_| damaged())?;
    let salt = data["salt"].as_str().and_then(unhex).ok_or_else(damaged)?;
    let hash = data["hash"].as_str().ok_or_else(damaged)?.to_string();
    Ok(Some(Stored { salt, hash, failures: data["failures"].as_u64().unwrap_or(0) }))
}

fn save(stored: &Stored) -> R<()> {
    let data = json!({"salt": hex(&stored.salt), "hash": stored.hash, "failures": stored.failures});
    private_write(&auth_file(), data.to_string().as_bytes())
}

fn store_pin(pin: &str) -> R<()> {
    let salt = random::<16>()?.to_vec();
    let hash = pin_hash(pin, &salt);
    save(&Stored { salt, hash, failures: 0 })
}

/// Count the attempt, then look at the PIN. Call with the lock held.
fn try_pin(pin: &str) -> R {
    let mut stored = load()?.ok_or("no PIN is set")?;
    if exists(&lock_file()) {
        return Ok(json!({"ok": false, "locked": true, "left": 0}));
    }
    if stored.failures >= TRIES {
        stored.failures = 0; // the lock file was removed by hand: start over
    }
    stored.failures += 1;
    save(&stored)?;
    if same(&pin_hash(pin, &stored.salt), &stored.hash) {
        stored.failures = 0;
        save(&stored)?;
        return Ok(json!({"ok": true, "locked": false, "left": TRIES}));
    }
    if stored.failures >= TRIES {
        private_write(&lock_file(), format!("{}\n", now() as u64).as_bytes())?;
        return Ok(json!({"ok": false, "locked": true, "left": 0}));
    }
    Ok(json!({"ok": false, "locked": false, "left": TRIES - stored.failures}))
}

/// Keep a copy of this program on the phone for setting a PIN by hand.
fn keep_set_pin() {
    static DONE: AtomicBool = AtomicBool::new(false);
    if is_root() || DONE.swap(true, Ordering::SeqCst) {
        return;
    }
    let target = format!("{}/set-pin", dir());
    if let Ok(me) = std::fs::read("/proc/self/exe") {
        if std::fs::read(&target).map(|old| old != me).unwrap_or(true) {
            let _ = write_mode(&target, &me, 0o700);
        }
        let _ = std::fs::remove_file(format!("{}/set-pin.py", dir()));
    }
}

pub fn auth_status(_: &Value) -> R {
    let _held = LOCKING.lock().unwrap_or_else(|e| e.into_inner());
    keep_set_pin();
    Ok(match load()? {
        None => json!({"configured": false, "locked": false, "left": TRIES}),
        Some(_) if exists(&lock_file()) => json!({"configured": true, "locked": true, "left": 0}),
        Some(stored) => {
            let left = if stored.failures < TRIES { TRIES - stored.failures } else { TRIES };
            json!({"configured": true, "locked": false, "left": left})
        }
    })
}

fn wrong_length(pin: &str) -> bool {
    pin.chars().count() != PIN_LENGTH
}

pub fn auth_check(params: &Value) -> R {
    let pin = s(params, "pin");
    if wrong_length(&pin) {
        return Err("the PIN is exactly 8 characters".into()); // not an attempt
    }
    let _held = LOCKING.lock().unwrap_or_else(|e| e.into_inner());
    try_pin(&pin)
}

pub fn auth_change(params: &Value) -> R {
    let (old, new) = (s(params, "pin"), s(params, "new_pin"));
    if wrong_length(&old) || wrong_length(&new) {
        return Err("the PIN is exactly 8 characters".into());
    }
    let _held = LOCKING.lock().unwrap_or_else(|e| e.into_inner());
    let result = try_pin(&old)?;
    if result["ok"] == true {
        store_pin(&new)?;
    }
    Ok(result)
}

/// One line from the terminal without showing it; from a pipe, just the line.
fn ask(prompt: &str) -> R<String> {
    eprint!("{prompt}");
    let _ = std::io::stderr().flush();
    let mut old: libc::termios = unsafe { std::mem::zeroed() };
    let terminal = unsafe { libc::tcgetattr(0, &mut old) } == 0;
    if terminal {
        let mut quiet = old;
        quiet.c_lflag &= !libc::ECHO;
        unsafe { libc::tcsetattr(0, libc::TCSAFLUSH, &quiet) };
    }
    let mut line = String::new();
    let read = std::io::stdin().lock().read_line(&mut line);
    if terminal {
        unsafe { libc::tcsetattr(0, libc::TCSAFLUSH, &old) };
        eprintln!();
    }
    read.map_err(|e| e.to_string())?;
    Ok(line.trim_end_matches(['\r', '\n']).to_string())
}

/// `~/.config/phone-panel/set-pin`, run on the phone by its user.
pub fn set_pin_command() -> i32 {
    if is_root() {
        eprintln!("Run this as the phone's user, not as root. Nothing changed.");
        return 1;
    }
    let outcome = (|| -> R<()> {
        let pin = ask("New PIN (8 characters): ")?;
        if wrong_length(&pin) {
            return Err("The PIN must be exactly 8 characters.".into());
        }
        if ask("Repeat it: ")? != pin {
            return Err("The two entries differ.".into());
        }
        store_pin(&pin)?;
        let _ = std::fs::remove_file(lock_file());
        Ok(())
    })();
    match outcome {
        Ok(()) => {
            println!("The PIN is set and the panel is unlocked.");
            0
        }
        Err(e) => {
            eprintln!("{e} Nothing changed.");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_matches_the_python_panel() {
        // python3: hashlib.pbkdf2_hmac("sha256", b"Test1234", bytes(range(16)), 200000).hex()
        let salt: Vec<u8> = (0u8..16).collect();
        assert_eq!(pin_hash("Test1234", &salt), "94e5c8d3d2a79f92cb8c57fd1e0bc11d39a066251aea5eda7065b0766d4e5409");
    }
}
