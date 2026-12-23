//! Smithay-based Wayland compositor engine with real dual-output policy routing.

use std::os::unix::io::OwnedFd;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tracing::{debug, info};

use smithay::{
    backend::{
        input::{
            AbsolutePositionEvent, Axis, InputEvent, Keycode, KeyboardKeyEvent, PointerAxisEvent,
            PointerButtonEvent,
        },
        renderer::{
            element::{
                surface::{render_elements_from_surface_tree, WaylandSurfaceRenderElement},
                utils::CropRenderElement,
                Kind,
            },
            gles::GlesRenderer,
            utils::{draw_render_elements, on_commit_buffer_handler},
            Color32F, Frame, Renderer, Bind,
        },
        winit::{self, WinitEvent},
    },
    delegate_compositor, delegate_data_device, delegate_dmabuf, delegate_idle_inhibit,
    delegate_input_method_manager, delegate_layer_shell, delegate_output, delegate_seat,
    delegate_shm, delegate_single_pixel_buffer, delegate_text_input_manager, delegate_viewporter,
    delegate_virtual_keyboard_manager, delegate_xdg_activation, delegate_xdg_decoration,
    delegate_xdg_shell,
    desktop::{layer_map_for_output, space::Space, LayerMap, LayerSurface, Window, WindowSurfaceType},
    input::{
        keyboard::FilterResult,
        pointer::{AxisFrame, ButtonEvent, MotionEvent},
        Seat, SeatHandler, SeatState,
    },
    output::{Mode, Output, PhysicalProperties, Scale, Subpixel},
    reexports::{
        wayland_protocols::xdg::{
            decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode as DecorationMode,
            shell::server::xdg_toplevel,
        },
        wayland_server::{
            backend::{ClientData, ClientId, DisconnectReason},
            protocol::{
                wl_buffer,
                wl_output::WlOutput,
                wl_seat,
                wl_surface::{self, WlSurface},
            },
            Client, Display, ListeningSocket,
        },
        winit::platform::pump_events::PumpStatus,
    },
    utils::{IsAlive, Physical, Point, Rectangle, Serial, Transform},
    wayland::{
        buffer::BufferHandler,
        compositor::{
            with_states, with_surface_tree_downward, CompositorClientState, CompositorHandler,
            CompositorState, SurfaceAttributes, TraversalAction,
        },
        input_method::{InputMethodHandler, InputMethodManagerState, PopupSurface as ImPopupSurface},
        output::{OutputHandler, OutputManagerState},
        selection::{
            data_device::{
                ClientDndGrabHandler, DataDeviceHandler, DataDeviceState, ServerDndGrabHandler,
            },
            SelectionHandler,
        },
        shell::{
            wlr_layer::{
                Layer, LayerSurface as WlrLayerSurface, WlrLayerShellHandler, WlrLayerShellState,
            },
            xdg::{
                decoration::{XdgDecorationHandler, XdgDecorationState},
                PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState,
                XdgToplevelSurfaceData,
            },
        },
        shm::{ShmHandler, ShmState},
        text_input::{TextInputManagerState, TextInputSeat},
        virtual_keyboard::VirtualKeyboardManagerState,
    },
};

use crate::args::CliArgs;
use crate::phone::{
    self, card_transform_for_size, parse_commands, resolve_app_icon_target, runtime_path, task_line,
    write_atomic, PhoneMode, ShellCommand, ShellState, APP_H, APP_Y, CARD_H, CARD_STEP, NAV_BAR_H,
    NAV_BAR_Y, PHONE_H, PHONE_W, STATUS_BAR_H,
};
use crate::policy::{AsymmetricOutputManager, OutputRole};
use penumbra_gestures::{
    arbitrate_horizontal_release, arbitrate_release, compute_home_collapse_scale,
    compute_scrim_alpha, compute_window_scale, GestureStateMachine, NavigationGesture,
    NavigationTarget, Spring, SpringSolver,
};

/// Client-specific compositor state.
#[derive(Default)]
pub struct ClientState {
    pub compositor_state: CompositorClientState,
}

impl ClientData for ClientState {
    fn initialized(&self, _client_id: ClientId) {
        info!("Wayland client connection initialized");
    }

    fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {
        info!("Wayland client disconnected");
    }
}

/// Server state managing Wayland protocols, multi-output displays, and client surfaces.
pub struct PenumbraServerState {
    pub compositor_state: CompositorState,
    pub xdg_shell_state: XdgShellState,
    pub xdg_decoration_state: XdgDecorationState,
    pub layer_shell_state: WlrLayerShellState,
    pub shm_state: ShmState,
    pub dmabuf_state: smithay::wayland::dmabuf::DmabufState,
    pub seat_state: SeatState<Self>,
    pub data_device_state: DataDeviceState,
    pub output_manager_state: OutputManagerState,
    pub text_input_state: TextInputManagerState,
    pub input_method_state: InputMethodManagerState,
    pub virtual_keyboard_state: VirtualKeyboardManagerState,
    pub viewporter_state: smithay::wayland::viewporter::ViewporterState,
    pub single_pixel_buffer_state: smithay::wayland::single_pixel_buffer::SinglePixelBufferState,
    pub idle_inhibit_state: smithay::wayland::idle_inhibit::IdleInhibitManagerState,
    pub xdg_activation_state: smithay::wayland::xdg_activation::XdgActivationState,
    pub idle_inhibitor_surfaces: std::collections::HashSet<smithay::reexports::wayland_server::backend::ObjectId>,
    pub last_text_input_active: bool,
    pub active_osk_height: i32,

    pub seat: Seat<Self>,
    pub space: Space<Window>,
    pub root_shell: Option<Window>,
    pub output_a: Output,
    pub output_b: Option<Output>,
    pub external_outputs: std::collections::BTreeMap<String, Output>,
    pub is_convergence_active: bool,
    pub is_native: bool,
    pub pointer_location: Point<f64, smithay::utils::Logical>,
    pub cursor_status: smithay::input::pointer::CursorImageStatus,
    pub window_drag: Option<WindowDragState>,
    pub window_resize: Option<WindowResizeState>,
    pub fallback_cursor_buffer: smithay::backend::renderer::element::memory::MemoryRenderBuffer,
    pub titlebar_cache: std::collections::HashMap<crate::decorations::TitlebarCacheKey, smithay::backend::renderer::element::memory::MemoryRenderBuffer>,
    pub popups: smithay::desktop::PopupManager,

    /// Phone (Output A) tasks in MRU order. `[0]` is the active app.
    pub phone_tasks: Vec<PhoneTask>,
    pub next_task_id: u32,
    /// Latest UI state published by penumbra-shell.
    pub shell_state: ShellState,
    pub state_socket: Option<phone::StateSocket>,
    pub vkbd_socket: Option<std::os::unix::net::UnixDatagram>,
    /// Animated overview carousel position (lerps towards `shell_state.overview_index`).
    pub overview_scroll: f64,
    /// Last task list written to the shell, to avoid redundant writes.
    pub last_tasks_published: String,
    /// Active desktop workspace (1..=4) for external displays.
    pub active_desktop_workspace: u8,
    /// Per-window workspace assignment for external desktop windows.
    pub desktop_window_workspaces: std::collections::HashMap<smithay::reexports::wayland_server::backend::ObjectId, u8>,
    /// Minimized external desktop windows.
    pub minimized_desktop_windows: std::collections::HashSet<smithay::reexports::wayland_server::backend::ObjectId>,
    /// Saved pre-maximize/fullscreen window geometry for restore.
    pub pre_maximize_geometry: std::collections::HashMap<smithay::reexports::wayland_server::backend::ObjectId, (smithay::utils::Point<i32, smithay::utils::Logical>, smithay::utils::Size<i32, smithay::utils::Logical>)>,
    /// Physical panel dimensions for Output A (e.g. 1080x2340).
    pub phone_physical_size: (i32, i32),
    /// Logical canvas for Output A; layer surfaces are sized to this, not the raw mode.
    pub phone_logical_size: (i32, i32),
    pub rotation_anim_start: Option<std::time::Instant>,
    pub back_indicator: Option<crate::back_indicator::BackIndicatorState>,
    pub screen_blanked: bool,
    pub saved_brightness: u32,
    pub pending_phone_screenshot: bool,
    pub pending_desktop_screenshot: bool,

    /// Whether a bottom nav bar gesture is currently active (finger down and dragging).
    pub nav_gesture_active: bool,
    /// Normalized gesture progress t in [0.0, 1.05].
    pub nav_gesture_progress: f64,
    /// Vertical drag displacement (pixels, negative = dragging up).
    pub nav_gesture_dy: f64,
    /// Horizontal rubber-band displacement while pulling up (pixels).
    pub nav_gesture_dx: f64,
    /// Instantaneous vertical velocity (pixels/second).
    pub nav_gesture_vy: f64,
    /// Whether user is currently swiping horizontally along nav bar (Quick Switch).
    pub nav_switch_active: bool,
    /// Horizontal offset during Quick Switch drag or spring animation (pixels).
    pub nav_switch_dx: f64,
    /// Instantaneous horizontal velocity (pixels/second).
    pub nav_switch_vx: f64,
    /// Spring solver animating vertical progress towards 1.0 (Overview/Home) or 0.0 (Fullscreen).
    pub nav_spring: Option<SpringSolver>,
    /// Target state when nav_spring settles.
    pub nav_target: Option<NavigationTarget>,
    /// Spring solver animating horizontal offset dx during lateral card switching.
    pub nav_switch_spring: Option<SpringSolver>,
    /// Target state when nav_switch_spring settles.
    pub nav_switch_target: Option<NavigationTarget>,
    /// Spring solver animating horizontal carousel scroll position with Material 3 physics.
    pub overview_scroll_spring: Option<SpringSolver>,
    /// Last timestamp the nav spring was updated.
    pub last_nav_spring_tick: Option<Instant>,
    /// Pre-blurred wallpaper cache for fast zero-cost background compositing.
    pub blurred_wallpaper: Option<crate::wallpaper_blur::BlurredWallpaperCache>,
    /// GPU memory render buffer for blurred wallpaper.
    pub blurred_wallpaper_buffer: Option<smithay::backend::renderer::element::memory::MemoryRenderBuffer>,
    /// Pre-computed 28px Material 3 squircle corner masks.
    pub card_corner_masks: crate::card_rounding::CardCornerMasks,
    /// Progressive blur backdrop pipeline for QuickSettings drawer.
    pub qs_backdrop_pipeline: crate::render::QuickSettingsBackdropPipeline,
    /// App drawer slide/blur progress (0.0 closed .. 1.0 open), synced from penumbra-homescreen.
    pub app_drawer_progress: f64,
    pub incoming_call_active: bool,
    pub alarm_alert_active: bool,
    pub boot_splash: crate::boot_splash::BootSplash,
    pub primary_dirty: bool,
    pub external_dirty: bool,
}

pub static FALLBACK_CURSOR_DATA: &[u8] = include_bytes!("../resources/cursor.rgba");

#[derive(Debug, Clone)]
pub struct WindowDragState {
    pub window: Window,
    pub initial_window_loc: Point<i32, smithay::utils::Logical>,
    pub initial_pointer_loc: Point<f64, smithay::utils::Logical>,
}

#[derive(Debug, Clone)]
pub struct WindowResizeState {
    pub window: Window,
    pub edges: xdg_toplevel::ResizeEdge,
    pub initial_window_loc: Point<i32, smithay::utils::Logical>,
    pub initial_window_size: smithay::utils::Size<i32, smithay::utils::Logical>,
    pub last_sent_size: smithay::utils::Size<i32, smithay::utils::Logical>,
    pub initial_pointer_loc: Point<f64, smithay::utils::Logical>,
}

/// A Wayland toplevel living on the phone output.
pub struct PhoneTask {
    pub id: u32,
    pub window: Window,
    pub is_migrated_desktop: bool,
    pub is_fullscreen: bool,
}

impl PhoneTask {
    pub fn app_id(&self) -> String {
        self.window
            .toplevel()
            .map(|t| {
                with_states(t.wl_surface(), |states| {
                    states
                        .data_map
                        .get::<XdgToplevelSurfaceData>()
                        .and_then(|d| d.lock().ok())
                        .and_then(|d| d.app_id.clone())
                        .unwrap_or_default()
                })
            })
            .unwrap_or_default()
    }

    pub fn title(&self) -> String {
        self.window
            .toplevel()
            .map(|t| {
                with_states(t.wl_surface(), |states| {
                    states
                        .data_map
                        .get::<XdgToplevelSurfaceData>()
                        .and_then(|d| d.lock().ok())
                        .and_then(|d| d.title.clone())
                        .unwrap_or_default()
                })
            })
            .unwrap_or_default()
    }

    pub fn is_calls_app(&self) -> bool {
        let aid = self.app_id().to_lowercase();
        let ttl = self.title().to_lowercase();
        aid.contains("calls") || ttl.contains("calls") || ttl == "phone"
    }

    pub fn is_clock_app(&self) -> bool {
        let aid = self.app_id().to_lowercase();
        let ttl = self.title().to_lowercase();
        aid.contains("clock") || ttl.contains("clock") || ttl.contains("alarm")
    }
}

pub(crate) fn output_scale_from_f64(scale: f64) -> smithay::output::Scale {
    if (scale - scale.round()).abs() < 0.01 {
        smithay::output::Scale::Integer(scale.round().max(1.0) as i32)
    } else {
        smithay::output::Scale::Fractional(scale.max(1.0))
    }
}

impl PenumbraServerState {
    fn root_surface(&self) -> Option<WlSurface> {
        self.root_shell
            .as_ref()
            .and_then(|w| w.toplevel().map(|t| t.wl_surface().clone()))
    }

    pub(crate) fn active_phone_surface(&self) -> Option<WlSurface> {
        self.phone_tasks
            .first()
            .and_then(|t| t.window.toplevel().map(|t| t.wl_surface().clone()))
    }

    pub fn is_phone_task(&self, window: &Window) -> bool {
        self.phone_tasks.iter().any(|t| &t.window == window)
    }

    /// Migrates all desktop windows to the phone overview stack upon external display disconnection.
    /// Desktop windows are placed behind the active phone app so the user is never interrupted.
    pub fn migrate_desktop_surfaces_to_phone(&mut self) {
        let mut to_migrate = Vec::new();
        for window in self.space.elements() {
            if Some(window) == self.root_shell.as_ref() {
                continue;
            }
            if !self.is_phone_task(window) {
                to_migrate.push(window.clone());
            }
        }

        if to_migrate.is_empty() {
            return;
        }

        tracing::info!(count = to_migrate.len(), "Migrating desktop windows to Phone Overview");
        for window in to_migrate {
            let task_id = self.next_task_id;
            self.next_task_id += 1;
            if let Some(toplevel) = window.toplevel() {
                toplevel.with_pending_state(|state| {
                    state.size = Some((self.phone_logical_size.0, self.active_phone_app_height()).into());
                });
                toplevel.send_configure();
            }
            self.space.map_element(window.clone(), (0, APP_Y), false);
            // Insert behind foreground phone task so active mobile app is uninterrupted
            if self.phone_tasks.is_empty() {
                self.phone_tasks.push(PhoneTask { id: task_id, window, is_migrated_desktop: true, is_fullscreen: false });
            } else {
                self.phone_tasks.insert(1, PhoneTask { id: task_id, window, is_migrated_desktop: true, is_fullscreen: false });
            }
        }
        self.publish_phone_tasks();
    }

    /// Migrates desktop windows upon display disconnection.
    /// - If other external desktop displays remain connected, moves windows intersecting the
    ///   unplugged output over to the remaining desktop display without touching the phone screen.
    /// - If NO external displays remain, gracefully migrates all desktop windows to the phone overview.
    pub fn migrate_desktop_surfaces_from_output(&mut self, unplugged_output: &Output) {
        let remaining_desktop = self
            .external_outputs
            .values()
            .find(|o| *o != unplugged_output)
            .cloned();

        if let Some(target_output) = remaining_desktop {
            let target_geo = self
                .space
                .output_geometry(&target_output)
                .unwrap_or_else(|| Rectangle::new((412, 0).into(), (1920, 1080).into()));
            let unplugged_geo = self
                .space
                .output_geometry(unplugged_output)
                .unwrap_or_else(|| Rectangle::new((412, 0).into(), (1920, 1080).into()));

            let mut windows_to_move = Vec::new();
            for window in self.space.elements() {
                if Some(window) == self.root_shell.as_ref() || self.is_phone_task(window) {
                    continue;
                }
                if let Some(loc) = self.space.element_location(window) {
                    let win_rect = Rectangle::new(loc, window.geometry().size);
                    if win_rect.intersection(unplugged_geo).is_some() {
                        windows_to_move.push((window.clone(), loc));
                    }
                }
            }

            for (window, loc) in windows_to_move {
                let rel_x = (loc.x - unplugged_geo.loc.x).clamp(0, target_geo.size.w - 100);
                let rel_y = (loc.y - unplugged_geo.loc.y).clamp(0, target_geo.size.h - 100);
                let new_loc = (target_geo.loc.x + rel_x, target_geo.loc.y + rel_y);
                self.space.map_element(window, new_loc, false);
            }
        } else {
            // No external displays remaining: total disconnect
            self.migrate_desktop_surfaces_to_phone();
        }
    }

    /// Whether an app currently occupies the phone inset (Layer 1 is visible).
    /// Also true during a drag-down navigation gesture from Overview → App (fullscreen restore).
    pub(crate) fn phone_app_visible(&self) -> bool {
        if self.phone_tasks.is_empty() {
            return false;
        }
        self.shell_state.mode == PhoneMode::App
            // During Overview drag-down or settle animation, we render the app
            // so it animates smoothly expanding back to fullscreen.
            || (self.shell_state.mode == PhoneMode::Overview && (self.nav_gesture_active || self.is_nav_animating()))
    }

    /// Resolves the surface receiving input at `pos` on the phone output.
    /// Returns the surface and its origin in global compositor coordinates.
    pub(crate) fn phone_focus_under(
        &self,
        pos: Point<f64, smithay::utils::Logical>,
    ) -> Option<(WlSurface, Point<f64, smithay::utils::Logical>)> {
        let map_a = layer_map_for_output(&self.output_a);

        // 0. If device is locked, lockscreen overlay gets exclusive touch input
        // unless an incoming/active call is overriding the lockscreen.
        if self.shell_state.is_locked && !self.call_overrides_lockscreen() {
            if let Some(l) = map_a.layers().find(|l| l.layer() == Layer::Overlay && l.namespace() == "penumbra-lockscreen") {
                let geo = map_a.layer_geometry(l).unwrap_or_default();
                return Some((
                    l.wl_surface().clone(),
                    (geo.loc.x as f64, geo.loc.y as f64).into(),
                ));
            }
        }

        // 1. Overlay layer (highest priority - active when drawer is actually expanded/pulled down, or dialogs open)
        let overlay_active = self.shell_state.drawer_open
            || (self.shell_state.drawer_dragging && (self.shell_state.drawer_pull_dy > 42.0 || self.shell_state.drawer_progress > 0.05))
            || self.shell_state.power_dialog_open
            || self.shell_state.volume_modal_open;
        if overlay_active {
            if let Some(l) = map_a.layers_on(Layer::Overlay).rev().find(|l| {
                if l.namespace() == "penumbra-lockscreen" {
                    return false;
                }
                if let Some(geo) = map_a.layer_geometry(l) {
                    geo.to_f64().contains(pos)
                } else {
                    false
                }
            }) {
                let geo = map_a.layer_geometry(l).unwrap_or_default();
                return Some((
                    l.wl_surface().clone(),
                    (geo.loc.x as f64, geo.loc.y as f64).into(),
                ));
            }
        }

        // 2. Top layer: prioritize open on-screen keyboard over nav bar, and let app drawer receive bottom touches
        let (keyboard_open, osk_h_opt) = {
            let path = runtime_path(phone::SHELL_STATE_FILE).with_file_name("penumbra-keyboard-state");
            let content = std::fs::read_to_string(path).unwrap_or_default();
            let open = content.contains("open=1");
            let h = content
                .lines()
                .find_map(|line| line.strip_prefix("height="))
                .and_then(|v| v.trim().parse::<i32>().ok());
            (open, h)
        };
        let (_lw, lh) = self.phone_logical_size;
        let nav_y = lh - NAV_BAR_H;
        let effective_osk_h = osk_h_opt.unwrap_or(self.active_osk_height);
        if keyboard_open && effective_osk_h > 0 && pos.y >= (lh - effective_osk_h) as f64 {
            if let Some(l) = map_a.layers_on(Layer::Top).find(|l| l.namespace() == "penumbra-keyboard") {
                let geo = map_a.layer_geometry(l).unwrap_or_default();
                let local = (pos.x - geo.loc.x as f64, pos.y - geo.loc.y as f64);
                if let Some((surf, surf_loc)) = l.surface_under(local, WindowSurfaceType::ALL) {
                    return Some((
                        surf,
                        ((geo.loc.x + surf_loc.x) as f64, (geo.loc.y + surf_loc.y) as f64).into(),
                    ));
                }
                return Some((
                    l.wl_surface().clone(),
                    (geo.loc.x as f64, geo.loc.y as f64).into(),
                ));
            }
        }

        let is_fullscreen_app = self.is_active_phone_fullscreen();
        if let Some(l) = map_a.layer_under(Layer::Top, pos) {
            let ns = l.namespace();
            let skip_layer = (ns == "penumbra-keyboard"
                && (!keyboard_open || effective_osk_h <= 0 || pos.y < (lh - effective_osk_h) as f64))
                || (ns == "penumbra-nav-bar" && self.app_drawer_progress > 0.05)
                || (is_fullscreen_app && (ns == "penumbra-top-bar" || ns == "penumbra-nav-bar"));
            if !skip_layer {
                let geo = map_a.layer_geometry(l).unwrap_or_default();
                let popups: Vec<_> =
                    smithay::desktop::PopupManager::popups_for_surface(l.wl_surface()).collect();
                for (popup, popup_offset) in popups.into_iter().rev() {
                    let pop_loc = (geo.loc.x + popup_offset.x, geo.loc.y + popup_offset.y);
                    let pop_rel = (pos.x - pop_loc.0 as f64, pos.y - pop_loc.1 as f64);
                    if let Some((surf, surf_loc)) =
                        smithay::desktop::utils::under_from_surface_tree(
                            popup.wl_surface(),
                            pop_rel.into(),
                            (0, 0),
                            WindowSurfaceType::ALL,
                        )
                    {
                        return Some((
                            surf,
                            ((pop_loc.0 + surf_loc.x) as f64, (pop_loc.1 + surf_loc.y) as f64)
                                .into(),
                        ));
                    }
                }
                let local = (pos.x - geo.loc.x as f64, pos.y - geo.loc.y as f64);
                if let Some((surf, surf_loc)) = l.surface_under(local, WindowSurfaceType::ALL) {
                    return Some((
                        surf,
                        ((geo.loc.x + surf_loc.x) as f64, (geo.loc.y + surf_loc.y) as f64).into(),
                    ));
                }
                return Some((
                    l.wl_surface().clone(),
                    (geo.loc.x as f64, geo.loc.y as f64).into(),
                ));
            }
        }

        // 3. Normal window (running phone app in the inset, and its active popups)
        if self.phone_app_visible()
            && !self.shell_state.drawer_open
            && !self.shell_state.power_dialog_open
        {
            if let Some(task) = self.phone_tasks.first() {
                if let Some(toplevel) = task.window.toplevel() {
                    let geo_loc = task.window.geometry().loc;
                    let popups: Vec<_> =
                        smithay::desktop::PopupManager::popups_for_surface(toplevel.wl_surface())
                            .collect();
                    for (popup, popup_offset) in popups.into_iter().rev() {
                        let pop_loc = (popup_offset.x, APP_Y + popup_offset.y);
                        let pop_rel = (pos.x - pop_loc.0 as f64, pos.y - pop_loc.1 as f64);
                        if let Some((surf, surf_loc)) =
                            smithay::desktop::utils::under_from_surface_tree(
                                popup.wl_surface(),
                                pop_rel.into(),
                                (0, 0),
                                WindowSurfaceType::ALL,
                            )
                        {
                            return Some((
                                surf,
                                ((pop_loc.0 + surf_loc.x) as f64, (pop_loc.1 + surf_loc.y) as f64)
                                    .into(),
                            ));
                        }
                    }

                    let app_y = if task.is_fullscreen { 0 } else { APP_Y };
                    let in_app_inset = if task.is_fullscreen {
                        pos.y >= 0.0 && pos.y < lh as f64
                    } else {
                        pos.y >= APP_Y as f64 && pos.y < nav_y as f64
                    };
                    if in_app_inset {
                        let win_origin: Point<f64, smithay::utils::Logical> =
                            ((-geo_loc.x) as f64, (app_y - geo_loc.y) as f64).into();
                        let rel = pos - win_origin;
                        if let Some((surf, surf_loc)) =
                            task.window.surface_under(rel, WindowSurfaceType::ALL)
                        {
                            return Some((surf, win_origin + surf_loc.to_f64()));
                        }
                        return Some((toplevel.wl_surface().clone(), win_origin));
                    }
                }
            }
        }

        // 4. Bottom layer (respecting wl_surface input_region, e.g. penumbra-app-drawer)
        if let Some((surf, loc)) =
            Self::desktop_layer_under(&map_a, Layer::Bottom, (0, 0).into(), pos)
        {
            return Some((surf, loc));
        }

        // 5. Background layer (e.g. penumbra-homescreen)
        if let Some(l) = map_a.layer_under(Layer::Background, pos) {
            return Some((l.wl_surface().clone(), (0.0, 0.0).into()));
        }

        // 6. Legacy root_shell (if running legacy monolithic shell)
        self.root_surface().map(|s| (s, (0.0, 0.0).into()))
    }

    /// Returns the global bounding rectangle encompassing the phone display
    /// and all active external displays mapped in `space`.
    pub fn global_layout_bounds(&self) -> Rectangle<i32, smithay::utils::Logical> {
        let mut min_x = 0;
        let mut min_y = 0;
        let (mut max_x, mut max_y) = self.phone_logical_size;

        for output in self.external_outputs.values() {
            if let Some(geo) = self.space.output_geometry(output) {
                min_x = min_x.min(geo.loc.x);
                min_y = min_y.min(geo.loc.y);
                max_x = max_x.max(geo.loc.x + geo.size.w);
                max_y = max_y.max(geo.loc.y + geo.size.h);
            }
        }

        Rectangle::new(
            (min_x, min_y).into(),
            (max_x - min_x, max_y - min_y).into(),
        )
    }

    /// Resolves the surface receiving input at `pos` on external desktop displays.
    /// Hit-tests a specific `Layer` on an output, respecting each surface's Wayland `input_region`.
    fn desktop_layer_under(
        map: &LayerMap,
        layer: Layer,
        output_loc: Point<i32, smithay::utils::Logical>,
        rel_p: Point<f64, smithay::utils::Logical>,
    ) -> Option<(WlSurface, Point<f64, smithay::utils::Logical>)> {
        for l in map.layers_on(layer).rev() {
            let Some(geo) = map.layer_geometry(l) else {
                continue;
            };
            if !geo.to_f64().contains(rel_p) {
                continue;
            }
            let surf_rel = (rel_p.x - geo.loc.x as f64, rel_p.y - geo.loc.y as f64);
            if let Some((surf, loc)) = l.surface_under(surf_rel, WindowSurfaceType::ALL) {
                let global_loc: Point<f64, smithay::utils::Logical> = (
                    (output_loc.x + geo.loc.x + loc.x) as f64,
                    (output_loc.y + geo.loc.y + loc.y) as f64,
                )
                    .into();
                return Some((surf, global_loc));
            }
        }
        None
    }

    /// Returns true if an `Overlay` or `Top` layer-shell surface accepts input at global `pos`.
    #[cfg(feature = "native-drm")]
    pub(crate) fn has_desktop_top_or_overlay_at(
        &self,
        pos: Point<f64, smithay::utils::Logical>,
    ) -> bool {
        for output in self.external_outputs.values() {
            let Some(output_geo) = self.space.output_geometry(output) else {
                continue;
            };
            if !output_geo.to_f64().contains(pos) {
                continue;
            }
            let rel_p: Point<f64, smithay::utils::Logical> =
                (pos.x - output_geo.loc.x as f64, pos.y - output_geo.loc.y as f64).into();
            let map = layer_map_for_output(output);
            if Self::desktop_layer_under(&map, Layer::Overlay, output_geo.loc, rel_p).is_some()
                || Self::desktop_layer_under(&map, Layer::Top, output_geo.loc, rel_p).is_some()
            {
                return true;
            }
        }
        false
    }

    /// Hit-tests visible external desktop XDG windows in top-to-bottom z-order,
    /// skipping minimized windows and windows on inactive workspaces.
    pub(crate) fn desktop_window_under(
        &self,
        pos: Point<f64, smithay::utils::Logical>,
    ) -> Option<(Window, WlSurface, Point<f64, smithay::utils::Logical>)> {
        for window in self.space.elements().rev() {
            if Some(window) == self.root_shell.as_ref()
                || self.is_phone_task(window)
                || !self.is_desktop_window_visible(window)
            {
                continue;
            }
            let Some(loc) = self.space.element_location(window) else {
                continue;
            };
            if let Some(toplevel) = window.toplevel() {
                let win_geo = window.geometry();
                for (popup, popup_offset) in
                    smithay::desktop::PopupManager::popups_for_surface(toplevel.wl_surface())
                {
                    let pop_loc = (
                        loc.x + win_geo.loc.x + popup_offset.x,
                        loc.y + win_geo.loc.y + popup_offset.y,
                    );
                    let pop_rel = (pos.x - pop_loc.0 as f64, pos.y - pop_loc.1 as f64);
                    if let Some((surf, surf_loc)) =
                        smithay::desktop::utils::under_from_surface_tree(
                            popup.wl_surface(),
                            pop_rel.into(),
                            (0, 0),
                            WindowSurfaceType::ALL,
                        )
                    {
                        let global_loc: Point<f64, smithay::utils::Logical> = (
                            (pop_loc.0 + surf_loc.x) as f64,
                            (pop_loc.1 + surf_loc.y) as f64,
                        )
                            .into();
                        return Some((window.clone(), surf, global_loc));
                    }
                }
            }
            let rel = (pos.x - loc.x as f64, pos.y - loc.y as f64);
            if let Some((surf, surf_loc)) = window.surface_under(rel, WindowSurfaceType::ALL) {
                let global_loc: Point<f64, smithay::utils::Logical> = (
                    (loc.x + surf_loc.x) as f64,
                    (loc.y + surf_loc.y) as f64,
                )
                    .into();
                return Some((window.clone(), surf, global_loc));
            }
        }
        None
    }

    /// Iterates through active external outputs, layer-shell surfaces, and floating XDG windows in `space`.
    #[allow(dead_code)]
    pub(crate) fn desktop_focus_under(
        &self,
        pos: Point<f64, smithay::utils::Logical>,
    ) -> Option<(WlSurface, Point<f64, smithay::utils::Logical>)> {
        for output in self.external_outputs.values() {
            let Some(output_geo) = self.space.output_geometry(output) else {
                continue;
            };
            if !output_geo.to_f64().contains(pos) {
                continue;
            }

            let rel_p: Point<f64, smithay::utils::Logical> =
                (pos.x - output_geo.loc.x as f64, pos.y - output_geo.loc.y as f64).into();
            let map = layer_map_for_output(output);

            // 1. Overlay layer (highest priority - launcher/applets/lockscreen/popups)
            if let Some(hit) = Self::desktop_layer_under(&map, Layer::Overlay, output_geo.loc, rel_p) {
                return Some(hit);
            }

            // 2. Top layer (desktop panel, dock)
            if let Some(hit) = Self::desktop_layer_under(&map, Layer::Top, output_geo.loc, rel_p) {
                return Some(hit);
            }

            // 3. Floating desktop XDG application windows in `space`
            if let Some((_, surf, surf_loc)) = self.desktop_window_under(pos) {
                return Some((surf, surf_loc));
            }

            // 4. Bottom layer
            if let Some(hit) = Self::desktop_layer_under(&map, Layer::Bottom, output_geo.loc, rel_p) {
                return Some(hit);
            }

            // 5. Background layer (desktop wallpaper)
            if let Some(hit) =
                Self::desktop_layer_under(&map, Layer::Background, output_geo.loc, rel_p)
            {
                return Some(hit);
            }
        }

        None
    }

    /// Resolves the surface receiving input at global coordinates `pos` across all outputs.
    #[allow(dead_code)]
    pub(crate) fn focus_under(
        &self,
        pos: Point<f64, smithay::utils::Logical>,
    ) -> Option<(WlSurface, Point<f64, smithay::utils::Logical>)> {
        if pos.x < self.phone_logical_size.0 as f64 {
            self.phone_focus_under(pos)
        } else {
            self.desktop_focus_under(pos)
        }
    }

    /// Handles live window dragging across displays and output boundary transitions.
    pub fn handle_window_drag_motion(&mut self, window: &Window, target_loc: (i32, i32)) {
        let win_size = window.geometry().size;
        let center_x = target_loc.0 + win_size.w / 2;

        if center_x < PHONE_W {
            // Dragged across boundary into Phone Screen
            if !self.is_phone_task(window) {
                tracing::info!("Dragging window across boundary into Phone mobile task stack");
                let id = self.next_task_id;
                self.next_task_id += 1;
                if let Some(toplevel) = window.toplevel() {
                    toplevel.with_pending_state(|state| {
                        state.states.set(xdg_toplevel::State::Activated);
                        state.states.set(xdg_toplevel::State::Maximized);
                        state.size = Some((self.phone_logical_size.0, self.active_phone_app_height()).into());
                    });
                    toplevel.send_configure();
                }
                self.space.map_element(window.clone(), (0, APP_Y), false);
                self.phone_tasks.insert(0, PhoneTask {
                    id,
                    window: window.clone(),
                    is_migrated_desktop: false,
                    is_fullscreen: false,
                });
                self.shell_state.mode = PhoneMode::App;
                let _ = self.shell_state.save();
                self.publish_phone_tasks();
            }
        } else {
            // Dragged across boundary onto External Desktop Display
            if self.is_phone_task(window) {
                tracing::info!("Dragging window across boundary out to External Desktop");
                self.phone_tasks.retain(|t| &t.window != window);
                if let Some(toplevel) = window.toplevel() {
                    toplevel.with_pending_state(|state| {
                        state.states.set(xdg_toplevel::State::Activated);
                        state.states.unset(xdg_toplevel::State::Maximized);
                        state.size = Some((960, 640).into());
                    });
                    toplevel.send_configure();
                }
                self.space.map_element(window.clone(), target_loc, true);
                self.publish_phone_tasks();
            } else {
                let top_pad = if self.window_has_ssd(window) {
                    crate::decorations::SSD_TITLEBAR_H
                } else {
                    0
                };
                let out_geo = self
                    .external_outputs
                    .values()
                    .next()
                    .or(self.output_b.as_ref())
                    .and_then(|o| self.space.output_geometry(o))
                    .unwrap_or_else(|| Rectangle::new((PHONE_W, 0).into(), (1920, 1080).into()));
                let geo_loc_y = window.geometry().loc.y;
                let min_y = out_geo.loc.y + 36 + top_pad - geo_loc_y;
                let max_y = (out_geo.loc.y + out_geo.size.h - 64 - 24 - geo_loc_y).max(min_y);
                let clamped_loc = (target_loc.0, target_loc.1.clamp(min_y, max_y));
                self.space.map_element(window.clone(), clamped_loc, false);
            }
        }
    }

    /// Starts an interactive desktop window resize from `edges` at `pointer_loc`.
    pub fn start_window_resize(
        &mut self,
        window: Window,
        edges: xdg_toplevel::ResizeEdge,
        pointer_loc: Point<f64, smithay::utils::Logical>,
    ) {
        if self.is_phone_task(&window) || Some(&window) == self.root_shell.as_ref() {
            return;
        }
        let Some(loc) = self.space.element_location(&window) else {
            return;
        };
        let size = window.geometry().size;
        if size.w <= 0 || size.h <= 0 {
            return;
        }
        self.space.raise_element(&window, true);
        if let Some(toplevel) = window.toplevel() {
            let id = smithay::reexports::wayland_server::Resource::id(toplevel.wl_surface());
            self.pre_maximize_geometry.remove(&id);
            toplevel.with_pending_state(|state| {
                state.states.unset(xdg_toplevel::State::Maximized);
                state.states.set(xdg_toplevel::State::Resizing);
            });
            toplevel.send_configure();
        }
        self.window_resize = Some(WindowResizeState {
            window,
            edges,
            initial_window_loc: loc,
            initial_window_size: size,
            last_sent_size: size,
            initial_pointer_loc: pointer_loc,
        });
    }

    /// Updates an active interactive desktop window resize on pointer motion (COSMIC-style edge clamping).
    pub fn handle_window_resize_motion(
        &mut self,
        pos: Point<f64, smithay::utils::Logical>,
    ) {
        let Some(mut resize) = self.window_resize.take() else {
            return;
        };
        let dx = (pos.x - resize.initial_pointer_loc.x).round() as i32;
        let dy = (pos.y - resize.initial_pointer_loc.y).round() as i32;

        let mut new_w = resize.initial_window_size.w;
        let mut new_h = resize.initial_window_size.h;
        let mut new_x = resize.initial_window_loc.x;
        let mut new_y = resize.initial_window_loc.y;

        let (min_w, min_h, max_w, max_h) = resize
            .window
            .toplevel()
            .map(|t| {
                smithay::wayland::compositor::with_states(t.wl_surface(), |states| {
                    let mut cached = states
                        .cached_state
                        .get::<smithay::wayland::shell::xdg::SurfaceCachedState>();
                    let cur = cached.current();
                    let min_w = if cur.min_size.w > 0 { cur.min_size.w } else { 240 };
                    let min_h = if cur.min_size.h > 0 { cur.min_size.h } else { 160 };
                    let max_w = if cur.max_size.w > 0 { cur.max_size.w } else { i32::MAX };
                    let max_h = if cur.max_size.h > 0 { cur.max_size.h } else { i32::MAX };
                    (min_w.max(240), min_h.max(160), max_w, max_h)
                })
            })
            .unwrap_or((240, 160, i32::MAX, i32::MAX));

        use xdg_toplevel::ResizeEdge as E;
        match resize.edges {
            E::Left | E::TopLeft | E::BottomLeft => {
                let clamped_w = (resize.initial_window_size.w - dx).clamp(min_w, max_w);
                new_x = (resize.initial_window_loc.x + (resize.initial_window_size.w - clamped_w))
                    .max(PHONE_W);
                new_w = (resize.initial_window_loc.x + resize.initial_window_size.w) - new_x;
            }
            E::Right | E::TopRight | E::BottomRight => {
                new_w = (resize.initial_window_size.w + dx).clamp(min_w, max_w);
            }
            _ => {}
        }
        match resize.edges {
            E::Top | E::TopLeft | E::TopRight => {
                let out_top = self
                    .external_outputs
                    .values()
                    .next()
                    .or(self.output_b.as_ref())
                    .and_then(|o| self.space.output_geometry(o))
                    .map(|g| g.loc.y)
                    .unwrap_or(0);
                let min_top_y = out_top + if self.window_has_ssd(&resize.window) {
                    36 + crate::decorations::SSD_TITLEBAR_H
                } else {
                    36
                };
                let clamped_h = (resize.initial_window_size.h - dy).clamp(min_h, max_h);
                new_y = (resize.initial_window_loc.y + (resize.initial_window_size.h - clamped_h))
                    .max(min_top_y);
                new_h = (resize.initial_window_loc.y + resize.initial_window_size.h) - new_y;
            }
            E::Bottom | E::BottomLeft | E::BottomRight => {
                new_h = (resize.initial_window_size.h + dy).clamp(min_h, max_h);
            }
            _ => {}
        }

        let target_size: smithay::utils::Size<i32, smithay::utils::Logical> = (new_w, new_h).into();
        self.space.map_element(resize.window.clone(), (new_x, new_y), false);

        if target_size != resize.last_sent_size {
            if let Some(toplevel) = resize.window.toplevel() {
                toplevel.with_pending_state(|state| {
                    state.states.set(xdg_toplevel::State::Resizing);
                    state.size = Some(target_size);
                });
                toplevel.send_configure();
            }
            resize.last_sent_size = target_size;
        }
        self.window_resize = Some(resize);
    }

    /// Completes an active interactive desktop window resize.
    pub fn finish_window_resize(&mut self) {
        if let Some(resize) = self.window_resize.take() {
            if let Some(toplevel) = resize.window.toplevel() {
                toplevel.with_pending_state(|state| {
                    state.states.unset(xdg_toplevel::State::Resizing);
                });
                toplevel.send_configure();
            }
        }
    }

    /// Returns true if a desktop layer-shell surface at `pos` wants keyboard focus.
    #[cfg(feature = "native-drm")]
    pub(crate) fn desktop_layer_allows_keyboard(
        &self,
        pos: Point<f64, smithay::utils::Logical>,
    ) -> bool {
        use smithay::wayland::shell::wlr_layer::KeyboardInteractivity;
        for output in self.external_outputs.values() {
            let Some(output_geo) = self.space.output_geometry(output) else {
                continue;
            };
            if !output_geo.to_f64().contains(pos) {
                continue;
            }
            let rel_p: Point<f64, smithay::utils::Logical> =
                (pos.x - output_geo.loc.x as f64, pos.y - output_geo.loc.y as f64).into();
            let map = layer_map_for_output(output);
            for layer in [Layer::Overlay, Layer::Top] {
                for ls in map.layers_on(layer).rev() {
                    if let Some(geo) = map.layer_geometry(ls) {
                        if geo.to_f64().contains(rel_p) {
                            let local = (rel_p.x - geo.loc.x as f64, rel_p.y - geo.loc.y as f64);
                            if ls.surface_under(local, WindowSurfaceType::ALL).is_some() {
                                return ls.cached_state().keyboard_interactivity != KeyboardInteractivity::None;
                            }
                        }
                    }
                }
            }
        }
        false
    }

    /// Advances all navigation and overview spring animations in lockstep.
    pub(crate) fn advance_animations(&mut self) {
        let now = Instant::now();
        let dt = if let Some(last) = self.last_nav_spring_tick {
            now.duration_since(last).as_secs_f64().clamp(0.001, 0.05)
        } else {
            0.016
        };
        self.last_nav_spring_tick = Some(now);
        self.advance_nav_spring(dt);
        self.advance_overview_scroll(dt);
        if self.boot_splash.is_active() {
            let map_a = layer_map_for_output(&self.output_a);
            let has_bg = map_a.layers_on(Layer::Background).next().is_some();
            let has_top = map_a.layers_on(Layer::Top).next().is_some();
            drop(map_a);
            if self.boot_splash.update(has_bg && has_top) {
                self.primary_dirty = true;
            }
        }
    }

    /// Eases the animated overview carousel towards the shell's target index.
    /// While the user drags, it tracks the finger 1:1; on release it decelerates
    /// using Material 3 Expressive spring physics into a magnetic lock.
    pub(crate) fn advance_overview_scroll(&mut self, dt: f64) {
        if self.shell_state.is_dragging {
            self.overview_scroll = self.shell_state.overview_scroll;
            self.overview_scroll_spring = None;
        } else if let Some(ref mut spring) = self.overview_scroll_spring {
            spring.step_analytical(dt);
            self.overview_scroll = spring.position;
            let is_settled = spring.is_settled(0.005, 0.05);
            let target = spring.target;
            if is_settled {
                self.overview_scroll = target;
                self.overview_scroll_spring = None;
                self.shell_state.overview_scroll = target;
                self.shell_state.overview_index = target.round().max(0.0) as usize;
                let _ = self.shell_state.save();
            }
        } else {
            let target = self.shell_state.overview_scroll;
            let scroll_diff = target - self.overview_scroll;
            if scroll_diff.abs() > 0.001 {
                self.overview_scroll += scroll_diff * 0.18;
                self.primary_dirty = true;
            } else {
                self.overview_scroll = target;
            }
        }
    }

    /// Returns true if a navigation gesture or spring settling animation is currently active.
    pub(crate) fn is_nav_animating(&self) -> bool {
        self.nav_gesture_active
            || self.nav_spring.is_some()
            || self.overview_scroll_spring.is_some()
            || self.nav_gesture_progress > 0.001
            || self.nav_switch_active
            || self.nav_switch_spring.is_some()
            || self.nav_switch_dx.abs() > 0.5
            || (self.shell_state.overview_scroll - self.overview_scroll).abs() > 0.001
    }

    /// Advances the inertial spring solver governing Overview / Home / Fullscreen
    /// and horizontal Quick Switch window cycling transitions.
    pub(crate) fn advance_nav_spring(&mut self, dt: f64) {
        // 1. Advance vertical gesture spring
        if let Some(ref mut spring) = self.nav_spring {
            self.primary_dirty = true;
            spring.step_analytical(dt);
            self.nav_gesture_progress = spring.position.clamp(0.0, 1.15);

            if spring.is_settled_default() {
                let target = self.nav_target.take();
                self.nav_spring = None;
                match target {
                    Some(NavigationTarget::Overview) => {
                        self.nav_gesture_progress = 0.0;
                        self.shell_state.mode = PhoneMode::Overview;
                        let _ = self.shell_state.save();
                    }
                    Some(NavigationTarget::Home) => {
                        self.nav_gesture_progress = 0.0;
                        self.nav_gesture_dy = 0.0;
                        self.set_phone_home();
                    }
                    _ => {
                        let target_id = self.phone_tasks.get(self.shell_state.overview_index).map(|t| t.id);
                        self.nav_gesture_progress = 0.0;
                        self.nav_gesture_dy = 0.0;
                        self.shell_state.mode = PhoneMode::App;
                        self.shell_state.overview_index = 0;
                        self.shell_state.overview_scroll = 0.0;
                        self.overview_scroll = 0.0;
                        if let Some(id) = target_id {
                            self.focus_task_by_id(id);
                        }
                        let _ = self.shell_state.save();
                    }
                }
            }
        }

        // 2. Advance horizontal Quick Switch card transition spring
        if let Some(ref mut spring) = self.nav_switch_spring {
            self.primary_dirty = true;
            spring.step_analytical(dt);
            self.nav_switch_dx = spring.position;

            if spring.is_settled(2.0, 20.0) {
                self.commit_pending_nav_switch();
            }
        }
    }

    /// Commits any in-flight horizontal app switch immediately so interrupted swipes
    /// cannot leave `nav_switch_dx` or `nav_switch_target` out of sync with `phone_tasks`.
    pub(crate) fn commit_pending_nav_switch(&mut self) {
        let had_pending = self.nav_switch_spring.is_some()
            || self.nav_switch_target.is_some()
            || self.nav_switch_active
            || self.nav_switch_dx.abs() > 0.5;
        if !had_pending {
            return;
        }
        let target = self.nav_switch_target.take();
        self.nav_switch_spring = None;
        self.nav_switch_active = false;
        self.nav_switch_dx = 0.0;
        match target {
            Some(NavigationTarget::NextApp) => {
                if self.phone_tasks.len() > 1 {
                    let task = self.phone_tasks.remove(0);
                    self.phone_tasks.push(task);
                }
            }
            Some(NavigationTarget::PrevApp) => {
                if self.phone_tasks.len() > 1 {
                    let task = self.phone_tasks.pop().unwrap();
                    self.phone_tasks.insert(0, task);
                }
            }
            _ => return,
        }
        self.shell_state.mode = PhoneMode::App;
        self.shell_state.overview_index = 0;
        self.shell_state.overview_scroll = 0.0;
        self.overview_scroll = 0.0;
        self.primary_dirty = true;
        let _ = self.shell_state.save();
        self.publish_phone_tasks();
        if let Some(first) = self.phone_tasks.first() {
            let serial = smithay::utils::SERIAL_COUNTER.next_serial();
            if let Some(toplevel) = first.window.toplevel() {
                toplevel.with_pending_state(|state| {
                    state.states.set(xdg_toplevel::State::Activated);
                    state.states.set(xdg_toplevel::State::Maximized);
                    state.size = Some((self.phone_logical_size.0, self.active_phone_app_height()).into());
                });
                toplevel.send_configure();
                let surf = toplevel.wl_surface().clone();
                if let Some(keyboard) = self.seat.get_keyboard() {
                    keyboard.set_focus(self, Some(surf), serial);
                }
            }
        }
    }

    /// Reads shell state + commands and publishes the phone task list.
    pub(crate) fn poll_shell_ipc(&mut self) {
        self.poll_desktop_cmd_ipc();
        if let Ok(s) = std::fs::read_to_string(runtime_path("penumbra-app-drawer-progress")) {
            if let Ok(p) = s.trim().parse::<f64>() {
                let clamped = p.clamp(0.0, 1.0);
                if (clamped - self.app_drawer_progress).abs() > 0.0005 {
                    self.app_drawer_progress = clamped;
                    self.primary_dirty = true;
                }
            }
        }
        let incoming_state = if let Some(sock) = &self.state_socket {
            let mut latest = None;
            while let Some((st, _seq)) = sock.try_recv() {
                latest = Some(st);
            }
            latest
        } else {
            None
        };

        let has_state_file = runtime_path(phone::SHELL_STATE_BIN).exists() || runtime_path(phone::SHELL_STATE_FILE).exists();
        if incoming_state.is_some() || has_state_file {
            let new_state = incoming_state.unwrap_or_else(ShellState::load);

            if !self.is_native {
                if new_state.nav_switch_active && new_state.nav_gesture_active {
                    // Real-time horizontal Quick Switch drag
                    self.nav_switch_active = true;
                    self.nav_switch_dx = new_state.nav_gesture_dx;
                    self.nav_switch_vx = new_state.nav_gesture_vx;
                    self.nav_switch_spring = None;
                    self.nav_gesture_active = false;
                    self.nav_spring = None;
                } else if self.nav_switch_active && !new_state.nav_gesture_active {
                    // Horizontal contact released -> launch lateral switch spring
                    self.nav_switch_active = false;
                    let dx = new_state.nav_gesture_dx;
                    let vx = new_state.nav_gesture_vx;
                    let target = arbitrate_horizontal_release(dx, vx, PHONE_W as f64);
                    let target_dx = match target {
                        NavigationTarget::NextApp => -(PHONE_W as f64),
                        NavigationTarget::PrevApp => PHONE_W as f64,
                        _ => 0.0,
                    };
                    let mut spring = SpringSolver::horizontal_switch();
                    spring.reset(dx);
                    spring.set_target(target_dx);
                    spring.set_velocity(vx.clamp(-3000.0, 3000.0));
                    self.nav_switch_spring = Some(spring);
                    self.nav_switch_target = Some(target);
                    self.last_nav_spring_tick = Some(Instant::now());
                } else if new_state.nav_gesture_active {
                    // Real-time vertical drag
                    self.nav_gesture_active = true;
                    self.nav_switch_active = false;
                    self.nav_gesture_progress = new_state.nav_gesture_progress;
                    self.nav_gesture_dy = new_state.nav_gesture_dy;
                    self.nav_gesture_vy = new_state.nav_gesture_vy;
                    self.nav_spring = None;
                } else if self.nav_gesture_active {
                    // Vertical contact released -> arbitrate into Home, Overview, or Fullscreen
                    self.nav_gesture_active = false;
                    let target = arbitrate_release(
                        self.nav_gesture_progress,
                        self.nav_gesture_vy,
                    );
                    let target_pos = match target {
                        NavigationTarget::Overview | NavigationTarget::Home => 1.0,
                        _ => 0.0,
                    };
                    let mut spring = match target {
                        NavigationTarget::Home => SpringSolver::home_dismiss(),
                        _ => SpringSolver::overview(),
                    };
                    spring.reset(self.nav_gesture_progress);
                    spring.set_target(target_pos);
                    let denom = (PHONE_H as f64) * 0.45;
                    let v_norm = if denom > 0.0 { (-self.nav_gesture_vy / denom).clamp(-15.0, 15.0) } else { 0.0 };
                    spring.set_velocity(v_norm);
                    self.nav_spring = Some(spring);
                    self.nav_target = Some(target);
                    self.last_nav_spring_tick = Some(Instant::now());
                self.primary_dirty = true;
                }
            }

            if new_state != self.shell_state {
                if self.is_native {
                    // In native mode the compositor owns navigation/overview/drawer-drag state;
                    // only accept shell-owned modal/lock/close flags so stale IPC snapshots
                    // cannot revert an in-flight app switch or re-show Overview behind an app.
                    self.shell_state.is_locked = new_state.is_locked;
                    self.shell_state.power_dialog_open = new_state.power_dialog_open;
                    self.shell_state.volume_modal_open = new_state.volume_modal_open;
                    if !self.shell_state.drawer_dragging && !new_state.drawer_open {
                        self.shell_state.drawer_open = false;
                        self.shell_state.drawer_progress = 0.0;
                        self.shell_state.drawer_pull_dy = 0.0;
                    }
                } else if self.shell_state.mode == PhoneMode::Overview
                    && new_state.mode == PhoneMode::Overview
                    && self.shell_state.is_dragging
                {
                    // Retain in-memory drag position
                } else {
                    info!("Shell state changed: {:?}", new_state);
                    self.shell_state = new_state;
                }
            }
        }

        // Consume display scale reload trigger from penumbra-settings
        let disp_reload_path = runtime_path("penumbra-display-reload");
        if disp_reload_path.exists() {
            let _ = std::fs::remove_file(&disp_reload_path);
            let (mobile_scale, ext_scales) = phone::read_displays_scale_config();
            let refresh = self
                .output_a
                .current_mode()
                .map(|m| m.refresh)
                .unwrap_or(60_000);
            let rot_path = if let Ok(cfg) = std::env::var("XDG_CONFIG_HOME") {
                std::path::PathBuf::from(cfg).join("penumbra/rotation")
            } else if let Ok(home) = std::env::var("HOME") {
                std::path::PathBuf::from(home).join(".config/penumbra/rotation")
            } else {
                std::path::PathBuf::from("/etc/penumbra/rotation")
            };
            let rot_transform = match std::fs::read_to_string(rot_path).ok().as_deref().map(str::trim) {
                Some("90") => smithay::utils::Transform::_90,
                Some("180") => smithay::utils::Transform::_180,
                Some("270") => smithay::utils::Transform::_270,
                _ => smithay::utils::Transform::Normal,
            };
            let (base_w, base_h) = phone::scaled_logical_size(self.phone_physical_size, mobile_scale);
            let (logical_w, logical_h) = match rot_transform {
                smithay::utils::Transform::_90 | smithay::utils::Transform::_270 => (base_h, base_w),
                _ => (base_w, base_h),
            };
            self.phone_logical_size = (logical_w, logical_h);
            self.rotation_anim_start = Some(std::time::Instant::now());
            let new_mode_a = smithay::output::Mode {
                size: self.phone_physical_size.into(),
                refresh,
            };
            self.output_a.set_preferred(new_mode_a);
            self.output_a.change_current_state(
                Some(new_mode_a),
                Some(rot_transform),
                Some(output_scale_from_f64(mobile_scale)),
                None,
            );
            layer_map_for_output(&self.output_a).arrange();
            let app_h = (logical_h - (PHONE_H - APP_H)).max(1);
            for task in &self.phone_tasks {
                if let Some(toplevel) = task.window.toplevel() {
                    let surf = toplevel.wl_surface().clone();
                    self.output_a.enter(&surf);
                    let target_sz = if task.is_fullscreen { (logical_w, logical_h) } else { (logical_w, app_h) };
                    toplevel.with_pending_state(|state| {
                        state.states.set(xdg_toplevel::State::Activated);
                        state.states.set(xdg_toplevel::State::Maximized);
                        if task.is_fullscreen {
                            state.states.set(xdg_toplevel::State::Fullscreen);
                        }
                        state.size = Some(target_sz.into());
                    });
                    toplevel.send_configure();
                }
            }
            self.primary_dirty = true;
            tracing::info!(logical_w, logical_h, "Display reload applied to Output A");
            for (name, ext_out) in &self.external_outputs {
                let ext_scale = ext_scales
                    .iter()
                    .find(|(c, _)| c == name)
                    .map(|(_, s)| *s)
                    .unwrap_or(1.0);
                let s = if (ext_scale - ext_scale.round()).abs() < 0.01 {
                    smithay::output::Scale::Integer(ext_scale.round() as i32)
                } else {
                    smithay::output::Scale::Fractional(ext_scale)
                };
                ext_out.change_current_state(None, None, Some(s), None);
                layer_map_for_output(ext_out).arrange();
            }
            info!(mobile_scale, "Reloaded mobile & external display scaling from displays.toml");
        }

        // Consume one-shot commands (rename is atomic w.r.t. concurrent appends).
        let cmd_path = runtime_path(phone::SHELL_CMD_FILE);
        let processing = cmd_path.with_extension("processing");
        if std::fs::rename(&cmd_path, &processing).is_ok() {
            let text = std::fs::read_to_string(&processing).unwrap_or_default();
            let _ = std::fs::remove_file(&processing);
            for cmd in parse_commands(&text) {
                self.apply_shell_command(cmd);
            }
        }

        self.phone_tasks.retain(|t| t.window.alive());

        if self.phone_tasks.is_empty() && (self.shell_state.mode == PhoneMode::App || self.shell_state.mode == PhoneMode::Overview) {
            info!("All phone tasks closed -> returning to Home mode");
            self.shell_state.mode = PhoneMode::Home;
            self.shell_state.overview_index = 0;
            self.shell_state.overview_scroll = 0.0;
            self.overview_scroll = 0.0;
            let _ = self.shell_state.save();
        }

        self.publish_phone_tasks();
    }

    pub fn publish_phone_tasks(&mut self) {
        let mut listing = String::new();
        for task in &self.phone_tasks {
            let (app_id, title) = task
                .window
                .toplevel()
                .map(|t| {
                    with_states(t.wl_surface(), |states| {
                        states
                            .data_map
                            .get::<XdgToplevelSurfaceData>()
                            .and_then(|d| d.lock().ok())
                            .map(|d| {
                                (
                                    d.app_id.clone().unwrap_or_default(),
                                    d.title.clone().unwrap_or_default(),
                                )
                            })
                            .unwrap_or_default()
                    })
                })
                .unwrap_or_default();
            let display_title = if task.is_migrated_desktop {
                if title.is_empty() {
                    "🖥 Desktop Session".to_string()
                } else if !title.starts_with("🖥") {
                    format!("🖥 Desktop Session • {}", title)
                } else {
                    title
                }
            } else {
                title
            };
            listing.push_str(&task_line(task.id, &app_id, &display_title));
        }
        if listing != self.last_tasks_published {
            let _ = write_atomic(&runtime_path(phone::WINDOWS_FILE), &listing);
            self.last_tasks_published = listing;
        }

        // Publish open external desktop windows for penumbra-desktop-shell dock integration
        let focused_surf = self.seat.get_keyboard().and_then(|kb| kb.current_focus());
        let mut desktop_listing = String::new();
        for window in self.space.elements() {
            if Some(window) == self.root_shell.as_ref() || self.is_phone_task(window) {
                continue;
            }
            if let Some(t) = window.toplevel() {
                let id = smithay::reexports::wayland_server::Resource::id(t.wl_surface());
                let is_minimized = self.minimized_desktop_windows.contains(&id);
                let is_focused = !is_minimized
                    && focused_surf.as_ref() == Some(t.wl_surface());
                let (app_id, title) = with_states(t.wl_surface(), |states| {
                    states
                        .data_map
                        .get::<XdgToplevelSurfaceData>()
                        .and_then(|d| d.lock().ok())
                        .map(|d| {
                            (
                                d.app_id.clone().unwrap_or_default(),
                                d.title.clone().unwrap_or_default(),
                            )
                        })
                        .unwrap_or_default()
                });
                if !app_id.is_empty() || !title.is_empty() {
                    let clean_title = title.replace(['\n', '\r', '\t'], " ");
                    desktop_listing.push_str(&format!(
                        "{}\t{}\t{}\n",
                        app_id,
                        clean_title,
                        if is_focused { "1" } else { "0" }
                    ));
                }
            }
        }
        let desktop_path = runtime_path("penumbra-desktop-windows");
        let existing_desktop = std::fs::read_to_string(&desktop_path).unwrap_or_default();
        if desktop_listing != existing_desktop {
            let _ = write_atomic(&desktop_path, &desktop_listing);
        }
    }

    pub fn constrain_popup_geometry(
        &self,
        surface: &PopupSurface,
        positioner: &PositionerState,
    ) -> Rectangle<i32, smithay::utils::Logical> {
        let mut parent_offset: Point<i32, smithay::utils::Logical> = (0, 0).into();
        let mut root_surf = surface.get_parent_surface();
        while let Some(ref ps) = root_surf {
            if let Some(smithay::desktop::PopupKind::Xdg(parent_xdg)) = self.popups.find_popup(ps) {
                let pgeo = parent_xdg.with_pending_state(|s| s.geometry);
                parent_offset += pgeo.loc;
                root_surf = parent_xdg.get_parent_surface();
            } else {
                break;
            }
        }

        if let Some(ref root) = root_surf {
            if self
                .phone_tasks
                .iter()
                .any(|t| t.window.toplevel().is_some_and(|tl| tl.wl_surface() == root))
            {
                let app_h = self.active_phone_app_height();
                let target = Rectangle::new(
                    (-parent_offset.x, -parent_offset.y).into(),
                    (self.phone_logical_size.0, app_h).into(),
                );
                return positioner.get_unconstrained_geometry(target);
            }

            if let Some(win) = self
                .space
                .elements()
                .find(|w| w.toplevel().is_some_and(|tl| tl.wl_surface() == root))
            {
                if let Some(win_loc) = self.space.element_location(win) {
                    let out_geo = self
                        .external_outputs
                        .values()
                        .next()
                        .or(self.output_b.as_ref())
                        .and_then(|o| self.space.output_geometry(o))
                        .unwrap_or_else(|| Rectangle::new((PHONE_W, 0).into(), (1920, 1080).into()));
                    let win_geo = win.geometry();
                    let target = Rectangle::new(
                        (
                            out_geo.loc.x - (win_loc.x + win_geo.loc.x + parent_offset.x),
                            (out_geo.loc.y + 36) - (win_loc.y + win_geo.loc.y + parent_offset.y),
                        )
                            .into(),
                        (out_geo.size.w, (out_geo.size.h - 36 - 64).max(200)).into(),
                    );
                    return positioner.get_unconstrained_geometry(target);
                }
            }
        }

        positioner.get_geometry()
    }
    /// Returns `true` if a desktop window belongs to the active workspace and is not minimized.
    pub fn is_desktop_window_visible(&self, window: &Window) -> bool {
        let Some(toplevel) = window.toplevel() else {
            return true;
        };
        let id = smithay::reexports::wayland_server::Resource::id(toplevel.wl_surface());
        if self.minimized_desktop_windows.contains(&id) {
            return false;
        }
        let ws = self.desktop_window_workspaces.get(&id).copied().unwrap_or(1);
        ws == self.active_desktop_workspace
    }

    pub fn switch_desktop_workspace(&mut self, ws: u8) {
        let ws = ws.clamp(1, 4);
        if self.active_desktop_workspace != ws {
            self.active_desktop_workspace = ws;
            let _ = write_atomic(&runtime_path("penumbra-desktop-workspace"), &ws.to_string());
            tracing::info!("Desktop workspace switched to {}", ws);
        }
    }

    pub fn focus_desktop_app(&mut self, app_id_query: &str) {
        let q = app_id_query.trim().to_lowercase();
        if q.is_empty() {
            return;
        }
        let target = self
            .space
            .elements()
            .filter(|w| Some(*w) != self.root_shell.as_ref() && !self.is_phone_task(w))
            .find(|w| {
                w.toplevel()
                    .map(|t| {
                        with_states(t.wl_surface(), |states| {
                            states
                                .data_map
                                .get::<XdgToplevelSurfaceData>()
                                .and_then(|d| d.lock().ok())
                                .map(|d| {
                                    let aid = d.app_id.as_deref().unwrap_or("").to_lowercase();
                                    let title = d.title.as_deref().unwrap_or("").to_lowercase();
                                    (!aid.is_empty() && (aid == q || q.contains(&aid) || aid.contains(&q)))
                                        || (!title.is_empty() && (title.contains(&q) || q.contains(&title)))
                                })
                                .unwrap_or(false)
                        })
                    })
                    .unwrap_or(false)
            })
            .cloned();

        if let Some(window) = target {
            if let Some(toplevel) = window.toplevel() {
                let id = smithay::reexports::wayland_server::Resource::id(toplevel.wl_surface());
                self.minimized_desktop_windows.remove(&id);
                let ws = self.desktop_window_workspaces.get(&id).copied().unwrap_or(1);
                self.switch_desktop_workspace(ws);
                self.space.raise_element(&window, true);
                let serial = smithay::utils::SERIAL_COUNTER.next_serial();
                if let Some(kb) = self.seat.get_keyboard() {
                    kb.set_focus(self, Some(toplevel.wl_surface().clone()), serial);
                }
            }
        }
    }

    pub fn close_focused_desktop_window(&mut self) {
        let focused = self.seat.get_keyboard().and_then(|kb| kb.current_focus());
        if let Some(surf) = focused {
            let matched = self
                .space
                .elements()
                .filter(|w| Some(*w) != self.root_shell.as_ref() && !self.is_phone_task(w))
                .find(|w| w.toplevel().map(|t| t.wl_surface() == &surf).unwrap_or(false))
                .cloned();
            if let Some(win) = matched {
                if let Some(t) = win.toplevel() {
                    t.send_close();
                }
            }
        }
    }

    pub fn window_has_ssd(&self, window: &Window) -> bool {
        if !self.is_convergence_active || Some(window) == self.root_shell.as_ref() || self.is_phone_task(window) {
            return false;
        }
        window
            .toplevel()
            .map(|t| {
                let state = t.current_state();
                let is_fullscreen = state
                    .states
                    .contains(xdg_toplevel::State::Fullscreen);
                let is_client_side = state.decoration_mode == Some(DecorationMode::ClientSide);
                !is_fullscreen && !is_client_side
            })
            .unwrap_or(false)
    }

    pub fn toggle_maximize_window(&mut self, window: &Window) {
        if let Some(t) = window.toplevel().cloned() {
            let id = smithay::reexports::wayland_server::Resource::id(t.wl_surface());
            if self.pre_maximize_geometry.contains_key(&id) {
                self.unmaximize_request(t);
            } else {
                self.maximize_request(t);
            }
        }
    }

    pub fn minimize_window(&mut self, window: &Window) {
        if let Some(t) = window.toplevel().cloned() {
            self.minimize_request(t);
        }
    }

    pub fn toggle_maximize_focused_desktop_window(&mut self) {
        let focused = self.seat.get_keyboard().and_then(|kb| kb.current_focus());
        let Some(surf) = focused else { return; };
        let matched = self
            .space
            .elements()
            .filter(|w| Some(*w) != self.root_shell.as_ref() && !self.is_phone_task(w))
            .find(|w| w.toplevel().map(|t| t.wl_surface() == &surf).unwrap_or(false))
            .cloned();
        if let Some(win) = matched {
            if let Some(t) = win.toplevel().cloned() {
                let id = smithay::reexports::wayland_server::Resource::id(t.wl_surface());
                if self.pre_maximize_geometry.contains_key(&id) {
                    self.unmaximize_request(t);
                } else {
                    self.maximize_request(t);
                }
            }
        }
    }

    pub fn cycle_desktop_window(&mut self) {
        let visible: Vec<Window> = self
            .space
            .elements()
            .filter(|w| {
                Some(*w) != self.root_shell.as_ref()
                    && !self.is_phone_task(w)
                    && self.is_desktop_window_visible(w)
            })
            .cloned()
            .collect();
        if visible.len() >= 2 {
            // Raise the bottom-most visible window to the top (Alt+Tab cycle)
            let next = visible[0].clone();
            self.space.raise_element(&next, true);
            if let Some(t) = next.toplevel() {
                let serial = smithay::utils::SERIAL_COUNTER.next_serial();
                if let Some(kb) = self.seat.get_keyboard() {
                    kb.set_focus(self, Some(t.wl_surface().clone()), serial);
                }
            }
        }
    }

    pub fn poll_desktop_cmd_ipc(&mut self) {
        let cmd_path = runtime_path("penumbra-desktop-cmd");
        if let Ok(content) = std::fs::read_to_string(&cmd_path) {
            let _ = std::fs::remove_file(&cmd_path);
            for line in content.lines() {
                let line = line.trim();
                if let Some(ws_str) = line.strip_prefix("switch_workspace:") {
                    if let Ok(ws) = ws_str.trim().parse::<u8>() {
                        self.switch_desktop_workspace(ws);
                    }
                } else if let Some(app) = line.strip_prefix("focus_app:") {
                    self.focus_desktop_app(app);
                } else if let Some(app) = line.strip_prefix("toggle_app:") {
                    let q = app.trim().to_lowercase();
                    let focused_surf = self.seat.get_keyboard().and_then(|kb| kb.current_focus());
                    let is_currently_focused = focused_surf.as_ref().is_some_and(|fs| {
                        self.space.elements().any(|w| {
                            Some(w) != self.root_shell.as_ref()
                                && !self.is_phone_task(w)
                                && self.is_desktop_window_visible(w)
                                && w.toplevel().is_some_and(|t| {
                                    t.wl_surface() == fs
                                        && with_states(t.wl_surface(), |states| {
                                            states
                                                .data_map
                                                .get::<XdgToplevelSurfaceData>()
                                                .and_then(|d| d.lock().ok())
                                                .is_some_and(|d| {
                                                    let aid = d.app_id.as_deref().unwrap_or("").to_lowercase();
                                                    let title = d.title.as_deref().unwrap_or("").to_lowercase();
                                                    let q_base = q.strip_suffix(".desktop").unwrap_or(&q);
                                                    let aid_base = aid.strip_suffix(".desktop").unwrap_or(&aid);
                                                    (!aid_base.is_empty() && (aid_base == q_base || q_base.contains(aid_base) || aid_base.contains(q_base)))
                                                        || (!title.is_empty() && (title.contains(q_base) || q_base.contains(&title)))
                                                })
                                        })
                                })
                        })
                    });
                    if is_currently_focused {
                        if let Some(fs) = focused_surf {
                            let target = self.space.elements().find_map(|w| {
                                w.toplevel().filter(|t| t.wl_surface() == &fs).cloned()
                            });
                            if let Some(t) = target {
                                self.minimize_request(t);
                            }
                        }
                    } else {
                        self.focus_desktop_app(app);
                    }
                } else if line == "close_focused" {
                    self.close_focused_desktop_window();
                } else if line == "toggle_maximize_focused" {
                    self.toggle_maximize_focused_desktop_window();
                }
            }
        }
    }

    pub fn set_phone_home(&mut self) {
        self.shell_state.mode = PhoneMode::Home;
        self.shell_state.overview_index = 0;
        self.shell_state.overview_scroll = 0.0;
        self.overview_scroll = 0.0;
        self.primary_dirty = true;
        let _ = self.shell_state.save();
        let serial = smithay::utils::SERIAL_COUNTER.next_serial();
        if let Some(keyboard) = self.seat.get_keyboard() {
            keyboard.set_focus(self, None, serial);
        }
    }

    /// Checks if any connected Wayland application currently has an active text input focus.
    pub fn is_text_input_active(&self) -> bool {
        let mut active = false;
        self.seat.text_input().with_active_text_input(|_, _| {
            active = true;
        });
        active
    }

    /// Reactively detects transitions in text input focus and notifies virtual keyboard daemons.
    pub fn update_text_input_state(&mut self) {
        let active = self.is_text_input_active();
        if active != self.last_text_input_active {
            self.last_text_input_active = active;
            penumbra_services::osk::set_configured_osk_visible(Some(active));
            let focused_app = self
                .seat
                .get_keyboard()
                .and_then(|k| k.current_focus())
                .map(|surf| {
                    smithay::wayland::compositor::with_states(&surf, |states| {
                        states
                            .data_map
                            .get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>()
                            .and_then(|d| d.lock().ok())
                            .and_then(|d| d.app_id.clone())
                            .unwrap_or_default()
                    })
                    .to_ascii_lowercase()
                })
                .unwrap_or_default();
            let purpose = if focused_app.contains("foot")
                || focused_app.contains("terminal")
                || focused_app.contains("alacritty")
                || focused_app.contains("kitty")
                || focused_app.contains("wezterm")
                || focused_app.contains("console")
            {
                "terminal"
            } else if focused_app.contains("firefox")
                || focused_app.contains("chromium")
                || focused_app.contains("browser")
            {
                "url"
            } else if focused_app.contains("calls") {
                "phone"
            } else {
                "normal"
            };
            let ctx_path = runtime_path("penumbra-keyboard-context");
            let _ = std::fs::write(
                ctx_path,
                format!("purpose={purpose}\ntext_input_active={active}\napp_id={focused_app}\n"),
            );
            info!(active, purpose, "Text input active state changed -> notified configured OSK");
        }
    }

    pub fn bind_vkbd_socket() -> Option<std::os::unix::net::UnixDatagram> {
        let path = runtime_path("penumbra-vkbd.sock");
        let _ = std::fs::remove_file(&path);
        match std::os::unix::net::UnixDatagram::bind(&path) {
            Ok(sock) => {
                let _ = sock.set_nonblocking(true);
                info!("Bound virtual keyboard IPC socket at {:?}", path);
                Some(sock)
            }
            Err(err) => {
                tracing::warn!(?err, "Failed to bind virtual keyboard IPC socket");
                None
            }
        }
    }

    pub fn poll_vkbd_ipc(&mut self) {
        let Some(ref sock) = self.vkbd_socket else {
            return;
        };
        let mut events = Vec::new();
        let mut utf8_commits: Vec<String> = Vec::new();
        let mut buf = [0u8; 256];
        while let Ok((n, _)) = sock.recv_from(&mut buf) {
            if let Ok(s) = std::str::from_utf8(&buf[..n]) {
                let trimmed = s.trim_end_matches(&['\r', '\n'][..]);
                if let Some(text) = trimmed.strip_prefix("utf8:") {
                    if !text.is_empty() {
                        utf8_commits.push(text.to_string());
                    }
                } else if let Some((code_str, val_str)) = trimmed.trim().split_once(':') {
                    if let (Ok(code), Ok(val)) = (code_str.parse::<u32>(), val_str.parse::<i32>()) {
                        events.push((code, val));
                    }
                }
            }
        }
        for text in utf8_commits {
            let mut committed = false;
            self.seat.text_input().with_active_text_input(|ti, _| {
                ti.commit_string(Some(text.clone()));
                committed = true;
            });
            if committed {
                self.seat.text_input().done(false);
            } else if let Some(keyboard) = self.seat.get_keyboard() {
                // Fallback for clients without text-input-v3 (e.g. foot terminal):
                // ISO 14755 Ctrl+Shift+U <hex> Enter
                for ch in text.chars() {
                    let hex = format!("{:x}", ch as u32);
                    let mut seq: Vec<(u32, i32)> = vec![(29, 1), (42, 1), (22, 1), (22, 0), (42, 0), (29, 0)];
                    for h in hex.chars() {
                        let code = match h {
                            '0' => 11, '1' => 2, '2' => 3, '3' => 4, '4' => 5,
                            '5' => 6, '6' => 7, '7' => 8, '8' => 9, '9' => 10,
                            'a' => 30, 'b' => 48, 'c' => 46, 'd' => 32, 'e' => 18, 'f' => 33,
                            _ => continue,
                        };
                        seq.push((code, 1));
                        seq.push((code, 0));
                    }
                    seq.push((28, 1));
                    seq.push((28, 0));
                    for (code, val) in seq {
                        let state = if val == 0 {
                            smithay::backend::input::KeyState::Released
                        } else {
                            smithay::backend::input::KeyState::Pressed
                        };
                        let serial = smithay::utils::SERIAL_COUNTER.next_serial();
                        keyboard.input::<(), _>(
                            self,
                            smithay::input::keyboard::Keycode::new(code + 8),
                            state,
                            serial,
                            0,
                            |_, _, _| FilterResult::Forward,
                        );
                    }
                }
            }
        }
        if events.is_empty() {
            return;
        }
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        for (code, val) in events {
            let state = if val == 0 {
                smithay::backend::input::KeyState::Released
            } else {
                smithay::backend::input::KeyState::Pressed
            };
            let serial = smithay::utils::SERIAL_COUNTER.next_serial();
            keyboard.input::<(), _>(
                self,
                smithay::input::keyboard::Keycode::new(code + 8),
                state,
                serial,
                0,
                |_, _, _| FilterResult::Forward,
            );
        }
    }

    pub fn active_phone_app_height(&self) -> i32 {
        let (_, lh) = self.phone_logical_size;
        ((lh - (PHONE_H - APP_H)) - self.active_osk_height).max(120)
    }

    pub fn is_active_phone_fullscreen(&self) -> bool {
        self.phone_app_visible()
            && self.shell_state.mode == PhoneMode::App
            && !self.is_nav_animating()
            && !self.nav_gesture_active
            && !self.nav_switch_active
            && self.nav_switch_spring.is_none()
            && self.phone_tasks.first().map(|t| t.is_fullscreen).unwrap_or(false)
    }

    /// Dynamically resizes the active phone application window when an OSK layer surface
    /// activates or deactivates on Output A.
    pub fn update_osk_window_layout(&mut self) {
        let (keyboard_open, configured_osk_h) = {
            let path = runtime_path(phone::SHELL_STATE_FILE).with_file_name("penumbra-keyboard-state");
            let content = std::fs::read_to_string(path).unwrap_or_default();
            let open = content.contains("open=1");
            let h = content
                .lines()
                .find_map(|line| line.strip_prefix("height="))
                .and_then(|v| v.trim().parse::<i32>().ok())
                .filter(|&h| h > 0);
            (open, h)
        };
        let mut osk_h = 0i32;
        {
            let map_a = layer_map_for_output(&self.output_a);
            for l in map_a.layers() {
                let ns = l.namespace().to_lowercase();
                let is_penumbra_osk = ns == "penumbra-keyboard";
                let is_third_party_osk = ns.contains("squeekboard")
                    || ns.contains("phosh-osk")
                    || ns.contains("stevia")
                    || ns.contains("osk")
                    || ns.contains("maliit")
                    || ns.contains("wvkbd");
                if is_penumbra_osk {
                    if keyboard_open {
                        let h = configured_osk_h
                            .unwrap_or_else(|| map_a.layer_geometry(l).map(|g| g.size.h).unwrap_or(280));
                        osk_h = osk_h.max(h.clamp(0, 500));
                    }
                } else if is_third_party_osk {
                    let h = map_a.layer_geometry(l).map(|g| g.size.h).unwrap_or(0);
                    let has_buffer = l.bbox().size.h > 0;
                    if has_buffer && h > 0 {
                        // penumbra-nav-bar already reserves NAV_BAR_H (32px) via exclusive_zone,
                        // so third-party OSKs sit directly above the nav bar with full height `h`.
                        osk_h = osk_h.max(h.clamp(0, 500));
                    }
                }
            }
        }
        if osk_h != self.active_osk_height {
            self.active_osk_height = osk_h;
            self.primary_dirty = true;
            let target_h = self.active_phone_app_height();
            info!(osk_h, target_h, "OSK height changed -> resizing active phone window");
            let phone_w = self.phone_logical_size.0;
            let phone_h = self.phone_logical_size.1;
            if let Some(first) = self.phone_tasks.first() {
                let is_fs = first.is_fullscreen;
                if let Some(toplevel) = first.window.toplevel() {
                    toplevel.with_pending_state(|state| {
                        state.size = Some(if is_fs { (phone_w, phone_h) } else { (phone_w, target_h) }.into());
                    });
                    toplevel.send_configure();
                }
            }
        }
    }

    pub fn call_overrides_lockscreen(&self) -> bool {
        if self.shell_state.mode != PhoneMode::App {
            return false;
        }
        let Some(first) = self.phone_tasks.first() else {
            return false;
        };
        (self.incoming_call_active && first.is_calls_app())
            || (self.alarm_alert_active && first.is_clock_app())
    }

    pub fn focus_task_by_id(&mut self, id: u32) {
        if let Some(idx) = self.phone_tasks.iter().position(|t| t.id == id) {
            let task = self.phone_tasks.remove(idx);
            self.phone_tasks.insert(0, task);
            self.overview_scroll = 0.0;
            self.nav_gesture_active = false;
            self.nav_gesture_progress = 0.0;
            self.nav_gesture_dy = 0.0;
            self.nav_spring = None;
            self.nav_target = None;
            self.nav_switch_active = false;
            self.nav_switch_dx = 0.0;
            self.nav_switch_spring = None;
            self.shell_state.overview_scroll = 0.0;
            self.shell_state.overview_index = 0;
            self.shell_state.mode = PhoneMode::App;
            self.shell_state.drawer_open = false;
            self.primary_dirty = true;
            let _ = self.shell_state.save();
            self.publish_phone_tasks();

            let serial = smithay::utils::SERIAL_COUNTER.next_serial();
            let phone_w = self.phone_logical_size.0;
            let phone_h = self.phone_logical_size.1;
            let app_h = self.active_phone_app_height();
            if let Some(first) = self.phone_tasks.first() {
                let is_fs = first.is_fullscreen;
                let window = first.window.clone();
                if let Some(toplevel) = window.toplevel() {
                    toplevel.with_pending_state(|state| {
                        state.states.set(xdg_toplevel::State::Activated);
                        state.states.set(xdg_toplevel::State::Maximized);
                        if is_fs {
                            state.states.set(xdg_toplevel::State::Fullscreen);
                            state.size = Some((phone_w, phone_h).into());
                        } else {
                            state.states.unset(xdg_toplevel::State::Fullscreen);
                            state.size = Some((phone_w, app_h).into());
                        }
                    });
                    toplevel.send_configure();
                    let surf = toplevel.wl_surface().clone();
                    self.output_a.enter(&surf);
                    if let Some(keyboard) = self.seat.get_keyboard() {
                        keyboard.set_focus(self, Some(surf), serial);
                    }
                }
            }
        }
    }

    pub fn close_task_by_id(&mut self, id: u32) {
        if let Some(pos) = self.phone_tasks.iter().position(|t| t.id == id) {
            let task = self.phone_tasks.remove(pos);
            if let Some(t) = task.window.toplevel() {
                t.send_close();
            }
            if self.phone_tasks.is_empty() {
                self.shell_state.mode = PhoneMode::Home;
                self.shell_state.overview_index = 0;
                self.shell_state.overview_scroll = 0.0;
                self.overview_scroll = 0.0;
            } else {
                self.shell_state.overview_index =
                    self.shell_state.overview_index.min(self.phone_tasks.len() - 1);
                self.shell_state.overview_scroll = self.shell_state.overview_index as f64;
                self.overview_scroll = self.shell_state.overview_scroll;
            }
            let _ = self.shell_state.save();
            self.publish_phone_tasks();
        }
    }

    fn apply_shell_command(&mut self, cmd: ShellCommand) {
        info!("Shell command: {:?}", cmd);
        match cmd {
            ShellCommand::Focus(id) => {
                self.focus_task_by_id(id);
            }
            ShellCommand::FocusApp(app) => {
                if self.screen_blanked {
                    self.toggle_screen_blanking();
                }
                let needle = app.to_lowercase();
                if let Some(id) = self
                    .phone_tasks
                    .iter()
                    .find(|t| {
                        let aid = t.app_id().to_lowercase();
                        aid.contains(&needle) || (needle == "penumbra-calls" && aid.contains("calls"))
                    })
                    .map(|t| t.id)
                {
                    self.focus_task_by_id(id);
                }
            }
            ShellCommand::Close(id) => {
                self.close_task_by_id(id);
            }
            ShellCommand::CloseAll => {
                for task in self.phone_tasks.drain(..) {
                    if let Some(t) = task.window.toplevel() {
                        t.send_close();
                    }
                }
                self.shell_state.mode = PhoneMode::Home;
                self.shell_state.overview_index = 0;
                self.shell_state.overview_scroll = 0.0;
                self.overview_scroll = 0.0;
                let _ = self.shell_state.save();
                self.publish_phone_tasks();
            }
            ShellCommand::Back => {
                self.trigger_back();
            }
            ShellCommand::PowerDialog => {
                self.show_power_dialog();
            }
            ShellCommand::ScreenToggle => {
                self.toggle_screen_blanking();
            }
            ShellCommand::IncomingCall(active) => {
                self.incoming_call_active = active;
                if active {
                    if self.screen_blanked {
                        self.toggle_screen_blanking();
                    }
                    self.shell_state.drawer_open = false;
                    self.shell_state.drawer_progress = 0.0;
                    self.shell_state.power_dialog_open = false;
                    self.app_drawer_progress = 0.0;
                    if let Some(id) = self
                        .phone_tasks
                        .iter()
                        .find(|t| t.is_calls_app())
                        .map(|t| t.id)
                    {
                        self.focus_task_by_id(id);
                    }
                }
                self.primary_dirty = true;
            }
            ShellCommand::AlarmAlert(active) => {
                self.alarm_alert_active = active;
                if active {
                    if self.screen_blanked {
                        self.toggle_screen_blanking();
                    }
                    self.shell_state.drawer_open = false;
                    self.shell_state.drawer_progress = 0.0;
                    self.shell_state.power_dialog_open = false;
                    self.app_drawer_progress = 0.0;
                    if let Some(id) = self
                        .phone_tasks
                        .iter()
                        .find(|t| t.is_clock_app())
                        .map(|t| t.id)
                    {
                        self.focus_task_by_id(id);
                    }
                }
                self.primary_dirty = true;
            }
        }
    }

    pub fn trigger_back(&mut self) {
        info!("Executing system-wide back action");
        if self.shell_state.power_dialog_open {
            self.shell_state.power_dialog_open = false;
            let _ = self.shell_state.save();
            return;
        }

        if self.shell_state.drawer_open {
            self.shell_state.drawer_open = false;
            let _ = self.shell_state.save();
            return;
        }

        if self.app_drawer_progress > 0.1 {
            self.app_drawer_progress = 0.0;
            let _ = std::fs::write(runtime_path("penumbra-app-drawer-progress"), "0.0");
            self.primary_dirty = true;
            return;
        }

        if self.shell_state.mode == PhoneMode::Overview {
            self.shell_state.mode = PhoneMode::Home;
            let _ = self.shell_state.save();
            return;
        }

        if self.shell_state.mode == PhoneMode::App {
            self.send_escape_to_active();
        }
    }

    pub fn send_escape_to_active(&mut self) {
        let is_browser = self
            .phone_tasks
            .first()
            .map(|t| {
                let id = t.app_id().to_lowercase();
                id.contains("firefox")
                    || id.contains("chromium")
                    || id.contains("chrome")
                    || id.contains("epiphany")
                    || id.contains("falkon")
                    || id.contains("qutebrowser")
                    || id.contains("brave")
            })
            .unwrap_or(false);
        // XKB keycodes add the standard +8 offset to Linux evdev codes (KEY_BACK=158, KEY_ESC=1).
        let xkb_keycode = Keycode::new(if is_browser { 158 + 8 } else { 1 + 8 });

        if let Some(keyboard) = self.seat.get_keyboard() {
            if let Some(_focus) = keyboard.current_focus() {
                let serial = smithay::utils::SERIAL_COUNTER.next_serial();
                let time = 0;
                keyboard.input::<(), _>(
                    self,
                    xkb_keycode,
                    smithay::backend::input::KeyState::Pressed,
                    serial,
                    time,
                    |_, _, _| FilterResult::Forward,
                );
                keyboard.input::<(), _>(
                    self,
                    xkb_keycode,
                    smithay::backend::input::KeyState::Released,
                    serial,
                    time + 10,
                    |_, _, _| FilterResult::Forward,
                );
            }
        }
    }

    pub fn show_power_dialog(&mut self) {
        info!("Showing system Power Dialog");
        self.shell_state.power_dialog_open = true;
        self.primary_dirty = true;
        let _ = self.shell_state.save();
    }

    pub fn adjust_volume(&mut self, delta: f32) {
        let cur = read_volume_pactl().unwrap_or(self.shell_state.volume_level);
        let new_vol = (cur + delta).clamp(0.0, 1.0);
        let pct = (new_vol * 100.0).round() as u32;
        info!("Adjusting volume by {:.2} -> {:.2} ({}%)", delta, new_vol, pct);
        let _ = std::process::Command::new("pactl")
            .args(["set-sink-volume", "@DEFAULT_SINK@", &format!("{pct}%")])
            .spawn();
        self.shell_state.volume_level = new_vol;
        self.shell_state.volume_modal_open = true;
        self.primary_dirty = true;
        let _ = self.shell_state.save();
    }

    pub fn toggle_screen_blanking(&mut self) {
        let backlight_dir = std::fs::read_dir("/sys/class/backlight")
            .ok()
            .and_then(|entries| {
                entries
                    .flatten()
                    .map(|e| e.path())
                    .find(|p| p.join("brightness").exists())
            });
        let blank_flag_path = crate::phone::runtime_path("penumbra-screen-blanked");
        if self.screen_blanked {
            let restore = if self.saved_brightness > 0 { self.saved_brightness } else { 1023 };
            info!("Unblanking screen, restoring brightness to {}", restore);
            let _ = std::fs::write(&blank_flag_path, "0");
            if let Some(ref dir) = backlight_dir {
                let _ = std::fs::write(dir.join("bl_power"), "0");
                let _ = std::fs::write(dir.join("brightness"), restore.to_string());
            }
            self.screen_blanked = false;
            self.primary_dirty = true;
            self.external_dirty = true;
            if self.shell_state.is_locked {
                let _ = std::fs::write("/tmp/penumbra-lock.cmd", "lock\n");
            }
        } else {
            if let Some(ref dir) = backlight_dir {
                if let Ok(cur_str) = std::fs::read_to_string(dir.join("brightness")) {
                    if let Ok(cur) = cur_str.trim().parse::<u32>() {
                        if cur > 0 {
                            self.saved_brightness = cur;
                        }
                    }
                }
            }
            info!("Blanking screen (turning off backlight)");
            let _ = std::fs::write(&blank_flag_path, "1");
            if let Some(ref dir) = backlight_dir {
                let _ = std::fs::write(dir.join("brightness"), "0");
                let _ = std::fs::write(dir.join("bl_power"), "4");
            }
            self.screen_blanked = true;
            if let Some(touch) = self.seat.get_touch() {
                touch.cancel(self);
            }

            // Lock device on screen blank unless user explicitly chose "none" (no lock screen)
            let home = std::env::var("HOME").unwrap_or_else(|_| "/home/user".to_string());
            let sec_file = std::path::PathBuf::from(home).join(".config/penumbra/security.json");
            let should_lock = if let Ok(s) = std::fs::read_to_string(&sec_file) {
                let compact: String = s.chars().filter(|c| !c.is_whitespace()).collect();
                !compact.contains("\"lock_type\":\"none\"")
            } else {
                // Default is Swipe to unlock
                true
            };
            if should_lock {
                info!("Screen blanked and lock enabled -> locking device");
                self.shell_state.is_locked = true;
                let _ = self.shell_state.save();
                let _ = std::fs::write("/tmp/penumbra-lock.cmd", "lock\n");
            }
        }
    }
}

fn read_volume_pactl() -> Option<f32> {
    let output = std::process::Command::new("pactl")
        .args(["get-sink-volume", "@DEFAULT_SINK@"])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    let pct_idx = text.find('%')?;
    let prefix = &text[..pct_idx];
    let start = prefix
        .rfind(|c: char| !c.is_ascii_digit())
        .map(|i| i + 1)
        .unwrap_or(0);
    let pct = prefix[start..].trim().parse::<f32>().ok()?;
    Some((pct / 100.0).clamp(0.0, 1.0))
}

impl BufferHandler for PenumbraServerState {
    fn buffer_destroyed(&mut self, _buffer: &wl_buffer::WlBuffer) {}
}

impl smithay::wayland::dmabuf::DmabufHandler for PenumbraServerState {
    fn dmabuf_state(&mut self) -> &mut smithay::wayland::dmabuf::DmabufState {
        &mut self.dmabuf_state
    }

    fn dmabuf_imported(
        &mut self,
        _global: &smithay::wayland::dmabuf::DmabufGlobal,
        _dmabuf: smithay::backend::allocator::dmabuf::Dmabuf,
        notifier: smithay::wayland::dmabuf::ImportNotifier,
    ) {
        let _ = notifier.successful::<PenumbraServerState>();
    }
}

impl XdgShellHandler for PenumbraServerState {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell_state
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        let window_count = self.space.elements().count();

        // 1. Root Shell Window (penumbra-shell legacy monolithic) - only if app_id matches
        let is_legacy_shell = with_states(surface.wl_surface(), |states| {
            states
                .data_map
                .get::<XdgToplevelSurfaceData>()
                .and_then(|d| d.lock().ok())
                .map(|d| d.app_id.as_deref() == Some("penumbra-shell"))
                .unwrap_or(false)
        });

        if is_legacy_shell && self.root_shell.is_none() {
            let shell_width = if self.is_convergence_active {
                1692
            } else {
                412
            };
            info!(
                "Routing Penumbra Shell root surface: {}x915 across canvas",
                shell_width
            );
            surface.with_pending_state(|state| {
                state.states.set(xdg_toplevel::State::Activated);
                state.size = Some((shell_width, 915).into());
            });
            surface.send_configure();

            let window = Window::new_wayland_window(surface);
            self.space.map_element(window.clone(), (0, 0), true);
            self.root_shell = Some(window);
            return;
        }

        // 2. Client Application Windows (routed to Phone or Desktop depending on launcher)
        let runtime_dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".to_string());
        let target_file = Path::new(&runtime_dir).join("penumbra-target-output");
        let target_output = if target_file.exists() {
            let content = std::fs::read_to_string(&target_file).unwrap_or_default();
            let _ = std::fs::remove_file(&target_file);
            content.trim().to_string()
        } else {
            "phone".to_string()
        };

        if target_output == "phone" || !self.is_convergence_active {
            let phone_w = self.phone_logical_size.0;
            let app_h = self.active_phone_app_height();
            info!(
                "Routing application to Output A [Phone Screen]: {}x{} at (0, {}) inside system insets",
                phone_w, app_h, APP_Y
            );
            surface.with_pending_state(|state| {
                state.states.set(xdg_toplevel::State::Activated);
                // Maximized makes GTK/Qt drop CSD shadows so content fills the inset exactly.
                state.states.set(xdg_toplevel::State::Maximized);
                state.size = Some((phone_w, app_h).into());
            });
            surface.send_configure();

            let window = Window::new_wayland_window(surface);
            // Kept in the space for commit/refresh bookkeeping; rendering and input on
            // the phone output are handled explicitly by the layer passes.
            self.space.map_element(window.clone(), (0, APP_Y), false);
            let id = self.next_task_id;
            self.next_task_id += 1;
            let window_clone = window.clone();
            self.phone_tasks.insert(0, PhoneTask { id, window, is_migrated_desktop: false, is_fullscreen: false });

            // Automatically switch to App mode and save state
            self.shell_state.mode = PhoneMode::App;
            self.shell_state.overview_index = 0;
            self.shell_state.overview_scroll = 0.0;
            self.overview_scroll = 0.0;
            self.shell_state.drawer_open = false;
            let _ = self.shell_state.save();
            self.publish_phone_tasks();

            let serial = smithay::utils::SERIAL_COUNTER.next_serial();
            if let Some(toplevel) = window_clone.toplevel() {
                let surf = toplevel.wl_surface().clone();
                self.output_a.enter(&surf);
                if let Some(keyboard) = self.seat.get_keyboard() {
                    keyboard.set_focus(self, Some(surf), serial);
                }
            }
        } else {
            info!(
                "Routing application to Output B [External Desktop]: floating inside usable zone"
            );
            let mut offset_x = 414 + 60;
            let mut offset_y = 60;
            let mut win_w = 800;
            let mut win_h = 600;

            if let Some(ref out_b) = self.output_b {
                let map_b = layer_map_for_output(out_b);
                let usable_zone = map_b.non_exclusive_zone();
                info!(
                    "Output B layer-shell usable non-exclusive zone: {:?}",
                    usable_zone
                );

                let max_w = (usable_zone.size.w - 80).max(400);
                let max_h = (usable_zone.size.h - 80).max(300);
                win_w = win_w.min(max_w);
                win_h = win_h.min(max_h);

                let app_idx = window_count.saturating_sub(1);
                let out_geo = self
                    .space
                    .output_geometry(out_b)
                    .unwrap_or_else(|| Rectangle::new((PHONE_W, 0).into(), (1920, 1080).into()));
                offset_x = out_geo.loc.x + usable_zone.loc.x + 40 + ((app_idx as i32 * 35) % 300);
                offset_y = out_geo.loc.y
                    + usable_zone.loc.y.max(36)
                    + crate::decorations::SSD_TITLEBAR_H
                    + ((app_idx as i32 * 30) % 150);
            }

            surface.with_pending_state(|state| {
                state.states.set(xdg_toplevel::State::Activated);
                state.size = Some((win_w, win_h).into());
            });
            surface.send_configure();

            let window = Window::new_wayland_window(surface);
            self.space.map_element(window, (offset_x, offset_y), true);
        }
    }

    fn new_popup(&mut self, surface: PopupSurface, positioner: PositionerState) {
        let geo = self.constrain_popup_geometry(&surface, &positioner);
        surface.with_pending_state(|state| {
            state.geometry = geo;
            state.positioner = positioner;
        });
        if let Err(err) = self
            .popups
            .track_popup(smithay::desktop::PopupKind::from(surface.clone()))
        {
            tracing::warn!("Failed to track popup: {err}");
        }
        let _ = surface.send_configure();
    }

    fn grab(&mut self, _surface: PopupSurface, _seat: wl_seat::WlSeat, _serial: Serial) {}

    fn reposition_request(
        &mut self,
        surface: PopupSurface,
        positioner: PositionerState,
        token: u32,
    ) {
        let geo = self.constrain_popup_geometry(&surface, &positioner);
        surface.with_pending_state(|state| {
            state.geometry = geo;
            state.positioner = positioner;
        });
        surface.send_repositioned(token);
        let _ = surface.send_configure();
    }

    fn move_request(
        &mut self,
        surface: ToplevelSurface,
        _seat: wl_seat::WlSeat,
        _serial: Serial,
    ) {
        let matched = self
            .space
            .elements()
            .find(|w| w.toplevel().map(|t| t == &surface).unwrap_or(false))
            .cloned();
        if let Some(window) = matched {
            if let Some(loc) = self.space.element_location(&window) {
                self.space.raise_element(&window, true);
                self.window_drag = Some(WindowDragState {
                    window,
                    initial_window_loc: loc,
                    initial_pointer_loc: self.pointer_location,
                });
            }
        }
    }

    fn resize_request(
        &mut self,
        surface: ToplevelSurface,
        _seat: wl_seat::WlSeat,
        _serial: Serial,
        edges: xdg_toplevel::ResizeEdge,
    ) {
        let matched = self
            .space
            .elements()
            .find(|w| w.toplevel().map(|t| t == &surface).unwrap_or(false))
            .cloned();
        if let Some(window) = matched {
            self.start_window_resize(window, edges, self.pointer_location);
        }
    }

    fn maximize_request(&mut self, surface: ToplevelSurface) {
        let matched = self
            .space
            .elements()
            .find(|w| w.toplevel().map(|t| t == &surface).unwrap_or(false))
            .cloned();
        let Some(window) = matched else { return; };
        if self.is_phone_task(&window) || Some(&window) == self.root_shell.as_ref() {
            return;
        }
        let id = smithay::reexports::wayland_server::Resource::id(surface.wl_surface());
        if !self.pre_maximize_geometry.contains_key(&id) {
            let loc = self.space.element_location(&window).unwrap_or((PHONE_W + 40, 48).into());
            let size = window.geometry().size;
            self.pre_maximize_geometry.insert(id, (loc, size));
        }
        let out_geo = self
            .external_outputs
            .values()
            .next()
            .or(self.output_b.as_ref())
            .and_then(|o| self.space.output_geometry(o))
            .unwrap_or_else(|| Rectangle::new((PHONE_W, 0).into(), (1920, 1080).into()));
        let top_inset = if self.window_has_ssd(&window) {
            36 + crate::decorations::SSD_TITLEBAR_H
        } else {
            36
        };
        let geo_loc_y = window.geometry().loc.y;
        let work_loc = (out_geo.loc.x, out_geo.loc.y + top_inset - geo_loc_y);
        let work_size: smithay::utils::Size<i32, smithay::utils::Logical> =
            (out_geo.size.w, (out_geo.size.h - top_inset - 64).max(200)).into();
        surface.with_pending_state(|state| {
            state.states.set(smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State::Maximized);
            state.size = Some(work_size);
        });
        surface.send_configure();
        self.space.map_element(window, work_loc, true);
    }

    fn unmaximize_request(&mut self, surface: ToplevelSurface) {
        let matched = self
            .space
            .elements()
            .find(|w| w.toplevel().map(|t| t == &surface).unwrap_or(false))
            .cloned();
        let Some(window) = matched else { return; };
        let id = smithay::reexports::wayland_server::Resource::id(surface.wl_surface());
        let (loc, size) = self
            .pre_maximize_geometry
            .remove(&id)
            .unwrap_or(((PHONE_W + 80, 64).into(), (1024, 680).into()));
        surface.with_pending_state(|state| {
            state.states.unset(smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State::Maximized);
            state.size = Some(size);
        });
        surface.send_configure();
        self.space.map_element(window, loc, true);
    }

    fn minimize_request(&mut self, surface: ToplevelSurface) {
        let id = smithay::reexports::wayland_server::Resource::id(surface.wl_surface());
        self.minimized_desktop_windows.insert(id);

        let had_focus = self
            .seat
            .get_keyboard()
            .and_then(|kb| kb.current_focus())
            .is_some_and(|s| &s == surface.wl_surface());
        if had_focus {
            let next_surf = self
                .space
                .elements()
                .rev()
                .filter(|w| {
                    Some(*w) != self.root_shell.as_ref()
                        && !self.is_phone_task(w)
                        && self.is_desktop_window_visible(w)
                })
                .find_map(|w| w.toplevel().map(|t| t.wl_surface().clone()));
            let serial = smithay::utils::SERIAL_COUNTER.next_serial();
            if let Some(kb) = self.seat.get_keyboard() {
                kb.set_focus(self, next_surf, serial);
            }
        }
    }

    fn fullscreen_request(
        &mut self,
        surface: ToplevelSurface,
        _output: Option<WlOutput>,
    ) {
        if let Some(task) = self
            .phone_tasks
            .iter_mut()
            .find(|t| t.window.toplevel().map(|tl| tl == &surface).unwrap_or(false))
        {
            task.is_fullscreen = true;
            let (w, h) = self.phone_logical_size;
            surface.with_pending_state(|state| {
                state.states.set(xdg_toplevel::State::Fullscreen);
                state.states.set(xdg_toplevel::State::Maximized);
                state.states.set(xdg_toplevel::State::Activated);
                state.size = Some((w, h).into());
            });
            surface.send_configure();
            self.primary_dirty = true;
            tracing::info!(w, h, "Phone task entered fullscreen mode");
            return;
        }
        let matched = self
            .space
            .elements()
            .find(|w| w.toplevel().map(|t| t == &surface).unwrap_or(false))
            .cloned();
        let Some(window) = matched else { return; };
        if Some(&window) == self.root_shell.as_ref() {
            return;
        }
        let id = smithay::reexports::wayland_server::Resource::id(surface.wl_surface());
        if !self.pre_maximize_geometry.contains_key(&id) {
            let loc = self.space.element_location(&window).unwrap_or((PHONE_W + 40, 48).into());
            let size = window.geometry().size;
            self.pre_maximize_geometry.insert(id, (loc, size));
        }
        let out_geo = self
            .external_outputs
            .values()
            .next()
            .or(self.output_b.as_ref())
            .and_then(|o| self.space.output_geometry(o))
            .unwrap_or_else(|| Rectangle::new((PHONE_W, 0).into(), (1920, 1080).into()));
        surface.with_pending_state(|state| {
            state.states.set(xdg_toplevel::State::Fullscreen);
            state.size = Some(out_geo.size);
        });
        surface.send_configure();
        self.space.map_element(window, out_geo.loc, true);
    }

    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        if let Some(task) = self
            .phone_tasks
            .iter_mut()
            .find(|t| t.window.toplevel().map(|tl| tl == &surface).unwrap_or(false))
        {
            task.is_fullscreen = false;
            let w = self.phone_logical_size.0;
            let h = self.active_phone_app_height();
            surface.with_pending_state(|state| {
                state.states.unset(xdg_toplevel::State::Fullscreen);
                state.states.set(xdg_toplevel::State::Maximized);
                state.states.set(xdg_toplevel::State::Activated);
                state.size = Some((w, h).into());
            });
            surface.send_configure();
            self.primary_dirty = true;
            tracing::info!(w, h, "Phone task exited fullscreen mode");
            return;
        }
        let matched = self
            .space
            .elements()
            .find(|w| w.toplevel().map(|t| t == &surface).unwrap_or(false))
            .cloned();
        let Some(window) = matched else { return; };
        let id = smithay::reexports::wayland_server::Resource::id(surface.wl_surface());
        let (loc, size) = self
            .pre_maximize_geometry
            .remove(&id)
            .unwrap_or(((PHONE_W + 80, 64).into(), (1024, 680).into()));
        surface.with_pending_state(|state| {
            state.states.unset(xdg_toplevel::State::Fullscreen);
            state.size = Some(size);
        });
        surface.send_configure();
        self.space.map_element(window, loc, true);
    }
}

impl WlrLayerShellHandler for PenumbraServerState {
    fn shell_state(&mut self) -> &mut WlrLayerShellState {
        &mut self.layer_shell_state
    }

    fn new_layer_surface(
        &mut self,
        surface: WlrLayerSurface,
        output: Option<WlOutput>,
        layer: Layer,
        namespace: String,
    ) {
        info!(
            "New wlr-layer-shell surface: namespace='{}', layer={:?}, output={:?}",
            namespace, layer, output
        );

        // Output Routing Logic:
        // Match explicit output resource across Phone and all external displays,
        // or route desktop components to the primary external monitor.
        let ns = namespace.to_lowercase();
        let is_desktop_shell = ns.contains("desktop") || ns.contains("dock");

        let target_output = if let Some(ref wl_out) = output {
            let resolved = Output::from_resource(wl_out);
            if let Some(target) = self.external_outputs.values().find(|o| Some(*o) == resolved.as_ref()) {
                Some(target)
            } else if resolved.as_ref() == Some(&self.output_a) {
                if is_desktop_shell {
                    // Desktop shell must NEVER be placed on the internal phone panel
                    self.external_outputs.values().next().or(self.output_b.as_ref())
                } else {
                    Some(&self.output_a)
                }
            } else if is_desktop_shell {
                self.external_outputs.values().next().or(self.output_b.as_ref())
            } else {
                Some(&self.output_a)
            }
        } else if is_desktop_shell {
            self.external_outputs.values().next().or(self.output_b.as_ref())
        } else {
            Some(&self.output_a)
        };

        // Desktop shell surfaces MUST NOT be mapped if no external display is connected
        let Some(target_output) = target_output else {
            tracing::warn!(
                "Refusing to map desktop shell layer surface '{}' onto phone screen (no external display connected)",
                namespace
            );
            surface.send_close();
            return;
        };

        let mut map = layer_map_for_output(target_output);
        let layer_surface = LayerSurface::new(surface, namespace.clone());
        // Phone chrome is sized to the logical canvas; the compositor scales it to the panel.
        let output_size: smithay::utils::Size<i32, smithay::utils::Logical> =
            if target_output == &self.output_a {
                (self.phone_logical_size.0, self.phone_logical_size.1).into()
            } else {
                target_output
                    .current_mode()
                    .map(|m| (m.size.w, m.size.h).into())
                    .unwrap_or((1280, 720).into())
            };
        let explicit_mobile_size = if ns.contains("homescreen") {
            Some((output_size.w.max(1), output_size.h.max(1)))
        } else if ns.contains("nav") {
            Some((output_size.w.max(1), NAV_BAR_H))
        } else if ns.contains("top") || ns.contains("status") {
            Some((output_size.w.max(1), STATUS_BAR_H))
        } else if ns.contains("quick") || ns.contains("lock") {
            Some((output_size.w.max(1), output_size.h.max(1)))
        } else if ns == "penumbra-keyboard" {
            Some((output_size.w.max(1), 380))
        } else {
            None
        };
        if let Some((width, height)) = explicit_mobile_size {
            debug!(
                "Using explicit mobile layer size: {}x{} for namespace '{}'",
                width, height, namespace
            );
            layer_surface.layer_surface().with_pending_state(|state| {
                state.size = Some((width, height).into());
            });
        } else if layer == Layer::Background {
            layer_surface.layer_surface().with_pending_state(|state| {
                state.size = Some((output_size.w, output_size.h).into());
            });
        }

        // Map and arrange only after the requested size is pending, so the initial configure carries it.
        let _ = map.map_layer(&layer_surface);
        map.arrange();
        if explicit_mobile_size.is_none() && layer != Layer::Background {
            if let Some(geo) = map.layer_geometry(&layer_surface) {
                debug!("Layer surface mapped geometry: {:?}", geo);
                layer_surface.layer_surface().with_pending_state(|state| {
                    state.size = Some(geo.size);
                });
            }
        }
        layer_surface.layer_surface().send_configure();
        debug!("Sent send_configure() to layer surface '{}'", namespace);
    }
}

impl SelectionHandler for PenumbraServerState {
    type SelectionUserData = ();
}

impl DataDeviceHandler for PenumbraServerState {
    fn data_device_state(&self) -> &DataDeviceState {
        &self.data_device_state
    }
}

impl ClientDndGrabHandler for PenumbraServerState {}
impl ServerDndGrabHandler for PenumbraServerState {
    fn send(&mut self, _mime_type: String, _fd: OwnedFd, _seat: Seat<Self>) {}
}

impl CompositorHandler for PenumbraServerState {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor_state
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        &client.get_data::<ClientState>().unwrap().compositor_state
    }

    fn commit(&mut self, surface: &WlSurface) {
        on_commit_buffer_handler::<Self>(surface);
        self.popups.commit(surface);
        let mut matched = false;
        for window in self.space.elements() {
            if window
                .toplevel()
                .map(|t| t.wl_surface() == surface)
                .unwrap_or(false)
            {
                window.on_commit();
                if self.is_phone_task(window) {
                    self.primary_dirty = true;
                } else {
                    self.external_dirty = true;
                }
                matched = true;
            }
        }

        // Update layer surfaces on Output A & external outputs
        {
            let mut map_a = layer_map_for_output(&self.output_a);
            if map_a.layers().any(|l| l.wl_surface() == surface) {
                debug!("Layer surface committed on Output A");
                map_a.arrange();
                self.primary_dirty = true;
                matched = true;
            }
        }

        for out_ext in self.external_outputs.values() {
            let mut map_ext = layer_map_for_output(out_ext);
            if map_ext.layers().any(|l| l.wl_surface() == surface) {
                map_ext.arrange();
                self.external_dirty = true;
                matched = true;
            }
        }

        // Subsurface or popup commits may not match a top-level surface directly.
        if !matched {
            self.primary_dirty = true;
            if !self.external_outputs.is_empty() {
                self.external_dirty = true;
            }
        }
    }
}

impl OutputHandler for PenumbraServerState {}

impl ShmHandler for PenumbraServerState {
    fn shm_state(&self) -> &ShmState {
        &self.shm_state
    }
}

impl SeatHandler for PenumbraServerState {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seat_state
    }

    fn focus_changed(&mut self, _seat: &Seat<Self>, focused: Option<&WlSurface>) {
        // Sync XDG toplevel Activated state so CSD and SSD windows reflect keyboard focus
        for window in self.space.elements() {
            if Some(window) == self.root_shell.as_ref() || self.is_phone_task(window) {
                continue;
            }
            if let Some(toplevel) = window.toplevel() {
                let should_activate = focused.map(|f| f == toplevel.wl_surface()).unwrap_or(false);
                let currently_active = toplevel
                    .current_state()
                    .states
                    .contains(xdg_toplevel::State::Activated);
                if currently_active != should_activate {
                    toplevel.with_pending_state(|state| {
                        if should_activate {
                            state.states.set(xdg_toplevel::State::Activated);
                        } else {
                            state.states.unset(xdg_toplevel::State::Activated);
                        }
                    });
                    toplevel.send_configure();
                }
            }
        }
    }
    fn cursor_image(
        &mut self,
        _seat: &Seat<Self>,
        image: smithay::input::pointer::CursorImageStatus,
    ) {
        self.cursor_status = image;
    }
}

impl InputMethodHandler for PenumbraServerState {
    fn new_popup(&mut self, _surface: ImPopupSurface) {}
    fn dismiss_popup(&mut self, _surface: ImPopupSurface) {}
    fn popup_repositioned(&mut self, _surface: ImPopupSurface) {}
    fn parent_geometry(&self, _parent: &WlSurface) -> Rectangle<i32, smithay::utils::Logical> {
        Rectangle::default()
    }
}

impl XdgDecorationHandler for PenumbraServerState {
    fn new_decoration(&mut self, toplevel: ToplevelSurface) {
        let mode = if self.is_convergence_active {
            DecorationMode::ServerSide
        } else {
            DecorationMode::ClientSide
        };
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(mode);
        });
        toplevel.send_configure();
    }

    fn request_mode(&mut self, toplevel: ToplevelSurface, mode: DecorationMode) {
        let chosen = if self.is_convergence_active {
            DecorationMode::ServerSide
        } else {
            mode
        };
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(chosen);
        });
        toplevel.send_configure();
    }

    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        let mode = if self.is_convergence_active {
            DecorationMode::ServerSide
        } else {
            DecorationMode::ClientSide
        };
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(mode);
        });
        toplevel.send_configure();
    }
}

impl smithay::wayland::idle_inhibit::IdleInhibitHandler for PenumbraServerState {
    fn inhibit(&mut self, surface: WlSurface) {
        self.idle_inhibitor_surfaces
            .insert(smithay::reexports::wayland_server::Resource::id(&surface));
    }

    fn uninhibit(&mut self, surface: WlSurface) {
        self.idle_inhibitor_surfaces
            .remove(&smithay::reexports::wayland_server::Resource::id(&surface));
    }
}

impl smithay::wayland::xdg_activation::XdgActivationHandler for PenumbraServerState {
    fn activation_state(&mut self) -> &mut smithay::wayland::xdg_activation::XdgActivationState {
        &mut self.xdg_activation_state
    }

    fn request_activation(
        &mut self,
        _token: smithay::wayland::xdg_activation::XdgActivationToken,
        _token_data: smithay::wayland::xdg_activation::XdgActivationTokenData,
        surface: WlSurface,
    ) {
        if let Some(id) = self
            .phone_tasks
            .iter()
            .find(|t| t.window.toplevel().map(|tl| tl.wl_surface() == &surface).unwrap_or(false))
            .map(|t| t.id)
        {
            self.focus_task_by_id(id);
        }
    }
}

delegate_xdg_shell!(PenumbraServerState);
delegate_xdg_decoration!(PenumbraServerState);
delegate_layer_shell!(PenumbraServerState);
delegate_compositor!(PenumbraServerState);
delegate_viewporter!(PenumbraServerState);
delegate_single_pixel_buffer!(PenumbraServerState);
delegate_idle_inhibit!(PenumbraServerState);
delegate_xdg_activation!(PenumbraServerState);
delegate_shm!(PenumbraServerState);
delegate_dmabuf!(PenumbraServerState);
delegate_seat!(PenumbraServerState);
delegate_data_device!(PenumbraServerState);
delegate_output!(PenumbraServerState);
delegate_text_input_manager!(PenumbraServerState);
delegate_input_method_manager!(PenumbraServerState);
delegate_virtual_keyboard_manager!(PenumbraServerState);

/// Compositor server coordinator and runner.
pub struct PenumbraCompositor {
    pub args: CliArgs,
    pub output_manager: AsymmetricOutputManager,
    pub gesture_sm: GestureStateMachine,
    pub drawer_spring: Spring,
    pub is_running: Arc<AtomicBool>,
}

impl PenumbraCompositor {
    pub fn new(args: CliArgs) -> Self {
        let mut output_manager = AsymmetricOutputManager::new();

        if args.convergence {
            info!("Enabling secondary external desktop monitor (HDMI 1280x720)...");
            output_manager.hotplug_external_display();
        }

        Self {
            args,
            output_manager,
            gesture_sm: GestureStateMachine::default(),
            drawer_spring: Spring::expressive(),
            is_running: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Initializes and runs the compositor instance.
    pub fn run(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        self.is_running.store(true, Ordering::SeqCst);

        info!("============================================================");
        info!("    PENUMBRA WAYLAND COMPOSITOR (Material 3 Expressive)     ");
        info!("============================================================");
        info!("Wayland socket: {}", self.args.socket);
        let nested_enabled = self.args.nested_enabled();
        info!("Nested simulation window: {}", nested_enabled);
        info!(
            "External HDMI convergence: {}",
            self.output_manager.is_convergence_active()
        );
        if self.args.native {
            info!("Backend: native DRM/libseat device");
        } else if nested_enabled {
            info!("Backend: nested Winit desktop window");
        } else {
            info!("Backend: Winit host display");
        }

        if self.args.headless {
            info!("Running in headless validation mode. Executing policy assertions...");
            self.run_validation_loop()?;
            info!("Headless validation completed successfully.");
            return Ok(());
        }

        if self.args.native {
            #[cfg(feature = "native-drm")]
            return crate::native::run(self);
            #[cfg(not(feature = "native-drm"))]
            return Err(
                "native backend unavailable: rebuild penumbra-comp with --features native-drm"
                    .into(),
            );
        }

        self.run_wayland_server()
    }

    fn run_validation_loop(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        let dsi_config = self
            .output_manager
            .output_config(&OutputRole::PhoneDsi)
            .unwrap();
        assert_eq!(dsi_config.width, PHONE_W);
        assert_eq!(dsi_config.height, PHONE_H);
        assert!(dsi_config.enforces_gestures);

        if self.output_manager.is_convergence_active() {
            let ext_config = self
                .output_manager
                .external_outputs()
                .first()
                .cloned()
                .unwrap();
            assert!(ext_config.allows_floating);
        }

        // Test gesture interception and state machine step
        self.gesture_sm
            .on_down(200.0, 890.0, Duration::from_millis(100));
        self.gesture_sm
            .on_move(200.0, 700.0, Duration::from_millis(150));
        let gesture = self
            .gesture_sm
            .on_up(200.0, 600.0, Duration::from_millis(200), PHONE_H as f64);
        assert_eq!(gesture, Some(NavigationGesture::ReturnHome));

        Ok(())
    }

    /// Primary Smithay Wayland compositor event and rendering loop.
    fn run_wayland_server(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        let socket_name = &self.args.socket;

        // Clean up any stale socket and lock files before binding
        let runtime_dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".to_string());
        let socket_path = Path::new(&runtime_dir).join(socket_name);
        let lock_path = Path::new(&runtime_dir).join(format!("{}.lock", socket_name));
        if socket_path.exists() {
            let _ = std::fs::remove_file(&socket_path);
            info!("Removed stale Wayland socket: {:?}", socket_path);
        }
        if lock_path.exists() {
            let _ = std::fs::remove_file(&lock_path);
            info!("Removed stale Wayland socket lock: {:?}", lock_path);
        }

        let listener = ListeningSocket::bind(socket_name.as_str())?;
        info!(
            "Listening for Wayland clients on socket: {} ({:?})",
            socket_name, socket_path
        );

        let mut display: Display<PenumbraServerState> = Display::new()?;
        let dh = display.handle();

        // Initialize Wayland protocol handlers
        let compositor_state = CompositorState::new::<PenumbraServerState>(&dh);
        let shm_state = ShmState::new::<PenumbraServerState>(&dh, vec![]);
        let mut seat_state = SeatState::new();
        let seat = seat_state.new_wl_seat(&dh, "penumbra-seat");
        let xdg_shell_state = XdgShellState::new::<PenumbraServerState>(&dh);
        let xdg_decoration_state = XdgDecorationState::new::<PenumbraServerState>(&dh);
        let layer_shell_state = WlrLayerShellState::new::<PenumbraServerState>(&dh);
        let data_device_state = DataDeviceState::new::<PenumbraServerState>(&dh);
        let output_manager_state =
            OutputManagerState::new_with_xdg_output::<PenumbraServerState>(&dh);
        let text_input_state = TextInputManagerState::new::<PenumbraServerState>(&dh);
        let input_method_state =
            InputMethodManagerState::new::<PenumbraServerState, _>(&dh, |_client| true);
        let virtual_keyboard_state =
            VirtualKeyboardManagerState::new::<PenumbraServerState, _>(&dh, |_client| true);
        let viewporter_state = smithay::wayland::viewporter::ViewporterState::new::<PenumbraServerState>(&dh);
        let single_pixel_buffer_state = smithay::wayland::single_pixel_buffer::SinglePixelBufferState::new::<PenumbraServerState>(&dh);
        let idle_inhibit_state = smithay::wayland::idle_inhibit::IdleInhibitManagerState::new::<PenumbraServerState>(&dh);
        let xdg_activation_state = smithay::wayland::xdg_activation::XdgActivationState::new::<PenumbraServerState>(&dh);

        let mut space = Space::<Window>::default();

        // 1. Output A: Phone DSI (412x915 @ 120Hz)
        let output_a = Output::new(
            "DSI-1".to_string(),
            PhysicalProperties {
                size: (65, 145).into(),
                subpixel: Subpixel::Unknown,
                make: "Penumbra".to_string(),
                model: "Phone DSI Mobile".to_string(),
            },
        );
        let _global_a = output_a.create_global::<PenumbraServerState>(&dh);
        let mode_a = Mode {
            size: (412, 915).into(),
            refresh: 120_000,
        };
        output_a.set_preferred(mode_a);
        output_a.change_current_state(
            Some(mode_a),
            Some(Transform::Normal),
            Some(Scale::Integer(1)),
            Some((0, 0).into()),
        );
        space.map_output(&output_a, (0, 0));
        info!("Mapped Output A: DSI-1 (412x915 @ (0, 0))");

        // 2. Output B: External HDMI Desktop (1280x720 @ 60Hz)
        let output_b = if self.args.convergence {
            let output_b = Output::new(
                "HDMI-A-1".to_string(),
                PhysicalProperties {
                    size: (530, 298).into(),
                    subpixel: Subpixel::Unknown,
                    make: "Penumbra".to_string(),
                    model: "Convergence Desktop HDMI".to_string(),
                },
            );
            let _global_b = output_b.create_global::<PenumbraServerState>(&dh);
            let mode_b = Mode {
                size: (1280, 720).into(),
                refresh: 60_000,
            };
            output_b.set_preferred(mode_b);
            output_b.change_current_state(
                Some(mode_b),
                Some(Transform::Normal),
                Some(Scale::Integer(1)),
                Some((412, 0).into()),
            );
            space.map_output(&output_b, (412, 0));
            info!("Mapped Output B: HDMI-A-1 (1280x720 @ (412, 0))");
            Some(output_b)
        } else {
            None
        };

        let mut state = PenumbraServerState {
            compositor_state,
            xdg_shell_state,
            xdg_decoration_state,
            layer_shell_state,
            shm_state,
            dmabuf_state: smithay::wayland::dmabuf::DmabufState::new(),
            seat_state,
            data_device_state,
            output_manager_state,
            text_input_state,
            input_method_state,
            virtual_keyboard_state,
            viewporter_state,
            single_pixel_buffer_state,
            idle_inhibit_state,
            xdg_activation_state,
            idle_inhibitor_surfaces: std::collections::HashSet::new(),
            last_text_input_active: false,
            active_osk_height: 0,
            seat,
            space,
            root_shell: None,
            output_a,
            output_b: output_b.clone(),
            external_outputs: if let Some(ref b) = output_b {
                let mut map = std::collections::BTreeMap::new();
                map.insert("HDMI-A-1".to_string(), b.clone());
                map
            } else {
                std::collections::BTreeMap::new()
            },
            is_convergence_active: self.args.convergence,
            is_native: false,
            pointer_location: (0.0, 0.0).into(),
            cursor_status: smithay::input::pointer::CursorImageStatus::Named(
                smithay::input::pointer::CursorIcon::Default,
            ),
            window_drag: None,
            window_resize: None,
            fallback_cursor_buffer: smithay::backend::renderer::element::memory::MemoryRenderBuffer::from_slice(
                FALLBACK_CURSOR_DATA,
                smithay::backend::allocator::Fourcc::Abgr8888,
                (64, 64),
                1,
                Transform::Normal,
                None,
            ),
            titlebar_cache: std::collections::HashMap::new(),
            popups: smithay::desktop::PopupManager::default(),
            phone_tasks: Vec::new(),
            next_task_id: 1,
            shell_state: ShellState::default(),
            state_socket: phone::StateSocket::bind(&runtime_path(phone::COMP_STATE_SOCK)).ok(),
            vkbd_socket: PenumbraServerState::bind_vkbd_socket(),
            overview_scroll: 0.0,
            last_tasks_published: String::from("\u{0}"),
            active_desktop_workspace: 1,
            desktop_window_workspaces: std::collections::HashMap::new(),
            minimized_desktop_windows: std::collections::HashSet::new(),
            pre_maximize_geometry: std::collections::HashMap::new(),
            phone_physical_size: (mode_a.size.w, mode_a.size.h),
            phone_logical_size: (mode_a.size.w, mode_a.size.h),
            rotation_anim_start: None,
            back_indicator: None,
            screen_blanked: false,
            saved_brightness: 2500,
            pending_phone_screenshot: false,
            pending_desktop_screenshot: false,
            nav_gesture_active: false,
            nav_gesture_progress: 0.0,
            nav_gesture_dy: 0.0,
            nav_gesture_dx: 0.0,
            nav_gesture_vy: 0.0,
            nav_switch_active: false,
            nav_switch_dx: 0.0,
            nav_switch_vx: 0.0,
            nav_spring: None,
            nav_target: None,
            nav_switch_spring: None,
            nav_switch_target: None,
            overview_scroll_spring: None,
            last_nav_spring_tick: None,
            blurred_wallpaper: {
                let cache = crate::wallpaper_blur::BlurredWallpaperCache::load_and_blur(
                    None,
                    mode_a.size.w,
                    mode_a.size.h,
                );
                Some(cache)
            },
            blurred_wallpaper_buffer: {
                let cache = crate::wallpaper_blur::BlurredWallpaperCache::load_and_blur(
                    None,
                    mode_a.size.w,
                    mode_a.size.h,
                );
                Some(cache.to_render_buffer())
            },
            card_corner_masks: crate::card_rounding::CardCornerMasks::default(),
            qs_backdrop_pipeline: crate::render::QuickSettingsBackdropPipeline::new(),
            app_drawer_progress: 0.0,
            incoming_call_active: false,
            alarm_alert_active: false,
            boot_splash: crate::boot_splash::BootSplash::new(),
            primary_dirty: true,
            external_dirty: true,
        };

        // Reset IPC files from any previous session.
        let _ = std::fs::remove_file(runtime_path(phone::SHELL_STATE_FILE));
        let _ = std::fs::remove_file(runtime_path(phone::SHELL_CMD_FILE));
        let _ = write_atomic(&runtime_path(phone::WINDOWS_FILE), "");

        let keyboard = state.seat.add_keyboard(Default::default(), 200, 200)?;
        let pointer = state.seat.add_pointer();
        let _touch = state.seat.add_touch();

        // Root multi-output viewport sizing:
        // Output A: 412x915
        // Output B: 1280x720
        // Combined root canvas: (412 + 1280) x 915 = 1692 x 915
        let canvas_w = if self.args.convergence {
            412 + 1280
        } else {
            412
        };
        let canvas_h = 915;

        info!(
            "Creating Smithay Winit root multi-output viewport: {}x{}",
            canvas_w, canvas_h
        );

        // Ensure WAYLAND_DISPLAY does not point to our own listening socket when creating host window
        if let Ok(cur_wl) = std::env::var("WAYLAND_DISPLAY") {
            if cur_wl == *socket_name {
                if let Ok(host_wl) = std::env::var("HOST_WAYLAND_DISPLAY") {
                    std::env::set_var("WAYLAND_DISPLAY", host_wl);
                } else {
                    std::env::remove_var("WAYLAND_DISPLAY");
                }
            }
        }

        let (mut backend, mut winit_loop) =
            winit::init_from_attributes::<GlesRenderer>(
                smithay::reexports::winit::window::Window::default_attributes()
                    .with_inner_size(smithay::reexports::winit::dpi::LogicalSize::new(
                        canvas_w as f64,
                        canvas_h as f64,
                    ))
                    .with_title("Penumbra Wayland Compositor (Output A: Phone 412x915 | Output B: External 1280x720)")
                    .with_visible(true),
            )?;
        let nested_formats =
            smithay::backend::renderer::ImportDma::dmabuf_formats(backend.renderer());
        let _nested_dmabuf_global = state
            .dmabuf_state
            .create_global::<PenumbraServerState>(&dh, nested_formats);

        let mut clients = Vec::new();
        let start_time = Instant::now();
        let mut serial_counter = 0u32;
        let mut last_ipc_poll = Instant::now();

        info!("Entering Penumbra Wayland Compositor presentation loop...");

        loop {
            // 1. Process host Winit window input events
            let status = winit_loop.dispatch_new_events(|event| match event {
                WinitEvent::Resized { .. } => {}
                WinitEvent::Input(input_event) => match input_event {
                    InputEvent::Keyboard { event } => {
                        serial_counter = serial_counter.wrapping_add(1);
                        keyboard.input::<(), _>(
                            &mut state,
                            event.key_code(),
                            event.state(),
                            serial_counter.into(),
                            start_time.elapsed().as_millis() as u32,
                            |_, _, _| FilterResult::Forward,
                        );
                    }
                    InputEvent::PointerMotionAbsolute { event } => {
                        serial_counter = serial_counter.wrapping_add(1);
                        let w_size = backend
                            .window_size()
                            .to_f64()
                            .to_logical(backend.scale_factor())
                            .to_i32_round();
                        let pos = event.position_transformed(w_size);
                        state.pointer_location = pos;

                        // Output A (phone): inset-aware routing, independent of space z-order.
                        if pos.x < state.phone_logical_size.0 as f64 {
                            let focus = state.phone_focus_under(pos);
                            let kb_target =
                                if state.phone_app_visible() && !state.shell_state.drawer_open {
                                    state.active_phone_surface()
                                } else if let Some((ref surf, _)) = focus {
                                    Some(surf.clone())
                                } else {
                                    state.root_surface()
                                };
                            if keyboard.current_focus() != kb_target {
                                keyboard.set_focus(&mut state, kb_target, serial_counter.into());
                            }
                            pointer.motion(
                                &mut state,
                                focus,
                                &MotionEvent {
                                    location: pos,
                                    serial: serial_counter.into(),
                                    time: start_time.elapsed().as_millis() as u32,
                                },
                            );
                            pointer.frame(&mut state);
                            return;
                        }

                        // Check layer surfaces on Output B (Overlay, Top) first
                        let layer_under = if let Some(ref out_b) = state.output_b {
                            if pos.x >= 412.0 {
                                let map_b = layer_map_for_output(out_b);
                                let rel_p: Point<f64, smithay::utils::Logical> =
                                    (pos.x - 412.0, pos.y).into();
                                map_b
                                    .layer_under(Layer::Overlay, rel_p)
                                    .or_else(|| map_b.layer_under(Layer::Top, rel_p))
                                    .map(|l| {
                                        (
                                            l.wl_surface().clone(),
                                            map_b.layer_geometry(l).unwrap_or_default(),
                                        )
                                    })
                            } else {
                                None
                            }
                        } else {
                            None
                        };

                        if let Some((surf, geo)) = layer_under {
                            let loc: Point<f64, smithay::utils::Logical> =
                                ((412 + geo.loc.x) as f64, geo.loc.y as f64).into();
                            pointer.motion(
                                &mut state,
                                Some((surf.clone(), loc)),
                                &MotionEvent {
                                    location: pos,
                                    serial: serial_counter.into(),
                                    time: start_time.elapsed().as_millis() as u32,
                                },
                            );
                            keyboard.set_focus(&mut state, Some(surf), serial_counter.into());
                        } else if let Some((window, rel_pos)) = state.space.element_under(pos) {
                            if let Some(toplevel) = window.toplevel() {
                                let surface = toplevel.wl_surface().clone();
                                pointer.motion(
                                    &mut state,
                                    Some((surface.clone(), rel_pos.to_f64())),
                                    &MotionEvent {
                                        location: pos,
                                        serial: serial_counter.into(),
                                        time: start_time.elapsed().as_millis() as u32,
                                    },
                                );
                                keyboard.set_focus(
                                    &mut state,
                                    Some(surface),
                                    serial_counter.into(),
                                );
                            }
                        } else {
                            // Check bottom/background layers
                            let bg_layer = if let Some(ref out_b) = state.output_b {
                                if pos.x >= 412.0 {
                                    let map_b = layer_map_for_output(out_b);
                                    let rel_p: Point<f64, smithay::utils::Logical> =
                                        (pos.x - 412.0, pos.y).into();
                                    map_b
                                        .layer_under(Layer::Bottom, rel_p)
                                        .or_else(|| map_b.layer_under(Layer::Background, rel_p))
                                        .map(|l| {
                                            (
                                                l.wl_surface().clone(),
                                                map_b.layer_geometry(l).unwrap_or_default(),
                                            )
                                        })
                                } else {
                                    None
                                }
                            } else {
                                None
                            };

                            if let Some((surf, geo)) = bg_layer {
                                let loc: Point<f64, smithay::utils::Logical> =
                                    ((412 + geo.loc.x) as f64, geo.loc.y as f64).into();
                                pointer.motion(
                                    &mut state,
                                    Some((surf.clone(), loc)),
                                    &MotionEvent {
                                        location: pos,
                                        serial: serial_counter.into(),
                                        time: start_time.elapsed().as_millis() as u32,
                                    },
                                );
                                keyboard.set_focus(&mut state, Some(surf), serial_counter.into());
                            } else {
                                pointer.motion(
                                    &mut state,
                                    None,
                                    &MotionEvent {
                                        location: pos,
                                        serial: serial_counter.into(),
                                        time: start_time.elapsed().as_millis() as u32,
                                    },
                                );
                            }
                        }
                        pointer.frame(&mut state);
                    }
                    InputEvent::PointerButton { event } => {
                        serial_counter = serial_counter.wrapping_add(1);

                        // If not clicking on top layer surface, check window raise
                        let is_on_top_layer = if let Some(ref out_b) = state.output_b {
                            if state.pointer_location.x >= 412.0 {
                                let map_b = layer_map_for_output(out_b);
                                let rel_p: Point<f64, smithay::utils::Logical> =
                                    (state.pointer_location.x - 412.0, state.pointer_location.y)
                                        .into();
                                map_b
                                    .layer_under(Layer::Overlay, rel_p)
                                    .or_else(|| map_b.layer_under(Layer::Top, rel_p))
                                    .is_some()
                            } else {
                                false
                            }
                        } else {
                            false
                        };

                        if !is_on_top_layer && state.pointer_location.x < PHONE_W as f64 && state.shell_state.mode == PhoneMode::Overview {
                            if event.state() == smithay::backend::input::ButtonState::Released {
                                let px = state.pointer_location.x;
                                let py = state.pointer_location.y;
                                let mut tapped_id = None;
                                for (i, task) in state.phone_tasks.iter().enumerate() {
                                    let (cx, cy, cw, ch, _) = card_transform_for_size(
                                        i,
                                        state.overview_scroll,
                                        state.shell_state.overview_index,
                                        0.0,
                                        state.phone_logical_size.0,
                                        state.phone_logical_size.1,
                                    );
                                    if px >= cx as f64
                                        && px <= (cx + cw) as f64
                                        && py >= cy as f64
                                        && py <= (cy + ch) as f64
                                    {
                                        tapped_id = Some(task.id);
                                        break;
                                    }
                                }
                                if let Some(id) = tapped_id {
                                    state.focus_task_by_id(id);
                                    return;
                                } else if py >= STATUS_BAR_H as f64 && py < NAV_BAR_Y as f64 {
                                    state.set_phone_home();
                                    return;
                                }
                            }
                        }

                        if !is_on_top_layer && state.pointer_location.x >= PHONE_W as f64 {
                            let clicked_window = state
                                .space
                                .element_under(state.pointer_location)
                                .map(|(w, _)| w.clone());
                            if let Some(window) = clicked_window {
                                if Some(&window) != state.root_shell.as_ref() {
                                    state.space.raise_element(&window, true);
                                }
                            }
                        }

                        pointer.button(
                            &mut state,
                            &ButtonEvent {
                                button: event.button_code(),
                                state: event.state(),
                                serial: serial_counter.into(),
                                time: start_time.elapsed().as_millis() as u32,
                            },
                        );
                        pointer.frame(&mut state);
                    }
                    InputEvent::PointerAxis { event } => {
                        let horizontal_amount = event.amount(Axis::Horizontal).unwrap_or(0.0);
                        let vertical_amount = event.amount(Axis::Vertical).unwrap_or(0.0);

                        if state.pointer_location.x < PHONE_W as f64 && state.shell_state.mode == PhoneMode::Overview {
                            let amount = if horizontal_amount.abs() > vertical_amount.abs() {
                                horizontal_amount
                            } else {
                                vertical_amount
                            };
                            let delta = amount / (CARD_STEP as f64);
                            let max_idx = state.phone_tasks.len().saturating_sub(1) as f64;
                            let new_scroll = (state.overview_scroll + delta).clamp(0.0, max_idx);
                            state.overview_scroll = new_scroll;
                            state.shell_state.overview_scroll = new_scroll;
                            state.shell_state.overview_index = new_scroll.round() as usize;
                            let _ = state.shell_state.save();
                            return;
                        }

                        let mut frame = AxisFrame::new(start_time.elapsed().as_millis() as u32)
                            .source(event.source());
                        if horizontal_amount != 0.0 {
                            frame = frame.value(Axis::Horizontal, horizontal_amount);
                        }
                        if vertical_amount != 0.0 {
                            frame = frame.value(Axis::Vertical, vertical_amount);
                        }
                        pointer.axis(&mut state, frame);
                        pointer.frame(&mut state);
                    }
                    _ => {}
                },
                _ => {}
            });

            if let PumpStatus::Exit(_) = status {
                info!("Compositor window closed by user. Exiting...");
                break;
            }

            // 2. Accept incoming Wayland clients
            if let Some(stream) = listener.accept()? {
                info!("Accepting new client stream on {}", socket_name);
                if let Ok(client) = display
                    .handle()
                    .insert_client(stream, Arc::new(ClientState::default()))
                {
                    clients.push(client);
                }
            }

            // 3. Dispatch & flush clients
            display.dispatch_clients(&mut state)?;
            state.update_text_input_state();
            state.update_osk_window_layout();
            state.space.refresh();
            let is_overview = state.shell_state.mode == PhoneMode::Overview;
            let is_animating = state.is_nav_animating();
            let is_qs_active = state.shell_state.drawer_dragging
                || state.shell_state.drawer_progress > 0.001
                || state.shell_state.drawer_open;
            if is_overview || is_animating || is_qs_active || last_ipc_poll.elapsed() >= Duration::from_millis(16) {
                state.poll_shell_ipc();
            state.poll_vkbd_ipc();
                last_ipc_poll = Instant::now();
            }
            display.flush_clients()?;

            // Advance gesture spring physics and overview carousel scroll
            state.advance_animations();

            // 4. Render.
            //
            // NOTE: `draw_render_elements` expects elements FRONT-TO-BACK within one
            // call, while each successive call paints on top of the previous ones.
            // `Space::elements()` iterates BACK-TO-FRONT, which previously caused the
            // root shell (mapped first) to be painted over every application.
            //
            // Paint order (bottom -> top):
            //   Background / Bottom layer-shell
            //   Phone Layer 0: penumbra-shell (home screen, wallpaper, desktop on Output B)
            //   Output B floating desktop windows
            //   Phone Layer 1: active app at (0, 42) cropped to 412x841
            //   Phone Layer 2: overview task cards (scaled live surfaces)
            //   Phone Layer 3: system chrome (status bar, nav bar, quick settings drawer)
            //   Top / Overlay layer-shell
            let window_size = backend.window_size();
            let damage = Rectangle::from_size(window_size);

            {
                let (renderer, mut framebuffer) = backend.bind()?;

                let qs_progress = if state.shell_state.drawer_dragging || state.shell_state.drawer_progress > 0.001 {
                    state.shell_state.drawer_progress.clamp(0.0, 1.0)
                } else if state.shell_state.drawer_open {
                    1.0
                } else {
                    0.0
                };

                // Helper to collect render elements for a specific layer on an output
                let render_layer_elements =
                    |renderer: &mut GlesRenderer,
                     output: &Output,
                     origin_x: i32,
                     layer_kind: Layer|
                     -> Vec<WaylandSurfaceRenderElement<GlesRenderer>> {
                        let map = layer_map_for_output(output);
                        let keyboard_open = if layer_kind == Layer::Top {
                            let path = runtime_path(phone::SHELL_STATE_FILE).with_file_name("penumbra-keyboard-state");
                            std::fs::read_to_string(path).map(|c| c.contains("open=1")).unwrap_or(false)
                        } else {
                            true
                        };
                        map.layers()
                            .filter(|l| l.layer() == layer_kind)
                            .filter(|l| l.namespace() != "penumbra-keyboard" || keyboard_open)
                            .filter(|l| {
                                if l.namespace() == "penumbra-lockscreen" {
                                    state.shell_state.is_locked && !state.call_overrides_lockscreen()
                                } else if l.namespace() == "penumbra-quick-settings" {
                                    !state.shell_state.is_locked
                                } else {
                                    true
                                }
                            })
                            .flat_map(|l| {
                                if let Some(geo) = map.layer_geometry(l) {
                                    let (loc_x, loc_y, scale) = (geo.loc.x, geo.loc.y, 1.0);
                                    render_elements_from_surface_tree(
                                        renderer,
                                        l.wl_surface(),
                                        (origin_x + loc_x, loc_y),
                                        scale,
                                        1.0,
                                        Kind::Unspecified,
                                    )
                                } else {
                                    Vec::new()
                                }
                            })
                            .collect()
                    };

                let mut bg_elements =
                    render_layer_elements(renderer, &state.output_a, 0, Layer::Background);
                if let Some(ref out_b) = state.output_b {
                    bg_elements.extend(render_layer_elements(
                        renderer,
                        out_b,
                        412,
                        Layer::Background,
                    ));
                }

                let mut bottom_elements =
                    render_layer_elements(renderer, &state.output_a, 0, Layer::Bottom);
                if let Some(ref out_b) = state.output_b {
                    bottom_elements.extend(render_layer_elements(
                        renderer,
                        out_b,
                        412,
                        Layer::Bottom,
                    ));
                }

                let root_surface = state.root_surface();
                let phone_rect = phys_rect(0, 0, PHONE_W, PHONE_H);
                let drawer_open = state.shell_state.drawer_open;

                // Phone Layer 0: shell base (home screen + Output B desktop UI) stationary
                let shell_base = root_surface
                    .as_ref()
                    .map(|s| surface_elements(renderer, s, (0, 0), 1.0))
                    .unwrap_or_default();

                // Output B floating windows, front-to-back (reverse of space order)
                let mut desktop_elements = Vec::new();
                for window in state.space.elements().rev() {
                    if Some(window) == state.root_shell.as_ref() || state.is_phone_task(window) {
                        continue;
                    }
                    if let Some(toplevel) = window.toplevel() {
                        let loc = state.space.element_location(window).unwrap_or_default()
                            - window.geometry().loc;
                        desktop_elements.extend(surface_elements(
                            renderer,
                            toplevel.wl_surface(),
                            (loc.x, loc.y),
                            1.0,
                        ));
                    }
                }

                // Phone Layer 0.5: Dimming Scrim (#0b0a0e, max 45% alpha) modulated by gesture progress
                let nav_progress = if state.is_nav_animating() {
                    state.nav_gesture_progress
                } else {
                    0.0
                };
                let mut scrim_elements: Vec<smithay::backend::renderer::element::solid::SolidColorRenderElement> = Vec::new();
                if nav_progress > 0.001 {
                    let max_scrim = if state.nav_target == Some(NavigationTarget::Home) {
                        0.25 * (1.0 - nav_progress).max(0.0)
                    } else {
                        compute_scrim_alpha(nav_progress)
                    };
                    let scrim_alpha = max_scrim as f32;
                    if scrim_alpha > 0.001 {
                        let scrim_buf = smithay::backend::renderer::element::solid::SolidColorBuffer::new(
                            (PHONE_W, PHONE_H),
                            Color32F::new(0.0431, 0.0392, 0.0549, scrim_alpha),
                        );
                        scrim_elements = smithay::backend::renderer::element::AsRenderElements::<GlesRenderer>::render_elements(
                            &scrim_buf,
                            renderer,
                            (0, 0).into(),
                            smithay::utils::Scale::from(1.0),
                            1.0,
                        );
                    }
                }

                // Phone Layer 1: active application inside the system insets (transformed dynamically during gesture)
                let mut app_elements = Vec::new();
                if state.phone_app_visible() {
                    let switch_dx = state.nav_switch_dx;
                    if state.nav_switch_active || state.nav_switch_spring.is_some() || switch_dx.abs() > 0.5 {
                        // Quick Switch: 0.94x subtle card scale, 16px inter-card gutter
                        let cur_scale = if state.nav_switch_spring.is_none() && !state.nav_switch_active {
                            1.0
                        } else {
                            (1.0 - (switch_dx.abs() / (PHONE_W as f64 * 4.0))).clamp(0.94, 1.0)
                        };
                        let cur_w = (PHONE_W as f64 * cur_scale).round() as i32;
                        let cur_h = (APP_H as f64 * cur_scale).round() as i32;
                        let cur_y = APP_Y + (APP_H - cur_h) / 2;
                        let cur_x = (switch_dx + ((PHONE_W - cur_w) / 2) as f64).round() as i32;

                        if let Some(cur_surface) = state.active_phone_surface() {
                            let rect = phys_rect(cur_x, cur_y, cur_w, cur_h);
                            if let Some(clip) = rect.intersection(phone_rect) {
                                app_elements.extend(cropped(
                                    surface_elements(renderer, &cur_surface, (cur_x, cur_y), cur_scale),
                                    cur_scale,
                                    clip,
                                ));
                            }
                        }
                        if state.phone_tasks.len() > 1 {
                            if switch_dx > 0.0 {
                                // Dragging right -> previous task enters from left with 16px gutter
                                if let Some(prev_task) = state.phone_tasks.last() {
                                    if let Some(toplevel) = prev_task.window.toplevel() {
                                        let prev_x = cur_x - cur_w - 16;
                                        let rect = phys_rect(prev_x, cur_y, cur_w, cur_h);
                                        if let Some(clip) = rect.intersection(phone_rect) {
                                            app_elements.extend(cropped(
                                                surface_elements(renderer, toplevel.wl_surface(), (prev_x, cur_y), cur_scale),
                                                cur_scale,
                                                clip,
                                            ));
                                        }
                                    }
                                }
                            } else {
                                // Dragging left -> next task enters from right with 16px gutter
                                if let Some(next_task) = state.phone_tasks.get(1) {
                                    if let Some(toplevel) = next_task.window.toplevel() {
                                        let next_x = cur_x + cur_w + 16;
                                        let rect = phys_rect(next_x, cur_y, cur_w, cur_h);
                                        if let Some(clip) = rect.intersection(phone_rect) {
                                            app_elements.extend(cropped(
                                                surface_elements(renderer, toplevel.wl_surface(), (next_x, cur_y), cur_scale),
                                                cur_scale,
                                                clip,
                                            ));
                                        }
                                    }
                                }
                            }
                        }
                    } else if nav_progress > 0.001 {
                        if let Some(surface) = state.active_phone_surface() {
                            if state.nav_target == Some(NavigationTarget::Home) {
                                // Dismiss to home: track and collapse window into target icon coordinate
                                let active_app_id = state.phone_tasks.first().map(|t| t.app_id()).unwrap_or_default();
                                let (target_icon_x, target_icon_y) = resolve_app_icon_target(&active_app_id);
                                let t = nav_progress.clamp(0.0, 1.0);
                                let scale = compute_home_collapse_scale(t);
                                let w = (PHONE_W as f64 * scale).round() as i32;
                                let h = (APP_H as f64 * scale).round() as i32;

                                let initial_cx = (PHONE_W as f64) / 2.0;
                                let initial_cy = (APP_Y as f64) + (APP_H as f64) / 2.0;
                                let cx = initial_cx * (1.0 - t) + (target_icon_x as f64) * t;
                                let cy = initial_cy * (1.0 - t) + (target_icon_y as f64) * t;

                                let x = (cx - (w as f64) / 2.0).round() as i32;
                                let y = (cy - (h as f64) / 2.0).round() as i32;
                                let app_rect = phys_rect(x, y, w, h);
                                if let Some(clip) = app_rect.intersection(phone_rect) {
                                    app_elements.extend(cropped(
                                        surface_elements(renderer, &surface, (x, y), scale),
                                        scale,
                                        clip,
                                    ));
                                }
                            } else {
                                // Overview card transform: scale to 0.68, center at y = 172
                                let scale = compute_window_scale(nav_progress);
                                let w = (PHONE_W as f64 * scale).round() as i32;
                                let h = (APP_H as f64 * scale).round() as i32;
                                let x = ((PHONE_W - w) / 2).max(0);
                                let target_y = ((PHONE_H - CARD_H) / 2) as f64;
                                let y = (APP_Y as f64 * (1.0 - nav_progress) + target_y * nav_progress).round() as i32;
                                let app_rect = phys_rect(x, y, w, h);
                                if let Some(clip) = app_rect.intersection(phone_rect) {
                                    app_elements.extend(cropped(
                                        surface_elements(renderer, &surface, (x, y), scale),
                                        scale,
                                        clip,
                                    ));
                                }

                                // Adjacent cards peek into viewport when nav_progress > 0.35
                                if nav_progress > 0.35 && state.phone_tasks.len() > 1 {
                                    let p_peek = ((nav_progress - 0.35) / 0.65).clamp(0.0, 1.0);
                                    if let Some(prev_task) = state.phone_tasks.get(1) {
                                        if let Some(toplevel) = prev_task.window.toplevel() {
                                            let (dest_x, dest_y, dest_w, dest_h, card_scale) =
                                                card_transform_for_size(1, 0.0, 0, 0.0, state.phone_logical_size.0, state.phone_logical_size.1);
                                            let start_x = -dest_w;
                                            let peek_x = (start_x as f64 * (1.0 - p_peek) + dest_x as f64 * p_peek).round() as i32;
                                            let peek_rect = phys_rect(peek_x, dest_y, dest_w, dest_h);
                                            if let Some(clip) = peek_rect.intersection(phone_rect) {
                                                app_elements.extend(cropped(
                                                    surface_elements(renderer, toplevel.wl_surface(), (peek_x, dest_y), card_scale),
                                                    card_scale,
                                                    clip,
                                                ));
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    } else if let Some(surface) = state.active_phone_surface() {
                        let geo_loc = state
                            .phone_tasks
                            .first()
                            .map(|t| t.window.geometry().loc)
                            .unwrap_or_default();
                        let app_rect = phys_rect(0, APP_Y, PHONE_W, APP_H);
                        let popup_clip = phys_rect(0, 0, PHONE_W, PHONE_H);
                        let popups: Vec<_> =
                            smithay::desktop::PopupManager::popups_for_surface(&surface).collect();
                        for (popup, popup_offset) in popups.into_iter().rev() {
                            app_elements.extend(cropped(
                                surface_elements(
                                    renderer,
                                    popup.wl_surface(),
                                    (popup_offset.x, APP_Y + popup_offset.y),
                                    1.0,
                                ),
                                1.0,
                                popup_clip,
                            ));
                        }
                        app_elements.extend(cropped(
                            surface_elements(
                                renderer,
                                &surface,
                                (-geo_loc.x, APP_Y - geo_loc.y),
                                1.0,
                            ),
                            1.0,
                            app_rect,
                        ));
                    }
                }

                // Phone Layer 2: overview carousel thumbnails
                let mut overview_elements = Vec::new();
                if state.shell_state.mode == PhoneMode::Overview && !drawer_open {
                    for (i, task) in state.phone_tasks.iter().enumerate() {
                        let (x, y, w, h, scale) = card_transform_for_size(
                            i,
                            state.overview_scroll,
                            state.shell_state.overview_index,
                            state.shell_state.active_card_dy,
                            state.phone_logical_size.0,
                            state.phone_logical_size.1,
                        );
                        if x + w <= 0 || x >= PHONE_W {
                            continue;
                        }
                        let Some(toplevel) = task.window.toplevel() else {
                            continue;
                        };
                        let card = phys_rect(x, y, w, h);
                        if let Some(clip) = card.intersection(phone_rect) {
                            overview_elements.extend(cropped(
                                surface_elements(renderer, toplevel.wl_surface(), (x, y), scale),
                                scale,
                                clip,
                            ));
                        }
                    }
                }

                // Phone Layer 3: persistent system chrome re-composited from the shell surface
                let chrome_rects: Vec<Rectangle<i32, Physical>> = if drawer_open {
                    vec![phone_rect]
                } else if state.phone_app_visible() || state.shell_state.mode == PhoneMode::Overview
                {
                    vec![
                        phys_rect(0, 0, PHONE_W, STATUS_BAR_H),
                        phys_rect(0, NAV_BAR_Y, PHONE_W, NAV_BAR_H),
                    ]
                } else {
                    Vec::new()
                };
                let mut chrome_elements = Vec::new();
                if let Some(ref s) = root_surface {
                    for rect in chrome_rects {
                        chrome_elements
                            .extend(cropped(surface_elements(renderer, s, (0, 0), 1.0), 1.0, rect));
                    }
                }

                let mut top_elements =
                    render_layer_elements(renderer, &state.output_a, 0, Layer::Top);
                if let Some(ref out_b) = state.output_b {
                    top_elements.extend(render_layer_elements(renderer, out_b, 412, Layer::Top));
                }

                let mut overlay_elements = if state.shell_state.drawer_open
                    || state.shell_state.drawer_dragging
                    || qs_progress > 0.001
                    || state.shell_state.is_locked
                {
                    render_layer_elements(renderer, &state.output_a, 0, Layer::Overlay)
                } else {
                    Vec::new()
                };
                if let Some(ref out_b) = state.output_b {
                    overlay_elements.extend(render_layer_elements(
                        renderer,
                        out_b,
                        412,
                        Layer::Overlay,
                    ));
                }

                // 1. Scene Capture Pass (when QuickSettings gesture is active):
                // Render underlying phone layers (wallpaper, homescreen, app, overview) into offscreen scene_tex
                let scene_tex_id = if qs_progress > 0.001 {
                    let scene_tex = state.qs_backdrop_pipeline.ensure_scene_texture(renderer, PHONE_W, PHONE_H)?;
                    let tex_id = scene_tex.tex_id();
                    {
                        let mut scene_target = renderer.bind(scene_tex)?;
                        let mut scene_frame = renderer.render(&mut scene_target, (PHONE_W, PHONE_H).into(), Transform::Flipped180)?;
                        let phone_damage = Rectangle::from_size((PHONE_W, PHONE_H).into());
                        scene_frame.clear(Color32F::new(0.038, 0.030, 0.055, 1.0), &[phone_damage])?;
                        draw_render_elements(&mut scene_frame, 1.0, &bg_elements, &[phone_damage])?;
                        draw_render_elements(&mut scene_frame, 1.0, &bottom_elements, &[phone_damage])?;
                        draw_render_elements(&mut scene_frame, 1.0, &shell_base, &[phone_damage])?;
                        draw_render_elements(&mut scene_frame, 1.0, &app_elements, &[phone_damage])?;
                        draw_render_elements(&mut scene_frame, 1.0, &overview_elements, &[phone_damage])?;
                        let _ = scene_frame.finish()?;
                    }
                    Some(tex_id)
                } else {
                    None
                };

                let (splash_bg, splash_logo) = if state.boot_splash.is_active() {
                    let (lw, lh) = state.phone_logical_size;
                    state.boot_splash.render_elements(
                        renderer,
                        lw,
                        lh,
                        (0, 0),
                        1.0,
                    )
                } else {
                    (None, None)
                };

                let mut frame =
                    renderer.render(&mut framebuffer, window_size, Transform::Flipped180)?;

                // Base canvas background: deep slate (#0a080e)
                frame.clear(Color32F::new(0.038, 0.030, 0.055, 1.0), &[damage])?;

                // Accent divider between Phone Display (Output A) and External Monitor (Output B)
                if state.is_convergence_active {
                    let divider = Rectangle::new((412, 0).into(), (2, window_size.h).into());
                    frame.clear(Color32F::new(0.35, 0.25, 0.50, 1.0), &[divider])?;
                }

                if let Some(scene_id) = scene_tex_id {
                    // 2. Downsample & Dual-Kawase Pass + 3. Progressive Cross-Fade Pass
                    // Interpolates between scene_fbo and blurred_fbo via smoothstep(0.05, 0.95, progress)
                    // with dynamic dark scrim (#0b0a0e, alpha = progress * 0.40)
                    frame.with_context(|gl| unsafe {
                        state.qs_backdrop_pipeline.render_blur_and_backdrop(
                            gl,
                            scene_id,
                            qs_progress,
                            PHONE_W,
                            PHONE_H,
                        );
                    })?;

                    // Output B floating windows
                    draw_render_elements(&mut frame, 1.0, &desktop_elements, &[damage])?;
                } else {
                    // Normal sharp rendering when QuickSettings is retracted:
                    // Background / Bottom layer-shell (wallpaper, background surfaces)
                    draw_render_elements(&mut frame, 1.0, &bg_elements, &[damage])?;
                    draw_render_elements(&mut frame, 1.0, &bottom_elements, &[damage])?;

                    // Phone Layer 0 + Output B desktop shell
                    draw_render_elements(&mut frame, 1.0, &shell_base, &[damage])?;
                    // Output B floating windows
                    draw_render_elements(&mut frame, 1.0, &desktop_elements, &[damage])?;
                    // Phone Layer 0.5: Dimming scrim modulated by gesture progress
                    draw_render_elements::<GlesRenderer, _, _>(&mut frame, 1.0, &scrim_elements, &[damage])?;
                    // Phone Layer 1: applications workspace (fullscreen or transformed card)
                    draw_render_elements(&mut frame, 1.0, &app_elements, &[damage])?;
                    // Phone Layer 2: recents / overview
                    draw_render_elements(&mut frame, 1.0, &overview_elements, &[damage])?;
                }

                // Phone Layer 3: persistent system chrome
                draw_render_elements(&mut frame, 1.0, &chrome_elements, &[damage])?;

                // Top layer-shell (panels, docks, applets)
                draw_render_elements(&mut frame, 1.0, &top_elements, &[damage])?;

                // LAYER 5: Overlay (e.g. popups / lock / overview overlay, QuickSettings tiles)
                draw_render_elements(&mut frame, 1.0, &overlay_elements, &[damage])?;

                if let Some(el) = splash_bg {
                    draw_render_elements::<GlesRenderer, _, _>(&mut frame, 1.0, &[el], &[damage])?;
                }
                if let Some(el) = splash_logo {
                    draw_render_elements::<GlesRenderer, _, _>(&mut frame, 1.0, &[el], &[damage])?;
                }

                let _ = frame.finish()?;
                drop(framebuffer);

                if state.pending_phone_screenshot
                    || std::path::Path::new("/tmp/take_screenshot").exists()
                {
                    state.pending_phone_screenshot = false;
                    let _ = std::fs::remove_file("/tmp/take_screenshot");
                    let full_w = if state.is_convergence_active {
                        PHONE_W + 1280
                    } else {
                        PHONE_W
                    };
                    let full_h = PHONE_H;
                    let full_size: smithay::utils::Size<i32, smithay::utils::Physical> =
                        (full_w, full_h).into();
                    let full_damage = Rectangle::from_size(full_size);
                    let mut shot_tex: smithay::backend::renderer::gles::GlesTexture =
                        smithay::backend::renderer::Offscreen::create_buffer(
                            renderer,
                            smithay::backend::allocator::Fourcc::Abgr8888,
                            (full_w, full_h).into(),
                        )?;
                    let mut shot_target = renderer.bind(&mut shot_tex)?;
                    let mut shot_frame =
                        renderer.render(&mut shot_target, full_size, Transform::Flipped180)?;
                    shot_frame.clear(Color32F::new(0.038, 0.030, 0.055, 1.0), &[full_damage])?;
                    if state.is_convergence_active {
                        let divider = Rectangle::new((412, 0).into(), (2, full_h).into());
                        shot_frame.clear(Color32F::new(0.35, 0.25, 0.50, 1.0), &[divider])?;
                    }
                    draw_render_elements(&mut shot_frame, 1.0, &bg_elements, &[full_damage])?;
                    draw_render_elements(&mut shot_frame, 1.0, &bottom_elements, &[full_damage])?;
                    draw_render_elements(&mut shot_frame, 1.0, &shell_base, &[full_damage])?;
                    draw_render_elements(&mut shot_frame, 1.0, &desktop_elements, &[full_damage])?;
                    draw_render_elements::<GlesRenderer, _, _>(
                        &mut shot_frame,
                        1.0,
                        &scrim_elements,
                        &[full_damage],
                    )?;
                    draw_render_elements(&mut shot_frame, 1.0, &app_elements, &[full_damage])?;
                    draw_render_elements(&mut shot_frame, 1.0, &overview_elements, &[full_damage])?;
                    draw_render_elements(&mut shot_frame, 1.0, &chrome_elements, &[full_damage])?;
                    draw_render_elements(&mut shot_frame, 1.0, &top_elements, &[full_damage])?;
                    draw_render_elements(&mut shot_frame, 1.0, &overlay_elements, &[full_damage])?;

                    let mut pixels = vec![0u8; (full_w * full_h * 4) as usize];
                    let _ = shot_frame.with_context(|gl| unsafe {
                        use smithay::backend::renderer::gles::ffi;
                        gl.Finish();
                        gl.ReadPixels(
                            0,
                            0,
                            full_w,
                            full_h,
                            ffi::RGBA,
                            ffi::UNSIGNED_BYTE,
                            pixels.as_mut_ptr() as *mut _,
                        );
                    });
                    let _ = shot_frame.finish()?;
                    if let Some(mut img) =
                        image::RgbaImage::from_raw(full_w as u32, full_h as u32, pixels)
                    {
                        image::imageops::flip_vertical_in_place(&mut img);
                        let _ = img.save("/tmp/penumbra_screenshot.png");
                    }
                }

                // Send frame callbacks for smooth animation
                let elapsed = start_time.elapsed().as_millis() as u32;
                for window in state.space.elements() {
                    if let Some(toplevel) = window.toplevel() {
                        send_frames_surface_tree(toplevel.wl_surface(), elapsed);
                    }
                }
                for l in layer_map_for_output(&state.output_a).layers() {
                    send_frames_surface_tree(l.wl_surface(), elapsed);
                }
                if let Some(ref out_b) = state.output_b {
                    for l in layer_map_for_output(out_b).layers() {
                        send_frames_surface_tree(l.wl_surface(), elapsed);
                    }
                }
            }

            backend.submit(Some(&[damage]))?;

            // Avoid pegging CPU when idle, but ensure stutter-free 60Hz/120Hz tracking during active drag
            let is_animating = state.shell_state.is_dragging
                || (state.shell_state.mode == PhoneMode::Overview
                    && (state.shell_state.overview_scroll - state.overview_scroll).abs() > 0.001);
            if is_animating {
                std::thread::sleep(Duration::from_millis(1));
            } else {
                std::thread::sleep(Duration::from_millis(8));
            }
        }

        Ok(())
    }
}

pub(crate) type SurfaceElement = WaylandSurfaceRenderElement<GlesRenderer>;

/// Collects render elements (front-to-back) for a surface tree at `loc`, scaled by `scale`.
pub(crate) fn surface_elements(
    renderer: &mut GlesRenderer,
    surface: &WlSurface,
    loc: (i32, i32),
    scale: f64,
) -> Vec<SurfaceElement> {
    render_elements_from_surface_tree(renderer, surface, loc, scale, 1.0, Kind::Unspecified)
}

/// Clips render elements to `rect` (elements fully outside are dropped).
pub(crate) fn cropped(
    elements: Vec<SurfaceElement>,
    scale: impl Into<smithay::utils::Scale<f64>>,
    rect: Rectangle<i32, Physical>,
) -> Vec<CropRenderElement<SurfaceElement>> {
    let scale = scale.into();
    elements
        .into_iter()
        .filter_map(|e| CropRenderElement::from_element(e, scale, rect))
        .collect()
}

fn phys_rect(x: i32, y: i32, w: i32, h: i32) -> Rectangle<i32, Physical> {
    Rectangle::new((x, y).into(), (w, h).into())
}

/// Dispatches frame callbacks down the surface tree.
pub fn send_frames_surface_tree(surface: &wl_surface::WlSurface, time: u32) {
    with_surface_tree_downward(
        surface,
        (),
        |_, _, &()| TraversalAction::DoChildren(()),
        |_surf, states, &()| {
            for callback in states
                .cached_state
                .get::<SurfaceAttributes>()
                .current()
                .frame_callbacks
                .drain(..)
            {
                callback.done(time);
            }
        },
        |_, _, &()| true,
    );
}
