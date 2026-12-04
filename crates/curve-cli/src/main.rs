use std::error::Error;
use std::path::PathBuf;

use clap::{Parser, Subcommand};

use curve_core::{
    calib, compose_luts, film_profile, scanner_gamma, AutoTone, ColorModel, ConvertNegative,
    ConvertOptions, EncodeOutput, HueLook, HueLookStage, Image3, InversionMode, Linearize,
    Pipeline, Retouch, RetouchApply, ToneCurveApply, TonePreset, WBMode,
};

#[derive(Parser)]
#[command(
    name = "curve",
    version,
    about = "Curve — analog photography is expensive enough, treatment should be free"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Converts a negative scan to a positive.
    Convert {
        /// Input file (16-bit TIFF recommended; RAW accepted).
        input: PathBuf,
        /// Output file (.tif / .tiff with embedded ICC; .jpg accepted).
        #[arg(short, long)]
        output: PathBuf,
        /// Scanner preset: generic | flextight | epson | pakon
        #[arg(long, default_value = "generic")]
        scanner: String,
        /// Overrides the preset's input gamma (V_lin = V_enc ^ gamma).
        #[arg(long)]
        gamma_in: Option<f32>,
        /// Color model: negative | bw | slide
        #[arg(long, default_value = "negative")]
        color: String,
        /// White balance: none | dynamic | midtone | shadow | highlight
        #[arg(long, default_value = "none")]
        wb: String,
        /// Color separation in density (dye crosstalk; 1.0 = none).
        #[arg(long, default_value_t = 1.1)]
        color_separation: f32,
        /// Film profile: none | generic | portra-400 | bw-fine
        #[arg(long, default_value = "generic")]
        film: String,
        /// Tone curve: print | soft | cinematic | deep | linear
        #[arg(long, default_value = "print")]
        tone: String,
        /// Disables film border detection.
        #[arg(long)]
        no_border: bool,
        /// Inversion domain: density | linear
        #[arg(long, default_value = "linear")]
        invert: String,
        /// Disables auto-tone (bounded gamma, NLP-style).
        #[arg(long)]
        no_auto_tone: bool,
        /// Lightroom preset (.xmp or .lrtemplate) applied after conversion.
        #[arg(long)]
        preset: Option<PathBuf>,
        /// Hue shift per color band, in degrees: 8 comma-separated values, bands
        /// Red, Orange, Yellow, Green, Aqua, Blue, Purple, Magenta (each -30..30).
        #[arg(long, value_name = "H0,H1,...,H7")]
        hue_shift: Option<String>,
        /// Saturation gain per color band, minus one: 8 comma-separated values
        /// in the same band order (each -0.5..0.5).
        #[arg(long, value_name = "S0,S1,...,S7")]
        sat_shift: Option<String>,
    },
    /// Color calibration: sample a ColorChecker Classic (24 patches),
    /// report CIEDE2000 against the nominal chart, or fit a film profile.
    Calib {
        /// Positive export (report) or raw negative scan (with --negative-scan).
        input: PathBuf,
        /// Centers of the 4 corner patches in px, order A1, A6, D6, D1:
        /// "tlx,tly;trx,try;brx,bry;blx,bly" (dark skin, bluish green, black, white).
        #[arg(long)]
        corners: String,
        /// Treats the input as the raw negative scan: runs the conversion
        /// stages before sampling (required for --fit).
        #[arg(long)]
        negative_scan: bool,
        /// Transfer curve of a positive file: srgb | g22 (Curve exports = g22).
        #[arg(long, default_value = "srgb")]
        trc: String,
        /// Fits a film profile (Nelder-Mead on the 12 control points) and prints it.
        #[arg(long)]
        fit: bool,
        /// Profile used for the report on a negative scan (and fit seed):
        /// generic | portra-400 | bw-fine (default: generic; "none" = identity).
        #[arg(long, default_value = "generic")]
        profile: String,
        /// Scanner preset for the negative scan: generic | flextight | epson | pakon
        #[arg(long, default_value = "generic")]
        scanner: String,
        /// White balance for the negative conversion.
        #[arg(long, default_value = "dynamic")]
        wb: String,
        /// Inversion domain for the negative conversion: density | linear
        #[arg(long, default_value = "linear")]
        invert: String,
        /// Optimizer budget (Nelder-Mead iterations).
        #[arg(long, default_value_t = 600)]
        iters: usize,
        /// Writes the full machine report (JSON).
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Isolated RAW decoding (GUI subprocess): RGB16 to a transfer file.
    DecodeRaw {
        /// RAW file to decode (pass it after `--`).
        input: PathBuf,
        /// NFRW binary output file.
        #[arg(long)]
        out: PathBuf,
    },
}

fn run_convert(
    input: PathBuf,
    output: PathBuf,
    scanner: String,
    gamma_in: Option<f32>,
    color: ColorModel,
    wb: WBMode,
    color_separation: f32,
    film: Option<&'static curve_core::FilmProfile>,
    tone: TonePreset,
    detect_border: bool,
    inversion: InversionMode,
    auto_tone: bool,
    retouch: Retouch,
    look: HueLook,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    let gamma = match gamma_in {
        Some(g) => g,
        None => scanner_gamma(&scanner).ok_or(format!("unknown scanner: {scanner}"))?,
    };

    if matches!(input.extension().and_then(|e| e.to_str()), Some(e) if e.eq_ignore_ascii_case("jpeg") || e.eq_ignore_ascii_case("jpg"))
    {
        eprintln!(
            "WARNING: 8-bit JPEG input — dense-area analysis precision is degraded. Prefer a 16-bit TIFF scan."
        );
    }

    let opts = ConvertOptions {
        gamma_in: gamma,
        color_model: color,
        wb,
        color_separation,
        detect_border,
        inversion,
        auto_tone,
        ..Default::default()
    };

    let src = curve_io::load_rgb16(&input)?;
    let mut img = Image3::from_rgb16(src.w, src.h, &src.data);

    Pipeline::new()
        .push(Box::new(Linearize {
            gamma_in: opts.gamma_in,
        }))
        .push(Box::new(ConvertNegative {
            opts,
            analysis: None,
        }))
        .push(Box::new(HueLookStage { look }))
        .push(Box::new(ToneCurveApply {
            luts: compose_luts(film, tone),
        }))
        .push(Box::new(AutoTone))
        .push(Box::new(EncodeOutput))
        .push(Box::new(RetouchApply { settings: retouch }))
        .execute(&mut img);

    let out = curve_io::Rgb16 {
        w: img.w,
        h: img.h,
        data: img.to_rgb16(),
    };
    curve_io::save_rgb16(&output, &out)?;
    eprintln!(
        "OK: {} ({}x{}) -> {}",
        input.display(),
        img.w,
        img.h,
        output.display()
    );
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn run_calib(
    input: PathBuf,
    corners: calib::Corners,
    negative_scan: bool,
    trc: calib::Trc,
    fit: bool,
    profile: Option<&'static curve_core::FilmProfile>,
    scanner: String,
    wb: WBMode,
    inversion: InversionMode,
    iters: usize,
    out: Option<PathBuf>,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    let src = curve_io::load_rgb16(&input)?;
    let mut img = Image3::from_rgb16(src.w, src.h, &src.data);

    let mut fitted: Option<calib::FitResult> = None;

    let report: calib::Report = if negative_scan {
        if matches!(trc, calib::Trc::Srgb) {
            eprintln!("note: --negative-scan measures in the pipeline space (gamma 2.2); --trc only applies to positive files");
        }
        let opts = ConvertOptions {
            gamma_in: scanner_gamma(&scanner).ok_or(format!("unknown scanner: {scanner}"))?,
            wb,
            inversion,
            // a calibration report/fit must see the pre-LUT linear image:
            // auto-tone and tone presets stay out of the measurement
            auto_tone: false,
            ..Default::default()
        };
        Pipeline::new()
            .push(Box::new(Linearize {
                gamma_in: opts.gamma_in,
            }))
            .push(Box::new(ConvertNegative {
                opts,
                analysis: None,
            }))
            .execute(&mut img);
        let linear24 = calib::sample_chart(&img, &corners)?;

        if fit {
            let res = calib::fit_profile(&linear24, profile, iters);
            let luts: [Vec<f32>; 3] = [
                curve_core::monotone_lut(&res.points[0], curve_core::LUT_LEN),
                curve_core::monotone_lut(&res.points[1], curve_core::LUT_LEN),
                curve_core::monotone_lut(&res.points[2], curve_core::LUT_LEN),
            ];
            let mut enc24 = [[0f32; 3]; 24];
            for (i, s) in linear24.iter().enumerate() {
                enc24[i] = calib::apply_profile_to_sample(&luts, *s);
            }
            fitted = Some(res);
            calib::evaluate(&enc24, calib::Trc::Gamma22)
        } else {
            // report on the CURRENT profile (or identity with "none")
            let luts = compose_luts(profile, TonePreset::Linear);
            let mut enc24 = [[0f32; 3]; 24];
            for (i, s) in linear24.iter().enumerate() {
                enc24[i] = calib::apply_profile_to_sample(&luts, *s);
            }
            calib::evaluate(&enc24, calib::Trc::Gamma22)
        }
    } else {
        let enc24 = calib::sample_chart(&img, &corners)?;
        calib::evaluate(&enc24, trc)
    };

    let rep = &report;
    print_report(rep);

    if let Some(res) = &fitted {
        println!(
            "\nfit: mean dE00 {:.2} -> {:.2} (max {:.2}, neutrals {:.2}) in {} iterations",
            res.mean_before, res.mean_after, res.max_after, res.neutrals_after, res.iterations
        );
        println!("\n// fitted FilmProfile, ready to paste into FILM_PROFILES:");
        println!("FilmProfile {{");
        println!("    id: \"calibrated\",");
        println!("    display: \"Calibrated\",");
        println!("    points: [");
        for ch in &res.points {
            let pts: Vec<String> = ch
                .iter()
                .map(|p| format!("({:.1}, {:.3})", p.0, p.1))
                .collect();
            println!("        [{}],", pts.join(", "));
        }
        println!("    ],\n}}");
    }

    if let Some(path) = out {
        std::fs::write(&path, calib_json(&rep, fitted.as_ref()))?;
        eprintln!("wrote {}", path.display());
    }
    Ok(())
}

fn print_report(rep: &calib::Report) {
    println!(
        "\n{:<14} {:>7} {:>7} {:>7} {:>7}",
        "patch", "dE00", "dL*", "dC*", "dh(deg)"
    );
    println!("{}", "-".repeat(47));
    for p in &rep.patches {
        println!(
            "{:<14} {:>7.2} {:>+7.2} {:>+7.2} {:>+7.1}",
            p.name, p.de00, p.d_l, p.d_c, p.d_h
        );
    }
    println!("{}", "-".repeat(47));
    println!(
        "mean {:.2}  p95 {:.2}  max {:.2}  neutrals {:.2}",
        rep.mean, rep.p95, rep.max, rep.neutrals_mean
    );
    println!("\nreference: dE00 < 1 invisible, 1-2 subtle, 2-5 noticeable, > 5 obvious");
}

/// Hand-rolled JSON (curve-core stays dependency-free).
fn calib_json(rep: &calib::Report, fitted: Option<&calib::FitResult>) -> String {
    let mut s = String::from("{\n  \"patches\": [\n");
    for (i, p) in rep.patches.iter().enumerate() {
        s.push_str(&format!(
            "    {{\"name\": \"{}\", \"ref_srgb\": [{}, {}, {}], \"lab\": [{:.2}, {:.2}, {:.2}], \"lab_ref\": [{:.2}, {:.2}, {:.2}], \"de00\": {:.3}, \"d_l\": {:.2}, \"d_c\": {:.2}, \"d_h\": {:.2}}}{}\n",
            p.name, p.ref_srgb[0], p.ref_srgb[1], p.ref_srgb[2],
            p.lab.l, p.lab.a, p.lab.b, p.lab_ref.l, p.lab_ref.a, p.lab_ref.b,
            p.de00, p.d_l, p.d_c, p.d_h,
            if i + 1 == rep.patches.len() { "" } else { "," }
        ));
    }
    s.push_str(&format!(
        "  ],\n  \"mean\": {:.3}, \"p95\": {:.3}, \"max\": {:.3}, \"neutrals_mean\": {:.3}",
        rep.mean, rep.p95, rep.max, rep.neutrals_mean
    ));
    if let Some(f) = fitted {
        s.push_str(",\n  \"fit\": {\n    \"mean_before\": ");
        s.push_str(&format!(
            "{:.3}, \"mean_after\": {:.3}, \"iterations\": {},\n    \"points\": [",
            f.mean_before, f.mean_after, f.iterations
        ));
        let chans: Vec<String> = f
            .points
            .iter()
            .map(|ch| {
                "[".to_string()
                    + &ch
                        .iter()
                        .map(|p| format!("[{:.2}, {:.4}]", p.0, p.1))
                        .collect::<Vec<_>>()
                        .join(", ")
                    + "]"
            })
            .collect();
        s.push_str(&chans.join(", "));
        s.push_str("]\n  }");
    }
    s.push_str("\n}\n");
    s
}

/// "x,y;x,y;x,y;x,y" -> Corners (A1, A6, D6, D1).
fn parse_corners(text: &str) -> Result<calib::Corners, Box<dyn Error + Send + Sync>> {
    let mut pts = Vec::new();
    for pair in text.split(';') {
        let mut it = pair.split(',');
        let x: f32 = it.next().ok_or("corner missing x")?.trim().parse()?;
        let y: f32 = it.next().ok_or("corner missing y")?.trim().parse()?;
        pts.push((x, y));
    }
    if pts.len() != 4 {
        return Err(format!("expected 4 corners (A1;A6;D6;D1), got {}", pts.len()).into());
    }
    Ok(calib::Corners {
        tl: pts[0],
        tr: pts[1],
        br: pts[2],
        bl: pts[3],
    })
}

/// Parses `--hue-shift` and `--sat-shift` (8 values each) into a `HueLook`.
fn parse_look(
    hue: Option<&str>,
    sat: Option<&str>,
) -> Result<HueLook, Box<dyn Error + Send + Sync>> {
    fn bands(name: &str, text: &str) -> Result<[f32; 8], Box<dyn Error + Send + Sync>> {
        let values: Vec<f32> = text
            .split(',')
            .map(|v| v.trim().parse::<f32>())
            .collect::<Result<_, _>>()
            .map_err(|e| format!("{name}: {e}"))?;
        <[f32; 8]>::try_from(values.as_slice())
            .map_err(|_| format!("{name}: expected 8 values, got {}", values.len()).into())
    }
    let mut look = HueLook::default();
    if let Some(text) = hue {
        look.hue = bands("--hue-shift", text)?;
    }
    if let Some(text) = sat {
        look.sat = bands("--sat-shift", text)?;
    }
    Ok(look)
}

fn main() -> Result<(), Box<dyn Error + Send + Sync>> {
    let cli = Cli::parse();
    match cli.command {
        Commands::Convert {
            input,
            output,
            scanner,
            gamma_in,
            color,
            wb,
            color_separation,
            film,
            tone,
            no_border,
            invert,
            no_auto_tone,
            preset,
            hue_shift,
            sat_shift,
        } => {
            let look = parse_look(hue_shift.as_deref(), sat_shift.as_deref())?;
            let color = match color.as_str() {
                "negative" => ColorModel::Negative,
                "bw" => ColorModel::NegativeBW,
                "slide" => ColorModel::Slide,
                other => return Err(format!("unknown color model: {other}").into()),
            };
            let wb = match wb.as_str() {
                "dynamic" => WBMode::Dynamic,
                "none" => WBMode::None,
                "midtone" => WBMode::Midtone,
                "shadow" => WBMode::Shadow,
                "highlight" => WBMode::Highlight,
                other => return Err(format!("unknown WB: {other}").into()),
            };
            let tone = match tone.as_str() {
                "print" => TonePreset::Print,
                "soft" => TonePreset::Soft,
                "cinematic" => TonePreset::Cinematic,
                "deep" => TonePreset::Deep,
                "linear" => TonePreset::Linear,
                other => return Err(format!("unknown tone curve: {other}").into()),
            };
            let profile = match film.as_str() {
                "none" => None,
                id => Some(film_profile(id).ok_or(format!("unknown film profile: {id}"))?),
            };
            let inversion = match invert.as_str() {
                "density" => InversionMode::Density,
                "linear" => InversionMode::Linear,
                other => return Err(format!("unknown inversion domain: {other}").into()),
            };
            let retouch = match &preset {
                Some(path) => {
                    let bytes = std::fs::read(path)?;
                    let parsed = curve_core::parse_preset(&String::from_utf8_lossy(&bytes))?;
                    for feature in &parsed.ignored {
                        eprintln!("preset: unsupported setting: {feature}");
                    }
                    parsed.retouch
                }
                None => Retouch::default(),
            };
            run_convert(
                input,
                output,
                scanner,
                gamma_in,
                color,
                wb,
                color_separation,
                profile,
                tone,
                !no_border,
                inversion,
                !no_auto_tone,
                retouch,
                look,
            )
        }
        Commands::Calib {
            input,
            corners,
            negative_scan,
            trc,
            fit,
            profile,
            scanner,
            wb,
            invert,
            iters,
            out,
        } => {
            let corners = parse_corners(&corners)?;
            let trc = match trc.as_str() {
                "srgb" => calib::Trc::Srgb,
                "g22" => calib::Trc::Gamma22,
                other => return Err(format!("unknown TRC: {other} (srgb|g22)").into()),
            };
            let wb = match wb.as_str() {
                "dynamic" => WBMode::Dynamic,
                "none" => WBMode::None,
                "midtone" => WBMode::Midtone,
                "shadow" => WBMode::Shadow,
                "highlight" => WBMode::Highlight,
                other => return Err(format!("unknown WB: {other}").into()),
            };
            let inversion = match invert.as_str() {
                "density" => InversionMode::Density,
                "linear" => InversionMode::Linear,
                other => return Err(format!("unknown inversion domain: {other}").into()),
            };
            let profile = match profile.as_str() {
                "none" => None,
                id => Some(film_profile(id).ok_or(format!("unknown film profile: {id}"))?),
            };
            if fit && !negative_scan {
                return Err("--fit works on the raw negative scan: add --negative-scan".into());
            }
            run_calib(
                input,
                corners,
                negative_scan,
                trc,
                fit,
                profile,
                scanner,
                wb,
                inversion,
                iters,
                out,
            )
        }
        Commands::DecodeRaw { input, out } => {
            let img = match curve_io::load_rgb16(&input) {
                Ok(img) => img,
                Err(e) => {
                    eprintln!("decode failed: {e}");
                    std::process::exit(1);
                }
            };
            curve_io::write_raw16_bin(&out, &img)?;
            Ok(())
        }
    }
}
