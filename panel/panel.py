#!/usr/bin/env python3
"""Web panel for a headless phone. Runs on your own machine, talks over SSH.

    python3 panel.py --config config.json

Nothing is installed on the phone: agent.py is sent over the SSH connection and
runs from memory. Standard library only.
"""
import argparse
import json
import os
import queue
import secrets
import subprocess
import threading
import time
from collections import deque
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

HERE = os.path.dirname(os.path.abspath(__file__))
# No quotes inside: it travels as one single-quoted argument.
BOOT = ("import sys;print(chr(82)+chr(68)+chr(89),flush=True);"
        "exec(sys.stdin.read(int(sys.stdin.readline())))")
ADMIN_IDLE = 600  # seconds without an admin action before the root session closes
STATIC = {
    "/": ("index.html", "text/html"),
    "/app.js": ("app.js", "text/javascript"),
    "/app.css": ("app.css", "text/css"),
}
# methods that only read; everything else is written to the log with its sender
READS = {"metrics", "info", "services", "unit_log", "processes", "logs", "network", "wifi_scan",
         "kernel", "sysctl", "system", "packages", "whoami", "ssh_info", "ssh_settings"}
# signing in has its own requests, these cannot be asked for by name
PRIVATE = {"auth_status", "auth_check", "auth_change"}
# the only parameters that may appear in the log: never a PIN, password or command
LOGGED = ("unit", "action", "kind", "target", "value", "persist", "name", "ssid", "pid",
          "signal", "zone", "on", "off", "id", "settings", "reset", "as_root")
SESSION_IDLE = 2 * 3600
SESSION_MAX = 24 * 3600
SLOW = {"packages": 60, "package_action": 320, "wifi_connect": 70, "wifi_scan": 40,
        "logs": 60, "service_action": 100, "ssh_info": 70, "ssh_apply": 60, "ssh_key_remove": 60,
        "run_command": 75, "find_phone": 40}


class PanelError(Exception):
    pass


class Channel:
    """One SSH session with the agent running on the far side."""

    def __init__(self, config, target, password=None):
        self.target = target
        self.waiting = {}
        self.counter = 0
        self.lock = threading.Lock()
        self.stderr = deque(maxlen=20)
        command = [config.get("ssh", "ssh"), "-T",
                   "-o", "BatchMode=yes", "-o", "ConnectTimeout=8",
                   "-o", "ServerAliveInterval=5", "-o", "ServerAliveCountMax=3",
                   "-o", "LogLevel=ERROR",
                   # every channel is its own sign-in, which the SSH settings check relies on
                   "-o", "ControlMaster=no", "-o", "ControlPath=none"]
        if config.get("known_hosts"):
            command += ["-o", "UserKnownHostsFile=" + os.path.expanduser(config["known_hosts"]),
                        "-o", "StrictHostKeyChecking=accept-new"]
        if config.get("identity"):
            command += ["-i", os.path.expanduser(config["identity"]), "-o", "IdentitiesOnly=yes"]
        for option in config.get("ssh_options", []) + target.get("ssh_options", []):
            command += ["-o", option]
        remote = "python3 -u -c '%s'" % BOOT
        if password is not None:
            remote = "sudo -k -S -p '' " + remote
        self.process = subprocess.Popen(command + [target["host"], remote], stdin=subprocess.PIPE,
                                        stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        threading.Thread(target=self._drain, daemon=True).start()
        try:
            if password is not None:
                self._write(password.encode() + b"\n")
            self._await_ready(14)
            with open(os.path.join(HERE, "agent.py"), "rb") as f:
                code = f.read().decode("ascii")
            self._write(("%d\n" % len(code)).encode() + code.encode())
            threading.Thread(target=self._read, daemon=True).start()
        except Exception:
            self.close()
            raise

    def _await_ready(self, timeout):
        first = queue.Queue()
        threading.Thread(target=lambda: first.put(self.process.stdout.readline()),
                         daemon=True).start()
        deadline = time.time() + timeout
        while True:
            try:
                line = first.get(timeout=0.2)
                break
            except queue.Empty:
                # sudo keeps waiting for another password, do not wait with it
                if "uthentication failed" in self.last_error() or "incorrect" in self.last_error():
                    raise PanelError(self.last_error())
                if time.time() > deadline:
                    raise PanelError("no answer: " + self.last_error())
        if line.strip() != b"RDY":
            time.sleep(0.3)
            raise PanelError(self.last_error() or "connection closed")

    def _drain(self):
        for line in iter(self.process.stderr.readline, b""):
            self.stderr.append(line.decode("utf-8", "replace").strip())

    def last_error(self):
        return " ".join(list(self.stderr)[-3:])

    def _write(self, data):
        try:
            self.process.stdin.write(data)
            self.process.stdin.flush()
        except OSError:
            raise PanelError("connection lost")

    def _read(self):
        for line in iter(self.process.stdout.readline, b""):
            try:
                message = json.loads(line)
            except ValueError:
                continue
            slot = self.waiting.pop(message.get("id"), None)
            if slot:
                slot.put(message)
        for slot in list(self.waiting.values()):
            slot.put({"ok": False, "error": "connection lost"})

    @property
    def alive(self):
        return self.process.poll() is None

    def call(self, method, params=None, timeout=25):
        slot = queue.Queue()
        with self.lock:
            self.counter += 1
            number = self.counter
            self.waiting[number] = slot
            self._write((json.dumps({"id": number, "method": method,
                                     "params": params or {}}) + "\n").encode())
        try:
            message = slot.get(timeout=timeout)
        except queue.Empty:
            self.waiting.pop(number, None)
            raise PanelError("the phone did not answer in time")
        if not message.get("ok"):
            raise PanelError(message.get("error", "failed"))
        return message.get("result")

    def close(self):
        try:
            self.process.kill()
        except OSError:
            pass


class Hub:
    """Keeps the connection up, collects history, holds the optional root session."""

    def __init__(self, config):
        self.config = config
        self.user = None
        self.root = None
        self.root_used = 0
        self.error = "connecting"
        self.history = deque(maxlen=300)
        self.sequence = 0
        self.watched = 0
        self.wanted = 0  # someone is at the sign-in screen
        self.sessions = {}
        self.auth_lock = threading.Lock()
        self.latest = None
        self.info = None
        self.latency = None
        self.lock = threading.Lock()
        threading.Thread(target=self._loop, daemon=True).start()

    def _connect(self):
        errors = []
        for target in self.config["targets"]:
            try:
                channel = Channel(self.config, target)
                self.info = channel.call("info")
                return channel
            except (PanelError, OSError) as e:
                errors.append("%s: %s" % (target.get("name", target["host"]), e))
        self.error = "; ".join(errors)
        return None

    def _loop(self):
        last = 0
        while True:
            if self.root and (not self.root.alive or time.time() - self.root_used > ADMIN_IDLE):
                self.lock_admin()
            watched = time.time() - self.watched < 15
            if not self.user or not self.user.alive:
                self.latest = None
                if watched or time.time() - self.wanted < 15 or self.info is None:
                    self.user = self._connect()
                if not self.user:
                    time.sleep(3)
                    continue
                self.error = None
            if watched and time.time() - last >= 2:
                last = time.time()
                try:
                    sample = self.user.call("metrics", timeout=15)
                    self.latency = int((time.time() - last) * 1000)
                    self._record(sample)
                    self.error = None
                except PanelError as e:
                    self.error = str(e)
                    self.user.close()
            time.sleep(0.2)

    def _record(self, sample):
        with self.lock:
            self.sequence += 1
            self.latest = sample
            zones = [t for _, t in sample["thermal"]]
            net = sample["net"].values()
            self.history.append({
                "n": self.sequence, "t": sample["time"],
                "cpu": sample["cpu"][0] if sample["cpu"] else 0,
                "mem": 100 * (1 - sample["mem"]["available"] / max(sample["mem"]["total"], 1)),
                "temp": max(zones) if zones else None,
                "rx": sum(v["rx_rate"] for v in net), "tx": sum(v["tx_rate"] for v in net),
                "wifi": (sample["wifi"] or {}).get("signal", 0),
            })

    def state(self, since):
        self.watched = time.time()
        with self.lock:
            return {
                "connected": bool(self.user and self.user.alive and not self.error),
                "error": self.error, "latency": self.latency,
                "target": self.user.target.get("name", "") if self.user else "",
                "admin": self.admin_left(),
                "info": self.info, "metrics": self.latest,
                "history": [h for h in self.history if h["n"] > since],
                "sequence": self.sequence,
            }

    def admin_left(self):
        if not self.root or not self.root.alive:
            return 0
        return max(0, int(ADMIN_IDLE - (time.time() - self.root_used)))

    def unlock(self, password):
        if not self.user:
            raise PanelError("the phone is not connected")
        self.lock_admin()
        try:
            channel = Channel(self.config, self.user.target, password=password)
        except PanelError:
            raise PanelError("sudo did not accept the password")
        if not channel.call("whoami")["root"]:
            channel.close()
            raise PanelError("could not get root")
        self.root, self.root_used = channel, time.time()

    def lock_admin(self):
        if self.root:
            self.root.close()
            self.root = None

    def phone(self):
        channel = self.user
        if not channel or not channel.alive:
            raise PanelError("the phone is not connected")
        return channel

    # -- signing in: the PIN, its counter and the lock are kept by the phone

    def auth_status(self):
        self.wanted = time.time()
        if not self.user or not self.user.alive:
            return {"connected": False}
        return dict(self.user.call("auth_status"), connected=True)

    def sign_in(self, pin):
        with self.auth_lock:
            result = self.phone().call("auth_check", {"pin": pin}, timeout=30)
        if result["locked"]:
            self.drop_everyone()
        if result["ok"]:
            now = time.time()
            result["token"] = secrets.token_urlsafe(32)
            self.sessions[result["token"]] = [now, now]
        return result

    def signed_in(self, token):
        entry, now = self.sessions.get(token), time.time()
        if not entry or now - entry[0] > SESSION_MAX or now - entry[1] > SESSION_IDLE:
            self.sessions.pop(token, None)
            return False
        entry[1] = now
        return True

    def change_pin(self, old, new, token):
        with self.auth_lock:
            result = self.phone().call("auth_change", {"pin": old, "new_pin": new}, timeout=30)
        if result["locked"]:
            self.drop_everyone()
        elif result["ok"]:  # other browsers have to enter the new one
            self.sessions = {k: v for k, v in self.sessions.items() if k == token}
        return result

    def drop_everyone(self):
        self.sessions.clear()
        self.lock_admin()

    # -- calls

    def prove_sign_in(self):
        try:
            fresh = Channel(self.config, self.phone().target)
            try:
                fresh.call("whoami")
            finally:
                fresh.close()
        except (PanelError, OSError) as e:
            raise PanelError("a new sign-in to the phone failed (%s), the previous SSH "
                             "settings will return on their own" % e)

    def call(self, method, params):
        if method in PRIVATE:
            raise PanelError("unknown method")
        params = dict(params or {})
        root = self.root if self.root and self.root.alive else None
        if method in ("run_command", "ssh_confirm") and not root:
            raise PanelError("needs-root")
        channel = self.phone()
        if method == "run_command":
            channel = root if params.get("as_root") else channel
            self.root_used = time.time()
        elif method == "ssh_confirm":
            self.prove_sign_in()
            channel = root
        elif root and method not in ("metrics", "processes"):
            # the root session is preferred while open: same methods, more access
            channel = root
        result = channel.call(method, params, timeout=SLOW.get(method, 25))
        if channel is root:
            self.root_used = time.time()
        return result


class Handler(BaseHTTPRequestHandler):
    server_version = "phone-panel"
    hub = None
    auth = True
    hosts = set()

    def log_message(self, *args):
        pass

    def note(self, text):
        agent = self.headers.get("User-Agent", "?")[:160]
        print("%s from %s (%s)" % (text, self.client_address[0], agent), flush=True)

    def reply(self, status, body, kind="application/json"):
        data = body if isinstance(body, bytes) else json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", kind + "; charset=utf-8")
        self.send_header("Content-Length", str(len(data)))
        self.send_header("Cache-Control", "no-store")
        self.send_header("X-Content-Type-Options", "nosniff")
        self.send_header("Referrer-Policy", "no-referrer")
        self.send_header("Content-Security-Policy",
                         "default-src 'self'; img-src 'self' data:; style-src 'self' 'unsafe-inline'; "
                         "frame-ancestors 'none'")
        self.end_headers()
        self.wfile.write(data)

    def trusted_host(self):
        # A foreign web page pointed at this address must not get through.
        return self.headers.get("Host", "").lower() in self.hosts

    def token(self):
        return self.headers.get("X-Panel-Session", "")

    def authorised(self):
        return not self.auth or self.hub.signed_in(self.token())

    def do_GET(self):
        if not self.trusted_host():
            return self.reply(403, {"error": "unknown host name"})
        path, _, query = self.path.partition("?")
        if path in STATIC:
            name, kind = STATIC[path]
            with open(os.path.join(HERE, "web", name), "rb") as f:
                return self.reply(200, f.read(), kind)
        if path == "/api/auth":
            if not self.auth:
                return self.reply(200, {"required": False})
            try:
                return self.reply(200, dict(self.hub.auth_status(), required=True))
            except PanelError as e:
                return self.reply(200, {"required": True, "connected": False, "error": str(e)})
        if path == "/api/state":
            if not self.authorised():
                return self.reply(401, {"error": "sign in first"})
            since = query.partition("since=")[2]
            state = self.hub.state(int(since) if since.isdigit() else 0)
            return self.reply(200, dict(state, auth=self.auth))
        self.reply(404, {"error": "not found"})

    def do_POST(self):
        origin = self.headers.get("Origin")
        if not self.trusted_host() or \
                (origin and origin.split("//", 1)[-1].lower() != self.headers["Host"].lower()) or \
                self.headers.get("Content-Type", "").split(";")[0] != "application/json":
            return self.reply(403, {"error": "request refused"})
        if self.path != "/api/login" and not self.authorised():
            return self.reply(401, {"error": "sign in first"})
        try:
            length = int(self.headers.get("Content-Length", "0"))
            if not 0 <= length <= 65536:
                return self.reply(413, {"error": "too large"})
            body = json.loads(self.rfile.read(length) or b"{}")
            if self.path == "/api/login":
                result = self.hub.sign_in(str(body.get("pin", "")))
                if result["ok"]:
                    self.note("signed in")
                    return self.reply(200, result)
                self.note("panel locked" if result["locked"] else "wrong PIN")
                return self.reply(403, dict(result, error="locked" if result["locked"] else "wrong PIN"))
            if self.path == "/api/logout":
                self.hub.sessions.pop(self.token(), None)
                self.hub.lock_admin()
                return self.reply(200, {"result": True})
            if self.path == "/api/pin":
                result = self.hub.change_pin(str(body.get("pin", "")), str(body.get("new_pin", "")),
                                             self.token())
                if not result["ok"]:
                    self.note("PIN change refused")
                    return self.reply(403, dict(result, error="locked" if result["locked"] else "wrong PIN"))
                self.note("PIN changed")
                first = os.path.join(HERE, "first-pin")
                if os.path.exists(first):
                    os.remove(first)
                return self.reply(200, result)
            if self.path == "/api/call":
                method, params = str(body["method"]), body.get("params")
                result = self.hub.call(method, params)
                if method not in READS:
                    shown = {k: v for k, v in (params or {}).items() if k in LOGGED}
                    self.note("change %s %s" % (method[:40], json.dumps(shown)[:200]))
                return self.reply(200, {"result": result})
            if self.path == "/api/unlock":
                try:
                    self.hub.unlock(str(body.get("password", "")))
                except PanelError:
                    self.note("admin refused")
                    raise
                self.note("admin unlocked")
                return self.reply(200, {"result": True})
            if self.path == "/api/lock":
                self.hub.lock_admin()
                return self.reply(200, {"result": True})
            self.reply(404, {"error": "not found"})
        except PanelError as e:
            self.reply(400, {"error": str(e)})
        except (KeyError, ValueError, TypeError, AttributeError):
            self.reply(400, {"error": "bad request"})


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--config", default=os.path.join(HERE, "config.json"))
    args = parser.parse_args()
    with open(args.config, encoding="utf-8") as f:
        config = json.load(f)

    listen = config.get("listen", "127.0.0.1")
    port = int(config.get("port", 8622))
    auth = config.get("auth", "pin")
    if auth not in ("pin", "none"):
        raise SystemExit('"auth" is "pin" or "none"')
    if auth == "none" and listen not in ("127.0.0.1", "localhost"):
        raise SystemExit("refusing to listen beyond localhost without the PIN")

    names = [listen, "127.0.0.1", "localhost"] + config.get("names", [])
    Handler.hosts = {"%s:%d" % (n.lower(), port) for n in names}
    Handler.auth = auth == "pin"
    Handler.hub = Hub(config)
    server = ThreadingHTTPServer((listen, port), Handler)
    print("phone panel on http://%s:%d/" % (listen, port), flush=True)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        Handler.hub.lock_admin()
        if Handler.hub.user:
            Handler.hub.user.close()


if __name__ == "__main__":
    main()
