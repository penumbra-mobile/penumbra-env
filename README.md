# Penumbra

**A mobile-first, convergent Linux desktop environment, shell, and Wayland compositor for phones, tablets, and x86_64 laptops — written in Rust.**

[![Rust](https://img.shields.io/badge/rust-2021_edition-orange.svg)](https://www.rust-lang.org/)
[![Slint](https://img.shields.io/badge/Slint-1.19-blue.svg)](https://slint.dev/)
[![License](https://img.shields.io/badge/license-MIT%2FApache--2.0-blue.svg)](#license)
[![Discord](https://img.shields.io/badge/Discord-Join%20Chat-5865F2?logo=discord&logoColor=white)](https://discord.gg/W6d2ssYN2m)
[![Matrix](https://img.shields.io/badge/Matrix-%23penumbra--shell-000000?logo=matrix&logoColor=white)](https://matrix.to/#/#penumbra-shell:matrix.org)
[![Telegram](https://img.shields.io/badge/Telegram-Join%20Group-26A5E4?logo=telegram&logoColor=white)](https://t.me/+X4aVNAk9bEM4ZTU0)

Penumbra is an open-source Linux desktop environment built in [Rust](https://www.rust-lang.org/) on top of the [Smithay](https://smithay.github.io/) Wayland compositor library and the [Slint](https://slint.dev/) declarative UI toolkit (`1.19`).

It delivers a complete Material 3 Expressive mobile shell (home screen, app drawer, status bar, navigation gestures, notifications shade, quick settings, lock screen, and virtual keyboard), a **Desktop Convergence Shell (`penumbra-desktop-shell`)** for external displays and x86_64 laptops/desktops, and a growing suite of native Rust applications (`penumbra-messaging`, `penumbra-calls`, `penumbra-contacts`, `penumbra-clock`, `penumbra-settings`, `penumbra-greeter`).

> **Status: active daily-driver development.** Penumbra runs daily on ARM64 Linux phones (Arch Linux ARM / Kupfer & postmarketOS on Fairphone 4 / Poco X3 NFC) as well as x86_64 desktops/laptops in nested or native DRM/KMS mode.

---

## Screenshots

<div align="center">

### Mobile Shell
| Greeter / Login | Home Screen | App Drawer |
|:---:|:---:|:---:|
| <img src="assets/screenshots/greeter.png" width="200" alt="Penumbra Greeter"> | <img src="assets/screenshots/homescreen.png" width="200" alt="Home Screen"> | <img src="assets/screenshots/app_drawer.png" width="200" alt="App Drawer"> |

### Desktop & Convergence Mode
| Asymmetric Phone + Desktop Shell (`1692×915`) |
|:---:|
| <img src="assets/screenshots/desktop_convergence.png" width="720" alt="Desktop Convergence Mode"> |

### Native Applications
| Messaging (`penumbra-messaging`) | Settings (`penumbra-settings`) | Calls (`penumbra-calls`) | Contacts (`penumbra-contacts`) | Clock (`penumbra-clock`) |
|:---:|:---:|:---:|:---:|:---:|
| <img src="assets/screenshots/messaging.png" width="150" alt="Penumbra Messaging"> | <img src="assets/screenshots/settings.png" width="150" alt="Penumbra Settings"> | <img src="assets/screenshots/calls.png" width="150" alt="Penumbra Calls"> | <img src="assets/screenshots/contacts.png" width="150" alt="Penumbra Contacts"> | <img src="assets/screenshots/clock.png" width="150" alt="Penumbra Clock"> |

</div>

---

## Features

### Material 3 Expressive SystemUI
- **Dual-Mode Split Shade**: Pull down from the top-left edge to open **Notifications & Media**, or pull down from the top-right edge to open **Quick Settings**.
- **Lateral Swipe Navigation**: Fluid horizontal swipe gesture to glide between Notifications and Quick Settings views.
- **Flush Edge & Floating Status Pills**: Shade cards start flush against the top screen bezel, framed by rounded status pills for time, battery percentage, charging state, and network connectivity.
- **M3 Expressive Slates**: Two-column Quick Settings grid in portrait (expanding to four columns in landscape) with active Monet pastilles, contextual sublabels, manual **Orientation** (`Portrait` / `Landscape`) switch, and automatic marquee scrolling for long text.
- **Integrated Controls**: Touch-friendly brightness slider, volume modal with system sync, MPRIS media playback controls, and power dialog.
- **Full Screen Rotation & Animation**: Native `0°`/`90°`/`180°`/`270°` compositor output transforms with a 280ms emphasized-decelerate transition, rotated touch mapping, and responsive landscape layouts across Homescreen, App Drawer, and Overview.

### Home Screen & App Organization
- **Consistent Mobile Proportions**: 64px continuous squircles with 18px radii, 84% icon scaling, and 13px medium typography matching modern Android proportions.
- **Multi-Page Workspace**: Smooth touch swiping across customizable app grid pages with an animated worm page indicator.
- **At a Glance Widget**: Live clock, date, and weather info prominently displayed on the primary home page.
- **Persistent Bottom Dock**: High-contrast 76px dock pastille for fast access to favorite applications.
- **Drag-and-Drop Management**: Long-press icons to drag across pages, drop an icon onto another to create a folder with 2×2 live previews, or tap the delete badge in edit mode to remove shortcuts.

### App Drawer & Real-Time Search
- **Obsidian Frosted Glass**: Translucent drawer container (`#14121be8`) with 32px top radius, 1.5px subtle border, and top specular refraction sheen.
- **Centered 4-Column Grid**: Symmetrically aligned with the search pill for balanced, ergonomic thumb reach.
- **In-Memory Search**: Instant app filtering indexed directly from system `.desktop` files with clear button and on-screen keyboard trigger.
- **Android 1:1 Kinetic Scrolling**: Exponential deceleration friction (`0.92`), interruptible inertia glide, and seamless top-of-list downward grab gestures.

### Native Mobile Settings (`penumbra-settings`)
- **First-Class Mobile Experience**: Standalone native settings app built with grouped Material 3 cards.
- **Settings Categories**: Network & Internet, Connected Devices (Bluetooth, Car Projection, Wireless Displays), Apps, Notifications, Sound & Vibration, Display (Dark theme, scaling, rotation), Wallpaper & Style, Security & Privacy, and Virtual Keyboard configuration.
- **Single-Instance D-Bus Service**: Instant navigation to specific subpages via D-Bus activation or Quick Settings shortcuts.

### Display Manager Greeter & Lockscreen (`penumbra-greeter`)
- **Greetd Login Frontend**: Clean mobile greeter compatible with `greetd` for mobile display manager login.
- **Network Timezone Detection**: Automatic local timezone discovery and synchronization over cellular modem or Wi-Fi.
- **Lockscreen Security**: Integrated layer-shell lockscreen with swipe-up challenge, PIN pad keypad, password entry, and biometric fingerprint authentication.

### GPU Progressive Blur & Color Diffusion
- **Multi-Pass Dual-Kawase Pipeline**: 5-pass ping-pong blur with an isotropic 9-tap kernel running in OpenGL ES directly on offscreen framebuffers.
- **Dynamic Color Diffusion**: Color saturation and chromatic highlights diffuse outwards proportionally to gesture progress.
- **High Performance**: Sub-0.4ms GPU pass execution, preserving rock-solid 60/120 FPS on Qualcomm Adreno GPUs.

### Wayland Virtual Keyboard (`penumbra-keyboard`)
- Built-in on-screen keyboard supporting `zwp_input_method_v2` and `virtual-keyboard-v1`.
- Fast layer-shell overlay with multiple layouts, auto-capitalization, and numeric modes.

### Desktop & Convergence Shell (`penumbra-desktop-shell`)
- **Asymmetric Multi-Output Convergence**: Plugging an external monitor into a phone (or running on an x86_64 laptop/desktop) activates a full floating/tiling desktop workspace with a top panel, bottom dock, app launcher, and 4 virtual workspaces.
- **Native Window Management**: Server-side and client-side decorations (`xdg-decoration`), snap tiling, resize/move handles, and seamless window migration between phone and external displays on hotplug.

### Native Application Suite
- **Messaging (`penumbra-messaging`)**: Multi-protocol Matrix (with E2EE via `vodozemac`, voice/video calls, media viewer, reactions, threads, and bundled color emoji picker) and Mattermost client.
- **Calls (`penumbra-calls`) & Contacts (`penumbra-contacts`)**: Cellular dialer, active call UI, call history, and address book.
- **Clock (`penumbra-clock`)**: World clock, alarms, timers, and stopwatch.

---

## Architecture

Penumbra is designed as a modular workspace of focused Rust crates:

| Crate | Purpose |
|---|---|
| [`penumbra-comp`](crates/penumbra-comp) | Wayland compositor powered by Smithay (`xdg-shell`, `wlr-layer-shell`, `zwp_linux_dmabuf_v1`, Dual-Kawase blur, asymmetric multi-output policy). |
| [`penumbra-shell`](crates/penumbra-shell) | Consolidated SystemUI (`penumbra-shell --systemui`), `penumbra-homescreen`, `penumbra-top-bar`, and `penumbra-nav-bar`. |
| [`penumbra-desktop-shell`](crates/penumbra-desktop-shell) | Convergence & x86_64 desktop shell: top panel, dock, desktop app launcher, and workspace switcher. |
| [`penumbra-gestures`](crates/penumbra-gestures) | Physics-driven touch trackers, spring solvers, and multi-zone gesture arbitration. |
| [`penumbra-services`](crates/penumbra-services) | Headless system telemetry & D-Bus services (UPower, NetworkManager, SensorProxy, MPRIS, Monet theming, security). |
| [`penumbra-keyboard`](crates/penumbra-keyboard) | Built-in Wayland virtual keyboard (`zwp_input_method_v2` / `virtual-keyboard-v1`) and OSK supervisor. |
| [`penumbra-messaging`](crates/penumbra-messaging) | Native Matrix (E2EE) & Mattermost messaging client with calls, media viewer, and emoji picker. |
| [`penumbra-settings`](crates/penumbra-settings) | Native Settings app with search, network, Bluetooth, display/convergence, wallpaper, and security controls. |
| [`penumbra-calls`](crates/penumbra-calls) | Cellular dialer and active call management UI. |
| [`penumbra-contacts`](crates/penumbra-contacts) | Native contacts manager. |
| [`penumbra-clock`](crates/penumbra-clock) | World clock, alarms, timers, and stopwatch. |
| [`penumbra-greeter`](crates/penumbra-greeter) | Mobile display manager login screen frontend compatible with `greetd`. |
| [`penumbra-applets`](crates/penumbra-applets) | Shared Slint applets (calendar, telemetry) for shell panels. |
| [`penumbra-cast`](crates/penumbra-cast) | Wireless display casting and Android Auto / CarPlay projection protocol stack. |
| [`penumbra-auto-shell`](crates/penumbra-auto-shell) | In-vehicle / car projection shell UI with Monet light/dark theming. |
| [`layer-shell-slint`](crates/layer-shell-slint) | Wayland `wlr-layer-shell` backend for Slint with GPU Wayland EGL (`FemtoVGRenderer`) and CPU `SoftwareRenderer` fallback. |

---

## Requirements

- Linux with Wayland support (DRM/KMS on hardware, or nested within an existing Wayland session for desktop testing)
- Rust (stable, 2021 edition), installed via [rustup](https://rustup.rs/)
- System development libraries for your distribution:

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

---

## Getting Started

### 1. Clone the repository
```bash
git clone https://github.com/penumbra-mobile/penumbra-env.git
cd penumbra-env
```

### 2. Build the workspace
```bash
cargo build --workspace
```

### 3. Run nested on your desktop / laptop (Phone or Convergence Mode)
```bash
# Phone-only nested session (412x915)
./run_penumbra.sh

# Convergence Desktop + Phone nested session (launches both phone UI and 1280x720 desktop shell)
cargo run --release -p penumbra-comp -- --nested --convergence
```
Or launch the full session with `penumbra-desktop-shell` and `penumbra-shell` connected to `WAYLAND_DISPLAY=wayland-penumbra-0`. See [Desktop & Laptop Guide](docs/DESKTOP_AND_LAPTOP_GUIDE.md) for running Penumbra as a daily driver on **x86_64 laptops and desktops** (both nested and native DRM/KMS).

### 4. Run the test suite
```bash
cargo test --workspace
```

---

## Documentation

- [Desktop & x86_64 Laptop Guide](docs/DESKTOP_AND_LAPTOP_GUIDE.md) — Running Penumbra in convergence/desktop mode on laptops and desktops
- [Applications Guide](docs/APPLICATIONS.md) — Overview of `penumbra-messaging`, `penumbra-calls`, `penumbra-contacts`, `penumbra-clock`, `penumbra-settings`, `penumbra-greeter`, and `penumbra-keyboard`
- [Hardware Acceleration & Renderers](docs/HARDWARE_ACCELERATION_AND_RENDERERS.md) — Wayland EGL `FemtoVGRenderer`, `zwp_linux_dmabuf_v1`, refresh rates, and CPU fallback
- [M3 Expressive QuickSettings Architecture](docs/M3_EXPRESSIVE_QUICKSETTINGS_ARCHITECTURE.md) — Single-authority gesture pipeline and SystemUI consolidation
- [Convergence Architecture](docs/convergence/01_architecture.md) — Multi-output policy, [hotplug lifecycle](docs/convergence/02_hotplug_lifecycle.md), [desktop shell](docs/convergence/03_desktop_shell.md), and [display settings](docs/convergence/04_display_settings.md)

---

## Running on Hardware

Penumbra targets both **ARM64 Linux phones** (tested on Arch Linux ARM / Kupfer and postmarketOS) and **x86_64 laptops/desktops** with DRM/KMS + Mesa Wayland support.

```bash
# Arch Linux ARM / Kupfer cross-compile + deploy
./scripts/arch-linux-arm64/deploy.sh --build

# Alpine / postmarketOS ARM64 Docker cross-compile + deploy
DEVICE_PASSWORD=1 ./scripts/alpine-linux-arm64/deploy.sh --build
```

Options can be customized via CLI flags (e.g., `--ip 172.16.42.1 --user user`) or environment variables (`DEVICE_IP`, `DEVICE_PASSWORD`, `SUDO_PASSWORD`).

---

## Configuration

- Home screen layout, dock slots, app positions, and folders are saved to `~/.config/penumbra/layout.json`.
- Quick settings tile layout and enabled toggles are saved to `~/.config/penumbra/quick_settings.json`.
- Virtual keyboard preferences are saved to `~/.config/penumbra/keyboard.conf`.
- Security lock type, PIN, and biometric settings are stored in `~/.config/penumbra/security.json`.

---

## Community & Contact

Join our community to chat about development, report issues, or get help running Penumbra:

- **Discord**: [Join the Discord server](https://discord.gg/W6d2ssYN2m)
- **Matrix**: [#penumbra-shell:matrix.org](https://matrix.to/#/#penumbra-shell:matrix.org)
- **Telegram**: [Penumbra Mobile Telegram Group](https://t.me/+X4aVNAk9bEM4ZTU0)

---

## Contributing

Bug reports, suggestions, and pull requests are warmly welcome! Please open an issue to discuss proposed changes before opening large PRs.

---

## License

Penumbra is dual-licensed under either:

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.
