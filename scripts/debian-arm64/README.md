# Debian / Mobian ARM64 Scripts

Cross-compile Penumbra on an x86_64 Debian/Ubuntu host and deploy it to a Debian/Mobian ARM64 device (`aarch64`) over SSH.

For AI/LLM agents, follow [`LLM_DEPLOY.md`](LLM_DEPLOY.md). It defines build, deployment, TTY, and password-handling procedures.

## Scripts

| Script | Purpose |
| --- | --- |
| `bootstrap-sysroot.sh` | Builds a glibc arm64 sysroot from Debian packages without root. |
| `build.sh` | Cross-compiles the release binaries for `aarch64-unknown-linux-gnu`. |
| `deploy.sh` | Installs the binaries on the device, configures the greeter login, and checks status or logs. |
| `package.sh` | Builds a full or single-binary ARM64 `.deb` package. |

## Requirements

- Host: `cargo`, `aarch64-linux-gnu-gcc`, `aarch64-linux-gnu-ar`, `pkg-config`, `readelf`, `apt-get`, `dpkg-deb`.
- Rust target: `aarch64-unknown-linux-gnu`.
- Device: Debian / Mobian ARM64 reachable over SSH, with a user that has `sudo`.

Install the host tools with:

```bash
sudo apt update
sudo apt install -y gcc-aarch64-linux-gnu pkg-config binutils apt dpkg
```

## Workflow

1. Create the sysroot (one time):

   ```bash
   ./scripts/debian-arm64/bootstrap-sysroot.sh
   ```

   The sysroot is written to `~/.cache/penumbra/debian-arm64-sysroot`. Set `PENUMBRA_DEBIAN_ARM64_SYSROOT`, `DEBIAN_SUITE`, or `DEBIAN_MIRROR` to customize.

2. Cross-compile:

   ```bash
   ./scripts/debian-arm64/build.sh
   ```

   Binaries are written to `target/cross/aarch64-unknown-linux-gnu/release`.

3. Deploy to the device:

   ```bash
   ./scripts/debian-arm64/deploy.sh --ip 192.168.1.150 --user mobian
   ```

   The device installation behavior is as follows:

   - If the Penumbra greeter is not installed, it will be installed and enabled for the user.
   - If the user is not in the `video` group, they will be added to it.
   - The display manager will be restarted to apply the changes.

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

| Guide | Purpose |
| --- | --- |
| `LLM_DEPLOY.md` | Step-by-step instructions for coding agents, including interactive password rules. |
| `AGENTS.md` | Short always-on agent instructions for this directory. |

## Package Workflow

To deploy an existing `.deb` package instead of direct binaries, use the `--package <DEB>` option with `deploy.sh`.

Package workflow:

```bash
./scripts/debian-arm64/build.sh
./scripts/debian-arm64/package.sh
./scripts/debian-arm64/deploy.sh --ip <DEVICE_IP> --user <DEVICE_USER> --package target/cross/debian-packages/penumbra_0.1.0-1_arm64.deb
```

Single application:

```bash
./scripts/debian-arm64/build.sh -p penumbra-messaging
./scripts/debian-arm64/package.sh -p penumbra-messaging
```
