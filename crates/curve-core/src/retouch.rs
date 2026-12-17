//! Positive retouching: Lightroom-style adjustments and preset import.
//!
//! Order of application:
//! 1. spatial pass (clarity, texture, sharpness, noise reduction, grain,
//!    vignette): it needs the pixel neighborhood;
//! 2. per-pixel pass: exposure and balance, tones, tone zones, contrast,
//!    curves, dehaze, saturation, split toning, color grading,
//!    HSL, calibration.
//!
//! The adjustments apply to the ENCODED positive (gamma 2.2). They are
//! approximations of the Lightroom sliders: Adobe's algorithms are
//! proprietary, the look is close, not identical.

use crate::image::Image3;
use crate::pipeline::{monotone_lut, Stage};
use rayon::prelude::*;
use std::collections::HashMap;

pub const HSL_BANDS: [&str; 8] = [
    "Red", "Orange", "Yellow", "Green", "Aqua", "Blue", "Purple", "Magenta",
];
pub(crate) const BAND_HUE: [f32; 8] = [0.0, 30.0, 60.0, 120.0, 180.0, 240.0, 275.0, 320.0];
const LUT_N: usize = 1024;

pub fn identity_curve() -> Vec<(f32, f32)> {
    vec![(0.0, 0.0), (1.0, 1.0)]
}

/// Retouch settings. Sliders are -100..100 unless stated otherwise.
#[derive(Debug, Clone, PartialEq)]
pub struct Retouch {
    // light and color
    pub exposure: f32, // EV
    pub contrast: f32,
    pub highlights: f32,
    pub shadows: f32,
    pub whites: f32,
    pub blacks: f32,
    pub temperature: f32,
    pub tint: f32,
    pub vibrance: f32,
    pub saturation: f32,
    pub dehaze: f32,
    // detail
    pub clarity: f32,
    pub texture: f32,
    pub sharpness: f32,    // 0..150
    pub sharp_radius: f32, // 0.5..3
    pub luminance_nr: f32, // 0..100
    pub color_nr: f32,     // 0..100
    // effects
    pub grain: f32,      // 0..100
    pub grain_size: f32, // 0..100
    pub vignette: f32,
    // split toning
    pub split_shadow_hue: f32, // 0..360
    pub split_shadow_sat: f32, // 0..100
    pub split_high_hue: f32,   // 0..360
    pub split_high_sat: f32,   // 0..100
    pub split_balance: f32,
    pub shadow_tint: f32,
    // color grading: global, midtones, shadows, highlights;
    // each zone = (hue 0..360, saturation, luminance)
    pub grade: [[f32; 3]; 4],
    // calibration: red, green, blue; each primary = (hue, saturation)
    pub calib: [[f32; 2]; 3],
    // tone zones: shadows, darks, lights, highlights, and their split points (0..100)
    pub parametric: [f32; 4],
    pub parametric_splits: [f32; 3],
    // tone curves: RGB, red, green, blue
    pub curves: [Vec<(f32, f32)>; 4],
    // HSL per band: (hue, saturation, luminance)
    pub hsl: [[f32; 3]; 8],
}

impl Default for Retouch {
    fn default() -> Self {
        Retouch {
            exposure: 0.0,
            contrast: 0.0,
            highlights: 0.0,
            shadows: 0.0,
            whites: 0.0,
            blacks: 0.0,
            temperature: 0.0,
            tint: 0.0,
            vibrance: 0.0,
            saturation: 0.0,
            dehaze: 0.0,
            clarity: 0.0,
            texture: 0.0,
            sharpness: 0.0,
            sharp_radius: 1.0,
            luminance_nr: 0.0,
            color_nr: 0.0,
            grain: 0.0,
            grain_size: 25.0,
            vignette: 0.0,
            split_shadow_hue: 0.0,
            split_shadow_sat: 0.0,
            split_high_hue: 0.0,
            split_high_sat: 0.0,
            split_balance: 0.0,
            shadow_tint: 0.0,
            grade: [[0.0; 3]; 4],
            calib: [[0.0; 2]; 3],
            parametric: [0.0; 4],
            parametric_splits: [25.0, 50.0, 75.0],
            curves: [
                identity_curve(),
                identity_curve(),
                identity_curve(),
                identity_curve(),
            ],
            hsl: [[0.0; 3]; 8],
        }
    }
}

struct Prep {
    gain: [f32; 3],
    has_gain: bool,
    tone: [f32; 4], // shadows, highlights, blacks, whites (-1..1)
    has_tone: bool,
    contrast_p: f32,
    luts: Option<[Vec<f32>; 4]>,
    sat: f32,
    vib: f32,
    hsl: Option<[[f32; 3]; 8]>,
}

#[inline]
fn smoothstep(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn luma(r: f32, g: f32, b: f32) -> f32 {
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

pub(crate) fn rgb_to_hsv(c: [f32; 3]) -> (f32, f32, f32) {
    let mx = c[0].max(c[1]).max(c[2]);
    let mn = c[0].min(c[1]).min(c[2]);
    let d = mx - mn;
    let s = if mx <= 1e-6 { 0.0 } else { d / mx };
    let h = if d <= 1e-6 {
        0.0
    } else if mx == c[0] {
        60.0 * ((c[1] - c[2]) / d).rem_euclid(6.0)
    } else if mx == c[1] {
        60.0 * ((c[2] - c[0]) / d + 2.0)
    } else {
        60.0 * ((c[0] - c[1]) / d + 4.0)
    };
    (h, s, mx)
}

pub(crate) fn hsv_to_rgb(h: f32, s: f32, v: f32) -> [f32; 3] {
    let h = h.rem_euclid(360.0) / 60.0;
    let i = h.floor();
    let f = h - i;
    let p = v * (1.0 - s);
    let q = v * (1.0 - s * f);
    let t = v * (1.0 - s * (1.0 - f));
    match i as i32 {
        0 => [v, t, p],
        1 => [q, v, p],
        2 => [p, v, t],
        3 => [p, q, v],
        4 => [t, p, v],
        _ => [v, p, q],
    }
}

/// Pure hue color, centered on gray: adds a color cast.
fn tint_rgb(hue: f32) -> [f32; 3] {
    hsv_to_rgb(hue, 1.0, 1.0).map(|v| v - 0.5)
}

/// Radius in pixels: fraction of the short side, at least 1.
fn radius(edge: f32, frac: f32) -> usize {
    ((edge * frac).round() as usize).max(1)
}

/// 1D moving average (repeated edges), O(n) using cumulative sums.
fn box1d(line: &[f32], r: usize, out: &mut [f32]) {
    let len = line.len();
    if len == 0 {
        return;
    }
    let win = 2 * r + 1;
    let mut p = Vec::with_capacity(len + 2 * r + 1);
    p.push(0f64);
    let mut acc = 0f64;
    for j in 0..len + 2 * r {
        let idx = (j as isize - r as isize).clamp(0, len as isize - 1) as usize;
        acc += line[idx] as f64;
        p.push(acc);
    }
    for i in 0..len {
        out[i] = ((p[i + win] - p[i]) / win as f64) as f32;
    }
}

/// Separable 2D box blur (rows then columns).
fn blur(src: &[f32], w: usize, h: usize, r: usize) -> Vec<f32> {
    let mut tmp = vec![0f32; w * h];
    tmp.par_chunks_mut(w)
        .zip(src.par_chunks(w))
        .for_each(|(dst, row)| box1d(row, r, dst));
    // columns: blurred one per task into a transposed buffer, then written back by rows
    let mut cols = vec![0f32; w * h];
    cols.par_chunks_mut(h).enumerate().for_each_init(
        || vec![0f32; h],
        |col, (x, dst)| {
            for (y, c) in col.iter_mut().enumerate() {
                *c = tmp[y * w + x];
            }
            box1d(col, r, dst);
        },
    );
    let mut out = tmp;
    out.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        for (x, v) in row.iter_mut().enumerate() {
            *v = cols[x * h + y];
        }
    });
    out
}

/// Deterministic per-block noise (same image = same grain).
fn grain_noise(bx: u32, by: u32) -> f32 {
    let mut h = bx.wrapping_mul(0x9E37_79B1) ^ by.wrapping_mul(0x85EB_CA77);
    h ^= h >> 15;
    h = h.wrapping_mul(0x2C1B_3C6D);
    h ^= h >> 12;
    h = h.wrapping_mul(0x297A_2D39);
    h ^= h >> 15;
    (h as f32 / u32::MAX as f32) - 0.5
}

impl Retouch {
    pub fn is_identity(&self) -> bool {
        *self == Retouch::default()
    }

    fn has_spatial(&self) -> bool {
        [
            self.clarity,
            self.texture,
            self.sharpness,
            self.luminance_nr,
            self.color_nr,
            self.grain,
            self.vignette,
        ]
        .iter()
        .any(|v| v.abs() > 1e-6)
    }

    fn prep(&self) -> Prep {
        // exposure (EV) and balance, applied in linear
        let t = self.temperature / 100.0;
        let ti = self.tint / 100.0;
        let ev = 2f32.powf(self.exposure);
        let gain = [
            ev * 2f32.powf(0.45 * t),
            ev * 2f32.powf(-0.25 * ti),
            ev * 2f32.powf(-0.45 * t),
        ];
        let has_gain = gain.iter().any(|g| (g - 1.0).abs() > 1e-6);

        let tone = [
            self.shadows / 100.0,
            self.highlights / 100.0,
            self.blacks / 100.0,
            self.whites / 100.0,
        ];
        let has_tone = tone.iter().any(|v| v.abs() > 1e-6);

        let c = self.contrast / 100.0;
        let contrast_p = if c >= 0.0 {
            1.0 + c * 1.2
        } else {
            1.0 / (1.0 + (-c) * 1.2)
        };

        let luts = if self.curves.iter().any(|p| *p != identity_curve()) {
            let build = |pts: &Vec<(f32, f32)>| {
                if pts.len() < 2 {
                    monotone_lut(&identity_curve(), LUT_N)
                } else {
                    monotone_lut(pts, LUT_N)
                }
            };
            Some([
                build(&self.curves[0]),
                build(&self.curves[1]),
                build(&self.curves[2]),
                build(&self.curves[3]),
            ])
        } else {
            None
        };

        let hsl = if self.hsl.iter().any(|b| b.iter().any(|v| v.abs() > 1e-6)) {
            Some(self.hsl)
        } else {
            None
        };

        Prep {
            gain,
            has_gain,
            tone,
            has_tone,
            contrast_p,
            luts,
            sat: self.saturation / 100.0,
            vib: self.vibrance / 100.0,
            hsl,
        }
    }

    /// Spatial pass: detail, noise, grain, vignette.
    fn apply_spatial(&self, img: &mut Image3) {
        let (w, h) = (img.w as usize, img.h as usize);
        let n = img.plane_len();
        if n == 0 {
            return;
        }
        let edge = w.min(h).max(1) as f32;
        let y: Vec<f32> = (0..n)
            .into_par_iter()
            .map(|i| luma(img.data[i], img.data[n + i], img.data[2 * n + i]))
            .collect();
        let mid = |v: f32| 1.0 - (2.0 * v.clamp(0.0, 1.0) - 1.0).abs();

        // detail on luminance, applied equally to the three channels
        let mut delta = vec![0f32; n];
        if self.clarity != 0.0 {
            let b = blur(&y, w, h, radius(edge, 0.04));
            let k = self.clarity / 100.0 * 0.8;
            delta
                .par_iter_mut()
                .enumerate()
                .for_each(|(i, d)| *d += k * (y[i] - b[i]) * mid(y[i]));
        }
        if self.texture != 0.0 {
            let b = blur(&y, w, h, radius(edge, 0.008));
            let k = self.texture / 100.0 * 0.8;
            delta
                .par_iter_mut()
                .enumerate()
                .for_each(|(i, d)| *d += k * (y[i] - b[i]));
        }
        if self.sharpness != 0.0 {
            let b = blur(&y, w, h, radius(edge, 0.0015 * self.sharp_radius));
            let k = self.sharpness / 150.0 * 1.2;
            delta
                .par_iter_mut()
                .enumerate()
                .for_each(|(i, d)| *d += k * (y[i] - b[i]));
        }

        // noise reduction: luminance (channel blur) and chrominance (blur of the difference from luminance)
        if self.luminance_nr != 0.0 || self.color_nr != 0.0 {
            let rnr = radius(edge, 0.004);
            let by = if self.color_nr != 0.0 {
                blur(&y, w, h, rnr)
            } else {
                Vec::new()
            };
            for k in 0..3 {
                let plane = &mut img.data[k * n..(k + 1) * n];
                let bk = blur(plane, w, h, rnr);
                plane.par_iter_mut().enumerate().for_each(|(i, v)| {
                    let mut c = *v;
                    if self.luminance_nr != 0.0 {
                        c += (bk[i] - c) * (self.luminance_nr / 100.0 * 0.6);
                    }
                    if self.color_nr != 0.0 {
                        let target = y[i] + (bk[i] - by[i]);
                        c += (target - c) * (self.color_nr / 100.0);
                    }
                    *v = c;
                });
            }
        }

        // grain, vignette: last step, per pixel
        let bs = (1.0 + self.grain_size / 50.0).round().max(1.0) as u32;
        let (cx, cy) = (((w.max(2) - 1) as f32) / 2.0, ((h.max(2) - 1) as f32) / 2.0);
        for k in 0..3 {
            let plane = &mut img.data[k * n..(k + 1) * n];
            plane.par_iter_mut().enumerate().for_each(|(i, v)| {
                let (x, yy) = (i % w, i / w);
                let mut c = *v + delta[i];
                if self.grain != 0.0 {
                    let nz = grain_noise(x as u32 / bs, yy as u32 / bs);
                    c += nz * self.grain / 100.0 * 0.12 * (0.5 + 0.5 * mid(y[i]));
                }
                if self.vignette != 0.0 {
                    let dx = (x as f32 - cx) / cx.max(1.0);
                    let dy = (yy as f32 - cy) / cy.max(1.0);
                    let r = (dx * dx + dy * dy).sqrt() / std::f32::consts::SQRT_2;
                    c *= 1.0 + self.vignette / 100.0 * 0.6 * smoothstep(0.35, 1.0, r);
                }
                *v = c.clamp(0.0, 1.0);
            });
        }
    }

    fn pixel(&self, p: &Prep, mut c: [f32; 3]) -> [f32; 3] {
        // 1. exposure + white balance in linear
        if p.has_gain {
            for k in 0..3 {
                c[k] = (c[k].clamp(0.0, 1.0).powf(2.2) * p.gain[k])
                    .max(0.0)
                    .powf(1.0 / 2.2)
                    .min(1.0);
            }
        }

        // 2. shadows / highlights / blacks / whites, by luminance zone
        if p.has_tone {
            let y = luma(c[0], c[1], c[2]);
            let w_s = 1.0 - smoothstep(0.0, 0.6, y);
            let w_h = smoothstep(0.4, 1.0, y);
            let w_b = 1.0 - smoothstep(0.0, 0.3, y);
            let w_w = smoothstep(0.7, 1.0, y);
            let delta = 0.28 * p.tone[0] * w_s
                + 0.28 * p.tone[1] * w_h
                + 0.18 * p.tone[2] * w_b
                + 0.18 * p.tone[3] * w_w;
            if y > 0.004 {
                let ratio = ((y + delta).clamp(0.0, 1.0) / y).clamp(0.0, 8.0);
                for v in c.iter_mut() {
                    *v = (*v * ratio).clamp(0.0, 1.0);
                }
            } else {
                for v in c.iter_mut() {
                    *v = (*v + delta).clamp(0.0, 1.0);
                }
            }
        }

        // 2b. tone zones (shadows, darks, lights, highlights)
        if self.parametric.iter().any(|v| v.abs() > 1e-6) {
            let y = luma(c[0], c[1], c[2]);
            let s = self
                .parametric_splits
                .map(|v| (v / 100.0).clamp(0.01, 0.98));
            let (s1, s2, s3) = (s[0], s[1].max(s[0] + 0.01), s[2].max(s[1] + 0.01));
            let w_sh = 1.0 - smoothstep(0.0, s1, y);
            let w_dk = smoothstep(0.0, s1, y) * (1.0 - smoothstep(s1, s2, y));
            let w_lt = smoothstep(s2, s3, y) * (1.0 - smoothstep(s3, 1.0, y));
            let w_hl = smoothstep(s3, 1.0, y);
            let d = (self.parametric[0] * w_sh
                + self.parametric[1] * w_dk
                + self.parametric[2] * w_lt
                + self.parametric[3] * w_hl)
                / 100.0
                * 0.3;
            for v in c.iter_mut() {
                *v += d;
            }
        }

        // 3. contrast: S-curve around 0.5 (0 and 1 stay fixed)
        if (p.contrast_p - 1.0).abs() > 1e-6 {
            for v in c.iter_mut() {
                let x = v.clamp(0.0, 1.0);
                let a = x.powf(p.contrast_p);
                let b = (1.0 - x).powf(p.contrast_p);
                *v = if a + b > 0.0 { a / (a + b) } else { x };
            }
        }

        // 4. curves: RGB then per channel
        if let Some(luts) = &p.luts {
            let idx = |v: f32| (v.clamp(0.0, 1.0) * (LUT_N - 1) as f32).round() as usize;
            for k in 0..3 {
                let m = luts[0][idx(c[k])];
                c[k] = luts[k + 1][idx(m)];
            }
        }

        // 4b. dehaze: stretches contrast around mid gray
        if self.dehaze != 0.0 {
            let f = 1.0 + self.dehaze / 100.0 * 0.6;
            for v in c.iter_mut() {
                *v = 0.5 + (*v - 0.5) * f;
            }
        }

        // 5. vibrance (mostly dull tones) + saturation
        if p.sat.abs() > 1e-6 || p.vib.abs() > 1e-6 {
            let y = luma(c[0], c[1], c[2]);
            let mx = c[0].max(c[1]).max(c[2]);
            let mn = c[0].min(c[1]).min(c[2]);
            let psat = if mx > 1e-4 { (mx - mn) / mx } else { 0.0 };
            let amount = (1.0 + p.sat + p.vib * (1.0 - psat)).max(0.0);
            for v in c.iter_mut() {
                *v = (y + (*v - y) * amount).clamp(0.0, 1.0);
            }
        }

        // 5b. split toning: tint of shadows and highlights
        let yy = luma(c[0], c[1], c[2]);
        let ws = 1.0 - smoothstep(0.0, 0.5, yy);
        let wh = smoothstep(0.5, 1.0, yy);
        let bal = self.split_balance / 200.0;
        if self.split_shadow_sat != 0.0 {
            let t = tint_rgb(self.split_shadow_hue);
            let a = self.split_shadow_sat / 100.0 * 0.25 * ws * (1.0 - bal);
            for k in 0..3 {
                c[k] += a * t[k];
            }
        }
        if self.split_high_sat != 0.0 {
            let t = tint_rgb(self.split_high_hue);
            let a = self.split_high_sat / 100.0 * 0.25 * wh * (1.0 + bal);
            for k in 0..3 {
                c[k] += a * t[k];
            }
        }
        if self.shadow_tint != 0.0 {
            c[1] += self.shadow_tint / 100.0 * 0.08 * ws;
        }

        // 5c. color grading: global, midtones, shadows, highlights
        if self.grade.iter().any(|z| z.iter().any(|v| v.abs() > 1e-6)) {
            let wm = 1.0 - (2.0 * yy - 1.0).abs();
            for (zi, wz) in [(0usize, 1.0f32), (1, wm), (2, ws), (3, wh)] {
                let g = self.grade[zi];
                if g[1] != 0.0 {
                    let t = tint_rgb(g[0]);
                    let a = g[1] / 100.0 * 0.25 * wz;
                    for k in 0..3 {
                        c[k] += a * t[k];
                    }
                }
                if g[2] != 0.0 {
                    let f = 1.0 + g[2] / 100.0 * 0.4 * wz;
                    for v in c.iter_mut() {
                        *v *= f;
                    }
                }
            }
        }

        // 6. HSL per color band
        if let Some(hsl) = &p.hsl {
            let (h, s, v) = rgb_to_hsv(c);
            let (mut dh, mut ds, mut dl, mut wsum) = (0f32, 0f32, 0f32, 0f32);
            for b in 0..8 {
                let d = (h - BAND_HUE[b]).abs();
                let d = d.min(360.0 - d);
                let w = (1.0 - d / 45.0).max(0.0);
                if w > 0.0 {
                    dh += w * hsl[b][0];
                    ds += w * hsl[b][1];
                    dl += w * hsl[b][2];
                    wsum += w;
                }
            }
            if wsum > 0.0 {
                let norm = 1.0 / wsum.max(1.0);
                let colorful = smoothstep(0.0, 0.15, s); // grays do not move
                let h2 = h + dh * norm * 0.30 * colorful;
                let s2 = (s * (1.0 + ds * norm / 100.0)).clamp(0.0, 1.0);
                let v2 = (v * (1.0 + dl * norm / 100.0 * 0.5 * colorful)).clamp(0.0, 1.0);
                c = hsv_to_rgb(h2, s2, v2);
            }
        }

        // 6b. calibration: shift of the red, green, blue primaries
        if self
            .calib
            .iter()
            .any(|p| p[0].abs() > 1e-6 || p[1].abs() > 1e-6)
        {
            let (h, s, v) = rgb_to_hsv(c);
            if s > 1e-4 {
                let (mut dh, mut sm) = (0f32, 0f32);
                for (i, base) in [0.0f32, 120.0, 240.0].iter().enumerate() {
                    let d = (h - base).abs();
                    let d = d.min(360.0 - d);
                    let w = (1.0 - d / 60.0).max(0.0);
                    dh += w * self.calib[i][0];
                    sm += w * self.calib[i][1];
                }
                c = hsv_to_rgb(h + dh * 0.3, (s * (1.0 + sm / 100.0)).clamp(0.0, 1.0), v);
            }
        }
        c.map(|v| v.clamp(0.0, 1.0))
    }

    /// Applies the retouch (gamma 2.2 encoded image as input and output).
    pub fn apply(&self, img: &mut Image3) {
        if self.is_identity() {
            return;
        }
        if self.has_spatial() {
            self.apply_spatial(img);
        }
        let n = img.plane_len();
        let prep = self.prep();
        let (rp, rest) = img.data.split_at_mut(n);
        let (gp, bp) = rest.split_at_mut(n);
        rp.par_iter_mut()
            .zip(gp.par_iter_mut())
            .zip(bp.par_iter_mut())
            .for_each(|((r, g), b)| {
                let o = self.pixel(&prep, [*r, *g, *b]);
                *r = o[0];
                *g = o[1];
                *b = o[2];
            });
    }
}

/// Pipeline stage: retouch of the encoded positive.
pub struct RetouchApply {
    pub settings: Retouch,
}

impl Stage for RetouchApply {
    fn name(&self) -> &'static str {
        "retouch"
    }

    fn run(&self, img: &mut Image3) {
        self.settings.apply(img);
    }
}

// ---------------------------------------------------------------------------
// Lightroom preset import (.xmp, .lrtemplate)
// ---------------------------------------------------------------------------

const CURVE_KEYS: [&str; 4] = [
    "ToneCurvePV2012",
    "ToneCurvePV2012Red",
    "ToneCurvePV2012Green",
    "ToneCurvePV2012Blue",
];

/// Lightroom settings that are recognized but not reproduced by the engine.
const UNSUPPORTED: [(&str, &str); 4] = [
    ("LensProfileEnable", "lens profile"),
    ("AutoLateralCA", "chromatic aberration"),
    ("DefringePurpleAmount", "chromatic aberration"),
    ("DefringeGreenAmount", "chromatic aberration"),
];

#[derive(Debug, Clone)]
pub struct ParsedPreset {
    pub name: Option<String>,
    pub retouch: Retouch,
    /// Features present in the preset but ignored.
    pub ignored: Vec<&'static str>,
}

fn parse_number(s: &str) -> Option<f32> {
    s.trim()
        .trim_start_matches('+')
        .parse::<f32>()
        .ok()
        .filter(|v| v.is_finite())
}

fn parse_pairs(nums: &[f32]) -> Vec<(f32, f32)> {
    let mut pts: Vec<(f32, f32)> = nums
        .chunks_exact(2)
        .map(|p| {
            (
                (p[0] / 255.0).clamp(0.0, 1.0),
                (p[1] / 255.0).clamp(0.0, 1.0),
            )
        })
        .collect();
    pts.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    pts.dedup_by(|a, b| (a.0 - b.0).abs() < 1e-4);
    pts
}

type Parsed = (
    HashMap<String, f32>,
    HashMap<String, Vec<(f32, f32)>>,
    Option<String>,
);

/// Largest preset accepted. Real Lightroom presets are a few tens of KB.
pub const MAX_PRESET_BYTES: usize = 1 << 20;

/// A value is never longer than this; bounding the search keeps parsing linear
/// even on a crafted file with no closing quote or tag.
const MAX_VALUE_LEN: usize = 64;

/// Byte position of the ASCII `stop` within the first `MAX_VALUE_LEN` bytes of `s`.
fn find_near(s: &str, stop: u8) -> Option<usize> {
    s.as_bytes()
        .iter()
        .take(MAX_VALUE_LEN)
        .position(|&b| b == stop)
}

fn parse_xmp(text: &str) -> Parsed {
    let mut scalars = HashMap::new();
    let mut curves = HashMap::new();

    // attributes crs:Key="value" and elements <crs:Key>value</crs:Key>
    let mut rest = text;
    while let Some(pos) = rest.find("crs:") {
        let after = &rest[pos + 4..];
        let key_len = after
            .find(|c: char| !(c.is_alphanumeric() || c == '_'))
            .unwrap_or(after.len());
        let key = &after[..key_len];
        let tail = after[key_len..].trim_start();
        if let Some(t) = tail.strip_prefix('=') {
            let t = t.trim_start();
            if let Some(q) = t.chars().next().filter(|c| *c == '"' || *c == '\'') {
                if let Some(end) = find_near(&t[1..], q as u8) {
                    if let Some(v) = parse_number(&t[1..1 + end]) {
                        scalars.insert(key.to_string(), v);
                    }
                }
            }
        } else if let Some(t) = tail.strip_prefix('>') {
            if let Some(end) = find_near(t, b'<') {
                if let Some(v) = parse_number(&t[..end]) {
                    scalars.insert(key.to_string(), v);
                }
            }
        }
        rest = &after[key_len..];
    }

    // curves: <crs:ToneCurvePV2012><rdf:Seq><rdf:li>x, y</rdf:li>…
    for key in CURVE_KEYS {
        let open = format!("<crs:{key}>");
        let close = format!("</crs:{key}>");
        if let Some(s) = text.find(&open) {
            let body_start = s + open.len();
            if let Some(e) = text[body_start..].find(&close) {
                let mut body = &text[body_start..body_start + e];
                let mut nums = Vec::new();
                while let Some(a) = body.find("<rdf:li>") {
                    let after = &body[a + 8..];
                    let Some(b) = after.find("</rdf:li>") else {
                        break;
                    };
                    nums.extend(after[..b].split(',').filter_map(parse_number));
                    body = &after[b + 9..];
                }
                let pts = parse_pairs(&nums);
                if pts.len() >= 2 {
                    curves.insert(key.to_string(), pts);
                }
            }
        }
    }

    let name = text.find("<crs:Name>").and_then(|s| {
        let seg = &text[s..];
        let end = seg.find("</crs:Name>")?;
        let li = seg[..end].find("<rdf:li")?;
        let gt = seg[li..end].find('>')? + li + 1;
        let lt = seg[gt..end].find('<').map(|i| gt + i).unwrap_or(end);
        let n = xml_unescape(seg[gt..lt].trim());
        (!n.is_empty()).then_some(n)
    });
    (scalars, curves, name)
}

fn parse_lrtemplate(text: &str) -> Parsed {
    let mut scalars = HashMap::new();
    let mut curves = HashMap::new();
    let mut name = None;
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        let line = line.trim();
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let (key, value) = (key.trim(), value.trim().trim_end_matches(',').trim());
        if key == "title" {
            name = Some(value.trim_matches('"').to_string());
        } else if CURVE_KEYS.contains(&key) && value.starts_with('{') {
            let mut buf = value.to_string();
            let mut closed = buf.contains('}');
            while !closed {
                match lines.next() {
                    Some(l) => {
                        closed = l.contains('}');
                        buf.push_str(l);
                    }
                    None => break,
                }
            }
            let nums: Vec<f32> = buf
                .split(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-' || c == '+'))
                .filter_map(parse_number)
                .collect();
            let pts = parse_pairs(&nums);
            if pts.len() >= 2 {
                curves.insert(key.to_string(), pts);
            }
        } else if let Some(v) = parse_number(value) {
            scalars.insert(key.to_string(), v);
        }
    }
    (scalars, curves, name)
}

/// Reads the contents of a Lightroom preset (.xmp or .lrtemplate).
pub fn parse_preset(text: &str) -> Result<ParsedPreset, String> {
    if text.len() > MAX_PRESET_BYTES {
        return Err("File too large to be a Lightroom preset.".into());
    }
    let (scalars, curves, name) = if text.contains("crs:") {
        parse_xmp(text)
    } else {
        parse_lrtemplate(text)
    };
    let get = |k: &str| scalars.get(k).copied();

    let mut r = Retouch::default();
    let mut found = false;

    // white balance: Lightroom gives kelvins, scale them to the slider range
    if let Some(k) = get("Temperature") {
        r.temperature = if k > 1000.0 {
            ((k - 5500.0) / 40.0).clamp(-100.0, 100.0)
        } else {
            k.clamp(-100.0, 100.0)
        };
        found = true;
    }

    let mut set = |dst: &mut f32, key: &str, lo: f32, hi: f32| {
        if let Some(v) = get(key) {
            *dst = v.clamp(lo, hi);
            found = true;
        }
    };
    set(&mut r.exposure, "Exposure2012", -5.0, 5.0);
    set(&mut r.contrast, "Contrast2012", -100.0, 100.0);
    set(&mut r.highlights, "Highlights2012", -100.0, 100.0);
    set(&mut r.shadows, "Shadows2012", -100.0, 100.0);
    set(&mut r.whites, "Whites2012", -100.0, 100.0);
    set(&mut r.blacks, "Blacks2012", -100.0, 100.0);
    set(&mut r.tint, "Tint", -100.0, 100.0);
    set(&mut r.vibrance, "Vibrance", -100.0, 100.0);
    set(&mut r.saturation, "Saturation", -100.0, 100.0);
    set(&mut r.dehaze, "Dehaze", -100.0, 100.0);
    // detail
    set(&mut r.clarity, "Clarity2012", -100.0, 100.0);
    set(&mut r.texture, "Texture", -100.0, 100.0);
    set(&mut r.sharpness, "Sharpness", 0.0, 150.0);
    set(&mut r.sharp_radius, "SharpenRadius", 0.5, 3.0);
    set(&mut r.luminance_nr, "LuminanceSmoothing", 0.0, 100.0);
    set(&mut r.color_nr, "ColorNoiseReduction", 0.0, 100.0);
    // effects
    set(&mut r.grain, "GrainAmount", 0.0, 100.0);
    set(&mut r.grain_size, "GrainSize", 0.0, 100.0);
    set(&mut r.vignette, "PostCropVignetteAmount", -100.0, 100.0);
    // split toning
    set(&mut r.split_shadow_hue, "SplitToningShadowHue", 0.0, 360.0);
    set(
        &mut r.split_shadow_sat,
        "SplitToningShadowSaturation",
        0.0,
        100.0,
    );
    set(&mut r.split_high_hue, "SplitToningHighlightHue", 0.0, 360.0);
    set(
        &mut r.split_high_sat,
        "SplitToningHighlightSaturation",
        0.0,
        100.0,
    );
    set(&mut r.split_balance, "SplitToningBalance", -100.0, 100.0);
    set(&mut r.shadow_tint, "ShadowTint", -100.0, 100.0);
    // color grading
    for (zi, zone) in ["Global", "Midtone", "Shadow", "Highlight"]
        .iter()
        .enumerate()
    {
        set(
            &mut r.grade[zi][0],
            &format!("ColorGrade{zone}Hue"),
            0.0,
            360.0,
        );
        set(
            &mut r.grade[zi][1],
            &format!("ColorGrade{zone}Sat"),
            -100.0,
            100.0,
        );
        set(
            &mut r.grade[zi][2],
            &format!("ColorGrade{zone}Lum"),
            -100.0,
            100.0,
        );
    }
    // calibration
    for (ci, prim) in ["Red", "Green", "Blue"].iter().enumerate() {
        set(&mut r.calib[ci][0], &format!("{prim}Hue"), -100.0, 100.0);
        set(
            &mut r.calib[ci][1],
            &format!("{prim}Saturation"),
            -100.0,
            100.0,
        );
    }
    // tone zones
    set(&mut r.parametric[0], "ParametricShadows", -100.0, 100.0);
    set(&mut r.parametric[1], "ParametricDarks", -100.0, 100.0);
    set(&mut r.parametric[2], "ParametricLights", -100.0, 100.0);
    set(&mut r.parametric[3], "ParametricHighlights", -100.0, 100.0);
    set(
        &mut r.parametric_splits[0],
        "ParametricShadowSplit",
        0.0,
        100.0,
    );
    set(
        &mut r.parametric_splits[1],
        "ParametricMidtoneSplit",
        0.0,
        100.0,
    );
    set(
        &mut r.parametric_splits[2],
        "ParametricHighlightSplit",
        0.0,
        100.0,
    );
    // HSL
    for (b, band) in HSL_BANDS.iter().enumerate() {
        // band names are the Lightroom XMP key names
        let en = *band;
        set(
            &mut r.hsl[b][0],
            &format!("HueAdjustment{en}"),
            -100.0,
            100.0,
        );
        set(
            &mut r.hsl[b][1],
            &format!("SaturationAdjustment{en}"),
            -100.0,
            100.0,
        );
        set(
            &mut r.hsl[b][2],
            &format!("LuminanceAdjustment{en}"),
            -100.0,
            100.0,
        );
    }
    for (i, key) in CURVE_KEYS.iter().enumerate() {
        if let Some(pts) = curves.get(*key) {
            r.curves[i] = pts.clone();
            found = true;
        }
    }
    if !found {
        return Err("No recognized Lightroom settings in this file.".into());
    }

    let mut ignored: Vec<&'static str> = Vec::new();
    for (key, label) in UNSUPPORTED {
        if get(key).map_or(false, |v| v.abs() > 1e-6) && !ignored.contains(&label) {
            ignored.push(label);
        }
    }
    Ok(ParsedPreset {
        name,
        retouch: r,
        ignored,
    })
}

/// Lightroom keys and values of every scalar setting, in the units
/// `parse_preset` reads back. The temperature is written as the slider value
/// (Curve's -100..100), not in kelvins.
fn scalar_settings(r: &Retouch) -> Vec<(String, f32)> {
    let mut v: Vec<(String, f32)> = [
        ("Temperature", r.temperature),
        ("Exposure2012", r.exposure),
        ("Contrast2012", r.contrast),
        ("Highlights2012", r.highlights),
        ("Shadows2012", r.shadows),
        ("Whites2012", r.whites),
        ("Blacks2012", r.blacks),
        ("Tint", r.tint),
        ("Vibrance", r.vibrance),
        ("Saturation", r.saturation),
        ("Dehaze", r.dehaze),
        ("Clarity2012", r.clarity),
        ("Texture", r.texture),
        ("Sharpness", r.sharpness),
        ("SharpenRadius", r.sharp_radius),
        ("LuminanceSmoothing", r.luminance_nr),
        ("ColorNoiseReduction", r.color_nr),
        ("GrainAmount", r.grain),
        ("GrainSize", r.grain_size),
        ("PostCropVignetteAmount", r.vignette),
        ("SplitToningShadowHue", r.split_shadow_hue),
        ("SplitToningShadowSaturation", r.split_shadow_sat),
        ("SplitToningHighlightHue", r.split_high_hue),
        ("SplitToningHighlightSaturation", r.split_high_sat),
        ("SplitToningBalance", r.split_balance),
        ("ShadowTint", r.shadow_tint),
        ("ParametricShadows", r.parametric[0]),
        ("ParametricDarks", r.parametric[1]),
        ("ParametricLights", r.parametric[2]),
        ("ParametricHighlights", r.parametric[3]),
        ("ParametricShadowSplit", r.parametric_splits[0]),
        ("ParametricMidtoneSplit", r.parametric_splits[1]),
        ("ParametricHighlightSplit", r.parametric_splits[2]),
    ]
    .iter()
    .map(|(k, x)| (k.to_string(), *x))
    .collect();
    for (zi, zone) in ["Global", "Midtone", "Shadow", "Highlight"]
        .iter()
        .enumerate()
    {
        v.push((format!("ColorGrade{zone}Hue"), r.grade[zi][0]));
        v.push((format!("ColorGrade{zone}Sat"), r.grade[zi][1]));
        v.push((format!("ColorGrade{zone}Lum"), r.grade[zi][2]));
    }
    for (ci, prim) in ["Red", "Green", "Blue"].iter().enumerate() {
        v.push((format!("{prim}Hue"), r.calib[ci][0]));
        v.push((format!("{prim}Saturation"), r.calib[ci][1]));
    }
    for (b, band) in HSL_BANDS.iter().enumerate() {
        v.push((format!("HueAdjustment{band}"), r.hsl[b][0]));
        v.push((format!("SaturationAdjustment{band}"), r.hsl[b][1]));
        v.push((format!("LuminanceAdjustment{band}"), r.hsl[b][2]));
    }
    v
}

fn xml_unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Writes retouch settings as a Lightroom-style XMP preset that
/// `parse_preset` reads back to the same settings (the preset files Curve
/// saves). Lightroom itself would read the temperature as kelvins.
pub fn preset_to_xmp(r: &Retouch, name: &str) -> String {
    let mut out = String::from(
        "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\" x:xmptk=\"Curve\">\n \
         <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n  \
         <rdf:Description rdf:about=\"\"\n    \
         xmlns:crs=\"http://ns.adobe.com/camera-raw-settings/1.0/\"\n",
    );
    for (k, v) in scalar_settings(r) {
        out.push_str(&format!("    crs:{k}=\"{v}\"\n"));
    }
    out.push_str("   >\n");
    out.push_str(&format!(
        "   <crs:Name>\n    <rdf:Alt>\n     <rdf:li xml:lang=\"x-default\">{}</rdf:li>\n    </rdf:Alt>\n   </crs:Name>\n",
        xml_escape(name)
    ));
    for (i, key) in CURVE_KEYS.iter().enumerate() {
        out.push_str(&format!("   <crs:{key}>\n    <rdf:Seq>\n"));
        for (x, y) in &r.curves[i] {
            out.push_str(&format!(
                "     <rdf:li>{}, {}</rdf:li>\n",
                x * 255.0,
                y * 255.0
            ));
        }
        out.push_str(&format!("    </rdf:Seq>\n   </crs:{key}>\n"));
    }
    out.push_str("  </rdf:Description>\n </rdf:RDF>\n</x:xmpmeta>\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixel(r: &Retouch, c: [f32; 3]) -> [f32; 3] {
        let mut img = Image3::new(1, 1);
        img.data.copy_from_slice(&c);
        r.apply(&mut img);
        [img.data[0], img.data[1], img.data[2]]
    }

    /// Flat image (uniform gray) of size w×h, as an Image3.
    fn flat(w: u32, h: u32, v: f32) -> Image3 {
        let mut img = Image3::new(w, h);
        img.data.iter_mut().for_each(|x| *x = v);
        img
    }

    #[test]
    fn identity_leaves_pixels_untouched() {
        let r = Retouch::default();
        assert!(r.is_identity());
        assert_eq!(pixel(&r, [0.2, 0.5, 0.9]), [0.2, 0.5, 0.9]);
    }

    #[test]
    fn exposure_one_stop_doubles_linear_light() {
        let r = Retouch {
            exposure: 1.0,
            ..Default::default()
        };
        let out = pixel(&r, [0.4, 0.4, 0.4])[0];
        let expected = (0.4f32.powf(2.2) * 2.0).powf(1.0 / 2.2);
        assert!((out - expected).abs() < 1e-4, "{out} vs {expected}");
    }

    #[test]
    fn tone_sliders_act_on_their_zone() {
        let dark = [0.12; 3];
        let bright = [0.9; 3];
        let sh = Retouch {
            shadows: 80.0,
            ..Default::default()
        };
        assert!(pixel(&sh, dark)[0] > dark[0] + 0.02, "shadows +");
        assert!(
            (pixel(&sh, bright)[0] - bright[0]).abs() < 0.01,
            "shadows does not act on highlights"
        );
        let hl = Retouch {
            highlights: -80.0,
            ..Default::default()
        };
        assert!(pixel(&hl, bright)[0] < bright[0] - 0.02, "highlights -");
        assert!((pixel(&hl, dark)[0] - dark[0]).abs() < 0.01);
    }

    #[test]
    fn contrast_is_monotone_and_keeps_endpoints() {
        let r = Retouch {
            contrast: 60.0,
            ..Default::default()
        };
        let mut prev = -1.0;
        for k in 0..=20 {
            let v = pixel(&r, [k as f32 / 20.0; 3])[0];
            assert!(v >= prev - 1e-6);
            prev = v;
        }
        assert!(pixel(&r, [0.0; 3])[0] < 1e-6 && (pixel(&r, [1.0; 3])[0] - 1.0).abs() < 1e-6);
        assert!(pixel(&r, [0.25; 3])[0] < 0.25 && pixel(&r, [0.75; 3])[0] > 0.75);
    }

    #[test]
    fn curve_is_applied() {
        let mut r = Retouch::default();
        r.curves[0] = vec![(0.0, 0.0), (0.5, 0.7), (1.0, 1.0)];
        assert!((pixel(&r, [0.5; 3])[0] - 0.7).abs() < 0.01);
        // blue curve alone: affects neither red nor green
        let mut b = Retouch::default();
        b.curves[3] = vec![(0.0, 0.0), (0.5, 0.3), (1.0, 1.0)];
        let o = pixel(&b, [0.5; 3]);
        assert!(
            (o[0] - 0.5).abs() < 0.01 && (o[1] - 0.5).abs() < 0.01 && (o[2] - 0.3).abs() < 0.01
        );
    }

    #[test]
    fn color_sliders_keep_grays_neutral() {
        let r = Retouch {
            saturation: 60.0,
            vibrance: 60.0,
            hsl: {
                let mut h = [[0.0; 3]; 8];
                h[0] = [50.0, 50.0, 50.0];
                h[5] = [-50.0, 30.0, 20.0];
                h
            },
            ..Default::default()
        };
        let o = pixel(&r, [0.5; 3]);
        assert!(
            (o[0] - o[1]).abs() < 1e-4 && (o[1] - o[2]).abs() < 1e-4,
            "{o:?}"
        );
    }

    #[test]
    fn saturation_and_temperature_move_colors_the_right_way() {
        let c = [0.6, 0.4, 0.3];
        let sat = pixel(
            &Retouch {
                saturation: 50.0,
                ..Default::default()
            },
            c,
        );
        assert!(sat[0] - sat[2] > c[0] - c[2]);
        let warm = pixel(
            &Retouch {
                temperature: 50.0,
                ..Default::default()
            },
            [0.5; 3],
        );
        assert!(warm[0] > warm[2], "temperature + must warm: {warm:?}");
        let cool = pixel(
            &Retouch {
                temperature: -50.0,
                ..Default::default()
            },
            [0.5; 3],
        );
        assert!(cool[2] > cool[0]);
    }

    #[test]
    fn hsl_hue_shift_moves_only_the_targeted_band() {
        let mut hsl = [[0.0; 3]; 8];
        hsl[0][1] = -100.0; // red: desaturate
        let r = Retouch {
            hsl,
            ..Default::default()
        };
        let red = pixel(&r, [0.8, 0.2, 0.2]);
        assert!(
            red[0] - red[1] < 0.8 - 0.2 - 0.2,
            "red must desaturate: {red:?}"
        );
        let blue = pixel(&r, [0.2, 0.2, 0.8]);
        assert!((blue[2] - 0.8).abs() < 0.02, "blue does not move: {blue:?}");
    }

    #[test]
    fn flat_image_stays_flat_under_spatial_detail() {
        let r = Retouch {
            clarity: 60.0,
            texture: 40.0,
            sharpness: 50.0,
            luminance_nr: 30.0,
            ..Default::default()
        };
        let mut img = flat(40, 30, 0.4);
        r.apply(&mut img);
        let first = img.data[0];
        assert!(
            img.data.iter().all(|v| (v - first).abs() < 1e-5),
            "a flat image must not change"
        );
    }

    #[test]
    fn sharpness_increases_local_contrast_at_an_edge() {
        // sharp vertical edge: sharpness accentuates the gap on either side
        let (w, h) = (40u32, 10u32);
        let mut img = Image3::new(w, h);
        let n = img.plane_len();
        for i in 0..n {
            let v = if i % (w as usize) < 20 { 0.3 } else { 0.6 };
            img.data[i] = v;
            img.data[n + i] = v;
            img.data[2 * n + i] = v;
        }
        let before = (img.data[19], img.data[20]);
        Retouch {
            sharpness: 100.0,
            ..Default::default()
        }
        .apply(&mut img);
        let after = (img.data[19], img.data[20]);
        assert!(
            after.0 < before.0 && after.1 > before.1,
            "{before:?} -> {after:?}"
        );
    }

    #[test]
    fn vignette_darkens_the_corners_only() {
        let mut img = flat(51, 41, 0.5);
        Retouch {
            vignette: -80.0,
            ..Default::default()
        }
        .apply(&mut img);
        let centre = img.data[20 * 51 + 25];
        let corner = img.data[0];
        assert!(
            (centre - 0.5).abs() < 0.01,
            "the center stays intact: {centre}"
        );
        assert!(corner < 0.4, "the corner must darken: {corner}");
    }

    #[test]
    fn grain_is_deterministic() {
        let r = Retouch {
            grain: 60.0,
            ..Default::default()
        };
        let mut a = flat(30, 20, 0.5);
        let mut b = flat(30, 20, 0.5);
        r.apply(&mut a);
        r.apply(&mut b);
        assert_eq!(a.data, b.data);
        assert!(
            a.data.iter().any(|v| (v - 0.5).abs() > 1e-3),
            "the grain must be visible"
        );
    }

    #[test]
    fn split_toning_tints_only_the_targeted_tones() {
        // shadows tinted blue (hue 240), highlights untouched
        let r = Retouch {
            split_shadow_hue: 240.0,
            split_shadow_sat: 80.0,
            ..Default::default()
        };
        let dark = pixel(&r, [0.1; 3]);
        assert!(dark[2] > dark[0] + 0.01, "shadows: {dark:?}");
        let bright = pixel(&r, [0.95; 3]);
        assert!(
            (bright[2] - bright[0]).abs() < 0.01,
            "highlights: {bright:?}"
        );
    }

    #[test]
    fn calibration_only_moves_its_primary() {
        let r = Retouch {
            calib: [[0.0, 0.0], [0.0, 0.0], [0.0, -100.0]],
            ..Default::default()
        };
        let blue = pixel(&r, [0.2, 0.2, 0.8]);
        let blue_in = 0.8 - 0.2;
        assert!(
            blue[2] - blue[0] < blue_in - 0.1,
            "blue must desaturate: {blue:?}"
        );
        let red = pixel(&r, [0.8, 0.2, 0.2]);
        assert!((red[0] - 0.8).abs() < 0.02, "red does not move: {red:?}");
    }

    #[test]
    fn parametric_shadows_lift_only_dark_tones() {
        let r = Retouch {
            parametric: [60.0, 0.0, 0.0, 0.0],
            ..Default::default()
        };
        assert!(pixel(&r, [0.08; 3])[0] > 0.08 + 0.01);
        assert!((pixel(&r, [0.9; 3])[0] - 0.9).abs() < 0.01);
    }

    const XMP: &str = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF><rdf:Description
   crs:Exposure2012="+0.50" crs:Contrast2012="+20" crs:Highlights2012="-35"
   crs:Saturation="-10" crs:Vibrance="+15" crs:Clarity2012="+25" crs:GrainAmount="30"
   crs:HueAdjustmentOrange="-12" crs:SaturationAdjustmentPurple="+8" crs:LuminanceAdjustmentBlue="-20"
   crs:HasSettings="True">
   <crs:Name><rdf:Alt><rdf:li xml:lang="x-default">Warm Portra</rdf:li></rdf:Alt></crs:Name>
   <crs:ToneCurvePV2012><rdf:Seq><rdf:li>0, 0</rdf:li><rdf:li>128, 150</rdf:li><rdf:li>255, 255</rdf:li></rdf:Seq></crs:ToneCurvePV2012>
   <crs:ToneCurvePV2012Blue><rdf:Seq><rdf:li>0, 10</rdf:li><rdf:li>255, 245</rdf:li></rdf:Seq></crs:ToneCurvePV2012Blue>
   </rdf:Description></rdf:RDF></x:xmpmeta>"#;

    #[test]
    fn parses_an_xmp_preset() {
        let p = parse_preset(XMP).unwrap();
        assert_eq!(p.name.as_deref(), Some("Warm Portra"));
        let r = &p.retouch;
        assert_eq!(
            (
                r.exposure,
                r.contrast,
                r.highlights,
                r.saturation,
                r.vibrance
            ),
            (0.5, 20.0, -35.0, -10.0, 15.0)
        );
        assert_eq!(r.hsl[1][0], -12.0); // orange, hue
        assert_eq!(r.hsl[6][1], 8.0); // purple, saturation
        assert_eq!(r.hsl[5][2], -20.0); // blue, luminance
        assert_eq!((r.clarity, r.grain), (25.0, 30.0));
        assert_eq!(r.curves[0].len(), 3);
        assert!(
            (r.curves[0][1].0 - 128.0 / 255.0).abs() < 1e-5
                && (r.curves[0][1].1 - 150.0 / 255.0).abs() < 1e-5
        );
        assert_eq!(r.curves[3].len(), 2);
        assert_eq!(r.curves[1], identity_curve());
        assert!(p.ignored.is_empty(), "{:?}", p.ignored);
    }

    #[test]
    fn parses_detail_effects_and_zones_from_xmp() {
        let x = r#"<rdf:Description crs:Temperature="5614" crs:Tint="+17" crs:Sharpness="40" crs:SharpenRadius="+1.0"
          crs:ColorNoiseReduction="25" crs:GrainAmount="20" crs:GrainSize="25" crs:PostCropVignetteAmount="-30"
          crs:SplitToningShadowHue="50" crs:SplitToningShadowSaturation="5" crs:SplitToningHighlightHue="229"
          crs:ColorGradeMidtoneHue="120" crs:ColorGradeMidtoneSat="30" crs:ColorGradeShadowLum="-20"
          crs:RedHue="10" crs:BlueSaturation="-25" crs:ShadowTint="8"
          crs:ParametricShadows="-15" crs:ParametricLights="12" crs:ParametricShadowSplit="30"
          crs:LensProfileEnable="1"/>"#;
        let p = parse_preset(x).unwrap();
        let r = &p.retouch;
        assert!((r.temperature - (5614.0 - 5500.0) / 40.0).abs() < 1e-3);
        assert_eq!(
            (r.tint, r.sharpness, r.sharp_radius, r.color_nr),
            (17.0, 40.0, 1.0, 25.0)
        );
        assert_eq!((r.grain, r.grain_size, r.vignette), (20.0, 25.0, -30.0));
        assert_eq!(
            (r.split_shadow_hue, r.split_shadow_sat, r.split_high_hue),
            (50.0, 5.0, 229.0)
        );
        assert_eq!(
            (r.grade[1][0], r.grade[1][1], r.grade[2][2]),
            (120.0, 30.0, -20.0)
        );
        assert_eq!(
            (r.calib[0][0], r.calib[2][1], r.shadow_tint),
            (10.0, -25.0, 8.0)
        );
        assert_eq!(
            (r.parametric[0], r.parametric[2], r.parametric_splits[0]),
            (-15.0, 12.0, 30.0)
        );
        assert_eq!(p.ignored, vec!["lens profile"]);
    }

    #[test]
    fn parses_a_lrtemplate_preset() {
        let t = "s = {\n id = \"x\",\n title = \"Soft\",\n value = {\n  settings = {\n   Exposure2012 = 0.25,\n   Shadows2012 = 30,\n   ToneCurvePV2012 = {\n    0, 0,\n    64, 80,\n    255, 255,\n   },\n   Dehaze = 12,\n  },\n },\n}";
        let p = parse_preset(t).unwrap();
        assert_eq!(p.name.as_deref(), Some("Soft"));
        assert_eq!((p.retouch.exposure, p.retouch.shadows), (0.25, 30.0));
        assert_eq!(p.retouch.curves[0].len(), 3);
        assert_eq!(p.retouch.dehaze, 12.0);
        assert!(p.ignored.is_empty());
    }

    #[test]
    fn rejects_files_without_settings() {
        assert!(parse_preset("hello world").is_err());
    }

    #[test]
    fn crafted_preset_parses_in_linear_time() {
        // no closing '<' or quote anywhere: used to be quadratic
        let elems = "crs:A>".repeat(150_000);
        let attrs = "crs:A=\"".repeat(110_000);
        let t = std::time::Instant::now();
        let _ = parse_preset(&elems);
        let _ = parse_preset(&attrs);
        assert!(t.elapsed().as_secs_f32() < 1.0, "{:?}", t.elapsed());
        assert!(parse_preset(&"x".repeat(MAX_PRESET_BYTES + 1)).is_err());
    }

    /// A saved preset reads back to the same settings and name.
    #[test]
    fn saved_preset_reads_back() {
        let mut r = Retouch {
            exposure: 0.35,
            contrast: -12.0,
            temperature: 18.0,
            sharp_radius: 1.4,
            grain: 22.0,
            split_shadow_hue: 210.0,
            ..Default::default()
        };
        r.grade[2] = [200.0, 15.0, -5.0];
        r.calib[1] = [-4.0, 9.0];
        r.hsl[3] = [5.0, -20.0, 10.0];
        r.parametric[1] = -8.0;
        r.curves[0] = vec![(0.0, 0.05), (0.5, 0.55), (1.0, 1.0)];
        r.curves[2] = vec![(0.0, 0.0), (0.25, 0.2), (1.0, 0.95)];
        let p = parse_preset(&preset_to_xmp(&r, "Mine & <yours>")).unwrap();
        assert_eq!(p.name.as_deref(), Some("Mine & <yours>"));
        let mut back = p.retouch.clone();
        for (a, b) in back.curves.iter().zip(&r.curves) {
            assert_eq!(a.len(), b.len());
            for (pa, pb) in a.iter().zip(b) {
                assert!((pa.0 - pb.0).abs() < 1e-5 && (pa.1 - pb.1).abs() < 1e-5);
            }
        }
        back.curves = r.curves.clone();
        assert_eq!(back, r);
        assert!(p.ignored.is_empty());
    }
}
