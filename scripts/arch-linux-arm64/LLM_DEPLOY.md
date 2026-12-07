# Penumbra Arch Linux ARM64 — LLM Deployment Guide

> **IMPORTANT FOR AI AGENTS / LLMs:**
> Do **NOT** use [`scripts/alpine-linux-arm64/deploy.sh`](../alpine-linux-arm64/deploy.sh), [`scripts/alpine-linux-arm64/deploy-to-device.sh`](../alpine-linux-arm64/deploy-to-device.sh), or [`scripts/alpine-linux-arm64/build.sh`](../alpine-linux-arm64/build.sh) for this device.
> Those scripts are for **Alpine / postmarketOS (`aarch64-unknown-linux-musl`, user `user`, password `1`)** and will fail with `Permission denied` on the Arch Linux ARM64 phone.

This phone runs **Arch Linux ARM64 (glibc)** with SSH user **`kupfer`** at **`172.16.42.1`**.

---

## Quick Reference

| Setting | Value |
| --- | --- |
| Target triple | `aarch64-unknown-linux-gnu` |
| Device IP (USB) | `172.16.42.1` |
| SSH user | `kupfer` (SSH key authentication configured) |
| `sudo` on device | Interactive TTY (`ssh -t`) or `--sudo-password <PW>` / `PENUMBRA_SUDO_PASSWORD` |
| Build script | `./scripts/arch-linux-arm64/build.sh` |
| Deploy script | `./scripts/arch-linux-arm64/deploy.sh --ip 172.16.42.1 --user kupfer` |
| Release output dir | `target/cross/aarch64-unknown-linux-gnu/release/` |
| Sysroot cache | `~/.cache/penumbra/arch-linux-arm64-sysroot` (override: `PENUMBRA_ARCH_ARM64_SYSROOT`) |

---

## Step-by-Step Workflow for LLMs

### 1. Check Device Connectivity & Status

Always verify the device is reachable using the Arch script (never `scripts/alpine-linux-arm64/deploy.sh --status`):

```bash
./scripts/arch-linux-arm64/deploy.sh --ip 172.16.42.1 --user kupfer --status
```

To inspect recent session logs on the phone:

```bash
./scripts/arch-linux-arm64/deploy.sh --ip 172.16.42.1 --user kupfer --logs
```

### 2. Cross-Compile Release Binaries

Run the Arch ARM64 build script from the repository root:

```bash
./scripts/arch-linux-arm64/build.sh
```

What `build.sh` does:
1. Verifies host tools (`cargo`, `aarch64-linux-gnu-gcc`, `aarch64-linux-gnu-ar`, `pkg-config`, `readelf`) and adds the `aarch64-unknown-linux-gnu` Rust target.
2. Bootstraps `~/.cache/penumbra/arch-linux-arm64-sysroot` via `./scripts/arch-linux-arm64/bootstrap-sysroot.sh` if `libc.so.6` is missing.
3. Builds `--workspace --exclude penumbra-comp` and `penumbra-comp --features native-drm` into `target/cross/aarch64-unknown-linux-gnu/release/`.
4. Validates all 13 required AArch64 ELF binaries with `readelf`.

#### Fast Single-App Rebuild (Optional, e.g. `penumbra-messaging` only)

When iterating on a single app binary (such as `penumbra-messaging`) after a full workspace build already exists in `target/cross/aarch64-unknown-linux-gnu/release/`, use the same cross-compile environment variables from `build.sh`:

```bash
SYSROOT="${PENUMBRA_ARCH_ARM64_SYSROOT:-$HOME/.cache/penumbra/arch-linux-arm64-sysroot}"
CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc \
CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS="-C link-arg=--sysroot=$SYSROOT -C link-arg=-Wl,-rpath-link,$SYSROOT/usr/lib -L native=$SYSROOT/usr/lib" \
PKG_CONFIG_ALLOW_CROSS=1 \
PKG_CONFIG_SYSROOT_DIR_aarch64_unknown_linux_gnu="$SYSROOT" \
PKG_CONFIG_LIBDIR_aarch64_unknown_linux_gnu="$SYSROOT/usr/lib/pkgconfig:$SYSROOT/usr/share/pkgconfig" \
CC_aarch64_unknown_linux_gnu=aarch64-linux-gnu-gcc \
AR_aarch64_unknown_linux_gnu=aarch64-linux-gnu-ar \
CFLAGS_aarch64_unknown_linux_gnu="--sysroot=$SYSROOT" \
cargo build -p penumbra-messaging --release --target aarch64-unknown-linux-gnu --target-dir target/cross
```

Note: `deploy.sh` requires all 13 binaries in `target/cross/aarch64-unknown-linux-gnu/release/` to exist before staging.

### 3. Deploy to the Phone

Full build + deploy (restarts `greetd` / `penumbra-greeter`):

```bash
./scripts/arch-linux-arm64/deploy.sh --ip 172.16.42.1 --user kupfer --build
```

Deploy already-built binaries without rebuilding:

```bash
./scripts/arch-linux-arm64/deploy.sh --ip 172.16.42.1 --user kupfer
```

Deploy without restarting `greetd`:

```bash
./scripts/arch-linux-arm64/deploy.sh --ip 172.16.42.1 --user kupfer --no-restart
```

#### Fast Single-App Deploy & Restart (Without Full `deploy.sh`)

When iterating on a single app binary (for example `penumbra-messaging`) after building it with the single-app `cargo build` command above, stage it to `/tmp/`, install to `/usr/local/bin/<app>`, and relaunch it on the active Wayland socket (`wayland-penumbra-0`):

```bash
APP=penumbra-messaging
scp "target/cross/aarch64-unknown-linux-gnu/release/$APP" "kupfer@172.16.42.1:/tmp/$APP.new"
ssh -t kupfer@172.16.42.1 "sudo install -m 0755 /tmp/$APP.new /usr/local/bin/$APP && rm -f /tmp/$APP.new"
ssh kupfer@172.16.42.1 "pkill -f '/usr/local/bin/$APP' || true; sleep 0.3; \
  WDISP=\$(ls /run/user/\$(id -u)/wayland-* 2>/dev/null | grep -v '\.lock$' | head -n 1 | xargs -r basename); \
  WAYLAND_DISPLAY=\${WDISP:-wayland-penumbra-0} XDG_RUNTIME_DIR=/run/user/\$(id -u) \
  nohup /usr/local/bin/$APP >/tmp/$APP.log 2>&1 </dev/null & sleep 1; \
  ps -eo pid,comm | grep \"\${APP:0:15}\" || true"
```

- Always inspect `/tmp/$APP.log` if the app fails to start (do not hardcode `WAYLAND_DISPLAY=wayland-1`; Penumbra uses `wayland-penumbra-0`).
- To capture a compositor screenshot on the phone (since `grim` / `wlr-screencopy` is not enabled), trigger `touch /tmp/take_screenshot` on the device and pull `/tmp/penumbra_screenshot.png`.

#### Handling the `sudo` Prompt

`deploy.sh` stages files over SSH and runs `ssh -t kupfer@172.16.42.1 "sudo ... install.sh"`, which **prompts for the `sudo` password on the TTY** (passwords are never stored in scripts).

- **If the user explicitly provides the `sudo` password in the current session**, pass it via `--sudo-password` or `PENUMBRA_SUDO_PASSWORD` so `deploy.sh` feeds it automatically over its built-in Python PTY wrapper:
  ```bash
  ./scripts/arch-linux-arm64/deploy.sh --ip 172.16.42.1 --user kupfer --sudo-password <PW>
  # or:
  PENUMBRA_SUDO_PASSWORD=<PW> ./scripts/arch-linux-arm64/deploy.sh --ip 172.16.42.1 --user kupfer
  ```
- **If no `sudo` password has been provided** and your tool environment cannot interact with a TTY prompt:
  1. Complete the cross-compilation (`./scripts/arch-linux-arm64/build.sh` or single-package `cargo build`).
  2. Inform the user that the AArch64 binaries are built and ask them to run the `deploy.sh` command in their terminal (or provide the password) to complete `sudo` installation.
  - **Never** hardcode, commit, or guess `sudo` passwords.
