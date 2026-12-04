//! Quick preview: loads a scan, 1000 px thumbnail, writes negative + positive (JPEG) side by side.
//! Usage: preview <scan> <output.jpg> [color_separation] [film_gamma] [x0,y0,x1,y1] [rot]
//! Env: CURVE_RENDER=linear|density|print (default linear), CURVE_PRESAT, CURVE_PRESET.
use curve_core::*;
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let src = curve_io::load_rgb16(std::path::Path::new(&a[1])).unwrap();
    let mut src = src;
    if let Some(c) = a.get(5).filter(|c| c.as_str() != "-") {
        let v: Vec<f32> = c.split(',').map(|x| x.parse().unwrap()).collect();
        src = curve_io::crop_rgb16(
            &src,
            curve_io::CropNorm {
                x0: v[0],
                y0: v[1],
                x1: v[2],
                y1: v[3],
            },
        );
    }
    if let Some(r) = a.get(6) {
        src = curve_io::rotate_rgb16(&src, r.parse().unwrap());
    }
    let th = curve_io::thumbnail_rgb16(&src, 1000);
    let mut opts = ConvertOptions::default();
    if let Some(s) = a.get(3).filter(|s| s.as_str() != "-") {
        opts.color_separation = s.parse().unwrap();
    }
    if let Some(s) = a.get(4).filter(|s| s.as_str() != "-") {
        opts.film_gamma = s.parse().unwrap();
    }
    if let Some(w) = a.get(7) {
        opts.wb = match w.as_str() {
            "dynamic" => WBMode::Dynamic,
            "midtone" => WBMode::Midtone,
            "shadow" => WBMode::Shadow,
            "highlight" => WBMode::Highlight,
            _ => WBMode::None,
        };
    }
    opts.inversion = match std::env::var("CURVE_RENDER").as_deref() {
        Ok("density") => InversionMode::Density,
        Ok("print") => InversionMode::Print,
        _ => InversionMode::Linear,
    };
    let mut img = Image3::from_rgb16(th.w, th.h, &th.data);
    let mut pipeline = Pipeline::new()
        .push(Box::new(Linearize { gamma_in: 1.0 }))
        .push(Box::new(PreSaturation {
            amount: std::env::var("CURVE_PRESAT")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(1.0),
        }))
        .push(Box::new(ConvertNegative {
            opts,
            analysis: None,
        }));
    if !opts.renders_print() {
        pipeline = pipeline
            .push(Box::new(ToneCurveApply {
                luts: compose_luts(film_profile("generic"), TonePreset::Print),
            }))
            .push(Box::new(AutoTone));
    }
    pipeline
        .push(Box::new(EncodeOutput))
        .push(Box::new(RetouchApply {
            settings: std::env::var("CURVE_PRESET")
                .ok()
                .map(|p| {
                    parse_preset(&std::fs::read_to_string(p).unwrap())
                        .unwrap()
                        .retouch
                })
                .unwrap_or_default(),
        }))
        .execute(&mut img);
    eprintln!("{}", LAST_ANALYSIS.lock().unwrap());
    let pos = img.to_rgb16();
    let (w, h) = (th.w as usize, th.h as usize);
    let mut side = vec![0u16; 3 * w * h * 2];
    for y in 0..h {
        for x in 0..w {
            for c in 0..3 {
                // negative displayed with gamma 2.2 to be readable
                let n = (th.data[3 * (y * w + x) + c] as f32 / 65535.0).powf(1.0 / 2.2);
                side[3 * (y * 2 * w + x) + c] = (n * 65535.0) as u16;
                side[3 * (y * 2 * w + w + x) + c] = pos[3 * (y * w + x) + c];
            }
        }
    }
    curve_io::save_rgb16(
        std::path::Path::new(&a[2]),
        &curve_io::Rgb16 {
            w: (2 * w) as u32,
            h: h as u32,
            data: side,
        },
    )
    .unwrap();
}
