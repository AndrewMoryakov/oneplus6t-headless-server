//! What the phone is doing now: load, sensors, processes, journal, battery.
use crate::util::*;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

pub const NOSUSPEND: &str = "/.cache/sxmo/sxmo.nosuspend";

/// The marker every panel process carries in its command line.
pub const PANEL_MARK: &str = "pp-agent.";

pub fn nosuspend_path() -> String {
    format!("{}{}", home(), NOSUSPEND)
}

static CPU: LazyLock<Mutex<HashMap<String, (i64, i64)>>> = LazyLock::new(Default::default);
static NET: LazyLock<Mutex<HashMap<String, (f64, u64, u64)>>> = LazyLock::new(Default::default);

fn cpu_usage() -> Vec<f64> {
    let mut before = CPU.lock().unwrap_or_else(|e| e.into_inner());
    let mut result = Vec::new();
    for line in text("/proc/stat").lines() {
        if !line.starts_with("cpu") {
            break;
        }
        let mut fields = line.split_whitespace();
        let name = fields.next().unwrap_or("").to_string();
        let values: Vec<i64> = fields.take(8).filter_map(|v| v.parse().ok()).collect();
        if values.len() < 5 {
            continue;
        }
        let (total, idle) = (values.iter().sum::<i64>(), values[3] + values[4]);
        let (old_total, old_idle) = before.insert(name, (total, idle)).unwrap_or((0, 0));
        let span = total - old_total;
        let busy = if span > 0 { 100.0 * (span - (idle - old_idle)) as f64 / span as f64 } else { 0.0 };
        result.push(round1(busy.clamp(0.0, 100.0)));
    }
    result // [total, cpu0, cpu1, ...]
}

fn net_rates() -> Value {
    let mut before = NET.lock().unwrap_or_else(|e| e.into_inner());
    let at = now();
    let mut result = Map::new();
    for line in text("/proc/net/dev").lines().filter(|l| l.contains(':')) {
        let Some((name, data)) = line.split_once(':') else { continue };
        let name = name.trim().to_string();
        if name == "lo" || name == "sit0" {
            continue;
        }
        let fields: Vec<u64> = data.split_whitespace().filter_map(|v| v.parse().ok()).collect();
        if fields.len() < 9 {
            continue;
        }
        let (rx, tx) = (fields[0], fields[8]);
        let old = before.insert(name.clone(), (at, rx, tx));
        let (mut rx_rate, mut tx_rate) = (0.0, 0.0);
        if let Some((then, old_rx, old_tx)) = old {
            if at > then {
                rx_rate = rx.saturating_sub(old_rx) as f64 / (at - then);
                tx_rate = tx.saturating_sub(old_tx) as f64 / (at - then);
            }
        }
        let up = text(format!("/sys/class/net/{name}/operstate")) != "down";
        result.insert(name, json!({"rx": rx, "tx": tx, "rx_rate": rx_rate, "tx_rate": tx_rate, "up": up}));
    }
    Value::Object(result)
}

fn thermal() -> Vec<(String, f64)> {
    let mut zones: Vec<(String, f64)> = list("/sys/class/thermal")
        .iter()
        .filter(|n| n.starts_with("thermal_zone"))
        .filter_map(|n| {
            let p = format!("/sys/class/thermal/{n}");
            let temp = num(format!("{p}/temp"))?;
            Some((rd(format!("{p}/type")).unwrap_or_else(|| "?".into()), round1(temp as f64 / 1000.0)))
        })
        .collect();
    zones.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    zones
}

fn power() -> (Value, Vec<Value>) {
    let (mut battery, mut chargers) = (Value::Null, Vec::new());
    for name in list("/sys/class/power_supply") {
        let p = format!("/sys/class/power_supply/{name}");
        let get = |f: &str| num(format!("{p}/{f}"));
        let word = |f: &str| rd(format!("{p}/{f}"));
        if word("type").as_deref() == Some("Battery") {
            battery = json!({
                "capacity": get("capacity"),
                "status": word("status"),
                "voltage": get("voltage_now").unwrap_or(0) as f64 / 1e6,
                "current": get("current_now").unwrap_or(0) as f64 / 1e6,
                "temp": get("temp").map(|t| t as f64 / 10.0),
                "full": get("charge_full"),
                "design": get("charge_full_design"),
                "technology": word("technology"),
            });
        } else {
            chargers.push(json!({
                "name": name,
                "online": get("online"),
                "status": word("status"),
                "current_max": get("current_max").unwrap_or(0) as f64 / 1e6,
                "usb_type": word("usb_type"),
            }));
        }
    }
    (battery, chargers)
}

struct Cached {
    at: f64,
    value: Value,
}
static WIFI: Mutex<Cached> = Mutex::new(Cached { at: 0.0, value: Value::Null });
static FAILED: Mutex<Cached> = Mutex::new(Cached { at: 0.0, value: Value::Null });

fn cached(cache: &Mutex<Cached>, seconds: f64, make: impl FnOnce() -> R) -> R {
    let mut held = cache.lock().unwrap_or_else(|e| e.into_inner());
    if now() - held.at > seconds {
        held.value = make()?;
        held.at = now();
    }
    Ok(held.value.clone())
}

pub fn forget_wifi() {
    WIFI.lock().unwrap_or_else(|e| e.into_inner()).at = 0.0;
}
pub fn forget_failed() {
    FAILED.lock().unwrap_or_else(|e| e.into_inner()).at = 0.0;
}

fn wifi_now() -> R {
    cached(&WIFI, 10.0, || {
        let Ok(done) = run(&["nmcli", "-t", "-f", "IN-USE,SIGNAL,SSID", "device", "wifi", "list", "--rescan", "no"], 8)
        else {
            return Ok(Value::Null);
        };
        for line in done.out.lines() {
            let parts = split_terse(line);
            if parts.len() >= 3 && parts[0] == "*" {
                return Ok(json!({"signal": parts[1].parse::<i64>().unwrap_or(0), "ssid": parts[2]}));
            }
        }
        Ok(Value::Null)
    })
}

fn failed_units() -> R {
    cached(&FAILED, 20.0, || failed_by("systemctl"))
}

/// A system without systemd has no failed services to tell of: an error here would fail the whole reading, and the
/// server drops the connection over that.
fn failed_by(systemctl: &str) -> R {
    let Ok(done) = run(&[systemctl, "--failed", "--no-legend", "--plain"], 10) else { return Ok(json!([])) };
    Ok(json!(done.out.lines().filter_map(|l| l.split_whitespace().next()).collect::<Vec<_>>()))
}

fn disk() -> Value {
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c"/".as_ptr(), &mut st) } != 0 {
        return json!({"total": 0, "used": 0});
    }
    let size = st.f_frsize as u64;
    json!({"total": st.f_blocks as u64 * size, "used": (st.f_blocks - st.f_bfree) as u64 * size})
}

fn cpu_count() -> usize {
    list("/sys/devices/system/cpu")
        .iter()
        .filter(|n| n.strip_prefix("cpu").is_some_and(|r| !r.is_empty() && r.bytes().all(|b| b.is_ascii_digit())))
        .count()
}

pub fn metrics(_: &Value) -> R {
    let mut mem: HashMap<String, u64> = HashMap::new();
    for line in text("/proc/meminfo").lines() {
        if let Some((key, value)) = line.split_once(':') {
            let kb: u64 = value.split_whitespace().next().and_then(|v| v.parse().ok()).unwrap_or(0);
            mem.insert(key.to_string(), kb * 1024);
        }
    }
    let m = |k: &str| mem.get(k).copied().unwrap_or(0);
    let (battery, chargers) = power();
    let mut pressure = Map::new();
    let avg = re(r"avg10=([\d.]+)");
    for kind in ["cpu", "memory", "io"] {
        if let Some(found) = rd(format!("/proc/pressure/{kind}")) {
            if let Some(c) = avg.captures(&found) {
                pressure.insert(kind.into(), json!(c[1].parse::<f64>().unwrap_or(0.0)));
            }
        }
    }
    let load: Vec<f64> = text("/proc/loadavg").split_whitespace().take(3).filter_map(|v| v.parse().ok()).collect();
    let uptime: f64 = text("/proc/uptime").split_whitespace().next().and_then(|v| v.parse().ok()).unwrap_or(0.0);
    let gpu = list("/sys/class/devfreq")
        .iter()
        .find(|n| n.ends_with(".gpu"))
        .and_then(|n| num(format!("/sys/class/devfreq/{n}/cur_freq")))
        .unwrap_or(0);
    let mut remoteproc: Vec<(String, String)> = list("/sys/class/remoteproc")
        .iter()
        .map(|n| (text(format!("/sys/class/remoteproc/{n}/name")), text(format!("/sys/class/remoteproc/{n}/state"))))
        .collect();
    remoteproc.sort();
    Ok(json!({
        "time": now(),
        "uptime": uptime,
        "load": load,
        "cpu": cpu_usage(),
        "freq": (0..cpu_count()).map(|i| num(format!("/sys/devices/system/cpu/cpu{i}/cpufreq/scaling_cur_freq")).unwrap_or(0)).collect::<Vec<_>>(),
        "mem": {"total": m("MemTotal"), "available": m("MemAvailable"), "swap_total": m("SwapTotal"), "swap_free": m("SwapFree")},
        "disk": disk(),
        "thermal": thermal(),
        "battery": battery,
        "chargers": chargers,
        "net": net_rates(),
        "wifi": wifi_now()?,
        "mode": crate::modes::now(),
        "gpu": {"freq": gpu},
        "remoteproc": remoteproc,
        "pressure": pressure,
        "failed": failed_units()?,
        "nosuspend": exists(&nosuspend_path()),
        // only sxmo puts an idle phone to sleep by itself
        "sxmo": exists("/etc/modprobe.d/sxmo.conf") || exists("/usr/share/sxmo"),
    }))
}

/// The few things the background watcher needs, cheap enough for every minute.
pub fn health(_: &Value) -> R {
    let (battery, chargers) = power();
    Ok(json!({
        "battery": battery,
        "cable": chargers.iter().any(|c| c["online"] == 1),
        "hottest": thermal().iter().map(|z| z.1).fold(0.0, f64::max),
        "failed": failed_units()?,
        "locked": exists(&crate::auth::lock_file()),
    }))
}

pub fn uname() -> (String, String, String) {
    let mut u: libc::utsname = unsafe { std::mem::zeroed() };
    unsafe { libc::uname(&mut u) };
    let get = |f: &[libc::c_char]| unsafe { std::ffi::CStr::from_ptr(f.as_ptr()) }.to_string_lossy().into_owned();
    (get(&u.nodename), get(&u.release), get(&u.machine))
}

pub fn info(_: &Value) -> R {
    let release: HashMap<String, String> = text("/etc/os-release")
        .lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.to_string(), v.trim_matches('"').to_string()))
        .collect();
    let clusters: Vec<Value> = list("/sys/devices/system/cpu/cpufreq")
        .iter()
        .filter(|n| n.starts_with("policy"))
        .map(|n| {
            let p = format!("/sys/devices/system/cpu/cpufreq/{n}");
            let cpus: Vec<i64> = words(format!("{p}/affected_cpus")).iter().filter_map(|c| c.parse().ok()).collect();
            json!({"cpus": cpus, "max": num(format!("{p}/cpuinfo_max_freq")).unwrap_or(0)})
        })
        .collect();
    let (hostname, kernel, arch) = uname();
    Ok(json!({
        "hostname": hostname,
        "os": release.get("PRETTY_NAME").map(String::as_str).unwrap_or("Linux"),
        "kernel": kernel,
        "arch": arch,
        "model": rd("/proc/device-tree/model").unwrap_or_else(|| "?".into()),
        "cmdline": text("/proc/cmdline"),
        "clusters": clusters,
        "user": ACCOUNT.name,
    }))
}

// -- processes ----------------------------------------------------------------

type Times = HashMap<i32, (String, f64, i64)>;
static PROC: LazyLock<Mutex<(f64, Times)>> = LazyLock::new(Default::default);

fn pids() -> Vec<i32> {
    list("/proc").iter().filter_map(|n| n.parse().ok()).collect()
}

fn proc_times() -> Times {
    let tick = unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as f64;
    let mut result = HashMap::new();
    for pid in pids() {
        let Some(stat) = rd(format!("/proc/{pid}/stat")) else { continue };
        let (Some(open), Some(close)) = (stat.find('('), stat.rfind(')')) else { continue };
        let fields: Vec<&str> = stat[close + 1..].split_whitespace().collect();
        if fields.len() < 22 {
            continue;
        }
        let ticks = |i: usize| fields[i].parse::<f64>().unwrap_or(0.0);
        result.insert(pid, (stat[open + 1..close].to_string(), (ticks(11) + ticks(12)) / tick, fields[21].parse().unwrap_or(0)));
    }
    result
}

pub fn cmdline(pid: i32) -> String {
    text(format!("/proc/{pid}/cmdline")).replace('\0', " ")
}

pub fn processes(_: &Value) -> R {
    let page = unsafe { libc::sysconf(libc::_SC_PAGE_SIZE) } as i64;
    let (current, old, span) = {
        let mut held = PROC.lock().unwrap_or_else(|e| e.into_inner());
        // a CPU share needs a window of at least a second to mean anything
        if now() - held.0 > 15.0 {
            *held = (now(), proc_times());
        }
        let wait = 1.0 - (now() - held.0);
        if wait > 0.0 {
            std::thread::sleep(std::time::Duration::from_secs_f64(wait));
        }
        let (at, current) = (now(), proc_times());
        let span = at - held.0;
        let old = std::mem::replace(&mut *held, (at, current.clone())).1;
        (current, old, span)
    };
    let mut names: HashMap<u32, String> = HashMap::new();
    let mut rows = Vec::new();
    for (pid, (comm, used, resident)) in current {
        let cmd = cmdline(pid);
        if cmd.is_empty() {
            continue; // kernel thread
        }
        let Ok(meta) = std::fs::metadata(format!("/proc/{pid}")) else { continue };
        let uid = std::os::unix::fs::MetadataExt::uid(&meta);
        let cpu = old.get(&pid).map(|o| 100.0 * (used - o.1) / span).unwrap_or(0.0);
        rows.push((
            round1(cpu.max(0.0)),
            resident * page,
            json!({"pid": pid, "name": comm, "cmd": head(&cmd, 200),
                   "user": names.entry(uid).or_insert_with(|| user_name(uid)).clone(),
                   "cpu": round1(cpu.max(0.0)), "rss": resident * page,
                   "panel": cmd.contains(PANEL_MARK)}),
        ));
    }
    rows.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal).then(b.1.cmp(&a.1)));
    Ok(Value::Array(rows.into_iter().take(80).map(|r| r.2).collect()))
}

/// The service a process runs in, from its /proc/PID/cgroup; empty for programs of a session.
fn unit_of(cgroup: &str) -> String {
    let last = cgroup.trim().rsplit('/').next().unwrap_or("");
    if last.ends_with(".service") { last.to_string() } else { String::new() }
}

pub fn process_signal(params: &Value) -> R {
    let pid: i32 = s(params, "pid").parse().unwrap_or(0);
    let signal = match s(params, "signal").as_str() {
        "TERM" => libc::SIGTERM,
        "KILL" => libc::SIGKILL,
        "HUP" => libc::SIGHUP,
        _ => 0,
    };
    if pid <= 1 || signal == 0 {
        return Err("bad request".into());
    }
    if pid == std::process::id() as i32 || pid == unsafe { libc::getppid() } {
        return Err("that is the panel's own connection".into());
    }
    // the service it belongs to decides, as on the Services page
    let unit = unit_of(&text(format!("/proc/{pid}/cgroup")));
    if !unit.is_empty() && run(&["systemctl", "show", "-p", "RefuseManualStop", "--value", "--", &unit], 10)?.out.trim() == "yes" {
        return Err(format!("{unit} must not be stopped, its settings forbid it"));
    }
    let cmd = cmdline(pid);
    if re(crate::manage::PROTECTED_UNITS).is_match(&unit) || re(crate::manage::ONCE_UNITS).is_match(&unit) {
        confirmed(params, unit.trim_end_matches(".service"), "access")?;
    } else if cmd.contains("sshd") || cmd.contains("NetworkManager") {
        confirmed(params, &pid.to_string(), "access")?;
    }
    if unsafe { libc::kill(pid, signal) } != 0 {
        return match std::io::Error::last_os_error().raw_os_error() {
            Some(libc::EPERM) => Err("needs-root".into()),
            _ => Err("process already gone".into()),
        };
    }
    Ok(json!({"done": true}))
}

// -- journal ------------------------------------------------------------------

/// A journal field that may arrive as text or as an array of bytes.
pub fn journal_text(value: &Value) -> String {
    match value {
        Value::String(v) => v.clone(),
        Value::Array(bytes) => {
            String::from_utf8_lossy(&bytes.iter().filter_map(|b| b.as_u64().map(|b| b as u8)).collect::<Vec<_>>()).into_owned()
        }
        _ => String::new(),
    }
}

fn field_number(entry: &Value, key: &str, otherwise: i64) -> i64 {
    entry[key].as_str().and_then(|v| v.parse().ok()).unwrap_or(otherwise)
}

pub fn logs(params: &Value) -> R {
    let mut args: Vec<String> = ["journalctl", "--no-pager", "-q", "-o", "json"].map(String::from).to_vec();
    if params.get("boot").is_none() || flag(params, "boot") {
        args.push("-b".into());
    }
    if flag(params, "kernel") {
        args.push("-k".into());
    }
    let priority = s(params, "priority");
    if ["0", "1", "2", "3", "4", "5", "6"].contains(&priority.as_str()) {
        args.extend(["-p".into(), priority]);
    }
    let unit = s(params, "unit");
    if !unit.is_empty() {
        args.extend(["-u".into(), crate::manage::valid_unit(&unit)?]);
    }
    let query = s(params, "query").to_lowercase();
    args.extend(["-n".into(), if query.is_empty() { "300" } else { "3000" }.into()]);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let done = run(&args, 40)?;
    let mut rows = Vec::new();
    for line in done.out.lines() {
        let Ok(e) = serde_json::from_str::<Value>(line) else { continue };
        let message = journal_text(&e["MESSAGE"]);
        let source = e["SYSLOG_IDENTIFIER"].as_str().or(e["_COMM"].as_str()).unwrap_or("kernel");
        if !query.is_empty() && !format!("{message} {source}").to_lowercase().contains(&query) {
            continue;
        }
        rows.push(json!({"t": field_number(&e, "__REALTIME_TIMESTAMP", 0) / 1000,
                         "p": field_number(&e, "PRIORITY", 6), "s": source, "m": head(&message, 600)}));
    }
    let skip = rows.len().saturating_sub(300);
    Ok(Value::Array(rows.split_off(skip)))
}

// -- battery history ----------------------------------------------------------

/// upower already records charge and draw; this reads its files.
fn upower_history(prefix: &str, since: f64) -> Vec<(f64, f64, String)> {
    let mut rows = Vec::new();
    for name in list("/var/lib/upower") {
        if !name.starts_with(prefix) || name.contains("generic") {
            continue;
        }
        for line in text(format!("/var/lib/upower/{name}")).lines() {
            let mut f = line.split_whitespace();
            let (Some(t), Some(v), Some(state)) = (f.next(), f.next(), f.next()) else { continue };
            let (Ok(t), Ok(v)) = (t.parse::<f64>(), v.parse::<f64>()) else { continue };
            if t >= since && state != "unknown" {
                rows.push((t, v, state.to_string()));
            }
        }
    }
    rows.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    rows
}

/// At most `limit` rows, evenly spread, the newest one always kept.
pub fn thin<T: Clone>(rows: Vec<T>, limit: usize) -> Vec<T> {
    if rows.len() <= limit || limit < 2 {
        return rows;
    }
    (0..limit).map(|i| rows[i * (rows.len() - 1) / (limit - 1)].clone()).collect()
}

fn power_policy() -> Value {
    let mut policy = Map::new();
    let mut files = vec!["/etc/UPower/UPower.conf".to_string()];
    // only *.conf counts: the directory also holds a README full of example values
    files.extend(list("/etc/UPower/UPower.conf.d").iter().filter(|n| n.ends_with(".conf")).map(|n| format!("/etc/UPower/UPower.conf.d/{n}")));
    for file in files {
        for line in text(file).lines() {
            if let Some((key, value)) = line.split_once('=') {
                if ["PercentageLow", "PercentageCritical", "PercentageAction", "CriticalPowerAction"].contains(&key) {
                    policy.insert(key.into(), json!(value.trim()));
                }
            }
        }
    }
    Value::Object(policy)
}

/// The latest time on the battery: since the cable was pulled, or, on the cable now, the stretch before it. The rows are
/// upower's (time, per cent, state), the oldest first. Only the charger ends a stretch: upower also writes "unknown" rows,
/// after a start or a wake. "whole" is false when the records begin in the middle of it
fn on_battery(rows: &[(f64, f64, String)]) -> Value {
    let charger = |r: &(f64, f64, String)| matches!(r.2.as_str(), "charging" | "fully-charged" | "pending-charge");
    let Some(last) = rows.iter().rposition(|r| r.2 == "discharging") else { return Value::Null };
    let (mut first, mut whole) = (last, false);
    for i in (0..last).rev() {
        let r = &rows[i];
        if charger(r) {
            whole = true;
            break;
        }
        if r.2 == "discharging" {
            // fuller later than before with no charger on record: it was charged while switched off
            if rows[first].1 > r.1 + 5.0 {
                whole = true;
                break;
            }
            first = i;
        }
    }
    let ended = rows[last + 1..].iter().find(|r| charger(r));
    json!({"start": rows[first].0, "from": rows[first].1, "whole": whole, "end": ended.map(|r| r.0), "to": ended.map(|_| rows[last].1)})
}

/// What phone-power (see power/ in this repository) has noted about where the charge went. Null without it
fn power_report(hours: f64, since: Option<f64>) -> Value {
    const PROGRAM: &str = "/usr/local/bin/phone-power";
    if !std::path::Path::new(PROGRAM).is_file() {
        return Value::Null;
    }
    let (hours, since) = (format!("{hours}"), since.map_or(String::new(), |t| format!("{t}")));
    run(&[PROGRAM, "report", &hours, &since], 20).ok().and_then(|o| serde_json::from_str(o.out.trim()).ok()).unwrap_or(Value::Null)
}

pub fn battery_history(params: &Value) -> R {
    let hours: f64 = s(params, "hours").parse().unwrap_or(24.0f64).clamp(1.0, 168.0);
    let since = now() - hours * 3600.0;
    let out = |rows: Vec<(f64, f64, String)>| thin(rows, 240).into_iter().map(|r| json!([r.0, r.1, r.2])).collect::<Vec<_>>();
    // the whole record, whatever range is shown: the cable may have been pulled before it
    let all = upower_history("history-charge-", 0.0);
    let stretch = on_battery(&all);
    let power = power_report(hours, stretch["start"].as_f64());
    let charge = all.into_iter().filter(|r| r.0 >= since).collect();
    let rate = upower_history("history-rate-", since);
    Ok(json!({"hours": hours, "now": now(), "charge": out(charge), "rate": out(rate), "policy": power_policy(), "stretch": stretch, "power": power}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_process_is_known_by_its_service() {
        assert_eq!(unit_of("0::/system.slice/rmtfs.service\n"), "rmtfs.service");
        assert_eq!(unit_of("0::/user.slice/user-10000.slice/session-5.scope\n"), "");
        assert!(re(crate::manage::PROTECTED_UNITS).is_match(&unit_of("0::/system.slice/wpa_supplicant.service\n")));
    }

    #[test]
    fn without_systemctl_nothing_has_failed() {
        assert_eq!(failed_by("/no/such/systemctl"), Ok(json!([])));
    }

    #[test]
    fn the_time_on_the_battery_is_found_in_the_whole_record() {
        let rows = |states: &[&str]| states.iter().enumerate().map(|(i, s)| (i as f64 * 100.0, 90.0 - i as f64, s.to_string())).collect::<Vec<_>>();
        let now = on_battery(&rows(&["discharging", "charging", "discharging", "discharging"]));
        assert_eq!(now, json!({"start": 200.0, "from": 88.0, "whole": true, "end": null, "to": null}));
        let before = on_battery(&rows(&["discharging", "discharging", "charging", "fully-charged"]));
        assert_eq!(before, json!({"start": 0.0, "from": 90.0, "whole": false, "end": 200.0, "to": 89.0}));
        assert_eq!(on_battery(&rows(&["charging"])), Value::Null);
        // an "unknown" row, with its nought for a charge, neither ends the stretch nor begins it
        let mut with_gap = rows(&["charging", "unknown", "discharging", "unknown", "discharging"]);
        (with_gap[1].1, with_gap[3].1) = (0.0, 0.0);
        assert_eq!(on_battery(&with_gap), json!({"start": 200.0, "from": 88.0, "whole": true, "end": null, "to": null}));
        // charged while switched off: the charge went up with nothing on record
        let mut topped = rows(&["discharging", "discharging", "discharging"]);
        topped[2].1 = 99.0;
        assert_eq!(on_battery(&topped)["start"], 200.0);
    }

    #[test]
    fn thinning_keeps_both_ends() {
        let rows: Vec<u32> = (0..1000).collect();
        let out = thin(rows, 240);
        assert_eq!((out.len(), out[0], out[239]), (240, 0, 999));
        assert_eq!(thin(vec![1, 2, 3], 240), vec![1, 2, 3]);
    }
}
