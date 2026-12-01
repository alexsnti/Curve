//! Lecture/écriture d'images RGB16 (TIFF avec ICC ; JPEG ; RAW : RAF, NEF, CR3, DNG…).

pub mod autocrop;
pub mod raw;
pub mod tifout;

use std::error::Error;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use image::{ImageBuffer, Rgb};
use rayon::prelude::*;

pub use raw::Rgb16;

static LOG_FIRST: AtomicBool = AtomicBool::new(false);

/// Journal append-only dans %TEMP%\negfix\log.txt — survivant aux crash.
pub fn log(msg: &str) {
    use std::io::Write;
    let dir = std::env::temp_dir().join("negfix");
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let path = dir.join("log.txt");
    let first = LOG_FIRST.swap(true, Ordering::Relaxed) == false;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| format!("{}.{:03}", d.as_secs(), d.subsec_millis()))
            .unwrap_or_else(|_| "?".into());
        let line = if first {
            format!("==== negfix log start {} ====\n", ts)
        } else {
            String::new()
        };
        let _ = write!(f, "{}[{}] {}\n", line, ts, msg);
    }
}

/// Charge une image en RGB16 : TIFF/JPEG via `image`, RAW via `rawloader`.
pub fn load_rgb16(path: &Path) -> Result<Rgb16, Box<dyn Error + Send + Sync>> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());

    if ext.as_deref().map(raw::is_raw_extension).unwrap_or(false) {
        return raw::load_raw(path).map_err(|e| -> Box<dyn Error + Send + Sync> { e.into() });
    }

    match image::open(path) {
        Ok(img) => {
            let rgb = img.into_rgb16();
            let (w, h) = (rgb.width(), rgb.height());
            Ok(Rgb16 { w, h, data: rgb.into_raw() })
        }
        Err(e) => {
            // pas un format connu de `image` : tentative RAW par le décodeur générique
            raw::load_raw(path).map_err(|rl| {
                let msg = format!("format non supporté ({e}) — tentative RAW : {rl}");
                let boxed: Box<dyn Error + Send + Sync> = msg.into();
                boxed
            })
        }
    }
}

/// Recadrage normalisé (0..1) sur l'image source.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CropNorm {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl CropNorm {
    /// Normalise : coins triés et bornés à [0,1].
    pub fn normalized(&self) -> CropNorm {
        CropNorm {
            x0: self.x0.min(self.x1).clamp(0.0, 1.0),
            y0: self.y0.min(self.y1).clamp(0.0, 1.0),
            x1: self.x0.max(self.x1).clamp(0.0, 1.0),
            y1: self.y0.max(self.y1).clamp(0.0, 1.0),
        }
    }

    fn to_pixels(&self, w: u32, h: u32) -> (u32, u32, u32, u32) {
        let c = self.normalized();
        let x0 = (c.x0 * w as f32).floor() as u32;
        let y0 = (c.y0 * h as f32).floor() as u32;
        let x1 = ((c.x1 * w as f32).ceil() as u32).clamp(x0 + 1, w);
        let y1 = ((c.y1 * h as f32).ceil() as u32).clamp(y0 + 1, h);
        (x0, y0, x1, y1)
    }
}

/// Extrait la sous-image d'un recadrage normalisé (copie des lignes utiles).
pub fn crop_rgb16(img: &Rgb16, c: CropNorm) -> Rgb16 {
    let (x0, y0, x1, y1) = c.to_pixels(img.w, img.h);
    let sw = (x1 - x0) as usize;
    let sh = (y1 - y0) as usize;
    let iw = img.w as usize;
    let mut data = vec![0u16; 3 * sw * sh];
    for r in 0..sh {
        let src = ((y0 as usize + r) * iw + x0 as usize) * 3;
        let dst = r * sw * 3;
        data[dst..dst + sw * 3].copy_from_slice(&img.data[src..src + sw * 3]);
    }
    Rgb16 { w: sw as u32, h: sh as u32, data }
}

/// Rotation par quarts de tour dans le sens horaire (0..3, modulo 4).
pub fn rotate_rgb16(img: &Rgb16, quarter_turns_cw: u8) -> Rgb16 {
    let (w, h) = (img.w as usize, img.h as usize);
    let t = quarter_turns_cw % 4;
    if t == 0 {
        return img.clone();
    }
    let (dw, dh) = if t == 2 { (w, h) } else { (h, w) };
    let mut data = vec![0u16; 3 * dw * dh];
    for yd in 0..dh {
        for xd in 0..dw {
            let (xs, ys) = match t {
                1 => (yd, h - 1 - xd),
                2 => (w - 1 - xd, h - 1 - yd),
                _ => (w - 1 - yd, xd),
            };
            let (s, d) = (3 * (ys * w + xs), 3 * (yd * dw + xd));
            data[d..d + 3].copy_from_slice(&img.data[s..s + 3]);
        }
    }
    Rgb16 { w: dw as u32, h: dh as u32, data }
}

/// Miroir horizontal (gauche <-> droite).
pub fn flip_horizontal_rgb16(img: &Rgb16) -> Rgb16 {
    let (w, h) = (img.w as usize, img.h as usize);
    let mut data = vec![0u16; 3 * w * h];
    for y in 0..h {
        for x in 0..w {
            let (s, d) = (3 * (y * w + x), 3 * (y * w + (w - 1 - x)));
            data[d..d + 3].copy_from_slice(&img.data[s..s + 3]);
        }
    }
    Rgb16 { w: w as u32, h: h as u32, data }
}

#[cfg(test)]
mod transform_tests {
    use super::*;

    fn sample() -> Rgb16 {
        // 3x2 : pixel (x,y) = valeur 10*y + x sur les trois canaux
        let mut data = Vec::new();
        for y in 0..2u16 {
            for x in 0..3u16 {
                data.extend_from_slice(&[10 * y + x; 3]);
            }
        }
        Rgb16 { w: 3, h: 2, data }
    }

    fn at(i: &Rgb16, x: usize, y: usize) -> u16 {
        i.data[3 * (y * i.w as usize + x)]
    }

    #[test]
    fn rotate_cw_moves_top_left_to_top_right() {
        let r = rotate_rgb16(&sample(), 1);
        assert_eq!((r.w, r.h), (2, 3));
        assert_eq!(at(&r, 1, 0), 0); // (0,0) -> coin haut-droit
        assert_eq!(at(&r, 0, 0), 10); // bas-gauche -> haut-gauche
        assert_eq!(at(&r, 1, 2), 2); // haut-droit -> bas-droit
    }

    #[test]
    fn four_quarter_turns_is_identity_and_180_matches_two() {
        let s = sample();
        let mut r = s.clone();
        for _ in 0..4 {
            r = rotate_rgb16(&r, 1);
        }
        assert_eq!(r.data, s.data);
        assert_eq!(rotate_rgb16(&s, 2).data, rotate_rgb16(&rotate_rgb16(&s, 1), 1).data);
        assert_eq!(rotate_rgb16(&s, 3).data, rotate_rgb16(&rotate_rgb16(&rotate_rgb16(&s, 1), 1), 1).data);
    }

    #[test]
    fn flip_mirrors_rows() {
        let f = flip_horizontal_rgb16(&sample());
        assert_eq!(at(&f, 0, 0), 2);
        assert_eq!(at(&f, 2, 1), 10);
    }
}

/// Lecture d'un fichier de transfert RGB16 écrit par le sous-process de
/// décodage : "NFRW" + u32 w + u32 h + u16 LE interleavé.
pub fn read_raw16_bin(path: &Path) -> Result<Rgb16, Box<dyn Error + Send + Sync>> {
    let data = std::fs::read(path)?;
    if data.len() < 12 || &data[0..4] != b"NFRW" {
        return Err("fichier de transfert invalide".into());
    }
    let wb: [u8; 4] = data[4..8].try_into()?;
    let hb: [u8; 4] = data[8..12].try_into()?;
    let w = u32::from_le_bytes(wb);
    let h = u32::from_le_bytes(hb);
    let expected = 3 * (w as usize) * (h as usize);
    if w == 0 || h == 0 || data.len() != 12 + expected * 2 {
        return Err(format!(
            "dimensions/payload incohérents : {}x{}, {} octets (attendu {})",
            w,
            h,
            data.len(),
            12 + expected * 2
        )
        .into());
    }
    let pix: &[u16] = unsafe { std::slice::from_raw_parts(data[12..].as_ptr().cast::<u16>(), expected) };
    // l'écriture est en LE natif (Windows x64) : réinterprétation directe
    Ok(Rgb16 { w, h, data: pix.to_vec() })
}

/// Écrit le fichier de transfert RGB16 du sous-process de décodage.
pub fn write_raw16_bin(path: &Path, img: &Rgb16) -> Result<(), Box<dyn Error + Send + Sync>> {
    let expected = 3 * (img.w as usize) * (img.h as usize);
    if img.data.len() != expected {
        return Err("taille de buffer incohérente avec les dimensions".into());
    }
    let mut buf = Vec::with_capacity(12 + expected * 2);
    buf.extend_from_slice(b"NFRW");
    buf.extend_from_slice(&img.w.to_le_bytes());
    buf.extend_from_slice(&img.h.to_le_bytes());
    buf.extend_from_slice(unsafe { std::slice::from_raw_parts(img.data.as_ptr().cast::<u8>(), expected * 2) });
    std::fs::write(path, buf)?;
    Ok(())
}

/// Écrit une image RGB16 : TIFF avec profil ICC embarqué (tif/tiff),
/// JPEG 8 bits (jpg/jpeg), sinon TIFF 16 bits sans ICC (déduit de l'extension).
pub fn save_rgb16(path: &Path, img: &Rgb16) -> Result<(), Box<dyn Error + Send + Sync>> {
    let ext = path.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase());
    match ext.as_deref() {
        Some("tif") | Some("tiff") => tifout::save_tiff_rgb16_icc(path, img.w, img.h, &img.data),
        Some("jpg") | Some("jpeg") => {
            let buf8: Vec<u8> = img
                .data
                .chunks_exact(3)
                .flat_map(|c| [(c[0] >> 8) as u8, (c[1] >> 8) as u8, (c[2] >> 8) as u8])
                .collect();
            let buf: ImageBuffer<Rgb<u8>, Vec<u8>> =
                ImageBuffer::from_raw(img.w, img.h, buf8).ok_or("dimensions incohérentes")?;
            buf.save(path)?;
            Ok(())
        }
        _ => {
            let buf: ImageBuffer<Rgb<u16>, Vec<u16>> = ImageBuffer::from_raw(img.w, img.h, img.data.clone())
                .ok_or_else(|| {
                    std::io::Error::new(std::io::ErrorKind::InvalidData, "taille de buffer incohérente avec les dimensions")
                })?;
            buf.save(path)?;
            Ok(())
        }
    }
}

/// Miniature par moyenne de bloc (box filter), parallélisée par lignes de
/// sortie, sans copie de l'image source. Idéal pour l'aperçu interactif.
pub fn thumbnail_rgb16(full: &Rgb16, max_edge: u32) -> Rgb16 {
    let (w, h) = (full.w as usize, full.h as usize);
    let mw = max_edge as usize;
    if w <= mw && h <= mw {
        return full.clone();
    }
    let scale = mw as f64 / w.max(h) as f64;
    let ow = ((w as f64 * scale).round() as usize).max(1);
    let oh = ((h as f64 * scale).round() as usize).max(1);

    let mut out = vec![0u16; 3 * ow * oh];
    out.par_chunks_mut(3 * ow).enumerate().for_each(|(oy, row)| {
        let ys = oy * h / oh;
        let ye = ((oy + 1) * h / oh).clamp(ys + 1, h);
        for ox in 0..ow {
            let xs = ox * w / ow;
            let xe = ((ox + 1) * w / ow).clamp(xs + 1, w);
            let (mut s0, mut s1, mut s2) = (0u64, 0u64, 0u64);
            for y in ys..ye {
                let base = 3 * (y * w);
                for x in xs..xe {
                    let i = base + 3 * x;
                    s0 += full.data[i] as u64;
                    s1 += full.data[i + 1] as u64;
                    s2 += full.data[i + 2] as u64;
                }
            }
            let cnt = ((ye - ys) * (xe - xs)) as f64;
            row[3 * ox] = (s0 as f64 / cnt).round() as u16;
            row[3 * ox + 1] = (s1 as f64 / cnt).round() as u16;
            row[3 * ox + 2] = (s2 as f64 / cnt).round() as u16;
        }
    });
    Rgb16 { w: ow as u32, h: oh as u32, data: out }
}
