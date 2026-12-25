//! phone-guard: restarts the phone after two kinds of hang that a watchdog fed by systemd does not see, because the
//! system itself is still alive:
//!   disk   writing a few bytes and flushing them has not finished for three minutes
//!   radio  the Wi-Fi part (it runs inside the modem) is dead: its interface or the modem's processor is gone, or it
//!          can no longer scan. Being far from the router is not that: a scan works everywhere. An interface that was never
//!          there is not missed, so a machine without Wi-Fi is left alone; that it was there is kept over a restart.
//! A dead disk is answered at once with a kernel panic (kernel.panic restarts the phone), an orderly restart would wait
//! for the disk. A dead radio first gets switched off and on, then an orderly restart, at most twice in a row.
//! A radio that works on a phone without a network (a known Wi-Fi network is in sight and wlan0 is not on it, or the gateway
//! that answered before has stopped) for ten minutes: Wi-Fi off and on, again only after half an hour. Only if Wi-Fi then stays off is it a dead radio.
//! If wlan0 has no link a minute after a switching, NetworkManager is asked for the saved network: it may have given up on it.
//! After a sleep the radio's counts start anew: the network takes a moment to come back, and a phone that wakes only for a
//! minute at a time must not be restarted for that. The waits here stand still while the phone sleeps; only the age of the
//! repair mark, a file's time, runs on.
//! The main thread never touches the disk and starts no programs, everything that can get stuck runs beside it.
//! Messages go to the kernel's log. With --report nothing is restarted. For tests GUARD_ROOT is put before /sys, /proc,
//! /dev and /run, GUARD_STATE is the directory of the probe, GUARD_FAST divides all times, GUARD_PATH finds programs.
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

extern "C" {
    fn mlockall(flags: i32) -> i32;
    fn flock(fd: i32, how: i32) -> i32;
}
struct Setup { root: String, state: String, fast: u64, report: bool, start: Instant }
static SETUP: OnceLock<Setup> = OnceLock::new();
fn setup() -> &'static Setup { SETUP.get().unwrap() }
fn at(path: &str) -> String { format!("{}{path}", setup().root) }
fn read(path: &str) -> Option<String> { std::fs::read_to_string(at(path)).ok().map(|t| t.trim().to_owned()) }
fn secs(n: u64) -> Duration { Duration::from_millis(n * 1000 / setup().fast) }
fn now() -> u64 { setup().start.elapsed().as_millis() as u64 }
fn say(text: &str) {
    if let Ok(mut k) = std::fs::OpenOptions::new().append(true).open(at("/dev/kmsg")) { let _ = k.write_all(format!("<4>phone-guard: {text}\n").as_bytes()); }
}

/// When the disk last finished a write, and whether one is on its way
static DISK_OK: AtomicU64 = AtomicU64::new(0);
static WRITING: AtomicBool = AtomicBool::new(false);
fn disk() {
    let file = format!("{}/probe", setup().state);
    loop {
        WRITING.store(true, SeqCst);
        let done = std::fs::File::create(&file).and_then(|mut f| { f.write_all(format!("{}\n", now()).as_bytes())?; f.sync_all() });
        WRITING.store(false, SeqCst);
        // an error is an answer: a full or read-only disk is not cured by a restart
        if let Err(e) = done { say(&format!("disk: {e}")) }
        DISK_OK.store(now(), SeqCst);
        std::thread::sleep(secs(60));
    }
}
fn panic_now(why: &str) {
    // without kernel.panic a panic leaves the phone standing there, stuck but answering is better than that
    if read("/proc/sys/kernel/panic").as_deref() == Some("0") { return say(&format!("{why}: not restarting, the setting kernel.panic is missing")) }
    say(&format!("{why}: restarting through a kernel panic"));
    if setup().report { return say("only reporting, nothing is restarted") }
    let _ = std::fs::write(at("/proc/sysrq-trigger"), "c");
}

/// Whether it went well, and what the program complained about
fn run(program: &str, args: &[&str]) -> Option<(bool, String)> { start(program, args, Stdio::null()) }
/// The answer to a short question, nothing when it could not be asked or failed. Not for a scan: nobody empties the pipe
/// while the program runs, a long answer would hang it and pass for a dead radio.
fn ask(program: &str, args: &[&str]) -> Option<String> { start(program, args, Stdio::piped()).filter(|a| a.0).map(|a| a.1) }
fn start(program: &str, args: &[&str], answer: Stdio) -> Option<(bool, String)> {
    let program = std::env::var("GUARD_PATH").map_or(program.to_owned(), |p| format!("{p}/{program}"));
    let mut child = Command::new(program).args(args).stdin(Stdio::null()).stdout(answer).stderr(Stdio::piped()).spawn().ok()?;
    let begun = Instant::now();
    loop {
        match child.try_wait().ok()? {
            Some(status) => {
                let mut text = Vec::new();
                match child.stdout.take().filter(|_| status.success()) {
                    Some(mut o) => { let _ = o.read_to_end(&mut text); }
                    None => if let Some(mut e) = child.stderr.take() { let _ = e.read_to_end(&mut text); }
                }
                return Some((status.success(), String::from_utf8_lossy(&text).trim().to_owned()));
            }
            None if begun.elapsed() > secs(40) => { let _ = child.kill(); std::thread::spawn(move || child.wait()); return Some((false, "no answer".into())) }
            None => std::thread::sleep(Duration::from_millis(100)),
        }
    }
}
/// wlan0 was there since this program started
static SEEN: AtomicBool = AtomicBool::new(false);
fn seen_file() -> String { format!("{}/wlan0-seen", setup().state) }
/// Whether wlan0 is there. The first time it is, that is kept: a phone whose Wi-Fi did not come up at this start has had none
/// since the start, and is exactly the one to restart
fn wlan() -> bool {
    let there = std::path::Path::new(&at("/sys/class/net/wlan0")).exists();
    if there && !SEEN.swap(true, SeqCst) { let _ = std::fs::write(seen_file(), ""); }
    there
}
fn had_wlan() -> bool { SEEN.load(SeqCst) || std::path::Path::new(&seen_file()).exists() }
enum Radio { Fine, Unknown, Off, Dead(String) }
/// Off: the owner switched it off, or there is none here to watch. Quiet: neither connected nor receiving, which alone means nothing. Unknown: nothing learned
fn radio(quiet: bool) -> Radio {
    let off = blocked().is_some();
    // left off by the repair for the network: not yet a reason to restart, the loop keeps switching it on
    if off && !for_network() { return if marked() { Radio::Dead("Wi-Fi does not come back on".into()) } else { Radio::Off } }
    for i in 0..8 {
        if read(&format!("/sys/class/remoteproc/remoteproc{i}/name")).is_some_and(|n| n.starts_with("4080000")) {
            let state = read(&format!("/sys/class/remoteproc/remoteproc{i}/state")).unwrap_or_default();
            if state != "running" { return Radio::Dead(format!("the modem is {state}")) }
        }
    }
    if !wlan() { return if had_wlan() { Radio::Dead("no wlan0".into()) } else { Radio::Off } }
    if off { return Radio::Unknown }
    if !quiet { return Radio::Fine }
    match run("iw", &["dev", "wlan0", "scan"]) {
        None => Radio::Fine, // no iw: nothing can be said
        Some((true, _)) => Radio::Fine,
        Some((false, e)) if e.contains("busy") => Radio::Unknown, // somebody else is scanning: neither good nor bad news
        Some((false, e)) => Radio::Dead(format!("scan: {e}")),
    }
}
fn blocked() -> Option<String> {
    (0..16).map(|i| format!("/sys/class/rfkill/rfkill{i}")).find(|r| read(&format!("{r}/type")).as_deref() == Some("wlan") && read(&format!("{r}/soft")).as_deref() == Some("1"))
}
/// Wi-Fi switched off by this program and not yet surely on again. Without the mark it would look like the owner's wish, and
/// NetworkManager remembers "off" over a restart: the phone would never come back to the network. The mark says "network"
/// when the repair for the network made it, and is empty after the one for the radio.
fn mark() -> String { format!("{}/wifi-off", setup().state) }
fn marked() -> bool { std::path::Path::new(&mark()).exists() }
/// The first ten minutes after the repair for the network. If Wi-Fi is not back by then, the phone is cut off: a dead radio
fn for_network() -> bool {
    std::fs::read_to_string(mark()).is_ok_and(|t| t == "network")
        && std::fs::metadata(mark()).and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().map_or(true, |e| e < secs(600)))
}
fn wifi_off(why: &str) {
    // no mark, no switching off
    let kept = std::fs::File::create(mark()).and_then(|mut f| { f.write_all(why.as_bytes())?; f.sync_all() }).and_then(|_| std::fs::File::open(&setup().state)?.sync_all());
    if let Err(e) = kept { return say(&format!("radio: cannot keep a mark, Wi-Fi stays on: {e}")) }
    run("nmcli", &["radio", "wifi", "off"]);
}
fn wifi_on() {
    let told = matches!(run("nmcli", &["radio", "wifi", "on"]), Some((true, _)));
    if let Some(r) = blocked() { let _ = std::fs::write(at(&format!("{r}/soft")), "0"); }
    if told && blocked().is_none() { let _ = std::fs::remove_file(mark()); }
}
/// A picture is being taken: the lock is held by somebody
fn shooting() -> bool {
    std::fs::File::open(at("/run/phone-photo.lock")).is_ok_and(|f| unsafe { flock(f.as_raw_fd(), 2 | 4) != 0 })
}
/// The saved Wi-Fi networks: UUID, name, and whether it may be joined by itself
fn saved() -> Vec<(String, String, bool)> {
    let list = ask("nmcli", &["-t", "-f", "UUID,TYPE,AUTOCONNECT", "connection", "show"]).unwrap_or_default();
    list.lines().filter_map(|l| match l.split(':').collect::<Vec<_>>()[..] { [id, "802-11-wireless" | "wifi", auto] => Some((id, auto != "no")), _ => None })
        .filter_map(|(id, auto)| ask("nmcli", &["-e", "no", "-g", "802-11-wireless.ssid", "connection", "show", id]).filter(|name| !name.is_empty()).map(|name| (id.to_owned(), name, auto))).collect()
}
/// The saved ones among the networks wlan0 sees
fn in_sight() -> Vec<(String, String, bool)> {
    let mut known = saved();
    if known.is_empty() { return known }
    let seen = ask("nmcli", &["-t", "-e", "no", "-f", "SSID", "device", "wifi", "list", "ifname", "wlan0"]).unwrap_or_default();
    known.retain(|k| seen.lines().any(|s| k.1 == s.trim()));
    known
}
/// After a handshake that failed with nobody to ask for the password, NetworkManager (1.52) joins that network by itself no
/// more, and switching the radio does not lift that. "connection up" does: it joins, and nmcli registers as such a somebody,
/// which lifts it. What the owner does not want joined by itself is left out. A failure is only written down.
/// False: nothing to ask for yet
fn join() -> bool {
    let wanted: Vec<_> = in_sight().into_iter().filter(|k| k.2).collect();
    for (id, ..) in &wanted {
        say("network: no link after the switching, asking for a saved one");
        match run("nmcli", &["-w", "30", "connection", "up", "uuid", id]) {
            Some((true, _)) => break,
            other => say(&format!("network: not joined: {}", other.map_or_else(|| "nmcli did not start".into(), |o| o.1))),
        }
    }
    !wanted.is_empty()
}
/// No network although there is one to be had: wlan0 is not on it while a saved one is in sight, or the gateway that
/// answered before has stopped (some routers never answer). What cannot be asked counts as no.
fn lost(answered: &mut String) -> bool {
    let mut linked = read("/sys/class/net/wlan0/carrier").as_deref() == Some("1");
    if linked {
        let Some(addresses) = ask("busybox", &["ip", "-4", "addr", "show", "dev", "wlan0"]) else { return false };
        linked = addresses.lines().any(|l| l.trim_start().starts_with("inet "));
    }
    if !linked { return !in_sight().is_empty() }
    let routes = ask("busybox", &["ip", "-4", "route", "show"]).unwrap_or_default();
    let gateway = routes.lines().find_map(|l| match l.split_whitespace().collect::<Vec<_>>()[..] {
        ["default", "via", gateway, "dev", "wlan0", ..] => Some(gateway),
        _ => None,
    });
    let Some(gateway) = gateway else { return false };
    match run("busybox", &["ping", "-c", "3", "-W", "5", "-I", "wlan0", gateway]) {
        Some((true, _)) => { *answered = gateway.to_owned(); false }
        Some((false, _)) => *answered == gateway && !saved().is_empty(),
        None => false,
    }
}
/// Whether the program is there at all. Only its absence counts: one that fails or hangs leaves the panic as the way out
fn installed(program: &str) -> bool {
    let path = std::env::var("GUARD_PATH").or_else(|_| std::env::var("PATH")).unwrap_or("/usr/bin:/bin".into());
    std::env::split_paths(&path).any(|d| d.join(program).exists())
}
/// Whether the phone has slept since the last look: the kernel counts its sleeps
fn woke(seen: &mut Option<String>) -> bool {
    let now = read("/sys/power/suspend_stats/success");
    let slept = now != *seen;
    *seen = now;
    slept
}
fn radio_watch() {
    let counter = format!("{}/restarts", setup().state);
    let mut restarts: u32 = std::fs::read_to_string(&counter).ok().and_then(|t| t.trim().parse().ok()).unwrap_or(0);
    let (mut packets, mut heard, mut bad, mut fine_since) = (String::new(), Instant::now(), 0, Instant::now());
    let (mut repaired, mut given_up) = (false, false);
    // Wi-Fi was switched off and on and nobody has looked for a link since
    let mut join_due = false;
    // for the network: since when there has been none, when Wi-Fi was last switched for that, the gateway that answered
    let (mut gone, mut switched, mut answered) = (None::<Instant>, None::<Instant>, String::new());
    let mut sleeps = None;
    woke(&mut sleeps);
    // the radio comes up some time after the start, and whoever has to stop this program gets time to do so
    wlan();
    std::thread::sleep(secs(30));
    // one that is up now and gone before the first look was still there
    wlan();
    if marked() { say("radio: Wi-Fi was left off by the last repair, switching it on"); wifi_on(); join_due = !setup().report }
    std::thread::sleep(secs(570));
    loop {
        std::thread::sleep(secs(60));
        if marked() { wifi_on() }
        if woke(&mut sleeps) { (bad, repaired, gone, heard) = (0, false, None, Instant::now()); continue }
        let p = read("/sys/class/net/wlan0/statistics/rx_packets").unwrap_or_default();
        if p != packets && read("/sys/class/net/wlan0/carrier").as_deref() == Some("1") { heard = Instant::now() }
        packets = p;
        match radio(heard.elapsed() > secs(300)) {
            Radio::Dead(why) => {
                gone = None;
                bad += 1;
                fine_since = Instant::now();
                if bad == 1 || bad % 60 == 0 { say(&format!("radio: {why}")) }
                if bad < 3 || given_up { continue }
                if !repaired {
                    repaired = true;
                    say("radio: switching Wi-Fi off and on");
                    if !setup().report { wifi_off(""); std::thread::sleep(secs(5)); if marked() { wifi_on() } join_due = true }
                    bad = 1;
                    continue;
                }
                if read("/sys/class/net/usb0/carrier").as_deref() == Some("1") { if bad == 3 { say("radio: dead, but a computer is connected by cable, not restarting") } continue }
                if restarts >= 2 { given_up = true; say("radio: two restarts did not help, no more of them"); continue }
                if shooting() && bad < 13 { continue }
                say(&format!("radio: {why}: restarting the phone"));
                if setup().report { given_up = true; say("only reporting, nothing is restarted"); continue }
                if !installed("systemctl") { given_up = true; say("radio: no systemctl here, not restarting"); continue }
                restarts += 1;
                let _ = std::fs::write(&counter, format!("{restarts}\n"));
                run("systemctl", &["reboot"]);
                std::thread::sleep(secs(240));
                panic_now("the orderly restart did not come");
            }
            Radio::Unknown => {}
            found => {
                if bad > 0 { say("radio: works again") }
                (bad, repaired, given_up) = (0, false, false);
                if restarts > 0 && fine_since.elapsed() > secs(1800) { restarts = 0; let _ = std::fs::remove_file(&counter); }
                // the radio works, is the phone on a network? Being without one never counts towards a restart
                if !matches!(found, Radio::Fine) || read("/sys/class/net/usb0/carrier").as_deref() == Some("1") { gone = None; continue }
                // a minute after the switching NetworkManager has had its turn. A link that is there is never taken down
                if join_due { join_due = read("/sys/class/net/wlan0/carrier").as_deref() != Some("1") && !join() }
                if !lost(&mut answered) { gone = None; continue }
                if gone.get_or_insert_with(Instant::now).elapsed() < secs(600) || switched.is_some_and(|t| t.elapsed() < secs(1800)) || shooting() { continue }
                (gone, switched) = (None, Some(Instant::now()));
                say("network: none for ten minutes, switching Wi-Fi off and on");
                if setup().report { say("only reporting, Wi-Fi is left alone"); continue }
                wifi_off("network");
                std::thread::sleep(secs(5));
                if marked() { wifi_on() }
                join_due = true;
            }
        }
    }
}

fn main() {
    let var = |n: &str, d: &str| std::env::var(n).unwrap_or(d.to_owned());
    let _ = SETUP.set(Setup { root: var("GUARD_ROOT", ""), state: var("GUARD_STATE", "/var/lib/phone-guard"), fast: var("GUARD_FAST", "1").parse().unwrap_or(1).max(1),
        report: std::env::args().any(|a| a == "--report"), start: Instant::now() });
    let _ = std::fs::create_dir_all(&setup().state);
    std::thread::spawn(|| { std::thread::sleep(secs(300)); DISK_OK.store(now(), SeqCst); disk() });
    std::thread::spawn(radio_watch);
    // a stuck disk must not hold this program's own pages
    if unsafe { mlockall(3) } != 0 { say("could not lock the memory") }
    say(if setup().report { "watching, only reporting" } else { "watching" });
    let mut told = false;
    loop {
        std::thread::sleep(secs(5));
        let late = WRITING.load(SeqCst) && now().saturating_sub(DISK_OK.load(SeqCst)) > secs(60 + 180).as_millis() as u64;
        if late && !told { told = true; panic_now("the disk has not finished a write for three minutes") }
        if !late && told { told = false; say("the disk works again") }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A phone without wlan0 is a dead radio. Waking between the looks it is left alone, awake it is repaired: the second half
    /// shows that the first one could have failed. Only reports, nothing is run. Times are a thousand times shorter.
    #[test]
    fn a_phone_that_keeps_waking_is_not_judged() {
        let root = std::env::temp_dir().join(format!("guard-sleep-{}", std::process::id()));
        for d in ["dev", "state", "sys/power/suspend_stats"] { std::fs::create_dir_all(root.join(d)).unwrap() }
        let (log, count) = (root.join("dev/kmsg"), root.join("sys/power/suspend_stats/success"));
        std::fs::write(&log, "").unwrap();
        std::fs::write(&count, "0\n").unwrap();
        std::fs::write(root.join("state/wlan0-seen"), "").unwrap();
        let path = root.to_str().unwrap().to_owned();
        assert!(SETUP.set(Setup { state: format!("{path}/state"), root: path, fast: 1000, report: true, start: Instant::now() }).is_ok());
        let sleeping = std::sync::Arc::new(AtomicBool::new(true));
        let (flag, file) = (sleeping.clone(), count.clone());
        std::thread::spawn(move || for n in 1.. {
            if flag.load(SeqCst) { let new = file.with_extension("new"); std::fs::write(&new, format!("{n}\n")).unwrap(); std::fs::rename(new, &file).unwrap(); }
            std::thread::sleep(Duration::from_millis(5));
        });
        std::thread::spawn(radio_watch);
        let said = || std::fs::read_to_string(&log).unwrap();
        std::thread::sleep(Duration::from_millis(2000)); // 0.6 s of start, then more than twenty looks
        assert_eq!(said(), "");
        sleeping.store(false, SeqCst);
        std::thread::sleep(Duration::from_millis(1000));
        assert!(said().contains("switching Wi-Fi off and on"), "{}", said());
        let _ = std::fs::remove_dir_all(&root);
    }
}
