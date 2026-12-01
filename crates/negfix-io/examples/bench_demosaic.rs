//! Bench de vitesse de la dématisation : mosaic f32 Bayer 26 Mpx.

use negfix_io::raw::{build_interp_plan, demosaic_window};
use std::time::Instant;

static PATTERN: [[usize; 2]; 2] = [[0, 1], [1, 2]];

fn main() {
    let (w, h) = (6240usize, 4160usize); // ~26 Mpx, taille typique RAF
    let n = w * h;
    println!("mosaic {}x{} ({} Mpx)", w, h, n / 1_000_000);

    let mut mosaic = vec![0f32; n];
    for (i, v) in mosaic.iter_mut().enumerate() {
        let x = i % w;
        let y = i / w;
        *v = ((x ^ y) & 0xFF) as f32 / 255.0;
    }

    let plan = build_interp_plan(2, 2, |x: i32, y: i32| {
        PATTERN[(y.rem_euclid(2)) as usize][(x.rem_euclid(2)) as usize]
    });

    for run in 1..=3 {
        let t = Instant::now();
        let out = demosaic_window(&mosaic, w, h, 0, 0, w, h, (2, 2), &plan);
        let el = t.elapsed();
        println!(
            "run {run} : demosaic {:.2}s (checksum {})",
            el.as_secs_f32(),
            out[100] as u64 + out[out.len() / 2] as u64
        );
    }
}
