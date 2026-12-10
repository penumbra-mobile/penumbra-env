//! Slint [`Platform`] driver for Wayland wlr-layer-shell.
//!
//! Integrates the Wayland event queue into a [`calloop::EventLoop`] alongside
//! Slint internal animation timers, bypassing Winit completely.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use calloop::ping::make_ping;
use calloop_wayland_source::WaylandSource;
use log::{debug, error, info, warn};
use slint::platform::{Platform, PlatformError, WindowAdapter};
use smithay_client_toolkit::compositor::CompositorState;
use smithay_client_toolkit::output::OutputState;
use smithay_client_toolkit::registry::RegistryState;
use smithay_client_toolkit::seat::SeatState;
use smithay_client_toolkit::shell::wlr_layer::LayerShell;
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shm::slot::SlotPool;
use smithay_client_toolkit::shm::Shm;
use wayland_client::globals::registry_queue_init;
use wayland_client::{Connection, QueueHandle};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::{
    Anchor, KeyboardInteractivity,
};

fn to_sctk_layer(layer: Layer) -> smithay_client_toolkit::shell::wlr_layer::Layer {
    match layer {
        Layer::Background => smithay_client_toolkit::shell::wlr_layer::Layer::Background,
        Layer::Bottom => smithay_client_toolkit::shell::wlr_layer::Layer::Bottom,
        Layer::Top => smithay_client_toolkit::shell::wlr_layer::Layer::Top,
        Layer::Overlay => smithay_client_toolkit::shell::wlr_layer::Layer::Overlay,
        _ => smithay_client_toolkit::shell::wlr_layer::Layer::Top,
    }
}

fn to_sctk_anchor(anchor: Anchor) -> smithay_client_toolkit::shell::wlr_layer::Anchor {
    smithay_client_toolkit::shell::wlr_layer::Anchor::from_bits_truncate(anchor.bits())
}

fn to_sctk_keyboard(
    interactivity: KeyboardInteractivity,
) -> smithay_client_toolkit::shell::wlr_layer::KeyboardInteractivity {
    match interactivity {
        KeyboardInteractivity::None => {
            smithay_client_toolkit::shell::wlr_layer::KeyboardInteractivity::None
        }
        KeyboardInteractivity::Exclusive => {
            smithay_client_toolkit::shell::wlr_layer::KeyboardInteractivity::Exclusive
        }
        KeyboardInteractivity::OnDemand => {
            smithay_client_toolkit::shell::wlr_layer::KeyboardInteractivity::OnDemand
        }
        _ => smithay_client_toolkit::shell::wlr_layer::KeyboardInteractivity::None,
    }
}

use crate::error::LayerShellError;
use crate::shm::calculate_buffer_size;
use crate::state::AppState;
use crate::window::LayerWindow;
use crate::LayerConfig;

/// Internal holder of runtime event loop and Wayland connection structures.
struct PlatformRuntime {
    connection: Connection,
    app_state: AppState,
    event_loop: calloop::EventLoop<'static, AppState>,
    qh: QueueHandle<AppState>,
    ping: calloop::ping::Ping,
    default_config: LayerConfig,
    active_windows: Vec<Rc<LayerWindow>>,
    egl_display: Option<Rc<crate::egl::EglDisplayContext>>,
}

/// Custom Slint platform backend driver implementing zero-winit layer-shell integration.
pub struct LayerShellPlatform {
    runtime: Rc<RefCell<PlatformRuntime>>,
}

thread_local! {
    static ACTIVE_WINDOWS: RefCell<Vec<std::rc::Weak<LayerWindow>>> = const { RefCell::new(Vec::new()) };
    static WL_COMPOSITOR: RefCell<Option<wayland_client::protocol::wl_compositor::WlCompositor>> = const { RefCell::new(None) };
}

/// Dynamically updates the Wayland input region for a window matching `namespace`.
///
/// When `is_expanded_or_dragging` is true, touch coverage expands fullscreen (`screen_width x screen_height`).
/// When false, touch coverage collapses to the top-edge trigger strip (`screen_width x top_bar_height`).
pub fn set_render_suspended(namespace: &str, suspended: bool) -> bool {
    ACTIVE_WINDOWS.with(|wins| {
        let mut wins_mut = wins.borrow_mut();
        wins_mut.retain(|window| window.strong_count() > 0);
        for weak in wins_mut.iter() {
            if let Some(window) = weak.upgrade() {
                if window.namespace() == namespace {
                    window.set_render_suspended(suspended);
                    return true;
                }
            }
        }
        false
    })
}

pub fn sync_input_region(
    namespace: &str,
    screen_width: i32,
    screen_height: i32,
    top_bar_height: i32,
    is_expanded_or_dragging: bool,
) -> bool {
    WL_COMPOSITOR.with(|comp_cell| {
        let comp_opt = comp_cell.borrow();
        if let Some(ref comp) = *comp_opt {
            ACTIVE_WINDOWS.with(|wins| {
                let mut wins_mut = wins.borrow_mut();
                wins_mut.retain(|w| w.strong_count() > 0);
                for weak in wins_mut.iter() {
                    if let Some(win) = weak.upgrade() {
                        if win.namespace() == namespace {
                            win.sync_input_region(
                                comp,
                                screen_width,
                                screen_height,
                                top_bar_height,
                                is_expanded_or_dragging,
                            );
                            return true;
                        }
                    }
                }
                false
            })
        } else {
            false
        }
    })
}

/// Standalone helper updating the Wayland input region on a surface.
pub fn sync_surface_input_region(
    compositor: &wayland_client::protocol::wl_compositor::WlCompositor,
    surface: &wayland_client::protocol::wl_surface::WlSurface,
    qh: &QueueHandle<crate::state::AppState>,
    screen_width: i32,
    screen_height: i32,
    top_bar_height: i32,
    is_expanded_or_dragging: bool,
) {
    let region = compositor.create_region(qh, ());
    if is_expanded_or_dragging {
        region.add(0, 0, screen_width, screen_height);
    } else {
        region.add(0, 0, screen_width, top_bar_height);
    }
    surface.set_input_region(Some(&region));
    surface.commit();
    region.destroy();
}

impl LayerShellPlatform {
    /// Creates and initializes a new `LayerShellPlatform` backend.
    pub fn new(config: LayerConfig) -> Result<Self, LayerShellError> {
        info!(
            "Connecting to Wayland display for layer-shell backend (namespace='{}')",
            config.namespace
        );

        let connection = Connection::connect_to_env()?;
        let (globals, mut event_queue) = registry_queue_init::<AppState>(&connection).map_err(|e| {
            LayerShellError::ProtocolError(format!("Registry init failed: {:?}", e))
        })?;

        let qh = event_queue.handle();

        // Initialize SCTK registry state
        let registry_state = RegistryState::new(&globals);

        // Bind standard Wayland compositor protocol
        let compositor_state = CompositorState::bind(&globals, &qh).map_err(|e| {
            LayerShellError::ProtocolError(format!("wl_compositor bind failure: {:?}", e))
        })?;

        WL_COMPOSITOR.with(|c| {
            *c.borrow_mut() = Some(compositor_state.wl_compositor().clone());
        });

        // Bind output manager protocol
        let output_state = OutputState::new(&globals, &qh);

        // Bind seat input manager protocol
        let seat_state = SeatState::new(&globals, &qh);

        // Bind shared memory protocol
        let shm = Shm::bind(&globals, &qh)
            .map_err(|e| LayerShellError::ProtocolError(format!("wl_shm bind failure: {:?}", e)))?;

        // Pre-allocate a slot pool capable of holding at least one full window frame
        let initial_buf_size = calculate_buffer_size(config.width.max(1), config.height.max(1));
        let pool = SlotPool::new(initial_buf_size, &shm).map_err(|e| {
            LayerShellError::BufferAllocationError(format!("SlotPool::new failed: {:?}", e))
        })?;

        // Bind wlr-layer-shell protocol
        let layer_shell = LayerShell::bind(&globals, &qh).map_err(|e| {
            LayerShellError::ProtocolError(format!("zwlr_layer_shell_v1 bind failure: {:?}", e))
        })?;

        let exit_flag = Arc::new(AtomicBool::new(false));

        let mut app_state = AppState {
            registry_state,
            compositor_state,
            output_state,
            seat_state,
            shm,
            pool,
            layer_shell,
            pointer: None,
            touch: None,
            keyboard: None,
            keyboard_focus: None,
            windows: Vec::new(),
            touch_targets: std::collections::HashMap::new(),
            exit_flag: exit_flag.clone(),
        };

        // Flush wl_output / wl_seat binds and receive initial output info (name, mode, done)
        // before any window adapter queries `output_state.outputs()`.
        let _ = event_queue.roundtrip(&mut app_state);
        let _ = event_queue.roundtrip(&mut app_state);

        // Create the Calloop event loop
        let event_loop = calloop::EventLoop::<AppState>::try_new().map_err(|e| {
            LayerShellError::EventLoopError(format!("Failed to create calloop event loop: {:?}", e))
        })?;

        let loop_handle = event_loop.handle();

        // Create ping mechanism to wake up event loop from Slint request_redraw
        let (ping, ping_source) = make_ping().map_err(|e| {
            LayerShellError::EventLoopError(format!(
                "Failed to create calloop ping source: {:?}",
                e
            ))
        })?;

        loop_handle
            .insert_source(ping_source, |_event, _metadata, _state: &mut AppState| {
                // Ping event woke up loop; no-op payload
            })
            .map_err(|e| {
                LayerShellError::EventLoopError(format!("Failed to insert ping source: {:?}", e))
            })?;

        // Register the Wayland socket event source
        let wayland_source = WaylandSource::new(connection.clone(), event_queue);
        wayland_source.insert(loop_handle).map_err(|e| {
            LayerShellError::EventLoopError(format!("Failed to insert WaylandSource: {:?}", e))
        })?;

        let runtime = Rc::new(RefCell::new(PlatformRuntime {
            connection,
            app_state,
            event_loop,
            qh,
            ping,
            default_config: config,
            active_windows: Vec::new(),
            egl_display: None,
        }));

        Ok(Self { runtime })
    }
}

// ---------------------------------------------------------------------------
// Slint Platform Trait Implementation
// ---------------------------------------------------------------------------
impl Platform for LayerShellPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        let mut rt = self.runtime.borrow_mut();

        let config = crate::take_next_window_config().unwrap_or_else(|| rt.default_config.clone());

        // 1. Create a base wl_surface from the compositor
        let wl_surface = rt.app_state.compositor_state.create_surface(&rt.qh);

        // Resolve explicit target output if requested
        let target_output = if let Some(ref target_name) = config.output_name {
            let found = rt.app_state.output_state.outputs().find(|output| {
                if let Some(info) = rt.app_state.output_state.info(output) {
                    let name = info.name.as_deref().unwrap_or("");
                    if target_name == "external" {
                        !name.is_empty() && !name.contains("DSI") && !name.contains("Phone")
                    } else {
                        name == target_name.as_str()
                    }
                } else {
                    false
                }
            });
            if found.is_none() {
                return Err(PlatformError::Other(format!(
                    "Target output '{}' not found",
                    target_name
                )));
            }
            found
        } else {
            None
        };

        // 2. Instantiate zwlr_layer_surface_v1 via SCTK
        let sctk_layer = to_sctk_layer(config.layer);
        let layer_surface = rt.app_state.layer_shell.create_layer_surface(
            &rt.qh,
            wl_surface,
            sctk_layer,
            Some(config.namespace.clone()),
            target_output.as_ref(),
        );

        // 3. Configure anchors, geometry, margins, and exclusive zone
        let sctk_anchor = to_sctk_anchor(config.anchor);
        let sctk_keyboard = to_sctk_keyboard(config.keyboard_interactivity);
        layer_surface.set_anchor(sctk_anchor);
        layer_surface.set_size(config.width, config.height);
        let (m_top, m_right, m_bottom, m_left) = config.margin;
        layer_surface.set_margin(m_top, m_right, m_bottom, m_left);
        layer_surface.set_exclusive_zone(config.exclusive_zone);
        layer_surface.set_keyboard_interactivity(sctk_keyboard);

        // 4. Initial commit to instruct compositor to compute layer layout and emit configure
        layer_surface.commit();

        // 5. Determine effective renderer strategy with universal CPU fallback
        let force_software = matches!(
            std::env::var("PENUMBRA_FORCE_SOFTWARE").as_deref(),
            Ok("1") | Ok("true")
        ) || matches!(std::env::var("SLINT_BACKEND").as_deref(), Ok("software"));

        let is_dri_available = std::path::Path::new("/dev/dri/renderD128").exists()
            || std::path::Path::new("/dev/dri/renderD129").exists();

        let effective_renderer = if force_software {
            crate::RendererType::Software
        } else {
            match config.renderer {
                crate::RendererType::Software => crate::RendererType::Software,
                crate::RendererType::Gpu => {
                    if is_dri_available {
                        crate::RendererType::Gpu
                    } else {
                        log::warn!(
                            "GPU acceleration requested for '{}' but no DRI device found; falling back to CPU SoftwareRenderer",
                            config.namespace
                        );
                        crate::RendererType::Software
                    }
                }
                crate::RendererType::Auto => {
                    if is_dri_available {
                        crate::RendererType::Gpu
                    } else {
                        crate::RendererType::Software
                    }
                }
            }
        };

        let egl_display = if effective_renderer == crate::RendererType::Gpu {
            if rt.egl_display.is_none() {
                match crate::egl::EglDisplayContext::new(
                    rt.connection.backend().display_ptr() as *mut std::ffi::c_void,
                ) {
                    Ok(ctx) => rt.egl_display = Some(ctx),
                    Err(e) => {
                        log::warn!(
                            "Wayland EGL display initialization failed ({}); falling back to CPU SoftwareRenderer",
                            e
                        );
                    }
                }
            }
            rt.egl_display.clone()
        } else {
            None
        };

        log::info!(
            "LayerWindow '{}' active renderer: {:?} (configured: {:?}, VBlank dynamic refresh: 60Hz/90Hz/120Hz)",
            config.namespace,
            if egl_display.is_some() {
                crate::RendererType::Gpu
            } else {
                crate::RendererType::Software
            },
            config.renderer
        );

        // 6. Instantiate the Slint window adapter
        let window = LayerWindow::new(
            layer_surface,
            config.width,
            config.height,
            rt.qh.clone(),
            rt.ping.clone(),
            effective_renderer,
            config.namespace.clone(),
            egl_display,
        );

        // 7. Connect window reference to SCTK state handlers
        rt.app_state.windows.push(Rc::downgrade(&window));
        rt.active_windows.push(window.clone());

        ACTIVE_WINDOWS.with(|wins| {
            wins.borrow_mut().push(Rc::downgrade(&window));
        });

        debug!(
            "Created native LayerWindow adapter for namespace '{}'",
            config.namespace
        );

        Ok(window as Rc<dyn WindowAdapter>)
    }

    fn run_event_loop(&self) -> Result<(), PlatformError> {
        debug!("Entering Slint layer-shell event loop");

        loop {
            // Check if the compositor requested window closure
            if self.runtime.borrow().app_state.exit_flag.load(Ordering::SeqCst) {
                info!("Exit flag set; breaking event loop");
                break;
            }

            // Prune dead windows from active_windows
            self.runtime.borrow_mut().active_windows.retain(|w| Rc::strong_count(w) > 1);

            // Perform render pass for each active window if ready and dirty
            let active_windows = self.runtime.borrow().active_windows.clone();
            for window in &active_windows {
                if window.can_render() {
                    let mut rt = self.runtime.borrow_mut();
                    window.render(&mut rt.app_state.pool);
                }
            }

            // Flush pending Wayland outgoing protocol messages
            if let Err(e) = self.runtime.borrow().connection.flush() {
                warn!("Wayland connection flush warning: {:?}", e);
            }

            // Calculate duration until next active Slint timer/animation update
            let timer_duration = slint::platform::duration_until_next_timer_update();
            let timeout = timer_duration.unwrap_or(Duration::from_millis(100));

            // Run event loop pass with dispatch - rt borrow is explicitly scoped and dropped before timers
            let dispatch_result = {
                let mut rt = self.runtime.borrow_mut();
                let PlatformRuntime {
                    ref mut event_loop,
                    ref mut app_state,
                    ..
                } = *rt;
                event_loop.dispatch(Some(timeout), app_state)
            };

            if let Err(e) = dispatch_result {
                error!("Error in calloop event loop dispatch: {:?}", e);
                return Err(PlatformError::Other(format!(
                    "Event loop dispatch error: {:?}",
                    e
                )));
            }

            // Advance Slint timers and trigger animation step (outside of any RefCell borrow)
            slint::platform::update_timers_and_animations();
        }

        Ok(())
    }
}
