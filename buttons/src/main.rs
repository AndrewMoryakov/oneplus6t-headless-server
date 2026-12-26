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
//! With the camera driver loaded it stays awake all the same, unless the file says "on camera" (written by hand, for a trial).
//! phone-buttons themes | theme ID | play ID: list the sets of sounds, choose one, play a few of its sounds.
//! phone-buttons signals | signal EVENT sound|buzz VALUE | try EVENT: what sounds and buzzes on each event, change it,
//! have the phone give one event's signal as it is set.
//! phone-buttons stay [on|off]: "on" keeps the camera open after a picture, the pictures are developed meanwhile; "off" is
//! the default.
//!
//! The camera is a separate program, /opt/phone-camera/photo.sh, started with WAIT=1. They talk through files in SHOT_DIR:
//! f.ready (it can shoot at once), f.go and f.stop (ours), f.shutter (exposure begins), f.taken (the last frame is in).
//! With STAY=1 the same program takes picture after picture: it removes f.go when it gets ready for the next one, and
//! f.full says that the pictures waiting to be developed leave no room for another.
mod signals;
mod sound;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::os::unix::fs::OpenOptionsExt;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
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
/// Loaded by the first photo and there until a restart. It has no code for sleep, and sleep with it was never tried
const CAMERA_DRIVER: &str = "/sys/module/spectra_camera";
/// The camera makes it before it lights the lamp; it is removed when the lamp is put out
const LAMP_MARK: &str = "/run/a11/data/lamp-lit";
const LEDS: &str = "/sys/class/leds";
/// The power key and the volume keys of this phone
const KEYS: [&str; 2] = ["pm8941_pwrkey", "Volume keys"];
/// Systemd does not start the program again after this exit (RestartPreventExitStatus in the unit)
const NO_KEYS: i32 = 78;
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
/// Power and volume, both grabbed or neither: a power key held by a program that cannot go on is dead. None: one of the
/// two is not there
fn claim<T>(mut find: impl FnMut(&str) -> Option<T>, mut grab: impl FnMut(&T) -> bool, mut wait: impl FnMut()) -> Option<[T; 2]> {
    let (mut missing, mut told) = (0, false);
    // at a start of the phone the devices may come late: they get a minute
    while missing < 30 {
        if let [Some(power), Some(volume)] = KEYS.map(&mut find) {
            // closing a file lets its key go, so a refusal of the second frees the first
            if grab(&power) && grab(&volume) { return Some([power, volume]) }
            if !told { println!("the keys are held by another program, waiting"); told = true }
            missing = 0;
        } else { missing += 1 }
        wait();
    }
    None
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
/// Where the slider stands, 0 at the top; asking leaves its events alone
fn place() -> Option<usize> {
    let f = device("Alert slider", false)?;
    let mut info = [0i32; 6]; // struct input_absinfo
    (unsafe { ioctl(f.as_raw_fd(), 0x8018_4562u32 as i32, info.as_mut_ptr()) } == 0 && (0..3).contains(&info[0])).then_some(info[0] as usize)
}
/// What to apply after a sleep: a place the slider has been moved to. Unmoved, what the panel chose holds
fn moved(before: Option<usize>, after: Option<usize>) -> Option<usize> { after.filter(|a| before.is_some_and(|b| b != *a)) }
/// The last thing touched decides, the slider or the panel
fn mode(place: usize) {
    let (name, pulses) = MODES[place];
    let done = Command::new(MODE).args(["set", name]).stdin(Stdio::null()).status().is_ok_and(|s| s.success());
    // "CHOSEN APPLIED": performance is kept but not at work while there is no charger, one longer buzz more says so
    let held = done && Command::new(MODE).arg("status").output().is_ok_and(|o| String::from_utf8_lossy(&o.stdout).split_whitespace().nth(1).is_some_and(|m| m != name));
    println!("mode {name}{}", if !done { ": failed" } else if held { ": waits for the charger" } else { "" });
    if on("mode").1 { buzz(if !done { &[300] } else if held { &[40, 40, 40, 300] } else { pulses }) }
}

/// Between the pulses of a signal
const CLOSE: Duration = Duration::from_millis(130);
/// Between the pulses that tell the charge: they are counted by feel
const APART: Duration = Duration::from_millis(400);
/// The charge is being buzzed: a second report would fall into the gaps of the first and spoil the count
static TELLING: AtomicBool = AtomicBool::new(false);

/// A signal, without waiting for it to end
fn buzz(pulses: &[u16]) {
    let pulses = pulses.to_vec();
    std::thread::spawn(move || pulse(&pulses, CLOSE));
}

/// The vibration motor: pulses of a length in milliseconds, this far from each other
fn pulse(pulses: &[u16], gap: Duration) {
    let Some(mut f) = device("spmi_haptics", true) else { return println!("no vibration motor") };
    for (i, ms) in pulses.iter().enumerate() {
        if i > 0 { std::thread::sleep(gap) }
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
}

/// A program of the phone's user: the sound server belongs to that account
fn as_user(program: &str) -> Command {
    let mut c = Command::new(program);
    c.uid(USER).gid(USER).env("XDG_RUNTIME_DIR", format!("/run/user/{USER}")).env("HOME", "/home/user").stdin(Stdio::null()).stderr(Stdio::null());
    c
}
fn settings() -> String { std::fs::read_to_string(signals::FILE).unwrap_or_default() }
/// Whether an event sounds, whether it buzzes
fn on(id: &str) -> (bool, bool) { let (sound, buzz) = signals::of(&settings(), id); (sound != "-", buzz != "-") }
/// The sound and the buzz of an event, as the owner has set them; read each time, so a change takes hold at once
fn signal(audio: &mut Audio, id: &str) {
    let (sound, motor) = signals::of(&settings(), id);
    if sound != "-" { audio.play(sound) }
    // the camera may be closed in the middle of a burst: its own buzz, if one is chosen, would be in the frames
    if !signals::pulses(motor).is_empty() && !(matches!(id, "open" | "close") && taking()) { buzz(signals::pulses(motor)) }
}
/// Frames are coming in or about to: from the press that reached the camera, whoever made it, to the last of them
fn taking() -> bool { (exists("go") || exists("shutter")) && !exists("taken") && photo_lock().is_none() }
/// Whether a charger or a computer gives power; None where the phone does not tell
fn powered() -> Option<bool> {
    std::fs::read_dir("/sys/class/power_supply").ok()?.flatten().map(|e| e.path())
        .filter(|p| std::fs::read_to_string(p.join("type")).is_ok_and(|t| t.trim() != "Battery"))
        .filter_map(|p| std::fs::read_to_string(p.join("online")).ok().map(|t| t.trim() != "0"))
        .reduce(|a, b| a || b)
}
/// One event's signal as it is set, given to the end: for the panel's "listen"
fn try_event(id: &str) -> Result<(), String> {
    signals::event(id).ok_or("no such event")?;
    // a buzz would be in the frames, or pass for a shaking hand while the camera waits to take them
    if photo_lock().is_none() && !exists("taken") { return Err("the camera is at work".into()) }
    let (sound, motor) = signals::of(&settings(), id);
    if sound == "-" && matches!(motor, "-") { return Err("this event is silent".into()) }
    let mut audio = Audio { sink: SPEAKER, level: 0, checked: None };
    audio.look();
    let (name, pulses, gap) = match id {
        "volume" => (format!("level{:02}", audio.level.max(1)), vec![], CLOSE),
        "charge" => (format!("level{:02}", (charge() * sound::LEVELS / 100).clamp(1, sound::LEVELS)), if motor == "-" { vec![] } else { self::pulses(charge(), online()) }, APART),
        "mode" => (String::new(), vec![40, 40], CLOSE),
        _ => (sound.to_owned(), signals::pulses(motor).to_vec(), CLOSE),
    };
    let mut playing = None;
    if sound != "-" {
        if audio.checked.is_none() { return Err("the sound server does not answer".into()) }
        if audio.level == 0 { return Err("the volume is zero".into()) }
        playing = Some(as_user("paplay").args(["--latency-msec=30", "-d", audio.sink, &format!("{SOUNDS}/{}/{name}.wav", theme())]).spawn().map_err(|e| e.to_string())?);
    }
    if !pulses.is_empty() { pulse(&pulses, gap) }
    match playing.map(|mut c| c.wait()) { Some(Ok(done)) if !done.success() => Err("the sound did not play".into()), _ => Ok(()) }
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
/// Only an explicit "on": a phone that cannot be read from must stay reachable. "on camera" is on too
fn sleep_word() -> String { std::fs::read_to_string(SLEEP).unwrap_or_default().trim().to_owned() }
fn switched_on(word: &str) -> bool { matches!(word, "on" | "on camera") }
fn sleeps() -> bool { switched_on(&sleep_word()) }
/// Why the phone, sleep switched on by this word, still must not sleep with what it has loaded
fn unfit(driver: bool, word: &str) -> Option<&'static str> { (driver && word != "on camera").then_some("the camera driver is loaded and has no code for sleep") }
fn stays() -> bool { std::fs::read_to_string(STAY).map_or(false, |t| t.trim() == "on") }
/// Opening, shot, closing and four volume levels of a set, through the phone's speaker at its present volume
fn demo(id: &str) -> Result<(), String> {
    known(id)?;
    let mut audio = Audio { sink: SPEAKER, level: 0, checked: None };
    audio.look();
    if audio.checked.is_none() { return Err("the sound server does not answer".into()) }
    if audio.level == 0 { return Err("the volume is zero".into()) }
    for name in ["open", "shutter", "ready", "close", "level02", "level05", "level08", "level11"] {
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
        // at zero the motor is the only way to say so
        if self.level == 0 { buzz(&[25]) } else if on("volume").0 { self.play(&format!("level{:02}", self.level)) }
    }
}

struct Shot { child: Child, lines: std::sync::mpsc::Receiver<String>, begun: Instant, ready: bool, go: bool, shutter: bool, taken: bool, saved: bool, stopped: bool, busy: bool, lost: bool, stay: bool }
impl Shot {
    /// the signal this line calls for
    fn heard(&mut self, l: &str) -> Option<&'static str> {
        self.saved |= l.starts_with("photo ");
        self.busy |= l == BUSY;
        if l.starts_with("photo ") { return Some("ready") }
        // the program goes on to the next picture, so a lost one has to be told at once
        let lost = self.stay && l.starts_with("error: ") && l != BUSY;
        self.lost |= lost;
        lost.then_some("failed")
    }
    /// between the press that reached the camera and the last frame: no sound but the shutter's then
    fn exposing(&self) -> bool { self.go && !self.taken }
}
/// `others`: somebody else's picture, the panel's for one, holds the camera
struct Camera { open: bool, want: bool, shot: Option<Shot>, last: Instant, failed: u32, after: Instant, others: bool, owed: Vec<&'static str> }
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
                self.shot = Some(Shot { child, lines, begun: Instant::now(), ready: false, go: false, shutter: false, taken: false, saved: false, stopped: false, busy: false, lost: false, stay });
            }
            Err(e) => { println!("camera: {e}"); self.failed += 1 }
        }
    }
    fn toggle(&mut self, audio: &mut Audio) {
        self.open = !self.open;
        println!("camera {}", if self.open { "opens" } else { "closes" });
        signal(audio, if self.open { "open" } else { "close" });
        (self.want, self.failed, self.last, self.others) = (false, 0, Instant::now(), false);
        self.after = Instant::now();
    }
    /// Before the camera is ready a press is kept; while the last picture is being worked on, or somebody else's holds the
    /// camera, it is refused. Returns the event to signal
    fn press(&mut self) -> Option<&'static str> {
        self.last = Instant::now();
        match &self.shot {
            Some(s) if s.go => s.taken.then_some("busy"),
            // a press kept now would take a picture many seconds later
            Some(s) if s.busy || s.stay && (s.stopped || exists("full")) => Some("busy"),
            _ if self.others => Some("busy"),
            _ => (!std::mem::replace(&mut self.want, true)).then_some("pressed"),
        }
    }
    /// What became due while nothing may sound or buzz is given when the frames are in
    fn settle(&mut self, audio: &mut Audio) {
        if self.owed.is_empty() || self.shot.as_ref().is_some_and(Shot::exposing) || taking() { return }
        for id in std::mem::take(&mut self.owed) { println!("signal: {id}"); signal(audio, id) }
    }
    fn tick(&mut self, audio: &mut Audio) {
        self.work(audio);
        self.settle(audio);
    }
    /// Called many times a second while the camera is at work
    fn work(&mut self, audio: &mut Audio) {
        if self.open && self.last.elapsed() > REST && !self.want { println!("two minutes of rest"); self.toggle(audio) }
        if self.shot.is_none() && self.open && Instant::now() >= self.after {
            if self.failed >= 2 { println!("the camera does not start"); signal(audio, "failed"); self.toggle(audio); return }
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
        if self.open && self.want && s.ready && !s.go && !s.stopped { self.want = false; s.go = File::create(mark("go")).is_ok(); s.lost = false; s.begun = Instant::now() }
        if s.go && !s.shutter && exists("shutter") { s.shutter = true; println!("shutter {:.2} s after the press reached it", s.begun.elapsed().as_secs_f32()); signal(audio, "shutter") }
        if s.shutter && !s.taken && exists("taken") { s.taken = true; self.last = Instant::now(); println!("taken after {:.2} s", s.begun.elapsed().as_secs_f32()); signal(audio, "taken") }
        while let Ok(l) = s.lines.try_recv() { self.owed.extend(s.heard(&l)) }
        // a refused photo.sh is gone at once: one that is ready, or still there after a second, has the camera itself
        if !s.busy && (s.ready || s.begun.elapsed() > Duration::from_secs(1)) { self.others = false }
        if let Ok(Some(_)) = s.child.try_wait() {
            while let Ok(l) = s.lines.recv() { self.owed.extend(s.heard(&l)) } // to the end of its output
            // somebody else is shooting: wait for them, and keep no press for the time after
            if s.busy { self.after = Instant::now() + Duration::from_secs(1); self.others = true; if std::mem::take(&mut self.want) { signal(audio, "busy") } }
            else if s.saved { self.failed = 0 } else if s.go { println!("no picture"); if !s.lost { self.owed.push("failed") } self.failed += 1 } else if self.open && !s.stopped { self.failed += 1 }
            if !s.busy { self.last = self.last.max(Instant::now() - REST / 2) }
            self.shot = None;
            unlight(LAMP_MARK, LEDS, PHOTO_LOCK); // it may have been killed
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
fn photo_lock() -> Option<File> { lock_at(PHOTO_LOCK) }
fn lock_at(path: &str) -> Option<File> {
    let f = std::fs::OpenOptions::new().write(true).create(true).truncate(false).mode(0o600).open(path).ok()?;
    (unsafe { flock(f.as_raw_fd(), 2 | 4) } == 0).then_some(f)
}
/// A lamp left lit by a camera that died: the camera's mark is there and nobody holds the camera. A lamp lit by hand, in
/// the panel, has no mark and stays
fn unlight(mark: &str, leds: &str, lock: &str) {
    if !std::path::Path::new(mark).exists() { return }
    // held while the lamp goes out: no camera begins to use it meanwhile
    let Some(_held) = lock_at(lock) else { return };
    for led in std::fs::read_dir(leds).into_iter().flatten().flatten().filter(|e| e.file_name().to_string_lossy().ends_with(":flash")) {
        let _ = std::fs::write(led.path().join("brightness"), "0");
    }
    let _ = std::fs::remove_file(mark);
    println!("the camera left the lamp on: switched off");
}
fn refuse(audio: &mut Audio, why: &str) {
    println!("stays awake: {why}");
    signal(audio, "awake");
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
    if let Some(why) = unfit(std::path::Path::new(CAMERA_DRIVER).exists(), &sleep_word()) { return refuse(audio, why) }
    if let Some(why) = in_use(&processes()) { return refuse(audio, why) }
    let Some(_held) = photo_lock() else { return refuse(audio, "a picture is being taken") };
    println!("falls asleep");
    signal(audio, "sleep");
    if test { return println!("test: not really") }
    if any_key(keys, Duration::from_millis(1500)) { return println!("stays awake: a key was pressed") }
    if let Some(why) = in_use(&processes()) { return refuse(audio, why) } // somebody may have logged in meanwhile
    // a second handle: asking a device for its keys throws the waiting key events of the same handle away
    let Some(state) = device(KEYS[0], false) else { return refuse(audio, "the power key cannot be read") };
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
    let (sounds, buzzes) = on("charge");
    let told = pulses(charge, online);
    if buzzes && !TELLING.swap(true, Ordering::SeqCst) {
        std::thread::spawn(move || { pulse(&told, APART); TELLING.store(false, Ordering::SeqCst) });
    }
    if sounds { audio.play(&format!("level{:02}", (charge * sound::LEVELS / 100).clamp(1, sound::LEVELS))) }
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
        Some("signals") => return print!("{}", signals::listing(&settings())),
        Some("signal") => {
            let word = |n: usize| a.get(n).map_or("", String::as_str);
            if let Err(e) = signals::changed(&settings(), id, word(3), word(4)).and_then(|t| keep(signals::FILE, &t)) { println!("error: {e}"); std::process::exit(1) }
            return;
        }
        Some("try") => if let Err(e) = try_event(id) { println!("error: {e}"); std::process::exit(1) } else { return },
        Some("sounds") => return write_sounds(id).unwrap(), // sounds DIRECTORY: only write them
        None | Some("test") => {}
        // a mistyped word must not start a second service that fights for the keys
        Some(_) => { println!("error: no such command"); std::process::exit(1) }
    }
    write_sounds(SOUNDS).unwrap();
    // before the keys: it matters without them too
    unlight(LAMP_MARK, LEDS, PHOTO_LOCK);
    // test: keys come as words "power", "hold", "release", "up", "down", "top", "middle", "bottom" from standard input, the real ones stay with the shell
    let test = a.get(1).map(String::as_str) == Some("test");
    let mut keys: Vec<File> = if test { vec![File::open("/dev/stdin").unwrap()] } else {
        let grab = |f: &File| unsafe { ioctl(f.as_raw_fd(), 0x4004_4590, 1i32) } == 0;
        match claim(|name| device(name, false), grab, || std::thread::sleep(Duration::from_secs(2))) {
            Some(both) => both.into(),
            None => { println!("no {} or no {} on this phone: no key is taken, leaving", KEYS[0], KEYS[1]); std::process::exit(NO_KEYS) }
        }
    };
    if !test { keys.extend(slider()) }
    println!("listening");
    // a camera left waiting by an earlier run of this program would stay on for minutes and keep the next one out
    if exists("wait") && (!exists("go") || exists("stay")) { println!("closing a camera left open"); let _ = File::create(mark("stop")); }
    let mut audio = Audio { sink: SPEAKER, level: 8, checked: None };
    let mut camera = Camera { open: false, want: false, shot: None, last: Instant::now(), failed: 0, after: Instant::now(), others: false, owed: vec![] };
    let (mut power, mut stepped, begun) = (Power::default(), Instant::now(), Instant::now());
    let slept = || std::fs::read_to_string(SLEPT).unwrap_or_default();
    let (mut sleeps_seen, mut woke) = (slept(), None::<Instant>);
    let (mut fed, mut looked) = (powered(), Instant::now());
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
            signal(&mut audio, "wake");
        }
        let waking = woke.is_some_and(|t| t.elapsed() < Duration::from_secs(1));
        let mut presses: Vec<Press> = vec![];
        for (key, value) in got {
            match (key, value) {
                (SLIDER, v @ 0..=2) => mode(v as usize),
                (KEY_POWER, _) if !waking => presses.extend(power.key(value, begun.elapsed())),
                (KEY_VOLUMEUP | KEY_VOLUMEDOWN, 1) if camera.open => if let Some(id) = camera.press() { signal(&mut audio, id) },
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
                Press::Held if sleeps() => {
                    let was = place();
                    sleep(&mut audio, &mut keys, test);
                    // what the slider said meanwhile was read and thrown away, or waits: where it stands now counts, if moved
                    if let Some(slider) = keys.get_mut(2..) { any_key(slider, Duration::ZERO); }
                    if let Some(p) = moved(was, place()) { mode(p) }
                }
                Press::TooLong if sleeps() => buzz(&[20, 20]),
                _ => {}
            }
        }
        if looked.elapsed() >= Duration::from_secs(2) {
            looked = Instant::now();
            let now = powered();
            if let (Some(was), Some(is)) = (fed, now) { if was != is { camera.owed.push(if is { "plugged" } else { "unplugged" }) } }
            fed = now.or(fed);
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
    fn sleep_with_the_camera_driver_needs_its_own_words() {
        assert!(switched_on("on") && switched_on("on camera") && !switched_on("off") && !switched_on(""));
        assert!(unfit(true, "on").is_some());
        assert_eq!(unfit(true, "on camera"), None);
        assert_eq!(unfit(false, "on"), None);
        assert_eq!(unfit(false, "on camera"), None);
    }

    #[test]
    fn only_a_moved_slider_is_applied_after_a_sleep() {
        assert_eq!(moved(Some(0), Some(2)), Some(2));
        assert_eq!(moved(Some(1), Some(1)), None); // what the panel chose holds
        assert_eq!(moved(None, Some(1)), None);
        assert_eq!(moved(Some(1), None), None);
    }

    #[test]
    fn keys_are_taken_both_or_neither() {
        use std::cell::{Cell, RefCell};
        use std::rc::Rc;
        /// A device that lets its grab go when it is closed
        struct Dev(String, Rc<RefCell<Vec<String>>>);
        impl Drop for Dev { fn drop(&mut self) { self.1.borrow_mut().retain(|n| *n != self.0) } }
        let held = Rc::new(RefCell::new(vec![]));
        let grab = |d: &Dev| { d.1.borrow_mut().push(d.0.clone()); true };
        // no volume keys: nothing is ever grabbed, and it ends
        let mut grabs = 0;
        let found = claim(|n| (n == KEYS[0]).then(|| Dev(n.into(), held.clone())), |d| { grabs += 1; grab(d) }, || ());
        assert!(found.is_none() && grabs == 0);
        // the volume keys come late and are refused once: the power key is not kept while waiting
        let (round, refused) = (Cell::new(0), Cell::new(false));
        let found = claim(|n| (n == KEYS[0] || round.get() > 2).then(|| Dev(n.into(), held.clone())),
            |d| if d.0 == KEYS[1] && !refused.replace(true) { false } else { grab(d) },
            || { assert!(held.borrow().is_empty()); round.set(round.get() + 1) });
        assert!(found.is_some());
        assert_eq!(*held.borrow(), KEYS);
    }

    #[test]
    fn a_press_is_not_kept_while_somebody_else_holds_the_camera() {
        let shot = |program: &[&str], says: Option<&str>, age| {
            let (tx, lines) = std::sync::mpsc::channel();
            if let Some(l) = says { tx.send(l.to_string()).unwrap() }
            let child = Command::new(program[0]).args(&program[1..]).spawn().unwrap();
            Shot { child, lines, begun: Instant::now() - ms(age), ready: false, go: false, shutter: false, taken: false, saved: false, stopped: false, busy: false, lost: false, stay: false }
        };
        let mut audio = Audio { sink: SPEAKER, level: 0, checked: None };
        // pressed before anybody knew: dropped when the camera turns out to be taken
        let mut camera = Camera { open: true, want: true, shot: Some(shot(&["true"], Some(BUSY), 0)), last: Instant::now(), failed: 0, after: Instant::now(), others: false, owed: vec![] };
        while camera.shot.is_some() { camera.tick(&mut audio) }
        assert!(!camera.want && camera.failed == 0);
        // between the tries
        assert_eq!(camera.press(), Some("busy"));
        assert!(!camera.want);
        // a try that lasts has the camera: presses are kept again
        camera.shot = Some(shot(&["sleep", "5"], None, 2000));
        camera.tick(&mut audio);
        // kept once: a second press must not sound like a second picture
        assert_eq!((camera.press(), camera.press()), (Some("pressed"), None));
        assert!(camera.want);
        let mut left = camera.shot.take().unwrap().child;
        let _ = (left.kill(), left.wait());
    }

    #[test]
    fn ready_waits_while_the_next_picture_is_taken() {
        let (tx, lines) = std::sync::mpsc::channel();
        let child = Command::new("sleep").arg("5").spawn().unwrap();
        let mut shot = Shot { child, lines, begun: Instant::now(), ready: true, go: true, shutter: false, taken: false, saved: false, stopped: false, busy: false, lost: false, stay: true };
        assert!(shot.heard("photo /a.jpg") == Some("ready") && shot.saved && shot.heard("processing").is_none());
        assert_eq!((shot.heard("error: processing failed"), shot.heard(BUSY)), (Some("failed"), None));
        tx.send("photo /b.jpg".to_string()).unwrap();
        let mut audio = Audio { sink: SPEAKER, level: 0, checked: None };
        let mut camera = Camera { open: false, want: false, shot: Some(shot), last: Instant::now(), failed: 0, after: Instant::now(), others: false, owed: vec![] };
        // the frames are still coming in: kept
        camera.shot.as_mut().unwrap().stopped = true;
        camera.tick(&mut audio);
        assert_eq!(camera.owed, ["ready"]);
        camera.shot.as_mut().unwrap().taken = true;
        camera.settle(&mut audio);
        assert!(camera.owed.is_empty());
        let mut left = camera.shot.take().unwrap().child;
        let _ = (left.kill(), left.wait());
    }

    /// The camera program says why and ends: one signal for the lost picture, not one for each
    #[test]
    fn a_lost_picture_is_told_once() {
        for (line, stay) in [(Some("error: the camera gave no frames"), true), (None, true), (Some("error: processing failed"), false)] {
            let (tx, lines) = std::sync::mpsc::channel();
            let mut child = Command::new("true").spawn().unwrap();
            child.wait().unwrap();
            let shot = Shot { child, lines, begun: Instant::now(), ready: true, go: true, shutter: false, taken: false, saved: false, stopped: false, busy: false, lost: false, stay };
            line.map(|l| tx.send(l.to_string()).unwrap());
            drop(tx);
            let mut audio = Audio { sink: SPEAKER, level: 0, checked: None };
            let mut camera = Camera { open: false, want: false, shot: Some(shot), last: Instant::now(), failed: 0, after: Instant::now(), others: false, owed: vec![] };
            camera.work(&mut audio);
            assert_eq!(camera.owed, ["failed"], "{line:?} stay {stay}");
        }
    }

    #[test]
    fn only_a_lamp_the_camera_left_is_put_out() {
        let dir = std::env::temp_dir().join(format!("pb-lamp-{}", std::process::id()));
        let at = |n: &str| dir.join(n).to_str().unwrap().to_owned();
        for led in ["white:flash", "green:status"] {
            std::fs::create_dir_all(dir.join("leds").join(led)).unwrap();
            std::fs::write(dir.join("leds").join(led).join("brightness"), "255").unwrap();
        }
        let lit = |led: &str| std::fs::read_to_string(dir.join("leds").join(led).join("brightness")).unwrap() == "255";
        let (mark, leds, lock) = (at("lamp-lit"), at("leds"), at("lock"));
        unlight(&mark, &leds, &lock); // no mark: lit by hand
        assert!(lit("white:flash"));
        std::fs::write(&mark, "").unwrap();
        let camera = lock_at(&lock).unwrap();
        unlight(&mark, &leds, &lock); // a camera at work
        assert!(lit("white:flash"));
        drop(camera);
        // a program another test is just starting holds a copy of every open file for a moment
        while lock_at(&lock).is_none() { std::thread::sleep(ms(1)) }
        unlight(&mark, &leds, &lock);
        assert!(!lit("white:flash") && lit("green:status") && !std::path::Path::new(&mark).exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_report_counts_quarters_and_marks_a_missing_network() {
        assert_eq!(pulses(0, true), [60]);
        assert_eq!(pulses(26, true), [60, 60]);
        assert_eq!(pulses(100, false), [60, 60, 60, 60, 400]);
    }
}
