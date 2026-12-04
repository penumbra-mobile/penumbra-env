# penumbra-auto-shell

Automotive projection shell and protocol host for **Penumbra OS** (Android Auto, Apple CarPlay, Miracast, and Baidu CarLife).

## Current Status

- **Stage:** Core protocol scaffolding, framing, session/focus state machines, and async USB/Wireless transport layers implemented.
- **Tests:** `cargo test -p penumbra-auto-shell` passes (`3 passed; 0 failed` in `src/lib.rs`).
- **Local Test Receiver:** `openauto` (`autoapp`) is built at `third_party/automotive_casting/openauto/build/bin/autoapp` for wired USB (AOA2) and wireless TCP (`5277`) testing.

---

## What Is Implemented

### Core & Stream (`src/`)
- **Protocol Registry & Traits** ([`src/protocol/mod.rs`](src/protocol/mod.rs)): `ProtocolKind`, `TransportKind`, `SessionState`, `HeadunitCapabilities`, `HeadunitInput`, `ProjectionProtocol`.
- **Video, Audio & Focus/ACK Pacing** ([`src/stream/`](src/stream/mod.rs)):
  - [`video.rs`](src/stream/video.rs): `VideoCodec` (`H264`, `H265`), `VideoStreamConfig`.
  - [`audio.rs`](src/stream/audio.rs): `AudioChannelKind` (`Media`, `Guidance`, `System`, `Telephony`, `Microphone`), `AudioCodec` (`Pcm16`, `AacLc`), `AudioStreamConfig`.
  - [`focus.rs`](src/stream/focus.rs): `FocusController` (`VideoFocusState`, `AudioFocusState`, immediate IDR keyframe trigger on focus recovery, ACK-window frame pacing).
- **Slint Automotive UI** ([`ui/`](ui/auto_shell.slint)): `auto_shell.slint`, `dashboard.slint`, `dock.slint`, `theme.slint`.

### Android Auto (`src/protocol/android_auto/`)
- [`framing.rs`](src/protocol/android_auto/framing.rs): `AapFrame` wire encoder/decoder with `FrameFlags` and fragmented `total_length` support + round-trip unit tests.
- [`session.rs`](src/protocol/android_auto/session.rs): `AapSession` state machine (`Idle` → `VersionExchange` → `TlsHandshake` → `ServiceDiscovery` → `Active`) and `TlsIdentityConfig` (`SelfSigned` vs `Custom` Google-signed cert/key).
- [`usb.rs`](src/protocol/android_auto/usb.rs): `UsbGadgetConfig` (ConfigFS/FunctionFS `/dev/ffs-aap`, AOA2 VID/PIDs) and `AoaUsbTransport` (`open`, `read_frame`, `write_frame`).
- [`wireless.rs`](src/protocol/android_auto/wireless.rs): `WppHandoverInfo`, `AapTcpTransport` (`connect`, `accept_one`, `read_frame`, `write_frame` on TCP `5277`), and `probe_local_endpoint`.

### Apple CarPlay (`src/protocol/carplay/`)
- [`auth.rs`](src/protocol/carplay/auth.rs): `AccessoryKeyKind` (`LegacyRsa`, `EcdsaP256`) and `AccessoryPin` for persisting paired headunit certificates.
- [`usb.rs`](src/protocol/carplay/usb.rs): `CarPlayUsbTransport` (`open`, `read_packet`, `write_packet` over `/dev/ffs-iap2`).
- [`wireless.rs`](src/protocol/carplay/wireless.rs): `CarPlayWifiHandover`, `CarPlayWirelessTransport` (AirPlay port `7000`), and `probe_airplay_endpoint`.

### Miracast & Baidu CarLife
- [`src/protocol/miracast/`](src/protocol/miracast/mod.rs) and [`src/protocol/carlife/`](src/protocol/carlife/mod.rs): Protocol & transport stubs ready for implementation.

---

## Roadmap

1. **TLS Handshake & Protobuf Messages (Android Auto):** Wire `rustls`/`openssl` into `AapTcpTransport` / `AoaUsbTransport` and add AAP protobuf control/service-discovery messages.
2. **End-to-End OpenAuto Loopback Test:** Connect `penumbra-auto-shell` to `openauto` (`127.0.0.1:5277`) with a test H.264 stream and verify touch input back-channel.
3. **Bluetooth Handover & Local Wi-Fi:** Integrate BlueZ (WPP for Android Auto, iAP2 for CarPlay) and NetworkManager local-only Wi-Fi association.
4. **H.264 Capture & PipeWire Audio:** Connect Wayland/compositor screen capture (respecting `FocusController::take_needs_idr`) and PipeWire audio/mic routing.
5. **systemd & USB Gadget Integration:** Ship `systemd` unit files (system service for ConfigFS + FunctionFS `/dev/ffs-aap` / `/dev/ffs-iap2` gadget setup, and user/system service for `penumbra-auto-shell`).

---

## Blockers & Known Gaps

- **Google-Signed TLS Certificate:** OpenAuto and some headunits accept self-signed certificates, but Google DHU 2.0 and newer OEMs (e.g., Kia EV6) reject self-signed certs after the handshake and require a Google-signed cert/key pair via `TlsIdentityConfig::Custom`.
- **CarPlay MFi / FairPlay & iAP2:** Live CarPlay sessions require iAP2 session negotiation, AirPlay RTSP/HTTP handlers, and accessory certificate pinning.
- **USB Gadget Privileges:** Linux ConfigFS/FunctionFS gadget creation requires root privileges (best handled by a `systemd` oneshot unit at boot) and a UDC-capable kernel/device.
- **Live Media & Input Wiring:** H.264 encoder pipeline, PipeWire audio/mic channels, and `/dev/uinput` (or compositor IPC) input injection are not yet connected to the transports.
