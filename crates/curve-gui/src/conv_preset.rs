//! Conversion presets: the "develop" settings of an image (film type,
//! rendering, paper and print settings, tone, look), saved under a name and
//! applied to other images. Crop, healed spots, retouching and the roll
//! reference are left out: they belong to one image or one roll.
//!
//! Text format, one `key = value` per line, `#` comments; unknown keys are
//! ignored and missing keys keep the image's current value, so a preset
//! written by an older or newer Curve still loads.

use crate::Settings;
use curve_core::{
    paper, ColorModel, InversionMode, PaperLayer, PaperModel, TonePreset, WBMode, FILM_PROFILES,
    SCANNER_PRESETS,
};

/// File extension of the conversion presets.
pub const EXTENSION: &str = "curvepreset";

/// Largest preset file accepted (a real one is about 2 KB).
pub const MAX_BYTES: u64 = 64 * 1024;

const HEADER: &str = "# Curve conversion preset";

fn floats(v: &[f32]) -> String {
    v.iter()
        .map(|x| x.to_string())
        .collect::<Vec<_>>()
        .join(" ")
}

fn color_model_name(c: ColorModel) -> &'static str {
    match c {
        ColorModel::Negative => "color",
        ColorModel::NegativeBW => "bw",
        ColorModel::Slide => "slide",
    }
}

fn wb_name(w: WBMode) -> &'static str {
    match w {
        WBMode::None => "none",
        WBMode::Dynamic => "dynamic",
        WBMode::Midtone => "midtone",
        WBMode::Shadow => "shadow",
        WBMode::Highlight => "highlight",
    }
}

fn tone_name(t: TonePreset) -> &'static str {
    match t {
        TonePreset::Linear => "linear",
        TonePreset::Soft => "soft",
        TonePreset::Cinematic => "cinematic",
        TonePreset::Deep => "deep",
        TonePreset::Print => "print",
    }
}

fn paper_floats(p: &PaperModel) -> Vec<f32> {
    let mut v = Vec::with_capacity(24);
    for l in &p.layers {
        v.extend([l.gamma, l.d_max, l.mid, l.toe, l.shoulder]);
    }
    for row in &p.dyes {
        v.extend(row);
    }
    v
}

/// Body of a preset: every conversion setting of `s` (no name line), so two
/// presets with the same settings have the same body.
pub fn body(s: &Settings) -> String {
    let l = &s.look;
    let p = &s.print;
    let unmix: Vec<f32> = p.neg_unmix.iter().flatten().copied().collect();
    [
        format!("scanner = {}", s.preset_id),
        format!("gamma_in = {}", s.gamma_in),
        format!("film_type = {}", color_model_name(s.color_model)),
        format!("detect_border = {}", s.detect_border),
        format!(
            "rendering = {}",
            match s.inversion {
                InversionMode::Print => "print",
                InversionMode::Linear => "linear",
            }
        ),
        format!("color_separation = {}", s.color_sep),
        format!("film_gamma = {}", s.film_gamma),
        format!("film_profile = {}", s.film_id),
        format!("tone = {}", tone_name(s.tone)),
        format!("auto_tone = {}", s.auto_tone),
        format!("white_balance = {}", wb_name(s.wb_mode)),
        format!("white_quantile = {}", s.white_q),
        format!("black_quantile = {}", s.black_q),
        format!("look_hue = {}", floats(&l.hue)),
        format!("look_saturation = {}", floats(&l.sat)),
        format!("look_contrast = {}", l.contrast),
        format!("look_gamma = {}", l.gamma),
        format!("look_tint = {}", l.tint),
        format!("look_chroma = {}", l.chroma),
        format!("look_warmth = {}", l.warmth),
        format!("look_magenta = {}", l.magenta),
        format!("paper = {}", s.paper_name),
        format!("paper_model = {}", floats(&paper_floats(&s.paper))),
        format!("print_exposure = {}", p.exposure),
        format!("print_grade = {}", p.grade),
        format!("print_light = {}", floats(&p.light)),
        format!("print_unmix = {}", floats(&unmix)),
        format!("print_auto = {}", s.print_auto),
        format!("print_saturation = {}", s.print_saturation),
    ]
    .join("\n")
}

/// Whole preset file.
pub fn to_text(name: &str, s: &Settings) -> String {
    // a line break in the name would end the line: keep it on one line
    let name: String = name.chars().filter(|c| !c.is_control()).collect();
    format!("{HEADER}\nversion = 1\nname = {}\n{}\n", name.trim(), body(s))
}

fn parse_floats<const N: usize>(v: &str) -> Option<[f32; N]> {
    let vals: Vec<f32> = v
        .split_whitespace()
        .map(|x| x.parse::<f32>().ok().filter(|f| f.is_finite()))
        .collect::<Option<_>>()?;
    vals.try_into().ok()
}

fn parse_f32(v: &str, lo: f32, hi: f32) -> Option<f32> {
    v.parse::<f32>()
        .ok()
        .filter(|f| f.is_finite())
        .map(|f| f.clamp(lo, hi))
}

fn parse_bool(v: &str) -> Option<bool> {
    match v {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

/// Reads a preset file: its name, and `base` with the preset's conversion
/// settings applied (retouching, crop and the roll reference are kept).
/// Values out of range are clamped; malformed values keep the base value.
pub fn parse(text: &str, base: &Settings) -> Result<(String, Settings), String> {
    if !text.trim_start().starts_with(HEADER) {
        return Err("Not a Curve conversion preset.".into());
    }
    let mut s = base.clone();
    let mut name = String::new();
    let mut paper_name: Option<String> = None;
    let mut paper_model: Option<PaperModel> = None;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let (key, v) = (key.trim(), value.trim());
        match key {
            "name" => name = v.to_string(),
            "scanner" => {
                if let Some(p) = SCANNER_PRESETS.iter().find(|p| p.id == v) {
                    s.preset_id = p.id;
                }
            }
            "gamma_in" => s.gamma_in = parse_f32(v, 0.2, 5.0).unwrap_or(s.gamma_in),
            "film_type" => {
                s.color_model = match v {
                    "color" => ColorModel::Negative,
                    "bw" => ColorModel::NegativeBW,
                    "slide" => ColorModel::Slide,
                    _ => s.color_model,
                }
            }
            "detect_border" => s.detect_border = parse_bool(v).unwrap_or(s.detect_border),
            "rendering" => {
                s.inversion = match v {
                    "print" => InversionMode::Print,
                    "linear" => InversionMode::Linear,
                    _ => s.inversion,
                }
            }
            "color_separation" => s.color_sep = parse_f32(v, 1.0, 2.5).unwrap_or(s.color_sep),
            "film_gamma" => s.film_gamma = parse_f32(v, 0.1, 3.0).unwrap_or(s.film_gamma),
            "film_profile" => {
                if v == "none" {
                    s.film_id = "none";
                } else if let Some(f) = FILM_PROFILES.iter().find(|f| f.id == v) {
                    s.film_id = f.id;
                }
            }
            "tone" => {
                s.tone = match v {
                    "linear" => TonePreset::Linear,
                    "soft" => TonePreset::Soft,
                    "cinematic" => TonePreset::Cinematic,
                    "deep" => TonePreset::Deep,
                    "print" => TonePreset::Print,
                    _ => s.tone,
                }
            }
            "auto_tone" => s.auto_tone = parse_bool(v).unwrap_or(s.auto_tone),
            "white_balance" => {
                s.wb_mode = match v {
                    "none" => WBMode::None,
                    "dynamic" => WBMode::Dynamic,
                    "midtone" => WBMode::Midtone,
                    "shadow" => WBMode::Shadow,
                    "highlight" => WBMode::Highlight,
                    _ => s.wb_mode,
                }
            }
            "white_quantile" => s.white_q = parse_f32(v, 0.5, 1.0).unwrap_or(s.white_q),
            "black_quantile" => s.black_q = parse_f32(v, 0.0, 0.5).unwrap_or(s.black_q),
            "look_hue" => {
                if let Some(a) = parse_floats::<8>(v) {
                    s.look.hue = a.map(|x| x.clamp(-30.0, 30.0));
                }
            }
            "look_saturation" => {
                if let Some(a) = parse_floats::<8>(v) {
                    s.look.sat = a.map(|x| x.clamp(-0.5, 0.5));
                }
            }
            "look_contrast" => {
                s.look.contrast = parse_f32(v, 0.2, 3.0).unwrap_or(s.look.contrast)
            }
            "look_gamma" => s.look.gamma = parse_f32(v, 0.2, 3.0).unwrap_or(s.look.gamma),
            "look_tint" => s.look.tint = parse_f32(v, -30.0, 30.0).unwrap_or(s.look.tint),
            "look_chroma" => s.look.chroma = parse_f32(v, -0.5, 0.5).unwrap_or(s.look.chroma),
            "look_warmth" => s.look.warmth = parse_f32(v, -1.0, 1.0).unwrap_or(s.look.warmth),
            "look_magenta" => {
                s.look.magenta = parse_f32(v, -1.0, 1.0).unwrap_or(s.look.magenta)
            }
            "paper" => paper_name = Some(v.to_string()),
            "paper_model" => {
                if let Some(a) = parse_floats::<24>(v) {
                    let layer = |i: usize| PaperLayer {
                        gamma: a[5 * i],
                        d_max: a[5 * i + 1],
                        mid: a[5 * i + 2],
                        toe: a[5 * i + 3],
                        shoulder: a[5 * i + 4],
                    };
                    let m = PaperModel {
                        layers: [layer(0), layer(1), layer(2)],
                        dyes: [
                            [a[15], a[16], a[17]],
                            [a[18], a[19], a[20]],
                            [a[21], a[22], a[23]],
                        ],
                    };
                    if m.validate().is_ok() {
                        paper_model = Some(m);
                    }
                }
            }
            "print_exposure" => {
                s.print.exposure = parse_f32(v, -1.0, 1.0).unwrap_or(s.print.exposure)
            }
            "print_grade" => s.print.grade = parse_f32(v, 0.5, 2.0).unwrap_or(s.print.grade),
            "print_light" => {
                if let Some(a) = parse_floats::<3>(v) {
                    s.print.light = a.map(|x| x.clamp(-1.0, 1.0));
                }
            }
            "print_unmix" => {
                if let Some(a) = parse_floats::<9>(v) {
                    s.print.neg_unmix = [[a[0], a[1], a[2]], [a[3], a[4], a[5]], [a[6], a[7], a[8]]];
                }
            }
            "print_auto" => s.print_auto = parse_bool(v).unwrap_or(s.print_auto),
            "print_saturation" => {
                s.print_saturation = parse_f32(v, 0.0, 2.0).unwrap_or(s.print_saturation)
            }
            _ => {}
        }
    }
    // paper: a built-in id wins (its data may have been refitted since);
    // otherwise the saved model, under its file name
    match (paper_name, paper_model) {
        (Some(id), _) if paper(&id).is_some() => {
            s.paper = paper(&id).map(|p| p.model).unwrap_or(s.paper);
            s.paper_name = id;
        }
        (Some(n), Some(m)) => {
            s.paper = m;
            s.paper_name = n;
        }
        _ => {}
    }
    if name.trim().is_empty() {
        return Err("The preset has no name.".into());
    }
    Ok((name.trim().to_string(), s))
}

#[cfg(test)]
mod tests {
    use super::*;
    use curve_core::{HueLook, Retouch};

    fn custom() -> Settings {
        let mut s = Settings::default();
        s.preset_id = SCANNER_PRESETS[1].id;
        s.gamma_in = 1.8;
        s.color_model = ColorModel::Negative;
        s.inversion = InversionMode::Linear;
        s.color_sep = 1.4;
        s.film_gamma = 0.7;
        s.film_id = "none";
        s.tone = TonePreset::Soft;
        s.auto_tone = false;
        s.wb_mode = WBMode::Midtone;
        s.look = HueLook {
            tint: 4.0,
            warmth: 0.2,
            ..HueLook::default()
        };
        s.look.hue[2] = -6.0;
        s.paper = paper("kodak-2383").unwrap().model;
        s.paper_name = "kodak-2383".into();
        s.print.exposure = 0.12;
        s.print.grade = 1.3;
        s.print.light = [0.0, -0.05, 0.08];
        s.print_auto = false;
        s.print_saturation = 0.7;
        s
    }

    /// Every conversion setting reads back; the image's own settings
    /// (retouching, roll reference) are kept.
    #[test]
    fn round_trip_keeps_retouch() {
        let s = custom();
        let mut base = Settings::default();
        base.retouch = Retouch {
            exposure: 0.5,
            ..Retouch::default()
        };
        let (name, back) = parse(&to_text("Portra\nwarm", &s), &base).unwrap();
        assert_eq!(name, "Portrawarm");
        assert_eq!(back.retouch, base.retouch);
        let expected = Settings {
            retouch: base.retouch.clone(),
            ..s
        };
        assert_eq!(back, expected);
    }

    /// A paper loaded from a file is kept by value, under its name.
    #[test]
    fn file_paper_is_kept_by_value() {
        let mut s = Settings::default();
        let mut m = s.paper;
        m.layers[0].gamma *= 1.1;
        s.paper = m;
        s.paper_name = "my-fit.json".into();
        let (_, back) = parse(&to_text("x", &s), &Settings::default()).unwrap();
        assert_eq!(back.paper_name, "my-fit.json");
        assert_eq!(back.paper, m);
    }

    #[test]
    fn rejects_foreign_or_nameless_files_and_clamps() {
        let base = Settings::default();
        assert!(parse("name = x\n", &base).is_err());
        assert!(parse(&format!("{HEADER}\nversion = 1\n"), &base).is_err());
        let (_, s) = parse(
            &format!("{HEADER}\nname = x\nprint_grade = 40\nfilm_profile = nope\nunknown = 3\nlook_hue = 1 2\n"),
            &base,
        )
        .unwrap();
        assert_eq!(s.print.grade, 2.0);
        assert_eq!(s.film_id, base.film_id);
        assert_eq!(s.look.hue, base.look.hue);
    }
}
