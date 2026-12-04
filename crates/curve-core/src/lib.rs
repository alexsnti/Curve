//! curve-core: negative -> positive conversion pipeline, no IO.

pub mod heal;
pub mod image;
pub mod look;
pub mod pipeline;
pub mod presets;
pub mod retouch;
pub mod stages;

pub use heal::{heal_spots, Spot};
pub use image::Image3;
pub use pipeline::{
    compose_luts, film_profile, monotone_lut, tone_points, AutoTone, ConvertNegative, EncodeOutput, FilmProfile,
    FILM_PROFILES, LUT_LEN, Linearize, Pipeline, PreSaturation, Stage, ToneCurveApply,
};
pub use retouch::{identity_curve, parse_preset, MAX_PRESET_BYTES, ParsedPreset, Retouch, RetouchApply, HSL_BANDS};
pub use presets::{scanner_gamma, SCANNER_PRESETS, ScannerPreset};
pub use look::{HueLook, HueLookStage, HUE_LOOKS};
pub use stages::{
    analyze, dark_quantile_excluding_spike, density, luminance_map, ColorModel, ConvertOptions, FilmAnalysis,
    InversionMode, LAST_ANALYSIS, TonePreset, WBMode,
};
