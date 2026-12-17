//! Scan analysis: film densities, film border, white balance.

use crate::image::Image3;
use crate::print::{default_paper, measure_print, PaperModel, PrintMeasure, PrintSettings};
use rayon::prelude::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorModel {
    /// Color negative (per-channel density inversion)
    Negative,
    /// Black & white negative (luminance density inversion)
    NegativeBW,
    /// Slide / positive (stretch without inversion)
    Slide,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WBMode {
    /// no white balance
    None,
    /// dynamic white point (film-base / highlights proxy)
    Dynamic,
    /// midtone zone (Gaussian weighting around the 50% quantile)
    Midtone,
    /// shadow zone (around the 25% quantile)
    Shadow,
    /// highlight zone (around the 75% quantile)
    Highlight,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TonePreset {
    /// no tone curve
    Linear,
    /// slightly opened blacks, soft
    Soft,
    /// flat, log-style: lifted blacks, neutral mids
    Cinematic,
    /// contrasty, crushed blacks
    Deep,
    /// paper print curve: even stops (NLP-like default with equivalent base
    /// curve); applied on the linear inverted image
    Print,
}

#[derive(Debug, Clone, Copy)]
pub struct ConvertOptions {
    /// Scan decoding gamma: V_lin = V_enc ^ gamma_in.
    pub gamma_in: f32,
    pub color_model: ColorModel,
    pub wb: WBMode,
    /// Quantile of bright values used as the film-base estimator (no border).
    pub white_q: f32,
    /// Density quantile for the film dMax (0..1).
    pub black_q: f32,
    /// Saturation before analysis/inversion (1.0 = neutral).
    pub pre_saturation: f32,
    /// Detect the film border for an exact d_min.
    pub detect_border: bool,
    /// Inversion domain: density (log) or linear on the values.
    pub inversion: InversionMode,
    /// NLP-style automatic gamma (recenters midtones at ~0.5 encoded).
    pub auto_tone: bool,
    /// Nominal film gamma (H&D slope): density per decade of
    /// log-exposure. ~0.6 in C41; lower = more contrasty image.
    pub film_gamma: f32,
    /// Color separation in the density domain (1.0 = none).
    /// Compensates the C41 dye crosstalk (each dye also absorbs
    /// in the other channels), which dulls colors after inversion.
    pub color_separation: f32,
    /// Print mode: paper model.
    pub paper: PaperModel,
    /// Print mode: printer settings. With `print_auto`, `exposure` and
    /// `light` are offsets on top of the automatic filtration.
    pub print: PrintSettings,
    /// Print mode: automatic filtration (neutral midtones at the
    /// 18 % gray print density). Replaces the statistical white balance.
    pub print_auto: bool,
    /// Print mode: the automatic filtration keeps the red light (cyan
    /// filter) at 0, as in a lab; the exposure absorbs it.
    pub print_lock_cyan: bool,
    /// Print mode: scales each layer's density to the green layer's range
    /// (scanner sensitivities differ from the paper's, so the layer
    /// contrasts seen by the scanner are not balanced for printing).
    pub print_balance: bool,
    /// Print mode: share of the paper's dye crosstalk offset before
    /// printing (`print::dye_compensation`), as a real negative's interimage
    /// effects do. 0 = raw paper (muted colors), 1 = nominal.
    pub print_saturation: f32,
    /// Print mode: measures shared by a whole roll (see
    /// `print::roll_reference`). When set, they replace the frame's own
    /// layer balance and reference density: every frame of the roll then
    /// gets the same filtration, as in a lab, and `print` corrects frame by
    /// frame. None = each frame is filtered on its own midtones.
    pub print_reference: Option<PrintMeasure>,
}

impl ConvertOptions {
    /// True when the conversion renders a print: the paper carries the
    /// tone, so tone curves and AutoTone must not be applied after it.
    pub fn renders_print(&self) -> bool {
        self.color_model == ColorModel::Negative && self.inversion == InversionMode::Print
    }
}

impl Default for ConvertOptions {
    fn default() -> Self {
        ConvertOptions {
            gamma_in: 1.0,
            color_model: ColorModel::Negative,
            wb: WBMode::Dynamic,
            white_q: 0.99,
            black_q: 0.0002,
            pre_saturation: 1.0,
            detect_border: true,
            inversion: InversionMode::Print,
            auto_tone: true,
            film_gamma: 0.6,
            color_separation: 1.1,
            paper: default_paper(),
            print: PrintSettings::default(),
            print_auto: true,
            print_lock_cyan: true,
            print_balance: true,
            print_saturation: 1.0,
            print_reference: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct FilmAnalysis {
    /// Film-base + fog density, per channel.
    pub d_min: [f32; 3],
    /// Max density (most opaque area), per channel.
    pub d_max: [f32; 3],
    /// Linear value of the film base (value-domain inversion).
    pub base_val: [f32; 3],
    /// Linear value of the film black (value-domain inversion).
    pub black_val: [f32; 3],
    /// Print rendering measures, filled when the options render a print.
    pub print: Option<PrintMeasure>,
}

/// Rendering of a color negative: a simulated color print (the negative
/// filters the light of a paper model, see `print`; the default), or a
/// linear inversion on the values shaped by tone curves (Lightroom-curves-
/// like approach). B&W negatives and slides have their own path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InversionMode {
    Linear,
    Print,
}

/// Report of the last analysis (for GUI/CLI diagnostic display).
pub static LAST_ANALYSIS: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

const HIST_BINS: usize = 1 << 16;

/// Photographic density of a linear value: D = -log10(V).
#[inline]
pub fn density(v: f32) -> f32 {
    -v.clamp(1e-6, 1.0).log10()
}

/// Quantile of a list of values (ascending), via a 65536-bin histogram.
pub fn slice_quantile(vals: impl ParallelIterator<Item = f32>, n: usize, q: f32) -> f32 {
    // histogram per large block, then merged (a 65536-bin table per tiny task would
    // cost far more than the counting itself)
    let vals: Vec<f32> = vals.collect();
    let count = vals.len();
    let hist = vals
        .par_chunks(1 << 18)
        .map(|chunk| {
            let mut h = vec![0u32; HIST_BINS];
            for v in chunk {
                h[(v.clamp(0.0, 1.0) * (HIST_BINS - 1) as f32).round() as usize] += 1;
            }
            h
        })
        .reduce(
            || vec![0u32; HIST_BINS],
            |mut a, b| {
                a.iter_mut().zip(&b).for_each(|(x, y)| *x += y);
                a
            },
        );
    hist_quantile(&hist, n.max(count), q)
}

fn hist_quantile(hist: &[u32], n: usize, q: f32) -> f32 {
    let target = (q.clamp(0.0, 1.0) * n as f32).max(1.0);
    let mut cum: u64 = 0;
    for (b, &h) in hist.iter().enumerate() {
        cum += h as u64;
        if cum as f32 >= target {
            return b as f32 / (HIST_BINS - 1) as f32;
        }
    }
    1.0
}

/// Quantile of the stored values, per channel.
pub fn value_quantile(img: &Image3, q: f32) -> [f32; 3] {
    let n = img.plane_len();
    let vals: Vec<f32> = img
        .data
        .par_chunks(n)
        .enumerate()
        .map(|(_c, plane)| slice_quantile(plane.par_iter().copied(), n, q))
        .collect();
    [vals[0], vals[1], vals[2]]
}

#[inline]
pub fn luminance(r: f32, g: f32, b: f32) -> f32 {
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

/// Luminance buffer (parallel).
pub fn luminance_map(img: &Image3) -> Vec<f32> {
    let n = img.plane_len();
    let mut out = vec![0f32; n];
    let (r, g, b) = img.planes();
    out.par_iter_mut().enumerate().for_each(|(i, l)| {
        *l = luminance(r[i], g[i], b[i]);
    });
    out
}

/// Otsu threshold (bimodal split of the luminance histogram).
fn otsu_threshold(vals: &[f32]) -> f32 {
    let mut hist = [0u64; 256];
    for &v in vals {
        hist[(v.clamp(0.0, 1.0) * 255.0).round() as usize] += 1;
    }
    let total = vals.len() as f64;
    let mut sum = 0f64;
    for i in 0..256 {
        sum += i as f64 * hist[i] as f64;
    }
    let mut sum_b = 0f64;
    let mut w_b = 0f64;
    let mut best = 0f64;
    let mut thr = 128f64;
    for t in 0..256 {
        w_b += hist[t] as f64;
        if w_b == 0.0 {
            continue;
        }
        let w_f = total - w_b;
        if w_f == 0.0 {
            break;
        }
        sum_b += t as f64 * hist[t] as f64;
        let m_b = sum_b / w_b;
        let m_f = (sum - sum_b) / w_f;
        let var_b = w_b * w_f * (m_b - m_f) * (m_b - m_f);
        if var_b > best {
            best = var_b;
            thr = t as f64;
        }
    }
    (thr / 255.0) as f32
}

/// Detects the film border: the large bright AND FLAT area near the
/// frames. The threshold comes from Otsu (scene/film-base bimodality), not from a
/// quantile: a quantile threshold breaks down as soon as the scene is bright.
///
/// Returns (0/1 mask, Y) or None if the area is not usable.
pub fn detect_border_mask(img: &Image3) -> Option<(Vec<u8>, Vec<f32>)> {
    let n = img.plane_len();
    if n == 0 {
        return None;
    }
    let y = luminance_map(img);

    // Otsu: if the image is not bimodal (extreme threshold), no reliable border
    let thr = otsu_threshold(&y);
    if !(0.05..=0.85).contains(&thr) {
        return None;
    }
    let thr_lo = thr * 0.85;
    let (w, h) = (img.w as usize, img.h as usize);
    let band_x = (w as f32 * 0.30) as usize;
    let band_y = (h as f32 * 0.30) as usize;

    let mut mask: Vec<u8> = vec![0; n];
    mask.par_iter_mut().enumerate().for_each(|(i, m)| {
        let (x, yy) = (i % w, i / w);
        let near_edge = x < band_x || x > w - 1 - band_x || yy < band_y || yy > h - 1 - band_y;
        *m = (near_edge && y[i] >= thr_lo) as u8;
    });

    // erosion x2 (out of bounds = true, the film base touches the frame)
    for _ in 0..2 {
        mask = erode(&mask, w, h);
    }
    // dilation x1
    mask = dilate(&mask, w, h);

    // validation: coverage and median brightness (the film base is in the top
    // of the luminance distribution, even when the scene is bright)
    let count: usize = mask.iter().map(|&m| m as usize).sum();
    if count < n / 100 {
        return None; // < 1%: no usable border
    }
    let masked_y: Vec<f32> = y
        .iter()
        .zip(mask.iter())
        .filter(|&(_, &m)| m == 1)
        .map(|(v, _)| *v)
        .collect();
    let med = slice_quantile(masked_y.par_iter().copied(), masked_y.len(), 0.5);
    if med < slice_quantile(y.par_iter().copied(), n, 0.60) {
        return None;
    }
    Some((mask, y))
}

fn erode(m: &[u8], w: usize, h: usize) -> Vec<u8> {
    let mut out = vec![0u8; m.len()];
    out.par_iter_mut().enumerate().for_each(|(i, o)| {
        let (x, y) = (i % w, i / w);
        let v = m[i] == 1
            && (x == 0 || m[i - 1] == 1)
            && (x + 1 >= w || m[i + 1] == 1)
            && (y == 0 || m[i - w] == 1)
            && (y + 1 >= h || m[i + w] == 1);
        *o = v as u8;
    });
    out
}

fn dilate(m: &[u8], w: usize, h: usize) -> Vec<u8> {
    let mut out = vec![0u8; m.len()];
    out.par_iter_mut().enumerate().for_each(|(i, o)| {
        let (x, y) = (i % w, i / w);
        let v = m[i] == 1
            || (x > 0 && m[i - 1] == 1)
            || (x + 1 < w && m[i + 1] == 1)
            || (y > 0 && m[i - w] == 1)
            || (y + 1 < h && m[i + w] == 1);
        *o = v as u8;
    });
    out
}

/// Dark quantile of a list of linear values, excluding any
/// background spike (scanner black / surroundings of the film),
/// detected as a valley in the density histogram. Returns the value.
pub fn dark_quantile_excluding_spike(vals: impl ParallelIterator<Item = f32>, black_q: f32) -> f32 {
    const BINS: usize = 256;
    const DMAX_SCALE: f32 = 6.0; // max density represented
    let vals: Vec<f32> = vals.collect();
    let hist = vals
        .par_chunks(1 << 18)
        .map(|chunk| {
            let mut h = [0u32; BINS];
            for &v in chunk {
                h[((density(v) / DMAX_SCALE) * (BINS - 1) as f32)
                    .round()
                    .clamp(0.0, 255.0) as usize] += 1;
            }
            h
        })
        .reduce(
            || [0u32; BINS],
            |mut a, b| {
                a.iter_mut().zip(&b).for_each(|(x, y)| *x += y);
                a
            },
        );
    let nn: u64 = hist.iter().map(|&x| x as u64).sum();
    if nn == 0 {
        return 0.0;
    }

    // cap: beyond ~3.4 density, we are no longer in the film
    // (scanner background / surroundings); same clamp as pro converters
    let cap_bin = ((3.4 / DMAX_SCALE) * (BINS - 1) as f32) as usize;
    let film_total: u64 = hist[..=cap_bin].iter().map(|&x| x as u64).sum();
    if film_total == 0 {
        return 0.0;
    }
    let target = ((black_q as f64) * film_total as f64).max(1.0);
    let mut cum = 0u64;
    // from densest (high bins) toward bright: the black quantile
    for b in (0..=cap_bin).rev() {
        cum += hist[b] as u64;
        if cum as f64 >= target {
            let d = (b as f32 + 0.5) * DMAX_SCALE / BINS as f32;
            return 10f32.powf(-d);
        }
    }
    // quantile not reached below the cap: densest occupied bin
    for b in (0..=cap_bin).rev() {
        if hist[b] > 0 {
            let d = (b as f32 + 0.5) * DMAX_SCALE / BINS as f32;
            return 10f32.powf(-d);
        }
    }
    1.0
}
/// Densities of a linearized scan. The film base is taken from the border mask
/// (per-channel median) when usable, otherwise from the bright quantile.
pub fn analyze(img: &Image3, opts: &ConvertOptions) -> FilmAnalysis {
    let n = img.plane_len();
    let border = if opts.detect_border {
        detect_border_mask(img)
    } else {
        None
    };

    // fallback estimate: global bright quantile (= film base if no border)
    let fallback_white = value_quantile(img, opts.white_q);
    let _ = fallback_white;

    let base_val: [f32; 3] = match &border {
        Some((mask, _)) => {
            let count = mask.iter().filter(|&&m| m == 1).count();
            let mut hist = vec![[0u32; HIST_BINS]; 3];
            for (i, &m) in mask.iter().enumerate() {
                if m == 1 {
                    for c in 0..3 {
                        let b = (img.data[c * n + i].clamp(0.0, 1.0) * (HIST_BINS - 1) as f32)
                            .round() as usize;
                        hist[c][b] += 1;
                    }
                }
            }
            // base value: the BRIGHTER of the two estimates (median mask vs
            // global quantile); a mask polluted by bright scene content gives a
            // base that is too dense; the opposite (too bright) is less harmful
            std::array::from_fn(|c| {
                let masked_val = hist_quantile(&hist[c], count.max(1), 0.5);
                masked_val.max(fallback_white[c])
            })
        }
        None => fallback_white,
    };
    let d_min = std::array::from_fn(|c| density(base_val[c].max(1e-6)));
    // d_max: dark quantile of the densities, black background spike excluded (scanner /
    // surroundings); safety cap at the film's max usable density
    // black point: SAME pixels for all three channels (the ~0.02% darkest
    // in luminance, scanner background excluded via the density cap).
    // Anchoring each channel on its own quantile would produce skewed gains
    // (different pixels, cold cast, blue skin tones).
    let black_val: [f32; 3] = {
        let y = luminance_map(img);
        let y_dark = dark_quantile_excluding_spike(y.par_iter().copied(), opts.black_q);
        let y_floor = 10f32.powf(-3.4f32); // same cap as the quantile: excludes the background
        let y_cut = y_dark * 1.03; // half-bin margin of the density histogram
        let (mut sr, mut sg, mut sb) = (Vec::new(), Vec::new(), Vec::new());
        for i in 0..n {
            let yy = y[i];
            if yy <= y_cut && yy >= y_floor {
                sr.push(img.data[i]);
                sg.push(img.data[n + i]);
                sb.push(img.data[2 * n + i]);
            }
        }
        let med = |mut v: Vec<f32>| -> f32 {
            if v.is_empty() {
                return y_floor;
            }
            v.sort_by(|a, b| a.partial_cmp(b).unwrap());
            v[v.len() / 2]
        };
        [med(sr), med(sg), med(sb)]
    };
    let mut d_max = std::array::from_fn(|c| density(black_val[c].max(1e-6)));
    for c in 0..3 {
        d_max[c] = d_max[c].min(4.0);
        if d_max[c] - d_min[c] < 0.05 {
            d_max[c] = d_min[c] + 0.05;
        }
    }
    let print = opts.renders_print().then(|| measure_print(img, d_min));
    FilmAnalysis {
        d_min,
        d_max,
        base_val,
        black_val,
        print,
    }
}

/// Weighted-zone white balance: neutralizes the channel means
/// around a luminance anchor (25/50/75% quantile depending on the zone).
pub fn zone_wb(img: &mut Image3, anchor_q: f32) {
    let n = img.plane_len();
    if n == 0 {
        return;
    }
    let y = luminance_map(img);
    let anchor = slice_quantile(y.par_iter().copied(), n, anchor_q);
    let sigma = 0.18f32;
    let stride = (n / 2_000_000).max(1);

    let mut sum_w = 0f64;
    let mut sum_c = [0f64; 3];
    let mut sum_yw = 0f64;
    for i in (0..n).step_by(stride) {
        let wgt = (-(((y[i] - anchor) / sigma).powi(2))).exp() as f64;
        sum_w += wgt;
        sum_c[0] += wgt * img.data[i] as f64;
        sum_c[1] += wgt * img.data[n + i] as f64;
        sum_c[2] += wgt * img.data[2 * n + i] as f64;
        sum_yw += wgt * y[i] as f64;
    }
    if sum_w <= 1e-12 {
        return;
    }
    for c in 0..3 {
        let gain = (sum_yw / sum_w / (sum_c[c] / sum_w).max(1e-6)) as f32;
        let gain = gain.clamp(0.5, 2.0);
        let plane = &mut img.data[c * n..(c + 1) * n];
        plane
            .par_iter_mut()
            .for_each(|v| *v = (*v * gain).clamp(0.0, 1.0));
    }
}

/// White-point white balance (Dynamic mode): neutralizes the brightest
/// areas (film-base / highlights proxy) after inversion.
pub fn white_point_wb(img: &mut Image3) {
    let n = img.plane_len();
    if n == 0 {
        return;
    }
    let y = luminance_map(img);
    let thr = slice_quantile(y.par_iter().copied(), n, 0.85);

    let mut sum = [0f64; 3];
    let mut count = 0u64;
    for i in 0..n {
        if y[i] >= thr {
            sum[0] += img.data[i] as f64;
            sum[1] += img.data[n + i] as f64;
            sum[2] += img.data[2 * n + i] as f64;
            count += 1;
        }
    }
    if count == 0 {
        return;
    }
    let avg = [
        (sum[0] / count as f64) as f32,
        (sum[1] / count as f64) as f32,
        (sum[2] / count as f64) as f32,
    ];
    let mean = (avg[0] + avg[1] + avg[2]) / 3.0;
    for c in 0..3 {
        let gain = (mean / avg[c].max(1e-3)).clamp(0.5, 2.0);
        let plane = &mut img.data[c * n..(c + 1) * n];
        plane
            .par_iter_mut()
            .for_each(|v| *v = (*v * gain).clamp(0.0, 1.0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::Image3;

    #[test]
    fn density_nominal() {
        assert!(density(1.0).abs() < 1e-6);
        assert!((density(0.01) - 2.0).abs() < 1e-4);
        assert!((density(1e-6) - 6.0).abs() < 1e-3);
    }

    #[test]
    fn analyze_orders_densities() {
        let mut img = Image3::new(16, 16);
        let n = img.plane_len();
        for i in 0..n {
            for c in 0..3 {
                img.data[c * n + i] = i as f32 / (n as f32 - 1.0);
            }
        }
        let mut opts = ConvertOptions::default();
        opts.detect_border = false;
        let a = analyze(&img, &opts);
        for c in 0..3 {
            assert!(a.d_max[c] > a.d_min[c]);
            assert!(a.d_min[c] >= 0.0 && a.d_max[c] <= 6.0);
        }
    }

    #[test]
    fn border_mask_on_synthetic_frame() {
        // bright frame around a dark scene: the border must be found
        let (w, h) = (64u32, 48u32);
        let mut img = Image3::new(w, h);
        let n = img.plane_len();
        for i in 0..n {
            let (x, y) = (i % w as usize, (i / w as usize) % h as usize);
            let border = x < 8 || x >= w as usize - 8 || y < 8 || y >= h as usize - 8;
            let v = if border {
                0.9
            } else {
                0.1 + (x as f32) / 1000.0
            };
            for c in 0..3 {
                img.data[c * n + i] = v;
            }
        }
        assert!(detect_border_mask(&img).is_some());
    }
}
