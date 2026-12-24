//! The three power modes. They belong to a program of their own, phone-mode (see mode/ in this repository). It keeps the
//! chosen one in KEPT and the one at work in APPLIED; they differ while performance waits for a charger. Chosen with
//! "anyway", the second word of KEPT, it does not wait. The slider on the side changes them too, so they are read all the time.
use crate::util::{confirmed, need_root, run, s, tail, R};
use serde_json::{json, Value};
use std::os::unix::fs::MetadataExt;

const PROGRAM: &str = "/usr/local/bin/phone-mode";
const KEPT: &str = "/etc/phone-mode/mode";
const APPLIED: &str = "/run/phone-mode/applied";
const MODES: [&str; 3] = ["economical", "balanced", "performance"];

fn known(word: Option<&str>) -> &'static str {
    MODES.into_iter().find(|m| Some(*m) == word).unwrap_or("balanced")
}

/// What phone-mode keeps in its two files, read without starting it: this goes with every live reading.
fn state(kept: &str, applied: &str) -> Value {
    let mut words = kept.split_whitespace();
    let chosen = known(words.next());
    json!({"installed": true, "chosen": chosen, "applied": known(applied.split_whitespace().next()), "anyway": words.next() == Some("anyway")})
}

pub fn now() -> Value {
    if !std::path::Path::new(PROGRAM).is_file() {
        return json!({"installed": false});
    }
    let read = |path| std::fs::read_to_string(path).unwrap_or_default();
    state(&read(KEPT), &read(APPLIED))
}

pub fn modes(_: &Value) -> R {
    Ok(now())
}

pub fn mode_set(params: &Value) -> R {
    need_root()?;
    let mode = s(params, "id");
    if !MODES.contains(&mode.as_str()) {
        return Err("no such mode".into());
    }
    // it runs as root: nobody else may be able to change it
    let meta = std::fs::metadata(PROGRAM).map_err(|_| "the program for the modes is not installed")?;
    if meta.uid() != 0 || meta.mode() & 0o022 != 0 {
        return Err("the program for the modes must belong to root and be writable by root only".into());
    }
    let mut command = vec![PROGRAM, "set", &mode];
    if mode == "performance" && params["anyway"] == true {
        confirmed(params, "performance", "battery")?;
        command.push("anyway");
    }
    let done = run(&command, 15)?;
    if done.code == 0 { Ok(json!(true)) } else { Err(tail(done.out.trim().trim_start_matches("error: "), 300)) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_that_say_nothing_mean_balanced() {
        assert_eq!(state("performance\n", "balanced"), json!({"installed": true, "chosen": "performance", "applied": "balanced", "anyway": false}));
        assert_eq!(state("performance anyway\n", "performance"), json!({"installed": true, "chosen": "performance", "applied": "performance", "anyway": true}));
        for bad in ["", "fast", "balanced"] {
            assert_eq!(state(bad, bad), json!({"installed": true, "chosen": "balanced", "applied": "balanced", "anyway": false}), "{bad:?}");
        }
    }
}
