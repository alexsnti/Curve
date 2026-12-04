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

## 11. Print model (implemented)

`curve-core::print`, rendering mode `InversionMode::Print`, the default for
color negatives (B&W and slides keep their paths). The other mode,
`InversionMode::Linear`, inverts the values and shapes them with tone
curves; the former `Density` mode (scene reconstruction + tone curves) was
removed. Instead of shaping the image with tone curves, the negative stays in density and
filters the light of a parametric color paper, as in an RA-4 print. The paper
carries the tone: in this mode `ToneCurveApply`, `AutoTone` and the
statistical white balance are skipped (`ConvertOptions::renders_print`);
`HueLookStage`, `EncodeOutput` and `RetouchApply` still run.

### 11.1 Equations

Per pixel, channel c ∈ {R, G, B}, after `Linearize` (V = linear transmittance):

1. Negative density relative to the film base:
   `dn_c = −log10(V_c) − d_min_c` (`d_min` from `FilmAnalysis`).
2. Unmixing in density: `dn ← U · dn`, with
   `U = C(print_saturation) · neg_unmix · S(color_separation) · diag(balance)`.
   - `balance_c`: least-squares slope of `dn_g` on `dn_c` over the frame,
     through the film base, clamped 0.5–2 (`layer_balance`). Scanner
     sensitivities differ from the paper's, so the layer contrasts seen by
     the scanner are not balanced for printing.
   - `S(s) = s·I + (1−s)/3·J`: the color separation as a matrix; rows sum to
     1, a gray stays gray.
   - `neg_unmix`: user matrix, identity by default.
   - `C(s)` (`dye_compensation`): offsets the paper's dye crosstalk, as the
     interimage effects of a real negative do. In the straight part of the
     curves the print density moves by `M · diag(gamma) · dlogE`;
     `C(1) = diag(gamma)⁻¹ · M⁻¹ · diag(gamma)` cancels `M` there. Rows are
     scaled to sum 1 (a gray stays gray, the filtration is unchanged);
     `C(s)` blends from the identity (0 = raw paper, muted colors, the
     behaviour before this option) to the full compensation (1, default).
     Without it the default paper prints ~30 % less chroma than the other
     modes on the test chart.
3. Paper log-exposure: `logE_c = exposure + light_c − dn_c` (enlarger
   exposure and filtration as log-exposure offsets; a filter of density f
   removes f from its layer).
4. Dye amount per layer:
   `a_c = d_max_c · ramp(grade · gamma_c · (logE_c − mid_c) / d_max_c)`.
   `ramp`: 0 → 1, slope 1 on [−0.5, 0.5], soft toe (softplus of width
   `toe`), soft shoulder (soft minimum with 1, width `shoulder`); strictly
   increasing, bounded.
5. Print density `Dp = M · a`. `M` (`dyes`): unit diagonal, non-negative
   off-diagonals = each dye's absorption in the other channels.
6. Output `10^(−Dp)`: linear reflectance relative to the paper white (1.0),
   then `EncodeOutput` (gamma 2.2) as in the other modes.

`PrintStage` evaluates step 4 through a 4096-entry LUT per layer (linear
interpolation over logE), rayon-parallel per pixel.

### 11.2 Parameters

| Group | Parameters |
|---|---|
| Paper (`PaperModel`) | per layer `gamma, d_max, mid, toe, shoulder`; 6 off-diagonals of `dyes` |
| Printer (`PrintSettings`) | `exposure` (log10), `grade`, `light[3]`, `neg_unmix` |
| Options (`ConvertOptions`) | `paper`, `print`, `print_auto`, `print_lock_cyan`, `print_balance`, `print_saturation`, `print_reference` |

Default paper `kodak-endura-premier` (`print::DEFAULT_PAPER_ID`, see 11.5).
The tests also use a synthetic hand-set paper (`TEST_PAPER`, not offered to
users): neutral D-max 2.4 — layer `d_max = M⁻¹ · [2.4, 2.4, 2.4]` — and
every layer with the same curve shape scaled by its D-max
(`gamma = 1.17 · d_max`). Neutral contrast ≈ 2.8.

### 11.3 Filtration

- **Automatic** (`print_auto`, default): the reference density `dn_ref` is
  the weighted mean of the frame's densities around the median of the mean
  density (`reference_density`, Gaussian window σ = 0.08). `auto_lights`
  inverts M and each layer curve (bisection) so that `dn_ref` prints as a
  neutral of density 0.745 (18 % gray). With `print_lock_cyan` (default) the
  red light stays at 0 and the exposure absorbs it, as in a lab. The user's
  `exposure` and `light` are added on top as corrections.
- **Manual** (`print_auto = false`): `exposure` and `light` are absolute.
- **Roll** (`print_reference`): the per-component median of the frames'
  measures (`roll_reference` over `PrintMeasure {balance, dn_ref}`) replaces
  each frame's own measure: one filtration for the whole roll, each frame
  keeping its own corrections. Without it, every frame's midtones are
  neutralized, which erases deliberate casts (a sunset) and exposure
  differences.
- **Preview = export**: `analyze` stores the frame's `PrintMeasure` in
  `FilmAnalysis::print` when the options render a print, so every render
  sharing an analysis (GUI preview at any size, export) prints identically.

### 11.4 Calibration

`curve calib <negative scan> --corners … --negative-scan --model print
[--fit] [--paper <id|file>] [--paper-out paper.json] [--out report.json]`

- Sampling at the model's input: `Linearize`, `analyze`, chart patches in
  density relative to the film base, unmixing as in the conversion
  (`print_settings_for`).
- Chart filtration: for each candidate paper, the exposure and lights are
  solved so that Neutral 5 prints at its nominal density
  (`lights_for_density`). This removes the degeneracy between `mid` and the
  filtration, so `mid` is not fitted.
- `fit_print`: Nelder-Mead over 18 parameters (per layer gamma, d_max, toe,
  shoulder; 6 off-diagonals), normalized steps, up to 3 restarts; objective
  = mean ΔE00 + quadratic penalties outside the bounds (gamma 0.5–6, d_max
  1–3.2, toe/shoulder 0.005–0.5, off-diagonals 0–0.5).
- Output: §10 report on the printed patches, chart filtration, fitted paper
  as JSON.

### 11.5 Paper files

`PaperModel::to_json` / `from_json`: `{"layers": [{gamma, d_max, mid, toe,
shoulder} ×3], "dyes": [[…3] ×3]}`, layers and dye rows in R, G, B order.
`from_json` also reads a `calib --out` report (`print_fit.paper`). No
dependency: a minimal JSON reader (1 MiB max, depth 32). `validate` checks
physical bounds (gamma 0.1–10, d_max 0.3–4, mid −3–3, toe/shoulder 0–1,
dye diagonal 0.5–2, off-diagonals 0–1, invertible M). CLI `--paper` and the
GUI's Print section take a built-in id or such a file. Extra fields (such
as `id`, `name`, `source`, `license`) are ignored.

Built-in papers (`print::papers()`): six papers fitted to the spectral print-stock profiles of
[spektrafilm](https://github.com/andreavolpato/spektrafilm) (Andrea Volpato,
CC BY-SA 4.0): `kodak-endura-premier` (default), `kodak-portra-endura`,
`kodak-supra-endura`, `kodak-ektacolor-edge`,
`fujifilm-crystal-archive-typeii`, `kodak-2383` (cinema print film). They
live as JSON files in `crates/curve-core/papers/`, embedded with
`include_str!` and parsed once; that folder holds the unchanged license and a
`CHANGELOG.txt` of the modifications, and stays CC BY-SA 4.0 (the rest of
Curve does not). The GUI shows the credit under the paper menu; both
installers ship the license and the changelog.

`tools/spektrafilm_paper.py` (numpy, scipy) makes them:
1. Dye matrix: the profile's dye spectral densities and base density are
   rendered under a 5003 K illuminant through the CIE 1931 observer
   (analytic fit of Wyman, Sloan and Shirley, 2013) into linear sRGB,
   relative to the paper white; `M` is the mean Jacobian of the channel
   densities over the dye amounts along the neutral axis (print densities
   0.3–1.5), its diagonal moved into the layers.
2. Layer curves: each characteristic curve fitted with `ramp` (residual
   ≈ 0.002–0.007 in density).
3. Neutral balance: Curve balances the negative on its green layer, where a
   lab negative's printing densities are matched to the paper; the red and
   blue layers are rescaled along log-exposure until a gray prints gray over
   the midtones. Remaining cast over the midtones: 3–7 % depending on the
   paper (curve shapes differ), tested by `built_in_papers_load_and_print_gray`.
Not used: the spectral sensitivities (the negative is seen through the
scanner, not the paper). A 3×3 matrix holds the mixing around neutrals
only; saturated colors stay approximate.

### 11.6 CLI and GUI

- `curve convert … [--invert print|linear] [--paper <id|file>] [--print-exposure
  <stops>] [--grade <x>] [--filter C,M,Y] [--no-auto-filter]
  [--print-saturation <0..2>]`; `print` is the default. The analysis
  line on stderr reports the filtration used.
- GUI: Conversion → Print (default) / Tone curve. Print shows the Print
  section, named by effect rather than in lab terms (the tooltips give the
  lab equivalent): paper + Load…; Brightness in stops (= −exposure);
  Contrast (= grade); Blue ↔ Yellow and Green ↔ Magenta (= `light[2]`,
  `light[1]`: the opposite of the yellow and magenta filters); "Same
  balance for the whole roll" / "This frame alone"; Advanced: Red ↔ Cyan
  (`light[0]`), Dye correction (`print_saturation`) and Auto balance
  (`print_auto`). It hides contrast, print style, auto brightness, the curve
  plot and white balance. The Color section's Saturation
  (`color_separation`) acts on the negative's densities and is shown in
  Print only. Its Temperature and Green-magenta (`HueLook`) are hidden in
  Print, where the paper's color axes replace them, unless already non-zero.

### 11.7 Tests

- `print`: ramp monotone and bounded; inverse curve round-trip; denser
  negative → brighter print; straight-line slope = grade · gamma; a light
  acts on its own layer; a gray wedge prints neutral (chroma < 1 %) at
  grades 0.7/1/1.4, cyan locked or not; `PrintStage` = `print_pixel`; JSON
  round-trip, report input, 9 kinds of malformed input; roll median.
- `pipeline`: gray scene on unbalanced layers prints increasing and neutral;
  B&W unchanged by the mode; a density shared by two frames of a roll prints
  identically with the roll reference (and > 30 % apart without).
- `calib`: a distorted paper is recovered from the default one (mean ΔE00
  5.4 → 0.02).
- `curve-gui`: Print preview neutral and increasing, measures cached with the
  analysis; roll button shares the reference and the print settings.
- Linear output checked bit-identical to its pre-print version on a
  synthetic negative.

### 11.8 Limits and next steps

- Not yet validated on a real chart photographed on film: compare Print vs
  the film-profile path in ΔE00 on the same scan.
- A 3×3 dye matrix without spectral data limits very saturated colors.
  Spectral data (datasheets or spectrophotometer measurements) would compute
  M, the sensitivities and the curves instead of fitting them; only the
  filling of `PaperModel` would change.
- Roll printing is GUI-only (the CLI converts one frame at a time).
