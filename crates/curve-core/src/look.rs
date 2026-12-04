//! Hue-selective rendering stage: per color band, a hue shift and a saturation
//! gain, applied to the converted image. The bands are evaluated on sRGB-encoded
//! values (the perceptual domain), the stage converts from and to linear itself.
//!
//! This is a prototype. The default is the identity, and the values are chosen
//! by the user or by a look designed for Curve, never copied from another product.
//! Bands and their weighting are the ones of the Retouch tab (HSL).

use crate::image::Image3;
use crate::pipeline::Stage;
use crate::retouch::{hsv_to_rgb, rgb_to_hsv, BAND_HUE};
use rayon::prelude::*;

/// Hue shift in degrees, saturation gain (minus one), for each of the 8 bands.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HueLook {
    /// Hue shift per band, degrees (clamped to ±30).
    pub hue: [f32; 8],
    /// Saturation gain minus one per band (clamped to ±0.5).
    pub sat: [f32; 8],
    /// Contrast around mid-gray, on sRGB-encoded values (1.0 = none).
    pub contrast: f32,
    /// Gamma on sRGB-encoded values after the contrast (1.0 = none).
    pub gamma: f32,
    /// Hue shift applied to every color on top of the bands, degrees (±30).
    pub tint: f32,
    /// Saturation gain minus one applied to every color on top of the bands (±0.5).
    pub chroma: f32,
    /// Warmth in -1..1: red up and blue down when positive (white balance).
    pub warmth: f32,
    /// Green-magenta in -1..1: green down and red/blue up when positive.
    pub magenta: f32,
}

impl Default for HueLook {
    fn default() -> Self {
        HueLook {
            hue: [0.0; 8],
            sat: [0.0; 8],
            contrast: 1.0,
            gamma: 1.0,
            tint: 0.0,
            chroma: 0.0,
            warmth: 0.0,
            magenta: 0.0,
        }
    }
}

impl HueLook {
    pub fn is_identity(&self) -> bool {
        self.hue
            .iter()
            .chain(self.sat.iter())
            .all(|v| v.abs() < 1e-6)
            && (self.contrast - 1.0).abs() < 1e-6
            && (self.gamma - 1.0).abs() < 1e-6
            && self.tint.abs() < 1e-6
            && self.chroma.abs() < 1e-6
            && self.warmth.abs() < 1e-6
            && self.magenta.abs() < 1e-6
    }

    /// Applies the look to one linear RGB pixel (bands evaluated on sRGB-encoded values).
    pub fn apply_rgb(&self, c: [f32; 3]) -> [f32; 3] {
        let e = self.apply_encoded([enc(c[0]), enc(c[1]), enc(c[2])]);
        [dec(e[0]), dec(e[1]), dec(e[2])]
    }

    /// Applies the look to one sRGB-encoded pixel.
    pub fn apply_encoded(&self, c: [f32; 3]) -> [f32; 3] {
        let w = self.warmth.clamp(-1.0, 1.0) * 0.15;
        let m = self.magenta.clamp(-1.0, 1.0) * 0.10;
        let c = [
            c[0] * (1.0 + w + 0.5 * m),
            c[1] * (1.0 - m),
            c[2] * (1.0 - w + 0.5 * m),
        ]
        .map(|x| tone(x.clamp(0.0, 1.0), self.contrast, self.gamma));
        let (h, s, v) = rgb_to_hsv(c);
        // grays have no hue: they stay gray
        let colorful = smooth(0.0, 0.15, s);
        if colorful <= 0.0 {
            return c;
        }
        let (mut dh, mut ds, mut wsum) = (0f32, 0f32, 0f32);
        for b in 0..8 {
            let d = (h - BAND_HUE[b]).abs();
            let d = d.min(360.0 - d);
            let w = (1.0 - d / 45.0).max(0.0);
            if w > 0.0 {
                dh += w * self.hue[b].clamp(-30.0, 30.0);
                ds += w * self.sat[b].clamp(-0.5, 0.5);
                wsum += w;
            }
        }
        // overlapping bands are averaged, so two neighbours never add up
        let norm = if wsum > 0.0 { 1.0 / wsum.max(1.0) } else { 0.0 };
        let h2 = h + (dh * norm + self.tint.clamp(-30.0, 30.0)) * colorful;
        let s2 = (s * (1.0 + ds * norm + self.chroma.clamp(-0.5, 0.5))).clamp(0.0, 1.0);
        hsv_to_rgb(h2, s2, v)
    }
}

fn tone(x: f32, contrast: f32, gamma: f32) -> f32 {
    let y = (0.5 + contrast * (x.clamp(0.0, 1.0) - 0.5)).clamp(0.0, 1.0);
    y.powf(gamma)
}

fn enc(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    if x <= 0.0031308 {
        12.92 * x
    } else {
        1.055 * x.powf(1.0 / 2.4) - 0.055
    }
}

fn dec(x: f32) -> f32 {
    if x <= 0.04045 {
        x / 12.92
    } else {
        ((x + 0.055) / 1.055).powf(2.4)
    }
}

/// Starting points for the look, one per character. The values are Curve's own
/// fits of hue, saturation and gray response to reference renderings; only these
/// numbers are kept, rounded. Soft and Vivid have no tone change in the references.
pub const HUE_LOOKS: [(&str, HueLook); 4] = [
    (
        "Soft",
        HueLook {
            hue: [5.5, -3.5, 2.0, -10.0, 1.0, 9.0, -4.5, -5.0],
            sat: [0.03, -0.02, -0.11, -0.18, -0.40, -0.10, -0.01, -0.10],
            contrast: 1.0,
            gamma: 1.0,
            tint: 0.0,
            chroma: 0.0,
            warmth: 0.0,
            magenta: 0.0,
        },
    ),
    (
        "Vivid",
        HueLook {
            hue: [6.5, -7.0, 0.5, 7.0, -3.0, 16.0, 1.0, -2.5],
            sat: [0.13, -0.01, -0.03, 0.13, -0.24, -0.23, -0.02, -0.06],
            contrast: 1.0,
            gamma: 1.0,
            tint: 0.0,
            chroma: 0.0,
            warmth: 0.0,
            magenta: 0.0,
        },
    ),
    (
        "Warm",
        HueLook {
            hue: [11.0, 3.5, -7.5, -7.0, -7.0, -8.5, -12.5, 6.5],
            sat: [0.15, 0.28, 0.22, 0.12, 0.00, 0.07, -0.19, 0.03],
            contrast: 1.10,
            gamma: 1.18,
            tint: 0.0,
            chroma: 0.0,
            warmth: 0.0,
            magenta: 0.0,
        },
    ),
    (
        "Bright",
        HueLook {
            hue: [3.0, -6.0, 2.0, 8.5, 9.5, 2.5, 7.5, 7.0],
            sat: [-0.03, 0.16, 0.12, 0.30, -0.16, -0.08, 0.23, 0.27],
            contrast: 1.13,
            gamma: 0.93,
            tint: 0.0,
            chroma: 0.0,
            warmth: 0.0,
            magenta: 0.0,
        },
    ),
];

fn smooth(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Pipeline stage applying a `HueLook` to the whole image.
pub struct HueLookStage {
    pub look: HueLook,
}

impl Stage for HueLookStage {
    fn name(&self) -> &'static str {
        "hue-look"
    }

    fn run(&self, img: &mut Image3) {
        if self.look.is_identity() {
            return;
        }
        let n = img.plane_len();
        let (rp, rest) = img.data.split_at_mut(n);
        let (gp, bp) = rest.split_at_mut(n);
        rp.par_iter_mut()
            .zip(gp.par_iter_mut())
            .zip(bp.par_iter_mut())
            .for_each(|((r, g), b)| {
                let c = self.look.apply_rgb([r.max(0.0), g.max(0.0), b.max(0.0)]);
                *r = c[0];
                *g = c[1];
                *b = c[2];
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn px(c: [f32; 3], look: HueLook) -> [f32; 3] {
        look.apply_encoded(c)
    }

    #[test]
    fn identity_changes_nothing() {
        let c = [0.8, 0.4, 0.2];
        assert_eq!(px(c, HueLook::default()), c);
    }

    #[test]
    fn grays_stay_gray() {
        let mut look = HueLook::default();
        look.sat = [0.5; 8];
        look.hue = [30.0; 8];
        let g = px([0.5, 0.5, 0.5], look);
        assert!((g[0] - g[1]).abs() < 1e-5 && (g[1] - g[2]).abs() < 1e-5);
    }

    #[test]
    fn only_the_targeted_band_moves() {
        // red band (0°) desaturated; a blue pixel (240°) must not change
        let mut look = HueLook::default();
        look.sat[0] = -0.5;
        let blue = [0.2, 0.3, 0.8];
        let o = px(blue, look);
        assert!(
            o.iter().zip(blue.iter()).all(|(a, b)| (a - b).abs() < 1e-4),
            "{o:?}"
        );
        let red = px([0.8, 0.3, 0.3], look);
        assert!(red[0] - red[1] < 0.8 - 0.3);
    }

    #[test]
    fn saturation_gain_keeps_hue_and_value() {
        let mut look = HueLook::default();
        look.sat[5] = 0.3; // blue band
        let c = [0.3, 0.4, 0.8];
        let o = px(c, look);
        let (h0, _, v0) = rgb_to_hsv(c);
        let (h1, _, v1) = rgb_to_hsv(o);
        assert!((h0 - h1).abs() < 0.5 && (v0 - v1).abs() < 1e-4);
        assert!(rgb_to_hsv(o).1 > rgb_to_hsv(c).1);
    }

    #[test]
    fn stage_matches_pixel_function() {
        let mut look = HueLook::default();
        look.hue[3] = 12.0;
        look.sat[3] = -0.2;
        let mut img = Image3::new(2, 1);
        img.data.copy_from_slice(&[0.2, 0.6, 0.1, 0.4, 0.3, 0.2]);
        // planar layout: R plane, G plane, B plane; pixel 0 = (0.2, 0.1, 0.3), pixel 1 = (0.6, 0.4, 0.2)
        let p0 = look.apply_rgb([0.2, 0.1, 0.3]);
        let p1 = look.apply_rgb([0.6, 0.4, 0.2]);
        HueLookStage { look }.run(&mut img);
        assert!(
            (img.data[0] - p0[0]).abs() < 1e-6
                && (img.data[2] - p0[1]).abs() < 1e-6
                && (img.data[4] - p0[2]).abs() < 1e-6
        );
        assert!(
            (img.data[1] - p1[0]).abs() < 1e-6
                && (img.data[3] - p1[1]).abs() < 1e-6
                && (img.data[5] - p1[2]).abs() < 1e-6
        );
    }
}
