//! Dust detection trial: bright, small, isolated spots on the positive.
//! Usage: dust_sheet <folder> <output.jpg> [threshold] [max_area]
use curve_core::*;
use curve_io::{autocrop::detect_frame, load_rgb16, CropNorm, Rgb16};

/// Square moving average using sum tables (edges replicated).
fn box_mean(src: &[f32], w: usize, h: usize, r: usize) -> Vec<f32> {
    let mut sat = vec![0f64; (w + 1) * (h + 1)];
    for y in 0..h {
        for x in 0..w {
            sat[(y + 1) * (w + 1) + x + 1] =
                src[y * w + x] as f64 + sat[y * (w + 1) + x + 1] + sat[(y + 1) * (w + 1) + x]
                    - sat[y * (w + 1) + x];
        }
    }
    let mut out = vec![0f32; w * h];
    for y in 0..h {
        let (y0, y1) = (y.saturating_sub(r), (y + r + 1).min(h));
        for x in 0..w {
            let (x0, x1) = (x.saturating_sub(r), (x + r + 1).min(w));
            let s = sat[y1 * (w + 1) + x1] - sat[y0 * (w + 1) + x1] - sat[y1 * (w + 1) + x0]
                + sat[y0 * (w + 1) + x0];
            out[y * w + x] = (s / ((y1 - y0) * (x1 - x0)) as f64) as f32;
        }
    }
    out
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let thr: f32 = a.get(3).map(|s| s.parse().unwrap()).unwrap_or(0.07);
    let area_max: usize = a.get(4).map(|s| s.parse().unwrap()).unwrap_or(40);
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
    let mut sheet = vec![0u16; 3 * sw * sh];

    for (k, f) in files.iter().enumerate() {
        let full = load_rgb16(f).unwrap();
        // same frame as the app: detection, otherwise the whole image
        let crop = detect_frame(&full).map(|c| CropNorm {
            x0: c.x0,
            y0: c.y0,
            x1: c.x1,
            y1: c.y1,
        });
        let src = match crop {
            Some(c) => curve_io::crop_rgb16(&full, c),
            None => full.clone(),
        };
        let th: Rgb16 = curve_io::thumbnail_rgb16(&src, 1200);
        let (w, h) = (th.w as usize, th.h as usize);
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
        let n = w * h;
        let y: Vec<f32> = (0..n)
            .map(|i| 0.2126 * img.data[i] + 0.7152 * img.data[n + i] + 0.0722 * img.data[2 * n + i])
            .collect();
        // local background (6 px radius): a dust spot is clearly brighter than its surroundings
        let bg = box_mean(&y, w, h, 2);
        // flat areas only: low local standard deviation over 9x9 (excluding the spot itself)
        let sq: Vec<f32> = y.iter().map(|v| v * v).collect();
        let m9 = box_mean(&y, w, h, 4);
        let m9sq = box_mean(&sq, w, h, 4);
        let flat: Vec<bool> = (0..n)
            .map(|i| (m9sq[i] - m9[i] * m9[i]).max(0.0).sqrt() < 0.05)
            .collect();
        let cand: Vec<bool> = (0..n).map(|i| y[i] - bg[i] > thr && flat[i]).collect();

        // connected components: keep the small ones
        let mut seen = vec![false; n];
        let mut marks: Vec<(usize, usize, usize)> = Vec::new(); // (cx, cy, radius)
        for s in 0..n {
            if !cand[s] || seen[s] {
                continue;
            }
            let mut stack = vec![s];
            seen[s] = true;
            let (mut area, mut minx, mut maxx, mut miny, mut maxy) = (0usize, w, 0usize, h, 0usize);
            let (mut sx, mut sy) = (0usize, 0usize);
            while let Some(p) = stack.pop() {
                let (x, yy) = (p % w, p / w);
                area += 1;
                sx += x;
                sy += yy;
                minx = minx.min(x);
                maxx = maxx.max(x);
                miny = miny.min(yy);
                maxy = maxy.max(yy);
                for (dx, dy) in [(1i64, 0i64), (-1, 0), (0, 1), (0, -1)] {
                    let nx = x as i64 + dx;
                    let ny = yy as i64 + dy;
                    if nx < 0 || ny < 0 || nx >= w as i64 || ny >= h as i64 {
                        continue;
                    }
                    let q = ny as usize * w + nx as usize;
                    if cand[q] && !seen[q] {
                        seen[q] = true;
                        stack.push(q);
                    }
                }
            }
            let (bw, bh) = (maxx - minx + 1, maxy - miny + 1);
            // dust: small, compact, not a band
            if area <= area_max
                && bw <= 12
                && bh <= 12
                && (bw as f32) / (bh as f32) < 2.5
                && (bh as f32) / (bw as f32) < 2.5
            {
                marks.push((sx / area, sy / area, bw.max(bh) / 2 + 3));
            }
        }
        println!(
            "{:<22} {} spot(s) detected",
            f.file_name().unwrap().to_string_lossy(),
            marks.len()
        );

        // sheet: positive (gamma 2.2 already applied) + red circles
        let (ox0, oy0) = ((k % cols) * cell, (k / cols) * cell);
        let scale = (cell as f32 - 8.0) / w.max(h) as f32;
        let (tw, th_h) = ((w as f32 * scale) as usize, (h as f32 * scale) as usize);
        let mut mark_map = vec![false; tw * th_h];
        for &(cx, cy, r) in &marks {
            let (px, py) = ((cx as f32 * scale) as i64, (cy as f32 * scale) as i64);
            let rr = (r as f32 * scale).max(3.0) as i64;
            for dy in -rr..=rr {
                for dx in -rr..=rr {
                    let d2 = dx * dx + dy * dy;
                    if d2 >= (rr - 1) * (rr - 1) && d2 <= rr * rr {
                        let (x, yy) = (px + dx, py + dy);
                        if x >= 0 && yy >= 0 && (x as usize) < tw && (yy as usize) < th_h {
                            mark_map[yy as usize * tw + x as usize] = true;
                        }
                    }
                }
            }
        }
        for y0 in 0..th_h {
            for x0 in 0..tw {
                let sx = ((x0 as f32 / scale) as usize).min(w - 1);
                let sy = ((y0 as f32 / scale) as usize).min(h - 1);
                for c in 0..3 {
                    let v = img.data[c * n + sy * w + sx];
                    let v = (v.clamp(0.0, 1.0) * 65535.0) as u16;
                    let v = if mark_map[y0 * tw + x0] {
                        if c == 0 {
                            65535
                        } else {
                            0
                        }
                    } else {
                        v
                    };
                    sheet[3 * ((oy0 + 4 + y0) * sw + ox0 + 4 + x0) + c] = v;
                }
            }
        }
    }
    curve_io::save_rgb16(
        std::path::Path::new(&a[2]),
        &Rgb16 {
            w: sw as u32,
            h: sh as u32,
            data: sheet,
        },
    )
    .unwrap();
}
