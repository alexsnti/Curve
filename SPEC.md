# Curve — Development Spec

Scanned photographic negative converter, written in Rust.

> This is the original design spec for the conversion pipeline. The project has since grown a desktop app (crop, retouching, RAW support): see the [README](README.md) for what Curve does today.

## 1. Goal

Application (lib + CLI) that turns a color or B&W negative scan into a positive image, using a film-aware processing chain:

- scan linearization (scanner gamma),
- detection/sampling of the film border,
- conversion to density domain, per-channel inversion,
- weighted white balance,
- film profiles + tone curves,
- 16-bit TIFF export with metadata.

**Non-goals (v1)**: no GUI, no RAW/DNG decoding (only "flat" scanned TIFF/JPEG), no Lightroom integration, no custom ICC profiles on export (sRGB/ProPhoto via lcms2 are enough).

## 2. Architecture

Cargo workspace:

```
curve/
├── crates/
│   ├── curve-core/      # image pipeline, zero file IO (f32 in→f32 out)
│   ├── curve-profiles/  # data: film profiles, curves, LUTs (serde + embedding)
│   ├── curve-io/        # TIFF/JPEG read/write, exif
│   └── curve-cli/       # clap, orchestration, parallelism, progress
└── assets/
    └── profiles/*.json   # Portra400.json, TriX400.json, CineStill800.json, ...
```

Dependencies:

| Crate | Role |
|---|---|
| `image` | TIFF/JPEG/PNG decoding (16-bit required for TIFF) |
| `ndarray` | f32 image buffers (3×H×W) |
| `rayon` | parallelization by rows/blocks |
| `clap` | CLI |
| `serde`/`serde_json` | film profiles and configs |
| `kamadak-exif` | reading scan metadata |
| `lcms2` or `rai-color` | color space conversions (ProPhoto→sRGB on export) |

Cross-cutting constraint: the whole pipeline works in **linear f32 [0..1]**, 3 channels RGBA→RGB, with precision preserved up to export (16-bit TIFF).

## 3. Data models (curve-core)

```rust
pub struct Image3 { pub w: u32, pub h: u32, pub data: Array3<f32> } // [3][h][w]

pub struct ScannerConfig { gamma_in: f32, gamma_out: f32 } // per-scanner presets

pub struct FilmAnalysis {
    d_min: [f32; 3],       // film-base + fog density (sample from border/bright area)
    d_max: [f32; 3],       // max density (sample from dense area)
    wb_gains: [f32; 3],    // channel gains from the chosen WB model
    border_mask: Option<Mask>, // detected film border mask
}

pub struct FilmProfile {
    id: String,
    color_model: ColorModel,             // ColorNegative | BW | Slide
    channel_curves: [[(f32, f32); N];3], // control points (inverted-density → output)
    tone_curve: Vec<(f32, f32)>,         // tonal profile (linear, log/cinema, hard/soft)
    hsl_lut: Option<HslLut>,             // fine grading (hue/sat/lum), optional
}
```

## 4. Pipeline (stages, input/output contracts)

Each stage = a `Stage { fn run(&self, Image3) -> Image3 }` trait, testable in isolation, sequenced in a configurable `Pipeline`.

### 4.1 Linearization
`V_lin = (V_enc / MAX)^(γ_in)` with `γ_in` from the scanner preset (Flextight 1.8, Epson 1.8, generic 1.0/2.2). Encoded input (8/16-bit) → linear f32 output.

### 4.2 Film border detection
- Gradient (Sobel 3×3) on luminance → peripheral area close to the frame.
- Morphological mask (dilate/erode) → "border" area vs "image" area.
- User option: manual crop or buffer (`border_buffer` px).
- Output: `Mask` + usable area for sampling.

### 4.3 Analysis (densities + WB)
On the border mask pixels (film base) and a low percentile (dense area):

```
D_c = -log10(max(L_c, ε) / L_white_ref)
d_min_c = percentile_10(D_c | border)
d_max_c = percentile_98(D_c | image, individual channels)
```

WB models (like the methods seen in professional tools in this field):
- `linearFixed`: gains = border averages, fixed per film stock
- `linearDynamic`: gains recomputed per image
- `mitteltonWeighted` / `shadowWeighted` / `highlightWeighted`: Gaussian weighting centered on the chosen zone

### 4.4 Density inversion
Per channel c:

```
X_c    = (D_c - d_min_c) / (d_max_c - d_min_c)   // 0..1, 0 = no opacity
V'_c   = 1 - X_c                                  // inversion
V''_c  = clamp(V'_c * wb_gains_c, 0, 1)
```

### 4.5 Channel curves + film profile
Monotone cubic spline evaluation over the `FilmProfile` control points (interpolated into a 4096-entry LUT, evaluated by lookup + linear interpolation). Per-channel curves first, then the global tone curve.

### 4.6 HSL grading (optional)
RGB→HSL conversion, trilinear lookup on `HslLut` (h×s×l), back to RGB. Only if the profile has one.

### 4.7 Output encoding
- conversion from (linear) ProPhoto → chosen space (sRGB gamma 2.2, or 16-bit linear tagged ProPhoto) via lcms2;
- 16-bit TIFF, deflate compression;
- copy/extension of metadata (scanner exif make/model/iso/focal length) via kamadak-exif.

## 5. Film profiles (curve-profiles)

JSON format:

```json
{
  "id": "portra-400",
  "color_model": "color-negative",
  "gamma_in_default": 1.0,
  "channel_curves": { "r": [[0,0],[0.12,0.06],[0.5,0.55],[1,1]], ... },
  "tone_curve": [[0,0],[0.25,0.22],[0.75,0.82],[1,1]],
  "hsl_lut": { "dims": [36,16,16], "data": "base64:f32le" }
}
```

V1: 3 generic profiles (`color-negative-generic`, `bw-generic`, `slide-generic`) + 2 brand profiles to calibrate. The starting curves are derived from public typical dye responses, to be validated against target scans (golden test).

## 6. CLI

```
curve convert <input...> -o <dir> [--profile portra-400] [--tone cinematic]
              [--scanner flextight] [--wb midtoneWeighted]
              [--crop auto|manual] [--16bit] [--format tiff|jpeg]
curve analyze <input>                      # dump analysis JSON (d_min/d_max/wb)
curve presets list|show <id>
curve profile-fit <target.tif> <source.tif>  # (v2+) — first form shipped as
                                             # `curve calib --fit`, see §10
```

Parallelism: `rayon` across images and across stages in batches. Cancellable (clean ctrl-c), progress bar (`indicatif`).

## 7. Tests

1. **Unit tests per stage**: linearization (gamma round-trip), density (nominal values), spline (monotonicity over 4096 points, continuity), WB (bounded synthetic cases).
2. **Synthetic round-trip**: take a known positive scene → simulate a negative with a parametric dye model (density = known f(color)) → convert it → compare (target PSNR > 40 dB on 8-bit sRGB).
3. **Golden images**: real scans of targets (X-Rite ColorChecker photographed on negative) converted with fixed parameters → hash/PSNR vs manual sign-off of the curves.
4. **Properties**: curve monotonicity (no local inversion), [0,1] bounds everywhere, no NaN (f32 fuzzing).

## 8. Milestones

| Milestone | Deliverable |
|---|---|
| M0 | workspace skeleton, `Image3`, 16-bit TIFF IO in/out, linearization |
| M1 | densities + inversion + linearFixed WB on a color negative → positive TIFF, "raw but correct" |
| M2 | border detection, auto crop, 3 WB models, B&W and slide modes |
| M3 | spline/LUT + JSON `FilmProfile` + 3 starter profiles, tone profiles |
| M4 | HSL grading, final parallelization, complete CLI, golden tests |
| M5 | polish: exif out, docs, binary release (win/mac/linux) |
| (v2) | automatic profile-fit, DNG, GUI/Tauri |

## 9. Risks / points of attention

- **16-bit input is mandatory**: an 8-bit JPEG scan breaks the precision of dense areas (d_max) — JPEG mode must never run serious analysis (CLI warning).
- **d_min robustness**: the film border is not always available (tight crop, full-frame scan) → fall back to image percentile + manual mode.
- **Spline stability**: enforce monotonicity (Fritsch-Carlson algorithm), otherwise banding artifacts.
- **Color spaces**: all computation in linear, gamma conversion **only on export**; write the ICC tag in the TIFF to avoid surprises.
- **Comparative results**: the quality reference is NLP/VueScan conversions of the same scans; plan a side-by-side comparison harness from M2.

## 10. Color calibration (implemented)

`curve-core::calib` + CLI `curve calib`: ColorChecker Classic as the absolute
reference, CIEDE2000 as the error metric.

- **Colorimetry**: sRGB → XYZ → Lab (D65). The EOTF of the measured file is a
  parameter (`--trc srgb|g22`): real sRGB for standard exports, pure gamma 2.2
  for Curve's own output space.
- **Sampling**: 4 corner-patch centers (A1, A6, D6, D1) → bilinear 6×4 grid,
  per-channel median over a disc (20 % of the patch spacing), robust to dust
  and slight misregistration.
- **Report mode** (positive file, any converter — Curve, NLP, VueScan):
  per-patch ΔE00 + signed ΔL/ΔC/Δh, mean/p95/max, mean over the D-row
  neutrals (the cast people actually notice).
- **Fit mode** (`--negative-scan --fit`): runs Linearize + ConvertNegative
  (auto-tone OFF, tone = linear: the measurement must see the pre-LUT linear
  image), samples the patches at the LUT-application point, then Nelder-Mead
  over the 12 y-values of a `FilmProfile` (fixed knots x = 0/0.3/0.65/1).
  Objective = mean ΔE00 + soft monotonicity penalty. Output = Rust snippet
  ready to paste into `FILM_PROFILES` + JSON (`--out`).
- **Tests**: CIEDE2000 validated on the Sharma et al. (2005) vectors (pairs
  1–8, 23–24, exact to 1e-3); chart sampler on a rasterized synthetic chart;
  fit recovers a deliberately bent profile to mean ΔE00 < 1.5.
- **Reference chart values**: nominal sRGB coordinates published for the
  ColorChecker Classic (BabelColor/Pascale averages). A physically measured,
  per-chart reference beats the nominal table — charts age.

This pulls the "golden test" (§7.3) and `profile-fit` (§6) plans forward:
the harness exists; each film stock now needs its own photographed chart.
