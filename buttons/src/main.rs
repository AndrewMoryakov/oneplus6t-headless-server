//! phone-buttons: camera and volume on the keys of a phone without a screen.
//! Power twice opens the camera, a volume key then takes the picture, power twice again (or two minutes of rest) closes it.
//! Without the camera the volume keys set the speaker, one step a press, every level with its own note.
//! Runs as root: it takes the keys for itself (EVIOCGRAB), so the phone's shell does not act on them too.
//!
//! phone-buttons prepare [on|off]: "off" has the camera set up everything when it opens, so a picture begins right after the
//! press; "on" (the default) sets it up and lets it settle after the press.
//! phone-buttons themes | theme ID | play ID: list the sets of sounds, choose one, play a few of its sounds.
//!
//! The camera is a separate program, /opt/phone-camera/photo.sh, started with WAIT=1. They talk through files in SHOT_DIR:
//! f.ready (it can shoot at once), f.go and f.stop (ours), f.shutter (exposure begins), f.taken (the last frame is in).
mod sound;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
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
const SPEAKER: &str = "alsa_output.platform-sound.HiFi__Speaker__sink";
const HEADPHONES: &str = "alsa_output.platform-sound.HiFi__Headphones__sink";
const USER: u32 = 10000;
/// Two presses of the power key within this time are one double press
const DOUBLE: Duration = Duration::from_millis(500);
/// An open camera keeps the sensor running and drains the battery
const REST: Duration = Duration::from_secs(120);
const KEY_VOLUMEDOWN: u16 = 114;
const KEY_VOLUMEUP: u16 = 115;
const KEY_POWER: u16 = 116;

extern "C" {
    fn ioctl(fd: i32, request: i32, ...) -> i32;
    fn poll(fds: *mut PollFd, n: usize, ms: i32) -> i32;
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

/// The vibration motor: pulses of a length in milliseconds
fn buzz(pulses: &'static [u16]) {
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

struct Shot { child: Child, lines: std::sync::mpsc::Receiver<String>, begun: Instant, ready: bool, go: bool, shutter: bool, taken: bool, saved: bool, stopped: bool, busy: bool }
struct Camera { open: bool, want: bool, shot: Option<Shot>, last: Instant, failed: u32, after: Instant }
fn mark(n: &str) -> String { format!("{SHOT_DIR}/f.{n}") }
fn exists(n: &str) -> bool { std::path::Path::new(&mark(n)).exists() }
impl Camera {
    fn start(&mut self) {
        // old marks of a finished shot must not be taken for new ones; photo.sh makes the directory anew
        for n in ["ready", "shutter", "taken", "go", "stop"] { let _ = std::fs::remove_file(mark(n)); }
        match Command::new("sh").arg(PHOTO).env("WAIT", "1").env("QUICK", if prepares() { "" } else { "1" }).stdin(Stdio::null()).stdout(Stdio::piped()).spawn() {
            Ok(mut child) => {
                let (tx, lines) = std::sync::mpsc::channel();
                let out = child.stdout.take().unwrap();
                std::thread::spawn(move || for l in BufReader::new(out).lines().map_while(Result::ok) { println!("camera: {l}"); if tx.send(l).is_err() { break } });
                self.shot = Some(Shot { child, lines, begun: Instant::now(), ready: false, go: false, shutter: false, taken: false, saved: false, stopped: false, busy: false });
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
        match &self.shot { Some(s) if s.go => if s.taken { buzz(&[20, 20]) }, _ => self.want = true }
    }
    /// Called many times a second while the camera is at work
    fn tick(&mut self, audio: &mut Audio) {
        if self.open && self.last.elapsed() > REST && !self.want { println!("two minutes of rest"); self.toggle(audio) }
        if self.shot.is_none() && self.open && Instant::now() >= self.after {
            if self.failed >= 2 { println!("the camera does not start"); buzz(&[60, 60, 60]); self.toggle(audio); return }
            self.start()
        }
        let Some(s) = &mut self.shot else { return };
        if !s.ready && exists("ready") { s.ready = true; println!("ready after {:.1} s", s.begun.elapsed().as_secs_f32()) }
        if !s.go && !self.open && std::path::Path::new(SHOT_DIR).exists() {
            // photo.sh clears the directory when it starts, so before "ready" the mark may have to be made again
            if !s.stopped || !s.ready && !exists("stop") { s.stopped = true; let _ = File::create(mark("stop")); }
        }
        if self.open && self.want && s.ready && !s.go && !s.stopped { self.want = false; s.go = File::create(mark("go")).is_ok(); s.begun = Instant::now() }
        if s.go && !s.shutter && exists("shutter") { s.shutter = true; println!("shutter {:.2} s after the press reached it", s.begun.elapsed().as_secs_f32()); audio.play("shutter") }
        if s.shutter && !s.taken && exists("taken") { s.taken = true; self.last = Instant::now(); println!("taken after {:.2} s", s.begun.elapsed().as_secs_f32()); buzz(&[70]) }
        for l in s.lines.try_iter() { s.saved |= l.starts_with("photo "); s.busy |= l == BUSY }
        if let Ok(Some(_)) = s.child.try_wait() {
            for l in s.lines.iter() { s.saved |= l.starts_with("photo "); s.busy |= l == BUSY } // to the end of its output
            if s.busy { self.after = Instant::now() + Duration::from_secs(1) } // somebody else is shooting: wait for them
            else if s.saved { self.failed = 0 } else if s.go { println!("no picture"); buzz(&[60, 60, 60]); self.failed += 1 } else if self.open && !s.stopped { self.failed += 1 }
            if !s.busy { self.last = self.last.max(Instant::now() - REST / 2) }
            self.shot = None;
        }
    }
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let id = a.get(2).map_or("", String::as_str);
    match a.get(1).map(String::as_str) {
        Some("themes") => return for (n, label, _) in sound::THEMES { println!("{n} {} {label}", if n == theme() { "chosen" } else { "-" }) },
        Some("theme") => if let Err(e) = known(id).and_then(|_| keep(THEME, id)) { println!("error: {e}"); std::process::exit(1) } else { return },
        Some("prepare") => match id {
            "" => return println!("{}", if prepares() { "on" } else { "off" }),
            "on" | "off" => if let Err(e) = keep(PREPARE, id) { println!("error: {e}"); std::process::exit(1) } else { return },
            _ => { println!("error: on or off"); std::process::exit(1) }
        },
        Some("play") => if let Err(e) = demo(id) { println!("error: {e}"); std::process::exit(1) } else { return },
        Some("sounds") => return write_sounds(id).unwrap(), // sounds DIRECTORY: only write them
        _ => {}
    }
    write_sounds(SOUNDS).unwrap();
    // test: keys come as lines "power", "up", "down" from standard input, the real ones stay with the shell
    let test = a.get(1).map(String::as_str) == Some("test");
    let mut keys: Vec<File> = if test { vec![File::open("/dev/stdin").unwrap()] } else { vec![grabbed("pm8941_pwrkey"), grabbed("Volume keys")] };
    println!("listening");
    // a camera left waiting by an earlier run of this program would stay on for minutes and keep the next one out
    if exists("wait") && !exists("go") { println!("closing a camera left open"); let _ = File::create(mark("stop")); }
    let mut audio = Audio { sink: SPEAKER, level: 8, checked: None };
    let mut camera = Camera { open: false, want: false, shot: None, last: Instant::now(), failed: 0, after: Instant::now() };
    let (mut power, mut stepped): (Option<Instant>, Instant) = (None, Instant::now());
    loop {
        let mut fds: Vec<PollFd> = keys.iter().map(|k| PollFd { fd: k.as_raw_fd(), events: 1, back: 0 }).collect();
        let busy = camera.open || camera.shot.is_some();
        unsafe { poll(fds.as_mut_ptr(), fds.len(), if busy { 25 } else { -1 }) };
        let mut got: Vec<(u16, i32)> = vec![];
        for (k, f) in keys.iter_mut().zip(&fds) {
            if f.back == 0 { continue }
            let mut b = [0u8; 24 * 16];
            let n = match k.read(&mut b) { Ok(n) if n > 0 => n, _ if test => std::process::exit(0), r => { println!("a key device is gone: {r:?}"); std::process::exit(1) } };
            if test { for w in String::from_utf8_lossy(&b[..n]).split_whitespace() { got.push((match w { "power" => KEY_POWER, "up" => KEY_VOLUMEUP, _ => KEY_VOLUMEDOWN }, 1)) } continue }
            for e in b[..n].chunks_exact(24) {
                if u16::from_ne_bytes([e[16], e[17]]) == 1 { got.push((u16::from_ne_bytes([e[18], e[19]]), i32::from_ne_bytes([e[20], e[21], e[22], e[23]]))) }
            }
        }
        for (key, value) in got {
            match (key, value) {
                (KEY_POWER, 1) => if power.is_some_and(|t| t.elapsed() < DOUBLE) { power = None; camera.toggle(&mut audio) } else { power = Some(Instant::now()) },
                (KEY_VOLUMEUP | KEY_VOLUMEDOWN, 1) if camera.open => camera.press(),
                // held down: a step every fifth of a second
                (KEY_VOLUMEUP | KEY_VOLUMEDOWN, v @ (1 | 2)) if !camera.open && (v == 1 || stepped.elapsed() > Duration::from_millis(200)) => { stepped = Instant::now(); audio.step(key == KEY_VOLUMEUP) }
                _ => {}
            }
        }
        camera.tick(&mut audio);
    }
}
