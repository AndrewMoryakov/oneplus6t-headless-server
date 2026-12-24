//! The phone's SSH server: settings, keys, sessions, sign-ins, password.
use crate::live::{cmdline, journal_text, PANEL_MARK};
use crate::revert::{Change, SECONDS};
use crate::util::*;
use base64::{engine::general_purpose::STANDARD, engine::general_purpose::STANDARD_NO_PAD, Engine};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;

// sshd keeps the first value it reads, so this file sorts before the others
const DROPIN: &str = "/etc/ssh/sshd_config.d/10-phone-panel.conf";

const CHANGE: Change = Change {
    name: "sshd",
    file: DROPIN,
    service: "sshd",
    order: "Before",
    timer: "phone-panel-ssh-revert",
    boot: "phone-panel-ssh-boot.service",
};

const KEY_TYPES: [&str; 7] = [
    "ssh-ed25519", "ssh-rsa", "ecdsa-sha2-nistp256", "ecdsa-sha2-nistp384", "ecdsa-sha2-nistp521",
    "sk-ssh-ed25519@openssh.com", "sk-ecdsa-sha2-nistp256@openssh.com",
];

/// (setting, sshd keywords it controls, values that may be chosen)
const OPTIONS: [(&str, &[&str], &[&str]); 5] = [
    // both are needed: with PAM, keyboard-interactive also accepts the password
    ("password_login", &["PasswordAuthentication", "KbdInteractiveAuthentication"], &["yes", "no"]),
    ("root_login", &["PermitRootLogin"], &["no", "prohibit-password"]),
    ("max_auth_tries", &["MaxAuthTries"], &["3", "4", "5", "6", "8", "10"]),
    ("idle_check", &["ClientAliveInterval"], &["0", "60", "300"]),
    ("forwarding", &["AllowTcpForwarding"], &["yes", "no"]),
];

fn done() -> R {
    Ok(json!({"done": true}))
}

fn sshd() -> &'static str {
    if exists("/usr/sbin/sshd.pam") {
        "/usr/sbin/sshd.pam"
    } else {
        "/usr/sbin/sshd"
    }
}

fn current() -> R<(BTreeMap<&'static str, String>, Vec<String>)> {
    let mut values: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for line in check(&[sshd(), "-T"], 60)?.lines() {
        let (key, value) = line.split_once(' ').unwrap_or((line, ""));
        values.entry(key.to_string()).or_default().push(value.to_string());
    }
    let first = |keyword: &str| values.get(&keyword.to_lowercase()).and_then(|v| v.first()).cloned().unwrap_or_default();
    let current = OPTIONS
        .iter()
        .map(|(name, keywords, _)| {
            let found: Vec<String> = keywords.iter().map(|k| first(k)).collect();
            let value = if *name == "password_login" {
                if found.iter().any(|v| v == "yes") { "yes".to_string() } else { "no".to_string() }
            } else {
                found[0].clone()
            };
            (*name, value)
        })
        .collect();
    Ok((current, values.remove("port").unwrap_or_default()))
}

pub fn ssh_settings(_: &Value) -> R {
    need_root()?;
    let pending = CHANGE.catch_up();
    let (current, ports) = current()?;
    let options: Map<String, Value> = OPTIONS.iter().map(|o| (o.0.to_string(), json!(o.2))).collect();
    Ok(json!({"current": current, "ports": ports, "custom": exists(DROPIN), "pending": pending, "options": options}))
}

pub fn ssh_apply(params: &Value) -> R {
    need_root()?;
    if CHANGE.is_pending() {
        return Err("a change is already waiting to be confirmed".into());
    }
    let reset = flag(params, "reset");
    let mut wanted: Vec<(&str, &[&str], String)> = Vec::new();
    if let (false, Some(settings)) = (reset, params.get("settings").and_then(Value::as_object)) {
        for name in settings.keys() {
            let value = s(&params["settings"], name);
            let option = OPTIONS.iter().find(|o| o.0 == name.as_str() && o.2.contains(&value.as_str()));
            let option = option.ok_or("unsupported SSH setting")?;
            wanted.push((option.0, option.1, value));
        }
    }
    if wanted.is_empty() && !reset {
        return Err("nothing to change".into());
    }
    if wanted.iter().any(|w| w.0 == "password_login" && w.2 == "no") && current()?.0["password_login"] == "yes" {
        if authorized().is_empty() {
            return Err("add a key first".into());
        }
        confirmed(params, "password", "access")?;
    }
    let previous = std::fs::read_to_string(DROPIN).ok();
    let mut managed: BTreeMap<String, String> = previous
        .as_deref()
        .unwrap_or("")
        .lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| l.trim().split_once(char::is_whitespace))
        .map(|(k, v)| (k.to_string(), v.trim().to_string()))
        .collect();
    for (_, keywords, value) in &wanted {
        for keyword in *keywords {
            managed.insert(keyword.to_string(), value.clone());
        }
    }
    let content = (!reset).then(|| {
        let lines: String = managed.iter().map(|(k, v)| format!("{k} {v}\n")).collect();
        format!("# written by phone-panel\n{lines}")
    });
    put(DROPIN, content.as_deref())?;
    let applied = (|| -> R<()> {
        check(&[sshd(), "-t"], 60)?; // a broken file could leave no listener at all
        let after = current()?.0;
        if wanted.iter().any(|w| after[w.0] != w.2) {
            return Err("the setting did not take effect".into());
        }
        CHANGE.arm(previous.as_deref())?;
        check(&["systemctl", "reload", "sshd"], 60)?;
        Ok(())
    })();
    if let Err(e) = applied {
        put(DROPIN, previous.as_deref())?;
        CHANGE.abandon();
        return Err(e);
    }
    Ok(json!({"pending": SECONDS}))
}

pub fn ssh_confirm(_: &Value) -> R {
    need_root()?;
    CHANGE.confirm()?;
    done()
}

pub fn ssh_revert(_: &Value) -> R {
    need_root()?;
    CHANGE.revert()?;
    done()
}

// -- keys, sessions, sign-ins -------------------------------------------------

fn authorized_path() -> String {
    format!("{}/.ssh/authorized_keys", home())
}

pub fn fingerprint(blob: &str) -> Option<String> {
    let bytes = STANDARD.decode(blob).ok()?;
    Some(format!("SHA256:{}", STANDARD_NO_PAD.encode(Sha256::digest(bytes))))
}

struct Key {
    id: String,
    kind: String,
    comment: String,
}

fn parse_key(line: &str) -> Option<Key> {
    if line.trim_start().starts_with('#') {
        return None;
    }
    let fields: Vec<&str> = line.split_whitespace().collect();
    let at = fields.iter().take(fields.len().saturating_sub(1)).position(|f| KEY_TYPES.contains(f))?;
    Some(Key { id: fingerprint(fields[at + 1])?, kind: fields[at].to_string(), comment: fields[at + 2..].join(" ") })
}

fn authorized() -> Vec<Key> {
    text(authorized_path()).lines().filter_map(parse_key).collect()
}

/// A process and its parents.
fn ancestors(mut pid: i32) -> Vec<i32> {
    let mut chain = Vec::new();
    while pid > 1 && chain.len() < 12 {
        chain.push(pid);
        let Some(stat) = rd(format!("/proc/{pid}/stat")) else { break };
        let parent = stat.rfind(')').and_then(|at| stat[at + 1..].split_whitespace().nth(1)?.parse().ok());
        pid = parent.unwrap_or(0);
    }
    chain
}

/// Fingerprint of the key that opened this very session.
fn own_key() -> Option<String> {
    let matches: Vec<String> = ancestors(std::process::id() as i32).iter().map(|p| format!("_PID={p}")).collect();
    let mut args = vec!["journalctl", "-b", "--no-pager", "-q", "-o", "cat"];
    args.extend(matches.iter().map(String::as_str));
    let found = run(&args, 30).ok()?;
    re(r"Accepted publickey for .* (SHA256:\S+)").captures_iter(&found.out).last().map(|c| c[1].to_string())
}

fn sign_ins() -> R<Vec<Value>> {
    let done = run(&["journalctl", "-b", "--no-pager", "-q", "-o", "json", "-n", "20000", "-t", "sshd-session.pam",
        "-t", "sshd-session", "-t", "sshd.pam", "-t", "sshd"], 40)?;
    let names: BTreeMap<String, String> = authorized().into_iter().map(|k| (k.id, k.comment)).collect();
    let accepted = re(r"^Accepted (\S+) for (\S+) from (\S+) port \d+(?:.*?(SHA256:\S+))?");
    let refused = re(r"^(?:Failed \S+ for (?:invalid user )?|Invalid user )(\S*) from (\S+)");
    let mut rows = Vec::new();
    for line in done.out.lines() {
        let Ok(entry) = serde_json::from_str::<Value>(line) else { continue };
        let message = journal_text(&entry["MESSAGE"]);
        let t = entry["__REALTIME_TIMESTAMP"].as_str().and_then(|v| v.parse::<u64>().ok()).unwrap_or(0) / 1000;
        if let Some(m) = accepted.captures(&message) {
            let key = m.get(4).and_then(|f| names.get(f.as_str())).cloned().unwrap_or_default();
            rows.push(json!({"t": t, "ok": true, "method": &m[1], "user": &m[2], "address": &m[3], "key": key}));
        } else if let Some(m) = refused.captures(&message) {
            rows.push(json!({"t": t, "ok": false, "method": "", "user": &m[1], "address": &m[2], "key": ""}));
        }
    }
    Ok(rows.into_iter().rev().take(60).collect())
}

/// Every process that belongs to a panel connection, with its parents.
fn panel_pids() -> HashSet<i32> {
    list("/proc")
        .iter()
        .filter_map(|n| n.parse::<i32>().ok())
        .filter(|p| cmdline(*p).contains(PANEL_MARK))
        .flat_map(ancestors)
        .collect()
}

struct Session {
    id: String,
    user: String,
    address: String,
    since: String,
    panel: bool,
}

fn sessions() -> R<Vec<Session>> {
    let listed = run(&["loginctl", "list-sessions", "--no-legend"], 20)?;
    let mine = panel_pids();
    let mut rows = Vec::new();
    for line in listed.out.lines() {
        let Some(id) = line.split_whitespace().next() else { continue };
        let shown = run(&["loginctl", "show-session", id, "-p", "Remote", "-p", "RemoteHost", "-p", "Name",
            "-p", "Leader", "-p", "Timestamp", "-p", "State"], 20)?;
        let info: BTreeMap<&str, &str> = shown.out.lines().filter_map(|l| l.split_once('=')).collect();
        let get = |k: &str| info.get(k).copied().unwrap_or("");
        if get("Remote") != "yes" || get("State") == "closing" {
            continue;
        }
        rows.push(Session {
            id: id.to_string(),
            user: get("Name").to_string(),
            address: get("RemoteHost").to_string(),
            since: get("Timestamp").to_string(),
            panel: mine.contains(&get("Leader").parse().unwrap_or(0)),
        });
    }
    Ok(rows)
}

pub fn ssh_info(_: &Value) -> R {
    let mine = own_key();
    let keys: Vec<Value> = authorized()
        .into_iter()
        .map(|k| json!({"id": k.id, "type": k.kind, "comment": k.comment, "panel": Some(&k.id) == mine.as_ref()}))
        .collect();
    let live: Vec<Value> = sessions()?
        .into_iter()
        .map(|x| json!({"id": x.id, "user": x.user, "address": x.address, "since": x.since, "panel": x.panel}))
        .collect();
    Ok(json!({"user": ACCOUNT.name, "keys": keys, "sessions": live, "sign_ins": sign_ins()?}))
}

/// What is in the file now, to be written back. A link is followed neither here nor in
/// place of ~/.ssh: root would copy what it points at into a file of the user's.
fn kept_keys() -> R<String> {
    let mut bytes = Vec::new();
    let read = open_folder(format!("{}/.ssh", home())).and_then(|folder| {
        let mut options = std::fs::OpenOptions::new();
        options.read(true).custom_flags(libc::O_NOFOLLOW).open(inside(&folder, "authorized_keys"))?.read_to_end(&mut bytes)
    });
    match read {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(format!("{}: not read, it or its folder may be a link ({e})", authorized_path()))
        }
        _ => Ok(String::from_utf8_lossy(&bytes).into_owned()),
    }
}

fn write_authorized(lines: &[&str]) -> R<()> {
    let content: String = lines.iter().map(|l| format!("{l}\n")).collect();
    user_write(&authorized_path(), content.as_bytes())
}

/// One public key line as pasted, or why it is not one.
fn pasted_key(line: &str) -> R<String> {
    let bad = || "paste one public key line, it starts with ssh-ed25519 or ssh-rsa".to_string();
    let fields: Vec<&str> = line.split_whitespace().collect();
    if line.contains('\n') || line.len() > 4000 || fields.len() < 2 || !KEY_TYPES.contains(&fields[0]) {
        return Err(bad());
    }
    let blob = STANDARD.decode(fields[1]).map_err(|_| bad())?;
    if blob.get(4..4 + fields[0].len()) != Some(fields[0].as_bytes()) {
        return Err(bad());
    }
    fingerprint(fields[1]).ok_or_else(bad)
}

pub fn ssh_key_add(params: &Value) -> R {
    need_root()?;
    let line = s(params, "key").trim().to_string();
    let id = pasted_key(&line)?;
    if authorized().iter().any(|k| k.id == id) {
        return Err("this key is already there".into());
    }
    confirmed(params, &id, "careful")?;
    let old = kept_keys()?;
    let mut lines: Vec<&str> = old.lines().collect();
    lines.push(&line);
    write_authorized(&lines)?;
    done()
}

pub fn ssh_key_remove(params: &Value) -> R {
    need_root()?;
    let wanted = s(params, "id");
    if !authorized().iter().any(|k| k.id == wanted) {
        return Err("no such key".into());
    }
    let mine = own_key().ok_or("cannot tell which key the panel uses, so nothing was removed")?;
    if wanted == mine {
        return Err("that is the key the panel itself signs in with".into());
    }
    confirmed(params, &wanted, "careful")?;
    let old = kept_keys()?;
    let lines: Vec<&str> = old.lines().filter(|l| parse_key(l).map(|k| k.id != wanted).unwrap_or(true)).collect();
    write_authorized(&lines)?;
    done()
}

pub fn ssh_disconnect(params: &Value) -> R {
    need_root()?;
    let wanted = s(params, "id");
    let found = sessions()?.into_iter().find(|x| x.id == wanted).ok_or("that session has already ended")?;
    if found.panel {
        return Err("that is the panel's own connection".into());
    }
    confirmed(params, &wanted, "careful")?;
    check(&["loginctl", "terminate-session", &wanted], 60)?;
    done()
}

pub fn set_password(params: &Value) -> R {
    need_root()?;
    let password = s(params, "password");
    if !(6..=128).contains(&password.chars().count()) || password.contains('\n') {
        return Err("the password needs 6 to 128 characters".into());
    }
    confirmed(params, &ACCOUNT.name, "access")?;
    let result = run_input(&["chpasswd"], 30, Some(&format!("{}:{password}\n", ACCOUNT.name)))?;
    if result.code != 0 {
        return Err(format!("the phone did not accept the password: {}", tail(result.err.trim(), 200)));
    }
    done()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_matches_the_one_github_publishes() {
        let blob = "AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl";
        assert_eq!(fingerprint(blob).unwrap(), "SHA256:+DiY3wvvV6TuJJhbpZisF/zLDA0zPMSvHdkr4UvCOqU");
    }

    #[test]
    fn only_a_plain_key_line_is_accepted() {
        let key = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl me@here";
        assert!(pasted_key(key).is_ok());
        assert!(pasted_key(&format!("command=\"x\" {key}")).is_err());
        assert!(pasted_key("ssh-ed25519 not-a-key").is_err());
        assert!(pasted_key(&key.replace("ssh-ed25519 ", "ssh-rsa ")).is_err());
    }
}
