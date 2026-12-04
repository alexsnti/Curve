//! Positive of a scan, detected frame, as a thumbnail of chosen size. Usage: one_scan <scan> <output.jpg> <size>
use curve_core::*;
use curve_io::{autocrop::detect_frame, load_rgb16, CropNorm, Rgb16};
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let full = load_rgb16(std::path::Path::new(&a[1])).unwrap();
    let edge: u32 = a[3].parse().unwrap();
    let src = match detect_frame(&full) {
        Some(c) => curve_io::crop_rgb16(
            &full,
            CropNorm {
                x0: c.x0,
                y0: c.y0,
                x1: c.x1,
                y1: c.y1,
            },
        ),
        None => full.clone(),
    };
    let th: Rgb16 = curve_io::thumbnail_rgb16(&src, edge);
    let mut img = Image3::from_rgb16(th.w, th.h, &th.data);
    Pipeline::new()
        .push(Box::new(Linearize { gamma_in: 1.0 }))
        .push(Box::new(ConvertNegative {
            opts: ConvertOptions::default(),
            analysis: None,
        }))
        .push(Box::new(ToneCurveApply {
            luts: compose_luts(film_profile("generic"), TonePreset::Print),
        }))
        .push(Box::new(AutoTone))
        .push(Box::new(EncodeOutput))
        .execute(&mut img);
    curve_io::save_rgb16(
        std::path::Path::new(&a[2]),
        &Rgb16 {
            w: th.w,
            h: th.h,
            data: img.to_rgb16(),
        },
    )
    .unwrap();
    println!("{}x{}", th.w, th.h);
}
