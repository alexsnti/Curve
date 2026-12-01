//! Analyse du scan : densités film, bordure de film, balance des blancs.

use crate::image::Image3;
use rayon::prelude::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorModel {
    /// Négatif couleur (inversion par densité par canal)
    Negative,
    /// Négatif noir & blanc (inversion par densité de luminance)
    NegativeBW,
    /// Diapositive / positif (étirement sans inversion)
    Slide,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WBMode {
    /// pas de balance des blancs
    None,
    /// point blanc dynamique (proxy film-base / hautes lumières)
    Dynamic,
    /// zone mi-tones (pondération gaussienne autour du quantile 50%)
    Midtone,
    /// zone ombres (autour du quantile 25%)
    Shadow,
    /// zone hautes lumières (autour du quantile 75%)
    Highlight,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TonePreset {
    /// sans courbe tonale
    Linear,
    /// légère ouverture des noirs, doux
    Soft,
    /// plat façon log : noirs relevés, mids neutres
    Cinematic,
    /// contrasté, noirs resserrés
    Deep,
    /// courbe de tirage papier : diaph réguliers (défaut NLP-like avec base
    /// curve équivalente) ; appliquée sur l'inversé linéaire
    Print,
}

#[derive(Debug, Clone, Copy)]
pub struct ConvertOptions {
    /// Gamma de décodage du scan : V_lin = V_enc ^ gamma_in.
    pub gamma_in: f32,
    pub color_model: ColorModel,
    pub wb: WBMode,
    /// Quantile des valeurs claires servant d'estimateur de film-base (sans bordure).
    pub white_q: f32,
    /// Quantile de densité pour le film dMax (0..1).
    pub black_q: f32,
    /// Saturation avant analyse/inversion (1.0 = neutre).
    pub pre_saturation: f32,
    /// Détecter la bordure du film pour un d_min exact.
    pub detect_border: bool,
    /// Domaine d'inversion : densité (log) ou linéaire sur les valeurs.
    pub inversion: InversionMode,
    /// Gamma automatique type NLP (recentre les tons moyens à ~0.5 encodé).
    pub auto_tone: bool,
    /// Gamma (pente H&D) nominal du film : densité par décade de
    /// log-exposition. ~0.6 en C41 ; plus bas = image plus contrastée.
    pub film_gamma: f32,
    /// Séparation des couleurs dans le domaine densité (1.0 = aucune).
    /// Compense la diaphonie des colorants C41 (chaque colorant absorbe aussi
    /// dans les autres canaux), qui ternit les couleurs après inversion.
    pub color_separation: f32,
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
            inversion: InversionMode::Density,
            auto_tone: true,
            film_gamma: 0.6,
            color_separation: 1.1,
        }
    }
}

#[derive(Debug, Clone)]
pub struct FilmAnalysis {
    /// Densité film-base + voile, par canal.
    pub d_min: [f32; 3],
    /// Densité max (zone la plus opaque), par canal.
    pub d_max: [f32; 3],
    /// Valeur linéaire de la base film (inversion en domaine valeur).
    pub base_val: [f32; 3],
    /// Valeur linéaire du noir film (inversion en domaine valeur).
    pub black_val: [f32; 3],
}

/// Domaine d'inversion : densité (log, modèle physique du film) ou linéaire
/// sur les valeurs (approche type courbes Lightroom, plus permissive).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InversionMode {
    Density,
    Linear,
}

/// Rapport de la dernière analyse (pour l'affichage de diagnostic GUI/CLI).
pub static LAST_ANALYSIS: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

const HIST_BINS: usize = 1 << 16;

/// Densité photographique d'une valeur linéaire : D = -log10(V).
#[inline]
pub fn density(v: f32) -> f32 {
    -v.clamp(1e-6, 1.0).log10()
}

/// Quantile d'une liste de valeurs (montant), via histogramme 65536 bins.
pub fn slice_quantile(vals: impl ParallelIterator<Item = f32>, n: usize, q: f32) -> f32 {
    let vals: Vec<f32> = vals.collect();
    let mut hist = vec![0u32; HIST_BINS];
    for v in &vals {
        let b = (v.clamp(0.0, 1.0) * (HIST_BINS - 1) as f32).round() as usize;
        hist[b] += 1;
    }
    hist_quantile(&hist, n.max(vals.len()), q)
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

/// Quantile des valeurs stockées, par canal.
pub fn value_quantile(img: &Image3, q: f32) -> [f32; 3] {
    let n = img.plane_len();
    let vals: Vec<f32> = img
        .data
        .par_chunks(n)
        .enumerate()
        .map(|(c, plane)| slice_quantile(plane.par_iter().copied(), n, q))
        .collect();
    [vals[0], vals[1], vals[2]]
}

#[inline]
pub fn luminance(r: f32, g: f32, b: f32) -> f32 {
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

/// Buffer de luminance (parallèle).
pub fn luminance_map(img: &Image3) -> Vec<f32> {
    let n = img.plane_len();
    let mut out = vec![0f32; n];
    let (r, g, b) = img.planes();
    out.par_iter_mut().enumerate().for_each(|(i, l)| {
        *l = luminance(r[i], g[i], b[i]);
    });
    out
}

/// Seuil d'Otsu (séparation bimodale de l'histogramme de luminance).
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

/// Détecte la bordure du film : la grande zone claire ET PLATE proche des
/// frames. Le seuil vient d'Otsu (bimodalité scène/film-base), pas d'un
/// quantile — un seuil quantile déraille dès que la scène est claire.
///
/// Retourne (masque 0/1, Y) ou None si la zone n'est pas exploitable.
pub fn detect_border_mask(img: &Image3) -> Option<(Vec<u8>, Vec<f32>)> {
    let n = img.plane_len();
    if n == 0 {
        return None;
    }
    let y = luminance_map(img);

    // Otsu : si l'image n'est pas bimodale (seuil extrême), pas de bordure fiable
    let thr = otsu_threshold(&y);
    if thr < 0.05 || thr > 0.85 {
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

    // érosion x2 (hors-limites = vrai, la base film touche le cadre)
    for _ in 0..2 {
        mask = erode(&mask, w, h);
    }
    // dilatation x1
    mask = dilate(&mask, w, h);

    // validation : couverture et clarté médiane (la base film est dans le haut
    // de la distribution de luminance, même quand la scène est claire)
    let count: usize = mask.iter().map(|&m| m as usize).sum();
    if count < n / 100 {
        return None; // < 1 % : pas de bordure exploitable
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

/// Quantile sombre d'une liste de valeurs linéaires, en excluant l'éventuel
/// pic de fond (noir du scanner / environnement autour de la pellicule),
/// détecté par vallée dans l'histogramme de densités. Retourne la valeur.
pub fn dark_quantile_excluding_spike(vals: impl ParallelIterator<Item = f32>, black_q: f32) -> f32 {
    const BINS: usize = 256;
    const DMAX_SCALE: f32 = 6.0; // densité max représentée
    let vals: Vec<f32> = vals.collect();
    let nn = vals.len() as u64;
    if nn == 0 {
        return 0.0;
    }

    let mut hist = [0u32; BINS];
    for &v in &vals {
        let d = density(v);
        let b = ((d / DMAX_SCALE) * (BINS - 1) as f32).round().clamp(0.0, 255.0) as usize;
        hist[b] += 1;
    }

    // plafond : au-dela de ~3.4 de densite, on n'est plus dans le film
    // (fond du scanner / environnement) ; meme clamp que les convertisseurs pro
    let cap_bin = ((3.4 / DMAX_SCALE) * (BINS - 1) as f32) as usize;
    let film_total: u64 = hist[..=cap_bin].iter().map(|&x| x as u64).sum();
    if film_total == 0 {
        return 0.0;
    }
    let target = ((black_q as f64) * film_total as f64).max(1.0);
    let mut cum = 0u64;
    // du plus dense (bins hauts) vers le clair : le quantile noir
    for b in (0..=cap_bin).rev() {
        cum += hist[b] as u64;
        if cum as f64 >= target {
            let d = (b as f32 + 0.5) * DMAX_SCALE / BINS as f32;
            return 10f32.powf(-d);
        }
    }
    // quantile non atteint sous le cap : bin le plus dense occupé
    for b in (0..=cap_bin).rev() {
        if hist[b] > 0 {
            let d = (b as f32 + 0.5) * DMAX_SCALE / BINS as f32;
            return 10f32.powf(-d);
        }
    }
    1.0
}
/// Densités d'un scan linéarisé. La film-base est prise dans le masque de
/// bordure (médiane par canal) quand il est exploitable, sinon quantile clair.
pub fn analyze(img: &Image3, opts: &ConvertOptions) -> FilmAnalysis {
    let n = img.plane_len();
    let border = if opts.detect_border { detect_border_mask(img) } else { None };

    // estimation de secours : quantile clair global (= base film si pas de bordure)
    let fallback_white = value_quantile(img, opts.white_q);
    let _ = fallback_white;

    let base_val: [f32; 3] = match &border {
        Some((mask, _)) => {
            let count = mask.iter().filter(|&&m| m == 1).count();
            let mut hist = vec![[0u32; HIST_BINS]; 3];
            for (i, &m) in mask.iter().enumerate() {
                if m == 1 {
                    for c in 0..3 {
                        let b = (img.data[c * n + i].clamp(0.0, 1.0) * (HIST_BINS - 1) as f32).round() as usize;
                        hist[c][b] += 1;
                    }
                }
            }
            // valeur de base : la plus CLAIRE des deux estimates (masque médian vs
            // quantile global) ; un masque pollué par de la scène claire donne une
            // base trop dense — l inverse (trop claire) est moins dommageable
            std::array::from_fn(|c| {
                let masked_val = hist_quantile(&hist[c], count.max(1), 0.5);
                masked_val.max(fallback_white[c])
            })
        }
        None => fallback_white,
    };
    let d_min = std::array::from_fn(|c| density(base_val[c].max(1e-6)));
    // d_max : quantile sombre des densités, pic de fond noir exclu (scanner /
    // environnement) ; cap de sécurité à la densité max exploitable du film
    // point noir : MÊMES pixels pour les trois canaux (les ~0.02 % les plus
    // sombres en luminance, fond scanner exclu via le plafond de densité).
    // Ancrer chaque canal sur son propre quantile referait des gains désaxés
    // (pixels différents, dominante froide, peaux bleues).
    let black_val: [f32; 3] = {
        let y = luminance_map(img);
        let y_dark = dark_quantile_excluding_spike(y.par_iter().copied(), opts.black_q);
        let y_floor = 10f32.powf(-3.4f32); // même plafond que le quantile : hors fond
        let y_cut = y_dark * 1.03; // marge du demi-bin de l'histogramme de densité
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
    FilmAnalysis { d_min, d_max, base_val, black_val }
}

/// Balance des blancs par zone pondérée : neutralise la moyenne des canaux
/// autour d'un ancrage de luminance (quantile 25/50/75% selon la zone).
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
        plane.par_iter_mut().for_each(|v| *v = (*v * gain).clamp(0.0, 1.0));
    }
}

/// Balance des blancs point blanc (mode Dynamic) : neutralise les zones les
/// plus claires (proxy film-base / hautes lumières) après inversion.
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
    let avg = [(sum[0] / count as f64) as f32, (sum[1] / count as f64) as f32, (sum[2] / count as f64) as f32];
    let mean = (avg[0] + avg[1] + avg[2]) / 3.0;
    for c in 0..3 {
        let gain = (mean / avg[c].max(1e-3)).clamp(0.5, 2.0);
        let plane = &mut img.data[c * n..(c + 1) * n];
        plane.par_iter_mut().for_each(|v| *v = (*v * gain).clamp(0.0, 1.0));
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
        // cadre clair autour d'une scène sombre : la bordure doit être trouvée
        let (w, h) = (64u32, 48u32);
        let mut img = Image3::new(w, h);
        let n = img.plane_len();
        for i in 0..n {
            let (x, y) = (i % w as usize, (i / w as usize) % h as usize);
            let border = (x < 8 || x >= w as usize - 8 || y < 8 || y >= h as usize - 8);
            let v = if border { 0.9 } else { 0.1 + (x as f32) / 1000.0 };
            for c in 0..3 {
                img.data[c * n + i] = v;
            }
        }
        assert!(detect_border_mask(&img).is_some());
    }
}
