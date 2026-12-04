//! Scanner presets: input gamma of scanned files.

#[derive(Debug, Clone, Copy)]
pub struct ScannerPreset {
    pub id: &'static str,
    pub gamma_in: f32,
}

pub const SCANNER_PRESETS: [ScannerPreset; 4] = [
    ScannerPreset {
        id: "generic",
        gamma_in: 1.0,
    },
    ScannerPreset {
        id: "pakon",
        gamma_in: 1.0,
    },
    ScannerPreset {
        id: "flextight",
        gamma_in: 1.8,
    },
    ScannerPreset {
        id: "epson",
        gamma_in: 1.8,
    },
];

pub fn scanner_gamma(id: &str) -> Option<f32> {
    SCANNER_PRESETS
        .iter()
        .find(|p| p.id == id)
        .map(|p| p.gamma_in)
}
