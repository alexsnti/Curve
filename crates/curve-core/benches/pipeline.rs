//! Benchmarks of the conversion pipeline on a preview-sized synthetic negative.
//!
//! ```text
//! cargo bench -p curve-core --bench pipeline                              # run
//! cargo bench -p curve-core --bench pipeline -- --save-baseline before    # record a baseline
//! cargo bench -p curve-core --bench pipeline -- --baseline before         # compare after a change
//! ```

use criterion::{black_box, criterion_group, criterion_main, Criterion};
use curve_core::*;

// about the size of the GUI preview (see PREVIEW_EDGE / SOURCE_EDGE in curve-gui)
const W: usize = 2048;
const H: usize = 1365;

fn negative() -> Image3 {
    let d_min = [0.25f32, 0.65, 0.90];
    let gamma = [0.70f32, 0.60, 0.50];
    let mut img = Image3::new(W as u32, H as u32);
    let n = W * H;
    for y in 0..H {
        for x in 0..W {
            let t = (x + y) as f32 / (W + H) as f32;
            for c in 0..3 {
                img.data[c * n + y * W + x] = 10f32.powf(-(d_min[c] + gamma[c] * t * 2.2));
            }
        }
    }
    img
}

fn print_opts() -> ConvertOptions {
    ConvertOptions {
        inversion: InversionMode::Print,
        ..ConvertOptions::default()
    }
}

fn convert_pipeline(opts: ConvertOptions, analysis: Option<FilmAnalysis>) -> Pipeline {
    Pipeline::new()
        .push(Box::new(Linearize {
            gamma_in: opts.gamma_in,
        }))
        .push(Box::new(ConvertNegative { opts, analysis }))
        .push(Box::new(HueLookStage {
            look: HueLook::default(),
        }))
        .push(Box::new(EncodeOutput))
}

fn bench(c: &mut Criterion) {
    let src = negative();
    let opts = print_opts();
    let mut g = c.benchmark_group("pipeline_2048x1365");
    g.sample_size(20);

    // film analysis alone (cached by the GUI between slider moves)
    let mut lin = src.clone();
    Linearize { gamma_in: 1.0 }.run(&mut lin);
    g.bench_function("analyze", |b| b.iter(|| analyze(black_box(&lin), &opts)));

    // what a slider move costs when the analysis is cached
    let analysis = analyze(&lin, &opts);
    g.bench_function("print_convert_cached_analysis", |b| {
        b.iter_batched(
            || src.clone(),
            |mut img| convert_pipeline(opts, Some(analysis.clone())).execute(&mut img),
            criterion::BatchSize::LargeInput,
        )
    });

    // first render of an image: analysis + conversion
    g.bench_function("print_convert_full", |b| {
        b.iter_batched(
            || src.clone(),
            |mut img| convert_pipeline(opts, None).execute(&mut img),
            criterion::BatchSize::LargeInput,
        )
    });

    // tone-curve path
    let linear = ConvertOptions {
        inversion: InversionMode::Linear,
        ..ConvertOptions::default()
    };
    g.bench_function("linear_tone_convert_full", |b| {
        b.iter_batched(
            || src.clone(),
            |mut img| {
                Pipeline::new()
                    .push(Box::new(Linearize { gamma_in: 1.0 }))
                    .push(Box::new(ConvertNegative {
                        opts: linear,
                        analysis: None,
                    }))
                    .push(Box::new(ToneCurveApply {
                        luts: compose_luts(Some(&FILM_PROFILES[0]), TonePreset::Soft),
                    }))
                    .push(Box::new(AutoTone))
                    .push(Box::new(EncodeOutput))
                    .execute(&mut img)
            },
            criterion::BatchSize::LargeInput,
        )
    });

    // retouch on a positive: light/color, detail (blur) and effects
    let mut positive = src.clone();
    convert_pipeline(opts, None).execute(&mut positive);
    let retouch = Retouch {
        exposure: 0.3,
        contrast: 15.0,
        saturation: 10.0,
        clarity: 20.0,
        sharpness: 40.0,
        grain: 20.0,
        vignette: -10.0,
        ..Retouch::default()
    };
    g.bench_function("retouch_apply", |b| {
        b.iter_batched(
            || positive.clone(),
            |mut img| {
                RetouchApply {
                    settings: retouch.clone(),
                }
                .run(&mut img)
            },
            criterion::BatchSize::LargeInput,
        )
    });
    g.finish();
}

criterion_group!(benches, bench);
criterion_main!(benches);
