//! Print model: renders a color negative the way an RA-4 print would.
//!
//! The negative stays in density and acts as a filter in front of a
//! parametric paper. Per pixel, channel c in (R, G, B):
//!
//! 1. relative negative density `dn_c = -log10(V_c) - d_min_c`, optionally
//!    unmixed by a 3x3 matrix (`PrintSettings::neg_unmix`);
//! 2. paper log-exposure `logE_c = exposure + light_c - dn_c` (enlarger
//!    filtration expressed as a log-exposure offset per layer);
//! 3. dye amount of each layer through its characteristic curve
//!    `a_c = d_max_c * f(grade * gamma_c * (logE_c - mid_c) / d_max_c)`,
//!    `f` a smooth monotone ramp with a soft toe and a soft shoulder;
//! 4. print density `Dp = M * a` (each dye also absorbs in the other
//!    channels: `M` has a unit diagonal and non-negative off-diagonals);
//! 5. output `10^(-Dp)`, linear, relative to the paper white (1.0).
//!
//! The paper is parametric, not spectral. The built-in papers are fitted to
//! the spectral paper profiles of spektrafilm (files in `papers/`,
//! CC BY-SA 4.0, see `papers/CHANGELOG.txt`); a paper can also be fitted on
//! a chart (`calib`).

use crate::image::Image3;
use crate::pipeline::Stage;
use rayon::prelude::*;

/// Characteristic curve of one paper layer, in density over log10 exposure.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PaperLayer {
    /// Mid-scale contrast: dye density per decade of log-exposure.
    pub gamma: f32,
    /// Maximum dye density of the layer (on its own channel).
    pub d_max: f32,
    /// Log-exposure of the middle of the straight-line part.
    pub mid: f32,
    /// Toe softness (0 = sharp toe), in units of the normalized ramp.
    pub toe: f32,
    /// Shoulder softness (0 = sharp shoulder), in units of the normalized ramp.
    pub shoulder: f32,
}

/// Parametric color paper.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PaperModel {
    /// Layers exposed by the red, green and blue light of the enlarger,
    /// forming the cyan, magenta and yellow dyes.
    pub layers: [PaperLayer; 3],
    /// Dye mixing: `dyes[i][j]` = density in channel i (R, G, B) of a unit
    /// amount of dye j (cyan, magenta, yellow). Unit diagonal.
    pub dyes: [[f32; 3]; 3],
}

/// Built-in paper, with an id for the CLI/GUI.
pub struct PaperPreset {
    pub id: &'static str,
    pub display: &'static str,
    pub model: PaperModel,
    /// Data source to credit (None = Curve's own values).
    pub credit: Option<&'static str>,
}

/// Credit line of the papers derived from spektrafilm (CC BY-SA 4.0).
pub const SPEKTRAFILM_CREDIT: &str = "Paper data derived from spektrafilm by Andrea Volpato \
     (https://github.com/andreavolpato/spektrafilm), CC BY-SA 4.0, modified \
     (fitted to Curve's print model)";

/// Papers fitted to spektrafilm profiles (`tools/spektrafilm_paper.py`),
/// embedded as their JSON files: (id, display name, file).
const SPEKTRAFILM_PAPERS: [(&str, &str, &str); 6] = [
    (
        "kodak-endura-premier",
        "Kodak Endura Premier",
        include_str!("../papers/kodak-endura-premier.json"),
    ),
    (
        "kodak-portra-endura",
        "Kodak Portra Endura",
        include_str!("../papers/kodak-portra-endura.json"),
    ),
    (
        "kodak-supra-endura",
        "Kodak Supra Endura",
        include_str!("../papers/kodak-supra-endura.json"),
    ),
    (
        "kodak-ektacolor-edge",
        "Kodak Ektacolor Edge",
        include_str!("../papers/kodak-ektacolor-edge.json"),
    ),
    (
        "fujifilm-crystal-archive-typeii",
        "Fujifilm Crystal Archive Type II",
        include_str!("../papers/fujifilm-crystal-archive-typeii.json"),
    ),
    (
        "kodak-2383",
        "Kodak Vision 2383 (cinema print film)",
        include_str!("../papers/kodak-2383.json"),
    ),
];

/// Neutral contrast of the default paper per unit of layer D-max: every
/// layer has the same curve shape, scaled by its D-max, so a neutral
/// exposure stays neutral from paper white to D-max.
const NEUTRAL_K: f32 = 1.17;

const fn layer(d_max: f32) -> PaperLayer {
    PaperLayer {
        gamma: NEUTRAL_K * d_max,
        d_max,
        mid: 0.0,
        toe: 0.08,
        shoulder: 0.12,
    }
}

/// Synthetic paper for the tests: hand-set values of the right order for a
/// glossy RA-4 paper (neutral contrast ~2.8, neutral D-max 2.4, mild dye
/// crosstalk). Layer D-max = dyes^-1 * [2.4; 2.4; 2.4], so the paper black
/// is neutral. Not offered to users.
#[cfg(test)]
pub(crate) const TEST_PAPER: PaperModel = PaperModel {
    layers: [layer(2.172), layer(1.937), layer(1.710)],
    dyes: [[1.00, 0.10, 0.02], [0.15, 1.00, 0.08], [0.05, 0.30, 1.00]],
};

/// Id of the default paper, the first built-in one.
pub const DEFAULT_PAPER_ID: &str = "kodak-endura-premier";

/// Built-in papers, fitted to spektrafilm profiles; the default first.
/// Parsed once; a file that fails to parse is a build defect (the tests
/// check every file).
pub fn papers() -> &'static [PaperPreset] {
    static LIST: std::sync::OnceLock<Vec<PaperPreset>> = std::sync::OnceLock::new();
    LIST.get_or_init(|| {
        let mut list = Vec::with_capacity(SPEKTRAFILM_PAPERS.len());
        for (id, display, text) in SPEKTRAFILM_PAPERS {
            match PaperModel::from_json(text) {
                Ok(model) => list.push(PaperPreset {
                    id,
                    display,
                    model,
                    credit: Some(SPEKTRAFILM_CREDIT),
                }),
                Err(e) => debug_assert!(false, "embedded paper {id}: {e}"),
            }
        }
        list
    })
}

pub fn paper(id: &str) -> Option<&'static PaperPreset> {
    papers().iter().find(|p| p.id == id)
}

/// The default paper model (`DEFAULT_PAPER_ID`).
pub fn default_paper() -> PaperModel {
    paper(DEFAULT_PAPER_ID)
        .or(papers().first())
        .expect("built-in papers")
        .model
}

/// Print-time settings: what a printer adjusts at the enlarger.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PrintSettings {
    /// Overall paper exposure, log10 (+0.3 = one stop more = darker print).
    pub exposure: f32,
    /// Contrast multiplier of the paper (paper grade), 1.0 = nominal.
    pub grade: f32,
    /// Per-layer log-exposure offset (R, G, B light). Subtractive filtration
    /// in density is the opposite sign: more yellow filter = less blue light.
    pub light: [f32; 3],
    /// Negative unmixing in density, applied before printing (identity = none).
    pub neg_unmix: [[f32; 3]; 3],
}

pub const IDENTITY3: [[f32; 3]; 3] = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

impl Default for PrintSettings {
    fn default() -> Self {
        PrintSettings {
            exposure: 0.0,
            grade: 1.0,
            light: [0.0; 3],
            neg_unmix: IDENTITY3,
        }
    }
}

/// Print density for a 18 % gray, the usual neutral aim.
pub const MID_GRAY_DENSITY: f32 = 0.745;

#[inline]
pub fn mat_vec(m: &[[f32; 3]; 3], v: [f32; 3]) -> [f32; 3] {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}

/// Density-domain matrix that offsets the paper's dye crosstalk, as the
/// interimage effects of a real color negative do. In the straight part of
/// the curves the print density moves by `M · diag(gamma) · dlogE`; feeding
/// `diag(gamma)^-1 · M^-1 · diag(gamma)` before the paper cancels `M` there.
/// Each row is scaled to sum 1, so equal densities (a neutral) stay equal
/// and the filtration is unchanged. `strength` blends from the identity
/// (0 = raw paper, muted colors) to the full compensation (1).
pub fn dye_compensation(paper: &PaperModel, strength: f32) -> [[f32; 3]; 3] {
    if strength == 0.0 {
        return IDENTITY3;
    }
    let Some(inv) = invert3(&paper.dyes) else {
        return IDENTITY3;
    };
    let g = paper.layers.map(|l| l.gamma.max(1e-3));
    let mut c = IDENTITY3;
    for (i, row) in c.iter_mut().enumerate() {
        for (j, v) in row.iter_mut().enumerate() {
            let full = inv[i][j] * g[j] / g[i];
            *v = IDENTITY3[i][j] + strength * (full - IDENTITY3[i][j]);
        }
        let sum: f32 = row.iter().sum();
        if sum.abs() > 1e-3 {
            row.iter_mut().for_each(|v| *v /= sum);
        }
    }
    c
}

/// Inverse of a 3x3 matrix, `None` when singular.
pub fn invert3(m: &[[f32; 3]; 3]) -> Option<[[f32; 3]; 3]> {
    let [[a, b, c], [d, e, f], [g, h, i]] = *m;
    let co = [
        e * i - f * h,
        -(d * i - f * g),
        d * h - e * g,
        -(b * i - c * h),
        a * i - c * g,
        -(a * h - b * g),
        b * f - c * e,
        -(a * f - c * d),
        a * e - b * d,
    ];
    let det = a * co[0] + b * co[1] + c * co[2];
    if det.abs() < 1e-9 {
        return None;
    }
    let k = 1.0 / det;
    Some([
        [co[0] * k, co[3] * k, co[6] * k],
        [co[1] * k, co[4] * k, co[7] * k],
        [co[2] * k, co[5] * k, co[8] * k],
    ])
}

/// Softplus with width `w` (w -> 0 gives max(x, 0)).
#[inline]
fn softplus(x: f32, w: f32) -> f32 {
    if w <= 1e-6 {
        return x.max(0.0);
    }
    let z = x / w;
    if z > 20.0 {
        x
    } else {
        w * z.exp().ln_1p()
    }
}

/// Normalized ramp, 0 -> 1, slope 1 between x = -0.5 and 0.5, with a soft
/// toe (width `toe`) and a soft shoulder (width `shoulder`). Strictly
/// increasing for widths > 0: the toe is a softplus, the shoulder a soft
/// minimum with 1 applied on top of it.
#[inline]
pub fn ramp(x: f32, toe: f32, shoulder: f32) -> f32 {
    let soft_min1 = |g: f32| g - softplus(g - 1.0, shoulder);
    let lo = soft_min1(0.0);
    let g = softplus(x + 0.5, toe);
    ((soft_min1(g) - lo) / (1.0 - lo)).clamp(0.0, 1.0)
}

/// Dye density of a layer for a paper log-exposure.
#[inline]
pub fn layer_response(l: &PaperLayer, grade: f32, log_e: f32) -> f32 {
    let x = grade * l.gamma * (log_e - l.mid) / l.d_max;
    l.d_max * ramp(x, l.toe, l.shoulder)
}

/// Log-exposure that gives dye density `a` (bisection; `a` clamped inside
/// the curve's open range).
pub fn inverse_layer_response(l: &PaperLayer, grade: f32, a: f32) -> f32 {
    let a = a.clamp(1e-4 * l.d_max, (1.0 - 1e-4) * l.d_max);
    let span = 0.5 + 20.0 * l.toe.max(l.shoulder) + 1.0;
    let scale = l.d_max / (grade * l.gamma).max(1e-4);
    let (mut lo, mut hi) = (l.mid - span * scale, l.mid + span * scale);
    for _ in 0..60 {
        let m = 0.5 * (lo + hi);
        if layer_response(l, grade, m) < a {
            lo = m;
        } else {
            hi = m;
        }
    }
    0.5 * (lo + hi)
}

/// Prints one pixel. Input: relative negative densities (already unmixed).
/// Output: linear reflectance relative to the paper white.
#[inline]
pub fn print_pixel(paper: &PaperModel, s: &PrintSettings, dn: [f32; 3]) -> [f32; 3] {
    let mut a = [0f32; 3];
    for c in 0..3 {
        let log_e = s.exposure + s.light[c] - dn[c];
        a[c] = layer_response(&paper.layers[c], s.grade, log_e);
    }
    let dp = mat_vec(&paper.dyes, a);
    [10f32.powf(-dp[0]), 10f32.powf(-dp[1]), 10f32.powf(-dp[2])]
}

/// Per-layer response LUT over log-exposure (linear interpolation).
struct ResponseLut {
    lo: f32,
    inv_step: f32,
    table: Vec<f32>,
}

const LUT_SIZE: usize = 4096;

impl ResponseLut {
    fn new(l: &PaperLayer, grade: f32) -> Self {
        // past these bounds the ramp is within ~1e-6 of 0 or 1
        let w = 0.5 + 14.0 * l.toe.max(l.shoulder) + 0.1;
        let scale = l.d_max / (grade * l.gamma).max(1e-4);
        let lo = l.mid - w * scale;
        let hi = l.mid + w * scale;
        let step = (hi - lo) / (LUT_SIZE - 1) as f32;
        let table = (0..LUT_SIZE)
            .map(|i| layer_response(l, grade, lo + i as f32 * step))
            .collect();
        ResponseLut {
            lo,
            inv_step: 1.0 / step,
            table,
        }
    }

    #[inline]
    fn eval(&self, log_e: f32) -> f32 {
        let t = (log_e - self.lo) * self.inv_step;
        if t <= 0.0 {
            return self.table[0];
        }
        let i = t as usize;
        if i >= LUT_SIZE - 1 {
            return self.table[LUT_SIZE - 1];
        }
        let f = t - i as f32;
        self.table[i] + f * (self.table[i + 1] - self.table[i])
    }
}

/// Pipeline stage. Input: linear negative transmittance (after Linearize),
/// output: linear print reflectance relative to the paper white.
pub struct PrintStage {
    pub paper: PaperModel,
    pub settings: PrintSettings,
    /// Film-base density per channel (`FilmAnalysis::d_min`).
    pub d_min: [f32; 3],
}

impl Stage for PrintStage {
    fn name(&self) -> &'static str {
        "print"
    }

    fn run(&self, img: &mut Image3) {
        let n = img.plane_len();
        if n == 0 {
            return;
        }
        let s = &self.settings;
        let luts: Vec<ResponseLut> = self
            .paper
            .layers
            .iter()
            .map(|l| ResponseLut::new(l, s.grade))
            .collect();
        let offs = [
            s.exposure + s.light[0],
            s.exposure + s.light[1],
            s.exposure + s.light[2],
        ];
        let d_min = self.d_min;
        let unmix = s.neg_unmix;
        let unmix_on = unmix != IDENTITY3;
        let dyes = self.paper.dyes;

        let (rp, rest) = img.data.split_at_mut(n);
        let (gp, bp) = rest.split_at_mut(n);
        rp.par_iter_mut()
            .zip(gp.par_iter_mut())
            .zip(bp.par_iter_mut())
            .for_each(|((r, g), b)| {
                let mut dn = [
                    -r.clamp(1e-6, 1.0).log10() - d_min[0],
                    -g.clamp(1e-6, 1.0).log10() - d_min[1],
                    -b.clamp(1e-6, 1.0).log10() - d_min[2],
                ];
                if unmix_on {
                    dn = mat_vec(&unmix, dn);
                }
                let a = [
                    luts[0].eval(offs[0] - dn[0]),
                    luts[1].eval(offs[1] - dn[1]),
                    luts[2].eval(offs[2] - dn[2]),
                ];
                let dp = mat_vec(&dyes, a);
                *r = 10f32.powf(-dp[0]);
                *g = 10f32.powf(-dp[1]);
                *b = 10f32.powf(-dp[2]);
            });
    }
}

/// Reference negative density for the automatic filtration: weighted mean
/// of the relative densities around a quantile of the mean density
/// (0.5 = midtones), like `zone_wb` does on the positive.
pub fn reference_density(img: &Image3, d_min: [f32; 3], anchor_q: f32) -> [f32; 3] {
    let n = img.plane_len();
    if n == 0 {
        return [0.0; 3];
    }
    let stride = (n / 1_000_000).max(1);
    let (rp, gp, bp) = img.planes();
    let px: Vec<[f32; 3]> = (0..n)
        .step_by(stride)
        .map(|i| {
            [
                -rp[i].clamp(1e-6, 1.0).log10() - d_min[0],
                -gp[i].clamp(1e-6, 1.0).log10() - d_min[1],
                -bp[i].clamp(1e-6, 1.0).log10() - d_min[2],
            ]
        })
        .collect();
    let mut means: Vec<f32> = px.iter().map(|d| (d[0] + d[1] + d[2]) / 3.0).collect();
    let k = ((means.len() - 1) as f32 * anchor_q.clamp(0.0, 1.0)).round() as usize;
    let (_, anchor, _) = means.select_nth_unstable_by(k, |a, b| a.total_cmp(b));
    let anchor = *anchor;
    let sigma = 0.08f32;
    let (mut sw, mut sd) = (0f64, [0f64; 3]);
    for d in &px {
        let m = (d[0] + d[1] + d[2]) / 3.0;
        let w = (-((m - anchor) / sigma).powi(2)).exp() as f64;
        sw += w;
        for c in 0..3 {
            sd[c] += w * d[c] as f64;
        }
    }
    if sw <= 1e-12 {
        return [anchor; 3];
    }
    [
        (sd[0] / sw) as f32,
        (sd[1] / sw) as f32,
        (sd[2] / sw) as f32,
    ]
}

/// Layer balance: per-channel factor `k_c` such that `k_c * dn_c ~ dn_g`,
/// least-squares slope through the film base (dn = 0) over the image. Uses
/// every density of the frame rather than its extremes, so it depends far
/// less on the scene than a ratio of D-max estimates. Clamped to 0.5..2.
pub fn layer_balance(img: &Image3, d_min: [f32; 3]) -> [f32; 3] {
    let n = img.plane_len();
    if n == 0 {
        return [1.0; 3];
    }
    let stride = (n / 1_000_000).max(1);
    let (rp, gp, bp) = img.planes();
    let (mut gc, mut cc) = ([0f64; 3], [0f64; 3]);
    for i in (0..n).step_by(stride) {
        let d = [
            -rp[i].clamp(1e-6, 1.0).log10() - d_min[0],
            -gp[i].clamp(1e-6, 1.0).log10() - d_min[1],
            -bp[i].clamp(1e-6, 1.0).log10() - d_min[2],
        ];
        for c in 0..3 {
            gc[c] += (d[1] * d[c]) as f64;
            cc[c] += (d[c] * d[c]) as f64;
        }
    }
    let mut k = [1f32; 3];
    for c in [0, 2] {
        if cc[c] > 1e-9 {
            k[c] = ((gc[c] / cc[c]) as f32).clamp(0.5, 2.0);
        }
    }
    k
}

/// What the print rendering measures on the negative itself.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PrintMeasure {
    /// Layer balance, see [`layer_balance`].
    pub balance: [f32; 3],
    /// Reference density of the automatic filtration (midtones), see
    /// [`reference_density`].
    pub dn_ref: [f32; 3],
}

/// Measures a linear negative (after `Linearize`) for the print rendering.
pub fn measure_print(img: &Image3, d_min: [f32; 3]) -> PrintMeasure {
    PrintMeasure {
        balance: layer_balance(img, d_min),
        dn_ref: reference_density(img, d_min, 0.5),
    }
}

/// Roll reference: per-component median of the measures of the frames of a
/// roll (robust to a few atypical frames: a sunset, a night shot). `None`
/// for an empty roll.
pub fn roll_reference(frames: &[PrintMeasure]) -> Option<PrintMeasure> {
    if frames.is_empty() {
        return None;
    }
    let median = |get: &dyn Fn(&PrintMeasure) -> f32| {
        let mut v: Vec<f32> = frames.iter().map(get).collect();
        v.sort_by(|a, b| a.total_cmp(b));
        let k = v.len() / 2;
        if v.len() % 2 == 1 {
            v[k]
        } else {
            0.5 * (v[k - 1] + v[k])
        }
    };
    Some(PrintMeasure {
        balance: std::array::from_fn(|c| median(&|m| m.balance[c])),
        dn_ref: std::array::from_fn(|c| median(&|m| m.dn_ref[c])),
    })
}

/// Automatic filtration: finds `exposure` and `light` so that the reference
/// negative density `dn_ref` prints as a neutral of density `target`.
/// With `lock_red`, the red light stays at 0 and the exposure absorbs it
/// (lab practice: cyan filtration fixed). Returns `None` when the dye
/// matrix is singular or the target is out of the paper's range.
pub fn auto_lights(
    paper: &PaperModel,
    settings: &PrintSettings,
    dn_ref: [f32; 3],
    target: f32,
    lock_red: bool,
) -> Option<(f32, [f32; 3])> {
    lights_for_density(paper, settings, dn_ref, [target; 3], lock_red)
}

/// Filtration that prints the negative density `dn_ref` (before unmixing)
/// at the print density `target` (R, G, B), not necessarily neutral.
/// See [`auto_lights`].
pub fn lights_for_density(
    paper: &PaperModel,
    settings: &PrintSettings,
    dn_ref: [f32; 3],
    target: [f32; 3],
    lock_red: bool,
) -> Option<(f32, [f32; 3])> {
    let inv = invert3(&paper.dyes)?;
    let a = mat_vec(&inv, target);
    let mut log_e = [0f32; 3];
    for c in 0..3 {
        let l = &paper.layers[c];
        if !(a[c] > 0.0 && a[c] < l.d_max) {
            return None;
        }
        log_e[c] = inverse_layer_response(l, settings.grade, a[c]);
    }
    let dn = mat_vec(&settings.neg_unmix, dn_ref);
    // logE_c = exposure + light_c - dn_c
    let need = [log_e[0] + dn[0], log_e[1] + dn[1], log_e[2] + dn[2]];
    let exposure = if lock_red {
        need[0]
    } else {
        (need[0] + need[1] + need[2]) / 3.0
    };
    Some((
        exposure,
        [need[0] - exposure, need[1] - exposure, need[2] - exposure],
    ))
}

// ---------------------------------------------------------------------------
// Paper files (JSON)
// ---------------------------------------------------------------------------

/// Largest paper file accepted (a paper is a few hundred bytes; a full
/// `calib --out` report a few kilobytes).
pub const MAX_PAPER_BYTES: usize = 1 << 20;

impl PaperModel {
    /// JSON form: `{"layers": [{gamma, d_max, mid, toe, shoulder} x3],
    /// "dyes": [[..3] x3]}`. Layers and dye rows in R, G, B order.
    pub fn to_json(&self) -> String {
        let layers: Vec<String> = self
            .layers
            .iter()
            .map(|l| {
                format!(
                    "    {{\"gamma\": {:.5}, \"d_max\": {:.5}, \"mid\": {:.5}, \"toe\": {:.5}, \"shoulder\": {:.5}}}",
                    l.gamma, l.d_max, l.mid, l.toe, l.shoulder
                )
            })
            .collect();
        let dyes: Vec<String> = self
            .dyes
            .iter()
            .map(|r| format!("[{:.5}, {:.5}, {:.5}]", r[0], r[1], r[2]))
            .collect();
        format!(
            "{{\n  \"layers\": [\n{}\n  ],\n  \"dyes\": [{}]\n}}\n",
            layers.join(",\n"),
            dyes.join(", ")
        )
    }

    /// Reads a paper from JSON: either a paper object (see [`to_json`]) or a
    /// `curve calib --model print --fit --out` report, whose fitted paper is
    /// at `print_fit.paper`. Values are checked against physical bounds.
    ///
    /// [`to_json`]: PaperModel::to_json
    pub fn from_json(text: &str) -> Result<PaperModel, String> {
        if text.len() > MAX_PAPER_BYTES {
            return Err(format!("paper file larger than {MAX_PAPER_BYTES} bytes"));
        }
        let root = json::parse(text)?;
        let obj = match root.get("print_fit").and_then(|f| f.get("paper")) {
            Some(p) => p,
            None => &root,
        };
        let layers = obj
            .get("layers")
            .and_then(json::Value::array)
            .ok_or("missing \"layers\" array")?;
        if layers.len() != 3 {
            return Err(format!(
                "\"layers\": expected 3 entries, got {}",
                layers.len()
            ));
        }
        // every field is overwritten below
        let mut paper = PaperModel {
            layers: [layer(1.0); 3],
            dyes: IDENTITY3,
        };
        for (c, (l, v)) in paper.layers.iter_mut().zip(layers).enumerate() {
            let field = |name: &str| {
                v.get(name)
                    .and_then(json::Value::number)
                    .ok_or(format!("layers[{c}]: missing number \"{name}\""))
            };
            *l = PaperLayer {
                gamma: field("gamma")?,
                d_max: field("d_max")?,
                mid: match v.get("mid") {
                    Some(m) => m
                        .number()
                        .ok_or(format!("layers[{c}]: \"mid\" is not a number"))?,
                    None => 0.0,
                },
                toe: field("toe")?,
                shoulder: field("shoulder")?,
            };
        }
        let rows = obj
            .get("dyes")
            .and_then(json::Value::array)
            .ok_or("missing \"dyes\" array")?;
        if rows.len() != 3 {
            return Err(format!("\"dyes\": expected 3 rows, got {}", rows.len()));
        }
        for (i, row) in rows.iter().enumerate() {
            let vals = row.array().ok_or(format!("dyes[{i}] is not an array"))?;
            if vals.len() != 3 {
                return Err(format!("dyes[{i}]: expected 3 values, got {}", vals.len()));
            }
            for (j, v) in vals.iter().enumerate() {
                paper.dyes[i][j] = v
                    .number()
                    .ok_or(format!("dyes[{i}][{j}] is not a number"))?;
            }
        }
        paper.validate()?;
        Ok(paper)
    }

    /// Physical bounds: a paper outside them would print garbage (or not
    /// at all). Wider than the fit bounds, to accept hand-made papers.
    pub fn validate(&self) -> Result<(), String> {
        let check = |what: String, v: f32, lo: f32, hi: f32| {
            if v.is_finite() && (lo..=hi).contains(&v) {
                Ok(())
            } else {
                Err(format!("{what} = {v} out of range {lo}..{hi}"))
            }
        };
        for (c, l) in self.layers.iter().enumerate() {
            check(format!("layers[{c}].gamma"), l.gamma, 0.1, 10.0)?;
            check(format!("layers[{c}].d_max"), l.d_max, 0.3, 4.0)?;
            check(format!("layers[{c}].mid"), l.mid, -3.0, 3.0)?;
            check(format!("layers[{c}].toe"), l.toe, 0.0, 1.0)?;
            check(format!("layers[{c}].shoulder"), l.shoulder, 0.0, 1.0)?;
        }
        for i in 0..3 {
            for j in 0..3 {
                let (lo, hi) = if i == j { (0.5, 2.0) } else { (0.0, 1.0) };
                check(format!("dyes[{i}][{j}]"), self.dyes[i][j], lo, hi)?;
            }
        }
        if invert3(&self.dyes).is_none() {
            return Err("dye matrix is singular".into());
        }
        Ok(())
    }
}

/// Minimal JSON reader (objects, arrays, numbers, strings, literals), enough
/// for paper files; no dependency.
mod json {
    pub enum Value {
        /// string, boolean or null: skipped (a paper never reads them)
        Other,
        Number(f64),
        Array(Vec<Value>),
        Object(Vec<(String, Value)>),
    }

    impl Value {
        pub fn get(&self, key: &str) -> Option<&Value> {
            match self {
                Value::Object(kv) => kv.iter().find(|(k, _)| k == key).map(|(_, v)| v),
                _ => None,
            }
        }
        pub fn array(&self) -> Option<&[Value]> {
            match self {
                Value::Array(a) => Some(a),
                _ => None,
            }
        }
        pub fn number(&self) -> Option<f32> {
            match self {
                Value::Number(n) => Some(*n as f32),
                _ => None,
            }
        }
    }

    const MAX_DEPTH: usize = 32;

    struct Parser<'a> {
        b: &'a [u8],
        i: usize,
    }

    pub fn parse(text: &str) -> Result<Value, String> {
        let mut p = Parser {
            b: text.as_bytes(),
            i: 0,
        };
        let v = p.value(0)?;
        p.ws();
        if p.i != p.b.len() {
            return Err(p.err("trailing characters"));
        }
        Ok(v)
    }

    impl Parser<'_> {
        fn err(&self, what: &str) -> String {
            format!("invalid JSON at byte {}: {what}", self.i)
        }
        fn ws(&mut self) {
            while self.i < self.b.len() && self.b[self.i].is_ascii_whitespace() {
                self.i += 1;
            }
        }
        fn eat(&mut self, c: u8) -> Result<(), String> {
            self.ws();
            if self.b.get(self.i) == Some(&c) {
                self.i += 1;
                Ok(())
            } else {
                Err(self.err(&format!("expected '{}'", c as char)))
            }
        }
        fn value(&mut self, depth: usize) -> Result<Value, String> {
            if depth > MAX_DEPTH {
                return Err(self.err("nested too deep"));
            }
            self.ws();
            match self.b.get(self.i) {
                Some(b'{') => {
                    self.i += 1;
                    let mut kv = Vec::new();
                    self.ws();
                    if self.b.get(self.i) == Some(&b'}') {
                        self.i += 1;
                        return Ok(Value::Object(kv));
                    }
                    loop {
                        self.ws();
                        let k = self.string()?;
                        self.eat(b':')?;
                        kv.push((k, self.value(depth + 1)?));
                        self.ws();
                        match self.b.get(self.i) {
                            Some(b',') => self.i += 1,
                            Some(b'}') => {
                                self.i += 1;
                                return Ok(Value::Object(kv));
                            }
                            _ => return Err(self.err("expected ',' or '}'")),
                        }
                    }
                }
                Some(b'[') => {
                    self.i += 1;
                    let mut a = Vec::new();
                    self.ws();
                    if self.b.get(self.i) == Some(&b']') {
                        self.i += 1;
                        return Ok(Value::Array(a));
                    }
                    loop {
                        a.push(self.value(depth + 1)?);
                        self.ws();
                        match self.b.get(self.i) {
                            Some(b',') => self.i += 1,
                            Some(b']') => {
                                self.i += 1;
                                return Ok(Value::Array(a));
                            }
                            _ => return Err(self.err("expected ',' or ']'")),
                        }
                    }
                }
                Some(b'"') => self.string().map(|_| Value::Other),
                Some(b't') => self.literal("true"),
                Some(b'f') => self.literal("false"),
                Some(b'n') => self.literal("null"),
                Some(c) if *c == b'-' || c.is_ascii_digit() => self.number(),
                _ => Err(self.err("expected a value")),
            }
        }
        fn literal(&mut self, word: &str) -> Result<Value, String> {
            if self.b[self.i..].starts_with(word.as_bytes()) {
                self.i += word.len();
                Ok(Value::Other)
            } else {
                Err(self.err("unknown literal"))
            }
        }
        fn number(&mut self) -> Result<Value, String> {
            let start = self.i;
            while self.i < self.b.len()
                && matches!(
                    self.b[self.i],
                    b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9'
                )
            {
                self.i += 1;
            }
            std::str::from_utf8(&self.b[start..self.i])
                .ok()
                .and_then(|t| t.parse::<f64>().ok())
                .filter(|n| n.is_finite())
                .map(Value::Number)
                .ok_or_else(|| self.err("bad number"))
        }
        fn string(&mut self) -> Result<String, String> {
            if self.b.get(self.i) != Some(&b'"') {
                return Err(self.err("expected a string"));
            }
            self.i += 1;
            let mut out = Vec::new();
            loop {
                match self.b.get(self.i) {
                    None => return Err(self.err("unterminated string")),
                    Some(b'"') => {
                        self.i += 1;
                        return String::from_utf8(out).map_err(|_| self.err("invalid UTF-8"));
                    }
                    Some(b'\\') => {
                        // escapes are kept verbatim (keys and values we read are plain ASCII)
                        out.push(b'\\');
                        out.push(
                            *self
                                .b
                                .get(self.i + 1)
                                .ok_or_else(|| self.err("bad escape"))?,
                        );
                        self.i += 2;
                    }
                    Some(&c) => {
                        out.push(c);
                        self.i += 1;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GRADES: [f32; 3] = [0.7, 1.0, 1.4];

    #[test]
    fn ramp_is_monotone_and_bounded() {
        for &(t, s) in &[(0.0, 0.0), (0.08, 0.12), (0.3, 0.05), (0.02, 0.5)] {
            let mut prev = -1.0f32;
            for i in 0..=4000 {
                let x = -6.0 + i as f32 * 0.003;
                let y = ramp(x, t, s);
                assert!((0.0..=1.0).contains(&y), "out of range: f({x})={y}");
                assert!(y >= prev - 1e-6, "not monotone at x={x} (t={t}, s={s})");
                prev = y;
            }
            assert!(ramp(-6.0, t, s) < 1e-3);
            assert!(ramp(6.0, t, s) > 1.0 - 1e-3);
        }
        // straight line in the middle: slope ~1 at x = 0 with soft ends
        let d = (ramp(0.01, 0.08, 0.12) - ramp(-0.01, 0.08, 0.12)) / 0.02;
        assert!((d - 1.0).abs() < 0.05, "mid slope {d}");
    }

    #[test]
    fn inverse_response_roundtrip() {
        for l in &TEST_PAPER.layers {
            for &g in &GRADES {
                for k in 1..20 {
                    let a = l.d_max * k as f32 / 20.0;
                    let e = inverse_layer_response(l, g, a);
                    let back = layer_response(l, g, e);
                    assert!((back - a).abs() < 1e-4, "a={a} back={back} grade={g}");
                }
            }
        }
    }

    /// A denser negative (brighter scene) must give a brighter print, on
    /// every channel, despite the dye crosstalk.
    #[test]
    fn denser_negative_prints_brighter() {
        let s = PrintSettings::default();
        let mut prev = [0f32; 3];
        for i in 0..=300 {
            let d = -0.5 + i as f32 * 0.01;
            let out = print_pixel(&TEST_PAPER, &s, [d; 3]);
            for c in 0..3 {
                assert!(out[c] >= prev[c] - 1e-6, "channel {c} decreased at dn={d}");
                assert!((0.0..=1.0).contains(&out[c]));
            }
            prev = out;
        }
        // full range: deep black to paper white
        let black = print_pixel(&TEST_PAPER, &s, [-0.5; 3]);
        let white = print_pixel(&TEST_PAPER, &s, [2.5; 3]);
        assert!(black.iter().all(|&v| v < 0.02), "black {black:?}");
        assert!(white.iter().all(|&v| v > 0.95), "white {white:?}");
    }

    /// In the straight-line part, with an identity dye matrix, log10 of the
    /// output is linear in the negative density with slope grade * gamma.
    #[test]
    fn straight_line_slope_is_grade_times_gamma() {
        let mut paper = TEST_PAPER;
        paper.dyes = IDENTITY3;
        for &g in &GRADES {
            let s = PrintSettings {
                grade: g,
                ..Default::default()
            };
            let lo = print_pixel(&paper, &s, [-0.05; 3]);
            let hi = print_pixel(&paper, &s, [0.05; 3]);
            for c in 0..3 {
                let slope = (hi[c].log10() - lo[c].log10()) / 0.1;
                let want = g * paper.layers[c].gamma;
                assert!(
                    (slope - want).abs() / want < 0.03,
                    "c={c} slope={slope} want={want}"
                );
            }
        }
    }

    /// With an identity dye matrix, the green light only moves green.
    #[test]
    fn light_acts_on_its_own_layer() {
        let mut paper = TEST_PAPER;
        paper.dyes = IDENTITY3;
        let base = print_pixel(&paper, &PrintSettings::default(), [0.4; 3]);
        let s = PrintSettings {
            light: [0.0, 0.1, 0.0],
            ..Default::default()
        };
        let out = print_pixel(&paper, &s, [0.4; 3]);
        assert_eq!(out[0], base[0]);
        assert_eq!(out[2], base[2]);
        assert!(
            out[1] < base[1],
            "more green light = more magenta = less green"
        );
    }

    /// Negative of a gray wedge: per-layer film-base densities differ (orange
    /// mask), layer gammas are balanced as on a real C-41 film.
    fn gray_wedge_negative(w: usize, d_min: [f32; 3], gamma: [f32; 3]) -> Image3 {
        let mut img = Image3::new(w as u32, 1);
        let n = w;
        for x in 0..w {
            let log_h = 2.1 * x as f32 / (w - 1) as f32; // 7 stops of scene
            for c in 0..3 {
                img.data[c * n + x] = 10f32.powf(-(d_min[c] + gamma[c] * log_h));
            }
        }
        img
    }

    /// Built-in papers: every embedded file parses and validates, ids are
    /// unique, the spektrafilm-derived ones carry their credit, and with the
    /// automatic filtration each prints a gray wedge close to neutral over
    /// the midtones (real papers are not perfectly neutral at the ends).
    #[test]
    fn built_in_papers_load_and_print_gray() {
        let list = papers();
        assert_eq!(
            list.len(),
            SPEKTRAFILM_PAPERS.len(),
            "a paper failed to parse"
        );
        assert_eq!(list[0].id, DEFAULT_PAPER_ID);
        for (i, p) in list.iter().enumerate() {
            p.model
                .validate()
                .unwrap_or_else(|e| panic!("{}: {e}", p.id));
            assert!(
                list[..i].iter().all(|q| q.id != p.id),
                "duplicate id {}",
                p.id
            );
            assert!(p.credit.is_some(), "{}", p.id);
        }
        let d_min = [0.25f32, 0.65, 0.90];
        let w = 256;
        let neg = gray_wedge_negative(w, d_min, [0.6; 3]);
        let dn_ref = reference_density(&neg, d_min, 0.5);
        for p in list {
            let base = PrintSettings::default();
            let (exposure, light) =
                auto_lights(&p.model, &base, dn_ref, MID_GRAY_DENSITY, true).unwrap();
            let settings = PrintSettings {
                exposure,
                light,
                ..base
            };
            let mut img = neg.clone();
            PrintStage {
                paper: p.model,
                settings,
                d_min,
            }
            .run(&mut img);
            let mut worst = 0f32;
            let mut prev = f32::MIN; // denser negative = lighter print
            for x in 0..w {
                let v = [img.data[x], img.data[w + x], img.data[2 * w + x]];
                let mean = (v[0] + v[1] + v[2]) / 3.0;
                assert!(mean >= prev - 1e-5, "{}: not monotone at x={x}", p.id);
                prev = mean;
                // midtones: print density about 0.3 to 1.5
                if (0.03..=0.5).contains(&mean) {
                    let spread = v.iter().fold(0f32, |m, &c| m.max((c - mean).abs())) / mean;
                    worst = worst.max(spread);
                }
            }
            assert!(worst < 0.08, "{}: midtone cast {worst}", p.id);
        }
    }

    #[test]
    fn auto_lights_prints_the_wedge_neutral() {
        let d_min = [0.25f32, 0.65, 0.90];
        let w = 256;
        let neg = gray_wedge_negative(w, d_min, [0.6; 3]);
        let dn_ref = reference_density(&neg, d_min, 0.5);
        for &lock in &[false, true] {
            for &g in &GRADES {
                let base = PrintSettings {
                    grade: g,
                    ..Default::default()
                };
                let (exposure, light) =
                    auto_lights(&TEST_PAPER, &base, dn_ref, MID_GRAY_DENSITY, lock).unwrap();
                if lock {
                    assert_eq!(light[0], 0.0);
                }
                let settings = PrintSettings {
                    exposure,
                    light,
                    ..base
                };
                // reference point: neutral at the aimed density
                let p = print_pixel(&TEST_PAPER, &settings, dn_ref);
                for (c, v) in p.iter().enumerate() {
                    let d = -v.log10();
                    assert!((d - MID_GRAY_DENSITY).abs() < 2e-3, "grade={g} c={c} d={d}");
                }
                // whole wedge: neutral from paper white to D-max (chroma < 1 %)
                let mut img = neg.clone();
                PrintStage {
                    paper: TEST_PAPER,
                    settings,
                    d_min,
                }
                .run(&mut img);
                for x in 0..w {
                    let v = [img.data[x], img.data[w + x], img.data[2 * w + x]];
                    let mean = (v[0] + v[1] + v[2]) / 3.0;
                    if !(0.005..=0.95).contains(&mean) {
                        continue; // print black / paper white
                    }
                    let spread = v.iter().fold(0f32, |m, &c| m.max((c - mean).abs())) / mean;
                    assert!(spread < 0.01, "grade={g} x={x} not neutral: {v:?}");
                }
            }
        }
    }

    #[test]
    fn stage_matches_pixel_function() {
        let d_min = [0.25f32, 0.65, 0.90];
        let neg = gray_wedge_negative(97, d_min, [0.62, 0.60, 0.55]);
        let settings = PrintSettings {
            exposure: 0.4,
            grade: 1.2,
            light: [0.0, -0.05, 0.08],
            neg_unmix: [
                [1.05, -0.03, -0.02],
                [-0.04, 1.06, -0.02],
                [-0.01, -0.05, 1.06],
            ],
        };
        let mut img = neg.clone();
        PrintStage {
            paper: TEST_PAPER,
            settings,
            d_min,
        }
        .run(&mut img);
        let n = 97;
        for i in 0..n {
            let v = [neg.data[i], neg.data[n + i], neg.data[2 * n + i]];
            let mut dn = [0f32; 3];
            for c in 0..3 {
                dn[c] = -v[c].log10() - d_min[c];
            }
            let want = print_pixel(&TEST_PAPER, &settings, mat_vec(&settings.neg_unmix, dn));
            for (c, w) in want.iter().enumerate() {
                let got = img.data[c * n + i];
                assert!((got - w).abs() < 1e-3, "i={i} c={c} got={got} want={w}");
            }
        }
    }

    #[test]
    fn paper_json_roundtrip() {
        let mut p = TEST_PAPER;
        p.layers[1].mid = -0.12;
        p.dyes[2][1] = 0.27;
        let back = PaperModel::from_json(&p.to_json()).unwrap();
        for c in 0..3 {
            let (a, b) = (p.layers[c], back.layers[c]);
            for (x, y) in [
                (a.gamma, b.gamma),
                (a.d_max, b.d_max),
                (a.mid, b.mid),
                (a.toe, b.toe),
                (a.shoulder, b.shoulder),
            ] {
                assert!((x - y).abs() < 1e-5);
            }
            for j in 0..3 {
                assert!((p.dyes[c][j] - back.dyes[c][j]).abs() < 1e-5);
            }
        }
    }

    /// A `calib --out` report is accepted: the paper is read at print_fit.paper.
    #[test]
    fn paper_json_from_calib_report() {
        let report = format!(
            "{{\n  \"patches\": [{{\"name\": \"dark skin\", \"de00\": 0.1, \"ok\": true, \"x\": null}}],\n  \"mean\": 0.4,\n  \"print_fit\": {{\"mean_after\": 0.4, \"paper\": {}}}\n}}",
            TEST_PAPER.to_json()
        );
        let p = PaperModel::from_json(&report).unwrap();
        assert!((p.layers[0].d_max - TEST_PAPER.layers[0].d_max).abs() < 1e-5);
    }

    #[test]
    fn paper_json_rejects_bad_input() {
        let good = TEST_PAPER.to_json();
        let cases = [
            ("", "empty"),
            ("{", "truncated"),
            ("[1, 2]", "not an object"),
            (&good[..good.len() / 2], "cut in half"),
            (&good.replacen("\"gamma\"", "\"gamme\"", 1), "missing field"),
            (
                &good.replacen("\"d_max\": 2.17200", "\"d_max\": 25", 1),
                "out of range",
            ),
            (
                &good.replacen("\"d_max\": 2.17200", "\"d_max\": \"2\"", 1),
                "string number",
            ),
            (
                &good.replacen("[1.00000, 0.10000, 0.02000]", "[1.0, 0.1]", 1),
                "short row",
            ),
            (&format!("{good} x"), "trailing"),
        ];
        for (text, why) in cases {
            assert!(PaperModel::from_json(text).is_err(), "accepted: {why}");
        }
        let deep = "[".repeat(100) + &"]".repeat(100);
        assert!(PaperModel::from_json(&deep).is_err());
        assert!(PaperModel::from_json(&" ".repeat(MAX_PAPER_BYTES + 1)).is_err());
        // singular dye matrix
        let mut p = TEST_PAPER;
        p.dyes = [[1.0, 1.0, 0.0], [1.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        assert!(PaperModel::from_json(&p.to_json()).is_err());
    }

    #[test]
    fn roll_reference_is_the_median() {
        assert!(roll_reference(&[]).is_none());
        let m = |b: f32, d: f32| PrintMeasure {
            balance: [b, 1.0, b],
            dn_ref: [d, d, d],
        };
        // the outlier (a night shot) does not move the reference
        let r = roll_reference(&[m(0.9, 0.80), m(0.92, 0.85), m(0.5, 0.10)]).unwrap();
        assert_eq!(r.balance[0], 0.9);
        assert_eq!(r.dn_ref[2], 0.80);
        let r = roll_reference(&[m(0.9, 0.80), m(1.0, 0.90)]).unwrap();
        assert!((r.dn_ref[1] - 0.85).abs() < 1e-6);
    }

    #[test]
    fn invert3_roundtrip() {
        let inv = invert3(&TEST_PAPER.dyes).unwrap();
        let v = [0.3f32, 1.1, 0.7];
        let back = mat_vec(&inv, mat_vec(&TEST_PAPER.dyes, v));
        for c in 0..3 {
            assert!((back[c] - v[c]).abs() < 1e-5);
        }
        assert!(invert3(&[[1.0, 2.0, 3.0], [2.0, 4.0, 6.0], [0.0, 0.0, 1.0]]).is_none());
    }

    /// Dye compensation: identity at 0, rows summing to 1 (neutrals kept),
    /// and at 1 the straight-line print response `M · diag(gamma) · C` has
    /// far less crosstalk than the raw paper's `M · diag(gamma)`.
    #[test]
    fn dye_compensation_cancels_crosstalk() {
        assert_eq!(dye_compensation(&TEST_PAPER, 0.0), IDENTITY3);
        let c = dye_compensation(&TEST_PAPER, 1.0);
        for row in &c {
            assert!((row.iter().sum::<f32>() - 1.0).abs() < 1e-5);
        }
        let g = TEST_PAPER.layers.map(|l| l.gamma);
        let response = |u: &[[f32; 3]; 3]| {
            let mut r = [[0f32; 3]; 3];
            for (i, row) in r.iter_mut().enumerate() {
                for (j, v) in row.iter_mut().enumerate() {
                    *v = (0..3).map(|k| TEST_PAPER.dyes[i][k] * g[k] * u[k][j]).sum();
                }
            }
            // off-diagonal share of each row
            r.map(|row| {
                let total: f32 = row.iter().map(|v| v.abs()).sum();
                (total - row.iter().cloned().fold(f32::MIN, f32::max)) / total
            })
        };
        let (raw, comp) = (response(&IDENTITY3), response(&c));
        for i in 0..3 {
            assert!(
                comp[i] < raw[i] * 0.5,
                "row {i}: raw {} comp {}",
                raw[i],
                comp[i]
            );
        }
    }
}
