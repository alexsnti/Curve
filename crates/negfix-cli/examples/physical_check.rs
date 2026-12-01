//! Vérification sur un négatif PHYSIQUE (courbe H&D) :
//! une scène plus claire expose plus le film -> densité plus forte -> scan plus sombre.
//!
//!   D_c = d_min_c + gamma_c * log10(H / H_min)   (partie rectiligne de la courbe H&D)
//!   T_c = 10^-D_c                                 (transmittance mesurée par le scanner)
//!
//! Affiche, pour une rampe de gris de la scène (en diaphs), la sortie encodée
//! de chaque mode d'inversion. Une inversion correcte est croissante et neutre.
//!
//! Usage : cargo run --release -p negfix-cli --example physical_check

use negfix_core::{
    compose_luts, film_profile, AutoTone, ConvertNegative, ConvertOptions, EncodeOutput, Image3, InversionMode,
    Pipeline, ToneCurveApply, TonePreset, WBMode,
};

fn main() {
    // gammas de couches typiques d'un négatif couleur (C41) et base orange
    let d_min = [0.25f32, 0.65, 0.90];
    let gamma = [0.60f32, 0.55, 0.50];
    // rampe : 9 diaphs de la scène, du noir (-6 EV sous gris 18 %) au blanc (+3 EV)
    let stops: Vec<f32> = (0..=90).map(|k| -6.0 + k as f32 * 0.1).collect();
    let (w, h) = (stops.len() as u32, 40u32);
    let n = (w * h) as usize;
    let mut img = Image3::new(w, h);
    for y in 0..h as usize {
        for x in 0..w as usize {
            let ev = stops[x];
            // ligne du bas : bordure de film (non exposée)
            let border = y >= h as usize - 6;
            for c in 0..3 {
                let log_h = if border { 0.0 } else { (ev + 6.0) * 0.30103 }; // log10(H/H_min)
                let d = d_min[c] + gamma[c] * log_h;
                img.data[c * n + y * w as usize + x] = 10f32.powf(-d);
            }
        }
    }

    for (label, inv) in [("density", InversionMode::Density), ("linear", InversionMode::Linear)] {
        let mut im = img.clone();
        let opts = ConvertOptions { inversion: inv, wb: WBMode::None, detect_border: false, ..Default::default() };
        Pipeline::new()
            .push(Box::new(ConvertNegative { opts }))
            .push(Box::new(ToneCurveApply { luts: compose_luts(film_profile("generic"), TonePreset::Print) }))
            .push(Box::new(AutoTone))
            .push(Box::new(EncodeOutput))
            .execute(&mut im);
        println!("== mode {label}");
        println!("  EV scène |   R      G      B   (sortie encodée)");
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
