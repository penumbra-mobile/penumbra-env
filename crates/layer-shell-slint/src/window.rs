//! Implements [`slint::platform::WindowAdapter`] for native Wayland layer-shell surfaces.

use log::{debug, error, trace, warn};
use slint::platform::femtovg_renderer::FemtoVGRenderer;
use slint::platform::software_renderer::{RepaintBufferType, SoftwareRenderer};
use slint::platform::{Renderer, WindowAdapter, WindowEvent};
use slint::{PhysicalSize, Window};
use smithay_client_toolkit::shell::wlr_layer::LayerSurface;
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shm::slot::SlotPool;
use std::cell::Cell;
use std::rc::{Rc, Weak};
use wayland_client::protocol::wl_shm::Format;
use wayland_client::{Proxy, QueueHandle};

use crate::egl::{EglDisplayContext, EglWindowContext, SharedEglWindowContext};
use crate::shm::{calculate_stride, Argb8888Pixel};
use crate::state::AppState;

enum ActiveRenderer {
    FemtoVg {
        renderer: FemtoVGRenderer,
        egl_window: Rc<EglWindowContext>,
    },
    Software(SoftwareRenderer),
}

/// The primary window adapter linking a Slint [`Window`] to a Wayland [`LayerSurface`].
pub struct LayerWindow {
    /// Slint window handle owned by this adapter.
    window: Window,
    /// Active Slint renderer (FemtoVG OpenGL ES or CPU SoftwareRenderer fallback).
    renderer: ActiveRenderer,
    /// SCTK layer surface representing the native Wayland layer shell entity.
    layer_surface: LayerSurface,
    /// Current window dimensions in physical pixels.
    size: Cell<PhysicalSize>,
    /// Current window dimensions in Wayland logical coordinates.
    logical_size: Cell<(u32, u32)>,
    /// Display output scaling factor (DPI multiplier).
    scale_factor: Cell<f32>,
    /// Flag indicating whether the window has received its initial configure sequence.
    configured: Cell<bool>,
    /// Flag set when Slint requests a new frame to be drawn.
    needs_redraw: Cell<bool>,
    /// Flag indicating a Wayland frame callback (`wl_surface.frame()`) is in flight.
    frame_callback_pending: Cell<bool>,
    /// Coalesces redraws without running a renderer while the surface is hidden.
    render_suspended: Cell<bool>,
    /// Wayland queue handle for scheduling frame callbacks.
    qh: QueueHandle<AppState>,
    /// Ping signal to wake up the Calloop event loop when redraws are requested asynchronously.
    ping: calloop::ping::Ping,
    /// Per-window input normalizer translating Wayland events to Slint window events.
    input_processor: std::cell::RefCell<crate::input::InputProcessor>,
    /// Active rendering strategy (Auto, Software, Gpu).
    renderer_type: Cell<crate::RendererType>,
    /// Persistent CPU backbuffer for `RepaintBufferType::ReusedBuffer` dirty-rect rendering.
    software_backbuffer: std::cell::RefCell<Vec<Argb8888Pixel>>,
    /// Namespace identifier for this layer window.
    namespace: String,
}

impl LayerWindow {
    /// Creates a new `LayerWindow` bound to a Wayland `LayerSurface`.
    pub fn new(
        layer_surface: LayerSurface,
        initial_width: u32,
        initial_height: u32,
        qh: QueueHandle<AppState>,
        ping: calloop::ping::Ping,
        renderer_type: crate::RendererType,
        namespace: String,
        egl_display: Option<Rc<EglDisplayContext>>,
    ) -> Rc<Self> {
        let scale_factor = std::env::var("PENUMBRA_SCALE_FACTOR")
            .ok()
            .and_then(|value| value.parse::<f32>().ok())
            .filter(|value| value.is_finite() && *value > 0.0)
            .unwrap_or(1.0);
        let initial_size = PhysicalSize::new(
            ((initial_width as f32) * scale_factor).round() as u32,
            ((initial_height as f32) * scale_factor).round() as u32,
        );

        let (renderer, effective_renderer_type) = match (renderer_type, egl_display) {
            (crate::RendererType::Gpu, Some(dpy)) => {
                match EglWindowContext::new(
                    dpy,
                    layer_surface.wl_surface().id(),
                    initial_size.width,
                    initial_size.height,
                )
                .map(|c| SharedEglWindowContext(Rc::new(c)))
                .and_then(|egl_win| {
                    FemtoVGRenderer::new(egl_win.clone())
                        .map(|femto| (femto, egl_win.0))
                        .map_err(|e| format!("FemtoVGRenderer::new failed: {e}"))
                }) {
                    Ok((femto, egl_window)) => {
                        debug!("LayerWindow '{}' initialized GPU FemtoVGRenderer", namespace);
                        (
                            ActiveRenderer::FemtoVg {
                                renderer: femto,
                                egl_window,
                            },
                            crate::RendererType::Gpu,
                        )
                    }
                    Err(e) => {
                        warn!(
                            "GPU FemtoVG init failed for '{}': {}; falling back to CPU SoftwareRenderer",
                            namespace, e
                        );
                        let sw = SoftwareRenderer::new();
                        sw.set_repaint_buffer_type(RepaintBufferType::ReusedBuffer);
                        (
                            ActiveRenderer::Software(sw),
                            crate::RendererType::Software,
                        )
                    }
                }
            }
            _ => {
                let sw = SoftwareRenderer::new();
                sw.set_repaint_buffer_type(RepaintBufferType::ReusedBuffer);
                (
                    ActiveRenderer::Software(sw),
                    crate::RendererType::Software,
                )
            }
        };

        Rc::new_cyclic(|weak_adapter: &Weak<Self>| {
            // Slint window requires a Weak<dyn WindowAdapter>
            let weak_dyn: Weak<dyn WindowAdapter> = weak_adapter.clone();
            let window = Window::new(weak_dyn);

            Self {
                window,
                renderer,
                layer_surface,
                size: Cell::new(initial_size),
                logical_size: Cell::new((initial_width, initial_height)),
                scale_factor: Cell::new(scale_factor),
                configured: Cell::new(false),
                needs_redraw: Cell::new(true),
                frame_callback_pending: Cell::new(false),
                render_suspended: Cell::new(false),
                qh,
                ping,
                input_processor: std::cell::RefCell::new(crate::input::InputProcessor::new()),
                renderer_type: Cell::new(effective_renderer_type),
                software_backbuffer: std::cell::RefCell::new(Vec::new()),
                namespace,
            }
        })
    }

    /// Returns the active renderer strategy for this layer surface.
    pub fn renderer_type(&self) -> crate::RendererType {
        self.renderer_type.get()
    }

    /// Returns the namespace identifier for this layer surface.
    pub fn namespace(&self) -> &str {
        &self.namespace
    }

    /// Returns the underlying SCTK [`LayerSurface`].
    pub fn layer_surface(&self) -> &LayerSurface {
        &self.layer_surface
    }

    /// Dynamically sets the Wayland input region on the underlying `wl_surface`.
    ///
    /// When `is_expanded_or_dragging` is false, input is constrained to `top_bar_height` (touch-through).
    /// When true, input covers the full window (`width x height`).
    pub fn sync_input_region(
        &self,
        compositor: &wayland_client::protocol::wl_compositor::WlCompositor,
        screen_width: i32,
        screen_height: i32,
        top_bar_height: i32,
        is_expanded_or_dragging: bool,
    ) {
        let (cur_lw, cur_lh) = self.logical_size.get();
        let eff_w = if cur_lw > 0 { cur_lw as i32 } else { screen_width };
        let eff_h = if cur_lh > 0 { cur_lh as i32 } else { screen_height };
        let region = compositor.create_region(&self.qh, ());
        if is_expanded_or_dragging {
            region.add(0, 0, eff_w.max(1), eff_h.max(1));
        } else if top_bar_height > 0 {
            region.add(0, 0, eff_w.max(1), top_bar_height);
        }
        // When !is_expanded_or_dragging && top_bar_height <= 0, leave `region` empty
        // (zero `add` calls) so the surface is 100% click-through.
        let wl_surface = self.layer_surface.wl_surface();
        wl_surface.set_input_region(Some(&region));
        wl_surface.commit();
        region.destroy();
    }

    /// Returns the current scale factor.
    pub fn scale_factor(&self) -> f32 {
        self.scale_factor.get()
    }

    /// Updates the display scale factor and notifies Slint of the change.
    pub fn set_scale_factor(&self, factor: f32) {
        let factor = factor.max(1.0);
        if (self.scale_factor.get() - factor).abs() > f32::EPSILON {
            self.scale_factor.set(factor);
            let (lw, lh) = self.logical_size.get();
            let phys_size = PhysicalSize::new(
                ((lw as f32) * factor).round() as u32,
                ((lh as f32) * factor).round() as u32,
            );
            self.size.set(phys_size);
            self.dispatch_event(WindowEvent::ScaleFactorChanged {
                scale_factor: factor,
            });
            self.dispatch_event(WindowEvent::Resized {
                size: phys_size.to_logical(factor),
            });
            self.request_redraw();
        }
    }

    /// Handles a Wayland configure event from the compositor (logical coordinates).
    pub fn on_configure(&self, width: u32, height: u32) {
        let (cur_lw, cur_lh) = self.logical_size.get();
        let new_lw = if width > 0 { width } else { cur_lw };
        let new_lh = if height > 0 { height } else { cur_lh };
        self.logical_size.set((new_lw, new_lh));

        let scale = self.scale_factor.get();
        let new_size = PhysicalSize::new(
            ((new_lw as f32) * scale).round() as u32,
            ((new_lh as f32) * scale).round() as u32,
        );
        if self.size.get() != new_size || !self.configured.get() {
            debug!(
                "Configuring LayerWindow surface geometry: {}x{} logical ({}x{} physical @ {}x)",
                new_lw, new_lh, new_size.width, new_size.height, scale
            );
            self.size.set(new_size);
            self.configured.set(true);
            self.dispatch_event(WindowEvent::Resized {
                size: new_size.to_logical(scale),
            });
        }

        self.needs_redraw.set(true);
        self.ping.ping();
    }

    /// Invoked when the compositor completes a frame callback.
    pub fn on_frame_rendered(&self) {
        self.frame_callback_pending.set(false);
        if self.needs_redraw.get() && !self.render_suspended.get() {
            self.ping.ping();
        }
    }

    /// Suspends rendering while retaining the Wayland surface and pending frame callbacks.
    pub fn set_render_suspended(&self, suspended: bool) {
        if self.render_suspended.replace(suspended) != suspended && !suspended {
            self.needs_redraw.set(true);
            self.ping.ping();
        }
    }

    /// Checks if a frame can currently be submitted to the compositor.
    pub fn can_render(&self) -> bool {
        self.configured.get()
            && self.needs_redraw.get()
            && !self.frame_callback_pending.get()
            && !self.render_suspended.get()
    }

    /// Executes the Slint software render pass and commits the resulting buffer to Wayland.
    pub fn render(&self, pool: &mut SlotPool) {
        let width = self.size.get().width;
        let height = self.size.get().height;

        if width == 0 || height == 0 || !self.configured.get() {
            trace!(
                "Skipping render pass: invalid size ({}x{}) or not configured",
                width,
                height
            );
            return;
        }

        // Throttle to compositor refresh rate if a frame callback is already pending
        if self.frame_callback_pending.get() {
            trace!("Skipping render pass: waiting for active frame callback");
            return;
        }

        self.needs_redraw.set(false);
        let wl_surface = self.layer_surface.wl_surface();
        let buf_scale = self.scale_factor().round().max(1.0) as i32;

        match &self.renderer {
            ActiveRenderer::FemtoVg {
                renderer,
                egl_window,
            } => {
                egl_window.ensure_size(width, height);
                wl_surface.set_buffer_scale(buf_scale);
                // Register frame callback before eglSwapBuffers commits the Wayland surface.
                wl_surface.frame(&self.qh, wl_surface.clone());
                self.frame_callback_pending.set(true);

                if let Err(e) = renderer.render() {
                    error!("FemtoVG GPU render pass failed: {:?}", e);
                    self.frame_callback_pending.set(false);
                    return;
                }
            }
            ActiveRenderer::Software(renderer) => {
                let stride = calculate_stride(width);

                // Allocate or reuse a buffer slot from the shared memory pool
                let (buffer, canvas) = match pool.create_buffer(
                    width as i32,
                    height as i32,
                    stride,
                    Format::Argb8888,
                ) {
                    Ok(res) => res,
                    Err(e) => {
                        error!("Failed to allocate SHM buffer from SlotPool: {:?}", e);
                        return;
                    }
                };

                let pixel_count = (width as usize) * (height as usize);
                let mut backbuf = self.software_backbuffer.borrow_mut();
                if backbuf.len() != pixel_count {
                    backbuf.resize(pixel_count, Argb8888Pixel::default());
                    backbuf.fill(Argb8888Pixel::default());
                }

                // Render only dirty Slint regions into the persistent CPU backbuffer
                let dirty_region = renderer.render(&mut backbuf, width as usize);

                // Safety: Argb8888Pixel is #[repr(C)] with 4 u8 bytes, identical to 32-bit ARGB8888.
                let pixels: &mut [Argb8888Pixel] = unsafe {
                    std::slice::from_raw_parts_mut(
                        canvas.as_mut_ptr() as *mut Argb8888Pixel,
                        pixel_count.min(canvas.len() / 4),
                    )
                };
                let copy_len = pixel_count.min(pixels.len());
                pixels[..copy_len].copy_from_slice(&backbuf[..copy_len]);

                wl_surface.set_buffer_scale(buf_scale);

                // Attach the rendered SHM buffer
                if let Err(e) = buffer.attach_to(wl_surface) {
                    error!("Failed to attach SHM buffer to wl_surface: {:?}", e);
                    return;
                }

                let origin = dirty_region.bounding_box_origin();
                let bsize = dirty_region.bounding_box_size();
                if bsize.width > 0 && bsize.height > 0 {
                    wl_surface.damage_buffer(
                        origin.x,
                        origin.y,
                        bsize.width as i32,
                        bsize.height as i32,
                    );
                } else {
                    wl_surface.damage_buffer(0, 0, width as i32, height as i32);
                }

                // Register a frame callback to sync with the display's VBlank / refresh rate
                wl_surface.frame(&self.qh, wl_surface.clone());
                self.frame_callback_pending.set(true);

                // Commit pending state changes atomically
                wl_surface.commit();
            }
        }

        trace!("Committed Wayland surface frame ({}x{})", width, height);
    }

    /// Dispatches a window event to the Slint internal component tree.
    pub fn dispatch_event(&self, event: WindowEvent) {
        self.window.dispatch_event(event);
    }

    /// Normalizes and dispatches a pointer event to this window.
    pub fn process_pointer_event(&self, event: &smithay_client_toolkit::seat::pointer::PointerEvent) {
        // Wayland pointer events are already in surface-local logical coordinates.
        let slint_events = self.input_processor.borrow_mut().process_pointer_event(event, 1.0);
        for slint_event in slint_events {
            self.dispatch_event(slint_event);
        }
    }

    /// Handles touch down on this window.
    pub fn process_touch_down(&self, id: i32, pos: (f64, f64)) {
        // Wayland touch coordinates are already in surface-local logical coordinates.
        let slint_events = self.input_processor.borrow_mut().touch_down(id, pos, 1.0);
        for slint_event in slint_events {
            self.dispatch_event(slint_event);
        }
    }

    /// Handles touch motion on this window.
    pub fn process_touch_motion(&self, id: i32, pos: (f64, f64)) {
        let slint_events = self.input_processor.borrow_mut().touch_motion(id, pos, 1.0);
        for slint_event in slint_events {
            self.dispatch_event(slint_event);
        }
    }

    /// Handles touch up on this window.
    pub fn process_touch_up(&self, id: i32) {
        let slint_events = self.input_processor.borrow_mut().touch_up(id, 1.0);
        for slint_event in slint_events {
            self.dispatch_event(slint_event);
        }
    }

    /// Handles touch cancel on this window.
    pub fn process_touch_cancel(&self) {
        let slint_events = self.input_processor.borrow_mut().touch_cancel(1.0);
        for slint_event in slint_events {
            self.dispatch_event(slint_event);
        }
    }
}

// ---------------------------------------------------------------------------
// WindowAdapter Trait Implementation
// ---------------------------------------------------------------------------
impl WindowAdapter for LayerWindow {
    fn window(&self) -> &Window {
        &self.window
    }

    fn size(&self) -> PhysicalSize {
        self.size.get()
    }

    fn renderer(&self) -> &dyn Renderer {
        match &self.renderer {
            ActiveRenderer::FemtoVg { renderer, .. } => renderer,
            ActiveRenderer::Software(r) => r,
        }
    }

    fn request_redraw(&self) {
        self.needs_redraw.set(true);
        if !self.render_suspended.get() {
            self.ping.ping();
        }
    }

    fn set_visible(&self, _visible: bool) -> Result<(), slint::PlatformError> {
        // Layer surfaces are mapped automatically once configured and committed
        Ok(())
    }
}
