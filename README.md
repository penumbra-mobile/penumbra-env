# Penumbra

A mobile-first Linux desktop environment, shell, and Wayland compositor written in Rust.

[![Rust](https://img.shields.io/badge/rust-2021_edition-orange.svg)](https://www.rust-lang.org/)
[![Slint](https://img.shields.io/badge/Slint-1.19-blue.svg)](https://slint.dev/)
[![License](https://img.shields.io/badge/license-MIT%2FApache--2.0-blue.svg)](#license)
[![Discord](https://img.shields.io/badge/Discord-Join%20Chat-5865F2?logo=discord&logoColor=white)](https://discord.gg/W6d2ssYN2m)
[![Matrix](https://img.shields.io/badge/Matrix-%23penumbra--shell-000000?logo=matrix&logoColor=white)](https://matrix.to/#/#penumbra-shell:matrix.org)
[![Telegram](https://img.shields.io/badge/Telegram-Join%20Group-26A5E4?logo=telegram&logoColor=white)](https://t.me/+X4aVNAk9bEM4ZTU0)

Penumbra is a Linux mobile and desktop environment built with [Smithay](https://smithay.github.io/) and [Slint](https://slint.dev/). It runs daily on ARM64 Linux phones (Arch Linux ARM / Kupfer and postmarketOS on Fairphone 4 and Poco X3 NFC) as well as x86_64 laptops and desktops.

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
| Messaging | Settings | Calls | Contacts | Clock |
|:---:|:---:|:---:|:---:|:---:|
| <img src="assets/screenshots/messaging.png" width="150" alt="Penumbra Messaging"> | <img src="assets/screenshots/settings.png" width="150" alt="Penumbra Settings"> | <img src="assets/screenshots/calls.png" width="150" alt="Penumbra Calls"> | <img src="assets/screenshots/contacts.png" width="150" alt="Penumbra Contacts"> | <img src="assets/screenshots/clock.png" width="150" alt="Penumbra Clock"> |

</div>

## Overview

- **Mobile Shell**: Home screen with folders and dock, app drawer with search, task switcher, split notifications and quick settings shade, lockscreen, and virtual keyboard.
- **Desktop & Convergence**: Plugging in an external monitor (or running on a laptop/desktop) opens a floating/tiling desktop workspace with a panel, dock, launcher, and virtual workspaces.
- **Built-in Apps**: Settings, Messaging (Matrix & Mattermost), Calls, Contacts, Clock, and a `greetd` login greeter.

## Quick Start

```bash
git clone https://github.com/penumbra-mobile/penumbra-env.git
cd penumbra-env
./run_penumbra.sh
```

See [Development & Architecture](docs/DEVELOPMENT.md) for dependencies, build/test commands, hardware deploy scripts, crate layout, and config files.

## Documentation

- [Development & Architecture](docs/DEVELOPMENT.md) — Crates, dependencies, building, hardware deployment, and config files
- [Desktop & x86_64 Laptop Guide](docs/DESKTOP_AND_LAPTOP_GUIDE.md)
- [Applications Guide](docs/APPLICATIONS.md)
- [Hardware Acceleration & Renderers](docs/HARDWARE_ACCELERATION_AND_RENDERERS.md)
- [M3 Expressive QuickSettings Architecture](docs/M3_EXPRESSIVE_QUICKSETTINGS_ARCHITECTURE.md)
- [Convergence Architecture](docs/convergence/01_architecture.md)

## Community

- **Discord**: [discord.gg/W6d2ssYN2m](https://discord.gg/W6d2ssYN2m)
- **Matrix**: [#penumbra-shell:matrix.org](https://matrix.to/#/#penumbra-shell:matrix.org)
- **Telegram**: [Penumbra Mobile Telegram Group](https://t.me/+X4aVNAk9bEM4ZTU0)

## Contributing

Open an issue to discuss larger changes before sending a PR.

## License

Dual-licensed under either:

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.
