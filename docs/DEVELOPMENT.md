# Development & Architecture

## Workspace Crates

| Crate | Purpose |
|---|---|
| [`penumbra-comp`](../crates/penumbra-comp) | Wayland compositor (Smithay, DRM/KMS, EGL/GLES shaders, multi-output policy). |
| [`penumbra-shell`](../crates/penumbra-shell) | SystemUI (`penumbra-shell --systemui`), `penumbra-homescreen`, `penumbra-top-bar`, and `penumbra-nav-bar`. |
| [`penumbra-desktop-shell`](../crates/penumbra-desktop-shell) | Desktop and convergence panel, dock, launcher, and workspace switcher. |
| [`penumbra-gestures`](../crates/penumbra-gestures) | Touch trackers, spring solvers, and gesture arbitration. |
| [`penumbra-services`](../crates/penumbra-services) | System D-Bus and hardware integration (UPower, NetworkManager, SensorProxy, MPRIS, Monet theming, security). |
| [`penumbra-keyboard`](../crates/penumbra-keyboard) | Built-in Wayland virtual keyboard (`zwp_input_method_v2` / `virtual-keyboard-v1`). |
| [`penumbra-messaging`](../crates/penumbra-messaging) | Matrix (E2EE via `vodozemac`) and Mattermost client. |
| [`penumbra-settings`](../crates/penumbra-settings) | System settings UI. |
| [`penumbra-calls`](../crates/penumbra-calls) | Cellular dialer and active call UI. |
| [`penumbra-contacts`](../crates/penumbra-contacts) | Contacts manager. |
| [`penumbra-clock`](../crates/penumbra-clock) | World clock, alarms, timers, and stopwatch. |
| [`penumbra-greeter`](../crates/penumbra-greeter) | `greetd` login frontend. |
| [`penumbra-applets`](../crates/penumbra-applets) | Shared Slint panel applets (calendar, telemetry). |
| [`penumbra-cast`](../crates/penumbra-cast) | Wireless display casting and Android Auto / CarPlay projection stack. |
| [`penumbra-auto-shell`](../crates/penumbra-auto-shell) | Car projection shell UI. |
| [`layer-shell-slint`](../crates/layer-shell-slint) | Wayland `wlr-layer-shell` backend for Slint (`FemtoVGRenderer` EGL and `SoftwareRenderer` fallback). |

## Requirements

- Linux with Wayland support (DRM/KMS on hardware, or nested inside an existing Wayland session)
- Rust (stable, 2021 edition) via [rustup](https://rustup.rs/)
- System development packages:

**Ubuntu / Debian / Pop!_OS**
```bash
sudo apt update
sudo apt install -y build-essential pkg-config libwayland-dev \
    libwayland-egl-backend-dev libxkbcommon-dev libfontconfig1-dev \
    libgl1-mesa-dev libegl1-mesa-dev libdbus-1-dev libinput-dev
```

**Fedora / RHEL**
```bash
sudo dnf install -y gcc gcc-c++ pkgconf-pkg-config wayland-devel \
    libxkbcommon-devel fontconfig-devel mesa-libGL-devel \
    mesa-libEGL-devel dbus-devel libinput-devel
```

**Arch Linux**
```bash
sudo pacman -S --needed base-devel pkgconf wayland libxkbcommon fontconfig mesa dbus libinput
```

## Building & Running

```bash
cargo build --workspace
cargo test --workspace
```

Nested sessions for desktop testing:

```bash
# Phone-only nested session (412x915)
./run_penumbra.sh

# Phone + external desktop convergence nested session
cargo run --release -p penumbra-comp -- --nested --convergence
```

## Deploying to Hardware

Cross-compile and deploy scripts for ARM64 phones:

```bash
# Arch Linux ARM / Kupfer
./scripts/arch-linux-arm64/deploy.sh --build

# Alpine / postmarketOS
DEVICE_PASSWORD=1 ./scripts/alpine-linux-arm64/deploy.sh --build
```

Target host, user, and passwords can be overridden with `--ip`, `--user`, or environment variables (`DEVICE_IP`, `DEVICE_PASSWORD`, `SUDO_PASSWORD`).

## Configuration

User config files live under `~/.config/penumbra/`:

- `displays.toml` — display scaling, multi-output arrangement, night light, and camera notch geometry
- `display.json` — brightness, adaptive brightness, dark theme, rotation, and icon shape preferences
- `layout.json` — homescreen pages, icon positions, folders, and dock apps
- `quick_settings.json` — quick settings tile layout and state
- `keyboard.conf` — virtual keyboard preferences
- `security.json` — lock type, PIN, and fingerprint settings
