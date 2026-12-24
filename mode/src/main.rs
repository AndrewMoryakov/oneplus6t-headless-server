//! phone-mode: three power modes of the phone. A command that does its work and leaves, nothing runs all the time.
//!   status                  "CHOSEN APPLIED", and "anyway" after them if performance was chosen without a charger too
//!   set MODE [anyway]       keep the choice and apply it
//!   apply [MODE [anyway]]   apply without keeping (the kept one by default); "anyway": performance without a charger
//!   slider                  where the slider on the side stands
//!   load THREADS MILLIONS   a fixed amount of work, to measure with
//! MODE is economical, balanced or performance.
//! Balanced is not a list of values: it is what the phone had before another mode was applied, so after a start it writes
//! nothing at all. No mode raises a top frequency above that, so no mode can draw a higher peak than balanced.
//! Performance holds only while a charger gives enough, a udev rule applies the choice again when that changes. Chosen with
//! "anyway" it holds on the battery as well.
//! For tests PHONE_MODE_ROOT is put before every path and PHONE_MODE_IW names a script that stands for iw.
use std::collections::BTreeMap;
use std::os::fd::AsRawFd;
use std::process::Command;

const MODES: [&str; 3] = ["economical", "balanced", "performance"];
// Economical: chosen, not yet measured. Little cores at three quarters, big ones at half, the graphics chip at three quarters
const LITTLE_MAX: u64 = 1_324_800;
const BIG_MAX: u64 = 1_363_200;
const GPU_MAX: u64 = 520_000_000;
/// The boost real-time threads get by themselves. The kernel's 1024 runs the top frequency for every one of them
const RT_BOOST: &str = "128";
/// A computer's USB port gives half an ampere: the battery would still pay for a heavy load
const ENOUGH: u64 = 1_000_000;

const CPU: &str = "/sys/devices/system/cpu/cpufreq";
const DEVFREQ: &str = "/sys/class/devfreq";
const RT: &str = "/proc/sys/kernel/sched_util_clamp_min_rt_default";
const KEPT: &str = "/etc/phone-mode/mode";
const RUN: &str = "/run/phone-mode";
/// Wi-Fi power saving is not a file, it goes through iw
const WIFI: &str = "wifi";

extern "C" {
    fn flock(fd: i32, how: i32) -> i32;
    fn ioctl(fd: i32, request: i32, ...) -> i32;
}

type Values = BTreeMap<String, String>;
struct Phone { root: String, iw: Vec<String> }

impl Phone {
    fn at(&self, path: &str) -> String { format!("{}{path}", self.root) }
    fn read(&self, path: &str) -> Option<String> { std::fs::read_to_string(self.at(path)).ok().map(|t| t.trim().to_owned()) }
    fn number(&self, path: &str) -> Option<u64> { self.read(path)?.parse().ok() }
    fn list(&self, dir: &str) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.at(dir)).into_iter().flatten().flatten().filter_map(|e| e.file_name().into_string().ok()).collect();
        names.sort();
        names
    }
    /// A whole new file or the old one
    fn keep(&self, path: &str, text: &str) -> Result<(), String> {
        let (full, new) = (self.at(path), self.at(&format!("{path}.new")));
        std::fs::create_dir_all(std::path::Path::new(&full).parent().unwrap()).and_then(|_| std::fs::write(&new, text)).and_then(|_| std::fs::rename(&new, &full)).map_err(|e| format!("{path}: {e}"))
    }
    fn iw(&self, args: &[&str]) -> Option<String> {
        let o = Command::new(&self.iw[0]).args(&self.iw[1..]).args(["dev", "wlan0"]).args(args).output().ok()?;
        o.status.success().then(|| String::from_utf8_lossy(&o.stdout).into_owned())
    }
    fn get(&self, key: &str) -> Option<String> {
        if key != WIFI { return self.read(key) }
        let answer = self.iw(&["get", "power_save"])?;
        ["on", "off"].into_iter().find(|s| answer.trim().ends_with(s)).map(str::to_owned)
    }
    fn set(&self, key: &str, value: &str) -> Result<(), String> {
        if self.get(key).as_deref() == Some(value) { return Ok(()) }
        if key == WIFI { return self.iw(&["set", "power_save", value]).map(|_| ()).ok_or_else(|| "iw could not set the power saving".into()) }
        std::fs::write(self.at(key), value).map_err(|e| format!("{key}: {e}"))
    }
    /// Is the kernel holding this device back because it is warm? Its maximum then reads lower than what was set
    fn throttled(&self, name: &str) -> bool {
        self.list("/sys/class/thermal").iter().filter(|n| n.starts_with("cooling_device")).any(|n| {
            self.read(&format!("/sys/class/thermal/{n}/type")).as_deref() == Some(name) && self.number(&format!("/sys/class/thermal/{n}/cur_state")).is_some_and(|s| s > 0)
        })
    }
    /// The processor's groups of cores, the little one first
    fn policies(&self) -> Vec<String> {
        let mut p: Vec<String> = self.list(CPU).into_iter().filter(|n| n.starts_with("policy")).collect();
        p.sort_by_key(|n| n[6..].parse::<u32>().unwrap_or(0));
        p
    }
    fn gpu(&self) -> Option<String> { self.list(DEVFREQ).into_iter().find(|n| n.ends_with(".gpu")) }
    /// Everything a mode may touch, as it is now
    fn now(&self) -> Values {
        let mut v = Values::new();
        let mut put = |key: String, value: Option<String>| if let Some(x) = value { v.insert(key, x); };
        for p in self.policies() {
            let d = format!("{CPU}/{p}");
            let top = if self.throttled(&format!("cpufreq-cpu{}", &p[6..])) { "cpuinfo_max_freq" } else { "scaling_max_freq" };
            for f in ["scaling_governor", "scaling_min_freq"] { put(format!("{d}/{f}"), self.read(&format!("{d}/{f}"))) }
            put(format!("{d}/scaling_max_freq"), self.read(&format!("{d}/{top}")));
        }
        if let Some(g) = self.gpu() {
            let d = format!("{DEVFREQ}/{g}");
            let mut max = self.read(&format!("{d}/max_freq"));
            if self.throttled(&format!("devfreq-{g}")) { max = self.read(&format!("{d}/available_frequencies")).and_then(|t| t.split_whitespace().filter_map(|f| f.parse::<u64>().ok()).max()).map(|f| f.to_string()).or(max) }
            put(format!("{d}/min_freq"), self.read(&format!("{d}/min_freq")));
            put(format!("{d}/max_freq"), max);
        }
        put(RT.into(), self.read(RT));
        put(WIFI.into(), self.get(WIFI));
        v
    }
    /// What a mode makes of the values the phone had
    fn wanted(&self, mode: &str, base: &Values) -> Values {
        let mut v = base.clone();
        // only values that were there are changed, so each has its way back
        let mut change = |key: String, to: &dyn Fn(&str) -> String| if let Some(old) = v.get_mut(&key) { *old = to(old) };
        let lower = |cap: u64| move |old: &str| old.parse::<u64>().map_or(old.to_owned(), |o| o.min(cap).to_string());
        match mode {
            "economical" => {
                for (i, p) in self.policies().iter().enumerate() { change(format!("{CPU}/{p}/scaling_max_freq"), &lower(if i == 0 { LITTLE_MAX } else { BIG_MAX })) }
                if let Some(g) = self.gpu() { change(format!("{DEVFREQ}/{g}/max_freq"), &lower(GPU_MAX)) }
                change(RT.into(), &|_| RT_BOOST.into());
            }
            "performance" => {
                for p in self.policies() { change(format!("{CPU}/{p}/scaling_governor"), &|_| "performance".into()) }
                if let Some(g) = self.gpu() {
                    let d = format!("{DEVFREQ}/{g}");
                    if let Some(top) = base.get(&format!("{d}/max_freq")) { change(format!("{d}/min_freq"), &|_| top.clone()) }
                }
                change(WIFI.into(), &|_| "off".into());
            }
            _ => {}
        }
        v
    }
    /// A supply other than the battery that is there and gives enough
    fn charger(&self) -> bool {
        self.list("/sys/class/power_supply").iter().any(|n| {
            let d = format!("/sys/class/power_supply/{n}");
            self.read(&format!("{d}/type")).as_deref() != Some("Battery") && self.read(&format!("{d}/online")).as_deref() == Some("1")
                && self.number(&format!("{d}/current_max")).is_none_or(|c| c >= ENOUGH)
        })
    }
    /// The chosen mode, and whether it holds without a charger too
    fn kept(&self) -> (&'static str, bool) {
        let text = self.read(KEPT).unwrap_or_default();
        let mut words = text.split_whitespace();
        (words.next().and_then(known).unwrap_or("balanced"), words.next() == Some("anyway"))
    }
    fn choose(&self, mode: &str, anyway: bool) -> Result<(), String> {
        self.keep(KEPT, &format!("{mode}{}\n", if anyway { " anyway" } else { "" })).and_then(|_| self.apply("", false))
    }
    fn applied(&self) -> &'static str { known(&self.read(&format!("{RUN}/applied")).unwrap_or_default()).unwrap_or("balanced") }
    fn base(&self) -> Values {
        self.read(&format!("{RUN}/base")).unwrap_or_default().lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.to_owned(), v.to_owned())).collect()
    }
    /// An empty mode is the kept one
    fn apply(&self, mode: &str, anyway: bool) -> Result<(), String> {
        std::fs::create_dir_all(self.at(RUN)).map_err(|e| format!("{RUN}: {e}"))?;
        // the slider, the panel and the charger's event may come at once
        let lock = std::fs::File::create(self.at(&format!("{RUN}/lock"))).map_err(|e| format!("{RUN}: {e}"))?;
        unsafe { flock(lock.as_raw_fd(), 2) };
        // read under the lock: an apply that waited must not bring back an older choice
        let (mode, anyway) = if mode.is_empty() { self.kept() } else { (mode, anyway) };
        let mode = if mode == "performance" && !anyway && !self.charger() { "balanced" } else { mode };
        let before = self.applied();
        if mode == "balanced" && before == "balanced" { return Ok(()) }
        let mut base = if before == "balanced" { Values::new() } else { self.base() };
        // the graphics chip or Wi-Fi may have come up after the first time
        for (k, v) in self.now() { base.entry(k).or_insert(v); }
        self.keep(&format!("{RUN}/base"), &base.iter().map(|(k, v)| format!("{k}={v}\n")).collect::<String>())?;
        // marked before changing and unmarked after restoring: a run cut short never takes changed values for the phone's own
        if mode != "balanced" { self.keep(&format!("{RUN}/applied"), mode)? }
        let wanted = self.wanted(mode, &base);
        // twice: a minimum above the old maximum may be refused the first time
        for (k, v) in &wanted { let _ = self.set(k, v); }
        let failed: Vec<String> = wanted.iter().filter_map(|(k, v)| self.set(k, v).err()).collect();
        if !failed.is_empty() { return Err(failed.join("; ")) }
        if mode == "balanced" { self.keep(&format!("{RUN}/applied"), mode)? }
        Ok(())
    }
}

fn known(name: &str) -> Option<&'static str> { MODES.into_iter().find(|m| *m == name.trim()) }

/// 0 top, 1 middle, 2 bottom: the value of ABS_SND_PROFILE
fn slider() -> Option<i32> {
    for e in std::fs::read_dir("/sys/class/input").ok()?.flatten() {
        let n = e.file_name().into_string().unwrap_or_default();
        if !n.starts_with("event") || std::fs::read_to_string(e.path().join("device/name")).map_or(true, |t| t.trim() != "Alert slider") { continue }
        let f = std::fs::File::open(format!("/dev/input/{n}")).ok()?;
        let mut info = [0i32; 6]; // struct input_absinfo
        return (unsafe { ioctl(f.as_raw_fd(), 0x8018_4562u32 as i32, info.as_mut_ptr()) } == 0).then_some(info[0]);
    }
    None
}

/// The same work every time, to compare how long it takes
fn load(threads: u64, millions: u64) {
    let begun = std::time::Instant::now();
    let work: Vec<_> = (0..threads).map(|t| std::thread::spawn(move || {
        let mut x = t + 1;
        for i in 0..millions * 1_000_000 { x = std::hint::black_box(x.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(i) ^ (x >> 17)) }
        x
    })).collect();
    for w in work { let _ = w.join(); }
    println!("{:.1}", begun.elapsed().as_secs_f32());
}

fn main() {
    let var = |n: &str| std::env::var(n).ok();
    let phone = Phone { root: var("PHONE_MODE_ROOT").unwrap_or_default(), iw: var("PHONE_MODE_IW").map_or(vec!["iw".into()], |p| vec!["sh".into(), p]) };
    let args: Vec<String> = std::env::args().skip(1).collect();
    let done = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        [] | ["status"] => {
            let (mode, anyway) = phone.kept();
            return println!("{mode} {}{}", phone.applied(), if anyway { " anyway" } else { "" });
        }
        ["set", m] if known(m).is_some() => phone.choose(m, false),
        ["set", "performance", "anyway"] => phone.choose("performance", true),
        ["apply"] => phone.apply("", false),
        ["apply", m] if known(m).is_some() => phone.apply(m, false),
        ["apply", m, "anyway"] if known(m).is_some() => phone.apply(m, true),
        ["slider"] => match slider() {
            Some(v @ 0..=2) => return println!("{v} {}", ["top economical", "middle balanced", "bottom performance"][v as usize]),
            other => Err(format!("the slider does not tell its place: {other:?}")),
        },
        ["load", t, m] => match (t.parse(), m.parse()) { (Ok(t @ 1..=8), Ok(m)) => return load(t, m), _ => Err("load THREADS MILLIONS".into()) },
        _ => Err("status | set MODE [anyway] | apply [MODE [anyway]] | slider | load THREADS MILLIONS; MODE: economical, balanced, performance".into()),
    };
    if let Err(e) = done { println!("error: {e}"); std::process::exit(1) }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LITTLE: &str = "/sys/devices/system/cpu/cpufreq/policy0";
    const BIG: &str = "/sys/devices/system/cpu/cpufreq/policy4";
    const GPU: &str = "/sys/class/devfreq/5000000.gpu";

    fn file(p: &Phone, path: &str, text: &str) {
        let full = p.at(path);
        std::fs::create_dir_all(std::path::Path::new(&full).parent().unwrap()).unwrap();
        std::fs::write(full, text).unwrap();
    }
    /// The phone as it was on 2026-12-24, without the charger
    fn phone(name: &str) -> Phone {
        let root = format!("{}/phone-mode-test-{}-{name}", std::env::temp_dir().display(), std::process::id());
        let _ = std::fs::remove_dir_all(&root);
        let p = Phone { iw: vec!["sh".into(), format!("{root}/iw")], root };
        for (d, min, max) in [(LITTLE, "300000", "1766400"), (BIG, "825600", "2649600")] {
            for (f, v) in [("scaling_governor", "schedutil"), ("scaling_min_freq", min), ("scaling_max_freq", max), ("cpuinfo_max_freq", max)] { file(&p, &format!("{d}/{f}"), v) }
        }
        for (f, v) in [("min_freq", "257000000"), ("max_freq", "710000000"), ("available_frequencies", "257000000 520000000 710000000")] { file(&p, &format!("{GPU}/{f}"), v) }
        file(&p, RT, "1024");
        file(&p, "/power_save", "on");
        file(&p, "/iw", &format!("f={}/power_save\nif [ $3 = set ]; then echo $5 > $f; else echo \"Power save: $(cat $f)\"; fi\n", p.root));
        for (n, kind) in [("bq27411-0", "Battery"), ("charger", "USB")] { file(&p, &format!("/sys/class/power_supply/{n}/type"), kind) }
        plug(&p, "0", "0");
        p
    }
    fn plug(p: &Phone, online: &str, current: &str) {
        file(p, "/sys/class/power_supply/charger/online", online);
        file(p, "/sys/class/power_supply/charger/current_max", current);
    }
    fn top(p: &Phone, d: &str) -> String { p.read(&format!("{d}/scaling_max_freq")).unwrap() }
    fn governor(p: &Phone) -> String { p.read(&format!("{BIG}/scaling_governor")).unwrap() }

    #[test]
    fn balanced_after_a_start_touches_nothing() {
        let p = phone("start");
        p.apply("balanced", false).unwrap();
        assert!(p.read(&format!("{RUN}/base")).is_none());
    }

    #[test]
    fn every_way_leads_back_to_what_was_there() {
        let p = phone("back");
        plug(&p, "1", "1500000");
        let before = p.now();
        p.apply("economical", false).unwrap();
        assert_eq!((top(&p, LITTLE), top(&p, BIG), p.read(RT).unwrap()), ("1324800".into(), "1363200".into(), "128".into()));
        assert_eq!(p.read(&format!("{GPU}/max_freq")).unwrap(), "520000000");
        p.apply("performance", false).unwrap();
        // nothing of economical stays
        assert_eq!((top(&p, BIG), p.read(RT).unwrap(), governor(&p)), ("2649600".into(), "1024".into(), "performance".into()));
        assert_eq!((p.read(&format!("{GPU}/min_freq")).unwrap(), p.get(WIFI).unwrap()), ("710000000".into(), "off".into()));
        p.apply("balanced", false).unwrap();
        assert_eq!(p.now(), before);
    }

    #[test]
    fn performance_waits_for_a_charger_that_gives_enough() {
        let p = phone("charger");
        let before = p.now();
        p.apply("performance", false).unwrap();
        assert_eq!((p.applied(), p.now()), ("balanced", before.clone()));
        plug(&p, "1", "500000");
        p.apply("performance", false).unwrap();
        assert_eq!(p.applied(), "balanced");
        plug(&p, "1", "1500000");
        p.apply("performance", false).unwrap();
        assert_eq!((p.applied(), governor(&p)), ("performance", "performance".into()));
        plug(&p, "0", "0");
        p.apply("performance", false).unwrap();
        assert_eq!((p.applied(), p.now()), ("balanced", before));
        p.apply("performance", true).unwrap();
        assert_eq!(p.applied(), "performance");
    }

    #[test]
    fn the_kept_choice_is_the_one_applied_without_a_name() {
        let p = phone("kept");
        p.keep(KEPT, "economical\n").unwrap();
        p.apply("", false).unwrap();
        assert_eq!((p.applied(), top(&p, BIG)), ("economical", "1363200".into()));
    }

    #[test]
    fn performance_chosen_anyway_holds_without_a_charger_until_another_choice() {
        let p = phone("anyway");
        p.choose("performance", true).unwrap();
        assert_eq!((p.kept(), p.applied(), governor(&p)), (("performance", true), "performance", "performance".into()));
        // what the udev rule and the start of the phone do
        p.apply("", false).unwrap();
        assert_eq!(p.applied(), "performance");
        // the slider
        p.choose("performance", false).unwrap();
        assert_eq!((p.kept(), p.applied(), governor(&p)), (("performance", false), "balanced", "schedutil".into()));
    }

    #[test]
    fn no_mode_raises_a_ceiling_the_owner_lowered() {
        let p = phone("lowered");
        file(&p, &format!("{BIG}/scaling_max_freq"), "1056000");
        p.apply("economical", false).unwrap();
        assert_eq!(top(&p, BIG), "1056000");
    }

    #[test]
    fn a_run_cut_short_keeps_the_way_back() {
        let p = phone("cut");
        let before = p.now();
        p.apply("economical", false).unwrap();
        // half restored, the mark still says economical
        file(&p, &format!("{LITTLE}/scaling_max_freq"), "1766400");
        p.apply("balanced", false).unwrap();
        assert_eq!(p.now(), before);
    }

    #[test]
    fn a_warm_phone_does_not_fix_the_lowered_top_for_good() {
        let p = phone("warm");
        file(&p, &format!("{BIG}/scaling_max_freq"), "1689600");
        file(&p, "/sys/class/thermal/cooling_device1/type", "cpufreq-cpu4");
        file(&p, "/sys/class/thermal/cooling_device1/cur_state", "5");
        p.apply("economical", false).unwrap();
        p.apply("balanced", false).unwrap();
        assert_eq!(top(&p, BIG), "2649600");
    }
}
