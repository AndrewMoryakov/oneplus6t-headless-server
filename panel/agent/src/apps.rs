//! The owner's own programs (started at boot or on a schedule) and the
//! firewall ports opened for them.
use crate::manage::listening;
use crate::revert::{Change, SECONDS};
use crate::util::*;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;

// -- own programs -------------------------------------------------------------

const UNITS: &str = "/etc/systemd/system";
const PREFIX: &str = "phone-panel-app-";
// not under /var/lib/phone-panel: that directory is closed to the phone's user
const SCRIPTS: &str = "/etc/phone-panel/apps";
const HEADER: &str = "# phone-panel-app: ";

fn done() -> R {
    Ok(json!({"done": true}))
}

fn app_name(params: &Value) -> R<String> {
    let name = s(params, "name");
    if re(r"^[a-z0-9][a-z0-9-]{0,31}$").is_match(&name) {
        Ok(name)
    } else {
        Err("a name is up to 32 small letters, digits and dashes".into())
    }
}

fn service_of(name: &str) -> String {
    format!("{PREFIX}{name}.service")
}
fn timer_of(name: &str) -> String {
    format!("{PREFIX}{name}.timer")
}
fn script_of(name: &str) -> String {
    format!("{SCRIPTS}/{name}.sh")
}

#[derive(Debug, Clone, PartialEq)]
pub struct App {
    pub name: String,
    pub command: String,
    pub as_root: bool,
    /// None: kept running. Some: run on a schedule.
    pub schedule: Option<Schedule>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Schedule {
    Every(u32),
    Calendar(String),
}

impl App {
    pub fn parse(params: &Value) -> R<App> {
        let name = app_name(params)?;
        let command = s(params, "command").trim().to_string();
        if command.is_empty() || command.len() > 4000 {
            return Err("type the command to run".into());
        }
        let schedule = match s(params, "kind").as_str() {
            "service" => None,
            "timer" => Some(match s(params, "every").trim() {
                "" => {
                    let calendar = s(params, "calendar").trim().to_string();
                    if calendar.len() > 100 || !re(r"^[A-Za-z0-9 *:,./~-]+$").is_match(&calendar) || calendar.starts_with('-') {
                        return Err("say how often: minutes, or a calendar time such as *-*-* 03:00".into());
                    }
                    Schedule::Calendar(calendar)
                }
                every => {
                    let minutes: u32 = every.parse().map_err(|_| "minutes are a whole number")?;
                    if !(1..=44640).contains(&minutes) {
                        return Err("from 1 minute to 31 days".into());
                    }
                    Schedule::Every(minutes)
                }
            }),
            _ => return Err("bad request".into()),
        };
        Ok(App { name, command, as_root: flag(params, "as_root"), schedule })
    }

    pub fn describe(&self) -> Value {
        let (kind, every, calendar) = match &self.schedule {
            None => ("service", Value::Null, Value::Null),
            Some(Schedule::Every(m)) => ("timer", json!(m), Value::Null),
            Some(Schedule::Calendar(c)) => ("timer", Value::Null, json!(c)),
        };
        json!({"name": self.name, "command": self.command, "as_root": self.as_root,
               "kind": kind, "every": every, "calendar": calendar})
    }

    pub fn service_text(&self, user: &str, home: &str) -> String {
        let who = if self.as_root { "WorkingDirectory=/root\n".to_string() } else { format!("User={user}\nWorkingDirectory={home}\n") };
        let (kind, tail) = match self.schedule {
            None => ("Type=simple\nRestart=always\nRestartSec=10\n", "\n[Install]\nWantedBy=multi-user.target\n"),
            Some(_) => ("Type=oneshot\n", ""),
        };
        format!(
            "{HEADER}{}\n[Unit]\nDescription=phone-panel program {}\nWants=network-online.target\nAfter=network-online.target\n\n\
             [Service]\n{kind}{who}ExecStart=/bin/sh {}\n{tail}",
            self.describe(),
            self.name,
            script_of(&self.name),
        )
    }

    pub fn timer_text(&self) -> Option<String> {
        let when = match self.schedule.as_ref()? {
            Schedule::Every(m) => format!("OnBootSec=1min\nOnUnitActiveSec={m}min\nOnActiveSec=1min\n"),
            Schedule::Calendar(c) => format!("OnCalendar={c}\nPersistent=true\n"),
        };
        Some(format!(
            "[Unit]\nDescription=phone-panel schedule {name}\n\n[Timer]\n{when}AccuracySec=1s\nUnit={unit}\n\n[Install]\nWantedBy=timers.target\n",
            name = self.name,
            unit = service_of(&self.name),
        ))
    }
}

fn read_app(name: &str) -> Option<App> {
    let unit = rd(format!("{UNITS}/{}", service_of(name)))?;
    let meta: Value = serde_json::from_str(unit.lines().next()?.strip_prefix(HEADER)?).ok()?;
    let mut params = meta.clone();
    if params["every"].is_null() {
        params["every"] = json!("");
    }
    App::parse(&params).ok()
}

fn show(unit: &str, properties: &str) -> R<HashMap<String, String>> {
    let shown = run(&["systemctl", "show", unit, "-p", properties], 20)?;
    Ok(shown.out.lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect())
}

pub fn apps(_: &Value) -> R {
    let mut rows = Vec::new();
    for file in list(UNITS) {
        let Some(name) = file.strip_prefix(PREFIX).and_then(|f| f.strip_suffix(".service")) else { continue };
        let Some(app) = read_app(name) else { continue };
        let service = show(&service_of(name), "ActiveState,SubState,Result,ExecMainStatus,UnitFileState,NRestarts")?;
        let get = |m: &HashMap<String, String>, k: &str| m.get(k).cloned().unwrap_or_default();
        let mut row = app.describe();
        row["active"] = json!(get(&service, "ActiveState"));
        row["sub"] = json!(get(&service, "SubState"));
        row["result"] = json!(get(&service, "Result"));
        row["exit"] = json!(get(&service, "ExecMainStatus"));
        row["restarts"] = json!(get(&service, "NRestarts"));
        row["enabled"] = json!(get(&service, "UnitFileState"));
        if app.schedule.is_some() {
            let timer = show(&timer_of(name), "ActiveState,UnitFileState,NextElapseUSecRealtime,LastTriggerUSec")?;
            row["enabled"] = json!(get(&timer, "UnitFileState"));
            row["armed"] = json!(get(&timer, "ActiveState") == "active");
            row["next"] = json!(get(&timer, "NextElapseUSecRealtime"));
            row["last"] = json!(get(&timer, "LastTriggerUSec"));
        }
        rows.push(row);
    }
    Ok(Value::Array(rows))
}

fn drop_units(name: &str) {
    for unit in [timer_of(name), service_of(name)] {
        let _ = run(&["systemctl", "disable", "--now", &unit], 60);
        let _ = run(&["systemctl", "reset-failed", &unit], 20);
        let _ = std::fs::remove_file(format!("{UNITS}/{unit}"));
    }
}

fn set_mode(path: &str, mode: u32) -> R<()> {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).map_err(|e| format!("{path}: {e}"))
}

pub fn app_save(params: &Value) -> R {
    need_root()?;
    let app = App::parse(params)?;
    if let Some(Schedule::Calendar(c)) = &app.schedule {
        check(&["systemd-analyze", "calendar", c], 30).map_err(|_| format!("systemd does not understand the time \"{c}\""))?;
    }
    confirmed(params, &app.name, "careful")?;
    drop_units(&app.name);
    std::fs::create_dir_all(SCRIPTS).map_err(|e| e.to_string())?;
    set_mode("/etc/phone-panel", 0o755)?;
    set_mode(SCRIPTS, 0o755)?;
    let script = script_of(&app.name);
    private_write(&script, format!("#!/bin/sh\n{}\n", app.command).as_bytes())?;
    if !app.as_root {
        // readable by the user who runs it, and by nobody else
        if let Ok(path) = std::ffi::CString::new(script.as_str()) {
            unsafe { libc::chown(path.as_ptr(), 0, ACCOUNT.gid) };
        }
        set_mode(&script, 0o640)?;
    }
    let service = format!("{UNITS}/{}", service_of(&app.name));
    write_mode(&service, app.service_text(&ACCOUNT.name, home()).as_bytes(), 0o644)?;
    let main = match app.timer_text() {
        Some(text) => {
            write_mode(&format!("{UNITS}/{}", timer_of(&app.name)), text.as_bytes(), 0o644)?;
            timer_of(&app.name)
        }
        None => service_of(&app.name),
    };
    check(&["systemctl", "daemon-reload"], 60)?;
    check(&["systemctl", "enable", "--now", &main], 60)?;
    done()
}

fn existing(params: &Value) -> R<App> {
    read_app(&app_name(params)?).ok_or_else(|| "no such program".into())
}

pub fn app_action(params: &Value) -> R {
    need_root()?;
    let app = existing(params)?;
    let service = service_of(&app.name);
    let main = if app.schedule.is_some() { timer_of(&app.name) } else { service.clone() };
    match s(params, "action").as_str() {
        "start" => check(&["systemctl", "enable", "--now", &main], 60)?,
        "stop" => {
            check(&["systemctl", "disable", "--now", &main], 60)?;
            check(&["systemctl", "stop", &service], 60)?
        }
        "restart" => check(&["systemctl", "restart", &main], 60)?,
        "run" => check(&["systemctl", "start", "--no-block", &service], 60)?,
        _ => return Err("unknown action".into()),
    };
    done()
}

pub fn app_remove(params: &Value) -> R {
    need_root()?;
    let app = existing(params)?;
    confirmed(params, &app.name, "careful")?;
    drop_units(&app.name);
    let _ = std::fs::remove_file(script_of(&app.name));
    check(&["systemctl", "daemon-reload"], 60)?;
    done()
}

pub fn app_log(params: &Value) -> R {
    let name = app_name(params)?;
    Ok(json!(check(&["journalctl", "-u", &service_of(&name), "-n", "120", "-o", "short-iso", "--no-pager", "-q"], 60)?))
}

// -- firewall ports -----------------------------------------------------------

const RULES: &str = "/etc/nftables.d/60_phone_panel.nft";
const MARK: &str = "phone-panel:";

const CHANGE: Change = Change {
    name: "nft",
    file: RULES,
    service: "nftables",
    // nftables loads very early: undo after it has, then load again
    order: "After",
    timer: "phone-panel-nft-revert",
    boot: "phone-panel-nft-boot.service",
};

/// One accept rule of ours. Only rules that let something in are ever written.
#[derive(Debug, Clone, PartialEq)]
pub struct Rule {
    pub proto: String,
    pub port: u16,
    pub from: String,
    pub label: String,
}

impl Rule {
    pub fn parse(params: &Value) -> R<Rule> {
        let proto = s(params, "proto");
        if proto != "tcp" && proto != "udp" {
            return Err("tcp or udp".into());
        }
        let port: u16 = s(params, "port").parse().ok().filter(|p| *p > 0).ok_or("a port is a number from 1 to 65535")?;
        let from = s(params, "from").trim().to_string();
        if !from.is_empty() {
            let valid = from.split_once('/').is_some_and(|(ip, bits)| {
                ip.parse::<std::net::Ipv4Addr>().is_ok() && bits.parse::<u8>().is_ok_and(|b| b <= 32)
            });
            if !valid {
                return Err("an address range looks like 192.0.2.0/24".into());
            }
        }
        let label = s(params, "label").trim().to_string();
        if !re(r"^[A-Za-z0-9 _.-]{0,40}$").is_match(&label) {
            return Err("a label is up to 40 letters, digits, spaces, dots and dashes".into());
        }
        Ok(Rule { proto, port, from, label })
    }

    pub fn line(&self) -> String {
        let from = if self.from.is_empty() { String::new() } else { format!("ip saddr {} ", self.from) };
        format!("{from}{} dport {} accept comment \"{MARK} {}\"", self.proto, self.port, self.label)
    }
}

/// Accept rules naming a port, from a ruleset or a drop-in file.
pub fn accept_rules(text: &str) -> Vec<Value> {
    let rule = re(r#"^\s*(.*?)\b(tcp|udp) dport (\{[^}]*\}|[0-9-]+|[a-z-]+) accept(?:\s+comment "([^"]*)")?\s*$"#);
    text.lines()
        .filter_map(|l| rule.captures(l))
        .map(|c| {
            let comment = c.get(4).map(|m| m.as_str()).unwrap_or("");
            let ours = comment.starts_with(MARK);
            json!({"proto": &c[2], "port": &c[3], "from": c[1].trim(), "ours": ours,
                   "comment": comment.strip_prefix(MARK).unwrap_or(comment).trim()})
        })
        .collect()
}

/// The number behind a service name such as "bootps", from /etc/services.
pub fn port_number(name: &str, proto: &str, services: &str) -> Option<u16> {
    services.lines().find_map(|line| {
        let mut fields = line.split('#').next()?.split_whitespace();
        let first = fields.next()?;
        let (port, kind) = fields.next()?.split_once('/')?;
        (kind == proto && (first == name || fields.any(|alias| alias == name))).then(|| port.parse().ok())?
    })
}

pub fn rules_file(rules: &[Rule]) -> Option<String> {
    (!rules.is_empty()).then(|| {
        let lines: String = rules.iter().map(|r| format!("\t\t{}\n", r.line())).collect();
        format!("#!/usr/sbin/nft -f\n# written by phone-panel\ntable inet filter {{\n\tchain input {{\n{lines}\t}}\n}}\n")
    })
}

fn our_rules() -> Vec<Rule> {
    accept_rules(&text(RULES))
        .iter()
        .filter(|r| r["ours"] == true)
        .filter_map(|r| {
            let from = r["from"].as_str().unwrap_or("").strip_prefix("ip saddr ").unwrap_or("");
            Rule::parse(&json!({"proto": r["proto"], "port": r["port"], "from": from, "label": r["comment"]})).ok()
        })
        .collect()
}

fn firewall_active() -> R<bool> {
    Ok(run(&["systemctl", "is-active", "nftables"], 20)?.out.trim() == "active")
}

/// The whole configuration still loads, without touching the running one.
fn loads() -> R<()> {
    check(&["nft", "-c", "flush ruleset; include \"/etc/nftables.nft\""], 30).map(|_| ())
}

/// Unlike other files written as root, the rules are read back by the page
/// without admin rights.
fn put_rules(content: Option<&str>) -> R<()> {
    match content {
        Some(text) => write_mode(RULES, text.as_bytes(), 0o644),
        None => put(RULES, None),
    }
}

fn reload() -> R<()> {
    if firewall_active()? {
        check(&["systemctl", "reload", "nftables"], 60)?;
    }
    Ok(())
}

pub fn ports(_: &Value) -> R {
    let pending = if is_root() { CHANGE.catch_up() } else { None };
    let live = if is_root() { run(&["nft", "list", "chain", "inet", "filter", "input"], 20).ok() } else { None };
    let rules = match live.filter(|d| d.code == 0) {
        Some(done) => accept_rules(&done.out),
        None => list("/etc/nftables.d").iter().flat_map(|n| accept_rules(&text(format!("/etc/nftables.d/{n}")))).collect(),
    };
    let services = text("/etc/services");
    let rules: Vec<Value> = rules
        .into_iter()
        .map(|mut rule| {
            let found = port_number(rule["port"].as_str().unwrap_or(""), rule["proto"].as_str().unwrap_or(""), &services);
            if let Some(number) = found {
                rule["port"] = json!(number.to_string());
            }
            rule
        })
        .collect();
    Ok(json!({"rules": rules, "pending": pending, "active": firewall_active()?, "listening": listening()?}))
}

pub fn port_open(params: &Value) -> R {
    need_root()?;
    let rule = Rule::parse(params)?;
    if CHANGE.is_pending() {
        return Err("a change is already waiting to be confirmed".into());
    }
    let mut rules = our_rules();
    if rules.iter().any(|r| r.proto == rule.proto && r.port == rule.port) {
        return Err("this port is already open".into());
    }
    // reloading replaces every rule, including ones another program added by hand
    let tables = check(&["nft", "list", "tables"], 20)?;
    if tables.lines().any(|l| !l.trim().is_empty() && l.trim() != "table inet filter") {
        confirmed(params, "firewall", "careful")?;
    }
    rules.push(rule);
    let previous = std::fs::read_to_string(RULES).ok();
    put_rules(rules_file(&rules).as_deref())?;
    let applied = (|| -> R<()> {
        loads()?;
        CHANGE.arm(previous.as_deref())?;
        reload()
    })();
    if let Err(e) = applied {
        put_rules(previous.as_deref())?;
        CHANGE.abandon();
        return Err(e);
    }
    Ok(json!({"pending": SECONDS}))
}

pub fn port_close(params: &Value) -> R {
    need_root()?;
    if CHANGE.is_pending() {
        return Err("confirm or undo the waiting change first".into());
    }
    let (proto, port) = (s(params, "proto"), s(params, "port"));
    let before = our_rules();
    let after: Vec<Rule> = before.iter().filter(|r| !(r.proto == proto && r.port.to_string() == port)).cloned().collect();
    if after.len() == before.len() {
        return Err("the panel did not open this port".into());
    }
    let previous = std::fs::read_to_string(RULES).ok();
    put_rules(rules_file(&after).as_deref())?;
    if let Err(e) = loads().and_then(|_| reload()) {
        put_rules(previous.as_deref())?;
        return Err(e);
    }
    done()
}

pub fn port_confirm(_: &Value) -> R {
    need_root()?;
    CHANGE.confirm()?;
    done()
}

pub fn port_revert(_: &Value) -> R {
    need_root()?;
    CHANGE.revert()?;
    done()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn our_rule_survives_writing_and_reading() {
        let rule = Rule::parse(&json!({"proto": "tcp", "port": 8080, "from": "192.0.2.0/24", "label": "my app"})).unwrap();
        let text = rules_file(std::slice::from_ref(&rule)).unwrap();
        let read = accept_rules(&text);
        assert_eq!(read.len(), 1);
        assert_eq!((read[0]["port"].as_str(), read[0]["ours"].as_bool()), (Some("8080"), Some(true)));
        assert_eq!(read[0]["from"], "ip saddr 192.0.2.0/24");
        assert_eq!(read[0]["comment"], "my app");
        assert!(!text.contains("drop") && !text.contains("!="));
        assert_eq!(rules_file(&[]), None);
    }

    #[test]
    fn nothing_but_a_port_gets_into_a_rule() {
        for bad in [
            json!({"proto": "tcp", "port": 0}),
            json!({"proto": "tcp", "port": "22 accept; drop"}),
            json!({"proto": "icmp", "port": 1}),
            json!({"proto": "tcp", "port": 80, "label": "a\"; drop"}),
            json!({"proto": "tcp", "port": 80, "from": "any"}),
            json!({"proto": "tcp", "port": 80, "from": "1.2.3.4/33"}),
        ] {
            assert!(Rule::parse(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn service_names_become_numbers() {
        let services = "# comment\nssh 22/tcp\nbootps 67/tcp\nbootps 67/udp # server\ndomain 53/udp nameserver\n";
        assert_eq!(port_number("bootps", "udp", services), Some(67));
        assert_eq!(port_number("nameserver", "udp", services), Some(53));
        assert_eq!(port_number("ssh", "udp", services), None);
        assert_eq!(port_number("8080", "tcp", services), None);
    }

    #[test]
    fn system_rules_are_read_as_not_ours() {
        let text = "\t\tiifname \"wlan*\" udp dport 67 accept comment \"DHCP\"\n\t\ttcp dport 22 accept comment \"accept SSH\"\n\t\tiifname \"usb*\" accept\n";
        let rules = accept_rules(text);
        assert_eq!(rules.len(), 2);
        assert!(rules.iter().all(|r| r["ours"] == false));
    }

    #[test]
    fn a_kept_program_is_started_again_however_it_ends() {
        let app = App::parse(&json!({"name": "web", "command": "true", "kind": "service"})).unwrap();
        let service = app.service_text("user", "/home/user");
        assert!(service.contains("Restart=always") && service.contains("WantedBy"));
    }

    #[test]
    fn units_for_a_scheduled_program() {
        let app = App::parse(&json!({"name": "backup", "command": "echo \"a\"\necho b", "kind": "timer", "every": 15})).unwrap();
        let service = app.service_text("user", "/home/user");
        assert!(service.contains("Type=oneshot") && service.contains("User=user") && !service.contains("WantedBy"));
        // the definition is one line, whatever the command holds
        assert!(service.lines().next().unwrap().starts_with(HEADER));
        assert!(app.timer_text().unwrap().contains("OnUnitActiveSec=15min"));
        assert!(App::parse(&json!({"name": "../x", "command": "a", "kind": "service"})).is_err());
        assert!(App::parse(&json!({"name": "x", "command": "a", "kind": "timer", "calendar": "a\nExecStart=b"})).is_err());
    }
}
