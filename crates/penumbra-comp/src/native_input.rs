//! Input routing for the native DRM backend.
//!
//! libinput reports absolute touch and pointer positions in physical panel
//! pixels. They are mapped onto the logical phone canvas and delivered through
//! the seat's pointer and keyboard. Touch is emulated with a single pointer: the first finger
//! drives motion and `BTN_LEFT`, which is what layer-shell and xdg clients expect.
//!
//! Android system-wide lateral edge swipes (left/right screen edges) trigger Back navigation.
//! Hardware Power button toggles screen blanking on short press and opens the Power Dialog on hold.
//! Hardware Volume Up / Down buttons adjust system audio volume via `pactl`.

use smithay::{
    backend::{
        input::{
            AbsolutePositionEvent, Axis, ButtonState, InputEvent, KeyState, KeyboardKeyEvent,
            Keycode, PointerAxisEvent, PointerButtonEvent, PointerMotionEvent, TouchEvent, TouchSlot,
        },
        libinput::LibinputInputBackend,
    },
    input::{
        keyboard::FilterResult,
        pointer::{AxisFrame, ButtonEvent, MotionEvent, PointerHandle},
        touch::{DownEvent, MotionEvent as TouchMotionEvent, TouchHandle, UpEvent},
    },
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{Logical, Point, Serial},
};

use crate::{
    phone::{card_transform_for_size, NAV_BAR_H, OVERVIEW_SCALE, STATUS_BAR_H, PhoneMode},
    server::PenumbraServerState,
};

/// Linux hardware key codes (both raw evdev and Smithay/XKB scancodes).
const KEY_POWER_RAW: u32 = 116;
const KEY_POWER_XKB: u32 = 124;
const KEY_VOLUMEUP_RAW: u32 = 115;
const KEY_VOLUMEUP_XKB: u32 = 123;
const KEY_VOLUMEDOWN_RAW: u32 = 114;
const KEY_VOLUMEDOWN_XKB: u32 = 122;
const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const LONG_PRESS_MS: u64 = 500;
const LONG_PRESS_SLOP_PX: f64 = 12.0;
const DOUBLE_TAP_SELECT_MS: u64 = 350;
const DOUBLE_TAP_SELECT_SLOP_PX: f64 = 36.0;
const TEXT_SELECT_DRAG_THRESHOLD_PX: f64 = 8.0;

/// Focus target and origin for a pointer position.
type Focus = Option<(WlSurface, Point<f64, Logical>)>;

/// Tracks a single-finger tap-and-hold to synthesize a right-click context menu.
struct LongPressState {
    slot: i32,
    start_pos: Point<f64, Logical>,
    started_at: std::time::Instant,
    focus: Focus,
    triggered: bool,
}

/// Tracks a double-tap-and-drag gesture to synthesize `BTN_LEFT` text selection.
struct TextSelectDrag {
    slot: i32,
    start_pos: Point<f64, Logical>,
    focus: Focus,
    active: bool,
}

/// The finger currently driving touch on a surface.
#[derive(Clone)]
struct TouchContact {
    /// Surface that received the touch-down; motion stays with it until release.
    focus: Focus,
}

/// Tracks a potential Android lateral back swipe from screen edges.
struct EdgeBackGesture {
    slot: i32,
    start_pos: Point<f64, Logical>,
    from_left: bool,
    triggered: bool,
}

/// Tracks a touch gesture driving navigation (bottom nav bar or Overview switcher).
pub(crate) struct NavTouchTracker {
    pub slot: i32,
    pub start_pos: Point<f64, Logical>,
    pub start_mode: PhoneMode,
    pub start_scroll: f64,
    pub grabbed_card: Option<usize>,
    pub is_vertical_dismiss: bool,
    pub is_horizontal_scrub: bool,
    pub is_horizontal_quickswitch: bool,
    pub is_vertical_nav: bool,
    pub tracker: penumbra_gestures::VelocityTracker,
}

/// Tracks a touch gesture pulling down the Quick Settings and Notification shade from the top status bar.
pub(crate) struct ShadeTouchTracker {
    pub slot: i32,
    pub start_pos: Point<f64, Logical>,
    pub tracker: penumbra_gestures::VelocityTracker,
    pub is_dragging: bool,
    pub is_qs: bool,
}

/// Input bookkeeping for the native panel.
pub(crate) struct InputState {
    pointer: PointerHandle<PenumbraServerState>,
    touch_handle: TouchHandle<PenumbraServerState>,
    /// Panel size in physical pixels.
    panel: (i32, i32),
    serial: u32,
    started: std::time::Instant,
    touches: std::collections::HashMap<i32, TouchContact>,
    edge_gesture: Option<EdgeBackGesture>,
    long_press: Option<LongPressState>,
    text_select_drag: Option<TextSelectDrag>,
    popup_pointer_slot: Option<(i32, Focus)>,
    last_app_tap: Option<(std::time::Instant, Point<f64, Logical>)>,
    pub nav_tracker: Option<NavTouchTracker>,
    pub shade_tracker: Option<ShadeTouchTracker>,
    pub power_press_time: Option<std::time::Instant>,
    pub power_dialog_triggered: bool,
    pub volume_up_pressed: bool,
    pub volume_down_pressed: bool,
    pub volume_hold_start: Option<std::time::Instant>,
    pub volume_last_repeat: Option<std::time::Instant>,
    pub last_tap_time: Option<std::time::Instant>,
    pub last_tap_pos: Option<Point<f64, Logical>>,
}

impl InputState {
    pub(crate) fn has_pending_long_press(&self) -> bool {
        self.long_press.as_ref().is_some_and(|lp| !lp.triggered)
    }

    pub(crate) fn new(
        pointer: PointerHandle<PenumbraServerState>,
        touch_handle: TouchHandle<PenumbraServerState>,
        panel: (i32, i32),
    ) -> Self {
        Self {
            pointer,
            touch_handle,
            panel,
            serial: 0,
            started: std::time::Instant::now(),
            touches: std::collections::HashMap::new(),
            edge_gesture: None,
            long_press: None,
            text_select_drag: None,
            popup_pointer_slot: None,
            last_app_tap: None,
            nav_tracker: None,
            shade_tracker: None,
            power_press_time: None,
            power_dialog_triggered: false,
            volume_up_pressed: false,
            volume_down_pressed: false,
            volume_hold_start: None,
            volume_last_repeat: None,
            last_tap_time: None,
            last_tap_pos: None,
        }
    }

    pub fn next_serial(&mut self) -> Serial {
        self.serial = self.serial.wrapping_add(1);
        self.serial.into()
    }

    pub fn time(&self) -> u32 {
        self.started.elapsed().as_millis() as u32
    }

    /// Maps a physical panel pixel onto the logical canvas, accounting for output rotation and clamped to its bounds.
    fn panel_point_for(&self, server: &PenumbraServerState, x: f64, y: f64) -> Point<f64, Logical> {
        let transform = server.output_a.current_transform();
        let (pw, ph) = self.panel;
        let phys_pt = transform.invert().transform_point_in(
            Point::<f64, smithay::utils::Physical>::from((x, y)),
            &smithay::utils::Size::from((pw as f64, ph as f64)),
        );
        let t_size = transform.transform_size(smithay::utils::Size::<i32, smithay::utils::Physical>::from((pw, ph)));
        let (lw, lh) = server.phone_logical_size;
        let canvas = crate::native::Canvas::new(
            (t_size.w.max(1) as u32, t_size.h.max(1) as u32),
            (lw.max(1) as u32, lh.max(1) as u32),
        );
        let (lx, ly) = canvas.to_logical(phys_pt.x, phys_pt.y);
        (
            lx.clamp(0.0, (lw - 1).max(0) as f64),
            ly.clamp(0.0, (lh - 1).max(0) as f64),
        )
            .into()
    }
}

/// Forwards a single tap (down + up + frame) to the surface under `pos`.
fn forward_tap(
    server: &mut PenumbraServerState,
    input: &mut InputState,
    touch_slot: smithay::backend::input::TouchSlot,
    pos: Point<f64, Logical>,
) {
    let focus = server.phone_focus_under(pos);
    if focus.is_none() {
        return;
    }
    let serial_down = input.next_serial();
    let time = input.time();
    input.touch_handle.down(
        server,
        focus,
        &DownEvent {
            slot: touch_slot,
            location: pos,
            serial: serial_down,
            time,
        },
    );
    input.touch_handle.frame(server);
    let serial_up = input.next_serial();
    input.touch_handle.up(
        server,
        &UpEvent {
            slot: touch_slot,
            serial: serial_up,
            time: input.time(),
        },
    );
    input.touch_handle.frame(server);
}

fn clamp_pointer_motion(
    server: &PenumbraServerState,
    x: f64,
    y: f64,
) -> Point<f64, Logical> {
    let bounds = server.global_layout_bounds();
    let max_x = (bounds.loc.x + bounds.size.w - 1) as f64;
    let max_y = (bounds.loc.y + bounds.size.h - 1) as f64;
    (
        x.clamp(bounds.loc.x as f64, max_x),
        y.clamp(bounds.loc.y as f64, max_y),
    )
        .into()
}

/// Moves the seat pointer to `pos`, delivering the motion to `focus`.
fn send_motion(
    server: &mut PenumbraServerState,
    input: &mut InputState,
    pos: Point<f64, Logical>,
    focus: Focus,
) {
    server.pointer_location = pos;
    let event = MotionEvent {
        location: pos,
        serial: input.next_serial(),
        time: input.time(),
    };
    input.pointer.motion(server, focus, &event);
    input.pointer.frame(server);
}

fn send_button(
    server: &mut PenumbraServerState,
    input: &mut InputState,
    button: u32,
    state: ButtonState,
) {
    let event = ButtonEvent {
        button,
        state,
        serial: input.next_serial(),
        time: input.time(),
    };
    input.pointer.button(server, &event);
    input.pointer.frame(server);
}

/// Hover or mouse motion: focus follows the position under the pointer across all displays.
fn hover(server: &mut PenumbraServerState, input: &mut InputState, pos: Point<f64, Logical>) {
    let focus = server.focus_under(pos);
    send_motion(server, input, pos, focus);
}

/// Releases the touch slot when the tracked finger lifts or is cancelled.
fn end_touch(server: &mut PenumbraServerState, input: &mut InputState, slot: i32) {
    if let Some(_contact) = input.touches.remove(&slot) {
        let serial = input.next_serial();
        let up_event = UpEvent {
            slot: TouchSlot::from(if slot >= 0 { Some(slot as u32) } else { None }),
            serial,
            time: input.time(),
        };
        input.touch_handle.up(server, &up_event);
        input.touch_handle.frame(server);
    }
}

fn handle_keyboard(
    server: &mut PenumbraServerState,
    input: &mut InputState,
    keycode: Keycode,
    state: KeyState,
) {
    let key: u32 = keycode.into();
    tracing::debug!(key, ?state, "Hardware key event");
    match key {
        KEY_POWER_RAW | KEY_POWER_XKB => match state {
            KeyState::Pressed => {
                input.power_press_time = Some(std::time::Instant::now());
                input.power_dialog_triggered = false;
                if input.volume_down_pressed {
                    tracing::info!("Power + Volume Down -> Capturing mobile screenshot");
                    input.power_dialog_triggered = true;
                    server.pending_phone_screenshot = true;
                }
            }
            KeyState::Released => {
                if let Some(start) = input.power_press_time.take() {
                    let elapsed = start.elapsed();
                    if input.power_dialog_triggered {
                        // Already handled by hold detector
                    } else if elapsed >= std::time::Duration::from_millis(500) {
                        tracing::info!(
                            elapsed_ms = elapsed.as_millis(),
                            "Power button long-press -> Power Dialog"
                        );
                        server.show_power_dialog();
                    } else {
                        tracing::info!(
                            elapsed_ms = elapsed.as_millis(),
                            "Power button short-press -> Toggle Screen Blanking"
                        );
                        server.toggle_screen_blanking();
                        input.touches.clear();
                        input.nav_tracker = None;
                        input.shade_tracker = None;
                        input.edge_gesture = None;
                    }
                }
            }
        },
        KEY_VOLUMEUP_RAW | KEY_VOLUMEUP_XKB => {
            if state == KeyState::Pressed {
                if !input.volume_up_pressed {
                    input.volume_up_pressed = true;
                    input.volume_hold_start = Some(std::time::Instant::now());
                    input.volume_last_repeat = None;
                    tracing::info!("Hardware Volume Up button pressed (+5%)");
                    server.adjust_volume(0.05);
                }
            } else {
                input.volume_up_pressed = false;
                if !input.volume_down_pressed {
                    input.volume_hold_start = None;
                    input.volume_last_repeat = None;
                }
            }
        }
        KEY_VOLUMEDOWN_RAW | KEY_VOLUMEDOWN_XKB => {
            if state == KeyState::Pressed {
                if !input.volume_down_pressed {
                    input.volume_down_pressed = true;
                    input.volume_hold_start = Some(std::time::Instant::now());
                    input.volume_last_repeat = None;
                    if input.power_press_time.is_some() {
                        tracing::info!("Power + Volume Down -> Capturing mobile screenshot");
                        input.power_dialog_triggered = true;
                        server.pending_phone_screenshot = true;
                    } else {
                        tracing::info!("Hardware Volume Down button pressed (-5%)");
                        server.adjust_volume(-0.05);
                    }
                }
            } else {
                input.volume_down_pressed = false;
                if !input.volume_up_pressed {
                    input.volume_hold_start = None;
                    input.volume_last_repeat = None;
                }
            }
        }
        _ => {
            if let Some(keyboard) = server.seat.get_keyboard() {
                let serial = input.next_serial();
                let time = input.time();
                let mut action: Option<&'static str> = None;
                keyboard.input::<(), _>(
                    server,
                    keycode,
                    state,
                    serial,
                    time,
                    |_server, modifiers, handle| {
                        if state == KeyState::Pressed {
                            let sym = handle.modified_sym().raw();
                            // Super (Logo) + Q or Alt + F4 -> Close focused desktop window
                            if (modifiers.logo && (sym == b'q' as u32 || sym == b'Q' as u32))
                                || (modifiers.alt && sym == 0xffc1)
                            {
                                action = Some("close");
                                return FilterResult::Intercept(());
                            }
                            // Super + F / Super + M -> Toggle maximize
                            if modifiers.logo
                                && matches!(sym as u8, b'f' | b'F' | b'm' | b'M')
                            {
                                action = Some("maximize");
                                return FilterResult::Intercept(());
                            }
                            // Super + 1..4 -> Switch desktop workspace
                            if modifiers.logo && (b'1' as u32..=b'4' as u32).contains(&sym) {
                                action = match sym as u8 {
                                    b'1' => Some("ws1"),
                                    b'2' => Some("ws2"),
                                    b'3' => Some("ws3"),
                                    _ => Some("ws4"),
                                };
                                return FilterResult::Intercept(());
                            }
                            // Alt + Tab -> Cycle desktop window
                            if modifiers.alt && sym == 0xff09 {
                                action = Some("cycle");
                                return FilterResult::Intercept(());
                            }
                            // PrintScreen -> Capture screenshot (desktop if external output active, else mobile)
                            if sym == 0xff61 {
                                action = Some("screenshot");
                                return FilterResult::Intercept(());
                            }
                            // Super_L / Super_R alone -> Toggle COSMIC Launcher
                            if sym == 0xffeb || sym == 0xffec {
                                action = Some("launcher");
                            }
                        }
                        FilterResult::Forward
                    },
                );
                if let Some(act) = action {
                    match act {
                        "close" => server.close_focused_desktop_window(),
                        "maximize" => server.toggle_maximize_focused_desktop_window(),
                        "ws1" => server.switch_desktop_workspace(1),
                        "ws2" => server.switch_desktop_workspace(2),
                        "ws3" => server.switch_desktop_workspace(3),
                        "ws4" => server.switch_desktop_workspace(4),
                        "cycle" => server.cycle_desktop_window(),
                        "screenshot" => {
                            if !server.external_outputs.is_empty() {
                                tracing::info!("PrintScreen -> Capturing desktop screenshot");
                                server.pending_desktop_screenshot = true;
                            } else {
                                tracing::info!("PrintScreen -> Capturing mobile screenshot");
                                server.pending_phone_screenshot = true;
                            }
                        }
                        "launcher" if server.is_convergence_active => {
                            let _ = crate::phone::write_atomic(
                                &crate::phone::runtime_path("penumbra-launcher-toggle"),
                                "toggle",
                            );
                        }
                        _ => {}
                    }
                }
            }
        }
    }
}

/// Routes one libinput event into the phone compositor.
pub(crate) fn handle(
    server: &mut PenumbraServerState,
    input: &mut InputState,
    event: InputEvent<LibinputInputBackend>,
) {
    if !server.screen_blanked && !matches!(event, InputEvent::DeviceAdded { .. } | InputEvent::DeviceRemoved { .. }) {
        server.primary_dirty = true;
        if !server.external_outputs.is_empty() {
            server.external_dirty = true;
        }
    }
    match event {
        InputEvent::PointerMotion { event } => {
            if server.screen_blanked {
                return;
            }
            let delta = event.delta();
            let pos = clamp_pointer_motion(
                server,
                server.pointer_location.x + delta.x,
                server.pointer_location.y + delta.y,
            );
            if server.window_resize.is_some() {
                server.handle_window_resize_motion(pos);
            } else if let Some(drag) = server.window_drag.clone() {
                let dx = (pos.x - drag.initial_pointer_loc.x).round() as i32;
                let dy = (pos.y - drag.initial_pointer_loc.y).round() as i32;
                let target_loc = (drag.initial_window_loc.x + dx, drag.initial_window_loc.y + dy);
                server.handle_window_drag_motion(&drag.window, target_loc);
            }
            hover(server, input, pos);
        }
        InputEvent::PointerMotionAbsolute { event } => {
            if server.screen_blanked {
                return;
            }
            let (width, height) = input.panel;
            let pos = input.panel_point_for(
                server,
                event.x_transformed(width),
                event.y_transformed(height),
            );
            if server.window_resize.is_some() {
                server.handle_window_resize_motion(pos);
            } else if let Some(drag) = server.window_drag.clone() {
                let dx = (pos.x - drag.initial_pointer_loc.x).round() as i32;
                let dy = (pos.y - drag.initial_pointer_loc.y).round() as i32;
                let target_loc = (drag.initial_window_loc.x + dx, drag.initial_window_loc.y + dy);
                server.handle_window_drag_motion(&drag.window, target_loc);
            }
            hover(server, input, pos);
        }
        InputEvent::PointerButton { event } => {
            if server.screen_blanked {
                return;
            }
            if event.state() == ButtonState::Pressed {
                let pos = server.pointer_location;
                if pos.x >= server.phone_logical_size.0 as f64 {
                    // Check layer-shell overlays/panels first (respecting wl_surface input_region)
                    // so clicking Panel/Dock/Launcher never steals keyboard focus to a window underneath.
                    let on_top_or_overlay = server.has_desktop_top_or_overlay_at(pos);

                    if on_top_or_overlay {
                        if server.desktop_layer_allows_keyboard(pos) {
                            if let Some((surf, _)) = server.desktop_focus_under(pos) {
                                let serial = input.next_serial();
                                if let Some(keyboard) = server.seat.get_keyboard() {
                                    keyboard.set_focus(server, Some(surf), serial);
                                }
                            }
                        }
                    } else {
                        // Hit-test desktop window resize borders/corners in top-to-bottom z-order
                        let resize_hit = server
                            .space
                            .elements()
                            .rev()
                            .filter(|w| {
                                Some(*w) != server.root_shell.as_ref()
                                    && !server.is_phone_task(w)
                                    && server.is_desktop_window_visible(w)
                            })
                            .find_map(|w| {
                                let loc = server.space.element_location(w)?;
                                let geo = w.geometry();
                                let has_ssd = server.window_has_ssd(w);
                                let edges = crate::decorations::hit_test_resize_border(
                                    (loc.x + geo.loc.x, loc.y + geo.loc.y),
                                    (geo.size.w, geo.size.h),
                                    has_ssd,
                                    (pos.x, pos.y),
                                )?;
                                Some((w.clone(), edges))
                            });

                        if let Some((window, edges)) = resize_hit {
                            server.space.raise_element(&window, true);
                            if let Some(toplevel) = window.toplevel() {
                                let surf = toplevel.wl_surface().clone();
                                let serial = input.next_serial();
                                if let Some(keyboard) = server.seat.get_keyboard() {
                                    keyboard.set_focus(server, Some(surf), serial);
                                }
                            }
                            server.start_window_resize(window, edges, pos);
                            return;
                        }

                        // Hit-test COSMIC SSD titlebars in top-to-bottom z-order
                        let ssd_hit = server
                            .space
                            .elements()
                            .rev()
                            .filter(|w| {
                                server.window_has_ssd(w) && server.is_desktop_window_visible(w)
                            })
                            .find_map(|w| {
                                let loc = server.space.element_location(w)?;
                                let geo = w.geometry();
                                let action = crate::decorations::hit_test_titlebar(
                                    (loc.x + geo.loc.x, loc.y + geo.loc.y),
                                    geo.size.w,
                                    (pos.x, pos.y),
                                )?;
                                Some((w.clone(), loc, action))
                            });

                        if let Some((window, loc, action)) = ssd_hit {
                            server.space.raise_element(&window, true);
                            if let Some(toplevel) = window.toplevel() {
                                let surf = toplevel.wl_surface().clone();
                                let serial = input.next_serial();
                                if let Some(keyboard) = server.seat.get_keyboard() {
                                    keyboard.set_focus(server, Some(surf), serial);
                                }
                            }
                            match action {
                                crate::decorations::TitlebarAction::Close => {
                                    if let Some(toplevel) = window.toplevel() {
                                        toplevel.send_close();
                                    }
                                }
                                crate::decorations::TitlebarAction::Maximize => {
                                    server.toggle_maximize_window(&window);
                                }
                                crate::decorations::TitlebarAction::Minimize => {
                                    server.minimize_window(&window);
                                }
                                crate::decorations::TitlebarAction::Drag => {
                                    server.window_drag = Some(crate::server::WindowDragState {
                                        window,
                                        initial_pointer_loc: pos,
                                        initial_window_loc: (loc.x, loc.y).into(),
                                    });
                                }
                            }
                            return;
                        } else if let Some((window, surf, _)) = server.desktop_window_under(pos) {
                            server.space.raise_element(&window, true);
                            let serial = input.next_serial();
                            if let Some(keyboard) = server.seat.get_keyboard() {
                                keyboard.set_focus(server, Some(surf), serial);
                            }
                            hover(server, input, pos);
                        } else if server.desktop_layer_allows_keyboard(pos) {
                            if let Some((surf, _)) = server.desktop_focus_under(pos) {
                                let serial = input.next_serial();
                                if let Some(keyboard) = server.seat.get_keyboard() {
                                    keyboard.set_focus(server, Some(surf), serial);
                                }
                            }
                        }
                    }
                }
            } else if event.state() == ButtonState::Released {
                server.window_drag = None;
                server.finish_window_resize();
            }
            send_button(server, input, event.button_code(), event.state());
        }
        InputEvent::PointerAxis { event } => {
            if server.screen_blanked {
                return;
            }
            let horizontal = event.amount(Axis::Horizontal).unwrap_or(0.0);
            let vertical = event.amount(Axis::Vertical).unwrap_or(0.0);

            let mut frame = AxisFrame::new(input.time()).source(event.source());
            if horizontal != 0.0 {
                frame = frame.value(Axis::Horizontal, horizontal);
            }
            if vertical != 0.0 {
                frame = frame.value(Axis::Vertical, vertical);
            }
            input.pointer.axis(server, frame);
            input.pointer.frame(server);
        }
        InputEvent::TouchDown { event } => {
            let slot: i32 = event.slot().into();
            let (width, height) = input.panel;
            let pos = input.panel_point_for(
                server,
                event.x_transformed(width),
                event.y_transformed(height),
            );

            // Double-tap to wake when screen is blanked:
            if server.screen_blanked {
                let now = std::time::Instant::now();
                if let (Some(last_time), Some(last_pos)) = (input.last_tap_time, input.last_tap_pos) {
                    let elapsed = now.duration_since(last_time);
                    let dx = (pos.x - last_pos.x).abs();
                    let dy = (pos.y - last_pos.y).abs();
                    if elapsed <= std::time::Duration::from_millis(400) && dx < 50.0 && dy < 50.0 {
                        tracing::info!(elapsed_ms = elapsed.as_millis(), "Double tap to wake recognized -> unblanking screen");
                        server.toggle_screen_blanking();
                        input.last_tap_time = None;
                        input.last_tap_pos = None;
                        return;
                    }
                }
                input.last_tap_time = Some(now);
                input.last_tap_pos = Some(pos);
                return;
            }

            input.last_tap_time = None;
            input.last_tap_pos = None;

            // Navigation bar or Overview gesture tracking:
            // Intercept if touching the bottom navigation swipe area (matching navbar height exactly, y >= nav_y)
            // OR if already in Overview mode (where the entire screen is an interactive task switcher).
                    let (lw, lh) = server.phone_logical_size;
                    let nav_y = (lh - NAV_BAR_H) as f64;
                    let is_nav_zone = pos.y >= nav_y;
                    let _ = lw;
                    // Settle any pending horizontal app switch or Overview transition before starting a new gesture.
                    if is_nav_zone {
                        server.commit_pending_nav_switch();
                    }
                    if server.nav_spring.is_some()
                        && server.nav_target == Some(penumbra_gestures::NavigationTarget::Overview)
                    {
                        server.nav_spring = None;
                        server.nav_target = None;
                        server.nav_gesture_progress = 0.0;
                        server.nav_gesture_dy = 0.0;
                        server.shell_state.mode = PhoneMode::Overview;
                    }
                    let is_overview = server.shell_state.mode == PhoneMode::Overview;
                    let in_overview_zone = is_overview && pos.y >= STATUS_BAR_H as f64;
                    let osk_covers_nav = server.active_osk_height > 0
                        && pos.y >= (lh - server.active_osk_height) as f64;
                    let app_drawer_open = server.app_drawer_progress > 0.05;

                    if !server.shell_state.is_locked
                        && !server.shell_state.drawer_open
                        && !osk_covers_nav
                        && !app_drawer_open
                        && ((is_nav_zone && (!server.phone_tasks.is_empty() || server.phone_app_visible() || is_overview || server.shell_state.mode == PhoneMode::App)) || in_overview_zone)
                    {
                        if input.nav_tracker.is_none() {
                            let mut grabbed_card = None;
                            if is_overview {
                                // Immediately stop any active coasting spring on contact
                                server.overview_scroll_spring = None;
                                server.nav_spring = None;
                                server.nav_target = None;
                                server.shell_state.is_dragging = false;
                                server.shell_state.active_card_dy = 0.0;
                                server.shell_state.overview_scroll = server.overview_scroll;

                                for (index, _) in server.phone_tasks.iter().enumerate() {
                                    let (cx, cy, cw, ch, _) = card_transform_for_size(
                                        index,
                                        server.overview_scroll,
                                        server.shell_state.overview_index,
                                        0.0,
                                        server.phone_logical_size.0,
                                        server.phone_logical_size.1,
                                    );
                                    if pos.x >= cx as f64
                                        && pos.x <= (cx + cw) as f64
                                        && pos.y >= cy as f64
                                        && pos.y <= (cy + ch) as f64
                                    {
                                        grabbed_card = Some(index);
                                        break;
                                    }
                                }
                            }

                            let mut tracker = penumbra_gestures::VelocityTracker::new(0.8);
                            tracker.start(pos.x, pos.y, std::time::Duration::ZERO);
                            input.nav_tracker = Some(NavTouchTracker {
                                slot,
                                start_pos: pos,
                                start_mode: server.shell_state.mode,
                                start_scroll: if is_overview { server.shell_state.overview_scroll } else { 0.0 },
                                grabbed_card,
                                is_vertical_dismiss: false,
                                is_horizontal_scrub: false,
                                is_horizontal_quickswitch: false,
                                is_vertical_nav: false,
                                tracker,
                            });
                            if !is_overview {
                                server.nav_gesture_active = true;
                                server.nav_gesture_progress = 0.0;
                                server.nav_gesture_dy = 0.0;
                                server.nav_gesture_dx = 0.0;
                                server.nav_gesture_vy = 0.0;
                                server.nav_spring = None;
                                server.nav_target = None;
                                server.shell_state.overview_index = 0;
                                server.shell_state.overview_scroll = 0.0;
                                server.overview_scroll = 0.0;
                                server.overview_scroll_spring = None;
                            }
                            return;
                        }
                    }

            // Quick Settings shade pull-down gesture:
            // Intercept if touching the top status bar area (y <= STATUS_BAR_H + 18.0) and drawer is not already open.
            // Equal split top touch area:
            // Left half (x < PHONE_W / 2 = 206px) -> Notifications screen (is_full_qs = false)
            // Right half (x >= PHONE_W / 2 = 206px) -> Quick Settings screen (is_full_qs = true)
            let is_top_zone = pos.y <= (STATUS_BAR_H as f64 + 18.0);
            if !server.shell_state.is_locked && is_top_zone && !server.shell_state.drawer_open && input.shade_tracker.is_none() {
                let is_qs = pos.x >= (server.phone_logical_size.0 as f64) / 2.0;
                tracing::info!(x = pos.x, y = pos.y, is_qs, "Top edge shade drag started -> partition split");
                let mut tracker = penumbra_gestures::VelocityTracker::new(0.8);
                tracker.start(pos.x, pos.y, std::time::Duration::ZERO);
                server.shell_state.is_full_qs = is_qs;
                input.shade_tracker = Some(ShadeTouchTracker {
                    slot,
                    start_pos: pos,
                    tracker,
                    is_dragging: false,
                    is_qs,
                });
                return;
            }

            let focus = server.phone_focus_under(pos);
            let is_kbd_target = focus
                .as_ref()
                .and_then(|(target_surf, _)| {
                    smithay::desktop::layer_map_for_output(&server.output_a)
                        .layers()
                        .find(|l| l.wl_surface() == target_surf)
                        .map(|l| {
                            let ns = l.namespace();
                            ns.contains("keyboard")
                                || ns.contains("osk")
                                || ns.contains("squeekboard")
                                || ns.contains("phosh-osk")
                                || ns.contains("stevia")
                                || ns.contains("maliit")
                        })
                })
                .unwrap_or(false);
            let (lw_f, lh_f) = (server.phone_logical_size.0 as f64, server.phone_logical_size.1 as f64);
            let in_osk_region = server.active_osk_height > 0
                && pos.y >= (lh_f - server.active_osk_height as f64);

            // Track potential Android lateral back gesture without swallowing the initial TouchDown.
            // Taps and edge buttons/keys pass through normally; if an inward horizontal swipe
            // commits, TouchMotion cancels the client touch sequence.
            const EDGE_ZONE: f64 = 24.0;
            let is_left_edge = pos.x <= EDGE_ZONE;
            let is_right_edge = pos.x >= (lw_f - EDGE_ZONE);
            let in_vertical_zone = pos.y >= 35.0 && pos.y <= (lh_f - NAV_BAR_H as f64 - 10.0);

            if !server.shell_state.is_locked
                && !is_kbd_target
                && !in_osk_region
                && (is_left_edge || is_right_edge)
                && in_vertical_zone
                && input.edge_gesture.is_none()
            {
                input.edge_gesture = Some(EdgeBackGesture {
                    slot,
                    start_pos: pos,
                    from_left: is_left_edge,
                    triggered: false,
                });
            }

            // If tapping inside an xdg_popup (context menu / dropdown), drive it via
            // wl_pointer (hover + BTN_LEFT) without stealing wl_keyboard focus from parent.
            let is_popup_target = focus
                .as_ref()
                .is_some_and(|(s, _)| server.popups.find_popup(s).is_some());
            if is_popup_target {
                input.long_press = None;
                input.text_select_drag = None;
                input.popup_pointer_slot = Some((slot, focus.clone()));
                send_motion(server, input, pos, focus);
                let serial = input.next_serial();
                let time = input.time();
                input.pointer.button(
                    server,
                    &ButtonEvent {
                        button: BTN_LEFT,
                        state: ButtonState::Pressed,
                        serial,
                        time,
                    },
                );
                input.pointer.frame(server);
                return;
            }

            input.touches.insert(slot, TouchContact {
                focus: focus.clone(),
            });
            server.pointer_location = pos;

            if input.touches.len() == 1
                && !is_kbd_target
                && !in_osk_region
                && !server.shell_state.is_locked
                && !server.shell_state.drawer_open
                && server.shell_state.mode == PhoneMode::App
                && focus.is_some()
            {
                let now = std::time::Instant::now();
                let is_double_tap = input
                    .last_app_tap
                    .is_some_and(|(t, p)| {
                        now.duration_since(t) <= std::time::Duration::from_millis(DOUBLE_TAP_SELECT_MS)
                            && (pos.x - p.x).hypot(pos.y - p.y) <= DOUBLE_TAP_SELECT_SLOP_PX
                    });
                if is_double_tap {
                    input.last_app_tap = None;
                    input.text_select_drag = Some(TextSelectDrag {
                        slot,
                        start_pos: pos,
                        focus: focus.clone(),
                        active: false,
                    });
                } else {
                    input.last_app_tap = Some((now, pos));
                    input.text_select_drag = None;
                }

                input.long_press = Some(LongPressState {
                    slot,
                    start_pos: pos,
                    started_at: now,
                    focus: focus.clone(),
                    triggered: false,
                });
            } else {
                input.long_press = None;
                input.text_select_drag = None;
            }

            let serial = input.next_serial();
            let down_event = DownEvent {
                slot: event.slot(),
                location: pos,
                serial,
                time: input.time(),
            };
            input.touch_handle.down(server, focus.clone(), &down_event);
            input.touch_handle.frame(server);

            let serial = input.next_serial();
            if let Some((ref target_surf, _)) = focus {
                let is_kbd = smithay::desktop::layer_map_for_output(&server.output_a)
                    .layers()
                    .find(|l| l.wl_surface() == target_surf)
                    .map(|l| {
                        let ns = l.namespace();
                        ns.contains("keyboard") || ns.contains("osk") || ns.contains("squeekboard") || ns.contains("phosh-osk") || ns.contains("stevia") || ns.contains("maliit")
                    })
                    .unwrap_or(false);
                if !is_kbd {
                    if let Some(keyboard) = server.seat.get_keyboard() {
                        keyboard.set_focus(server, Some(target_surf.clone()), serial);
                    }
                    // If a Wayland text_input is already active on this app and the OSK was dismissed,
                    // tapping the app again should bring the OSK back up automatically.
                    if server.is_text_input_active() && server.active_osk_height == 0 {
                        penumbra_services::osk::set_configured_osk_visible(Some(true));
                    }
                }
            }
        }
        InputEvent::TouchMotion { event } => {
            if server.screen_blanked {
                return;
            }
            let slot: i32 = event.slot().into();
            let (width, height) = input.panel;
            let pos = input.panel_point_for(
                server,
                event.x_transformed(width),
                event.y_transformed(height),
            );

            if let Some(ref mut nav) = input.nav_tracker {
                if nav.slot == slot {
                    let elapsed = input.started.elapsed();
                    let (vx, vy) = nav.tracker.update(pos.x, pos.y, elapsed);
                    let dx = pos.x - nav.start_pos.x;
                    let dy = pos.y - nav.start_pos.y;

                    if nav.start_mode == PhoneMode::Overview {
                        let abs_dx = dx.abs();
                        let abs_dy = dy.abs();

                        // Case A: Downward pull gesture to restore active application to fullscreen
                        if dy > 20.0 && dy > abs_dx * 1.2 && !nav.is_horizontal_scrub && !nav.is_vertical_dismiss {
                            let card_idx = nav.grabbed_card.unwrap_or(server.shell_state.overview_index);
                            server.shell_state.overview_index = card_idx;
                            server.shell_state.overview_scroll = card_idx as f64;
                            server.overview_scroll = card_idx as f64;
                            server.nav_gesture_active = true;
                            server.shell_state.is_dragging = false;
                            server.shell_state.active_card_dy = 0.0;
                            let lh_f = server.phone_logical_size.1 as f64;
                            let denom = lh_f * 0.40;
                            let active_dy = (dy - 20.0).max(0.0);
                            let t = (1.0 - (active_dy / denom)).clamp(0.0, 1.0);
                            server.nav_gesture_progress = t;
                            server.nav_gesture_dy = dy;
                            server.nav_gesture_vy = vy;
                        }
                        // Case B: Upward drag to dismiss active card ONLY if grabbed center card and decisively vertical
                        else if nav.grabbed_card == Some(server.shell_state.overview_index)
                            && dy < -30.0
                            && (-dy) > abs_dx * 2.2
                            && !nav.is_horizontal_scrub
                        {
                            nav.is_vertical_dismiss = true;
                            server.nav_gesture_active = false;
                            server.shell_state.is_dragging = true;
                            server.shell_state.active_card_dy = dy;
                        }
                        // Case B2: Upward drag from bottom nav bar in Overview mode -> cancel switcher to Home
                        else if nav.grabbed_card.is_none() && nav.start_pos.y >= (server.phone_logical_size.1 - NAV_BAR_H) as f64 && dy < -18.0 && (-dy) > abs_dx * 1.2 && !nav.is_horizontal_scrub {
                            server.shell_state.is_dragging = false;
                            server.nav_gesture_active = true;
                            let denom = (server.phone_logical_size.1 as f64) * 0.35;
                            let t = (-dy / denom).clamp(0.0, 1.0);
                            server.nav_gesture_progress = t;
                            server.nav_gesture_dy = dy;
                            server.nav_gesture_vy = vy;
                        }
                        // Case C: Horizontal carousel scrubbing (prize wheel drag)
                        else if (abs_dx > 8.0 && abs_dx > abs_dy * 0.7) || nav.is_horizontal_scrub {
                            nav.is_horizontal_scrub = true;
                            nav.is_vertical_dismiss = false;
                            server.nav_gesture_active = false;
                            server.shell_state.is_dragging = true;
                            server.shell_state.active_card_dy = 0.0;
                            let card_step = ((server.phone_logical_size.0 as f64 * OVERVIEW_SCALE).round() + 18.0).max(1.0);
                            let delta_cards = dx / card_step;
                            let max_idx = server.phone_tasks.len().saturating_sub(1) as f64;
                            let new_scroll = (nav.start_scroll + delta_cards).clamp(-0.25, max_idx + 0.25);
                            server.shell_state.overview_scroll = new_scroll;
                            server.shell_state.overview_index = new_scroll.round().clamp(0.0, max_idx) as usize;
                            server.overview_scroll = new_scroll;
                        }
                        return;
                    }

                    // Home screen or Active App mode: lock axis once decided to prevent diagonal mode-flipping
                    if !nav.is_horizontal_quickswitch && !nav.is_vertical_nav {
                        if nav.start_mode == PhoneMode::App && dx.abs() > 20.0 && dx.abs() > dy.abs() * 1.2 {
                            nav.is_horizontal_quickswitch = true;
                        } else if dy.abs() > 14.0 && dy.abs() >= dx.abs() {
                            nav.is_vertical_nav = true;
                        }
                    }

                    if nav.is_horizontal_quickswitch {
                        server.nav_switch_active = true;
                        server.nav_switch_dx = dx;
                        server.nav_switch_vx = vx;
                        server.nav_gesture_active = false;
                        server.nav_gesture_progress = 0.0;
                    } else {
                        server.nav_switch_active = false;
                        server.nav_switch_dx = 0.0;
                        server.nav_gesture_active = true;
                        let progress = penumbra_gestures::compute_normalized_progress(dy, server.phone_logical_size.1 as f64);
                        server.nav_gesture_progress = progress;
                        server.nav_gesture_dy = dy;
                        server.nav_gesture_vy = vy;
                        // Keep the active card (index 0) centered — no horizontal carousel scrub during pull-up.
                        server.shell_state.overview_index = 0;
                        server.shell_state.overview_scroll = 0.0;
                        server.overview_scroll = 0.0;
                    }
                    return;
                }
            }

            if let Some(ref mut edge) = input.edge_gesture {
                if edge.slot == slot {
                    let dx = pos.x - edge.start_pos.x;
                    let dy = (pos.y - edge.start_pos.y).abs();
                    let inward = if edge.from_left { dx } else { -dx };

                    if !edge.triggered && dy > 24.0 && dy > dx.abs() * 1.2 {
                        // Vertical scroll along the edge: release gesture tracking so scrolling continues cleanly
                        input.edge_gesture = None;
                        server.back_indicator = None;
                        server.primary_dirty = true;
                    } else if inward > 8.0 && (edge.triggered || inward > dy * 1.05) {
                        if inward > 38.0 && !edge.triggered {
                            edge.triggered = true;
                            input.touches.remove(&slot);
                            input.touch_handle.cancel(server);
                            input.touch_handle.frame(server);
                        } else if inward < 20.0 && edge.triggered {
                            edge.triggered = false;
                        }
                        server.back_indicator = Some(crate::back_indicator::BackIndicatorState {
                            from_left: edge.from_left,
                            y_center: pos.y,
                            progress: (inward / 44.0).clamp(0.0, 1.0),
                            armed: edge.triggered,
                        });
                        server.primary_dirty = true;
                        if edge.triggered {
                            return;
                        }
                    } else if edge.triggered {
                        edge.triggered = false;
                        server.back_indicator = None;
                        server.primary_dirty = true;
                        return;
                    }
                }
            }

            if let Some(ref mut shade) = input.shade_tracker {
                if shade.slot == slot {
                    let elapsed = input.started.elapsed();
                    let (_vx, _vy) = shade.tracker.update(pos.x, pos.y, elapsed);
                    let dy = pos.y - shade.start_pos.y;
                    let dx = (pos.x - shade.start_pos.x).abs();

                    // Trigger downward drag once downward motion exceeds threshold (stricter in fullscreen video)
                    let drag_thresh = if server.is_active_phone_fullscreen() { 14.0 } else { 5.0 };
                    if !shade.is_dragging && dy > drag_thresh && dy > dx * 0.8 {
                        shade.is_dragging = true;
                        server.shell_state.is_full_qs = shade.is_qs;
                    }

                    if shade.is_dragging {
                        // Android 17 Material 3 Expressive progressive boundary resistance:
                        // 1:1 response up to 320px (compact shade threshold),
                        // then 0.85 resistance for full expansion up to 915px.
                        let lh_f = server.phone_logical_size.1 as f64;
                        let shade_disp = if dy <= 320.0 {
                            dy
                        } else {
                            320.0 + (dy - 320.0) * 0.85
                        }.clamp(0.0, lh_f);

                        let progress = (shade_disp / lh_f).clamp(0.0, 1.0);

                        server.shell_state.drawer_open = true;
                        server.shell_state.drawer_dragging = true;
                        server.shell_state.drawer_pull_dy = shade_disp;
                        server.shell_state.drawer_progress = progress;
                        server.shell_state.is_full_qs = shade.is_qs;
                        let _ = server.shell_state.save();
                    }
                    return;
                }
            }

            if let Some((pslot, ref pfocus)) = input.popup_pointer_slot {
                if pslot == slot {
                    let target = server.phone_focus_under(pos).or_else(|| pfocus.clone());
                    send_motion(server, input, pos, target);
                    return;
                }
            }

            if let Some(ref lp) = input.long_press {
                if lp.slot == slot && !lp.triggered {
                    let dist = (pos.x - lp.start_pos.x).hypot(pos.y - lp.start_pos.y);
                    if dist > LONG_PRESS_SLOP_PX {
                        input.long_press = None;
                    }
                }
            }

            let mut activate_select_drag: Option<(Point<f64, Logical>, Focus)> = None;
            let mut active_select_focus: Option<Focus> = None;
            if let Some(ref mut drag) = input.text_select_drag {
                if drag.slot == slot {
                    if !drag.active {
                        let dist = (pos.x - drag.start_pos.x).hypot(pos.y - drag.start_pos.y);
                        if dist > TEXT_SELECT_DRAG_THRESHOLD_PX {
                            drag.active = true;
                            input.long_press = None;
                            activate_select_drag = Some((drag.start_pos, drag.focus.clone()));
                        }
                    } else {
                        active_select_focus = Some(drag.focus.clone());
                    }
                }
            }
            if let Some((start_pos, start_focus)) = activate_select_drag {
                input.touches.remove(&slot);
                input.touch_handle.cancel(server);
                input.touch_handle.frame(server);
                let init_target = server.phone_focus_under(start_pos).or(start_focus);
                send_motion(server, input, start_pos, init_target);
                let serial = input.next_serial();
                let time = input.time();
                input.pointer.button(
                    server,
                    &ButtonEvent {
                        button: BTN_LEFT,
                        state: ButtonState::Pressed,
                        serial,
                        time,
                    },
                );
                input.pointer.frame(server);
                let move_target = server.phone_focus_under(pos);
                send_motion(server, input, pos, move_target);
                return;
            }
            if let Some(fallback_focus) = active_select_focus {
                let move_target = server.phone_focus_under(pos).or(fallback_focus);
                send_motion(server, input, pos, move_target);
                return;
            }

            if let Some(contact) = input.touches.get(&slot) {
                let focus = contact.focus.clone();
                let motion_event = TouchMotionEvent {
                    slot: event.slot(),
                    location: pos,
                    time: input.time(),
                };
                input.touch_handle.motion(server, focus, &motion_event);
                input.touch_handle.frame(server);
                server.pointer_location = pos;
            }
        }
        InputEvent::TouchUp { event } => {
            let slot: i32 = event.slot().into();
            if server.screen_blanked {
                end_touch(server, input, slot);
                return;
            }
            if let Some(nav) = input.nav_tracker.take() {
                if nav.slot == slot {
                    let vx = nav.tracker.velocity_x();
                    let vy = nav.tracker.velocity_y();
                    let (last_x, last_y) = nav.tracker.last_position();
                    let dx = last_x - nav.start_pos.x;
                    let dy = last_y - nav.start_pos.y;

                    if nav.start_mode == PhoneMode::Overview {
                        // 1. If pulling down to return to fullscreen
                        if server.nav_gesture_active && server.nav_gesture_dy > 0.0 {
                            server.nav_gesture_active = false;
                            let lh_f = server.phone_logical_size.1 as f64;
                            let denom = lh_f * 0.40;
                            let p_expand = (server.nav_gesture_dy / denom).clamp(0.0, 1.0);
                            let to_fullscreen = vy > 350.0 || (vy > -200.0 && p_expand > 0.35);
                            let target = if to_fullscreen {
                                penumbra_gestures::NavigationTarget::Fullscreen
                            } else {
                                penumbra_gestures::NavigationTarget::Overview
                            };
                            let target_pos = if to_fullscreen { 0.0 } else { 1.0 };
                            let mut spring = penumbra_gestures::SpringSolver::overview();
                            spring.reset(1.0 - p_expand);
                            spring.set_target(target_pos);
                            let v_norm = if denom > 0.0 { (-vy / denom).clamp(-15.0, 15.0) } else { 0.0 };
                            spring.set_velocity(v_norm);
                            server.nav_spring = Some(spring);
                            server.nav_target = Some(target);
                            server.last_nav_spring_tick = Some(std::time::Instant::now());
                            return;
                        }

                        // 2. If dragging carousel or swiping up to dismiss
                        if server.shell_state.is_dragging || nav.is_horizontal_scrub || nav.is_vertical_dismiss {
                            server.shell_state.is_dragging = false;
                            let dismissed = if nav.is_vertical_dismiss && !nav.is_horizontal_scrub {
                                if server.shell_state.active_card_dy < -140.0
                                    || (server.shell_state.active_card_dy < -70.0 && vy < -800.0 && vy.abs() > vx.abs() * 2.2)
                                {
                                    if let Some(task) = server.phone_tasks.get(server.shell_state.overview_index) {
                                        let id = task.id;
                                        server.close_task_by_id(id);
                                        true
                                    } else {
                                        false
                                    }
                                } else {
                                    false
                                }
                            } else {
                                false
                            };

                            if !dismissed {
                                // Prize-wheel horizontal fling:
                                // Decelerates naturally according to flick velocity,
                                // and always magnetically settles dead-center on a card.
                                let max_idx = server.phone_tasks.len().saturating_sub(1) as f64;
                                let current_scroll = server.overview_scroll;
                                let card_step = ((server.phone_logical_size.0 as f64 * OVERVIEW_SCALE).round() + 18.0).max(1.0);
                                let v_cards = vx / card_step;
                                let coast_distance = v_cards / 4.2;
                                let projected_scroll = current_scroll + coast_distance;
                                let target_idx = projected_scroll.round().clamp(0.0, max_idx);

                                server.shell_state.overview_index = target_idx as usize;
                                server.shell_state.overview_scroll = target_idx;

                                let mut spring = penumbra_gestures::SpringSolver::new(160.0, 0.94, 1.0);
                                spring.reset(current_scroll);
                                spring.set_target(target_idx);
                                spring.set_velocity(v_cards.clamp(-12.0, 12.0));
                                server.overview_scroll_spring = Some(spring);
                                server.last_nav_spring_tick = Some(std::time::Instant::now());
                            }
                            server.shell_state.active_card_dy = 0.0;
                            let _ = server.shell_state.save();
                            return;
                        }

                        // Bottom nav bar swipe up in Overview mode -> dismiss to Home
                        if nav.grabbed_card.is_none() && nav.start_pos.y >= (server.phone_logical_size.1 - NAV_BAR_H) as f64 && (dy < -35.0 || vy < -300.0) {
                            tracing::info!("Bottom nav bar swiped up in Overview -> dismiss to Home");
                            server.set_phone_home();
                            server.nav_gesture_active = false;
                            server.nav_gesture_progress = 0.0;
                            server.shell_state.is_dragging = false;
                            server.shell_state.active_card_dy = 0.0;
                            let _ = server.shell_state.save();
                            return;
                        }

                        // 3. Tap detection in Overview mode (using a 24px threshold for touchscreen tolerances)
                        if dx.abs() < 24.0 && dy.abs() < 24.0 {
                            let mut tapped_card = None;
                            for (i, task) in server.phone_tasks.iter().enumerate() {
                                let (cx, cy, cw, ch, _) = card_transform_for_size(
                                    i,
                                    server.overview_scroll,
                                    server.shell_state.overview_index,
                                    0.0,
                                    server.phone_logical_size.0,
                                    server.phone_logical_size.1,
                                );
                                if last_x >= cx as f64
                                    && last_x <= (cx + cw) as f64
                                    && last_y >= cy as f64
                                    && last_y <= (cy + ch) as f64
                                {
                                    tapped_card = Some((i, task.id));
                                    break;
                                }
                            }

                            if let Some((idx, id)) = tapped_card {
                                tracing::info!(id, idx, "Overview card tapped -> restore fullscreen");
                                server.shell_state.overview_index = idx;
                                server.shell_state.overview_scroll = idx as f64;
                                server.overview_scroll = idx as f64;
                                let mut spring = penumbra_gestures::SpringSolver::overview();
                                spring.reset(1.0);
                                spring.set_target(0.0);
                                spring.set_velocity(-6.0);
                                server.nav_spring = Some(spring);
                                server.nav_target = Some(penumbra_gestures::NavigationTarget::Fullscreen);
                                server.nav_gesture_progress = 1.0;
                                server.nav_gesture_dy = 1.0;
                                server.last_nav_spring_tick = Some(std::time::Instant::now());
                            } else {
                                tracing::info!("Overview background tapped -> return Home");
                                server.set_phone_home();
                            }
                            return;
                        }

                        // Reset overview state
                        server.shell_state.active_card_dy = 0.0;
                        server.shell_state.overview_scroll = server.shell_state.overview_index as f64;
                        server.overview_scroll = server.shell_state.overview_scroll;
                        let _ = server.shell_state.save();
                        return;
                    }

                    // Swipe left/right or swipe up from bottom nav bar (from Home screen or Active App):
                    let switch_dx = server.nav_switch_dx;
                    if nav.is_horizontal_quickswitch
                        || server.nav_switch_active
                        || (switch_dx.abs() > 20.0 && switch_dx.abs() > server.nav_gesture_dy.abs() * 1.1)
                    {
                        server.nav_switch_active = false;
                        server.nav_gesture_active = false;
                        server.nav_gesture_progress = 0.0;
                        server.nav_gesture_dy = 0.0;
                        server.nav_spring = None;
                        server.nav_target = None;
                        let lw_f = server.phone_logical_size.0 as f64;
                        let target = penumbra_gestures::arbitrate_horizontal_release(switch_dx, vx, lw_f);
                        let target_dx = match target {
                            penumbra_gestures::NavigationTarget::NextApp => -lw_f,
                            penumbra_gestures::NavigationTarget::PrevApp => lw_f,
                            _ => 0.0,
                        };
                        let mut spring = penumbra_gestures::SpringSolver::horizontal_switch();
                        spring.reset(switch_dx);
                        spring.set_target(target_dx);
                        spring.set_velocity(vx.clamp(-3000.0, 3000.0));
                        server.nav_switch_spring = Some(spring);
                        server.nav_switch_target = Some(target);
                        server.last_nav_spring_tick = Some(std::time::Instant::now());
                        return;
                    }

                    // If tap occurred in bottom-right keyboard button area without dragging (only when not fullscreen):
                    let (lw_f, lh_f) = (server.phone_logical_size.0 as f64, server.phone_logical_size.1 as f64);
                    if !server.is_active_phone_fullscreen()
                        && nav.start_pos.y >= (lh_f - NAV_BAR_H as f64 - 3.0)
                        && nav.start_pos.x >= (lw_f - 57.0)
                        && dx.abs() < 15.0
                        && dy.abs() < 15.0
                    {
                        penumbra_services::osk::toggle_configured_osk();
                        tracing::info!("Bottom-right keyboard button tapped -> toggling active virtual keyboard");
                        server.nav_gesture_active = false;
                        server.nav_gesture_progress = 0.0;
                        server.nav_switch_active = false;
                        server.nav_switch_dx = 0.0;
                        return;
                    }

                    // In fullscreen video mode, short taps along the bottom edge pass through to the app UI.
                    if server.is_active_phone_fullscreen()
                        && !nav.is_vertical_nav
                        && !nav.is_horizontal_quickswitch
                        && dx.abs() < 15.0
                        && dy.abs() < 15.0
                    {
                        server.nav_gesture_active = false;
                        server.nav_gesture_progress = 0.0;
                        server.nav_switch_active = false;
                        server.nav_switch_dx = 0.0;
                        forward_tap(server, input, event.slot(), nav.start_pos);
                        return;
                    }

                    server.nav_gesture_active = false;
                    server.nav_switch_active = false;
                    server.nav_switch_dx = 0.0;
                    server.nav_switch_spring = None;
                    server.nav_switch_target = None;
                    let target = penumbra_gestures::arbitrate_release(
                        server.nav_gesture_progress,
                        vy,
                    );
                    let target_pos = match target {
                        penumbra_gestures::NavigationTarget::Overview | penumbra_gestures::NavigationTarget::Home => 1.0,
                        _ => 0.0,
                    };
                    let mut spring = match target {
                        penumbra_gestures::NavigationTarget::Home => penumbra_gestures::SpringSolver::home_dismiss(),
                        _ => penumbra_gestures::SpringSolver::overview(),
                    };
                    spring.reset(server.nav_gesture_progress);
                    spring.set_target(target_pos);
                    let denom = (server.phone_logical_size.1 as f64) * 0.45;
                    let v_norm = if denom > 0.0 { (-vy / denom).clamp(-15.0, 15.0) } else { 0.0 };
                    spring.set_velocity(v_norm);
                    server.nav_spring = Some(spring);
                    server.nav_target = Some(target);
                    server.last_nav_spring_tick = Some(std::time::Instant::now());

                    if target == penumbra_gestures::NavigationTarget::Overview {
                        let max_idx = server.phone_tasks.len().saturating_sub(1) as f64;
                        let target_idx = server.overview_scroll.round().clamp(0.0, max_idx);
                        let mut scroll_spring = penumbra_gestures::SpringSolver::new(160.0, 0.94, 1.0);
                        scroll_spring.reset(server.overview_scroll);
                        scroll_spring.set_target(target_idx);
                        let card_step = ((server.phone_logical_size.0 as f64 * OVERVIEW_SCALE).round() + 18.0).max(1.0);
                        let v_cards = (vx / card_step).clamp(-8.0, 8.0);
                        scroll_spring.set_velocity(v_cards);
                        server.overview_scroll_spring = Some(scroll_spring);
                        server.shell_state.overview_index = target_idx as usize;
                        server.shell_state.overview_scroll = target_idx;
                        let _ = server.shell_state.save();
                    }
                    return;
                }
            }

            if let Some(edge) = input.edge_gesture.take() {
                if edge.slot == slot {
                    server.back_indicator = None;
                    server.primary_dirty = true;
                    if edge.triggered {
                        tracing::info!(
                            from_left = edge.from_left,
                            "Android lateral back gesture recognized -> trigger Back"
                        );
                        server.trigger_back();
                        return;
                    }
                }
            }

            if let Some(shade) = input.shade_tracker.take() {
                if shade.slot == slot {
                    let vy = shade.tracker.velocity_y();
                    let (_last_x, last_y) = shade.tracker.last_position();
                    let dy = last_y - shade.start_pos.y;

                    let lh_f = server.phone_logical_size.1 as f64;
                    if shade.is_dragging {
                        let shade_disp = if dy <= 320.0 {
                            dy
                        } else {
                            320.0 + (dy - 320.0) * 0.85
                        }.clamp(0.0, lh_f);

                        // Android 17 Material 3 Expressive snap rules:
                        let target_offset = if vy < -120.0 {
                            -lh_f
                        } else if vy < -40.0 && shade_disp < lh_f * 0.7 {
                            -lh_f
                        } else if vy > 60.0 || shade_disp > lh_f * 0.22 {
                            0.0
                        } else {
                            -lh_f
                        };

                        let is_open = target_offset > -(lh_f - 15.0);
                        tracing::info!(
                            shade_disp,
                            vy,
                            target_offset,
                            is_open,
                            "Native shade drag completed -> snapping"
                        );
                        server.shell_state.drawer_open = is_open;
                        server.shell_state.drawer_dragging = false;
                        server.shell_state.drawer_pull_dy = if is_open { lh_f } else { 0.0 };
                        server.shell_state.drawer_progress = if is_open { 1.0 } else { 0.0 };
                        server.shell_state.is_full_qs = shade.is_qs;
                        let _ = server.shell_state.save();
                    } else if server.is_active_phone_fullscreen() {
                        // In fullscreen mode, status bar is hidden: pass taps along the top edge to the app.
                        forward_tap(server, input, event.slot(), shade.start_pos);
                    } else {
                        // Short tap on the status bar: expand shade
                        tracing::info!(is_qs = shade.is_qs, "Status bar tapped: expanding shade");
                        server.shell_state.drawer_open = true;
                        server.shell_state.drawer_dragging = false;
                        server.shell_state.drawer_pull_dy = lh_f;
                        server.shell_state.drawer_progress = 1.0;
                        server.shell_state.is_full_qs = shade.is_qs;
                        let _ = server.shell_state.save();
                    }
                    return;
                }
            }
            if let Some((pslot, _)) = input.popup_pointer_slot.take() {
                if pslot == slot {
                    let serial = input.next_serial();
                    let time = input.time();
                    input.pointer.button(
                        server,
                        &ButtonEvent {
                            button: BTN_LEFT,
                            state: ButtonState::Released,
                            serial,
                            time,
                        },
                    );
                    input.pointer.frame(server);
                    return;
                }
            }
            if let Some(drag) = input.text_select_drag.take() {
                if drag.slot == slot && drag.active {
                    let serial = input.next_serial();
                    let time = input.time();
                    input.pointer.button(
                        server,
                        &ButtonEvent {
                            button: BTN_LEFT,
                            state: ButtonState::Released,
                            serial,
                            time,
                        },
                    );
                    input.pointer.frame(server);
                    return;
                }
            }
            if let Some(lp) = input.long_press.take() {
                if lp.slot == slot && lp.triggered {
                    return;
                }
            }
            end_touch(server, input, slot);
        }
        InputEvent::TouchCancel { event } => {
            let slot: i32 = event.slot().into();
            if let Some((pslot, _)) = input.popup_pointer_slot.take() {
                if pslot == slot {
                    let serial = input.next_serial();
                    let time = input.time();
                    input.pointer.button(
                        server,
                        &ButtonEvent {
                            button: BTN_LEFT,
                            state: ButtonState::Released,
                            serial,
                            time,
                        },
                    );
                    input.pointer.frame(server);
                    return;
                }
            }
            if let Some(drag) = input.text_select_drag.take() {
                if drag.slot == slot && drag.active {
                    let serial = input.next_serial();
                    let time = input.time();
                    input.pointer.button(
                        server,
                        &ButtonEvent {
                            button: BTN_LEFT,
                            state: ButtonState::Released,
                            serial,
                            time,
                        },
                    );
                    input.pointer.frame(server);
                }
            }
            if input.long_press.as_ref().is_some_and(|lp| lp.slot == slot) {
                input.long_press = None;
            }
            end_touch(server, input, slot);
            input.touch_handle.cancel(server);
            if server.screen_blanked {
                return;
            }
            if let Some(shade) = input.shade_tracker.take() {
                if shade.slot == slot {
                    server.shell_state.drawer_dragging = false;
                    server.shell_state.drawer_open = false;
                    server.shell_state.drawer_pull_dy = 0.0;
                    server.shell_state.drawer_progress = 0.0;
                    let _ = server.shell_state.save();
                    return;
                }
            }
            if let Some(nav) = input.nav_tracker.take() {
                if nav.slot == slot {
                    server.nav_gesture_active = false;
                    server.nav_switch_active = false;
                    server.nav_gesture_progress = 0.0;
                    server.nav_switch_dx = 0.0;
                    server.nav_spring = None;
                    server.nav_switch_spring = None;
                    server.shell_state.is_dragging = false;
                    server.shell_state.active_card_dy = 0.0;
                    return;
                }
            }
            input.shade_tracker = None;
            input.edge_gesture = None;
            end_touch(server, input, slot);
            input.touch_handle.cancel(server);
        }
        InputEvent::TouchFrame { .. } => {
            input.touch_handle.frame(server);
        }
        InputEvent::Keyboard { event } => {
            let key = event.key_code();
            let state = event.state();
            handle_keyboard(server, input, key, state);
        }
        _ => {}
    }
}

/// Checks if an active single-finger touch has held still for `LONG_PRESS_MS`
/// and synthesizes a right-click (`BTN_RIGHT`) for Android-style context menus.
pub(crate) fn tick_long_press(server: &mut PenumbraServerState, input: &mut InputState) {
    let should_trigger = input.long_press.as_ref().is_some_and(|lp| {
        !lp.triggered && lp.started_at.elapsed() >= std::time::Duration::from_millis(LONG_PRESS_MS)
    });
    if !should_trigger {
        return;
    }

    let (slot, pos, focus) = {
        let lp = input.long_press.as_mut().unwrap();
        lp.triggered = true;
        (lp.slot, lp.start_pos, lp.focus.clone())
    };

    tracing::info!(x = pos.x, y = pos.y, "Tap-and-hold (500ms) -> context menu right-click");
    server.primary_dirty = true;
    input.touches.remove(&slot);
    input.touch_handle.cancel(server);
    input.touch_handle.frame(server);

    let target = server.phone_focus_under(pos).or(focus);
    send_motion(server, input, pos, target);

    let time = input.time();
    let serial_down = input.next_serial();
    input.pointer.button(
        server,
        &ButtonEvent {
            button: BTN_RIGHT,
            state: ButtonState::Pressed,
            serial: serial_down,
            time,
        },
    );
    input.pointer.frame(server);

    let serial_up = input.next_serial();
    input.pointer.button(
        server,
        &ButtonEvent {
            button: BTN_RIGHT,
            state: ButtonState::Released,
            serial: serial_up,
            time: time.wrapping_add(1),
        },
    );
    input.pointer.frame(server);
}

/// Continuously repeats volume adjustment while hardware Volume Up/Down is held.
pub(crate) fn tick_volume_repeat(server: &mut PenumbraServerState, input: &mut InputState) {
    let delta = if input.volume_up_pressed && !input.volume_down_pressed {
        0.05
    } else if input.volume_down_pressed && !input.volume_up_pressed && input.power_press_time.is_none() {
        -0.05
    } else {
        return;
    };
    let Some(hold_start) = input.volume_hold_start else {
        return;
    };
    if hold_start.elapsed() < std::time::Duration::from_millis(350) {
        return;
    }
    let should_repeat = input
        .volume_last_repeat
        .map_or(true, |last| last.elapsed() >= std::time::Duration::from_millis(85));
    if should_repeat {
        input.volume_last_repeat = Some(std::time::Instant::now());
        server.adjust_volume(delta);
    }
}
