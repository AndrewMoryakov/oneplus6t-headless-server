//! Services, network, kernel, system, packages, console.
use crate::live::{forget_failed, forget_wifi, nosuspend_path, uname};
use crate::util::*;
use serde_json::{json, Map, Value};
use std::io::{Read, Seek, SeekFrom};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

// Losing any of these can cut the only way into a phone with a dead screen.
pub const PROTECTED_UNITS: &str = r"^(sshd?|usb-ncm|NetworkManager|wpa_supplicant|rmtfs|tqftpserv|pd-mapper|nftables|dbus.*|systemd-.*|user@.*)(\.service)?$";
/// The motion sensor processor: a second start in one boot froze the phone for good, so starting asks as well.
pub const ONCE_UNITS: &str = r"^(phone-sensors|hexagonrpcd.*)(\.service)?$";
/// Without these the phone does not start, or cannot be reached any more.
const VITAL_PACKAGES: &str = r"^(linux-.*|device-.*|soc-.*|firmware-.*|linux-firmware.*|postmarketos-base.*|postmarketos-(mkinitfs|initramfs).*|boot-deploy|alpine-base.*|apk-tools|busybox.*|musl|openssh.*|sudo.*|doas.*|networkmanager.*|wpa_supplicant.*|nftables.*|systemd.*|dbus.*|rmtfs.*|tqftpserv.*|pd-mapper.*|qrtr.*|hexagonrpc.*)$";
const PACKAGE: &str = r"^[A-Za-z0-9_+][A-Za-z0-9_.+-]*$";
/// Taking the ported camera driver out crashes the kernel.
const PINNED_MODULES: &str = r"^(spectra_camera|camovl)$";
const PROTECTED_MODULES: &str = r"^(libcomposite|usb_f_.*|u_ether|ath10k.*|mac80211|cfg80211|qcom.*|ufs.*|phy_qcom.*|dwc3.*)$";

const PERSIST: [(&str, &str); 4] = [
    ("sysfs", "/etc/tmpfiles.d/90-phone-panel.conf"),
    ("sysctl", "/etc/sysctl.d/90-phone-panel.conf"),
    ("modload", "/etc/modules-load.d/90-phone-panel.conf"),
    ("blacklist", "/etc/modprobe.d/90-phone-panel.conf"),
];

fn done() -> R {
    Ok(json!({"done": true}))
}

// -- services -----------------------------------------------------------------

pub fn valid_unit(name: &str) -> R<String> {
    if re(r"^[A-Za-z0-9_@.\\:-]+\.(service|timer|socket)$").is_match(name) && !name.starts_with('-') {
        Ok(name.to_string())
    } else {
        Err("bad unit name".into())
    }
}

fn parse_json(text: &str) -> R<Vec<Value>> {
    serde_json::from_str(if text.is_empty() { "[]" } else { text }).map_err(|e| e.to_string())
}

pub fn services(_: &Value) -> R {
    let units = parse_json(&check(&["systemctl", "list-units", "--type=service", "--all", "--output=json", "--no-pager"], 60)?)?;
    let files = parse_json(&check(&["systemctl", "list-unit-files", "--type=service", "--output=json", "--no-pager"], 60)?)?;
    let protected = re(PROTECTED_UNITS);
    let mut table: Map<String, Value> = Map::new();
    for f in &files {
        let name = f["unit_file"].as_str().unwrap_or("").rsplit('/').next().unwrap_or("").to_string();
        if !name.is_empty() && !name.ends_with("@.service") {
            table.insert(name.clone(), json!({"unit": name, "enabled": f["state"], "active": "inactive", "sub": "dead", "description": ""}));
        }
    }
    for u in &units {
        let name = u["unit"].as_str().unwrap_or("").to_string();
        let row = table.entry(name.clone()).or_insert_with(|| json!({"unit": name, "enabled": ""}));
        row["active"] = u["active"].clone();
        row["sub"] = u["sub"].clone();
        row["description"] = u.get("description").cloned().unwrap_or_else(|| json!(""));
    }
    let mut rows: Vec<Value> = table.into_iter().map(|(name, mut row)| {
        row["protected"] = json!(protected.is_match(&name));
        row
    }).collect();
    rows.sort_by_key(|r| r["unit"].as_str().unwrap_or("").to_lowercase());
    Ok(Value::Array(rows))
}

pub fn service_action(params: &Value) -> R {
    need_root()?;
    let unit = valid_unit(&s(params, "unit"))?;
    let action = s(params, "action");
    if !["start", "stop", "restart", "enable", "disable", "mask", "unmask"].contains(&action.as_str()) {
        return Err("unknown action".into());
    }
    if ["stop", "disable", "mask", "restart"].contains(&action.as_str()) && re(PROTECTED_UNITS).is_match(&unit)
        || re(ONCE_UNITS).is_match(&unit)
    {
        confirmed(params, &unit, "access")?;
    }
    check(&["systemctl", &action, "--", &unit], 60)?;
    forget_failed();
    done()
}

pub fn unit_log(params: &Value) -> R {
    let unit = valid_unit(&s(params, "unit"))?;
    Ok(json!(check(&["journalctl", "-u", &unit, "-n", "120", "-o", "short-iso", "--no-pager", "-q"], 60)?))
}

// -- network ------------------------------------------------------------------

pub fn listening() -> R<Vec<Value>> {
    let mut ports = Vec::new();
    if is_root() {
        if let Ok(done) = run(&["netstat", "-tulnp"], 20) {
            let owner = re(r"\s\d+/([^\s:]+)");
            for line in done.out.lines().skip(2) {
                let f: Vec<&str> = line.split_whitespace().collect();
                if f.len() >= 4 {
                    let name = owner.captures(line).map(|c| c[1].to_string()).unwrap_or_default();
                    ports.push(json!({"proto": f[0], "address": f[3], "process": name}));
                }
            }
            return Ok(ports);
        }
    }
    for (proto, state) in [("tcp", "0A"), ("tcp6", "0A"), ("udp", "07"), ("udp6", "07")] {
        for line in text(format!("/proc/net/{proto}")).lines().skip(1) {
            let f: Vec<&str> = line.split_whitespace().collect();
            if f.len() < 4 || f[3] != state {
                continue;
            }
            let Some((addr, port)) = f[1].split_once(':') else { continue };
            let ip = if addr.len() == 8 {
                [6, 4, 2, 0].iter().map(|i| u8::from_str_radix(&addr[*i..*i + 2], 16).unwrap_or(0).to_string()).collect::<Vec<_>>().join(".")
            } else if addr.bytes().all(|b| b == b'0') {
                "::".into()
            } else {
                "ipv6".into()
            };
            ports.push(json!({"proto": proto, "address": format!("{}:{}", ip, u16::from_str_radix(port, 16).unwrap_or(0)), "process": ""}));
        }
    }
    Ok(ports)
}

pub fn network(_: &Value) -> R {
    let shown = run(&["nmcli", "-t", "-f",
        "GENERAL.DEVICE,GENERAL.TYPE,GENERAL.STATE,GENERAL.CONNECTION,GENERAL.HWADDR,IP4.ADDRESS,IP4.GATEWAY,IP4.DNS",
        "device", "show"], 20)?;
    let mut devices: Vec<Value> = Vec::new();
    for line in shown.out.lines() {
        let Some((key, value)) = line.split_once(':') else { continue };
        let value = value.replace("\\:", ":");
        if key == "GENERAL.DEVICE" {
            devices.push(json!({"device": value, "addresses": [], "dns": []}));
            continue;
        }
        let Some(current) = devices.last_mut() else { continue };
        match key {
            "GENERAL.TYPE" => current["type"] = json!(value),
            "GENERAL.STATE" => current["state"] = json!(value),
            "GENERAL.CONNECTION" => current["connection"] = json!(value),
            "GENERAL.HWADDR" => current["mac"] = json!(value),
            "IP4.GATEWAY" => current["gateway"] = json!(value),
            k if k.starts_with("IP4.ADDRESS") => current["addresses"].as_array_mut().into_iter().for_each(|a| a.push(json!(value))),
            k if k.starts_with("IP4.DNS") => current["dns"].as_array_mut().into_iter().for_each(|a| a.push(json!(value))),
            _ => {}
        }
    }
    devices.retain(|d| !matches!(d["type"].as_str(), Some("loopback") | Some("wifi-p2p")));
    let connections = run(&["nmcli", "-t", "-f", "NAME,TYPE,DEVICE,AUTOCONNECT", "connection", "show"], 20)?;
    let saved: Vec<Value> = connections.out.lines().map(split_terse)
        .filter(|f| f.len() == 4 && f[1] == "802-11-wireless")
        .map(|f| json!({"name": f[0], "active": !f[2].is_empty(), "auto": f[3] == "yes"}))
        .collect();
    let radio = run(&["nmcli", "radio", "wifi"], 20)?;
    Ok(json!({"devices": devices, "saved": saved, "radio": radio.out.trim() == "enabled", "ports": listening()?}))
}

pub fn wifi_scan(_: &Value) -> R {
    let scan = run(&["nmcli", "-t", "-f", "IN-USE,SSID,SIGNAL,SECURITY,CHAN", "device", "wifi", "list", "--rescan", "yes"], 30)?;
    let mut best: Vec<(String, bool, i64, Value)> = Vec::new();
    for f in scan.out.lines().map(split_terse) {
        if f.len() < 5 || f[1].is_empty() {
            continue;
        }
        let (active, signal) = (f[0] == "*", f[2].parse::<i64>().unwrap_or(0));
        let row = json!({"active": active, "ssid": f[1], "signal": signal, "security": f[3], "channel": f[4]});
        match best.iter_mut().find(|r| r.0 == f[1]) {
            Some(old) => {
                if active || (signal > old.2 && !old.1) {
                    *old = (f[1].clone(), active, signal, row);
                }
            }
            None => best.push((f[1].clone(), active, signal, row)),
        }
    }
    best.sort_by(|a, b| (b.1, b.2).cmp(&(a.1, a.2)));
    Ok(Value::Array(best.into_iter().map(|r| r.3).collect()))
}

pub fn wifi_connect(params: &Value) -> R {
    let (ssid, password) = (s(params, "ssid"), s(params, "password"));
    if ssid.is_empty() || ssid.starts_with('-') {
        return Err("bad network name".into());
    }
    confirmed(params, &ssid, "network")?;
    let mut args = vec!["nmcli", "--wait", "40", "device", "wifi", "connect", ssid.as_str()];
    if !password.is_empty() {
        args.extend(["password", password.as_str()]);
    }
    check(&args, 60)?;
    forget_wifi();
    done()
}

pub fn wifi_forget(params: &Value) -> R {
    let name = s(params, "name");
    if name.is_empty() || name.starts_with('-') {
        return Err("bad network name".into());
    }
    confirmed(params, &name, "network")?;
    check(&["nmcli", "connection", "delete", "id", &name], 60)?;
    forget_wifi();
    done()
}

pub fn wifi_radio(params: &Value) -> R {
    let on = flag(params, "on");
    if !on {
        confirmed(params, "wifi", "network")?;
    }
    check(&["nmcli", "radio", "wifi", if on { "on" } else { "off" }], 60)?;
    forget_wifi();
    done()
}

// -- kernel -------------------------------------------------------------------

/// The chosen option in "a [b] c", and all of them.
fn scheduler_of(path: &str) -> (String, Vec<String>) {
    let content = text(path);
    let current = re(r"\[([\w-]+)\]").captures(&content).map(|c| c[1].to_string()).unwrap_or_else(|| content.clone());
    (current, re(r"[\w-]+").find_iter(&content).map(|m| m.as_str().to_string()).collect())
}

fn persisted() -> Vec<Value> {
    PERSIST.iter().flat_map(|(kind, path)| {
        text(path).lines().filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(|line| json!({"kind": kind, "file": path, "line": line})).collect::<Vec<_>>()
    }).collect()
}

fn entries(dir: &str, prefix: &str) -> Vec<(String, String)> {
    list(dir).into_iter().filter(|n| n.starts_with(prefix)).map(|n| (format!("{dir}/{n}"), n)).collect()
}

pub fn kernel(_: &Value) -> R {
    let ints = |p: String| words(p).iter().filter_map(|v| v.parse::<i64>().ok()).collect::<Vec<_>>();
    let cpu: Vec<Value> = entries("/sys/devices/system/cpu/cpufreq", "policy").iter().map(|(p, id)| json!({
        "id": id, "cpus": words(format!("{p}/affected_cpus")),
        "governor": rd(format!("{p}/scaling_governor")),
        "governors": words(format!("{p}/scaling_available_governors")),
        "min": num(format!("{p}/scaling_min_freq")), "max": num(format!("{p}/scaling_max_freq")),
        "frequencies": ints(format!("{p}/scaling_available_frequencies")),
    })).collect();
    let devfreq: Vec<Value> = entries("/sys/class/devfreq", "").iter().map(|(p, id)| json!({
        "id": id, "governor": rd(format!("{p}/governor")),
        "governors": words(format!("{p}/available_governors")), "cur": num(format!("{p}/cur_freq")),
    })).collect();
    let disks: Vec<Value> = entries("/sys/block", "sd").iter().map(|(p, id)| {
        let (current, options) = scheduler_of(&format!("{p}/queue/scheduler"));
        json!({"id": id, "scheduler": current, "schedulers": options, "size": num(format!("{p}/size")).unwrap_or(0) * 512})
    }).collect();
    let protected = re(PROTECTED_MODULES);
    let mut modules: Vec<Value> = text("/proc/modules").lines().filter_map(|line| {
        let f: Vec<&str> = line.split_whitespace().collect();
        (f.len() >= 4).then(|| json!({"name": f[0], "size": f[1].parse::<i64>().unwrap_or(0), "refs": f[2].parse::<i64>().unwrap_or(0),
            "by": f[3].trim_matches(|c| c == ',' || c == '-'), "protected": protected.is_match(f[0])}))
    }).collect();
    modules.sort_by_key(|m| m["name"].as_str().unwrap_or("").to_string());
    let mut lights = Vec::new();
    for (dir, kind) in [("/sys/class/leds", "led"), ("/sys/class/backlight", "backlight")] {
        for (p, id) in entries(dir, "") {
            lights.push(json!({"id": id, "kind": kind, "value": num(format!("{p}/brightness")).unwrap_or(0),
                "max": num(format!("{p}/max_brightness")).unwrap_or(1)}));
        }
    }
    let zram: Vec<Value> = entries("/sys/block", "zram").iter().map(|(p, id)| json!({
        "id": id, "size": num(format!("{p}/disksize")).unwrap_or(0),
        "algorithm": scheduler_of(&format!("{p}/comp_algorithm")).0,
    })).collect();
    Ok(json!({"cpu": cpu, "devfreq": devfreq, "disks": disks, "zram": zram, "modules": modules, "lights": lights, "persisted": persisted()}))
}

fn walk(dir: &str, visit: &mut dyn FnMut(&str) -> bool) -> bool {
    let mut files = Vec::new();
    let mut dirs = Vec::new();
    for name in list(dir) {
        let path = format!("{dir}/{name}");
        if std::fs::symlink_metadata(&path).map(|m| m.is_dir()).unwrap_or(false) {
            dirs.push(path);
        } else {
            files.push(path);
        }
    }
    files.iter().all(|f| visit(f)) && dirs.iter().all(|d| walk(d, visit))
}

pub fn sysctl(params: &Value) -> R {
    let query = s(params, "query").trim().to_lowercase().replace('/', ".");
    let mut rows = Vec::new();
    walk("/proc/sys", &mut |path| {
        let key = path["/proc/sys/".len()..].replace('/', ".");
        if key.to_lowercase().contains(&query) {
            if let Some(value) = rd(path) {
                let writable = std::fs::metadata(path).map(|m| m.permissions().mode() & 0o200 != 0).unwrap_or(false);
                rows.push(json!({"key": key, "value": head(&value, 200), "writable": writable}));
            }
        }
        rows.len() < 150
    });
    Ok(Value::Array(rows))
}

/// Replace the panel's own line for one setting, keeping the others.
/// A match ending in a space names a setting, anything else is a whole line.
pub fn keep_lines(content: &str, matching: &str, line: Option<&str>) -> Option<String> {
    let mut lines: Vec<&str> = content.lines().filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter(|l| if matching.ends_with(' ') { !l.starts_with(matching) } else { *l != matching })
        .collect();
    lines.extend(line);
    (!lines.is_empty()).then(|| format!("# written by phone-panel\n{}\n", lines.join("\n")))
}

fn persist_path(kind: &str) -> Option<&'static str> {
    PERSIST.iter().find(|p| p.0 == kind).map(|p| p.1)
}

fn remember(kind: &str, matching: &str, line: Option<&str>) -> R<()> {
    let path = persist_path(kind).ok_or("unknown setting")?;
    match keep_lines(&text(path), matching, line) {
        Some(content) => {
            if let Some(parent) = std::path::Path::new(path).parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            std::fs::write(path, content).map_err(|e| format!("{path}: {e}"))
        }
        None => {
            let _ = std::fs::remove_file(path);
            Ok(())
        }
    }
}

fn write_value(path: &str, value: &str) -> R<()> {
    std::fs::write(path, value).map_err(|e| format!("the kernel refused the value: {e}"))
}

fn write_sysfs(path: &str, value: &str, persist: bool) -> R<()> {
    write_value(path, value)?;
    if persist {
        remember("sysfs", &format!("w {path} "), Some(&format!("w {path} - - - - {value}")))?;
    }
    Ok(())
}

fn pick(dir: &str, prefix: &str, target: &str) -> R<String> {
    entries(dir, prefix).into_iter().find(|e| e.1 == target).map(|e| e.0).ok_or_else(|| format!("no such device: {target}"))
}

/// What phone-mode sets for a mode and takes back with "balanced". Changed meanwhile, it is soon overwritten, and the
/// way back brings the old value. Without the program for the modes there is no applied one.
fn held_by_mode(kind: &str, target: &str, applied: Option<&str>) -> R<()> {
    let held = matches!(kind, "governor" | "min_freq" | "max_freq") || kind == "sysctl" && target == "kernel.sched_util_clamp_min_rt_default";
    match applied {
        Some(mode) if held && mode != "balanced" => Err(format!("the power mode ({mode}) holds this value: choose \"balanced\" first")),
        _ => Ok(()),
    }
}

pub fn kernel_set(params: &Value) -> R {
    need_root()?;
    let (kind, target) = (s(params, "kind"), s(params, "target"));
    let value = s(params, "value").trim().to_string();
    let persist = flag(params, "persist");
    if !re(r"^[\w .:,+\t/-]*$").is_match(&value) {
        return Err("unsupported characters in the value".into());
    }
    held_by_mode(&kind, &target, crate::modes::now()["applied"].as_str())?;
    let offered = |ok: bool, by: &str| if ok { Ok(()) } else { Err(format!("value not offered by the {by}")) };
    match kind.as_str() {
        "governor" | "min_freq" | "max_freq" => {
            let p = pick("/sys/devices/system/cpu/cpufreq", "policy", &target)?;
            let governor = kind == "governor";
            let name = if governor { "scaling_governor".to_string() } else { format!("scaling_{kind}") };
            let allowed = words(format!("{p}/{}", if governor { "scaling_available_governors" } else { "scaling_available_frequencies" }));
            offered(allowed.contains(&value), "hardware")?;
            write_sysfs(&format!("{p}/{name}"), &value, persist)?;
        }
        "devfreq_governor" => {
            let p = pick("/sys/class/devfreq", "", &target)?;
            offered(words(format!("{p}/available_governors")).contains(&value), "hardware")?;
            write_sysfs(&format!("{p}/governor"), &value, persist)?;
        }
        "scheduler" => {
            let p = pick("/sys/block", "sd", &target)?;
            offered(scheduler_of(&format!("{p}/queue/scheduler")).1.contains(&value), "kernel")?;
            write_sysfs(&format!("{p}/queue/scheduler"), &value, persist)?;
        }
        "led" | "backlight" => {
            let dir = if kind == "led" { "/sys/class/leds" } else { "/sys/class/backlight" };
            let p = pick(dir, "", &target)?;
            let level: u64 = value.parse().map_err(|_| "a whole number is needed")?;
            write_sysfs(&format!("{p}/brightness"), &level.to_string(), persist)?;
        }
        "sysctl" => {
            if !re(r"^[A-Za-z0-9_.-]+$").is_match(&target) || target.contains("..") {
                return Err("bad key".into());
            }
            let path = format!("/proc/sys/{}", target.replace('.', "/"));
            if !std::path::Path::new(&path).is_file() {
                return Err("no such setting".into());
            }
            if ["kernel.sysrq", "kernel.core_pattern", "kernel.modprobe"].contains(&target.as_str())
                || ["net.ipv4.conf.", "net.ipv4.ip_forward", "kernel.panic"].iter().any(|p| target.starts_with(p))
            {
                confirmed(params, &target, "careful")?;
            }
            write_value(&path, &value)?;
            if persist {
                remember("sysctl", &format!("{target} "), Some(&format!("{target} = {value}")))?;
            }
        }
        "module_load" | "module_unload" | "module_blacklist" => {
            if !re(r"^[A-Za-z0-9_-]+$").is_match(&target) || target.starts_with('-') {
                return Err("bad module name".into());
            }
            if kind == "module_unload" && re(PINNED_MODULES).is_match(&target.replace('-', "_")) {
                return Err(format!("{target} stays loaded: unloading it crashes the kernel, use a reboot"));
            }
            if kind != "module_load" && re(PROTECTED_MODULES).is_match(&target.replace('-', "_")) {
                confirmed(params, &target, "access")?;
            }
            match kind.as_str() {
                "module_load" => {
                    check(&["modprobe", "--", &target], 60)?;
                    if persist {
                        remember("modload", &target, Some(&target))?;
                    }
                }
                "module_unload" => {
                    check(&["modprobe", "-r", "--", &target], 60)?;
                }
                _ => {
                    let line = format!("blacklist {target}");
                    remember("blacklist", &line, Some(&line))?;
                }
            }
        }
        _ => return Err("unknown setting".into()),
    }
    done()
}

pub fn forget_persisted(params: &Value) -> R {
    need_root()?;
    let (kind, line) = (s(params, "kind"), s(params, "line"));
    let path = persist_path(&kind).ok_or("no such entry")?;
    if !text(path).lines().any(|l| l == line) {
        return Err("no such entry".into());
    }
    remember(&kind, &line, None)?;
    done()
}

// -- operating system ---------------------------------------------------------

fn zone_names() -> Vec<String> {
    let base = "/usr/share/zoneinfo";
    let mut zones = Vec::new();
    walk(base, &mut |path| {
        let rel = &path[base.len() + 1..];
        if rel.contains('/') && !rel.starts_with("posix/") && !rel.starts_with("right/") {
            zones.push(rel.to_string());
        }
        true
    });
    zones.sort();
    zones
}

pub fn system(_: &Value) -> R {
    let zone = run(&["timedatectl", "show", "-p", "Timezone", "--value"], 20)?.out.trim().to_string();
    let synced = run(&["timedatectl", "show", "-p", "NTPSynchronized", "--value"], 20)?.out.trim() == "yes";
    let graphics = run(&["systemctl", "is-enabled", "tinydm.service"], 20)?.out.trim() == "enabled";
    let mut zones = zone_names();
    zones.push("UTC".into());
    if !zone.is_empty() && !zones.contains(&zone) {
        zones.insert(0, zone.clone()); // names such as GMT sit outside the regions
    }
    Ok(json!({"hostname": uname().0, "timezone": zone, "timezones": zones, "synced": synced,
        "nosuspend": exists(&nosuspend_path()), "graphics": graphics, "persisted": persisted()}))
}

pub fn set_hostname(params: &Value) -> R {
    need_root()?;
    let name = s(params, "name");
    if !re(r"^[a-zA-Z0-9]([a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?$").is_match(&name) {
        return Err("letters, digits and dashes only".into());
    }
    check(&["hostnamectl", "set-hostname", &name], 60)?;
    done()
}

pub fn set_timezone(params: &Value) -> R {
    need_root()?;
    let zone = s(params, "zone");
    if zone.contains("..") || zone.starts_with(['-', '/']) || !std::path::Path::new(&format!("/usr/share/zoneinfo/{zone}")).is_file() {
        return Err("unknown time zone".into());
    }
    check(&["timedatectl", "set-timezone", &zone], 60)?;
    done()
}

pub fn set_autosuspend(params: &Value) -> R {
    let path = nosuspend_path();
    if !flag(params, "off") {
        confirmed(params, "suspend", "access")?;
        let _ = std::fs::remove_file(&path);
    } else {
        // These folders are the user's, who could have put links in their place for root
        // to follow: each step is taken inside the folder opened before it.
        let fail = |e: std::io::Error| format!("{path}: {e}");
        let mut folder = std::fs::File::open(home()).map_err(fail)?;
        for name in [".cache", "sxmo"] {
            let step = inside(&folder, name);
            let made = std::fs::create_dir(&step).is_ok();
            folder = open_folder(&step).map_err(fail)?;
            if made {
                give_to_user(&folder);
            }
        }
        match std::fs::OpenOptions::new().write(true).create_new(true).open(inside(&folder, "sxmo.nosuspend")) {
            Ok(file) => give_to_user(&file),
            // it is there already, and being there is all it is for
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(fail(e)),
        }
    }
    done()
}

pub fn set_graphics(params: &Value) -> R {
    need_root()?;
    let on = flag(params, "on");
    if !on {
        confirmed(params, "tinydm", "careful")?;
    }
    check(&["systemctl", if on { "enable" } else { "disable" }, "--now", "tinydm.service"], 60)?;
    done()
}

pub fn packages(params: &Value) -> R {
    let query = s(params, "query").trim().to_string();
    if flag(params, "available") {
        if !re(r"^[A-Za-z0-9_.+-]{2,}$").is_match(&query) || query.starts_with('-') {
            return Ok(json!([]));
        }
        // the lists already downloaded: without this apk goes to the mirror by itself and may sit there
        let found = run(&["apk", "search", "--no-network", "-v", &query], 40)?;
        let version = re(r"^(.*)-(\d[^-]*-r\d+)$");
        return Ok(Value::Array(found.out.lines().take(200).filter_map(|line| {
            let (full, description) = line.split_once(" - ").unwrap_or((line, ""));
            version.captures(full).map(|m| json!({"name": &m[1], "version": &m[2], "description": description}))
        }).collect()));
    }
    let installed = run(&["apk", "list", "--no-network", "--installed"], 40)?;
    let entry = re(r"^(.*?)-(\d[^-\s]*-r\d+)\s");
    let wanted = query.to_lowercase();
    let mut rows: Vec<(String, String)> = installed.out.lines()
        .filter_map(|line| entry.captures(line).map(|m| (m[1].to_string(), m[2].to_string())))
        .filter(|r| r.0.to_lowercase().contains(&wanted))
        .collect();
    rows.sort();
    Ok(Value::Array(rows.into_iter().take(1000).map(|r| json!({"name": r.0, "version": r.1})).collect()))
}

/// Everything apk would remove together with a package.
fn would_go(name: &str) -> R<Vec<String>> {
    Ok(purged(&check(&["apk", "del", "--no-network", "--simulate", "--no-interactive", name], 60)?))
}

fn purged(plan: &str) -> Vec<String> {
    let line = re(r"^\(\s*\d+/\d+\) Purging (\S+) \(");
    plan.lines().filter_map(|l| line.captures(l.trim()).map(|c| c[1].to_string())).collect()
}

/// Asked for by name, apk writes the bare name into /etc/apk/world and the version the package was held at is gone:
/// the next upgrade moves it, the kernel above all.
fn pin_kept(name: &str) -> R<()> {
    if re(VITAL_PACKAGES).is_match(name) {
        return Err(format!("not added: {name} is one the phone needs to start or to stay on the network, and asking for it again would drop the version it is held at"));
    }
    Ok(())
}

pub fn package_action(params: &Value) -> R {
    need_root()?;
    let (action, name) = (s(params, "action"), s(params, "name"));
    match action.as_str() {
        "update" => Ok(json!({"output": check(&["apk", "update"], 180)?})),
        "upgradable" => Ok(json!({"output": check(&["apk", "list", "--upgradable"], 180)?})),
        // what would go together with a package, shown before the question
        "plan" if re(PACKAGE).is_match(&name) => Ok(json!(would_go(&name)?)),
        "add" | "del" if re(PACKAGE).is_match(&name) => {
            if action == "del" {
                let vital: Vec<String> = would_go(&name)?.into_iter().filter(|p| re(VITAL_PACKAGES).is_match(p)).collect();
                if !vital.is_empty() {
                    return Err(format!("not removed, the phone needs what would go with it: {}", vital.join(", ")));
                }
                confirmed(params, &name, "careful")?;
            } else {
                pin_kept(&name)?;
            }
            // removing needs nothing from the mirrors, and a silent one would hold it up
            let mut args = vec!["apk", &action, "--no-interactive"];
            if action == "del" {
                args.push("--no-network");
            }
            args.push(&name);
            let ran = watched(in_unit("/root", &args)?, 300)?;
            match ran.code {
                Some(0) => Ok(json!({"output": tail(&ran.output, 2000)})),
                Some(code) => Err(if ran.output.trim().is_empty() { format!("exit {code}") } else { tail(ran.output.trim(), 600) }),
                None => Err("still changing packages, this is never stopped half-way: look again in some minutes".into()),
            }
        }
        _ => Err("bad request".into()),
    }
}

pub fn power_action(params: &Value) -> R {
    need_root()?;
    let action = s(params, "action");
    if action != "reboot" && action != "poweroff" {
        return Err("unknown action".into());
    }
    if packages_busy() {
        return Err("still changing packages, no restart in the middle of that: look again in some minutes".into());
    }
    confirmed(params, &action, "power")?;
    check(&["systemd-run", "--on-active=2", "systemctl", &action], 60)?;
    done()
}

pub fn whoami(_: &Value) -> R {
    Ok(json!({"root": is_root()}))
}

// -- commands, finding the phone ----------------------------------------------

/// apk or one of its scripts is at work in this group of processes. Killed in the middle it leaves half-installed
/// packages or a half-written start image, and this phone has no screen to repair that.
const PACKAGES_UNIT: &str = "phone-panel-packages.service";

/// Something is changing packages in the unit made for that.
fn packages_busy() -> bool {
    run(&["systemctl", "is-active", "--quiet", PACKAGES_UNIT], 10).is_ok_and(|r| r.code == 0)
}

fn unit_changes_packages() -> bool {
    text(format!("/sys/fs/cgroup/system.slice/{PACKAGES_UNIT}/cgroup.procs")).lines()
        .any(|pid| ["apk", "mkinitfs", "boot-deploy"].contains(&text(format!("/proc/{pid}/comm")).trim()))
}

/// The words that start a program in a unit of its own: this system kills everything a session has started when the
/// session ends, and some work must outlive a lost link or a restarted panel.
pub fn own_unit(unit: &str, about: &str, rules: &[&str], home: &str, args: &[&str]) -> Vec<String> {
    let mut words: Vec<String> = ["systemd-run", "--quiet", "--collect", "--wait", "--pipe", "--expand-environment=no",
        "--unit", unit, "--description", about].map(String::from).to_vec();
    for rule in rules {
        words.extend(["--property".to_string(), rule.to_string()]);
    }
    for set in ["LC_ALL=C.UTF-8", "TERM=dumb", "PAGER=cat", "SYSTEMD_PAGER="] {
        words.extend(["--setenv".to_string(), set.to_string()]);
    }
    words.extend(["--setenv".to_string(), format!("HOME={home}"), format!("--working-directory={home}"), "--".to_string()]);
    words.extend(args.iter().map(|a| a.to_string()));
    words
}

/// A package change, in the one unit made for that. Its output goes straight to the file it is given.
pub fn in_unit(home: &str, args: &[&str]) -> R<Command> {
    if packages_busy() {
        return Err("still changing packages, one change at a time: look again in some minutes".into());
    }
    let words = own_unit(PACKAGES_UNIT, "Package change asked for in the phone panel", &["TimeoutStopSec=10min"], home, args);
    let mut command = Command::new(&words[0]);
    command.args(&words[1..]);
    Ok(command)
}

/// A command line that may change packages or the start image.
fn about_packages(line: &str) -> bool {
    re(r"(^|[^\w.-])(apk|mkinitfs|boot-deploy)($|[^\w.-])").is_match(line)
}

fn changes_packages(group: u32) -> bool {
    std::fs::read_dir("/proc").into_iter().flatten().flatten().any(|e| {
        // PID (NAME) STATE PARENT GROUP ...
        let stat = text(e.path().join("stat"));
        let Some((head, rest)) = stat.rsplit_once(')') else { return false };
        head.ends_with("(apk") && rest.split_whitespace().nth(2).and_then(|g| g.parse().ok()) == Some(group)
    })
}

/// How a command ended; without a code it is still running and was left alone.
pub struct Ran { pub code: Option<i32>, pub output: String, cut: bool, late: bool }

/// Its output goes to a file, so it can go on when nobody listens any more. After the time limit it is killed with
/// everything it started, except while packages are being changed.
pub fn watched(mut command: Command, seconds: u64) -> R<Ran> {
    // only a command started in the package unit may be spared for what runs there, or killed through it
    let ours = command.get_args().any(|a| a == PACKAGES_UNIT);
    let temp = format!("/tmp/pp-out.{}.{}", std::process::id(), u64::from_le_bytes(random::<8>()?));
    let mut output = std::fs::OpenOptions::new().read(true).write(true).create_new(true).mode(0o600)
        .open(&temp).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(&temp); // the open file is enough
    // its own place in the file: moving ours must not move the command's
    let copy = || std::fs::OpenOptions::new().append(true).open(format!("/proc/self/fd/{}", output.as_raw_fd())).map_err(|e| e.to_string());
    let mut child = command
        .env("LC_ALL", "C.UTF-8")
        .stdin(Stdio::null()) // the agent's own stdin carries the panel's requests
        .stdout(copy()?).stderr(copy()?)
        .process_group(0)
        .spawn().map_err(|e| e.to_string())?;
    let started = Instant::now();
    let mut late = false;
    let code = loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            break Some(status.code().unwrap_or(-9));
        }
        if started.elapsed() > Duration::from_secs(seconds) {
            late = true;
            // a line that only looks like a package change must not run for ever either
            let unit = ours && packages_busy();
            if changes_packages(child.id()) || unit && unit_changes_packages() {
                std::thread::spawn(move || child.wait());
                break None;
            }
            if unit {
                let _ = run(&["systemctl", "kill", "--signal=KILL", PACKAGES_UNIT], 10);
            }
            unsafe { libc::killpg(child.id() as i32, libc::SIGKILL) };
            break Some(child.wait().map_err(|e| e.to_string())?.code().unwrap_or(-9));
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let size = output.seek(SeekFrom::End(0)).map_err(|e| e.to_string())?;
    output.seek(SeekFrom::Start(size.saturating_sub(20000))).map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    output.read_to_end(&mut bytes).map_err(|e| e.to_string())?;
    Ok(Ran { code, output: String::from_utf8_lossy(&bytes).into_owned(), cut: size > 20000, late })
}

pub fn run_command(params: &Value) -> R {
    let line = s(params, "command").trim().to_string();
    if line.is_empty() || line.chars().count() > 4000 {
        return Err("type a command".into());
    }
    let home_dir = if is_root() { "/root" } else { home() };
    let mut command = if is_root() && about_packages(&line) {
        in_unit(home_dir, &["/bin/sh", "-c", &line])?
    } else {
        let mut shell = Command::new("/bin/sh");
        shell.args(["-c", &line]);
        shell
    };
    command.env("SYSTEMD_PAGER", "").env("PAGER", "cat")
        .env("HOME", home_dir).env("TERM", "dumb")
        .current_dir(if std::path::Path::new(home_dir).is_dir() { home_dir } else { "/" });
    let ran = watched(command, 60)?;
    Ok(json!({"code": ran.code, "output": ran.output, "cut": ran.cut, "running": ran.code.is_none(),
        "timed_out": ran.late && ran.code.is_some(), "root": is_root()}))
}

/// Play a sound, and blink the flash when the rights allow it.
pub fn find_phone(_: &Value) -> R {
    let play = "aplay -q /usr/share/sounds/alsa/Front_Center.wav";
    let as_user = format!("XDG_RUNTIME_DIR=/run/user/{} {play}", ACCOUNT.uid);
    let user = ACCOUNT.name.clone();
    let root = is_root();
    let player = std::thread::spawn(move || {
        let mut sounded = false;
        for _ in 0..3 {
            let result = if root {
                // the sound server belongs to the user, root is not let in
                run(&["su", "-s", "/bin/sh", &user, "-c", &as_user], 8)
            } else {
                run(&["aplay", "-q", "/usr/share/sounds/alsa/Front_Center.wav"], 8)
            };
            sounded |= result.map(|r| r.code == 0).unwrap_or(false);
        }
        sounded
    });
    let lamps: Vec<String> = if root {
        list("/sys/class/leds").into_iter().filter(|n| n.ends_with(":flash")).map(|n| format!("/sys/class/leds/{n}")).collect()
    } else {
        Vec::new()
    };
    let mut lit = !lamps.is_empty();
    'blink: for step in 0..16 {
        for lamp in &lamps {
            let level = if step % 2 == 0 { num(format!("{lamp}/max_brightness")).unwrap_or(1) / 4 } else { 0 };
            if std::fs::write(format!("{lamp}/brightness"), level.to_string()).is_err() {
                lit = false;
                break 'blink;
            }
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    for lamp in &lamps {
        let _ = std::fs::write(format!("{lamp}/brightness"), "0");
    }
    Ok(json!({"sound": player.join().unwrap_or(false), "light": lit}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_removal_plan_is_read_and_vital_packages_are_known() {
        // apk pads the numbers of a long list
        let plan = "(  1/300) Purging imv (4.5.0-r3)\n(2/3) Purging networkmanager-wifi (1.52-r0)\n  Executing busybox-1.37.0-r32.trigger\n(3/3) Purging libheif (1.0-r0)\nOK: 1 MiB";
        let gone = purged(plan);
        assert_eq!(gone, ["imv", "networkmanager-wifi", "libheif"]);
        for line in ["apk upgrade", "cd /tmp; /sbin/apk add x", "sudo apk del y", "mkinitfs"] { assert!(about_packages(line), "{line}"); }
        for line in ["ls game.apk", "df -h", "cat /var/log/apk.log", "ls /etc/apk-old"] { assert!(!about_packages(line), "{line}"); }
        let vital = re(VITAL_PACKAGES);
        assert_eq!(gone.iter().filter(|p| vital.is_match(p)).count(), 1);
        for name in ["linux-postmarketos-qcom-sdm845", "device-oneplus-fajita", "openssh-server-pam", "rmtfs-systemd", "sudo-rs"] { assert!(vital.is_match(name), "{name}"); }
        for name in ["imv", "iw", "linux-pam-docs-x", "muslim-times"] { assert_eq!(vital.is_match(name), name.starts_with("linux-"), "{name}"); }
    }

    #[test]
    fn a_command_is_stopped_in_time_unless_it_changes_packages() {
        let shell = |line: &str| { let mut c = Command::new("/bin/sh"); c.args(["-c", line]); c };
        let ran = watched(shell("echo one; echo two >&2; exit 3"), 5).unwrap();
        assert_eq!((ran.code, ran.output.as_str(), ran.late), (Some(3), "one\ntwo\n", false));
        let ran = watched(shell("echo begun; sleep 30; echo never"), 1).unwrap();
        assert_eq!((ran.code, ran.output.as_str(), ran.late), (Some(-9), "begun\n", true));
        // anything called apk will do
        let dir = std::env::temp_dir().join(format!("pp-apk-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (apk, done) = (dir.join("apk"), dir.join("done"));
        std::fs::write(&apk, "#!/bin/sh\nsleep 2\n").unwrap();
        std::fs::set_permissions(&apk, std::fs::Permissions::from_mode(0o755)).unwrap();
        let ran = watched(shell(&format!("echo begun; {}; echo finished > {}", apk.display(), done.display())), 1).unwrap();
        assert_eq!((ran.code, ran.output.as_str(), ran.late), (None, "begun\n", true));
        std::thread::sleep(Duration::from_secs(2));
        let finished = done.exists();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(finished, "it was stopped half-way");
    }

    #[test]
    fn only_a_command_of_the_package_unit_is_judged_by_it() {
        // a systemctl that finds the package unit at work and writes down what else it is told
        let dir = std::env::temp_dir().join(format!("pp-ctl-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let told = dir.join("told");
        // written by another process, so that no test running alongside holds it open for writing
        let script = format!("#!/bin/sh\n[ \"$1\" = is-active ] || echo \"$@\" >> {}\n", told.display());
        assert!(Command::new("sh").args(["-c", "printf %s \"$1\" > \"$0\" && chmod 700 \"$0\""])
            .arg(dir.join("systemctl")).arg(script).status().unwrap().success());
        let path = std::env::var("PATH").unwrap();
        std::env::set_var("PATH", format!("{}:{path}", dir.display()));
        let shell = || { let mut c = Command::new("/bin/sh"); c.args(["-c", "sleep 30"]); c };
        let console = watched(shell(), 1);
        let left_alone = !told.exists();
        let mut of_the_unit = shell();
        of_the_unit.arg(PACKAGES_UNIT);
        let package = watched(of_the_unit, 1);
        std::env::set_var("PATH", path);
        let killed = text(&told);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(console.unwrap().code, Some(-9));
        assert!(left_alone, "a console command reached into the package unit");
        assert_eq!(package.unwrap().code, Some(-9));
        assert_eq!(killed, format!("kill --signal=KILL {PACKAGES_UNIT}"));
    }

    #[test]
    fn a_pinned_package_is_not_asked_for_again() {
        for name in ["linux-postmarketos-qcom-sdm845", "device-oneplus-fajita", "busybox"] { assert!(pin_kept(name).is_err(), "{name}"); }
        assert!(pin_kept("imv").is_ok());
    }

    #[test]
    fn a_power_mode_holds_what_it_will_give_back() {
        let boost = "kernel.sched_util_clamp_min_rt_default";
        for (kind, target) in [("governor", "policy0"), ("min_freq", "policy4"), ("max_freq", "policy4"), ("sysctl", boost)] {
            for mode in ["economical", "performance"] { assert!(held_by_mode(kind, target, Some(mode)).is_err(), "{kind} {mode}"); }
            for mode in [Some("balanced"), None] { assert!(held_by_mode(kind, target, mode).is_ok(), "{kind} {mode:?}"); }
        }
        for (kind, target) in [("sysctl", "vm.swappiness"), ("sysctl", "kernel.sched_util_clamp_min"), ("led", "white:flash"), ("devfreq_governor", "5000000.gpu")] {
            assert!(held_by_mode(kind, target, Some("economical")).is_ok(), "{kind} {target}");
        }
    }

    #[test]
    fn saved_lines_replace_only_their_own_setting() {
        let old = "# written by phone-panel\nvm.swappiness = 10\nvm.swappiness_x = 1\n";
        let new = keep_lines(old, "vm.swappiness ", Some("vm.swappiness = 20")).unwrap();
        assert_eq!(new, "# written by phone-panel\nvm.swappiness_x = 1\nvm.swappiness = 20\n");
        // a whole-line match does not take its longer neighbour with it
        assert_eq!(keep_lines("usb\nusbcore\n", "usb", None).unwrap(), "# written by phone-panel\nusbcore\n");
        assert_eq!(keep_lines("usb\n", "usb", None), None);
    }

    #[test]
    fn protected_names() {
        assert!(re(PROTECTED_UNITS).is_match("sshd.service"));
        assert!(re(PROTECTED_UNITS).is_match("ssh.service") && re(PROTECTED_UNITS).is_match("ssh"));
        assert!(!re(PROTECTED_UNITS).is_match("ssh-agent.service"));
        assert!(!re(PROTECTED_UNITS).is_match("chronyd.service"));
        assert!(re(ONCE_UNITS).is_match("phone-sensors.service") && re(ONCE_UNITS).is_match("hexagonrpcd-sdsp"));
        assert!(!re(ONCE_UNITS).is_match("phone-sensors-start.timer"));
        assert!(re(PROTECTED_MODULES).is_match("ath10k_snoc"));
        assert!(re(PINNED_MODULES).is_match("spectra_camera") && !re(PINNED_MODULES).is_match("qcom_camss"));
        assert!(valid_unit("-x.service").is_err());
        assert!(valid_unit("a.service").is_ok());
    }
}
