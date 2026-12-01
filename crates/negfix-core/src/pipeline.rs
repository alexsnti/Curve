//! Pipeline d'étapes et conversions négatif -> positif.

use crate::image::Image3;
use crate::stages::{
    analyze, dark_quantile_excluding_spike, luminance, slice_quantile, value_quantile, white_point_wb, zone_wb,
    ColorModel, ConvertOptions, InversionMode, LAST_ANALYSIS, WBMode,
};
use rayon::prelude::*;

pub trait Stage {
    fn name(&self) -> &'static str;
    /// Modifie l'image en place. Entrée et sortie sont en f32 linéaire, 3 plans.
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
// Étapes
// ---------------------------------------------------------------------------

/// Décodage du gamma du scanner : V_lin = V_enc ^ gamma_in.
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
            for v in plane.iter_mut() {
                *v = v.clamp(0.0, 1.0).powf(self.gamma_in);
            }
        });
    }
}

/// Saturation avant analyse/inversion : meilleur contraste canaux.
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
            lum.par_iter_mut().enumerate().for_each(|(i, l)| *l = luminance(r[i], g[i], b[i]));
        }
        img.data.par_chunks_mut(n).for_each(|plane| {
            for (v, l) in plane.iter_mut().zip(lum.iter()) {
                *v = l + self.amount * (*v - l);
                *v = v.clamp(0.0, 1.0);
            }
        });
    }
}

/// Conversion centrale : bordure + densités + inversion + WB.
pub struct ConvertNegative {
    pub opts: ConvertOptions,
}

impl Stage for ConvertNegative {
    fn name(&self) -> &'static str {
        "convert-negative"
    }

    fn run(&self, img: &mut Image3) {
        match self.opts.color_model {
            ColorModel::Negative => negative_convert(img, &self.opts),
            ColorModel::NegativeBW => bw_convert(img, &self.opts),
            ColorModel::Slide => slide_convert(img, &self.opts),
        }
    }
}

// négatif couleur -----------------------------------------------------------

/// Plage de log-exposition (log10) de la scène enregistrée sur le film :
/// plage de densité du canal vert divisée par le gamma du film.
pub fn scene_log_range(d_min: f32, d_max: f32, film_gamma: f32) -> f32 {
    ((d_max - d_min).max(0.05) / film_gamma.max(0.1)).clamp(1.0, 3.6)
}

/// Densité normalisée x (0 = base, 1 = plus dense) -> lumière linéaire de la
/// scène : 10^(R·(x-1)), recalée pour que la base film donne un noir exact.
#[inline]
pub fn density_to_scene(x: f32, log_range: f32) -> f32 {
    let floor = 10f32.powf(-log_range);
    ((10f32.powf(log_range * (x - 1.0)) - floor) / (1.0 - floor)).clamp(0.0, 1.0)
}

/// Entrée : log-expositions normalisées x par canal. Écarte chaque canal de
/// la moyenne des trois (séparation des couleurs dans le domaine densité, qui
/// annule la diaphonie des colorants ; un gris, x égaux, est inchangé), puis
/// convertit en lumière linéaire de la scène.
fn separate_and_expose(img: &mut Image3, separation: f32, log_range: f32) {
    let n = img.plane_len();
    let (rp, rest) = img.data.split_at_mut(n);
    let (gp, bp) = rest.split_at_mut(n);
    rp.par_iter_mut()
        .zip(gp.par_iter_mut())
        .zip(bp.par_iter_mut())
        .for_each(|((r, g), b)| {
            let m = (*r + *g + *b) / 3.0;
            for v in [r, g, b] {
                let x = (m + separation * (*v - m)).clamp(0.0, 1.0);
                *v = density_to_scene(x, log_range);
            }
        });
}

fn negative_convert(img: &mut Image3, opts: &ConvertOptions) {
    let a = analyze(img, opts);
    let n = img.plane_len();
    let log_range = scene_log_range(a.d_min[1], a.d_max[1], opts.film_gamma);

    // rapport de diagnostic : ce que l'analyseur a réellement vu
    if let Ok(mut rep) = LAST_ANALYSIS.lock() {
        *rep = format!(
            "bordure={} inversion={:?} dmin=[{:.2} {:.2} {:.2}] dmax=[{:.2} {:.2} {:.2}] plage={:.1} IL",
            a.base_val[0] > 0.0,
            opts.inversion,
            a.d_min[0], a.d_min[1], a.d_min[2],
            a.d_max[0], a.d_max[1], a.d_max[2],
            log_range / std::f32::consts::LOG10_2,
        );
    }

    // inversion par canal (parallèle)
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
                    // x = log-exposition normalisée du canal (0 = base film = noir
                    // de la scène, 1 = zone la plus dense = blanc de la scène).
                    // Normaliser chaque canal sur sa propre plage de densité
                    // corrige les gammas différents des couches. Le film étant
                    // linéaire en log(exposition), la lumière de la scène est
                    // l'exponentielle de x (passe suivante, après séparation).
                    let inv = 1.0 / (dmax - dmin);
                    for v in plane.iter_mut() {
                        let d = -v.clamp(1e-6, 1.0).log10();
                        *v = ((d - dmin) * inv).clamp(0.0, 1.0);
                    }
                }
                InversionMode::Linear => {
                    // approche NLP / courbes LR : l'inversion est linéaire dans
                    // le domaine ENCODÉ (γ 2.2 — domaine des courbes de tonalité
                    // de Lightroom), base film -> encoded 1.0, noir -> 0.0
                    let base_u = base_v.powf(1.0 / 2.2);
                    let black_u = black_v.powf(1.0 / 2.2);
                    let inv_span = 1.0 / (base_u - black_u).max(1e-4);
                    for v in plane.iter_mut() {
                        let u = v.clamp(0.0, 1.0).powf(1.0 / 2.2);
                        let x = ((base_u - u) * inv_span).clamp(0.0, 1.0);
                        *v = x.powf(2.2);
                    }
                }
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

// négatif N&B ---------------------------------------------------------------

fn bw_convert(img: &mut Image3, opts: &ConvertOptions) {
    let n = img.plane_len();
    let y = crate::stages::luminance_map(img);

    let base = slice_quantile(y.par_iter().copied(), n, opts.white_q);
    // densité max sur le côté sombre, pic de fond exclu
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

// diapositive ---------------------------------------------------------------

fn slide_convert(img: &mut Image3, opts: &ConvertOptions) {
    let lo_q = (1.0 - opts.white_q).clamp(0.0, 0.1);
    let lo = value_quantile(img, lo_q);
    let hi = value_quantile(img, 1.0 - opts.black_q);
    let n = img.plane_len();
    img.data.par_chunks_mut(n).enumerate().for_each(|(c, plane)| {
        let span = (hi[c] - lo[c]).max(0.01);
        for v in plane.iter_mut() {
            *v = ((*v - lo[c]) / span).clamp(0.0, 1.0);
        }
    });
}

// ---------------------------------------------------------------------------
// Courbes : splines monotones + profils film + profils tonals
// ---------------------------------------------------------------------------

const LUT_SIZE: usize = 4096;
/// Accès GUI : taille des LUT de composition.
pub const LUT_LEN: usize = LUT_SIZE;

/// Spline cubique monotone (Fritsch-Carlson) sur des points (x,y) triés
/// par x, évaluée en LUT uniforme de `n` entrées.
pub fn monotone_lut(points: &[(f32, f32)], n: usize) -> Vec<f32> {
    let m = points.len();
    if m == 0 {
        return (0..n).map(|i| i as f32 / (n - 1) as f32).collect();
    }
    let mut dx = vec![0f32; m];
    let mut slope = vec![0f32; m];
    for i in 0..m.saturating_sub(1) {
        dx[i] = points[i + 1].0 - points[i].0;
        slope[i] = (points[i + 1].1 - points[i].1) / dx[i].max(1e-9);
    }
    // tangentes (Fritsch-Carlson) : moyenne harmonique des pentes si même
    // signe (préserve la monotonie), sinon 0
    let mut tan = vec![0f32; m];
    if m == 1 {
        tan[0] = 0.0;
    } else {
        tan[0] = slope[0];
        tan[m - 1] = slope[m - 2];
        for i in 1..m - 1 {
            let (a, b) = (slope[i - 1], slope[i]);
            if a * b > 0.0 {
                tan[i] = 2.0 / (a + b) * a * b; // moyenne harmonique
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

/// Profil de rendu film : courbes par canal appliquées après inversion.
pub struct FilmProfile {
    pub id: &'static str,
    pub display: &'static str,
    /// Points (entrée inversée, sortie) par canal.
    pub points: [[(f32, f32); 4]; 3],
}

pub const FILM_PROFILES: [FilmProfile; 3] = [
    FilmProfile {
        id: "generic",
        display: "Générique couleur",
        points: [
            [(0.0, 0.02), (0.3, 0.30), (0.65, 0.68), (1.0, 0.98)],
            [(0.0, 0.02), (0.3, 0.30), (0.65, 0.68), (1.0, 0.98)],
            [(0.0, 0.02), (0.3, 0.30), (0.65, 0.68), (1.0, 0.98)],
        ],
    },
    // rendu "type Portra" (approximation maison, à calibrer) : ombres chaudes,
    // highlights doux, roll-off souple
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
        display: "N&B fin",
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

/// Points de courbe tonale (appliquée après le profil film, en composition LUT).
pub fn tone_points(tone: crate::stages::TonePreset) -> Option<&'static [(f32, f32)]> {
    match tone {
        crate::stages::TonePreset::Linear => None,
        crate::stages::TonePreset::Soft => {
            Some(&[(0.0, 0.02), (0.3, 0.315), (0.7, 0.72), (1.0, 0.98)][..])
        }
        crate::stages::TonePreset::Cinematic => {
            Some(&[(0.0, 0.06), (0.25, 0.30), (0.5, 0.515), (0.75, 0.72), (1.0, 0.95)][..])
        }
        crate::stages::TonePreset::Deep => {
            Some(&[(0.0, 0.0), (0.3, 0.26), (0.7, 0.78), (1.0, 1.0)][..])
        }
        crate::stages::TonePreset::Print => {
            // courbe de tirage : X (inversé linéaire) calé sur les diaph sous
            // le blanc (1 diaph ≈ X 0.143 sur une plage de 7 diaph) ; 1 diaph
            // sous le blanc sort à 0.85, 2 à 0.72, 3 à 0.58, etc.
            Some(&[
                (0.0, 0.0),
                (0.29, 0.22),
                (0.43, 0.40),
                (0.57, 0.58),
                (0.71, 0.72),
                (0.857, 0.85),
                (1.0, 1.0),
            ][..])
        }
    }
}

/// LUT de composition : profil film puis courbe tonale, par canal.
pub fn compose_luts(profile: Option<&FilmProfile>, tone: crate::stages::TonePreset) -> [Vec<f32>; 3] {
    let mut out: [Vec<f32>; 3] = Default::default();
    for c in 0..3 {
        let base = match profile {
            Some(p) => monotone_lut(&p.points[c], LUT_SIZE),
            None => (0..LUT_SIZE).map(|i| i as f32 / (LUT_SIZE - 1) as f32).collect(),
        };
        match tone_points(tone) {
            Some(tp) => {
                let t = monotone_lut(tp, LUT_SIZE);
                out[c] = base.into_iter().map(|v| t[(v * (LUT_SIZE - 1) as f32).round() as usize]).collect();
            }
            None => out[c] = base,
        }
    }
    out
}

/// Application des LUT film/tonalité (par canal, parallèle). Les courbes sont
/// définies dans le domaine ENCODÉ (gamma 2.2, comme les courbes Lightroom) :
/// appliquées en linéaire, un point (0, 0.02) relèverait le noir à 0.17 encodé.
pub struct ToneCurveApply {
    pub luts: [Vec<f32>; 3],
}

impl Stage for ToneCurveApply {
    fn name(&self) -> &'static str {
        "tone-curve"
    }

    fn run(&self, img: &mut Image3) {
        let n = img.plane_len();
        let luts = &self.luts;
        img.data.par_chunks_mut(n).enumerate().for_each(|(c, plane)| {
            let lut = &luts[c];
            let max = (LUT_SIZE - 1) as f32;
            for v in plane.iter_mut() {
                let x = (v.clamp(0.0, 1.0).powf(1.0 / 2.2) * max).round() as usize;
                *v = lut[x].powf(2.2);
            }
        });
    }
}

/// Auto-tonalite (equivalent de autoToneGamma du CurveEngine NLP) : gamma
/// borne [0.8, 1.1] place pour amener la moyenne de l image a ~0.5 dans le
/// domaine encode de sortie. Applique en lineaire ; EncodeOutput ferme la
/// boucle : sortie = (v^g)^(1/2.2).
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
            for v in plane.iter_mut() {
                *v = v.clamp(0.0, 1.0).powf(gamma);
            }
        });
    }
}
/// Encodage de sortie gamma 2.2 (cohérent avec le profil ICC embarqué).
pub struct EncodeOutput;

impl Stage for EncodeOutput {
    fn name(&self) -> &'static str {
        "encode-gamma22"
    }

    fn run(&self, img: &mut Image3) {
        let n = img.plane_len();
        img.data.par_chunks_mut(n).for_each(|plane| {
            for v in plane.iter_mut() {
                *v = v.clamp(0.0, 1.0).powf(1.0 / 2.2);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::Image3;
    use crate::stages::WBMode;

    /// Négatif physique : D_c = d_min_c + gamma_c·log10(H/H_min). Une scène
    /// claire donne un film DENSE (scan sombre). Gammas de couches différents.
    fn physical_negative(w: usize, h: usize, base_rows: usize, s_lo: f32) -> Image3 {
        let d_min = [0.25f32, 0.65, 0.90];
        let gamma = [0.70f32, 0.60, 0.50];
        let mut img = Image3::new(w as u32, h as u32);
        let n = w * h;
        for y in 0..h {
            for x in 0..w {
                // lignes du haut : film non exposé (bord de pellicule)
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
        let s_lo = 1.0 / 128.0; // 7 IL de scène
        let mut img = physical_negative(w, h, base_rows, s_lo);
        let opts = ConvertOptions { detect_border: false, auto_tone: false, ..Default::default() };
        Pipeline::new().push(Box::new(ConvertNegative { opts })).execute(&mut img);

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
        assert!(err < 0.01, "erreur moyenne de roundtrip trop grande : {err}");
    }

    /// Une scène plus claire doit sortir plus claire, et un gris rester gris
    /// malgré des gammas de couches différents.
    #[test]
    fn inversion_is_increasing_and_neutral() {
        let (w, h, base_rows) = (64usize, 8usize, 1usize);
        let mut img = physical_negative(w, h, base_rows, 1.0 / 128.0);
        let opts = ConvertOptions { detect_border: false, auto_tone: false, ..Default::default() };
        Pipeline::new().push(Box::new(ConvertNegative { opts })).execute(&mut img);
        let n = img.plane_len();
        let y = 4;
        for x in 1..w {
            let i = y * w + x;
            assert!(img.data[n + i] >= img.data[n + i - 1], "non croissant en x={x}");
            let (r, g, b) = (img.data[i], img.data[n + i], img.data[2 * n + i]);
            assert!((r - g).abs() < 0.01 && (b - g).abs() < 0.01, "dominante en x={x} : {r} {g} {b}");
        }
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
        assert!(sep[0] > flat[0] && sep[2] < flat[2], "pas plus saturé : {flat:?} -> {sep:?}");
        assert_eq!(run(1.0, [0.5; 3]), run(1.4, [0.5; 3]), "un gris doit rester inchangé");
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
        Pipeline::new().push(Box::new(ConvertNegative { opts })).execute(&mut img);
        let y = 4;
        assert!(img.data[y * w + w - 1] > 0.8, "le plus dense doit sortir blanc");
        assert!(img.data[y * w + 1] < 0.05, "le moins dense doit sortir noir");
    }

    #[test]
    fn monotone_lut_is_monotone() {
        let pts = [(0.0, 0.03), (0.3, 0.30), (0.65, 0.66), (1.0, 0.97)];
        let lut = monotone_lut(&pts, LUT_SIZE);
        for k in 1..LUT_SIZE {
            assert!(lut[k] >= lut[k - 1] - 1e-6, "non monotone à {k}");
        }
        assert!((lut[0] - 0.03).abs() < 0.02);
        assert!((lut[LUT_SIZE - 1] - 0.97).abs() < 0.03);
    }

    #[test]
    fn compose_luts_shapes_output() {
        // profil générique éclaircit légèrement le noir (0 -> 0.02)
        let luts = compose_luts(Some(film_profile("generic").unwrap()), crate::stages::TonePreset::Soft);
        assert!(luts[0][0] > 0.02);
        assert!(luts[2][LUT_SIZE - 1] < 1.0);
    }

    /// AutoTone : la moyenne encodée doit revenir à ~0.5 (comportement NLP).
    #[test]
    fn auto_tone_centers_midtones() {
        // image plate sombre : 0.15 linéaire -> moyenne encodée 0.48
        let mut img = Image3::new(16, 16);
        img.data.iter_mut().for_each(|v| *v = 0.15);
        Pipeline::new()
            .push(Box::new(AutoTone))
            .push(Box::new(EncodeOutput))
            .execute(&mut img);
        let mean: f64 = img.data.iter().sum::<f32>() as f64 / img.data.len() as f64;
        assert!((mean - 0.5).abs() < 0.03, "moyenne encodée = {mean}");
    }
}
