# Fedora ARM64 — LLM Deployment Guide

Use this guide only for Fedora ARM64 targets that use glibc and the `aarch64-unknown-linux-gnu` Rust target.

## Agent procedure

1. Confirm the target is Fedora ARM64 and `uname -m` reports `aarch64`. Do not use this guide for Arch or Alpine devices.
2. Ask the user for the device IP, SSH user, and SSH port if they are not already supplied. Do not infer a password or credentials.
3. Prefer SSH key authentication. Never copy private keys or place passwords in files, environment variables, logs, or prompts.
4. Check connectivity first:

   ```bash
   ./scripts/fedora-arm64/deploy.sh --ip <DEVICE_IP> --user <DEVICE_USER> --port <DEVICE_PORT> --status
   ```

5. Review session logs before deployment if the current system is unhealthy:

   ```bash
   ./scripts/fedora-arm64/deploy.sh --ip <DEVICE_IP> --user <DEVICE_USER> --port <DEVICE_PORT> --logs
   ```

6. Build and deploy for normal changes:

   ```bash
   ./scripts/fedora-arm64/deploy.sh --ip <DEVICE_IP> --user <DEVICE_USER> --port <DEVICE_PORT> --build
   ```

   Or build first and deploy later:

   ```bash
   ./scripts/fedora-arm64/build.sh
   ./scripts/fedora-arm64/deploy.sh --ip <DEVICE_IP> --user <DEVICE_USER> --port <DEVICE_PORT>
   ```

7. Use `--no-restart` only when the user wants files installed without restarting `greetd`.
8. After deployment, verify `ldd` resolution and check compositor status. The script performs both checks automatically.

## Password handling

The deployment script uses `ssh -t` for the remote `sudo` step. The `sudo` password must be entered interactively by the user on the device terminal prompt.

- Never ask the user to send their password in chat.
- Never add a password argument to `sudo`, `ssh`, or a script.
- Never use `sudo -S`, `echo` pipes, expect scripts, or hardcoded secrets.
- If the agent cannot interact with an SSH TTY, stop after the build and tell the user to run the deployment command themselves and enter their `sudo` password at the terminal.
- SSH passwords, if SSH key authentication is unavailable, are also interactive secrets: leave them for the terminal and do not echo or store them.

## Build behavior

`build.sh`:

- Requires `cargo`, an AArch64 GCC cross-toolchain, `ar`, `pkg-config`, and `readelf`.
- Installs or uses the Rust `aarch64-unknown-linux-gnu` target.
- Bootstraps the Fedora ARM64 sysroot when missing.
- Builds the workspace except `penumbra-comp`, then builds `penumbra-comp --features native-drm`.
- Writes binaries to `target/cross/aarch64-unknown-linux-gnu/release`.
- Validates all required binaries as AArch64 ELF files.

## Deployment behavior

`deploy.sh`:

- Stages binaries, session scripts, desktop entries, SVG icons, and assets.
- Installs runtime packages that Penumbra needs when they are missing.
- Restores SELinux contexts for installed paths when `restorecon` is available.
- Configures `/etc/greetd/config.toml` for `penumbra-greeter` under `cage`.
- Installs backlight and LED udev permissions.
- Adds the login user to `video`, `input`, and `audio` when those groups exist.
- Disables `phosh.service` and enables `greetd.service`.
- Restarts `greetd` unless `--no-restart` is set.

Do not claim deployment succeeded unless the script finishes and the post-install library check passes.

## Package workflow

Build the complete Fedora package:

```bash
./scripts/fedora-arm64/build.sh
./scripts/fedora-arm64/package.sh
./scripts/fedora-arm64/deploy.sh --ip <DEVICE_IP> --user <DEVICE_USER> --package target/cross/fedora-packages/penumbra-0.1.0-1.aarch64.rpm
```

Build only one application package:

```bash
./scripts/fedora-arm64/build.sh -p penumbra-messaging
./scripts/fedora-arm64/package.sh -p penumbra-messaging
./scripts/fedora-arm64/deploy.sh --ip <DEVICE_IP> --user <DEVICE_USER> --package target/cross/fedora-packages/penumbra-messaging-0.1.0-1.aarch64.rpm
```
