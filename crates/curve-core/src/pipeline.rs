//! Stage pipeline and negative -> positive conversions.

use crate::image::Image3;
use crate::print::{
    auto_lights, measure_print, PrintMeasure, PrintSettings, PrintStage, MID_GRAY_DENSITY,
};
use crate::stages::FilmAnalysis;
use crate::stages::{
    analyze, dark_quantile_excluding_spike, luminance, slice_quantile, value_quantile,
    white_point_wb, zone_wb, ColorModel, ConvertOptions, InversionMode, WBMode, LAST_ANALYSIS,
};
use rayon::prelude::*;

pub trait Stage {
    fn name(&self) -> &'static str;
    /// Modifies the image in place. Input and output are linear f32, 3 planes.
    fn run(&self, img: &mut Image3);
}

pub struct Pipeline {
    stages: Vec<Box<dyn Stage>>,
}

impl Default for Pipeline {
    fn default() -> Self {
        Self::new()
    }
}

impl Pipeline {
    pub fn new() -> Self {
        Pipeline { stages: Vec::new() }
    }

    pub fn push(mut self, stage: Box<dyn Stage>) -> Self {
        self.stages.push(stage);
        self
    }

    pub fn execute(&self, img: &mut Image3) {
        for s in &self.stages {
            s.run(img);
        }
    }
}

// ---------------------------------------------------------------------------
// Stages
// ---------------------------------------------------------------------------

/// Scanner gamma decoding: V_lin = V_enc ^ gamma_in.
pub struct Linearize {
    pub gamma_in: f32,
}

impl Stage for Linearize {
    fn name(&self) -> &'static str {
        "linearize"
    }

    fn run(&self, img: &mut Image3) {
        if (self.gamma_in - 1.0).abs() < 1e-6 {
            return;
        }
        let n = img.plane_len();
        img.data.par_chunks_mut(n).for_each(|plane| {
            plane.par_iter_mut().for_each(|v| {
                *v = v.clamp(0.0, 1.0).powf(self.gamma_in);
            });
        });
    }
}

/// Saturation before analysis/inversion: better channel contrast.
pub struct PreSaturation {
    pub amount: f32,
}

impl Stage for PreSaturation {
    fn name(&self) -> &'static str {
        "pre-saturation"
    }

    fn run(&self, img: &mut Image3) {
        if (self.amount - 1.0).abs() < 1e-6 {
            return;
        }
        let n = img.plane_len();
        let mut lum = vec![0f32; n];
        {
            let (r, g, b) = img.planes();
            lum.par_iter_mut()
                .enumerate()
                .for_each(|(i, l)| *l = luminance(r[i], g[i], b[i]));
        }
        img.data.par_chunks_mut(n).for_each(|plane| {
            plane.par_iter_mut().zip(lum.par_iter()).for_each(|(v, l)| {
                *v = l + self.amount * (*v - l);
                *v = v.clamp(0.0, 1.0);
            });
        });
    }
}

/// Core conversion: border + densities + inversion + WB.
pub struct ConvertNegative {
    pub opts: ConvertOptions,
    /// Film analysis computed beforehand (color negatives). `None` analyzes the image
    /// being converted. Passing one keeps a preview and its export on the same
    /// black and white points, and skips the most expensive step.
    pub analysis: Option<FilmAnalysis>,
}

impl Stage for ConvertNegative {
    fn name(&self) -> &'static str {
        "convert-negative"
    }

    fn run(&self, img: &mut Image3) {
        match self.opts.color_model {
            ColorModel::Negative => negative_convert(img, &self.opts, self.analysis.as_ref()),
            ColorModel::NegativeBW => bw_convert(img, &self.opts),
            ColorModel::Slide => slide_convert(img, &self.opts),
        }
    }
}

// color negative -----------------------------------------------------------

/// Log-exposure range (log10) of the scene recorded on the film:
/// density range of the green channel divided by the film gamma.
pub fn scene_log_range(d_min: f32, d_max: f32, film_gamma: f32) -> f32 {
    ((d_max - d_min).max(0.05) / film_gamma.max(0.1)).clamp(1.0, 3.6)
}

/// Normalized density x (0 = base, 1 = densest) -> linear scene light:
/// 10^(R·(x-1)), rescaled so that the film base gives an exact black.
#[inline]
pub fn density_to_scene(x: f32, log_range: f32) -> f32 {
    density_to_scene_with(x, log_range, 10f32.powf(-log_range))
}

/// Same as [`density_to_scene`] with `floor = 10^(-log_range)` computed once by the caller.
#[inline]
fn density_to_scene_with(x: f32, log_range: f32, floor: f32) -> f32 {
    ((10f32.powf(log_range * (x - 1.0)) - floor) / (1.0 - floor)).clamp(0.0, 1.0)
}

/// Input: normalized log-exposures x per channel. Pushes each channel away from
/// the mean of the three (color separation in the density domain, which
/// cancels the dye crosstalk; a gray, equal x, is unchanged), then
/// converts to linear scene light.
fn separate_and_expose(img: &mut Image3, separation: f32, log_range: f32) {
    let n = img.plane_len();
    let (rp, rest) = img.data.split_at_mut(n);
    let (gp, bp) = rest.split_at_mut(n);
    let floor = 10f32.powf(-log_range);
    rp.par_iter_mut()
        .zip(gp.par_iter_mut())
        .zip(bp.par_iter_mut())
        .for_each(|((r, g), b)| {
            let m = (*r + *g + *b) / 3.0;
            for v in [r, g, b] {
                let x = (m + separation * (*v - m)).clamp(0.0, 1.0);
                *v = density_to_scene_with(x, log_range, floor);
            }
        });
}

fn negative_convert(img: &mut Image3, opts: &ConvertOptions, analysis: Option<&FilmAnalysis>) {
    let a = match analysis {
        Some(a) => a.clone(),
        None => analyze(img, opts),
    };
    let n = img.plane_len();
    let log_range = scene_log_range(a.d_min[1], a.d_max[1], opts.film_gamma);

    // diagnostic report: what the analyzer actually saw
    if let Ok(mut rep) = LAST_ANALYSIS.lock() {
        *rep = format!(
            "border={} inversion={:?} dmin=[{:.2} {:.2} {:.2}] dmax=[{:.2} {:.2} {:.2}] range={:.1} EV",
            a.base_val[0] > 0.0,
            opts.inversion,
            a.d_min[0], a.d_min[1], a.d_min[2],
            a.d_max[0], a.d_max[1], a.d_max[2],
            log_range / std::f32::consts::LOG10_2,
        );
    }

    if opts.inversion == InversionMode::Print {
        print_negative(img, opts, &a);
        return; // the filtration is the white balance
    }

    // per-channel inversion (parallel)
    let ([dr0, dg0, db0], [dr1, dg1, db1]) = (a.d_min, a.d_max);
    let ([br0, bg0, bb0], [bk0, bk1, bk2]) = (a.base_val, a.black_val);
    img.data
        .par_chunks_mut(n)
        .enumerate()
        .for_each(|(c, plane)| {
            let (dmin, dmax) = match c {
                0 => (dr0, dr1),
                1 => (dg0, dg1),
                _ => (db0, db1),
            };
            let (base_v, black_v) = match c {
                0 => (br0, bk0),
                1 => (bg0, bk1),
                _ => (bb0, bk2),
            };
            match opts.inversion {
                InversionMode::Density => {
                    // x = normalized log-exposure of the channel (0 = film base = scene
                    // black, 1 = densest area = scene white).
                    // Normalizing each channel on its own density range
                    // corrects the different gammas of the layers. Since film is
                    // linear in log(exposure), the scene light is
                    // the exponential of x (next pass, after separation).
                    let inv = 1.0 / (dmax - dmin);
                    plane.par_iter_mut().for_each(|v| {
                        let d = -v.clamp(1e-6, 1.0).log10();
                        *v = ((d - dmin) * inv).clamp(0.0, 1.0);
                    });
                }
                InversionMode::Linear => {
                    // NLP / LR curves approach: the inversion is linear in
                    // the ENCODED domain (γ 2.2, the domain of Lightroom's tone
                    // curves), film base -> encoded 1.0, black -> 0.0
                    let base_u = base_v.powf(1.0 / 2.2);
                    let black_u = black_v.powf(1.0 / 2.2);
                    let inv_span = 1.0 / (base_u - black_u).max(1e-4);
                    plane.par_iter_mut().for_each(|v| {
                        let u = v.clamp(0.0, 1.0).powf(1.0 / 2.2);
                        let x = ((base_u - u) * inv_span).clamp(0.0, 1.0);
                        *v = x.powf(2.2);
                    });
                }
                InversionMode::Print => unreachable!("handled by print_negative"),
            }
        });

    if opts.inversion == InversionMode::Density {
        separate_and_expose(img, opts.color_separation, log_range);
    }

    match opts.wb {
        WBMode::None => {}
        WBMode::Dynamic => white_point_wb(img),
        WBMode::Midtone => zone_wb(img, 0.50),
        WBMode::Shadow => zone_wb(img, 0.25),
        WBMode::Highlight => zone_wb(img, 0.75),
    }
}

/// Density-domain matrix applied to the relative negative densities before
/// printing: layer balance (diagonal), then color separation (pushes each
/// channel away from the mean of the three, gray unchanged), then the
/// user's unmixing matrix.
fn print_unmix(opts: &ConvertOptions, bal: [f32; 3]) -> [[f32; 3]; 3] {
    let s = opts.color_separation;
    let off = (1.0 - s) / 3.0;
    let mut sep_bal = [[0f32; 3]; 3];
    for (i, row) in sep_bal.iter_mut().enumerate() {
        for (j, v) in row.iter_mut().enumerate() {
            *v = (if i == j { s + off } else { off }) * bal[j];
        }
    }
    let u = &opts.print.neg_unmix;
    let mut m = [[0f32; 3]; 3];
    for (i, row) in m.iter_mut().enumerate() {
        for (j, v) in row.iter_mut().enumerate() {
            *v = (0..3).map(|k| u[i][k] * sep_bal[k][j]).sum();
        }
    }
    m
}

/// Print settings as the pipeline uses them on this negative (linear
/// transmittance, after `Linearize`): the user settings with the unmixing
/// matrix built from the layer balance and the color separation. Also
/// returns the image measures (layer balance, reference density): the roll
/// reference when the options carry one, else taken from the analysis when
/// it carries them, so that every render sharing an
/// analysis (preview, export) prints the same way, otherwise measured on
/// `img`. Calibration uses it to sample the chart as the conversion sees it.
pub fn print_settings_for(
    img: &Image3,
    opts: &ConvertOptions,
    a: &FilmAnalysis,
) -> (PrintSettings, PrintMeasure) {
    let m = opts
        .print_reference
        .or(a.print)
        .unwrap_or_else(|| measure_print(img, a.d_min));
    let bal = if opts.print_balance {
        m.balance
    } else {
        [1.0; 3]
    };
    let mut settings = opts.print;
    settings.neg_unmix = print_unmix(opts, bal);
    (settings, PrintMeasure { balance: bal, ..m })
}

/// Print rendering: the negative, in density relative to its base, filters
/// the light of the paper model. Output: linear reflectance relative to the
/// paper white.
fn print_negative(img: &mut Image3, opts: &ConvertOptions, a: &FilmAnalysis) {
    let (mut settings, m) = print_settings_for(img, opts, a);
    let (bal, dn_ref) = (m.balance, m.dn_ref);
    let mut auto_note = String::from("manual");
    if opts.print_auto {
        match auto_lights(
            &opts.paper,
            &settings,
            dn_ref,
            MID_GRAY_DENSITY,
            opts.print_lock_cyan,
        ) {
            Some((exposure, light)) => {
                settings.exposure += exposure;
                for (l, auto) in settings.light.iter_mut().zip(light) {
                    *l += auto;
                }
                auto_note = format!(
                    "auto ref=[{:.2} {:.2} {:.2}] balance=[{:.3} 1 {:.3}]",
                    dn_ref[0], dn_ref[1], dn_ref[2], bal[0], bal[2]
                );
            }
            None => auto_note = String::from("auto failed (target out of paper range)"),
        }
    }
    if let Ok(mut rep) = LAST_ANALYSIS.lock() {
        rep.push_str(&format!(
            " print: {auto_note} exposure={:.3} light=[{:.3} {:.3} {:.3}] grade={:.2}",
            settings.exposure,
            settings.light[0],
            settings.light[1],
            settings.light[2],
            settings.grade,
        ));
    }
    PrintStage {
        paper: opts.paper,
        settings,
        d_min: a.d_min,
    }
    .run(img);
}

// B&W negative ---------------------------------------------------------------

fn bw_convert(img: &mut Image3, opts: &ConvertOptions) {
    let n = img.plane_len();
    let y = crate::stages::luminance_map(img);

    let base = slice_quantile(y.par_iter().copied(), n, opts.white_q);
    // max density on the dark side, background spike excluded
    let dense = dark_quantile_excluding_spike(y.par_iter().copied(), opts.black_q);
    let d_min = crate::stages::density(base.max(1e-6));
    let mut d_max = crate::stages::density(dense.max(1e-6)).min(4.0);
    if d_max - d_min < 0.05 {
        d_max = d_min + 0.05;
    }
    let inv = 1.0 / (d_max - d_min);
    let log_range = scene_log_range(d_min, d_max, opts.film_gamma);

    let (r, g, b) = img.planes();
    let out: Vec<f32> = (0..n)
        .into_par_iter()
        .map(|i| {
            let d = crate::stages::density(luminance(r[i], g[i], b[i]));
            density_to_scene(((d - d_min) * inv).clamp(0.0, 1.0), log_range)
        })
        .collect();
    for c in 0..3 {
        img.data[c * n..(c + 1) * n].copy_from_slice(&out);
    }
}

// slide ---------------------------------------------------------------

fn slide_convert(img: &mut Image3, opts: &ConvertOptions) {
    let lo_q = (1.0 - opts.white_q).clamp(0.0, 0.1);
    let lo = value_quantile(img, lo_q);
    let hi = value_quantile(img, 1.0 - opts.black_q);
    let n = img.plane_len();
    img.data
        .par_chunks_mut(n)
        .enumerate()
        .for_each(|(c, plane)| {
            let span = (hi[c] - lo[c]).max(0.01);
            plane.par_iter_mut().for_each(|v| {
                *v = ((*v - lo[c]) / span).clamp(0.0, 1.0);
            });
        });
}

// ---------------------------------------------------------------------------
// Curves: monotone splines + film profiles + tone profiles
// ---------------------------------------------------------------------------

const LUT_SIZE: usize = 4096;
/// GUI access: size of the composition LUTs.
pub const LUT_LEN: usize = LUT_SIZE;

/// Monotone cubic spline (Fritsch-Carlson) over (x,y) points sorted
/// by x, evaluated into a uniform LUT of `n` entries.
pub fn monotone_lut(points: &[(f32, f32)], n: usize) -> Vec<f32> {
    let m = points.len();
    if m == 0 {
        return (0..n).map(|i| i as f32 / (n - 1) as f32).collect();
    }
    if m == 1 {
        return vec![points[0].1; n];
    }
    let mut dx = vec![0f32; m];
    let mut slope = vec![0f32; m];
    for i in 0..m.saturating_sub(1) {
        dx[i] = points[i + 1].0 - points[i].0;
        slope[i] = (points[i + 1].1 - points[i].1) / dx[i].max(1e-9);
    }
    // tangents (Fritsch-Carlson): harmonic mean of the slopes if same
    // sign (preserves monotonicity), otherwise 0
    let mut tan = vec![0f32; m];
    if m == 1 {
        tan[0] = 0.0;
    } else {
        tan[0] = slope[0];
        tan[m - 1] = slope[m - 2];
        for i in 1..m - 1 {
            let (a, b) = (slope[i - 1], slope[i]);
            if a * b > 0.0 {
                tan[i] = 2.0 / (a + b) * a * b; // harmonic mean
            }
        }
    }

    let mut lut = vec![0f32; n];
    let mut seg = 0usize;
    for k in 0..n {
        let x = k as f32 / (n - 1) as f32;
        while seg < m - 2 && points[seg + 1].0 < x {
            seg += 1;
        }
        let (x0, y0) = points[seg];
        let (x1, y1) = points[seg + 1];
        let t = ((x - x0) / (x1 - x0).max(1e-9)).clamp(0.0, 1.0);
        let h = x1 - x0;
        let h00 = 2.0 * t * t * t - 3.0 * t * t + 1.0;
        let h10 = t * t * t - 2.0 * t * t + t;
        let h01 = -2.0 * t * t * t + 3.0 * t * t;
        let h11 = t * t * t - t * t;
        let v = h00 * y0 + h10 * h * tan[seg] + h01 * y1 + h11 * h * tan[seg + 1];
        lut[k] = v.clamp(0.0, 1.0);
    }
    lut
}

/// Film rendering profile: per-channel curves applied after inversion.
pub struct FilmProfile {
    pub id: &'static str,
    pub display: &'static str,
    /// Points (inverted input, output) per channel.
    pub points: [[(f32, f32); 4]; 3],
}

pub const FILM_PROFILES: [FilmProfile; 3] = [
    FilmProfile {
        id: "generic",
        display: "Generic color",
        points: [
            [(0.0, 0.02), (0.3, 0.30), (0.65, 0.68), (1.0, 0.98)],
            [(0.0, 0.02), (0.3, 0.30), (0.65, 0.68), (1.0, 0.98)],
            [(0.0, 0.02), (0.3, 0.30), (0.65, 0.68), (1.0, 0.98)],
        ],
    },
    // "Portra-like" rendering (in-house approximation, to be calibrated): warm shadows,
    // soft highlights, gentle roll-off
    FilmProfile {
        id: "portra-400",
        display: "Portra 400 (approx.)",
        points: [
            [(0.0, 0.035), (0.3, 0.335), (0.65, 0.70), (1.0, 1.0)],
            [(0.0, 0.025), (0.3, 0.305), (0.65, 0.66), (1.0, 0.98)],
            [(0.0, 0.012), (0.3, 0.275), (0.65, 0.62), (1.0, 0.94)],
        ],
    },
    FilmProfile {
        id: "bw-fine",
        display: "Fine B&W",
        points: [
            [(0.0, 0.03), (0.3, 0.30), (0.65, 0.66), (1.0, 0.97)],
            [(0.0, 0.03), (0.3, 0.30), (0.65, 0.66), (1.0, 0.97)],
            [(0.0, 0.03), (0.3, 0.30), (0.65, 0.66), (1.0, 0.97)],
        ],
    },
];

pub fn film_profile(id: &str) -> Option<&'static FilmProfile> {
    FILM_PROFILES.iter().find(|p| p.id == id)
}

/// Tone curve points (applied after the film profile, in LUT composition).
pub fn tone_points(tone: crate::stages::TonePreset) -> Option<&'static [(f32, f32)]> {
    match tone {
        crate::stages::TonePreset::Linear => None,
        crate::stages::TonePreset::Soft => {
            Some(&[(0.0, 0.02), (0.3, 0.315), (0.7, 0.72), (1.0, 0.98)][..])
        }
        crate::stages::TonePreset::Cinematic => Some(
            &[
                (0.0, 0.06),
                (0.25, 0.30),
                (0.5, 0.515),
                (0.75, 0.72),
                (1.0, 0.95),
            ][..],
        ),
        crate::stages::TonePreset::Deep => {
            Some(&[(0.0, 0.0), (0.3, 0.26), (0.7, 0.78), (1.0, 1.0)][..])
        }
        crate::stages::TonePreset::Print => {
            // print curve: X (linear inverted) aligned on stops below
            // white (1 stop ≈ X 0.143 over a 7-stop range); 1 stop
            // below white comes out at 0.85, 2 at 0.72, 3 at 0.58, etc.
            Some(
                &[
                    (0.0, 0.0),
                    (0.29, 0.22),
                    (0.43, 0.40),
                    (0.57, 0.58),
                    (0.71, 0.72),
                    (0.857, 0.85),
                    (1.0, 1.0),
                ][..],
            )
        }
    }
}

/// Composition LUT: film profile then tone curve, per channel.
pub fn compose_luts(
    profile: Option<&FilmProfile>,
    tone: crate::stages::TonePreset,
) -> [Vec<f32>; 3] {
    let mut out: [Vec<f32>; 3] = Default::default();
    for c in 0..3 {
        let base = match profile {
            Some(p) => monotone_lut(&p.points[c], LUT_SIZE),
            None => (0..LUT_SIZE)
                .map(|i| i as f32 / (LUT_SIZE - 1) as f32)
                .collect(),
        };
        match tone_points(tone) {
            Some(tp) => {
                let t = monotone_lut(tp, LUT_SIZE);
                out[c] = base
                    .into_iter()
                    .map(|v| t[(v * (LUT_SIZE - 1) as f32).round() as usize])
                    .collect();
            }
            None => out[c] = base,
        }
    }
    out
}

/// Application of the film/tone LUTs (per channel, parallel). The curves are
/// defined in the ENCODED domain (gamma 2.2, like Lightroom curves):
/// applied in linear, a (0, 0.02) point would lift black to 0.17 encoded.
pub struct ToneCurveApply {
    pub luts: [Vec<f32>; 3],
}

impl Stage for ToneCurveApply {
    fn name(&self) -> &'static str {
        "tone-curve"
    }

    fn run(&self, img: &mut Image3) {
        let n = img.plane_len();
        let luts: Vec<Vec<f32>> = self
            .luts
            .iter()
            .map(|l| l.iter().map(|y| y.powf(2.2)).collect())
            .collect();
        img.data
            .par_chunks_mut(n)
            .enumerate()
            .for_each(|(c, plane)| {
                let lut = &luts[c];
                let max = (LUT_SIZE - 1) as f32;
                plane.par_iter_mut().for_each(|v| {
                    let x = (v.clamp(0.0, 1.0).powf(1.0 / 2.2) * max).round() as usize;
                    *v = lut[x];
                });
            });
    }
}

/// Auto-tone (equivalent of the NLP CurveEngine's autoToneGamma): gamma
/// bounded to [0.8, 1.1], set to bring the image mean to ~0.5 in the
/// encoded output domain. Applied in linear; EncodeOutput closes the
/// loop: output = (v^g)^(1/2.2).
pub struct AutoTone;

impl Stage for AutoTone {
    fn name(&self) -> &'static str {
        "auto-tone"
    }

    fn run(&self, img: &mut Image3) {
        let n = img.plane_len();
        if n == 0 {
            return;
        }
        let (r, g, b) = img.planes();
        let stride = (n / 2_000_000).max(1);
        let (mut s, mut c) = (0f64, 0u64);
        for i in (0..n).step_by(stride) {
            s += 0.2126 * r[i] as f64 + 0.7152 * g[i] as f64 + 0.0722 * b[i] as f64;
            c += 1;
        }
        if c == 0 {
            return;
        }
        let mean = (s / c as f64) as f32;
        let mean = mean.clamp(0.02, 0.85);
        let gamma = (2.2f32 * 0.5f32.ln() / mean.ln()).clamp(0.8, 1.1);
        img.data.par_chunks_mut(n).for_each(|plane| {
            plane.par_iter_mut().for_each(|v| {
                *v = v.clamp(0.0, 1.0).powf(gamma);
            });
        });
    }
}
/// Gamma 2.2 output encoding (consistent with the embedded ICC profile).
pub struct EncodeOutput;

impl Stage for EncodeOutput {
    fn name(&self) -> &'static str {
        "encode-gamma22"
    }

    fn run(&self, img: &mut Image3) {
        let n = img.plane_len();
        img.data.par_chunks_mut(n).for_each(|plane| {
            plane.par_iter_mut().for_each(|v| {
                *v = v.clamp(0.0, 1.0).powf(1.0 / 2.2);
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::Image3;
    use crate::stages::WBMode;

    /// Physical negative: D_c = d_min_c + gamma_c·log10(H/H_min). A bright
    /// scene gives a DENSE film (dark scan). Different layer gammas.
    fn physical_negative(w: usize, h: usize, base_rows: usize, s_lo: f32) -> Image3 {
        let d_min = [0.25f32, 0.65, 0.90];
        let gamma = [0.70f32, 0.60, 0.50];
        let mut img = Image3::new(w as u32, h as u32);
        let n = w * h;
        for y in 0..h {
            for x in 0..w {
                // top rows: unexposed film (film edge)
                let log_h = if y < base_rows {
                    0.0
                } else {
                    let t = (x + y - base_rows) as f32 / ((w - 1 + h - 1 - base_rows) as f32);
                    t * (1.0 / s_lo).log10()
                };
                for c in 0..3 {
                    img.data[c * n + y * w + x] = 10f32.powf(-(d_min[c] + gamma[c] * log_h));
                }
            }
        }
        img
    }

    #[test]
    fn roundtrip_physical_negative() {
        let (w, h, base_rows) = (32usize, 32usize, 2usize);
        let s_lo = 1.0 / 128.0; // 7 EV of scene
        let mut img = physical_negative(w, h, base_rows, s_lo);
        let opts = ConvertOptions {
            detect_border: false,
            auto_tone: false,
            inversion: InversionMode::Density,
            ..Default::default()
        };
        Pipeline::new()
            .push(Box::new(ConvertNegative {
                opts,
                analysis: None,
            }))
            .execute(&mut img);

        let n = img.plane_len();
        let mut err = 0f64;
        let mut count = 0usize;
        for y in base_rows..h {
            for x in 0..w {
                let t = (x + y - base_rows) as f32 / ((w - 1 + h - 1 - base_rows) as f32);
                let s = s_lo * (1.0 / s_lo).powf(t);
                let expected = (s - s_lo) / (1.0 - s_lo);
                for c in 0..3 {
                    err += (img.data[c * n + y * w + x] - expected).abs() as f64;
                    count += 1;
                }
            }
        }
        err /= count as f64;
        assert!(err < 0.01, "mean roundtrip error too large: {err}");
    }

    /// A brighter scene must come out brighter, and a gray must stay gray
    /// despite different layer gammas.
    #[test]
    fn inversion_is_increasing_and_neutral() {
        let (w, h, base_rows) = (64usize, 8usize, 1usize);
        let mut img = physical_negative(w, h, base_rows, 1.0 / 128.0);
        let opts = ConvertOptions {
            detect_border: false,
            auto_tone: false,
            inversion: InversionMode::Density,
            ..Default::default()
        };
        Pipeline::new()
            .push(Box::new(ConvertNegative {
                opts,
                analysis: None,
            }))
            .execute(&mut img);
        let n = img.plane_len();
        let y = 4;
        for x in 1..w {
            let i = y * w + x;
            assert!(
                img.data[n + i] >= img.data[n + i - 1],
                "not increasing at x={x}"
            );
            let (r, g, b) = (img.data[i], img.data[n + i], img.data[2 * n + i]);
            assert!(
                (r - g).abs() < 0.01 && (b - g).abs() < 0.01,
                "color cast at x={x}: {r} {g} {b}"
            );
        }
    }

    /// Print rendering of a gray scene shot on a film with unbalanced layer
    /// gammas: increasing, neutral (layer balance + auto filtration), and
    /// covering the paper range from near black to near white.
    #[test]
    fn print_mode_gray_scene_is_neutral() {
        let (w, h, base_rows) = (128usize, 8usize, 1usize);
        let mut img = physical_negative(w, h, base_rows, 1.0 / 128.0);
        let opts = ConvertOptions {
            detect_border: false,
            inversion: InversionMode::Print,
            color_separation: 1.0,
            ..Default::default()
        };
        assert!(opts.renders_print());
        Pipeline::new()
            .push(Box::new(ConvertNegative {
                opts,
                analysis: None,
            }))
            .execute(&mut img);
        let n = img.plane_len();
        let y = 4;
        for x in 1..w {
            let i = y * w + x;
            let (r, g, b) = (img.data[i], img.data[n + i], img.data[2 * n + i]);
            assert!(g >= img.data[n + i - 1], "not increasing at x={x}");
            let m = (r + g + b) / 3.0;
            if m > 0.01 {
                let spread = (r - m).abs().max((g - m).abs()).max((b - m).abs()) / m;
                assert!(spread < 0.03, "color cast at x={x}: {r} {g} {b}");
            }
        }
        let (lo, hi) = (img.data[n + y * w + 1], img.data[n + y * w + w - 1]);
        assert!(lo < 0.05, "shadows not dark enough: {lo}");
        assert!(hi > 0.6, "highlights not bright enough: {hi}");
    }

    /// Roll printing: two frames of one roll (a dark scene, a bright one)
    /// share a patch of the same negative density. Filtered frame by frame,
    /// the patch prints at different brightness (each frame's midtones are
    /// neutralized); with the roll reference it prints identically.
    #[test]
    fn roll_reference_prints_a_density_the_same_on_every_frame() {
        // one row: film base, then a scene log-exposure ramp, then the shared patch
        let frame = |lo: f32, hi: f32| {
            let (w, base, n_ramp) = (120usize, 12usize, 100usize);
            let d_min = [0.25f32, 0.65, 0.90];
            let gamma = [0.68f32, 0.60, 0.52];
            let mut img = Image3::new(w as u32, 1);
            for x in 0..w {
                let log_h = if x < base {
                    0.0
                } else if x < base + n_ramp {
                    lo + (hi - lo) * (x - base) as f32 / (n_ramp - 1) as f32
                } else {
                    1.2 // shared patch
                };
                for c in 0..3 {
                    img.data[c * w + x] = 10f32.powf(-(d_min[c] + gamma[c] * log_h));
                }
            }
            img
        };
        let opts = ConvertOptions {
            detect_border: false,
            inversion: InversionMode::Print,
            ..Default::default()
        };
        let (dark, bright) = (frame(0.2, 1.3), frame(1.0, 2.1));
        let render = |img: &Image3, opts: ConvertOptions| {
            let mut out = img.clone();
            Pipeline::new()
                .push(Box::new(ConvertNegative {
                    opts,
                    analysis: None,
                }))
                .execute(&mut out);
            let w = out.plane_len();
            [out.data[w - 1], out.data[2 * w - 1], out.data[3 * w - 1]]
        };
        // frame by frame: the shared patch differs a lot
        let (a, b) = (render(&dark, opts), render(&bright, opts));
        assert!((a[1] - b[1]).abs() / a[1].max(b[1]) > 0.3, "{a:?} vs {b:?}");
        // roll reference from both frames' own measures
        let measure = |img: &Image3| analyze(img, &opts).print.unwrap();
        let reference = crate::print::roll_reference(&[measure(&dark), measure(&bright)]);
        let roll = ConvertOptions {
            print_reference: reference,
            ..opts
        };
        let (a, b) = (render(&dark, roll), render(&bright, roll));
        for c in 0..3 {
            assert!((a[c] - b[c]).abs() < 2e-3, "channel {c}: {a:?} vs {b:?}");
        }
        // the brighter scene stays brighter on the roll print
        let mid = |img: &Image3| {
            let mut out = img.clone();
            Pipeline::new()
                .push(Box::new(ConvertNegative {
                    opts: roll,
                    analysis: None,
                }))
                .execute(&mut out);
            out.data[120 + 60] // green, middle of the ramp
        };
        assert!(mid(&bright) > mid(&dark));
    }

    /// Print mode only applies to color negatives: B&W keeps its path.
    #[test]
    fn print_mode_leaves_bw_unchanged() {
        let run = |inversion| {
            let mut img = physical_negative(32, 8, 1, 1.0 / 128.0);
            let opts = ConvertOptions {
                color_model: ColorModel::NegativeBW,
                detect_border: false,
                inversion,
                ..Default::default()
            };
            assert!(!opts.renders_print());
            Pipeline::new()
                .push(Box::new(ConvertNegative {
                    opts,
                    analysis: None,
                }))
                .execute(&mut img);
            img.data
        };
        assert_eq!(run(InversionMode::Print), run(InversionMode::Density));
    }

    #[test]
    fn color_separation_boosts_color_keeps_gray() {
        let run = |sep: f32, x: [f32; 3]| {
            let mut img = Image3::new(1, 1);
            img.data.copy_from_slice(&x);
            separate_and_expose(&mut img, sep, 2.1);
            img.data
        };
        let flat = run(1.0, [0.8, 0.5, 0.4]);
        let sep = run(1.4, [0.8, 0.5, 0.4]);
        assert!(
            sep[0] > flat[0] && sep[2] < flat[2],
            "not more saturated: {flat:?} -> {sep:?}"
        );
        assert_eq!(
            run(1.0, [0.5; 3]),
            run(1.4, [0.5; 3]),
            "a gray must stay unchanged"
        );
    }

    #[test]
    fn bw_inversion_is_increasing() {
        let (w, h, base_rows) = (64usize, 8usize, 1usize);
        let mut img = physical_negative(w, h, base_rows, 1.0 / 128.0);
        let opts = ConvertOptions {
            color_model: ColorModel::NegativeBW,
            detect_border: false,
            auto_tone: false,
            ..Default::default()
        };
        Pipeline::new()
            .push(Box::new(ConvertNegative {
                opts,
                analysis: None,
            }))
            .execute(&mut img);
        let y = 4;
        assert!(
            img.data[y * w + w - 1] > 0.8,
            "the densest must come out white"
        );
        assert!(
            img.data[y * w + 1] < 0.05,
            "the least dense must come out black"
        );
    }

    #[test]
    fn monotone_lut_is_monotone() {
        let pts = [(0.0, 0.03), (0.3, 0.30), (0.65, 0.66), (1.0, 0.97)];
        let lut = monotone_lut(&pts, LUT_SIZE);
        for k in 1..LUT_SIZE {
            assert!(lut[k] >= lut[k - 1] - 1e-6, "not monotone at {k}");
        }
        assert!((lut[0] - 0.03).abs() < 0.02);
        assert!((lut[LUT_SIZE - 1] - 0.97).abs() < 0.03);
    }

    #[test]
    fn compose_luts_shapes_output() {
        // generic profile slightly lightens black (0 -> 0.02)
        let luts = compose_luts(
            Some(film_profile("generic").unwrap()),
            crate::stages::TonePreset::Soft,
        );
        assert!(luts[0][0] > 0.02);
        assert!(luts[2][LUT_SIZE - 1] < 1.0);
    }

    /// AutoTone: the encoded mean must return to ~0.5 (NLP behavior).
    #[test]
    fn auto_tone_centers_midtones() {
        // flat dark image: 0.15 linear -> encoded mean 0.48
        let mut img = Image3::new(16, 16);
        img.data.iter_mut().for_each(|v| *v = 0.15);
        Pipeline::new()
            .push(Box::new(AutoTone))
            .push(Box::new(EncodeOutput))
            .execute(&mut img);
        let mean: f64 = img.data.iter().sum::<f32>() as f64 / img.data.len() as f64;
        assert!((mean - 0.5).abs() < 0.03, "encoded mean = {mean}");
    }
}
