# Running Penumbra on x86_64 Laptops & Desktops (Convergence Mode)

Penumbra is built as an **asymmetric multi-output Wayland desktop environment**. While its primary form factor is a mobile shell (`412x915` logical canvas), the compositor (`penumbra-comp`) and desktop shell (`penumbra-desktop-shell`) run natively on **x86_64 laptops and desktops**—either nested inside an existing Wayland/X11 session or directly on hardware via DRM/KMS (`--native --features native-drm`).

---

## 1. Architecture on Desktop & Laptop

| Component | Role on x86_64 Desktop / Laptop |
|---|---|
| `penumbra-comp` | Smithay Wayland compositor (`xdg-shell`, `wlr-layer-shell`, `zwp_linux_dmabuf_v1`, `xdg-decoration`). Enforces floating/tiling desktop policies on desktop outputs. |
| `penumbra-desktop-shell` | Desktop chrome via `wlr-layer-shell`: top panel (workspaces, clock, system telemetry, launcher trigger), bottom dock, and desktop app launcher. |
| `penumbra-services` | Connects to UPower (laptop battery), NetworkManager (Wi-Fi/Ethernet), PipeWire/WirePlumber, and MPRIS media players. |
| `penumbra-settings` | Full settings UI including multi-display layout, scale, and dark/Monet theming. |

---

## 2. Building on x86_64

Install the system dependencies listed in [README.md](../README.md#requirements), then build the workspace:

```bash
cargo build --release --workspace
```

For native hardware DRM/KMS + `libseat` + `libinput` support on a TTY (outside an existing desktop session), build `penumbra-comp` with `native-drm`:

```bash
cargo build --release -p penumbra-comp --features native-drm
```

---

## 3. Running Nested on an Existing Desktop (Recommended for Testing)

Launch `penumbra-comp` in nested convergence mode (opens a window hosting the compositor):

```bash
cargo run --release -p penumbra-comp -- --nested --convergence --socket wayland-penumbra-0
```

In a second terminal, launch the desktop shell and any Penumbra or third-party Wayland apps against `wayland-penumbra-0`:

```bash
export WAYLAND_DISPLAY=wayland-penumbra-0

# Start the desktop shell (panel, dock, launcher)
cargo run --release -p penumbra-desktop-shell -- --output external &

# Launch apps (e.g. Settings, Messaging, or any Wayland app)
cargo run --release -p penumbra-settings &
cargo run --release -p penumbra-messaging &
```

---

## 4. Running Natively on a Laptop TTY (DRM/KMS)

Ensure `seatd` or `systemd-logind` is active and your user is in the `video` and `input` groups, then from a TTY run:

```bash
penumbra-comp --native --convergence --socket wayland-penumbra-0
```

Once the Wayland socket is ready, start `penumbra-desktop-shell`:

```bash
WAYLAND_DISPLAY=wayland-penumbra-0 penumbra-desktop-shell --output external
```

> **Note on Laptop vs. Phone Convergence:**
> - On a **phone + external monitor**, Output A runs `penumbra-shell` / `penumbra-homescreen` (`412x915`) and Output B runs `penumbra-desktop-shell`. Unplugging the external monitor migrates desktop windows safely onto the phone overview stack.
> - On a **laptop**, `--convergence` activates the desktop policy immediately so `penumbra-desktop-shell` hosts the panel, dock, launcher, and 4 virtual workspaces with server-side window decorations (`xdg-decoration`).

---

## 5. GPU Acceleration & Fallback

- Both `penumbra-desktop-shell` (`layer-shell-slint`) and standalone Slint apps use **GPU `FemtoVGRenderer` over Wayland EGL** when `/dev/dri/renderD128` or `/dev/dri/card0` is present, backed by `zwp_linux_dmabuf_v1` in `penumbra-comp`.
- Set `PENUMBRA_FORCE_SOFTWARE=1` (or `SLINT_BACKEND=software`) to force the CPU `SoftwareRenderer` fallback for VMs or headless testing.

---

## Related Documentation

- [Convergence Architecture](convergence/01_architecture.md)
- [Hotplug & Window Migration](convergence/02_hotplug_lifecycle.md)
- [Desktop Shell Design](convergence/03_desktop_shell.md)
- [Display Settings](convergence/04_display_settings.md)
