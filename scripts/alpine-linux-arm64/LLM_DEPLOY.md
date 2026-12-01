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
| Default SSH / sudo authentication | SSH key; `sudo` asks interactively in the SSH TTY |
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
./scripts/alpine-linux-arm64/deploy.sh --ip <IP> --user <USER> --status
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
./scripts/alpine-linux-arm64/deploy.sh --build --session-mode native
```

Deploy already-built binaries without rebuilding:

```bash
./scripts/alpine-linux-arm64/deploy.sh
```

Build and install a release APK:

```bash
./scripts/alpine-linux-arm64/build.sh
./scripts/alpine-linux-arm64/package.sh
./scripts/alpine-linux-arm64/deploy.sh --ip <PHONE_IP> --user <SSH_USER> --package target/cross/alpine-apk/aarch64/penumbra-0.1.0-r1.apk
```

`package.sh` creates an APK containing the compositor, shell, applications, session wrappers, desktop entries, icons, assets, and udev rule. `--package` installs through `apk`; direct deployment remains available for fast development iteration.

Build only a single application APK:

```bash
./scripts/alpine-linux-arm64/build.sh -p penumbra-messaging
./scripts/alpine-linux-arm64/package.sh -p penumbra-messaging
./scripts/alpine-linux-arm64/deploy.sh --package target/cross/alpine-apk/aarch64/penumbra-messaging-0.1.0-r1.apk
```

Deploy without restarting the display manager:

```bash
./scripts/alpine-linux-arm64/deploy.sh --no-restart
```

#### Fast Single-App Deploy & Restart (Without Full `deploy.sh`)

When iterating on a single app binary (for example `penumbra-messaging`) after building it with `./scripts/alpine-linux-arm64/build.sh -p penumbra-messaging`, stage it to `/tmp/`, install to `/usr/local/bin/<app>`, and relaunch it on the active Wayland socket (`wayland-penumbra-0`):

```bash
APP=penumbra-messaging
scp "target/cross/aarch64-unknown-linux-musl/release/$APP" "${DEVICE_USER:-user}@${DEVICE_IP:-172.16.42.1}:/tmp/$APP.new"
ssh -t "${DEVICE_USER:-user}@${DEVICE_IP:-172.16.42.1}" "sudo install -m 0755 /tmp/$APP.new /usr/local/bin/$APP && rm -f /tmp/$APP.new"
ssh "${DEVICE_USER:-user}@${DEVICE_IP:-172.16.42.1}" "pkill -f '/usr/local/bin/$APP' || true; sleep 0.3; \
  WDISP=\$(ls /run/user/\$(id -u)/wayland-* 2>/dev/null | grep -v '\.lock$' | head -n 1 | xargs -r basename); \
  WAYLAND_DISPLAY=\${WDISP:-wayland-penumbra-0} XDG_RUNTIME_DIR=/run/user/\$(id -u) \
  nohup /usr/local/bin/$APP >/tmp/$APP.log 2>&1 </dev/null & sleep 1; \
  ps -eo pid,comm | grep \"\${APP:0:15}\" || true"
```

- Always inspect `/tmp/$APP.log` if the app fails to start (Penumbra uses `wayland-penumbra-0`, not `wayland-1`).
- To capture a compositor screenshot on the phone, trigger `touch /tmp/take_screenshot` on the device and pull `/tmp/penumbra_screenshot.png`.

#### Authentication & Host Prerequisites
- Use SSH key authentication. Do not pass passwords in chat, scripts, environment variables, or command arguments.
- The install step uses interactive `sudo` over `ssh -t`. Never use `sudo -S`, password pipes, or hardcoded credentials.
- Keep code embedded for execution on the Alpine target POSIX `sh` compatible; do not use Bash-only `[[ ... ]]` or `pipefail` in the generated installer.
- Keep desktop `Exec=` rewrites inside quoted `sed` expressions. Never leave regex fragments unquoted in the host or remote shell.
- `deploy.sh` stages all 13 binaries, session wrappers (`penumbra-session`, `penumbra-nested-session`, `penumbra-native-session`), `.desktop` entries, `.svg` icons, `assets/`, and `assets/sounds/penumbra`, configures `90-backlight.rules` (`backlight` + `leds`), adds the user to `video`/`input`/`audio`, updates `/etc/greetd/config.toml` if `greetd` exists, verifies `ldd /usr/local/bin/penumbra-comp`, and checks `pgrep -la penumbra-comp`.

## x86_64 Alpine build host

On an x86_64 Alpine workstation, `build.sh` automatically uses Docker and `cargo-zigbuild`. Install and start Docker:

```bash
sudo apk add docker
sudo rc-update add docker default
sudo rc-service docker start
sudo addgroup "$USER" docker
newgrp docker
```

Then build for the ARM64 phone:

```bash
./scripts/alpine-linux-arm64/build.sh
```

Deploy to a NuRa/postmarketOS phone over SSH:

```bash
./scripts/alpine-linux-arm64/deploy.sh --ip <PHONE_IP> --user <SSH_USER> --session-mode native
```

Docker supplies the musl cross-toolchain and does not replace the phone's native compositor. The target remains `aarch64-unknown-linux-musl`, regardless of the x86_64 host.
