# Penumbra Native Applications

Penumbra ships a suite of native Rust + Slint applications designed for both touch (`412x915` mobile canvas) and desktop/convergence windows. Every app binds to real Linux subsystems (D-Bus, PipeWire, Matrix, ModemManager/telephony, XDG) with zero UI mocking.

---

## 1. Messaging (`crates/penumbra-messaging`)

A multi-protocol messaging client supporting **Matrix** (with end-to-end encryption via `vodozemac` / `matrix-sdk`) and **Mattermost**.

- **Matrix & Mattermost Support:** Room/channel lists, unread badges, typing indicators, read receipts, and message grouping.
- **Rich Chat UX:** Replies, threads, emoji reactions, message editing/deletion, and file/media attachments.
- **Media Viewer:** Dedicated in-app photo and video viewer when tapping media in chat.
- **Emoji Picker:** Categorized bundled color emoji picker (`res/emoji/`) integrated below the message composer.
- **Voice & Video Calls:** Matrix VoIP call signaling and live media integration.

---

## 2. Settings (`crates/penumbra-settings`)

A Material 3 Expressive settings application with instant search and single-instance D-Bus activation:

- **Network & Internet:** Wi-Fi scanning/connection via `NetworkManager`, cellular status, and VPN/airplane mode.
- **Connected Devices:** Bluetooth discovery, pairing, and connection management.
- **Display & Convergence:** Dark theme, display scaling, screen rotation (`Auto-rotate` / manual orientation), external monitor arrangement, and notch/display configuration.
- **Connected Devices:** Bluetooth discovery, pairing, Car Projection (`penumbra-auto-shell`), and Wireless Displays (`penumbra-cast`).
- **Wallpaper & Style:** Wallpaper browser and dynamic Monet tonal palette generation.
- **Security & Privacy:** Lockscreen mode (Swipe, PIN, Password, Fingerprint).
- **Virtual Keyboard:** Switching between `penumbra-keyboard` and external Wayland keyboards (`squeekboard`, `wvkbd`).

---

## 3. Calls (`crates/penumbra-calls`) & Contacts (`crates/penumbra-contacts`)

- **`penumbra-calls`:** Touch-first dialer keypad, active call screen (mute, speaker, keypad, hangup), and call history.
- **`penumbra-contacts`:** Native contact list, search, and contact detail/editing views shared with calls and messaging.

---

## 4. Clock (`crates/penumbra-clock`)

- World clock, recurring alarms, countdown timers, and stopwatch in a compact M3E tabbed layout.

---

## 5. System Frontends (`penumbra-greeter` & `penumbra-keyboard`)

- **`penumbra-greeter`:** `greetd`-compatible mobile display manager login frontend with automatic timezone detection.
- **`penumbra-keyboard`:** Wayland layer-shell virtual keyboard (`zwp_input_method_v2` + `virtual-keyboard-v1` over `/dev/uinput`) with multi-layout support.

---

## 6. Car Projection & Wireless Casting (`crates/penumbra-auto-shell` & `crates/penumbra-cast`)

- **`penumbra-cast`:** Wireless display casting and automotive projection protocol backend.
- **`penumbra-auto-shell`:** Automotive / car projection shell UI synced with system Monet light/dark theming and localized across `de`, `es`, `fr`, `it`, and `ro`.
