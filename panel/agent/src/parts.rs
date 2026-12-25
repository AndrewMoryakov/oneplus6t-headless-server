//! Hardware that is switched off until it is wanted: USB, the touch sensor, Bluetooth, NFC. It belongs to a program of its
//! own, phone-parts (see parts/ in this repository), which keeps the choice and applies it again at every start.
use crate::util::{check, need_root, owned_by_root, run, s, tail, R};
use serde_json::{json, Value};

const PROGRAM: &str = "/usr/local/bin/phone-parts";

/// Lines "NAME CHOSEN NOW [WHY]". WHY: USB was chosen off and has to be on all the same
fn list(text: &str) -> Vec<Value> {
    text.lines().filter_map(|line| {
        let words: Vec<&str> = line.split_whitespace().collect();
        let (name, chosen, now) = (words.first()?, words.get(1)?, words.get(2)?);
        Some(json!({"id": name, "chosen": *chosen == "on", "now": *now == "on", "why": words.get(3)}))
    }).collect()
}

pub fn parts(_: &Value) -> R {
    if !std::path::Path::new(PROGRAM).is_file() {
        return Ok(json!({"installed": false}));
    }
    Ok(json!({"installed": true, "parts": list(&check(&[PROGRAM, "status"], 10)?)}))
}

pub fn part_set(params: &Value) -> R {
    need_root()?;
    let (id, on) = (s(params, "id"), params["on"].as_bool().ok_or("on or off?")?);
    if !["usb", "touch", "bluetooth", "nfc"].contains(&id.as_str()) {
        return Err("no such part".into());
    }
    owned_by_root(PROGRAM)?;
    let done = run(&[PROGRAM, "set", &id, if on { "on" } else { "off" }], 20)?;
    if done.code == 0 { Ok(json!(true)) } else { Err(tail(done.out.trim().trim_start_matches("error: "), 300)) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_the_program_says() {
        let parts = list("usb off on wifi\ntouch off off\n\nnfc on\n");
        assert_eq!(parts, [json!({"id": "usb", "chosen": false, "now": true, "why": "wifi"}), json!({"id": "touch", "chosen": false, "now": false, "why": null})]);
    }
}
