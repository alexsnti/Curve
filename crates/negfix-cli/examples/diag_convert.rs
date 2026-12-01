//! Diagnostic end-to-end : scan synthétique avec bordure de film (base orange)
//! -> pipeline complet (bordure activée) -> erreur de restitution par canal.
//!
//! Usage : cargo run --release -p negfix-cli --example diag_convert

use negfix_core::{
    compose_luts, ConvertNegative, ConvertOptions, EncodeOutput, Image3, Linearize,
    Pipeline, PreSaturation, ToneCurveApply, TonePreset,
};
use rayon::prelude::*;

fn main() {
    let (w, h) = (256u32, 192u32);
    let n = (w * h) as usize;

    // scène : dégradés pleine gamme SUR LA ZONE UTILE + patchs, encodée linéaire
    let bw = 16usize;
    let mut scene = vec![0f32; 3 * n];
    for y in 0..h as usize {
        for x in 0..w as usize {
            let i = y * w as usize + x;
            // gradient défini dans l'espace de la zone utile (hors bordure)
            let nx = ((x as f32 - bw as f32) / (w as f32 - 2.0 * bw as f32 - 1.0)).clamp(0.0, 1.0);
            let ny = ((y as f32 - bw as f32) / (h as f32 - 2.0 * bw as f32 - 1.0)).clamp(0.0, 1.0);
            let mut s = [nx, ny, nx * ny];
            if x > w as usize * 3 / 4 && y < h as usize / 4 {
                s = [0.85, 0.15, 0.15];
            }
            if x < w as usize / 4 && y > h as usize * 3 / 4 {
                s = [0.15, 0.15, 0.85];
            }
            for c in 0..3 {
                scene[3 * i + c] = s[c].clamp(0.0, 1.0);
            }
        }
    }

    // masque de bordure de "film" : 16 px tout autour, hors scène

    // modèle physique (courbe H&D) : D = d_min + gamma * log10(H / H_min).
    // La scène linéaire est bornée à [S_LO, 1] (7 IL) : sous S_LO le film
    // reste à sa base (pied de courbe), donc noir.
    let d_min = [0.12f32, 0.40, 0.65]; // base film orange
    let gamma = [0.65f32, 0.60, 0.52];
    const S_LO: f32 = 1.0 / 128.0;
    let scene_lin = |s: f32| S_LO + (1.0 - S_LO) * s; // scène -> exposition
    let expected_lin = |s: f32| s; // ce que l'inversion doit restituer (base = noir)

    // scan : fond noir du camera-scan, puis base film (non exposée), puis scène
    let mut scan = vec![0f32; 3 * n];
    for y in 0..h as usize {
        for x in 0..w as usize {
            let i = y * w as usize + x;
            let bg = x < 8 || x >= w as usize - 8 || y < 8 || y >= h as usize - 8;
            let base = x < bw || x >= w as usize - bw || y < bw || y >= h as usize - bw;
            for c in 0..3 {
                scan[c * n + i] = if bg {
                    1e-4f32 // fond : densité ~4, hors film
                } else {
                    let e = if base { S_LO } else { scene_lin(scene[3 * i + c]) };
                    10f32.powf(-(d_min[c] + gamma[c] * (e / S_LO).log10()))
                };
            }
        }
    }

    // conversion avec le pipeline réel (generic, WB point blanc, bordure ON)
    let mut img = Image3 { w, h, data: scan };
    let opts = ConvertOptions::default(); // border on, WB dynamic
    // sonde noir : pixel-set commun
    let y = negfix_core::luminance_map(&img);
    let y_dark = negfix_core::dark_quantile_excluding_spike(y.par_iter().copied(), 0.0002);
    let y_floor = 10f32.powf(-3.4f32);
    let set: Vec<usize> = (0..n).filter(|&i| y[i] <= y_dark * 1.03 && y[i] >= y_floor).collect();
    let med = |vals: &mut Vec<f32>| -> f32 {
        vals.sort_by(|a, b| a.partial_cmp(b).unwrap());
        vals.get(vals.len() / 2).copied().unwrap_or(f32::NAN)
    };
    let (mut r, mut gr, mut b): (Vec<f32>, Vec<f32>, Vec<f32>) = (vec![], vec![], vec![]);
    for &i in &set {
        r.push(img.data[i]);
        gr.push(img.data[n + i]);
        b.push(img.data[2 * n + i]);
    }
    println!(
        "SONDE noir : y_dark={:.5} floor={:.5} set={} medianes=[{:.4} {:.4} {:.4}]",
        y_dark,
        y_floor,
        set.len(),
        med(&mut r),
        med(&mut gr),
        med(&mut b)
    );

    let a_probe = negfix_core::analyze(&img, &opts);
    let mut opts_off = opts;
    opts_off.detect_border = false;
    let a_off = negfix_core::analyze(&img, &opts_off);
    // sonde indépendante : quantiles calculés ici même, par tri d'échantillon
    for c in 0..3 {
        let plane: Vec<f32> = img.data[c * n..(c + 1) * n].to_vec();
        let mut srt = plane.clone();
        srt.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let q99 = srt[(0.99 * (srt.len() - 1) as f64) as usize];
        let q0002 = srt[(0.002 * (srt.len() - 1) as f64) as usize];
        println!(
            "PLANE {} : q99={:.4} q0.2%={:.4} min={:.4} max={:.4}",
            c, q99, q0002, srt[0], srt[srt.len() - 1]
        );
    }
    println!(
        "PROBE sans bordure : dmin=[{:.3},{:.3},{:.3}] dmax=[{:.3},{:.3},{:.3}]",
        a_off.d_min[0], a_off.d_min[1], a_off.d_min[2], a_off.d_max[0], a_off.d_max[1], a_off.d_max[2]
    );
    println!(
        "PROBE avec bordure : dmin=[{:.3},{:.3},{:.3}] dmax=[{:.3},{:.3},{:.3}]",
        a_probe.d_min[0], a_probe.d_min[1], a_probe.d_min[2],
        a_probe.d_max[0], a_probe.d_max[1], a_probe.d_max[2]
    );
    let dmax_exp: Vec<f32> = (0..3).map(|c| d_min[c] + gamma[c] * (1.0 / S_LO).log10()).collect();
    println!(
        "attendu : dmin=[{:.3},{:.3},{:.3}] dmax=[{:.3},{:.3},{:.3}]",
        d_min[0], d_min[1], d_min[2], dmax_exp[0], dmax_exp[1], dmax_exp[2]
    );
    // film_gamma = gamma du vert : la plage de scène est alors exacte
    let opts = ConvertOptions { film_gamma: gamma[1], ..opts };
    Pipeline::new()
        .push(Box::new(Linearize { gamma_in: 1.0 }))
        .push(Box::new(PreSaturation { amount: 1.0 }))
        .push(Box::new(ConvertNegative { opts }))
        .push(Box::new(ToneCurveApply { luts: compose_luts(None, TonePreset::Linear) }))
        .push(Box::new(EncodeOutput))
        .execute(&mut img);
    println!("analyse : {}", negfix_core::LAST_ANALYSIS.lock().unwrap());

    // comparaison : sortie gamma 2.2 vs scène attendue (bornée) encodée gamma 2.2
    let mut err = [0f64; 3];
    let mut max_err = [0f32; 3];
    for c in 0..3 {
        for y in bw..(h as usize - bw) {
            for x in bw..(w as usize - bw) {
                let i = y * w as usize + x;
                let expected = expected_lin(scene[3 * i + c]).powf(1.0 / 2.2);
                let got = img.data[c * n + i];
                let d = (got as f64 - expected as f64).abs();
                err[c] += d * d;
                max_err[c] = max_err[c].max((got - expected).abs());
            }
        }
    }
    let nn = (w as usize - 2 * bw) * (h as usize - 2 * bw);
    for c in 0..3 {
        let rms = (err[c] / nn as f64).sqrt();
        println!("canal {} : RMS = {:.4}  max = {:.4}", ["R", "G", "B"][c], rms, max_err[c]);
    }

    // dump : conversion et expected côte à côte en TIFF
    let converted = img.to_rgb16();
    let mut side = vec![0u16; 3 * n * 2];
    for i in 0..n {
        for c in 0..3 {
            let expected = expected_lin(scene[3 * i + c]).powf(1.0 / 2.2);
            side[3 * i + c] = (expected * 65535.0).round() as u16;
            side[3 * (n + i) + c] = converted[3 * i + c];
        }
    }
    negfix_io::tifout::save_tiff_rgb16_icc(
        std::path::Path::new("tests/diag-expected_vs_converted.tif"),
        w * 2,
        h,
        &side,
    )
    .unwrap();
    println!("côte à côte écrit : tests/diag-expected_vs_converted.tif");
}
