//! Background checks that turn into notices. Where a notice is sent is a
//! `Notifier`; for now there is one, which writes it to the service log.
use crate::config::Notify;
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};

pub struct Event {
    /// seconds since 1970
    pub at: u64,
    pub kind: &'static str,
    /// true when the trouble starts, false when it is over
    pub raised: bool,
    pub text: String,
}

impl Event {
    pub fn json(&self) -> Value {
        json!({"t": self.at, "kind": self.kind, "raised": self.raised, "text": self.text})
    }
}

/// Add a destination by implementing this and listing it in `notifiers`.
pub trait Notifier: Send {
    fn name(&self) -> &'static str;
    fn send(&self, event: &Event) -> Result<(), String>;
}

struct ServiceLog;

impl Notifier for ServiceLog {
    fn name(&self) -> &'static str {
        "the panel's log"
    }
    fn send(&self, event: &Event) -> Result<(), String> {
        println!("notice: {}{}", if event.raised { "" } else { "over: " }, event.text);
        Ok(())
    }
}

fn notifiers() -> Vec<Box<dyn Notifier>> {
    vec![Box::new(ServiceLog)]
}

pub struct Watch {
    rules: Notify,
    notifiers: Vec<Box<dyn Notifier>>,
    missed: u32,
    active: BTreeMap<&'static str, (u64, String)>,
    events: VecDeque<Event>,
}

impl Watch {
    pub fn new(rules: Notify) -> Watch {
        Watch { rules, notifiers: notifiers(), missed: 0, active: BTreeMap::new(), events: VecDeque::new() }
    }

    /// `health` is what the phone answered, or nothing when it did not.
    pub fn check(&mut self, at: u64, health: Option<&Value>) {
        let Some(health) = health else {
            self.missed += 1;
            if self.missed >= self.rules.unreachable_after {
                self.set(at, "unreachable", Some("The phone does not answer".into()), "The phone answers again");
            }
            return;
        };
        self.missed = 0;
        self.set(at, "unreachable", None, "The phone answers again");

        // a little room on the way back, so a value on the edge does not flap
        let capacity = health["battery"]["capacity"].as_i64();
        let cable = health["cable"] == true;
        if let Some(charge) = capacity {
            let limit = self.rules.battery_low + if self.active.contains_key("battery") { 2 } else { 0 };
            let low = !cable && charge <= limit;
            self.set(at, "battery", low.then(|| format!("Battery at {charge}% and no power cable")), "The battery is no longer a worry");
        }
        let hottest = health["hottest"].as_f64().unwrap_or(0.0);
        let limit = self.rules.hot - if self.active.contains_key("hot") { 3.0 } else { 0.0 };
        self.set(at, "hot", (hottest >= limit).then(|| format!("The phone is hot: {hottest:.0} °C")), "The phone has cooled down");

        let failed: Vec<&str> = health["failed"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        let text = (!failed.is_empty()).then(|| format!("Failed services: {}", failed.join(", ")));
        self.set(at, "services", text, "No failed services any more");
        let locked = health["locked"] == true;
        self.set(at, "locked", locked.then(|| "The panel is locked after wrong PINs".to_string()), "The panel is unlocked");
    }

    fn set(&mut self, at: u64, kind: &'static str, trouble: Option<String>, over: &str) {
        let event = match (trouble, self.active.get_mut(kind)) {
            (Some(text), None) => {
                self.active.insert(kind, (at, text.clone()));
                Event { at, kind, raised: true, text }
            }
            (Some(text), Some(known)) => {
                known.1 = text; // same trouble, fresher numbers
                return;
            }
            (None, Some(_)) => {
                self.active.remove(kind);
                Event { at, kind, raised: false, text: over.to_string() }
            }
            (None, None) => return,
        };
        for notifier in &self.notifiers {
            if let Err(e) = notifier.send(&event) {
                eprintln!("notice not sent to {}: {e}", notifier.name());
            }
        }
        self.events.push_front(event);
        self.events.truncate(100);
    }

    pub fn json(&self) -> Value {
        json!({
            "enabled": self.rules.enabled,
            "every": self.rules.every,
            "battery_low": self.rules.battery_low,
            "hot": self.rules.hot,
            "destinations": self.notifiers.iter().map(|n| n.name()).collect::<Vec<_>>(),
            "active": self.active.iter().map(|(kind, (at, text))| json!({"kind": kind, "t": at, "text": text})).collect::<Vec<_>>(),
            "events": self.events.iter().map(Event::json).collect::<Vec<_>>(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules() -> Notify {
        Notify { enabled: true, every: 60, battery_low: 20, hot: 70.0, unreachable_after: 3 }
    }
    fn health(charge: i64, cable: bool, hot: f64) -> Value {
        json!({"battery": {"capacity": charge}, "cable": cable, "hottest": hot, "failed": [], "locked": false})
    }
    fn kinds(watch: &Watch) -> Vec<(&'static str, bool)> {
        watch.events.iter().rev().map(|e| (e.kind, e.raised)).collect()
    }

    #[test]
    fn one_notice_when_trouble_starts_and_one_when_it_ends() {
        let mut watch = Watch::new(rules());
        for charge in [50, 20, 19, 21] {
            watch.check(1, Some(&health(charge, false, 40.0)));
        }
        assert_eq!(kinds(&watch), [("battery", true)]); // 21 is still inside the margin
        watch.check(2, Some(&health(21, true, 40.0)));
        assert_eq!(kinds(&watch), [("battery", true), ("battery", false)]);
    }

    #[test]
    fn a_single_missed_check_is_not_news() {
        let mut watch = Watch::new(rules());
        watch.check(1, None);
        watch.check(2, None);
        assert!(kinds(&watch).is_empty());
        watch.check(3, None);
        watch.check(4, None);
        watch.check(5, Some(&health(80, false, 40.0)));
        assert_eq!(kinds(&watch), [("unreachable", true), ("unreachable", false)]);
    }

    #[test]
    fn heat() {
        let mut watch = Watch::new(rules());
        for hot in [69.0, 70.0, 68.0, 66.0] {
            watch.check(1, Some(&health(80, true, hot)));
        }
        assert_eq!(kinds(&watch), [("hot", true), ("hot", false)]);
    }
}
