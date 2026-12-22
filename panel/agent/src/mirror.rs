//! Where packages come from. Only the postmarketOS lines are ever changed;
//! apk still checks every package against the keys already on the phone.
use crate::live::uname;
use crate::util::*;
use serde_json::{json, Value};
use std::os::unix::fs::OpenOptionsExt;

const FILE: &str = "/etc/apk/repositories";
const ORIGINAL: &str = "/etc/apk/repositories.panel-orig";

const KNOWN: [(&str, &str); 5] = [
    // the first one is the project's own
    ("mirror.nura.eco", "https://mirror.nura.eco/postmarketos"),
    ("RWTH Aachen", "https://ftp.halifax.rwth-aachen.de/postmarketos"),
    ("Princeton", "https://mirror.math.princeton.edu/pub/postmarketos"),
    ("USTC", "https://mirrors.ustc.edu.cn/postmarketos"),
    ("Nanjing University", "https://mirror.nju.edu.cn/postmarketos"),
];

/// "base", "/v26.06" for a postmarketOS line.
fn split(line: &str) -> Option<(&str, &str)> {
    let line = line.trim();
    if line.starts_with('#') {
        return None;
    }
    let at = line.find("/postmarketos/")? + "/postmarketos".len();
    Some((&line[..at], &line[at..]))
}

pub fn rebase(content: &str, base: &str) -> String {
    content
        .lines()
        .map(|line| match split(line) {
            Some((_, rest)) => format!("{base}{rest}\n"),
            None => format!("{line}\n"),
        })
        .collect()
}

pub fn current_base(content: &str) -> String {
    content.lines().find_map(split).map(|p| p.0.to_string()).unwrap_or_default()
}

fn chosen(params: &Value) -> R<String> {
    let base = s(params, "base").trim().trim_end_matches('/').to_string();
    if base.len() > 200 || !re(r"^https://[A-Za-z0-9.-]+(:[0-9]+)?(/[A-Za-z0-9._-]+)*$").is_match(&base) {
        return Err("a mirror address starts with https://".into());
    }
    Ok(base)
}

pub fn mirrors(_: &Value) -> R {
    let content = text(FILE);
    Ok(json!({
        "current": current_base(&content),
        "lines": content.lines().filter(|l| !l.trim().is_empty()).collect::<Vec<_>>(),
        "known": KNOWN.iter().enumerate().map(|(i, k)| json!({"name": k.0, "base": k.1, "official": i == 0})).collect::<Vec<_>>(),
        "original": rd(ORIGINAL).map(|c| current_base(&c)),
    }))
}

/// Fetch the main package list from a mirror, as the phone sees it.
pub fn mirror_test(params: &Value) -> R {
    let base = chosen(params)?;
    let content = text(FILE);
    let release = content
        .lines()
        .filter_map(split)
        .map(|p| p.1)
        .find(|rest| !rest.contains("extra-repos"))
        .ok_or("no postmarketOS line in the repository list")?;
    let url = format!("{base}{release}/{}/APKINDEX.tar.gz", uname().2);
    let temp = format!("/tmp/pp-mirror.{}", u64::from_le_bytes(random::<8>()?));
    std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&temp).map_err(|e| e.to_string())?;
    let started = now();
    let fetched = run(&["wget", "-q", "-T", "10", "-O", &temp, &url], 20);
    let seconds = round1(now() - started);
    let bytes = std::fs::metadata(&temp).map(|m| m.len()).unwrap_or(0);
    let _ = std::fs::remove_file(&temp);
    let error = match &fetched {
        Ok(done) if done.code == 0 => None,
        Ok(done) => Some(tail(done.err.trim(), 200)),
        Err(_) => Some("no complete answer in 20 seconds".to_string()),
    };
    Ok(json!({"base": base, "ok": error.is_none() && bytes > 0, "bytes": bytes, "seconds": seconds, "error": error}))
}

fn update() -> R<String> {
    check(&["apk", "update"], 150)
}

pub fn mirror_set(params: &Value) -> R {
    need_root()?;
    let base = chosen(params)?;
    let before = std::fs::read_to_string(FILE).map_err(|e| e.to_string())?;
    if current_base(&before).is_empty() {
        return Err("no postmarketOS line in the repository list".into());
    }
    confirmed(params, &base, "careful")?;
    if !exists(ORIGINAL) {
        write_mode(ORIGINAL, before.as_bytes(), 0o644)?;
    }
    write_mode(FILE, rebase(&before, &base).as_bytes(), 0o644)?;
    match update() {
        Ok(output) => Ok(json!({"output": tail(&output, 2000)})),
        Err(e) => {
            write_mode(FILE, before.as_bytes(), 0o644)?;
            Err(format!("the package lists did not update from this mirror, the old one is back: {}", tail(&e, 300)))
        }
    }
}

pub fn mirror_restore(params: &Value) -> R {
    need_root()?;
    let original = std::fs::read_to_string(ORIGINAL).map_err(|_| "the list was never changed by the panel")?;
    confirmed(params, "restore", "careful")?;
    write_mode(FILE, original.as_bytes(), 0o644)?;
    let output = update().unwrap_or_else(|e| e);
    let _ = std::fs::remove_file(ORIGINAL);
    Ok(json!({"output": tail(&output, 2000)}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_postmarketos_lines_move() {
        let list = "https://mirror.nura.eco/postmarketos/extra-repos/systemd/v26.06\n\
                    https://mirror.nura.eco/postmarketos/v26.06\n\
                    http://dl-cdn.alpinelinux.org/alpine/v3.24/main\n";
        let moved = rebase(list, "https://mirror.math.princeton.edu/pub/postmarketos");
        assert_eq!(moved, "https://mirror.math.princeton.edu/pub/postmarketos/extra-repos/systemd/v26.06\n\
                    https://mirror.math.princeton.edu/pub/postmarketos/v26.06\n\
                    http://dl-cdn.alpinelinux.org/alpine/v3.24/main\n");
        assert_eq!(current_base(&moved), "https://mirror.math.princeton.edu/pub/postmarketos");
        assert_eq!(rebase(&moved, "https://mirror.nura.eco/postmarketos"), list);
        assert!(chosen(&json!({"base": "http://x/postmarketos"})).is_err());
        assert!(chosen(&json!({"base": "https://a.example/pm; rm -rf /"})).is_err());
    }
}
