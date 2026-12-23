//! Compositor-level continuous animated boot splash screen across:
//! 1. `penumbra-greeter` (Wayland/cage)
//! 2. `penumbra-comp --fb-splash-loop` (/dev/fb0 during cage->DRM handoff)
//! 3. `penumbra-comp` (DRM/GLES compositor until homescreen & shell map)
//!
//! All three stages synchronize against `/dev/shm/penumbra-splash-epoch`
//! (millisecond UNIX timestamp written on login success) so the rotating
//! golden eclipse corona never resets or freezes between process handoffs.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::element::memory::{
    MemoryRenderBuffer, MemoryRenderBufferRenderElement,
};
use smithay::backend::renderer::element::solid::{SolidColorBuffer, SolidColorRenderElement};
use smithay::backend::renderer::element::{AsRenderElements, Kind};
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::backend::renderer::utils::CommitCounter;
use smithay::backend::renderer::Color32F;
use smithay::utils::{Physical, Point, Scale, Transform};
use tracing::info;

const BOOT_LOGO_PNG: &[u8] = include_bytes!("../assets/boot_logo.png");
const SPLASH_EPOCH_PATH: &str = "/dev/shm/penumbra-splash-epoch";
const FB_SPLASH_PID_PATH: &str = "/dev/shm/penumbra-fb-splash.pid";
const MIN_DISPLAY_DURATION: Duration = Duration::from_millis(550);
const FADE_DURATION: Duration = Duration::from_millis(280);
const MAX_SPLASH_TIMEOUT: Duration = Duration::from_secs(8);
const LOGO_SIZE_LOGICAL: u32 = 240;

static FB_SPLASH_STOPPED: AtomicBool = AtomicBool::new(false);

fn now_unix_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

fn read_splash_epoch_ms() -> u128 {
    std::fs::read_to_string(SPLASH_EPOCH_PATH)
        .ok()
        .and_then(|s| s.trim().parse::<u128>().ok())
        .unwrap_or_else(now_unix_ms)
}

fn decode_cropped_logo(target_side: u32, key_black: bool) -> Vec<u8> {
    let Ok(img) = image::load_from_memory(BOOT_LOGO_PNG) else {
        return Vec::new();
    };
    let (w, h) = (img.width(), img.height());
    let side = 200u32.min(w).min(h);
    let cropped = img.crop_imm((w - side) / 2, (h - side) / 2, side, side);
    let resized = cropped.resize_exact(
        target_side,
        target_side,
        image::imageops::FilterType::Lanczos3,
    );
    let mut rgba = resized.to_rgba8();
    if key_black {
        for px in rgba.pixels_mut() {
            if px[0] < 6 && px[1] < 6 && px[2] < 6 {
                px[3] = 0;
            }
        }
    }
    rgba.into_raw()
}

/// Renders one frame of the rotating golden eclipse corona onto `base_rgba` -> `out_rgba`.
pub fn render_eclipse_rgba(base_rgba: &[u8], out_rgba: &mut [u8], size: usize, t_secs: f32) {
    if base_rgba.is_empty() || out_rgba.len() != base_rgba.len() {
        return;
    }
    out_rgba.copy_from_slice(base_rgba);

    let scale = size as f32 / 240.0;
    let angle_head = t_secs * 2.8;
    let cx = 124.0 * scale;
    let cy = 104.0 * scale;
    let ring_r = 35.0 * scale;
    let max_radial = 7.5 * scale;
    let radial_sigma2 = 9.0 * scale * scale;

    let y_min = ((cy - ring_r - max_radial - 2.0).floor() as isize).max(0) as usize;
    let y_max = ((cy + ring_r + max_radial + 2.0).ceil() as usize).min(size);
    let x_min = ((cx - ring_r - max_radial - 2.0).floor() as isize).max(0) as usize;
    let x_max = ((cx + ring_r + max_radial + 2.0).ceil() as usize).min(size);

    for y in y_min..y_max {
        let dy = y as f32 - cy;
        for x in x_min..x_max {
            let dx = x as f32 - cx;
            let dist = (dx * dx + dy * dy).sqrt();
            let radial_diff = (dist - ring_r).abs();
            if radial_diff > max_radial {
                continue;
            }
            let radial = (-radial_diff * radial_diff / radial_sigma2).exp();
            let theta = dy.atan2(dx);
            let mut diff = (theta - angle_head).rem_euclid(std::f32::consts::TAU);
            if diff > std::f32::consts::PI {
                diff -= std::f32::consts::TAU;
            }
            let angular = if diff <= 0.0 {
                (-diff * diff / 1.4).exp()
            } else {
                (-diff * diff / 0.25).exp()
            };
            let glow = radial * angular;
            if glow < 0.02 {
                continue;
            }
            let idx = (y * size + x) * 4;
            out_rgba[idx] = (out_rgba[idx] as u16 + (glow * 255.0) as u16).min(255) as u8;
            out_rgba[idx + 1] = (out_rgba[idx + 1] as u16 + (glow * 198.0) as u16).min(255) as u8;
            out_rgba[idx + 2] = (out_rgba[idx + 2] as u16 + (glow * 96.0) as u16).min(255) as u8;
            out_rgba[idx + 3] = (out_rgba[idx + 3] as u16 + (glow * 230.0) as u16).min(255) as u8;
        }
    }
}

pub struct BootSplash {
    base_rgba: Vec<u8>,
    frame_rgba: Vec<u8>,
    logo_buffer: Option<MemoryRenderBuffer>,
    logo_w: i32,
    logo_h: i32,
    epoch_ms: u128,
    started_at: Instant,
    last_anim_at: Instant,
    fade_start: Option<Instant>,
    dismissed: bool,
}

impl BootSplash {
    pub fn new() -> Self {
        let base_rgba = decode_cropped_logo(LOGO_SIZE_LOGICAL, true);
        let epoch_ms = read_splash_epoch_ms();
        let mut splash = Self {
            frame_rgba: base_rgba.clone(),
            base_rgba,
            logo_buffer: None,
            logo_w: LOGO_SIZE_LOGICAL as i32,
            logo_h: LOGO_SIZE_LOGICAL as i32,
            epoch_ms,
            started_at: Instant::now(),
            last_anim_at: Instant::now(),
            fade_start: None,
            dismissed: false,
        };
        splash.rebuild_animated_frame();
        splash
    }

    fn rebuild_animated_frame(&mut self) {
        if self.base_rgba.is_empty() {
            return;
        }
        let t = (now_unix_ms().saturating_sub(self.epoch_ms)) as f32 / 1000.0;
        render_eclipse_rgba(
            &self.base_rgba,
            &mut self.frame_rgba,
            LOGO_SIZE_LOGICAL as usize,
            t,
        );
        self.logo_buffer = Some(MemoryRenderBuffer::from_slice(
            &self.frame_rgba,
            Fourcc::Abgr8888,
            (self.logo_w, self.logo_h),
            1,
            Transform::Normal,
            None,
        ));
    }

    pub fn is_active(&self) -> bool {
        !self.dismissed
    }

    pub fn is_animating(&self) -> bool {
        !self.dismissed
    }

    /// Advances the boot splash state machine. Returns `true` if a redraw is needed.
    pub fn update(&mut self, shell_ready: bool) -> bool {
        if self.dismissed {
            return false;
        }

        let elapsed = self.started_at.elapsed();
        if self.fade_start.is_none()
            && ((shell_ready && elapsed >= MIN_DISPLAY_DURATION) || elapsed >= MAX_SPLASH_TIMEOUT)
        {
            info!(
                elapsed_ms = elapsed.as_millis() as u64,
                shell_ready, "Starting boot splash fade-out"
            );
            self.fade_start = Some(Instant::now());
            return true;
        }

        if let Some(fade_start) = self.fade_start {
            if fade_start.elapsed() >= FADE_DURATION {
                self.dismissed = true;
                self.logo_buffer = None;
                self.base_rgba.clear();
                self.frame_rgba.clear();
                let _ = std::fs::remove_file(SPLASH_EPOCH_PATH);
                info!("Boot splash dismissed");
                return true;
            }
        }

        if self.last_anim_at.elapsed() >= Duration::from_millis(16) {
            self.last_anim_at = Instant::now();
            self.rebuild_animated_frame();
            return true;
        }

        false
    }

    pub fn alpha(&self) -> f32 {
        if self.dismissed {
            return 0.0;
        }
        let Some(fade_start) = self.fade_start else {
            return 1.0;
        };
        let t = (fade_start.elapsed().as_secs_f32() / FADE_DURATION.as_secs_f32()).clamp(0.0, 1.0);
        (1.0 - t) * (1.0 - t)
    }

    pub fn render_elements(
        &self,
        renderer: &mut GlesRenderer,
        logical_w: i32,
        logical_h: i32,
        offset: (i32, i32),
        scale: f64,
    ) -> (
        Option<SolidColorRenderElement>,
        Option<MemoryRenderBufferRenderElement<GlesRenderer>>,
    ) {
        let alpha = self.alpha();
        if alpha <= 0.001 {
            return (None, None);
        }

        let bg_buf =
            SolidColorBuffer::new((logical_w, logical_h), Color32F::new(0.0, 0.0, 0.0, alpha));
        let bg_loc: Point<f64, Physical> =
            ((offset.0 as f64) * scale, (offset.1 as f64) * scale).into();
        let bg_elem = AsRenderElements::<GlesRenderer>::render_elements(
            &bg_buf,
            renderer,
            bg_loc.to_i32_round(),
            Scale::from(scale),
            1.0,
        )
        .into_iter()
        .next();

        let logo_elem = self.logo_buffer.as_ref().and_then(|buf| {
            let lx = offset.0 + (logical_w - self.logo_w) / 2;
            let ly = offset.1 + (logical_h - self.logo_h) / 2;
            let loc: Point<f64, Physical> = ((lx as f64) * scale, (ly as f64) * scale).into();
            MemoryRenderBufferRenderElement::from_buffer(
                renderer,
                loc,
                buf,
                Some(alpha),
                None,
                None,
                Kind::Unspecified,
            )
            .ok()
        });

        (bg_elem, logo_elem)
    }

    #[allow(dead_code)]
    fn _dummy(_c: CommitCounter) {}
}

fn read_fb0_geometry() -> Option<(usize, usize, usize)> {
    let vsize = std::fs::read_to_string("/sys/class/graphics/fb0/virtual_size").ok()?;
    let mut parts = vsize.trim().split(',');
    let w = parts.next()?.parse::<usize>().ok()?;
    let h = parts.next()?.parse::<usize>().ok()?;
    let bpp = std::fs::read_to_string("/sys/class/graphics/fb0/bits_per_pixel")
        .ok()
        .and_then(|s| s.trim().parse::<usize>().ok())
        .unwrap_or(32);
    if bpp != 32 || w == 0 || h == 0 {
        return None;
    }
    let stride = std::fs::read_to_string("/sys/class/graphics/fb0/stride")
        .ok()
        .and_then(|s| s.trim().parse::<usize>().ok())
        .unwrap_or(w * 4);
    Some((w, h, stride))
}

fn write_logo_to_fb0(
    fb: &mut std::fs::File,
    rgba: &[u8],
    target_side: usize,
    w: usize,
    h: usize,
    stride: usize,
    clear_full: bool,
) {
    use std::io::{Seek, SeekFrom, Write};

    let ox = (w.saturating_sub(target_side)) / 2;
    let oy = (h.saturating_sub(target_side)) / 2;

    if clear_full {
        let mut frame = vec![0u8; stride * h];
        for y in 0..target_side {
            let dy = oy + y;
            if dy >= h {
                break;
            }
            for x in 0..target_side {
                let dx = ox + x;
                if dx >= w {
                    break;
                }
                let src = (y * target_side + x) * 4;
                let dst = dy * stride + dx * 4;
                frame[dst] = rgba[src + 2];
                frame[dst + 1] = rgba[src + 1];
                frame[dst + 2] = rgba[src];
                frame[dst + 3] = rgba[src + 3];
            }
        }
        let _ = fb.seek(SeekFrom::Start(0));
        let _ = fb.write_all(&frame);
        let _ = fb.flush();
    } else {
        // Only update the centered target_side x target_side rows for fast ~30-60fps updates
        let row_bytes = target_side.min(w.saturating_sub(ox)) * 4;
        let mut row_buf = vec![0u8; row_bytes];
        for y in 0..target_side {
            let dy = oy + y;
            if dy >= h {
                break;
            }
            for x in 0..(row_bytes / 4) {
                let src = (y * target_side + x) * 4;
                let dst = x * 4;
                row_buf[dst] = rgba[src + 2];
                row_buf[dst + 1] = rgba[src + 1];
                row_buf[dst + 2] = rgba[src];
                row_buf[dst + 3] = rgba[src + 3];
            }
            let offset = (dy * stride + ox * 4) as u64;
            if fb.seek(SeekFrom::Start(offset)).is_ok() {
                let _ = fb.write_all(&row_buf);
            }
        }
        let _ = fb.flush();
    }
}

/// Immediately clears `/dev/fb0` to pure black and blits one frame of the Penumbra eclipse logo.
pub fn render_fb0_splash() {
    let Some((w, h, stride)) = read_fb0_geometry() else {
        return;
    };
    let Ok(mut fb) = std::fs::OpenOptions::new().write(true).open("/dev/fb0") else {
        return;
    };
    let target_side = ((w.min(h) * 3) / 5).clamp(240, 640);
    let base_rgba = decode_cropped_logo(target_side as u32, false);
    if base_rgba.is_empty() {
        return;
    }
    let epoch_ms = read_splash_epoch_ms();
    let t = (now_unix_ms().saturating_sub(epoch_ms)) as f32 / 1000.0;
    let mut anim_rgba = vec![0u8; base_rgba.len()];
    render_eclipse_rgba(&base_rgba, &mut anim_rgba, target_side, t);
    write_logo_to_fb0(&mut fb, &anim_rgba, target_side, w, h, stride, true);
}

/// Continuously animates the Penumbra eclipse logo on `/dev/fb0` until
/// `stop_fb0_splash_loop()` is called by `penumbra-comp` (or 5s safety timeout).
pub fn run_fb0_splash_loop() {
    let Some((w, h, stride)) = read_fb0_geometry() else {
        return;
    };
    let Ok(mut fb) = std::fs::OpenOptions::new().write(true).open("/dev/fb0") else {
        return;
    };
    let _ = std::fs::write(FB_SPLASH_PID_PATH, std::process::id().to_string());

    let target_side = ((w.min(h) * 3) / 5).clamp(240, 640);
    let base_rgba = decode_cropped_logo(target_side as u32, false);
    if base_rgba.is_empty() {
        let _ = std::fs::remove_file(FB_SPLASH_PID_PATH);
        return;
    }

    let epoch_ms = read_splash_epoch_ms();
    let mut anim_rgba = vec![0u8; base_rgba.len()];
    let started = Instant::now();
    let mut first = true;

    while started.elapsed() < Duration::from_secs(5) {
        if !std::path::Path::new(FB_SPLASH_PID_PATH).exists() {
            break;
        }
        let t = (now_unix_ms().saturating_sub(epoch_ms)) as f32 / 1000.0;
        render_eclipse_rgba(&base_rgba, &mut anim_rgba, target_side, t);
        write_logo_to_fb0(&mut fb, &anim_rgba, target_side, w, h, stride, first);
        first = false;
        std::thread::sleep(Duration::from_millis(22));
    }

    let _ = std::fs::remove_file(FB_SPLASH_PID_PATH);
}

/// Signals any running `--fb-splash-loop` helper to stop cleanly once DRM takes over.
pub fn stop_fb0_splash_loop() {
    if FB_SPLASH_STOPPED.swap(true, Ordering::SeqCst) {
        return;
    }
    if let Ok(pid_str) = std::fs::read_to_string(FB_SPLASH_PID_PATH) {
        let pid = pid_str.trim().to_string();
        let _ = std::fs::remove_file(FB_SPLASH_PID_PATH);
        if !pid.is_empty() {
            let _ = std::process::Command::new("kill")
                .args(["-TERM", &pid])
                .status();
        }
    }
}
