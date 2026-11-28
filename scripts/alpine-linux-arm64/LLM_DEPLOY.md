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

#### Fast Single-App Rebuild (Optional, e.g. `penumbra-messaging` only)

```bash
./scripts/alpine-linux-arm64/build.sh -p penumbra-messaging
```

Note: `deploy.sh` requires all 13 binaries in `target/cross/aarch64-unknown-linux-musl/release/` before staging. For a single-app update, use the Fast Single-App Deploy & Restart steps below.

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

#### Fast Single-App Deploy & Restart (Without Full `deploy.sh`)

When iterating on a single app binary (for example `penumbra-messaging`) after building it with `./scripts/alpine-linux-arm64/build.sh -p penumbra-messaging`, stage it to `/tmp/`, install to `/usr/local/bin/<app>`, and relaunch it on the active Wayland socket (`wayland-penumbra-0`):

```bash
APP=penumbra-messaging
sshpass -p "${DEVICE_PASSWORD:-1}" scp "target/cross/aarch64-unknown-linux-musl/release/$APP" "${DEVICE_USER:-user}@${DEVICE_IP:-172.16.42.1}:/tmp/$APP.new"
sshpass -p "${DEVICE_PASSWORD:-1}" ssh -tt "${DEVICE_USER:-user}@${DEVICE_IP:-172.16.42.1}" \
  "echo '${SUDO_PASSWORD:-1}' | sudo -S install -m 0755 /tmp/$APP.new /usr/local/bin/$APP && rm -f /tmp/$APP.new"
sshpass -p "${DEVICE_PASSWORD:-1}" ssh "${DEVICE_USER:-user}@${DEVICE_IP:-172.16.42.1}" "pkill -f '/usr/local/bin/$APP' || true; sleep 0.3; \
  WDISP=\$(ls /run/user/\$(id -u)/wayland-* 2>/dev/null | grep -v '\.lock$' | head -n 1 | xargs -r basename); \
  WAYLAND_DISPLAY=\${WDISP:-wayland-penumbra-0} XDG_RUNTIME_DIR=/run/user/\$(id -u) \
  nohup /usr/local/bin/$APP >/tmp/$APP.log 2>&1 </dev/null & sleep 1; \
  ps -eo pid,comm | grep \"\${APP:0:15}\" || true"
```

- Always inspect `/tmp/$APP.log` if the app fails to start (Penumbra uses `wayland-penumbra-0`, not `wayland-1`).
- To capture a compositor screenshot on the phone, trigger `touch /tmp/take_screenshot` on the device and pull `/tmp/penumbra_screenshot.png`.

#### Authentication & Host Prerequisites
- `sshpass` must be installed on the host when `DEVICE_PASSWORD` is non-empty (default `1`). To use SSH key authentication instead, pass `DEVICE_PASSWORD=""` (and `SUDO_PASSWORD=""` if passwordless `sudo` is configured).
- `deploy.sh` stages all 13 binaries, session wrappers (`penumbra-session`, `penumbra-nested-session`, `penumbra-native-session`), `.desktop` entries, `.svg` icons, `assets/`, and `assets/sounds/penumbra`, configures `90-backlight.rules` (`backlight` + `leds`), adds the user to `video`/`input`/`audio`, updates `/etc/greetd/config.toml` if `greetd` exists, verifies `ldd /usr/local/bin/penumbra-comp`, and checks `pgrep -la penumbra-comp`.
