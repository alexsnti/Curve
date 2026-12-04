//! Spot healing (dust, hairs): a disc is filled with a neighboring
//! area of similar texture, blended smoothly into its outline.
//!
//! For each spot, the disc outline (24 samples) is compared with that of
//! several candidate areas around it; the closest one is kept, then its
//! pixels are copied over, correcting the mean tone difference. A gradient (sky)
//! is thus continued without a visible step.

use crate::image::Image3;

/// A spot to heal. `x`, `y`: position in the image (0..1); `r`: radius,
/// as a fraction of the image width.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spot {
    pub x: f32,
    pub y: f32,
    pub r: f32,
}

const RING_SAMPLES: usize = 24;

#[inline]
fn smoothstep(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Applies the corrections in order.
pub fn heal_spots(img: &mut Image3, spots: &[Spot]) {
    for s in spots {
        heal_one(img, *s);
    }
}

/// Outline samples (radius 1.3 r) around (px, py); `None` if any falls outside the image.
fn ring(img: &Image3, px: f32, py: f32, r: f32) -> Option<Vec<[f32; 3]>> {
    let (w, h) = (img.w as i64, img.h as i64);
    let n = img.plane_len();
    let mut out = Vec::with_capacity(RING_SAMPLES);
    for k in 0..RING_SAMPLES {
        let t = k as f32 / RING_SAMPLES as f32 * std::f32::consts::TAU;
        let x = (px + 1.3 * r * t.cos()).round() as i64;
        let y = (py + 1.3 * r * t.sin()).round() as i64;
        if x < 0 || y < 0 || x >= w || y >= h {
            return None;
        }
        let i = y as usize * w as usize + x as usize;
        out.push([img.data[i], img.data[n + i], img.data[2 * n + i]]);
    }
    Some(out)
}

fn mean(ring: &[[f32; 3]]) -> [f32; 3] {
    let mut m = [0f32; 3];
    for p in ring {
        for k in 0..3 {
            m[k] += p[k];
        }
    }
    m.map(|v| v / ring.len().max(1) as f32)
}

fn heal_one(img: &mut Image3, s: Spot) {
    let (w, h) = (img.w as i64, img.h as i64);
    if w < 8 || h < 8 {
        return;
    }
    let n = img.plane_len();
    let r = (s.r * w as f32).max(2.0);
    let cx = s.x.clamp(0.0, 1.0) * (w - 1) as f32;
    let cy = s.y.clamp(0.0, 1.0) * (h - 1) as f32;
    let Some(dst_ring) = ring(img, cx, cy, r) else {
        return;
    };
    let dst_mean = mean(&dst_ring);

    // best neighboring area: outline closest to that of the spot
    let mut best: Option<(f32, f32, f32, Vec<[f32; 3]>)> = None; // (score, x, y, outline)
    for &dist in &[2.6f32, 3.6, 5.0] {
        for k in 0..16 {
            let t = k as f32 / 16.0 * std::f32::consts::TAU;
            let (qx, qy) = (cx + dist * r * t.cos(), cy + dist * r * t.sin());
            let Some(c) = ring(img, qx, qy, r) else {
                continue;
            };
            let score: f32 = dst_ring
                .iter()
                .zip(c.iter())
                .map(|(a, b)| (0..3).map(|k| (a[k] - b[k]).powi(2)).sum::<f32>())
                .sum();
            if best.as_ref().map_or(true, |b| score < b.0) {
                best = Some((score, qx, qy, c));
            }
        }
    }
    let Some((_, qx, qy, donor_ring)) = best else {
        return;
    };
    let off = {
        let dm = mean(&donor_ring);
        [
            dst_mean[0] - dm[0],
            dst_mean[1] - dm[1],
            dst_mean[2] - dm[2],
        ]
    };
    let (dx, dy) = ((qx - cx).round() as i64, (qy - cy).round() as i64);

    let reach = (1.25 * r).ceil() as i64;
    for y in (cy as i64 - reach).max(0)..=(cy as i64 + reach).min(h - 1) {
        for x in (cx as i64 - reach).max(0)..=(cx as i64 + reach).min(w - 1) {
            let d = (((x as f32 - cx).powi(2)) + ((y as f32 - cy).powi(2))).sqrt();
            let alpha = 1.0 - smoothstep(0.8 * r, 1.2 * r, d);
            if alpha <= 0.0 {
                continue;
            }
            let (sx, sy) = (x + dx, y + dy);
            if sx < 0 || sy < 0 || sx >= w || sy >= h {
                continue;
            }
            let (di, si) = (
                y as usize * w as usize + x as usize,
                sy as usize * w as usize + sx as usize,
            );
            for k in 0..3 {
                let donor = img.data[k * n + si] + off[k];
                let cur = img.data[k * n + di];
                img.data[k * n + di] = (cur + (donor - cur) * alpha).clamp(0.0, 1.0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gradient(w: u32, h: u32) -> Image3 {
        let mut img = Image3::new(w, h);
        let n = img.plane_len();
        for y in 0..h as usize {
            for x in 0..w as usize {
                let v = 0.3 + 0.4 * x as f32 / (w - 1) as f32;
                for c in 0..3 {
                    img.data[c * n + y * w as usize + x] = v;
                }
            }
        }
        img
    }

    fn blob(img: &mut Image3, cx: usize, cy: usize, r: usize, v: f32) {
        let (w, n) = (img.w as usize, img.plane_len());
        for y in cy - r..=cy + r {
            for x in cx - r..=cx + r {
                if (x as i64 - cx as i64).pow(2) + (y as i64 - cy as i64).pow(2) <= (r * r) as i64 {
                    for c in 0..3 {
                        img.data[c * n + y * w + x] = v;
                    }
                }
            }
        }
    }

    #[test]
    fn heals_a_bright_speck_on_a_flat_area() {
        let mut img = gradient(200, 200);
        let n = img.plane_len();
        let expected = img.data[100 * 200 + 100];
        blob(&mut img, 100, 100, 3, 1.0);
        assert!(img.data[100 * 200 + 100] > 0.95);
        heal_spots(
            &mut img,
            &[Spot {
                x: 100.0 / 199.0,
                y: 100.0 / 199.0,
                r: 0.02,
            }],
        );
        let got = img.data[100 * 200 + 100];
        assert!((got - expected).abs() < 0.03, "{got} vs {expected}");
        assert!((img.data[n + 100 * 200 + 100] - expected).abs() < 0.03);
    }

    #[test]
    fn follows_a_gradient_without_a_step() {
        // horizontal gradient: the filled area keeps the local value (mean correction)
        let mut img = gradient(300, 120);
        let expected: Vec<f32> = (90..=110).map(|x| img.data[60 * 300 + x]).collect();
        blob(&mut img, 100, 60, 3, 0.0);
        heal_spots(
            &mut img,
            &[Spot {
                x: 100.0 / 299.0,
                y: 60.0 / 119.0,
                r: 0.012,
            }],
        );
        for (i, x) in (90..=110).enumerate() {
            let got = img.data[60 * 300 + x];
            assert!(
                (got - expected[i]).abs() < 0.04,
                "x={x}: {got} vs {}",
                expected[i]
            );
        }
    }

    #[test]
    fn leaves_the_rest_of_the_image_untouched() {
        let mut img = gradient(200, 200);
        blob(&mut img, 100, 100, 3, 1.0);
        let with_blob = img.data.clone();
        heal_spots(
            &mut img,
            &[Spot {
                x: 100.0 / 199.0,
                y: 100.0 / 199.0,
                r: 0.02,
            }],
        );
        // far from the spot (> 3 radii), nothing changed
        for y in 0..200usize {
            for x in 0..200usize {
                if (x as f32 - 100.0).hypot(y as f32 - 100.0) > 12.0 {
                    assert_eq!(img.data[y * 200 + x], with_blob[y * 200 + x]);
                }
            }
        }
    }

    #[test]
    fn spots_near_the_edge_are_skipped_safely() {
        let mut img = gradient(50, 50);
        let before = img.data.clone();
        heal_spots(
            &mut img,
            &[
                Spot {
                    x: 0.0,
                    y: 0.0,
                    r: 0.2,
                },
                Spot {
                    x: 1.0,
                    y: 1.0,
                    r: 0.5,
                },
            ],
        );
        assert_eq!(img.data.len(), before.len()); // no panic, image of the same size
    }
}
