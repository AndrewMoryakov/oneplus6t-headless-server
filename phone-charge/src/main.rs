//! phone-charge: keeps the battery between two levels while the phone stays on a charger for months.
//!   status (or nothing)  the state in one line
//!   set LOW HIGH         rest at HIGH per cent, charge again at LOW; 20 to 95, at least 5 apart
//!   set off              no limit, which is also how it starts out
//!   full                 charge to 100 % once, then the levels again
//!   run                  the service
//! The charger driver (qcom_smbx) has no charge threshold, only a switch for its USB input. "Resting" is that input suspended:
//! the phone runs on the battery with the cable in. So every doubt opens the input, and the unit opens it again after the program.
//! For tests PHONE_CHARGE_ROOT is put before every path.
use std::os::{fd::AsRawFd, unix::net::UnixDatagram};

const CHARGER: &str = "/sys/class/power_supply/pmi8998-charger";
const BATTERY: &str = "/sys/class/power_supply/bq27411-0";
const KEPT: &str = "/etc/phone-charge/levels";
/// What the service did last: there only while it runs
const STATE: &str = "/run/phone-charge/state";
const FULL: &str = "/run/phone-charge/full";
/// phone-buttons puts the phone to sleep when this says "on" or "on camera"
const KEYS_SLEEP: &str = "/etc/phone-buttons/sleep";
/// photo.sh holds this while a picture is taken and processed
const PHOTO_LOCK: &str = "/run/phone-photo.lock";
/// Under this the battery is charged whatever the percentage says: an old one sags far, and its gauge can be wrong
const LOW_VOLTAGE: i64 = 3_600_000;
/// Polls without rest after such a voltage, so that a load that comes and goes does not flip the input each time
const HOLD: u8 = 30;
/// Seconds between polls: the battery moves a per cent in several minutes
const POLL: i64 = 60;

#[derive(Clone, Copy)]
struct Reading { percent: i64, microvolts: i64 }
#[derive(Clone, Copy, PartialEq, Debug)]
enum State { Open, Resting, Low(u8) }

/// The two levels, if they make sense
fn levels(low: &str, high: &str) -> Option<(u8, u8)> {
    let (low, high) = (low.parse::<u8>().ok()?, high.parse::<u8>().ok()?);
    (low >= 20 && high <= 95 && high >= low.saturating_add(5)).then_some((low, high))
}

/// The next state; only `Resting` suspends the input. The charger's `online` is not asked on purpose: it is expected to read 0
/// while the input is suspended, and "no charger, so open" would then flip the input at every poll.
fn decide(levels: Option<(u8, u8)>, reading: Option<Reading>, stay_open: bool, before: State) -> State {
    let Some(r) = reading else { return State::Open };
    if r.microvolts < LOW_VOLTAGE { return State::Low(HOLD) }
    if let State::Low(left @ 1..) = before { return State::Low(left - 1) }
    match levels {
        Some((low, high)) if !stay_open && r.percent > low.into() && (r.percent >= high.into() || before == State::Resting) => State::Resting,
        _ => State::Open,
    }
}

struct Phone { root: String }

impl Phone {
    fn at(&self, path: &str) -> String { format!("{}{path}", self.root) }
    fn has(&self, path: &str) -> bool { std::path::Path::new(&self.at(path)).exists() }
    fn read(&self, path: &str) -> Option<String> { std::fs::read_to_string(self.at(path)).ok().map(|t| t.trim().to_owned()) }
    fn number(&self, path: &str) -> Option<i64> { self.read(path)?.parse().ok() }
    fn write(&self, path: &str, text: &str) -> Result<(), String> { std::fs::write(self.at(path), text).map_err(|e| format!("{path}: {e}")) }
    /// A whole new file or the old one
    fn keep(&self, path: &str, text: &str) -> Result<(), String> {
        let (full, new) = (self.at(path), self.at(&format!("{path}.new")));
        std::fs::create_dir_all(std::path::Path::new(&full).parent().unwrap()).and_then(|_| std::fs::write(&new, text)).and_then(|_| std::fs::rename(&new, &full)).map_err(|e| format!("{path}: {e}"))
    }
    fn drop_file(&self, path: &str) { let _ = std::fs::remove_file(self.at(path)); }
    /// None is "no limit": also what a missing or damaged file means
    fn kept(&self) -> Option<(u8, u8)> {
        match self.read(KEPT)?.split_whitespace().collect::<Vec<_>>()[..] { [low, high] => levels(low, high), _ => None }
    }
    /// None when anything is missing or cannot be true
    fn reading(&self) -> Option<Reading> {
        let percent = self.number(&format!("{BATTERY}/capacity")).filter(|p| (0..=100).contains(p))?;
        let microvolts = self.number(&format!("{BATTERY}/voltage_now")).filter(|v| (2_500_000..=4_600_000).contains(v))?;
        Some(Reading { percent, microvolts })
    }
    /// Asleep, nothing runs that could open the input again. So no rest while the keys may put the phone to sleep, or sxmo may
    /// by itself (it does unless the user's sxmo.nosuspend is there).
    fn may_sleep(&self) -> bool {
        self.read(KEYS_SLEEP).is_some_and(|word| word == "on" || word == "on camera") || std::fs::read_dir(self.at("/home")).into_iter().flatten().flatten().any(|user| {
            let sxmo = user.path().join(".cache/sxmo");
            sxmo.is_dir() && !sxmo.join("sxmo.nosuspend").exists()
        })
    }
    /// photo.sh looks for a charger once and may then load every core, which the old battery alone does not carry: no rest begins
    /// while it works. Its file is opened, never made, and the lock is let go at once.
    fn picture_in_work(&self) -> bool {
        std::fs::File::open(self.at(PHOTO_LOCK)).is_ok_and(|file| unsafe { flock(file.as_raw_fd(), 2 | 4) } != 0)
    }
    /// The driver takes `status` for a switch: 0 suspends the input and everything else resumes it, "Discharging" too
    fn switch(&self, rest: bool) -> Result<(), String> { self.write(&format!("{CHARGER}/status"), if rest { "0" } else { "1" }) }
    /// The driver sends no event of its own for that write, and phone-mode should look at the charger again
    fn announce(&self) { let _ = self.write(&format!("{CHARGER}/uevent"), "change"); }
    /// One poll of the service
    fn step(&self, before: State) -> State {
        let reading = self.reading();
        // an old gauge may never say 100: the charger's own "Full" counts too, near the top
        let filled = |r: Reading| r.percent == 100 || r.percent >= 90 && self.read(&format!("{CHARGER}/status")).as_deref() == Some("Full");
        if self.has(FULL) && reading.is_some_and(filled) { self.drop_file(FULL) }
        let stay_open = self.has(FULL) || self.may_sleep() || before != State::Resting && self.picture_in_work();
        let next = decide(self.kept(), reading, stay_open, before);
        let rest = next == State::Resting;
        // written at every poll: the switch cannot be read back, so a write that got lost is mended
        if let Err(e) = self.switch(rest) {
            println!("error: {e}");
            let _ = self.keep(STATE, "failed");
            return State::Open;
        }
        let _ = self.keep(STATE, match next { State::Resting => "resting", State::Low(_) => "low", State::Open => "open" });
        if rest != (before == State::Resting) {
            self.announce();
            println!("{}", self.line());
        }
        next
    }
    /// For `full` and `set off`: open at once, not at the next poll
    fn open(&self) -> Result<(), String> {
        self.switch(false)?;
        self.announce();
        if self.has(STATE) { self.keep(STATE, "open")? }
        Ok(())
    }
    fn set(&self, levels: Option<(u8, u8)>) -> Result<(), String> {
        self.keep(KEPT, &levels.map_or("off\n".into(), |(low, high)| format!("{low} {high}\n")))?;
        self.drop_file(FULL);
        if levels.is_none() { self.open()? }
        Ok(())
    }
    fn full(&self) -> Result<(), String> {
        self.keep(FULL, "")?;
        self.open()
    }
    fn line(&self) -> String {
        let kept = self.kept();
        let mut line = kept.map_or("no limit".into(), |(low, high)| format!("limit {low}-{high} %"));
        line += match self.read(STATE).as_deref() {
            Some("resting") => ", resting: input suspended, on the battery",
            Some("low") => ", input open after a low voltage",
            Some("open") => ", input open",
            Some(_) => ", the charger refuses the switch",
            None => ", the service is not running",
        };
        if self.has(FULL) { line += ", one full charge asked" }
        if kept.is_some() && self.may_sleep() { line += ", not limiting: the phone may fall asleep" }
        line + " | " + &self.battery()
    }
    fn battery(&self) -> String {
        let Some(r) = self.reading() else { return "the battery cannot be read".into() };
        // a current below zero leaves the battery
        let current = self.number(&format!("{BATTERY}/current_now")).map_or(String::new(), |c| format!(", {:+.2} A", c as f64 / 1e6));
        format!("battery {} %, {:.2} V{current}", r.percent, r.microvolts as f64 / 1e6)
    }
    fn run(&self) -> Result<(), String> {
        let stop = block_signals();
        // what was found, before anything is written: a battery feeding the phone with the cable in means the switch was left on
        println!("at the start: charger online {}, {}", self.read(&format!("{CHARGER}/online")).as_deref().unwrap_or("?"), self.battery());
        // whatever was left behind, by a crash or a restart of the phone: the driver does not reset the switch when it starts
        let _ = self.switch(false);
        let mut state = State::Open;
        loop {
            state = self.step(state);
            alive();
            if signalled(&stop, POLL) { break }
        }
        let done = self.switch(false);
        self.announce();
        self.drop_file(STATE);
        done
    }
}

/// sigset_t is 128 bytes, in musl and in glibc
type Signals = [u64; 16];
#[repr(C)]
struct Time { seconds: i64, nanoseconds: i64 }
extern "C" {
    fn sigemptyset(set: *mut Signals) -> i32;
    fn sigaddset(set: *mut Signals, signal: i32) -> i32;
    fn sigprocmask(how: i32, set: *const Signals, old: *mut Signals) -> i32;
    fn sigtimedwait(set: *const Signals, info: *mut u8, time: *const Time) -> i32;
    fn flock(file: i32, how: i32) -> i32;
}
/// Holds back HUP, INT and TERM, so that one that comes during a poll waits for `signalled` and is not lost
fn block_signals() -> Signals {
    let mut set = [0; 16];
    unsafe {
        sigemptyset(&mut set);
        for signal in [1, 2, 15] { sigaddset(&mut set, signal); }
        sigprocmask(0, &set, std::ptr::null_mut());
    }
    set
}
/// Sleeps this long, or less if told to stop
fn signalled(set: &Signals, seconds: i64) -> bool {
    unsafe { sigtimedwait(set, std::ptr::null_mut(), &Time { seconds, nanoseconds: 0 }) > 0 }
}
/// Tells systemd's watchdog that the loop still turns; without systemd there is nobody to tell
fn alive() {
    if let (Ok(to), Ok(socket)) = (std::env::var("NOTIFY_SOCKET"), UnixDatagram::unbound()) { let _ = socket.send_to(b"WATCHDOG=1", to); }
}

fn main() {
    let phone = Phone { root: std::env::var("PHONE_CHARGE_ROOT").unwrap_or_default() };
    let args: Vec<String> = std::env::args().skip(1).collect();
    let done = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        [] | ["status"] => Ok(()),
        ["set", "off"] => phone.set(None),
        ["set", low, high] => match levels(low, high) {
            Some(both) => phone.set(Some(both)),
            None => Err("LOW and HIGH are per cent from 20 to 95, at least 5 apart".into()),
        },
        ["full"] => phone.full(),
        ["run"] => match phone.run() { Ok(()) => return, Err(e) => Err(e) },
        _ => Err("status | set LOW HIGH | set off | full | run".into()),
    };
    match done {
        Ok(()) => println!("{}", phone.line()),
        Err(e) => { println!("error: {e}"); std::process::exit(1) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMIT: Option<(u8, u8)> = Some((50, 70));

    fn at(percent: i64, microvolts: i64) -> Option<Reading> { Some(Reading { percent, microvolts }) }
    fn file(p: &Phone, path: &str, text: &str) {
        std::fs::create_dir_all(std::path::Path::new(&p.at(path)).parent().unwrap()).unwrap();
        std::fs::write(p.at(path), text).unwrap();
    }
    fn battery(p: &Phone, percent: &str, microvolts: &str) {
        file(p, &format!("{BATTERY}/capacity"), percent);
        file(p, &format!("{BATTERY}/voltage_now"), microvolts);
    }
    fn phone(name: &str) -> Phone {
        let p = Phone { root: format!("{}/phone-charge-test-{}-{name}", std::env::temp_dir().display(), std::process::id()) };
        let _ = std::fs::remove_dir_all(&p.root);
        battery(&p, "60", "3850000");
        file(&p, &format!("{CHARGER}/status"), "Charging");
        file(&p, &format!("{CHARGER}/uevent"), "");
        p
    }
    fn switch(p: &Phone) -> String { p.read(&format!("{CHARGER}/status")).unwrap() }

    #[test]
    fn it_rests_at_the_upper_level_and_charges_again_at_the_lower() {
        let mut state = State::Open;
        let walk = [(60, State::Open), (69, State::Open), (70, State::Resting), (60, State::Resting), (51, State::Resting), (50, State::Open), (60, State::Open), (75, State::Resting), (20, State::Open)];
        for (percent, wanted) in walk {
            state = decide(LIMIT, at(percent, 3_850_000), false, state);
            assert_eq!(state, wanted, "at {percent} %");
        }
    }

    #[test]
    fn a_low_voltage_opens_the_input_and_holds_it_open() {
        // whatever the percentage says, even above the upper level
        for percent in [65, 90] { assert_eq!(decide(LIMIT, at(percent, 3_599_999), false, State::Resting), State::Low(HOLD)) }
        let mut state = State::Low(HOLD);
        for _ in 0..HOLD {
            state = decide(LIMIT, at(90, 3_900_000), false, state);
            assert!(state != State::Resting);
        }
        assert_eq!(decide(LIMIT, at(90, 3_900_000), false, state), State::Resting);
        // between the levels it charges on to the upper one
        assert_eq!(decide(LIMIT, at(60, 3_900_000), false, State::Low(0)), State::Open);
    }

    #[test]
    fn no_rest_without_levels_or_when_something_wants_the_input_open() {
        assert_eq!(decide(None, at(90, 4_300_000), false, State::Resting), State::Open);
        assert_eq!(decide(LIMIT, at(90, 4_300_000), true, State::Resting), State::Open);
        assert_eq!(decide(LIMIT, None, false, State::Resting), State::Open);
    }

    #[test]
    fn an_odd_or_missing_reading_opens_the_input() {
        let p = phone("odd");
        p.set(LIMIT).unwrap();
        for (percent, microvolts) in [("101", "4000000"), ("-1", "4000000"), ("", "4000000"), ("full", "4000000"), ("80", "0"), ("80", "40000000"), ("80", "")] {
            battery(&p, "80", "4000000");
            assert_eq!(p.step(State::Open), State::Resting);
            battery(&p, percent, microvolts);
            assert_eq!((p.step(State::Resting), switch(&p)), (State::Open, "1".into()), "{percent} % {microvolts} uV");
        }
        std::fs::remove_file(p.at(&format!("{BATTERY}/capacity"))).unwrap();
        assert_eq!(p.step(State::Resting), State::Open);
        assert!(p.line().ends_with("the battery cannot be read"));
    }

    #[test]
    fn the_levels_are_checked_and_a_damaged_file_means_no_limit() {
        assert_eq!((levels("50", "70"), levels("20", "95"), levels("50", "55")), (Some((50, 70)), Some((20, 95)), Some((50, 55))));
        for (low, high) in [("19", "70"), ("50", "96"), ("50", "54"), ("70", "50"), ("50", "x"), ("-5", "70"), ("255", "70")] { assert_eq!(levels(low, high), None, "{low} {high}") }
        let p = phone("levels");
        assert_eq!(p.kept(), None);
        for text in ["off\n", "", "50", "50 70 90", "70 50"] {
            file(&p, KEPT, text);
            assert_eq!(p.kept(), None, "{text:?}");
        }
        p.set(Some((40, 60))).unwrap();
        assert_eq!((p.kept(), p.read(KEPT)), (Some((40, 60)), Some("40 60".into())));
    }

    #[test]
    fn the_switch_is_written_at_every_poll_and_a_change_is_announced() {
        let p = phone("switch");
        p.set(LIMIT).unwrap();
        battery(&p, "75", "4000000");
        assert_eq!((p.step(State::Open), switch(&p), p.read(&format!("{CHARGER}/uevent")).unwrap()), (State::Resting, "0".into(), "change".into()));
        assert!(p.line().starts_with("limit 50-70 %, resting"), "{}", p.line());
        // something else opened it: the next poll suspends it again, and there is nothing new to announce
        file(&p, &format!("{CHARGER}/status"), "1");
        file(&p, &format!("{CHARGER}/uevent"), "");
        assert_eq!((p.step(State::Resting), switch(&p), p.read(&format!("{CHARGER}/uevent")).unwrap()), (State::Resting, "0".into(), "".into()));
        p.set(None).unwrap();
        assert_eq!((switch(&p), p.line().starts_with("no limit, input open")), ("1".into(), true));
    }

    #[test]
    fn a_charger_that_refuses_the_switch_is_not_called_resting() {
        let p = phone("refuses");
        p.set(LIMIT).unwrap();
        battery(&p, "75", "4000000");
        std::fs::remove_file(p.at(&format!("{CHARGER}/status"))).unwrap();
        std::fs::create_dir(p.at(&format!("{CHARGER}/status"))).unwrap();
        assert_eq!(p.step(State::Open), State::Open);
        assert!(p.line().contains("refuses"), "{}", p.line());
    }

    #[test]
    fn a_full_charge_ends_by_itself_and_the_levels_are_back() {
        let p = phone("full");
        p.set(LIMIT).unwrap();
        battery(&p, "75", "4000000");
        assert_eq!(p.step(State::Open), State::Resting);
        p.full().unwrap();
        assert_eq!(switch(&p), "1");
        assert_eq!((p.step(State::Resting), p.has(FULL)), (State::Open, true));
        // "Full" far below the top is not believed
        file(&p, &format!("{CHARGER}/status"), "Full");
        battery(&p, "80", "4100000");
        assert_eq!((p.step(State::Open), p.has(FULL)), (State::Open, true));
        for (percent, status) in [("100", "1"), ("96", "Full")] {
            p.full().unwrap();
            file(&p, &format!("{CHARGER}/status"), status);
            battery(&p, percent, "4350000");
            assert_eq!((p.step(State::Open), p.has(FULL), switch(&p)), (State::Resting, false, "0".into()), "{percent} % {status}");
        }
        // new levels call a full charge off
        p.full().unwrap();
        p.set(LIMIT).unwrap();
        assert!(!p.has(FULL));
    }

    #[test]
    fn a_phone_that_may_fall_asleep_is_not_rested() {
        let p = phone("sleep");
        p.set(LIMIT).unwrap();
        battery(&p, "90", "4200000");
        file(&p, KEYS_SLEEP, "off\n");
        file(&p, "/home/u/.cache/sxmo/sxmo.nosuspend", "");
        assert_eq!(p.step(State::Open), State::Resting);
        file(&p, KEYS_SLEEP, "on\n");
        assert_eq!((p.step(State::Resting), switch(&p)), (State::Open, "1".into()));
        assert!(p.line().contains("may fall asleep"));
        file(&p, KEYS_SLEEP, "off\n");
        std::fs::remove_file(p.at("/home/u/.cache/sxmo/sxmo.nosuspend")).unwrap();
        assert_eq!(p.step(State::Resting), State::Open);
    }

    #[test]
    fn no_rest_begins_while_a_picture_is_in_work() {
        let p = phone("photo");
        p.set(LIMIT).unwrap();
        battery(&p, "90", "4200000");
        file(&p, PHOTO_LOCK, "");
        let photo = std::fs::File::open(p.at(PHOTO_LOCK)).unwrap();
        assert_eq!(unsafe { flock(photo.as_raw_fd(), 2) }, 0);
        assert_eq!((p.step(State::Open), switch(&p)), (State::Open, "1".into()));
        // a rest that was there already goes on: the picture then saw no charger
        assert_eq!(p.step(State::Resting), State::Resting);
        drop(photo);
        assert_eq!(p.step(State::Open), State::Resting);
    }

    #[test]
    fn a_signal_to_stop_ends_the_wait() {
        extern "C" { fn raise(signal: i32) -> i32; }
        let stop = block_signals();
        assert!(!signalled(&stop, 0));
        unsafe { raise(15) };
        assert!(signalled(&stop, 30));
    }
}
