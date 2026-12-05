//! Init-agnostic system power and session control (systemd, elogind/OpenRC, direct fallback).

use std::path::Path;
use std::process::Command;

fn run_power_verb(verb: &str) {
    if Path::new("/run/systemd/system").exists() && Command::new("systemctl").arg(verb).spawn().is_ok() {
        return;
    }
    if Command::new("loginctl").arg(verb).spawn().is_ok() {
        return;
    }
    let _ = Command::new(verb).spawn();
}

pub fn poweroff() {
    run_power_verb("poweroff");
}

pub fn reboot() {
    run_power_verb("reboot");
}

pub fn suspend() {
    run_power_verb("suspend");
}

pub fn logout() {
    if let Ok(user) = std::env::var("USER") {
        if !user.is_empty() {
            if Command::new("loginctl")
                .args(["terminate-user", &user])
                .spawn()
                .is_ok()
            {
                return;
            }
            let _ = Command::new("pkill").args(["-TERM", "-u", &user]).spawn();
        }
    }
}
