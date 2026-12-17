//! curve-core: negative -> positive conversion pipeline, no IO.

pub mod calib;
pub mod heal;
pub mod image;
pub mod look;
pub mod pipeline;
pub mod presets;
pub mod print;
pub mod retouch;
pub mod stages;

pub use calib::{
    apply_profile_to_sample, cc24_lab, delta_e_2000, evaluate, fit_profile, sample_chart, Corners,
    FitResult, Lab, Report, Trc, CC24,
};
pub use heal::{heal_spots, Spot};
pub use image::Image3;
pub use look::{HueLook, HueLookStage, HUE_LOOKS};
pub use pipeline::{
    compose_luts, film_profile, monotone_lut, print_settings_for, tone_points, AutoTone,
    ConvertNegative, EncodeOutput, FilmProfile, Linearize, Pipeline, PreSaturation, Stage,
    ToneCurveApply, FILM_PROFILES, LUT_LEN,
};
pub use presets::{scanner_gamma, ScannerPreset, SCANNER_PRESETS};
pub use print::{
    auto_lights, default_paper, layer_balance, lights_for_density, measure_print, paper, papers,
    print_pixel, reference_density, roll_reference, PaperLayer, PaperModel, PaperPreset,
    PrintMeasure, PrintSettings, PrintStage, DEFAULT_PAPER_ID, MID_GRAY_DENSITY,
    SPEKTRAFILM_CREDIT,
};
pub use retouch::{
    identity_curve, parse_preset, preset_to_xmp, ParsedPreset, Retouch, RetouchApply, HSL_BANDS,
    MAX_PRESET_BYTES,
};
pub use stages::{
    analyze, dark_quantile_excluding_spike, density, luminance_map, ColorModel, ConvertOptions,
    FilmAnalysis, InversionMode, TonePreset, WBMode, LAST_ANALYSIS,
};
