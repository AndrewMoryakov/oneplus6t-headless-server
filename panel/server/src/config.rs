//! config.json, the same file the Python panel read.
use serde_json::Value;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct Target {
    pub name: String,
    pub host: String,
    pub ssh_options: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct Notify {
    pub enabled: bool,
    /// seconds between checks
    pub every: u64,
    pub battery_low: i64,
    pub hot: f64,
    /// missed checks before the phone counts as gone
    pub unreachable_after: u32,
}

#[derive(Clone, Debug)]
pub struct Config {
    pub targets: Vec<Target>,
    pub ssh: String,
    pub ssh_options: Vec<String>,
    pub identity: Option<String>,
    pub known_hosts: Option<String>,
    pub listen: String,
    pub port: u16,
    pub auth: bool,
    pub names: Vec<String>,
    pub notify: Notify,
    /// where the config file is; `first-pin` lives beside it
    pub dir: PathBuf,
}

fn expand(path: &str) -> String {
    match (path.strip_prefix("~/"), std::env::var("HOME")) {
        (Some(rest), Ok(home)) => format!("{home}/{rest}"),
        _ => path.to_string(),
    }
}

fn strings(value: &Value) -> Vec<String> {
    value.as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect()).unwrap_or_default()
}

impl Config {
    pub fn load(path: &Path) -> Result<Config, String> {
        let content = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let data: Value = serde_json::from_str(&content).map_err(|e| format!("{}: {e}", path.display()))?;
        let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new(".")).to_path_buf();
        Config::parse(&data, dir)
    }

    pub fn parse(data: &Value, dir: PathBuf) -> Result<Config, String> {
        let text = |key: &str| data[key].as_str().map(String::from);
        let targets: Vec<Target> = data["targets"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|t| {
                let host = t["host"].as_str()?.to_string();
                // a host beginning with a dash would be read by ssh as an option
                (!host.starts_with('-')).then(|| Target {
                    name: t["name"].as_str().unwrap_or("").to_string(),
                    host,
                    ssh_options: strings(&t["ssh_options"]),
                })
            })
            .collect();
        if targets.is_empty() {
            return Err("the config names no phone: \"targets\" needs a \"host\"".into());
        }
        let listen = text("listen").unwrap_or_else(|| "127.0.0.1".into());
        let auth = match text("auth").as_deref() {
            None | Some("pin") => true,
            Some("none") => false,
            _ => return Err("\"auth\" is \"pin\" or \"none\"".into()),
        };
        if !auth && listen != "127.0.0.1" && listen != "localhost" {
            return Err("refusing to listen beyond localhost without the PIN".into());
        }
        let port = data["port"].as_u64().or_else(|| data["port"].as_str().and_then(|p| p.parse().ok())).unwrap_or(8622);
        let notify = &data["notify"];
        Ok(Config {
            targets,
            ssh: text("ssh").unwrap_or_else(|| "ssh".into()),
            ssh_options: strings(&data["ssh_options"]),
            identity: text("identity").map(|p| expand(&p)),
            known_hosts: text("known_hosts").map(|p| expand(&p)),
            listen,
            port: u16::try_from(port).map_err(|_| "bad port")?,
            auth,
            names: strings(&data["names"]),
            notify: Notify {
                enabled: notify["enabled"].as_bool().unwrap_or(true),
                every: notify["every"].as_u64().unwrap_or(60).max(15),
                battery_low: notify["battery_low"].as_i64().unwrap_or(20),
                hot: notify["hot"].as_f64().unwrap_or(70.0),
                unreachable_after: notify["unreachable_after"].as_u64().unwrap_or(3).max(1) as u32,
            },
            dir,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn open_to_the_network_only_with_a_pin() {
        let base = json!({"targets": [{"host": "u@h"}], "listen": "10.0.0.1", "auth": "none"});
        assert!(Config::parse(&base, ".".into()).is_err());
        let with_pin = json!({"targets": [{"host": "u@h"}], "listen": "10.0.0.1"});
        assert!(Config::parse(&with_pin, ".".into()).unwrap().auth);
        assert!(Config::parse(&json!({"targets": [{"host": "-oProxyCommand=x"}]}), ".".into()).is_err());
    }
}
