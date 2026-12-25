//! Internet over the SIM. ModemManager and NetworkManager do the work; this reads what they say and changes one
//! profile, "mobile". Of the modem only the radio, the card and the choice of network are touched: the Wi-Fi firmware
//! runs in the same processor. IMEI and the other numbers have a method of their own and never go with the state.
use crate::revert::Change;
use crate::util::*;
use serde_json::{json, Value};

const PROFILE: &str = "mobile";
/// Route metrics for the SIM: above Wi-Fi's (600 unless somebody changed it) as a reserve, below it to go first.
const RESERVE: u64 = 1000;
const FIRST: u64 = 50;
/// NetworkManager adds this to a default route while its connectivity check finds no internet behind it.
const PENALTY: u64 = 20000;
const FIELDS: &str = "connection.autoconnect,ipv4.route-metric,gsm.apn,gsm.username,gsm.home-only,\
    GENERAL.STATE,GENERAL.IP-IFACE,IP4.ADDRESS,IP6.ADDRESS";

// nothing that starts with "-" may reach a program as a value
const APN: &str = r"^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$";
const LOGIN: &str = r"^[^-\x00-\x1f\x7f][^\x00-\x1f\x7f]{0,63}$";
const PIN: &str = r"^[0-9]{4,8}$";
const MODE: &str = r"^[2-5]g(\|[2-5]g)*/([2-5]g|none)$";
const KEYFILE: &str = r"^/etc/NetworkManager/system-connections/[A-Za-z0-9_][A-Za-z0-9_.-]*$";

const NO_MODEM: &str = "no modem";
const NO_PROFILE: &str = "the mobile profile is missing";

const CHANGE: Change = Change {
    name: "mobile",
    // no file of its own: the way back is given as commands
    file: "",
    service: "NetworkManager",
    order: "After",
    timer: "phone-panel-mobile-revert",
    boot: "phone-panel-mobile-boot.service",
};

// -- what mmcli says ----------------------------------------------------------

/// mmcli writes every value as text, and "--" for one it does not have.
fn word(v: &Value) -> Option<&str> {
    v.as_str().filter(|s| !s.is_empty() && *s != "--")
}

fn words(v: &Value) -> impl Iterator<Item = &str> {
    v.as_array().into_iter().flatten().filter_map(word)
}

fn number(v: &Value) -> Option<u64> {
    word(v)?.parse().ok()
}

/// A D-Bus path of ModemManager: the only thing from its answers that is handed back to it.
fn object(path: &str, kind: &str) -> bool {
    path.strip_prefix("/org/freedesktop/ModemManager1/")
        .and_then(|p| p.strip_prefix(kind)?.strip_prefix('/'))
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// The 3 of "sim-pin (3)" among the unlock retries.
fn tries(modem: &Value, lock: &str) -> Option<u64> {
    words(&modem["generic"]["unlock-retries"]).find_map(|w| w.strip_prefix(lock)?.strip_prefix(" (")?.strip_suffix(')')?.parse().ok())
}

/// Where things stand, in one word for the page.
fn phase(modem: &Value, radio: bool) -> &'static str {
    let generic = &modem["generic"];
    let state = word(&generic["state"]).unwrap_or("unknown");
    match state {
        "failed" => match word(&generic["state-failed-reason"]) {
            Some("sim-missing" | "esim-without-profiles") => "no-sim",
            Some("sim-error") => "sim-error",
            _ => "failed",
        },
        "locked" => match word(&generic["unlock-required"]) {
            Some("sim-pin") => "pin",
            Some("sim-puk") => "puk",
            _ => "locked",
        },
        _ if !radio => "off",
        // "disabled" with the radio on is a moment on the way up, as after a PIN
        "unknown" | "initializing" | "disabled" | "disabling" | "enabling" => "starting",
        _ => match word(&modem["3gpp"]["registration-state"]).unwrap_or("") {
            r if r.starts_with("home") => "home",
            r if r.starts_with("roaming") => "roaming",
            "denied" | "emergency-only" | "attached-rlos" => "refused",
            _ => "searching",
        },
    }
}

fn generation(modem: &Value) -> Option<&'static str> {
    let used: Vec<&str> = words(&modem["generic"]["access-technologies"]).collect();
    let kinds: [(&str, &[&str]); 4] =
        [("5G", &["5gnr"]), ("4G", &["lte"]), ("3G", &["umts", "hs", "evdo", "1xrtt"]), ("2G", &["gsm", "gprs", "edge"])];
    kinds.into_iter().find(|(_, names)| used.iter().any(|u| names.iter().any(|n| u.starts_with(n)))).map(|k| k.0)
}

/// "allowed: 2g, 3g; preferred: 3g" as "2g|3g/3g", the parts mmcli takes back.
fn mode_id(line: &str) -> Option<String> {
    let (allowed, preferred) = line.strip_prefix("allowed: ")?.split_once("; preferred: ")?;
    let id = format!("{}/{preferred}", allowed.replace(", ", "|"));
    re(MODE).is_match(&id).then_some(id)
}

fn mode_args(id: &str) -> Vec<String> {
    let (allowed, preferred) = id.split_once('/').unwrap_or((id, "none"));
    let mut args = vec![format!("--set-allowed-modes={allowed}")];
    if preferred != "none" {
        args.push(format!("--set-preferred-mode={preferred}"));
    }
    args
}

/// The networks to choose from, out of those the modem says it can do: (name for the page, id).
fn choices(modem: &Value) -> Vec<(&'static str, String)> {
    let all: Vec<String> = words(&modem["generic"]["supported-modes"]).filter_map(mode_id).collect();
    // where there is something to prefer, the newest
    let best = |allowed: &str| {
        all.iter()
            .filter(|id| id.split('/').next() == Some(allowed))
            .max_by_key(|id| id.split('/').nth(1).filter(|p| *p != "none").map(str::to_string))
            .cloned()
    };
    let widest = all.iter().filter_map(|id| id.split('/').next()).max_by_key(|a| a.matches('|').count());
    let mut found: Vec<(&str, String)> = widest.and_then(best).map(|id| ("auto", id)).into_iter().collect();
    // not every modem can be held to 4G alone; then the nearest thing is to leave 2G out
    found.extend(best("4g").map(|id| ("4g", id)).or_else(|| best("3g|4g").map(|id| ("3g4g", id))));
    found.extend(["3g", "2g"].into_iter().filter_map(|g| best(g).map(|id| (g, id))));
    found
}

/// For each slot, whether there is a card in it.
fn slots(modem: &Value) -> Vec<bool> {
    let paths = modem["generic"]["sim-slots"].as_array();
    paths.into_iter().flatten().map(|p| p.as_str().is_some_and(|p| object(p, "SIM"))).collect()
}

// -- what nmcli and the kernel say --------------------------------------------

#[derive(Default)]
struct Profile {
    auto: bool,
    metric: Option<u64>,
    home_only: bool,
    apn: String,
    user: String,
    /// empty while the connection is not active
    state: String,
    interface: String,
    addresses: Vec<String>,
}

/// `nmcli -t -f FIELDS connection show id mobile`, one "field:value" per line.
fn profile(shown: &str) -> Profile {
    let mut p = Profile::default();
    for line in shown.lines() {
        let Some((key, value)) = line.split_once(':') else { continue };
        let value = if value == "--" { String::new() } else { value.replace("\\:", ":").replace("\\\\", "\\") };
        match key {
            "connection.autoconnect" => p.auto = value == "yes",
            "ipv4.route-metric" => p.metric = value.parse().ok(),
            "gsm.home-only" => p.home_only = value == "yes",
            "gsm.apn" => p.apn = value,
            "gsm.username" => p.user = value,
            "GENERAL.STATE" => p.state = value,
            "GENERAL.IP-IFACE" => p.interface = value,
            k if (k.starts_with("IP4.ADDRESS") || k.starts_with("IP6.ADDRESS")) && !value.starts_with("fe80") => p.addresses.push(value),
            _ => {}
        }
    }
    p
}

fn kind(interface: &str) -> &'static str {
    let starts = |names: &[&str]| names.iter().any(|n| interface.starts_with(n));
    if starts(&["wl"]) {
        "wifi"
    } else if starts(&["rmnet", "qmapmux", "qmimux", "wwan"]) {
        "sim"
    } else if starts(&["usb"]) {
        "usb"
    } else {
        "other"
    }
}

/// Default routes of /proc/net/route and /proc/net/ipv6_route: (metric, interface), the one in use first.
fn defaults(v4: &str, v6: &str) -> (Vec<(u64, &'static str)>, Vec<(u64, &'static str)>) {
    let hex = |s: &str| u64::from_str_radix(s, 16).unwrap_or(0);
    let mut four: Vec<(u64, &str)> = v4.lines().map(|l| l.split_whitespace().collect::<Vec<_>>())
        .filter(|f| f.len() > 7 && f[1] == "00000000" && f[7] == "00000000" && hex(f[3]) & 1 == 1)
        .map(|f| (f[6].parse().unwrap_or(0), kind(f[0])))
        .collect();
    // 0x200 is a route that refuses; the loopback one stands for "no route"
    let mut six: Vec<(u64, &str)> = v6.lines().map(|l| l.split_whitespace().collect::<Vec<_>>())
        .filter(|f| f.len() > 9 && f[0].bytes().all(|b| b == b'0') && f[1] == "00" && hex(f[8]) & 0x201 == 1 && f[9] != "lo")
        .map(|f| (hex(f[5]), kind(f[9])))
        .collect();
    four.sort_by_key(|r| r.0);
    six.sort_by_key(|r| r.0);
    (four, six)
}

/// What the phone's own connections go through right now.
fn through(v4: &str, v6: &str) -> Option<&'static str> {
    let (four, six) = defaults(v4, v6);
    four.first().or(six.first()).map(|r| r.1)
}

/// The SIM is the only way out that works: the panel may be reaching the phone over it, through a VPN.
fn only_sim(v4: &str, v6: &str) -> bool {
    let (four, six) = defaults(v4, v6);
    let mut good = four.iter().chain(&six).filter(|r| r.0 < PENALTY).peekable();
    good.peek().is_some() && good.all(|r| r.1 == "sim")
}

/// Wi-Fi's own metric, without what is added while it has no internet.
fn wifi_metric(v4: &str) -> u64 {
    defaults(v4, "").0.iter().find(|r| r.1 == "wifi").map_or(600, |r| r.0 % PENALTY)
}

fn internet(p: &Profile, wifi: u64) -> &'static str {
    if !p.auto {
        "off"
    } else if p.metric.is_some_and(|m| m < wifi) {
        "first"
    } else {
        "reserve"
    }
}

// -- the state ----------------------------------------------------------------

/// Built field by field: nothing of mmcli's answer goes to the page without being named here.
fn report(modem: Option<&Value>, bearers: &[Value], profile: Option<&Profile>, radio: bool, routes: (&str, &str), now: u64) -> Value {
    let none = Value::Null;
    let m = modem.unwrap_or(&none);
    let phase = modem.map_or("no-modem", |m| phase(m, radio));
    let registered = matches!(phase, "home" | "roaming");
    let up = profile.is_some_and(|p| p.state == "activated");
    let bearer = bearers.iter().find(|b| up && word(&b["status"]["connected"]) == Some("yes"));
    let stat = |key: &str| bearer.and_then(|b| number(&b["stats"][key]));
    let shown = profile.filter(|_| up);
    let wifi = wifi_metric(routes.0);
    json!({
        "phase": phase,
        "radio": radio,
        "operator": word(&m["3gpp"]["operator-name"]).or_else(|| word(&m["3gpp"]["operator-code"])),
        "generation": generation(m).filter(|_| registered),
        "signal": number(&m["generic"]["signal-quality"]["value"]).filter(|_| registered),
        "rejected": word(&m["3gpp"]["network-rejection-error"]),
        "tries": match phase { "pin" => tries(m, "sim-pin"), "puk" => tries(m, "sim-puk"), _ => None },
        "slot": number(&m["generic"]["primary-sim-slot"]),
        "slots": slots(m),
        "networks": choices(m).iter().map(|(name, id)| json!({"name": name, "id": id})).collect::<Vec<_>>(),
        "network": word(&m["generic"]["current-modes"]).and_then(mode_id),
        "through": through(routes.0, routes.1),
        "profile": profile.map(|p| json!({"internet": internet(p, wifi), "roaming": !p.home_only, "apn": p.apn, "user": p.user})),
        "link": {
            "up": up,
            "interface": shown.map(|p| p.interface.as_str()),
            "addresses": shown.map_or(&[][..], |p| &p.addresses),
            "since": stat("start-date").or_else(|| stat("duration").map(|d| now.saturating_sub(d))),
            "rx": stat("bytes-rx"),
            "tx": stat("bytes-tx"),
            "error": bearers.iter().filter(|_| !up).find_map(|b| word(&b["status"]["connection-error"]["message"])),
        },
    })
}

fn mm(args: &[&str]) -> R<Value> {
    let out = check(&[&["mmcli"], args, &["--output-json"]].concat(), 10)?;
    serde_json::from_str(&out).map_err(|_| "mmcli answered something unreadable".into())
}

/// Nothing while ModemManager has no modem: it goes and comes around a change of slots.
fn modem() -> R<Option<Value>> {
    match mm(&["-m", "any"]) {
        Ok(mut answer) => Ok(Some(answer["modem"].take())),
        Err(e) if e.contains("couldn't find modem") => Ok(None),
        Err(e) => Err(e),
    }
}

/// The newest first.
fn bearers(modem: &Value) -> Vec<Value> {
    let paths: Vec<&str> = words(&modem["generic"]["bearers"]).filter(|p| object(p, "Bearer")).collect();
    paths.iter().rev().take(3).filter_map(|p| mm(&["-b", p]).ok()).map(|mut a| a["bearer"].take()).collect()
}

fn saved() -> R<Option<Profile>> {
    let done = run(&["nmcli", "-t", "-f", FIELDS, "connection", "show", "id", PROFILE], 10)?;
    Ok((done.code == 0).then(|| profile(&done.out)))
}

fn radio() -> R<bool> {
    Ok(check(&["nmcli", "radio", "wwan"], 10)? == "enabled")
}

fn routes() -> (String, String) {
    (text("/proc/net/route"), text("/proc/net/ipv6_route"))
}

pub fn mobile(_: &Value) -> R {
    let pending = if is_root() { CHANGE.catch_up() } else { None };
    let modem = modem()?;
    let bearers = modem.as_ref().map(bearers).unwrap_or_default();
    let (v4, v6) = routes();
    let mut state = report(modem.as_ref(), &bearers, saved()?.as_ref(), radio()?, (&v4, &v6), now() as u64);
    state["pending"] = json!(pending);
    Ok(state)
}

fn numbers(modem: &Value, sim: Option<&Value>) -> Value {
    let card = sim.map(|s| &s["sim"]["properties"]);
    json!({
        "imei": word(&modem["3gpp"]["imei"]),
        "iccid": card.and_then(|c| word(&c["iccid"])),
        "imsi": card.and_then(|c| word(&c["imsi"])),
        "phone": words(&modem["generic"]["own-numbers"]).collect::<Vec<_>>(),
    })
}

/// Asked for with a button: what names the phone and the card to the world.
pub fn mobile_numbers(_: &Value) -> R {
    let modem = modem()?.ok_or(NO_MODEM)?;
    let sim = word(&modem["generic"]["sim"]).filter(|p| object(p, "SIM")).map(|p| mm(&["-i", p])).transpose()?;
    Ok(numbers(&modem, sim.as_ref()))
}

// -- changes ------------------------------------------------------------------

fn done() -> R {
    Ok(json!({"done": true}))
}

/// There is one way back, so one change waits at a time.
fn free() -> R<()> {
    need_root()?;
    if CHANGE.is_pending() {
        return Err("a change is already waiting to be confirmed".into());
    }
    Ok(())
}

/// The profile as NetworkManager keeps it on disk. Putting the copy back is the way back: no command then holds a
/// password.
fn keyfile() -> R<(String, String)> {
    let list = check(&["nmcli", "-t", "-f", "NAME,FILENAME", "connection", "show"], 10)?;
    let path = list.lines().map(split_terse).find(|f| f.len() == 2 && f[0] == PROFILE).map(|f| f[1].clone());
    let path = path.filter(|p| re(KEYFILE).is_match(p)).ok_or("no way back: the profile's file was not found")?;
    let content = std::fs::read_to_string(&path).map_err(|_| "no way back: the profile's file cannot be read")?;
    Ok((path, content))
}

/// Only this profile is read again, NetworkManager and the Wi-Fi are left alone.
fn restore(kept: &str, path: &str, was_on: bool) -> String {
    let direction = if was_on { "up" } else { "down" };
    format!("cp {kept} '{path}'\nnmcli connection load '{path}'\nnmcli --wait 30 connection {direction} id {PROFILE}")
}

/// After a boot or a change of slots the modem takes a while to be there.
fn patiently(command: &str) -> String {
    format!("for i in 1 2 3 4 5 6; do timeout 30 {command} && break; sleep 10; done")
}

/// A way back that could not be armed must not stay half there: it would hold up every later change.
fn arm(previous: Option<&str>, undo: &str) -> R<()> {
    CHANGE.arm_commands(previous, undo).inspect_err(|_| CHANGE.abandon())
}

/// Write `values` into the profile and make them act at once. A risky change is armed first, and undone right here when
/// the connection does not come up with it.
fn apply(before: &Profile, values: &[&str], on: bool, risky: bool) -> R {
    if risky {
        let (path, content) = keyfile()?;
        arm(Some(&content), &restore(&CHANGE.kept(), &path, before.auto))?;
    }
    let args = [&["nmcli", "connection", "modify", "id", PROFILE], values].concat();
    if !run(&args, 20).is_ok_and(|d| d.code == 0) {
        if risky {
            CHANGE.abandon();
        }
        // what nmcli says about a bad value may quote it
        return Err("NetworkManager did not take the change".into());
    }
    // no leaving by `?` from here on: a change that is made has to answer with its way back
    let ready = modem().ok().flatten().is_some_and(|m| matches!(phase(&m, radio().unwrap_or(false)), "home" | "roaming"));
    if !on {
        // fails when it was not up, which is what was wanted
        let _ = run(&["nmcli", "connection", "down", "id", PROFILE], 30);
    } else if ready {
        if let Err(e) = check(&["nmcli", "--wait", "30", "connection", "up", "id", PROFILE], 40) {
            if !risky {
                return Ok(json!({"problem": e}));
            }
            CHANGE.revert()?;
            return Err(format!("could not connect, the settings are back as they were: {e}"));
        }
    }
    Ok(json!({"pending": if risky { CHANGE.left() } else { None }}))
}

pub fn mobile_set(params: &Value) -> R {
    free()?;
    let wanted = s(params, "internet");
    if !["off", "reserve", "first"].contains(&wanted.as_str()) {
        return Err("no such choice".into());
    }
    let before = saved()?.ok_or(NO_PROFILE)?;
    let (v4, v6) = routes();
    let wifi = wifi_metric(&v4);
    let turns_first = wanted == "first" && internet(&before, wifi) != "first";
    // only once the SIM has been seen to work: then the way back is tried against the real thing
    if turns_first && before.state != "activated" {
        return Err("first needs the SIM internet up".into());
    }
    let metric = if wanted == "first" { FIRST.min(wifi.saturating_sub(1)).max(1) } else { RESERVE.max(wifi + 100) }.to_string();
    let on = wanted != "off";
    let mut values = vec!["connection.autoconnect", if on { "yes" } else { "no" }];
    values.extend(["gsm.home-only", if flag(params, "roaming") { "no" } else { "yes" }]);
    if on {
        values.extend(["ipv4.route-metric", &metric, "ipv6.route-metric", &metric]);
        // many a Wi-Fi has no IPv6: a reserve offering a default route for it would be used all the time
        values.extend(["ipv6.never-default", if wanted == "reserve" { "yes" } else { "no" }]);
    }
    apply(&before, &values, on, turns_first || only_sim(&v4, &v6))
}

pub fn mobile_apn(params: &Value) -> R {
    free()?;
    let (apn, user, password) = (s(params, "apn"), s(params, "user"), s(params, "password"));
    if !apn.is_empty() && !re(APN).is_match(&apn) {
        return Err("bad APN".into());
    }
    if [&user, &password].iter().any(|v| !v.is_empty() && !re(LOGIN).is_match(v)) {
        return Err("bad user name or password".into());
    }
    let before = saved()?.ok_or(NO_PROFILE)?;
    // empty means what the network gives by itself, not a guess from a list of operators
    let mut values = vec!["gsm.auto-config", "no", "gsm.apn", &apn, "gsm.username", &user];
    // the password is never read back, so an empty field beside a name keeps the saved one
    if !password.is_empty() || user.is_empty() {
        values.extend(["gsm.password", &password]);
    }
    let (v4, v6) = routes();
    apply(&before, &values, before.auto, before.auto && only_sim(&v4, &v6))
}

pub fn mobile_connect(_: &Value) -> R {
    free()?;
    if !saved()?.ok_or(NO_PROFILE)?.auto {
        return Err("mobile internet is switched off".into());
    }
    check(&["nmcli", "--wait", "30", "connection", "up", "id", PROFILE], 40)?;
    done()
}

pub fn mobile_network(params: &Value) -> R {
    free()?;
    let wanted = s(params, "network");
    let modem = modem()?.ok_or(NO_MODEM)?;
    if !choices(&modem).iter().any(|c| c.1 == wanted) {
        return Err("no such network choice".into());
    }
    // ModemManager refuses this while the card is missing or locked
    if matches!(word(&modem["generic"]["state"]), Some("failed" | "locked")) {
        return Err("the network can be chosen only with a working SIM".into());
    }
    let (v4, v6) = routes();
    let risky = only_sim(&v4, &v6);
    if risky {
        let was = word(&modem["generic"]["current-modes"]).and_then(mode_id).ok_or("no way back: the present choice is unknown")?;
        let quoted: Vec<String> = mode_args(&was).iter().map(|a| format!("'{a}'")).collect();
        arm(None, &patiently(&format!("mmcli -m any {}", quoted.join(" "))))?;
    }
    let values = mode_args(&wanted);
    let mut args = vec!["mmcli", "-m", "any"];
    args.extend(values.iter().map(String::as_str));
    if let Err(e) = check(&args, 30) {
        if risky {
            CHANGE.revert()?;
        }
        return Err(e);
    }
    Ok(json!({"pending": if risky { CHANGE.left() } else { None }}))
}

/// Whether the Wi-Fi in the same processor minds is not known: switching off undoes itself unless it is kept.
pub fn mobile_radio(params: &Value) -> R {
    free()?;
    let on = flag(params, "on");
    if radio()? == on {
        return done();
    }
    if !on {
        arm(None, "nmcli radio wwan on")?;
    }
    if let Err(e) = check(&["nmcli", "radio", "wwan", if on { "on" } else { "off" }], 30) {
        if !on {
            CHANGE.revert()?;
        }
        return Err(e);
    }
    Ok(json!({"pending": if on { None } else { CHANGE.left() }}))
}

pub fn mobile_slot(params: &Value) -> R {
    free()?;
    let modem = modem()?.ok_or(NO_MODEM)?;
    let count = slots(&modem).len() as u64;
    let wanted = s(params, "slot").parse::<u64>().ok().filter(|w| (1..=count).contains(w)).ok_or("no such slot")?;
    let was = number(&modem["generic"]["primary-sim-slot"]).ok_or("no way back: the present slot is unknown")?;
    if wanted == was {
        return done();
    }
    arm(None, &patiently(&format!("mmcli -m any --set-primary-sim-slot={was}")))?;
    if let Err(e) = check(&["mmcli", "-m", "any", &format!("--set-primary-sim-slot={wanted}")], 30) {
        CHANGE.revert()?;
        return Err(e);
    }
    Ok(json!({"pending": CHANGE.left()}))
}

/// The tries left, when the card is waiting for its PIN at all.
fn waiting_for_pin(modem: &Value) -> R<Option<u64>> {
    if phase(modem, true) != "pin" {
        return Err("the SIM is not waiting for a PIN".into());
    }
    match tries(modem, "sim-pin") {
        Some(0) => Err("the SIM is not waiting for a PIN".into()),
        left => Ok(left),
    }
}

/// Three wrong PINs lock the card. Nothing tries by itself, and the PIN is neither kept nor written anywhere.
pub fn mobile_pin(params: &Value) -> R {
    need_root()?;
    let pin = s(params, "pin");
    if !re(PIN).is_match(&pin) {
        return Err("a PIN is 4 to 8 digits".into());
    }
    let card = modem()?.ok_or(NO_MODEM)?;
    if waiting_for_pin(&card)?.is_none_or(|left| left <= 1) {
        confirmed(params, "pin", "pin")?;
    }
    let sim = word(&card["generic"]["sim"]).filter(|p| object(p, "SIM")).ok_or("the SIM is not waiting for a PIN")?;
    // the PIN comes fourth: a time-out names only the first three words
    match run(&["mmcli", "-i", sim, &format!("--pin={pin}")], 20) {
        Ok(sent) if sent.code == 0 => return done(),
        Ok(_) => {}
        // it may have reached the card: the next try should be made knowing the count
        Err(_) => return Err("no answer about the PIN, look at the tries left before another one".into()),
    }
    // a message of its own: what mmcli says is not passed on
    Err(match modem()?.as_ref().and_then(|m| tries(m, "sim-pin")) {
        Some(left) => format!("the SIM did not accept the PIN, tries left: {left}"),
        None => "the SIM did not accept the PIN".into(),
    })
}

pub fn mobile_confirm(_: &Value) -> R {
    need_root()?;
    CHANGE.confirm()?;
    done()
}

pub fn mobile_revert(_: &Value) -> R {
    need_root()?;
    CHANGE.revert()?;
    done()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// mmcli's own answer on the phone without a card (numbers replaced).
    const NO_SIM: &str = include_str!("../testdata/mm-nosim.json");

    fn no_sim() -> Value {
        serde_json::from_str::<Value>(NO_SIM).unwrap()["modem"].take()
    }

    /// Made up, in mmcli's shapes: the real answer with some values changed.
    fn made_up(state: &str, changes: &[(&str, Value)]) -> Value {
        let mut modem = no_sim();
        modem["generic"]["state"] = json!(state);
        modem["generic"]["state-failed-reason"] = json!("--");
        modem["generic"]["sim"] = json!("/org/freedesktop/ModemManager1/SIM/0");
        modem["generic"]["sim-slots"] = json!(["/", "/org/freedesktop/ModemManager1/SIM/0"]);
        for (pointer, value) in changes {
            *modem.pointer_mut(pointer).unwrap() = value.clone();
        }
        modem
    }

    fn registered(state: &str, registration: &str) -> Value {
        made_up(state, &[
            ("/3gpp/registration-state", json!(registration)),
            ("/3gpp/operator-name", json!("Test Operator")),
            ("/generic/access-technologies", json!(["lte"])),
            ("/generic/signal-quality/value", json!("67")),
        ])
    }

    fn locked(lock: &str, retries: Value) -> Value {
        made_up("locked", &[("/generic/unlock-required", json!(lock)), ("/generic/unlock-retries", retries)])
    }

    // made up after /proc/net/route and ipv6_route
    const HEADER: &str = "Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\tMTU\tWindow\tIRTT\n";
    const BY_WIFI: &str = "wlan0\t00000000\t010200C0\t0003\t0\t0\t600\t00000000\t0\t0\t0\nwlan0\t000200C0\t00000000\t0001\t0\t0\t600\t00FFFFFF\t0\t0\t0\n";
    const BY_SIM: &str = "qmapmux0.0\t00000000\t00000000\t0001\t0\t0\t1000\t00000000\t0\t0\t0\n";

    fn state(modem: &Value, radio: bool) -> Value {
        report(Some(modem), &[], None, radio, ("", ""), 0)
    }

    #[test]
    fn without_a_card_as_the_phone_said_it() {
        let v4 = format!("{HEADER}{BY_WIFI}");
        let s = report(Some(&no_sim()), &[], None, true, (&v4, ""), 0);
        assert_eq!((s["phase"].as_str(), s["through"].as_str()), (Some("no-sim"), Some("wifi")));
        assert_eq!((s["slot"].as_u64(), &s["slots"]), (Some(2), &json!([false, false])));
        assert_eq!((&s["signal"], &s["operator"], &s["tries"], &s["rejected"]), (&Value::Null, &Value::Null, &Value::Null, &Value::Null));
        // this modem cannot be held to 4G alone
        let names: Vec<&str> = s["networks"].as_array().unwrap().iter().filter_map(|n| n["name"].as_str()).collect();
        assert_eq!(names, ["auto", "3g4g", "3g", "2g"]);
        assert_eq!(s["networks"][0]["id"], "2g|3g|4g/4g");
        assert_eq!(s["networks"][1]["id"], "3g|4g/4g");
        assert_eq!(s["networks"][2]["id"], "3g/none");
        assert_eq!(s["network"], "2g|3g|4g/4g");
        // neither the IMEI nor the identifier goes with the state
        let all = s.to_string();
        assert!(!all.contains("350000000000000") && !all.contains("0123456789abcdef"), "{all}");
    }

    #[test]
    fn a_locked_card() {
        let retries = json!(["sim-pin (3)", "sim-puk (10)", "sim-pin2 (3)", "sim-puk2 (10)"]);
        let pin = locked("sim-pin", retries.clone());
        assert_eq!((state(&pin, true)["phase"].as_str(), state(&pin, true)["tries"].as_u64()), (Some("pin"), Some(3)));
        assert_eq!(waiting_for_pin(&pin), Ok(Some(3)));
        assert_eq!(waiting_for_pin(&locked("sim-pin", json!(["sim-pin2 (3)", "sim-pin (1)"]))), Ok(Some(1)));
        assert_eq!(waiting_for_pin(&locked("sim-pin", json!([]))), Ok(None));
        let puk = locked("sim-puk", retries);
        assert_eq!((state(&puk, true)["phase"].as_str(), state(&puk, true)["tries"].as_u64()), (Some("puk"), Some(10)));
        assert!(waiting_for_pin(&puk).is_err() && waiting_for_pin(&no_sim()).is_err());
        // a second PIN that is still locked does not stop a working modem
        let working = made_up("registered", &[("/generic/unlock-required", json!("sim-pin2")), ("/3gpp/registration-state", json!("home"))]);
        assert_eq!(state(&working, true)["phase"], "home");
    }

    #[test]
    fn registered_roaming_refused_and_off() {
        let home = state(&registered("registered", "home"), true);
        assert_eq!((home["phase"].as_str(), home["operator"].as_str()), (Some("home"), Some("Test Operator")));
        assert_eq!((home["generation"].as_str(), home["signal"].as_u64()), (Some("4G"), Some(67)));
        assert_eq!(home["slots"], json!([false, true]));
        assert_eq!(state(&registered("registered", "roaming"), true)["phase"], "roaming");
        assert_eq!(state(&registered("searching", "searching"), true)["phase"], "searching");
        assert_eq!(state(&registered("enabled", "idle"), true)["phase"], "searching");
        let refused = made_up("enabled", &[
            ("/3gpp/registration-state", json!("denied")),
            ("/3gpp/network-rejection-error", json!("roaming-not-allowed-in-location-area")),
        ]);
        let s = state(&refused, true);
        assert_eq!((s["phase"].as_str(), s["rejected"].as_str()), (Some("refused"), Some("roaming-not-allowed-in-location-area")));
        assert_eq!(state(&registered("disabled", "--"), true)["phase"], "starting");
        assert_eq!(state(&registered("registered", "home"), false)["phase"], "off");
        assert_eq!(report(None, &[], None, true, ("", ""), 0)["phase"], "no-modem");
    }

    #[test]
    fn a_connection_that_is_up() {
        // made up after mmcli -b and nmcli -t
        let bearer = json!({"status": {"connected": "yes", "interface": "qmapmux0.0", "connection-error": {"name": "--", "message": "--"}},
            "stats": {"start-date": "--", "duration": "90", "bytes-rx": "5000", "bytes-tx": "700"}});
        let shown = "connection.autoconnect:yes\nipv4.route-metric:1000\ngsm.apn:\ngsm.username:\ngsm.home-only:yes\n\
            GENERAL.STATE:activated\nGENERAL.IP-IFACE:qmapmux0.0\nIP4.ADDRESS[1]:198.51.100.2/30\n\
            IP6.ADDRESS[1]:2001\\:db8\\:\\:2/64\nIP6.ADDRESS[2]:fe80\\:\\:1/64\n";
        let p = profile(shown);
        let v4 = format!("{HEADER}{BY_WIFI}{BY_SIM}");
        let s = report(Some(&registered("connected", "home")), &[bearer], Some(&p), true, (&v4, ""), 1000);
        assert_eq!(s["profile"], json!({"internet": "reserve", "roaming": false, "apn": "", "user": ""}));
        assert_eq!(s["link"], json!({"up": true, "interface": "qmapmux0.0", "addresses": ["198.51.100.2/30", "2001:db8::2/64"],
            "since": 910, "rx": 5000, "tx": 700, "error": null}));
        assert_eq!(s["through"], "wifi");
        let v4 = format!("{HEADER}{BY_SIM}");
        assert_eq!(report(None, &[], None, true, (&v4, ""), 0)["through"], "sim");
    }

    #[test]
    fn a_connection_that_failed_says_why() {
        let bearer = json!({"status": {"connected": "no", "connection-error": {"message": "made-up reason"}}, "stats": {"duration": "--"}});
        let p = profile("connection.autoconnect:yes\nipv4.route-metric:50\ngsm.apn:internet.example\ngsm.username:me\\\\name\ngsm.home-only:no\n");
        let s = report(Some(&registered("registered", "home")), &[bearer], Some(&p), true, ("", ""), 0);
        assert_eq!((s["link"]["up"].as_bool(), s["link"]["error"].as_str()), (Some(false), Some("made-up reason")));
        assert_eq!(s["profile"], json!({"internet": "first", "roaming": true, "apn": "internet.example", "user": "me\\name"}));
        assert_eq!(internet(&profile("connection.autoconnect:no\nipv4.route-metric:1000\n"), 600), "off");
        assert_eq!(internet(&profile("connection.autoconnect:yes\nipv4.route-metric:-1\n"), 600), "reserve");
    }

    #[test]
    fn which_way_the_phone_goes_out() {
        let both = format!("{HEADER}{BY_SIM}{BY_WIFI}");
        assert_eq!((through(&both, ""), wifi_metric(&both), only_sim(&both, "")), (Some("wifi"), 600, false));
        let sim = format!("{HEADER}{BY_SIM}");
        assert_eq!((through(&sim, ""), only_sim(&sim, "")), (Some("sim"), true));
        assert_eq!((through(HEADER, ""), only_sim(HEADER, ""), wifi_metric(HEADER)), (None, false, 600));
        let zero = "0".repeat(32);
        let v6 = format!("{zero} 00 {zero} 00 {zero} ffffffff 00000001 00000000 00200200       lo\n\
            {zero} 00 {zero} 00 fe800000000000000000000000000001 00000400 00000001 00000000 00000003 rmnet_data0\n");
        assert_eq!((through("", &v6), only_sim("", &v6)), (Some("sim"), true));
        // a Wi-Fi without internet is pushed back by NetworkManager: the SIM is the way, and the metric is still 600
        let dead = format!("{HEADER}{BY_SIM}{}", BY_WIFI.replace("\t600\t", "\t20600\t"));
        assert_eq!((through(&dead, ""), only_sim(&dead, ""), wifi_metric(&dead)), (Some("sim"), true, 600));
        // IPv6 through the SIM beside a Wi-Fi for IPv4 is not "the SIM only"
        assert!(!only_sim(&format!("{HEADER}{BY_WIFI}"), &v6));
    }

    #[test]
    fn numbers_only_when_asked() {
        let sim = json!({"sim": {"properties": {"iccid": "8900000000000000000", "imsi": "001010000000000"}}});
        let n = numbers(&no_sim(), Some(&sim));
        assert_eq!(n, json!({"imei": "350000000000000", "iccid": "8900000000000000000", "imsi": "001010000000000", "phone": []}));
        assert_eq!(numbers(&no_sim(), None)["iccid"], Value::Null);
    }

    #[test]
    fn nothing_becomes_an_option_or_a_command() {
        for good in ["internet", "internet.example.com", "a_b-c"] {
            assert!(re(APN).is_match(good), "{good}");
        }
        for bad in ["-x", "a b", "a;b", "a\nb", "", &"a".repeat(65)] {
            assert!(!re(APN).is_match(bad), "{bad:?}");
        }
        assert!(re(LOGIN).is_match("user name@example") && re(LOGIN).is_match("p'$(x)-"));
        assert!(!re(LOGIN).is_match("--ask") && !re(LOGIN).is_match("a\nb") && !re(LOGIN).is_match("a\u{0}"));
        assert!(re(PIN).is_match("0000") && re(PIN).is_match("12345678"));
        assert!(!re(PIN).is_match("123") && !re(PIN).is_match("123456789") && !re(PIN).is_match("12a4"));
        assert!(object("/org/freedesktop/ModemManager1/SIM/0", "SIM"));
        assert!(!object("/org/freedesktop/ModemManager1/SIM/", "SIM") && !object("--pin=1", "SIM") && !object("/", "SIM"));
        assert_eq!(mode_id("allowed: 2g; preferred: none").as_deref(), Some("2g/none"));
        assert_eq!(mode_id("allowed: 2g'; reboot; preferred: none"), None);
        assert_eq!(mode_args("3g|4g/4g"), ["--set-allowed-modes=3g|4g", "--set-preferred-mode=4g"]);
        assert_eq!(mode_args("2g/none"), ["--set-allowed-modes=2g"]);
        assert!(re(KEYFILE).is_match("/etc/NetworkManager/system-connections/mobile.nmconnection"));
        assert!(!re(KEYFILE).is_match("/etc/NetworkManager/system-connections/a'b") && !re(KEYFILE).is_match("/tmp/x"));
    }

    #[test]
    fn the_way_back_reads_one_profile_again() {
        let script = restore("/k", "/etc/NetworkManager/system-connections/mobile.nmconnection", false);
        assert_eq!(script, "cp /k '/etc/NetworkManager/system-connections/mobile.nmconnection'\n\
            nmcli connection load '/etc/NetworkManager/system-connections/mobile.nmconnection'\n\
            nmcli --wait 30 connection down id mobile");
        assert!(restore("/k", "/p", true).ends_with("connection up id mobile"));
    }
}
