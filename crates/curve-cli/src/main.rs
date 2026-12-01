use std::error::Error;
use std::path::PathBuf;

use clap::{Parser, Subcommand};

use curve_core::{
    compose_luts, film_profile, scanner_gamma, AutoTone, ColorModel, ConvertNegative, ConvertOptions, EncodeOutput,
    Image3, InversionMode, Linearize, Pipeline, Retouch, RetouchApply, ToneCurveApply, TonePreset, WBMode,
};

#[derive(Parser)]
#[command(name = "curve", version, about = "Curve — analog photography is expensive enough, treatment should be free")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Convertit un scan de négatif en positif.
    Convert {
        /// Fichier d'entrée (TIFF 16 bits recommandé ; RAW accepté).
        input: PathBuf,
        /// Fichier de sortie (.tif / .tiff avec ICC embarqué ; .jpg accepté).
        #[arg(short, long)]
        output: PathBuf,
        /// Preset scanner : generic | flextight | epson | pakon
        #[arg(long, default_value = "generic")]
        scanner: String,
        /// Surcharge le gamma d'entrée du preset (V_lin = V_enc ^ gamma).
        #[arg(long)]
        gamma_in: Option<f32>,
        /// Modèle couleur : negative | bw | slide
        #[arg(long, default_value = "negative")]
        color: String,
        /// Balance des blancs : none | dynamic | midtone | shadow | highlight
        #[arg(long, default_value = "none")]
        wb: String,
        /// Séparation des couleurs en densité (diaphonie des colorants ; 1.0 = aucune).
        #[arg(long, default_value_t = 1.1)]
        color_separation: f32,
        /// Profil film : none | generic | portra-400 | bw-fine
        #[arg(long, default_value = "generic")]
        film: String,
        /// Courbe tonale : print | soft | cinematic | deep | linear
        #[arg(long, default_value = "print")]
        tone: String,
        /// Désactive la détection de bordure de film.
        #[arg(long)]
        no_border: bool,
        /// Domaine d'inversion : density | linear
        #[arg(long, default_value = "density")]
        invert: String,
        /// Désactive l'auto-tonalité (gamma borné type NLP).
        #[arg(long)]
        no_auto_tone: bool,
        /// Preset Lightroom (.xmp ou .lrtemplate) appliqué après la conversion.
        #[arg(long)]
        preset: Option<PathBuf>,
    },
    /// Décodage RAW isolé (sous-process de la GUI) : RGB16 vers un fichier de transfert.
    DecodeRaw {
        input: PathBuf,
        /// Fichier de sortie binaire NFRW.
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
) -> Result<(), Box<dyn Error + Send + Sync>> {
    let gamma = match gamma_in {
        Some(g) => g,
        None => scanner_gamma(&scanner).ok_or(format!("scanner inconnu : {scanner}"))?,
    };

    if matches!(input.extension().and_then(|e| e.to_str()), Some(e) if e.eq_ignore_ascii_case("jpeg") || e.eq_ignore_ascii_case("jpg"))
    {
        eprintln!(
            "ATTENTION: entrée JPEG 8 bits — la précision de l'analyse des zones denses est dégradée. Préférer un scan TIFF 16 bits."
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
        .push(Box::new(ConvertNegative { opts }))
        .push(Box::new(ToneCurveApply { luts: compose_luts(film, tone) }))
        .push(Box::new(AutoTone))
        .push(Box::new(EncodeOutput))
        .push(Box::new(RetouchApply { settings: retouch }))
        .execute(&mut img);

    let out = curve_io::Rgb16 { w: img.w, h: img.h, data: img.to_rgb16() };
    curve_io::save_rgb16(&output, &out)?;
    eprintln!("OK : {} ({}x{}) -> {}", input.display(), img.w, img.h, output.display());
    Ok(())
}

fn main() -> Result<(), Box<dyn Error + Send + Sync>> {
    let cli = Cli::parse();
    match cli.command {
        Commands::Convert { input, output, scanner, gamma_in, color, wb, color_separation, film, tone, no_border, invert, no_auto_tone, preset } => {
            let color = match color.as_str() {
                "negative" => ColorModel::Negative,
                "bw" => ColorModel::NegativeBW,
                "slide" => ColorModel::Slide,
                other => return Err(format!("modèle couleur inconnu : {other}").into()),
            };
            let wb = match wb.as_str() {
                "dynamic" => WBMode::Dynamic,
                "none" => WBMode::None,
                "midtone" => WBMode::Midtone,
                "shadow" => WBMode::Shadow,
                "highlight" => WBMode::Highlight,
                other => return Err(format!("WB inconnu : {other}").into()),
            };
            let tone = match tone.as_str() {
                "print" => TonePreset::Print,
                "soft" => TonePreset::Soft,
                "cinematic" => TonePreset::Cinematic,
                "deep" => TonePreset::Deep,
                "linear" => TonePreset::Linear,
                other => return Err(format!("courbe tonale inconnue : {other}").into()),
            };
            let profile = match film.as_str() {
                "none" => None,
                id => Some(film_profile(id).ok_or(format!("profil film inconnu : {id}"))?),
            };
            let inversion = match invert.as_str() {
                "density" => InversionMode::Density,
                "linear" => InversionMode::Linear,
                other => return Err(format!("domaine d'inversion inconnu : {other}").into()),
            };
            let retouch = match &preset {
                Some(path) => {
                    let bytes = std::fs::read(path)?;
                    let parsed = curve_core::parse_preset(&String::from_utf8_lossy(&bytes))?;
                    for feature in &parsed.ignored {
                        eprintln!("preset : réglage non pris en charge : {feature}");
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
            )
        }
        Commands::DecodeRaw { input, out } => {
            let img = match curve_io::load_rgb16(&input) {
                Ok(img) => img,
                Err(e) => {
                    eprintln!("échec décodage : {e}");
                    std::process::exit(1);
                }
            };
            curve_io::write_raw16_bin(&out, &img)?;
            Ok(())
        }
    }
}
