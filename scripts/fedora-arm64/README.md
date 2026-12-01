# Fedora ARM64 Scripts

Cross-compile Penumbra on an x86_64 Fedora host and deploy it to a Fedora ARM64 device (`aarch64`) over SSH.

For AI/LLM agents, follow [`LLM_DEPLOY.md`](LLM_DEPLOY.md). It defines build, deployment, TTY, and password-handling procedures.

## Scripts

| Script | Purpose |
| --- | --- |
| `bootstrap-sysroot.sh` | Builds a glibc aarch64 sysroot from Fedora RPM packages without root. |
| `build.sh` | Cross-compiles the release binaries for `aarch64-unknown-linux-gnu`. |
| `deploy.sh` | Installs the binaries on the device, configures the greeter login, and checks status or logs. |
| `package.sh` | Builds a full or single-binary ARM64 `.rpm` package. |

## Requirements

- Host: `cargo`, `aarch64-linux-gnu-gcc`, `aarch64-linux-gnu-ar`, `pkg-config`, `readelf`, `dnf`, `rpm2cpio`, `cpio`.
- Rust target: `aarch64-unknown-linux-gnu`.
- Device: Fedora ARM64 reachable over SSH, with a user that has `sudo`.

Install the host tools with:

```bash
sudo dnf install -y gcc-aarch64-linux-gnu pkgconf-pkg-config binutils dnf-plugins-core rpm cpio
```

## Workflow

1. Create the sysroot (one time):

   ```bash
   ./scripts/fedora-arm64/bootstrap-sysroot.sh
   ```

   The sysroot is written to `~/.cache/penumbra/fedora-arm64-sysroot`. Set `PENUMBRA_FEDORA_ARM64_SYSROOT` or `FEDORA_RELEASEVER` to customize.

2. Cross-compile:

   ```bash
   ./scripts/fedora-arm64/build.sh
   ```

   Binaries are written to `target/cross/aarch64-unknown-linux-gnu/release`.

3. Deploy to the device:

   ```bash
   ./scripts/fedora-arm64/deploy.sh --ip 192.168.1.150 --user fedora
   ```

   The `deploy.sh` script will:

   - Copy the binaries to the device.
   - Optionally run `build.sh` on the device for a native build.
   - Configure the display manager for the greeter login.
   - Restart the display manager or prompt for a manual restart.

   **Note:** The device must be running a compatible version of Fedora ARM64, and the user must have `sudo` privileges.

## deploy.sh Options

| Option | Description |
| --- | --- |
| `--build`, `-b` | Run `build.sh` before deploying. |
| `--no-build`, `--deploy-only` | Deploy existing binaries (default). |
| `--no-restart`, `--skip-restart` | Install without restarting the display manager. |
| `--status` | Check the device and running Penumbra processes, then exit. |
| `--logs` | Show recent session logs on the device, then exit. |
| `--ip <ADDRESS>` | Device address (or set `DEVICE_IP`). |
| `--user <USER>` | SSH user (or set `DEVICE_USER`). |
| `--port <PORT>` | SSH port (or set `DEVICE_PORT`, default `22`). |

## Guides

| Guide | Description |
| --- | --- |
| `LLM_DEPLOY.md` | Step-by-step instructions for coding agents, including interactive password rules. |
| `AGENTS.md` | Short always-on agent instructions for this directory. |

## Package Workflow

To deploy an existing `.rpm` package instead of direct binaries, use the `--package` option with `deploy.sh`:

```bash
./scripts/fedora-arm64/build.sh
./scripts/fedora-arm64/package.sh
./scripts/fedora-arm64/deploy.sh --ip <DEVICE_IP> --user <DEVICE_USER> --package target/cross/fedora-packages/penumbra-0.1.0-1.aarch64.rpm
```

For a single application, specify the package name with the `-p` option:

```bash
./scripts/fedora-arm64/build.sh -p penumbra-messaging
./scripts/fedora-arm64/package.sh -p penumbra-messaging
```
