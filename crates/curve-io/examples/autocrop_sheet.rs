//! Tests frame detection on a folder of scans and writes a contact sheet.
//! Usage: autocrop_sheet <folder> <output.jpg>
use curve_io::{autocrop::detect_frame, load_rgb16, Rgb16};

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let mut files: Vec<std::path::PathBuf> = std::fs::read_dir(&a[1])
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.extension()
                .map_or(false, |e| e.eq_ignore_ascii_case("raf"))
        })
        .collect();
    files.sort();
    let cell = 300usize;
    let cols = 4usize;
    let rows = (files.len() + cols - 1) / cols;
    let (sw, sh) = (cols * cell, rows * cell);
    let mut sheet = vec![20u16; 3 * sw * sh];
    for (k, f) in files.iter().enumerate() {
        let img = load_rgb16(f).unwrap();
        let th = curve_io::thumbnail_rgb16(&img, cell as u32 - 8);
        let (tw, th_h) = (th.w as usize, th.h as usize);
        let (ox, oy) = ((k % cols) * cell + 4, (k / cols) * cell + 4);
        let crop = detect_frame(&img);
        match crop {
            Some(c) => println!(
                "{:<24} frame x {:.3}-{:.3}  y {:.3}-{:.3}",
                f.file_name().unwrap().to_string_lossy(),
                c.x0,
                c.x1,
                c.y0,
                c.y1
            ),
            None => println!("{:<24} NO FRAME", f.file_name().unwrap().to_string_lossy()),
        }
        for y in 0..th_h {
            for x in 0..tw {
                let (xn, yn) = (x as f32 / tw as f32, y as f32 / th_h as f32);
                let inside = crop.map_or(true, |c| {
                    xn >= c.x0 && xn <= c.x1 && yn >= c.y0 && yn <= c.y1
                });
                let border = crop.map_or(false, |c| {
                    let t = 0.006;
                    let on_x = (xn - c.x0).abs() < t || (xn - c.x1).abs() < t;
                    let on_y = (yn - c.y0).abs() < t || (yn - c.y1).abs() < t;
                    (on_x && yn >= c.y0 - t && yn <= c.y1 + t)
                        || (on_y && xn >= c.x0 - t && xn <= c.x1 + t)
                });
                for c in 0..3 {
                    let v = th.data[3 * (y * tw + x) + c];
                    let v = if border {
                        if c == 0 {
                            65535
                        } else {
                            0
                        }
                    } else if inside {
                        v
                    } else {
                        v / 4
                    };
                    sheet[3 * ((oy + y) * sw + ox + x) + c] = v;
                }
            }
        }
    }
    // the sheet is 16-bit linear: encode it to make it readable
    let data: Vec<u16> = sheet
        .iter()
        .map(|&v| ((v as f32 / 65535.0).powf(1.0 / 2.2) * 65535.0) as u16)
        .collect();
    curve_io::save_rgb16(
        std::path::Path::new(&a[2]),
        &Rgb16 {
            w: sw as u32,
            h: sh as u32,
            data,
        },
    )
    .unwrap();
}
