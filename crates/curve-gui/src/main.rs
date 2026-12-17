//! curve-gui: interactive negative -> positive conversion preview.

// release build on Windows: no console window behind the UI
#![cfg_attr(
    all(not(debug_assertions), target_os = "windows"),
    windows_subsystem = "windows"
)]

mod conv_preset;
mod i18n;

use i18n::{t, tf};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::Duration;

use eframe::egui;

use curve_core::{
    compose_luts, film_profile, AutoTone, ColorModel, ConvertNegative, ConvertOptions,
    EncodeOutput, FilmAnalysis, FilmProfile, HueLook, HueLookStage, Image3, InversionMode,
    Linearize, PaperModel, Pipeline, PrintMeasure, PrintSettings, ToneCurveApply, TonePreset,
    WBMode, HUE_LOOKS, LAST_ANALYSIS, SCANNER_PRESETS,
};
use curve_core::{
    heal_spots, identity_curve, monotone_lut, parse_preset, Retouch, RetouchApply, Spot, HSL_BANDS,
};
use curve_io::Rgb16;

const PREVIEW_EDGE: u32 = 720;
/// Size of the image shown by the healing brush (large enough to aim at a dust spot).
const SPOT_EDGE: u32 = 3000;

/// Crop frame handles: 4 corners and 4 side midpoints, as (x, y) fractions of the frame.
const CROP_HANDLES: [(f32, f32); 8] = [
    (0.0, 0.0),
    (0.5, 0.0),
    (1.0, 0.0),
    (1.0, 0.5),
    (1.0, 1.0),
    (0.5, 1.0),
    (0.0, 1.0),
    (0.0, 0.5),
];

/// Gesture in progress on the crop frame.
#[derive(Debug, Clone, Copy)]
enum CropDrag {
    /// New frame drawn from this point (normalized coordinates).
    New(egui::Pos2),
    /// Moving the whole frame.
    Move { start: egui::Pos2, orig: egui::Rect },
    /// Resizing by the `handle` grip.
    Resize { handle: usize, orig: egui::Rect },
}

enum CropHit {
    Handle(usize),
    Inside,
    Outside,
}

/// What is the pointer touching? `rect` is the image on screen, `crop` the normalized frame.
fn crop_hit(rect: egui::Rect, crop: Option<egui::Rect>, pos: egui::Pos2) -> CropHit {
    let Some(c) = crop else {
        return CropHit::Outside;
    };
    let sel = egui::Rect::from_min_max(norm_to_pos(rect, c.min), norm_to_pos(rect, c.max));
    for (i, (fx, fy)) in CROP_HANDLES.iter().enumerate() {
        let pt = egui::pos2(sel.left() + fx * sel.width(), sel.top() + fy * sel.height());
        if (pt - pos).length() <= 11.0 {
            return CropHit::Handle(i);
        }
    }
    if sel.contains(pos) {
        CropHit::Inside
    } else {
        CropHit::Outside
    }
}

/// New normalized frame after a gesture, `p` being the current pointer position (0..1).
fn apply_crop_drag(kind: CropDrag, p: egui::Pos2) -> egui::Rect {
    const MIN: f32 = 0.02;
    let clamp01 = |v: f32| v.clamp(0.0, 1.0);
    match kind {
        CropDrag::New(a) => egui::Rect::from_two_pos(a, p),
        CropDrag::Move { start, orig } => {
            let dx = (p.x - start.x).clamp(-orig.min.x, 1.0 - orig.max.x);
            let dy = (p.y - start.y).clamp(-orig.min.y, 1.0 - orig.max.y);
            orig.translate(egui::vec2(dx, dy))
        }
        CropDrag::Resize { handle, orig } => {
            let (fx, fy) = CROP_HANDLES[handle];
            let (mut x0, mut y0, mut x1, mut y1) = (orig.min.x, orig.min.y, orig.max.x, orig.max.y);
            if fx == 0.0 {
                x0 = clamp01(p.x).min(x1 - MIN);
            } else if fx == 1.0 {
                x1 = clamp01(p.x).max(x0 + MIN);
            }
            if fy == 0.0 {
                y0 = clamp01(p.y).min(y1 - MIN);
            } else if fy == 1.0 {
                y1 = clamp01(p.y).max(y0 + MIN);
            }
            egui::Rect::from_min_max(egui::pos2(x0, y0), egui::pos2(x1, y1))
        }
    }
}

/// Everything needed to compute a preview off the UI thread.
#[derive(Clone)]
struct RenderJob {
    positive: bool,
    opts: ConvertOptions,
    film: Option<&'static FilmProfile>,
    tone: TonePreset,
    look: HueLook,
    retouch: Retouch,
    spots: Vec<Spot>,
    crop: Option<egui::Rect>,
    /// Film analysis shared by every preview size of the same image.
    analysis: AnalysisCache,
}

/// What the film analysis depends on: the reduced image, four settings, and
/// whether it renders a print (the analysis then carries the print measures).
type AnalysisKey = (usize, u32, bool, u32, u32, bool);
type AnalysisCache = Arc<std::sync::Mutex<Option<(AnalysisKey, Option<FilmAnalysis>)>>>;

/// Film analysis of the kept area (`src`, already cropped). It is always measured on
/// the same reduced image, so the preview at every zoom level and the export share
/// their black and white points, and a slider that doesn't affect it costs nothing.
fn film_analysis(src: &Rgb16, opts: &ConvertOptions) -> Option<FilmAnalysis> {
    if opts.color_model != ColorModel::Negative {
        return None;
    }
    let th = if src.w.max(src.h) <= PREVIEW_EDGE {
        src.clone()
    } else {
        curve_io::thumbnail_rgb16(src, PREVIEW_EDGE)
    };
    let mut img = Image3::from_rgb16(th.w, th.h, &th.data);
    Pipeline::new()
        .push(Box::new(Linearize {
            gamma_in: opts.gamma_in,
        }))
        .execute(&mut img);
    Some(curve_core::analyze(&img, opts))
}

fn cached_film_analysis(
    cache: &AnalysisCache,
    src: &Rgb16,
    opts: &ConvertOptions,
) -> Option<FilmAnalysis> {
    if opts.color_model != ColorModel::Negative {
        return None;
    }
    let key: AnalysisKey = (
        src as *const Rgb16 as usize,
        opts.gamma_in.to_bits(),
        opts.detect_border,
        opts.white_q.to_bits(),
        opts.black_q.to_bits(),
        opts.renders_print(),
    );
    if let Ok(guard) = cache.lock() {
        if let Some((k, a)) = guard.as_ref() {
            if *k == key {
                return a.clone();
            }
        }
    }
    let a = film_analysis(src, opts);
    if let Ok(mut guard) = cache.lock() {
        *guard = Some((key, a.clone()));
    }
    a
}

/// Computed preview: RGBA pixels of the negative and the positive, histogram of the positive.
struct Rendered {
    w: usize,
    h: usize,
    neg: Vec<u8>,
    pos: Vec<u8>,
    hist: Box<[[f32; HIST_BINS]; 3]>,
}

/// Longest side of the cached preview source (see `CurveApp::preview_source`).
const SOURCE_EDGE: u32 = 3000;

/// Kept area of the full image (crop applied) reduced to `edge`.
fn cropped_thumbnail(full: &Rgb16, crop: Option<egui::Rect>, edge: u32) -> Rgb16 {
    // crop BEFORE thumbnail AND analysis: the analyzed image is the kept area
    match crop {
        Some(c) => {
            let cr = curve_io::CropNorm {
                x0: c.min.x,
                y0: c.min.y,
                x1: c.max.x,
                y1: c.max.y,
            };
            curve_io::thumbnail_rgb16(&curve_io::crop_rgb16(full, cr), edge)
        }
        None => curve_io::thumbnail_rgb16(full, edge),
    }
}

/// Computes the preview at size `edge` (longest side, in pixels) from `src`, the kept
/// area already cropped (the crop in `job` only places the dust spots).
fn render_preview(src: &Rgb16, job: &RenderJob, edge: u32) -> Rendered {
    let th = if src.w.max(src.h) <= edge {
        src.clone()
    } else {
        curve_io::thumbnail_rgb16(src, edge)
    };
    let (w, h) = (th.w as usize, th.h as usize);
    let n = w * h;

    // negative: original values, raw display
    let mut neg = Vec::with_capacity(4 * n);
    for c in th.data.chunks_exact(3) {
        neg.extend_from_slice(&[(c[0] >> 8) as u8, (c[1] >> 8) as u8, (c[2] >> 8) as u8, 255]);
    }

    let mut img = Image3::from_rgb16(th.w, th.h, &th.data);
    if job.positive {
        // positive image (generated JPG): dust spots then retouching, no reconversion
        if !job.spots.is_empty() {
            heal_spots(&mut img, &map_spots(&job.spots, job.crop));
        }
        Pipeline::new()
            .push(Box::new(RetouchApply {
                settings: job.retouch.clone(),
            }))
            .execute(&mut img);
    } else {
        let opts = job.opts;
        let analysis = cached_film_analysis(&job.analysis, src, &opts);
        let mut pipeline = Pipeline::new()
            .push(Box::new(Linearize {
                gamma_in: opts.gamma_in,
            }))
            .push(Box::new(ConvertNegative { opts, analysis }))
            .push(Box::new(HueLookStage { look: job.look }));
        // print rendering: the paper carries the tone
        if !opts.renders_print() {
            pipeline = pipeline
                .push(Box::new(ToneCurveApply {
                    luts: compose_luts(job.film, job.tone),
                }))
                .push(Box::new(AutoTone));
        }
        pipeline.push(Box::new(EncodeOutput)).execute(&mut img);
    }
    let u16 = img.to_rgb16();
    let mut hist = Box::new([[0f32; HIST_BINS]; 3]);
    let mut pos = Vec::with_capacity(4 * n);
    for px in u16.chunks_exact(3) {
        for c in 0..3 {
            hist[c][(px[c] >> 9) as usize] += 1.0;
        }
        pos.extend_from_slice(&[
            (px[0] >> 8) as u8,
            (px[1] >> 8) as u8,
            (px[2] >> 8) as u8,
            255,
        ]);
    }
    Rendered {
        w,
        h,
        neg,
        pos,
        hist,
    }
}

/// Active tab of the right-hand panel.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Tab {
    Conversion,
    Retouch,
}

/// Center view: positive, negative, or both side by side.
#[derive(Debug, Clone, Copy, PartialEq)]
enum View {
    Positive,
    Negative,
    Split,
}

/// All the settings of an image (conversion + retouching).
#[derive(Debug, Clone, PartialEq)]
struct Settings {
    preset_id: &'static str,
    gamma_in: f32,
    color_model: ColorModel,
    wb_mode: WBMode,
    color_sep: f32,
    film_gamma: f32,
    tone: TonePreset,
    film_id: &'static str,
    detect_border: bool,
    inversion: InversionMode,
    auto_tone: bool,
    white_q: f32,
    black_q: f32,
    look: HueLook,
    retouch: Retouch,
    /// Name of the preset chosen in the Retouch tab (None = none).
    preset: Option<String>,
    /// Print rendering: paper, its name (built-in id or file name), the
    /// printer's corrections and the automatic filtration switch.
    paper: PaperModel,
    paper_name: String,
    print: PrintSettings,
    print_auto: bool,
    print_saturation: f32,
    /// Roll reference shared by the frames printed together (None: the
    /// frame is filtered on its own midtones).
    print_reference: Option<PrintMeasure>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            preset_id: "generic",
            gamma_in: 1.0,
            color_model: ColorModel::Negative,
            wb_mode: WBMode::None,
            color_sep: 1.1,
            film_gamma: 0.6,
            tone: TonePreset::Print,
            film_id: "generic",
            detect_border: true,
            inversion: InversionMode::Print,
            auto_tone: true,
            white_q: 0.99,
            black_q: 0.002,
            look: HueLook::default(),
            retouch: Retouch::default(),
            preset: None,
            paper: curve_core::paper(curve_core::DEFAULT_PAPER_ID)
                .unwrap_or(&curve_core::papers()[0])
                .model,
            paper_name: curve_core::paper(curve_core::DEFAULT_PAPER_ID)
                .unwrap_or(&curve_core::papers()[0])
                .id
                .to_string(),
            print: PrintSettings::default(),
            print_auto: true,
            print_saturation: 1.0,
            print_reference: None,
        }
    }
}

/// An image opened in the session (filmstrip entry).
struct Doc {
    path: PathBuf,
    full: Arc<Rgb16>,
    crop: Option<egui::Rect>,
    /// Frame suggested at import (not applied until the user confirms).
    suggestion: Option<egui::Rect>,
    /// For a positive image (generated JPG): the negative it comes from.
    origin: Option<PathBuf>,
    /// Healed spots (dust), in whole-image coordinates.
    spots: Vec<Spot>,
    settings: Settings,
    thumb: egui::TextureHandle,
}

const HIST_BINS: usize = 128;

/// Imported retouching preset (.xmp or .lrtemplate file).
#[derive(Debug, Clone)]
struct UserPreset {
    name: String,
    path: PathBuf,
    retouch: Retouch,
    ignored: Vec<&'static str>,
}

/// Saved conversion preset (`conv_preset` text file).
#[derive(Debug, Clone)]
struct ConvPreset {
    name: String,
    path: PathBuf,
    text: String,
    /// Settings body once applied to the defaults: equal to the current
    /// image's body when the image uses this preset unchanged.
    body: String,
}

/// Which kind of preset the save dialog writes.
#[derive(Debug, Clone, Copy, PartialEq)]
enum PresetKind {
    Conversion,
    Retouch,
}

/// Geometric transform of the source image.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Transform {
    RotateLeft,
    RotateRight,
    Mirror,
}

impl Transform {
    /// Normalized point (0..1) from the old orientation -> new orientation.
    fn map_point(self, p: egui::Pos2) -> egui::Pos2 {
        match self {
            Transform::RotateRight => egui::pos2(1.0 - p.y, p.x),
            Transform::RotateLeft => egui::pos2(p.y, 1.0 - p.x),
            Transform::Mirror => egui::pos2(1.0 - p.x, p.y),
        }
    }

    fn map_rect(self, r: egui::Rect) -> egui::Rect {
        egui::Rect::from_two_pos(self.map_point(r.min), self.map_point(r.max))
    }
}

enum JobResult {
    Loaded {
        path: PathBuf,
        full: Rgb16,
        load_secs: f32,
    },
    /// High-resolution preview computed in the background (None: the computation failed).
    HiRes {
        gen: u64,
        edge: u32,
        rendered: Option<Rendered>,
    },
    /// Standard preview computed off the UI thread, with the source it was made from.
    Preview {
        src: Arc<Rgb16>,
        rendered: Option<Rendered>,
    },
    /// JPG generated from a negative: to be opened as a positive image.
    Generated {
        path: PathBuf,
        origin: PathBuf,
    },
    Analyzed {
        text: String,
    },
    Msg {
        ok: bool,
        text: String,
    },
}

struct CurveApp {
    tx: Sender<JobResult>,
    rx: Receiver<JobResult>,
    full: Option<Arc<Rgb16>>,
    preview_pos: Option<egui::TextureHandle>,
    preview_neg: Option<egui::TextureHandle>,
    view: View,
    preset_id: &'static str,
    last_preset_id: &'static str,
    gamma_in: f32,
    color_model: ColorModel,
    wb_mode: WBMode,
    color_sep: f32,
    film_gamma: f32,
    tone: TonePreset,
    film_id: &'static str, // "none" or an id from FILM_PROFILES
    detect_border: bool,
    inversion: InversionMode,
    auto_tone: bool,
    paper: PaperModel,
    paper_name: String,
    print: PrintSettings,
    print_auto: bool,
    print_saturation: f32,
    print_reference: Option<PrintMeasure>,
    analysis_info: String,
    crop_mode: bool,
    crop: Option<egui::Rect>,        // normalized 0..1 over the full image
    crop_before: Option<egui::Rect>, // crop in effect before entering Crop mode
    drag_start: Option<egui::Pos2>,
    white_q: f32,
    black_q: f32,
    busy: bool,
    status: String,
    dirty: bool,
    retouch: Retouch,
    tab: Tab,
    presets: Vec<UserPreset>,
    preset_notice: String,
    conv_presets: Vec<ConvPreset>,
    /// Open "save as preset" dialog: kind and the name being typed.
    save_dialog: Option<(PresetKind, String)>,
    curve_channel: usize,
    hsl_band: usize,
    look: HueLook,
    docs: Vec<Doc>,
    current: usize,
    queue: VecDeque<PathBuf>,
    clipboard: Option<Settings>,
    hist: Option<Box<[[f32; HIST_BINS]; 3]>>,
    thumb_dirty: bool,
    preset_sel: Option<String>,
    show_presets: bool,
    suggestion: Option<egui::Rect>,
    /// JPG being opened after generation: (file, original negative).
    pending_positive: Option<(PathBuf, PathBuf)>,
    crop_drag: Option<CropDrag>,
    /// The frame being edited comes from automatic detection.
    crop_suggested: bool,
    /// Healing brush: healed spots of the current image, active mode, brush size (screen px).
    spots: Vec<Spot>,
    spot_mode: bool,
    brush: f32,
    zoom: f32,
    pan: egui::Vec2,
    spot_base: Option<Image3>,
    spot_img: Option<Image3>,
    spot_tex: Option<egui::TextureHandle>,
    spot_dirty: bool,
    /// Number of the current preview: changes on every recomputation.
    render_gen: u64,
    /// Cache of `preview_source`: (full image, crop, reduced kept area).
    preview_src: Option<(Arc<Rgb16>, Option<egui::Rect>, Arc<Rgb16>)>,
    analysis_cache: AnalysisCache,
    /// A standard preview is being computed.
    preview_busy: bool,
    /// High-resolution preview (generation, size, negative, positive), valid for `render_gen`.
    hires: Option<(u64, u32, egui::TextureHandle, egui::TextureHandle)>,
    hires_busy: bool,
    /// Last preview or zoom change: the high resolution waits for things to settle.
    last_change: std::time::Instant,
    /// Longest side of the image on screen, in real pixels.
    disp_px: f32,
}

impl CurveApp {
    fn new() -> Self {
        let (tx, rx) = channel();
        CurveApp {
            tx,
            rx,
            full: None,
            preview_pos: None,
            preview_neg: None,
            view: View::Positive,
            preset_id: "generic",
            last_preset_id: "generic",
            gamma_in: 1.0,
            color_model: ColorModel::Negative,
            wb_mode: WBMode::None,
            tone: TonePreset::Print,
            film_id: "generic",
            detect_border: true,
            inversion: InversionMode::Print,
            auto_tone: true,
            paper: curve_core::paper(curve_core::DEFAULT_PAPER_ID)
                .unwrap_or(&curve_core::papers()[0])
                .model,
            paper_name: curve_core::paper(curve_core::DEFAULT_PAPER_ID)
                .unwrap_or(&curve_core::papers()[0])
                .id
                .to_string(),
            print: PrintSettings::default(),
            print_auto: true,
            print_saturation: 1.0,
            print_reference: None,
            analysis_info: String::new(),
            crop_mode: false,
            crop: None,
            crop_before: None,
            drag_start: None,
            color_sep: 1.1,
            film_gamma: 0.6,
            white_q: 0.99,
            black_q: 0.002,
            busy: false,
            status: "No file open.".to_string(),
            dirty: false,
            retouch: Retouch::default(),
            tab: Tab::Conversion,
            presets: Vec::new(),
            preset_notice: String::new(),
            conv_presets: Vec::new(),
            save_dialog: None,
            curve_channel: 0,
            hsl_band: 0,
            look: HueLook::default(),
            docs: Vec::new(),
            current: 0,
            queue: VecDeque::new(),
            clipboard: None,
            hist: None,
            thumb_dirty: false,
            preset_sel: None,
            show_presets: false,
            suggestion: None,
            pending_positive: None,
            crop_drag: None,
            crop_suggested: false,
            spots: Vec::new(),
            spot_mode: false,
            brush: 12.0,
            zoom: 1.0,
            pan: egui::Vec2::ZERO,
            spot_base: None,
            spot_img: None,
            spot_tex: None,
            spot_dirty: false,
            render_gen: 0,
            preview_src: None,
            analysis_cache: Arc::new(std::sync::Mutex::new(None)),
            preview_busy: false,
            hires: None,
            hires_busy: false,
            last_change: std::time::Instant::now(),
            disp_px: 0.0,
        }
    }

    fn is_positive(&self) -> bool {
        self.docs
            .get(self.current)
            .map_or(false, |d| d.origin.is_some())
    }

    fn film(&self) -> Option<&'static FilmProfile> {
        match self.film_id {
            "none" => None,
            id => film_profile(id),
        }
    }

    fn params(&self) -> ConvertOptions {
        ConvertOptions {
            gamma_in: self.gamma_in,
            color_model: self.color_model,
            wb: self.wb_mode,
            white_q: self.white_q,
            black_q: self.black_q,
            detect_border: self.detect_border,
            inversion: self.inversion,
            auto_tone: self.auto_tone,
            color_separation: self.color_sep,
            film_gamma: self.film_gamma,
            paper: self.paper,
            print: self.print,
            print_auto: self.print_auto,
            print_saturation: self.print_saturation,
            print_reference: self.print_reference,
            ..Default::default()
        }
    }

    fn render_job(&self) -> RenderJob {
        RenderJob {
            positive: self.is_positive(),
            opts: self.params(),
            film: self.film(),
            tone: self.tone,
            look: self.look,
            retouch: self.retouch.clone(),
            spots: self.spots.clone(),
            // while drawing the crop, the ENTIRE image is shown so it can be drawn
            crop: self.crop.filter(|_| !self.crop_mode),
            analysis: self.analysis_cache.clone(),
        }
    }

    /// Textures to display: the high resolution if it matches the current preview.
    fn display_textures(&self) -> (Option<egui::TextureHandle>, Option<egui::TextureHandle>) {
        match &self.hires {
            Some((gen, _, neg, pos)) if *gen == self.render_gen => {
                (Some(neg.clone()), Some(pos.clone()))
            }
            _ => (self.preview_neg.clone(), self.preview_pos.clone()),
        }
    }

    /// Useful resolution for the current display.
    fn wanted_edge(&self) -> u32 {
        if self.disp_px <= 1000.0 {
            PREVIEW_EDGE
        } else if self.disp_px <= 2200.0 {
            1800
        } else {
            3000
        }
    }

    /// Starts, off the UI thread, a finer preview when the image is zoomed in.
    /// It is only requested once the zoom and settings have settled.
    fn maybe_request_hires(&mut self, ctx: &egui::Context) {
        if self.spot_mode || self.dirty || self.preview_busy || self.hires_busy {
            return;
        }
        let Some(full) = self.full.clone() else {
            return;
        };
        let want = self.wanted_edge();
        let have = match &self.hires {
            Some((gen, edge, _, _)) if *gen == self.render_gen => *edge,
            _ => PREVIEW_EDGE,
        };
        if want <= have {
            return;
        }
        if self.last_change.elapsed() < Duration::from_millis(250) {
            ctx.request_repaint_after(Duration::from_millis(100));
            return;
        }
        self.hires_busy = true;
        let src = if want <= SOURCE_EDGE {
            self.preview_source()
        } else {
            None
        };
        let (job, gen, tx, ctx) = (
            self.render_job(),
            self.render_gen,
            self.tx.clone(),
            ctx.clone(),
        );
        std::thread::spawn(move || {
            let rendered = std::panic::catch_unwind(|| match src {
                Some(src) => render_preview(&src, &job, want),
                None => render_preview(&cropped_thumbnail(&full, job.crop, want), &job, want),
            })
            .ok();
            let _ = tx.send(JobResult::HiRes {
                gen,
                edge: want,
                rendered,
            });
            ctx.request_repaint();
        });
    }

    fn enter_crop(&mut self) {
        self.crop_before = self.crop;
        self.crop_mode = true;
        if self.view == View::Split {
            self.view = View::Positive;
        }
        self.drag_start = None;
        self.dirty = true; // whole image while drawing
    }

    /// Keeps the drawn frame (or the previous crop if nothing was drawn).
    fn apply_crop(&mut self) {
        self.crop_suggested = false;
        if matches!(self.crop, Some(r) if r.width() < 0.015 || r.height() < 0.015) {
            self.crop = self.crop_before;
        }
        self.crop_mode = false;
        self.drag_start = None;
        self.analysis_info.clear();
        self.dirty = true;
    }

    /// Goes back to the crop from before the drawing.
    fn cancel_crop(&mut self) {
        self.crop_suggested = false;
        self.crop = self.crop_before;
        self.crop_mode = false;
        self.drag_start = None;
        self.dirty = true;
    }

    // ---------------------------------------------------------------------
    // Healing brush
    // ---------------------------------------------------------------------

    /// Resets the brush display state (without touching the spots).
    fn reset_spot_view(&mut self) {
        self.spot_mode = false;
        self.spot_base = None;
        self.spot_img = None;
        self.spot_tex = None;
        self.spot_dirty = false;
    }

    fn enter_spot_mode(&mut self) {
        self.reset_spot_view();
        self.zoom = 1.0;
        self.pan = egui::Vec2::ZERO;
        self.spot_mode = true;
        if self.view != View::Positive {
            self.view = View::Positive;
        }
    }

    fn exit_spot_mode(&mut self) {
        self.reset_spot_view();
        self.zoom = 1.0;
        self.pan = egui::Vec2::ZERO;
        self.dirty = true; // the normal preview resumes, with the healed spots
    }

    /// Recomputes the healed image from the base: after a removal or a clear.
    fn rebuild_spot_image(&mut self) {
        if let Some(base) = &self.spot_base {
            let mut im = base.clone();
            heal_spots(&mut im, &self.spots);
            self.spot_img = Some(im);
            self.spot_dirty = true;
        }
    }

    fn undo_spot(&mut self) {
        if self.spots.pop().is_some() {
            self.rebuild_spot_image();
        }
    }

    fn clear_spots(&mut self) {
        if !self.spots.is_empty() {
            self.spots.clear();
            self.rebuild_spot_image();
        }
    }

    /// Prepares the enlarged image and its texture as needed.
    fn ensure_spot_view(&mut self, ctx: &egui::Context) {
        if self.spot_base.is_none() {
            let Some(full) = self.full.clone() else {
                return;
            };
            let th = curve_io::thumbnail_rgb16(&full, SPOT_EDGE);
            self.spot_base = Some(Image3::from_rgb16(th.w, th.h, &th.data));
            self.rebuild_spot_image();
        }
        if self.spot_dirty {
            self.spot_dirty = false;
            let Some(im) = &self.spot_img else { return };
            let (w, h) = (im.w as usize, im.h as usize);
            let n = w * h;
            let mut rgba = Vec::with_capacity(4 * n);
            for i in 0..n {
                rgba.push((im.data[i].clamp(0.0, 1.0) * 255.0) as u8);
                rgba.push((im.data[n + i].clamp(0.0, 1.0) * 255.0) as u8);
                rgba.push((im.data[2 * n + i].clamp(0.0, 1.0) * 255.0) as u8);
                rgba.push(255u8);
            }
            let ci = egui::ColorImage::from_rgba_unmultiplied([w, h], &rgba);
            match &mut self.spot_tex {
                Some(t) => t.set(ci, egui::TextureOptions::LINEAR),
                None => {
                    self.spot_tex =
                        Some(ctx.load_texture("curve-spots", ci, egui::TextureOptions::LINEAR))
                }
            }
        }
    }

    /// Zoom (wheel, around the pointer) and panning of the image. Returns the rectangle
    /// of the image on screen. `pan_primary`: dragging with the primary button pans the image
    /// (otherwise, middle button only, so as not to get in the way of drawing the crop).
    fn view_transform(
        &mut self,
        ctx: &egui::Context,
        resp: &egui::Response,
        fit: egui::Rect,
        pan_primary: bool,
    ) -> egui::Rect {
        let scroll = ctx.input(|i| i.smooth_scroll_delta.y);
        if scroll != 0.0 && resp.hovered() {
            if let Some(p) = ctx.pointer_hover_pos() {
                let old = self.zoom;
                self.zoom = (old * (1.0 + scroll * 0.0015)).clamp(1.0, 12.0);
                self.last_change = std::time::Instant::now();
                let k = self.zoom / old;
                let center = fit.center() + self.pan;
                self.pan = (p - (p - center) * k) - fit.center();
            }
        }
        let button = if pan_primary {
            egui::PointerButton::Primary
        } else {
            egui::PointerButton::Middle
        };
        if resp.dragged_by(button) {
            self.pan += resp.drag_delta();
        }
        if pan_primary && resp.double_clicked() {
            self.zoom = 1.0;
        }
        if self.zoom <= 1.001 {
            self.zoom = 1.0;
            self.pan = egui::Vec2::ZERO;
        }
        let rect = egui::Rect::from_center_size(fit.center() + self.pan, fit.size() * self.zoom);
        self.disp_px = rect.size().max_elem() * ctx.pixels_per_point();
        rect
    }

    /// Central area in brush mode: zoom (wheel), pan (drag), click to heal.
    fn spot_canvas(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, area: egui::Rect) {
        self.ensure_spot_view(ctx);
        let Some(tex) = self.spot_tex.clone() else {
            return;
        };
        let fit = fit_rect(area, tex.size_vec2(), 28.0);
        let resp = ui.allocate_rect(area, egui::Sense::click_and_drag());
        let rect = self.view_transform(ctx, &resp, fit, true);
        let painter = ui.painter_at(area);
        painter.rect_filled(area, 0.0, CANVAS);
        painter.image(
            tex.id(),
            rect,
            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            egui::Color32::WHITE,
        );

        // click: new fix; right-click: remove the nearest one
        let to_norm = |p: egui::Pos2| {
            egui::pos2(
                (p.x - rect.left()) / rect.width(),
                (p.y - rect.top()) / rect.height(),
            )
        };
        if resp.clicked() {
            if let Some(pos) = resp.interact_pointer_pos() {
                let n = to_norm(pos);
                if (0.0..=1.0).contains(&n.x) && (0.0..=1.0).contains(&n.y) {
                    let spot = Spot {
                        x: n.x,
                        y: n.y,
                        r: self.brush / rect.width(),
                    };
                    self.spots.push(spot);
                    if let Some(im) = self.spot_img.as_mut() {
                        heal_spots(im, &[spot]);
                    }
                    self.spot_dirty = true;
                }
            }
        }
        if resp.secondary_clicked() {
            if let Some(pos) = resp.interact_pointer_pos() {
                let hit = self
                    .spots
                    .iter()
                    .enumerate()
                    .map(|(i, s)| {
                        let c = egui::pos2(
                            rect.left() + s.x * rect.width(),
                            rect.top() + s.y * rect.height(),
                        );
                        (i, (c - pos).length() - s.r * rect.width())
                    })
                    .filter(|(_, d)| *d < 8.0)
                    .min_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
                if let Some((i, _)) = hit {
                    self.spots.remove(i);
                    self.rebuild_spot_image();
                }
            }
        }

        // spots already healed, and the brush under the pointer
        for s in &self.spots {
            let c = egui::pos2(
                rect.left() + s.x * rect.width(),
                rect.top() + s.y * rect.height(),
            );
            if area.contains(c) {
                painter.circle_stroke(
                    c,
                    (s.r * rect.width()).max(3.0),
                    egui::Stroke::new(1.0, egui::Color32::from_white_alpha(120)),
                );
            }
        }
        if let Some(h) = ctx.pointer_hover_pos().filter(|p| area.contains(*p)) {
            ctx.set_cursor_icon(egui::CursorIcon::Crosshair);
            painter.circle_stroke(h, self.brush, egui::Stroke::new(1.5, egui::Color32::WHITE));
        }
        chip(
            &painter,
            area.left_bottom() + egui::vec2(12.0, -12.0),
            &tf(
                "Healing brush · zoom ×{0} · {1} spot(s)",
                &[format!("{:.1}", self.zoom), self.spots.len().to_string()],
            ),
            egui::Align2::LEFT_BOTTOM,
        );
    }

    /// Accepts the frame suggested at import.
    fn apply_suggestion(&mut self) {
        if let Some(r) = self.suggestion.take() {
            self.crop = Some(r);
            self.crop_before = None;
            self.analysis_info.clear();
            self.dirty = true;
            self.status =
                t("Suggested crop applied. You can still change it with Crop.").to_string();
        }
    }

    /// Opens the suggestion in the frame editor to adjust it.
    fn adjust_suggestion(&mut self) {
        if let Some(r) = self.suggestion.take() {
            self.enter_crop(); // crop_before = None: Cancel drops the suggestion
            self.crop = Some(r);
        }
    }

    /// Dismisses the suggestion: the image keeps its full frame.
    fn ignore_suggestion(&mut self) {
        self.suggestion = None;
    }

    /// Removes the crop: the analysis covers the whole image again.
    fn clear_crop(&mut self) {
        self.crop_suggested = false;
        self.crop = None;
        self.crop_before = None;
        self.analysis_info.clear();
        self.dirty = true;
    }

    /// Applies a geometric transform to the source image. The
    /// crop is converted to the new orientation.
    fn transform_full(&mut self, t: Transform) {
        if let Some(full) = &self.full {
            self.full = Some(Arc::new(match t {
                Transform::RotateLeft => curve_io::rotate_rgb16(full, 3),
                Transform::RotateRight => curve_io::rotate_rgb16(full, 1),
                Transform::Mirror => curve_io::flip_horizontal_rgb16(full),
            }));
            // the crop follows the image: same pixels, new coordinates
            self.crop = self.crop.map(|c| t.map_rect(c));
            self.crop_before = self.crop_before.map(|c| t.map_rect(c));
            self.suggestion = self.suggestion.map(|c| t.map_rect(c));
            self.drag_start = None;
            self.analysis_info.clear();
            self.dirty = true;
            self.thumb_dirty = true;
        }
    }

    /// Immediate preview at base size: it stays fast whatever the zoom.
    /// Kept area reduced to `SOURCE_EDGE`, rebuilt only when the image or the crop
    /// changes: moving a slider no longer re-reads the 24 Mpx image.
    fn preview_source(&mut self) -> Option<Arc<Rgb16>> {
        let full = self.full.clone()?;
        // while drawing the crop, the ENTIRE image is shown so it can be drawn
        let crop = self.crop.filter(|_| !self.crop_mode);
        if let Some((f, c, src)) = &self.preview_src {
            if Arc::ptr_eq(f, &full) && *c == crop {
                return Some(src.clone());
            }
        }
        let src = Arc::new(cropped_thumbnail(&full, crop, SOURCE_EDGE));
        self.preview_src = Some((full, crop, src.clone()));
        // a new source may reuse the address of the old one: forget its analysis
        if let Ok(mut guard) = self.analysis_cache.lock() {
            *guard = None;
        }
        Some(src)
    }

    /// Starts the preview render on a worker thread: at most one at a time. Settings
    /// changed meanwhile leave `dirty` set, and the next render starts when this one lands.
    fn request_preview(&mut self, ctx: &egui::Context) {
        if self.preview_busy {
            return;
        }
        let Some(src) = self.preview_source() else {
            return;
        };
        self.dirty = false;
        self.preview_busy = true;
        let (job, tx, ctx) = (self.render_job(), self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            // the preview must never kill the application: isolated panic
            let rendered =
                std::panic::catch_unwind(|| render_preview(&src, &job, PREVIEW_EDGE)).ok();
            let _ = tx.send(JobResult::Preview { src, rendered });
            ctx.request_repaint();
        });
    }

    fn show_preview(&mut self, ctx: &egui::Context, r: Rendered) {
        self.preview_neg = Some(ctx.load_texture(
            "curve-negative",
            egui::ColorImage::from_rgba_unmultiplied([r.w, r.h], &r.neg),
            egui::TextureOptions::default(),
        ));
        self.preview_pos = Some(ctx.load_texture(
            "curve-positive",
            egui::ColorImage::from_rgba_unmultiplied([r.w, r.h], &r.pos),
            egui::TextureOptions::default(),
        ));
        self.hist = Some(r.hist);
        // the old high resolution no longer matches the settings
        self.render_gen += 1;
        self.hires = None;
        self.last_change = std::time::Instant::now();
        if let Ok(info) = LAST_ANALYSIS.lock() {
            self.analysis_info = info.clone();
        }
    }

    fn open_dialog(&mut self) {
        // Explicit extensions: a "*" filter is not a wildcard for the macOS
        // panel, which then greys out some formats (DNG among them).
        let mut exts: Vec<&str> = vec!["tif", "tiff", "jpg", "jpeg", "png"];
        exts.extend(curve_io::raw::RAW_EXTENSIONS);
        if let Some(paths) = rfd::FileDialog::new()
            .add_filter(t("Scans (TIFF, JPEG, RAW)"), &exts)
            .pick_files()
        {
            for path in paths {
                self.open_path(path);
            }
        }
    }

    /// Adds a scan to the open queue (dialog or drag-and-drop).
    fn open_path(&mut self, path: PathBuf) {
        self.queue.push_back(path);
        self.start_next();
    }

    /// Starts loading the next file in the queue, if nothing is running.
    fn start_next(&mut self) {
        if !self.busy {
            if let Some(path) = self.queue.pop_front() {
                self.start_load(path);
            }
        }
    }

    /// Loads a scan in a background thread.
    fn start_load(&mut self, path: PathBuf) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.status = t("Loading…").to_string();
        curve_io::log(&format!("open: {}", path.display()));
        let tx = self.tx.clone();
        let is_raw = std::path::Path::new(&path)
            .extension()
            .and_then(|e| e.to_str())
            .map(curve_io::raw::is_raw_extension)
            .unwrap_or(false);
        std::thread::spawn(move || {
            let t0 = std::time::Instant::now();
            let result = if is_raw {
                // isolated RAW decoding: a subprocess can neither block nor kill the GUI
                std::panic::catch_unwind(|| decode_raw_via_subprocess(&path))
            } else {
                // TIFF/JPEG in-process; anything else (e.g. a RAW renamed .tif) goes to the
                // isolated decoder rather than the in-process RAW fallback
                std::panic::catch_unwind(|| {
                    curve_io::load_standard(&path).or_else(|e| {
                        decode_raw_via_subprocess(&path)
                            .map_err(|rl| format!("unsupported format ({e}), tried RAW: {rl}"))
                    })
                })
            };
            let load_secs = t0.elapsed().as_secs_f32();
            curve_io::log(&format!(
                "load done ({load_secs:.1}s): {}",
                match &result {
                    Ok(Ok(f)) => format!("OK {}x{}", f.w, f.h),
                    Ok(Err(e)) => format!("error: {e}"),
                    Err(_) => "PANIC".into(),
                }
            ));
            let outcome = match result {
                Ok(Ok(full)) => Ok(full),
                Ok(Err(e)) => Err(tf(
                    "Loading ({0}s): {1}",
                    &[format!("{load_secs:.1}"), e.to_string()],
                )),
                Err(_) => Err(tf(
                    "Decoder crashed ({0}s): unknown error",
                    &[format!("{load_secs:.1}")],
                )),
            };
            match outcome {
                Ok(full) => {
                    let _ = tx.send(JobResult::Loaded {
                        path: path.clone(),
                        full,
                        load_secs,
                    });
                }
                Err(text) => {
                    let _ = tx.send(JobResult::Msg { ok: false, text });
                }
            }
        });
    }

    /// Generates a JPG from the converted negative; it then opens in Retouch.
    fn generate_jpg(&mut self) {
        if self.busy || self.full.is_none() || self.is_positive() {
            return;
        }
        let Some(doc) = self.docs.get(self.current) else {
            return;
        };
        let origin = doc.path.clone();
        let stem = origin
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "image".into());
        // the JPG stays in the app's temp folder, cleaned at every startup
        let dir = generated_dir();
        let _ = std::fs::create_dir_all(&dir);
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let path = dir.join(format!("{stem}-{stamp}.jpg"));
        let opts = self.params();
        let film = self.film();
        let tone = self.tone;
        let look = self.look;
        let full = self.full.clone().expect("full is present (guard above)");
        let crop = self.crop.map(|c| curve_io::CropNorm {
            x0: c.min.x,
            y0: c.min.y,
            x1: c.max.x,
            y1: c.max.y,
        });
        self.busy = true;
        self.status = t("Preparing the image for retouching…").to_string();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let result = std::panic::catch_unwind(|| {
                export_sync(
                    &full,
                    crop,
                    opts,
                    film,
                    tone,
                    look,
                    &Retouch::default(),
                    &path,
                )
            })
            .unwrap_or_else(|_| Err(t("crashed while preparing the image").into()));
            curve_io::log(&format!("jpg: {:?}", result.as_ref().map(|_| "OK")));
            let _ = tx.send(match result {
                Ok(()) => JobResult::Generated { path, origin },
                Err(e) => JobResult::Msg {
                    ok: false,
                    text: tf("Preparing the image: {0}", &[e.to_string()]),
                },
            });
        });
    }

    fn export_dialog(&mut self) {
        if self.busy || self.full.is_none() {
            return;
        }
        let positive = self.is_positive();
        let mut dialog = rfd::FileDialog::new();
        dialog = if positive {
            dialog
                .set_file_name("retouched.jpg")
                .add_filter("JPEG", &["jpg", "jpeg"])
                .add_filter("TIFF", &["tif", "tiff"])
        } else {
            dialog
                .set_file_name("positive.tif")
                .add_filter("TIFF", &["tif", "tiff"])
        };
        if let Some(path) = dialog.save_file() {
            let opts = self.params();
            let film = self.film();
            let tone = self.tone;
            let look = self.look;
            let retouch = self.retouch.clone();
            let spots = self.spots.clone();
            let full = self.full.clone().expect("full is present (guard above)");
            let crop = self.crop.map(|c| curve_io::CropNorm {
                x0: c.min.x,
                y0: c.min.y,
                x1: c.max.x,
                y1: c.max.y,
            });
            self.busy = true;
            self.status = t("Exporting at full size…").to_string();
            let tx = self.tx.clone();
            std::thread::spawn(move || {
                let result = std::panic::catch_unwind(|| {
                    if positive {
                        export_positive(&full, crop, &spots, &retouch, &path)
                    } else {
                        export_sync(
                            &full,
                            crop,
                            opts,
                            film,
                            tone,
                            look,
                            &Retouch::default(),
                            &path,
                        )
                    }
                })
                .unwrap_or_else(|_| Err(t("crashed during export").into()));
                curve_io::log(&format!("export: {:?}", result.as_ref().map(|_| "OK")));
                let _ = tx.send(JobResult::Msg {
                    ok: result.is_ok(),
                    text: match result {
                        Ok(()) => tf("Export done: {0}", &[path.display().to_string()]),
                        Err(e) => tf("Export: {0}", &[e.to_string()]),
                    },
                });
            });
        }
    }

    fn analyze_full(&mut self) {
        if self.busy || self.full.is_none() {
            return;
        }
        let opts = self.params();
        let full = self.full.clone().expect("full is present (guard above)");
        let crop = self.crop.map(|c| curve_io::CropNorm {
            x0: c.min.x,
            y0: c.min.y,
            x1: c.max.x,
            y1: c.max.y,
        });
        self.busy = true;
        self.status = t("Full-resolution analysis running…").to_string();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let t0 = std::time::Instant::now();
            let result = std::panic::catch_unwind(|| {
                let src = match crop {
                    Some(c) => curve_io::crop_rgb16(&full, c),
                    None => (*full).clone(),
                };
                let img = Image3::from_rgb16(src.w, src.h, &src.data);
                let a = curve_core::analyze(&img, &opts);
                (
                    a.d_min.map(|v| format!("{v:.2}")).join("/"),
                    a.d_max.map(|v| format!("{v:.2}")).join("/"),
                    src.w,
                    src.h,
                )
            });
            let secs = t0.elapsed().as_secs_f32();
            match result {
                Ok((dmin, dmax, w, h)) => {
                    let _ = tx.send(JobResult::Analyzed {
                        text: tf(
                            "Analysis {0}×{1} — dmin=[{2}] dmax=[{3}]",
                            &[
                                w.to_string(),
                                h.to_string(),
                                dmin.to_string(),
                                dmax.to_string(),
                            ],
                        ),
                    });
                }
                Err(_) => {
                    let _ = tx.send(JobResult::Msg {
                        ok: false,
                        text: tf("Analysis: crash ({0}s)", &[format!("{secs:.1}")]),
                    });
                }
            }
        });
    }

    // ---------------------------------------------------------------------
    // Interface
    // ---------------------------------------------------------------------

    // ---------------------------------------------------------------------
    // Session: per-image settings, filmstrip
    // ---------------------------------------------------------------------

    fn settings(&self) -> Settings {
        Settings {
            preset_id: self.preset_id,
            gamma_in: self.gamma_in,
            color_model: self.color_model,
            wb_mode: self.wb_mode,
            color_sep: self.color_sep,
            film_gamma: self.film_gamma,
            tone: self.tone,
            film_id: self.film_id,
            detect_border: self.detect_border,
            inversion: self.inversion,
            auto_tone: self.auto_tone,
            white_q: self.white_q,
            black_q: self.black_q,
            look: self.look,
            retouch: self.retouch.clone(),
            preset: self.preset_sel.clone(),
            paper: self.paper,
            paper_name: self.paper_name.clone(),
            print: self.print,
            print_auto: self.print_auto,
            print_saturation: self.print_saturation,
            print_reference: self.print_reference,
        }
    }

    fn apply_settings(&mut self, s: &Settings) {
        self.preset_id = s.preset_id;
        self.last_preset_id = s.preset_id;
        self.gamma_in = s.gamma_in;
        self.color_model = s.color_model;
        self.wb_mode = s.wb_mode;
        self.color_sep = s.color_sep;
        self.film_gamma = s.film_gamma;
        self.tone = s.tone;
        self.film_id = s.film_id;
        self.detect_border = s.detect_border;
        self.inversion = s.inversion;
        self.auto_tone = s.auto_tone;
        self.white_q = s.white_q;
        self.black_q = s.black_q;
        self.look = s.look;
        self.retouch = s.retouch.clone();
        self.preset_sel = s.preset.clone();
        self.paper = s.paper;
        self.paper_name = s.paper_name.clone();
        self.print = s.print;
        self.print_auto = s.print_auto;
        self.print_saturation = s.print_saturation;
        self.print_reference = s.print_reference;
        self.dirty = true;
    }

    /// Stores the current state (image, crop, settings) in its record.
    fn save_current(&mut self) {
        let settings = self.settings();
        let (crop, full) = (self.crop, self.full.clone());
        if let (Some(full), Some(d)) = (full, self.docs.get_mut(self.current)) {
            d.full = full;
            d.spots = self.spots.clone();
            if self.crop_mode {
                d.crop = self.crop_before;
                d.suggestion = if self.crop_suggested {
                    self.crop
                } else {
                    self.suggestion
                };
            } else {
                d.crop = crop;
                d.suggestion = self.suggestion;
            }
            d.settings = settings;
        }
    }

    fn load_doc_into_view(&mut self, i: usize) {
        let (full, crop, settings, suggestion) = {
            let d = &self.docs[i];
            (d.full.clone(), d.crop, d.settings.clone(), d.suggestion)
        };
        self.current = i;
        self.spots = self.docs[i].spots.clone();
        self.reset_spot_view();
        self.zoom = 1.0;
        self.pan = egui::Vec2::ZERO;
        self.tab = if self.docs[i].origin.is_some() {
            Tab::Retouch
        } else {
            Tab::Conversion
        };
        self.suggestion = suggestion;
        self.full = Some(full);
        self.crop = crop;
        self.crop_before = None;
        self.crop_mode = false;
        self.drag_start = None;
        self.analysis_info.clear();
        self.crop_suggested = false;
        self.apply_settings(&settings);
        if self.crop.is_none() {
            if let Some(sug) = self.suggestion.take() {
                self.docs[i].suggestion = None;
                self.enter_crop();
                self.crop = Some(sug);
                self.crop_suggested = true;
            }
        }
    }

    fn switch_to(&mut self, i: usize) {
        if i >= self.docs.len() || (i == self.current && self.full.is_some()) {
            return;
        }
        self.save_current();
        self.load_doc_into_view(i);
    }

    fn close_doc(&mut self, i: usize) {
        if i >= self.docs.len() {
            return;
        }
        self.docs.remove(i);
        if self.docs.is_empty() {
            self.full = None;
            self.preview_pos = None;
            self.preview_neg = None;
            self.hires = None;
            self.hist = None;
            self.crop = None;
            self.crop_mode = false;
            self.current = 0;
            self.status = t("No file open.").to_string();
        } else if i < self.current {
            self.current -= 1;
        } else if i == self.current {
            let ni = self.current.min(self.docs.len() - 1);
            self.load_doc_into_view(ni);
        }
    }

    /// Index of the positive image generated from negative `i`.
    fn positive_of(&self, i: usize) -> Option<usize> {
        let path = &self.docs.get(i)?.path;
        self.docs
            .iter()
            .position(|d| d.origin.as_ref() == Some(path))
    }

    /// Index of the negative the positive image `i` comes from.
    fn origin_of(&self, i: usize) -> Option<usize> {
        let origin = self.docs.get(i)?.origin.as_ref()?;
        self.docs.iter().position(|d| &d.path == origin)
    }

    /// A click on a tab: switches to the image of the right type.
    fn request_tab(&mut self, wanted: Tab) {
        let cur = self.current;
        match wanted {
            Tab::Retouch => {
                if self.is_positive() {
                    self.tab = Tab::Retouch;
                } else if let Some(i) = self.positive_of(cur) {
                    self.switch_to(i);
                } else {
                    self.tab = Tab::Retouch; // shows the prompt to generate the JPG
                }
            }
            Tab::Conversion => {
                if self.is_positive() {
                    if let Some(i) = self.origin_of(cur) {
                        self.switch_to(i);
                    } else {
                        self.tab = Tab::Conversion;
                    }
                } else {
                    self.tab = Tab::Conversion;
                }
            }
        }
    }

    fn copy_settings(&mut self) {
        self.clipboard = Some(self.settings());
        self.status = t("Settings copied.").to_string();
    }

    fn paste_settings(&mut self) {
        if let Some(s) = self.clipboard.clone() {
            self.apply_settings(&s);
            self.status = t("Settings pasted.").to_string();
        }
    }

    /// Applies the current image's settings to all the others.
    fn sync_settings(&mut self) {
        let positive = self.is_positive();
        let s = self.settings();
        let mut n = 0;
        for (i, d) in self.docs.iter_mut().enumerate() {
            if i != self.current && d.origin.is_some() == positive {
                d.settings = s.clone();
                n += 1;
            }
        }
        self.status = tf("Settings synced to {0} other image(s).", &[n.to_string()]);
    }

    fn reset_all(&mut self) {
        self.apply_settings(&Settings::default());
        self.preset_notice.clear();
    }

    fn import_presets(&mut self, paths: Vec<PathBuf>) {
        let mut notes: Vec<String> = Vec::new();
        let mut ok = 0;
        for path in paths {
            match read_preset_file(&path) {
                Ok(mut p) => {
                    if let (Some(dir), Some(file)) = (presets_dir(), path.file_name()) {
                        let _ = std::fs::create_dir_all(&dir);
                        let dest = unique_preset_path(&dir, file, &path);
                        // never copy a file onto itself (truncation)
                        if dest == path || std::fs::copy(&path, &dest).is_ok() {
                            p.path = dest;
                        }
                    }
                    if !p.ignored.is_empty() {
                        notes.push(tf(
                            "“{0}”: not supported: {1}",
                            &[
                                p.name.clone(),
                                p.ignored
                                    .iter()
                                    .map(|x| t(x))
                                    .collect::<Vec<_>>()
                                    .join(", "),
                            ],
                        ));
                    }
                    for old in self
                        .presets
                        .iter()
                        .filter(|q| q.name == p.name && q.path != p.path)
                    {
                        remove_owned_preset_file(&old.path);
                    }
                    self.presets.retain(|q| q.name != p.name);
                    self.presets.push(p);
                    ok += 1;
                }
                Err(e) => notes.push(format!("⚠ {}: {}", path.display(), t(&e))),
            }
        }
        self.presets
            .sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        self.preset_notice = tf(
            "{0} preset(s) imported. {1}",
            &[ok.to_string(), notes.join(" · ")],
        )
        .trim()
        .to_string();
    }

    // ---------------------------------------------------------------------
    // Interface
    // ---------------------------------------------------------------------

    fn handle_input(&mut self, ctx: &egui::Context) {
        let (open, export, esc, enter, toggle, left, right, dropped) = ctx.input(|i| {
            (
                i.modifiers.command && i.key_pressed(egui::Key::O),
                i.modifiers.command && i.key_pressed(egui::Key::E),
                i.key_pressed(egui::Key::Escape),
                i.key_pressed(egui::Key::Enter),
                i.key_pressed(egui::Key::N),
                i.key_pressed(egui::Key::ArrowLeft),
                i.key_pressed(egui::Key::ArrowRight),
                i.raw.dropped_files.clone(),
            )
        });
        if open {
            self.open_dialog();
        }
        if export {
            self.export_dialog();
        }
        if self.crop_mode {
            if esc {
                self.cancel_crop();
            } else if enter {
                self.apply_crop();
            }
        } else {
            if self.spot_mode && esc {
                self.exit_spot_mode();
            }
            if enter && self.suggestion.is_some() && self.crop.is_none() {
                self.apply_suggestion();
            }
            if toggle && self.full.is_some() {
                self.view = if self.view == View::Negative {
                    View::Positive
                } else {
                    View::Negative
                };
            }
            if left && self.current > 0 {
                self.switch_to(self.current - 1);
            }
            if right && self.current + 1 < self.docs.len() {
                self.switch_to(self.current + 1);
            }
        }
        for f in dropped {
            if let Some(path) = f.path {
                self.open_path(path);
            }
        }
        // "drop to open" veil while dragging
        if ctx.input(|i| !i.raw.hovered_files.is_empty()) {
            let screen = ctx.screen_rect();
            let painter = ctx.layer_painter(egui::LayerId::new(
                egui::Order::Foreground,
                egui::Id::new("drop-veil"),
            ));
            painter.rect_filled(
                screen,
                0.0,
                egui::Color32::from_rgba_unmultiplied(0, 0, 0, 170),
            );
            painter.rect_stroke(screen.shrink(18.0), 0.0, egui::Stroke::new(2.0, ACCENT));
            painter.text(
                screen.center(),
                egui::Align2::CENTER_CENTER,
                t("Drop scans to open them"),
                egui::FontId::proportional(24.0),
                egui::Color32::WHITE,
            );
        }
    }

    fn top_bar(&mut self, ctx: &egui::Context) {
        let frame = egui::Frame::none()
            .fill(SURFACE)
            .inner_margin(egui::Margin::symmetric(14.0, 8.0))
            .stroke(egui::Stroke::new(1.0, BORDER));
        egui::TopBottomPanel::top("toolbar").frame(frame).show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(t("Curve")).size(17.0).strong().color(TEXT));
                ui.add_space(8.0);
                if ui
                    .button(t("Open…"))
                    .on_hover_text(t("Open scans (Ctrl+O), or drag files into the window"))
                    .clicked()
                {
                    self.open_dialog();
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let can = self.full.is_some() && !self.busy && !self.crop_mode;
                    // a single primary action, depending on the current step
                    if self.is_positive() {
                        let btn = egui::Button::new(egui::RichText::new(t("Export")).strong().color(TEXT))
                            .fill(CONTROL)
                            .stroke(egui::Stroke::new(1.0, BORDER_STRONG));
                        if ui.add_enabled(can, btn).on_hover_text(t("Export as TIFF or JPEG (Ctrl+E)")).clicked() {
                            self.export_dialog();
                        }
                    } else {
                        let btn = egui::Button::new(egui::RichText::new(t("Go to retouching  ›")).strong().color(TEXT))
                            .fill(CONTROL)
                            .stroke(egui::Stroke::new(1.0, BORDER_STRONG));
                        if ui
                            .add_enabled(can, btn)
                            .on_hover_text(t("Confirms the conversion and opens the positive image in Retouch (the negative is left untouched)"))
                            .clicked()
                        {
                            self.generate_jpg();
                        }
                    }
                    if ui.button(t("Presets…")).on_hover_text(t("Add or remove presets")).clicked() {
                        self.show_presets = !self.show_presets;
                    }
                    // interface language
                    let before = i18n::lang();
                    egui::ComboBox::from_id_salt("lang")
                        .width(92.0)
                        .selected_text(before.name())
                        .show_ui(ui, |ui| {
                            for l in i18n::Lang::ALL {
                                if ui.selectable_label(before == l, l.name()).clicked() {
                                    i18n::set_lang(l);
                                }
                            }
                        })
                        .response
                        .on_hover_text(t("Language"));
                    if i18n::lang() != before {
                        i18n::save_pref();
                    }

                    // step trail: Crop → Convert → Retouch → Export
                    ui.add_space(12.0);
                    let loaded = self.full.is_some();
                    let on_positive = self.is_positive();
                    let step = |ui: &mut egui::Ui, n: u8, label: &str, active: bool| -> egui::Response {
                        let text = egui::RichText::new(format!("{n}  {}", t(label)))
                            .size(12.0)
                            .strong()
                            .color(if active { TEXT } else { MUTED });
                        ui.add_enabled(loaded, egui::Label::new(text).sense(egui::Sense::click()))
                    };
                    if step(ui, 4, "Export", on_positive).clicked() && can {
                        self.export_dialog();
                    }
                    ui.label(egui::RichText::new(t("›")).color(MUTED));
                    if step(ui, 3, "Retouch", self.tab == Tab::Retouch).clicked() {
                        self.request_tab(Tab::Retouch);
                    }
                    ui.label(egui::RichText::new(t("›")).color(MUTED));
                    if step(ui, 2, "Convert", self.tab == Tab::Conversion).clicked() {
                        self.request_tab(Tab::Conversion);
                    }
                    ui.label(egui::RichText::new(t("›")).color(MUTED));
                    if step(ui, 1, "Crop", self.crop_mode).clicked() && loaded && !self.crop_mode && !on_positive {
                        self.enter_crop();
                    }
                });
            });
        });
    }

    /// Preset management window: adding and removing. The preset is
    /// chosen in the Retouch tab.
    fn presets_window(&mut self, ctx: &egui::Context) {
        if !self.show_presets {
            return;
        }
        let mut open = true;
        let mut remove = None;
        let mut remove_conv = None;
        let mut import = false;
        egui::Window::new(t("Presets"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(380.0)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.set_width(380.0);
                ui.label(egui::RichText::new(t("Retouch presets")).strong());
                if ui.button(t("Add presets (.xmp, .lrtemplate)…")).clicked() {
                    import = true;
                }
                ui.add_space(4.0);
                if self.presets.is_empty() {
                    ui.label(egui::RichText::new(t("No presets yet.")).color(MUTED));
                }
                egui::ScrollArea::vertical()
                    .max_height(320.0)
                    .show(ui, |ui| {
                        for (i, p) in self.presets.iter().enumerate() {
                            ui.horizontal(|ui| {
                                ui.label(p.name.as_str());
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui.small_button(t("Remove")).clicked() {
                                            remove = Some(i);
                                        }
                                    },
                                );
                            });
                            if !p.ignored.is_empty() {
                                ui.label(
                                    egui::RichText::new(tf(
                                        "Not supported: {0}",
                                        &[p.ignored
                                            .iter()
                                            .map(|x| t(x))
                                            .collect::<Vec<_>>()
                                            .join(", ")],
                                    ))
                                    .small()
                                    .color(MUTED),
                                );
                            }
                            ui.separator();
                        }
                    });
                if !self.conv_presets.is_empty() {
                    ui.add_space(6.0);
                    ui.label(egui::RichText::new(t("Conversion presets")).strong());
                    for (i, p) in self.conv_presets.iter().enumerate() {
                        ui.horizontal(|ui| {
                            ui.label(p.name.as_str());
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui.small_button(t("Remove")).clicked() {
                                        remove_conv = Some(i);
                                    }
                                },
                            );
                        });
                    }
                }
                if !self.preset_notice.is_empty() {
                    ui.label(
                        egui::RichText::new(&self.preset_notice)
                            .small()
                            .color(MUTED),
                    );
                }
                ui.label(
                    egui::RichText::new(t("You then pick a retouch preset in the Retouch tab, a conversion preset in the Conversion tab."))
                        .small()
                        .color(MUTED),
                );
            });
        if import {
            if let Some(paths) = rfd::FileDialog::new()
                .add_filter("Presets", &["xmp", "lrtemplate"])
                .pick_files()
            {
                self.import_presets(paths);
            }
        }
        if let Some(i) = remove {
            let p = self.presets.remove(i);
            remove_owned_preset_file(&p.path);
            // images that used it keep their settings, with no assigned preset
            if self.preset_sel.as_deref() == Some(p.name.as_str()) {
                self.preset_sel = None;
            }
            for d in self.docs.iter_mut() {
                if d.settings.preset.as_deref() == Some(p.name.as_str()) {
                    d.settings.preset = None;
                }
            }
        }
        if let Some(i) = remove_conv {
            let p = self.conv_presets.remove(i);
            if let Some(dir) = conv_presets_dir() {
                remove_owned_file(&p.path, &dir);
            }
        }
        if !open {
            self.show_presets = false;
        }
    }

    /// Saves the current conversion or retouch settings as a preset under
    /// `name` (a preset of the same kind and name is replaced), then
    /// selects it for the current image.
    fn save_preset(&mut self, kind: PresetKind, name: &str) -> Result<(), String> {
        let name = name.trim();
        if name.is_empty() {
            return Err(t("Give the preset a name.").into());
        }
        let (dir, ext) = match kind {
            PresetKind::Conversion => (conv_presets_dir(), conv_preset::EXTENSION),
            PresetKind::Retouch => (presets_dir(), "xmp"),
        };
        let dir = dir.ok_or_else(|| t("No folder to save presets in.").to_string())?;
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        // a preset of the same name is replaced: its file goes first
        match kind {
            PresetKind::Conversion => {
                for p in self.conv_presets.iter().filter(|p| p.name == name) {
                    remove_owned_file(&p.path, &dir);
                }
                self.conv_presets.retain(|p| p.name != name);
            }
            PresetKind::Retouch => {
                for p in self.presets.iter().filter(|p| p.name == name) {
                    remove_owned_preset_file(&p.path);
                }
                self.presets.retain(|p| p.name != name);
            }
        }
        let file = format!("{}.{ext}", file_stem_for(name));
        let path = unique_preset_path(&dir, std::ffi::OsStr::new(&file), std::path::Path::new(""));
        let text = match kind {
            PresetKind::Conversion => conv_preset::to_text(name, &self.settings()),
            PresetKind::Retouch => curve_core::preset_to_xmp(&self.retouch, name),
        };
        std::fs::write(&path, &text).map_err(|e| e.to_string())?;
        match kind {
            PresetKind::Conversion => {
                let p = read_conv_preset(&path).map_err(|e| t(&e).to_string())?;
                self.conv_presets.push(p);
                self.conv_presets
                    .sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
            }
            PresetKind::Retouch => {
                let p = read_preset_file(&path).map_err(|e| t(&e).to_string())?;
                self.preset_sel = Some(p.name.clone());
                self.presets.push(p);
                self.presets
                    .sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
            }
        }
        self.status = tf("Preset “{0}” saved.", &[name.to_string()]);
        Ok(())
    }

    /// Applies a conversion preset to the current image (crop, spots and
    /// retouching are kept).
    fn apply_conv_preset(&mut self, i: usize) {
        let Some(p) = self.conv_presets.get(i) else {
            return;
        };
        match conv_preset::parse(&p.text, &self.settings()) {
            Ok((_, s)) => self.apply_settings(&s),
            Err(e) => self.status = t(&e).to_string(),
        }
    }

    /// Name of the conversion preset the current image uses unchanged.
    fn current_conv_preset(&self) -> Option<usize> {
        let body = conv_preset::body(&self.settings());
        self.conv_presets.iter().position(|p| p.body == body)
    }

    /// "Save as preset" dialog: a name, then Save.
    fn save_preset_window(&mut self, ctx: &egui::Context) {
        let Some((kind, mut name)) = self.save_dialog.take() else {
            return;
        };
        let mut open = true;
        let mut save = false;
        let mut cancel = false;
        let title = match kind {
            PresetKind::Conversion => t("Save conversion preset"),
            PresetKind::Retouch => t("Save retouch preset"),
        };
        egui::Window::new(title)
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.set_width(340.0);
                ui.label(
                    egui::RichText::new(match kind {
                        PresetKind::Conversion => t("Saves film type, rendering, paper and print settings, tone and look. Not the crop nor the retouching."),
                        PresetKind::Retouch => t("Saves every setting of the Retouch tab. Not the healed spots."),
                    })
                    .small()
                    .color(MUTED),
                );
                ui.add_space(6.0);
                let edit = ui.add(
                    egui::TextEdit::singleline(&mut name)
                        .hint_text(t("Preset name"))
                        .desired_width(f32::INFINITY),
                );
                edit.request_focus();
                let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                let exists = match kind {
                    PresetKind::Conversion => self.conv_presets.iter().any(|p| p.name == name.trim()),
                    PresetKind::Retouch => self.presets.iter().any(|p| p.name == name.trim()),
                };
                if exists {
                    ui.label(
                        egui::RichText::new(t("A preset with this name will be replaced."))
                            .small()
                            .color(MUTED),
                    );
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let ok = !name.trim().is_empty();
                    if ui.add_enabled(ok, egui::Button::new(t("Save"))).clicked() || (enter && ok) {
                        save = true;
                    }
                    if ui.button(t("Cancel")).clicked() {
                        cancel = true;
                    }
                });
            });
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            cancel = true;
        }
        if save {
            if let Err(e) = self.save_preset(kind, &name) {
                self.status = tf("Cannot save the preset: {0}", &[e]);
            }
        } else if open && !cancel {
            self.save_dialog = Some((kind, name));
        }
    }

    /// Chooses a preset (or none) for the current image.
    fn select_preset(&mut self, name: Option<String>) {
        self.retouch = match &name {
            Some(n) => self
                .presets
                .iter()
                .find(|p| &p.name == n)
                .map(|p| p.retouch.clone())
                .unwrap_or_default(),
            None => Retouch::default(),
        };
        self.preset_sel = name;
    }

    fn status_bar(&mut self, ctx: &egui::Context) {
        let frame = egui::Frame::none()
            .fill(SURFACE)
            .inner_margin(egui::Margin::symmetric(14.0, 5.0))
            .stroke(egui::Stroke::new(1.0, BORDER));
        egui::TopBottomPanel::bottom("status")
            .frame(frame)
            .show(ctx, |ui| {
                // the right side first: the left message takes the remaining space and is truncated
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if !self.queue.is_empty() {
                        ui.label(
                            egui::RichText::new(tf("{0} queued", &[self.queue.len().to_string()]))
                                .small()
                                .color(MUTED),
                        );
                    }
                    if !self.analysis_info.is_empty() {
                        ui.label(
                            egui::RichText::new(&self.analysis_info)
                                .small()
                                .monospace()
                                .color(MUTED),
                        );
                    }
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        if self.busy {
                            ui.spinner();
                        }
                        let warn = self.status.starts_with('⚠');
                        let color = if warn {
                            egui::Color32::from_rgb(240, 120, 100)
                        } else {
                            MUTED
                        };
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(&self.status).small().color(color),
                            )
                            .truncate(),
                        );
                    });
                });
            });
    }

    fn right_panel(&mut self, ctx: &egui::Context) {
        // snapshot before editing (tuples of more than 12 elements can't be compared)
        let before = self.settings();

        let frame = egui::Frame::none()
            .fill(SURFACE)
            .inner_margin(egui::Margin::symmetric(14.0, 12.0))
            .stroke(egui::Stroke::new(1.0, BORDER));
        egui::SidePanel::right("controls").exact_width(322.0).frame(frame).show(ctx, |ui| {
            histogram(ui, self.hist.as_deref());
            ui.add_space(10.0);

            egui::TopBottomPanel::bottom("actions")
                .frame(egui::Frame::none().fill(SURFACE).inner_margin(egui::Margin { top: 10.0, ..Default::default() }))
                .show_inside(ui, |ui| {
                    let has_img = self.full.is_some();
                    ui.columns(4, |cols| {
                        let h = 28.0;
                        let w = cols[0].available_width();
                        if cols[0].add_enabled(has_img, egui::Button::new(egui::RichText::new(t("COPY")).small()).min_size(egui::vec2(w, h))).clicked() {
                            self.copy_settings();
                        }
                        if cols[1]
                            .add_enabled(has_img && self.clipboard.is_some(), egui::Button::new(egui::RichText::new(t("PASTE")).small()).min_size(egui::vec2(w, h)))
                            .clicked()
                        {
                            self.paste_settings();
                        }
                        if cols[2]
                            .add_enabled(self.docs.len() > 1, egui::Button::new(egui::RichText::new(t("SYNC")).small()).min_size(egui::vec2(w, h)))
                            .on_hover_text(t("Apply this image's settings to all the others"))
                            .clicked()
                        {
                            self.sync_settings();
                        }
                        if cols[3].add_enabled(has_img, egui::Button::new(egui::RichText::new(t("RESET")).small()).min_size(egui::vec2(w, h))).clicked() {
                            self.reset_all();
                        }
                    });
                });

            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                let positive = self.is_positive();
                match (self.tab, positive) {
                    (Tab::Conversion, false) => self.conversion_sections(ui),
                    (Tab::Retouch, true) => self.retouch_sections(ui),
                    (Tab::Retouch, false) => self.retouch_locked(ui),
                    (Tab::Conversion, true) => {
                        ui.add_space(10.0);
                        ui.label(
                            egui::RichText::new(
                                t("This image is already a positive: the conversion settings live in the original negative."),
                            )
                            .color(MUTED),
                        );
                        if self.origin_of(self.current).is_none() {
                            ui.label(egui::RichText::new(t("The original negative is not open.")).small().color(MUTED));
                        }
                    }
                }
            });
        });

        if before != self.settings() {
            self.dirty = true;
        }
    }

    /// "Print" section: paper, enlarger exposure and filtration, paper grade.
    fn print_section(&mut self, ui: &mut egui::Ui) {
        section(ui, "Print", true, |ui| {
            // paper: built-in papers, plus the loaded file if any
            let papers = curve_core::papers();
            let mut names: Vec<(usize, String)> = papers
                .iter()
                .enumerate()
                .map(|(i, p)| (i, p.display.to_string()))
                .collect();
            let file = !papers.iter().any(|p| p.id == self.paper_name);
            if file {
                names.push((papers.len(), self.paper_name.clone()));
            }
            let mut sel = papers
                .iter()
                .position(|p| p.id == self.paper_name)
                .unwrap_or(papers.len());
            let before = sel;
            let choices: Vec<(usize, &str)> = names.iter().map(|(i, n)| (*i, n.as_str())).collect();
            row(ui, "Paper", |ui| {
                // room for the "Load…" button on the same line
                let reserve = button_width(ui, t("Load…"));
                combo_reserving(ui, "paper", &mut sel, &choices, reserve);
                if ui
                    .small_button(t("Load…"))
                    .on_hover_text(t(
                        "Paper fitted on a color chart (curve calib --model print --fit --paper-out)",
                    ))
                    .clicked()
                {
                    self.load_paper_file();
                }
            });
            if sel != before && sel < papers.len() {
                self.paper = papers[sel].model;
                self.paper_name = papers[sel].id.to_string();
            }
            // attribution of the paper data (CC BY-SA requires it)
            if let Some(credit) = papers.get(sel).and_then(|p| p.credit) {
                ui.add(egui::Label::new(egui::RichText::new(credit).small().color(MUTED)).wrap());
            }

            // brightness in stops: the opposite of the enlarger exposure
            // (stored as log10 exposure; more exposure = darker print)
            let mut stops = -self.print.exposure / std::f32::consts::LOG10_2;
            if nlp_slider(ui, "Brightness", &mut stops, -2.0..=2.0, 0.0, 2, false)
                .on_hover_text(t(
                    "Lighter or darker print, in stops (the enlarger exposure, reversed)",
                ))
                .changed()
            {
                self.print.exposure = -stops * std::f32::consts::LOG10_2;
            }
            nlp_slider(
                ui,
                "Contrast",
                &mut self.print.grade,
                0.5..=2.0,
                1.0,
                2,
                false,
            )
            .on_hover_text(t("Paper contrast (grade): above 1 harder, below 1 softer"));
            // color axes, named by their effect on the print. A layer's light
            // makes its dye: more blue light = more yellow dye, etc. (the
            // enlarger filter of that color is the opposite)
            let axis = |ui: &mut egui::Ui, label: &str, hint: &str, light: &mut f32| {
                nlp_slider(ui, label, light, -0.5..=0.5, 0.0, 2, false).on_hover_text(t(hint));
            };
            axis(
                ui,
                "Blue ↔ Yellow",
                "Print color: toward blue or yellow (the enlarger's yellow filter, reversed; 0.10 = 10 CC)",
                &mut self.print.light[2],
            );
            axis(
                ui,
                "Green ↔ Magenta",
                "Print color: toward green or magenta (the enlarger's magenta filter, reversed; 0.10 = 10 CC)",
                &mut self.print.light[1],
            );
            row(ui, "Roll", |ui| {
                if self.print_reference.is_none() {
                    if ui
                        .small_button(t("Same balance for the whole roll"))
                        .on_hover_text(t(
                            "One color balance for every open frame, set on the roll's median midtones, as a lab prints a roll; each frame keeps its sliders as corrections",
                        ))
                        .clicked()
                    {
                        self.print_whole_roll();
                    }
                } else {
                    ui.label(
                        egui::RichText::new(t("shared balance"))
                            .small()
                            .color(MUTED),
                    );
                    if ui
                        .small_button(t("This frame alone"))
                        .on_hover_text(t("Balance this frame on its own midtones again"))
                        .clicked()
                    {
                        self.print_reference = None;
                    }
                }
            });
            ui.collapsing(t("Advanced"), |ui| {
                axis(
                    ui,
                    "Red ↔ Cyan",
                    "Print color: toward red or cyan (the enlarger's cyan filter, reversed; usually left at 0 in a lab)",
                    &mut self.print.light[0],
                );
                nlp_slider(
                    ui,
                    "Dye correction",
                    &mut self.print_saturation,
                    0.0..=2.0,
                    1.0,
                    2,
                    false,
                )
                .on_hover_text(t(
                    "Offsets the paper's dye crosstalk, as a real negative does: 0 is the raw paper (muted colors), 1 nominal",
                ));
                row(ui, "Auto balance", |ui| {
                    ui.checkbox(&mut self.print_auto, t("neutral midtones"))
                        .on_hover_text(t(
                            "Sets brightness and color so the midtones print as a neutral 18 % gray; the sliders then correct it",
                        ));
                });
            });
        });
    }

    /// Roll printing: measures every open color negative (same reduced image
    /// as its preview), takes the median as the roll reference, and gives
    /// every frame the current paper, print settings and that reference.
    fn print_whole_roll(&mut self) {
        self.save_current();
        let current = self.settings();
        let mut measures = Vec::new();
        let mut frames = Vec::new();
        for (i, d) in self.docs.iter().enumerate() {
            let s = &d.settings;
            if d.origin.is_some() || s.color_model != ColorModel::Negative {
                continue;
            }
            let opts = ConvertOptions {
                gamma_in: s.gamma_in,
                color_model: s.color_model,
                detect_border: s.detect_border,
                white_q: s.white_q,
                black_q: s.black_q,
                inversion: InversionMode::Print,
                ..Default::default()
            };
            let src = cropped_thumbnail(&d.full, d.crop, SOURCE_EDGE);
            if let Some(m) = film_analysis(&src, &opts).and_then(|a| a.print) {
                measures.push(m);
                frames.push(i);
            }
        }
        let Some(reference) = curve_core::roll_reference(&measures) else {
            self.status = t("No color negative to print.").to_string();
            return;
        };
        for &i in &frames {
            let s = &mut self.docs[i].settings;
            s.inversion = InversionMode::Print;
            s.paper = current.paper;
            s.paper_name = current.paper_name.clone();
            s.print = current.print;
            s.print_auto = true;
            s.print_saturation = current.print_saturation;
            s.print_reference = Some(reference);
        }
        if let Some(d) = self.docs.get(self.current) {
            let s = d.settings.clone();
            self.apply_settings(&s);
        }
        self.status = tf(
            "Shared filtration on {0} frame(s) of the roll.",
            &[frames.len().to_string()],
        );
    }

    /// Loads a paper fitted with `curve calib --model print --fit`.
    fn load_paper_file(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .add_filter("JSON", &["json"])
            .pick_file()
        else {
            return;
        };
        let read = std::fs::metadata(&path)
            .map_err(|e| e.to_string())
            .and_then(|m| {
                if m.len() > curve_core::print::MAX_PAPER_BYTES as u64 {
                    Err(t("file too large").to_string())
                } else {
                    std::fs::read_to_string(&path).map_err(|e| e.to_string())
                }
            })
            .and_then(|text| PaperModel::from_json(&text));
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        match read {
            Ok(paper) => {
                self.paper = paper;
                self.paper_name = name.clone();
                self.status = tf("Paper loaded: {0}", &[name]);
            }
            Err(e) => self.status = tf("Cannot load the paper {0}: {1}", &[name, e]),
        }
    }

    fn conversion_sections(&mut self, ui: &mut egui::Ui) {
        section(ui, "Preset", true, |ui| {
            let current = self.current_conv_preset();
            let label = match current {
                Some(i) => self.conv_presets[i].name.clone(),
                None => t("None").to_string(),
            };
            let mut choice = None;
            let mut save = false;
            row(ui, "Preset", |ui| {
                let reserve = button_width(ui, t("Save…"));
                egui::ComboBox::from_id_salt("conversion_preset")
                    .width((ui.available_width() - 8.0 - reserve).max(80.0))
                    .truncate()
                    .selected_text(label)
                    .show_ui(ui, |ui| {
                        if self.conv_presets.is_empty() {
                            ui.label(
                                egui::RichText::new(t("No conversion preset yet.")).color(MUTED),
                            );
                        }
                        for (i, p) in self.conv_presets.iter().enumerate() {
                            if ui
                                .selectable_label(current == Some(i), p.name.as_str())
                                .clicked()
                            {
                                choice = Some(i);
                            }
                        }
                    });
                save = ui
                    .small_button(t("Save…"))
                    .on_hover_text(t("Save the current conversion settings as a preset"))
                    .clicked();
            });
            if let Some(i) = choice {
                self.apply_conv_preset(i);
            }
            if save {
                let name = current
                    .map(|i| self.conv_presets[i].name.clone())
                    .unwrap_or_default();
                self.save_dialog = Some((PresetKind::Conversion, name));
            }
        });
        section(ui, "Film", true, |ui| {
            row(ui, "Film type", |ui| {
                segmented(
                    ui,
                    &mut self.color_model,
                    &[
                        (ColorModel::Negative, "Color"),
                        (ColorModel::NegativeBW, "B&W"),
                        (ColorModel::Slide, "Slide"),
                    ],
                );
            });
            // look presets keep the user's global tint and saturation
            // the presets only set hue, saturation and tone; the global sliders are kept
            let keep = |l: &HueLook| HueLook {
                tint: 0.0,
                chroma: 0.0,
                warmth: 0.0,
                magenta: 0.0,
                ..*l
            };
            let same = |a: &HueLook, b: &HueLook| keep(a) == keep(b);
            let mut sel = if same(&self.look, &HueLook::default()) {
                0
            } else {
                HUE_LOOKS
                    .iter()
                    .position(|(_, l)| same(l, &self.look))
                    .map_or(5, |i| i + 1)
            };
            let before_sel = sel;
            let mut choices: Vec<(usize, &str)> = vec![(0, "None")];
            choices.extend(HUE_LOOKS.iter().enumerate().map(|(i, (n, _))| (i + 1, *n)));
            if sel == 5 {
                choices.push((5, "Custom"));
            }
            row(ui, "Look", |ui| {
                combo(ui, "look_preset", &mut sel, &choices)
            });
            if sel != before_sel {
                let base = if sel == 0 {
                    HueLook::default()
                } else {
                    HUE_LOOKS[sel - 1].1
                };
                self.look = HueLook {
                    tint: self.look.tint,
                    chroma: self.look.chroma,
                    warmth: self.look.warmth,
                    magenta: self.look.magenta,
                    ..base
                };
            }
            row(ui, "Conversion", |ui| {
                segmented(
                    ui,
                    &mut self.inversion,
                    &[
                        (InversionMode::Print, "Print"),
                        (InversionMode::Linear, "Tone curve"),
                    ],
                );
            });
        });

        let print = self.params().renders_print();
        if print {
            self.print_section(ui);
        }

        section(ui, "Color", true, |ui| {
            // the separation acts on the negative's densities: print rendering only
            if print {
                nlp_slider(
                    ui,
                    "Saturation",
                    &mut self.color_sep,
                    1.0..=2.5,
                    1.1,
                    2,
                    false,
                )
                .on_hover_text(t("Strength of the colors recovered from the negative"));
            }
            // in Print the paper's color axes do this job: these stay hidden,
            // unless already set (so a value carried over can be reset)
            if !print || self.look.warmth != 0.0 {
                nlp_slider(
                    ui,
                    "Temperature",
                    &mut self.look.warmth,
                    -1.0..=1.0,
                    0.0,
                    2,
                    false,
                )
                .on_hover_text(t(
                    "Warm or cool the whole image: negative is cooler, positive warmer",
                ));
            }
            if !print || self.look.magenta != 0.0 {
                nlp_slider(
                    ui,
                    "Green-magenta",
                    &mut self.look.magenta,
                    -1.0..=1.0,
                    0.0,
                    2,
                    false,
                )
                .on_hover_text(t(
                    "Shifts the image toward green (negative) or magenta (positive)",
                ));
            }
            if !print {
                row(ui, "White balance", |ui| {
                    combo(
                        ui,
                        "wb",
                        &mut self.wb_mode,
                        &[
                            (WBMode::None, "Off"),
                            (WBMode::Dynamic, "On whites"),
                            (WBMode::Midtone, "On midtones"),
                            (WBMode::Shadow, "On shadows"),
                            (WBMode::Highlight, "On highlights"),
                        ],
                    );
                });
            }
        });

        section(ui, "Color channels", false, |ui| {
            ui.label(egui::RichText::new(t("All")).small().color(MUTED));
            nlp_slider(ui, "Tint", &mut self.look.tint, -30.0..=30.0, 0.0, 0, false)
                .on_hover_text(t("Shifts every color along the hue wheel, in degrees"));
            nlp_slider(
                ui,
                "Saturation",
                &mut self.look.chroma,
                -0.5..=0.5,
                0.0,
                2,
                false,
            )
            .on_hover_text(t("Saturation of the look; grays stay untouched"));
            for (b, name) in HSL_BANDS.iter().enumerate() {
                ui.label(egui::RichText::new(t(*name)).small().color(MUTED));
                nlp_slider(
                    ui,
                    "Tint",
                    &mut self.look.hue[b],
                    -30.0..=30.0,
                    0.0,
                    0,
                    false,
                );
                nlp_slider(
                    ui,
                    "Saturation",
                    &mut self.look.sat[b],
                    -0.5..=0.5,
                    0.0,
                    2,
                    false,
                );
            }
        });

        section(ui, "Light and contrast", true, |ui| {
            if !print {
                // contrast slider: higher = more contrast (the film gamma varies the other way)
                let mut contrast = 0.6 / self.film_gamma.max(0.05);
                if nlp_slider(ui, "Contrast", &mut contrast, 0.5..=2.0, 1.0, 2, false)
                    .on_hover_text(t("Overall contrast of the converted image"))
                    .changed()
                {
                    self.film_gamma = 0.6 / contrast.max(0.05);
                }
                row(ui, "Print style", |ui| {
                    combo(
                        ui,
                        "tone",
                        &mut self.tone,
                        &[
                            (TonePreset::Print, "Paper print"),
                            (TonePreset::Soft, "Soft"),
                            (TonePreset::Cinematic, "Cinema"),
                            (TonePreset::Deep, "Deep"),
                            (TonePreset::Linear, "Neutral"),
                        ],
                    );
                });
                row(ui, "Auto brightness", |ui| {
                    ui.checkbox(&mut self.auto_tone, t("balance the image"));
                });
            }
            nlp_slider(
                ui,
                "Black point",
                &mut self.white_q,
                0.80..=0.999,
                0.99,
                3,
                false,
            )
            .on_hover_text(t(
                "Level treated as black when the film edges are not visible",
            ));
            nlp_slider(
                ui,
                "White point",
                &mut self.black_q,
                0.0002..=0.05,
                0.002,
                4,
                true,
            )
            .on_hover_text(t("Share of the brightest pixels allowed to clip to white"));
            if !print {
                ui.add_space(4.0);
                curve_plot(ui, &compose_luts(self.film(), self.tone));
            }
        });

        section(ui, "Scan", true, |ui| {
            let presets: Vec<(&'static str, &str)> = SCANNER_PRESETS
                .iter()
                .map(|p| {
                    let label = match p.id {
                        "generic" => "Camera / standard",
                        "pakon" => "Pakon",
                        "flextight" => "Flextight",
                        "epson" => "Epson",
                        other => other,
                    };
                    (p.id, label)
                })
                .collect();
            row(ui, "Scan type", |ui| {
                combo(ui, "preset", &mut self.preset_id, &presets)
            });
            if self.last_preset_id != self.preset_id {
                self.last_preset_id = self.preset_id;
                self.gamma_in = SCANNER_PRESETS
                    .iter()
                    .find(|p| p.id == self.preset_id)
                    .map(|p| p.gamma_in)
                    .unwrap_or(1.0);
            }
            nlp_slider(
                ui,
                "Scan gamma",
                &mut self.gamma_in,
                0.2..=3.0,
                1.0,
                2,
                false,
            )
            .on_hover_text(t("Scanner correction; set by the scan type"));
            row(ui, "Film edges", |ui| {
                ui.checkbox(&mut self.detect_border, t("use them as a reference"));
            });
        });
    }

    /// Retouch tab shown on a negative: retouching applies to a positive image.
    fn retouch_locked(&mut self, ui: &mut egui::Ui) {
        ui.add_space(12.0);
        ui.label(
            egui::RichText::new(t("Retouching works on an image, not on the RAW file."))
                .color(TEXT),
        );
        ui.add_space(4.0);
        ui.label(
            egui::RichText::new(t(t("First set up the conversion (step 2), then go to retouching: the positive image opens here, with the healing brush (dust) and all the retouching controls.")))
                .small()
                .color(MUTED),
        );
        ui.add_space(10.0);
        let w = ui.available_width();
        let gen = egui::Button::new(
            egui::RichText::new(t("GO TO RETOUCHING  ›"))
                .strong()
                .color(TEXT),
        )
        .fill(ACCENT_DIM)
        .stroke(egui::Stroke::new(1.0, BORDER_STRONG))
        .min_size(egui::vec2(w, 32.0));
        if ui
            .add_enabled(self.full.is_some() && !self.busy && !self.crop_mode, gen)
            .clicked()
        {
            self.generate_jpg();
        }
    }

    fn retouch_sections(&mut self, ui: &mut egui::Ui) {
        section(ui, "Healing brush", true, |ui| {
            let w = ui.available_width();
            let label = if self.spot_mode {
                t("DONE")
            } else {
                t("ENABLE BRUSH")
            };
            let mut btn = egui::Button::new(egui::RichText::new(label).strong().color(TEXT))
                .stroke(egui::Stroke::new(1.0, BORDER_STRONG))
                .min_size(egui::vec2(w, 30.0));
            btn = btn.fill(if self.spot_mode { ACCENT_DIM } else { CONTROL });
            if ui
                .add_enabled(!self.crop_mode && !self.busy, btn)
                .on_hover_text(t("Fixes dust: one click per spot, right-click to remove"))
                .clicked()
            {
                if self.spot_mode {
                    self.exit_spot_mode();
                } else {
                    self.enter_spot_mode();
                }
            }
            if self.spot_mode {
                nlp_slider(ui, "Size", &mut self.brush, 3.0..=60.0, 12.0, 0, false);
                ui.horizontal(|ui| {
                    if ui.small_button(t("Undo last")).clicked() {
                        self.undo_spot();
                    }
                    if ui.small_button(t("Clear all")).clicked() {
                        self.clear_spots();
                    }
                });
                ui.label(
                    egui::RichText::new(t(
                        "Click: fix · right-click: remove · wheel: zoom · drag: pan",
                    ))
                    .small()
                    .color(MUTED),
                );
            } else {
                ui.label(
                    egui::RichText::new(t("Zoom in, then click a dust spot to fix it."))
                        .small()
                        .color(MUTED),
                );
            }
            if !self.spots.is_empty() {
                ui.label(
                    egui::RichText::new(tf("{0} spot(s) fixed", &[self.spots.len().to_string()]))
                        .small()
                        .color(MUTED),
                );
            }
        });

        section(ui, "Preset", true, |ui| {
            let current = self.preset_sel.clone();
            let modified = match &current {
                Some(n) => self
                    .presets
                    .iter()
                    .find(|p| &p.name == n)
                    .map_or(false, |p| p.retouch != self.retouch),
                None => false,
            };
            let label = match &current {
                Some(n) if modified => tf("{0} (modified)", &[n.clone()]),
                Some(n) => n.clone(),
                None => t("None").to_string(),
            };
            let mut choice: Option<Option<String>> = None;
            let mut save = false;
            row(ui, "Preset", |ui| {
                let reserve = button_width(ui, t("Save…"));
                egui::ComboBox::from_id_salt("retouch_preset")
                    .width((ui.available_width() - 8.0 - reserve).max(80.0))
                    .truncate()
                    .selected_text(label)
                    .show_ui(ui, |ui| {
                        if ui.selectable_label(current.is_none(), t("None")).clicked() {
                            choice = Some(None);
                        }
                        for p in &self.presets {
                            if ui
                                .selectable_label(
                                    current.as_deref() == Some(p.name.as_str()),
                                    p.name.as_str(),
                                )
                                .clicked()
                            {
                                choice = Some(Some(p.name.clone()));
                            }
                        }
                    });
                save = ui
                    .small_button(t("Save…"))
                    .on_hover_text(t("Save the current retouching as a preset"))
                    .clicked();
            });
            if let Some(c) = choice {
                self.select_preset(c);
            }
            if save {
                self.save_dialog = Some((PresetKind::Retouch, current.clone().unwrap_or_default()));
            }
            if self.presets.is_empty() {
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(t("No preset added."))
                            .small()
                            .color(MUTED),
                    );
                    if ui.small_button(t("Add…")).clicked() {
                        self.show_presets = true;
                    }
                });
            }
        });

        section(ui, "Light", true, |ui| {
            adjust(ui, "Exposure", &mut self.retouch.exposure, -4.0..=4.0, 2);
            adjust(
                ui,
                "Contrast",
                &mut self.retouch.contrast,
                -100.0..=100.0,
                0,
            );
            adjust(
                ui,
                "Highlights",
                &mut self.retouch.highlights,
                -100.0..=100.0,
                0,
            );
            adjust(ui, "Shadows", &mut self.retouch.shadows, -100.0..=100.0, 0);
            adjust(ui, "Whites", &mut self.retouch.whites, -100.0..=100.0, 0);
            adjust(ui, "Blacks", &mut self.retouch.blacks, -100.0..=100.0, 0);
        });

        section(ui, "Color", true, |ui| {
            adjust(
                ui,
                "Temperature",
                &mut self.retouch.temperature,
                -100.0..=100.0,
                0,
            );
            adjust(ui, "Tint", &mut self.retouch.tint, -100.0..=100.0, 0);
            adjust(
                ui,
                "Vibrance",
                &mut self.retouch.vibrance,
                -100.0..=100.0,
                0,
            );
            adjust(
                ui,
                "Saturation",
                &mut self.retouch.saturation,
                -100.0..=100.0,
                0,
            );
        });

        section(ui, "Tone curve", true, |ui| {
            segmented(
                ui,
                &mut self.curve_channel,
                &[(0usize, "RVB"), (1, "Red"), (2, "Green"), (3, "Blue")],
            );
            let ch = self.curve_channel.min(3);
            let color = [
                egui::Color32::from_rgb(235, 237, 241),
                egui::Color32::from_rgb(255, 100, 100),
                egui::Color32::from_rgb(100, 220, 130),
                egui::Color32::from_rgb(110, 150, 255),
            ][ch];
            curve_editor(ui, &mut self.retouch.curves[ch], color);
            ui.label(
                egui::RichText::new(t(
                    "Drag: move a point · Drag on empty space: add one · Double-click: delete it",
                ))
                .small()
                .color(MUTED),
            );
            if ui.small_button(t("Reset this curve")).clicked() {
                self.retouch.curves[ch] = identity_curve();
            }
        });

        section(ui, "Detail", false, |ui| {
            adjust(ui, "Clarity", &mut self.retouch.clarity, -100.0..=100.0, 0);
            adjust(ui, "Texture", &mut self.retouch.texture, -100.0..=100.0, 0);
            adjust(ui, "Dehaze", &mut self.retouch.dehaze, -100.0..=100.0, 0);
            nlp_slider(
                ui,
                "Sharpening",
                &mut self.retouch.sharpness,
                0.0..=150.0,
                0.0,
                0,
                false,
            );
            nlp_slider(
                ui,
                "Sharpen radius",
                &mut self.retouch.sharp_radius,
                0.5..=3.0,
                1.0,
                1,
                false,
            );
            nlp_slider(
                ui,
                "Luminance noise",
                &mut self.retouch.luminance_nr,
                0.0..=100.0,
                0.0,
                0,
                false,
            );
            nlp_slider(
                ui,
                "Color noise",
                &mut self.retouch.color_nr,
                0.0..=100.0,
                0.0,
                0,
                false,
            );
        });

        section(ui, "Effects", false, |ui| {
            nlp_slider(
                ui,
                "Grain",
                &mut self.retouch.grain,
                0.0..=100.0,
                0.0,
                0,
                false,
            );
            nlp_slider(
                ui,
                "Grain size",
                &mut self.retouch.grain_size,
                0.0..=100.0,
                25.0,
                0,
                false,
            );
            adjust(
                ui,
                "Vignetting",
                &mut self.retouch.vignette,
                -100.0..=100.0,
                0,
            );
        });

        section(ui, "Split toning", false, |ui| {
            nlp_slider(
                ui,
                "Shadow hue",
                &mut self.retouch.split_shadow_hue,
                0.0..=360.0,
                0.0,
                0,
                false,
            );
            nlp_slider(
                ui,
                "Shadow sat.",
                &mut self.retouch.split_shadow_sat,
                0.0..=100.0,
                0.0,
                0,
                false,
            );
            nlp_slider(
                ui,
                "Highlight hue",
                &mut self.retouch.split_high_hue,
                0.0..=360.0,
                0.0,
                0,
                false,
            );
            nlp_slider(
                ui,
                "Highlight sat.",
                &mut self.retouch.split_high_sat,
                0.0..=100.0,
                0.0,
                0,
                false,
            );
            adjust(
                ui,
                "Balance",
                &mut self.retouch.split_balance,
                -100.0..=100.0,
                0,
            );
            adjust(
                ui,
                "Shadow tint",
                &mut self.retouch.shadow_tint,
                -100.0..=100.0,
                0,
            );
        });

        section(ui, "Color grading", false, |ui| {
            let zones = ["Global", "Midtones", "Shadows", "Highlights"];
            for (zi, zone) in zones.iter().enumerate() {
                ui.label(egui::RichText::new(t(*zone)).small().color(MUTED));
                nlp_slider(
                    ui,
                    "Tint",
                    &mut self.retouch.grade[zi][0],
                    0.0..=360.0,
                    0.0,
                    0,
                    false,
                );
                adjust(
                    ui,
                    "Saturation",
                    &mut self.retouch.grade[zi][1],
                    -100.0..=100.0,
                    0,
                );
                adjust(
                    ui,
                    "Luminance",
                    &mut self.retouch.grade[zi][2],
                    -100.0..=100.0,
                    0,
                );
                ui.add_space(4.0);
            }
        });

        section(ui, "Tone regions", false, |ui| {
            adjust(
                ui,
                "Shadows",
                &mut self.retouch.parametric[0],
                -100.0..=100.0,
                0,
            );
            adjust(
                ui,
                "Darks",
                &mut self.retouch.parametric[1],
                -100.0..=100.0,
                0,
            );
            adjust(
                ui,
                "Lights",
                &mut self.retouch.parametric[2],
                -100.0..=100.0,
                0,
            );
            adjust(
                ui,
                "Highlights",
                &mut self.retouch.parametric[3],
                -100.0..=100.0,
                0,
            );
            nlp_slider(
                ui,
                "Shadow split",
                &mut self.retouch.parametric_splits[0],
                0.0..=100.0,
                25.0,
                0,
                false,
            );
            nlp_slider(
                ui,
                "Midtone split",
                &mut self.retouch.parametric_splits[1],
                0.0..=100.0,
                50.0,
                0,
                false,
            );
            nlp_slider(
                ui,
                "Highlight split",
                &mut self.retouch.parametric_splits[2],
                0.0..=100.0,
                75.0,
                0,
                false,
            );
        });

        section(ui, "Calibration", false, |ui| {
            for (ci, prim) in ["Red", "Green", "Blue"].iter().enumerate() {
                ui.label(egui::RichText::new(t(*prim)).small().color(MUTED));
                adjust(
                    ui,
                    "Tint",
                    &mut self.retouch.calib[ci][0],
                    -100.0..=100.0,
                    0,
                );
                adjust(
                    ui,
                    "Saturation",
                    &mut self.retouch.calib[ci][1],
                    -100.0..=100.0,
                    0,
                );
            }
        });

        section(ui, "Hue, saturation, luminance", false, |ui| {
            let bands: Vec<(usize, &str)> = HSL_BANDS.iter().copied().enumerate().collect();
            row(ui, "Color", |ui| {
                combo(ui, "hsl_band", &mut self.hsl_band, &bands)
            });
            let b = self.hsl_band.min(7);
            adjust(ui, "Tint", &mut self.retouch.hsl[b][0], -100.0..=100.0, 0);
            adjust(
                ui,
                "Saturation",
                &mut self.retouch.hsl[b][1],
                -100.0..=100.0,
                0,
            );
            adjust(
                ui,
                "Luminance",
                &mut self.retouch.hsl[b][2],
                -100.0..=100.0,
                0,
            );
        });

        ui.add_space(8.0);
        ui.label(
            egui::RichText::new(t(
                "Export applies the retouching and produces a 16-bit TIFF (sRGB profile).",
            ))
            .small()
            .color(MUTED),
        );
    }

    /// Filmstrip: one thumbnail per open image.
    fn filmstrip(&mut self, ctx: &egui::Context) {
        if self.docs.is_empty() {
            return;
        }
        let frame = egui::Frame::none()
            .fill(SURFACE)
            .inner_margin(egui::Margin::symmetric(10.0, 8.0))
            .stroke(egui::Stroke::new(1.0, BORDER));
        let mut switch = None;
        let mut close = None;
        let mut add = false;
        egui::TopBottomPanel::bottom("filmstrip")
            .exact_height(92.0)
            .frame(frame)
            .show(ctx, |ui| {
                egui::ScrollArea::horizontal()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.horizontal_centered(|ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            for (i, d) in self.docs.iter().enumerate() {
                                let ts = d.thumb.size_vec2();
                                let aspect = if ts.y > 0.0 { ts.x / ts.y } else { 1.5 };
                                let size = egui::vec2((60.0 * aspect).clamp(40.0, 110.0), 60.0);
                                let (rect, resp) =
                                    ui.allocate_exact_size(size, egui::Sense::click());
                                let selected = i == self.current;
                                let uv = egui::Rect::from_min_max(
                                    egui::pos2(0.0, 0.0),
                                    egui::pos2(1.0, 1.0),
                                );
                                ui.painter()
                                    .image(d.thumb.id(), rect, uv, egui::Color32::WHITE);
                                if !selected {
                                    ui.painter().rect_filled(
                                        rect,
                                        0.0,
                                        egui::Color32::from_black_alpha(70),
                                    );
                                }
                                ui.painter().rect_stroke(
                                    rect.expand(1.0),
                                    0.0,
                                    egui::Stroke::new(
                                        if selected { 2.0 } else { 1.0 },
                                        if selected { ACCENT } else { BORDER_STRONG },
                                    ),
                                );
                                let tag = if d.origin.is_some() {
                                    t("RETOUCH")
                                } else {
                                    t("NEG")
                                };
                                ui.painter().text(
                                    rect.left_top() + egui::vec2(4.0, 3.0),
                                    egui::Align2::LEFT_TOP,
                                    tag,
                                    egui::FontId::proportional(10.0),
                                    TEXT,
                                );
                                let name = d
                                    .path
                                    .file_name()
                                    .map(|n| n.to_string_lossy().into_owned())
                                    .unwrap_or_default();
                                let resp = resp.on_hover_text(name);
                                if resp.hovered() {
                                    let x_rect = egui::Rect::from_min_size(
                                        rect.right_top() + egui::vec2(-18.0, 2.0),
                                        egui::vec2(16.0, 16.0),
                                    );
                                    ui.painter().rect_filled(
                                        x_rect,
                                        0.0,
                                        egui::Color32::from_black_alpha(200),
                                    );
                                    ui.painter().text(
                                        x_rect.center(),
                                        egui::Align2::CENTER_CENTER,
                                        "✕",
                                        egui::FontId::proportional(10.0),
                                        TEXT,
                                    );
                                    if resp.clicked() {
                                        let on_x = ui
                                            .input(|inp| inp.pointer.interact_pos())
                                            .map_or(false, |p| x_rect.contains(p));
                                        if on_x {
                                            close = Some(i);
                                        } else {
                                            switch = Some(i);
                                        }
                                    }
                                } else if resp.clicked() {
                                    switch = Some(i);
                                }
                            }
                            if ui
                                .add_sized(
                                    [44.0, 60.0],
                                    egui::Button::new(egui::RichText::new(t("+")).size(20.0)),
                                )
                                .on_hover_text(t("Open more scans"))
                                .clicked()
                            {
                                add = true;
                            }
                        });
                    });
            });
        if let Some(i) = close {
            self.close_doc(i);
        } else if let Some(i) = switch {
            self.switch_to(i);
        }
        if add {
            self.open_dialog();
        }
    }

    /// Quarter-turn buttons for the crop and suggestion bars: the image can
    /// be turned upright while framing it; the frame follows the image.
    fn rotate_buttons(&mut self, ui: &mut egui::Ui) {
        ui.label(egui::RichText::new(t("Rotate")).color(MUTED));
        for (icon, label, hover, turn) in [
            ("↺", "Left", "Rotate 90° left", Transform::RotateLeft),
            ("↻", "Right", "Rotate 90° right", Transform::RotateRight),
        ] {
            let text = egui::RichText::new(format!("{icon}  {}", t(label))).color(TEXT);
            if ui
                .add_enabled(!self.busy, egui::Button::new(text).fill(CONTROL))
                .on_hover_text(t(hover))
                .clicked()
            {
                self.transform_full(turn);
            }
        }
        ui.add_space(4.0);
        ui.separator();
        ui.add_space(4.0);
    }

    /// Toolbar under the image: rotation, mirror, crop.
    fn tools_bar(&mut self, ctx: &egui::Context) {
        let frame = egui::Frame::none()
            .fill(SURFACE)
            .inner_margin(egui::Margin::symmetric(12.0, 6.0))
            .stroke(egui::Stroke::new(1.0, BORDER));
        egui::TopBottomPanel::bottom("tools")
            .frame(frame)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let loaded = self.full.is_some();
                    // rotating while drawing the crop is allowed: the frame follows
                    let can_edit = loaded && !self.busy && !self.spot_mode;
                    if ui
                        .add_enabled(can_edit, egui::Button::new(t("↺")))
                        .on_hover_text(t("Rotate 90° left"))
                        .clicked()
                    {
                        self.transform_full(Transform::RotateLeft);
                    }
                    if ui
                        .add_enabled(can_edit, egui::Button::new(t("↻")))
                        .on_hover_text(t("Rotate 90° right"))
                        .clicked()
                    {
                        self.transform_full(Transform::RotateRight);
                    }
                    if ui
                        .add_enabled(can_edit, egui::Button::new(t("↔")))
                        .on_hover_text(t("Flip horizontally"))
                        .clicked()
                    {
                        self.transform_full(Transform::Mirror);
                    }
                    ui.add_space(6.0);
                    ui.separator();
                    ui.add_space(6.0);
                    if ui
                        .add_enabled(
                            loaded && !self.crop_mode && !self.spot_mode,
                            egui::Button::new(t("Crop")),
                        )
                        .on_hover_text(t(
                            "Draw the area to keep: removes the film borders before analysis",
                        ))
                        .clicked()
                    {
                        self.enter_crop();
                    }
                    if self.crop.is_some() && !self.crop_mode {
                        ui.label(egui::RichText::new(t("Cropped")).small().color(ACCENT));
                        if ui.small_button(t("Undo crop")).clicked() {
                            self.clear_crop();
                        }
                    }
                    ui.add_space(6.0);
                    ui.separator();
                    ui.add_space(6.0);
                    if ui
                        .add_enabled(loaded, egui::Button::new(t("-")))
                        .on_hover_text(t("Zoom out (wheel)"))
                        .clicked()
                    {
                        self.zoom = (self.zoom / 1.5).max(1.0);
                        self.last_change = std::time::Instant::now();
                        if self.zoom <= 1.0 {
                            self.pan = egui::Vec2::ZERO;
                        }
                    }
                    if ui
                        .add_enabled(loaded, egui::Button::new(t("+")))
                        .on_hover_text(t("Zoom in (wheel)"))
                        .clicked()
                    {
                        self.zoom = (self.zoom * 1.5).min(12.0);
                        self.last_change = std::time::Instant::now();
                    }
                    if ui
                        .add_enabled(loaded, egui::Button::new(t("Fit")))
                        .on_hover_text(t("Show the whole image (double-click)"))
                        .clicked()
                    {
                        self.zoom = 1.0;
                        self.pan = egui::Vec2::ZERO;
                    }
                    ui.label(
                        egui::RichText::new(format!("{:.0} %", self.zoom * 100.0))
                            .small()
                            .monospace()
                            .color(MUTED),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add_enabled(can_edit, egui::Button::new(t("Analyze")))
                            .on_hover_text(t("Re-run the analysis at full resolution"))
                            .clicked()
                        {
                            self.analyze_full();
                        }
                        ui.add_space(6.0);
                        // the order is reversed: the layout runs right to left
                        let mut view = self.view;
                        ui.scope(|ui| {
                            ui.spacing_mut().item_spacing.x = 3.0;
                            let names = if self.is_positive() {
                                [
                                    (View::Split, "Compare"),
                                    (View::Negative, "Before"),
                                    (View::Positive, "Retouched"),
                                ]
                            } else {
                                [
                                    (View::Split, "Compare"),
                                    (View::Negative, "Original"),
                                    (View::Positive, "Converted"),
                                ]
                            };
                            for (v, label) in names {
                                let selected = view == v;
                                let btn = egui::Button::new(egui::RichText::new(label).color(
                                    if selected {
                                        egui::Color32::WHITE
                                    } else {
                                        MUTED
                                    },
                                ))
                                .fill(if selected {
                                    ACCENT_DIM
                                } else {
                                    CONTROL
                                });
                                if ui
                                    .add_enabled(loaded && !self.crop_mode, btn)
                                    .on_hover_text(t("N key: converted / original"))
                                    .clicked()
                                {
                                    view = v;
                                }
                            }
                        });
                        self.view = view;
                        ui.add_space(6.0);
                        if let Some(d) = self.docs.get(self.current) {
                            let name = d
                                .path
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_default();
                            ui.label(egui::RichText::new(name).small().color(MUTED));
                        }
                    });
                });
            });
    }

    fn center_panel(&mut self, ctx: &egui::Context) {
        let frame = egui::Frame::none().fill(CANVAS);
        egui::CentralPanel::default().frame(frame).show(ctx, |ui| {
            let area = ui.max_rect();
            if self.full.is_none() {
                self.empty_state(ui, area);
                return;
            }
            let painter = ui.painter().clone();
            let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));

            // healing brush: enlarged image, click = fix
            if self.spot_mode {
                self.spot_canvas(ui, ctx, area);
                return;
            }

            // split view: negative on the left, positive on the right
            if self.view == View::Split {
                if let (Some(neg), Some(pos)) = self.display_textures() {
                    let (left, right) = (
                        egui::Rect::from_min_max(area.min, egui::pos2(area.center().x, area.max.y)),
                        egui::Rect::from_min_max(egui::pos2(area.center().x, area.min.y), area.max),
                    );
                    // a single response for the whole area; zoom and pan apply to both sides
                    let resp = ui.allocate_rect(area, egui::Sense::click_and_drag());
                    let fit_left = fit_rect(left, neg.size_vec2(), 28.0);
                    let rect_left = self.view_transform(ctx, &resp, fit_left, true);
                    for (half, tex, label) in [(left, &neg, t("ORIGINAL")), (right, &pos, t("CONVERTED"))] {
                        let fit = fit_rect(half, tex.size_vec2(), 28.0);
                        let rect = if half == left {
                            rect_left
                        } else {
                            egui::Rect::from_center_size(fit.center() + self.pan, fit.size() * self.zoom)
                        };
                        let clipped = painter.with_clip_rect(half);
                        clipped.rect_filled(rect.expand(1.5), 0.0, egui::Color32::from_rgb(44, 46, 52));
                        clipped.image(tex.id(), rect, uv, egui::Color32::WHITE);
                        chip(&painter, half.left_bottom() + egui::vec2(8.0, -8.0), label, egui::Align2::LEFT_BOTTOM);
                    }
                }
                return;
            }

            let (tex_neg, tex_pos) = self.display_textures();
            let tex = if self.view == View::Negative { tex_neg } else { tex_pos };
            let Some(tex) = tex else { return };
            let tsz = tex.size_vec2();
            if tsz.x <= 0.0 || tsz.y <= 0.0 {
                return;
            }
            // the crop and suggestion bars sit under the photo, not over it:
            // their strip is kept out of the area the image is fitted in
            let bar_shown = self.crop_mode || (self.suggestion.is_some() && self.crop.is_none());
            let mut fit_area = area;
            if bar_shown {
                fit_area.max.y -= BAR_STRIP;
            }
            let fit = fit_rect(fit_area, tsz, 28.0);
            // top center of the bar: just under the (unzoomed) photo
            let bar_pos = egui::pos2(
                fit.center().x,
                (fit.bottom() + 12.0).min(area.bottom() - BAR_STRIP + 4.0),
            );
            let resp = ui.allocate_rect(area, egui::Sense::click_and_drag());
            let rect = self.view_transform(ctx, &resp, fit, !self.crop_mode);
            let painter = painter.with_clip_rect(area);
            painter.rect_filled(rect.expand(1.5), 0.0, egui::Color32::from_rgb(44, 46, 52));
            painter.image(tex.id(), rect, uv, egui::Color32::WHITE);

            // crop drawing
            if self.crop_mode {
                // cursor: handle, move, or new frame
                let icon_for = |kind: &CropHit| match kind {
                    CropHit::Handle(i) => match i {
                        0 | 4 => egui::CursorIcon::ResizeNwSe,
                        2 | 6 => egui::CursorIcon::ResizeNeSw,
                        1 | 5 => egui::CursorIcon::ResizeVertical,
                        _ => egui::CursorIcon::ResizeHorizontal,
                    },
                    CropHit::Inside => egui::CursorIcon::Move,
                    CropHit::Outside => egui::CursorIcon::Crosshair,
                };
                if let Some(kind) = self.crop_drag {
                    ctx.set_cursor_icon(match kind {
                        CropDrag::New(_) => egui::CursorIcon::Crosshair,
                        CropDrag::Move { .. } => egui::CursorIcon::Move,
                        CropDrag::Resize { handle, .. } => icon_for(&CropHit::Handle(handle)),
                    });
                } else if let Some(hover) = ctx.pointer_hover_pos().filter(|p| rect.expand(12.0).contains(*p)) {
                    ctx.set_cursor_icon(icon_for(&crop_hit(rect, self.crop, hover)));
                }
                if resp.drag_started() && ctx.input(|i| i.pointer.primary_down()) {
                    if let Some(origin) = ui.input(|i| i.pointer.press_origin()) {
                        let n = pos_to_norm(rect, origin);
                        self.crop_drag = Some(match (crop_hit(rect, self.crop, origin), self.crop) {
                            (CropHit::Handle(handle), Some(orig)) => CropDrag::Resize { handle, orig },
                            (CropHit::Inside, Some(orig)) => CropDrag::Move { start: n, orig },
                            _ => CropDrag::New(n),
                        });
                    }
                }
                if let (Some(kind), Some(cur)) = (self.crop_drag, resp.interact_pointer_pos()) {
                    self.crop = Some(apply_crop_drag(kind, pos_to_norm(rect, cur)));
                }
                if resp.drag_stopped() {
                    self.crop_drag = None;
                    if let Some(r) = self.crop {
                        if r.width() < 0.015 || r.height() < 0.015 {
                            self.crop = None; // accidental click
                        } else {
                            self.dirty = true;
                            self.analysis_info.clear();
                        }
                    }
                }
            }

            // crop overlay: only while drawing
            if let Some(c) = self.crop.filter(|_| self.crop_mode) {
                let sel = egui::Rect::from_min_max(norm_to_pos(rect, c.min), norm_to_pos(rect, c.max));
                let dim = egui::Color32::from_black_alpha(140);
                let p = &painter;
                p.rect_filled(egui::Rect::from_min_max(rect.min, egui::pos2(rect.max.x, sel.top())), 0.0, dim);
                p.rect_filled(egui::Rect::from_min_max(egui::pos2(rect.min.x, sel.bottom()), rect.max), 0.0, dim);
                p.rect_filled(
                    egui::Rect::from_min_max(egui::pos2(rect.min.x, sel.top()), egui::pos2(sel.left(), sel.bottom())),
                    0.0,
                    dim,
                );
                p.rect_filled(
                    egui::Rect::from_min_max(egui::pos2(sel.right(), sel.top()), egui::pos2(rect.max.x, sel.bottom())),
                    0.0,
                    dim,
                );
                let thin = egui::Stroke::new(1.0, egui::Color32::from_white_alpha(70));
                for k in 1..3 {
                    let t = k as f32 / 3.0;
                    let x = sel.left() + sel.width() * t;
                    let y = sel.top() + sel.height() * t;
                    p.line_segment([egui::pos2(x, sel.top()), egui::pos2(x, sel.bottom())], thin);
                    p.line_segment([egui::pos2(sel.left(), y), egui::pos2(sel.right(), y)], thin);
                }
                p.rect_stroke(sel, 0.0, egui::Stroke::new(1.5, egui::Color32::WHITE));
                for (fx, fy) in CROP_HANDLES {
                    let pt = egui::pos2(sel.left() + fx * sel.width(), sel.top() + fy * sel.height());
                    let sq = egui::Rect::from_center_size(pt, egui::vec2(9.0, 9.0));
                    p.rect_filled(sq, 0.0, egui::Color32::WHITE);
                    p.rect_stroke(sq, 0.0, egui::Stroke::new(1.0, egui::Color32::from_black_alpha(200)));
                }
                if let Some(full) = &self.full {
                    let (w, h) = ((c.width() * full.w as f32) as u32, (c.height() * full.h as f32) as u32);
                    chip(p, sel.left_top() + egui::vec2(6.0, 6.0), &format!("{w} × {h}"), egui::Align2::LEFT_TOP);
                }
            }

            if !self.crop_mode {
                if let (Some(c), Some(full)) = (self.crop, &self.full) {
                    let (w, h) = ((c.width() * full.w as f32) as u32, (c.height() * full.h as f32) as u32);
                    chip(&painter, area.left_top() + egui::vec2(12.0, 12.0), &tf("Cropped · {0} × {1}", &[w.to_string(), h.to_string()]), egui::Align2::LEFT_TOP);
                }
            }

            // action bar for crop mode
            if self.crop_mode {
                egui::Area::new(egui::Id::new("crop-bar"))
                    .pivot(egui::Align2::CENTER_TOP)
                    .fixed_pos(bar_pos)
                    .order(egui::Order::Foreground)
                    .show(ui.ctx(), |ui| {
                        egui::Frame::none()
                            .fill(SURFACE)
                            .stroke(egui::Stroke::new(1.0, BORDER_STRONG))
                            .rounding(0.0)
                            .inner_margin(egui::Margin::symmetric(14.0, 10.0))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    self.rotate_buttons(ui);
                                    let hint = if self.crop.is_some() {
                                        if self.crop_suggested { t("Suggested frame: adjust it with the handles, then Apply.") } else { t("Drag the handles to adjust, the frame to move it.") }
                                    } else {
                                        t("Draw the area to keep, without the film borders.")
                                    };
                                    ui.label(egui::RichText::new(hint).color(TEXT));
                                    ui.add_space(8.0);
                                    if ui.button(t("Keep all")).on_hover_text(t("Don't crop")).clicked() {
                                        self.crop = None;
                                    }
                                    if ui.button(t("Cancel")).on_hover_text(t("Esc")).clicked() {
                                        self.cancel_crop();
                                    }
                                    let apply = egui::Button::new(
                                        egui::RichText::new(t("Apply")).strong().color(TEXT),
                                    )
                                    .fill(ACCENT_DIM)
                                    .stroke(egui::Stroke::new(1.0, BORDER_STRONG));
                                    if ui.add(apply).on_hover_text(t("Enter")).clicked() {
                                        self.apply_crop();
                                    }
                                });
                            });
                    });
            }

            // crop suggestion: dashed frame, to be confirmed
            if let (Some(sug), false, None) = (self.suggestion, self.crop_mode, self.crop) {
                let sel = egui::Rect::from_min_max(norm_to_pos(rect, sug.min), norm_to_pos(rect, sug.max));
                let stroke = egui::Stroke::new(1.5, TEXT);
                let pts = [sel.left_top(), sel.right_top(), sel.right_bottom(), sel.left_bottom(), sel.left_top()];
                painter.extend(egui::Shape::dashed_line(&pts, stroke, 7.0, 5.0));
                egui::Area::new(egui::Id::new("suggest-bar"))
                    .pivot(egui::Align2::CENTER_TOP)
                    .fixed_pos(bar_pos)
                    .order(egui::Order::Foreground)
                    .show(ui.ctx(), |ui| {
                        egui::Frame::none()
                            .fill(SURFACE)
                            .stroke(egui::Stroke::new(1.0, BORDER_STRONG))
                            .inner_margin(egui::Margin::symmetric(14.0, 10.0))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    self.rotate_buttons(ui);
                                    ui.label(egui::RichText::new(t("Suggested crop for this image")).color(TEXT));
                                    ui.add_space(8.0);
                                    if ui.button(t("Ignore")).clicked() {
                                        self.ignore_suggestion();
                                    }
                                    if ui.button(t("Fit")).on_hover_text(t("Edit the suggested frame before applying it")).clicked() {
                                        self.adjust_suggestion();
                                    }
                                    let apply = egui::Button::new(egui::RichText::new(t("Apply")).strong().color(TEXT))
                                        .fill(ACCENT_DIM)
                                        .stroke(egui::Stroke::new(1.0, BORDER_STRONG));
                                    if ui.add(apply).on_hover_text(t("Enter")).clicked() {
                                        self.apply_suggestion();
                                    }
                                });
                            });
                    });
            }

            chip(
                &painter,
                rect.left_bottom() + egui::vec2(8.0, -8.0),
                if self.view == View::Negative { t("ORIGINAL") } else { t("CONVERTED") },
                egui::Align2::LEFT_BOTTOM,
            );
        });
    }

    /// Welcome screen: no image open.
    fn empty_state(&mut self, ui: &mut egui::Ui, area: egui::Rect) {
        let c = area.center();
        let painter = ui.painter();
        // pictogram: a film frame drawn in outline
        let icon =
            egui::Rect::from_center_size(egui::pos2(c.x, c.y - 70.0), egui::vec2(88.0, 62.0));
        painter.rect_stroke(icon, 0.0, egui::Stroke::new(2.0, BORDER_STRONG));
        for k in 0..5 {
            let x = icon.left() + 12.0 + k as f32 * 16.0;
            painter.rect_filled(
                egui::Rect::from_center_size(egui::pos2(x, icon.top() + 8.0), egui::vec2(7.0, 5.0)),
                0.0,
                BORDER_STRONG,
            );
            painter.rect_filled(
                egui::Rect::from_center_size(
                    egui::pos2(x, icon.bottom() - 8.0),
                    egui::vec2(7.0, 5.0),
                ),
                0.0,
                BORDER_STRONG,
            );
        }
        painter.circle_stroke(icon.center(), 12.0, egui::Stroke::new(2.0, ACCENT));

        if self.busy {
            painter.text(
                egui::pos2(c.x, c.y + 4.0),
                egui::Align2::CENTER_CENTER,
                t("Loading scan…"),
                egui::FontId::proportional(20.0),
                TEXT,
            );
            ui.put(
                egui::Rect::from_center_size(egui::pos2(c.x, c.y + 44.0), egui::vec2(28.0, 28.0)),
                egui::Spinner::new(),
            );
            return;
        }
        painter.text(
            egui::pos2(c.x, c.y + 4.0),
            egui::Align2::CENTER_CENTER,
            t("Open a negative scan"),
            egui::FontId::proportional(22.0),
            TEXT,
        );
        painter.text(
            egui::pos2(c.x, c.y + 32.0),
            egui::Align2::CENTER_CENTER,
            t("Drag files into the window, or browse your folders."),
            egui::FontId::proportional(14.0),
            MUTED,
        );
        let btn_rect =
            egui::Rect::from_center_size(egui::pos2(c.x, c.y + 76.0), egui::vec2(190.0, 36.0));
        let btn = egui::Button::new(egui::RichText::new(t("Open a scan…")).strong().color(TEXT))
            .fill(CONTROL)
            .stroke(egui::Stroke::new(1.0, BORDER_STRONG));
        if ui.put(btn_rect, btn).clicked() {
            self.open_dialog();
        }
        ui.painter().text(
            egui::pos2(c.x, c.y + 116.0),
            egui::Align2::CENTER_CENTER,
            t("RAW (RAF, NEF, CR3, ARW, DNG…)  ·  16-bit TIFF  ·  JPEG"),
            egui::FontId::proportional(12.0),
            egui::Color32::from_rgb(110, 114, 124),
        );
    }
}

// -------------------------------------------------------------------------
// Theme and components
// -------------------------------------------------------------------------

const ACCENT: egui::Color32 = egui::Color32::from_rgb(226, 226, 229);
const ACCENT_DIM: egui::Color32 = egui::Color32::from_rgb(78, 78, 83);
const CANVAS: egui::Color32 = egui::Color32::from_rgb(14, 14, 15);
const SURFACE: egui::Color32 = egui::Color32::from_rgb(27, 27, 29);
const CONTROL: egui::Color32 = egui::Color32::from_rgb(43, 43, 46);
const BORDER: egui::Color32 = egui::Color32::from_rgb(40, 40, 43);
const BORDER_STRONG: egui::Color32 = egui::Color32::from_rgb(78, 78, 83);
const MUTED: egui::Color32 = egui::Color32::from_rgb(138, 138, 144);
const TEXT: egui::Color32 = egui::Color32::from_rgb(214, 214, 217);

fn apply_theme(ctx: &egui::Context) {
    // Curve is dark whatever the system theme: set_visuals / style_mut only
    // change the current theme, so a Mac in light mode would otherwise get
    // egui's light style (white buttons)
    ctx.set_theme(egui::Theme::Dark);
    let mut v = egui::Visuals::dark();
    v.panel_fill = SURFACE;
    v.window_fill = SURFACE;
    v.extreme_bg_color = CANVAS;
    v.faint_bg_color = egui::Color32::from_rgb(32, 32, 34);
    v.override_text_color = Some(TEXT);
    v.selection.bg_fill = ACCENT_DIM;
    v.selection.stroke = egui::Stroke::new(1.0, ACCENT);
    v.hyperlink_color = ACCENT;
    v.window_rounding = egui::Rounding::ZERO;
    v.menu_rounding = egui::Rounding::ZERO;
    v.popup_shadow = egui::epaint::Shadow::NONE;
    v.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0, BORDER);
    for (w, fill) in [
        (&mut v.widgets.inactive, CONTROL),
        (&mut v.widgets.hovered, egui::Color32::from_rgb(56, 56, 60)),
        (&mut v.widgets.active, egui::Color32::from_rgb(70, 70, 75)),
        (&mut v.widgets.open, egui::Color32::from_rgb(56, 56, 60)),
    ] {
        w.rounding = egui::Rounding::ZERO;
        w.bg_fill = fill;
        w.weak_bg_fill = fill;
        w.bg_stroke = egui::Stroke::NONE;
    }
    v.widgets.hovered.bg_stroke = egui::Stroke::new(1.0, BORDER_STRONG);
    v.widgets.active.bg_stroke = egui::Stroke::new(1.0, ACCENT);
    ctx.set_visuals(v);

    ctx.style_mut(|s| {
        s.spacing.item_spacing = egui::vec2(8.0, 6.0);
        s.spacing.button_padding = egui::vec2(11.0, 5.0);
        s.spacing.interact_size.y = 26.0;
        s.spacing.combo_width = 120.0;
        use egui::{FontId, TextStyle};
        s.text_styles
            .insert(TextStyle::Heading, FontId::proportional(20.0));
        s.text_styles
            .insert(TextStyle::Body, FontId::proportional(13.5));
        s.text_styles
            .insert(TextStyle::Button, FontId::proportional(13.5));
        s.text_styles
            .insert(TextStyle::Small, FontId::proportional(11.5));
        s.text_styles
            .insert(TextStyle::Monospace, FontId::monospace(12.0));
    });
}

/// Collapsible section: title in spaced capitals, thin separator above.
fn section(ui: &mut egui::Ui, title: &str, default_open: bool, add: impl FnOnce(&mut egui::Ui)) {
    ui.add_space(4.0);
    let line = ui.max_rect().width();
    let y = ui.cursor().top();
    ui.painter().line_segment(
        [
            egui::pos2(ui.max_rect().left(), y),
            egui::pos2(ui.max_rect().left() + line, y),
        ],
        egui::Stroke::new(1.0, BORDER),
    );
    ui.add_space(6.0);
    egui::CollapsingHeader::new(
        egui::RichText::new(t(title).to_uppercase())
            .size(11.5)
            .strong()
            .color(MUTED),
    )
    .default_open(default_open)
    .show(ui, |ui| {
        ui.add_space(2.0);
        add(ui);
        ui.add_space(6.0);
    });
}

/// Underlined tabs (CONVERSION / RETOUCH).
fn tabs<T: PartialEq + Copy>(ui: &mut egui::Ui, value: &mut T, options: &[(T, &str)]) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 18.0;
        for (v, label) in options {
            let selected = *value == *v;
            let resp = ui.add(
                egui::Label::new(
                    egui::RichText::new(t(*label))
                        .size(12.0)
                        .strong()
                        .color(if selected { TEXT } else { MUTED }),
                )
                .sense(egui::Sense::click()),
            );
            if selected {
                let r = resp.rect;
                ui.painter().line_segment(
                    [
                        egui::pos2(r.left(), r.bottom() + 3.0),
                        egui::pos2(r.right(), r.bottom() + 3.0),
                    ],
                    egui::Stroke::new(2.0, ACCENT),
                );
            }
            if resp.clicked() {
                *value = *v;
            }
        }
    });
    ui.add_space(4.0);
}

/// "label — control" row for lists and checkboxes.
fn row(ui: &mut egui::Ui, label: &str, add: impl FnOnce(&mut egui::Ui)) {
    ui.horizontal(|ui| {
        ui.allocate_ui_with_layout(
            egui::vec2(104.0, 24.0),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.label(egui::RichText::new(t(label)).color(MUTED));
            },
        );
        add(ui);
    });
}

/// Segmented control (exclusive choice among few options).
fn segmented<T: PartialEq + Copy>(ui: &mut egui::Ui, value: &mut T, options: &[(T, &str)]) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 3.0;
        for (v, label) in options {
            let selected = *value == *v;
            let text = egui::RichText::new(t(*label)).color(if selected {
                egui::Color32::WHITE
            } else {
                MUTED
            });
            let btn = egui::Button::new(text)
                .fill(if selected { ACCENT_DIM } else { CONTROL })
                .min_size(egui::vec2(0.0, 24.0));
            if ui.add(btn).clicked() {
                *value = *v;
            }
        }
    });
}

fn combo<T: PartialEq + Copy>(ui: &mut egui::Ui, id: &str, value: &mut T, options: &[(T, &str)]) {
    combo_reserving(ui, id, value, options, 0.0);
}

/// Combo box filling the row but leaving `reserve` points on its right (for
/// a button that follows it); a long selected label is truncated.
fn combo_reserving<T: PartialEq + Copy>(
    ui: &mut egui::Ui,
    id: &str,
    value: &mut T,
    options: &[(T, &str)],
    reserve: f32,
) {
    let current = options
        .iter()
        .find(|(v, _)| *v == *value)
        .map(|(_, l)| t(*l))
        .unwrap_or("");
    egui::ComboBox::from_id_salt(id)
        .width((ui.available_width() - 8.0 - reserve).max(80.0))
        .truncate()
        .selected_text(current)
        .show_ui(ui, |ui| {
            for (v, label) in options {
                ui.selectable_value(value, *v, t(*label));
            }
        });
}

/// Thin slider: label on the left, track, value on the right. A double-click
/// resets the default value; the track fills from that value.
fn nlp_slider(
    ui: &mut egui::Ui,
    label: &str,
    value: &mut f32,
    range: std::ops::RangeInclusive<f32>,
    default: f32,
    decimals: usize,
    log: bool,
) -> egui::Response {
    let (lo, hi) = (*range.start(), *range.end());
    let (rect, _) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 24.0), egui::Sense::hover());
    let track = egui::Rect::from_min_max(
        egui::pos2(rect.left() + 108.0, rect.top()),
        egui::pos2(rect.right() - 50.0, rect.bottom()),
    );
    let hit = track.expand2(egui::vec2(8.0, 0.0));
    // the id includes the address of the value: several sliders can share a label
    let id = ui.id().with(("nlp", label, value as *const f32 as usize));
    let mut resp = ui.interact(hit, id, egui::Sense::click_and_drag());

    let t_of = |v: f32| -> f32 {
        if log {
            ((v.max(lo).ln() - lo.ln()) / (hi.ln() - lo.ln())).clamp(0.0, 1.0)
        } else {
            ((v - lo) / (hi - lo)).clamp(0.0, 1.0)
        }
    };
    let v_of = |t: f32| -> f32 {
        if log {
            (lo.ln() + t * (hi.ln() - lo.ln())).exp()
        } else {
            lo + t * (hi - lo)
        }
    };

    let mut changed = false;
    if resp.dragged() || resp.clicked() {
        if let Some(pos) = resp.interact_pointer_pos() {
            let t = ((pos.x - track.left()) / track.width()).clamp(0.0, 1.0);
            let p = 10f32.powi(decimals as i32);
            let nv = (v_of(t) * p).round() / p;
            if (nv - *value).abs() > f32::EPSILON {
                *value = nv.clamp(lo, hi);
                changed = true;
            }
        }
    }
    if resp.double_clicked() {
        *value = default;
        changed = true;
    }
    if changed {
        resp.mark_changed();
    }

    let modified = (*value - default).abs() > 10f32.powi(-(decimals as i32)) * 0.5;
    let hovered = resp.hovered() || resp.dragged();
    let p = ui.painter();
    let cy = rect.center().y;
    p.text(
        egui::pos2(rect.left(), cy),
        egui::Align2::LEFT_CENTER,
        t(label),
        egui::FontId::proportional(13.0),
        if hovered { TEXT } else { MUTED },
    );
    p.line_segment(
        [egui::pos2(track.left(), cy), egui::pos2(track.right(), cy)],
        egui::Stroke::new(2.0, egui::Color32::from_rgb(58, 58, 62)),
    );
    let x_default = track.left() + t_of(default.clamp(lo, hi)) * track.width();
    let x_value = track.left() + t_of(*value) * track.width();
    if modified {
        p.line_segment(
            [egui::pos2(x_default, cy), egui::pos2(x_value, cy)],
            egui::Stroke::new(2.0, ACCENT),
        );
    }
    p.line_segment(
        [
            egui::pos2(x_default, cy - 4.0),
            egui::pos2(x_default, cy + 4.0),
        ],
        egui::Stroke::new(1.0, BORDER_STRONG),
    );
    p.circle_filled(
        egui::pos2(x_value, cy),
        if hovered { 6.0 } else { 5.0 },
        if modified {
            ACCENT
        } else {
            egui::Color32::from_rgb(200, 200, 204)
        },
    );
    p.text(
        egui::pos2(rect.right(), cy),
        egui::Align2::RIGHT_CENTER,
        format!("{:.*}", decimals, *value),
        egui::FontId::monospace(12.0),
        if modified { TEXT } else { MUTED },
    );
    resp
}

/// Retouch slider (-100..100 or exposure): default = 0.
fn adjust(
    ui: &mut egui::Ui,
    label: &str,
    value: &mut f32,
    range: std::ops::RangeInclusive<f32>,
    decimals: usize,
) {
    nlp_slider(ui, label, value, range, 0.0, decimals, false);
}

/// RGB histogram of the displayed positive.
fn histogram(ui: &mut egui::Ui, hist: Option<&[[f32; HIST_BINS]; 3]>) {
    let w = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(w, 86.0), egui::Sense::hover());
    let p = ui.painter_at(rect);
    p.rect_filled(rect, 0.0, CANVAS);
    p.rect_stroke(rect, 0.0, egui::Stroke::new(1.0, BORDER));
    for k in 1..4 {
        let x = rect.left() + rect.width() * k as f32 / 4.0;
        p.line_segment(
            [egui::pos2(x, rect.top()), egui::pos2(x, rect.bottom())],
            egui::Stroke::new(1.0, egui::Color32::from_rgb(24, 24, 26)),
        );
    }
    let Some(h) = hist else {
        p.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            t("Histogram"),
            egui::FontId::proportional(12.0),
            MUTED,
        );
        return;
    };
    // normalize on the inner bins: clipping peaks don't squash it
    let max = h
        .iter()
        .flat_map(|c| c[2..HIST_BINS - 2].iter())
        .cloned()
        .fold(1.0f32, f32::max);
    let colors = [
        egui::Color32::from_rgba_unmultiplied(235, 80, 80, 95),
        egui::Color32::from_rgba_unmultiplied(80, 210, 110, 95),
        egui::Color32::from_rgba_unmultiplied(90, 130, 245, 95),
    ];
    let bw = rect.width() / HIST_BINS as f32;
    let inner_h = rect.height() - 6.0;
    for (c, color) in colors.iter().enumerate() {
        for (i, v) in h[c].iter().enumerate() {
            let hh = (v / max).min(1.0) * inner_h;
            if hh >= 0.5 {
                let x = rect.left() + i as f32 * bw;
                p.rect_filled(
                    egui::Rect::from_min_max(
                        egui::pos2(x, rect.bottom() - 3.0 - hh),
                        egui::pos2(x + bw + 0.3, rect.bottom() - 3.0),
                    ),
                    0.0,
                    *color,
                );
            }
        }
    }
}

/// Curve editor: drag a point, drag on empty space to add
/// one, double-click to delete one. The end points only move vertically.
fn curve_editor(ui: &mut egui::Ui, pts: &mut Vec<(f32, f32)>, color: egui::Color32) {
    if pts.len() < 2 {
        *pts = identity_curve();
    }
    let w = ui.available_width().min(300.0);
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, w), egui::Sense::click_and_drag());
    let inner = rect.shrink(10.0);
    let to_screen = |p: (f32, f32)| {
        egui::pos2(
            inner.left() + p.0 * inner.width(),
            inner.bottom() - p.1 * inner.height(),
        )
    };
    let to_norm = |pos: egui::Pos2| {
        (
            ((pos.x - inner.left()) / inner.width()).clamp(0.0, 1.0),
            ((inner.bottom() - pos.y) / inner.height()).clamp(0.0, 1.0),
        )
    };
    let nearest = |pos: egui::Pos2, pts: &Vec<(f32, f32)>| -> Option<usize> {
        pts.iter()
            .enumerate()
            .map(|(i, p)| (i, (to_screen(*p) - pos).length()))
            .filter(|(_, d)| *d <= 10.0)
            .min_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
            .map(|(i, _)| i)
    };

    let id = resp.id.with("curve-drag");
    let mut dragging: Option<usize> = ui
        .memory(|m| m.data.get_temp::<Option<usize>>(id))
        .flatten();
    if resp.drag_started() {
        if let Some(origin) = ui.input(|i| i.pointer.press_origin()) {
            dragging = nearest(origin, pts).or_else(|| {
                let (x, y) = to_norm(origin);
                let at = pts
                    .iter()
                    .position(|p| p.0 > x)
                    .unwrap_or(pts.len() - 1)
                    .max(1);
                pts.insert(at, (x, y));
                Some(at)
            });
        }
    }
    if resp.dragged() {
        if let (Some(i), Some(pos)) = (dragging, resp.interact_pointer_pos()) {
            if i < pts.len() {
                let (x, y) = to_norm(pos);
                let last = pts.len() - 1;
                let x = if i == 0 || i == last {
                    pts[i].0
                } else {
                    x.max(pts[i - 1].0 + 0.01).min(pts[i + 1].0 - 0.01)
                };
                pts[i] = (x, y);
            }
        }
    }
    if resp.double_clicked() {
        if let Some(pos) = resp.interact_pointer_pos() {
            if let Some(i) = nearest(pos, pts) {
                if i != 0 && i != pts.len() - 1 {
                    pts.remove(i);
                }
            }
        }
    }
    if resp.drag_stopped() {
        dragging = None;
    }
    ui.memory_mut(|m| m.data.insert_temp(id, dragging));

    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 0.0, CANVAS);
    painter.rect_stroke(rect, 0.0, egui::Stroke::new(1.0, BORDER));
    for k in 1..4 {
        let t = k as f32 / 4.0;
        let g = egui::Stroke::new(1.0, egui::Color32::from_rgb(28, 28, 31));
        painter.line_segment([to_screen((t, 0.0)), to_screen((t, 1.0))], g);
        painter.line_segment([to_screen((0.0, t)), to_screen((1.0, t))], g);
    }
    painter.line_segment(
        [to_screen((0.0, 0.0)), to_screen((1.0, 1.0))],
        egui::Stroke::new(1.0, BORDER_STRONG),
    );
    let lut = monotone_lut(pts, 128);
    let line: Vec<egui::Pos2> = (0..lut.len())
        .map(|k| to_screen((k as f32 / (lut.len() - 1) as f32, lut[k])))
        .collect();
    painter.add(egui::Shape::line(line, egui::Stroke::new(1.8, color)));
    for (i, p) in pts.iter().enumerate() {
        let active = dragging == Some(i);
        painter.circle(
            to_screen(*p),
            if active { 6.0 } else { 5.0 },
            if active { color } else { CANVAS },
            egui::Stroke::new(1.6, color),
        );
    }
}

/// Folder where imported presets are kept from one session to the next.
/// Temporary folder for generated JPGs (emptied at startup).
fn generated_dir() -> PathBuf {
    std::env::temp_dir().join("curve").join("generated")
}

/// Copies the presets from the old name (negfix) to the current folder, once.
fn migrate_old_presets() {
    let Some(new_dir) = presets_dir() else { return };
    let Some(base) = new_dir
        .parent()
        .and_then(|p| p.parent())
        .map(|p| p.to_path_buf())
    else {
        return;
    };
    let old_dir = base.join("negfix").join("presets");
    if new_dir.exists() || !old_dir.is_dir() {
        return;
    }
    let _ = std::fs::create_dir_all(&new_dir);
    if let Ok(entries) = std::fs::read_dir(&old_dir) {
        for e in entries.filter_map(|e| e.ok()) {
            let _ = std::fs::copy(e.path(), new_dir.join(e.file_name()));
        }
    }
}

/// Width a button with this label takes, spacing included: room to keep
/// on a row for it.
fn button_width(ui: &egui::Ui, label: &str) -> f32 {
    let text_w = ui.fonts(|f| {
        f.layout_no_wrap(
            label.to_string(),
            egui::TextStyle::Button.resolve(ui.style()),
            egui::Color32::WHITE,
        )
        .size()
        .x
    });
    text_w + 2.0 * ui.spacing().button_padding.x + ui.spacing().item_spacing.x
}

/// Folder of the saved conversion presets.
fn conv_presets_dir() -> Option<PathBuf> {
    presets_dir().and_then(|p| p.parent().map(|b| b.join("conversion-presets")))
}

/// File name for a preset: its name with the characters file systems
/// refuse replaced (the name itself is stored inside the file).
fn file_stem_for(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| {
            if c.is_control() || "/\\:*?\"<>|".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    let s = s.trim().trim_matches('.').to_string();
    if s.is_empty() {
        "preset".into()
    } else {
        s.chars().take(80).collect()
    }
}

/// Deletes a file only if it is directly inside `dir`.
fn remove_owned_file(path: &std::path::Path, dir: &std::path::Path) {
    if path.parent() == Some(dir) {
        let _ = std::fs::remove_file(path);
    }
}

fn read_conv_preset(path: &std::path::Path) -> Result<ConvPreset, String> {
    let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    if size > conv_preset::MAX_BYTES {
        return Err("File too large to be a conversion preset.".into());
    }
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let (name, s) = conv_preset::parse(&text, &Settings::default())?;
    Ok(ConvPreset {
        name,
        path: path.to_path_buf(),
        body: conv_preset::body(&s),
        text,
    })
}

fn load_conv_presets() -> Vec<ConvPreset> {
    let Some(dir) = conv_presets_dir() else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<ConvPreset> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some(conv_preset::EXTENSION))
        .filter_map(|p| read_conv_preset(&p).ok())
        .collect();
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    out
}

fn presets_dir() -> Option<PathBuf> {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("curve").join("presets"))
}

fn decode_text(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let u: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&u)
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    }
}

/// Destination in the presets folder: keeps the file name, adds -2, -3… when another
/// file already has it. Returns `src` itself when it already lives there.
fn unique_preset_path(
    dir: &std::path::Path,
    file: &std::ffi::OsStr,
    src: &std::path::Path,
) -> PathBuf {
    let first = dir.join(file);
    if first == src || !first.exists() {
        return first;
    }
    let f = std::path::Path::new(file);
    let stem = f
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let ext = f
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    (2..1000)
        .map(|i| dir.join(format!("{stem}-{i}{ext}")))
        .find(|p| !p.exists())
        .unwrap_or(first)
}

/// Deletes a preset file only if it is inside Curve's presets folder: removing a
/// preset from the list must never delete the user's original file.
fn remove_owned_preset_file(path: &std::path::Path) {
    if let Some(dir) = presets_dir() {
        if path.parent() == Some(dir.as_path()) {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn read_preset_file(path: &std::path::Path) -> Result<UserPreset, String> {
    // UTF-16 presets take twice the bytes of the text limit
    let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    if size > 2 * curve_core::MAX_PRESET_BYTES as u64 {
        return Err("File too large to be a Lightroom preset.".into());
    }
    let bytes =
        std::fs::read(path).map_err(|e| tf("can't read the file ({0})", &[e.to_string()]))?;
    let parsed = parse_preset(&decode_text(&bytes))?;
    let name = parsed
        .name
        .filter(|n| !n.trim().is_empty())
        .or_else(|| path.file_stem().map(|s| s.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "Preset".to_string());
    Ok(UserPreset {
        name,
        path: path.to_path_buf(),
        retouch: parsed.retouch,
        ignored: parsed.ignored,
    })
}

fn load_presets() -> Vec<UserPreset> {
    let Some(dir) = presets_dir() else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<UserPreset> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.extension().and_then(|e| e.to_str()).map_or(false, |e| {
                e.eq_ignore_ascii_case("xmp") || e.eq_ignore_ascii_case("lrtemplate")
            })
        })
        .filter_map(|p| read_preset_file(&p).ok())
        .collect();
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    out
}

/// Text chip placed on the image.
fn chip(painter: &egui::Painter, pos: egui::Pos2, text: &str, anchor: egui::Align2) {
    let font = egui::FontId::proportional(11.5);
    let galley = painter.layout_no_wrap(
        text.to_string(),
        font,
        egui::Color32::from_rgb(235, 237, 241),
    );
    let pad = egui::vec2(8.0, 4.0);
    let rect = anchor.anchor_size(pos, galley.size() + pad * 2.0);
    painter.rect_filled(rect, 0.0, egui::Color32::from_black_alpha(185));
    painter.galley(rect.min + pad, galley, egui::Color32::WHITE);
}

/// Graph of the composed curve (film profile × tone), per channel.
fn curve_plot(ui: &mut egui::Ui, luts: &[Vec<f32>; 3]) {
    let w = ui.available_width().min(300.0);
    let (response, painter) = ui.allocate_painter(egui::vec2(w, w * 0.5), egui::Sense::hover());
    let rect = response.rect;
    painter.rect_filled(rect, 0.0, CANVAS);
    painter.rect_stroke(rect, 0.0, egui::Stroke::new(1.0, BORDER));
    let inner = rect.shrink(8.0);
    let to_screen = |x: f32, y: f32| {
        egui::pos2(
            inner.left() + x * inner.width(),
            inner.bottom() - y * inner.height(),
        )
    };
    for k in 1..4 {
        let t = k as f32 / 4.0;
        let g = egui::Stroke::new(1.0, egui::Color32::from_rgb(28, 28, 31));
        painter.line_segment([to_screen(t, 0.0), to_screen(t, 1.0)], g);
        painter.line_segment([to_screen(0.0, t), to_screen(1.0, t)], g);
    }
    painter.line_segment(
        [to_screen(0.0, 0.0), to_screen(1.0, 1.0)],
        egui::Stroke::new(1.0, BORDER_STRONG),
    );
    for (ci, col) in [[255, 100, 100], [100, 220, 130], [110, 150, 255]]
        .iter()
        .enumerate()
    {
        let lut = &luts[ci];
        let pts: Vec<egui::Pos2> = (0..=96)
            .map(|k| {
                let x = k as f32 / 96.0;
                let y =
                    lut[(x * (curve_core::LUT_LEN - 1) as f32).round() as usize].clamp(0.0, 1.0);
                to_screen(x, y)
            })
            .collect();
        painter.add(egui::Shape::line(
            pts,
            egui::Stroke::new(1.6, egui::Color32::from_rgb(col[0], col[1], col[2])),
        ));
    }
}

/// Rectangle of the image fitted to an area, with margin.
/// Height kept under the photo for the crop and suggestion bars.
const BAR_STRIP: f32 = 56.0;

fn fit_rect(area: egui::Rect, tsz: egui::Vec2, margin: f32) -> egui::Rect {
    let avail = area.size() - egui::vec2(2.0 * margin, 2.0 * margin);
    let scale = (avail.x / tsz.x.max(1.0)).min(avail.y / tsz.y.max(1.0));
    egui::Rect::from_center_size(area.center(), tsz * scale)
}

fn norm_to_pos(rect: egui::Rect, n: egui::Pos2) -> egui::Pos2 {
    egui::pos2(
        rect.left() + n.x * rect.width(),
        rect.top() + n.y * rect.height(),
    )
}

fn pos_to_norm(rect: egui::Rect, p: egui::Pos2) -> egui::Pos2 {
    egui::pos2(
        ((p.x - rect.left()) / rect.width()).clamp(0.0, 1.0),
        ((p.y - rect.top()) / rect.height()).clamp(0.0, 1.0),
    )
}

/// Filmstrip thumbnail (the RAW version, being linear, is brightened to be legible).
fn make_thumb(ctx: &egui::Context, full: &Rgb16, path: &std::path::Path) -> egui::TextureHandle {
    let th = curve_io::thumbnail_rgb16(full, 200);
    let is_raw = path
        .extension()
        .and_then(|e| e.to_str())
        .map(curve_io::raw::is_raw_extension)
        .unwrap_or(false);
    let mut rgba = Vec::with_capacity(4 * (th.w as usize) * (th.h as usize));
    for c in th.data.chunks_exact(3) {
        for v in c {
            let x = *v as f32 / 65535.0;
            let x = if is_raw { x.powf(1.0 / 2.2) } else { x };
            rgba.push((x * 255.0).round() as u8);
        }
        rgba.push(255u8);
    }
    ctx.load_texture(
        format!("thumb-{}", path.display()),
        egui::ColorImage::from_rgba_unmultiplied([th.w as usize, th.h as usize], &rgba),
        egui::TextureOptions::default(),
    )
}

impl eframe::App for CurveApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        while let Ok(res) = self.rx.try_recv() {
            match res {
                JobResult::Loaded {
                    path,
                    full,
                    load_secs,
                } => {
                    let full = Arc::new(full);
                    let thumb = make_thumb(ctx, &full, &path);
                    let origin = match self.pending_positive.take() {
                        Some((p, o)) if p == path => Some(o),
                        other => {
                            self.pending_positive = other;
                            None
                        }
                    };
                    // no frame suggestion for a generated JPG: it is already cropped
                    let suggestion = if origin.is_some() {
                        None
                    } else {
                        curve_io::autocrop::detect_frame(&full).map(|c| {
                            egui::Rect::from_min_max(egui::pos2(c.x0, c.y0), egui::pos2(c.x1, c.y1))
                        })
                    };
                    // the positive image always opens; otherwise: first image, or last of the queue
                    let activate =
                        self.docs.is_empty() || self.queue.is_empty() || origin.is_some();
                    if activate {
                        self.save_current();
                    }
                    self.docs.push(Doc {
                        path: path.clone(),
                        full: full.clone(),
                        crop: None,
                        suggestion,
                        origin: origin.clone(),
                        spots: Vec::new(),
                        settings: Settings::default(),
                        thumb,
                    });
                    if activate {
                        let i = self.docs.len() - 1;
                        self.load_doc_into_view(i);
                    }
                    self.busy = false;
                    self.status = if origin.is_some() {
                        tf(
                            "Image ready: {0} · Retouch it here, then Export.",
                            &[path
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_default()],
                        )
                    } else {
                        tf(
                            "Loaded in {0}s: {1} · Tip: crop first (Crop) to remove the film borders.",
                            &[format!("{load_secs:.1}"), path.display().to_string()],
                        )
                    };
                    self.start_next();
                }
                JobResult::Preview { src, rendered } => {
                    self.preview_busy = false;
                    // rendered for an image or a crop that is no longer shown: start over
                    let current = self
                        .preview_src
                        .as_ref()
                        .map_or(false, |(_, _, s)| Arc::ptr_eq(s, &src));
                    match rendered {
                        Some(r) if current && self.full.is_some() => self.show_preview(ctx, r),
                        Some(_) => self.dirty = true,
                        None => curve_io::log("preview: render failed"),
                    }
                }
                JobResult::HiRes {
                    gen,
                    edge,
                    rendered,
                } => {
                    self.hires_busy = false;
                    // a result computed for old settings is simply discarded
                    if let (Some(r), true) = (rendered, gen == self.render_gen) {
                        let neg = ctx.load_texture(
                            "curve-hires-negative",
                            egui::ColorImage::from_rgba_unmultiplied([r.w, r.h], &r.neg),
                            egui::TextureOptions::default(),
                        );
                        let pos = ctx.load_texture(
                            "curve-hires-positive",
                            egui::ColorImage::from_rgba_unmultiplied([r.w, r.h], &r.pos),
                            egui::TextureOptions::default(),
                        );
                        self.hires = Some((gen, edge, neg, pos));
                    }
                }
                JobResult::Generated { path, origin } => {
                    self.busy = false;
                    self.pending_positive = Some((path.clone(), origin));
                    self.queue.push_front(path);
                    self.start_next();
                }
                JobResult::Analyzed { text } => {
                    self.busy = false;
                    self.analysis_info = text;
                    self.start_next();
                }
                JobResult::Msg { ok, text } => {
                    self.busy = false;
                    self.status = if ok { text } else { format!("⚠ {text}") };
                    self.start_next();
                }
            }
        }

        self.handle_input(ctx);
        self.top_bar(ctx);
        self.status_bar(ctx);
        self.right_panel(ctx);
        self.filmstrip(ctx);
        self.tools_bar(ctx);
        self.center_panel(ctx);
        self.presets_window(ctx);
        self.save_preset_window(ctx);

        if self.thumb_dirty {
            self.thumb_dirty = false;
            if let (Some(full), Some(d)) = (self.full.clone(), self.docs.get_mut(self.current)) {
                d.thumb = make_thumb(ctx, &full, &d.path);
                d.full = full;
            }
        }

        if self.dirty {
            self.request_preview(ctx);
        }
        self.maybe_request_hires(ctx);
        if self.busy {
            ctx.request_repaint_after(Duration::from_millis(150));
        }
    }
}

/// RAW decoding through the curve.exe binary in a subprocess: neither blocks
/// nor kills the GUI (90 s timeout, kill).
fn decode_raw_via_subprocess(p: &std::path::Path) -> Result<Rgb16, String> {
    let exe_name = if cfg!(windows) { "curve.exe" } else { "curve" };
    let exe = std::env::current_exe()
        .map_err(|e| e.to_string())?
        .with_file_name(exe_name);
    if !exe.exists() {
        // binary missing (partial build): falls back to in-process loading
        return curve_io::load_rgb16(p).map_err(|e| format!("{e}"));
    }
    // transfer file in Curve's own temp folder (cleared at startup), with a name nobody
    // can guess in advance; the decoder refuses to write over an existing file
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let dir = generated_dir().join("decode");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let out = dir.join(format!("{}-{nanos:x}-{seq}.nfrw", std::process::id()));
    let mut cmd = std::process::Command::new(&exe);
    cmd.arg("decode-raw")
        .arg("--out")
        .arg(&out)
        .arg("--")
        .arg(p)
        .stderr(std::process::Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW: no flashing console
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| tf("starting the decoder: {0}", &[e.to_string()]))?;
    // read stderr while the decoder runs, so a full pipe can never block it
    let stderr_reader = child.stderr.take().map(|mut s| {
        std::thread::spawn(move || {
            use std::io::Read;
            let mut txt = String::new();
            let _ = s.read_to_string(&mut txt);
            txt
        })
    });

    let t0 = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let err_txt = stderr_reader
                    .and_then(|h| h.join().ok())
                    .unwrap_or_default();
                curve_io::log(&format!(
                    "subprocess done: {}; stderr: {}",
                    status,
                    if err_txt.trim().is_empty() {
                        "(empty)"
                    } else {
                        err_txt.trim()
                    }
                ));
                if !status.success() {
                    let _ = std::fs::remove_file(&out);
                    return Err(format!(
                        "isolated decoder: {}",
                        if err_txt.trim().is_empty() {
                            format!("failed ({})", status)
                        } else {
                            err_txt.trim().to_string()
                        }
                    ));
                }
                break;
            }
            Ok(None) => {
                if t0.elapsed() > std::time::Duration::from_secs(90) {
                    let _ = child.kill();
                    let _ = std::fs::remove_file(&out);
                    return Err(t("decoding aborted after 90 s (decoder stuck)").to_string());
                }
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
            Err(e) => return Err(tf("waiting for the decoder: {0}", &[e.to_string()])),
        }
    }

    let result =
        curve_io::read_raw16_bin(&out).map_err(|e| tf("decoder output: {0}", &[e.to_string()]));
    let _ = std::fs::remove_file(&out);
    result
}

/// Export of a retouched positive image (JPG or TIFF depending on the extension).
/// Maps the points (whole-image coordinates) into the frame of a cropped area;
/// points outside the frame are discarded.
fn map_spots(spots: &[Spot], crop: Option<egui::Rect>) -> Vec<Spot> {
    let Some(c) = crop else { return spots.to_vec() };
    let (cw, ch) = (c.width(), c.height());
    if cw <= 0.0 || ch <= 0.0 {
        return Vec::new();
    }
    spots
        .iter()
        .filter_map(|s| {
            let (x, y) = ((s.x - c.min.x) / cw, (s.y - c.min.y) / ch);
            ((0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y)).then_some(Spot {
                x,
                y,
                r: s.r / cw,
            })
        })
        .collect()
}

fn export_positive(
    full: &Rgb16,
    crop: Option<curve_io::CropNorm>,
    spots: &[Spot],
    retouch: &Retouch,
    path: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let src: Rgb16 = match crop {
        Some(c) => curve_io::crop_rgb16(full, c),
        None => full.clone(),
    };
    let mut img = Image3::from_rgb16(src.w, src.h, &src.data);
    let rect =
        crop.map(|c| egui::Rect::from_min_max(egui::pos2(c.x0, c.y0), egui::pos2(c.x1, c.y1)));
    heal_spots(&mut img, &map_spots(spots, rect));
    retouch.apply(&mut img);
    curve_io::save_rgb16(
        path,
        &Rgb16 {
            w: img.w,
            h: img.h,
            data: img.to_rgb16(),
        },
    )
}

fn export_sync(
    full: &Rgb16,
    crop: Option<curve_io::CropNorm>,
    opts: ConvertOptions,
    film: Option<&'static FilmProfile>,
    tone: TonePreset,
    look: HueLook,
    retouch: &Retouch,
    path: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let src: Rgb16 = match crop {
        Some(c) => curve_io::crop_rgb16(full, c),
        None => full.clone(),
    };
    // measured on the same reduced image as the preview: what you export is what you saw
    let analysis = film_analysis(&curve_io::thumbnail_rgb16(&src, SOURCE_EDGE), &opts);
    let mut img = Image3::from_rgb16(src.w, src.h, &src.data);
    let mut pipeline = Pipeline::new()
        .push(Box::new(Linearize {
            gamma_in: opts.gamma_in,
        }))
        .push(Box::new(ConvertNegative { opts, analysis }))
        .push(Box::new(HueLookStage { look }));
    if !opts.renders_print() {
        pipeline = pipeline
            .push(Box::new(ToneCurveApply {
                luts: compose_luts(film, tone),
            }))
            .push(Box::new(AutoTone));
    }
    pipeline
        .push(Box::new(EncodeOutput))
        .push(Box::new(RetouchApply {
            settings: retouch.clone(),
        }))
        .execute(&mut img);
    curve_io::save_rgb16(
        path,
        &Rgb16 {
            w: img.w,
            h: img.h,
            data: img.to_rgb16(),
        },
    )
}

/// Icon of the window and the taskbar (the executable's own icon is set in `build.rs`).
fn window_icon() -> egui::IconData {
    eframe::icon_data::from_png_bytes(include_bytes!("../../../assets/icon/curve.png"))
        .unwrap_or_default()
}

fn main() -> Result<(), eframe::Error> {
    i18n::load_pref();
    curve_io::log("GUI: starting");
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        curve_io::log(&format!("PANIC: {info}"));
        default_hook(info);
    }));
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1360.0, 880.0])
            .with_min_inner_size([980.0, 620.0])
            .with_drag_and_drop(true)
            .with_icon(window_icon()),
        ..Default::default()
    };
    eframe::run_native(
        "Curve",
        opts,
        Box::new(|cc| {
            apply_theme(&cc.egui_ctx);
            let _ = std::fs::remove_dir_all(generated_dir());
            migrate_old_presets();
            let mut app = CurveApp::new();
            app.presets = load_presets();
            app.conv_presets = load_conv_presets();
            // files passed as arguments ("Open with")
            for arg in std::env::args().skip(1) {
                app.open_path(PathBuf::from(arg));
            }
            Ok(Box::new(app))
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Gray wedge negative (film border on the first column, unbalanced layers).
    fn gray_wedge_scan() -> Rgb16 {
        let (w, h) = (200u32, 40u32);
        let d_min = [0.25f32, 0.65, 0.90];
        let gamma = [0.68f32, 0.60, 0.52];
        let mut data = Vec::with_capacity((w * h * 3) as usize);
        for _y in 0..h {
            for x in 0..w {
                let log_h = if x < 8 {
                    0.0
                } else {
                    2.1 * (x - 8) as f32 / (w - 9) as f32
                };
                for c in 0..3 {
                    let v = 10f32.powf(-(d_min[c] + gamma[c] * log_h));
                    data.push((v * 65535.0).round() as u16);
                }
            }
        }
        Rgb16 { w, h, data }
    }

    /// One frame of a roll: film base, a scene ramp from `lo` to `hi`
    /// (log10 exposure), then a patch of a fixed exposure shared by the roll.
    fn roll_frame(lo: f32, hi: f32) -> Rgb16 {
        let (w, h) = (160u32, 30u32);
        let d_min = [0.25f32, 0.65, 0.90];
        let gamma = [0.68f32, 0.60, 0.52];
        let mut data = Vec::with_capacity((w * h * 3) as usize);
        for _y in 0..h {
            for x in 0..w {
                let log_h = match x {
                    0..=11 => 0.0,
                    12..=139 => lo + (hi - lo) * (x - 12) as f32 / 127.0,
                    _ => 1.2,
                };
                for c in 0..3 {
                    let v = 10f32.powf(-(d_min[c] + gamma[c] * log_h));
                    data.push((v * 65535.0).round() as u16);
                }
            }
        }
        Rgb16 { w, h, data }
    }

    /// "Print the whole roll alike": every frame gets the same reference,
    /// and a density shared by two very different frames prints the same.
    #[test]
    fn roll_print_shares_the_filtration() {
        let ctx = egui::Context::default();
        let mut app = CurveApp::new();
        for (lo, hi) in [(0.2, 1.3), (1.0, 2.1)] {
            let full = Arc::new(roll_frame(lo, hi));
            let thumb = ctx.load_texture(
                "t",
                egui::ColorImage::from_rgba_unmultiplied([1, 1], &[0, 0, 0, 255]),
                egui::TextureOptions::LINEAR,
            );
            let mut settings = Settings::default();
            settings.detect_border = false;
            app.docs.push(Doc {
                path: PathBuf::from(format!("frame{lo}.tif")),
                full,
                crop: None,
                suggestion: None,
                origin: None,
                spots: Vec::new(),
                settings,
                thumb,
            });
        }
        app.current = 0;
        let s0 = app.docs[0].settings.clone();
        app.apply_settings(&s0);
        app.print.grade = 1.2; // a print setting of the current frame goes to the roll
        app.print_whole_roll();

        let (a, b) = (&app.docs[0].settings, &app.docs[1].settings);
        assert!(a.print_reference.is_some());
        assert_eq!(a.print_reference, b.print_reference);
        assert_eq!(b.inversion, InversionMode::Print);
        assert_eq!(b.print.grade, 1.2);
        assert_eq!(
            app.print_reference, a.print_reference,
            "current view updated"
        );

        // the shared patch prints alike on both frames
        let mut patch = |i: usize| {
            app.load_doc_into_view(i);
            let job = RenderJob {
                positive: false,
                opts: app.params(),
                film: None,
                tone: TonePreset::Print,
                look: HueLook::default(),
                retouch: Retouch::default(),
                spots: Vec::new(),
                crop: None,
                analysis: Arc::new(std::sync::Mutex::new(None)),
            };
            let r = render_preview(&app.docs[i].full, &job, 400);
            let k = 4 * (15 * r.w + r.w - 4);
            [r.pos[k] as i32, r.pos[k + 1] as i32, r.pos[k + 2] as i32]
        };
        let (pa, pb) = (patch(0), patch(1));
        for c in 0..3 {
            assert!((pa[c] - pb[c]).abs() <= 2, "{pa:?} vs {pb:?}");
        }
    }

    /// The preview in Print mode skips the tone curve and auto-tone and
    /// prints a gray wedge as an increasing, neutral ramp.
    #[test]
    fn print_preview_is_neutral_and_increasing() {
        let src = gray_wedge_scan();
        let mut settings = Settings::default();
        settings.inversion = InversionMode::Print;
        let mut app = CurveApp::new();
        app.apply_settings(&settings);
        let opts = ConvertOptions {
            detect_border: false,
            ..app.params()
        };
        assert!(opts.renders_print());
        let job = RenderJob {
            positive: false,
            opts,
            film: None,
            tone: TonePreset::Print,
            look: HueLook::default(),
            retouch: Retouch::default(),
            spots: Vec::new(),
            crop: None,
            analysis: Arc::new(std::sync::Mutex::new(None)),
        };
        let r = render_preview(&src, &job, 400);
        let px = |x: usize| {
            let i = 4 * (20 * r.w + x);
            [r.pos[i] as i32, r.pos[i + 1] as i32, r.pos[i + 2] as i32]
        };
        let mut prev = -1;
        for x in 12..r.w {
            let [cr, cg, cb] = px(x);
            assert!(cg >= prev, "not increasing at x={x}");
            prev = cg;
            if (20..=235).contains(&cg) {
                assert!(
                    (cr - cg).abs() <= 8 && (cb - cg).abs() <= 8,
                    "cast at x={x}: {cr} {cg} {cb}"
                );
            }
        }
        assert!(
            px(12)[1] < 60 && px(r.w - 1)[1] > 180,
            "range {:?} .. {:?}",
            px(12),
            px(r.w - 1)
        );
        // the print measures travel with the cached analysis (preview = export)
        let cached = job.analysis.lock().unwrap();
        assert!(cached.as_ref().unwrap().1.as_ref().unwrap().print.is_some());
    }

    fn close(a: egui::Rect, b: egui::Rect) -> bool {
        (a.min - b.min).length() < 1e-5 && (a.max - b.max).length() < 1e-5
    }

    /// The transformed crop must designate the same pixels as the transformed
    /// image: crop then rotate, or rotate then crop.
    #[test]
    fn crop_follows_the_image() {
        let (w, h) = (8u32, 6u32);
        let data: Vec<u16> = (0..w * h).flat_map(|i| [i as u16; 3]).collect();
        let img = Rgb16 { w, h, data };
        let crop = egui::Rect::from_min_max(egui::pos2(0.25, 0.5), egui::pos2(0.75, 1.0));
        let norm = |r: egui::Rect| curve_io::CropNorm {
            x0: r.min.x,
            y0: r.min.y,
            x1: r.max.x,
            y1: r.max.y,
        };
        for (t, turns) in [
            (Transform::RotateRight, Some(1u8)),
            (Transform::RotateLeft, Some(3)),
            (Transform::Mirror, None),
        ] {
            let apply = |i: &Rgb16| match turns {
                Some(n) => curve_io::rotate_rgb16(i, n),
                None => curve_io::flip_horizontal_rgb16(i),
            };
            let crop_then_transform = apply(&curve_io::crop_rgb16(&img, norm(crop)));
            let transform_then_crop = curve_io::crop_rgb16(&apply(&img), norm(t.map_rect(crop)));
            assert_eq!(crop_then_transform.data, transform_then_crop.data, "{t:?}");
        }
    }

    #[test]
    fn dragging_a_handle_moves_only_its_edges() {
        let orig = egui::Rect::from_min_max(egui::pos2(0.2, 0.2), egui::pos2(0.8, 0.8));
        // handle 4 = bottom-right corner: the left and top edges don't move
        let r = apply_crop_drag(CropDrag::Resize { handle: 4, orig }, egui::pos2(0.9, 0.95));
        assert_eq!((r.min.x, r.min.y, r.max.x, r.max.y), (0.2, 0.2, 0.9, 0.95));
        // handle 3 = middle of the right side: the height doesn't change
        let r = apply_crop_drag(CropDrag::Resize { handle: 3, orig }, egui::pos2(0.5, 0.1));
        assert_eq!((r.min.y, r.max.y, r.max.x), (0.2, 0.8, 0.5));
        // the frame can't be flipped: minimum size kept
        let r = apply_crop_drag(CropDrag::Resize { handle: 4, orig }, egui::pos2(0.0, 0.0));
        assert!(
            r.width() >= 0.0199 && r.height() >= 0.0199 && r.min == orig.min,
            "{r:?}"
        );
    }

    #[test]
    fn moving_the_crop_keeps_it_inside_the_image() {
        let orig = egui::Rect::from_min_max(egui::pos2(0.2, 0.2), egui::pos2(0.6, 0.5));
        let start = egui::pos2(0.4, 0.3);
        let r = apply_crop_drag(CropDrag::Move { start, orig }, egui::pos2(2.0, -2.0));
        assert!(
            (r.width() - 0.4).abs() < 1e-6 && (r.height() - 0.3).abs() < 1e-6,
            "the size doesn't change"
        );
        assert!(
            (r.max.x - 1.0).abs() < 1e-6 && r.min.y.abs() < 1e-6,
            "stuck to the edge: {r:?}"
        );
        let r = apply_crop_drag(CropDrag::New(egui::pos2(0.7, 0.7)), egui::pos2(0.3, 0.4));
        assert_eq!((r.min.x, r.min.y, r.max.x, r.max.y), (0.3, 0.4, 0.7, 0.7));
    }

    #[test]
    fn crop_hit_finds_handles_before_the_inside() {
        let rect = egui::Rect::from_min_max(egui::pos2(100.0, 100.0), egui::pos2(500.0, 400.0));
        let crop = Some(egui::Rect::from_min_max(
            egui::pos2(0.25, 0.25),
            egui::pos2(0.75, 0.75),
        ));
        // top-left corner of the frame: (200, 175)
        assert!(matches!(
            crop_hit(rect, crop, egui::pos2(203.0, 178.0)),
            CropHit::Handle(0)
        ));
        assert!(matches!(
            crop_hit(rect, crop, egui::pos2(300.0, 250.0)),
            CropHit::Inside
        ));
        assert!(matches!(
            crop_hit(rect, crop, egui::pos2(120.0, 120.0)),
            CropHit::Outside
        ));
        assert!(matches!(
            crop_hit(rect, None, egui::pos2(300.0, 250.0)),
            CropHit::Outside
        ));
    }

    #[test]
    fn spots_follow_the_crop() {
        let spots = [
            Spot {
                x: 0.5,
                y: 0.5,
                r: 0.02,
            },
            Spot {
                x: 0.05,
                y: 0.05,
                r: 0.02,
            }, // outside the frame
        ];
        assert_eq!(map_spots(&spots, None).len(), 2);
        let crop = egui::Rect::from_min_max(egui::pos2(0.25, 0.25), egui::pos2(0.75, 0.75));
        let m = map_spots(&spots, Some(crop));
        assert_eq!(m.len(), 1, "the spot outside the frame is discarded");
        assert!((m[0].x - 0.5).abs() < 1e-6 && (m[0].y - 0.5).abs() < 1e-6);
        assert!(
            (m[0].r - 0.04).abs() < 1e-6,
            "the radius (fraction of width) follows the frame zoom"
        );
    }

    #[test]
    fn four_rotations_restore_the_crop() {
        let crop = egui::Rect::from_min_max(egui::pos2(0.1, 0.2), egui::pos2(0.6, 0.9));
        let mut r = crop;
        for _ in 0..4 {
            r = Transform::RotateRight.map_rect(r);
        }
        assert!(close(r, crop));
        assert!(close(
            Transform::RotateLeft.map_rect(Transform::RotateRight.map_rect(crop)),
            crop
        ));
        assert!(close(
            Transform::Mirror.map_rect(Transform::Mirror.map_rect(crop)),
            crop
        ));
    }
}
