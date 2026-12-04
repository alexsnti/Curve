//! Color calibration: ColorChecker chart sampling, CIEDE2000 reporting and
//! film-profile fitting.
//!
//! Workflow: photograph a ColorChecker Classic on the film stock to calibrate,
//! scan it like a normal frame, then
//!
//! * `report`: sample the 24 patches of a POSITIVE (a Curve export, or any
//!   other converter's export) and compare them against the chart's nominal
//!   Lab values. This measures a full pipeline without touching its internals.
//! * `fit`: from the raw negative scan, run the conversion stages, sample the
//!   patches at the LUT-application point of the pipeline, then optimize the
//!   12 control-point y-values of a [`FilmProfile`] (Nelder-Mead) to minimize
//!   the mean CIEDE2000 against the nominal chart.
//!
//! Reference values: nominal sRGB/D65 coordinates of the ColorChecker Classic,
//! as published for the chart (BabelColor/Pascale averages). A physically
//! measured chart (spectrophotometer) can replace them later; charts age.

use crate::image::Image3;
use crate::pipeline::{monotone_lut, FilmProfile, LUT_LEN};
use crate::print::{lights_for_density, mat_vec, print_pixel, PaperModel, PrintSettings};

// ---------------------------------------------------------------------------
// Colorimetry: sRGB -> XYZ -> Lab (D65), CIEDE2000
// ---------------------------------------------------------------------------

/// Transfer curve of the file being measured. sRGB EOTF for standard exports,
/// pure gamma 2.2 for Curve's own output space (embedded profile).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trc {
    Srgb,
    Gamma22,
}

impl Trc {
    /// Encoded 0..1 -> linear 0..1.
    pub fn decode(self, v: f32) -> f32 {
        let v = v.clamp(0.0, 1.0);
        match self {
            Trc::Srgb => {
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            }
            Trc::Gamma22 => v.powf(2.2),
        }
    }
}

pub fn srgb_to_linear(v: f32, trc: Trc) -> f32 {
    trc.decode(v)
}

/// Linear sRGB (D65) -> CIE XYZ (Y = 1 scale).
pub fn rgb_to_xyz(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    (
        0.412_456_4 * r + 0.357_576_1 * g + 0.180_437_5 * b,
        0.212_672_9 * r + 0.715_152_2 * g + 0.072_175_0 * b,
        0.019_333_9 * r + 0.119_192_0 * g + 0.950_304_1 * b,
    )
}

/// D65 reference white.
const XN: f32 = 0.950_47;
const YN: f32 = 1.0;
const ZN: f32 = 1.088_83;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Lab {
    pub l: f32,
    pub a: f32,
    pub b: f32,
}

pub fn xyz_to_lab(x: f32, y: f32, z: f32) -> Lab {
    // CIE L*a*b*, delta = 6/29
    fn f(t: f32) -> f32 {
        let d = 6.0f32 / 29.0;
        if t > d * d * d {
            t.cbrt()
        } else {
            t / (3.0 * d * d) + 4.0 / 29.0
        }
    }
    let (fx, fy, fz) = (f(x / XN), f(y / YN), f(z / ZN));
    Lab {
        l: 116.0 * fy - 16.0,
        a: 500.0 * (fx - fy),
        b: 200.0 * (fy - fz),
    }
}

pub fn rgb_to_lab(r: f32, g: f32, b: f32, trc: Trc) -> Lab {
    let (x, y, z) = rgb_to_xyz(
        srgb_to_linear(r, trc),
        srgb_to_linear(g, trc),
        srgb_to_linear(b, trc),
    );
    xyz_to_lab(x, y, z)
}

/// CIE LCh (cylindrical Lab): chroma and hue angle in radians 0..2PI.
fn lch(lab: Lab) -> (f32, f32, f32) {
    let c = (lab.a * lab.a + lab.b * lab.b).sqrt();
    let mut h = lab.b.atan2(lab.a);
    if h < 0.0 {
        h += 2.0 * std::f32::consts::PI;
    }
    (lab.l, c, h)
}

/// CIEDE2000 color difference, kL = kC = kH = 1.
pub fn delta_e_2000(p: Lab, q: Lab) -> f32 {
    let deg = 180.0f32 / std::f32::consts::PI;
    let rad = std::f32::consts::PI / 180.0;

    let c1 = (p.a * p.a + p.b * p.b).sqrt();
    let c2 = (q.a * q.a + q.b * q.b).sqrt();
    let c_bar = (c1 + c2) / 2.0;
    let c_bar7 = c_bar.powi(7);
    let g = 0.5 * (1.0 - (c_bar7 / (c_bar7 + 25f32.powi(7))).sqrt());

    let a1p = p.a * (1.0 + g);
    let a2p = q.a * (1.0 + g);
    let c1p = (a1p * a1p + p.b * p.b).sqrt();
    let c2p = (a2p * a2p + q.b * q.b).sqrt();
    let h1p = p.b.atan2(a1p).rem_euclid(2.0 * std::f32::consts::PI);
    let h2p = q.b.atan2(a2p).rem_euclid(2.0 * std::f32::consts::PI);

    let dlp = q.l - p.l;
    let dcp = c2p - c1p;
    let dhp = if c1p * c2p == 0.0 {
        0.0
    } else if (h2p - h1p).abs() <= std::f32::consts::PI {
        h2p - h1p
    } else if h2p - h1p > std::f32::consts::PI {
        h2p - h1p - 2.0 * std::f32::consts::PI
    } else {
        h2p - h1p + 2.0 * std::f32::consts::PI
    };
    let dhp_cap = 2.0 * (c1p * c2p).sqrt() * (dhp / 2.0).sin();

    let l_bar = (p.l + q.l) / 2.0;
    let c_bar_p = (c1p + c2p) / 2.0;
    let h_bar = if c1p * c2p == 0.0 {
        h1p + h2p
    } else if (h1p - h2p).abs() <= std::f32::consts::PI {
        (h1p + h2p) / 2.0
    } else if h1p + h2p < 2.0 * std::f32::consts::PI {
        (h1p + h2p + 2.0 * std::f32::consts::PI) / 2.0
    } else {
        (h1p + h2p - 2.0 * std::f32::consts::PI) / 2.0
    };

    let t = 1.0 - 0.17 * (h_bar - 30.0 * rad).cos()
        + 0.24 * (2.0 * h_bar).cos()
        + 0.32 * (3.0 * h_bar + 6.0 * rad).cos()
        - 0.20 * (4.0 * h_bar - 63.0 * rad).cos();

    let l_bar_minus_50_sq = (l_bar - 50.0) * (l_bar - 50.0);
    let sl = 1.0 + 0.015 * l_bar_minus_50_sq / (20.0 + l_bar_minus_50_sq).sqrt();
    let sc = 1.0 + 0.045 * c_bar_p;
    let sh = 1.0 + 0.015 * c_bar_p * t;

    let h_bar_deg = h_bar * deg;
    let dtheta = 30.0 * rad * (-((h_bar_deg - 275.0) / 25.0).powi(2)).exp();
    let c_bar_p7 = c_bar_p.powi(7);
    let rc = 2.0 * (c_bar_p7 / (c_bar_p7 + 25f32.powi(7))).sqrt();
    let rt = -(2.0 * dtheta).sin() * rc;

    let dl = dlp / sl;
    let dc = dcp / sc;
    let dh = dhp_cap / sh;
    (dl * dl + dc * dc + dh * dh + rt * dc * dh).max(0.0).sqrt()
}

// ---------------------------------------------------------------------------
// ColorChecker Classic 24: nominal sRGB (D65) reference values, 0..255
// ---------------------------------------------------------------------------

pub struct CcPatch {
    pub name: &'static str,
    pub srgb: [u8; 3],
}

/// Row-major (A row first): positions 0..=23, 6 columns x 4 rows.
pub const CC24: [CcPatch; 24] = [
    CcPatch {
        name: "dark skin",
        srgb: [115, 82, 68],
    },
    CcPatch {
        name: "light skin",
        srgb: [194, 150, 130],
    },
    CcPatch {
        name: "blue sky",
        srgb: [98, 122, 157],
    },
    CcPatch {
        name: "foliage",
        srgb: [87, 108, 67],
    },
    CcPatch {
        name: "blue flower",
        srgb: [133, 128, 177],
    },
    CcPatch {
        name: "bluish green",
        srgb: [103, 189, 170],
    },
    CcPatch {
        name: "orange",
        srgb: [214, 126, 44],
    },
    CcPatch {
        name: "purplish blue",
        srgb: [80, 91, 166],
    },
    CcPatch {
        name: "moderate red",
        srgb: [193, 90, 99],
    },
    CcPatch {
        name: "purple",
        srgb: [94, 60, 108],
    },
    CcPatch {
        name: "yellow green",
        srgb: [157, 188, 64],
    },
    CcPatch {
        name: "orange yellow",
        srgb: [224, 163, 46],
    },
    CcPatch {
        name: "blue",
        srgb: [56, 61, 150],
    },
    CcPatch {
        name: "green",
        srgb: [70, 148, 73],
    },
    CcPatch {
        name: "red",
        srgb: [175, 54, 60],
    },
    CcPatch {
        name: "yellow",
        srgb: [231, 199, 31],
    },
    CcPatch {
        name: "magenta",
        srgb: [187, 86, 149],
    },
    CcPatch {
        name: "cyan",
        srgb: [8, 133, 161],
    },
    CcPatch {
        name: "white 9.5",
        srgb: [243, 243, 242],
    },
    CcPatch {
        name: "neutral 8",
        srgb: [200, 200, 200],
    },
    CcPatch {
        name: "neutral 6.5",
        srgb: [160, 160, 160],
    },
    CcPatch {
        name: "neutral 5",
        srgb: [122, 122, 122],
    },
    CcPatch {
        name: "neutral 3.5",
        srgb: [85, 85, 85],
    },
    CcPatch {
        name: "black 2",
        srgb: [52, 52, 52],
    },
];

/// Reference Lab values (computed once from the nominal sRGB).
pub fn cc24_lab() -> [Lab; 24] {
    let mut out = [Lab {
        l: 0.0,
        a: 0.0,
        b: 0.0,
    }; 24];
    for (i, p) in CC24.iter().enumerate() {
        out[i] = rgb_to_lab(
            p.srgb[0] as f32 / 255.0,
            p.srgb[1] as f32 / 255.0,
            p.srgb[2] as f32 / 255.0,
            Trc::Srgb,
        );
    }
    out
}

// ---------------------------------------------------------------------------
// Chart sampling
// ---------------------------------------------------------------------------

/// Centers of the four corner patches, in pixels, origin top-left:
/// tl = A1 (dark skin), tr = A6 (bluish green), br = D6 (black), bl = D1 (white).
#[derive(Debug, Clone, Copy)]
pub struct Corners {
    pub tl: (f32, f32),
    pub tr: (f32, f32),
    pub br: (f32, f32),
    pub bl: (f32, f32),
}

/// Bilinear center of patch (col 0..5, row 0..3) in the chart quad.
/// Exact for affine transforms; perspective of a flat scan is negligible.
pub fn patch_center(corners: &Corners, col: usize, row: usize) -> (f32, f32) {
    let s = col as f32 / 5.0;
    let t = row as f32 / 3.0;
    let lerp =
        |a: (f32, f32), b: (f32, f32), u: f32| (a.0 + (b.0 - a.0) * u, a.1 + (b.1 - a.1) * u);
    let top = lerp(corners.tl, corners.tr, s);
    let bot = lerp(corners.bl, corners.br, s);
    lerp(top, bot, t)
}

/// Sampling radius: a fraction of the smallest inter-patch spacing.
pub fn sample_radius(corners: &Corners, frac: f32) -> f32 {
    let dist = |a: (f32, f32), b: (f32, f32)| ((b.0 - a.0).powi(2) + (b.1 - a.1).powi(2)).sqrt();
    let spacing_x = dist(corners.tl, corners.tr) / 5.0;
    let spacing_y = dist(corners.tl, corners.bl) / 3.0;
    (spacing_x.min(spacing_y) * frac).max(2.0)
}

/// Median RGB of the disc around each patch center. Robust to dust,
/// scratches and a couple of pixels of misregistration. Values stay in the
/// domain of `img` (linear pipeline or encoded output, caller's choice).
pub fn sample_chart(img: &Image3, corners: &Corners) -> Result<[[f32; 3]; 24], String> {
    let (w, h) = (img.w as i32, img.h as i32);
    let r = sample_radius(corners, 0.20);
    let n = img.plane_len();
    let mut out = [[0.0f32; 3]; 24];
    for row in 0..4 {
        for col in 0..6 {
            let (cx, cy) = patch_center(corners, col, row);
            let (mut rs, mut gs, mut bs) = (Vec::new(), Vec::new(), Vec::new());
            let (x0, x1) = ((cx - r).floor() as i32, (cx + r).ceil() as i32);
            let (y0, y1) = ((cy - r).floor() as i32, (cy + r).ceil() as i32);
            for y in y0.max(0)..y1.min(h) {
                for x in x0.max(0)..x1.min(w) {
                    let dx = x as f32 - cx;
                    let dy = y as f32 - cy;
                    if dx * dx + dy * dy <= r * r {
                        let i = y as usize * w as usize + x as usize;
                        rs.push(img.data[i]);
                        gs.push(img.data[n + i]);
                        bs.push(img.data[2 * n + i]);
                    }
                }
            }
            if rs.len() < 9 {
                return Err(format!(
                    "patch {} (col {col}, row {row}): only {} px sampled at ({cx:.0},{cy:.0}) — corners off or image too small?",
                    CC24[row * 6 + col].name,
                    rs.len()
                ));
            }
            let median = |mut v: Vec<f32>| {
                v.sort_by(|a, b| a.partial_cmp(b).unwrap());
                v[v.len() / 2]
            };
            let idx = row * 6 + col;
            out[idx] = [median(rs), median(gs), median(bs)];
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Report
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct PatchDelta {
    pub name: &'static str,
    /// measured RGB 0..1 (linearized per the chosen TRC on input)
    pub measured: [f32; 3],
    pub ref_srgb: [u8; 3],
    pub lab: Lab,
    pub lab_ref: Lab,
    pub de00: f32,
    /// signed LCh splits: measured minus reference
    pub d_l: f32,
    pub d_c: f32,
    /// signed hue difference in degrees
    pub d_h: f32,
}

#[derive(Debug, Clone)]
pub struct Report {
    pub patches: Vec<PatchDelta>,
    pub mean: f32,
    pub max: f32,
    pub p95: f32,
    /// mean over the D-row neutrals only: the cast indicator people notice
    pub neutrals_mean: f32,
}

/// Compares 24 ENCODED measured patches against the nominal chart.
pub fn evaluate(measured_enc: &[[f32; 3]; 24], trc: Trc) -> Report {
    let refs = cc24_lab();
    let mut patches = Vec::with_capacity(24);
    let mut des: Vec<f32> = Vec::with_capacity(24);
    for (i, m) in measured_enc.iter().enumerate() {
        let lab = rgb_to_lab(m[0], m[1], m[2], trc);
        let lab_ref = refs[i];
        let de00 = delta_e_2000(lab, lab_ref);
        let (_l, c_m, h_m) = lch(lab);
        let (_l2, c_r, h_r) = lch(lab_ref);
        let mut d_h = (h_m - h_r).to_degrees();
        while d_h > 180.0 {
            d_h -= 360.0;
        }
        while d_h < -180.0 {
            d_h += 360.0;
        }
        des.push(de00);
        patches.push(PatchDelta {
            name: CC24[i].name,
            measured: [
                srgb_to_linear(m[0], trc),
                srgb_to_linear(m[1], trc),
                srgb_to_linear(m[2], trc),
            ],
            ref_srgb: CC24[i].srgb,
            lab,
            lab_ref,
            de00,
            d_l: lab.l - lab_ref.l,
            d_c: c_m - c_r,
            d_h: d_h,
        });
    }
    let mean = des.iter().sum::<f32>() / des.len() as f32;
    let mut sorted = des.clone();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let p95 = sorted[((des.len() as f32 * 0.95).ceil() as usize - 1).min(des.len() - 1)];
    let max = *sorted.last().unwrap();
    let neutrals_mean = des[18..].iter().sum::<f32>() / 6.0;
    Report {
        patches,
        mean,
        max,
        p95,
        neutrals_mean,
    }
}

// ---------------------------------------------------------------------------
// Profile fitting: Nelder-Mead over the 12 y-values of a FilmProfile
// ---------------------------------------------------------------------------

/// Applies a profile to a LINEAR pipeline sample exactly as the pipeline
/// would (ToneCurveApply then EncodeOutput, auto-tone off, tone = linear):
/// out_encoded = LUT[in^(1/2.2)].
pub fn apply_profile_to_sample(luts: &[Vec<f32>; 3], lin: [f32; 3]) -> [f32; 3] {
    let max = (LUT_LEN - 1) as f32;
    let mut out = [0.0f32; 3];
    for c in 0..3 {
        let x = (lin[c].clamp(0.0, 1.0).powf(1.0 / 2.2) * max).round() as usize;
        out[c] = luts[c][x];
    }
    out
}

pub struct FitResult {
    /// Fitted points per channel, x fixed at the profile knots.
    pub points: [[(f32, f32); 4]; 3],
    pub mean_before: f32,
    pub mean_after: f32,
    pub max_after: f32,
    pub neutrals_after: f32,
    pub iterations: usize,
}

const KNOT_X: [f32; 4] = [0.0, 0.3, 0.65, 1.0];

/// Mean CIEDE2000 of the 24 sources rendered through the profile given as
/// 12 y-values (+ roughness penalty to keep the spline civilized).
fn fit_objective(sources: &[[f32; 3]; 24], refs: &[Lab; 24], y: &[f32]) -> f32 {
    let mut points = [[(0.0f32, 0.0f32); 4]; 3];
    for c in 0..3 {
        for k in 0..4 {
            let yv = y[c * 4 + k].clamp(0.0, 1.0);
            points[c][k] = (KNOT_X[k], yv);
        }
    }
    // monotonicity guard: a film curve must never fold back
    let mut penalty = 0.0f32;
    for c in 0..3 {
        for k in 1..4 {
            let d = points[c][k - 1].1 - points[c][k].1;
            if d > 0.0 {
                penalty += 1e3 * d * d;
            }
        }
    }
    let luts: [Vec<f32>; 3] = [
        monotone_lut(&points[0], LUT_LEN),
        monotone_lut(&points[1], LUT_LEN),
        monotone_lut(&points[2], LUT_LEN),
    ];
    let mut sum = 0.0f32;
    for (i, s) in sources.iter().enumerate() {
        let enc = apply_profile_to_sample(&luts, *s);
        let lab = rgb_to_lab(enc[0], enc[1], enc[2], Trc::Gamma22);
        sum += delta_e_2000(lab, refs[i]);
    }
    sum / 24.0 + penalty
}

/// Nelder-Mead (no dependencies): 12 dimensions, initial simplex = `start`
/// plus one point per dimension with a ±step offset.
fn nelder_mead(
    f: impl Fn(&[f32]) -> f32,
    start: &[f32],
    step: f32,
    max_iter: usize,
) -> (Vec<f32>, f32, usize) {
    let n = start.len();
    let mut simplex: Vec<Vec<f32>> = vec![start.to_vec()];
    for i in 0..n {
        let mut p = start.to_vec();
        p[i] = if p[i] > 0.5 { p[i] - step } else { p[i] + step };
        simplex.push(p);
    }
    let mut vals: Vec<f32> = simplex.iter().map(|p| f(p)).collect();
    let (alpha, gamma, rho, sigma) = (1.0f32, 2.0, 0.5, 0.5);

    let mut iters = 0usize;
    while iters < max_iter {
        iters += 1;
        let mut order: Vec<usize> = (0..=n).collect();
        order.sort_by(|&a, &b| vals[a].partial_cmp(&vals[b]).unwrap());
        let mut s: Vec<Vec<f32>> = order.iter().map(|&i| simplex[i].clone()).collect();
        let mut v: Vec<f32> = order.iter().map(|&i| vals[i]).collect();
        if (v[n] - v[0]).abs() < 1e-5 {
            return (s.swap_remove(0), v[0], iters);
        }
        // centroid of the n best (excluding worst)
        let mut centroid = vec![0f32; n];
        for p in &s[..n] {
            for k in 0..n {
                centroid[k] += p[k] / n as f32;
            }
        }
        let worst = s[n].clone();
        let refl: Vec<f32> = (0..n)
            .map(|k| centroid[k] + alpha * (centroid[k] - worst[k]))
            .collect();
        let f_refl = f(&refl);

        if f_refl < v[0] {
            // expansion
            let exp: Vec<f32> = (0..n)
                .map(|k| centroid[k] + gamma * (refl[k] - centroid[k]))
                .collect();
            let f_exp = f(&exp);
            if f_exp < f_refl {
                s[n] = exp;
                v[n] = f_exp;
            } else {
                s[n] = refl;
                v[n] = f_refl;
            }
        } else if f_refl < v[n] {
            s[n] = refl;
            v[n] = f_refl;
        } else {
            // contraction
            let con: Vec<f32> = if f_refl < v[n] {
                (0..n)
                    .map(|k| centroid[k] + rho * (refl[k] - centroid[k]))
                    .collect()
            } else {
                (0..n)
                    .map(|k| centroid[k] + rho * (worst[k] - centroid[k]))
                    .collect()
            };
            let f_con = f(&con);
            if f_con < v[n] {
                s[n] = con;
                v[n] = f_con;
            } else {
                // shrink toward the best
                let best = s[0].clone();
                for i in 1..=n {
                    for k in 0..n {
                        s[i][k] = best[k] + sigma * (s[i][k] - best[k]);
                    }
                    v[i] = f(&s[i]);
                }
            }
        }
        simplex = s;
        vals = v;
    }
    let best = vals
        .iter()
        .enumerate()
        .min_by(|a, b| a.1.partial_cmp(b.1).unwrap())
        .map(|(i, _)| i)
        .unwrap();
    (simplex.swap_remove(best), vals[best], iters)
}

/// Fits a FilmProfile to bring the 24 LINEAR pipeline samples onto the
/// nominal chart. `start` seeds the optimizer (e.g. the "generic" profile);
/// `None` starts from a mild identity-ish S.
pub fn fit_profile(
    sources: &[[f32; 3]; 24],
    start: Option<&FilmProfile>,
    max_iter: usize,
) -> FitResult {
    let mut y0 = Vec::with_capacity(12);
    match start {
        Some(p) => {
            for c in 0..3 {
                for k in 0..4 {
                    y0.push(p.points[c][k].1);
                }
            }
        }
        None => {
            for _c in 0..3 {
                y0.extend_from_slice(&[0.02, 0.30, 0.68, 0.98]);
            }
        }
    }
    let refs = cc24_lab();
    let before = fit_objective(sources, &refs, &y0);
    let (y, _best, iters) = nelder_mead(|y| fit_objective(sources, &refs, y), &y0, 0.05, max_iter);

    let mut points = [[(0.0f32, 0.0f32); 4]; 3];
    for c in 0..3 {
        for k in 0..4 {
            points[c][k] = (KNOT_X[k], y[c * 4 + k].clamp(0.0, 1.0));
        }
        // enforce monotonicity on the output (the guard is soft)
        for k in 1..4 {
            if points[c][k].1 < points[c][k - 1].1 {
                points[c][k].1 = points[c][k - 1].1;
            }
        }
    }
    let luts: [Vec<f32>; 3] = [
        monotone_lut(&points[0], LUT_LEN),
        monotone_lut(&points[1], LUT_LEN),
        monotone_lut(&points[2], LUT_LEN),
    ];
    let mut after: Vec<f32> = Vec::with_capacity(24);
    let mut enc24 = [[0f32; 3]; 24];
    for (i, s) in sources.iter().enumerate() {
        enc24[i] = apply_profile_to_sample(&luts, *s);
        let lab = rgb_to_lab(enc24[i][0], enc24[i][1], enc24[i][2], Trc::Gamma22);
        after.push(delta_e_2000(lab, refs[i]));
    }
    let mean_after = after.iter().sum::<f32>() / 24.0;
    let max_after = after.iter().cloned().fold(0f32, f32::max);
    let neutrals_after = after[18..].iter().sum::<f32>() / 6.0;
    FitResult {
        points,
        mean_before: before,
        mean_after,
        max_after,
        neutrals_after,
        iterations: iters,
    }
}

// ---------------------------------------------------------------------------
// Print model fitting: Nelder-Mead over the parameters of a PaperModel
// ---------------------------------------------------------------------------

/// Index of "Neutral 5" (D row), the patch the chart filtration is set on.
pub const NEUTRAL_5: usize = 21;

/// Nominal chart in linear sRGB (D65), the space Curve writes in (before
/// its gamma 2.2 encoding).
pub fn cc24_linear() -> [[f32; 3]; 24] {
    CC24.map(|p| p.srgb.map(|v| Trc::Srgb.decode(v as f32 / 255.0)))
}

fn lab_of_linear(v: [f32; 3]) -> Lab {
    let (x, y, z) = rgb_to_xyz(v[0], v[1], v[2]);
    xyz_to_lab(x, y, z)
}

/// Prints the 24 patches. `dn24`: negative densities relative to the film
/// base, before unmixing (`settings.neg_unmix` is applied here, as in the
/// pipeline). The filtration is the one a printer would set on the chart:
/// Neutral 5 prints at its nominal density (exposure and lights of
/// `settings` are replaced). Returns linear outputs, exposure and lights;
/// `None` when the paper cannot reach that density.
pub fn print_chart(
    paper: &PaperModel,
    settings: &PrintSettings,
    dn24: &[[f32; 3]; 24],
) -> Option<([[f32; 3]; 24], f32, [f32; 3])> {
    let neutral = cc24_linear()[NEUTRAL_5];
    let target = [
        -neutral[0].max(1e-4).log10(),
        -neutral[1].max(1e-4).log10(),
        -neutral[2].max(1e-4).log10(),
    ];
    let (exposure, light) = lights_for_density(paper, settings, dn24[NEUTRAL_5], target, true)?;
    let s = PrintSettings {
        exposure,
        light,
        ..*settings
    };
    let mut out = [[0f32; 3]; 24];
    for (o, dn) in out.iter_mut().zip(dn24) {
        *o = print_pixel(paper, &s, mat_vec(&s.neg_unmix, *dn));
    }
    Some((out, exposure, light))
}

pub struct PrintFit {
    pub paper: PaperModel,
    /// Chart filtration found for the fitted paper (Neutral 5 on target).
    pub exposure: f32,
    pub light: [f32; 3],
    /// Fitted render of the 24 patches, encoded gamma 2.2 (for `evaluate`).
    pub encoded: [[f32; 3]; 24],
    pub mean_before: f32,
    pub mean_after: f32,
    pub max_after: f32,
    pub neutrals_after: f32,
    pub iterations: usize,
}

/// Fitted parameters: per layer gamma, d_max, toe, shoulder (12), then the
/// 6 off-diagonal dye terms. `mid` stays at the start value: it is
/// redundant with the filtration, which is solved for each trial.
const PRINT_SCALE: [f32; 4] = [0.4, 0.25, 0.04, 0.04];
const PRINT_BOUNDS: [(f32, f32); 4] = [(0.5, 6.0), (1.0, 3.2), (0.005, 0.5), (0.005, 0.5)];
const DYE_SCALE: f32 = 0.05;
const DYE_BOUNDS: (f32, f32) = (0.0, 0.5);
const OFF_DIAG: [(usize, usize); 6] = [(0, 1), (0, 2), (1, 0), (1, 2), (2, 0), (2, 1)];

/// Builds a paper from normalized parameters (offsets in units of the scale
/// from `start`); returns it with the out-of-bounds penalty.
fn paper_from_params(start: &PaperModel, x: &[f32]) -> (PaperModel, f32) {
    let mut p = *start;
    let mut penalty = 0f32;
    let mut bounded = |v: f32, (lo, hi): (f32, f32), scale: f32| {
        let excess = if v < lo {
            lo - v
        } else if v > hi {
            v - hi
        } else {
            0.0
        };
        penalty += 50.0 * (excess / scale).powi(2);
        v.clamp(lo, hi)
    };
    for (c, l) in p.layers.iter_mut().enumerate() {
        let base = [l.gamma, l.d_max, l.toe, l.shoulder];
        let mut v = [0f32; 4];
        for k in 0..4 {
            v[k] = bounded(
                base[k] + PRINT_SCALE[k] * x[4 * c + k],
                PRINT_BOUNDS[k],
                PRINT_SCALE[k],
            );
        }
        (l.gamma, l.d_max, l.toe, l.shoulder) = (v[0], v[1], v[2], v[3]);
    }
    for (k, &(i, j)) in OFF_DIAG.iter().enumerate() {
        let v = start.dyes[i][j] + DYE_SCALE * x[12 + k];
        p.dyes[i][j] = bounded(v, DYE_BOUNDS, DYE_SCALE);
    }
    (p, penalty)
}

fn print_objective(
    paper: &PaperModel,
    settings: &PrintSettings,
    dn24: &[[f32; 3]; 24],
    refs: &[Lab; 24],
) -> f32 {
    match print_chart(paper, settings, dn24) {
        Some((out, _, _)) => {
            out.iter()
                .zip(refs)
                .map(|(o, r)| delta_e_2000(lab_of_linear(*o), *r))
                .sum::<f32>()
                / 24.0
        }
        None => 1e3,
    }
}

/// Fits a paper to bring the 24 patches of a chart negative onto the
/// nominal chart. `dn24`: patch densities relative to the film base, before
/// unmixing; `settings.neg_unmix` (layer balance, separation) and `grade`
/// are those of the pipeline and stay fixed. `start` seeds the optimizer.
/// Nelder-Mead in `rounds` restarts of `max_iter` iterations each.
pub fn fit_print(
    dn24: &[[f32; 3]; 24],
    settings: &PrintSettings,
    start: &PaperModel,
    max_iter: usize,
) -> PrintFit {
    let refs = cc24_lab();
    let f = |x: &[f32]| {
        let (paper, penalty) = paper_from_params(start, x);
        print_objective(&paper, settings, dn24, &refs) + penalty
    };
    let mut x = vec![0f32; 18];
    let before = f(&x);
    let mut iterations = 0;
    let mut best = before;
    for _ in 0..3 {
        let (nx, v, it) = nelder_mead(f, &x, 0.5, max_iter);
        iterations += it;
        let improved = v < best - 1e-4;
        if v < best {
            (x, best) = (nx, v);
        }
        if !improved {
            break;
        }
    }
    let (paper, _) = paper_from_params(start, &x);
    let (out, exposure, light) = print_chart(&paper, settings, dn24)
        .expect("fitted paper reaches the chart neutral (objective was finite)");
    let mut encoded = [[0f32; 3]; 24];
    let mut after = [0f32; 24];
    for i in 0..24 {
        for c in 0..3 {
            encoded[i][c] = out[i][c].clamp(0.0, 1.0).powf(1.0 / 2.2);
        }
        after[i] = delta_e_2000(lab_of_linear(out[i]), refs[i]);
    }
    PrintFit {
        paper,
        exposure,
        light,
        encoded,
        mean_before: before,
        mean_after: after.iter().sum::<f32>() / 24.0,
        max_after: after.iter().cloned().fold(0f32, f32::max),
        neutrals_after: after[18..].iter().sum::<f32>() / 6.0,
        iterations,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sharma et al. (2005) CIEDE2000 test data (public test vectors).
    #[test]
    fn ciede2000_matches_sharma() {
        // Sharma pairs 1-8 and 23-24 (verified against the formula definition;
        // they span the blue, neutral, chroma-difference and hue-wrap regions)
        let cases: [(f32, f32, f32, f32, f32, f32, f32); 10] = [
            (50.0000, 2.6772, -79.7751, 50.0000, 0.0000, -82.7485, 2.0425),
            (50.0000, 3.1571, -77.2803, 50.0000, 0.0000, -82.7485, 2.8615),
            (50.0000, 2.8361, -74.0200, 50.0000, 0.0000, -82.7485, 3.4412),
            (
                50.0000, -1.3802, -84.2814, 50.0000, 0.0000, -82.7485, 1.0000,
            ),
            (
                50.0000, -1.1848, -84.8006, 50.0000, 0.0000, -82.7485, 1.0000,
            ),
            (
                50.0000, -0.9009, -85.5211, 50.0000, 0.0000, -82.7485, 1.0000,
            ),
            (50.0000, 0.0000, 0.0000, 50.0000, -1.0000, 2.0000, 2.3669),
            (50.0000, -1.0000, 2.0000, 50.0000, 0.0000, 0.0000, 2.3669),
            (
                60.2574, -34.0099, 36.2677, 60.4626, -34.1751, 39.4387, 1.2644,
            ),
            (
                63.0109, -31.0961, -5.8663, 62.8187, -29.7946, -4.0864, 1.2630,
            ),
        ];
        for (l1, a1, b1, l2, a2, b2, expect) in cases {
            let d = delta_e_2000(
                Lab {
                    l: l1,
                    a: a1,
                    b: b1,
                },
                Lab {
                    l: l2,
                    a: a2,
                    b: b2,
                },
            );
            assert!(
                (d - expect).abs() < 1e-3,
                "dE00 {d} != {expect} for ({l1},{a1},{b1}) ({l2},{a2},{b2})"
            );
        }
    }

    #[test]
    fn lab_of_known_srgb() {
        let white = rgb_to_lab(1.0, 1.0, 1.0, Trc::Srgb);
        assert!((white.l - 100.0).abs() < 0.3 && white.a.abs() < 0.3 && white.b.abs() < 0.3);
        // exact-by-definition: sRGB red -> Lab (D65) = (53.241, 80.093, 67.203)
        let red = rgb_to_lab(1.0, 0.0, 0.0, Trc::Srgb);
        assert!((red.l - 53.241).abs() < 0.05, "L* {}", red.l);
        assert!((red.a - 80.093).abs() < 0.05, "a* {}", red.a);
        assert!((red.b - 67.203).abs() < 0.05, "b* {}", red.b);
    }

    /// Rasterized chart at a NON-axis-aligned position: sampling must find
    /// every patch's fill color back.
    #[test]
    fn sample_chart_recovers_fills() {
        let (w, h) = (640u32, 420u32);
        let corners = Corners {
            tl: (90.0, 60.0),
            tr: (590.0, 40.0),
            br: (610.0, 360.0),
            bl: (70.0, 350.0),
        };
        let mut img = Image3::new(w, h);
        let n = (w * h) as usize;
        let mut fills = [[0f32; 3]; 24];
        for row in 0..4 {
            for col in 0..6 {
                let idx = row * 6 + col;
                let srgb = CC24[idx].srgb;
                fills[idx] = [
                    srgb[0] as f32 / 255.0,
                    srgb[1] as f32 / 255.0,
                    srgb[2] as f32 / 255.0,
                ];
            }
        }
        for y in 0..h as usize {
            for x in 0..w as usize {
                // nearest patch center decides the fill (blocky chart)
                let mut best = (0usize, f32::MAX);
                for row in 0..4 {
                    for col in 0..6 {
                        let (cx, cy) = patch_center(&corners, col, row);
                        let d = (x as f32 - cx).powi(2) + (y as f32 - cy).powi(2);
                        if d < best.1 {
                            best = (row * 6 + col, d);
                        }
                    }
                }
                let i = y * w as usize + x;
                img.data[i] = fills[best.0][0];
                img.data[n + i] = fills[best.0][1];
                img.data[2 * n + i] = fills[best.0][2];
            }
        }
        let sampled = sample_chart(&img, &corners).unwrap();
        for (i, s) in sampled.iter().enumerate() {
            for c in 0..3 {
                assert!(
                    (s[c] - fills[i][c]).abs() < 0.02,
                    "patch {i} ch {c}: {} vs {}",
                    s[c],
                    fills[i][c]
                );
            }
        }
    }

    /// The print fit must recover a paper it did not start from: a distorted
    /// "true" paper defines the chart negative (densities that print the
    /// nominal chart through it, under some filtration), then the fit starts
    /// from the default paper.
    #[test]
    fn fit_print_recovers_distorted_paper() {
        use crate::print::{inverse_layer_response, invert3, DEFAULT_PAPER};
        let mut truth = DEFAULT_PAPER;
        for (l, (g, d, t, sh)) in truth.layers.iter_mut().zip([
            (2.9, 2.30, 0.05, 0.15),
            (2.0, 1.90, 0.12, 0.08),
            (2.4, 1.85, 0.07, 0.20),
        ]) {
            (l.gamma, l.d_max, l.toe, l.shoulder) = (g, d, t, sh);
        }
        truth.dyes = [[1.0, 0.16, 0.04], [0.09, 1.0, 0.13], [0.08, 0.21, 1.0]];
        let settings = PrintSettings::default();
        let (exposure, light) = (0.3f32, [0.0f32, 0.05, -0.08]);
        let inv = invert3(&truth.dyes).unwrap();
        let mut dn24 = [[0f32; 3]; 24];
        for (dn, lin) in dn24.iter_mut().zip(cc24_linear()) {
            let dp = [-lin[0].log10(), -lin[1].log10(), -lin[2].log10()];
            let a = mat_vec(&inv, dp);
            for c in 0..3 {
                let log_e = inverse_layer_response(&truth.layers[c], 1.0, a[c]);
                dn[c] = exposure + light[c] - log_e;
            }
        }
        // what the truth itself achieves (patches outside its gamut are clamped)
        let refs = cc24_lab();
        let truth_err = print_objective(&truth, &settings, &dn24, &refs);

        let res = fit_print(&dn24, &settings, &DEFAULT_PAPER, 800);
        eprintln!(
            "truth {truth_err:.2}, before {:.2}, after {:.2} (max {:.2}, neutrals {:.2}), {} iterations",
            res.mean_before, res.mean_after, res.max_after, res.neutrals_after, res.iterations
        );
        assert!(
            res.mean_before > 3.0,
            "distortion too small to test: {}",
            res.mean_before
        );
        assert!(
            res.mean_after < 1.5,
            "mean dE00 after fit: {}",
            res.mean_after
        );
        assert!(res.mean_after < truth_err + 0.5);
        // fitted paper stays physical: off-diagonals in bounds, unit diagonal
        for i in 0..3 {
            for j in 0..3 {
                let v = res.paper.dyes[i][j];
                assert!(if i == j {
                    v == 1.0
                } else {
                    (0.0..=0.5).contains(&v)
                });
            }
        }
        // the render matches what evaluate() measures on the encoded patches
        let rep = evaluate(&res.encoded, Trc::Gamma22);
        assert!(
            (rep.mean - res.mean_after).abs() < 0.05,
            "{} vs {}",
            rep.mean,
            res.mean_after
        );
    }

    /// The fitter must undo a knowable distortion: take the nominal chart as
    /// "linear sources", bend each channel through a wrong monotone curve,
    /// then ask the fit to recover a profile that puts the patches back.
    #[test]
    fn fit_recovers_from_bent_sources() {
        let refs = cc24_lab();
        // nominal chart in linear (true sRGB EOTF), used as "scene truth"
        let truth_lin: [[f32; 3]; 24] = {
            let mut out = [[0f32; 3]; 24];
            for (i, p) in CC24.iter().enumerate() {
                for c in 0..3 {
                    out[i][c] = Trc::Srgb.decode(p.srgb[c] as f32 / 255.0);
                }
            }
            out
        };
        // pipeline "wrongness": per-channel bends in the encoded domain
        let wrong = [
            [(0.0, 0.0), (0.3, 0.36), (0.65, 0.60), (1.0, 0.97)],
            [(0.0, 0.04), (0.3, 0.26), (0.65, 0.70), (1.0, 0.94)],
            [(0.0, 0.08), (0.3, 0.22), (0.65, 0.58), (1.0, 0.90)],
        ];
        let wrong_luts: [Vec<f32>; 3] = [
            monotone_lut(&wrong[0], LUT_LEN),
            monotone_lut(&wrong[1], LUT_LEN),
            monotone_lut(&wrong[2], LUT_LEN),
        ];
        let mut sources = [[0f32; 3]; 24];
        for (i, t) in truth_lin.iter().enumerate() {
            // sources = linear values BEFORE the profile stage, such that the
            // stage would encode them bent: pre-compose truth with the wrong LUT
            sources[i] = apply_profile_to_sample(&wrong_luts, *t);
            // bent encoded -> back to "linear pipeline" domain
            for c in 0..3 {
                sources[i][c] = sources[i][c].powf(2.2);
            }
        }

        let res = fit_profile(&sources, None, 600);
        assert!(
            res.mean_after < res.mean_before,
            "fit did not improve: {} -> {}",
            res.mean_before,
            res.mean_after
        );
        assert!(
            res.mean_after < 1.5,
            "mean dE00 after fit too large: {} (before {})",
            res.mean_after,
            res.mean_before
        );
        // monotonicity of the fitted curves
        for c in 0..3 {
            for k in 1..4 {
                assert!(
                    res.points[c][k].1 >= res.points[c][k - 1].1,
                    "not monotone ch{c} knot{k}"
                );
            }
        }
        let _ = refs; // refs used inside fit; kept for clarity
    }
}
