//! Runs on the phone for the length of one SSH connection: reads JSON requests
//! line by line, answers each, exits when the connection closes. It opens no
//! ports. Started as `set-pin` it sets the panel's PIN from the terminal.
mod apps;
mod auth;
mod camera;
mod live;
mod manage;
mod mirror;
mod mobile;
mod modes;
mod parts;
mod revert;
mod sounds;
mod ssh;
mod thumbs;
mod util;

use serde_json::{json, Value};
use std::io::{BufRead, Write};
use util::{s, R};

type Method = fn(&Value) -> R;

const METHODS: &[(&str, Method)] = &[
    ("metrics", live::metrics), ("health", live::health), ("info", live::info),
    ("processes", live::processes), ("process_signal", live::process_signal), ("logs", live::logs),
    ("battery_history", live::battery_history),
    ("services", manage::services), ("service_action", manage::service_action), ("unit_log", manage::unit_log),
    ("network", manage::network), ("wifi_scan", manage::wifi_scan), ("wifi_connect", manage::wifi_connect),
    ("wifi_forget", manage::wifi_forget), ("wifi_radio", manage::wifi_radio), ("kernel", manage::kernel),
    ("sysctl", manage::sysctl), ("kernel_set", manage::kernel_set), ("forget_persisted", manage::forget_persisted),
    ("system", manage::system), ("set_hostname", manage::set_hostname), ("set_timezone", manage::set_timezone),
    ("set_autosuspend", manage::set_autosuspend), ("set_graphics", manage::set_graphics),
    ("packages", manage::packages), ("package_action", manage::package_action),
    ("power_action", manage::power_action), ("whoami", manage::whoami), ("run_command", manage::run_command),
    ("find_phone", manage::find_phone),
    ("auth_status", auth::auth_status), ("auth_check", auth::auth_check), ("auth_change", auth::auth_change),
    ("ssh_settings", ssh::ssh_settings), ("ssh_apply", ssh::ssh_apply), ("ssh_confirm", ssh::ssh_confirm),
    ("ssh_revert", ssh::ssh_revert), ("ssh_info", ssh::ssh_info), ("ssh_key_add", ssh::ssh_key_add),
    ("ssh_key_remove", ssh::ssh_key_remove), ("ssh_disconnect", ssh::ssh_disconnect),
    ("set_password", ssh::set_password),
    ("apps", apps::apps), ("app_save", apps::app_save), ("app_remove", apps::app_remove),
    ("app_action", apps::app_action), ("app_log", apps::app_log),
    ("ports", apps::ports), ("port_open", apps::port_open), ("port_close", apps::port_close),
    ("port_confirm", apps::port_confirm), ("port_revert", apps::port_revert),
    ("camera", camera::camera), ("camera_shoot", camera::camera_shoot), ("camera_photo", camera::camera_photo), ("camera_lamp", camera::camera_lamp), ("camera_mode", camera::camera_mode),
    ("camera_thumb", camera::camera_thumb), ("camera_delete", camera::camera_delete),
    ("sounds", sounds::sounds), ("sounds_set", sounds::sounds_set), ("sounds_play", sounds::sounds_play),
    ("keys_prepare", sounds::keys_prepare), ("signal_set", sounds::signal_set), ("signal_try", sounds::signal_try),
    ("modes", modes::modes), ("mode_set", modes::mode_set),
    ("parts", parts::parts), ("part_set", parts::part_set),
    ("mobile", mobile::mobile), ("mobile_numbers", mobile::mobile_numbers), ("mobile_set", mobile::mobile_set),
    ("mobile_apn", mobile::mobile_apn), ("mobile_connect", mobile::mobile_connect), ("mobile_network", mobile::mobile_network),
    ("mobile_radio", mobile::mobile_radio), ("mobile_slot", mobile::mobile_slot), ("mobile_pin", mobile::mobile_pin),
    ("mobile_confirm", mobile::mobile_confirm), ("mobile_revert", mobile::mobile_revert),
    ("mirrors", mirror::mirrors), ("mirror_test", mirror::mirror_test), ("mirror_set", mirror::mirror_set),
    ("mirror_restore", mirror::mirror_restore),
];

fn emit(value: Value) {
    let out = std::io::stdout();
    let mut out = out.lock();
    let _ = writeln!(out, "{value}");
    let _ = out.flush();
}

fn handle(request: &Value) -> R {
    let name = s(request, "method");
    let method = METHODS.iter().find(|m| m.0 == name).ok_or_else(|| format!("unknown method {name}"))?.1;
    let empty = json!({});
    method(request.get("params").filter(|p| p.is_object()).unwrap_or(&empty))
}

fn serve() {
    emit(json!({"ready": true}));
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let Ok(request) = serde_json::from_str::<Value>(&line) else { continue };
        // no queue between requests: confirming an SSH change must never wait
        // behind a package installation
        std::thread::spawn(move || {
            let answer = std::panic::catch_unwind(|| handle(&request)).unwrap_or_else(|_| Err("the agent failed on this request".into()));
            match answer {
                Ok(result) => emit(json!({"id": request["id"], "ok": true, "result": result})),
                Err(error) => emit(json!({"id": request["id"], "ok": false, "error": error})),
            }
        });
    }
}

fn main() {
    let program = std::env::args().next().unwrap_or_default();
    if program.ends_with("set-pin") {
        std::process::exit(auth::set_pin_command());
    }
    serve();
}
