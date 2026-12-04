//! Calibration loop demo, end to end on a synthetic scan: rasterize a
//! ColorChecker scene, expose a physical negative of it (H&D curve + dye
//! crosstalk + orange base), run the real conversion pipeline, sample the
//! chart and fit a film profile against the nominal reference.
//!
//! Usage: cargo run --release -p curve-cli --example calib_demo

use curve_core::{
    calib, ConvertNegative, ConvertOptions, Image3, InversionMode, Linearize, Pipeline, WBMode,
};

// scene ---------------------------------------------------------------

const COLS: usize = 6;
const ROWS: usize = 4;
const CELL: usize = 80;
// film border (unexposed) around the chart
const BORDER: usize = 40;

fn cc24_linear(row: usize, col: usize) -> [f32; 3] {
    let p = &calib::CC24[row * COLS + col];
    [
        calib::Trc::Srgb.decode(p.srgb[0] as f32 / 255.0),
        calib::Trc::Srgb.decode(p.srgb[1] as f32 / 255.0),
        calib::Trc::Srgb.decode(p.srgb[2] as f32 / 255.0),
    ]
}

/// Physical negative of the chart scene. Exposed film:
///   D_c = d_min_c + gamma_c * log10(scene / S_LO)  (+ crosstalk between layers)
///   T_c = 10^-D_c
/// Unexposed border stays at the orange film base (scene = fog level).
fn expose_negative() -> (Image3, calib::Corners) {
    let d_min = [0.25f32, 0.65, 0.90];
    let gamma = [0.70f32, 0.60, 0.50];
    const S_LO: f32 = 1.0 / 128.0;
    const CROSSTALK: f32 = 0.08; // dye leaks into the other channels

    let w = (BORDER * 2 + COLS * CELL) as u32;
    let h = (BORDER * 2 + ROWS * CELL) as u32;
    let n = (w * h) as usize;
    let fog = S_LO * 0.7; // a touch above black: base+fog
    let mut img = Image3::new(w, h);
    for y in 0..h as usize {
        for x in 0..w as usize {
            let scene = if x >= BORDER
                && x < BORDER + COLS * CELL
                && y >= BORDER
                && y < BORDER + ROWS * CELL
            {
                cc24_linear((y - BORDER) / CELL, (x - BORDER) / CELL)
            } else {
                [fog, fog, fog]
            };
            let i = y * w as usize + x;
            let mean = (scene[0] + scene[1] + scene[2]) / 3.0;
            for c in 0..3 {
                // crosstalk: each layer also "sees" a bit of the others
                let leaked = scene[c] * (1.0 - CROSSTALK) + mean * CROSSTALK;
                let d = d_min[c] + gamma[c] * (leaked.max(fog) / S_LO).log10().max(0.0);
                img.data[c * n + i] = 10f32.powf(-d);
            }
        }
    }

    let corner = |row: usize, col: usize| {
        (
            (BORDER + col * CELL + CELL / 2) as f32,
            (BORDER + row * CELL + CELL / 2) as f32,
        )
    };
    let corners = calib::Corners {
        tl: corner(0, 0),
        tr: corner(0, COLS - 1),
        br: corner(ROWS - 1, COLS - 1),
        bl: corner(ROWS - 1, 0),
    };
    (img, corners)
}

fn main() {
    let (mut negative, corners) = expose_negative();
    println!(
        "synthetic negative: {}x{}, orange base, crosstalk 8%",
        negative.w, negative.h
    );

    let opts = ConvertOptions {
        wb: WBMode::Dynamic,
        inversion: InversionMode::Density,
        auto_tone: false, // calibration measures the pre-LUT linear image
        ..Default::default()
    };
    Pipeline::new()
        .push(Box::new(Linearize { gamma_in: 1.0 }))
        .push(Box::new(ConvertNegative {
            opts,
            analysis: None,
        }))
        .execute(&mut negative);
    let sources = calib::sample_chart(&negative, &corners).unwrap();

    let res = calib::fit_profile(&sources, None, 800);
    println!(
        "fit: mean dE00 {:.2} -> {:.2} (max {:.2}, neutrals {:.2}) in {} iterations",
        res.mean_before, res.mean_after, res.max_after, res.neutrals_after, res.iterations
    );
    for c in 0..3 {
        let pts: Vec<String> = res.points[c]
            .iter()
            .map(|p| format!("({:.1}, {:.3})", p.0, p.1))
            .collect();
        println!("  ch{c}: [{}]", pts.join(", "));
    }

    // after-fit report on the rendered patches
    let luts: [Vec<f32>; 3] = [
        curve_core::monotone_lut(&res.points[0], curve_core::LUT_LEN),
        curve_core::monotone_lut(&res.points[1], curve_core::LUT_LEN),
        curve_core::monotone_lut(&res.points[2], curve_core::LUT_LEN),
    ];
    let mut enc24 = [[0f32; 3]; 24];
    for (i, s) in sources.iter().enumerate() {
        enc24[i] = calib::apply_profile_to_sample(&luts, *s);
    }
    let rep = calib::evaluate(&enc24, calib::Trc::Gamma22);
    let mut worst: Vec<_> = (0..24).collect();
    worst.sort_by(|&a, &b| {
        rep.patches[b]
            .de00
            .partial_cmp(&rep.patches[a].de00)
            .unwrap()
    });
    print!("worst 3 after fit:");
    for i in &worst[..3] {
        print!(" {} dE={:.2}", rep.patches[*i].name, rep.patches[*i].de00);
    }
    println!();
}
