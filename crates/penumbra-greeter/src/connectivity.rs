use std::process::Command;

#[derive(Debug, Clone)]
pub struct WifiNetwork {
    pub ssid: String,
    pub signal: i32,
    pub secured: bool,
    pub connected: bool,
}

#[derive(Debug, Clone)]
pub struct BtDevice {
    pub address: String,
    pub name: String,
    pub connected: bool,
    pub paired: bool,
}

pub fn get_wifi_status() -> (bool, String) {
    let enabled = Command::new("nmcli")
        .args(["radio", "wifi"])
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().eq_ignore_ascii_case("enabled"))
        .unwrap_or(false);

    if !enabled {
        return (false, String::new());
    }

    let active_ssid = Command::new("nmcli")
        .args(["-t", "-f", "ACTIVE,SSID", "dev", "wifi"])
        .output()
        .ok()
        .and_then(|o| {
            let text = String::from_utf8_lossy(&o.stdout);
            text.lines()
                .find_map(|line| line.strip_prefix("yes:"))
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_default();

    (true, active_ssid)
}

pub fn set_wifi_enabled(enabled: bool) {
    let state = if enabled { "on" } else { "off" };
    let _ = Command::new("nmcli").args(["radio", "wifi", state]).status();
}

pub fn scan_wifi_networks() -> Vec<WifiNetwork> {
    let _ = Command::new("nmcli").args(["dev", "wifi", "rescan"]).status();
    let Ok(output) = Command::new("nmcli")
        .args(["-t", "-f", "IN-USE,SSID,SIGNAL,SECURITY", "dev", "wifi", "list"])
        .output()
    else {
        return Vec::new();
    };

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut seen = std::collections::HashSet::new();
    let mut list = Vec::new();

    for line in stdout.lines() {
        let parts: Vec<&str> = line.split(':').collect();
        if parts.len() < 4 {
            continue;
        }
        let connected = parts[0].trim() == "*";
        let ssid = parts[1].trim().to_string();
        if ssid.is_empty() || !seen.insert(ssid.clone()) {
            continue;
        }
        let signal = parts[2].trim().parse::<i32>().unwrap_or(0);
        let security = parts[3].trim();
        let secured = !security.is_empty() && security != "--";
        list.push(WifiNetwork {
            ssid,
            signal,
            secured,
            connected,
        });
    }

    list.sort_by(|a, b| b.connected.cmp(&a.connected).then(b.signal.cmp(&a.signal)));
    list
}

pub fn connect_wifi(ssid: &str, password: Option<&str>) -> Result<(), String> {
    // Try existing saved profile first when no password was supplied
    if password.map_or(true, |p| p.is_empty()) {
        if let Ok(out) = Command::new("nmcli")
            .args(["connection", "up", "id", ssid])
            .output()
        {
            if out.status.success() {
                return Ok(());
            }
        }
    }

    let mut cmd = Command::new("nmcli");
    cmd.args(["dev", "wifi", "connect", ssid]);
    if let Some(pw) = password {
        if !pw.is_empty() {
            cmd.args(["password", pw]);
        }
    }

    match cmd.output() {
        Ok(out) if out.status.success() => Ok(()),
        Ok(out) => {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            if err.is_empty() {
                Err("Failed to connect to Wi-Fi".to_string())
            } else {
                Err(err)
            }
        }
        Err(e) => Err(format!("nmcli unavailable: {e}")),
    }
}

pub fn is_bluetooth_powered() -> bool {
    penumbra_services::status::is_bluetooth_powered()
}

pub fn set_bluetooth_powered(powered: bool) {
    if !penumbra_services::status::set_bluetooth_powered(powered) {
        let arg = if powered { "on" } else { "off" };
        let _ = Command::new("bluetoothctl").args(["power", arg]).status();
    }
}

pub fn list_bluetooth_devices() -> Vec<BtDevice> {
    let Ok(output) = Command::new("bluetoothctl").args(["devices"]).output() else {
        return Vec::new();
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut devices = Vec::new();

    for line in stdout.lines() {
        let rest = match line.strip_prefix("Device ") {
            Some(r) => r,
            None => continue,
        };
        let mut parts = rest.splitn(2, ' ');
        let address = parts.next().unwrap_or("").trim().to_string();
        let name = parts.next().unwrap_or("").trim().to_string();
        if address.is_empty() {
            continue;
        }
        let info = Command::new("bluetoothctl")
            .args(["info", &address])
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
            .unwrap_or_default();
        let connected = info.contains("Connected: yes");
        let paired = info.contains("Paired: yes");
        let display_name = if name.is_empty() { address.clone() } else { name };
        devices.push(BtDevice {
            address,
            name: display_name,
            connected,
            paired,
        });
    }

    devices.sort_by(|a, b| b.connected.cmp(&a.connected).then(b.paired.cmp(&a.paired)));
    devices
}

pub fn toggle_bluetooth_device(address: &str, connect: bool) -> Result<(), String> {
    let action = if connect { "connect" } else { "disconnect" };
    match Command::new("bluetoothctl").args([action, address]).output() {
        Ok(out) if out.status.success() => Ok(()),
        Ok(out) => {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            let msg = if err.is_empty() {
                String::from_utf8_lossy(&out.stdout).trim().to_string()
            } else {
                err
            };
            Err(if msg.is_empty() {
                format!("Bluetooth {action} failed")
            } else {
                msg
            })
        }
        Err(e) => Err(format!("bluetoothctl unavailable: {e}")),
    }
}
