//! phone-buttons: camera and volume on the keys of a phone without a screen.
//! Power twice opens the camera, a volume key then takes the picture, power twice again (or two minutes of rest) closes it.
//! Without the camera the volume keys set the speaker, one step a press, every level with its own note.
//! The slider on the side chooses the power mode (the program phone-mode): as many short buzzes as its place from the top,
//! and a long one more when performance has to wait for a charger.
//! Power once says how the phone is doing and changes nothing. Power held for four seconds, until the motor answers, and then
//! let go puts the phone to sleep, when that is switched on; four seconds again wake it, after a shorter press it sleeps on.
//! Runs as root: it takes the keys for itself (EVIOCGRAB), so the phone's shell does not act on them too.
//!
//! phone-buttons prepare [on|off]: "off" has the camera set up everything when it opens, so a picture begins right after the
//! press; "on" (the default) sets it up and lets it settle after the press.
//! phone-buttons sleep [on|off]: whether holding power puts the phone to sleep. Off by default: asleep it answers nobody.
//! phone-buttons themes | theme ID | play ID: list the sets of sounds, choose one, play a few of its sounds.
//! phone-buttons stay [on|off]: "on" keeps the camera open after a picture, the pictures are developed meanwhile; "off" is
//! the default.
//!
//! The camera is a separate program, /opt/phone-camera/photo.sh, started with WAIT=1. They talk through files in SHOT_DIR:
//! f.ready (it can shoot at once), f.go and f.stop (ours), f.shutter (exposure begins), f.taken (the last frame is in).
//! With STAY=1 the same program takes picture after picture: it removes f.go when it gets ready for the next one, and
//! f.full says that the pictures waiting to be developed leave no room for another.
mod sound;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::os::unix::fs::OpenOptionsExt;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const PHOTO: &str = "/opt/phone-camera/photo.sh";
/// What photo.sh says when another picture is on its way, from the panel for one
const BUSY: &str = "error: a picture is being taken already";
const SHOT_DIR: &str = "/run/a11/data/photo";
const SOUNDS: &str = "/run/phone-buttons";
/// The chosen set of sounds, one word
const THEME: &str = "/etc/phone-buttons/theme";
const PREPARE: &str = "/etc/phone-buttons/prepare";
const SLEEP: &str = "/etc/phone-buttons/sleep";
/// photo.sh holds this while a picture is being taken and processed
const PHOTO_LOCK: &str = "/run/phone-photo.lock";
/// Goes up by one each time the phone has slept, whoever put it to sleep
const SLEPT: &str = "/sys/power/suspend_stats/success";
const STAY: &str = "/etc/phone-buttons/stay";
const SPEAKER: &str = "alsa_output.platform-sound.HiFi__Speaker__sink";
const HEADPHONES: &str = "alsa_output.platform-sound.HiFi__Headphones__sink";
const USER: u32 = 10000;
/// Two presses of the power key within this time are one double press
const DOUBLE: Duration = Duration::from_millis(500);
/// Power held this long arms sleep; let go after it and before TOO_LONG. A key squeezed in a bag stays down past that and
/// does nothing. The hardware restarts the phone at about ten seconds. Asleep, power must be held as long to wake it.
const HOLD: Duration = Duration::from_secs(4);
const TOO_LONG: Duration = Duration::from_secs(8);
/// An open camera keeps the sensor running and drains the battery
const REST: Duration = Duration::from_secs(120);
const KEY_VOLUMEDOWN: u16 = 114;
const KEY_VOLUMEUP: u16 = 115;
const KEY_POWER: u16 = 116;
const MODE: &str = "/usr/local/bin/phone-mode";
/// Not a key code: the slider on the side tells its place as EV_ABS ABS_SND_PROFILE, 0 at the top
const SLIDER: u16 = 0x8000;
const ABS_SND_PROFILE: u16 = 0x22;
/// Top, middle, bottom
const MODES: [(&str, &[u16]); 3] = [("economical", &[40]), ("balanced", &[40, 40]), ("performance", &[40, 40, 40])];

extern "C" {
    fn ioctl(fd: i32, request: i32, ...) -> i32;
    fn poll(fds: *mut PollFd, n: usize, ms: i32) -> i32;
    fn flock(fd: i32, how: i32) -> i32;
}
#[repr(C)]
struct PollFd { fd: i32, events: i16, back: i16 }

fn device(name: &str, write: bool) -> Option<File> {
    for e in std::fs::read_dir("/sys/class/input").ok()?.flatten() {
        let n = e.file_name().into_string().unwrap_or_default();
        if !n.starts_with("event") || std::fs::read_to_string(e.path().join("device/name")).map_or(true, |t| t.trim() != name) { continue }
        return std::fs::OpenOptions::new().read(true).write(write).open(format!("/dev/input/{n}")).ok();
    }
    None
}
fn grabbed(name: &str) -> File {
    loop {
        if let Some(f) = device(name, false) {
            if unsafe { ioctl(f.as_raw_fd(), 0x4004_4590, 1i32) } == 0 { return f }
        }
        println!("no {name} yet");
        std::thread::sleep(Duration::from_secs(2));
    }
}

/// The slider, if the phone has one. Opening it may report the place it stands at: that is read away, the kept mode holds
/// until somebody moves it
fn slider() -> Option<File> {
    let mut f = device("Alert slider", false)?;
    let mut b = [0u8; 24 * 16];
    let mut fd = [PollFd { fd: f.as_raw_fd(), events: 1, back: 0 }];
    while unsafe { poll(fd.as_mut_ptr(), 1, 0) } > 0 && f.read(&mut b).is_ok_and(|n| n > 0) {}
    Some(f)
}
/// The last thing touched decides, the slider or the panel
fn mode(place: usize) {
    let (name, pulses) = MODES[place];
    let done = Command::new(MODE).args(["set", name]).stdin(Stdio::null()).status().is_ok_and(|s| s.success());
    // "CHOSEN APPLIED": performance is kept but not at work while there is no charger, one longer buzz more says so
    let held = done && Command::new(MODE).arg("status").output().is_ok_and(|o| String::from_utf8_lossy(&o.stdout).split_whitespace().nth(1).is_some_and(|m| m != name));
    println!("mode {name}{}", if !done { ": failed" } else if held { ": waits for the charger" } else { "" });
    buzz(if !done { &[300] } else if held { &[40, 40, 40, 300] } else { pulses });
}

/// The vibration motor: pulses of a length in milliseconds
fn buzz(pulses: &[u16]) {
    let pulses = pulses.to_vec();
    std::thread::spawn(move || {
        let Some(mut f) = device("spmi_haptics", true) else { return println!("no vibration motor") };
        for (i, ms) in pulses.iter().enumerate() {
            if i > 0 { std::thread::sleep(Duration::from_millis(130)) }
            let mut e = [0u8; 48]; // struct ff_effect
            e[0..2].copy_from_slice(&0x50u16.to_ne_bytes()); // FF_RUMBLE
            e[2..4].copy_from_slice(&(-1i16).to_ne_bytes()); // a new effect
            e[10..12].copy_from_slice(&ms.to_ne_bytes()); // how long
            e[16..18].copy_from_slice(&0x9000u16.to_ne_bytes()); // strong, weak
            e[18..20].copy_from_slice(&0x9000u16.to_ne_bytes());
            if unsafe { ioctl(f.as_raw_fd(), 0x4030_4580, e.as_mut_ptr()) } < 0 { return println!("vibration: {}", std::io::Error::last_os_error()) }
            let id = u16::from_ne_bytes([e[2], e[3]]);
            let mut play = [0u8; 24]; // struct input_event
            play[16..18].copy_from_slice(&0x15u16.to_ne_bytes());
            play[18..20].copy_from_slice(&id.to_ne_bytes());
            play[20..24].copy_from_slice(&1i32.to_ne_bytes());
            let _ = f.write_all(&play);
            std::thread::sleep(Duration::from_millis(*ms as u64 + 20));
            unsafe { ioctl(f.as_raw_fd(), 0x4004_4581, id as i32) };
        }
    });
}

/// A program of the phone's user: the sound server belongs to that account
fn as_user(program: &str) -> Command {
    let mut c = Command::new(program);
    c.uid(USER).gid(USER).env("XDG_RUNTIME_DIR", format!("/run/user/{USER}")).env("HOME", "/home/user").stdin(Stdio::null()).stderr(Stdio::null());
    c
}
fn theme() -> &'static str {
    let chosen = std::fs::read_to_string(THEME).unwrap_or_default();
    sound::THEMES.iter().find(|t| t.0 == chosen.trim()).unwrap_or(&sound::THEMES[0]).0
}
fn known(id: &str) -> Result<(), String> { if sound::THEMES.iter().any(|t| t.0 == id) { Ok(()) } else { Err("no such theme".into()) } }
/// The running service reads the settings when it needs them, so there is nothing to restart
fn keep(file: &str, value: &str) -> Result<(), String> {
    let new = format!("{file}.new");
    std::fs::create_dir_all("/etc/phone-buttons").and_then(|_| std::fs::write(&new, format!("{value}\n"))).and_then(|_| std::fs::rename(&new, file)).map_err(|e| e.to_string())
}
fn prepares() -> bool { std::fs::read_to_string(PREPARE).map_or(true, |t| t.trim() != "off") }
/// Only an explicit "on": a phone that cannot be read from must stay reachable
fn sleeps() -> bool { std::fs::read_to_string(SLEEP).is_ok_and(|t| t.trim() == "on") }
fn stays() -> bool { std::fs::read_to_string(STAY).map_or(false, |t| t.trim() == "on") }
/// Opening, shot, closing and four volume levels of a set, through the phone's speaker at its present volume
fn demo(id: &str) -> Result<(), String> {
    known(id)?;
    let mut audio = Audio { sink: SPEAKER, level: 0, checked: None };
    audio.look();
    if audio.checked.is_none() { return Err("the sound server does not answer".into()) }
    if audio.level == 0 { return Err("the volume is zero".into()) }
    for name in ["open", "shutter", "close", "level02", "level05", "level08", "level11"] {
        let file = format!("{SOUNDS}/{id}/{name}.wav");
        if !as_user("paplay").args(["--latency-msec=30", "-d", audio.sink, &file]).status().is_ok_and(|s| s.success()) { return Err(format!("could not play {name}")) }
    }
    Ok(())
}
fn write_sounds(to: &str) -> std::io::Result<()> {
    for (id, _, style) in sound::THEMES {
        std::fs::create_dir_all(format!("{to}/{id}"))?;
        for (name, wav) in sound::all(style) { std::fs::write(format!("{to}/{id}/{name}.wav"), wav)? }
    }
    Ok(())
}
struct Audio { sink: &'static str, level: usize, checked: Option<Instant> }
/// The speaker is hardly heard below two fifths, so the levels share what is above it
fn percent(level: usize) -> usize { if level == 0 { 0 } else { 40 + level * 5 } }
impl Audio {
    fn look(&mut self) {
        if self.checked.is_some_and(|t| t.elapsed() < Duration::from_secs(5)) { return }
        let Ok(o) = as_user("pactl").env("LC_ALL", "C").args(["list", "sinks"]).output() else { return };
        let text = String::from_utf8_lossy(&o.stdout).into_owned();
        let part = |name: &str| text.split("\nSink #").find(|s| s.contains(&format!("Name: {name}\n"))).unwrap_or("").to_owned();
        let phones = part(HEADPHONES);
        self.sink = if phones.lines().any(|l| l.contains("type: Headphones") && !l.contains("not available")) { HEADPHONES } else { SPEAKER };
        let now = part(self.sink).lines().find(|l| l.trim_start().starts_with("Volume:")).and_then(|l| l.split('/').nth(1)?.trim().trim_end_matches('%').parse::<i64>().ok());
        if let Some(p) = now {
            self.level = (0..=sound::LEVELS).min_by_key(|&l| (percent(l) as i64 - p).abs()).unwrap();
            self.checked = Some(Instant::now());
        }
    }
    fn play(&mut self, name: &str) {
        self.look();
        let r = as_user("paplay").args(["--latency-msec=30", "-d", self.sink, &format!("{SOUNDS}/{}/{name}.wav", theme())]).spawn();
        match r { Ok(mut c) => { std::thread::spawn(move || c.wait()); } Err(e) => println!("sound {name}: {e}") }
    }
    fn step(&mut self, up: bool) {
        self.look();
        self.level = if up { (self.level + 1).min(sound::LEVELS) } else { self.level.saturating_sub(1) };
        let _ = as_user("pactl").args(["set-sink-volume", self.sink, &format!("{}%", percent(self.level))]).status();
        println!("volume {} of {}", self.level, sound::LEVELS);
        // silence cannot be heard: the motor says it
        if self.level == 0 { buzz(&[25]) } else { self.play(&format!("level{:02}", self.level)) }
    }
}

struct Shot { child: Child, lines: std::sync::mpsc::Receiver<String>, begun: Instant, ready: bool, go: bool, shutter: bool, taken: bool, saved: bool, stopped: bool, busy: bool, stay: bool }
impl Shot {
    fn heard(&mut self, l: &str) {
        self.saved |= l.starts_with("photo ");
        self.busy |= l == BUSY;
        // the program goes on to the next picture, so a lost one has to be told at once
        if self.stay && l.starts_with("error: ") && l != BUSY { buzz(&[60, 60, 60]) }
    }
}
struct Camera { open: bool, want: bool, shot: Option<Shot>, last: Instant, failed: u32, after: Instant }
fn mark(n: &str) -> String { format!("{SHOT_DIR}/f.{n}") }
fn exists(n: &str) -> bool { std::path::Path::new(&mark(n)).exists() }
impl Camera {
    fn start(&mut self) {
        // old marks of a finished shot must not be taken for new ones; photo.sh makes the directory anew
        for n in ["ready", "shutter", "taken", "go", "stop", "full"] { let _ = std::fs::remove_file(mark(n)); }
        let stay = stays();
        match Command::new("sh").arg(PHOTO).env("WAIT", "1").env("QUICK", if prepares() { "" } else { "1" }).env("STAY", if stay { "1" } else { "" }).stdin(Stdio::null()).stdout(Stdio::piped()).spawn() {
            Ok(mut child) => {
                let (tx, lines) = std::sync::mpsc::channel();
                let out = child.stdout.take().unwrap();
                std::thread::spawn(move || for l in BufReader::new(out).lines().map_while(Result::ok) { println!("camera: {l}"); if tx.send(l).is_err() { break } });
                self.shot = Some(Shot { child, lines, begun: Instant::now(), ready: false, go: false, shutter: false, taken: false, saved: false, stopped: false, busy: false, stay });
            }
            Err(e) => { println!("camera: {e}"); self.failed += 1 }
        }
    }
    fn toggle(&mut self, audio: &mut Audio) {
        self.open = !self.open;
        println!("camera {}", if self.open { "opens" } else { "closes" });
        audio.play(if self.open { "open" } else { "close" });
        (self.want, self.failed, self.last) = (false, 0, Instant::now());
        self.after = Instant::now();
    }
    /// Before the camera is ready a press is kept; while the last picture is being worked on, two short buzzes say "not yet"
    fn press(&mut self) {
        self.last = Instant::now();
        match &self.shot {
            Some(s) if s.go => if s.taken { buzz(&[20, 20]) },
            // a press kept now would take a picture many seconds later
            Some(s) if s.stay && (s.stopped || exists("full")) => buzz(&[20, 20]),
            _ => self.want = true
        }
    }
    /// Called many times a second while the camera is at work
    fn tick(&mut self, audio: &mut Audio) {
        if self.open && self.last.elapsed() > REST && !self.want { println!("two minutes of rest"); self.toggle(audio) }
        if self.shot.is_none() && self.open && Instant::now() >= self.after {
            if self.failed >= 2 { println!("the camera does not start"); buzz(&[60, 60, 60]); self.toggle(audio); return }
            self.start()
        }
        let Some(s) = &mut self.shot else { return };
        // f.go gone while the program runs: it has begun on the next picture
        // ("ready" is for the case that "taken" came and went while this program was busy)
        if s.stay && s.go && !exists("go") && (s.taken || exists("ready")) { (s.ready, s.go, s.shutter, s.taken, s.begun) = (false, false, false, false, Instant::now()) }
        if !s.ready && exists("ready") { s.ready = true; println!("ready after {:.1} s", s.begun.elapsed().as_secs_f32()) }
        if !s.go && !self.open && std::path::Path::new(SHOT_DIR).exists() {
            // photo.sh clears the directory when it starts, so before "ready" the mark may have to be made again
            if !s.stopped || !s.ready && !exists("stop") { s.stopped = true; let _ = File::create(mark("stop")); }
        }
        if self.open && self.want && s.ready && !s.go && !s.stopped { self.want = false; s.go = File::create(mark("go")).is_ok(); s.begun = Instant::now() }
        if s.go && !s.shutter && exists("shutter") { s.shutter = true; println!("shutter {:.2} s after the press reached it", s.begun.elapsed().as_secs_f32()); audio.play("shutter") }
        if s.shutter && !s.taken && exists("taken") { s.taken = true; self.last = Instant::now(); println!("taken after {:.2} s", s.begun.elapsed().as_secs_f32()); buzz(&[70]) }
        while let Ok(l) = s.lines.try_recv() { s.heard(&l) }
        if let Ok(Some(_)) = s.child.try_wait() {
            while let Ok(l) = s.lines.recv() { s.heard(&l) } // to the end of its output
            if s.busy { self.after = Instant::now() + Duration::from_secs(1) } // somebody else is shooting: wait for them
            else if s.saved { self.failed = 0 } else if s.go { println!("no picture"); buzz(&[60, 60, 60]); self.failed += 1 } else if self.open && !s.stopped { self.failed += 1 }
            if !s.busy { self.last = self.last.max(Instant::now() - REST / 2) }
            self.shot = None;
        }
    }
}

#[derive(Debug, PartialEq)]
enum Press { Once, Twice, Armed, Held, TooLong }
/// The power key, told apart by time alone; `now` counts from the start of the program
#[derive(Default)]
struct Power { down: Option<Duration>, first: Option<Duration>, armed: bool }
impl Power {
    fn key(&mut self, value: i32, now: Duration) -> Option<Press> {
        match value {
            1 => {
                self.armed = false;
                if self.first.is_some_and(|t| now - t < DOUBLE) { self.forget(); return Some(Press::Twice) }
                (self.first, self.down) = (Some(now), Some(now));
                None
            }
            0 => {
                let held = now - self.down.take()?;
                if held < HOLD { return None } // one press: tick says so once no second one can come
                self.first = None;
                Some(if held < TOO_LONG { Press::Held } else { Press::TooLong })
            }
            _ => None,
        }
    }
    fn tick(&mut self, now: Duration) -> Option<Press> {
        if let Some(t) = self.down {
            if now - t >= TOO_LONG { self.forget(); return Some(Press::TooLong) }
            if now - t >= HOLD && !self.armed { self.armed = true; return Some(Press::Armed) }
            return None;
        }
        if self.first.is_some_and(|t| now - t >= DOUBLE) { self.first = None; return Some(Press::Once) }
        None
    }
    fn forget(&mut self) { (self.down, self.first) = (None, None) }
    fn waiting(&self) -> bool { self.down.is_some() || self.first.is_some() }
}

/// Command lines of all processes, the arguments separated by spaces
fn processes() -> Vec<String> {
    let Ok(all) = std::fs::read_dir("/proc") else { return vec![] };
    all.flatten().filter(|e| e.file_name().to_string_lossy().bytes().all(|b| b.is_ascii_digit()))
        .filter_map(|e| std::fs::read(e.path().join("cmdline")).ok()).map(|c| String::from_utf8_lossy(&c).replace('\0', " ")).collect()
}
/// Why the phone is in use. The panel keeps one ordinary SSH session open for as long as it runs, so the sessions of its own
/// agent do not count, or the phone could never sleep; its agent with admin rights (under /run) means somebody unlocked it.
fn in_use(lines: &[String]) -> Option<&'static str> {
    let (mut sessions, mut panels) = (0, 0);
    for line in lines {
        let first = line.split(' ').next().unwrap_or("");
        let program = first.rsplit('/').next().unwrap_or("");
        if matches!(program, "apk" | "mkinitfs" | "boot-deploy") { return Some("packages are being changed") }
        // sshd names the process of each session "sshd-session: user@pts/0", or "@notty" without a terminal
        if first.starts_with("sshd") && line.contains('@') { sessions += 1 }
        if program.starts_with("pp-agent.") && first.contains("/.cache/phone-panel/") { panels += 1 }
    }
    (sessions > panels).then_some("somebody is logged in over SSH")
}
/// The lock of the camera, held over a sleep so that no picture can begin while the phone goes down
fn photo_lock() -> Option<File> {
    let f = std::fs::OpenOptions::new().write(true).create(true).truncate(false).mode(0o600).open(PHOTO_LOCK).ok()?;
    (unsafe { flock(f.as_raw_fd(), 2 | 4) } == 0).then_some(f)
}
fn refuse(audio: &mut Audio, why: &str) {
    println!("stays awake: {why}");
    audio.play("refuse");
    buzz(&[300, 300]);
}
/// Whether a key was pressed or let go within this time; what came is thrown away
fn any_key(keys: &mut [File], within: Duration) -> bool {
    let mut fds: Vec<PollFd> = keys.iter().map(|k| PollFd { fd: k.as_raw_fd(), events: 1, back: 0 }).collect();
    if unsafe { poll(fds.as_mut_ptr(), fds.len(), within.as_millis() as i32) } <= 0 { return false }
    for (k, f) in keys.iter_mut().zip(&fds) { if f.back != 0 { let _ = k.read(&mut [0u8; 24 * 16]); } }
    true
}
/// Whether this key is down at this moment
fn down(device: &File, key: u16) -> bool {
    let mut bits = [0u8; 96];
    (unsafe { ioctl(device.as_raw_fd(), 0x8060_4518u32 as i32, bits.as_mut_ptr()) }) >= 0 && bits[key as usize / 8] >> (key % 8) & 1 == 1
}
#[derive(Debug, PartialEq)]
enum Wake { Short, Held, Other }
/// What a wake was. `touched` tells whether keys were pressed or let go since it was last asked: a press can be over before the
/// phone is fully awake.
fn woken(mut down: impl FnMut() -> bool, mut touched: impl FnMut() -> bool, hold: Duration) -> Wake {
    let begun = Instant::now();
    while !down() {
        if touched() { return Wake::Short }
        if begun.elapsed() > Duration::from_millis(300) { return Wake::Other }
        std::thread::sleep(Duration::from_millis(10));
    }
    let begun = Instant::now();
    while down() {
        if begun.elapsed() >= hold { return Wake::Held }
        std::thread::sleep(Duration::from_millis(10));
    }
    touched();
    Wake::Short
}
/// Announced first, and a key pressed during the announcement calls it off. Returns when the phone is awake again.
fn sleep(audio: &mut Audio, keys: &mut [File], test: bool) {
    if let Some(why) = in_use(&processes()) { return refuse(audio, why) }
    let Some(_held) = photo_lock() else { return refuse(audio, "a picture is being taken") };
    println!("falls asleep");
    audio.play("sleep");
    buzz(&[250, 60]);
    if test { return println!("test: not really") }
    if any_key(keys, Duration::from_millis(1500)) { return println!("stays awake: a key was pressed") }
    if let Some(why) = in_use(&processes()) { return refuse(audio, why) } // somebody may have logged in meanwhile
    // a second handle: asking a device for its keys throws the waiting key events of the same handle away
    let Some(state) = device("pm8941_pwrkey", false) else { return refuse(audio, "the power key cannot be read") };
    loop {
        // s2idle; the write comes back after the wake
        if let Err(e) = std::fs::write("/sys/power/state", "mem") { return refuse(audio, &format!("the kernel did not sleep: {e}")) }
        // the hardware wakes at any touch of power. Whatever else woke the phone (the alarm, the charger) had a reason: it stays awake
        match woken(|| down(&state, KEY_POWER), || any_key(keys, Duration::ZERO), HOLD) {
            Wake::Short => { println!("a short press, sleeps on"); buzz(&[30]); std::thread::sleep(Duration::from_millis(200)) }
            Wake::Held => return println!("woken by power"),
            Wake::Other => return println!("woken by something else"),
        }
    }
}

/// The charge of the battery in per cent
fn charge() -> usize {
    std::fs::read_dir("/sys/class/power_supply").into_iter().flatten().flatten().map(|e| e.path())
        .filter(|p| std::fs::read_to_string(p.join("type")).is_ok_and(|t| t.trim() == "Battery"))
        .find_map(|p| std::fs::read_to_string(p.join("capacity")).ok()?.trim().parse().ok()).unwrap_or(0)
}
/// Connected to Wi-Fi and with a way out through it; nothing is sent
fn online() -> bool {
    std::fs::read_to_string("/sys/class/net/wlan0/carrier").is_ok_and(|t| t.trim() == "1")
        && std::fs::read_to_string("/proc/net/route").is_ok_and(|t| t.lines().any(|l| l.starts_with("wlan0\t00000000\t")))
}
/// One to four short buzzes for the quarters of the charge, and a long one after them when there is no network
fn pulses(charge: usize, online: bool) -> Vec<u16> {
    let mut p = vec![60; charge.div_ceil(25).clamp(1, 4)];
    if !online { p.push(400) }
    p
}
/// What one press says: the charge as buzzes and as the note of its level, and whether the network is there
fn report(audio: &mut Audio) {
    let (charge, online) = (charge(), online());
    println!("battery {charge}%, network {}", if online { "there" } else { "missing" });
    buzz(&pulses(charge, online));
    audio.play(&format!("level{:02}", (charge * sound::LEVELS / 100).clamp(1, sound::LEVELS)));
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let id = a.get(2).map_or("", String::as_str);
    match a.get(1).map(String::as_str) {
        Some("themes") => return for (n, label, _) in sound::THEMES { println!("{n} {} {label}", if n == theme() { "chosen" } else { "-" }) },
        Some("theme") => if let Err(e) = known(id).and_then(|_| keep(THEME, id)) { println!("error: {e}"); std::process::exit(1) } else { return },
        Some(what @ ("prepare" | "sleep")) => match id {
            "" => return println!("{}", if if what == "sleep" { sleeps() } else { prepares() } { "on" } else { "off" }),
            "on" | "off" => if let Err(e) = keep(if what == "sleep" { SLEEP } else { PREPARE }, id) { println!("error: {e}"); std::process::exit(1) } else { return },
            _ => { println!("error: on or off"); std::process::exit(1) }
        },
        Some("stay") => match id {
            "" => return println!("{}", if stays() { "on" } else { "off" }),
            "on" | "off" => if let Err(e) = keep(STAY, id) { println!("error: {e}"); std::process::exit(1) } else { return },
            _ => { println!("error: on or off"); std::process::exit(1) }
        },
        Some("play") => if let Err(e) = demo(id) { println!("error: {e}"); std::process::exit(1) } else { return },
        Some("sounds") => return write_sounds(id).unwrap(), // sounds DIRECTORY: only write them
        _ => {}
    }
    write_sounds(SOUNDS).unwrap();
    // test: keys come as words "power", "hold", "release", "up", "down", "top", "middle", "bottom" from standard input, the real ones stay with the shell
    let test = a.get(1).map(String::as_str) == Some("test");
    let mut keys: Vec<File> = if test { vec![File::open("/dev/stdin").unwrap()] } else { vec![grabbed("pm8941_pwrkey"), grabbed("Volume keys")] };
    if !test { keys.extend(slider()) }
    println!("listening");
    // a camera left waiting by an earlier run of this program would stay on for minutes and keep the next one out
    if exists("wait") && (!exists("go") || exists("stay")) { println!("closing a camera left open"); let _ = File::create(mark("stop")); }
    let mut audio = Audio { sink: SPEAKER, level: 8, checked: None };
    let mut camera = Camera { open: false, want: false, shot: None, last: Instant::now(), failed: 0, after: Instant::now() };
    let (mut power, mut stepped, begun) = (Power::default(), Instant::now(), Instant::now());
    let slept = || std::fs::read_to_string(SLEPT).unwrap_or_default();
    let (mut sleeps_seen, mut woke) = (slept(), None::<Instant>);
    loop {
        let mut fds: Vec<PollFd> = keys.iter().map(|k| PollFd { fd: k.as_raw_fd(), events: 1, back: 0 }).collect();
        let busy = camera.open || camera.shot.is_some();
        // the idle second is for noticing a sleep that somebody else started
        unsafe { poll(fds.as_mut_ptr(), fds.len(), if busy || power.waiting() { 25 } else { 1000 }) };
        let mut got: Vec<(u16, i32)> = vec![];
        for (k, f) in keys.iter_mut().zip(&fds) {
            if f.back == 0 { continue }
            let mut b = [0u8; 24 * 16];
            let n = match k.read(&mut b) { Ok(n) if n > 0 => n, _ if test => std::process::exit(0), r => { println!("a key device is gone: {r:?}"); std::process::exit(1) } };
            if test {
                for w in String::from_utf8_lossy(&b[..n]).split_whitespace() {
                    match w { "power" => got.extend([(KEY_POWER, 1), (KEY_POWER, 0)]), "hold" => got.push((KEY_POWER, 1)), "release" => got.push((KEY_POWER, 0)),
                        "up" => got.push((KEY_VOLUMEUP, 1)), "top" => got.push((SLIDER, 0)), "middle" => got.push((SLIDER, 1)), "bottom" => got.push((SLIDER, 2)), _ => got.push((KEY_VOLUMEDOWN, 1)) }
                }
                continue;
            }
            for e in b[..n].chunks_exact(24) {
                let (kind, code, value) = (u16::from_ne_bytes([e[16], e[17]]), u16::from_ne_bytes([e[18], e[19]]), i32::from_ne_bytes([e[20], e[21], e[22], e[23]]));
                match (kind, code) { (1, _) => got.push((code, value)), (3, ABS_SND_PROFILE) => got.push((SLIDER, value)), _ => {} }
            }
        }
        // the press that woke the phone must not count as a command: forget it, and whatever follows within a second
        let count = slept();
        if count != sleeps_seen {
            (sleeps_seen, woke) = (count, Some(Instant::now()));
            power.forget();
            println!("awake again");
            audio.checked = None;
            audio.play("wake");
            buzz(&[60, 60, 250]);
        }
        let waking = woke.is_some_and(|t| t.elapsed() < Duration::from_secs(1));
        let mut presses: Vec<Press> = vec![];
        for (key, value) in got {
            match (key, value) {
                (SLIDER, v @ 0..=2) => mode(v as usize),
                (KEY_POWER, _) if !waking => presses.extend(power.key(value, begun.elapsed())),
                (KEY_VOLUMEUP | KEY_VOLUMEDOWN, 1) if camera.open => camera.press(),
                // held down: a step every fifth of a second
                (KEY_VOLUMEUP | KEY_VOLUMEDOWN, v @ (1 | 2)) if !camera.open && (v == 1 || stepped.elapsed() > Duration::from_millis(200)) => { stepped = Instant::now(); audio.step(key == KEY_VOLUMEUP) }
                _ => {}
            }
        }
        presses.extend(power.tick(begun.elapsed()));
        let at_work = camera.open || camera.shot.is_some();
        for press in presses {
            match press {
                Press::Twice => camera.toggle(&mut audio),
                Press::Once if !camera.open => report(&mut audio),
                Press::Armed if sleeps() => buzz(&[120]),
                Press::Held if sleeps() && at_work => refuse(&mut audio, "the camera is at work"),
                // the key is up again here: letting go after the sleep would wake the phone at once
                Press::Held if sleeps() => sleep(&mut audio, &mut keys, test),
                Press::TooLong if sleeps() => buzz(&[20, 20]),
                _ => {}
            }
        }
        camera.tick(&mut audio);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ms(n: u64) -> Duration { Duration::from_millis(n) }
    /// (time, 1 down or 0 up) fed to the key while the clock runs in steps of 20 ms
    fn presses(events: &[(u64, i32)]) -> Vec<Press> {
        let (mut key, mut out) = (Power::default(), vec![]);
        for t in (0..12000).step_by(20) {
            for e in events.iter().filter(|e| e.0 == t) { out.extend(key.key(e.1, ms(t))) }
            out.extend(key.tick(ms(t)));
        }
        out
    }

    #[test]
    fn one_press_is_told_only_when_no_second_can_come() {
        let mut key = Power::default();
        key.key(1, ms(0));
        key.key(0, ms(100));
        assert_eq!(key.tick(ms(480)), None);
        assert_eq!(key.tick(ms(500)), Some(Press::Once));
        assert_eq!(key.tick(ms(900)), None);
    }

    #[test]
    fn two_presses_open_the_camera_and_say_nothing_else() {
        assert_eq!(presses(&[(0, 1), (100, 0), (300, 1), (400, 0)]), [Press::Twice]);
        assert_eq!(presses(&[(0, 1), (100, 0), (300, 1), (4000, 0)]), [Press::Twice]);
        assert_eq!(presses(&[(0, 1), (100, 0), (600, 1), (700, 0)]), [Press::Once, Press::Once]);
    }

    #[test]
    fn only_a_long_press_wakes() {
        let hold = ms(100);
        let pressed = |n: u32| { let mut left = n; move || { left = left.saturating_sub(1); left > 0 } };
        assert_eq!(woken(pressed(3), || false, hold), Wake::Short);
        assert_eq!(woken(|| true, || false, hold), Wake::Held);
        assert_eq!(woken(|| false, || true, hold), Wake::Short); // over before the phone was awake
        assert_eq!(woken(|| false, || false, hold), Wake::Other);
    }

    #[test]
    fn sleep_needs_a_hold_that_ends() {
        assert_eq!(presses(&[(0, 1), (1000, 0)]), [Press::Once]);
        assert_eq!(presses(&[(0, 1), (5000, 0)]), [Press::Armed, Press::Held]);
        assert_eq!(presses(&[(0, 1), (9000, 0)]), [Press::Armed, Press::TooLong]);
        assert_eq!(presses(&[(0, 1)]), [Press::Armed, Press::TooLong]);
    }

    #[test]
    fn the_panel_alone_does_not_keep_the_phone_awake_but_people_and_packages_do() {
        let lines = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let panel = ["sshd-session: user [priv] ", "sshd-session: user@notty ", "/home/user/.cache/phone-panel/pp-agent.0123 ",
            "sshd: /usr/sbin/sshd [listener] 0 of 10-100 startups "];
        assert_eq!(in_use(&lines(&panel)), None);
        let mut person = lines(&panel);
        person.push("sshd-session: user@pts/0 ".into());
        assert!(in_use(&person).is_some());
        // the panel with admin rights: its agent runs from /run
        assert!(in_use(&lines(&["sshd-session: user@notty ", "/run/phone-panel/pp-agent.0123 "])).is_some());
        assert!(in_use(&lines(&["/sbin/apk upgrade "])).is_some());
    }

    #[test]
    fn the_report_counts_quarters_and_marks_a_missing_network() {
        assert_eq!(pulses(0, true), [60]);
        assert_eq!(pulses(26, true), [60, 60]);
        assert_eq!(pulses(100, false), [60, 60, 60, 60, 400]);
    }
}
