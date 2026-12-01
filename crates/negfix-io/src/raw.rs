//! Décodage des fichiers RAW (RAF Fuji, NEF, CR3, ARW, ORF, DNG, …) via
//! `rawler` (même moteur que dnglab), avec dématisation bilinéaire
//! générique (Bayer et X-Trans) et normalisation black/white levels.

use std::path::Path;
use std::time::Instant;

use rawler::cfa::CFA;
use rawler::rawimage::{RawImageData, RawPhotometricInterpretation};
use rayon::prelude::*;

#[derive(Clone)]
pub struct Rgb16 {
    pub w: u32,
    pub h: u32,
    pub data: Vec<u16>,
}

pub const RAW_EXTENSIONS: [&str; 15] = [
    "raf", "nef", "nrw", "cr2", "cr3", "crw", "arw", "srf", "sr2", "orf", "rw2", "rwl", "dng", "3fr", "iii",
];

pub fn is_raw_extension(ext: &str) -> bool {
    RAW_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str())
}

// ---------------------------------------------------------------------------
// Colorimétrie capteur : RGB caméra (matriçage DNG) -> sRGB linéaire
// (l'équivalent du rendu Lightroom avec le profil caméra — NLP écrit ses
// courbes dans ce domaine rendu, qui inclut la matrice du boîtier)
// ---------------------------------------------------------------------------

type Mat3 = [[f32; 3]; 3];

const MA_BRADFORD: Mat3 = [
    [0.895_100_02, 0.266_400_00, -0.161_400_00],
    [-0.750_199_95, 1.713_500_0, 0.036_700_00],
    [0.038_900_00, -0.068_500_00, 1.029_600_0],
];
const SRGB_WHITE_D65: [f32; 3] = [0.950_455_93, 1.0, 1.089_057_8];
const D50_WHITE: [f32; 3] = [0.964_2, 1.0, 0.824_9];
/// XYZ (D65) -> linéaire sRGB
const SRGB_FROM_XYZ65: Mat3 = [
    [3.240_454_2, -1.537_138_5, -0.498_531_4],
    [-0.969_266_0, 1.876_010_8, 0.041_556_0],
    [0.055_643_4, -0.204_025_9, 1.057_225_2],
];

fn mat_identity() -> Mat3 {
    [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]
}

fn mat_mul(a: &Mat3, b: &Mat3) -> Mat3 {
    let mut out = [[0f32; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            let mut s = 0.0f32;
            for k in 0..3 {
                s += a[i][k] * b[k][j];
            }
            out[i][j] = s;
        }
    }
    out
}

fn mat_apply(m: &Mat3, v: [f32; 3]) -> [f32; 3] {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}

fn mat_inverse(m: &Mat3) -> Option<Mat3> {
    let det = m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
        - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
        + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0]);
    if det.abs() < 1e-10 {
        return None;
    }
    let inv = 1.0 / det;
    Some([
        [
            (m[1][1] * m[2][2] - m[1][2] * m[2][1]) * inv,
            (m[0][2] * m[2][1] - m[0][1] * m[2][2]) * inv,
            (m[0][1] * m[1][2] - m[0][2] * m[1][1]) * inv,
        ],
        [
            (m[1][2] * m[2][0] - m[1][0] * m[2][2]) * inv,
            (m[0][0] * m[2][2] - m[0][2] * m[2][0]) * inv,
            (m[0][2] * m[1][0] - m[0][0] * m[1][2]) * inv,
        ],
        [
            (m[1][0] * m[2][1] - m[1][1] * m[2][0]) * inv,
            (m[0][1] * m[2][0] - m[0][0] * m[2][1]) * inv,
            (m[0][0] * m[1][1] - m[0][1] * m[1][0]) * inv,
        ],
    ])
}

/// Matrice RGB caméra -> sRGB (D65) : pseudo-inverse DNG `cam_to_xyz`
/// (4 canaux RGBE, D50) restreinte à R,G,B, puis Bradford D50 -> D65 puis
/// XYZ -> sRGB. wb = coefficients "as shot", normalisés.
fn build_camera_to_srgb(cam_to_xyz: &[[f32; 4]; 3], wb: &[f32; 4]) -> Option<Mat3> {
    let max_wb = wb[0].max(wb[1]).max(wb[2]).max(1e-6);
    let wb_norm = [wb[0] / max_wb, wb[1] / max_wb, wb[2] / max_wb];
    if !(wb_norm[0].is_finite() && wb_norm[1].is_finite() && wb_norm[2].is_finite()) {
        return None;
    }
    let mut wb_inv = mat_identity();
    for c in 0..3 {
        wb_inv[c][c] = 1.0 / wb_norm[c];
    }

    // restreint les 4 canaux aux 3 premiers (R, G, B)
    let mut cam_xyz = mat_identity();
    for i in 0..3 {
        for j in 0..3 {
            let v = cam_to_xyz[i][j];
            if !v.is_finite() {
                return None;
            }
            cam_xyz[i][j] = v;
        }
    }

    let src_cones = mat_apply(&MA_BRADFORD, D50_WHITE);
    let dst_cones = mat_apply(&MA_BRADFORD, SRGB_WHITE_D65);
    let mut diag = mat_identity();
    for c in 0..3 {
        diag[c][c] = dst_cones[c] / src_cones[c];
    }
    let ma_inv = mat_inverse(&MA_BRADFORD)?;
    let adapt = mat_mul(&ma_inv, &mat_mul(&diag, &MA_BRADFORD));

    Some(mat_mul(&SRGB_FROM_XYZ65, &mat_mul(&adapt, &mat_mul(&wb_inv, &cam_xyz))))
}

/// Applique la matrice caméra->sRGB à un buffer RGB16 entrelacé (en place).
fn apply_matrix(mut data: Vec<u16>, m: &Mat3) -> Vec<u16> {
    for chunk in data.chunks_exact_mut(3) {
        let v = [chunk[0] as f32 / 65535.0, chunk[1] as f32 / 65535.0, chunk[2] as f32 / 65535.0];
        let o = mat_apply(m, v);
        chunk[0] = (o[0].clamp(0.0, 1.0) * 65535.0) as u16;
        chunk[1] = (o[1].clamp(0.0, 1.0) * 65535.0) as u16;
        chunk[2] = (o[2].clamp(0.0, 1.0) * 65535.0) as u16;
    }
    data
}

/// Charge un RAW : décodage, recadrage de la zone utile, dématisation,
/// normalisation -> RGB16 entrelacé (valeurs 0..=65535 linéaires).
///
/// Note : le WB encodé dans le fichier n'est pas appliqué — la base film
/// est neutralisée par l'étape WB du pipeline. Les RAW sont linéaires :
/// le preset scanner `generic` (gamma 1.0) est le bon point de départ.
pub fn load_raw(path: &Path) -> Result<Rgb16, String> {
    let t0 = Instant::now();
    let mut raw = rawler::decode_file(path).map_err(|e| format!("décodage RAW : {e}"))?;
    let t_decode = t0.elapsed();

    // photometric : Cfa(n) porte le motif CFA ; BlackIsZero est N&B non géré
    let is_cfa = matches!(&raw.photometric, RawPhotometricInterpretation::Cfa(_));
    let cfa = match &raw.photometric {
        RawPhotometricInterpretation::Cfa(cfg) => cfg.cfa.clone(),
        _ => CFA::default(),
    };
    if cfa.is_cygm() {
        return Err("capteurs CYGM non supportés (Sony cyan/magenta)".into());
    }

    let t1 = Instant::now();
    // aplati black/white levels -> données Float en 0..1
    if matches!(&raw.photometric, RawPhotometricInterpretation::BlackIsZero) {
        return Err("RAW monochrome (BlackIsZero) non supporté pour l'instant".into());
    }
    raw.apply_scaling().map_err(|e| format!("normalisation RAW : {e}"))?;
    let t_scale = t1.elapsed();

    let (full_w, full_h) = (raw.width, raw.height);
    let cpp = raw.cpp;
    if full_w == 0 || full_h == 0 {
        return Err("dimensions RAW nulles".into());
    }

    // zone utile : crop recommandé, sinon active area, sinon pleine image
    let (x0, y0, sw, sh) = match raw.crop_area.or(raw.active_area) {
        Some(r) => {
            let x0 = r.p.x.min(full_w);
            let y0 = r.p.y.min(full_h);
            let sw = r.d.w.min(full_w - x0);
            let sh = r.d.h.min(full_h - y0);
            (x0, y0, sw, sh)
        }
        None => (0, 0, full_w, full_h),
    };
    if sw == 0 || sh == 0 {
        return Err("zone utile RAW nulle".into());
    }

    // CFA : plan construit sur les coordonnées absolues (le décalage du crop
    // est dans les coordonnées, la période reste indexée par x % pw, y % ph)
    let (pw, ph) = (cfa.width.max(1), cfa.height.max(1));
    // Le plan est indexé par (x % pw, y % ph) avec x, y ABSOLUS : sa couleur
    // doit donc être celle de la période absolue, sans décalage de crop. Un
    // décalage (x0, y0) qui n'est pas multiple de la période (80 et 16 px sur
    // un X-Trans 6x6) faisait lire chaque pixel avec la mauvaise couleur.
    let plan = build_interp_plan(pw, ph, |px: i32, py: i32| {
        cfa.color_at(py.rem_euclid(48) as usize, px.rem_euclid(48) as usize)
    });
    // tout ce qui vient de `raw` est lu avant le move de `raw.data`
    let cam_xyz = raw.cam_to_xyz_normalized();
    let wb_coeffs = raw.wb_coeffs;

    let t2 = Instant::now();
    let floats: Vec<f32> = match raw.data {
        RawImageData::Float(f) => f,
        RawImageData::Integer(i) => i.into_iter().map(|v| v as f32).collect(),
    };

    let n = sw * sh;
    let mut data = vec![0u16; 3 * n];
    let mut camera_srgb = false;

    if cpp >= 3 {
        // image déjà entrelacée RGB (Foveon…)
        for i in 0..n {
            let x = x0 + i % sw;
            let y = y0 + i / sw;
            let idx = (y * full_w + x) * cpp;
            for c in 0..3 {
                data[3 * i + c] = (floats[idx + c].clamp(0.0, 1.0) * 65535.0) as u16;
            }
        }
    } else if is_cfa && cfa.unique_colors() > 1 {
        // dématisation Bayer / X-Trans
        let demosaiced = demosaic_window(&floats, full_w, full_h, x0, y0, sw, sh, (pw, ph), &plan);
        data.copy_from_slice(&demosaiced);
        camera_srgb = true;
    } else {
        // monochrome / linear raw : réplication du canal unique
        for i in 0..n {
            let x = x0 + i % sw;
            let y = y0 + i / sw;
            let v = floats[y * full_w + x].clamp(0.0, 1.0);
            let u = (v * 65535.0) as u16;
            data[3 * i] = u;
            data[3 * i + 1] = u;
            data[3 * i + 2] = u;
        }
    }

    // colorimétrie capteur : RGB caméra -> sRGB linéaire via la matrice du
    // profil DNG (l'équivalent du matriçage que Lightroom applique à un RAW).
    // Sans elle, les teintes d'un camera-scan sont distordues (peaux bleues…).
    if camera_srgb {
        match build_camera_to_srgb(&cam_xyz, &wb_coeffs) {
            Some(m) => {
                data = apply_matrix(data, &m);
            }
            None => {
                eprintln!("[negfix] matrice colorimétrique du boîtier indisponible/valide : RGB capteur conservé");
            }
        }
    }
    let t_build = t2.elapsed();
    let t_build = t2.elapsed();
    eprintln!(
        "[negfix] RAW {}x{} (crop {}x{}) : decode {:.2}s, normalisation {:.2}s, demosaic {:.2}s",
        full_w, full_h, sw, sh, t_decode.as_secs_f32(), t_scale.as_secs_f32(), t_build.as_secs_f32()
    );

    Ok(Rgb16 { w: sw as u32, h: sh as u32, data })
}

/// Plan d'interpolation précalculé par période CFA : pour chaque canal et
/// chaque position dans la période, "valeur directe" ou moyenne d'offsets.
#[derive(Debug, Clone, Copy)]
pub enum Interp {
    /// le site porte ce canal : valeur directe
    Same,
    /// moyenne pondérée (1/d²) des échantillons du canal les plus proches
    Avg { dx: [i32; 16], dy: [i32; 16], w: [f32; 16], n: usize },
}

/// Construit le plan pour une période `pw x ph`, `color(x, y) -> canal`.
///
/// Pour chaque canal manquant, on cherche les sites du canal dans un rayon de
/// 3 px et on garde ceux dont la distance est proche du plus proche. Sur
/// Bayer ce sont les 2 ou 4 voisins immédiats ; sur X-Trans, où le rouge et
/// le bleu sont absents de nombreux voisinages 3x3, la recherche s'élargit.
/// (Se rabattre sur la valeur du site lui-même mélangeait les canaux et créait
/// un motif rouge/vert très visible après inversion.)
pub fn build_interp_plan(pw: usize, ph: usize, color: impl Fn(i32, i32) -> usize + Copy) -> Vec<Interp> {
    let mut plan = vec![Interp::Same; 3 * pw * ph];
    for py in 0..ph {
        for px in 0..pw {
            let s = color(px as i32, py as i32);
            for c in 0..3 {
                if s == c {
                    continue; // déjà Same
                }
                let mut found: Vec<(i32, i32, f32)> = Vec::new();
                for oy in -3i32..=3 {
                    for ox in -3i32..=3 {
                        if (ox, oy) != (0, 0) && color(px as i32 + ox, py as i32 + oy) == c {
                            found.push((ox, oy, ((ox * ox + oy * oy) as f32).sqrt()));
                        }
                    }
                }
                let dmin = found.iter().map(|f| f.2).fold(f32::INFINITY, f32::min);
                found.retain(|f| f.2 <= dmin * 1.6);
                found.sort_by(|a, b| a.2.partial_cmp(&b.2).unwrap());
                found.truncate(16);
                let mut dx = [0i32; 16];
                let mut dy = [0i32; 16];
                let mut w = [0f32; 16];
                let n = found.len();
                for (k, f) in found.iter().enumerate() {
                    dx[k] = f.0;
                    dy[k] = f.1;
                    w[k] = 1.0 / (f.2 * f.2);
                }
                plan[(py * pw + px) * 3 + c] = if n > 0 {
                    Interp::Avg { dx, dy, w, n }
                } else {
                    Interp::Avg { dx: [0; 16], dy: [0; 16], w: [1.0; 16], n: 1 } // CFA sans ce canal
                };
            }
        }
    }
    plan
}

/// Dématisation bilinéaire générique sur une fenêtre du mosaic CFA,
/// parallélisée par lignes (rayon), sortie directe en u16 (0..=65535).
/// Le plan a une période `pw x ph` indexée en coordonnées absolues (x % pw, y % ph).
pub fn demosaic_window(
    data: &[f32],
    width: usize,
    height: usize,
    x0: usize,
    y0: usize,
    sw: usize,
    sh: usize,
    period: (usize, usize),
    plan: &[Interp],
) -> Vec<u16> {
    let (pw, ph) = period;

    let mut out = vec![0u16; 3 * sw * sh];
    out.par_chunks_mut(3 * sw).enumerate().for_each(|(yi, row)| {
        let y = y0 + yi;
        let py = y % ph;
        let row_base = y * width;
        for xi in 0..sw {
            let x = x0 + xi;
            let px = x % pw;
            let v0 = data[row_base + x];
            for c in 0..3 {
                let val = match plan[(py * pw + px) * 3 + c] {
                    Interp::Same => v0,
                    Interp::Avg { dx, dy, w, n } => {
                        let mut sum = 0f32;
                        let mut wsum = 0f32;
                        for k in 0..n {
                            let nx = x as i64 + dx[k] as i64;
                            let ny = y as i64 + dy[k] as i64;
                            if nx >= 0 && ny >= 0 && (nx as usize) < width && (ny as usize) < height {
                                sum += w[k] * data[(ny as usize) * width + nx as usize];
                                wsum += w[k];
                            }
                        }
                        if wsum > 0.0 { sum / wsum } else { v0 }
                    }
                };
                row[3 * xi + c] = (val.clamp(0.0, 1.0) * 65535.0) as u16;
            }
        }
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Round-trip simple : construit une scène RGB, extrait le mosaic RGGB,
    /// démématise et compare (tolérance bilinéaire sur gradients doux).
    #[test]
    fn demosaic_bayer_rggb_roundtrip() {
        let (w, h) = (16usize, 16usize);
        let pattern = [[0usize, 1], [1, 2]]; // RGGB : R G / G B
        let mut scene = vec![0f32; 3 * w * h];
        for y in 0..h {
            for x in 0..w {
                for c in 0..3 {
                    scene[3 * (y * w + x) + c] = 0.1 + 0.03 * c as f32 + 0.003 * x as f32 + 0.001 * y as f32;
                }
            }
        }
        let mut mosaic = vec![0f32; w * h];
        for y in 0..h {
            for x in 0..w {
                let s = pattern[y % 2][x % 2];
                mosaic[y * w + x] = scene[3 * (y * w + x) + s];
            }
        }
        let plan = build_interp_plan(2, 2, |x: i32, y: i32| pattern[(y.rem_euclid(2)) as usize][(x.rem_euclid(2)) as usize]);
        let full = demosaic_window(&mosaic, w, h, 0, 0, w, h, (2, 2), &plan);
        let mut max_err = 0f32;
        for i in 0..(w * h) {
            for c in 0..3 {
                let d = (full[3 * i + c] as f32 / 65535.0 - scene[3 * i + c]).abs();
                max_err = max_err.max(d);
            }
        }
        assert!(max_err < 0.02, "erreur demosaic max = {max_err}");
    }

    #[test]
    fn raw_extension_detection() {
        assert!(is_raw_extension("RAF"));
        assert!(is_raw_extension("dng"));
        assert!(!is_raw_extension("tif"));
        assert!(!is_raw_extension("jpeg"));
    }

    /// Le neutre caméra mappé sur le blanc D50 traverse WB + Bradford
    /// D50->D65 + XYZ->sRGB et ressort blanc sRGB.
    #[test]
    fn camera_matrix_maps_d50_white_to_srgb_white() {
        // cam_to_xyz (4 canaux RGBE) dont le neutre caméra (1,1,1) -> D50
        let xyz_to_cam_rows: [[f32; 4]; 3] = [
            [D50_WHITE[0], 0.0, 0.0, 0.0],
            [0.0, D50_WHITE[1], 0.0, 0.0],
            [0.0, 0.0, D50_WHITE[2], 0.0],
        ];
        let m = build_camera_to_srgb(&xyz_to_cam_rows, &[1.0, 1.0, 1.0, 1.0]).expect("matrice construite");
        let w = mat_apply(&m, [1.0, 1.0, 1.0]);
        for c in 0..3 {
            assert!((w[c] - 1.0).abs() < 0.02, "canal {c} : {}", w[c]);
        }
    }
}
