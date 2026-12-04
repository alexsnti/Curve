use std::error::Error;
use std::path::PathBuf;

use clap::{Parser, Subcommand};

use curve_core::{
    calib, compose_luts, film_profile, scanner_gamma, AutoTone, ColorModel, ConvertNegative,
    ConvertOptions, EncodeOutput, HueLook, HueLookStage, Image3, InversionMode, Linearize,
    PaperModel, Pipeline, PrintSettings, Retouch, RetouchApply, ToneCurveApply, TonePreset, WBMode,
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
        /// Rendering of color negatives: print (simulated color print, the
        /// default; --film, --tone, auto-tone and --wb are not used, the paper
        /// and its filtration carry tone and color) | linear (linear inversion
        /// + tone curve).
        #[arg(long, default_value = "print")]
        invert: String,
        /// Disables auto-tone (bounded gamma, NLP-style).
        #[arg(long)]
        no_auto_tone: bool,
        /// Print mode: paper: built-in id (kodak-endura-premier, the default,
        /// kodak-portra-endura, kodak-supra-endura, kodak-ektacolor-edge,
        /// fujifilm-crystal-archive-typeii, kodak-2383) or a JSON file
        /// (written by `calib --model print --fit --paper-out`, or its --out report).
        #[arg(long, default_value = "kodak-endura-premier")]
        paper: String,
        /// Print mode: exposure correction in stops (+1 = darker print).
        #[arg(long, default_value_t = 0.0, allow_hyphen_values = true)]
        print_exposure: f32,
        /// Print mode: paper contrast multiplier (grade), 1.0 = nominal.
        #[arg(long, default_value_t = 1.0)]
        grade: f32,
        /// Print mode: filtration correction, "C,M,Y" in density
        /// (0.10 = 10 CC; more Y = less blue light = bluer print).
        #[arg(long, value_name = "C,M,Y", allow_hyphen_values = true)]
        filter: Option<String>,
        /// Print mode: disables the automatic filtration (neutral midtones);
        /// --print-exposure and --filter then set the absolute values.
        #[arg(long)]
        no_auto_filter: bool,
        /// Print mode: color saturation, as the share of the paper's dye
        /// crosstalk that is offset (0 = raw paper, muted; 1 = nominal).
        #[arg(long, default_value_t = 1.0)]
        print_saturation: f32,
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
        /// Model measured/fitted on a negative scan: profile (tone-curve
        /// film profile) | print (paper model of the print rendering)
        #[arg(long, default_value = "profile")]
        model: String,
        /// Print model: paper used for the report and as the fit seed:
        /// built-in id (see --paper of convert) or a JSON file.
        #[arg(long, default_value = "kodak-endura-premier")]
        paper: String,
        /// Print model: writes the fitted paper (JSON), usable with
        /// `convert --invert print --paper <file>`.
        #[arg(long)]
        paper_out: Option<PathBuf>,
        /// Optimizer budget (Nelder-Mead iterations; print model: per restart).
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
    print: PrintArgs,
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
        paper: print.paper,
        print: print.settings,
        print_auto: print.auto,
        print_saturation: print.saturation,
        ..Default::default()
    };
    if inversion == InversionMode::Print && color != ColorModel::Negative {
        eprintln!("print rendering applies to color negatives: using the tone curve instead");
    }

    let src = curve_io::load_rgb16(&input)?;
    let mut img = Image3::from_rgb16(src.w, src.h, &src.data);

    let mut pipeline = Pipeline::new()
        .push(Box::new(Linearize {
            gamma_in: opts.gamma_in,
        }))
        .push(Box::new(ConvertNegative {
            opts,
            analysis: None,
        }))
        .push(Box::new(HueLookStage { look }));
    // in print mode the paper carries the tone: no tone curve, no auto-tone
    if !opts.renders_print() {
        pipeline = pipeline
            .push(Box::new(ToneCurveApply {
                luts: compose_luts(film, tone),
            }))
            .push(Box::new(AutoTone));
    }
    pipeline
        .push(Box::new(EncodeOutput))
        .push(Box::new(RetouchApply { settings: retouch }))
        .execute(&mut img);
    if opts.renders_print() {
        if let Ok(rep) = curve_core::LAST_ANALYSIS.lock() {
            eprintln!("{rep}");
        }
    }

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
    print_paper: Option<PaperModel>,
    paper_out: Option<PathBuf>,
    iters: usize,
    out: Option<PathBuf>,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    let src = curve_io::load_rgb16(&input)?;
    let mut img = Image3::from_rgb16(src.w, src.h, &src.data);
    if let Some(paper) = print_paper {
        let gamma_in = scanner_gamma(&scanner).ok_or(format!("unknown scanner: {scanner}"))?;
        return run_calib_print(img, &corners, gamma_in, paper, fit, iters, out, paper_out);
    }

    let mut fitted: Option<calib::FitResult> = None;

    let report: calib::Report = if negative_scan {
        if matches!(trc, calib::Trc::Srgb) {
            eprintln!("note: --negative-scan measures in the pipeline space (gamma 2.2); --trc only applies to positive files");
        }
        let opts = ConvertOptions {
            gamma_in: scanner_gamma(&scanner).ok_or(format!("unknown scanner: {scanner}"))?,
            wb,
            // the film profile shapes the linear inversion
            inversion: InversionMode::Linear,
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
/// `calib --model print`: samples the chart in negative density (relative to
/// the film base, the print model's input), reports the paper, or fits it.
#[allow(clippy::too_many_arguments)]
fn run_calib_print(
    mut img: Image3,
    corners: &calib::Corners,
    gamma_in: f32,
    paper: PaperModel,
    fit: bool,
    iters: usize,
    out: Option<PathBuf>,
    paper_out: Option<PathBuf>,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    let opts = ConvertOptions {
        gamma_in,
        inversion: InversionMode::Print,
        paper,
        ..Default::default()
    };
    Pipeline::new()
        .push(Box::new(Linearize { gamma_in }))
        .execute(&mut img);
    let analysis = curve_core::analyze(&img, &opts);
    let (settings, measure) = curve_core::print_settings_for(&img, &opts, &analysis);
    let balance = measure.balance;
    let trans24 = calib::sample_chart(&img, corners)?;
    let mut dn24 = [[0f32; 3]; 24];
    for (dn, t) in dn24.iter_mut().zip(trans24) {
        for c in 0..3 {
            dn[c] = -t[c].clamp(1e-6, 1.0).log10() - analysis.d_min[c];
        }
    }
    eprintln!(
        "film base dmin=[{:.3} {:.3} {:.3}], layer balance=[{:.3} 1 {:.3}], Neutral 5 dn=[{:.3} {:.3} {:.3}]",
        analysis.d_min[0], analysis.d_min[1], analysis.d_min[2], balance[0], balance[2],
        dn24[calib::NEUTRAL_5][0], dn24[calib::NEUTRAL_5][1], dn24[calib::NEUTRAL_5][2],
    );

    let (report, fitted) = if fit {
        let res = calib::fit_print(&dn24, &settings, &paper, iters);
        let rep = calib::evaluate(&res.encoded, calib::Trc::Gamma22);
        (rep, Some(res))
    } else {
        let (lin, _, _) = calib::print_chart(&paper, &settings, &dn24)
            .ok_or("the paper cannot print the chart's Neutral 5 at its density")?;
        let enc = lin.map(|v| v.map(|x| x.clamp(0.0, 1.0).powf(1.0 / 2.2)));
        (calib::evaluate(&enc, calib::Trc::Gamma22), None)
    };
    print_report(&report);
    println!("\n(chart filtration: Neutral 5 printed at its nominal density)");

    let mut json_extra = String::new();
    if let Some(res) = &fitted {
        println!(
            "\nfit: mean dE00 {:.2} -> {:.2} (max {:.2}, neutrals {:.2}) in {} iterations",
            res.mean_before, res.mean_after, res.max_after, res.neutrals_after, res.iterations
        );
        println!(
            "chart filtration: exposure {:.3}, light [{:.3} {:.3} {:.3}]",
            res.exposure, res.light[0], res.light[1], res.light[2]
        );
        println!("\nfitted paper:\n{}", res.paper.to_json().trim_end());
        if let Some(path) = &paper_out {
            std::fs::write(path, res.paper.to_json())?;
            eprintln!("wrote {}", path.display());
        }
        json_extra = format!(
            ",\n  \"print_fit\": {{\"mean_before\": {:.3}, \"mean_after\": {:.3}, \"iterations\": {},\n    \"paper\": {}}}",
            res.mean_before,
            res.mean_after,
            res.iterations,
            res.paper.to_json().trim_end().replace('\n', "\n    ")
        );
    }
    if let Some(path) = out {
        let mut json = calib_json(&report, None);
        // insert before the closing brace of the report object
        let end = json.rfind('}').expect("calib_json writes an object");
        json.insert_str(end - 1, &json_extra);
        std::fs::write(&path, json)?;
        eprintln!("wrote {}", path.display());
    }
    Ok(())
}

/// Paper by built-in id, or from a JSON file (paper or calib report).
fn load_paper(arg: &str) -> Result<PaperModel, Box<dyn Error + Send + Sync>> {
    if let Some(p) = curve_core::paper(arg) {
        return Ok(p.model);
    }
    let path = std::path::Path::new(arg);
    if !path.is_file() {
        let ids: Vec<&str> = curve_core::papers().iter().map(|p| p.id).collect();
        return Err(format!(
            "unknown paper: {arg} (built-in: {}; or a JSON file)",
            ids.join(", ")
        )
        .into());
    }
    if std::fs::metadata(path)?.len() > curve_core::print::MAX_PAPER_BYTES as u64 {
        return Err(format!("{arg}: paper file too large").into());
    }
    let text = std::fs::read_to_string(path)?;
    PaperModel::from_json(&text).map_err(|e| format!("{arg}: {e}").into())
}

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

/// Print-mode settings from the command line.
struct PrintArgs {
    paper: PaperModel,
    settings: PrintSettings,
    auto: bool,
    saturation: f32,
}

/// "C,M,Y" subtractive filtration in density -> per-layer light offsets
/// (a filter of density f removes f of log-exposure from its layer).
fn parse_filter(text: &str) -> Result<[f32; 3], Box<dyn Error + Send + Sync>> {
    let vals: Vec<f32> = text
        .split(',')
        .map(|t| t.trim().parse::<f32>())
        .collect::<Result<_, _>>()
        .map_err(|_| format!("--filter: expected C,M,Y numbers, got {text:?}"))?;
    match vals.as_slice() {
        [c, m, y] if vals.iter().all(|v| v.abs() <= 2.0) => Ok([-c, -m, -y]),
        _ => Err(format!("--filter: expected 3 values in -2..2, got {text:?}").into()),
    }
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
            paper,
            print_exposure,
            grade,
            filter,
            no_auto_filter,
            print_saturation,
            preset,
            hue_shift,
            sat_shift,
        } => {
            let paper = load_paper(&paper)?;
            if !(0.3..=3.0).contains(&grade) {
                return Err(format!("--grade must be in 0.3..3, got {grade}").into());
            }
            if !(0.0..=2.0).contains(&print_saturation) {
                return Err(
                    format!("--print-saturation must be in 0..2, got {print_saturation}").into(),
                );
            }
            let print = PrintArgs {
                paper,
                settings: PrintSettings {
                    exposure: print_exposure * std::f32::consts::LOG10_2,
                    grade,
                    light: match &filter {
                        Some(text) => parse_filter(text)?,
                        None => [0.0; 3],
                    },
                    ..Default::default()
                },
                auto: !no_auto_filter,
                saturation: print_saturation,
            };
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
                "linear" => InversionMode::Linear,
                "print" => InversionMode::Print,
                "density" => {
                    return Err("the density rendering was removed: use print or linear".into())
                }
                other => return Err(format!("unknown rendering: {other} (print|linear)").into()),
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
                print,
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
            model,
            paper,
            paper_out,
            iters,
            out,
        } => {
            let print_paper = match model.as_str() {
                "profile" => None,
                "print" => Some(load_paper(&paper)?),
                other => return Err(format!("unknown model: {other} (profile|print)").into()),
            };
            if paper_out.is_some() && !(fit && print_paper.is_some()) {
                return Err("--paper-out needs --model print --fit".into());
            }
            if print_paper.is_some() && !negative_scan {
                return Err(
                    "--model print works on the raw negative scan: add --negative-scan".into(),
                );
            }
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
                print_paper,
                paper_out,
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
