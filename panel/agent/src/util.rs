//! Small things every part of the agent needs.
use regex_lite::Regex;
use serde_json::Value;
use std::ffi::{CStr, CString};
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{mpsc, LazyLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub type R<T = Value> = Result<T, String>;

pub struct Account {
    pub name: String,
    pub uid: u32,
    pub gid: u32,
    pub home: String,
}

pub fn is_root() -> bool {
    unsafe { libc::geteuid() == 0 }
}

fn passwd(entry: *const libc::passwd) -> Option<Account> {
    if entry.is_null() {
        return None;
    }
    unsafe {
        let text = |p: *const libc::c_char| CStr::from_ptr(p).to_string_lossy().into_owned();
        Some(Account {
            name: text((*entry).pw_name),
            uid: (*entry).pw_uid,
            gid: (*entry).pw_gid,
            home: text((*entry).pw_dir),
        })
    }
}

/// The person the panel signs in as, also when running under sudo.
pub static ACCOUNT: LazyLock<Account> = LazyLock::new(|| {
    let by_name = std::env::var("SUDO_USER").ok().and_then(|n| {
        let name = CString::new(n).ok()?;
        passwd(unsafe { libc::getpwnam(name.as_ptr()) })
    });
    by_name
        .or_else(|| passwd(unsafe { libc::getpwuid(libc::getuid()) }))
        .unwrap_or(Account { name: "user".into(), uid: 10000, gid: 10000, home: "/home/user".into() })
});

pub fn user_name(uid: u32) -> String {
    passwd(unsafe { libc::getpwuid(uid) }).map(|a| a.name).unwrap_or_else(|| uid.to_string())
}

pub fn home() -> &'static str {
    &ACCOUNT.home
}

pub fn rd(path: impl AsRef<Path>) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    Some(String::from_utf8_lossy(&bytes).trim().trim_matches('\0').to_string())
}

pub fn text(path: impl AsRef<Path>) -> String {
    rd(path).unwrap_or_default()
}

pub fn num(path: impl AsRef<Path>) -> Option<i64> {
    rd(path)?.parse().ok()
}

pub fn words(path: impl AsRef<Path>) -> Vec<String> {
    text(path).split_whitespace().map(String::from).collect()
}

/// Names in a directory, sorted.
pub fn list(dir: &str) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .map(|d| d.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).collect())
        .unwrap_or_default();
    names.sort();
    names
}

pub fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

pub fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

pub fn tail(text: &str, chars: usize) -> String {
    let count = text.chars().count();
    text.chars().skip(count.saturating_sub(chars)).collect()
}

pub fn head(text: &str, chars: usize) -> String {
    text.chars().take(chars).collect()
}

pub fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("built-in pattern")
}

pub struct Output {
    pub code: i32,
    pub out: String,
    pub err: String,
}

/// Run a program with a time limit. It never reads the agent's own stdin,
/// which carries the panel's requests.
pub fn run_input(args: &[&str], seconds: u64, input: Option<&str>) -> R<Output> {
    let mut command = Command::new(args[0]);
    command
        .args(&args[1..])
        .env("LC_ALL", "C.UTF-8")
        .env("SYSTEMD_PAGER", "")
        .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            format!("not installed: {}", args[0])
        } else {
            format!("{}: {}", args[0], e)
        }
    })?;
    if let (Some(data), Some(mut pipe)) = (input, child.stdin.take()) {
        let _ = pipe.write_all(data.as_bytes());
    }
    let reader = |stream: Option<Box<dyn Read + Send>>| {
        let (send, receive) = mpsc::channel();
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            if let Some(mut s) = stream {
                let _ = s.read_to_end(&mut bytes);
            }
            let _ = send.send(String::from_utf8_lossy(&bytes).into_owned());
        });
        receive
    };
    let out = reader(child.stdout.take().map(|s| Box::new(s) as Box<dyn Read + Send>));
    let err = reader(child.stderr.take().map(|s| Box::new(s) as Box<dyn Read + Send>));
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() < Duration::from_secs(seconds) => {
                std::thread::sleep(Duration::from_millis(10))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("timed out: {}", args[..args.len().min(3)].join(" ")));
            }
        }
    };
    let grace = Duration::from_secs(5);
    Ok(Output {
        code: status.code().unwrap_or(-1),
        out: out.recv_timeout(grace).unwrap_or_default(),
        err: err.recv_timeout(grace).unwrap_or_default(),
    })
}

pub fn run(args: &[&str], seconds: u64) -> R<Output> {
    run_input(args, seconds, None)
}

/// Standard output of a program that has to succeed.
pub fn check(args: &[&str], seconds: u64) -> R<String> {
    let done = run(args, seconds)?;
    if done.code != 0 {
        let why = if done.err.is_empty() { &done.out } else { &done.err };
        let why = tail(why.trim(), 600);
        return Err(if why.is_empty() { format!("exit {}", done.code) } else { why });
    }
    Ok(done.out.trim().to_string())
}

pub fn need_root() -> R<()> {
    if is_root() {
        Ok(())
    } else {
        Err("needs-root".into())
    }
}

/// A program that is run as root: nobody else may be able to change it.
pub fn owned_by_root(program: &str) -> R<()> {
    let meta = std::fs::metadata(program).map_err(|_| format!("{program} is not installed"))?;
    if meta.uid() != 0 || meta.mode() & 0o022 != 0 {
        return Err(format!("{program} must belong to root and be writable by root only"));
    }
    Ok(())
}

/// The page repeats a risky request with the name of what it touches.
pub fn confirmed(params: &Value, name: &str, why: &str) -> R<()> {
    if params.get("confirm").and_then(Value::as_str) == Some(name) {
        Ok(())
    } else {
        Err(format!("confirm:{name}:{why}"))
    }
}

/// A parameter as text, whether it came as a string or a number.
pub fn s(params: &Value, key: &str) -> String {
    match params.get(key) {
        Some(Value::String(v)) => v.clone(),
        Some(Value::Number(v)) => v.to_string(),
        _ => String::new(),
    }
}

pub fn flag(params: &Value, key: &str) -> bool {
    match params.get(key) {
        Some(Value::Bool(v)) => *v,
        Some(Value::Number(v)) => v.as_f64() != Some(0.0),
        Some(Value::String(v)) => !v.is_empty(),
        _ => false,
    }
}

/// Replace a file in one step, readable by its owner only.
pub fn private_write(path: &str, content: &[u8]) -> R<()> {
    write_mode(path, content, 0o600)
}

pub fn write_mode(path: &str, content: &[u8], mode: u32) -> R<()> {
    replace(path, content, mode, false)
}

/// A private file below the user's home: written by root, it is the user's from the start.
pub fn user_write(path: &str, content: &[u8]) -> R<()> {
    replace(path, content, 0o600, true)
}

/// A folder held open, to work inside it. As root a link in its place is refused: below
/// the user's home the user could have put it there, leading anywhere.
pub fn open_folder(path: impl AsRef<Path>) -> std::io::Result<File> {
    let strict = if is_root() { libc::O_NOFOLLOW } else { 0 };
    std::fs::OpenOptions::new().read(true).custom_flags(libc::O_DIRECTORY | strict).open(path)
}

/// A name in an open folder, wherever the folder's own name leads by now.
pub fn inside(folder: &File, name: &str) -> String {
    format!("/proc/self/fd/{}/{name}", folder.as_raw_fd())
}

fn replace(path: &str, content: &[u8], mode: u32, for_user: bool) -> R<()> {
    let fail = |e: std::io::Error| format!("{path}: {e}");
    let (Some(parent), Some(name)) = (Path::new(path).parent(), Path::new(path).file_name().and_then(|n| n.to_str())) else {
        return Err(format!("{path}: not a file name"));
    };
    if !parent.is_dir() {
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(parent).map_err(fail)?;
    }
    let folder = open_folder(parent).map_err(|e| {
        if parent.is_symlink() { format!("{path}: its folder is a link, nothing was written") } else { fail(e) }
    })?;
    let target = inside(&folder, name);
    let fresh = format!("{target}.new");
    // whatever was left or planted under this name goes, and only a new file will do
    let _ = std::fs::remove_file(&fresh);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(libc::O_NOFOLLOW)
        .mode(mode)
        .open(&fresh)
        .map_err(fail)?;
    // open() cuts the mode by the umask, so set it again
    file.set_permissions(std::fs::Permissions::from_mode(mode)).map_err(fail)?;
    if for_user {
        give_to_user(&file);
    }
    file.write_all(content).map_err(fail)?;
    file.sync_all().map_err(fail)?;
    std::fs::rename(&fresh, &target).map_err(fail)
}

/// Write a root file, or remove it when there is nothing to write.
pub fn put(path: &str, content: Option<&str>) -> R<()> {
    match content {
        Some(content) => private_write(path, content.as_bytes()),
        None => {
            let _ = std::fs::remove_file(path);
            Ok(())
        }
    }
}

/// Hand what root has made to the user: by the open file, never by its name.
pub fn give_to_user(file: &File) {
    if is_root() {
        unsafe { libc::fchown(file.as_raw_fd(), ACCOUNT.uid, ACCOUNT.gid) };
    }
}

pub fn exists(path: &str) -> bool {
    Path::new(path).exists()
}

/// Split one line of `nmcli -t` output, honouring backslash escapes.
pub fn split_terse(line: &str) -> Vec<String> {
    let (mut parts, mut current, mut escaped) = (Vec::new(), String::new(), false);
    for ch in line.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == ':' {
            parts.push(std::mem::take(&mut current));
        } else {
            current.push(ch);
        }
    }
    parts.push(current);
    parts
}

pub fn random<const N: usize>() -> R<[u8; N]> {
    let mut bytes = [0u8; N];
    getrandom::getrandom(&mut bytes).map_err(|e| e.to_string())?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_gets_the_asked_mode_whatever_the_umask() {
        let path = std::env::temp_dir().join(format!("pp-mode-{}", std::process::id()));
        let old = unsafe { libc::umask(0o077) };
        let written = write_mode(path.to_str().unwrap(), b"x", 0o644);
        unsafe { libc::umask(old) };
        written.unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        let _ = std::fs::remove_file(&path);
        assert_eq!(mode, 0o644);
    }

    #[test]
    fn a_planted_link_is_not_written_through() {
        let dir = std::env::temp_dir().join(format!("pp-link-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (file, victim) = (dir.join("file"), dir.join("victim"));
        std::fs::write(&victim, "untouched").unwrap();
        std::os::unix::fs::symlink(&victim, dir.join("file.new")).unwrap();
        user_write(file.to_str().unwrap(), b"new").unwrap();
        let found = (text(&victim), text(&file), file.is_symlink());
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(found, ("untouched".into(), "new".into(), false));
    }
}
