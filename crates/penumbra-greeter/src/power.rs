use tracing::info;

pub fn poweroff() {
    info!("Requesting system poweroff");
    penumbra_services::power::poweroff();
}

pub fn reboot() {
    info!("Requesting system reboot");
    penumbra_services::power::reboot();
}

pub fn suspend() {
    info!("Requesting system suspend");
    penumbra_services::power::suspend();
}
