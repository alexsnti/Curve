//! Generates a synthetic color negative (16-bit TIFF, linear) to test the CLI.
//!
//! Physical model (H&D curve): a brighter scene exposes the film more.
//!          D_c   = d_min_c + gamma_c * log10(scene_c / S_LO)
//!          lin_c = 10^-D_c
//! The scene (linear, S_LO..1) is a 2D gradient + primary tints;
//! a 12 px band at the top stays unexposed (film edge).

use std::path::PathBuf;

use curve_io::{save_rgb16, Rgb16};

fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let args: Vec<String> = std::env::args().collect();
    let out = args
        .get(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("synthetic-negative.tif"));
    let (w, h) = (512usize, 384usize);

    let d_min = [0.25f32, 0.65, 0.90]; // orange film base
    let gamma = [0.70f32, 0.60, 0.50]; // slopes of the cyan / magenta / yellow layers
    const S_LO: f32 = 1.0 / 128.0; // 7 stops of scene

    let mut data = vec![0u16; 3 * w * h];
    for y in 0..h {
        for x in 0..w {
            let nx = x as f32 / (w - 1) as f32;
            let ny = y as f32 / (h - 1) as f32;
            // scene: crossed gradients + primary patches
            let mut scene = [
                (nx * 0.7 + ny * 0.2),
                (ny * 0.7 + nx * 0.2),
                0.5 + 0.5 * (nx * ny),
            ];
            // control patches (top-right corner: red, bottom-left: blue)
            if x > w * 3 / 4 && y < h / 4 {
                scene = [0.9, 0.1, 0.1];
            } else if x < w / 4 && y > h * 3 / 4 {
                scene = [0.1, 0.1, 0.9];
            }
            if y < 12 {
                scene = [S_LO; 3]; // unexposed edge: film base
            }
            for c in 0..3 {
                let dens = d_min[c] + gamma[c] * (scene[c].clamp(S_LO, 1.0) / S_LO).log10();
                let lin = 10f32.powf(-dens);
                data[c + 3 * (y * w + x)] = (lin * 65535.0).round() as u16;
            }
        }
    }

    save_rgb16(
        &out,
        &Rgb16 {
            w: w as u32,
            h: h as u32,
            data,
        },
    )?;
    eprintln!("synthetic negative written: {}", out.display());
    Ok(())
}
