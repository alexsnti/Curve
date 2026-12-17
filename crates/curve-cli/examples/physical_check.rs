//! Check on a PHYSICAL negative (H&D curve):
//! a brighter scene exposes the film more -> higher density -> darker scan.
//!
//!   D_c = d_min_c + gamma_c * log10(H / H_min)   (straight-line portion of the H&D curve)
//!   T_c = 10^-D_c                                 (transmittance measured by the scanner)
//!
//! Prints, for a gray ramp of the scene (in stops), the encoded output
//! of each inversion mode. A correct inversion is increasing and neutral.
//!
//! Usage: cargo run --release -p curve-cli --example physical_check

use curve_core::{
    compose_luts, film_profile, AutoTone, ConvertNegative, ConvertOptions, EncodeOutput, Image3,
    InversionMode, Pipeline, ToneCurveApply, TonePreset, WBMode,
};

fn main() {
    // typical layer gammas of a color negative (C41) and orange base
    let d_min = [0.25f32, 0.65, 0.90];
    let gamma = [0.60f32, 0.55, 0.50];
    // ramp: 9 stops of the scene, from black (-6 EV below 18% gray) to white (+3 EV)
    let stops: Vec<f32> = (0..=90).map(|k| -6.0 + k as f32 * 0.1).collect();
    let (w, h) = (stops.len() as u32, 40u32);
    let n = (w * h) as usize;
    let mut img = Image3::new(w, h);
    for y in 0..h as usize {
        for x in 0..w as usize {
            let ev = stops[x];
            // bottom row: film border (unexposed)
            let border = y >= h as usize - 6;
            for c in 0..3 {
                let log_h = if border {
                    0.0
                } else {
                    (ev + 6.0) * std::f32::consts::LOG10_2
                }; // log10(H/H_min)
                let d = d_min[c] + gamma[c] * log_h;
                img.data[c * n + y * w as usize + x] = 10f32.powf(-d);
            }
        }
    }

    for (label, inv) in [
        ("linear", InversionMode::Linear),
        ("print", InversionMode::Print),
    ] {
        let mut im = img.clone();
        let opts = ConvertOptions {
            inversion: inv,
            wb: WBMode::None,
            detect_border: false,
            ..Default::default()
        };
        Pipeline::new()
            .push(Box::new(ConvertNegative {
                opts,
                analysis: None,
            }))
            .push(Box::new(ToneCurveApply {
                luts: compose_luts(film_profile("generic"), TonePreset::Print),
            }))
            .push(Box::new(AutoTone))
            .push(Box::new(EncodeOutput))
            .execute(&mut im);
        println!("== mode {label}");
        println!("  EV scene |   R      G      B   (encoded output)");
        for &ev in &[-6.0f32, -4.0, -2.0, -1.0, 0.0, 1.0, 2.0, 3.0] {
            let x = stops.iter().position(|s| (s - ev).abs() < 1e-3).unwrap();
            let i = 10 * w as usize + x;
            println!(
                "  {:+5.1}    | {:.3}  {:.3}  {:.3}",
                ev,
                im.data[i],
                im.data[n + i],
                im.data[2 * n + i]
            );
        }
    }
}
