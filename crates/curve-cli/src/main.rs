use std::error::Error;
use std::path::PathBuf;

use clap::{Parser, Subcommand};

use curve_core::{
    compose_luts, film_profile, scanner_gamma, AutoTone, ColorModel, ConvertNegative, ConvertOptions, EncodeOutput,
    HueLook, HueLookStage, Image3, InversionMode, Linearize, Pipeline, Retouch, RetouchApply, ToneCurveApply, TonePreset,
    WBMode,
};

#[derive(Parser)]
#[command(name = "curve", version, about = "Curve — analog photography is expensive enough, treatment should be free")]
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
        .push(Box::new(Linearize { gamma_in: opts.gamma_in }))
        .push(Box::new(ConvertNegative { opts, analysis: None }))
        .push(Box::new(HueLookStage { look }))
        .push(Box::new(ToneCurveApply { luts: compose_luts(film, tone) }))
        .push(Box::new(AutoTone))
        .push(Box::new(EncodeOutput))
        .push(Box::new(RetouchApply { settings: retouch }))
        .execute(&mut img);

    let out = curve_io::Rgb16 { w: img.w, h: img.h, data: img.to_rgb16() };
    curve_io::save_rgb16(&output, &out)?;
    eprintln!("OK: {} ({}x{}) -> {}", input.display(), img.w, img.h, output.display());
    Ok(())
}

/// Parses `--hue-shift` and `--sat-shift` (8 values each) into a `HueLook`.
fn parse_look(hue: Option<&str>, sat: Option<&str>) -> Result<HueLook, Box<dyn Error + Send + Sync>> {
    fn bands(name: &str, text: &str) -> Result<[f32; 8], Box<dyn Error + Send + Sync>> {
        let values: Vec<f32> = text
            .split(',')
            .map(|v| v.trim().parse::<f32>())
            .collect::<Result<_, _>>()
            .map_err(|e| format!("{name}: {e}"))?;
        <[f32; 8]>::try_from(values.as_slice()).map_err(|_| format!("{name}: expected 8 values, got {}", values.len()).into())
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
