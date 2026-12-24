//! phone-guard: restarts the phone after two kinds of hang that a watchdog fed by systemd does not see, because the
//! system itself is still alive:
//!   disk   writing a few bytes and flushing them has not finished for three minutes
//!   radio  the Wi-Fi part (it runs inside the modem) is dead: its interface or the modem's processor is gone, or it
//!          can no longer scan. Being far from the router is not that: a scan works everywhere.
//! A dead disk is answered at once with a kernel panic (kernel.panic restarts the phone), an orderly restart would wait
//! for the disk. A dead radio first gets switched off and on, then an orderly restart, at most twice in a row.
//! The main thread never touches the disk and starts no programs, everything that can get stuck runs beside it.
//! Messages go to the kernel's log. With --report nothing is restarted. For tests GUARD_ROOT is put before /sys, /proc,
//! /dev and /run, GUARD_STATE is the directory of the probe, GUARD_FAST divides all times, GUARD_PATH finds programs.
use std::io::Write;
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
    say(&format!("{why}: restarting through a kernel panic"));
    if setup().report { return say("only reporting, nothing is restarted") }
    let _ = std::fs::write(at("/proc/sysrq-trigger"), "c");
}

fn run(program: &str, args: &[&str]) -> Option<(bool, String)> {
    let program = std::env::var("GUARD_PATH").map_or(program.to_owned(), |p| format!("{p}/{program}"));
    let mut child = Command::new(program).args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().ok()?;
    let begun = Instant::now();
    loop {
        match child.try_wait().ok()? {
            Some(status) => {
                let mut text = String::new();
                if let Some(mut e) = child.stderr.take() { let _ = std::io::Read::read_to_string(&mut e, &mut text); }
                return Some((status.success(), text.trim().to_owned()));
            }
            None if begun.elapsed() > secs(40) => { let _ = child.kill(); std::thread::spawn(move || child.wait()); return Some((false, "no answer".into())) }
            None => std::thread::sleep(Duration::from_millis(100)),
        }
    }
}
enum Radio { Fine, Off, Dead(String) }
/// Off: the owner switched it off. Quiet: neither connected nor receiving, which alone means nothing
fn radio(quiet: bool) -> Radio {
    if blocked().is_some() { return if marked() { Radio::Dead("Wi-Fi does not come back on".into()) } else { Radio::Off } }
    for i in 0..8 {
        if read(&format!("/sys/class/remoteproc/remoteproc{i}/name")).is_some_and(|n| n.starts_with("4080000")) {
            let state = read(&format!("/sys/class/remoteproc/remoteproc{i}/state")).unwrap_or_default();
            if state != "running" { return Radio::Dead(format!("the modem is {state}")) }
        }
    }
    if !std::path::Path::new(&at("/sys/class/net/wlan0")).exists() { return Radio::Dead("no wlan0".into()) }
    if !quiet { return Radio::Fine }
    match run("iw", &["dev", "wlan0", "scan"]) {
        None => Radio::Fine, // no iw: nothing can be said
        Some((true, _)) => Radio::Fine,
        Some((false, e)) if e.contains("busy") => Radio::Fine,
        Some((false, e)) => Radio::Dead(format!("scan: {e}")),
    }
}
fn blocked() -> Option<String> {
    (0..16).map(|i| format!("/sys/class/rfkill/rfkill{i}")).find(|r| read(&format!("{r}/type")).as_deref() == Some("wlan") && read(&format!("{r}/soft")).as_deref() == Some("1"))
}
/// Wi-Fi switched off by this program and not yet surely on again. Without the mark it would look like the owner's wish, and
/// NetworkManager remembers "off" over a restart: the phone would never come back to the network.
fn mark() -> String { format!("{}/wifi-off", setup().state) }
fn marked() -> bool { std::path::Path::new(&mark()).exists() }
fn wifi_off() {
    // no mark, no switching off
    let kept = std::fs::File::create(mark()).and_then(|f| f.sync_all()).and_then(|_| std::fs::File::open(&setup().state)?.sync_all());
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
fn radio_watch() {
    let counter = format!("{}/restarts", setup().state);
    let mut restarts: u32 = std::fs::read_to_string(&counter).ok().and_then(|t| t.trim().parse().ok()).unwrap_or(0);
    let (mut packets, mut heard, mut bad, mut fine_since) = (String::new(), Instant::now(), 0, Instant::now());
    let (mut repaired, mut given_up) = (false, false);
    // the radio comes up some time after the start, and whoever has to stop this program gets time to do so
    std::thread::sleep(secs(30));
    if marked() { say("radio: Wi-Fi was left off by the last repair, switching it on"); wifi_on() }
    std::thread::sleep(secs(570));
    loop {
        std::thread::sleep(secs(60));
        if marked() { wifi_on() }
        let p = read("/sys/class/net/wlan0/statistics/rx_packets").unwrap_or_default();
        if p != packets && read("/sys/class/net/wlan0/carrier").as_deref() == Some("1") { heard = Instant::now() }
        packets = p;
        match radio(heard.elapsed() > secs(300)) {
            Radio::Dead(why) => {
                bad += 1;
                fine_since = Instant::now();
                if bad == 1 || bad % 60 == 0 { say(&format!("radio: {why}")) }
                if bad < 3 || given_up { continue }
                if !repaired {
                    repaired = true;
                    say("radio: switching Wi-Fi off and on");
                    if !setup().report { wifi_off(); std::thread::sleep(secs(5)); if marked() { wifi_on() } }
                    bad = 1;
                    continue;
                }
                if read("/sys/class/net/usb0/carrier").as_deref() == Some("1") { if bad == 3 { say("radio: dead, but a computer is connected by cable, not restarting") } continue }
                if restarts >= 2 { given_up = true; say("radio: two restarts did not help, no more of them"); continue }
                if shooting() && bad < 13 { continue }
                say(&format!("radio: {why}: restarting the phone"));
                if setup().report { given_up = true; say("only reporting, nothing is restarted"); continue }
                restarts += 1;
                let _ = std::fs::write(&counter, format!("{restarts}\n"));
                run("systemctl", &["reboot"]);
                std::thread::sleep(secs(240));
                panic_now("the orderly restart did not come");
            }
            _ => {
                if bad > 0 { say("radio: works again") }
                (bad, repaired, given_up) = (0, false, false);
                if restarts > 0 && fine_since.elapsed() > secs(1800) { restarts = 0; let _ = std::fs::remove_file(&counter); }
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
