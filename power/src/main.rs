//! phone-power: what the battery went on. The gauge measures the phone as a whole; this notes once a minute what the phone
//! was doing meanwhile, so that the two can be put side by side. It cannot measure one program or one part by itself.
//!
//!   phone-power record                  one line a minute into the log, until stopped
//!   phone-power report HOURS [SINCE]    the last HOURS as JSON for the panel; SINCE (unix seconds): when the cable was pulled
//!
//! A sleeping phone runs nothing, this program included: the first line after a sleep covers the whole of it, with the charge
//! the gauge lost meanwhile. PHONE_POWER_ROOT puts another folder in place of "/", for the tests.
use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const LOG: &str = "var/lib/phone-power/log";
const EVERY: u64 = 60;
/// The log is halved when it grows past this; what is left is well over the week the panel can show
const MOST: u64 = 8 << 20;

extern "C" {
    fn clock_gettime(clock: i32, time: *mut [i64; 2]) -> i32;
}
fn clock(id: i32) -> f64 {
    let mut t = [0i64; 2];
    unsafe { clock_gettime(id, &mut t) };
    t[0] as f64 + t[1] as f64 / 1e9
}
const MONOTONIC: i32 = 1; // stands still in sleep
const BOOTTIME: i32 = 7; // does not

fn now() -> u64 { SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()) }
fn text(path: PathBuf) -> String { fs::read_to_string(path).unwrap_or_default().trim().to_owned() }
/// The first word of the file as a number: the kernel writes some of them with a unit, "1000 ms"
fn number(path: PathBuf) -> i64 { text(path).split_whitespace().next().and_then(|n| n.parse().ok()).unwrap_or(0) }
fn entries(dir: &Path) -> Vec<PathBuf> {
    let mut all: Vec<PathBuf> = fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).collect();
    all.sort();
    all
}
fn name(path: &Path) -> String { path.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned()) }

#[derive(Default, Clone)]
struct Sample {
    at: u64,
    boot: f64,
    asleep: f64,
    charge: i64,
    current: i64,
    percent: i64,
    charger: bool,
    camera_ms: i64,
    lamp: bool,
    bytes: i64,
    performance: bool,
    on: String,
    cpu_us: i64,
    /// of that, what the services and sessions used; theirs stays counted here after they end
    slices_us: i64,
    /// by cgroup: who it is, and the processor time used so far
    units: BTreeMap<String, (String, i64)>,
}

fn usage(cgroup: &Path) -> Option<i64> {
    fs::read_to_string(cgroup.join("cpu.stat")).ok()?.lines().find_map(|l| l.strip_prefix("usage_usec ")?.parse().ok())
}

/// What to call a cgroup. A session says nothing by its number, so its processes are asked
fn label(root: &Path, cgroup: &Path) -> String {
    let n = name(cgroup);
    if let Some(service) = n.strip_suffix(".service") { return service.to_owned() }
    if n == "init.scope" { return "systemd".into() }
    let pids = text(cgroup.join("cgroup.procs"));
    let lines: Vec<String> = pids.lines()
        .map(|p| fs::read(root.join(format!("proc/{p}/cmdline"))).map(|c| String::from_utf8_lossy(&c).replace('\0', " ")).unwrap_or_default())
        .collect();
    for (mark, who) in [("pp-agent", "panel"), ("sxmo", "shell"), ("sshd", "ssh")] {
        if lines.iter().any(|l| l.contains(mark)) { return who.into() }
    }
    lines.iter().find_map(|l| l.split_whitespace().next()?.rsplit('/').next().map(str::to_owned)).unwrap_or(n)
}

fn walk(root: &Path, cgroup: &Path, into: &mut BTreeMap<String, (String, i64)>) {
    let below: Vec<PathBuf> = entries(cgroup).into_iter().filter(|p| p.join("cpu.stat").exists()).collect();
    if below.is_empty() {
        if let Some(us) = usage(cgroup) { into.insert(cgroup.to_string_lossy().into_owned(), (label(root, cgroup), us)); }
    }
    for child in below { walk(root, &child, into) }
}

/// The four switches of phone-parts that are on now, as "usb,nfc"
fn switched_on(status: &str) -> String {
    status.lines().filter_map(|l| {
        let mut f = l.split_whitespace();
        let (part, _, state) = (f.next()?, f.next()?, f.next()?);
        (state == "on").then_some(part)
    }).collect::<Vec<_>>().join(",")
}

/// What a program says, if it is done in time: a hung one must not stop the record
fn ask(program: &Path, arguments: &[&str], seconds: u64) -> Option<String> {
    let mut child = Command::new(program).args(arguments).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    for _ in 0..seconds * 20 {
        if child.try_wait().ok()?.is_some() {
            let mut out = String::new();
            child.stdout.take()?.read_to_string(&mut out).ok()?;
            return Some(out);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    let _ = child.wait();
    None
}

fn sample(root: &Path) -> Sample {
    let mut s = Sample { at: now(), boot: clock(BOOTTIME), asleep: clock(BOOTTIME) - clock(MONOTONIC), ..Default::default() };
    for supply in entries(&root.join("sys/class/power_supply")) {
        if text(supply.join("type")) == "Battery" {
            (s.charge, s.current, s.percent) = (number(supply.join("charge_now")), number(supply.join("current_now")), number(supply.join("capacity")));
        } else if number(supply.join("online")) == 1 {
            s.charger = true;
        }
    }
    // the camera's power domain counts its own time, so a picture between two looks is not missed
    for domain in entries(&root.join("sys/kernel/debug/pm_genpd")) {
        if name(&domain).starts_with("titan") { s.camera_ms += number(domain.join("active_time")); }
    }
    s.lamp = entries(&root.join("sys/class/leds")).iter().any(|l| (name(l).contains("flash") || name(l).contains("torch")) && number(l.join("brightness")) > 0);
    for net in entries(&root.join("sys/class/net")) {
        if ["wlan", "wwan", "qmapmux"].iter().any(|p| name(&net).starts_with(p)) {
            s.bytes += number(net.join("statistics/rx_bytes")) + number(net.join("statistics/tx_bytes"));
        }
    }
    s.performance = text(root.join("etc/phone-mode/mode")).starts_with("performance");
    if let Some(out) = ask(&root.join("usr/local/bin/phone-parts"), &["status"], 10) { s.on = switched_on(&out); }
    let cgroups = root.join("sys/fs/cgroup");
    s.cpu_us = usage(&cgroups).unwrap_or(0);
    for top in ["init.scope", "system.slice", "user.slice"] {
        let dir = cgroups.join(top);
        if dir.exists() { walk(root, &dir, &mut s.units) }
        if top != "init.scope" { s.slices_us += usage(&dir).unwrap_or(0); }
    }
    s
}

/// A name that can stand in a line of the log. Each photo of the panel has a unit of its own: here they are one
fn plain(name: &str) -> String {
    let name = if name.starts_with("phone-panel-photo") { "phone-panel-photo" } else { name };
    name.chars().map(|c| if c.is_whitespace() || ";:=\"\\".contains(c) { '_' } else { c }).take(40).collect()
}

/// "1min 37.280s" as microseconds, the way systemd writes a length of time
fn timespan(text: &str) -> Option<i64> {
    let mut all = 0.0;
    for part in text.split_whitespace() {
        let at = part.find(|c: char| !c.is_ascii_digit() && c != '.')?;
        let unit = match &part[at..] { "us" => 1.0, "ms" => 1e3, "s" => 1e6, "min" => 6e7, "h" => 3.6e9, "d" => 8.64e10, _ => return None };
        all += part[..at].parse::<f64>().ok()? * unit;
    }
    Some(all as i64)
}

/// What systemd wrote about units as they ended: "NAME: Consumed 1min 37.280s CPU time over ..."
fn consumed(journal: &str) -> Vec<(String, i64)> {
    journal.lines().filter_map(|line| {
        let (unit, rest) = line.split_once(": Consumed ")?;
        let us = timespan(rest.split_once(" CPU time")?.0)?;
        (unit.ends_with(".service") || unit.ends_with(".scope")).then(|| (unit.to_owned(), us))
    }).collect()
}

/// Time used by services and sessions that have ended since the last look: counted in their slices, under no name
fn unnamed(before: &Sample, after: &Sample) -> i64 {
    let named: i64 = after.units.iter().filter(|(cgroup, _)| cgroup.contains("/system.slice") || cgroup.contains("/user.slice"))
        .map(|(cgroup, (_, us))| since(before, cgroup, *us)).sum();
    (after.slices_us - before.slices_us - named).max(0)
}

/// What a unit used since the last look. A counter lower than before belongs to a unit started anew, as does one not seen before
fn since(before: &Sample, cgroup: &str, us: i64) -> i64 {
    let was = before.units.get(cgroup).map_or(0, |u| u.1);
    if us >= was { us - was } else { us }
}

/// What happened between two looks, as a line of the log
fn line(before: &Sample, after: &Sample, ended: &[(String, i64)]) -> String {
    let mut used: BTreeMap<String, i64> = BTreeMap::new();
    for (cgroup, (who, us)) in &after.units {
        *used.entry(plain(who)).or_default() += since(before, cgroup, *us);
    }
    // of a unit that has ended, what it used after the last look; never more than the slices can account for
    let mut left = unnamed(before, after);
    for (unit, total) in ended {
        let seen = before.units.iter().find(|(cgroup, _)| cgroup.ends_with(&format!("/{unit}")) && !after.units.contains_key(*cgroup));
        let who = match seen {
            Some((_, (who, _))) => who.clone(),
            // on a phone with no screen a session is someone logged in
            None if unit.ends_with(".scope") => "ssh".into(),
            None => unit.trim_end_matches(".service").into(),
        };
        let us = (total - seen.map_or(0, |(_, u)| u.1)).clamp(0, left);
        left -= us;
        *used.entry(plain(&who)).or_default() += us;
    }
    let units: Vec<String> = used.iter().filter(|(_, us)| **us >= 100_000).map(|(n, us)| format!("{n}:{:.1}", *us as f64 / 1e6)).collect();
    format!(
        "t={} s={:.0} z={:.0} d={} i={} p={} ch={} cam={:.0} lamp={} kb={} perf={} on={} cpu={:.1} u={}",
        after.at,
        (after.boot - before.boot).max(0.0),
        (after.asleep - before.asleep).max(0.0),
        after.charge - before.charge,
        after.current,
        after.percent,
        u8::from(before.charger || after.charger),
        (after.camera_ms - before.camera_ms).max(0) as f64 / 1000.0,
        u8::from(before.lamp || after.lamp),
        (after.bytes - before.bytes).max(0) / 1024,
        u8::from(after.performance),
        after.on,
        (after.cpu_us - before.cpu_us).max(0) as f64 / 1e6,
        units.join(";"),
    )
}

fn append(log: &Path, line: &str) -> std::io::Result<()> {
    if let Some(dir) = log.parent() { fs::create_dir_all(dir)?; }
    if fs::metadata(log).is_ok_and(|m| m.len() > MOST) {
        let all = fs::read_to_string(log)?;
        let half = all[all.len() / 2..].find('\n').map_or(all.len(), |i| all.len() / 2 + i + 1);
        let new = log.with_extension("new");
        fs::write(&new, &all[half..])?;
        fs::rename(new, log)?;
    }
    writeln!(fs::OpenOptions::new().create(true).append(true).open(log)?, "{line}")
}

#[derive(Default)]
struct Record { t: f64, s: f64, z: f64, d: f64, charger: bool, cam: f64, lamp: bool, kb: f64, perf: bool, on: String, cpu: f64, units: Vec<(String, f64)> }

fn read_record(line: &str) -> Option<Record> {
    let mut r = Record::default();
    for field in line.split(' ') {
        let (key, value) = field.split_once('=')?;
        let n = || value.parse::<f64>().ok();
        match key {
            "t" => r.t = n()?,
            "s" => r.s = n()?,
            "z" => r.z = n()?,
            "d" => r.d = n()?,
            "ch" => r.charger = value == "1",
            "cam" => r.cam = n()?,
            "lamp" => r.lamp = value == "1",
            "kb" => r.kb = n()?,
            "perf" => r.perf = value == "1",
            "on" => r.on = value.to_owned(),
            "cpu" => r.cpu = n()?,
            "u" => r.units = value.split(';').filter_map(|u| u.split_once(':')).filter_map(|(n, s)| Some((n.to_owned(), s.parse().ok()?))).collect(),
            _ => {}
        }
    }
    (r.t > 0.0 && r.s > 0.0).then_some(r)
}

/// Charge that left the battery in this line, mAh; nothing is known while the charger feeds the phone. The gauge can step
/// back by one: that is kept with its sign here and only a sum of lines is held to zero or more
fn spent(r: &Record) -> f64 { if r.charger { 0.0 } else { -r.d / 1000.0 } }

/// What a line was mostly about. One name only, so that the parts add up to the whole
fn kind(r: &Record) -> usize {
    let awake = (r.s - r.z).max(1.0);
    if r.z / r.s > 0.9 { 0 } else if r.cam >= 5.0 { 1 } else if r.perf { 2 } else if r.cpu / awake > 0.15 { 3 } else { 4 }
}
const KINDS: [&str; 5] = ["asleep", "camera", "performance", "busy", "quiet"];

#[derive(Default, Clone)]
struct Bucket { secs: f64, asleep: f64, battery: f64, mah: f64, cam: f64, lamp: bool, kb: f64, perf: f64, usb: bool, cpu: f64, units: BTreeMap<String, f64> }

fn quoted(s: &str) -> String { format!("\"{}\"", s.chars().filter(|c| !c.is_control()).collect::<String>().replace('\\', "\\\\").replace('"', "\\\"")) }

fn report(log: &str, now: f64, hours: f64, since: Option<f64>) -> String {
    let from = now - hours * 3600.0;
    // buckets no shorter than five minutes: the gauge counts in whole mAh
    let width = ((hours * 3600.0 / 180.0 / 60.0).ceil() * 60.0).max(300.0);
    let records: Vec<Record> = log.lines().filter_map(read_record).collect();
    let mut buckets = vec![Bucket::default(); (hours * 3600.0 / width).ceil() as usize];
    let mut programs: BTreeMap<String, f64> = BTreeMap::new();
    let mut split = [(0.0, 0.0); 5];
    for r in records.iter().filter(|r| r.t > from) {
        // a line covers the time before its stamp; a long sleep is spread over all the buckets it lasted
        let start = r.t - r.s;
        let first = (((start.max(from) - from) / width) as usize).min(buckets.len() - 1);
        for (i, b) in buckets.iter_mut().enumerate().skip(first) {
            let (a, z) = (from + i as f64 * width, from + (i + 1) as f64 * width);
            if a >= r.t { break }
            let share = (r.t.min(z) - start.max(a)).max(0.0) / r.s;
            if share <= 0.0 { continue }
            b.secs += r.s * share;
            b.asleep += r.z * share;
            if !r.charger { b.battery += r.s * share; b.mah += spent(r) * share; }
            b.cam += r.cam * share;
            b.lamp |= r.lamp;
            b.kb += r.kb * share;
            if r.perf { b.perf += r.s * share; }
            b.usb |= r.on.split(',').any(|p| p == "usb");
            b.cpu += r.cpu * share;
            for (unit, secs) in &r.units { *b.units.entry(unit.clone()).or_default() += secs * share; }
        }
        let inside = ((r.t - start.max(from)) / r.s).clamp(0.0, 1.0);
        for (unit, secs) in &r.units { *programs.entry(unit.clone()).or_default() += secs * inside; }
        if !r.charger {
            let k = kind(r);
            split[k].0 += r.s * inside;
            split[k].1 += spent(r) * inside;
        }
    }
    let mut ranked: Vec<(String, f64)> = programs.into_iter().collect();
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
    let total_cpu: f64 = buckets.iter().map(|b| b.cpu).sum();
    let named: f64 = ranked.iter().take(12).map(|p| p.1).sum();
    let top: Vec<&str> = ranked.iter().take(5).map(|p| p.0.as_str()).collect();
    let rows: Vec<String> = buckets.iter().enumerate().filter(|(_, b)| b.secs > 0.0).map(|(i, b)| {
        let ma = if b.battery > 60.0 && b.battery >= b.secs * 0.5 { format!("{:.0}", b.mah.max(0.0) * 3600.0 / b.battery) } else { "null".into() };
        let units: Vec<String> = top.iter().filter_map(|u| b.units.get(*u).filter(|s| **s >= 0.05).map(|s| format!("{}:{s:.1}", quoted(u)))).collect();
        format!(
            "{{\"t\":{:.0},\"s\":{:.0},\"z\":{:.0},\"battery\":{:.0},\"ma\":{ma},\"cam\":{:.0},\"lamp\":{},\"kb\":{:.0},\"perf\":{:.0},\"usb\":{},\"cpu\":{:.1},\"u\":{{{}}}}}",
            from + i as f64 * width, b.secs, b.asleep, b.battery, b.cam, b.lamp, b.kb, b.perf, b.usb, b.cpu, units.join(",")
        )
    }).collect();
    let programs: Vec<String> = ranked.iter().take(12).map(|(n, s)| format!("[{},{s:.0}]", quoted(n))).collect();
    let split: Vec<String> = KINDS.iter().zip(split).map(|(k, (s, mah))| format!("[{},{s:.0},{:.1}]", quoted(k), mah.max(0.0))).collect();
    let session = since.map_or("null".to_owned(), |since| {
        let (mut s, mut z) = (0.0, 0.0);
        for r in records.iter().filter(|r| r.t > since && !r.charger) {
            let inside = ((r.t - (r.t - r.s).max(since)) / r.s).clamp(0.0, 1.0);
            (s, z) = (s + r.s * inside, z + r.z * inside);
        }
        format!("{{\"recorded\":{s:.0},\"asleep\":{z:.0}}}")
    });
    format!(
        "{{\"first\":{},\"from\":{from:.0},\"width\":{width:.0},\"buckets\":[{}],\"top\":[{}],\"programs\":[{}],\"rest_cpu\":{:.0},\"split\":[{}],\"session\":{session}}}",
        records.first().map_or("null".to_owned(), |r| format!("{:.0}", r.t - r.s)),
        rows.join(","),
        top.iter().map(|t| quoted(t)).collect::<Vec<_>>().join(","),
        programs.join(","),
        (total_cpu - named).max(0.0),
        split.join(","),
    )
}

fn main() {
    let root = PathBuf::from(std::env::var("PHONE_POWER_ROOT").unwrap_or_else(|_| "/".into()));
    let log = root.join(LOG);
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("record") => {
            let mut before = sample(&root);
            loop {
                // this sleep does not run while the phone sleeps, so a wake is followed by a line within a minute
                std::thread::sleep(Duration::from_secs(EVERY));
                let after = sample(&root);
                // the journal is read only when something sizeable has ended
                let journal = if unnamed(&before, &after) < 2_000_000 { None } else {
                    let from = format!("--since=@{}", before.at);
                    ask(&root.join("usr/bin/journalctl"), &["--no-pager", "--quiet", "-o", "cat", &from, "_PID=1"], 10)
                };
                if let Err(e) = append(&log, &line(&before, &after, &consumed(&journal.unwrap_or_default()))) { println!("cannot write the log: {e}") }
                before = after;
            }
        }
        Some("report") => {
            let hours = args.get(1).and_then(|h| h.parse().ok()).unwrap_or(24.0f64).clamp(1.0, 168.0);
            let since = args.get(2).and_then(|s| s.parse().ok());
            println!("{}", report(&fs::read_to_string(&log).unwrap_or_default(), now() as f64, hours, since));
        }
        _ => {
            eprintln!("usage: phone-power record | report HOURS [SINCE]");
            std::process::exit(2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(root: &Path, path: &str, value: &str) {
        let p = root.join(path);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, value).unwrap();
    }
    fn fake(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("phone-power-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        put(&root, "sys/class/power_supply/gauge/type", "Battery\n");
        put(&root, "sys/class/power_supply/gauge/charge_now", "3000000\n");
        put(&root, "sys/class/power_supply/gauge/capacity", "80\n");
        put(&root, "sys/class/power_supply/usb/type", "USB\n");
        put(&root, "sys/class/power_supply/usb/online", "0\n");
        put(&root, "sys/kernel/debug/pm_genpd/titan_top_gdsc/active_time", "1000 ms\n");
        put(&root, "sys/fs/cgroup/cpu.stat", "usage_usec 1000000\n");
        put(&root, "sys/fs/cgroup/system.slice/cpu.stat", "usage_usec 500000\n");
        put(&root, "sys/fs/cgroup/system.slice/phone-buttons.service/cpu.stat", "usage_usec 200000\n");
        put(&root, "sys/fs/cgroup/user.slice/cpu.stat", "usage_usec 100000\n");
        put(&root, "sys/fs/cgroup/user.slice/session-5.scope/cpu.stat", "usage_usec 100000\n");
        put(&root, "sys/fs/cgroup/user.slice/session-5.scope/cgroup.procs", "77\n");
        put(&root, "proc/77/cmdline", "/home/user/.cache/phone-panel/pp-agent.abc\0");
        root
    }

    #[test]
    fn a_line_names_who_used_the_processor() {
        let root = fake("line");
        let before = sample(&root);
        put(&root, "sys/fs/cgroup/cpu.stat", "usage_usec 31000000\n");
        put(&root, "sys/fs/cgroup/system.slice/phone-buttons.service/cpu.stat", "usage_usec 25200000\n");
        put(&root, "sys/fs/cgroup/user.slice/session-5.scope/cpu.stat", "usage_usec 2100000\n");
        put(&root, "sys/class/power_supply/gauge/charge_now", "2999000\n");
        put(&root, "sys/kernel/debug/pm_genpd/titan_top_gdsc/active_time", "31000 ms\n");
        let after = sample(&root);
        let text = line(&before, &after, &[]);
        assert!(text.contains(" d=-1000 ") && text.contains(" ch=0 ") && text.contains(" cpu=30.0 ") && text.contains(" cam=30 "), "{text}");
        assert!(text.ends_with(" u=panel:2.0;phone-buttons:25.0"), "{text}");
        let r = read_record(&line(&Sample { boot: before.boot - 60.0, ..before }, &after, &[])).unwrap();
        assert_eq!((spent(&r), r.units.len()), (1.0, 2));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_unit_started_anew_counts_from_zero() {
        let unit = |us| BTreeMap::from([("a".to_owned(), ("x".to_owned(), us))]);
        let before = Sample { units: unit(9_000_000), ..Default::default() };
        let after = Sample { boot: 60.0, units: unit(3_000_000), ..Default::default() };
        assert!(line(&before, &after, &[]).ends_with(" u=x:3.0"));
    }

    #[test]
    fn a_unit_that_ended_is_named_from_the_journal() {
        let unit = |name: &str, who: &str, us| (format!("/sys/fs/cgroup/system.slice/{name}"), (who.to_owned(), us));
        let before = Sample { slices_us: 20_000_000, units: BTreeMap::from([unit("phone-panel-photo-3.service", "phone-panel-photo-3", 10_700_000)]), ..Default::default() };
        let after = Sample { boot: 60.0, slices_us: 110_000_000, ..Default::default() };
        let journal = "Started x.\nphone-panel-photo-3.service: Consumed 1min 37.280s CPU time over 1min 1.861s wall clock time, 888.3M memory peak.\n\
                       session-c9.scope: Consumed 450ms CPU time.\n";
        assert!(line(&before, &after, &consumed(journal)).ends_with(" u=phone-panel-photo:86.6;ssh:0.5"), "{}", line(&before, &after, &consumed(journal)));
        // no more is given out than the slices hold
        let small = Sample { boot: 60.0, slices_us: 25_000_000, ..Default::default() };
        assert!(line(&before, &small, &consumed(journal)).ends_with(" u=phone-panel-photo:5.0"));
    }

    #[test]
    fn a_long_sleep_is_spread_over_its_time_and_counted_as_sleep() {
        let now = 1_000_000.0;
        let log = format!("t={} s=3600 z=3540 d=-20000 i=0 p=80 ch=0 cam=0 lamp=0 kb=10 perf=0 on= cpu=2.0 u=a:1.0\n\
                           t={now} s=60 z=0 d=-2000 i=0 p=79 ch=0 cam=30 lamp=1 kb=5 perf=0 on=usb cpu=40.0 u=cam:38.0;a:0.5\n", now - 60.0);
        let out = report(&log, now, 6.0, Some(now - 1860.0));
        assert!(out.contains("[\"asleep\",3600,20.0]") && out.contains("[\"camera\",60,2.0]"), "{out}");
        assert!(out.contains("\"top\":[\"cam\",\"a\"]"), "{out}");
        // half an hour of the sleep and the last minute lie after the cable was pulled
        assert!(out.contains("\"session\":{\"recorded\":1860,\"asleep\":1770}"), "{out}");
        assert!(out.matches("\"ma\":20").count() >= 10, "{out}");
        assert_eq!(out.matches('{').count(), out.matches('}').count());
    }

    #[test]
    fn nothing_is_said_about_the_draw_on_a_charger() {
        let now = 1_000_000.0;
        let out = report(&format!("t={now} s=600 z=0 d=50000 i=1 p=50 ch=1 cam=0 lamp=0 kb=0 perf=0 on= cpu=1.0 u=\n"), now, 6.0, None);
        assert!(out.contains("\"ma\":null") && out.contains("[\"quiet\",0,0.0]") && out.contains("\"session\":null"), "{out}");
    }

    #[test]
    fn a_step_back_of_the_gauge_is_not_charge_spent_twice() {
        let now = 1_000_000.0;
        let line = |t: f64, d: i64| format!("t={t} s=60 z=0 d={d} i=0 p=50 ch=0 cam=0 lamp=0 kb=0 perf=0 on= cpu=1.0 u=\n");
        let log = [(240.0, -2000), (180.0, 1000), (120.0, -2000)].map(|(ago, d)| line(now - ago, d)).concat();
        assert!(report(&log, now, 6.0, None).contains("[\"quiet\",180,3.0]"), "{}", report(&log, now, 6.0, None));
    }

    #[test]
    fn a_program_that_hangs_is_given_up() {
        assert_eq!(ask(Path::new("/bin/sleep"), &["20"], 1), None);
        assert_eq!(ask(Path::new("/bin/echo"), &["yes"], 5).as_deref(), Some("yes\n"));
    }

    #[test]
    fn switches_are_read_by_what_they_are_now() {
        assert_eq!(switched_on("usb off on start\ntouch off off\nbluetooth on on\nnfc off off\n"), "usb,bluetooth");
    }
}
