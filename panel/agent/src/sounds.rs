//! What the phone's keys do and how they sound. They belong to a program of their own, phone-buttons (see buttons/ in this repository):
//! "themes" lists the sets, a line each: "ID chosen|- LABEL"; "theme ID" chooses one, "play ID" lets the phone play it.
//! "prepare" says on or off, "prepare on|off" sets it: whether the camera gets ready after the press or beforehand.
use crate::util::{flag, need_root, re, run, s, tail, R};
use serde_json::{json, Value};
use std::os::unix::fs::MetadataExt;

const PROGRAM: &str = "/usr/local/bin/phone-buttons";

fn parse(text: &str) -> Vec<Value> {
    let line = re(r"^([a-z0-9-]{1,20}) (chosen|-) (\S.{0,39})$");
    text.lines().take(20).filter_map(|l| line.captures(l.trim()))
        .map(|c| json!({"id": &c[1], "chosen": &c[2] == "chosen", "label": &c[3]})).collect()
}

fn themes() -> R<Vec<Value>> {
    let done = run(&[PROGRAM, "themes"], 5)?;
    if done.code != 0 { Err(tail(done.err.trim(), 300)) } else { Ok(parse(&done.out)) }
}

pub fn sounds(_: &Value) -> R {
    let installed = std::path::Path::new(PROGRAM).is_file();
    Ok(json!({"installed": installed, "themes": if installed { themes()? } else { vec![] },
        "prepare": installed && run(&[PROGRAM, "prepare"], 5)?.out.trim() == "on"}))
}

fn order(command: &str, value: &str, seconds: u64) -> R {
    need_root()?;
    // it runs as root: nobody else may be able to change it
    let meta = std::fs::metadata(PROGRAM).map_err(|_| "the program for the keys is not installed")?;
    if meta.uid() != 0 || meta.mode() & 0o022 != 0 {
        return Err("the program for the keys must belong to root and be writable by root only".into());
    }
    let done = run(&[PROGRAM, command, value], seconds)?;
    if done.code == 0 {
        return Ok(json!(true));
    }
    let last = done.out.lines().last().unwrap_or("").trim();
    Err(last.strip_prefix("error: ").unwrap_or("the program for the keys failed").to_owned())
}

fn theme(command: &str, params: &Value, seconds: u64) -> R {
    need_root()?;
    let theme = s(params, "theme");
    if !themes()?.iter().any(|t| t["id"] == theme.as_str()) {
        return Err("no such theme".into());
    }
    order(command, &theme, seconds)
}

pub fn sounds_set(params: &Value) -> R { theme("theme", params, 5) }
pub fn sounds_play(params: &Value) -> R { theme("play", params, 20) }
pub fn keys_prepare(params: &Value) -> R { order("prepare", if flag(params, "on") { "on" } else { "off" }, 5) }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_whole_lines_become_themes() {
        let t = parse("flute chosen Flute\nbreath - Breath of air\n--x chosen\n../a - A\nno label -\n");
        assert_eq!(t.len(), 2);
        assert_eq!((t[0]["id"].as_str(), t[0]["chosen"].as_bool()), (Some("flute"), Some(true)));
        assert_eq!((t[1]["label"].as_str(), t[1]["chosen"].as_bool()), (Some("Breath of air"), Some(false)));
    }
}
