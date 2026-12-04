//! Decoding of RAW files (Fuji RAF, NEF, CR3, ARW, ORF, DNG, …) via
//! `rawler` (same engine as dnglab), with generic bilinear demosaicing
//! (Bayer and X-Trans) and black/white level normalization.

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
    "raf", "nef", "nrw", "cr2", "cr3", "crw", "arw", "srf", "sr2", "orf", "rw2", "rwl", "dng",
    "3fr", "iii",
];

pub fn is_raw_extension(ext: &str) -> bool {
    RAW_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str())
}

// ---------------------------------------------------------------------------
// Sensor colorimetry: camera RGB (DNG matrixing) -> linear sRGB
// (equivalent to the Lightroom rendering with the camera profile; NLP writes its
// curves in this rendered domain, which includes the camera body's matrix)
// ---------------------------------------------------------------------------

type Mat3 = [[f32; 3]; 3];

const MA_BRADFORD: Mat3 = [
    [0.895_100_02, 0.266_400_00, -0.161_400_00],
    [-0.750_199_95, 1.713_500_0, 0.036_700_00],
    [0.038_900_00, -0.068_500_00, 1.029_600_0],
];
const SRGB_WHITE_D65: [f32; 3] = [0.950_455_93, 1.0, 1.089_057_8];
const D50_WHITE: [f32; 3] = [0.964_2, 1.0, 0.824_9];
/// XYZ (D65) -> linear sRGB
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

/// Camera RGB -> sRGB (D65) matrix: DNG pseudo-inverse of `cam_to_xyz`
/// (4 RGBE channels, D50) restricted to R,G,B, then Bradford D50 -> D65, then
/// XYZ -> sRGB. wb = "as shot" coefficients, normalized.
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

    // restrict the 4 channels to the first 3 (R, G, B)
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

    Some(mat_mul(
        &SRGB_FROM_XYZ65,
        &mat_mul(&adapt, &mat_mul(&wb_inv, &cam_xyz)),
    ))
}

/// Applies the camera->sRGB matrix to an interleaved RGB16 buffer (in place).
fn apply_matrix(mut data: Vec<u16>, m: &Mat3) -> Vec<u16> {
    for chunk in data.chunks_exact_mut(3) {
        let v = [
            chunk[0] as f32 / 65535.0,
            chunk[1] as f32 / 65535.0,
            chunk[2] as f32 / 65535.0,
        ];
        let o = mat_apply(m, v);
        chunk[0] = (o[0].clamp(0.0, 1.0) * 65535.0) as u16;
        chunk[1] = (o[1].clamp(0.0, 1.0) * 65535.0) as u16;
        chunk[2] = (o[2].clamp(0.0, 1.0) * 65535.0) as u16;
    }
    data
}

/// Loads a RAW: decoding, cropping to the useful area, demosaicing,
/// normalization -> interleaved RGB16 (linear values 0..=65535).
///
/// Note: the WB encoded in the file is not applied; the film base
/// is neutralized by the pipeline's WB step. RAW data is linear:
/// the `generic` scanner preset (gamma 1.0) is the right starting point.
pub fn load_raw(path: &Path) -> Result<Rgb16, String> {
    let t0 = Instant::now();
    let mut raw = rawler::decode_file(path).map_err(|e| format!("RAW decoding: {e}"))?;
    let t_decode = t0.elapsed();

    // photometric: Cfa(n) carries the CFA pattern; BlackIsZero is unsupported B&W
    let is_cfa = matches!(&raw.photometric, RawPhotometricInterpretation::Cfa(_));
    let cfa = match &raw.photometric {
        RawPhotometricInterpretation::Cfa(cfg) => cfg.cfa.clone(),
        _ => CFA::default(),
    };
    if cfa.is_cygm() {
        return Err("CYGM sensors not supported (Sony cyan/magenta)".into());
    }

    let t1 = Instant::now();
    // flatten black/white levels -> Float data in 0..1
    if matches!(&raw.photometric, RawPhotometricInterpretation::BlackIsZero) {
        return Err("monochrome RAW (BlackIsZero) not supported yet".into());
    }
    raw.apply_scaling()
        .map_err(|e| format!("RAW normalization: {e}"))?;
    let t_scale = t1.elapsed();

    let (full_w, full_h) = (raw.width, raw.height);
    let cpp = raw.cpp;
    if full_w == 0 || full_h == 0 {
        return Err("RAW dimensions are zero".into());
    }

    // useful area: recommended crop, else active area, else full image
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
        return Err("RAW useful area is empty".into());
    }

    // CFA: plan built on absolute coordinates (the crop offset
    // is in the coordinates, the period stays indexed by x % pw, y % ph)
    let (pw, ph) = (cfa.width.max(1), cfa.height.max(1));
    // The plan is indexed by (x % pw, y % ph) with ABSOLUTE x, y: its color
    // must therefore be that of the absolute period, with no crop offset. An
    // offset (x0, y0) that is not a multiple of the period (80 and 16 px on
    // a 6x6 X-Trans) made every pixel read with the wrong color.
    let plan = build_interp_plan(pw, ph, |px: i32, py: i32| {
        cfa.color_at(py.rem_euclid(48) as usize, px.rem_euclid(48) as usize)
    });
    // everything coming from `raw` is read before `raw.data` is moved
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
        // image already interleaved RGB (Foveon…)
        for i in 0..n {
            let x = x0 + i % sw;
            let y = y0 + i / sw;
            let idx = (y * full_w + x) * cpp;
            for c in 0..3 {
                data[3 * i + c] = (floats[idx + c].clamp(0.0, 1.0) * 65535.0) as u16;
            }
        }
    } else if is_cfa && cfa.unique_colors() > 1 {
        // Bayer / X-Trans demosaicing
        let demosaiced = demosaic_window(&floats, full_w, full_h, x0, y0, sw, sh, (pw, ph), &plan);
        data.copy_from_slice(&demosaiced);
        camera_srgb = true;
    } else {
        // monochrome / linear raw: replicate the single channel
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

    // sensor colorimetry: camera RGB -> linear sRGB via the DNG profile
    // matrix (equivalent to the matrixing Lightroom applies to a RAW).
    // Without it, the hues of a camera scan are distorted (blue skin tones…).
    if camera_srgb {
        match build_camera_to_srgb(&cam_xyz, &wb_coeffs) {
            Some(m) => {
                data = apply_matrix(data, &m);
            }
            None => {
                eprintln!(
                    "[curve] camera colorimetric matrix unavailable/invalid: sensor RGB kept"
                );
            }
        }
    }
    let t_build = t2.elapsed();
    let t_build = t2.elapsed();
    eprintln!(
        "[curve] RAW {}x{} (crop {}x{}) : decode {:.2}s, normalization {:.2}s, demosaic {:.2}s",
        full_w,
        full_h,
        sw,
        sh,
        t_decode.as_secs_f32(),
        t_scale.as_secs_f32(),
        t_build.as_secs_f32()
    );

    Ok(Rgb16 {
        w: sw as u32,
        h: sh as u32,
        data,
    })
}

/// Interpolation plan precomputed per CFA period: for each channel and
/// each position in the period, "direct value" or an average of offsets.
#[derive(Debug, Clone, Copy)]
pub enum Interp {
    /// the site carries this channel: direct value
    Same,
    /// weighted average (1/d²) of the nearest samples of the channel
    Avg {
        dx: [i32; 16],
        dy: [i32; 16],
        w: [f32; 16],
        n: usize,
    },
}

/// Builds the plan for a `pw x ph` period, `color(x, y) -> channel`.
///
/// For each missing channel, we look for the channel's sites within a radius of
/// 3 px and keep those whose distance is close to the nearest one. On
/// Bayer these are the 2 or 4 immediate neighbors; on X-Trans, where red and
/// blue are absent from many 3x3 neighborhoods, the search widens.
/// (Falling back to the site's own value mixed channels and created
/// a very visible red/green pattern after inversion.)
pub fn build_interp_plan(
    pw: usize,
    ph: usize,
    color: impl Fn(i32, i32) -> usize + Copy,
) -> Vec<Interp> {
    let mut plan = vec![Interp::Same; 3 * pw * ph];
    for py in 0..ph {
        for px in 0..pw {
            let s = color(px as i32, py as i32);
            for c in 0..3 {
                if s == c {
                    continue; // already Same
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
                    Interp::Avg {
                        dx: [0; 16],
                        dy: [0; 16],
                        w: [1.0; 16],
                        n: 1,
                    } // CFA without this channel
                };
            }
        }
    }
    plan
}

/// Generic bilinear demosaicing on a window of the CFA mosaic,
/// parallelized by rows (rayon), direct u16 output (0..=65535).
/// The plan has a `pw x ph` period indexed in absolute coordinates (x % pw, y % ph).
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
    out.par_chunks_mut(3 * sw)
        .enumerate()
        .for_each(|(yi, row)| {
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
                                if nx >= 0
                                    && ny >= 0
                                    && (nx as usize) < width
                                    && (ny as usize) < height
                                {
                                    sum += w[k] * data[(ny as usize) * width + nx as usize];
                                    wsum += w[k];
                                }
                            }
                            if wsum > 0.0 {
                                sum / wsum
                            } else {
                                v0
                            }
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

    /// Simple round trip: builds an RGB scene, extracts the RGGB mosaic,
    /// demosaics and compares (bilinear tolerance on smooth gradients).
    #[test]
    fn demosaic_bayer_rggb_roundtrip() {
        let (w, h) = (16usize, 16usize);
        let pattern = [[0usize, 1], [1, 2]]; // RGGB : R G / G B
        let mut scene = vec![0f32; 3 * w * h];
        for y in 0..h {
            for x in 0..w {
                for c in 0..3 {
                    scene[3 * (y * w + x) + c] =
                        0.1 + 0.03 * c as f32 + 0.003 * x as f32 + 0.001 * y as f32;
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
        let plan = build_interp_plan(2, 2, |x: i32, y: i32| {
            pattern[(y.rem_euclid(2)) as usize][(x.rem_euclid(2)) as usize]
        });
        let full = demosaic_window(&mosaic, w, h, 0, 0, w, h, (2, 2), &plan);
        let mut max_err = 0f32;
        for i in 0..(w * h) {
            for c in 0..3 {
                let d = (full[3 * i + c] as f32 / 65535.0 - scene[3 * i + c]).abs();
                max_err = max_err.max(d);
            }
        }
        assert!(max_err < 0.02, "max demosaic error = {max_err}");
    }

    #[test]
    fn raw_extension_detection() {
        assert!(is_raw_extension("RAF"));
        assert!(is_raw_extension("dng"));
        assert!(!is_raw_extension("tif"));
        assert!(!is_raw_extension("jpeg"));
    }

    /// The camera neutral mapped to D50 white goes through WB + Bradford
    /// D50->D65 + XYZ->sRGB and comes out as sRGB white.
    #[test]
    fn camera_matrix_maps_d50_white_to_srgb_white() {
        // cam_to_xyz (4 RGBE channels) whose camera neutral (1,1,1) -> D50
        let xyz_to_cam_rows: [[f32; 4]; 3] = [
            [D50_WHITE[0], 0.0, 0.0, 0.0],
            [0.0, D50_WHITE[1], 0.0, 0.0],
            [0.0, 0.0, D50_WHITE[2], 0.0],
        ];
        let m =
            build_camera_to_srgb(&xyz_to_cam_rows, &[1.0, 1.0, 1.0, 1.0]).expect("matrix built");
        let w = mat_apply(&m, [1.0, 1.0, 1.0]);
        for c in 0..3 {
            assert!((w[c] - 1.0).abs() < 0.02, "channel {c}: {}", w[c]);
        }
    }
}
