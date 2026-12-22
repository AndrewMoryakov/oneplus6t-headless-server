# Phone-side half of the panel. It is sent over SSH and run from memory, so
# nothing gets installed on the phone. One JSON request per line on stdin, one
# JSON reply per line on stdout. Keep this file ASCII.
import base64
import glob
import hashlib
import hmac
import json
import os
import pwd
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time

IS_ROOT = os.geteuid() == 0
USER = os.environ.get("SUDO_USER") or pwd.getpwuid(os.getuid()).pw_name
HOME = pwd.getpwnam(USER).pw_dir
NOSUSPEND = HOME + "/.cache/sxmo/sxmo.nosuspend"
OUT = threading.Lock()

PERSIST = {
    "sysfs": "/etc/tmpfiles.d/90-phone-panel.conf",
    "sysctl": "/etc/sysctl.d/90-phone-panel.conf",
    "modload": "/etc/modules-load.d/90-phone-panel.conf",
    "blacklist": "/etc/modprobe.d/90-phone-panel.conf",
}

# Losing any of these can cut the only way into a phone with a dead screen.
PROTECTED_UNITS = re.compile(
    r"^(sshd|usb-ncm|NetworkManager|wpa_supplicant|rmtfs|tqftpserv|pd-mapper|"
    r"nftables|dbus.*|systemd-.*|user@.*)(\.service)?$")
PROTECTED_MODULES = re.compile(
    r"^(libcomposite|usb_f_.*|u_ether|ath10k.*|mac80211|cfg80211|qcom.*|"
    r"ufs.*|phy_qcom.*|dwc3.*)$")


class PanelError(Exception):
    pass


def rd(path, default=None):
    try:
        with open(path, errors="replace") as f:
            return f.read().strip().strip("\0")
    except OSError:
        return default


def num(path, default=None):
    try:
        return int(rd(path))
    except (TypeError, ValueError):
        return default


def run(args, timeout=20, stdin=None):
    env = dict(os.environ, LC_ALL="C.UTF-8", SYSTEMD_PAGER="")
    try:
        # never let a command read the agent's own stdin, it carries the requests
        feed = {"stdin": subprocess.DEVNULL} if stdin is None else {"input": stdin}
        p = subprocess.run(args, capture_output=True, text=True, timeout=timeout,
                           env=env, errors="replace", **feed)
    except FileNotFoundError:
        raise PanelError("not installed: " + args[0])
    except subprocess.TimeoutExpired:
        raise PanelError("timed out: " + " ".join(args[:3]))
    return p.returncode, p.stdout, p.stderr


def check(args, timeout=60):
    rc, out, err = run(args, timeout)
    if rc != 0:
        raise PanelError((err or out).strip()[-600:] or "exit %d" % rc)
    return out.strip()


def need_root():
    if not IS_ROOT:
        raise PanelError("needs-root")


def confirmed(params, name, why):
    if params.get("confirm") != name:
        raise PanelError("confirm:" + name + ":" + why)


def cached(ttl):
    def wrap(fn):
        store = {}

        def inner():
            if time.time() - store.get("at", 0) > ttl:
                store["value"] = fn()
                store["at"] = time.time()
            return store["value"]
        inner.drop = store.clear
        return inner
    return wrap


# -- live metrics -------------------------------------------------------------

_prev_cpu = {}
_prev_net = {}


def cpu_usage():
    result = []
    with open("/proc/stat") as f:
        for line in f:
            if not line.startswith("cpu"):
                break
            name, *fields = line.split()
            values = [int(v) for v in fields[:8]]
            total, idle = sum(values), values[3] + values[4]
            old_total, old_idle = _prev_cpu.get(name, (0, 0))
            _prev_cpu[name] = (total, idle)
            span = total - old_total
            busy = 100.0 * (span - (idle - old_idle)) / span if span > 0 else 0.0
            result.append(round(max(0.0, min(100.0, busy)), 1))
    return result  # [total, cpu0, cpu1, ...]


def net_rates():
    now = time.time()
    result = {}
    with open("/proc/net/dev") as f:
        for line in f.readlines()[2:]:
            name, data = line.split(":", 1)
            name = name.strip()
            if name in ("lo", "sit0"):
                continue
            fields = data.split()
            rx, tx = int(fields[0]), int(fields[8])
            old = _prev_net.get(name)
            _prev_net[name] = (now, rx, tx)
            span = now - old[0] if old else 0
            result[name] = {
                "rx": rx, "tx": tx,
                "rx_rate": max(0, rx - old[1]) / span if span else 0,
                "tx_rate": max(0, tx - old[2]) / span if span else 0,
                "up": rd("/sys/class/net/%s/operstate" % name) != "down",
            }
    return result


def thermal():
    zones = []
    for p in glob.glob("/sys/class/thermal/thermal_zone*"):
        temp = num(p + "/temp")
        if temp is not None:
            zones.append([rd(p + "/type", "?"), round(temp / 1000.0, 1)])
    return sorted(zones)


def power():
    battery, chargers = None, []
    for p in glob.glob("/sys/class/power_supply/*"):
        kind = rd(p + "/type")
        if kind == "Battery":
            temp = num(p + "/temp")
            battery = {
                "capacity": num(p + "/capacity"),
                "status": rd(p + "/status"),
                "voltage": (num(p + "/voltage_now") or 0) / 1e6,
                "current": (num(p + "/current_now") or 0) / 1e6,
                "temp": temp / 10.0 if temp is not None else None,
                "full": num(p + "/charge_full"),
                "design": num(p + "/charge_full_design"),
                "technology": rd(p + "/technology"),
            }
        else:
            chargers.append({
                "name": os.path.basename(p),
                "online": num(p + "/online"),
                "status": rd(p + "/status"),
                "current_max": (num(p + "/current_max") or 0) / 1e6,
                "usb_type": rd(p + "/usb_type"),
            })
    return battery, chargers


@cached(10)
def wifi_now():
    try:
        _, out, _ = run(["nmcli", "-t", "-f", "IN-USE,SIGNAL,SSID", "device",
                         "wifi", "list", "--rescan", "no"], 8)
    except PanelError:
        return None
    for line in out.splitlines():
        parts = split_terse(line)
        if len(parts) >= 3 and parts[0] == "*":
            return {"signal": int(parts[1] or 0), "ssid": parts[2]}
    return None


@cached(20)
def failed_units():
    _, out, _ = run(["systemctl", "--failed", "--no-legend", "--plain"], 10)
    return [line.split()[0] for line in out.splitlines() if line.strip()]


def metrics(params):
    mem = {}
    with open("/proc/meminfo") as f:
        for line in f:
            key, value = line.split(":", 1)
            mem[key] = int(value.split()[0]) * 1024
    disk = shutil.disk_usage("/")
    battery, chargers = power()
    pressure = {}
    for kind in ("cpu", "memory", "io"):
        text = rd("/proc/pressure/" + kind)
        if text:
            pressure[kind] = float(re.search(r"avg10=([\d.]+)", text).group(1))
    return {
        "time": time.time(),
        "uptime": float(rd("/proc/uptime", "0").split()[0]),
        "load": [float(v) for v in rd("/proc/loadavg", "0 0 0").split()[:3]],
        "cpu": cpu_usage(),
        "freq": [num("/sys/devices/system/cpu/cpu%d/cpufreq/scaling_cur_freq" % i, 0)
                 for i in range(os.cpu_count())],
        "mem": {"total": mem.get("MemTotal", 0), "available": mem.get("MemAvailable", 0),
                "swap_total": mem.get("SwapTotal", 0), "swap_free": mem.get("SwapFree", 0)},
        "disk": {"total": disk.total, "used": disk.used},
        "thermal": thermal(),
        "battery": battery,
        "chargers": chargers,
        "net": net_rates(),
        "wifi": wifi_now(),
        "gpu": {"freq": num(next(iter(glob.glob("/sys/class/devfreq/*.gpu")), "") + "/cur_freq", 0)},
        "remoteproc": sorted([rd(p + "/name"), rd(p + "/state")]
                             for p in glob.glob("/sys/class/remoteproc/*")),
        "pressure": pressure,
        "failed": failed_units(),
        "nosuspend": os.path.exists(NOSUSPEND),
    }


def info(params):
    release = dict(line.split("=", 1) for line in (rd("/etc/os-release") or "").splitlines()
                   if "=" in line)
    clusters = []
    for p in sorted(glob.glob("/sys/devices/system/cpu/cpufreq/policy*")):
        clusters.append({"cpus": [int(c) for c in (rd(p + "/affected_cpus") or "").split()],
                         "max": num(p + "/cpuinfo_max_freq", 0)})
    return {
        "hostname": os.uname().nodename,
        "os": release.get("PRETTY_NAME", "Linux").strip('"'),
        "kernel": os.uname().release,
        "arch": os.uname().machine,
        "model": rd("/proc/device-tree/model", "?"),
        "cmdline": rd("/proc/cmdline", ""),
        "clusters": clusters,
        "user": USER,
    }


# -- services -----------------------------------------------------------------

def valid_unit(name):
    if not re.match(r"^[A-Za-z0-9_@.\\:-]+\.(service|timer|socket)$", name or ""):
        raise PanelError("bad unit name")
    return name


def services(params):
    units = json.loads(check(["systemctl", "list-units", "--type=service", "--all",
                              "--output=json", "--no-pager"]) or "[]")
    files = json.loads(check(["systemctl", "list-unit-files", "--type=service",
                              "--output=json", "--no-pager"]) or "[]")
    table = {}
    for f in files:
        name = os.path.basename(f["unit_file"])
        if not name.endswith("@.service"):
            table[name] = {"unit": name, "enabled": f["state"], "active": "inactive",
                           "sub": "dead", "description": ""}
    for u in units:
        row = table.setdefault(u["unit"], {"unit": u["unit"], "enabled": ""})
        row.update(active=u["active"], sub=u["sub"], description=u.get("description", ""))
    for row in table.values():
        row["protected"] = bool(PROTECTED_UNITS.match(row["unit"]))
    return sorted(table.values(), key=lambda r: r["unit"].lower())


def service_action(params):
    need_root()
    unit, action = valid_unit(params.get("unit")), params.get("action")
    if action not in ("start", "stop", "restart", "enable", "disable", "mask", "unmask"):
        raise PanelError("unknown action")
    if action in ("stop", "disable", "mask", "restart") and PROTECTED_UNITS.match(unit):
        confirmed(params, unit, "access")
    check(["systemctl", action, "--", unit])
    failed_units.drop()
    return {"done": True}


def unit_log(params):
    unit = valid_unit(params.get("unit"))
    return check(["journalctl", "-u", unit, "-n", "120", "-o", "short-iso",
                  "--no-pager", "-q"]) or ""


# -- processes ----------------------------------------------------------------

_prev_proc = {"at": 0.0, "used": {}}
PROC_LOCK = threading.Lock()


def proc_times():
    tick = os.sysconf("SC_CLK_TCK")
    result = {}
    for entry in os.listdir("/proc"):
        stat = rd("/proc/%s/stat" % entry) if entry.isdigit() else None
        if stat:
            fields = stat[stat.rindex(")") + 2:].split()
            comm = stat[stat.index("(") + 1:stat.rindex(")")]
            result[entry] = (comm, (int(fields[11]) + int(fields[12])) / tick, int(fields[21]))
    return result


def processes(params):
    page = os.sysconf("SC_PAGE_SIZE")
    with PROC_LOCK:
        # a CPU share needs a window of at least a second to mean anything
        if time.time() - _prev_proc["at"] > 15:
            _prev_proc.update(at=time.time(), used=proc_times())
        time.sleep(max(0.0, 1.0 - (time.time() - _prev_proc["at"])))
        now, current = time.time(), proc_times()
        old, span = _prev_proc["used"], now - _prev_proc["at"]
        _prev_proc.update(at=now, used=current)
    names, rows = {}, []
    for entry, (comm, used, resident) in current.items():
        cmd = (rd("/proc/%s/cmdline" % entry) or "").replace("\0", " ")
        if not cmd:  # kernel thread
            continue
        try:
            uid = os.stat("/proc/" + entry).st_uid
        except OSError:
            continue
        if uid not in names:
            try:
                names[uid] = pwd.getpwuid(uid).pw_name
            except KeyError:
                names[uid] = str(uid)
        cpu = 100.0 * (used - old[entry][1]) / span if entry in old else 0.0
        rows.append({"pid": int(entry), "name": comm, "cmd": cmd[:200], "user": names[uid],
                     "cpu": round(max(cpu, 0.0), 1), "rss": resident * page,
                     "panel": "chr(82)+chr(68)+chr(89)" in cmd})
    rows.sort(key=lambda r: (r["cpu"], r["rss"]), reverse=True)
    return rows[:80]


def process_signal(params):
    pid = int(params.get("pid", 0))
    sig = {"TERM": 15, "KILL": 9, "HUP": 1}.get(params.get("signal"))
    if pid <= 1 or sig is None:
        raise PanelError("bad request")
    if pid == os.getpid() or pid == os.getppid():
        raise PanelError("that is the panel's own connection")
    cmd = (rd("/proc/%d/cmdline" % pid) or "").replace("\0", " ")
    if "sshd" in cmd or "NetworkManager" in cmd:
        confirmed(params, str(pid), "access")
    try:
        os.kill(pid, sig)
    except PermissionError:
        raise PanelError("needs-root")
    except ProcessLookupError:
        raise PanelError("process already gone")
    return {"done": True}


# -- journal ------------------------------------------------------------------

def logs(params):
    args = ["journalctl", "--no-pager", "-q", "-o", "json"]
    if params.get("boot", True):
        args.append("-b")
    if params.get("kernel"):
        args.append("-k")
    if str(params.get("priority", "")) in ("0", "1", "2", "3", "4", "5", "6"):
        args += ["-p", str(params["priority"])]
    if params.get("unit"):
        args += ["-u", valid_unit(params["unit"])]
    query = (params.get("query") or "").lower()
    args += ["-n", "3000" if query else "300"]
    _, out, _ = run(args, 40)
    rows = []
    for line in out.splitlines():
        try:
            e = json.loads(line)
        except ValueError:
            continue
        message = e.get("MESSAGE", "")
        if isinstance(message, list):
            message = bytes(message).decode("utf-8", "replace")
        source = e.get("SYSLOG_IDENTIFIER") or e.get("_COMM") or "kernel"
        if query and query not in (str(message) + " " + str(source)).lower():
            continue
        rows.append({"t": int(e.get("__REALTIME_TIMESTAMP", 0)) // 1000,
                     "p": int(e.get("PRIORITY", 6)), "s": source,
                     "m": str(message)[:600]})
    return rows[-300:]


# -- network ------------------------------------------------------------------

def split_terse(line):
    """Split one line of `nmcli -t` output, honouring backslash escapes."""
    parts, current, escaped = [], "", False
    for ch in line:
        if escaped:
            current, escaped = current + ch, False
        elif ch == "\\":
            escaped = True
        elif ch == ":":
            parts.append(current)
            current = ""
        else:
            current += ch
    parts.append(current)
    return parts


def listening():
    ports = []
    if IS_ROOT and shutil.which("netstat"):
        _, out, _ = run(["netstat", "-tulnp"])
        for line in out.splitlines()[2:]:
            f = line.split()
            if len(f) >= 4:
                owner = re.search(r"\s\d+/([^\s:]+)", line)
                ports.append({"proto": f[0], "address": f[3],
                              "process": owner.group(1) if owner else ""})
        return ports
    for proto, state in (("tcp", "0A"), ("tcp6", "0A"), ("udp", "07"), ("udp6", "07")):
        for line in (rd("/proc/net/" + proto) or "").splitlines()[1:]:
            f = line.split()
            if f[3] != state:
                continue
            addr, port = f[1].split(":")
            if len(addr) == 8:
                ip = ".".join(str(int(addr[i:i + 2], 16)) for i in (6, 4, 2, 0))
            else:
                ip = "::" if set(addr) == {"0"} else "ipv6"
            ports.append({"proto": proto, "address": "%s:%d" % (ip, int(port, 16)), "process": ""})
    return ports


def network(params):
    devices = []
    _, out, _ = run(["nmcli", "-t", "-f",
                     "GENERAL.DEVICE,GENERAL.TYPE,GENERAL.STATE,GENERAL.CONNECTION,"
                     "GENERAL.HWADDR,IP4.ADDRESS,IP4.GATEWAY,IP4.DNS", "device", "show"])
    current = None
    for line in out.splitlines():
        if ":" not in line:
            continue
        key, value = line.split(":", 1)
        value = value.replace("\\:", ":")
        if key == "GENERAL.DEVICE":
            current = {"device": value, "addresses": [], "dns": []}
            devices.append(current)
        elif current is None:
            continue
        elif key == "GENERAL.TYPE":
            current["type"] = value
        elif key == "GENERAL.STATE":
            current["state"] = value
        elif key == "GENERAL.CONNECTION":
            current["connection"] = value
        elif key == "GENERAL.HWADDR":
            current["mac"] = value
        elif key.startswith("IP4.ADDRESS"):
            current["addresses"].append(value)
        elif key == "IP4.GATEWAY":
            current["gateway"] = value
        elif key.startswith("IP4.DNS"):
            current["dns"].append(value)
    _, out, _ = run(["nmcli", "-t", "-f", "NAME,TYPE,DEVICE,AUTOCONNECT", "connection", "show"])
    saved = []
    for line in out.splitlines():
        f = split_terse(line)
        if len(f) == 4 and f[1] == "802-11-wireless":
            saved.append({"name": f[0], "active": bool(f[2]), "auto": f[3] == "yes"})
    _, radio, _ = run(["nmcli", "radio", "wifi"])
    return {"devices": [d for d in devices if d.get("type") not in ("loopback", "wifi-p2p")],
            "saved": saved, "radio": radio.strip() == "enabled", "ports": listening()}


def wifi_scan(params):
    _, out, err = run(["nmcli", "-t", "-f", "IN-USE,SSID,SIGNAL,SECURITY,CHAN",
                       "device", "wifi", "list", "--rescan", "yes"], 30)
    best = {}
    for line in out.splitlines():
        f = split_terse(line)
        if len(f) < 5 or not f[1]:
            continue
        row = {"active": f[0] == "*", "ssid": f[1], "signal": int(f[2] or 0),
               "security": f[3], "channel": f[4]}
        old = best.get(f[1])
        if not old or row["active"] or (row["signal"] > old["signal"] and not old["active"]):
            best[f[1]] = row
    return sorted(best.values(), key=lambda r: (r["active"], r["signal"]), reverse=True)


def wifi_connect(params):
    ssid, password = params.get("ssid"), params.get("password") or ""
    if not ssid or ssid.startswith("-"):
        raise PanelError("bad network name")
    confirmed(params, ssid, "network")
    args = ["nmcli", "--wait", "40", "device", "wifi", "connect", ssid]
    if password:
        args += ["password", password]
    check(args, 60)
    wifi_now.drop()
    return {"done": True}


def wifi_forget(params):
    name = params.get("name")
    if not name or name.startswith("-"):
        raise PanelError("bad network name")
    confirmed(params, name, "network")
    check(["nmcli", "connection", "delete", "id", name])
    wifi_now.drop()
    return {"done": True}


def wifi_radio(params):
    on = bool(params.get("on"))
    if not on:
        confirmed(params, "wifi", "network")
    check(["nmcli", "radio", "wifi", "on" if on else "off"])
    wifi_now.drop()
    return {"done": True}


# -- kernel -------------------------------------------------------------------

def words(path):
    return (rd(path) or "").split()


def scheduler_of(path):
    text = rd(path) or ""
    current = re.search(r"\[([\w-]+)\]", text)
    return (current.group(1) if current else text), re.findall(r"[\w-]+", text)


def persisted():
    rows = []
    for kind, path in PERSIST.items():
        for line in (rd(path) or "").splitlines():
            if line and not line.startswith("#"):
                rows.append({"kind": kind, "file": path, "line": line})
    return rows


def kernel(params):
    cpu = []
    for p in sorted(glob.glob("/sys/devices/system/cpu/cpufreq/policy*")):
        cpu.append({"id": os.path.basename(p), "cpus": words(p + "/affected_cpus"),
                    "governor": rd(p + "/scaling_governor"),
                    "governors": words(p + "/scaling_available_governors"),
                    "min": num(p + "/scaling_min_freq"), "max": num(p + "/scaling_max_freq"),
                    "frequencies": [int(v) for v in words(p + "/scaling_available_frequencies")]})
    devfreq = []
    for p in sorted(glob.glob("/sys/class/devfreq/*")):
        devfreq.append({"id": os.path.basename(p), "governor": rd(p + "/governor"),
                        "governors": words(p + "/available_governors"),
                        "cur": num(p + "/cur_freq")})
    disks = []
    for p in sorted(glob.glob("/sys/block/sd*")):
        current, options = scheduler_of(p + "/queue/scheduler")
        disks.append({"id": os.path.basename(p), "scheduler": current, "schedulers": options,
                      "size": (num(p + "/size") or 0) * 512})
    modules = []
    for line in (rd("/proc/modules") or "").splitlines():
        f = line.split()
        modules.append({"name": f[0], "size": int(f[1]), "refs": int(f[2]),
                        "by": f[3].strip(",-"), "protected": bool(PROTECTED_MODULES.match(f[0]))})
    lights = []
    for base, kind in (("/sys/class/leds/", "led"), ("/sys/class/backlight/", "backlight")):
        for p in sorted(glob.glob(base + "*")):
            lights.append({"id": os.path.basename(p), "kind": kind,
                           "value": num(p + "/brightness", 0), "max": num(p + "/max_brightness", 1)})
    zram = []
    for p in sorted(glob.glob("/sys/block/zram*")):
        zram.append({"id": os.path.basename(p), "size": num(p + "/disksize", 0),
                     "algorithm": scheduler_of(p + "/comp_algorithm")[0]})
    return {"cpu": cpu, "devfreq": devfreq, "disks": disks, "zram": zram,
            "modules": sorted(modules, key=lambda m: m["name"]), "lights": lights,
            "persisted": persisted()}


def sysctl(params):
    query = (params.get("query") or "").strip().lower().replace("/", ".")
    rows = []
    for base, dirs, files in os.walk("/proc/sys"):
        dirs.sort()
        for name in sorted(files):
            path = os.path.join(base, name)
            key = path[len("/proc/sys/"):].replace("/", ".")
            if query not in key.lower():
                continue
            value = rd(path)
            if value is None:
                continue
            rows.append({"key": key, "value": value[:200],
                         "writable": bool(os.stat(path).st_mode & 0o200)})
            if len(rows) >= 150:
                return rows
    return rows


def remember(kind, match, line):
    """Replace the panel's own line for one setting, keeping the others."""
    path = PERSIST[kind]
    lines = [l for l in (rd(path) or "").splitlines() if l and not l.startswith("#")]
    # a match ending in a space names a setting, anything else is a whole line
    lines = [l for l in lines if not (l.startswith(match) if match.endswith(" ") else l == match)]
    if line:
        lines.append(line)
    if lines:
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w") as f:
            f.write("# written by phone-panel\n" + "\n".join(lines) + "\n")
    elif os.path.exists(path):
        os.remove(path)


def write_sysfs(path, value, persist):
    try:
        with open(path, "w") as f:
            f.write(value)
    except OSError as e:
        raise PanelError("the kernel refused the value: %s" % e.strerror)
    if persist:
        remember("sysfs", "w %s " % path, "w %s - - - - %s" % (path, value))


def pick(pattern, target):
    for path in glob.glob(pattern):
        if os.path.basename(path) == target:
            return path
    raise PanelError("no such device: %s" % target)


def kernel_set(params):
    need_root()
    kind, target = params.get("kind"), str(params.get("target", ""))
    value, persist = str(params.get("value", "")).strip(), bool(params.get("persist"))
    if not re.match(r"^[\w .:,+\t/-]*$", value):
        raise PanelError("unsupported characters in the value")
    if kind in ("governor", "min_freq", "max_freq"):
        p = pick("/sys/devices/system/cpu/cpufreq/policy*", target)
        name = "scaling_governor" if kind == "governor" else "scaling_" + kind
        allowed = words(p + ("/scaling_available_governors" if kind == "governor"
                             else "/scaling_available_frequencies"))
        if value not in allowed:
            raise PanelError("value not offered by the hardware")
        write_sysfs(p + "/" + name, value, persist)
    elif kind == "devfreq_governor":
        p = pick("/sys/class/devfreq/*", target)
        if value not in words(p + "/available_governors"):
            raise PanelError("value not offered by the hardware")
        write_sysfs(p + "/governor", value, persist)
    elif kind == "scheduler":
        p = pick("/sys/block/sd*", target)
        if value not in scheduler_of(p + "/queue/scheduler")[1]:
            raise PanelError("value not offered by the kernel")
        write_sysfs(p + "/queue/scheduler", value, persist)
    elif kind in ("led", "backlight"):
        p = pick("/sys/class/%s/*" % ("leds" if kind == "led" else "backlight"), target)
        write_sysfs(p + "/brightness", str(int(value)), persist)
    elif kind == "sysctl":
        if not re.match(r"^[A-Za-z0-9_.-]+$", target) or ".." in target:
            raise PanelError("bad key")
        path = "/proc/sys/" + target.replace(".", "/")
        if not os.path.isfile(path):
            raise PanelError("no such setting")
        if target in ("kernel.sysrq", "kernel.core_pattern", "kernel.modprobe") or \
                target.startswith(("net.ipv4.conf.", "net.ipv4.ip_forward", "kernel.panic")):
            confirmed(params, target, "careful")
        try:
            with open(path, "w") as f:
                f.write(value)
        except OSError as e:
            raise PanelError("the kernel refused the value: %s" % e.strerror)
        if persist:
            remember("sysctl", target + " ", "%s = %s" % (target, value))
    elif kind in ("module_load", "module_unload", "module_blacklist"):
        if not re.match(r"^[A-Za-z0-9_-]+$", target) or target.startswith("-"):
            raise PanelError("bad module name")
        if kind != "module_load" and PROTECTED_MODULES.match(target.replace("-", "_")):
            confirmed(params, target, "access")
        if kind == "module_load":
            check(["modprobe", "--", target])
            if persist:
                remember("modload", target, target)
        elif kind == "module_unload":
            check(["modprobe", "-r", "--", target])
        else:
            remember("blacklist", "blacklist " + target, "blacklist " + target)
    else:
        raise PanelError("unknown setting")
    return {"done": True}


def forget_persisted(params):
    need_root()
    kind, line = params.get("kind"), params.get("line")
    if kind not in PERSIST or line not in (rd(PERSIST[kind]) or "").splitlines():
        raise PanelError("no such entry")
    remember(kind, line, None)
    return {"done": True}


# -- operating system ---------------------------------------------------------

def system(params):
    _, zone, _ = run(["timedatectl", "show", "-p", "Timezone", "--value"])
    _, sync, _ = run(["timedatectl", "show", "-p", "NTPSynchronized", "--value"])
    _, dm, _ = run(["systemctl", "is-enabled", "tinydm.service"])
    zones = []
    for base, _, files in os.walk("/usr/share/zoneinfo"):
        for name in files:
            rel = os.path.relpath(os.path.join(base, name), "/usr/share/zoneinfo")
            if "/" in rel and not rel.startswith(("posix/", "right/")):
                zones.append(rel)
    keys = []
    for line in (rd(HOME + "/.ssh/authorized_keys") or "").splitlines():
        f = line.split()
        if len(f) >= 2 and not line.startswith("#"):
            keys.append({"type": f[0], "comment": " ".join(f[2:])})
    zone = zone.strip()
    zones = sorted(zones) + ["UTC"]
    if zone and zone not in zones:  # names such as GMT sit outside the regions
        zones.insert(0, zone)
    return {"hostname": os.uname().nodename, "timezone": zone,
            "timezones": zones, "synced": sync.strip() == "yes",
            "nosuspend": os.path.exists(NOSUSPEND), "graphics": dm.strip() == "enabled",
            "keys": keys, "persisted": persisted()}


def set_hostname(params):
    need_root()
    name = params.get("name", "")
    if not re.match(r"^[a-zA-Z0-9]([a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?$", name):
        raise PanelError("letters, digits and dashes only")
    check(["hostnamectl", "set-hostname", name])
    return {"done": True}


def set_timezone(params):
    need_root()
    zone = params.get("zone", "")
    if ".." in zone or zone.startswith(("-", "/")) or \
            not os.path.isfile("/usr/share/zoneinfo/" + zone):
        raise PanelError("unknown time zone")
    check(["timedatectl", "set-timezone", zone])
    return {"done": True}


def set_autosuspend(params):
    off = bool(params.get("off"))
    if not off:
        confirmed(params, "suspend", "access")
        if os.path.exists(NOSUSPEND):
            os.remove(NOSUSPEND)
    else:
        account = pwd.getpwnam(USER)
        for path in (HOME + "/.cache", HOME + "/.cache/sxmo"):
            if not os.path.isdir(path):
                os.mkdir(path)
                if IS_ROOT:
                    os.chown(path, account.pw_uid, account.pw_gid)
        open(NOSUSPEND, "a").close()
        if IS_ROOT:
            os.chown(NOSUSPEND, account.pw_uid, account.pw_gid)
    return {"done": True}


def set_graphics(params):
    need_root()
    if not params.get("on"):
        confirmed(params, "tinydm", "careful")
    check(["systemctl", "enable" if params.get("on") else "disable", "--now", "tinydm.service"])
    return {"done": True}


def packages(params):
    query = (params.get("query") or "").strip()
    if params.get("available"):
        if not re.match(r"^[A-Za-z0-9_.+-]{2,}$", query) or query.startswith("-"):
            return []
        _, out, _ = run(["apk", "search", "-v", query], 40)
        rows = []
        for line in out.splitlines()[:200]:
            full, _, description = line.partition(" - ")
            m = re.match(r"^(.*)-(\d[^-]*-r\d+)$", full)
            if m:
                rows.append({"name": m.group(1), "version": m.group(2), "description": description})
        return rows
    _, out, _ = run(["apk", "list", "--installed"], 40)
    rows = []
    for line in out.splitlines():
        m = re.match(r"^(.*?)-(\d[^-\s]*-r\d+)\s", line)
        if m and query.lower() in m.group(1).lower():
            rows.append({"name": m.group(1), "version": m.group(2)})
    return sorted(rows, key=lambda r: r["name"])[:1000]


def package_action(params):
    need_root()
    action, name = params.get("action"), params.get("name", "")
    if action == "update":
        return {"output": check(["apk", "update"], 180)}
    if action == "upgradable":
        return {"output": check(["apk", "list", "--upgradable"], 180)}
    if action not in ("add", "del") or not re.match(r"^[A-Za-z0-9_+][A-Za-z0-9_.+-]*$", name):
        raise PanelError("bad request")
    if action == "del":
        confirmed(params, name, "careful")
    return {"output": check(["apk", action, "--no-interactive", name], 300)[-2000:]}


def power_action(params):
    need_root()
    action = params.get("action")
    if action not in ("reboot", "poweroff"):
        raise PanelError("unknown action")
    confirmed(params, action, "power")
    check(["systemd-run", "--on-active=2", "systemctl", action])
    return {"done": True}


def whoami(params):
    return {"root": IS_ROOT}


# -- sign-in to the panel -----------------------------------------------------
# The PIN hash, the attempt counter and the lock live on the phone, so a lock can
# only be lifted by someone who can log in to the phone itself.

AUTH_DIR = HOME + "/.config/phone-panel"
AUTH_FILE = AUTH_DIR + "/auth.json"
LOCK_FILE = AUTH_DIR + "/locked"
AUTH_LOCK = threading.Lock()
TRIES = 3
PIN_LENGTH = 8

SET_PIN = '''#!/usr/bin/env python3
# Set the panel PIN. On the phone: python3 ~/.config/phone-panel/set-pin.py
import getpass, hashlib, json, os, sys
here = os.path.dirname(os.path.abspath(__file__))
pin = getpass.getpass("New PIN (8 characters): ")
if len(pin) != 8:
    sys.exit("The PIN must be exactly 8 characters. Nothing changed.")
if getpass.getpass("Repeat it: ") != pin:
    sys.exit("The two entries differ. Nothing changed.")
salt = os.urandom(16)
digest = hashlib.pbkdf2_hmac("sha256", pin.encode(), salt, 200000).hex()
path = os.path.join(here, "auth.json")
with os.fdopen(os.open(path + ".new", os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600), "w") as f:
    json.dump({"salt": salt.hex(), "hash": digest, "failures": 0}, f)
os.replace(path + ".new", path)
if os.path.exists(os.path.join(here, "locked")):
    os.remove(os.path.join(here, "locked"))
print("The PIN is set and the panel is unlocked.")
'''


def private_write(path, text):
    os.makedirs(os.path.dirname(path), mode=0o700, exist_ok=True)
    with os.fdopen(os.open(path + ".new", os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600), "w") as f:
        f.write(text)
        f.flush()
        os.fsync(f.fileno())
    os.replace(path + ".new", path)


def auth_load():
    try:
        with open(AUTH_FILE) as f:
            data = json.load(f)
        bytes.fromhex(data["salt"]), data["hash"]
        return data
    except FileNotFoundError:
        return None
    except (OSError, ValueError, KeyError, TypeError):
        raise PanelError("the PIN file on the phone is damaged, set a new PIN")


def pin_hash(pin, salt):
    return hashlib.pbkdf2_hmac("sha256", pin.encode(), salt, 200000).hex()


def store_pin(pin):
    salt = os.urandom(16)
    private_write(AUTH_FILE, json.dumps({"salt": salt.hex(), "hash": pin_hash(pin, salt), "failures": 0}))


def try_pin(pin):
    """Count the attempt, then look at the PIN. Call with AUTH_LOCK held."""
    data = auth_load()
    if not data:
        raise PanelError("no PIN is set")
    if os.path.exists(LOCK_FILE):
        return {"ok": False, "locked": True, "left": 0}
    failures = data.get("failures", 0)
    if failures >= TRIES:  # the lock file was removed by hand: start over
        failures = 0
    data["failures"] = failures + 1
    private_write(AUTH_FILE, json.dumps(data))
    if hmac.compare_digest(pin_hash(pin, bytes.fromhex(data["salt"])), data["hash"]):
        data["failures"] = 0
        private_write(AUTH_FILE, json.dumps(data))
        return {"ok": True, "locked": False, "left": TRIES}
    if data["failures"] >= TRIES:
        private_write(LOCK_FILE, time.strftime("%Y-%m-%d %H:%M:%S\n"))
        return {"ok": False, "locked": True, "left": 0}
    return {"ok": False, "locked": False, "left": TRIES - data["failures"]}


def auth_status(params):
    with AUTH_LOCK:
        if rd(AUTH_DIR + "/set-pin.py") != SET_PIN.strip():
            private_write(AUTH_DIR + "/set-pin.py", SET_PIN)
        data = auth_load()
        if not data:
            return {"configured": False, "locked": False, "left": TRIES}
        if os.path.exists(LOCK_FILE):
            return {"configured": True, "locked": True, "left": 0}
        failures = data.get("failures", 0)
        return {"configured": True, "locked": False,
                "left": TRIES - failures if failures < TRIES else TRIES}


def auth_check(params):
    pin = str(params.get("pin", ""))
    if len(pin) != PIN_LENGTH:  # not an attempt
        raise PanelError("the PIN is exactly 8 characters")
    with AUTH_LOCK:
        return try_pin(pin)


def auth_change(params):
    old, new = str(params.get("pin", "")), str(params.get("new_pin", ""))
    if len(old) != PIN_LENGTH or len(new) != PIN_LENGTH:
        raise PanelError("the PIN is exactly 8 characters")
    with AUTH_LOCK:
        result = try_pin(old)
        if result["ok"]:
            store_pin(new)
        return result


# -- SSH server ---------------------------------------------------------------

SSHD = "/usr/sbin/sshd.pam" if os.path.exists("/usr/sbin/sshd.pam") else "/usr/sbin/sshd"
SSH_DROPIN = "/etc/ssh/sshd_config.d/10-phone-panel.conf"  # sshd keeps the first value it reads
SSH_STATE = "/var/lib/phone-panel"
SSH_PENDING = SSH_STATE + "/sshd-pending"
SSH_PREVIOUS = SSH_STATE + "/sshd-previous"
REVERT_UNIT = "phone-panel-ssh-revert"
BOOT_UNIT = "phone-panel-ssh-boot.service"
REVERT_SECONDS = 90
AUTHORIZED = HOME + "/.ssh/authorized_keys"
KEY_TYPES = ("ssh-ed25519", "ssh-rsa", "ecdsa-sha2-nistp256", "ecdsa-sha2-nistp384",
             "ecdsa-sha2-nistp521", "sk-ssh-ed25519@openssh.com",
             "sk-ecdsa-sha2-nistp256@openssh.com")
# setting: (sshd keywords it controls, values that may be chosen)
SSH_OPTIONS = {
    # both are needed: with PAM, keyboard-interactive also accepts the password
    "password_login": (("PasswordAuthentication", "KbdInteractiveAuthentication"), ("yes", "no")),
    "root_login": (("PermitRootLogin",), ("no", "prohibit-password")),
    "max_auth_tries": (("MaxAuthTries",), ("3", "4", "5", "6", "8", "10")),
    "idle_check": (("ClientAliveInterval",), ("0", "60", "300")),
    "forwarding": (("AllowTcpForwarding",), ("yes", "no")),
}
REVERT_SCRIPT = """#!/bin/sh
# restores the SSH settings the panel replaced, unless the change was confirmed
if [ -f %(previous)s ]; then cp %(previous)s %(conf)s; else rm -f %(conf)s; fi
rm -f %(previous)s %(pending)s
# never wait here: at boot this runs before sshd, and waiting for sshd would deadlock.
# A server that is not running yet is left alone.
systemctl --no-block try-reload-or-restart sshd
""" % {"previous": SSH_PREVIOUS, "conf": SSH_DROPIN, "pending": SSH_PENDING}


# the timer above does not survive a reboot, this does
BOOT_TEXT = """[Unit]
Description=Undo an SSH change the panel left unconfirmed
ConditionPathExists=%s
Before=sshd.service

[Service]
Type=oneshot
ExecStart=/bin/sh %s/sshd-revert.sh

[Install]
WantedBy=multi-user.target
""" % (SSH_PENDING, SSH_STATE)


def put(path, text):
    """Write a root file, or remove it when there is nothing to write."""
    if text is None:
        if os.path.exists(path):
            os.remove(path)
        return
    private_write(path, text)


def whole(path):
    try:
        with open(path) as f:
            return f.read()
    except FileNotFoundError:
        return None


def pending_seconds():
    try:
        return int(float(rd(SSH_PENDING)) - time.time())
    except (TypeError, ValueError):
        return None


def sshd_current():
    values = {}
    for line in check([SSHD, "-T"]).splitlines():
        key, _, value = line.partition(" ")
        values.setdefault(key, []).append(value)
    current = {}
    for name, (keywords, _) in SSH_OPTIONS.items():
        found = [values.get(k.lower(), [""])[0] for k in keywords]
        current[name] = ("yes" if "yes" in found else "no") if name == "password_login" else found[0]
    return current, values.get("port", [])


def ssh_settings(params):
    need_root()
    left = pending_seconds()
    if left is not None and left < -10:  # the timer was lost, for example by a reboot
        run(["/bin/sh", "-c", REVERT_SCRIPT])
        left = None
    current, ports = sshd_current()
    return {"current": current, "ports": ports, "custom": os.path.exists(SSH_DROPIN),
            "pending": max(left, 0) if left is not None else None,
            "options": {name: list(values) for name, (_, values) in SSH_OPTIONS.items()}}


def ssh_apply(params):
    need_root()
    if os.path.exists(SSH_PENDING):
        raise PanelError("a change is already waiting to be confirmed")
    reset = bool(params.get("reset"))
    wanted = {}
    for name, value in ({} if reset else params.get("settings") or {}).items():
        if name not in SSH_OPTIONS or str(value) not in SSH_OPTIONS[name][1]:
            raise PanelError("unsupported SSH setting")
        wanted[name] = str(value)
    if not wanted and not reset:
        raise PanelError("nothing to change")
    if wanted.get("password_login") == "no" and sshd_current()[0]["password_login"] == "yes":
        if not authorized():
            raise PanelError("add a key first")
        confirmed(params, "password", "access")
    previous = whole(SSH_DROPIN)
    managed = dict(line.split(None, 1) for line in (previous or "").splitlines()
                   if line.strip() and not line.startswith("#"))
    for name, value in wanted.items():
        for keyword in SSH_OPTIONS[name][0]:
            managed[keyword] = value
    text = None if reset else "# written by phone-panel\n" + "".join(
        "%s %s\n" % (k, v.strip()) for k, v in sorted(managed.items()))
    os.makedirs(SSH_STATE, mode=0o700, exist_ok=True)
    put(SSH_DROPIN, text)
    try:
        check([SSHD, "-t"])  # a broken file could leave no listener at all
        current = sshd_current()[0]
        if any(current[name] != value for name, value in wanted.items()):
            raise PanelError("the setting did not take effect")
        put(SSH_PREVIOUS, previous)
        private_write(SSH_PENDING, "%d\n" % (time.time() + REVERT_SECONDS))
        # the way back is armed before the server rereads its configuration
        run(["systemctl", "stop", REVERT_UNIT + ".timer"])
        run(["systemctl", "reset-failed", REVERT_UNIT + ".service"])
        private_write(SSH_STATE + "/sshd-revert.sh", REVERT_SCRIPT)
        private_write("/etc/systemd/system/" + BOOT_UNIT, BOOT_TEXT)
        check(["systemctl", "daemon-reload"])
        check(["systemctl", "enable", BOOT_UNIT])
        check(["systemd-run", "--unit=" + REVERT_UNIT, "--collect",
               "--on-active=%ds" % REVERT_SECONDS, "--timer-property=AccuracySec=1s",
               "/bin/sh", SSH_STATE + "/sshd-revert.sh"])
        check(["systemctl", "reload", "sshd"])
    except PanelError:
        put(SSH_DROPIN, previous)
        put(SSH_PENDING, None)
        put(SSH_PREVIOUS, None)
        raise
    return {"pending": REVERT_SECONDS}


def ssh_confirm(params):
    need_root()
    if not os.path.exists(SSH_PENDING):
        raise PanelError("too late: the previous settings are already back")
    check(["systemctl", "stop", REVERT_UNIT + ".timer"])
    put(SSH_PENDING, None)
    put(SSH_PREVIOUS, None)
    return {"done": True}


def ssh_revert(params):
    need_root()
    if os.path.exists(SSH_PENDING):
        run(["systemctl", "stop", REVERT_UNIT + ".timer"])
        check(["/bin/sh", "-c", REVERT_SCRIPT])
    return {"done": True}


# -- keys, sessions, sign-ins -------------------------------------------------

def fingerprint(blob):
    digest = hashlib.sha256(base64.b64decode(blob)).digest()
    return "SHA256:" + base64.b64encode(digest).decode().rstrip("=")


def parse_key(line):
    fields = line.split()
    if line.lstrip().startswith("#"):
        return None
    for i, field in enumerate(fields[:-1]):
        if field in KEY_TYPES:
            try:
                return {"id": fingerprint(fields[i + 1]), "type": field,
                        "comment": " ".join(fields[i + 2:])}
            except (ValueError, TypeError):
                return None
    return None


def authorized():
    keys = []
    for line in (rd(AUTHORIZED) or "").splitlines():
        key = parse_key(line)
        if key:
            keys.append(key)
    return keys


def ancestors(pid):
    chain = []
    while pid > 1 and len(chain) < 12:
        chain.append(pid)
        stat = rd("/proc/%d/stat" % pid)
        if not stat:
            break
        pid = int(stat[stat.rindex(")") + 2:].split()[1])
    return chain


def own_key():
    """Fingerprint of the key that opened this very session."""
    matches = ["_PID=%d" % pid for pid in ancestors(os.getpid())]
    _, out, _ = run(["journalctl", "-b", "--no-pager", "-q", "-o", "cat"] + matches, 30)
    found = re.findall(r"Accepted publickey for .* (SHA256:\S+)", out)
    return found[-1] if found else None


def sign_ins():
    _, out, _ = run(["journalctl", "-b", "--no-pager", "-q", "-o", "json", "-n", "20000",
                     "-t", "sshd-session.pam", "-t", "sshd-session", "-t", "sshd.pam",
                     "-t", "sshd"], 40)
    names = {k["id"]: k["comment"] for k in authorized()}
    rows = []
    for line in out.splitlines():
        try:
            entry = json.loads(line)
        except ValueError:
            continue
        message = entry.get("MESSAGE", "")
        if not isinstance(message, str):
            continue
        ok = re.match(r"Accepted (\S+) for (\S+) from (\S+) port \d+(?:.*?(SHA256:\S+))?", message)
        bad = re.match(r"(?:Failed \S+ for (?:invalid user )?|Invalid user )(\S*) from (\S+)", message)
        if not ok and not bad:
            continue
        row = {"t": int(entry.get("__REALTIME_TIMESTAMP", 0)) // 1000, "ok": bool(ok)}
        if ok:
            row.update(method=ok.group(1), user=ok.group(2), address=ok.group(3),
                       key=names.get(ok.group(4), "") if ok.group(4) else "")
        else:
            row.update(method="", user=bad.group(1), address=bad.group(2), key="")
        rows.append(row)
    return rows[-60:][::-1]


def panel_pids():
    """Every process that belongs to a panel connection, with its parents."""
    pids = set()
    for entry in os.listdir("/proc"):
        if entry.isdigit() and "chr(82)+chr(68)+chr(89)" in (rd("/proc/%s/cmdline" % entry) or ""):
            pids.update(ancestors(int(entry)))
    return pids


def sessions():
    _, out, _ = run(["loginctl", "list-sessions", "--no-legend"])
    mine, rows = panel_pids(), []
    for line in out.splitlines():
        fields = line.split()
        if not fields:
            continue
        _, shown, _ = run(["loginctl", "show-session", fields[0], "-p", "Remote", "-p",
                           "RemoteHost", "-p", "Name", "-p", "Leader", "-p", "Timestamp",
                           "-p", "State"])
        info = dict(l.split("=", 1) for l in shown.splitlines() if "=" in l)
        if info.get("Remote") != "yes" or info.get("State") == "closing":
            continue
        rows.append({"id": fields[0], "user": info.get("Name", ""),
                     "address": info.get("RemoteHost", ""), "since": info.get("Timestamp", ""),
                     "panel": int(info.get("Leader") or 0) in mine})
    return rows


def ssh_info(params):
    mine = own_key()
    keys = authorized()
    for key in keys:
        key["panel"] = key["id"] == mine
    return {"user": USER, "keys": keys, "sessions": sessions(), "sign_ins": sign_ins()}


def write_authorized(lines):
    account = pwd.getpwnam(USER)
    private_write(AUTHORIZED, "".join(l + "\n" for l in lines))
    if IS_ROOT:
        os.chown(AUTHORIZED, account.pw_uid, account.pw_gid)


def ssh_key_add(params):
    need_root()
    line = str(params.get("key", "")).strip()
    fields = line.split()
    bad = PanelError("paste one public key line, it starts with ssh-ed25519 or ssh-rsa")
    if "\n" in line or len(line) > 4000 or len(fields) < 2 or fields[0] not in KEY_TYPES:
        raise bad
    try:
        blob = base64.b64decode(fields[1], validate=True)
    except ValueError:
        raise bad
    if blob[4:4 + len(fields[0])] != fields[0].encode():
        raise bad
    key = parse_key(line)
    if any(k["id"] == key["id"] for k in authorized()):
        raise PanelError("this key is already there")
    confirmed(params, key["id"], "careful")
    write_authorized((rd(AUTHORIZED) or "").splitlines() + [line])
    return {"done": True}


def ssh_key_remove(params):
    need_root()
    wanted, keys = str(params.get("id", "")), authorized()
    if not any(k["id"] == wanted for k in keys):
        raise PanelError("no such key")
    mine = own_key()
    if not mine:
        raise PanelError("cannot tell which key the panel uses, so nothing was removed")
    if wanted == mine:
        raise PanelError("that is the key the panel itself signs in with")
    confirmed(params, wanted, "careful")
    write_authorized([l for l in (rd(AUTHORIZED) or "").splitlines()
                      if (parse_key(l) or {}).get("id") != wanted])
    return {"done": True}


def ssh_disconnect(params):
    need_root()
    wanted = str(params.get("id", ""))
    found = [s for s in sessions() if s["id"] == wanted]
    if not found:
        raise PanelError("that session has already ended")
    if found[0]["panel"]:
        raise PanelError("that is the panel's own connection")
    confirmed(params, wanted, "careful")
    check(["loginctl", "terminate-session", wanted])
    return {"done": True}


def set_password(params):
    need_root()
    password = str(params.get("password", ""))
    if not 6 <= len(password) <= 128 or "\n" in password:
        raise PanelError("the password needs 6 to 128 characters")
    confirmed(params, USER, "access")
    rc, _, err = run(["chpasswd"], 30, stdin="%s:%s\n" % (USER, password))
    if rc != 0:
        raise PanelError("the phone did not accept the password: " + err.strip()[-200:])
    return {"done": True}


# -- commands, finding the phone ----------------------------------------------

def run_command(params):
    command = str(params.get("command", "")).strip()
    if not command or len(command) > 4000:
        raise PanelError("type a command")
    home = "/root" if IS_ROOT else HOME
    env = dict(os.environ, LC_ALL="C.UTF-8", SYSTEMD_PAGER="", PAGER="cat", HOME=home, TERM="dumb")
    with tempfile.TemporaryFile() as output:
        # no stdin: the agent's own stdin carries the panel's requests
        process = subprocess.Popen(["/bin/sh", "-c", command], stdin=subprocess.DEVNULL,
                                   stdout=output, stderr=subprocess.STDOUT, env=env,
                                   cwd=home if os.path.isdir(home) else "/",
                                   start_new_session=True)
        late = False
        try:
            process.wait(60)
        except subprocess.TimeoutExpired:
            late = True
            os.killpg(process.pid, signal.SIGKILL)
            process.wait()
        size = output.seek(0, 2)
        output.seek(max(0, size - 20000))
        text = output.read().decode("utf-8", "replace")
    return {"code": process.returncode, "output": text, "cut": size > 20000,
            "timed_out": late, "root": IS_ROOT}


def find_phone(params):
    """Play a sound, and blink the flash when the rights allow it."""
    sound = []
    args = ["aplay", "-q", "/usr/share/sounds/alsa/Front_Center.wav"]
    if IS_ROOT:  # the sound server belongs to the user, root is not let in
        args = ["su", "-s", "/bin/sh", USER, "-c", "XDG_RUNTIME_DIR=/run/user/%d %s"
                % (pwd.getpwnam(USER).pw_uid, " ".join(args))]

    def play():
        for _ in range(3):
            try:
                rc = run(args, 8)[0]
            except PanelError:
                rc = 1
            sound.append(rc == 0)

    player = threading.Thread(target=play, daemon=True)
    player.start()
    lamps = glob.glob("/sys/class/leds/*:flash") if IS_ROOT else []
    lit = False
    try:
        for step in range(16):
            for lamp in lamps:
                with open(lamp + "/brightness", "w") as f:
                    f.write(str(num(lamp + "/max_brightness", 1) // 4 if step % 2 == 0 else 0))
                lit = True
            time.sleep(0.3)
    except OSError:
        lit = False
    finally:
        for lamp in lamps:
            try:
                with open(lamp + "/brightness", "w") as f:
                    f.write("0")
            except OSError:
                pass
    player.join(15)
    return {"sound": any(sound), "light": lit}


METHODS = {f.__name__: f for f in (
    metrics, info, services, service_action, unit_log, processes, process_signal, logs,
    network, wifi_scan, wifi_connect, wifi_forget, wifi_radio, kernel, sysctl, kernel_set,
    forget_persisted, system, set_hostname, set_timezone, set_autosuspend, set_graphics,
    packages, package_action, power_action, whoami, auth_status, auth_check, auth_change,
    ssh_settings, ssh_apply, ssh_confirm, ssh_revert, ssh_info, ssh_key_add, ssh_key_remove,
    ssh_disconnect, set_password, run_command, find_phone)}


def reply(payload):
    with OUT:
        sys.stdout.write(json.dumps(payload) + "\n")
        sys.stdout.flush()


def handle(request):
    try:
        method = METHODS.get(request.get("method"))
        if not method:
            raise PanelError("unknown method")
        reply({"id": request["id"], "ok": True, "result": method(request.get("params") or {})})
    except PanelError as e:
        reply({"id": request.get("id"), "ok": False, "error": str(e)})
    except Exception as e:  # keep the channel alive, report what broke
        reply({"id": request.get("id"), "ok": False, "error": "%s: %s" % (type(e).__name__, e)})


def serve():
    for line in iter(sys.stdin.readline, ""):
        try:
            request = json.loads(line)
        except ValueError:
            continue
        threading.Thread(target=handle, args=(request,), daemon=True).start()


serve()
