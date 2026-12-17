//! Golden tests: the whole conversion pipeline on a synthetic negative, compared with
//! reference values stored in `tests/golden/*.txt`.
//!
//! They exist to make refactors and optimizations safe: any change that alters the
//! rendered pixels beyond `TOLERANCE` fails here. When a change is *meant* to alter the
//! rendering, review it, then regenerate the references:
//!
//! ```text
//! UPDATE_GOLDEN=1 cargo test -p curve-core --test golden
//! ```

use curve_core::*;
use std::path::PathBuf;

const W: usize = 96;
const H: usize = 64;
/// Film border rows at the top (unexposed film, gives an exact d_min).
const BASE_ROWS: usize = 6;
/// The reference is a GRID x GRID sample of the output, 3 values (u8) per sample.
const GRID: usize = 8;
/// Allowed difference per value, in 8-bit levels: absorbs float differences between
/// platforms (libm, fused multiply-add), not real changes.
const TOLERANCE: i32 = 2;

/// Deterministic physical negative: D_c = d_min_c + gamma_c * log10(H / H_min), with a
/// different gamma per layer, a diagonal exposure ramp and a film border at the top.
fn synthetic_negative() -> Image3 {
    let d_min = [0.25f32, 0.65, 0.90];
    let gamma = [0.70f32, 0.60, 0.50];
    let mut img = Image3::new(W as u32, H as u32);
    let n = W * H;
    for y in 0..H {
        for x in 0..W {
            let log_h = if y < BASE_ROWS {
                0.0
            } else {
                let t = (x + y - BASE_ROWS) as f32 / ((W - 1 + H - 1 - BASE_ROWS) as f32);
                t * 2.2
            };
            for c in 0..3 {
                img.data[c * n + y * W + x] = 10f32.powf(-(d_min[c] + gamma[c] * log_h));
            }
        }
    }
    img
}

/// Same stage order as the GUI preview and the CLI.
fn render(opts: ConvertOptions, tone: Option<TonePreset>, retouch: Option<Retouch>) -> Image3 {
    let mut img = synthetic_negative();
    let mut pipeline = Pipeline::new()
        .push(Box::new(Linearize {
            gamma_in: opts.gamma_in,
        }))
        .push(Box::new(ConvertNegative {
            opts,
            analysis: None,
        }))
        .push(Box::new(HueLookStage {
            look: HueLook::default(),
        }));
    if let Some(tone) = tone {
        pipeline = pipeline
            .push(Box::new(ToneCurveApply {
                luts: compose_luts(Some(&FILM_PROFILES[0]), tone),
            }))
            .push(Box::new(AutoTone));
    }
    if let Some(settings) = retouch {
        pipeline = pipeline.push(Box::new(RetouchApply { settings }));
    }
    pipeline.push(Box::new(EncodeOutput)).execute(&mut img);
    img
}

fn sample_grid(img: &Image3) -> Vec<u8> {
    let rgb = img.to_rgb16();
    let mut out = Vec::with_capacity(GRID * GRID * 3);
    for gy in 0..GRID {
        for gx in 0..GRID {
            let x = (gx * 2 + 1) * W / (GRID * 2);
            let y = (gy * 2 + 1) * H / (GRID * 2);
            for c in 0..3 {
                out.push((rgb[3 * (y * W + x) + c] >> 8) as u8);
            }
        }
    }
    out
}

fn golden_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden")
        .join(format!("{name}.txt"))
}

fn check(name: &str, img: &Image3) {
    let got = sample_grid(img);
    let path = golden_path(name);
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        let text: Vec<String> = got
            .chunks(GRID * 3)
            .map(|row| {
                row.iter()
                    .map(|v| v.to_string())
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect();
        std::fs::write(&path, text.join("\n") + "\n").unwrap();
        return;
    }
    let text = std::fs::read_to_string(&path).unwrap_or_else(|_| {
        panic!("missing reference {path:?}: run with UPDATE_GOLDEN=1 to create it")
    });
    let want: Vec<i32> = text
        .split_whitespace()
        .map(|v| v.parse().expect("golden file: not a number"))
        .collect();
    assert_eq!(
        want.len(),
        got.len(),
        "{name}: reference has the wrong size"
    );
    let worst = want
        .iter()
        .zip(&got)
        .map(|(w, g)| (w - *g as i32).abs())
        .max()
        .unwrap();
    assert!(
        worst <= TOLERANCE,
        "{name}: rendering drifted by {worst}/255 (tolerance {TOLERANCE}). If intended, \
         regenerate with UPDATE_GOLDEN=1 and review the diff of tests/golden/{name}.txt"
    );
}

fn print_opts() -> ConvertOptions {
    ConvertOptions {
        inversion: InversionMode::Print,
        ..ConvertOptions::default()
    }
}

#[test]
fn color_negative_print_mode() {
    assert!(print_opts().renders_print());
    check("print", &render(print_opts(), None, None));
}

#[test]
fn color_negative_linear_with_tone_curve() {
    let opts = ConvertOptions {
        inversion: InversionMode::Linear,
        ..ConvertOptions::default()
    };
    assert!(!opts.renders_print());
    check("linear_soft", &render(opts, Some(TonePreset::Soft), None));
}

#[test]
fn black_and_white_negative() {
    let opts = ConvertOptions {
        color_model: ColorModel::NegativeBW,
        inversion: InversionMode::Linear,
        ..ConvertOptions::default()
    };
    check("bw", &render(opts, Some(TonePreset::Linear), None));
}

#[test]
fn slide_positive() {
    let opts = ConvertOptions {
        color_model: ColorModel::Slide,
        inversion: InversionMode::Linear,
        ..ConvertOptions::default()
    };
    check("slide", &render(opts, Some(TonePreset::Linear), None));
}

#[test]
fn print_mode_with_retouch() {
    let retouch = Retouch {
        exposure: 0.5,
        contrast: 20.0,
        saturation: 10.0,
        vignette: -15.0,
        ..Retouch::default()
    };
    check("print_retouch", &render(print_opts(), None, Some(retouch)));
}

/// The render must not depend on thread scheduling: two runs are bit-identical.
#[test]
fn rendering_is_deterministic() {
    let a = render(print_opts(), None, None).to_rgb16();
    let b = render(print_opts(), None, None).to_rgb16();
    assert_eq!(a, b);
}
