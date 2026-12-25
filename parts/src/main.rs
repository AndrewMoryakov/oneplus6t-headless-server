//! phone-parts: pieces of hardware a phone without a screen seldom needs, switched off and on. It does its work and leaves.
//!   status              one line for each part this phone has: NAME CHOSEN NOW [WHY]
//!   set NAME on|off     keep the choice and apply it
//!   apply               apply what is kept: at the start, every ten minutes, and when Wi-Fi comes or goes
//! NAME is usb, touch, bluetooth or nfc. Nothing is off until somebody chose it.
//! USB is the way in when Wi-Fi fails. Chosen off, it is on all the same for the first ten minutes after a start, while
//! there is no Wi-Fi, and while a computer talks over the cable; WHY says which: start, wifi or cable.
//! For tests PHONE_PARTS_ROOT is put before every path.
use std::io::Write;
use std::os::fd::AsRawFd;

const NAMES: [&str; 4] = ["usb", "touch", "bluetooth", "nfc"];
const OFF: &str = "/etc/phone-parts/off";
const USB: &str = "/sys/bus/platform/devices/a6f8800.usb";
const START_SECONDS: f64 = 600.0;

extern "C" {
    fn flock(fd: i32, how: i32) -> i32;
}

struct Phone { root: String }

/// How a part is switched: a driver let go and taken back, or the kernel's switch for radios
enum Way { Driver { device: String, bus: &'static str }, Radio(String) }

impl Phone {
    fn at(&self, path: &str) -> String { format!("{}{path}", self.root) }
    fn read(&self, path: &str) -> Option<String> { std::fs::read_to_string(self.at(path)).ok().map(|t| t.trim().to_owned()) }
    fn write(&self, path: &str, text: &str) -> Result<(), String> {
        // sysfs wants the text in one write, and the file must be there already
        std::fs::OpenOptions::new().write(true).open(self.at(path)).and_then(|mut f| f.write_all(text.as_bytes())).map_err(|e| format!("{path}: {e}"))
    }
    /// The one in a directory whose file says this. The numbers in these names change from start to start
    fn find(&self, dir: &str, file: &str, text: &str) -> Option<String> {
        let mut all: Vec<String> = std::fs::read_dir(self.at(dir)).ok()?.flatten().filter_map(|e| e.file_name().into_string().ok()).collect();
        all.sort();
        all.into_iter().map(|n| format!("{dir}/{n}")).find(|d| self.read(&format!("{d}/{file}")).as_deref() == Some(text))
    }
    fn way(&self, name: &str) -> Option<Way> {
        match name {
            "usb" => std::path::Path::new(&self.at(USB)).exists().then(|| Way::Driver { device: USB.into(), bus: "platform" }),
            "touch" => self.find("/sys/bus/i2c/devices", "name", "rmi4-i2c").map(|device| Way::Driver { device, bus: "i2c" }),
            _ => self.find("/sys/class/rfkill", "type", name).map(Way::Radio),
        }
    }
    fn on(&self, way: &Way) -> bool {
        match way {
            Way::Driver { device, .. } => std::path::Path::new(&self.at(&format!("{device}/driver"))).exists(),
            Way::Radio(r) => self.read(&format!("{r}/soft")).as_deref() == Some("0"),
        }
    }
    fn switch(&self, way: &Way, on: bool) -> Result<(), String> {
        if self.on(way) == on { return Ok(()) }
        match way {
            Way::Driver { device, bus } => {
                let id = device.rsplit('/').next().unwrap_or_default();
                if on { self.write(&format!("/sys/bus/{bus}/drivers_probe"), id) } else { self.write(&format!("{device}/driver/unbind"), id) }
            }
            Way::Radio(r) => self.write(&format!("{r}/soft"), if on { "0" } else { "1" }),
        }
    }
    fn off(&self) -> Vec<String> {
        let kept = self.read(OFF).unwrap_or_default();
        NAMES.iter().filter(|n| kept.lines().any(|l| l.trim() == **n)).map(|n| n.to_string()).collect()
    }
    fn keep(&self, off: &[String]) -> Result<(), String> {
        let (full, new) = (self.at(OFF), self.at(&format!("{OFF}.new")));
        let text: String = off.iter().map(|n| format!("{n}\n")).collect();
        std::fs::create_dir_all(std::path::Path::new(&full).parent().unwrap()).and_then(|_| std::fs::write(&new, text)).and_then(|_| std::fs::rename(&new, &full)).map_err(|e| format!("{OFF}: {e}"))
    }
    /// Why USB has to be on whatever was chosen
    fn needed(&self, name: &str) -> Option<&'static str> {
        if name != "usb" { return None }
        let is = |path: &str| self.read(path).as_deref() == Some("1");
        let up: f64 = self.read("/proc/uptime").and_then(|t| t.split_whitespace().next()?.parse().ok()).unwrap_or(0.0);
        if up < START_SECONDS { Some("start") } else if !is("/sys/class/net/wlan0/carrier") { Some("wifi") } else if is("/sys/class/net/usb0/carrier") { Some("cable") } else { None }
    }
    fn apply(&self) -> Result<(), String> {
        let off = self.off();
        let mut failed = Vec::new();
        for name in NAMES {
            let Some(way) = self.way(name) else { continue };
            let on = !off.iter().any(|n| n == name) || self.needed(name).is_some();
            if let Err(e) = self.switch(&way, on) { failed.push(format!("{name}: {e}")) }
        }
        if failed.is_empty() { Ok(()) } else { Err(failed.join("; ")) }
    }
    fn set(&self, name: &str, on: bool) -> Result<(), String> {
        let way = self.way(name).ok_or("this phone has no such part")?;
        let mut off = self.off();
        off.retain(|n| n != name);
        if !on { off.push(name.into()) }
        self.keep(&off)?;
        self.switch(&way, on || self.needed(name).is_some())
    }
    fn status(&self) -> String {
        let (off, word) = (self.off(), |on: bool| if on { "on" } else { "off" });
        NAMES.iter().filter_map(|name| {
            let (chosen, now) = (!off.iter().any(|n| n == name), self.on(&self.way(name)?));
            let why = self.needed(name).filter(|_| now && !chosen).map(|w| format!(" {w}")).unwrap_or_default();
            Some(format!("{name} {} {}{why}\n", word(chosen), word(now)))
        }).collect()
    }
}

fn main() {
    let phone = Phone { root: std::env::var("PHONE_PARTS_ROOT").unwrap_or_default() };
    let args: Vec<String> = std::env::args().skip(1).collect();
    // the timer and the panel may come at the same moment
    let lock = std::fs::File::create(phone.at("/run/phone-parts.lock"));
    let done = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        [] | ["status"] => return print!("{}", phone.status()),
        ["set", _, _] | ["apply"] if lock.as_ref().map_or(true, |f| unsafe { flock(f.as_raw_fd(), 2) } != 0) => Err("run as root".into()),
        ["set", name, how @ ("on" | "off")] if NAMES.contains(&name) => phone.set(name, how == "on"),
        ["apply"] => phone.apply(),
        _ => Err("status | set NAME on|off | apply; NAME: usb, touch, bluetooth, nfc".into()),
    };
    if let Err(e) = done { println!("error: {e}"); std::process::exit(1) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(p: &Phone, path: &str, text: &str) {
        let full = p.at(path);
        std::fs::create_dir_all(std::path::Path::new(&full).parent().unwrap()).unwrap();
        std::fs::write(full, text).unwrap();
    }
    /// The phone as it was on 2026-12-25: up for an hour, on Wi-Fi, no cable. A folder "driver" stands for the link
    fn phone(name: &str) -> Phone {
        let p = Phone { root: format!("{}/phone-parts-test-{}-{name}", std::env::temp_dir().display(), std::process::id()) };
        let _ = std::fs::remove_dir_all(&p.root);
        for (path, text) in [("/proc/uptime", "3600.5 20000.1"), ("/sys/class/net/wlan0/carrier", "1"), ("/sys/class/net/usb0/carrier", "0"),
            ("/sys/bus/platform/devices/a6f8800.usb/driver/unbind", ""), ("/sys/bus/platform/drivers_probe", ""), ("/sys/bus/i2c/drivers_probe", ""),
            ("/sys/bus/i2c/devices/3-0028/name", "nxp-nci"), ("/sys/bus/i2c/devices/12-0020/name", "rmi4-i2c"), ("/sys/bus/i2c/devices/12-0020/driver/unbind", ""),
            ("/sys/class/rfkill/rfkill0/type", "nfc"), ("/sys/class/rfkill/rfkill0/soft", "0"), ("/sys/class/rfkill/rfkill1/type", "bluetooth"), ("/sys/class/rfkill/rfkill1/soft", "0"),
            ("/sys/class/rfkill/rfkill2/type", "wlan"), ("/sys/class/rfkill/rfkill2/soft", "0")] { file(&p, path, text) }
        p
    }
    fn unbound(p: &Phone, device: &str) -> Option<String> { p.read(&format!("{device}/driver/unbind")).filter(|t| !t.is_empty()) }

    #[test]
    fn nothing_is_touched_until_chosen() {
        let p = phone("fresh");
        p.apply().unwrap();
        assert_eq!(p.status(), "usb on on\ntouch on on\nbluetooth on on\nnfc on on\n");
        assert_eq!(unbound(&p, USB), None);
    }
    #[test]
    fn off_and_on_again() {
        let p = phone("switch");
        for n in NAMES { p.set(n, false).unwrap() }
        assert_eq!(unbound(&p, USB).as_deref(), Some("a6f8800.usb"));
        assert_eq!(unbound(&p, "/sys/bus/i2c/devices/12-0020").as_deref(), Some("12-0020"));
        assert_eq!((p.read("/sys/class/rfkill/rfkill0/soft").unwrap(), p.read("/sys/class/rfkill/rfkill1/soft").unwrap()), ("1".into(), "1".into()));
        assert_eq!(p.read("/sys/class/rfkill/rfkill2/soft").unwrap(), "0", "Wi-Fi is not one of them");
        // the kernel takes the link away, here it is done by hand
        std::fs::remove_dir_all(p.at("/sys/bus/i2c/devices/12-0020/driver")).unwrap();
        p.set("touch", true).unwrap();
        assert_eq!(p.read("/sys/bus/i2c/drivers_probe").unwrap(), "12-0020");
        assert_eq!(p.off(), ["usb", "bluetooth", "nfc"]);
    }
    #[test]
    fn usb_stays_while_it_may_be_the_only_way_in() {
        for (name, path, text) in [("start", "/proc/uptime", "599.0 1.0"), ("wifi", "/sys/class/net/wlan0/carrier", "0"), ("cable", "/sys/class/net/usb0/carrier", "1")] {
            let p = phone(name);
            file(&p, path, text);
            p.set("usb", false).unwrap();
            p.apply().unwrap();
            assert_eq!(unbound(&p, USB), None, "{name}");
            assert!(p.status().starts_with(&format!("usb off on {name}\n")), "{}", p.status());
        }
        // an interface that is down has no carrier to read, one that is gone neither
        let p = phone("gone");
        std::fs::remove_file(p.at("/sys/class/net/wlan0/carrier")).unwrap();
        assert_eq!(p.needed("usb"), Some("wifi"));
    }
    #[test]
    fn usb_comes_back_when_wifi_goes() {
        let p = phone("back");
        p.set("usb", false).unwrap();
        std::fs::remove_dir_all(p.at(&format!("{USB}/driver"))).unwrap();
        assert!(p.status().starts_with("usb off off\n"));
        file(&p, "/sys/class/net/wlan0/carrier", "0");
        p.apply().unwrap();
        assert_eq!(p.read("/sys/bus/platform/drivers_probe").unwrap(), "a6f8800.usb");
    }
    #[test]
    fn a_part_the_phone_does_not_have() {
        let p = phone("less");
        std::fs::remove_dir_all(p.at("/sys/class/rfkill/rfkill0")).unwrap();
        assert!(p.set("nfc", false).is_err());
        assert!(!p.status().contains("nfc"));
        file(&p, OFF, "nfc\nwlan\n\n");
        p.apply().unwrap();
        assert!(p.off() == ["nfc"]);
    }
}
