//! Native DRM/libseat backend entry point.

use std::error::Error;
use std::time::{Duration, Instant};

use smithay::{
    backend::{
        allocator::{
            dmabuf::Dmabuf,
            gbm::{GbmAllocator, GbmBufferFlags, GbmDevice},
            Format, Fourcc, Modifier, Buffer as _,
        },
        drm::{DrmDevice, DrmDeviceFd, GbmBufferedSurface},
        egl::{EGLContext, EGLDevice, EGLDisplay},
        libinput::{LibinputInputBackend, LibinputSessionInterface},
        renderer::{
            damage::OutputDamageTracker,
            element::utils::CropRenderElement,
            gles::GlesRenderer,
            utils::draw_render_elements,
            Bind, Color32F, Frame, ImportDma, Renderer,
        },
        session::{libseat::LibSeatSession, Event as SessionEvent, Session},
        udev::UdevBackend,
    },
    desktop::layer_map_for_output,
    output::{Mode, Output, PhysicalProperties, Scale, Subpixel},
    reexports::{
        drm::control::{connector, Device as DrmControlDevice},
        input::Libinput,
        rustix::fs::OFlags,
        wayland_server::{Client, Display, ListeningSocket},
    },
    utils::{DeviceFd, Physical, Rectangle, Size, Transform},
    wayland::{
        compositor::CompositorState,
        input_method::InputMethodManagerState,
        output::OutputManagerState,
        selection::data_device::DataDeviceState,
        shell::{
            wlr_layer::{Layer, WlrLayerShellState},
            xdg::XdgShellState,
        },
        shm::ShmState,
        text_input::TextInputManagerState,
        virtual_keyboard::VirtualKeyboardManagerState,
    },
};

use crate::{
    native_input::{self, InputState},
    phone::{
        self, resolve_app_icon_target, runtime_path, write_atomic, PhoneMode,
        ShellState, APP_H, APP_Y, CARD_Y, OVERVIEW_SCALE, PHONE_H, PHONE_W,
    },
    server::{
        cropped, send_frames_surface_tree, surface_elements, ClientState, PenumbraCompositor,
        PenumbraServerState, SurfaceElement,
    },
};
use penumbra_gestures::compute_home_collapse_scale;

/// Reads a boolean key from `PENUMBRA_<ENV_KEY>` or `penumbra/drm.conf`
/// (`$XDG_CONFIG_HOME/penumbra/drm.conf`, `~/.config/penumbra/drm.conf`, `/etc/penumbra/drm.conf`).
fn read_drm_flag(env_key: &str, conf_key: &str) -> bool {
    if let Ok(val) = std::env::var(env_key) {
        let v = val.trim().to_ascii_lowercase();
        if matches!(v.as_str(), "1" | "true" | "yes" | "on") {
            return true;
        }
        if matches!(v.as_str(), "0" | "false" | "no" | "off") {
            return false;
        }
    }

    let mut candidates = Vec::new();
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        candidates.push(std::path::PathBuf::from(xdg).join("penumbra/drm.conf"));
    }
    if let Ok(home) = std::env::var("HOME") {
        candidates.push(std::path::PathBuf::from(home).join(".config/penumbra/drm.conf"));
    }
    candidates.push(std::path::PathBuf::from("/etc/penumbra/drm.conf"));

    for path in candidates {
        if let Ok(contents) = std::fs::read_to_string(&path) {
            for line in contents.lines() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                if let Some((k, v)) = line.split_once('=') {
                    if k.trim() == conf_key {
                        let v = v.trim().to_ascii_lowercase();
                        return matches!(v.as_str(), "1" | "true" | "yes" | "on");
                    }
                }
            }
        }
    }
    false
}

fn filter_drm_formats(formats: &[Format], no_modifiers: bool, prefer_linear: bool) -> Vec<Format> {
    if prefer_linear {
        let linear: Vec<Format> = formats
            .iter()
            .copied()
            .filter(|f| f.modifier == Modifier::Linear)
            .collect();
        if !linear.is_empty() {
            return linear;
        }
    }
    if !no_modifiers {
        return formats.to_vec();
    }
    // Match wlroots WLR_DRM_NO_MODIFIERS=1: force Modifier::Invalid so Smithay
    // uses implicit-modifier gbm_bo_create + drmModeAddFB instead of AddFB2WithModifiers.
    let implicit: Vec<Format> = formats
        .iter()
        .copied()
        .filter(|f| f.modifier == Modifier::Invalid)
        .collect();
    if implicit.is_empty() {
        vec![
            Format {
                code: Fourcc::Abgr8888,
                modifier: Modifier::Invalid,
            },
            Format {
                code: Fourcc::Argb8888,
                modifier: Modifier::Invalid,
            },
        ]
    } else {
        implicit
    }
}

fn dmabuf_with_modifier(src: &Dmabuf, modifier: Modifier) -> Option<Dmabuf> {
    use smithay::backend::allocator::dmabuf::DmabufFlags;
    use smithay::backend::allocator::Buffer;
    let mut builder = Dmabuf::builder(
        src.size(),
        src.format().code,
        modifier,
        DmabufFlags::empty(),
    );
    for (idx, ((fd, offset), stride)) in src
        .handles()
        .zip(src.offsets())
        .zip(src.strides())
        .enumerate()
    {
        let owned = fd.try_clone_to_owned().ok()?;
        if !builder.add_plane(owned, idx as u32, offset, stride) {
            return None;
        }
    }
    if let Some(node) = src.node() {
        builder.set_node(node);
    }
    builder.build()
}

fn find_gpu_render_node() -> Option<smithay::backend::drm::DrmNode> {
    let mut candidates: Vec<std::path::PathBuf> = std::fs::read_dir("/dev/dri")
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("renderD"))
        })
        .collect();
    candidates.sort();
    // Prefer non-display-only GPU render nodes (e.g. sgpu renderD129 over exynos-drm renderD128).
    let preferred = candidates.iter().find(|p| {
        let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
            return false;
        };
        let driver_link = format!("/sys/class/drm/{name}/device/driver");
        let driver = std::fs::read_link(&driver_link)
            .ok()
            .and_then(|d| d.file_name().map(|f| f.to_string_lossy().into_owned()))
            .unwrap_or_default();
        !matches!(
            driver.as_str(),
            "exynos-drm" | "vgem" | "vkms" | "simple-framebuffer" | ""
        )
    });
    preferred
        .or_else(|| candidates.first())
        .and_then(|p| smithay::backend::drm::DrmNode::from_path(p).ok())
}

#[derive(Clone)]
pub struct PenumbraGbmAllocator {
    inner: GbmAllocator<DrmDeviceFd>,
    card_gbm: GbmDevice<DrmDeviceFd>,
    gpu_allocator: Option<GbmAllocator<DrmDeviceFd>>,
    prefer_linear_modifier: bool,
}

impl smithay::backend::allocator::Allocator for PenumbraGbmAllocator {
    type Buffer = smithay::backend::allocator::gbm::GbmBuffer;
    type Error = std::io::Error;

    fn create_buffer(
        &mut self,
        width: u32,
        height: u32,
        fourcc: Fourcc,
        modifiers: &[Modifier],
    ) -> Result<Self::Buffer, Self::Error> {
        if self.prefer_linear_modifier {
            if let Some(ref mut gpu_alloc) = self.gpu_allocator {
                use smithay::backend::allocator::dmabuf::AsDmabuf;
                static LOG_ALLOC_ONCE: std::sync::Once = std::sync::Once::new();
                match gpu_alloc.create_buffer_with_flags(
                    width,
                    height,
                    fourcc,
                    &[Modifier::Linear],
                    GbmBufferFlags::RENDERING | GbmBufferFlags::LINEAR,
                ) {
                    Ok(gpu_buf) => match gpu_buf.export() {
                        Ok(dmabuf) => {
                            let implicit_dmabuf =
                                dmabuf_with_modifier(&dmabuf, Modifier::Invalid).unwrap_or(dmabuf);
                            match implicit_dmabuf
                                .import_to(&self.card_gbm, GbmBufferFlags::SCANOUT)
                                .or_else(|_| {
                                    implicit_dmabuf.import_to(
                                        &self.card_gbm,
                                        GbmBufferFlags::SCANOUT | GbmBufferFlags::LINEAR,
                                    )
                                }) {
                                Ok(imported) => return Ok(imported),
                                Err(err) => LOG_ALLOC_ONCE.call_once(|| {
                                    tracing::warn!(?err, "gpu_buf import_to card_gbm failed");
                                }),
                            }
                        }
                        Err(err) => LOG_ALLOC_ONCE.call_once(|| {
                            tracing::warn!(?err, "gpu_buf.export() failed");
                        }),
                    },
                    Err(err) => LOG_ALLOC_ONCE.call_once(|| {
                        tracing::warn!(?err, "gpu_alloc.create_buffer_with_flags failed");
                    }),
                }
            }
        }
        if self.prefer_linear_modifier
            && !modifiers.contains(&Modifier::Linear)
            && modifiers.iter().all(|m| *m == Modifier::Invalid)
        {
            if let Ok(buf) = self.inner.create_buffer_with_flags(
                width,
                height,
                fourcc,
                &[Modifier::Linear],
                GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT,
            ) {
                return Ok(buf);
            }
            if let Ok(buf) = self.inner.create_buffer_with_flags(
                width,
                height,
                fourcc,
                &[Modifier::Invalid],
                GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT | GbmBufferFlags::LINEAR,
            ) {
                return Ok(buf);
            }
        }
        self.inner.create_buffer(width, height, fourcc, modifiers)
    }
}

type NativeSurface = GbmBufferedSurface<PenumbraGbmAllocator, ()>;

/// Logical phone canvas to physical panel mapping: uniform scale plus letterbox offset.
#[derive(Clone, Copy)]
pub(crate) struct Canvas {
    pub(crate) scale: f64,
    /// Logical offset that centers the canvas on the panel.
    offset: (i32, i32),
}

impl Canvas {
    pub(crate) fn new(physical: (u32, u32), logical: (u32, u32)) -> Self {
        let scale = phone::native_output_scale(physical, logical);
        let offset = phone::letterbox_offset(physical, logical, scale);
        Self { scale, offset }
    }

    /// Physical pixel position of a logical point.
    pub(crate) fn loc(&self, x: i32, y: i32) -> (i32, i32) {
        (
            ((x + self.offset.0) as f64 * self.scale).round() as i32,
            ((y + self.offset.1) as f64 * self.scale).round() as i32,
        )
    }

    /// Physical rectangle covering a logical rectangle.
    pub(crate) fn rect(&self, x: i32, y: i32, w: i32, h: i32) -> Rectangle<i32, Physical> {
        let (x0, y0) = self.loc(x, y);
        let (x1, y1) = self.loc(x + w, y + h);
        Rectangle::new((x0, y0).into(), (x1 - x0, y1 - y0).into())
    }

    /// Logical position of a physical panel pixel. May fall outside the canvas on letterbox bars.
    pub(crate) fn to_logical(&self, x: f64, y: f64) -> (f64, f64) {
        (
            x / self.scale - self.offset.0 as f64,
            y / self.scale - self.offset.1 as f64,
        )
    }
}

pub struct KmsOutputSurface {
    pub connector: connector::Handle,
    pub crtc: smithay::reexports::drm::control::crtc::Handle,
    pub output: Output,
    pub surface: NativeSurface,
    pub mode: smithay::reexports::drm::control::Mode,
    pub damage_tracker: OutputDamageTracker,
    pub tracker_key: (i32, i32, i32, Transform),
    pub offscreen_rb: Option<smithay::backend::renderer::gles::GlesRenderbuffer>,
    pub offscreen_size: (i32, i32),
    pub use_offscreen_fb: bool,
}

smithay::backend::renderer::element::render_elements! {
    PhoneElement<=GlesRenderer>;
    Surface=SurfaceElement,
    Crop=CropRenderElement<SurfaceElement>,
    Memory=smithay::backend::renderer::element::memory::MemoryRenderBufferRenderElement<GlesRenderer>,
    Solid=smithay::backend::renderer::element::solid::SolidColorRenderElement,
}

struct NativeState {
    primary: KmsOutputSurface,
    externals: std::collections::HashMap<smithay::reexports::drm::control::crtc::Handle, KmsOutputSurface>,
    device: DrmDevice,
    drm_fd: DrmDeviceFd,
    allocator: PenumbraGbmAllocator,
    renderer_formats: Vec<smithay::backend::allocator::Format>,
    dh: smithay::reexports::wayland_server::DisplayHandle,
    renderer: GlesRenderer,
    is_software_egl: bool,
    last_frame: Instant,
    canvas: Canvas,
    listener: ListeningSocket,
    display: Display<PenumbraServerState>,
    server: PenumbraServerState,
    clients: Vec<Client>,
    input: InputState,
    started: Instant,
    last_ipc_poll: Instant,
    last_osk_poll: Instant,
    last_tmp_poll: Instant,
}

impl NativeState {
    /// Rescans DRM connectors using cosmic-comp's display configuration algorithm
    /// to hotplug or unplug an arbitrary number of external desktop monitors.
    pub fn rescan_external_connector(&mut self) {
        let Ok(resources) = self.drm_fd.resource_handles() else {
            return;
        };
        let discovered = crate::outputs::enumerate_connectors(&self.drm_fd, &resources);

        // 1. Detect disconnected external displays that are currently active
        let mut disconnected_crtcs = Vec::new();
        for (crtc, ext) in &self.externals {
            let still_connected = discovered
                .iter()
                .any(|d| d.handle == ext.connector && d.is_connected);
            if !still_connected {
                disconnected_crtcs.push(*crtc);
            }
        }

        for crtc in disconnected_crtcs {
            if let Some(removed_ext) = self.externals.remove(&crtc) {
                tracing::info!(connector = ?removed_ext.connector, "External display disconnected via DRM/KMS");
                self.server.space.unmap_output(&removed_ext.output);
                self.server.external_outputs.retain(|_, o| o != &removed_ext.output);
                self.server.output_b = self.server.external_outputs.values().next().cloned();
                self.server.is_convergence_active = !self.server.external_outputs.is_empty();
                self.server.migrate_desktop_surfaces_from_output(&removed_ext.output);
                self.server.primary_dirty = true;
                self.server.external_dirty = true;
            }
        }

        // 2. Detect newly connected external displays
        for discovered_conn in discovered.into_iter().filter(|c| !c.is_internal && c.is_connected) {
            let already_mapped = self.externals.values().any(|e| e.connector == discovered_conn.handle);
            if already_mapped {
                continue;
            }

            tracing::info!(connector = %discovered_conn.name, "External display connected via DRM/KMS");
            let Ok(conn_info) = self.drm_fd.get_connector(discovered_conn.handle, true) else {
                continue;
            };

            let mut occupied = vec![self.primary.crtc];
            occupied.extend(self.externals.keys().copied());

            let Some(crtc) = crate::outputs::find_compatible_crtc(&self.drm_fd, &conn_info, &resources, &occupied) else {
                tracing::warn!(connector = %discovered_conn.name, "No compatible CRTC available for external connector");
                continue;
            };

            let Some(drm_mode) = conn_info.modes().iter().find(|m| m.mode_type().contains(smithay::reexports::drm::control::ModeTypeFlags::PREFERRED))
                .or_else(|| conn_info.modes().iter().max_by_key(|m| m.size().0 as u32 * m.size().1 as u32))
                .cloned() else {
                tracing::warn!(connector = %discovered_conn.name, "External connector has no usable DRM mode");
                continue;
            };

            let drm_surface = match self.device.create_surface(crtc, drm_mode, &[discovered_conn.handle]) {
                Ok(s) => s,
                Err(err) => {
                    tracing::error!(?err, connector = %discovered_conn.name, "Failed to create DRM surface for external display");
                    continue;
                }
            };

            let no_mods = read_drm_flag("PENUMBRA_DRM_NO_MODIFIERS", "no_modifiers")
                || read_drm_flag("PENUMBRA_EXTERNAL_DRM_NO_MODIFIERS", "external_no_modifiers");
            let ext_formats = filter_drm_formats(
                &self.renderer_formats,
                no_mods,
                self.allocator.prefer_linear_modifier,
            );
            if no_mods {
                tracing::info!(connector = %discovered_conn.name, count = ext_formats.len(), "Using linear-only DRM formats (no_modifiers) for external display");
            }

            let surface = match GbmBufferedSurface::<_, ()>::new(
                drm_surface,
                self.allocator.clone(),
                &[Fourcc::Abgr8888, Fourcc::Argb8888],
                ext_formats,
            ) {
                Ok(s) => s,
                Err(err) => {
                    tracing::error!(?err, connector = %discovered_conn.name, "Failed to create GBM buffered surface for external display");
                    continue;
                }
            };

            let mode_ext = Mode {
                size: (drm_mode.size().0 as i32, drm_mode.size().1 as i32).into(),
                refresh: drm_mode.vrefresh() as i32 * 1000,
            };
            let output_ext = Output::new(
                discovered_conn.name.clone(),
                discovered_conn.physical,
            );
            output_ext.create_global::<PenumbraServerState>(&self.dh);
            output_ext.set_preferred(mode_ext);

            // Compute continuous multi-display coordinates
            let mut external_list: Vec<(String, Size<i32, smithay::utils::Logical>)> = self
                .server
                .external_outputs
                .iter()
                .map(|(name, o)| {
                    let log_size: Size<i32, smithay::utils::Logical> = o
                        .current_mode()
                        .map(|m| (m.size.w, m.size.h).into())
                        .unwrap_or_else(|| (1920, 1080).into());
                    (name.clone(), log_size)
                })
                .collect();
            let new_log_size: Size<i32, smithay::utils::Logical> = (mode_ext.size.w, mode_ext.size.h).into();
            external_list.push((discovered_conn.name.clone(), new_log_size));
            let layout = crate::outputs::compute_default_multi_display_layout(&external_list);
            let my_layout = layout.iter().find(|d| d.id == discovered_conn.name);
            let out_pos = my_layout.map(|l| (l.position.x, l.position.y)).unwrap_or((PHONE_W, 0));

            let (_, ext_scales) = phone::read_displays_scale_config();
            let ext_scale = ext_scales
                .iter()
                .find(|(c, _)| c == &discovered_conn.name)
                .map(|(_, s)| *s)
                .unwrap_or(1.0);
            let smithay_scale = if (ext_scale - ext_scale.round()).abs() < 0.01 {
                Scale::Integer(ext_scale.round() as i32)
            } else {
                Scale::Fractional(ext_scale)
            };

            output_ext.change_current_state(
                Some(mode_ext),
                Some(smithay::utils::Transform::Normal),
                Some(smithay_scale),
                Some(out_pos.into()),
            );
            self.server.space.map_output(&output_ext, out_pos);
            self.server.external_outputs.insert(discovered_conn.name.clone(), output_ext.clone());
            self.server.output_b = self.server.external_outputs.values().next().cloned();
            self.server.is_convergence_active = true;

            let mode_sz = (drm_mode.size().0 as i32, drm_mode.size().1 as i32);
            self.externals.insert(crtc, KmsOutputSurface {
                connector: discovered_conn.handle,
                crtc,
                output: output_ext,
                surface,
                mode: drm_mode,
                damage_tracker: OutputDamageTracker::new(mode_sz, 1.0, Transform::Normal),
                tracker_key: (mode_sz.0, mode_sz.1, 100, Transform::Normal),
                offscreen_rb: None,
                offscreen_size: (0, 0),
                use_offscreen_fb: false,
            });
            self.server.external_dirty = true;
            tracing::info!(connector = %discovered_conn.name, mode = ?mode_ext, pos = ?out_pos, "External desktop output successfully initialized");
        }
    }
}

/// Layer-shell surfaces on `layer` of Output A, placed on the logical canvas.
fn layer_elements_transformed(
    renderer: &mut GlesRenderer,
    output: &Output,
    canvas: Canvas,
    layer: Layer,
    offset_x: i32,
    offset_y: i32,
    scale_factor: f64,
) -> Vec<SurfaceElement> {
    let layer_map = layer_map_for_output(output);
    let mut elements = Vec::new();
    let keyboard_open = if layer == Layer::Top {
        let path = runtime_path(phone::SHELL_STATE_FILE).with_file_name("penumbra-keyboard-state");
        std::fs::read_to_string(path).map(|c| c.contains("open=1")).unwrap_or(false)
    } else {
        true
    };

    for surface in layer_map.layers().filter(|surface| surface.layer() == layer) {
        if surface.namespace().contains("keyboard") && !keyboard_open {
            continue;
        }
        let Some(geometry) = layer_map.layer_geometry(surface) else {
            continue;
        };
        // Background surfaces are anchored with optional depth offset; others use layer geometry
        let (x, y) = if layer == Layer::Background {
            (offset_x, offset_y)
        } else {
            (geometry.loc.x + offset_x, geometry.loc.y + offset_y)
        };
        elements.extend(surface_elements(
            renderer,
            surface.wl_surface(),
            canvas.loc(x, y),
            canvas.scale * scale_factor,
        ));
    }
    elements
}

fn layer_elements(
    renderer: &mut GlesRenderer,
    output: &Output,
    canvas: Canvas,
    layer: Layer,
) -> Vec<SurfaceElement> {
    layer_elements_transformed(renderer, output, canvas, layer, 0, 0, 1.0)
}

/// Active phone application, cropped to the app work area and transformed interactively during gestures.
fn app_elements(
    renderer: &mut GlesRenderer,
    server: &PenumbraServerState,
    canvas: Canvas,
) -> Vec<CropRenderElement<SurfaceElement>> {
    if !server.phone_app_visible() {
        return Vec::new();
    }
    let mut elements = Vec::new();
    let (lw, lh) = server.phone_logical_size;
    let app_h = (lh - (PHONE_H - APP_H)).max(1);
    let phone_clip = canvas.rect(0, 0, lw, lh);
    let switch_dx = server.nav_switch_dx;

    if server.nav_switch_active || server.nav_switch_spring.is_some() || switch_dx.abs() > 0.5 {
        // Quick Switch: 0.94x subtle card scale, 16px inter-card gutter
        let cur_scale = if server.nav_switch_spring.is_none() && !server.nav_switch_active {
            1.0
        } else {
            (1.0 - (switch_dx.abs() / (lw as f64 * 4.0))).clamp(0.94, 1.0)
        };
        let cur_w = (lw as f64 * cur_scale).round() as i32;
        let cur_h = (app_h as f64 * cur_scale).round() as i32;
        let cur_y = APP_Y + (app_h - cur_h) / 2;
        let cur_x = (switch_dx + ((lw - cur_w) / 2) as f64).round() as i32;
        let draw_scale = cur_scale * canvas.scale;

        if let Some(cur_surface) = server.active_phone_surface() {
            let rect = canvas.rect(cur_x, cur_y, cur_w, cur_h);
            if let Some(clip) = rect.intersection(phone_clip) {
                elements.extend(cropped(
                    surface_elements(renderer, &cur_surface, canvas.loc(cur_x, cur_y), draw_scale),
                    draw_scale,
                    clip,
                ));
            }
        }

        if server.phone_tasks.len() > 1 {
            if switch_dx > 0.0 {
                // Dragging right -> previous task enters from left with 16px gutter
                if let Some(prev_task) = server.phone_tasks.last() {
                    if let Some(toplevel) = prev_task.window.toplevel() {
                        let prev_x = cur_x - cur_w - 16;
                        let rect = canvas.rect(prev_x, cur_y, cur_w, cur_h);
                        if let Some(clip) = rect.intersection(phone_clip) {
                            elements.extend(cropped(
                                surface_elements(renderer, toplevel.wl_surface(), canvas.loc(prev_x, cur_y), draw_scale),
                                draw_scale,
                                clip,
                            ));
                        }
                    }
                }
            } else {
                // Dragging left -> next task enters from right with 16px gutter
                if let Some(next_task) = server.phone_tasks.get(1) {
                    if let Some(toplevel) = next_task.window.toplevel() {
                        let next_x = cur_x + cur_w + 16;
                        let rect = canvas.rect(next_x, cur_y, cur_w, cur_h);
                        if let Some(clip) = rect.intersection(phone_clip) {
                            elements.extend(cropped(
                                surface_elements(renderer, toplevel.wl_surface(), canvas.loc(next_x, cur_y), draw_scale),
                                draw_scale,
                                clip,
                            ));
                        }
                    }
                }
            }
        }
        return elements;
    }

    // In Overview mode, all rendering (including card expansion to fullscreen)
    // is cleanly handled by overview_elements without split rendering or ghost windows.
    if server.shell_state.mode == PhoneMode::Overview {
        return Vec::new();
    }

    let expanding_task = server.phone_tasks.first();
    let Some(surface) = expanding_task.and_then(|t| t.window.toplevel()).map(|tl| tl.wl_surface().clone()) else {
        return Vec::new();
    };

    let nav_progress = if server.is_nav_animating() {
        server.nav_gesture_progress
    } else {
        0.0
    };

    if nav_progress > 0.001 {
        if server.nav_target == Some(penumbra_gestures::NavigationTarget::Home) {
            // Dismiss to home: track and collapse window into target icon coordinate
            let active_app_id = server.phone_tasks.first().map(|t| t.app_id()).unwrap_or_default();
            let (target_icon_x, target_icon_y) = resolve_app_icon_target(&active_app_id);
            let t = nav_progress.clamp(0.0, 1.0);
            let scale_factor = compute_home_collapse_scale(t);
            let w = (lw as f64 * scale_factor).round() as i32;
            let h = (app_h as f64 * scale_factor).round() as i32;

            let initial_cx = (lw as f64) / 2.0;
            let initial_cy = (APP_Y as f64) + (app_h as f64) / 2.0;
            let cx = initial_cx * (1.0 - t) + (target_icon_x as f64) * t;
            let cy = initial_cy * (1.0 - t) + (target_icon_y as f64) * t;

            let x = (cx - (w as f64) / 2.0).round() as i32;
            let y = (cy - (h as f64) / 2.0).round() as i32;

            let draw_scale = scale_factor * canvas.scale;
            let card_clip = canvas.rect(x, y, w, h);
            if let Some(clip) = card_clip.intersection(phone_clip) {
                elements.extend(cropped(
                    surface_elements(renderer, &surface, canvas.loc(x, y), draw_scale),
                    draw_scale,
                    clip,
                ));
            }
        } else if server.nav_target == Some(penumbra_gestures::NavigationTarget::Overview)
            || (server.nav_gesture_active && server.shell_state.mode != PhoneMode::Overview)
        {
            // Handled smoothly by overview_elements carousel (all cards active and equal distance)
            return elements;
        } else {
            // Active window scaling down to card position during gesture pull-up
            let scale_factor = penumbra_gestures::compute_window_scale(nav_progress);
            let w = (lw as f64 * scale_factor).round() as i32;
            let h = (app_h as f64 * scale_factor).round() as i32;
            let x = ((lw - w) / 2).max(0);
            let card_h = (app_h as f64 * OVERVIEW_SCALE).round() as i32;
            let target_y = ((lh - card_h) / 2) as f64;
            let y = (APP_Y as f64 * (1.0 - nav_progress) + target_y * nav_progress).round() as i32;

            let draw_scale = scale_factor * canvas.scale;
            let card_clip = canvas.rect(x, y, w, h);
            if let Some(clip) = card_clip.intersection(phone_clip) {
                elements.extend(cropped(
                    surface_elements(renderer, &surface, canvas.loc(x, y), draw_scale),
                    draw_scale,
                    clip,
                ));
            }
        }
    } else {
        let geo_loc = expanding_task
            .map(|t| t.window.geometry().loc)
            .unwrap_or_default();
        // Smithay draws a single element slice front-to-back (index 0 on top),
        // so popups must precede the parent surface, with nested popups reversed.
        let is_fs = server.is_active_phone_fullscreen();
        let draw_y = if is_fs { 0 } else { APP_Y };
        let draw_h = if is_fs { lh } else { app_h };
        let popups: Vec<_> =
            smithay::desktop::PopupManager::popups_for_surface(&surface).collect();
        for (popup, popup_offset) in popups.into_iter().rev() {
            elements.extend(cropped(
                surface_elements(
                    renderer,
                    popup.wl_surface(),
                    canvas.loc(popup_offset.x, draw_y + popup_offset.y),
                    canvas.scale,
                ),
                canvas.scale,
                phone_clip,
            ));
        }
        elements.extend(cropped(
            surface_elements(
                renderer,
                &surface,
                canvas.loc(-geo_loc.x, draw_y - geo_loc.y),
                canvas.scale,
            ),
            canvas.scale,
            canvas.rect(0, draw_y, lw, draw_h),
        ));
    }
    elements
}

/// Computes the uniform scale and base Y coordinate for the overview carousel.
/// As the user pulls up higher towards the top of the screen (free play),
/// all cards decrease in size together and lift up, keeping equal distance.
fn compute_carousel_transform(server: &PenumbraServerState) -> (f64, i32) {
    let (_, lh) = server.phone_logical_size;
    let app_h = (lh - (PHONE_H - APP_H)).max(1);
    let card_h = (app_h as f64 * OVERVIEW_SCALE).round() as i32;
    let card_y = ((lh - card_h) / 2).max(APP_Y);
    if server.shell_state.mode == PhoneMode::Overview {
        if server.nav_gesture_active && server.nav_gesture_dy < 0.0 {
            // Dragging higher up in Overview: elastic zoom-out
            let drag_up = (-server.nav_gesture_dy).max(0.0);
            let p_up = (drag_up / (lh as f64 * 0.7)).clamp(0.0, 1.0);
            let scale = OVERVIEW_SCALE - p_up * 0.12; // 0.70 down to 0.58
            let y_lift = (p_up * 70.0).round() as i32;
            (scale, card_y - y_lift)
        } else {
            (OVERVIEW_SCALE, card_y)
        }
    } else if (server.is_nav_animating() || server.nav_gesture_active)
        && server.nav_target != Some(penumbra_gestures::NavigationTarget::Home)
    {
        // Swiping up from an app towards Overview
        let p = server.nav_gesture_progress;
        if p <= 1.0 {
            let scale = 1.0 - p * (1.0 - OVERVIEW_SCALE); // 1.0 down to 0.70
            let y = (APP_Y as f64 * (1.0 - p) + CARD_Y as f64 * p).round() as i32;
            (scale, y)
        } else {
            // Pulled all the way up: zoom out from 0.70 down to ~0.58 and lift
            let over = (p - 1.0).clamp(0.0, 1.0);
            let scale = OVERVIEW_SCALE - over * 0.12;
            let y = CARD_Y - (over * 70.0).round() as i32;
            (scale, y)
        }
    } else {
        (OVERVIEW_SCALE, CARD_Y)
    }
}

/// Overview carousel cards, clipped to the phone canvas.
/// Returns (background_cards, optional_expanding_active_card_with_scale).
fn overview_elements(
    renderer: &mut GlesRenderer,
    server: &PenumbraServerState,
    canvas: Canvas,
) -> (
    Vec<CropRenderElement<SurfaceElement>>,
    Option<(Vec<CropRenderElement<SurfaceElement>>, f64)>,
) {
    let mut cards = Vec::new();
    let is_spring_to_overview = server.nav_target == Some(penumbra_gestures::NavigationTarget::Overview);
    let is_dragging_to_overview = server.nav_gesture_active
        && server.nav_gesture_progress > 0.01
        && server.nav_target != Some(penumbra_gestures::NavigationTarget::Home);

    if (server.shell_state.mode != PhoneMode::Overview && !is_spring_to_overview && !is_dragging_to_overview)
        || server.shell_state.drawer_open
    {
        return (cards, None);
    }
    let (lw, lh) = server.phone_logical_size;
    let app_h = (lh - (PHONE_H - APP_H)).max(1);
    let phone_clip = canvas.rect(0, 0, lw, lh);
    let (scale, base_y) = compute_carousel_transform(server);
    let card_scale = scale * canvas.scale;
    let w = (lw as f64 * scale).round() as i32;
    let h = (app_h as f64 * scale).round() as i32;
    let step = (w + 18).max(1);

    let center_x = ((lw - w) / 2) as f64;

    let is_expanding_to_fullscreen = server.shell_state.mode == PhoneMode::Overview
        && ((server.nav_gesture_active && server.nav_gesture_dy > 0.0)
            || server.nav_target == Some(penumbra_gestures::NavigationTarget::Fullscreen));

    // Expansion progress: 0.0 at rest (Overview), 1.0 when expanded (Fullscreen)
    let p_expand = if is_expanding_to_fullscreen {
        if server.nav_target == Some(penumbra_gestures::NavigationTarget::Fullscreen) {
            (1.0 - server.nav_gesture_progress).clamp(0.0, 1.0)
        } else {
            let denom = (lh as f64) * 0.40;
            (server.nav_gesture_dy / denom).clamp(0.0, 1.0)
        }
    } else {
        0.0
    };

    // 1. Render background (non-active) carousel cards first
    for (index, task) in server.phone_tasks.iter().enumerate() {
        if is_expanding_to_fullscreen && index == server.shell_state.overview_index {
            continue;
        }

        let dist = (index as f64) - server.overview_scroll;
        let x = (center_x - dist * (step as f64)).round() as i32;
        let y = if index == server.shell_state.overview_index && server.shell_state.mode == PhoneMode::Overview {
            base_y + server.shell_state.active_card_dy.round() as i32
        } else {
            base_y
        };

        if x + w <= 0 || x >= lw {
            continue;
        }
        let Some(toplevel) = task.window.toplevel() else {
            continue;
        };
        let card = canvas.rect(x, y, w, h);
        if let Some(clip) = card.intersection(phone_clip) {
            let elements = cropped(
                surface_elements(renderer, toplevel.wl_surface(), canvas.loc(x, y), card_scale),
                card_scale,
                clip,
            );
            cards.extend(elements);
        }
    }

    // 2. When expanding to fullscreen, render the active card ON TOP smoothly scaling to fullscreen
    let mut expanding_card = None;
    if is_expanding_to_fullscreen {
        if let Some(task) = server.phone_tasks.get(server.shell_state.overview_index) {
            if let Some(toplevel) = task.window.toplevel() {
                let expand_scale = scale * (1.0 - p_expand) + 1.0 * p_expand;
                let ew = (lw as f64 * expand_scale).round() as i32;
                let eh = (app_h as f64 * expand_scale).round() as i32;
                let ex = ((lw - ew) / 2).max(0);
                let ey = (base_y as f64 * (1.0 - p_expand) + APP_Y as f64 * p_expand).round() as i32;
                let draw_scale = expand_scale * canvas.scale;

                let card = canvas.rect(ex, ey, ew, eh);
                if let Some(clip) = card.intersection(phone_clip) {
                    let elements = cropped(
                        surface_elements(renderer, toplevel.wl_surface(), canvas.loc(ex, ey), draw_scale),
                        draw_scale,
                        clip,
                    );
                    expanding_card = Some((elements, draw_scale));
                }
            }
        }
    }
    (cards, expanding_card)
}

/// Composes one frame in paint order (bottom to top) and queues it on the panel.
fn render_frame(state: &mut NativeState, buffer: &mut Dmabuf, age: usize) -> Result<(), Box<dyn Error>> {
    let NativeState {
        primary,
        allocator,
        renderer,
        is_software_egl,
        canvas: state_canvas,
        server,
        started,
        ..
    } = state;
    let is_software_egl = *is_software_egl;
    let is_zink = allocator.prefer_linear_modifier;
    let (width, height) = primary.surface.current_mode().size();
    let size: Size<i32, Physical> = (width as i32, height as i32).into();
    let transform = server.output_a.current_transform();
    let transformed_size: Size<i32, Physical> = match transform {
        smithay::utils::Transform::_90
        | smithay::utils::Transform::_270
        | smithay::utils::Transform::Flipped90
        | smithay::utils::Transform::Flipped270 => (height as i32, width as i32).into(),
        _ => size,
    };
    let damage = Rectangle::from_size(transformed_size);
    let (logical_w, logical_h) = server.phone_logical_size;
    let mut canvas = Canvas::new(
        (transformed_size.w as u32, transformed_size.h as u32),
        (logical_w.max(1) as u32, logical_h.max(1) as u32),
    );
    *state_canvas = canvas;

    let mut rot_scrim_alpha: f32 = 0.0;
    if let Some(start) = server.rotation_anim_start {
        let elapsed = start.elapsed().as_secs_f64();
        const ROT_ANIM_DUR: f64 = 0.28;
        if elapsed < ROT_ANIM_DUR {
            let raw_t = (elapsed / ROT_ANIM_DUR).clamp(0.0, 1.0);
            let ease = 1.0 - (1.0 - raw_t).powi(3);
            let s = 0.92 + 0.08 * ease;
            canvas.scale *= s;
            let scaled_w = logical_w as f64 * canvas.scale;
            let scaled_h = logical_h as f64 * canvas.scale;
            let extra_x = ((transformed_size.w as f64 - scaled_w) / (2.0 * canvas.scale)).round() as i32;
            let extra_y = ((transformed_size.h as f64 - scaled_h) / (2.0 * canvas.scale)).round() as i32;
            canvas.offset = (extra_x, extra_y);
            rot_scrim_alpha = ((1.0 - ease) * 0.35) as f32;
        } else {
            server.rotation_anim_start = None;
        }
    }

    let qs_progress = if server.shell_state.drawer_dragging || server.shell_state.drawer_progress > 0.001 {
        server.shell_state.drawer_progress.clamp(0.0, 1.0)
    } else if server.shell_state.drawer_open {
        1.0
    } else {
        0.0
    };
    let app_drawer_progress = server.app_drawer_progress.clamp(0.0, 1.0);
    let drawer_span = (logical_h - (PHONE_H - APP_H - 32)).max(1) as f64;
    let app_drawer_y_offset = ((1.0 - app_drawer_progress) * drawer_span).round() as i32;
    let blur_progress = qs_progress.max(app_drawer_progress);

    // Occlusion culling: skip hidden background/overview layers when an opaque fullscreen app
    // or fully open AppDrawer covers the canvas without active transitions.
    // Only an opaque resting app occludes the background; AppDrawer uses a translucent scrim.
    let app_occludes_bg = server.phone_app_visible()
        && server.shell_state.mode == PhoneMode::App
        && !server.nav_gesture_active
        && !server.nav_switch_active
        && !server.is_nav_animating()
        && qs_progress <= 0.001
        && app_drawer_progress <= 0.001;
    let drawer_occludes_bg = false;

    // Phone Layer 0: homescreen and wallpaper on the background layer (stationary, unshifted).
    let background = if app_occludes_bg || drawer_occludes_bg {
        Vec::new()
    } else {
        layer_elements(renderer, &server.output_a, canvas, Layer::Background)
    };
    let bottom = if !app_occludes_bg && app_drawer_progress > 0.001 {
        layer_elements_transformed(
            renderer,
            &server.output_a,
            canvas,
            Layer::Bottom,
            0,
            app_drawer_y_offset,
            1.0,
        )
    } else {
        Vec::new()
    };

    // Phone Layer 0.5: Dual-Kawase Blurred Wallpaper & Dimming Scrim modulated by gesture progress
    let _nav_progress = if server.is_nav_animating() {
        server.nav_gesture_progress
    } else if server.shell_state.mode == PhoneMode::Overview {
        1.0
    } else {
        0.0
    };

    // Blurred wallpaper overlay is disabled during swiping to maintain crisp background and eliminate tear artifacts
    let blurred_bg: Vec<smithay::backend::renderer::element::memory::MemoryRenderBufferRenderElement<GlesRenderer>> = Vec::new();

    let scrim: Vec<smithay::backend::renderer::element::solid::SolidColorRenderElement> = if server.shell_state.mode == PhoneMode::Overview || (is_software_egl && blur_progress > 0.001) {
        let scrim_alpha = if is_software_egl && blur_progress > 0.001 {
            (blur_progress * 0.72) as f32
        } else {
            0.22f32
        };
        let scrim_buf = smithay::backend::renderer::element::solid::SolidColorBuffer::new(
            (logical_w, logical_h),
            Color32F::new(0.0431, 0.0392, 0.0549, scrim_alpha),
        );
        smithay::backend::renderer::element::AsRenderElements::<GlesRenderer>::render_elements(
            &scrim_buf,
            renderer,
            canvas.loc(0, 0).into(),
            smithay::utils::Scale::from(canvas.scale),
            1.0,
        )
    } else {
        Vec::new()
    };

    // Phone Layer 1: overview carousel thumbnails.
    let (overview, expanding_app) = if app_occludes_bg || drawer_occludes_bg {
        (Vec::new(), None)
    } else {
        overview_elements(renderer, server, canvas)
    };
    // Phone Layer 2: active application inside the system insets (drawn above carousel so expanding card sits on top).
    let apps = if drawer_occludes_bg {
        Vec::new()
    } else {
        app_elements(renderer, server, canvas)
    };
    // Solid OLED backing behind a resting fullscreen app so cell-snapping clients (e.g. foot)
    // cannot expose the homescreen/wallpaper along the right or bottom edge.
    let app_backing: Vec<smithay::backend::renderer::element::solid::SolidColorRenderElement> =
        if server.phone_app_visible()
            && server.shell_state.mode == PhoneMode::App
            && !server.is_nav_animating()
            && !server.nav_gesture_active
            && !server.nav_switch_active
            && server.nav_switch_spring.is_none()
            && server.nav_switch_dx.abs() <= 0.5
        {
            let is_fs = server.is_active_phone_fullscreen();
            let app_h = if is_fs { logical_h } else { (logical_h - (PHONE_H - APP_H)).max(1) };
            let app_y = if is_fs { 0 } else { APP_Y };
            let backing_buf = smithay::backend::renderer::element::solid::SolidColorBuffer::new(
                (logical_w, app_h),
                Color32F::new(0.0431, 0.0392, 0.0549, 1.0),
            );
            smithay::backend::renderer::element::AsRenderElements::<GlesRenderer>::render_elements(
                &backing_buf,
                renderer,
                canvas.loc(0, app_y).into(),
                smithay::utils::Scale::from(canvas.scale),
                1.0,
            )
        } else {
            Vec::new()
        };

    // (Card corner masks removed — they were causing UI breakage. Flat card rendering is used instead.)

    // Phone Layer 3: status bar and nav bar (hidden during fullscreen video playback unless shade/drawer is open).
    let top = if server.is_active_phone_fullscreen()
        && !server.shell_state.drawer_open
        && !server.shell_state.drawer_dragging
        && server.shell_state.drawer_progress <= 0.001
    {
        Vec::new()
    } else {
        layer_elements(renderer, &server.output_a, canvas, Layer::Top)
    };
    // Quick settings, Power dialog, Volume modal, and Lockscreen sit on the Overlay layer.
    let overlay = if server.shell_state.drawer_open
        || server.shell_state.drawer_dragging
        || server.shell_state.drawer_progress > 0.001
        || server.shell_state.power_dialog_open
        || server.shell_state.volume_modal_open
        || (server.shell_state.is_locked && !server.call_overrides_lockscreen())
    {
        layer_elements(renderer, &server.output_a, canvas, Layer::Overlay)
    } else {
        Vec::new()
    };

    // Canvas-space elements are drawn at the canvas scale so they fill the panel mapping.
    let scale = canvas.scale;
    let (carousel_s, _) = compute_carousel_transform(server);
    let overview_scale = carousel_s * canvas.scale;

    let active_app_scale = if (server.is_nav_animating() || server.nav_gesture_active)
        && server.nav_target == Some(penumbra_gestures::NavigationTarget::Home)
    {
        let t = server.nav_gesture_progress.clamp(0.0, 1.0);
        compute_home_collapse_scale(t) * canvas.scale
    } else if (server.is_nav_animating() || server.nav_gesture_active) && server.nav_gesture_progress > 0.001 {
        let scale_factor = penumbra_gestures::compute_window_scale(server.nav_gesture_progress);
        scale_factor * canvas.scale
    } else {
        canvas.scale
    };

    let rot_scrim: Vec<smithay::backend::renderer::element::solid::SolidColorRenderElement> =
        if rot_scrim_alpha > 0.001 {
            let rot_scrim_buf = smithay::backend::renderer::element::solid::SolidColorBuffer::new(
                (logical_w, logical_h),
                Color32F::new(0.02, 0.02, 0.03, rot_scrim_alpha),
            );
            smithay::backend::renderer::element::AsRenderElements::<GlesRenderer>::render_elements(
                &rot_scrim_buf,
                renderer,
                canvas.loc(0, 0).into(),
                smithay::utils::Scale::from(scale),
                1.0,
            )
        } else {
            Vec::new()
        };

    let back_pill = if let Some(bi) = server.back_indicator {
        crate::back_indicator::render_back_indicator_elements(
            renderer,
            bi,
            (logical_w, logical_h),
            canvas.offset,
            scale.round() as i32,
        )
    } else {
        Vec::new()
    };

    // Scene Capture Pass (when QuickSettings or AppDrawer gesture is active):
    // Skip multi-pass Dual-Kawase FBO blur on software EGL (llvmpipe) to keep frame times fast.
    // When AppDrawer is settled open (qs_progress <= 0.001 && app_drawer_progress >= 0.99),
    // reuse the cached blurred backdrop instead of re-rendering scene_tex + 5 Kawase passes every scroll frame.
    let use_cached_backdrop = !is_software_egl
        && qs_progress <= 0.001
        && app_drawer_progress >= 0.99
        && server
            .qs_backdrop_pipeline
            .has_cached_blur(width as i32, height as i32, blur_progress);
    let scene_tex_id = if !is_software_egl && !use_cached_backdrop && blur_progress > 0.001 {
        let scene_tex = server.qs_backdrop_pipeline.ensure_scene_texture(renderer, width as i32, height as i32)?;
        let tex_id = scene_tex.tex_id();
        {
            let mut scene_target = renderer.bind(scene_tex)?;
            let mut scene_frame = renderer.render(&mut scene_target, size, server.output_a.current_transform())?;
            scene_frame.clear(Color32F::new(0.02, 0.02, 0.03, 1.0), &[damage])?;
            draw_render_elements(&mut scene_frame, scale, &background, &[damage])?;
            if qs_progress > 0.001 && !bottom.is_empty() {
                draw_render_elements(&mut scene_frame, scale, &bottom, &[damage])?;
            }
            draw_render_elements(&mut scene_frame, overview_scale, &overview, &[damage])?;
            if let Some((ref expanding_card, expanding_scale)) = expanding_app {
                draw_render_elements(&mut scene_frame, expanding_scale, expanding_card, &[damage])?;
            }
            if !app_backing.is_empty() {
                draw_render_elements::<GlesRenderer, _, _>(&mut scene_frame, scale, &app_backing, &[damage])?;
            }
            draw_render_elements(&mut scene_frame, active_app_scale, &apps, &[damage])?;
            let _ = scene_frame.finish()?;
        }
        Some(tex_id)
    } else {
        if blur_progress <= 0.001 || qs_progress > 0.001 || app_drawer_progress < 0.99 {
            server.qs_backdrop_pipeline.invalidate_cache();
        }
        None
    };

    let buf_fourcc = buffer.format().code;
    let mut linear_buf = if !primary.use_offscreen_fb
        && is_zink
        && buffer.format().modifier == Modifier::Invalid
    {
        dmabuf_with_modifier(buffer, Modifier::Linear)
    } else {
        None
    };
    let mut offscreen_fresh = false;
    let mut framebuffer = if primary.use_offscreen_fb {
        use smithay::backend::renderer::Offscreen;
        let target_sz = (width as i32, height as i32);
        if primary.offscreen_rb.is_none() || primary.offscreen_size != target_sz {
            let rb: smithay::backend::renderer::gles::GlesRenderbuffer = renderer.create_buffer(
                buf_fourcc,
                size.to_logical(1)
                    .to_buffer(1, smithay::utils::Transform::Normal),
            )?;
            primary.offscreen_rb = Some(rb);
            primary.offscreen_size = target_sz;
            offscreen_fresh = true;
        }
        renderer.bind(primary.offscreen_rb.as_mut().unwrap())?
    } else {
        match renderer.bind(linear_buf.as_mut().unwrap_or(buffer)) {
            Ok(fb) => fb,
            Err(bind_err) => {
                use smithay::backend::renderer::Offscreen;
                tracing::warn!(
                    ?bind_err,
                    "Direct dmabuf bind failed; switching output to persistent GlesRenderbuffer"
                );
                let target_sz = (width as i32, height as i32);
                let rb: smithay::backend::renderer::gles::GlesRenderbuffer = renderer.create_buffer(
                    buf_fourcc,
                    size.to_logical(1)
                        .to_buffer(1, smithay::utils::Transform::Normal),
                )?;
                primary.offscreen_rb = Some(rb);
                primary.offscreen_size = target_sz;
                primary.use_offscreen_fb = true;
                offscreen_fresh = true;
                renderer.bind(primary.offscreen_rb.as_mut().unwrap())?
            }
        }
    };
    let mut damage_clips: Option<Vec<Rectangle<i32, Physical>>> = None;

    let (splash_bg, splash_logo) = if server.boot_splash.is_active() {
        server.boot_splash.render_elements(
            renderer,
            logical_w,
            logical_h,
            canvas.offset,
            scale,
        )
    } else {
        (None, None)
    };

    if scene_tex_id.is_some() || use_cached_backdrop {
        let mut frame = renderer.render(&mut framebuffer, size, server.output_a.current_transform())?;
        frame.clear(Color32F::new(0.02, 0.02, 0.03, 1.0), &[damage])?;
        let (base_w, base_h) = if transformed_size == size {
            (logical_w, logical_h)
        } else {
            (logical_h, logical_w)
        };
        let panel_scale = phone::native_output_scale(
            (width as u32, height as u32),
            (base_w as u32, base_h as u32),
        );
        let panel_off = phone::letterbox_offset(
            (width as u32, height as u32),
            (base_w as u32, base_h as u32),
            panel_scale,
        );
        let sx = (panel_off.0 as f64 * panel_scale).round() as i32;
        let sy = (panel_off.1 as f64 * panel_scale).round() as i32;
        let sw = (base_w as f64 * panel_scale).round() as i32;
        let sh = (base_h as f64 * panel_scale).round() as i32;
        // 2. Downsample & Dual-Kawase Pass + 3. Progressive Cross-Fade Pass (or cached blit)
        frame.with_context(|gl| unsafe {
            gl.Enable(smithay::backend::renderer::gles::ffi::SCISSOR_TEST);
            gl.Scissor(sx, sy, sw, sh);
            if let Some(scene_id) = scene_tex_id {
                server.qs_backdrop_pipeline.render_blur_and_backdrop(
                    gl,
                    scene_id,
                    blur_progress,
                    width as i32,
                    height as i32,
                );
            } else {
                server.qs_backdrop_pipeline.render_cached_backdrop(
                    gl,
                    blur_progress,
                    width as i32,
                    height as i32,
                );
            }
            gl.Disable(smithay::backend::renderer::gles::ffi::SCISSOR_TEST);
        })?;
        // When AppDrawer is open without QuickSettings covering it, composite AppDrawer unblurred above the blurred homescreen
        if qs_progress <= 0.001 && !bottom.is_empty() {
            draw_render_elements(&mut frame, scale, &bottom, &[damage])?;
        }
        draw_render_elements(&mut frame, scale, &top, &[damage])?;
        draw_render_elements(&mut frame, scale, &overlay, &[damage])?;
        if !rot_scrim.is_empty() {
            draw_render_elements::<GlesRenderer, _, _>(&mut frame, scale, &rot_scrim, &[damage])?;
        }
        if !back_pill.is_empty() {
            draw_render_elements::<GlesRenderer, _, _>(&mut frame, scale, &back_pill, &[damage])?;
        }
        if let Some(el) = splash_bg {
            draw_render_elements::<GlesRenderer, _, _>(&mut frame, scale, &[el], &[damage])?;
        }
        if let Some(el) = splash_logo {
            draw_render_elements::<GlesRenderer, _, _>(&mut frame, scale, &[el], &[damage])?;
        }
        if server.pending_phone_screenshot || std::path::Path::new("/tmp/take_screenshot").exists() {
            server.pending_phone_screenshot = false;
            let was_file = std::path::Path::new("/tmp/take_screenshot").exists();
            if was_file {
                let _ = std::fs::remove_file("/tmp/take_screenshot");
            }
            capture_frame_png(&mut frame, width as i32, height as i32, "mobile", was_file);
        }
        frame.finish()?.wait()?;
    } else {
        let can_track_damage = (active_app_scale - scale).abs() < 0.001
            && (overview_scale - scale).abs() < 0.001
            && expanding_app.is_none();
        let screenshot_req = server.pending_phone_screenshot || std::path::Path::new("/tmp/take_screenshot").exists();

        if can_track_damage {
            let key = (transformed_size.w, transformed_size.h, (scale * 100.0).round() as i32, transform);
            if primary.tracker_key != key {
                primary.damage_tracker = OutputDamageTracker::new(transformed_size, scale, transform);
                primary.tracker_key = key;
            }
            // OutputDamageTracker and draw_render_elements expect elements ordered front-to-back.
            let mut tracked: Vec<PhoneElement> = Vec::new();
            if let Some(el) = splash_logo {
                tracked.push(PhoneElement::from(el));
            }
            if let Some(el) = splash_bg {
                tracked.push(PhoneElement::from(el));
            }
            tracked.extend(back_pill.into_iter().map(PhoneElement::from));
            tracked.extend(rot_scrim.into_iter().map(PhoneElement::from));
            tracked.extend(overlay.into_iter().map(PhoneElement::from));
            tracked.extend(top.into_iter().map(PhoneElement::from));
            if qs_progress > 0.001 {
                tracked.extend(scrim.into_iter().map(PhoneElement::from));
                tracked.extend(apps.into_iter().map(PhoneElement::from));
                tracked.extend(app_backing.into_iter().map(PhoneElement::from));
                tracked.extend(overview.into_iter().map(PhoneElement::from));
                tracked.extend(bottom.into_iter().map(PhoneElement::from));
            } else {
                tracked.extend(bottom.into_iter().map(PhoneElement::from));
                tracked.extend(apps.into_iter().map(PhoneElement::from));
                tracked.extend(app_backing.into_iter().map(PhoneElement::from));
                tracked.extend(overview.into_iter().map(PhoneElement::from));
                tracked.extend(scrim.into_iter().map(PhoneElement::from));
            }
            tracked.extend(blurred_bg.into_iter().map(PhoneElement::from));
            tracked.extend(background.into_iter().map(PhoneElement::from));

            let tracker_age = if primary.use_offscreen_fb {
                if offscreen_fresh { 0 } else { 1 }
            } else {
                age
            };
            let (dmg, _) = primary.damage_tracker.damage_output(tracker_age, &tracked)?;
            let draw_rects: Vec<Rectangle<i32, Physical>> = if screenshot_req {
                vec![damage]
            } else {
                dmg.map(|v| v.to_vec()).unwrap_or_default()
            };

            if !draw_rects.is_empty() {
                let mut frame = renderer.render(&mut framebuffer, size, server.output_a.current_transform())?;
                frame.clear(Color32F::new(0.02, 0.02, 0.03, 1.0), &draw_rects)?;
                draw_render_elements(&mut frame, scale, &tracked, &draw_rects)?;
                if screenshot_req {
                    server.pending_phone_screenshot = false;
                    let was_file = std::path::Path::new("/tmp/take_screenshot").exists();
                    if was_file {
                        let _ = std::fs::remove_file("/tmp/take_screenshot");
                    }
                    capture_frame_png(&mut frame, width as i32, height as i32, "mobile", was_file);
                }
                frame.finish()?.wait()?;
                damage_clips = Some(draw_rects);
            }
        } else {
            let mut frame = renderer.render(&mut framebuffer, size, server.output_a.current_transform())?;
            frame.clear(Color32F::new(0.02, 0.02, 0.03, 1.0), &[damage])?;
            draw_render_elements(&mut frame, scale, &background, &[damage])?;
            if !blurred_bg.is_empty() {
                draw_render_elements::<GlesRenderer, _, _>(&mut frame, scale, &blurred_bg, &[damage])?;
            }
            if qs_progress > 0.001 {
                draw_render_elements(&mut frame, scale, &bottom, &[damage])?;
                draw_render_elements(&mut frame, overview_scale, &overview, &[damage])?;
                if let Some((ref expanding_card, expanding_scale)) = expanding_app {
                    draw_render_elements(&mut frame, expanding_scale, expanding_card, &[damage])?;
                }
                if !app_backing.is_empty() {
                    draw_render_elements::<GlesRenderer, _, _>(&mut frame, scale, &app_backing, &[damage])?;
                }
                draw_render_elements(&mut frame, active_app_scale, &apps, &[damage])?;
                if !scrim.is_empty() {
                    draw_render_elements::<GlesRenderer, _, _>(&mut frame, scale, &scrim, &[damage])?;
                }
            } else {
                if !scrim.is_empty() {
                    draw_render_elements::<GlesRenderer, _, _>(&mut frame, scale, &scrim, &[damage])?;
                }
                draw_render_elements(&mut frame, overview_scale, &overview, &[damage])?;
                if let Some((ref expanding_card, expanding_scale)) = expanding_app {
                    draw_render_elements(&mut frame, expanding_scale, expanding_card, &[damage])?;
                }
                if !app_backing.is_empty() {
                    draw_render_elements::<GlesRenderer, _, _>(&mut frame, scale, &app_backing, &[damage])?;
                }
                draw_render_elements(&mut frame, active_app_scale, &apps, &[damage])?;
                draw_render_elements(&mut frame, scale, &bottom, &[damage])?;
            }
            draw_render_elements(&mut frame, scale, &top, &[damage])?;
            draw_render_elements(&mut frame, scale, &overlay, &[damage])?;
            if !rot_scrim.is_empty() {
                draw_render_elements::<GlesRenderer, _, _>(&mut frame, scale, &rot_scrim, &[damage])?;
            }
            if !back_pill.is_empty() {
                draw_render_elements::<GlesRenderer, _, _>(&mut frame, scale, &back_pill, &[damage])?;
            }
            if let Some(el) = splash_bg {
                draw_render_elements::<GlesRenderer, _, _>(&mut frame, scale, &[el], &[damage])?;
            }
            if let Some(el) = splash_logo {
                draw_render_elements::<GlesRenderer, _, _>(&mut frame, scale, &[el], &[damage])?;
            }
            if screenshot_req {
                server.pending_phone_screenshot = false;
                let was_file = std::path::Path::new("/tmp/take_screenshot").exists();
                if was_file {
                    let _ = std::fs::remove_file("/tmp/take_screenshot");
                }
                capture_frame_png(&mut frame, width as i32, height as i32, "mobile", was_file);
            }
            frame.finish()?.wait()?;
        }
    }

    if primary.use_offscreen_fb {
        use smithay::backend::allocator::dmabuf::{DmabufMappingMode, DmabufSyncFlags};
        use smithay::backend::renderer::ExportMem;
        let buf_rect = Rectangle::<i32, smithay::utils::Buffer>::from_size(
            (width as i32, height as i32).into(),
        );
        let mapping = renderer.copy_framebuffer(&framebuffer, buf_rect, buf_fourcc)?;
        drop(framebuffer);
        let pixels = renderer.map_texture(&mapping)?;
        let dst_stride = buffer.strides().next().unwrap_or((width as u32) * 4) as usize;
        let src_stride = (width * 4) as usize;
        let _ = buffer.sync_plane(0, DmabufSyncFlags::START | DmabufSyncFlags::WRITE);
        let dst_map = buffer.map_plane(0, DmabufMappingMode::WRITE)?;
        let dst_slice =
            unsafe { std::slice::from_raw_parts_mut(dst_map.ptr() as *mut u8, dst_map.length()) };
        for row in 0..(height as usize) {
            let src_off = row * src_stride;
            let dst_off = row * dst_stride;
            if src_off + src_stride <= pixels.len() && dst_off + src_stride <= dst_slice.len() {
                dst_slice[dst_off..dst_off + src_stride]
                    .copy_from_slice(&pixels[src_off..src_off + src_stride]);
            }
        }
        #[cfg(target_arch = "aarch64")]
        unsafe {
            let mut addr = (dst_slice.as_ptr() as usize) & !63;
            let end = (dst_slice.as_ptr() as usize) + dst_slice.len();
            while addr < end {
                core::arch::asm!("dc cvac, {}", in(reg) addr, options(nostack, preserves_flags));
                addr += 64;
            }
            core::arch::asm!("dsb sy", options(nostack, preserves_flags));
        }
        drop(dst_map);
        let _ = buffer.sync_plane(0, DmabufSyncFlags::END | DmabufSyncFlags::WRITE);
        damage_clips = None;
    } else {
        drop(framebuffer);
    }

    if std::path::Path::new("/tmp/open_shade").exists() {
        let _ = std::fs::remove_file("/tmp/open_shade");
        server.shell_state.drawer_open = true;
        server.shell_state.drawer_dragging = false;
        server.shell_state.drawer_pull_dy = 915.0;
        server.shell_state.drawer_progress = 1.0;
        server.shell_state.is_full_qs = false;
        let _ = server.shell_state.save();
    }
    if std::path::Path::new("/tmp/open_full_qs").exists() {
        let _ = std::fs::remove_file("/tmp/open_full_qs");
        server.shell_state.drawer_open = true;
        server.shell_state.drawer_dragging = false;
        server.shell_state.drawer_pull_dy = 915.0;
        server.shell_state.drawer_progress = 1.0;
        server.shell_state.is_full_qs = true;
        let _ = server.shell_state.save();
    }
    if std::path::Path::new("/tmp/close_shade").exists() {
        let _ = std::fs::remove_file("/tmp/close_shade");
        server.shell_state.drawer_open = false;
        server.shell_state.drawer_dragging = false;
        server.shell_state.drawer_pull_dy = 0.0;
        server.shell_state.drawer_progress = 0.0;
        let _ = server.shell_state.save();
    }

    // Frame callbacks let clients schedule their next buffer.
    let time = started.elapsed().as_millis() as u32;
    for window in server.space.elements() {
        if let Some(toplevel) = window.toplevel() {
            send_frames_surface_tree(toplevel.wl_surface(), time);
            for (popup, _) in
                smithay::desktop::PopupManager::popups_for_surface(toplevel.wl_surface())
            {
                send_frames_surface_tree(popup.wl_surface(), time);
            }
        }
    }
    for layer in layer_map_for_output(&server.output_a).layers() {
        send_frames_surface_tree(layer.wl_surface(), time);
    }

    primary.surface.queue_buffer(None, damage_clips, ())?;
    Ok(())
}

/// Captures the current GLES frame into `~/Pictures/Screenshots/Screenshot_<ts>_<label>.png`
/// (and `/tmp/penumbra_screenshot.png` when triggered via `/tmp/take_screenshot`).
fn capture_frame_png(
    frame: &mut smithay::backend::renderer::gles::GlesFrame<'_, '_>,
    w: i32,
    h: i32,
    label: &str,
    also_tmp: bool,
) {
    let mut pixels = vec![0u8; (w * h * 4) as usize];
    let _ = frame.with_context(|gl| unsafe {
        use smithay::backend::renderer::gles::ffi;
        gl.Finish();
        gl.ReadPixels(
            0,
            0,
            w,
            h,
            ffi::RGBA,
            ffi::UNSIGNED_BYTE,
            pixels.as_mut_ptr() as *mut _,
        );
    });
    let Some(img) = image::RgbaImage::from_raw(w as u32, h as u32, pixels) else {
        return;
    };
    if also_tmp {
        let _ = img.save("/tmp/penumbra_screenshot.png");
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
    let dir = std::path::PathBuf::from(home).join("Pictures/Screenshots");
    let _ = std::fs::create_dir_all(&dir);
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let path = dir.join(format!("Screenshot_{ts}_{label}.png"));
    if let Err(e) = img.save(&path) {
        tracing::warn!(?e, path = %path.display(), "Failed to save screenshot");
    } else {
        tracing::info!(path = %path.display(), "Saved screenshot");
    }
}

/// Layer-shell surfaces on `layer` of an output, placed at 1:1 geometry.
fn layer_elements_for_output(
    renderer: &mut GlesRenderer,
    output: &Output,
    layer: Layer,
) -> Vec<SurfaceElement> {
    let layer_map = layer_map_for_output(output);
    let mut elements = Vec::new();
    for surface in layer_map.layers().filter(|surface| surface.layer() == layer) {
        let Some(geometry) = layer_map.layer_geometry(surface) else {
            continue;
        };
        elements.extend(surface_elements(
            renderer,
            surface.wl_surface(),
            (geometry.loc.x, geometry.loc.y),
            1.0,
        ));
    }
    elements
}

/// Renders a frame on the external desktop output.
fn render_external_frame(
    renderer: &mut GlesRenderer,
    server: &mut PenumbraServerState,
    ext: &mut KmsOutputSurface,
    buffer: &mut Dmabuf,
    started: Instant,
    is_zink: bool,
) -> Result<(), Box<dyn Error>> {
    let (width, height) = ext.mode.size();
    let size: Size<i32, Physical> = (width as i32, height as i32).into();
    let damage = Rectangle::from_size(size);
    let output_geo = server
        .space
        .output_geometry(&ext.output)
        .unwrap_or_else(|| Rectangle::new((PHONE_W, 0).into(), (width as i32, height as i32).into()));

    // 1. Collect desktop elements before binding frame
    let background = layer_elements_for_output(renderer, &ext.output, Layer::Background);
    let bottom = layer_elements_for_output(renderer, &ext.output, Layer::Bottom);

    let focused_surf = server.seat.get_keyboard().and_then(|kb| kb.current_focus());
    struct DesktopWindowDraw<R: smithay::backend::renderer::Renderer> {
        corner_fill: Option<smithay::backend::renderer::element::solid::SolidColorRenderElement>,
        surfaces: Vec<smithay::backend::renderer::element::surface::WaylandSurfaceRenderElement<R>>,
        titlebar: Option<smithay::backend::renderer::element::memory::MemoryRenderBufferRenderElement<GlesRenderer>>,
        borders: Option<[smithay::backend::renderer::element::solid::SolidColorRenderElement; 3]>,
        popups: Vec<smithay::backend::renderer::element::surface::WaylandSurfaceRenderElement<R>>,
    }
    let mut desktop_windows: Vec<DesktopWindowDraw<GlesRenderer>> = Vec::new();
    for window in server.space.elements() {
        if Some(window) == server.root_shell.as_ref()
            || server.is_phone_task(window)
            || !server.is_desktop_window_visible(window)
        {
            continue;
        }
        if let Some(toplevel) = window.toplevel() {
            if let Some(loc) = server.space.element_location(window) {
                let geo = window.geometry();
                let win_size = geo.size;
                let has_ssd = server.window_has_ssd(window);
                let top_pad = if has_ssd { crate::decorations::SSD_TITLEBAR_H } else { 0 };
                let win_rect = Rectangle::new(
                    (loc.x + geo.loc.x, loc.y + geo.loc.y - top_pad).into(),
                    (win_size.w, win_size.h + top_pad).into(),
                );
                if win_rect.intersection(output_geo).is_some() {
                    let ext_loc = (loc.x - output_geo.loc.x, loc.y - output_geo.loc.y);
                    let ssd_loc = (ext_loc.0 + geo.loc.x, ext_loc.1 + geo.loc.y);
                    let surfaces = surface_elements(renderer, toplevel.wl_surface(), ext_loc, 1.0);
                    let is_focused = focused_surf.as_ref() == Some(toplevel.wl_surface());
                    let (corner_fill, titlebar, borders) = if has_ssd && win_size.w > 0 {
                        let title = smithay::wayland::compositor::with_states(toplevel.wl_surface(), |states| {
                            states
                                .data_map
                                .get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>()
                                .and_then(|d| {
                                    let guard = d.lock().ok()?;
                                    guard.title.clone().or_else(|| guard.app_id.clone())
                                })
                        })
                        .unwrap_or_else(|| "Application".to_string());
                        let cf = crate::decorations::render_window_corner_fill(
                            win_size.w,
                            is_focused,
                            ssd_loc,
                        );
                        let tb = crate::decorations::render_titlebar_element(
                            renderer,
                            &mut server.titlebar_cache,
                            win_size.w,
                            &title,
                            is_focused,
                            ssd_loc,
                        );
                        let bd = crate::decorations::render_window_borders(
                            (win_size.w, win_size.h),
                            is_focused,
                            ssd_loc,
                        );
                        (Some(cf), tb, Some(bd))
                    } else {
                        (None, None, None)
                    };
                    let mut popups = Vec::new();
                    for (popup, popup_offset) in
                        smithay::desktop::PopupManager::popups_for_surface(toplevel.wl_surface())
                    {
                        let pop_loc = (ssd_loc.0 + popup_offset.x, ssd_loc.1 + popup_offset.y);
                        popups.extend(surface_elements(renderer, popup.wl_surface(), pop_loc, 1.0));
                    }
                    desktop_windows.push(DesktopWindowDraw {
                        corner_fill,
                        surfaces,
                        titlebar,
                        borders,
                        popups,
                    });
                }
            }
        }
    }

    let top = layer_elements_for_output(renderer, &ext.output, Layer::Top);
    let overlay = layer_elements_for_output(renderer, &ext.output, Layer::Overlay);

    // Collect pointer cursor sprite elements before binding framebuffer
    let mut cursor_surface_elements = Vec::new();
    let mut cursor_memory_element = None;
    if output_geo.to_f64().contains(server.pointer_location) {
        let cursor_rel = (
            (server.pointer_location.x - output_geo.loc.x as f64).round() as i32,
            (server.pointer_location.y - output_geo.loc.y as f64).round() as i32,
        );

        match &server.cursor_status {
            smithay::input::pointer::CursorImageStatus::Surface(surf) => {
                let hotspot = smithay::wayland::compositor::with_states(surf, |states| {
                    states
                        .data_map
                        .get::<std::sync::Mutex<smithay::input::pointer::CursorImageAttributes>>()
                        .and_then(|attr| attr.lock().ok().map(|a| a.hotspot))
                        .unwrap_or_default()
                });
                let loc = (cursor_rel.0 - hotspot.x, cursor_rel.1 - hotspot.y);
                cursor_surface_elements.extend(surface_elements(renderer, surf, loc, 1.0));
            }
            smithay::input::pointer::CursorImageStatus::Named(_) => {
                let loc = smithay::utils::Point::<f64, Physical>::from((cursor_rel.0 as f64, cursor_rel.1 as f64));
                if let Ok(elem) = smithay::backend::renderer::element::memory::MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    loc,
                    &server.fallback_cursor_buffer,
                    None,
                    Some(smithay::utils::Rectangle::<f64, smithay::utils::Logical>::from_size((21.0, 31.0).into())),
                    Some(Size::<i32, smithay::utils::Logical>::from((16, 24))),
                    smithay::backend::renderer::element::Kind::Cursor,
                ) {
                    cursor_memory_element = Some(elem);
                }
            }
            smithay::input::pointer::CursorImageStatus::Hidden => {}
        }
    }

    let mut linear_buf = if is_zink && buffer.format().modifier == Modifier::Invalid {
        dmabuf_with_modifier(buffer, Modifier::Linear)
    } else {
        None
    };
    let mut framebuffer = renderer.bind(linear_buf.as_mut().unwrap_or(buffer))?;
    let mut frame = renderer.render(&mut framebuffer, size, server.output_a.current_transform())?;
    frame.clear(Color32F::new(0.04, 0.04, 0.06, 1.0), &[damage])?;

    draw_render_elements(&mut frame, 1.0, &background, &[damage])?;
    draw_render_elements(&mut frame, 1.0, &bottom, &[damage])?;
    // Clip desktop windows & titlebars to the work area (between 30px top panel and 76px bottom dock)
    // and draw per-window in bottom-to-top order so raised/focused windows render on top.
    let work_area: Rectangle<i32, Physical> = Rectangle::new(
        (0, 30).into(),
        (width as i32, (height as i32 - 30 - 76).max(100)).into(),
    );
    let mut all_popups = Vec::new();
    for win in desktop_windows {
        if let Some(cf) = win.corner_fill {
            draw_render_elements::<GlesRenderer, f64, _>(&mut frame, 1.0, &[cf], &[work_area])?;
        }
        if !win.surfaces.is_empty() {
            draw_render_elements(&mut frame, 1.0, &win.surfaces, &[work_area])?;
        }
        if let Some(bd) = win.borders {
            draw_render_elements::<GlesRenderer, f64, _>(&mut frame, 1.0, &bd, &[work_area])?;
        }
        if let Some(tb) = win.titlebar {
            draw_render_elements(&mut frame, 1.0, &[tb], &[work_area])?;
        }
        all_popups.extend(win.popups);
    }
    draw_render_elements(&mut frame, 1.0, &top, &[damage])?;
    draw_render_elements(&mut frame, 1.0, &overlay, &[damage])?;
    if !all_popups.is_empty() {
        draw_render_elements(&mut frame, 1.0, &all_popups, &[damage])?;
    }

    if !cursor_surface_elements.is_empty() {
        draw_render_elements(&mut frame, 1.0, &cursor_surface_elements, &[damage])?;
    }
    if let Some(elem) = cursor_memory_element {
        draw_render_elements(&mut frame, 1.0, &[elem], &[damage])?;
    }

    if server.pending_desktop_screenshot {
        server.pending_desktop_screenshot = false;
        capture_frame_png(&mut frame, width as i32, height as i32, "desktop", false);
    }

    frame.finish()?.wait()?;

    let shot_trigger = crate::phone::runtime_path("penumbra-desktop-shot");
    if shot_trigger.exists() {
        let _ = std::fs::remove_file(&shot_trigger);
        use smithay::backend::renderer::ExportMem;
        let buf_rect = Rectangle::<i32, smithay::utils::Buffer>::from_size((width as i32, height as i32).into());
        if let Ok(mapping) = renderer.copy_framebuffer(&framebuffer, buf_rect, smithay::backend::allocator::Fourcc::Abgr8888) {
            if let Ok(pixels) = renderer.map_texture(&mapping) {
                let _ = image::save_buffer(
                    "/tmp/penumbra-desktop-shot.png",
                    pixels,
                    width as u32,
                    height as u32,
                    image::ColorType::Rgba8,
                );
                tracing::info!("Saved external desktop screenshot to /tmp/penumbra-desktop-shot.png");
            }
        }
    }

    let time = started.elapsed().as_millis() as u32;
    for layer in layer_map_for_output(&ext.output).layers() {
        send_frames_surface_tree(layer.wl_surface(), time);
    }

    ext.surface.queue_buffer(None, None, ())?;
    Ok(())
}

pub fn run(_compositor: &mut PenumbraCompositor) -> Result<(), Box<dyn Error>> {
    let (mut session, session_notifier) = LibSeatSession::new()?;
    let udev = UdevBackend::new(session.seat())?;
    let mut drm_candidates: Vec<std::path::PathBuf> = udev
        .device_list()
        .map(|(_, p)| p.to_path_buf())
        .collect();
    drm_candidates.sort();
    if drm_candidates.is_empty() {
        return Err("libseat reported no DRM devices".into());
    }
    if let Ok(explicit) = std::env::var("PENUMBRA_DRM_DEVICE")
        .or_else(|_| std::env::var("WLR_DRM_DEVICES"))
    {
        let explicit_paths: Vec<std::path::PathBuf> = explicit
            .split(':')
            .filter(|s| !s.is_empty())
            .map(std::path::PathBuf::from)
            .collect();
        if !explicit_paths.is_empty() {
            drm_candidates.sort_by_key(|p| {
                explicit_paths
                    .iter()
                    .position(|e| e == p)
                    .unwrap_or(usize::MAX)
            });
        }
    }

    let mut selected = None;
    for candidate in &drm_candidates {
        tracing::info!(device = ?candidate, "Probing native DRM device");
        let fd = match session.open(
            candidate,
            OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK,
        ) {
            Ok(fd) => fd,
            Err(err) => {
                tracing::warn!(device = ?candidate, ?err, "Failed to open DRM device");
                continue;
            }
        };
        let drm_fd = DrmDeviceFd::new(DeviceFd::from(fd));
        let (device, drm_notifier) = match DrmDevice::new(drm_fd.clone(), false) {
            Ok(res) => res,
            Err(err) => {
                tracing::warn!(device = ?candidate, ?err, "Failed to initialize DRM device");
                continue;
            }
        };
        let Ok(resources) = drm_fd.resource_handles() else {
            continue;
        };
        let connector_handle = resources.connectors().iter().find_map(|handle| {
            let info = drm_fd.get_connector(*handle, true).ok()?;
            (info.state() == connector::State::Connected && !info.modes().is_empty())
                .then_some((*handle, info))
        });
        if let Some((connector_handle, connector_info)) = connector_handle {
            selected = Some((
                candidate.clone(),
                drm_fd,
                device,
                drm_notifier,
                resources,
                connector_handle,
                connector_info,
            ));
            break;
        }
        tracing::info!(device = ?candidate, "DRM device has no connected connector with a mode; skipping");
    }

    let (path_buf, drm_fd, mut device, _drm_notifier, resources, connector_handle, connector_info) =
        selected.ok_or("no connected DRM connector with a mode")?;
    let path = path_buf.as_path();
    tracing::info!(device = ?path, "Selected primary native DRM device");
    let mode = connector_info
        .modes()
        .iter()
        .max_by_key(|mode| mode.size().0 * mode.size().1)
        .cloned()
        .ok_or("connected DRM connector has no usable mode")?;

    let compatible_crtcs = connector_info
        .encoders()
        .iter()
        .filter_map(|encoder| drm_fd.get_encoder(*encoder).ok())
        .flat_map(|encoder| resources.filter_crtcs(encoder.possible_crtcs()))
        .collect::<Vec<_>>();
    let current_crtc = connector_info
        .current_encoder()
        .and_then(|encoder| drm_fd.get_encoder(encoder).ok())
        .and_then(|encoder| encoder.crtc())
        .filter(|crtc| compatible_crtcs.contains(crtc));
    let crtc = current_crtc
        .or_else(|| {
            compatible_crtcs.iter().copied().find(|crtc| {
                drm_fd
                    .get_crtc(*crtc)
                    .map(|info| info.mode().is_none())
                    .unwrap_or(false)
            })
        })
        .or_else(|| compatible_crtcs.first().copied())
        .ok_or("connected connector has no compatible CRTC")?;
    tracing::info!(
        connector = ?connector_handle,
        compatible_crtcs = ?compatible_crtcs,
        current_crtc = ?current_crtc,
        selected_crtc = ?crtc,
        "Selected connector-compatible DRM CRTC"
    );

    let drm_surface = device.create_surface(crtc, mode, &[connector_handle])?;
    let gbm = GbmDevice::new(drm_fd.clone())?;
    let zink_override = std::env::var("MESA_LOADER_DRIVER_OVERRIDE").as_deref() == Ok("zink");
    let zink_gpu_gbm = if zink_override {
        find_gpu_render_node()
            .and_then(|node| node.dev_path())
            .and_then(|p| {
                std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(&p)
                    .ok()
                    .map(|f| (p, DrmDeviceFd::new(DeviceFd::from(std::os::fd::OwnedFd::from(f)))))
            })
            .and_then(|(p, fd)| GbmDevice::new(fd).ok().map(|g| (p, g)))
    } else {
        None
    };
    let egl_device = if zink_override {
        None
    } else {
        EGLDevice::enumerate()
            .ok()
            .and_then(|mut devs| {
                devs.find(|candidate| {
                    candidate.drm_device_path().ok().as_deref() == Some(path)
                        || candidate.render_device_path().ok().as_deref() == Some(path)
                })
            })
    };
    let egl_display = if let Some(ref egl_device) = egl_device {
        unsafe { EGLDisplay::new(egl_device.clone())? }
    } else if let Some((ref gpu_path, ref gpu_gbm)) = zink_gpu_gbm {
        tracing::info!(
            device = %gpu_path.display(),
            "Initializing GBM EGLDisplay on Zink GPU render node"
        );
        unsafe { EGLDisplay::new(gpu_gbm.clone())? }
    } else {
        tracing::info!(
            device = %path.display(),
            zink_override,
            "Initializing GBM EGLDisplay"
        );
        unsafe { EGLDisplay::new(gbm.clone())? }
    };
    let egl_context = EGLContext::new(&egl_display)?;
    let mut renderer = unsafe { GlesRenderer::new(egl_context)? };
    let gl_renderer_name = renderer
        .with_context(|gl| unsafe {
            let ptr = gl.GetString(smithay::backend::renderer::gles::ffi::RENDERER);
            if ptr.is_null() {
                String::new()
            } else {
                std::ffi::CStr::from_ptr(ptr as *const std::ffi::c_char)
                    .to_string_lossy()
                    .into_owned()
            }
        })
        .unwrap_or_default();
    let gl_lower = gl_renderer_name.to_ascii_lowercase();
    let is_zink = gl_lower.contains("zink")
        || std::env::var("MESA_LOADER_DRIVER_OVERRIDE").as_deref() == Ok("zink");
    let is_software_egl = gl_lower.contains("llvmpipe")
        || gl_lower.contains("softpipe")
        || gl_lower.contains("swrast")
        || (egl_device.is_none() && !is_zink);
    let dmabuf_render_node = if is_zink {
        find_gpu_render_node()
            .or_else(|| {
                egl_device
                    .as_ref()
                    .and_then(|d| d.render_device_path().ok())
                    .and_then(|p| smithay::backend::drm::DrmNode::from_path(p).ok())
            })
            .or_else(|| smithay::backend::drm::DrmNode::from_path(path).ok())
    } else {
        egl_device
            .as_ref()
            .and_then(|d| d.render_device_path().ok())
            .and_then(|p| smithay::backend::drm::DrmNode::from_path(p).ok())
            .or_else(|| {
                if !is_software_egl {
                    find_gpu_render_node()
                } else {
                    None
                }
            })
            .or_else(|| smithay::backend::drm::DrmNode::from_path(path).ok())
    };
    tracing::info!(
        gl_renderer = %gl_renderer_name,
        is_zink,
        is_software_egl,
        dmabuf_render_node = ?dmabuf_render_node,
        "Initialized native GLES renderer"
    );
    let renderer_formats = renderer.dmabuf_formats().into_iter().collect::<Vec<_>>();
    let allocator = PenumbraGbmAllocator {
        inner: GbmAllocator::new(
            gbm.clone(),
            if is_zink {
                GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT | GbmBufferFlags::LINEAR
            } else {
                GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT
            },
        ),
        card_gbm: gbm.clone(),
        gpu_allocator: zink_gpu_gbm.as_ref().map(|(_, gpu_gbm)| {
            GbmAllocator::new(
                gpu_gbm.clone(),
                GbmBufferFlags::RENDERING | GbmBufferFlags::LINEAR,
            )
        }),
        prefer_linear_modifier: is_zink,
    };
    let primary_no_mods =
        read_drm_flag("PENUMBRA_DRM_NO_MODIFIERS", "no_modifiers") || is_software_egl;
    let primary_formats = filter_drm_formats(&renderer_formats, primary_no_mods, is_zink);
    let surface = GbmBufferedSurface::<_, ()>::new(
        drm_surface,
        allocator.clone(),
        &[Fourcc::Abgr8888, Fourcc::Argb8888],
        primary_formats.clone(),
    )?;

    let socket_name = &_compositor.args.socket;
    let listener = ListeningSocket::bind(socket_name)?;
    let display: Display<PenumbraServerState> = Display::new()?;
    let dh = display.handle();
    let compositor_state = CompositorState::new::<PenumbraServerState>(&dh);
    let shm_state = ShmState::new::<PenumbraServerState>(&dh, vec![]);
    let mut dmabuf_state = smithay::wayland::dmabuf::DmabufState::new();
    let dmabuf_formats = if is_zink {
        &primary_formats
    } else {
        &renderer_formats
    };
    let _dmabuf_global = if is_zink {
        tracing::info!("Skipping zwp_linux_dmabuf_v1 under Zink so Wayland clients use wl_shm");
        None
    } else if let Some(node) = dmabuf_render_node {
        match smithay::wayland::dmabuf::DmabufFeedbackBuilder::new(
            node.dev_id(),
            dmabuf_formats.iter().copied(),
        )
        .build()
        {
            Ok(feedback) => {
                tracing::info!(
                    render_node = ?node,
                    formats = dmabuf_formats.len(),
                    "Advertising zwp_linux_dmabuf_v1 with render node feedback"
                );
                Some(dmabuf_state.create_global_with_default_feedback::<PenumbraServerState>(
                    &dh,
                    &feedback,
                ))
            }
            Err(e) => {
                tracing::warn!("DmabufFeedbackBuilder failed ({}); using v3 dmabuf global", e);
                Some(dmabuf_state.create_global::<PenumbraServerState>(&dh, dmabuf_formats.iter().copied()))
            }
        }
    } else {
        tracing::info!(
            formats = dmabuf_formats.len(),
            "Advertising zwp_linux_dmabuf_v1 global (v3)"
        );
        Some(dmabuf_state.create_global::<PenumbraServerState>(&dh, dmabuf_formats.iter().copied()))
    };
    let mut seat_state = smithay::input::SeatState::new();
    let mut seat = seat_state.new_wl_seat(&dh, "penumbra-seat");
    // The pointer capability carries libinput mouse input and emulated touch.
    let pointer = seat.add_pointer();
    let touch = seat.add_touch();
    let _keyboard = seat.add_keyboard(Default::default(), 200, 200)?;
    let xdg_shell_state = XdgShellState::new::<PenumbraServerState>(&dh);
    let xdg_decoration_state = smithay::wayland::shell::xdg::decoration::XdgDecorationState::new::<PenumbraServerState>(&dh);
    let layer_shell_state = WlrLayerShellState::new::<PenumbraServerState>(&dh);
    let data_device_state = DataDeviceState::new::<PenumbraServerState>(&dh);
    let output_manager_state = OutputManagerState::new_with_xdg_output::<PenumbraServerState>(&dh);
    let text_input_state = TextInputManagerState::new::<PenumbraServerState>(&dh);
    let input_method_state = InputMethodManagerState::new::<PenumbraServerState, _>(&dh, |_client| true);
    let virtual_keyboard_state = VirtualKeyboardManagerState::new::<PenumbraServerState, _>(&dh, |_client| true);
    let viewporter_state = smithay::wayland::viewporter::ViewporterState::new::<PenumbraServerState>(&dh);
    let single_pixel_buffer_state = smithay::wayland::single_pixel_buffer::SinglePixelBufferState::new::<PenumbraServerState>(&dh);
    let idle_inhibit_state = smithay::wayland::idle_inhibit::IdleInhibitManagerState::new::<PenumbraServerState>(&dh);
    let xdg_activation_state = smithay::wayland::xdg_activation::XdgActivationState::new::<PenumbraServerState>(&dh);
    let output_a = Output::new(
        "DSI-1".to_string(),
        PhysicalProperties {
            size: (65, 145).into(),
            subpixel: Subpixel::Unknown,
            make: "Penumbra".to_string(),
            model: "Phone DSI Mobile".to_string(),
        },
    );
    // Output A advertises the physical panel mode at the configured HiDPI scale so
    // layer-shell arrangement and apps adapt their logical canvas to the user's scale.
    let (mobile_scale, _) = phone::read_displays_scale_config();
    let physical_size = (mode.size().0 as i32, mode.size().1 as i32);
    let (logical_w, logical_h) = phone::scaled_logical_size(physical_size, mobile_scale);
    let mode_a = Mode {
        size: if is_software_egl {
            (logical_w, logical_h).into()
        } else {
            physical_size.into()
        },
        refresh: mode.vrefresh() as i32 * 1000,
    };
    let scale_a = if is_software_egl {
        Scale::Integer(1)
    } else {
        crate::server::output_scale_from_f64(mobile_scale)
    };
    output_a.create_global::<PenumbraServerState>(&dh);
    output_a.set_preferred(mode_a);
    output_a.change_current_state(
        Some(mode_a),
        Some(smithay::utils::Transform::Normal),
        Some(scale_a),
        Some((0, 0).into()),
    );
    let mut space = smithay::desktop::space::Space::default();
    space.map_output(&output_a, (0, 0));
    let server = PenumbraServerState {
        compositor_state,
        xdg_shell_state,
        xdg_decoration_state,
        layer_shell_state,
        shm_state,
        dmabuf_state,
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
        output_a: output_a.clone(),
        output_b: None,
        external_outputs: std::collections::BTreeMap::new(),
        is_convergence_active: false,
        is_native: true,
        back_indicator: None,
        pointer_location: (0.0, 0.0).into(),
        cursor_status: smithay::input::pointer::CursorImageStatus::Named(
            smithay::input::pointer::CursorIcon::Default,
        ),
        window_drag: None,
        window_resize: None,
        fallback_cursor_buffer: smithay::backend::renderer::element::memory::MemoryRenderBuffer::from_slice(
            crate::server::FALLBACK_CURSOR_DATA,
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
        phone_physical_size: physical_size,
        phone_logical_size: (logical_w, logical_h),
        rotation_anim_start: None,
        screen_blanked: {
            let _ = std::fs::write(runtime_path("penumbra-screen-blanked"), "0");
            false
        },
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
                phone::PHONE_W,
                phone::PHONE_H,
            );
            Some(cache)
        },
        blurred_wallpaper_buffer: {
            let cache = crate::wallpaper_blur::BlurredWallpaperCache::load_and_blur(
                None,
                phone::PHONE_W,
                phone::PHONE_H,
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
    let _ = std::fs::remove_file(runtime_path(phone::SHELL_STATE_FILE));
    let _ = std::fs::remove_file(runtime_path(phone::SHELL_CMD_FILE));
    let _ = write_atomic(&runtime_path(phone::WINDOWS_FILE), "");

    let primary = KmsOutputSurface {
        connector: connector_handle,
        crtc,
        output: output_a,
        surface,
        mode,
        damage_tracker: OutputDamageTracker::new(
            (mode.size().0 as i32, mode.size().1 as i32),
            1.0,
            Transform::Normal,
        ),
        tracker_key: (mode.size().0 as i32, mode.size().1 as i32, 100, Transform::Normal),
        offscreen_rb: None,
        offscreen_size: (0, 0),
        use_offscreen_fb: false,
    };

    let mut event_loop = smithay::reexports::calloop::EventLoop::<NativeState>::try_new()?;
    let loop_handle = event_loop.handle();
    loop_handle.insert_source(_drm_notifier, |event, _, state| {
        if let smithay::backend::drm::DrmEvent::VBlank(crtc) = event {
            if crtc == state.primary.crtc {
                if let Err(error) = state.primary.surface.frame_submitted() {
                    tracing::error!(?error, "Failed to retire primary DRM frame");
                }
            } else if let Some(ext) = state.externals.get_mut(&crtc) {
                if let Err(error) = ext.surface.frame_submitted() {
                    tracing::error!(?error, connector = ?ext.connector, "Failed to retire external DRM frame");
                }
            }
        }
    })?;
    loop_handle.insert_source(session_notifier, |event, _, _state| match event {
        SessionEvent::ActivateSession => tracing::info!("Native seat activated"),
        SessionEvent::PauseSession => tracing::warn!("Native seat paused"),
    })?;

    // Udev hotplug listener (adapted from cosmic-comp)
    let udev_backend = UdevBackend::new(session.seat())?;
    loop_handle.insert_source(udev_backend, |event, _, state| {
        if let smithay::backend::udev::UdevEvent::Changed { .. } = event {
            tracing::info!("DRM udev changed event detected, rescanning connectors");
            state.rescan_external_connector();
        }
    })?;

    // libinput delivers touch and pointer events from the session seat.
    let mut libinput =
        Libinput::new_with_udev::<LibinputSessionInterface<LibSeatSession>>(session.clone().into());
    libinput
        .udev_assign_seat(&session.seat())
        .map_err(|()| "libinput could not be assigned the session seat")?;
    loop_handle.insert_source(LibinputInputBackend::new(libinput), |event, _, state| {
        native_input::handle(&mut state.server, &mut state.input, event);
    })?;

    // Shell surfaces are laid out on the scaled logical canvas; the panel is a uniform scale of it.
    let canvas = Canvas::new(
        (mode.size().0 as u32, mode.size().1 as u32),
        (logical_w as u32, logical_h as u32),
    );
    let panel = (mode.size().0 as i32, mode.size().1 as i32);
    let now = Instant::now();
    let mut state = NativeState {
        primary,
        externals: std::collections::HashMap::new(),
        device,
        drm_fd,
        allocator,
        renderer_formats,
        dh: dh.clone(),
        renderer,
        is_software_egl,
        last_frame: now,
        canvas,
        listener,
        display,
        server,
        clients: Vec::new(),
        input: InputState::new(pointer, touch, panel),
        started: now,
        last_ipc_poll: now,
        last_osk_poll: now,
        last_tmp_poll: now,
    };

    // Wake calloop immediately on Wayland client/socket activity and UDS IPC packets.
    {
        use std::os::unix::io::AsFd;
        use smithay::reexports::calloop::{generic::Generic, Interest, Mode, PostAction};
        if let Ok(fd) = state.listener.as_fd().try_clone_to_owned() {
            let _ = loop_handle.insert_source(
                Generic::new(fd, Interest::READ, Mode::Level),
                |_, _, _| Ok(PostAction::Continue),
            );
        }
        if let Ok(fd) = state.display.backend().poll_fd().try_clone_to_owned() {
            let _ = loop_handle.insert_source(
                Generic::new(fd, Interest::READ, Mode::Level),
                |_, _, _| Ok(PostAction::Continue),
            );
        }
        if let Some(ref sock) = state.server.state_socket {
            if let Ok(fd) = sock.try_clone_fd() {
                let _ = loop_handle.insert_source(
                    Generic::new(fd, Interest::READ, Mode::Level),
                    |_, _, _| Ok(PostAction::Continue),
                );
            }
        }
        if let Some(ref sock) = state.server.vkbd_socket {
            if let Ok(fd) = sock.as_fd().try_clone_to_owned() {
                let _ = loop_handle.insert_source(
                    Generic::new(fd, Interest::READ, Mode::Level),
                    |_, _, _| Ok(PostAction::Continue),
                );
            }
        }
    }

    // Check if external monitors are already connected at startup
    state.rescan_external_connector();

    tracing::info!("Native DRM backend is presenting; waiting for device events");
    loop {
        let has_hold_timer = (state.input.power_press_time.is_some()
            && !state.input.power_dialog_triggered)
            || state.input.volume_up_pressed
            || state.input.volume_down_pressed
            || state.input.has_pending_long_press();
        let is_animating_or_dragging = state.server.nav_gesture_active
            || state.server.nav_switch_active
            || state.server.is_nav_animating()
            || state.server.shell_state.drawer_dragging
            || (state.server.shell_state.drawer_progress > 0.001
                && state.server.shell_state.drawer_progress < 0.999)
            || (state.server.app_drawer_progress > 0.001
                && state.server.app_drawer_progress < 0.999)
            || state.server.boot_splash.is_animating()
            || (!state.server.screen_blanked && state.server.primary_dirty)
            || (!state.server.screen_blanked && state.server.external_dirty);
        let timeout = if is_animating_or_dragging || has_hold_timer {
            Duration::from_millis(8)
        } else {
            Duration::from_millis(500)
        };
        event_loop.dispatch(Some(timeout), &mut state)?;

        if let Ok(Some(stream)) = state.listener.accept() {
            match state
                .display
                .handle()
                .insert_client(stream, std::sync::Arc::new(ClientState::default()))
            {
                Ok(client) => state.clients.push(client),
                Err(error) => tracing::warn!(?error, "Failed to accept Wayland client"),
            }
        }
        if let Err(error) = state.display.dispatch_clients(&mut state.server) {
            tracing::error!(?error, "Wayland client dispatch failed");
        }
        state.server.update_text_input_state();
        if state.server.primary_dirty || state.last_osk_poll.elapsed() >= Duration::from_millis(250) {
            state.server.update_osk_window_layout();
            state.last_osk_poll = Instant::now();
        }
        state.server.space.refresh();

        let is_overview = state.server.shell_state.mode == PhoneMode::Overview;
        let is_animating = state.server.is_nav_animating();
        let is_qs_active = state.server.shell_state.drawer_dragging
            || state.server.shell_state.drawer_open
            || state.server.shell_state.drawer_progress > 0.001
            || state.server.app_drawer_progress > 0.001;
        if is_overview || is_animating || is_qs_active || state.last_ipc_poll.elapsed() >= Duration::from_millis(16) {
            state.server.poll_shell_ipc();
            state.server.poll_vkbd_ipc();
            state.last_ipc_poll = Instant::now();
        }
        state.server.advance_animations();

        if state.last_tmp_poll.elapsed() >= Duration::from_millis(250) {
            state.last_tmp_poll = Instant::now();
            if std::path::Path::new("/tmp/open_shade").exists()
                || std::path::Path::new("/tmp/open_full_qs").exists()
                || std::path::Path::new("/tmp/close_shade").exists()
                || std::path::Path::new("/tmp/take_screenshot").exists()
            {
                state.server.primary_dirty = true;
            }
            if !state.externals.is_empty()
                && crate::phone::runtime_path("penumbra-desktop-shot").exists()
            {
                state.server.external_dirty = true;
            }
        }

        if let Some(press_time) = state.input.power_press_time {
            if !state.input.power_dialog_triggered && press_time.elapsed() >= Duration::from_millis(500) {
                state.input.power_dialog_triggered = true;
                tracing::info!("Hardware power button hold (>= 500ms) -> trigger Power Dialog");
                state.server.show_power_dialog();
            }
        }
        native_input::tick_long_press(&mut state.server, &mut state.input);
        native_input::tick_volume_repeat(&mut state.server, &mut state.input);

        if let Err(error) = state.display.flush_clients() {
            tracing::error!(?error, "Wayland client flush failed");
        }

        let phone_animating = state.server.nav_gesture_active
            || state.server.nav_switch_active
            || state.server.is_nav_animating()
            || state.server.shell_state.drawer_dragging
            || state.server.rotation_anim_start.is_some()
            || state.server.boot_splash.is_animating()
            || state.server.pending_phone_screenshot;

        // 1. Primary Phone Output Frame Rendering
        if !state.server.screen_blanked && (state.server.primary_dirty || phone_animating) {
            if let Ok((mut buffer, age)) = state.primary.surface.next_buffer() {
                if let Err(error) = render_frame(&mut state, &mut buffer, age as usize) {
                    tracing::error!(error = %error, "Native primary frame render failed");
                } else {
                    crate::boot_splash::stop_fb0_splash_loop();
                    state.server.primary_dirty = false;
                    state.last_frame = Instant::now();
                    let _ = state.display.flush_clients();
                }
            }
        }

        // 2. Secondary External Desktop Frame Rendering (all connected external monitors)
        if !state.externals.is_empty()
            && !state.server.screen_blanked
            && (state.server.external_dirty || state.server.pending_desktop_screenshot)
        {
            let mut all_rendered = true;
            for ext in state.externals.values_mut() {
                if let Ok((mut ext_buffer, _)) = ext.surface.next_buffer() {
                    if let Err(error) = render_external_frame(
                        &mut state.renderer,
                        &mut state.server,
                        ext,
                        &mut ext_buffer,
                        state.started,
                        state.allocator.prefer_linear_modifier,
                    ) {
                        tracing::error!(error = %error, connector = ?ext.connector, "Native external frame render failed");
                        all_rendered = false;
                    }
                } else {
                    all_rendered = false;
                }
            }
            if all_rendered {
                state.server.external_dirty = false;
            }
        }
    }
}
