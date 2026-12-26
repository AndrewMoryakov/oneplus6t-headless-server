//! Every signal by the event it tells of, and what the owner has put in its place. Without a settings file each event
//! sounds and buzzes as it did before there were settings.
use Part::{Counted, Fixed, Pick};

pub const FILE: &str = "/etc/phone-buttons/signals";
/// Pulses of the motor in milliseconds, by name; "-" is none
pub const BUZZES: [(&str, &[u16]); 9] = [("-", &[]), ("tick", &[25]), ("short", &[70]), ("two", &[20, 20]), ("three", &[60, 60, 60]), ("long", &[300]),
    ("longs", &[300, 300]), ("fall", &[250, 60]), ("rise", &[60, 60, 250])];
/// What an event may be given to sound like: sounds of the chosen set and three of its notes
pub const SOUNDS: [&str; 11] = ["-", "open", "close", "shutter", "ready", "sleep", "wake", "refuse", "level03", "level07", "level11"];

/// The sound or the motor of an event
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Part {
    /// not offered
    Fixed,
    /// any of the list, this one unless chosen otherwise
    Pick(&'static str),
    /// its pulses or its note are counted (the charge, the place of the slider): all of it or nothing
    Counted,
}
pub struct Event { pub id: &'static str, pub sound: Part, pub buzz: Part }
const fn e(id: &'static str, sound: Part, buzz: Part) -> Event { Event { id, sound, buzz } }

pub const EVENTS: [Event; 16] = [
    e("open", Pick("open"), Pick("-")),
    // no buzz: at the press the camera measures how still the phone is
    e("pressed", Pick("-"), Fixed),
    // no buzz: the first frames are being taken
    e("shutter", Pick("shutter"), Fixed),
    e("taken", Pick("-"), Pick("short")),
    e("ready", Pick("ready"), Pick("-")),
    e("failed", Pick("-"), Pick("three")),
    e("busy", Pick("-"), Pick("two")),
    e("close", Pick("close"), Pick("-")),
    e("volume", Counted, Fixed),
    e("charge", Counted, Counted),
    e("mode", Fixed, Counted),
    e("plugged", Pick("-"), Pick("-")),
    e("unplugged", Pick("-"), Pick("-")),
    e("sleep", Pick("sleep"), Pick("fall")),
    e("wake", Pick("wake"), Pick("rise")),
    e("awake", Pick("refuse"), Pick("longs")),
];

pub fn event(id: &str) -> Option<&'static Event> { EVENTS.iter().find(|e| e.id == id) }

/// The word in force for one part of an event: "-" none, "on" for a counted one, else a name of the lists above. `settings`
/// is the file, a line each "EVENT sound|buzz VALUE"; what makes no sense in it is passed over
fn word(settings: &str, id: &str, kind: &str, part: Part) -> &'static str {
    let said = settings.lines().filter_map(|l| { let mut w = l.split_whitespace(); (w.next() == Some(id) && w.next() == Some(kind)).then(|| w.next()).flatten() }).last();
    let found = said.and_then(|v| choices(kind, part).into_iter().find(|c| *c == v));
    found.unwrap_or(match part { Fixed => "-", Pick(d) => d, Counted => "on" })
}
/// What one part of an event can be set to, empty when it is not offered
pub fn choices(kind: &str, part: Part) -> Vec<&'static str> {
    match (part, kind) {
        (Fixed, _) => vec![],
        (Counted, _) => vec!["on", "-"],
        (Pick(_), "sound") => SOUNDS.to_vec(),
        (Pick(_), _) => BUZZES.iter().map(|b| b.0).collect(),
    }
}
/// The sound and the buzz of an event as set; both "-" for an unknown one
pub fn of(settings: &str, id: &str) -> (&'static str, &'static str) {
    event(id).map_or(("-", "-"), |e| (word(settings, id, "sound", e.sound), word(settings, id, "buzz", e.buzz)))
}
pub fn pulses(name: &str) -> &'static [u16] { BUZZES.iter().find(|b| b.0 == name).map_or(&[], |b| b.1) }
/// The file with one part of one event set anew
pub fn changed(settings: &str, id: &str, kind: &str, value: &str) -> Result<String, String> {
    let e = event(id).ok_or("no such event")?;
    let part = match kind { "sound" => e.sound, "buzz" => e.buzz, _ => return Err("sound or buzz".into()) };
    if !choices(kind, part).contains(&value) { return Err("this cannot be set so".into()) }
    let mut lines: Vec<String> = settings.lines().filter(|l| { let mut w = l.split_whitespace(); !(w.next() == Some(id) && w.next() == Some(kind)) }).map(str::to_owned).collect();
    lines.push(format!("{id} {kind} {value}"));
    Ok(lines.join("\n"))
}
/// The lists for the panel: what there is to choose from, then each event as "ID KIND VALUE KIND VALUE", the sound first;
/// the kind is "pick", "count" or "none"
pub fn listing(settings: &str) -> String {
    let kind = |p: Part| match p { Fixed => "none", Pick(_) => "pick", Counted => "count" };
    let mut out = format!("sounds {}\nbuzzes {}\n", SOUNDS.join(" "), BUZZES.map(|b| b.0).join(" "));
    for e in &EVENTS {
        let (sound, buzz) = of(settings, e.id);
        out += &format!("{} {} {sound} {} {buzz}\n", e.id, kind(e.sound), kind(e.buzz));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn without_settings_every_event_is_as_it_was_before_them() {
        let was: [(&str, &str, &[u16]); 16] = [("open", "open", &[]), ("pressed", "-", &[]), ("shutter", "shutter", &[]), ("taken", "-", &[70]),
            ("ready", "ready", &[]), ("failed", "-", &[60, 60, 60]), ("busy", "-", &[20, 20]), ("close", "close", &[]), ("volume", "on", &[]),
            ("charge", "on", &[]), ("mode", "-", &[]), ("plugged", "-", &[]), ("unplugged", "-", &[]), ("sleep", "sleep", &[250, 60]),
            ("wake", "wake", &[60, 60, 250]), ("awake", "refuse", &[300, 300])];
        assert_eq!(was.len(), EVENTS.len());
        for (id, sound, buzz) in was {
            let got = of("", id);
            assert_eq!((got.0, pulses(got.1)), (sound, buzz), "{id}");
        }
        assert_eq!((of("", "charge").1, of("", "mode").1), ("on", "on"));
    }

    #[test]
    fn a_setting_replaces_one_part_and_nonsense_replaces_nothing() {
        let file = changed("", "taken", "sound", "level07").unwrap();
        let file = changed(&file, "taken", "buzz", "-").unwrap();
        let file = changed(&file, "taken", "sound", "close").unwrap();
        assert_eq!(file.lines().count(), 2);
        assert_eq!(of(&file, "taken"), ("close", "-"));
        assert_eq!(of(&file, "ready"), ("ready", "-"));
        assert_eq!(of("taken buzz a-lot\ntaken sound ../x\ngarbage\n\nshutter buzz long\nvolume sound level07", "taken"), ("-", "short"));
        assert_eq!(of("shutter buzz long", "shutter"), ("shutter", "-"));
        assert_eq!(of("volume sound level07", "volume"), ("on", "-"));
        for (id, kind, value) in [("shutter", "buzz", "long"), ("pressed", "buzz", "tick"), ("volume", "sound", "open"), ("nothing", "sound", "-"), ("taken", "colour", "-"), ("open", "sound", "x y")] {
            assert!(changed("", id, kind, value).is_err(), "{id} {kind} {value}");
        }
    }
}
