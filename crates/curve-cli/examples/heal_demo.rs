//! Spot-healing trial on marks located by hand.
//! Usage: heal_demo <scan> <output.jpg>
use curve_core::*;
use curve_io::{autocrop::detect_frame, load_rgb16, CropNorm, Rgb16};
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let full = load_rgb16(std::path::Path::new(&a[1])).unwrap();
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
    let th = curve_io::thumbnail_rgb16(&src, 3000);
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
    let before = img.clone();
    // positions read off the 1550x1600 px view
    let pts = [
        (365.0, 130.0),
        (1185.0, 212.0),
        (960.0, 372.0),
        (1390.0, 412.0),
    ];
    let spots: Vec<Spot> = pts
        .iter()
        .map(|&(x, y)| Spot {
            x: x / 1550.0,
            y: y / 1600.0,
            r: 0.011,
        })
        .collect();
    heal_spots(&mut img, &spots);
    // sheet: for each point, before (top) / after (bottom), 240x240 px at 1:1
    let (w, n) = (img.w as usize, img.plane_len());
    let size = 240usize;
    let mut out = vec![0u16; 3 * (size * pts.len()) * (size * 2)];
    let ow = size * pts.len();
    for (k, s) in spots.iter().enumerate() {
        let (cx, cy) = (
            (s.x * (img.w - 1) as f32) as i64,
            (s.y * (img.h - 1) as f32) as i64,
        );
        for row in 0..2 {
            let im = if row == 0 { &before } else { &img };
            for y in 0..size {
                for x in 0..size {
                    let sx = (cx - size as i64 / 2 + x as i64).clamp(0, img.w as i64 - 1) as usize;
                    let sy = (cy - size as i64 / 2 + y as i64).clamp(0, img.h as i64 - 1) as usize;
                    for c in 0..3 {
                        out[3 * ((row * size + y) * ow + k * size + x) + c] =
                            (im.data[c * n + sy * w + sx].clamp(0.0, 1.0) * 65535.0) as u16;
                    }
                }
            }
        }
    }
    curve_io::save_rgb16(
        std::path::Path::new(&a[2]),
        &Rgb16 {
            w: ow as u32,
            h: (size * 2) as u32,
            data: out,
        },
    )
    .unwrap();
}
