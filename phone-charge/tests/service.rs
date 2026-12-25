//! The program as a process: the service rests, tells the watchdog, and leaves the input open when it is stopped.
use std::{fs, os::unix::net::UnixDatagram, path::Path, process::Command, time::{Duration, Instant}};

extern "C" { fn kill(pid: i32, signal: i32) -> i32; }

#[test]
fn the_service_rests_and_opens_the_input_when_told_to_stop() {
    let root = format!("{}/phone-charge-service-{}", std::env::temp_dir().display(), std::process::id());
    let _ = fs::remove_dir_all(&root);
    let put = |path: &str, text: &str| {
        let full = format!("{root}{path}");
        fs::create_dir_all(Path::new(&full).parent().unwrap()).unwrap();
        fs::write(full, text).unwrap();
    };
    let get = |path: &str| fs::read_to_string(format!("{root}{path}")).ok();
    let switch = "/sys/class/power_supply/pmi8998-charger/status";
    put("/sys/class/power_supply/bq27411-0/capacity", "80\n");
    put("/sys/class/power_supply/bq27411-0/voltage_now", "4000000\n");
    put(switch, "Charging\n");
    let cli = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_phone-charge")).args(args).env("PHONE_CHARGE_ROOT", &root).output().unwrap();
        (out.status.success(), String::from_utf8(out.stdout).unwrap())
    };
    assert_eq!((cli(&["set", "50", "54"]).0, get("/etc/phone-charge/levels")), (false, None));
    let (ok, line) = cli(&["set", "50", "70"]);
    assert!(ok && line.contains("limit 50-70 %, the service is not running"), "{line}");

    let watchdog = UnixDatagram::bind(format!("{root}/notify")).unwrap();
    watchdog.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let mut service = Command::new(env!("CARGO_BIN_EXE_phone-charge")).arg("run")
        .env("PHONE_CHARGE_ROOT", &root).env("NOTIFY_SOCKET", format!("{root}/notify")).spawn().unwrap();
    let mut said = [0; 32];
    let n = watchdog.recv(&mut said).unwrap();
    assert_eq!((&said[..n], get(switch).unwrap()), (&b"WATCHDOG=1"[..], "0".into()));
    let (_, line) = cli(&[]);
    assert!(line.contains("resting") && line.contains("battery 80 %, 4.00 V"), "{line}");

    // it is in its minute of sleep now: TERM has to end that at once
    let told = Instant::now();
    unsafe { kill(service.id() as i32, 15) };
    assert!(service.wait().unwrap().success());
    assert!(told.elapsed() < Duration::from_secs(10));
    assert_eq!((get(switch).unwrap(), get("/run/phone-charge/state")), ("1".into(), None));
    fs::remove_dir_all(&root).unwrap();
}
