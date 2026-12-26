//! What the phone's keys do and how they sound. They belong to a program of their own, phone-buttons (see buttons/ in this repository):
//! "themes" lists the sets, a line each: "ID chosen|- LABEL"; "theme ID" chooses one, "play ID" lets the phone play it.
//! "prepare" says on or off, "prepare on|off" sets it: whether the camera gets ready after the press or beforehand.
//! "signals" lists what sounds and buzzes on each event, "signal ID sound|buzz VALUE" sets it, "try ID" has the phone give it.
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

/// "signals": the lists to choose from, then a line for each event, "ID KIND VALUE KIND VALUE", the sound first
fn signals(text: &str) -> Value {
    let plain = |w: &&str| w.len() <= 20 && w.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    let kind = |k: &str| matches!(k, "pick" | "count" | "none");
    let (mut sounds, mut buzzes, mut events) = (vec![], vec![], vec![]);
    for line in text.lines().take(60) {
        let words: Vec<&str> = line.split_whitespace().take(40).collect();
        if !words.iter().all(plain) { continue }
        match words.as_slice() {
            ["sounds", rest @ ..] => sounds = rest.to_vec(),
            ["buzzes", rest @ ..] => buzzes = rest.to_vec(),
            [id, sk, sound, bk, buzz] if kind(sk) && kind(bk) => events.push(json!({"id": id, "sound": {"kind": sk, "value": sound}, "buzz": {"kind": bk, "value": buzz}})),
            _ => {}
        }
    }
    json!({"sounds": sounds, "buzzes": buzzes, "events": events})
}

/// Empty lists where the program on the phone is too old to have them
fn table() -> Value { run(&[PROGRAM, "signals"], 5).ok().filter(|d| d.code == 0).map_or_else(|| signals(""), |d| signals(&d.out)) }

pub fn sounds(_: &Value) -> R {
    let installed = std::path::Path::new(PROGRAM).is_file();
    Ok(json!({"installed": installed, "themes": if installed { themes()? } else { vec![] },
        "prepare": installed && run(&[PROGRAM, "prepare"], 5)?.out.trim() == "on",
        "signals": if installed { table() } else { signals("") }}))
}

fn order(words: &[&str], seconds: u64) -> R {
    need_root()?;
    // it runs as root: nobody else may be able to change it
    let meta = std::fs::metadata(PROGRAM).map_err(|_| "the program for the keys is not installed")?;
    if meta.uid() != 0 || meta.mode() & 0o022 != 0 {
        return Err("the program for the keys must belong to root and be writable by root only".into());
    }
    let done = run(&[&[PROGRAM], words].concat(), seconds)?;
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
    order(&[command, &theme], seconds)
}

pub fn sounds_set(params: &Value) -> R { theme("theme", params, 5) }
pub fn sounds_play(params: &Value) -> R { theme("play", params, 20) }
pub fn keys_prepare(params: &Value) -> R { order(&["prepare", if flag(params, "on") { "on" } else { "off" }], 5) }

/// An event the program itself names: nothing else reaches its command line
fn event(params: &Value) -> R<(String, Value)> {
    need_root()?;
    let id = s(params, "id");
    let found = table()["events"].as_array().and_then(|all| all.iter().find(|e| e["id"] == id.as_str()).cloned());
    found.map(|e| (id, e)).ok_or_else(|| "no such event".to_owned())
}

pub fn signal_set(params: &Value) -> R {
    let (id, _) = event(params)?;
    let (kind, value) = (s(params, "kind"), s(params, "value"));
    let lists = table();
    let allowed = match kind.as_str() { "sound" => &lists["sounds"], "buzz" => &lists["buzzes"], _ => return Err("sound or buzz".into()) };
    if value != "on" && !allowed.as_array().is_some_and(|a| a.iter().any(|v| v == value.as_str())) {
        return Err("this cannot be set so".into());
    }
    order(&["signal", &id, &kind, &value], 5)
}

pub fn signal_try(params: &Value) -> R {
    let (id, _) = event(params)?;
    order(&["try", &id], 20)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_whole_lines_become_events() {
        let t = signals("sounds - open ready\nbuzzes - short\ntaken pick - pick short\nshutter pick shutter none -\nbad kind - pick x\n../a pick - pick -\nshort line\n");
        assert_eq!((t["sounds"].as_array().unwrap().len(), t["events"].as_array().unwrap().len()), (3, 2));
        assert_eq!((t["events"][0]["buzz"]["value"].as_str(), t["events"][1]["buzz"]["kind"].as_str()), (Some("short"), Some("none")));
        assert!(signals("error: no such command")["events"].as_array().unwrap().is_empty());
    }

    #[test]
    fn only_whole_lines_become_themes() {
        let t = parse("flute chosen Flute\nbreath - Breath of air\n--x chosen\n../a - A\nno label -\n");
        assert_eq!(t.len(), 2);
        assert_eq!((t[0]["id"].as_str(), t[0]["chosen"].as_bool()), (Some("flute"), Some(true)));
        assert_eq!((t[1]["label"].as_str(), t[1]["chosen"].as_bool()), (Some("Breath of air"), Some(false)));
    }
}
