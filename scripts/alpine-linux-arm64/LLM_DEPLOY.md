# Penumbra Alpine / postmarketOS ARM64 — LLM Deployment Guide

> **IMPORTANT FOR AI AGENTS / LLMs:**
> Do **NOT** use these scripts for the **Arch Linux ARM64 (`kupfer`)** phone — use [`scripts/arch-linux-arm64/LLM_DEPLOY.md`](../arch-linux-arm64/LLM_DEPLOY.md) for Arch Linux ARM64 (`aarch64-unknown-linux-gnu`).
> These scripts are exclusively for **Alpine Linux / postmarketOS (`aarch64-unknown-linux-musl`)** devices (e.g., Fairphone 4 running postmarketOS with default user `user`).

---

## Quick Reference

| Setting | Value |
| --- | --- |
| Target triple | `aarch64-unknown-linux-musl` |
| Device IP (USB) | `172.16.42.1` (override: `--ip` or `DEVICE_IP`) |
| Default SSH user | `user` (override: `--user` or `DEVICE_USER`) |
| Default SSH / sudo password | `1` (override: `--password` / `--sudo-pass` or `DEVICE_PASSWORD` / `SUDO_PASSWORD`) |
| Build script | `./scripts/alpine-linux-arm64/build.sh` (Docker + `cargo-zigbuild`) |
| Deploy script | `./scripts/alpine-linux-arm64/deploy.sh` |
| Release output dir | `target/cross/aarch64-unknown-linux-musl/release/` |

---

## Step-by-Step Workflow for LLMs

### 1. Check Device Connectivity & Status

Verify the device is reachable and check active services/processes:

```bash
./scripts/alpine-linux-arm64/deploy.sh --status
```

To view recent session or display-manager logs:

```bash
./scripts/alpine-linux-arm64/deploy.sh --logs
```

If using non-default credentials or IP:

```bash
./scripts/alpine-linux-arm64/deploy.sh --ip <IP> --user <USER> --password <PASS> --status
```

### 2. Cross-Compile Release Binaries (Docker)

Run the Alpine ARM64 build script from the repository root:

```bash
./scripts/alpine-linux-arm64/build.sh
```

What `build.sh` does:
1. Builds the Docker image `penumbra/aarch64-alpine:edge` from [`Dockerfile.aarch64-alpine`](./Dockerfile.aarch64-alpine) (override image tag via `PENUMBRA_ARM64_IMAGE`).
2. Runs `cargo zigbuild` inside the container for `--workspace --exclude penumbra-comp` and `penumbra-comp --features native-drm` targeting `aarch64-unknown-linux-musl` into `target/cross/aarch64-unknown-linux-musl/release/`.
3. Validates that all 13 required AArch64 ELF binaries exist.

### 3. Deploy to the Phone

Full build + deploy (restarts `greetd`, `gdm`, or `tinydm` if active):

```bash
./scripts/alpine-linux-arm64/deploy.sh --build
```

Deploy already-built binaries without rebuilding:

```bash
./scripts/alpine-linux-arm64/deploy.sh
```

Deploy without restarting the display manager:

```bash
./scripts/alpine-linux-arm64/deploy.sh --no-restart
```

#### Authentication & Host Prerequisites
- `sshpass` must be installed on the host when `DEVICE_PASSWORD` is non-empty (default `1`). To use SSH key authentication instead, pass `DEVICE_PASSWORD=""` (and `SUDO_PASSWORD=""` if passwordless `sudo` is configured).
- `deploy.sh` stages all 13 binaries, session wrappers (`penumbra-session`, `penumbra-nested-session`, `penumbra-native-session`), `.desktop` entries, `.svg` icons, `assets/`, and `assets/sounds/penumbra`, configures `90-backlight.rules` (`backlight` + `leds`), adds the user to `video`/`input`/`audio`, updates `/etc/greetd/config.toml` if `greetd` exists, verifies `ldd /usr/local/bin/penumbra-comp`, and checks `pgrep -la penumbra-comp`.
