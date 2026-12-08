use smithay::backend::renderer::element::memory::{
    MemoryRenderBuffer, MemoryRenderBufferRenderElement,
};
use smithay::backend::renderer::element::Kind;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::utils::{Logical, Physical, Point, Size, Transform};

/// Live state for the Android-style lateral edge-back pill overlay.
#[derive(Clone, Copy, Debug)]
pub struct BackIndicatorState {
    pub from_left: bool,
    pub y_center: f64,
    pub progress: f64,
    pub armed: bool,
}

fn dist_to_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let abx = bx - ax;
    let aby = by - ay;
    let apx = px - ax;
    let apy = py - ay;
    let len_sq = abx * abx + aby * aby;
    let t = if len_sq > 0.0 {
        ((apx * abx + apy * aby) / len_sq).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let cx = ax + t * abx;
    let cy = ay + t * aby;
    ((px - cx).powi(2) + (py - cy).powi(2)).sqrt()
}

fn rounded_rect_sdf(px: f32, py: f32, cx: f32, cy: f32, hx: f32, hy: f32, r: f32) -> f32 {
    let qx = (px - cx).abs() - (hx - r);
    let qy = (py - cy).abs() - (hy - r);
    let out = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    let inside = qx.max(qy).min(0.0);
    out + inside - r
}

fn blend_pixel(dst: &mut [u8], r: u8, g: u8, b: u8, a: f32) {
    let a = a.clamp(0.0, 1.0);
    if a <= 0.0 {
        return;
    }
    let inv = 1.0 - a;
    let dr = dst[0] as f32;
    let dg = dst[1] as f32;
    let db = dst[2] as f32;
    let da = dst[3] as f32;
    dst[0] = (r as f32 * a + dr * inv).round().clamp(0.0, 255.0) as u8;
    dst[1] = (g as f32 * a + dg * inv).round().clamp(0.0, 255.0) as u8;
    dst[2] = (b as f32 * a + db * inv).round().clamp(0.0, 255.0) as u8;
    dst[3] = ((a * 255.0) + da * inv).round().clamp(0.0, 255.0) as u8;
}

/// Renders an Android Material 3 Expressive edge-back pill into a `MemoryRenderBuffer`
/// and returns `(elements, logical_x, logical_y)`.
pub fn render_back_indicator_elements(
    renderer: &mut GlesRenderer,
    state: BackIndicatorState,
    logical_size: (i32, i32),
    output_origin: (i32, i32),
    scale: i32,
) -> Vec<smithay::backend::renderer::element::memory::MemoryRenderBufferRenderElement<GlesRenderer>> {
    let s = scale.max(1) as f32;
    let t = state.progress.clamp(0.0, 1.0) as f32;
    let pill_w_log: f32 = if state.armed { 48.0 } else { 32.0 + 14.0 * t };
    let pill_h_log: f32 = 44.0;
    let w = (pill_w_log * s).round() as i32;
    let h = (pill_h_log * s).round() as i32;
    if w <= 2 || h <= 2 {
        return Vec::new();
    }

    let mut buf = vec![0u8; (w * h * 4) as usize];
    let cx = w as f32 * 0.5;
    let cy = h as f32 * 0.5;
    let hx = w as f32 * 0.5 - 1.0;
    let hy = h as f32 * 0.5 - 1.0;
    let r = hy;

    // Material 3 Expressive colors: Primary container when armed, elevated dark surface while pulling.
    let (bg_r, bg_g, bg_b, bg_a) = if state.armed {
        (208u8, 188u8, 255u8, 0.96f32) // #d0bcff
    } else {
        (43u8, 41u8, 48u8, 0.72 + 0.22 * t) // #2b2930
    };
    let (fg_r, fg_g, fg_b) = if state.armed {
        (56u8, 30u8, 114u8) // #381e72
    } else {
        (230u8, 224u8, 233u8) // #e6e0e9
    };
    let rim_a = if state.armed { 0.35 } else { 0.16 };

    // Material `arrow_back` geometry centered inside the pill (pointing toward the swipe edge).
    let dir = if state.from_left { -1.0 } else { 1.0 };
    let arrow_half_w = 7.0 * s;
    let arrow_head = 5.5 * s;
    let stroke_r = 1.35 * s;
    let tip_x = cx + dir * arrow_half_w;
    let tail_x = cx - dir * arrow_half_w;
    let wing_x = tip_x - dir * arrow_head;

    for y in 0..h {
        for x in 0..w {
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;
            let idx = ((y * w + x) * 4) as usize;

            let d_pill = rounded_rect_sdf(px, py, cx, cy, hx, hy, r);
            if d_pill < 1.0 {
                let cov = (1.0 - d_pill).clamp(0.0, 1.0);
                blend_pixel(&mut buf[idx..idx + 4], bg_r, bg_g, bg_b, bg_a * cov);

                if d_pill > -1.2 * s {
                    let rim_cov = ((1.2 * s + d_pill) / (1.2 * s)).clamp(0.0, 1.0) * cov;
                    blend_pixel(&mut buf[idx..idx + 4], 255, 255, 255, rim_a * rim_cov);
                }

                let d_shaft = dist_to_segment(px, py, tip_x, cy, tail_x, cy);
                let d_top = dist_to_segment(px, py, tip_x, cy, wing_x, cy - arrow_head);
                let d_bot = dist_to_segment(px, py, tip_x, cy, wing_x, cy + arrow_head);
                let d_arrow = d_shaft.min(d_top).min(d_bot) - stroke_r;
                if d_arrow < 1.0 {
                    let arrow_cov = (1.0 - d_arrow).clamp(0.0, 1.0) * cov;
                    blend_pixel(&mut buf[idx..idx + 4], fg_r, fg_g, fg_b, arrow_cov);
                }
            }
        }
    }

    let mem = MemoryRenderBuffer::from_slice(
        &buf,
        smithay::backend::allocator::Fourcc::Abgr8888,
        (w, h),
        scale,
        Transform::Normal,
        None,
    );

    let (lw, lh) = logical_size;
    let margin_x = if state.armed { 14.0 } else { 4.0 + 10.0 * t };
    let log_x = if state.from_left {
        margin_x.round() as i32
    } else {
        lw - (pill_w_log.round() as i32) - (margin_x.round() as i32)
    };
    let log_y = (state.y_center - (pill_h_log as f64 * 0.5))
        .clamp(56.0, (lh as f64) - (pill_h_log as f64) - 48.0)
        .round() as i32;

    let loc: Point<f64, Physical> = (
        output_origin.0 as f64 + (log_x as f64 * scale as f64),
        output_origin.1 as f64 + (log_y as f64 * scale as f64),
    )
        .into();

    MemoryRenderBufferRenderElement::from_buffer(
        renderer,
        loc,
        &mem,
        None,
        None,
        Some(Size::<i32, Logical>::from((
            pill_w_log.round() as i32,
            pill_h_log.round() as i32,
        ))),
        Kind::Unspecified,
    )
    .into_iter()
    .collect()
}
