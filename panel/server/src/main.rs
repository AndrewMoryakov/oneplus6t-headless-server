//! Web panel for a headless phone. Runs on your own machine, talks over SSH.
//!
//!     phone-panel --config config.json
//!
//! The phone-side agent is carried inside this program and put on the phone over
//! the same SSH connection.
mod channel;
mod config;
mod hub;
mod watch;

use config::Config;
use hub::Hub;
use serde_json::{json, Map, Value};
use std::io::Read;
use std::path::PathBuf;
use std::sync::Arc;
use tiny_http::{Header, Method, Request, Response, Server};

const INDEX: &str = include_str!("../../web/index.html");
const SCRIPT: &str = include_str!("../../web/app.js");
const STYLE: &str = include_str!("../../web/app.css");

/// methods that only read; everything else is written to the log with its sender
/// and, over the root session, keeps the admin rights open
const READS: [&str; 29] = [
    "metrics", "health", "info", "services", "unit_log", "processes", "logs", "network", "wifi_scan", "kernel",
    "sysctl", "system", "packages", "whoami", "ssh_info", "ssh_settings", "battery_history", "apps", "app_log",
    "ports", "mirrors", "camera", "camera_photo", "camera_thumb", "sounds", "modes", "parts", "mobile", "mobile_numbers",
];
/// the only parameters that may appear in the log: never a PIN, password or command
const LOGGED: [&str; 29] = [
    "unit", "action", "kind", "target", "value", "persist", "name", "ssid", "pid", "signal", "zone", "on", "off",
    "id", "settings", "reset", "as_root", "proto", "port", "from", "base", "every", "calendar", "theme", "lamp",
    "internet", "roaming", "network", "slot",
];

/// The words the log gets after a change that was tried; nothing for the ordinary questions back (rights, a
/// confirmation). Fixed words only: an error's own text could hold a value that was sent.
fn outcome(result: &Result<Value, String>) -> Option<&'static str> {
    match result {
        Ok(_) => Some(""),
        Err(e) if e == "needs-root" || e.starts_with("confirm:") => None,
        Err(e) if e == "connection lost" => Some(", link lost"),
        Err(e) if e == "the phone did not answer in time" => Some(", no answer in time"),
        Err(_) => Some(", failed"),
    }
}

struct Reply {
    status: u16,
    kind: &'static str,
    body: Vec<u8>,
}

fn json_reply(status: u16, value: Value) -> Reply {
    Reply { status, kind: "application/json", body: value.to_string().into_bytes() }
}

fn refuse(status: u16, error: &str) -> Reply {
    json_reply(status, json!({"error": error}))
}

struct Panel {
    hub: Arc<Hub>,
    hosts: Vec<String>,
}

fn header<'a>(request: &'a Request, name: &'static str) -> Option<&'a str> {
    request.headers().iter().find(|h| h.field.equiv(name)).map(|h| h.value.as_str())
}

fn head(text: &str, chars: usize) -> String {
    text.chars().take(chars).collect()
}

impl Panel {
    fn note(&self, request: &Request, text: &str) {
        let from = request.remote_addr().map(|a| a.ip().to_string()).unwrap_or_else(|| "?".into());
        // the browser names itself; keep it from adding lines of its own
        let agent: String = head(header(request, "User-Agent").unwrap_or("?"), 160).chars().filter(|c| !c.is_control()).collect();
        println!("{text} from {from} ({agent})");
    }

    /// A foreign web page pointed at this address must not get through.
    fn trusted_host(&self, request: &Request) -> bool {
        header(request, "Host").is_some_and(|h| self.hosts.contains(&h.to_lowercase()))
    }

    fn token<'a>(&self, request: &'a Request) -> &'a str {
        header(request, "X-Panel-Session").unwrap_or("")
    }

    fn authorised(&self, request: &Request) -> bool {
        !self.hub.config.auth || self.hub.signed_in(self.token(request))
    }

    fn get(&self, request: &Request) -> Reply {
        if !self.trusted_host(request) {
            return refuse(403, "unknown host name");
        }
        let url = request.url().to_string();
        let (path, query) = url.split_once('?').unwrap_or((&url, ""));
        let page = |kind, content: &str| Reply { status: 200, kind, body: content.as_bytes().to_vec() };
        match path {
            "/" => page("text/html", INDEX),
            "/app.js" => page("text/javascript", SCRIPT),
            "/app.css" => page("text/css", STYLE),
            "/api/auth" => {
                if !self.hub.config.auth {
                    return json_reply(200, json!({"required": false}));
                }
                match self.hub.auth_status() {
                    Ok(mut status) => {
                        status["required"] = json!(true);
                        json_reply(200, status)
                    }
                    Err(e) => json_reply(200, json!({"required": true, "connected": false, "error": e})),
                }
            }
            "/api/state" => {
                if !self.authorised(request) {
                    return refuse(401, "sign in first");
                }
                let since = query.split_once("since=").and_then(|q| q.1.parse().ok()).unwrap_or(0);
                let mut state = self.hub.state(since, self.token(request));
                state["auth"] = json!(self.hub.config.auth);
                json_reply(200, state)
            }
            _ => refuse(404, "not found"),
        }
    }

    fn post(&self, request: &mut Request) -> Reply {
        let host = header(request, "Host").unwrap_or("").to_lowercase();
        let foreign = header(request, "Origin")
            .is_some_and(|o| !o.is_empty() && o.split_once("//").map_or(o, |p| p.1).to_lowercase() != host);
        let is_json = header(request, "Content-Type").is_some_and(|c| c.split(';').next() == Some("application/json"));
        if !self.trusted_host(request) || foreign || !is_json {
            return refuse(403, "request refused");
        }
        let path = request.url().to_string();
        if path != "/api/login" && !self.authorised(request) {
            return refuse(401, "sign in first");
        }
        let mut body = Vec::new();
        if request.as_reader().take(65537).read_to_end(&mut body).is_err() {
            return refuse(400, "bad request");
        }
        if body.len() > 65536 {
            return refuse(413, "too large");
        }
        let parsed: Value = if body.is_empty() {
            json!({})
        } else {
            match serde_json::from_slice(&body) {
                Ok(v @ Value::Object(_)) => v,
                _ => return refuse(400, "bad request"),
            }
        };
        self.route(request, &path, &parsed).unwrap_or_else(|e| refuse(400, &e))
    }

    fn pin_refused(mut result: Value) -> Reply {
        result["error"] = json!(if result["locked"] == true { "locked" } else { "wrong PIN" });
        json_reply(403, result)
    }

    fn route(&self, request: &Request, path: &str, body: &Value) -> Result<Reply, String> {
        let text = |key: &str| body[key].as_str().unwrap_or("").to_string();
        let done = || Ok(json_reply(200, json!({"result": true})));
        match path {
            "/api/login" => {
                let result = self.hub.sign_in(&text("pin"))?;
                if result["ok"] == true {
                    self.note(request, "signed in");
                    return Ok(json_reply(200, result));
                }
                self.note(request, if result["locked"] == true { "panel locked" } else { "wrong PIN" });
                Ok(Panel::pin_refused(result))
            }
            "/api/logout" => {
                self.hub.sign_out(self.token(request));
                done()
            }
            "/api/pin" => {
                let result = self.hub.change_pin(&text("pin"), &text("new_pin"), self.token(request))?;
                if result["ok"] != true {
                    self.note(request, "PIN change refused");
                    return Ok(Panel::pin_refused(result));
                }
                self.note(request, "PIN changed");
                let _ = std::fs::remove_file(self.hub.config.dir.join("first-pin"));
                Ok(json_reply(200, result))
            }
            "/api/call" => {
                let method = body["method"].as_str().ok_or("bad request")?;
                let params = match &body["params"] {
                    Value::Null => json!({}),
                    p @ Value::Object(_) => p.clone(),
                    _ => return Err("bad request".into()),
                };
                let result = self.hub.call(method, &params, self.token(request));
                if let Some(end) = outcome(&result).filter(|_| !READS.contains(&method)) {
                    let shown: Map<String, Value> = params.as_object().into_iter().flatten()
                        .filter(|(k, _)| LOGGED.contains(&k.as_str()))
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect();
                    let shown = head(&Value::Object(shown).to_string(), 200);
                    // the name comes from the request, and a failed one may be anything: no lines of its own
                    let name: String = head(method, 40).chars().filter(|c| !c.is_control()).collect();
                    self.note(request, &format!("change {name} {shown}{end}"));
                }
                Ok(json_reply(200, json!({"result": result?})))
            }
            "/api/unlock" => {
                if let Err(e) = self.hub.unlock(&text("password"), self.token(request)) {
                    self.note(request, "admin refused");
                    return Err(e);
                }
                self.note(request, "admin unlocked");
                done()
            }
            "/api/lock" => {
                self.hub.lock_session(self.token(request));
                done()
            }
            _ => Ok(refuse(404, "not found")),
        }
    }

    fn serve(&self, mut request: Request) {
        let reply = match request.method() {
            Method::Get => self.get(&request),
            Method::Post => self.post(&mut request),
            _ => refuse(405, "not allowed"),
        };
        let mut response = Response::from_data(reply.body).with_status_code(reply.status);
        for (name, value) in [
            ("Content-Type", format!("{}; charset=utf-8", reply.kind)),
            ("Cache-Control", "no-store".into()),
            ("X-Content-Type-Options", "nosniff".into()),
            ("Referrer-Policy", "no-referrer".into()),
            ("Content-Security-Policy",
             "default-src 'self'; img-src 'self' data:; style-src 'self' 'unsafe-inline'; frame-ancestors 'none'".into()),
        ] {
            if let Ok(h) = Header::from_bytes(name.as_bytes(), value.as_bytes()) {
                response.add_header(h);
            }
        }
        let _ = request.respond(response);
    }
}

fn config_path() -> Result<PathBuf, String> {
    let mut args = std::env::args().skip(1);
    match (args.next().as_deref(), args.next()) {
        (None, _) => Ok(std::env::current_exe().map_err(|e| e.to_string())?.with_file_name("config.json")),
        (Some("--config"), Some(path)) => Ok(path.into()),
        _ => Err("usage: phone-panel [--config config.json]".into()),
    }
}

fn run() -> Result<(), String> {
    let config = Config::load(&config_path()?)?;
    let (listen, port) = (config.listen.clone(), config.port);
    let mut names = vec![listen.clone(), "127.0.0.1".into(), "localhost".into()];
    names.extend(config.names.clone());
    let hosts = names.iter().map(|n| format!("{}:{port}", n.to_lowercase())).collect();
    let server = Server::http((listen.as_str(), port)).map_err(|e| format!("cannot listen on {listen}:{port}: {e}"))?;
    let panel = Arc::new(Panel { hub: Hub::start(config), hosts });
    println!("phone panel on http://{listen}:{port}/");
    for request in server.incoming_requests() {
        let panel = panel.clone();
        std::thread::spawn(move || panel.serve(request));
    }
    panel.hub.shutdown();
    Ok(())
}

fn main() {
    if let Err(e) = run() {
        eprintln!("{e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_that_failed_is_written_down_too() {
        let failed = |e: &str| outcome(&Err(e.into()));
        assert_eq!(outcome(&Ok(json!(true))), Some(""));
        assert_eq!(failed("connection lost"), Some(", link lost"));
        assert_eq!(failed("the phone did not answer in time"), Some(", no answer in time"));
        // what the phone says may repeat what it was sent
        assert_eq!(failed("error: password hunter2 is too short"), Some(", failed"));
        assert_eq!((failed("needs-root"), failed("confirm:sshd:access")), (None, None));
    }
}
