//! Lightweight LrC-like custom display transform:
//! ACES fitted curve + guided-filter local shadows/highlights.
//!
//! Input: scRGB linear RGBA f16. Output: linear SDR 0..1 RGBA f16.
//! Only used for Custom tone mapping; Auto/Bright/Natural keep the INV path.

use crate::core::hdr::tonemap::{apply_cs, cs_ab, ToneAdj};

const MID_GRAY: f32 = 0.18;
/// Masks are computed on a downsampled guide and bilinearly upsampled.
const MASK_MAX_DIM: usize = 512;

#[inline]
fn smoothstep01(x: f32) -> f32 {
    let t = x.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// ACES fitted curve (Narkowicz 2015), normalized so linear 1.0 → 1.0.
#[inline]
pub fn aces_fit(x: f32) -> f32 {
    let x = x.max(0.0);
    let y = (x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14);
    (y / 0.804_699_5).clamp(0.0, 1.0)
}

pub struct LowMask {
    w: usize,
    h: usize,
    data: Vec<f32>,
}

impl LowMask {
    fn sample(&self, x: f32, y: f32) -> f32 {
        if self.w == 0 || self.h == 0 {
            return 0.0;
        }
        let fx = (x.clamp(0.0, 1.0) * (self.w - 1) as f32).min((self.w - 1) as f32);
        let fy = (y.clamp(0.0, 1.0) * (self.h - 1) as f32).min((self.h - 1) as f32);
        let x0 = fx.floor() as usize;
        let y0 = fy.floor() as usize;
        let x1 = (x0 + 1).min(self.w - 1);
        let y1 = (y0 + 1).min(self.h - 1);
        let tx = fx - x0 as f32;
        let ty = fy - y0 as f32;
        let a = self.data[y0 * self.w + x0] * (1.0 - tx) + self.data[y0 * self.w + x1] * tx;
        let b = self.data[y1 * self.w + x0] * (1.0 - tx) + self.data[y1 * self.w + x1] * tx;
        a * (1.0 - ty) + b * ty
    }
}

fn box_blur(src: &[f32], w: usize, h: usize, r: usize) -> Vec<f32> {
    let mut integral = vec![0.0f32; (w + 1) * (h + 1)];
    for y in 0..h {
        let mut row = 0.0;
        for x in 0..w {
            row += src[y * w + x];
            integral[(y + 1) * (w + 1) + x + 1] = integral[y * (w + 1) + x + 1] + row;
        }
    }
    let mut out = vec![0.0f32; w * h];
    for y in 0..h {
        let y0 = y.saturating_sub(r);
        let y1 = (y + r + 1).min(h);
        for x in 0..w {
            let x0 = x.saturating_sub(r);
            let x1 = (x + r + 1).min(w);
            let sum = integral[y1 * (w + 1) + x1]
                + integral[y0 * (w + 1) + x0]
                - integral[y0 * (w + 1) + x1]
                - integral[y1 * (w + 1) + x0];
            out[y * w + x] = sum / ((x1 - x0) * (y1 - y0)) as f32;
        }
    }
    out
}

/// He et al. guided filter (gray guide / gray target).
fn guided_filter(guide: &[f32], target: &[f32], w: usize, h: usize) -> Vec<f32> {
    let r = (w.min(h) / 16).clamp(2, 32);
    let eps = 1e-3f32;
    let mean_i = box_blur(guide, w, h, r);
    let mean_p = box_blur(target, w, h, r);
    let ii: Vec<f32> = guide.iter().map(|v| v * v).collect();
    let ip: Vec<f32> = guide.iter().zip(target).map(|(a, b)| a * b).collect();
    let corr_i = box_blur(&ii, w, h, r);
    let corr_ip = box_blur(&ip, w, h, r);
    let mut a = vec![0.0f32; w * h];
    let mut b = vec![0.0f32; w * h];
    for i in 0..w * h {
        let var = (corr_i[i] - mean_i[i] * mean_i[i]).max(0.0);
        let cov = corr_ip[i] - mean_i[i] * mean_p[i];
        a[i] = cov / (var + eps);
        b[i] = mean_p[i] - a[i] * mean_i[i];
    }
    let mean_a = box_blur(&a, w, h, r);
    let mean_b = box_blur(&b, w, h, r);
    (0..w * h)
        .map(|i| (mean_a[i] * guide[i] + mean_b[i]).clamp(0.0, 1.0))
        .collect()
}

/// Build shadow/highlight masks at low resolution from scene luma.
pub fn build_masks(data: &[half::f16], w: usize, h: usize, white_scale: f32) -> Masks {
    let scale = ((w.max(h) as f32) / MASK_MAX_DIM as f32).ceil().max(1.0) as usize;
    let lw = (w / scale).max(1);
    let lh = (h / scale).max(1);
    let mut guide = vec![0.0f32; lw * lh];
    let mut shadow_t = vec![0.0f32; lw * lh];
    let mut high_t = vec![0.0f32; lw * lh];
    for ly in 0..lh {
        let sy = (ly * scale).min(h - 1);
        for lx in 0..lw {
            let sx = (lx * scale).min(w - 1);
            let p = (sy * w + sx) * 4;
            let r = data[p].to_f32().max(0.0);
            let g = data[p + 1].to_f32().max(0.0);
            let b = data[p + 2].to_f32().max(0.0);
            let y = (0.2126 * r + 0.7152 * g + 0.0722 * b) * white_scale;
            let e = (y.max(1e-6) / MID_GRAY).log2();
            let idx = ly * lw + lx;
            guide[idx] = e.clamp(-12.0, 12.0) / 12.0;
            // 色调区间权重（参考 Lightroom/DaVinci 的连续 Shadows/Highlights）：
            // 不能以中灰 e=0 作为阴影边界——那样高调图的中低部完全无 mask。
            // Shadows 从 -2EV 起连续过渡到 +2EV 附近；Highlights 从 +1EV 起过渡。
            shadow_t[idx] = 1.0 - smoothstep01((e + 2.0) / 4.0);
            high_t[idx] = smoothstep01((e - 1.0) / 4.0);
        }
    }
    let sm = guided_filter(&guide, &shadow_t, lw, lh);
    let hm = guided_filter(&guide, &high_t, lw, lh);
    Masks {
        shadow: LowMask { w: lw, h: lh, data: sm },
        highlight: LowMask { w: lw, h: lh, data: hm },
        white_scale,
    }
}

/// Cached low-resolution masks (depends on content / dimensions / white scale,
/// not on slider values).
pub struct Masks {
    shadow: LowMask,
    highlight: LowMask,
    white_scale: f32,
}

impl Masks {
    pub fn shadow(&self) -> (&[f32], usize, usize) {
        (&self.shadow.data, self.shadow.w, self.shadow.h)
    }

    pub fn highlight(&self) -> (&[f32], usize, usize) {
        (&self.highlight.data, self.highlight.w, self.highlight.h)
    }

    pub fn white_scale(&self) -> f32 {
        self.white_scale
    }
}

/// Custom display transform: scene-linear RGBA f16 → linear SDR RGBA f16.
pub fn tonemap_custom_frame(
    data: &[half::f16],
    w: usize,
    h: usize,
    white_scale: f32,
    adj: &ToneAdj,
) -> Vec<half::f16> {
    if w == 0 || h == 0 || data.len() < w * h * 4 {
        return Vec::new();
    }
    let masks = build_masks(data, w, h, white_scale);
    tonemap_custom_with_masks(data, w, h, adj, &masks)
}

/// Same transform, reusing masks cached by the caller.
pub fn tonemap_custom_with_masks(
    data: &[half::f16],
    w: usize,
    h: usize,
    adj: &ToneAdj,
    masks: &Masks,
) -> Vec<half::f16> {
    if w == 0 || h == 0 || data.len() < w * h * 4 {
        return Vec::new();
    }
    let (sm, hm) = (&masks.shadow, &masks.highlight);
    let exposure = 2.0f32.powf(adj.ev.clamp(-5.0, 5.0));
    let cs = cs_ab(adj);
    let mut out = vec![half::f16::ZERO; w * h * 4];
    for y in 0..h {
        let fy = if h > 1 { y as f32 / (h - 1) as f32 } else { 0.0 };
        for x in 0..w {
            let i = (y * w + x) * 4;
            let fx = if w > 1 { x as f32 / (w - 1) as f32 } else { 0.0 };
            let (mut r, mut g, mut b) = (
                data[i].to_f32().max(0.0) * exposure,
                data[i + 1].to_f32().max(0.0) * exposure,
                data[i + 2].to_f32().max(0.0) * exposure,
            );
            let stops = adj.shadows.clamp(-2.0, 2.0) * sm.sample(fx, fy)
                + adj.highlights.clamp(-2.0, 2.0) * hm.sample(fx, fy);
            let gain = (stops * std::f32::consts::LN_2).exp();
            r *= gain;
            g *= gain;
            b *= gain;
            let (r, g, b) = apply_cs(
                cs,
                aces_fit(r * masks.white_scale),
                aces_fit(g * masks.white_scale),
                aces_fit(b * masks.white_scale),
            );
            out[i] = half::f16::from_f32(r);
            out[i + 1] = half::f16::from_f32(g);
            out[i + 2] = half::f16::from_f32(b);
            out[i + 3] = data[i + 3];
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gray(v: f32, w: usize, h: usize) -> Vec<half::f16> {
        let mut d = Vec::with_capacity(w * h * 4);
        for _ in 0..w * h {
            d.extend_from_slice(&[
                half::f16::from_f32(v),
                half::f16::from_f32(v),
                half::f16::from_f32(v),
                half::f16::from_f32(1.0),
            ]);
        }
        d
    }

    #[test]
    fn aces_maps_white_to_one_and_is_monotonic() {
        assert!((aces_fit(1.0) - 1.0).abs() < 2e-3);
        let mut prev = -1.0;
        for i in 0..100 {
            let v = aces_fit(i as f32 / 10.0);
            assert!(v >= prev);
            prev = v;
        }
    }

    #[test]
    fn custom_frame_is_finite_and_preserves_alpha() {
        let w = 32;
        let h = 18;
        let adj = ToneAdj {
            shadows: 1.0,
            highlights: -1.0,
            ..ToneAdj::default()
        };
        let out = tonemap_custom_frame(&gray(1.0, w, h), w, h, 1.0, &adj);
        assert_eq!(out.len(), w * h * 4);
        for px in out.chunks_exact(4) {
            for c in &px[..3] {
                assert!(c.to_f32().is_finite());
                assert!((0.0..=1.0).contains(&c.to_f32()));
            }
            assert_eq!(px[3].to_f32(), 1.0);
        }
    }

    #[test]
    fn shadow_mask_hits_dark_more_than_bright() {
        let w = 32;
        let h = 18;
        let mut d = gray(0.02, w, h);
        // Right half absolute white.
        for y in 0..h {
            for x in w / 2..w {
                let i = (y * w + x) * 4;
                for c in 0..3 {
                    d[i + c] = half::f16::from_f32(5.0);
                }
            }
        }
        let adj = ToneAdj {
            shadows: 2.0,
            ..ToneAdj::default()
        };
        let out = tonemap_custom_frame(&d, w, h, 1.0, &adj);
        let dark = out[(h / 2 * w + 2) * 4].to_f32();
        let base = tonemap_custom_frame(&d, w, h, 1.0, &ToneAdj::default())[(h / 2 * w + 2) * 4]
            .to_f32();
        assert!(dark > base + 0.01, "dark={dark} base={base}");
    }
}
