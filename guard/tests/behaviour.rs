//! The real program in a made-up phone: GUARD_ROOT for /sys, /proc and /dev, GUARD_PATH for the programs it asks, all times
//! a hundred times shorter. Nothing of this machine is touched: every program it starts is a script from the test.
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::sync::Mutex;
use std::time::{Duration, Instant};

struct Phone { root: PathBuf, guard: Option<Child> }
impl Drop for Phone {
    fn drop(&mut self) {
        if let Some(mut g) = self.guard.take() { let _ = g.kill(); let _ = g.wait(); }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}
impl Phone {
    fn new(name: &str) -> Phone {
        let root = std::env::temp_dir().join(format!("guard-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for d in ["dev", "proc", "state", "bin", "sys/class/net"] { std::fs::create_dir_all(root.join(d)).unwrap() }
        for f in ["dev/kmsg", "proc/sysrq-trigger", "calls"] { std::fs::write(root.join(f), "").unwrap() }
        Phone { root, guard: None }
    }
    fn file(&self, path: &str, text: &str) {
        let full = self.root.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, text).unwrap();
    }
    /// Programs that note how they were called, then do what `body` says, and the guard. One at a time: a script still open
    /// for writing in one test cannot be started while another test starts a process
    fn start(&mut self, programs: &[(&str, &str)]) {
        static ONE: Mutex<()> = Mutex::new(());
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let calls = self.root.join("calls");
        for (name, body) in programs {
            let path = self.root.join("bin").join(name);
            std::fs::write(&path, format!("#!/bin/sh\necho \"{name} $*\" >> '{}'\n{body}\n", calls.display())).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        self.guard = Some(Command::new(env!("CARGO_BIN_EXE_phone-guard")).env("GUARD_ROOT", &self.root).env("GUARD_STATE", self.root.join("state"))
            .env("GUARD_PATH", self.root.join("bin")).env("GUARD_FAST", "100").spawn().unwrap());
    }
    fn text(&self, path: &str) -> String { std::fs::read_to_string(self.root.join(path)).unwrap_or_default() }
    fn wait(&self, what: impl Fn(&Phone) -> bool) -> bool {
        let begun = Instant::now();
        while !what(self) {
            if begun.elapsed() > Duration::from_secs(40) { return false }
            std::thread::sleep(Duration::from_millis(100));
        }
        true
    }
}
/// Longer than the old logic needed to repair and then restart (6 s of start, five looks of 0.6 s)
const LONG_ENOUGH: Duration = Duration::from_secs(13);

#[test]
fn a_machine_that_never_had_wlan0_is_left_alone() {
    let mut p = Phone::new("never");
    p.start(&[("nmcli", ""), ("systemctl", "")]);
    std::thread::sleep(LONG_ENOUGH);
    let said = p.text("dev/kmsg");
    assert!(said.contains("watching"), "{said}");
    assert!(!said.contains("switching Wi-Fi") && !p.text("calls").contains("reboot"), "{said}");
}

#[test]
fn a_radio_known_from_an_earlier_start_is_missed_at_this_one() {
    let mut p = Phone::new("known");
    p.file("state/wlan0-seen", "");
    // a systemctl that fails is still followed by the panic
    p.start(&[("nmcli", ""), ("systemctl", "exit 1")]);
    assert!(p.wait(|p| p.text("calls").contains("systemctl reboot")), "{}", p.text("dev/kmsg"));
    assert!(p.wait(|p| p.text("proc/sysrq-trigger") == "c"), "{}", p.text("dev/kmsg"));
}

#[test]
fn a_radio_that_was_there_and_went_is_remembered_and_missed() {
    let mut p = Phone::new("went");
    p.file("sys/class/net/wlan0/carrier", "1\n");
    p.start(&[("nmcli", ""), ("systemctl", ""), ("iw", "")]);
    assert!(p.wait(|p| p.root.join("state/wlan0-seen").exists()), "not remembered");
    std::fs::remove_dir_all(p.root.join("sys/class/net/wlan0")).unwrap();
    assert!(p.wait(|p| p.text("calls").contains("systemctl reboot")), "{}", p.text("dev/kmsg"));
}

#[test]
fn without_systemctl_there_is_no_panic() {
    let mut p = Phone::new("no-systemctl");
    p.file("state/wlan0-seen", "");
    p.start(&[("nmcli", "")]);
    assert!(p.wait(|p| { let s = p.text("dev/kmsg"); s.contains("no systemctl") || s.contains("kernel panic") }), "{}", p.text("dev/kmsg"));
    let said = p.text("dev/kmsg");
    assert!(!said.contains("kernel panic") && p.text("proc/sysrq-trigger").is_empty(), "{said}");
    assert!(!p.root.join("state/restarts").exists(), "a restart that was never made is counted");
}

#[test]
fn after_switching_wifi_on_the_saved_network_in_sight_is_asked_for() {
    let mut p = Phone::new("join");
    p.file("sys/class/net/wlan0/carrier", "0\n");
    // two saved networks in sight, one the owner does not want joined by itself. Joining fails, as with a wrong password
    let nmcli = r#"case "$*" in
    *"UUID,TYPE,AUTOCONNECT connection show") printf 'id-hand:802-11-wireless:no\nid-home:802-11-wireless:yes\n' ;;
    *"UUID,TYPE connection show") printf 'id-hand:802-11-wireless\nid-home:802-11-wireless\n' ;;
    *"ssid connection show id-hand") echo ByHand ;;
    *"ssid connection show id-home") echo Home ;;
    *"device wifi list"*) printf 'ByHand\nHome\n' ;;
    *"connection up"*) exit 4 ;;
esac"#;
    p.start(&[("nmcli", nmcli), ("iw", ""), ("systemctl", "")]);
    assert!(p.wait(|p| p.text("calls").contains("connection up uuid id-home")), "{}", p.text("calls"));
    std::thread::sleep(Duration::from_secs(4));
    let calls = p.text("calls");
    assert!(calls.find("radio wifi on").unwrap() < calls.find("connection up").unwrap(), "{calls}");
    assert_eq!(calls.matches("connection up").count(), 1, "once for each switching:\n{calls}");
    assert!(!calls.contains("up uuid id-hand") && !calls.contains("reboot"), "{calls}");
}
