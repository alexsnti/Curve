//! Génère un négatif couleur synthétique (TIFF 16 bits, linéaire) pour tester la CLI.
//!
//! Modèle physique (courbe H&D) : la scène claire expose plus le film.
//!          D_c   = d_min_c + gamma_c * log10(scene_c / S_LO)
//!          lin_c = 10^-D_c
//! La scène (linéaire, S_LO..1) est un dégradé 2D + teintures primaires ;
//! une bande de 12 px en haut reste non exposée (bord de pellicule).

use std::path::PathBuf;

use negfix_io::{save_rgb16, Rgb16};

fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let args: Vec<String> = std::env::args().collect();
    let out = args
        .get(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("synthetic-negative.tif"));
    let (w, h) = (512usize, 384usize);

    let d_min = [0.25f32, 0.65, 0.90]; // base film orange
    let gamma = [0.70f32, 0.60, 0.50]; // pentes des couches cyan / magenta / jaune
    const S_LO: f32 = 1.0 / 128.0; // 7 IL de scène

    let mut data = vec![0u16; 3 * w * h];
    for y in 0..h {
        for x in 0..w {
            let nx = x as f32 / (w - 1) as f32;
            let ny = y as f32 / (h - 1) as f32;
            // scène : dégradés croisés + patchs primaires
            let mut scene = [
                (nx * 0.7 + ny * 0.2),
                (ny * 0.7 + nx * 0.2),
                0.5 + 0.5 * (nx * ny),
            ];
            // patchs de contrôle (coin haut-droit : rouge, bas-gauche : bleu)
            if x > w * 3 / 4 && y < h / 4 {
                scene = [0.9, 0.1, 0.1];
            } else if x < w / 4 && y > h * 3 / 4 {
                scene = [0.1, 0.1, 0.9];
            }
            if y < 12 {
                scene = [S_LO; 3]; // bord non exposé : base film
            }
            for c in 0..3 {
                let dens = d_min[c] + gamma[c] * (scene[c].clamp(S_LO, 1.0) / S_LO).log10();
                let lin = 10f32.powf(-dens);
                data[c + 3 * (y * w + x)] = (lin * 65535.0).round() as u16;
            }
        }
    }

    save_rgb16(&out, &Rgb16 { w: w as u32, h: h as u32, data })?;
    eprintln!("négatif synthétique écrit : {}", out.display());
    Ok(())
}
