use std::sync::Arc;

use gpui::RenderImage;
use image::{Frame, ImageBuffer, Rgba};

/// Scales down a BGRA buffer proportionally if either dimension exceeds `max_dim`.
/// Returns `(out_w, out_h, out_bgra)`.
pub fn downscale_bgra(src: &[u8], src_w: u32, src_h: u32, max_dim: u32) -> (u32, u32, Vec<u8>) {
    if src_w == 0 || src_h == 0 {
        return (1, 1, vec![0, 0, 0, 255]);
    }
    let max_side = src_w.max(src_h);
    if max_side <= max_dim {
        return (src_w, src_h, src.to_vec());
    }

    let scale = max_dim as f32 / max_side as f32;
    let dst_w = ((src_w as f32 * scale).round() as u32).max(1);
    let dst_h = ((src_h as f32 * scale).round() as u32).max(1);
    let mut dst = vec![0u8; (dst_w as usize) * (dst_h as usize) * 4];

    for dy in 0..dst_h {
        let sy_f = (dy as f32 + 0.5) * (src_h as f32 / dst_h as f32) - 0.5;
        let sy0 = (sy_f.floor().max(0.0) as u32).min(src_h - 1);
        let sy1 = (sy0 + 1).min(src_h - 1);
        let fy = (sy_f - sy0 as f32).clamp(0.0, 1.0);
        let row0 = (sy0 as usize) * (src_w as usize) * 4;
        let row1 = (sy1 as usize) * (src_w as usize) * 4;

        for dx in 0..dst_w {
            let sx_f = (dx as f32 + 0.5) * (src_w as f32 / dst_w as f32) - 0.5;
            let sx0 = (sx_f.floor().max(0.0) as u32).min(src_w - 1);
            let sx1 = (sx0 + 1).min(src_w - 1);
            let fx = (sx_f - sx0 as f32).clamp(0.0, 1.0);

            let i00 = row0 + (sx0 as usize) * 4;
            let i10 = row0 + (sx1 as usize) * 4;
            let i01 = row1 + (sx0 as usize) * 4;
            let i11 = row1 + (sx1 as usize) * 4;
            let out_i = ((dy as usize) * (dst_w as usize) + (dx as usize)) * 4;

            let w00 = (1.0 - fx) * (1.0 - fy);
            let w10 = fx * (1.0 - fy);
            let w01 = (1.0 - fx) * fy;
            let w11 = fx * fy;

            for c in 0..4 {
                let v = src[i00 + c] as f32 * w00
                    + src[i10 + c] as f32 * w10
                    + src[i01 + c] as f32 * w01
                    + src[i11 + c] as f32 * w11;
                dst[out_i + c] = v.round().clamp(0.0, 255.0) as u8;
            }
        }
    }

    (dst_w, dst_h, dst)
}

/// Fast 3-pass separable sliding-window box blur on an in-memory BGRA buffer.
pub fn box_blur_bgra(buf: &mut [u8], width: u32, height: u32, radius: u32) {
    if radius == 0 || width < 2 || height < 2 {
        return;
    }
    let w = width as usize;
    let h = height as usize;
    if buf.len() < w * h * 4 {
        return;
    }

    let r_x = (radius as usize).min(w - 1);
    let r_y = (radius as usize).min(h - 1);
    if r_x == 0 && r_y == 0 {
        return;
    }

    let mut scratch = vec![0u8; w * h * 4];
    for _ in 0..3 {
        if r_x > 0 {
            box_blur_horizontal(buf, &mut scratch, w, h, r_x);
        } else {
            scratch.copy_from_slice(&buf[..w * h * 4]);
        }
        if r_y > 0 {
            box_blur_vertical(&scratch, buf, w, h, r_y);
        } else {
            buf[..w * h * 4].copy_from_slice(&scratch);
        }
    }
}

fn box_blur_horizontal(src: &[u8], dst: &mut [u8], w: usize, h: usize, r: usize) {
    let win = (r * 2 + 1) as u32;
    for y in 0..h {
        let row = y * w * 4;
        let mut acc = [0u32; 4];

        // Seed window centered at x = 0 with edge clamping.
        for dx in -(r as isize)..=(r as isize) {
            let sx = dx.clamp(0, (w - 1) as isize) as usize;
            let idx = row + sx * 4;
            for c in 0..4 {
                acc[c] += src[idx + c] as u32;
            }
        }

        for x in 0..w {
            let out_idx = row + x * 4;
            for c in 0..4 {
                dst[out_idx + c] = (acc[c] / win) as u8;
            }

            let remove_x = x.saturating_sub(r);
            let add_x = (x + r + 1).min(w - 1);
            let rem_idx = row + remove_x * 4;
            let add_idx = row + add_x * 4;
            for c in 0..4 {
                acc[c] = acc[c] + src[add_idx + c] as u32 - src[rem_idx + c] as u32;
            }
        }
    }
}

fn box_blur_vertical(src: &[u8], dst: &mut [u8], w: usize, h: usize, r: usize) {
    let win = (r * 2 + 1) as u32;
    let stride = w * 4;
    for x in 0..w {
        let col = x * 4;
        let mut acc = [0u32; 4];

        for dy in -(r as isize)..=(r as isize) {
            let sy = dy.clamp(0, (h - 1) as isize) as usize;
            let idx = sy * stride + col;
            for c in 0..4 {
                acc[c] += src[idx + c] as u32;
            }
        }

        for y in 0..h {
            let out_idx = y * stride + col;
            for c in 0..4 {
                dst[out_idx + c] = (acc[c] / win) as u8;
            }

            let remove_y = y.saturating_sub(r);
            let add_y = (y + r + 1).min(h - 1);
            let rem_idx = remove_y * stride + col;
            let add_idx = add_y * stride + col;
            for c in 0..4 {
                acc[c] = acc[c] + src[add_idx + c] as u32 - src[rem_idx + c] as u32;
            }
        }
    }
}

/// Converts a BGRA slice into a GPUI `RenderImage`.
pub fn bgra_to_render_image(width: u32, height: u32, bgra: Vec<u8>) -> Option<Arc<RenderImage>> {
    let img = ImageBuffer::<Rgba<u8>, Vec<u8>>::from_raw(width, height, bgra)?;
    Some(Arc::new(RenderImage::new([Frame::new(img)])))
}

/// Builds a pre-blurred `RenderImage` from a BGRA source buffer, downscaling to `max_dim`
/// first so blur computation remains fast and lightweight.
pub fn make_blurred_render_image(
    bgra: &[u8],
    width: u32,
    height: u32,
    blur_radius: f32,
    max_dim: u32,
) -> Option<Arc<RenderImage>> {
    let (bw, bh, mut scaled) = downscale_bgra(bgra, width, height, max_dim);
    let scale = bw as f32 / width.max(1) as f32;
    let scaled_radius = ((blur_radius * scale).round() as u32).clamp(1, 36);
    box_blur_bgra(&mut scaled, bw, bh, scaled_radius);
    bgra_to_render_image(bw, bh, scaled)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downscale_preserves_aspect_and_caps_dimension() {
        let src = vec![128u8; 400 * 200 * 4];
        let (w, h, out) = downscale_bgra(&src, 400, 200, 100);
        assert_eq!((w, h), (100, 50));
        assert_eq!(out.len(), 100 * 50 * 4);
    }

    #[test]
    fn box_blur_smooths_impulse_without_panicking() {
        let mut buf = vec![0u8; 16 * 16 * 4];
        let mid = (8 * 16 + 8) * 4;
        buf[mid] = 255;
        buf[mid + 1] = 255;
        buf[mid + 2] = 255;
        buf[mid + 3] = 255;
        box_blur_bgra(&mut buf, 16, 16, 2);
        assert!(buf[mid] < 255);
        assert!(buf[mid - 4] > 0);
    }
}
