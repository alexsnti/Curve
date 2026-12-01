//! curve-gui : aperçu interactif de conversion négatif -> positif.

// version release sous Windows : pas de fenêtre de console derrière l'interface
#![cfg_attr(all(not(debug_assertions), target_os = "windows"), windows_subsystem = "windows")]

mod i18n;

use i18n::{t, tf};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::Duration;

use eframe::egui;

use curve_core::{
    compose_luts, film_profile, AutoTone, ColorModel, ConvertNegative, ConvertOptions, EncodeOutput, FilmProfile,
    Image3, InversionMode, LAST_ANALYSIS, Linearize, Pipeline, SCANNER_PRESETS, ToneCurveApply,
    TonePreset, WBMode, FILM_PROFILES,
};
use curve_core::{heal_spots, identity_curve, monotone_lut, parse_preset, Retouch, RetouchApply, Spot, HSL_BANDS};
use curve_io::Rgb16;

const PREVIEW_EDGE: u32 = 720;
/// Taille de l'image affichée par le pinceau correcteur (assez grande pour viser une poussière).
const SPOT_EDGE: u32 = 3000;

/// Poignées du cadre : 4 coins et 4 milieux de côté, en fractions (x, y) du cadre.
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

/// Geste en cours sur le cadre de recadrage.
#[derive(Debug, Clone, Copy)]
enum CropDrag {
    /// Nouveau tracé depuis ce point (coordonnées normalisées).
    New(egui::Pos2),
    /// Déplacement du cadre entier.
    Move { start: egui::Pos2, orig: egui::Rect },
    /// Redimensionnement par la poignée `handle`.
    Resize { handle: usize, orig: egui::Rect },
}

enum CropHit {
    Handle(usize),
    Inside,
    Outside,
}

/// Que touche le pointeur ? `rect` est l'image à l'écran, `crop` le cadre normalisé.
fn crop_hit(rect: egui::Rect, crop: Option<egui::Rect>, pos: egui::Pos2) -> CropHit {
    let Some(c) = crop else { return CropHit::Outside };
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

/// Nouveau cadre normalisé après un geste, `p` étant la position actuelle du pointeur (0..1).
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

/// Tout ce qu'il faut pour calculer un aperçu, hors du fil de l'interface.
#[derive(Clone)]
struct RenderJob {
    positive: bool,
    opts: ConvertOptions,
    film: Option<&'static FilmProfile>,
    tone: TonePreset,
    retouch: Retouch,
    spots: Vec<Spot>,
    crop: Option<egui::Rect>,
}

/// Aperçu calculé : pixels RGBA du négatif et du positif, histogramme du positif.
struct Rendered {
    w: usize,
    h: usize,
    neg: Vec<u8>,
    pos: Vec<u8>,
    hist: Box<[[f32; HIST_BINS]; 3]>,
}

/// Calcule l'aperçu d'une image à la taille `edge` (plus grand côté, en pixels).
fn render_preview(full: &Rgb16, job: &RenderJob, edge: u32) -> Rendered {
    // recadrage AVANT miniature ET analyse : l'image analysée est la zone conservée
    let th = match job.crop {
        Some(c) => {
            let cr = curve_io::CropNorm { x0: c.min.x, y0: c.min.y, x1: c.max.x, y1: c.max.y };
            curve_io::thumbnail_rgb16(&curve_io::crop_rgb16(full, cr), edge)
        }
        None => curve_io::thumbnail_rgb16(full, edge),
    };
    let (w, h) = (th.w as usize, th.h as usize);
    let n = w * h;

    // négatif : valeurs d'origine, affichage brut
    let mut neg = Vec::with_capacity(4 * n);
    for c in th.data.chunks_exact(3) {
        neg.extend_from_slice(&[(c[0] >> 8) as u8, (c[1] >> 8) as u8, (c[2] >> 8) as u8, 255]);
    }

    let mut img = Image3::from_rgb16(th.w, th.h, &th.data);
    if job.positive {
        // image positive (JPG généré) : poussières puis retouche, sans reconvertir
        if !job.spots.is_empty() {
            heal_spots(&mut img, &map_spots(&job.spots, job.crop));
        }
        Pipeline::new().push(Box::new(RetouchApply { settings: job.retouch.clone() })).execute(&mut img);
    } else {
        let opts = job.opts;
        Pipeline::new()
            .push(Box::new(Linearize { gamma_in: opts.gamma_in }))
            .push(Box::new(ConvertNegative { opts }))
            .push(Box::new(ToneCurveApply { luts: compose_luts(job.film, job.tone) }))
            .push(Box::new(AutoTone))
            .push(Box::new(EncodeOutput))
            .execute(&mut img);
    }
    let u16 = img.to_rgb16();
    let mut hist = Box::new([[0f32; HIST_BINS]; 3]);
    let mut pos = Vec::with_capacity(4 * n);
    for px in u16.chunks_exact(3) {
        for c in 0..3 {
            hist[c][(px[c] >> 9) as usize] += 1.0;
        }
        pos.extend_from_slice(&[(px[0] >> 8) as u8, (px[1] >> 8) as u8, (px[2] >> 8) as u8, 255]);
    }
    Rendered { w, h, neg, pos, hist }
}

/// Onglet actif du panneau de droite.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Tab {
    Conversion,
    Retouche,
}

/// Vue du centre : positif, négatif ou les deux côte à côte.
#[derive(Debug, Clone, Copy, PartialEq)]
enum View {
    Positive,
    Negative,
    Split,
}

/// Tous les réglages d'une image (conversion + retouche).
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
    retouch: Retouch,
    /// Nom du preset choisi dans l'onglet Retouche (None = aucun).
    preset: Option<String>,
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
            inversion: InversionMode::Density,
            auto_tone: true,
            white_q: 0.99,
            black_q: 0.002,
            retouch: Retouch::default(),
            preset: None,
        }
    }
}

/// Une image ouverte dans la session (entrée de la pellicule).
struct Doc {
    path: PathBuf,
    full: Arc<Rgb16>,
    crop: Option<egui::Rect>,
    /// Cadre suggéré à l'import (pas appliqué tant que l'utilisateur ne valide pas).
    suggestion: Option<egui::Rect>,
    /// Pour une image positive (JPG généré) : le négatif d'où elle vient.
    origin: Option<PathBuf>,
    /// Points corrigés (poussières), en coordonnées de l'image entière.
    spots: Vec<Spot>,
    settings: Settings,
    thumb: egui::TextureHandle,
}

const HIST_BINS: usize = 128;

/// Preset de retouche importé (fichier .xmp ou .lrtemplate).
#[derive(Debug, Clone)]
struct UserPreset {
    name: String,
    path: PathBuf,
    retouch: Retouch,
    ignored: Vec<&'static str>,
}

/// Transformation géométrique de l'image source.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Transform {
    RotateLeft,
    RotateRight,
    Mirror,
}

impl Transform {
    /// Point normalisé (0..1) de l'ancienne orientation -> nouvelle orientation.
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
    Loaded { path: PathBuf, full: Rgb16, load_secs: f32 },
    /// Aperçu haute résolution calculé en arrière-plan (None : le calcul a échoué).
    HiRes { gen: u64, edge: u32, rendered: Option<Rendered> },
    /// JPG généré depuis un négatif : à ouvrir comme image positive.
    Generated { path: PathBuf, origin: PathBuf },
    Analyzed { text: String },
   Msg { ok: bool, text: String },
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
    film_id: &'static str, // "none" ou id de FILM_PROFILES
    detect_border: bool,
    inversion: InversionMode,
    auto_tone: bool,
    analysis_info: String,
    crop_mode: bool,
    crop: Option<egui::Rect>, // normalisé 0..1 sur l'image complète
    crop_before: Option<egui::Rect>, // recadrage en vigueur avant d'entrer en mode Recadrer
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
    curve_channel: usize,
    hsl_band: usize,
    docs: Vec<Doc>,
    current: usize,
    queue: VecDeque<PathBuf>,
    clipboard: Option<Settings>,
    hist: Option<Box<[[f32; HIST_BINS]; 3]>>,
    thumb_dirty: bool,
    preset_sel: Option<String>,
    show_presets: bool,
    suggestion: Option<egui::Rect>,
    /// JPG en cours d'ouverture après génération : (fichier, négatif d'origine).
    pending_positive: Option<(PathBuf, PathBuf)>,
    crop_drag: Option<CropDrag>,
    /// Le cadre en cours d'édition vient de la détection automatique.
    crop_suggested: bool,
    /// Pinceau correcteur : points corrigés de l'image courante, mode actif, taille du pinceau (px écran).
    spots: Vec<Spot>,
    spot_mode: bool,
    brush: f32,
    zoom: f32,
    pan: egui::Vec2,
    spot_base: Option<Image3>,
    spot_img: Option<Image3>,
    spot_tex: Option<egui::TextureHandle>,
    spot_dirty: bool,
    /// Numéro de l'aperçu courant : change à chaque recalcul.
    render_gen: u64,
    /// Aperçu haute résolution (génération, taille, négatif, positif), valable pour `render_gen`.
    hires: Option<(u64, u32, egui::TextureHandle, egui::TextureHandle)>,
    hires_busy: bool,
    /// Dernier changement d'aperçu ou de zoom : la haute résolution attend que ça se stabilise.
    last_change: std::time::Instant,
    /// Plus grand côté de l'image à l'écran, en pixels réels.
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
            inversion: InversionMode::Density,
            auto_tone: true,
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
            status: "Aucun fichier ouvert.".to_string(),
            dirty: false,
            retouch: Retouch::default(),
            tab: Tab::Conversion,
            presets: Vec::new(),
            preset_notice: String::new(),
            curve_channel: 0,
            hsl_band: 0,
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
            hires: None,
            hires_busy: false,
            last_change: std::time::Instant::now(),
            disp_px: 0.0,
        }
    }

    fn is_positive(&self) -> bool {
        self.docs.get(self.current).map_or(false, |d| d.origin.is_some())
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
            ..Default::default()
        }
    }

    fn render_job(&self) -> RenderJob {
        RenderJob {
            positive: self.is_positive(),
            opts: self.params(),
            film: self.film(),
            tone: self.tone,
            retouch: self.retouch.clone(),
            spots: self.spots.clone(),
            // pendant le tracé du recadrage, on affiche l'image ENTIÈRE pour pouvoir tracer
            crop: self.crop.filter(|_| !self.crop_mode),
        }
    }

    /// Textures à afficher : la haute résolution si elle correspond à l'aperçu courant.
    fn display_textures(&self) -> (Option<egui::TextureHandle>, Option<egui::TextureHandle>) {
        match &self.hires {
            Some((gen, _, neg, pos)) if *gen == self.render_gen => (Some(neg.clone()), Some(pos.clone())),
            _ => (self.preview_neg.clone(), self.preview_pos.clone()),
        }
    }

    /// Résolution utile pour l'affichage actuel.
    fn wanted_edge(&self) -> u32 {
        if self.disp_px <= 1000.0 {
            PREVIEW_EDGE
        } else if self.disp_px <= 2200.0 {
            1800
        } else {
            3000
        }
    }

    /// Lance, hors du fil de l'interface, un aperçu plus fin quand l'image est agrandie.
    /// Il n'est demandé qu'une fois le zoom et les réglages stabilisés.
    fn maybe_request_hires(&mut self, ctx: &egui::Context) {
        if self.spot_mode || self.dirty || self.hires_busy {
            return;
        }
        let Some(full) = self.full.clone() else { return };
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
        let (job, gen, tx, ctx) = (self.render_job(), self.render_gen, self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            let rendered = std::panic::catch_unwind(|| render_preview(&full, &job, want)).ok();
            let _ = tx.send(JobResult::HiRes { gen, edge: want, rendered });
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
        self.dirty = true; // image entière pendant le tracé
    }

    /// Garde le tracé (ou l'ancien recadrage si rien n'a été tracé).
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

    /// Revient au recadrage d'avant le tracé.
    fn cancel_crop(&mut self) {
        self.crop_suggested = false;
        self.crop = self.crop_before;
        self.crop_mode = false;
        self.drag_start = None;
        self.dirty = true;
    }

    // ---------------------------------------------------------------------
    // Pinceau correcteur
    // ---------------------------------------------------------------------

    /// Remet à zéro l'état d'affichage du pinceau (sans toucher aux points).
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
        self.dirty = true; // l'aperçu normal reprend, avec les points corrigés
    }

    /// Recalcule l'image corrigée depuis la base : après un retrait ou un effacement.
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

    /// Prépare l'image agrandie et sa texture au besoin.
    fn ensure_spot_view(&mut self, ctx: &egui::Context) {
        if self.spot_base.is_none() {
            let Some(full) = self.full.clone() else { return };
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
                None => self.spot_tex = Some(ctx.load_texture("curve-spots", ci, egui::TextureOptions::LINEAR)),
            }
        }
    }

    /// Zoom (molette, autour du pointeur) et déplacement de l'image. Retourne le rectangle
    /// de l'image à l'écran. `pan_primary` : le glisser du bouton principal déplace l'image
    /// (sinon, bouton du milieu seulement, pour ne pas gêner le tracé du recadrage).
    fn view_transform(&mut self, ctx: &egui::Context, resp: &egui::Response, fit: egui::Rect, pan_primary: bool) -> egui::Rect {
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
        let button = if pan_primary { egui::PointerButton::Primary } else { egui::PointerButton::Middle };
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

    /// Zone centrale en mode pinceau : zoom (molette), déplacement (glisser), clic pour corriger.
    fn spot_canvas(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, area: egui::Rect) {
        self.ensure_spot_view(ctx);
        let Some(tex) = self.spot_tex.clone() else { return };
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

        // clic : nouvelle correction ; clic droit : retire la plus proche
        let to_norm = |p: egui::Pos2| egui::pos2((p.x - rect.left()) / rect.width(), (p.y - rect.top()) / rect.height());
        if resp.clicked() {
            if let Some(pos) = resp.interact_pointer_pos() {
                let n = to_norm(pos);
                if (0.0..=1.0).contains(&n.x) && (0.0..=1.0).contains(&n.y) {
                    let spot = Spot { x: n.x, y: n.y, r: self.brush / rect.width() };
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
                        let c = egui::pos2(rect.left() + s.x * rect.width(), rect.top() + s.y * rect.height());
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

        // points déjà corrigés, et pinceau sous le pointeur
        for s in &self.spots {
            let c = egui::pos2(rect.left() + s.x * rect.width(), rect.top() + s.y * rect.height());
            if area.contains(c) {
                painter.circle_stroke(c, (s.r * rect.width()).max(3.0), egui::Stroke::new(1.0, egui::Color32::from_white_alpha(120)));
            }
        }
        if let Some(h) = ctx.pointer_hover_pos().filter(|p| area.contains(*p)) {
            ctx.set_cursor_icon(egui::CursorIcon::Crosshair);
            painter.circle_stroke(h, self.brush, egui::Stroke::new(1.5, egui::Color32::WHITE));
        }
        chip(
            &painter,
            area.left_bottom() + egui::vec2(12.0, -12.0),
            &tf("Pinceau correcteur · zoom ×{0} · {1} point(s)", &[format!("{:.1}", self.zoom), self.spots.len().to_string()]),
            egui::Align2::LEFT_BOTTOM,
        );
    }

    /// Valide le cadre suggéré à l'import.
    fn apply_suggestion(&mut self) {
        if let Some(r) = self.suggestion.take() {
            self.crop = Some(r);
            self.crop_before = None;
            self.analysis_info.clear();
            self.dirty = true;
            self.status = t("Recadrage suggéré appliqué. Modifiable avec Recadrer.").to_string();
        }
    }

    /// Ouvre la suggestion dans l'éditeur de cadre pour l'ajuster.
    fn adjust_suggestion(&mut self) {
        if let Some(r) = self.suggestion.take() {
            self.enter_crop(); // crop_before = None : Annuler abandonne la suggestion
            self.crop = Some(r);
        }
    }

    /// Écarte la suggestion : l'image garde son cadre entier.
    fn ignore_suggestion(&mut self) {
        self.suggestion = None;
    }

    /// Supprime le recadrage : l'analyse porte à nouveau sur l'image entière.
    fn clear_crop(&mut self) {
        self.crop_suggested = false;
        self.crop = None;
        self.crop_before = None;
        self.analysis_info.clear();
        self.dirty = true;
    }

    /// Applique une transformation géométrique à l'image source. Le
    /// recadrage est converti dans la nouvelle orientation.
    fn transform_full(&mut self, t: Transform) {
        if let Some(full) = &self.full {
            self.full = Some(Arc::new(match t {
                Transform::RotateLeft => curve_io::rotate_rgb16(full, 3),
                Transform::RotateRight => curve_io::rotate_rgb16(full, 1),
                Transform::Mirror => curve_io::flip_horizontal_rgb16(full),
            }));
            // le recadrage suit l'image : mêmes pixels, nouvelles coordonnées
            self.crop = self.crop.map(|c| t.map_rect(c));
            self.crop_before = self.crop_before.map(|c| t.map_rect(c));
            self.suggestion = self.suggestion.map(|c| t.map_rect(c));
            self.drag_start = None;
            self.analysis_info.clear();
            self.dirty = true;
            self.thumb_dirty = true;
        }
    }

    /// Aperçu immédiat, à la taille de base : il reste rapide quel que soit le zoom.
    fn refresh_preview(&mut self, ctx: &egui::Context) {
        let Some(full) = self.full.clone() else { return };
        let r = render_preview(&full, &self.render_job(), PREVIEW_EDGE);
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
        // l'ancienne haute résolution ne correspond plus aux réglages
        self.render_gen += 1;
        self.hires = None;
        self.last_change = std::time::Instant::now();
        self.dirty = false;
    }

    fn open_dialog(&mut self) {
        if let Some(paths) = rfd::FileDialog::new()
            .add_filter(t("Tous les fichiers"), &["*"])
            .pick_files()
        {
            for path in paths {
                self.open_path(path);
            }
        }
    }

    /// Ajoute un scan à la file d'ouverture (dialogue ou glisser-déposer).
    fn open_path(&mut self, path: PathBuf) {
        self.queue.push_back(path);
        self.start_next();
    }

    /// Lance le chargement du prochain fichier de la file, si rien ne tourne.
    fn start_next(&mut self) {
        if !self.busy {
            if let Some(path) = self.queue.pop_front() {
                self.start_load(path);
            }
        }
    }

    /// Charge un scan dans un thread de fond.
    fn start_load(&mut self, path: PathBuf) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.status = t("Chargement…").to_string();
        curve_io::log(&format!("open : {}", path.display()));
        let tx = self.tx.clone();
        let is_raw = std::path::Path::new(&path)
            .extension()
            .and_then(|e| e.to_str())
            .map(curve_io::raw::is_raw_extension)
            .unwrap_or(false);
        std::thread::spawn(move || {
            let t0 = std::time::Instant::now();
            let result = if is_raw {
                // décodage RAW isolé : un sous-process ne peut ni bloquer ni tuer la GUI
                std::panic::catch_unwind(|| decode_raw_via_subprocess(&path))
            } else {
                std::panic::catch_unwind(|| curve_io::load_rgb16(&path).map_err(|e| format!("{e}")))
            };
            let load_secs = t0.elapsed().as_secs_f32();
            curve_io::log(&format!(
                "load fin ({load_secs:.1}s) : {}",
                match &result {
                    Ok(Ok(f)) => format!("OK {}x{}", f.w, f.h),
                    Ok(Err(e)) => format!("erreur : {e}"),
                    Err(_) => "PANIC".into(),
                }
            ));
            let outcome = match result {
                Ok(Ok(full)) => Ok(full),
                Ok(Err(e)) => Err(tf("Chargement ({0}s) : {1}", &[format!("{load_secs:.1}"), e.to_string()])),
                Err(_) => Err(tf("Crash du décodeur ({0}s) : erreur inconnue", &[format!("{load_secs:.1}")])),
            };
            match outcome {
                Ok(full) => {
                    let _ = tx.send(JobResult::Loaded { path: path.clone(), full, load_secs });
                }
                Err(text) => {
                    let _ = tx.send(JobResult::Msg { ok: false, text });
                }
            }
        });
    }

    /// Génère un JPG depuis le négatif converti ; il s'ouvre ensuite en Retouche.
    fn generate_jpg(&mut self) {
        if self.busy || self.full.is_none() || self.is_positive() {
            return;
        }
        let Some(doc) = self.docs.get(self.current) else { return };
        let origin = doc.path.clone();
        let stem = origin.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "image".into());
        // le JPG reste dans le dossier temporaire de l'app, nettoyé à chaque démarrage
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
        let full = self.full.clone().expect("full présent (garde ci-dessus)");
        let crop = self.crop.map(|c| curve_io::CropNorm { x0: c.min.x, y0: c.min.y, x1: c.max.x, y1: c.max.y });
        self.busy = true;
        self.status = t("Préparation de l'image à retoucher…").to_string();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let result = std::panic::catch_unwind(|| export_sync(&full, crop, opts, film, tone, &Retouch::default(), &path))
                .unwrap_or_else(|_| Err(t("crash pendant la génération").into()));
            curve_io::log(&format!("jpg : {:?}", result.as_ref().map(|_| "OK")));
            let _ = tx.send(match result {
                Ok(()) => JobResult::Generated { path, origin },
                Err(e) => JobResult::Msg { ok: false, text: tf("Préparation de l'image : {0}", &[e.to_string()]) },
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
            dialog.set_file_name("retouche.jpg").add_filter("JPEG", &["jpg", "jpeg"]).add_filter("TIFF", &["tif", "tiff"])
        } else {
            dialog.set_file_name("positif.tif").add_filter("TIFF", &["tif", "tiff"])
        };
        if let Some(path) = dialog.save_file() {
            let opts = self.params();
            let film = self.film();
            let tone = self.tone;
            let retouch = self.retouch.clone();
            let spots = self.spots.clone();
            let full = self.full.clone().expect("full présent (garde ci-dessus)");
            let crop = self.crop.map(|c| curve_io::CropNorm { x0: c.min.x, y0: c.min.y, x1: c.max.x, y1: c.max.y });
            self.busy = true;
            self.status = t("Export plein format en cours…").to_string();
            let tx = self.tx.clone();
            std::thread::spawn(move || {
                let result = std::panic::catch_unwind(|| {
                    if positive {
                        export_positive(&full, crop, &spots, &retouch, &path)
                    } else {
                        export_sync(&full, crop, opts, film, tone, &Retouch::default(), &path)
                    }
                })
                    .unwrap_or_else(|_| Err(t("crash pendant l'export").into()));
                curve_io::log(&format!("export : {:?}", result.as_ref().map(|_| "OK")));
                let _ = tx.send(JobResult::Msg {
                    ok: result.is_ok(),
                    text: match result {
                        Ok(()) => tf("Export terminé : {0}", &[path.display().to_string()]),
                        Err(e) => tf("Export : {0}", &[e.to_string()]),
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
        let full = self.full.clone().expect("full présent (garde ci-dessus)");
        let crop = self.crop.map(|c| curve_io::CropNorm { x0: c.min.x, y0: c.min.y, x1: c.max.x, y1: c.max.y });
        self.busy = true;
        self.status = t("Analyse pleine résolution en cours…").to_string();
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
                        text: tf("Analyse {0}×{1} — dmin=[{2}] dmax=[{3}]", &[w.to_string(), h.to_string(), dmin.to_string(), dmax.to_string()]),
                    });
                }
                Err(_) => {
                    let _ = tx.send(JobResult::Msg { ok: false, text: tf("Analyse : crash ({0}s)", &[format!("{secs:.1}")]) });
                }
            }
        });
    }

    // ---------------------------------------------------------------------
    // Interface
    // ---------------------------------------------------------------------

    // ---------------------------------------------------------------------
    // Session : réglages par image, pellicule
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
            retouch: self.retouch.clone(),
            preset: self.preset_sel.clone(),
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
        self.retouch = s.retouch.clone();
        self.preset_sel = s.preset.clone();
        self.dirty = true;
    }

    /// Range l'état courant (image, recadrage, réglages) dans sa fiche.
    fn save_current(&mut self) {
        let settings = self.settings();
        let (crop, full) = (self.crop, self.full.clone());
        if let (Some(full), Some(d)) = (full, self.docs.get_mut(self.current)) {
            d.full = full;
            d.spots = self.spots.clone();
            if self.crop_mode {
                d.crop = self.crop_before;
                d.suggestion = if self.crop_suggested { self.crop } else { self.suggestion };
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
        self.tab = if self.docs[i].origin.is_some() { Tab::Retouche } else { Tab::Conversion };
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
            self.status = t("Aucun fichier ouvert.").to_string();
        } else if i < self.current {
            self.current -= 1;
        } else if i == self.current {
            let ni = self.current.min(self.docs.len() - 1);
            self.load_doc_into_view(ni);
        }
    }

    /// Index de l'image positive générée depuis le négatif `i`.
    fn positive_of(&self, i: usize) -> Option<usize> {
        let path = &self.docs.get(i)?.path;
        self.docs.iter().position(|d| d.origin.as_ref() == Some(path))
    }

    /// Index du négatif d'où vient l'image positive `i`.
    fn origin_of(&self, i: usize) -> Option<usize> {
        let origin = self.docs.get(i)?.origin.as_ref()?;
        self.docs.iter().position(|d| &d.path == origin)
    }

    /// Un clic sur un onglet : bascule vers l'image du bon type.
    fn request_tab(&mut self, wanted: Tab) {
        let cur = self.current;
        match wanted {
            Tab::Retouche => {
                if self.is_positive() {
                    self.tab = Tab::Retouche;
                } else if let Some(i) = self.positive_of(cur) {
                    self.switch_to(i);
                } else {
                    self.tab = Tab::Retouche; // affiche l'invitation à générer le JPG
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
        self.status = t("Réglages copiés.").to_string();
    }

    fn paste_settings(&mut self) {
        if let Some(s) = self.clipboard.clone() {
            self.apply_settings(&s);
            self.status = t("Réglages collés.").to_string();
        }
    }

    /// Applique les réglages de l'image courante à toutes les autres.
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
        self.status = tf("Réglages synchronisés sur {0} autre(s) image(s).", &[n.to_string()]);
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
                        let dest = dir.join(file);
                        // ne jamais copier un fichier sur lui-même (troncature)
                        if dest != path && std::fs::copy(&path, &dest).is_ok() {
                            p.path = dest;
                        }
                    }
                    if !p.ignored.is_empty() {
                        notes.push(tf("« {0} » : non pris en charge : {1}", &[p.name.clone(), p.ignored.iter().map(|x| t(x)).collect::<Vec<_>>().join(", ")]));
                    }
                    self.presets.retain(|q| q.name != p.name);
                    self.presets.push(p);
                    ok += 1;
                }
                Err(e) => notes.push(format!("⚠ {} : {e}", path.display())),
            }
        }
        self.presets.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        self.preset_notice = tf("{0} preset(s) importé(s). {1}", &[ok.to_string(), notes.join(" · ")]).trim().to_string();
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
                self.view = if self.view == View::Negative { View::Positive } else { View::Negative };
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
        // voile « déposer pour ouvrir » pendant un glisser
        if ctx.input(|i| !i.raw.hovered_files.is_empty()) {
            let screen = ctx.screen_rect();
            let painter =
                ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::new("drop-veil")));
            painter.rect_filled(screen, 0.0, egui::Color32::from_rgba_unmultiplied(0, 0, 0, 170));
            painter.rect_stroke(screen.shrink(18.0), 0.0, egui::Stroke::new(2.0, ACCENT));
            painter.text(
                screen.center(),
                egui::Align2::CENTER_CENTER,
                t("Déposer les scans pour les ouvrir"),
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
                    .button(t("Ouvrir…"))
                    .on_hover_text(t("Ouvrir des scans (Ctrl+O) — ou glissez des fichiers dans la fenêtre"))
                    .clicked()
                {
                    self.open_dialog();
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let can = self.full.is_some() && !self.busy && !self.crop_mode;
                    // une seule action principale, selon l'étape en cours
                    if self.is_positive() {
                        let btn = egui::Button::new(egui::RichText::new(t("Exporter")).strong().color(TEXT))
                            .fill(CONTROL)
                            .stroke(egui::Stroke::new(1.0, BORDER_STRONG));
                        if ui.add_enabled(can, btn).on_hover_text(t("Exporter en TIFF ou JPEG (Ctrl+E)")).clicked() {
                            self.export_dialog();
                        }
                    } else {
                        let btn = egui::Button::new(egui::RichText::new(t("Passer à la retouche  ›")).strong().color(TEXT))
                            .fill(CONTROL)
                            .stroke(egui::Stroke::new(1.0, BORDER_STRONG));
                        if ui
                            .add_enabled(can, btn)
                            .on_hover_text(t("Valide la conversion et ouvre l'image positive dans Retoucher (le négatif reste inchangé)"))
                            .clicked()
                        {
                            self.generate_jpg();
                        }
                    }
                    if ui.button(t("Presets…")).on_hover_text(t("Ajouter ou retirer des presets de retouche")).clicked() {
                        self.show_presets = !self.show_presets;
                    }
                    // langue de l'interface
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
                        .on_hover_text(t("Langue"));
                    if i18n::lang() != before {
                        i18n::save_pref();
                    }

                    // fil d'étapes : Recadrer → Convertir → Retoucher → Exporter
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
                    if step(ui, 4, "Exporter", on_positive).clicked() && can {
                        self.export_dialog();
                    }
                    ui.label(egui::RichText::new(t("›")).color(MUTED));
                    if step(ui, 3, "Retoucher", self.tab == Tab::Retouche).clicked() {
                        self.request_tab(Tab::Retouche);
                    }
                    ui.label(egui::RichText::new(t("›")).color(MUTED));
                    if step(ui, 2, "Convertir", self.tab == Tab::Conversion).clicked() {
                        self.request_tab(Tab::Conversion);
                    }
                    ui.label(egui::RichText::new(t("›")).color(MUTED));
                    if step(ui, 1, "Recadrer", self.crop_mode).clicked() && loaded && !self.crop_mode && !on_positive {
                        self.enter_crop();
                    }
                });
            });
        });
    }

    /// Fenêtre de gestion des presets : ajout et retrait. Le choix du preset
    /// se fait dans l'onglet Retouche.
    fn presets_window(&mut self, ctx: &egui::Context) {
        if !self.show_presets {
            return;
        }
        let mut open = true;
        let mut remove = None;
        let mut import = false;
        egui::Window::new(t("Presets"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(380.0)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.set_width(380.0);
                if ui.button(t("Ajouter des presets (.xmp, .lrtemplate)…")).clicked() {
                    import = true;
                }
                ui.add_space(4.0);
                if self.presets.is_empty() {
                    ui.label(egui::RichText::new(t("Aucun preset pour l'instant.")).color(MUTED));
                }
                egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                    for (i, p) in self.presets.iter().enumerate() {
                        ui.horizontal(|ui| {
                            ui.label(p.name.as_str());
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.small_button(t("Retirer")).clicked() {
                                    remove = Some(i);
                                }
                            });
                        });
                        if !p.ignored.is_empty() {
                            ui.label(
                                egui::RichText::new(format!("Non pris en charge : {}", p.ignored.join(", ")))
                                    .small()
                                    .color(MUTED),
                            );
                        }
                        ui.separator();
                    }
                });
                if !self.preset_notice.is_empty() {
                    ui.label(egui::RichText::new(&self.preset_notice).small().color(MUTED));
                }
                ui.label(
                    egui::RichText::new(t("Le preset se choisit ensuite dans l'onglet Retouche.")).small().color(MUTED),
                );
            });
        if import {
            if let Some(paths) = rfd::FileDialog::new().add_filter("Presets", &["xmp", "lrtemplate"]).pick_files() {
                self.import_presets(paths);
            }
        }
        if let Some(i) = remove {
            let p = self.presets.remove(i);
            let _ = std::fs::remove_file(&p.path);
            // les images qui l'utilisaient gardent leurs réglages, sans preset attitré
            if self.preset_sel.as_deref() == Some(p.name.as_str()) {
                self.preset_sel = None;
            }
            for d in self.docs.iter_mut() {
                if d.settings.preset.as_deref() == Some(p.name.as_str()) {
                    d.settings.preset = None;
                }
            }
        }
        if !open {
            self.show_presets = false;
        }
    }

    /// Choisit un preset (ou aucun) pour l'image courante.
    fn select_preset(&mut self, name: Option<String>) {
        self.retouch = match &name {
            Some(n) => self.presets.iter().find(|p| &p.name == n).map(|p| p.retouch.clone()).unwrap_or_default(),
            None => Retouch::default(),
        };
        self.preset_sel = name;
    }

    fn status_bar(&mut self, ctx: &egui::Context) {
        let frame = egui::Frame::none()
            .fill(SURFACE)
            .inner_margin(egui::Margin::symmetric(14.0, 5.0))
            .stroke(egui::Stroke::new(1.0, BORDER));
        egui::TopBottomPanel::bottom("status").frame(frame).show(ctx, |ui| {
            // la droite d'abord : le message de gauche prend la place restante et se tronque
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if !self.queue.is_empty() {
                    ui.label(egui::RichText::new(tf("{0} en attente", &[self.queue.len().to_string()])).small().color(MUTED));
                }
                if !self.analysis_info.is_empty() {
                    ui.label(egui::RichText::new(&self.analysis_info).small().monospace().color(MUTED));
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    if self.busy {
                        ui.spinner();
                    }
                    let warn = self.status.starts_with('⚠');
                    let color = if warn { egui::Color32::from_rgb(240, 120, 100) } else { MUTED };
                    ui.add(egui::Label::new(egui::RichText::new(&self.status).small().color(color)).truncate());
                });
            });
        });
    }

    fn right_panel(&mut self, ctx: &egui::Context) {
        // snapshot avant édition (les tuples de plus de 12 éléments ne se comparent pas)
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
                        if cols[0].add_enabled(has_img, egui::Button::new(egui::RichText::new(t("COPIER")).small()).min_size(egui::vec2(w, h))).clicked() {
                            self.copy_settings();
                        }
                        if cols[1]
                            .add_enabled(has_img && self.clipboard.is_some(), egui::Button::new(egui::RichText::new(t("COLLER")).small()).min_size(egui::vec2(w, h)))
                            .clicked()
                        {
                            self.paste_settings();
                        }
                        if cols[2]
                            .add_enabled(self.docs.len() > 1, egui::Button::new(egui::RichText::new(t("SYNC")).small()).min_size(egui::vec2(w, h)))
                            .on_hover_text(t("Applique les réglages de cette image à toutes les autres"))
                            .clicked()
                        {
                            self.sync_settings();
                        }
                        if cols[3].add_enabled(has_img, egui::Button::new(egui::RichText::new(t("RÉINIT.")).small()).min_size(egui::vec2(w, h))).clicked() {
                            self.reset_all();
                        }
                    });
                });

            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                let positive = self.is_positive();
                match (self.tab, positive) {
                    (Tab::Conversion, false) => self.conversion_sections(ui),
                    (Tab::Retouche, true) => self.retouche_sections(ui),
                    (Tab::Retouche, false) => self.retouche_locked(ui),
                    (Tab::Conversion, true) => {
                        ui.add_space(10.0);
                        ui.label(
                            egui::RichText::new(
                                t("Cette image est déjà un positif : les réglages de conversion sont dans le négatif d'origine."),
                            )
                            .color(MUTED),
                        );
                        if self.origin_of(self.current).is_none() {
                            ui.label(egui::RichText::new(t("Le négatif d'origine n'est pas ouvert.")).small().color(MUTED));
                        }
                    }
                }
            });
        });

        if before != self.settings() {
            self.dirty = true;
        }
    }

    fn conversion_sections(&mut self, ui: &mut egui::Ui) {
        section(ui, "Film", true, |ui| {
            row(ui, "Type de film", |ui| {
                segmented(
                    ui,
                    &mut self.color_model,
                    &[
                        (ColorModel::Negative, "Couleur"),
                        (ColorModel::NegativeBW, "N&B"),
                        (ColorModel::Slide, "Diapo"),
                    ],
                );
            });
            let mut films: Vec<(&'static str, &str)> = vec![("none", "Neutre")];
            films.extend(FILM_PROFILES.iter().map(|p| (p.id, p.display)));
            row(ui, "Rendu du film", |ui| combo(ui, "film", &mut self.film_id, &films));
            row(ui, "Conversion", |ui| {
                segmented(
                    ui,
                    &mut self.inversion,
                    &[(InversionMode::Density, "Précise"), (InversionMode::Linear, "Simple")],
                );
            });
        });

        section(ui, "Couleur", true, |ui| {
            nlp_slider(ui, "Saturation", &mut self.color_sep, 1.0..=2.5, 1.1, 2, false)
                .on_hover_text(t("Intensité des couleurs retrouvées dans le négatif"));
            row(ui, "Balance blancs", |ui| {
                combo(
                    ui,
                    "wb",
                    &mut self.wb_mode,
                    &[
                        (WBMode::None, "Aucune"),
                        (WBMode::Dynamic, "Sur les blancs"),
                        (WBMode::Midtone, "Sur les tons moyens"),
                        (WBMode::Shadow, "Sur les ombres"),
                        (WBMode::Highlight, "Sur les hautes lumières"),
                    ],
                );
            });
        });

        section(ui, "Lumière et contraste", true, |ui| {
            // curseur de contraste : plus haut = plus contrasté (le gamma du film varie en sens inverse)
            let mut contrast = 0.6 / self.film_gamma.max(0.05);
            if nlp_slider(ui, "Contraste", &mut contrast, 0.5..=2.0, 1.0, 2, false)
                .on_hover_text(t("Contraste général de l'image convertie"))
                .changed()
            {
                self.film_gamma = 0.6 / contrast.max(0.05);
            }
            row(ui, "Style de tirage", |ui| {
                combo(
                    ui,
                    "tone",
                    &mut self.tone,
                    &[
                        (TonePreset::Print, "Tirage papier"),
                        (TonePreset::Soft, "Doux"),
                        (TonePreset::Cinematic, "Cinéma"),
                        (TonePreset::Deep, "Profond"),
                        (TonePreset::Linear, "Neutre"),
                    ],
                );
            });
            row(ui, "Luminosité auto", |ui| {
                ui.checkbox(&mut self.auto_tone, t("équilibrer l'image"));
            });
            nlp_slider(ui, "Point noir", &mut self.white_q, 0.80..=0.999, 0.99, 3, false)
                .on_hover_text(t("Niveau pris comme noir quand les bords du film ne sont pas visibles"));
            nlp_slider(ui, "Point blanc", &mut self.black_q, 0.0002..=0.05, 0.002, 4, true)
                .on_hover_text(t("Part des pixels les plus clairs qu'on laisse saturer en blanc"));
            ui.add_space(4.0);
            curve_plot(ui, &compose_luts(self.film(), self.tone));
        });

        section(ui, "Scan", true, |ui| {
            let presets: Vec<(&'static str, &str)> = SCANNER_PRESETS
                .iter()
                .map(|p| {
                    let label = match p.id {
                        "generic" => "Appareil photo / standard",
                        "pakon" => "Pakon",
                        "flextight" => "Flextight",
                        "epson" => "Epson",
                        other => other,
                    };
                    (p.id, label)
                })
                .collect();
            row(ui, "Type de scan", |ui| combo(ui, "preset", &mut self.preset_id, &presets));
            if self.last_preset_id != self.preset_id {
                self.last_preset_id = self.preset_id;
                self.gamma_in =
                    SCANNER_PRESETS.iter().find(|p| p.id == self.preset_id).map(|p| p.gamma_in).unwrap_or(1.0);
            }
            nlp_slider(ui, "Gamma du scan", &mut self.gamma_in, 0.2..=3.0, 1.0, 2, false)
                .on_hover_text(t("Correction du scanner ; réglée par le type de scan"));
            row(ui, "Bords du film", |ui| {
                ui.checkbox(&mut self.detect_border, t("les utiliser comme référence"));
            });
        });
    }

    /// Onglet Retouche affiché sur un négatif : la retouche porte sur une image positive.
    fn retouche_locked(&mut self, ui: &mut egui::Ui) {
        ui.add_space(12.0);
        ui.label(egui::RichText::new(t("La retouche s'applique à une image, pas au fichier RAW.")).color(TEXT));
        ui.add_space(4.0);
        ui.label(
            egui::RichText::new(t(t("Réglez d'abord la conversion (étape 2), puis passez à la retouche : l'image positive s'ouvre ici, avec le pinceau correcteur (poussières) et tous les réglages de retouche.")))
                .small()
                .color(MUTED),
        );
        ui.add_space(10.0);
        let w = ui.available_width();
        let gen = egui::Button::new(egui::RichText::new(t("PASSER À LA RETOUCHE  ›")).strong().color(TEXT))
            .fill(ACCENT_DIM)
            .stroke(egui::Stroke::new(1.0, BORDER_STRONG))
            .min_size(egui::vec2(w, 32.0));
        if ui.add_enabled(self.full.is_some() && !self.busy && !self.crop_mode, gen).clicked() {
            self.generate_jpg();
        }
    }

    fn retouche_sections(&mut self, ui: &mut egui::Ui) {
        section(ui, "Pinceau correcteur", true, |ui| {
            let w = ui.available_width();
            let label = if self.spot_mode { t("TERMINER") } else { t("ACTIVER LE PINCEAU") };
            let mut btn = egui::Button::new(egui::RichText::new(label).strong().color(TEXT))
                .stroke(egui::Stroke::new(1.0, BORDER_STRONG))
                .min_size(egui::vec2(w, 30.0));
            btn = btn.fill(if self.spot_mode { ACCENT_DIM } else { CONTROL });
            if ui
                .add_enabled(!self.crop_mode && !self.busy, btn)
                .on_hover_text(t("Corrige les poussières : un clic par point, clic droit pour retirer"))
                .clicked()
            {
                if self.spot_mode {
                    self.exit_spot_mode();
                } else {
                    self.enter_spot_mode();
                }
            }
            if self.spot_mode {
                nlp_slider(ui, "Taille", &mut self.brush, 3.0..=60.0, 12.0, 0, false);
                ui.horizontal(|ui| {
                    if ui.small_button(t("Annuler le dernier")).clicked() {
                        self.undo_spot();
                    }
                    if ui.small_button(t("Tout effacer")).clicked() {
                        self.clear_spots();
                    }
                });
                ui.label(
                    egui::RichText::new(t("Clic : corriger · clic droit : retirer · molette : zoom · glisser : déplacer"))
                        .small()
                        .color(MUTED),
                );
            } else {
                ui.label(
                    egui::RichText::new(t("Zoomez, puis cliquez sur une poussière pour la corriger.")).small().color(MUTED),
                );
            }
            if !self.spots.is_empty() {
                ui.label(egui::RichText::new(tf("{0} point(s) corrigé(s)", &[self.spots.len().to_string()])).small().color(MUTED));
            }
        });

        section(ui, "Preset", true, |ui| {
            let current = self.preset_sel.clone();
            let modified = match &current {
                Some(n) => self.presets.iter().find(|p| &p.name == n).map_or(false, |p| p.retouch != self.retouch),
                None => false,
            };
            let label = match &current {
                Some(n) if modified => tf("{0} (modifié)", &[n.clone()]),
                Some(n) => n.clone(),
                None => t("Aucun").to_string(),
            };
            let mut choice: Option<Option<String>> = None;
            row(ui, "Preset", |ui| {
                egui::ComboBox::from_id_salt("retouch_preset")
                    .width((ui.available_width() - 8.0).max(80.0))
                    .selected_text(label)
                    .show_ui(ui, |ui| {
                        if ui.selectable_label(current.is_none(), t("Aucun")).clicked() {
                            choice = Some(None);
                        }
                        for p in &self.presets {
                            if ui.selectable_label(current.as_deref() == Some(p.name.as_str()), p.name.as_str()).clicked() {
                                choice = Some(Some(p.name.clone()));
                            }
                        }
                    });
            });
            if let Some(c) = choice {
                self.select_preset(c);
            }
            if self.presets.is_empty() {
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(t("Aucun preset ajouté.")).small().color(MUTED));
                    if ui.small_button(t("Ajouter…")).clicked() {
                        self.show_presets = true;
                    }
                });
            }
        });

        section(ui, "Lumière", true, |ui| {
            adjust(ui, "Exposition", &mut self.retouch.exposure, -4.0..=4.0, 2);
            adjust(ui, "Contraste", &mut self.retouch.contrast, -100.0..=100.0, 0);
            adjust(ui, "Hautes lumières", &mut self.retouch.highlights, -100.0..=100.0, 0);
            adjust(ui, "Ombres", &mut self.retouch.shadows, -100.0..=100.0, 0);
            adjust(ui, "Blancs", &mut self.retouch.whites, -100.0..=100.0, 0);
            adjust(ui, "Noirs", &mut self.retouch.blacks, -100.0..=100.0, 0);
        });

        section(ui, "Couleur", true, |ui| {
            adjust(ui, "Température", &mut self.retouch.temperature, -100.0..=100.0, 0);
            adjust(ui, "Teinte", &mut self.retouch.tint, -100.0..=100.0, 0);
            adjust(ui, "Vibrance", &mut self.retouch.vibrance, -100.0..=100.0, 0);
            adjust(ui, "Saturation", &mut self.retouch.saturation, -100.0..=100.0, 0);
        });

        section(ui, "Courbe des tons", true, |ui| {
            segmented(
                ui,
                &mut self.curve_channel,
                &[(0usize, "RVB"), (1, "Rouge"), (2, "Vert"), (3, "Bleu")],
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
                egui::RichText::new(t("Glisser : déplacer un point · Glisser dans le vide : en ajouter un · Double-clic : le supprimer"))
                    .small()
                    .color(MUTED),
            );
            if ui.small_button(t("Réinitialiser cette courbe")).clicked() {
                self.retouch.curves[ch] = identity_curve();
            }
        });

        section(ui, "Détail", false, |ui| {
            adjust(ui, "Clarté", &mut self.retouch.clarity, -100.0..=100.0, 0);
            adjust(ui, "Texture", &mut self.retouch.texture, -100.0..=100.0, 0);
            adjust(ui, "Dehaze", &mut self.retouch.dehaze, -100.0..=100.0, 0);
            nlp_slider(ui, "Netteté", &mut self.retouch.sharpness, 0.0..=150.0, 0.0, 0, false);
            nlp_slider(ui, "Rayon netteté", &mut self.retouch.sharp_radius, 0.5..=3.0, 1.0, 1, false);
            nlp_slider(ui, "Bruit luminance", &mut self.retouch.luminance_nr, 0.0..=100.0, 0.0, 0, false);
            nlp_slider(ui, "Bruit couleur", &mut self.retouch.color_nr, 0.0..=100.0, 0.0, 0, false);
        });

        section(ui, "Effets", false, |ui| {
            nlp_slider(ui, "Grain", &mut self.retouch.grain, 0.0..=100.0, 0.0, 0, false);
            nlp_slider(ui, "Taille du grain", &mut self.retouch.grain_size, 0.0..=100.0, 25.0, 0, false);
            adjust(ui, "Vignettage", &mut self.retouch.vignette, -100.0..=100.0, 0);
        });

        section(ui, "Virage partiel", false, |ui| {
            nlp_slider(ui, "Teinte ombres", &mut self.retouch.split_shadow_hue, 0.0..=360.0, 0.0, 0, false);
            nlp_slider(ui, "Sat. ombres", &mut self.retouch.split_shadow_sat, 0.0..=100.0, 0.0, 0, false);
            nlp_slider(ui, "Teinte hautes", &mut self.retouch.split_high_hue, 0.0..=360.0, 0.0, 0, false);
            nlp_slider(ui, "Sat. hautes", &mut self.retouch.split_high_sat, 0.0..=100.0, 0.0, 0, false);
            adjust(ui, "Balance", &mut self.retouch.split_balance, -100.0..=100.0, 0);
            adjust(ui, "Teinte ombres vert", &mut self.retouch.shadow_tint, -100.0..=100.0, 0);
        });

        section(ui, "Étalonnage des couleurs", false, |ui| {
            let zones = ["Global", "Médiums", "Ombres", "Hautes lumières"];
            for (zi, zone) in zones.iter().enumerate() {
                ui.label(egui::RichText::new(t(*zone)).small().color(MUTED));
                nlp_slider(ui, "Teinte", &mut self.retouch.grade[zi][0], 0.0..=360.0, 0.0, 0, false);
                adjust(ui, "Saturation", &mut self.retouch.grade[zi][1], -100.0..=100.0, 0);
                adjust(ui, "Luminance", &mut self.retouch.grade[zi][2], -100.0..=100.0, 0);
                ui.add_space(4.0);
            }
        });

        section(ui, "Zones de tons", false, |ui| {
            adjust(ui, "Ombres", &mut self.retouch.parametric[0], -100.0..=100.0, 0);
            adjust(ui, "Sombres", &mut self.retouch.parametric[1], -100.0..=100.0, 0);
            adjust(ui, "Claires", &mut self.retouch.parametric[2], -100.0..=100.0, 0);
            adjust(ui, "Hautes lumières", &mut self.retouch.parametric[3], -100.0..=100.0, 0);
            nlp_slider(ui, "Seuil ombres", &mut self.retouch.parametric_splits[0], 0.0..=100.0, 25.0, 0, false);
            nlp_slider(ui, "Seuil médiums", &mut self.retouch.parametric_splits[1], 0.0..=100.0, 50.0, 0, false);
            nlp_slider(ui, "Seuil hautes", &mut self.retouch.parametric_splits[2], 0.0..=100.0, 75.0, 0, false);
        });

        section(ui, "Calibration", false, |ui| {
            for (ci, prim) in ["Rouge", "Vert", "Bleu"].iter().enumerate() {
                ui.label(egui::RichText::new(t(*prim)).small().color(MUTED));
                adjust(ui, "Teinte", &mut self.retouch.calib[ci][0], -100.0..=100.0, 0);
                adjust(ui, "Saturation", &mut self.retouch.calib[ci][1], -100.0..=100.0, 0);
            }
        });

        section(ui, "Teinte, saturation, luminance", false, |ui| {
            let bands: Vec<(usize, &str)> = HSL_BANDS.iter().copied().enumerate().collect();
            row(ui, "Couleur", |ui| combo(ui, "hsl_band", &mut self.hsl_band, &bands));
            let b = self.hsl_band.min(7);
            adjust(ui, "Teinte", &mut self.retouch.hsl[b][0], -100.0..=100.0, 0);
            adjust(ui, "Saturation", &mut self.retouch.hsl[b][1], -100.0..=100.0, 0);
            adjust(ui, "Luminance", &mut self.retouch.hsl[b][2], -100.0..=100.0, 0);
        });

        ui.add_space(8.0);
        ui.label(
            egui::RichText::new(
t("L'export applique la retouche et produit un TIFF 16 bits (profil sRGB)."),
            )
            .small()
            .color(MUTED),
        );
    }

    /// Pellicule : une vignette par image ouverte.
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
        egui::TopBottomPanel::bottom("filmstrip").exact_height(92.0).frame(frame).show(ctx, |ui| {
            egui::ScrollArea::horizontal().auto_shrink([false, false]).show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    for (i, d) in self.docs.iter().enumerate() {
                        let ts = d.thumb.size_vec2();
                        let aspect = if ts.y > 0.0 { ts.x / ts.y } else { 1.5 };
                        let size = egui::vec2((60.0 * aspect).clamp(40.0, 110.0), 60.0);
                        let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
                        let selected = i == self.current;
                        let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
                        ui.painter().image(d.thumb.id(), rect, uv, egui::Color32::WHITE);
                        if !selected {
                            ui.painter().rect_filled(rect, 0.0, egui::Color32::from_black_alpha(70));
                        }
                        ui.painter().rect_stroke(
                            rect.expand(1.0), 0.0,
                            egui::Stroke::new(if selected { 2.0 } else { 1.0 }, if selected { ACCENT } else { BORDER_STRONG }),
                        );
                        let tag = if d.origin.is_some() { t("RETOUCHE") } else { t("NÉG") };
                        ui.painter().text(rect.left_top() + egui::vec2(4.0, 3.0), egui::Align2::LEFT_TOP, tag, egui::FontId::proportional(10.0), TEXT);
                        let name = d.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        let resp = resp.on_hover_text(name);
                        if resp.hovered() {
                            let x_rect = egui::Rect::from_min_size(rect.right_top() + egui::vec2(-18.0, 2.0), egui::vec2(16.0, 16.0));
                            ui.painter().rect_filled(x_rect, 0.0, egui::Color32::from_black_alpha(200));
                            ui.painter().text(x_rect.center(), egui::Align2::CENTER_CENTER, "✕", egui::FontId::proportional(10.0), TEXT);
                            if resp.clicked() {
                                let on_x = ui.input(|inp| inp.pointer.interact_pos()).map_or(false, |p| x_rect.contains(p));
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
                        .add_sized([44.0, 60.0], egui::Button::new(egui::RichText::new(t("+")).size(20.0)))
                        .on_hover_text(t("Ouvrir d'autres scans"))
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

    /// Barre d'outils sous l'image : rotation, miroir, recadrage.
    fn tools_bar(&mut self, ctx: &egui::Context) {
        let frame = egui::Frame::none()
            .fill(SURFACE)
            .inner_margin(egui::Margin::symmetric(12.0, 6.0))
            .stroke(egui::Stroke::new(1.0, BORDER));
        egui::TopBottomPanel::bottom("tools").frame(frame).show(ctx, |ui| {
            ui.horizontal(|ui| {
                let loaded = self.full.is_some();
                let can_edit = loaded && !self.busy && !self.crop_mode && !self.spot_mode;
                if ui.add_enabled(can_edit, egui::Button::new(t("↺"))).on_hover_text(t("Rotation 90° à gauche")).clicked() {
                    self.transform_full(Transform::RotateLeft);
                }
                if ui.add_enabled(can_edit, egui::Button::new(t("↻"))).on_hover_text(t("Rotation 90° à droite")).clicked() {
                    self.transform_full(Transform::RotateRight);
                }
                if ui.add_enabled(can_edit, egui::Button::new(t("↔"))).on_hover_text(t("Miroir horizontal")).clicked() {
                    self.transform_full(Transform::Mirror);
                }
                ui.add_space(6.0);
                ui.separator();
                ui.add_space(6.0);
                if ui
                    .add_enabled(loaded && !self.crop_mode && !self.spot_mode, egui::Button::new(t("Recadrer")))
                    .on_hover_text(t("Tracer la zone à garder : retire les bords de la pellicule avant l'analyse"))
                    .clicked()
                {
                    self.enter_crop();
                }
                if self.crop.is_some() && !self.crop_mode {
                    ui.label(egui::RichText::new(t("Recadré")).small().color(ACCENT));
                    if ui.small_button(t("Annuler le recadrage")).clicked() {
                        self.clear_crop();
                    }
                }
                ui.add_space(6.0);
                ui.separator();
                ui.add_space(6.0);
                if ui.add_enabled(loaded, egui::Button::new(t("-"))).on_hover_text(t("Dézoomer (molette)")).clicked() {
                    self.zoom = (self.zoom / 1.5).max(1.0);
                    self.last_change = std::time::Instant::now();
                    if self.zoom <= 1.0 {
                        self.pan = egui::Vec2::ZERO;
                    }
                }
                if ui.add_enabled(loaded, egui::Button::new(t("+"))).on_hover_text(t("Zoomer (molette)")).clicked() {
                    self.zoom = (self.zoom * 1.5).min(12.0);
                    self.last_change = std::time::Instant::now();
                }
                if ui
                    .add_enabled(loaded, egui::Button::new(t("Ajuster")))
                    .on_hover_text(t("Afficher l'image entière (double-clic)"))
                    .clicked()
                {
                    self.zoom = 1.0;
                    self.pan = egui::Vec2::ZERO;
                }
                ui.label(egui::RichText::new(format!("{:.0} %", self.zoom * 100.0)).small().monospace().color(MUTED));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add_enabled(can_edit, egui::Button::new(t("Analyser")))
                        .on_hover_text(t("Relancer l'analyse en pleine résolution"))
                        .clicked()
                    {
                        self.analyze_full();
                    }
                    ui.add_space(6.0);
                    // l'ordre est inversé : la mise en page va de droite à gauche
                    let mut view = self.view;
                    ui.scope(|ui| {
                        ui.spacing_mut().item_spacing.x = 3.0;
                        let names = if self.is_positive() {
                            [(View::Split, "Comparer"), (View::Negative, "Avant"), (View::Positive, "Retouché")]
                        } else {
                            [(View::Split, "Comparer"), (View::Negative, "Original"), (View::Positive, "Converti")]
                        };
                        for (v, label) in names {
                            let selected = view == v;
                            let btn = egui::Button::new(
                                egui::RichText::new(label).color(if selected { egui::Color32::WHITE } else { MUTED }),
                            )
                            .fill(if selected { ACCENT_DIM } else { CONTROL });
                            if ui.add_enabled(loaded && !self.crop_mode, btn).on_hover_text(t("Touche N : converti / original")).clicked() {
                                view = v;
                            }
                        }
                    });
                    self.view = view;
                    ui.add_space(6.0);
                    if let Some(d) = self.docs.get(self.current) {
                        let name = d.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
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

            // pinceau correcteur : image agrandie, clic = correction
            if self.spot_mode {
                self.spot_canvas(ui, ctx, area);
                return;
            }

            // vue double : négatif à gauche, positif à droite
            if self.view == View::Split {
                if let (Some(neg), Some(pos)) = self.display_textures() {
                    let (left, right) = (
                        egui::Rect::from_min_max(area.min, egui::pos2(area.center().x, area.max.y)),
                        egui::Rect::from_min_max(egui::pos2(area.center().x, area.min.y), area.max),
                    );
                    // une seule réponse pour toute la zone ; le zoom et le déplacement s'appliquent aux deux côtés
                    let resp = ui.allocate_rect(area, egui::Sense::click_and_drag());
                    let fit_left = fit_rect(left, neg.size_vec2(), 28.0);
                    let rect_left = self.view_transform(ctx, &resp, fit_left, true);
                    for (half, tex, label) in [(left, &neg, t("ORIGINAL")), (right, &pos, t("CONVERTI"))] {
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
            let fit = fit_rect(area, tsz, 28.0);
            let resp = ui.allocate_rect(area, egui::Sense::click_and_drag());
            let rect = self.view_transform(ctx, &resp, fit, !self.crop_mode);
            let painter = painter.with_clip_rect(area);
            painter.rect_filled(rect.expand(1.5), 0.0, egui::Color32::from_rgb(44, 46, 52));
            painter.image(tex.id(), rect, uv, egui::Color32::WHITE);

            // tracé du recadrage
            if self.crop_mode {
                // curseur : poignée, déplacement ou nouveau tracé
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
                            self.crop = None; // clic accidentel
                        } else {
                            self.dirty = true;
                            self.analysis_info.clear();
                        }
                    }
                }
            }

            // overlay du recadrage : seulement pendant le tracé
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
                    chip(&painter, area.left_top() + egui::vec2(12.0, 12.0), &tf("Recadré · {0} × {1}", &[w.to_string(), h.to_string()]), egui::Align2::LEFT_TOP);
                }
            }

            // barre d'action du mode recadrage
            if self.crop_mode {
                egui::Area::new(egui::Id::new("crop-bar"))
                    .anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, -18.0))
                    .order(egui::Order::Foreground)
                    .show(ui.ctx(), |ui| {
                        egui::Frame::none()
                            .fill(SURFACE)
                            .stroke(egui::Stroke::new(1.0, BORDER_STRONG))
                            .rounding(0.0)
                            .inner_margin(egui::Margin::symmetric(14.0, 10.0))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    let hint = if self.crop.is_some() {
                                        if self.crop_suggested { t("Cadre suggéré : ajustez-le avec les poignées, puis Appliquer.") } else { t("Glissez les poignées pour ajuster, le cadre pour le déplacer.") }
                                    } else {
                                        t("Tracez la zone à garder, sans les bords de la pellicule.")
                                    };
                                    ui.label(egui::RichText::new(hint).color(TEXT));
                                    ui.add_space(8.0);
                                    if ui.button(t("Tout garder")).on_hover_text(t("Ne pas recadrer")).clicked() {
                                        self.crop = None;
                                    }
                                    if ui.button(t("Annuler")).on_hover_text(t("Échap")).clicked() {
                                        self.cancel_crop();
                                    }
                                    let apply = egui::Button::new(
                                        egui::RichText::new(t("Appliquer")).strong().color(TEXT),
                                    )
                                    .fill(ACCENT_DIM)
                                    .stroke(egui::Stroke::new(1.0, BORDER_STRONG));
                                    if ui.add(apply).on_hover_text(t("Entrée")).clicked() {
                                        self.apply_crop();
                                    }
                                });
                            });
                    });
            }

            // suggestion de recadrage : cadre en pointillés, à valider
            if let (Some(sug), false, None) = (self.suggestion, self.crop_mode, self.crop) {
                let sel = egui::Rect::from_min_max(norm_to_pos(rect, sug.min), norm_to_pos(rect, sug.max));
                let stroke = egui::Stroke::new(1.5, TEXT);
                let pts = [sel.left_top(), sel.right_top(), sel.right_bottom(), sel.left_bottom(), sel.left_top()];
                painter.extend(egui::Shape::dashed_line(&pts, stroke, 7.0, 5.0));
                egui::Area::new(egui::Id::new("suggest-bar"))
                    .anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, -18.0))
                    .order(egui::Order::Foreground)
                    .show(ui.ctx(), |ui| {
                        egui::Frame::none()
                            .fill(SURFACE)
                            .stroke(egui::Stroke::new(1.0, BORDER_STRONG))
                            .inner_margin(egui::Margin::symmetric(14.0, 10.0))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.label(egui::RichText::new(t("Recadrage suggéré pour cette image")).color(TEXT));
                                    ui.add_space(8.0);
                                    if ui.button(t("Ignorer")).clicked() {
                                        self.ignore_suggestion();
                                    }
                                    if ui.button(t("Ajuster")).on_hover_text(t("Modifier le cadre suggéré avant de l'appliquer")).clicked() {
                                        self.adjust_suggestion();
                                    }
                                    let apply = egui::Button::new(egui::RichText::new(t("Appliquer")).strong().color(TEXT))
                                        .fill(ACCENT_DIM)
                                        .stroke(egui::Stroke::new(1.0, BORDER_STRONG));
                                    if ui.add(apply).on_hover_text(t("Entrée")).clicked() {
                                        self.apply_suggestion();
                                    }
                                });
                            });
                    });
            }

            chip(
                &painter,
                rect.left_bottom() + egui::vec2(8.0, -8.0),
                if self.view == View::Negative { t("ORIGINAL") } else { t("CONVERTI") },
                egui::Align2::LEFT_BOTTOM,
            );
        });
    }

    /// Écran d'accueil : aucune image ouverte.
    fn empty_state(&mut self, ui: &mut egui::Ui, area: egui::Rect) {
        let c = area.center();
        let painter = ui.painter();
        // pictogramme : une vue de pellicule dessinée au trait
        let icon = egui::Rect::from_center_size(egui::pos2(c.x, c.y - 70.0), egui::vec2(88.0, 62.0));
        painter.rect_stroke(icon, 0.0, egui::Stroke::new(2.0, BORDER_STRONG));
        for k in 0..5 {
            let x = icon.left() + 12.0 + k as f32 * 16.0;
            painter.rect_filled(
                egui::Rect::from_center_size(egui::pos2(x, icon.top() + 8.0), egui::vec2(7.0, 5.0)), 0.0,
                BORDER_STRONG,
            );
            painter.rect_filled(
                egui::Rect::from_center_size(egui::pos2(x, icon.bottom() - 8.0), egui::vec2(7.0, 5.0)), 0.0,
                BORDER_STRONG,
            );
        }
        painter.circle_stroke(icon.center(), 12.0, egui::Stroke::new(2.0, ACCENT));

        if self.busy {
            painter.text(
                egui::pos2(c.x, c.y + 4.0),
                egui::Align2::CENTER_CENTER,
                t("Chargement du scan…"),
                egui::FontId::proportional(20.0),
                TEXT,
            );
            ui.put(egui::Rect::from_center_size(egui::pos2(c.x, c.y + 44.0), egui::vec2(28.0, 28.0)), egui::Spinner::new());
            return;
        }
        painter.text(
            egui::pos2(c.x, c.y + 4.0),
            egui::Align2::CENTER_CENTER,
            t("Ouvrez un scan de négatif"),
            egui::FontId::proportional(22.0),
            TEXT,
        );
        painter.text(
            egui::pos2(c.x, c.y + 32.0),
            egui::Align2::CENTER_CENTER,
            t("Glissez des fichiers dans la fenêtre, ou parcourez vos dossiers."),
            egui::FontId::proportional(14.0),
            MUTED,
        );
        let btn_rect = egui::Rect::from_center_size(egui::pos2(c.x, c.y + 76.0), egui::vec2(190.0, 36.0));
        let btn = egui::Button::new(egui::RichText::new(t("Ouvrir un scan…")).strong().color(TEXT)).fill(CONTROL).stroke(egui::Stroke::new(1.0, BORDER_STRONG));
        if ui.put(btn_rect, btn).clicked() {
            self.open_dialog();
        }
        ui.painter().text(
            egui::pos2(c.x, c.y + 116.0),
            egui::Align2::CENTER_CENTER,
            t("RAW (RAF, NEF, CR3, ARW, DNG…)  ·  TIFF 16 bits  ·  JPEG"),
            egui::FontId::proportional(12.0),
            egui::Color32::from_rgb(110, 114, 124),
        );
    }
}

// -------------------------------------------------------------------------
// Thème et composants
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
        s.text_styles.insert(TextStyle::Heading, FontId::proportional(20.0));
        s.text_styles.insert(TextStyle::Body, FontId::proportional(13.5));
        s.text_styles.insert(TextStyle::Button, FontId::proportional(13.5));
        s.text_styles.insert(TextStyle::Small, FontId::proportional(11.5));
        s.text_styles.insert(TextStyle::Monospace, FontId::monospace(12.0));
    });
}

/// Section repliable : titre en majuscules espacées, fine séparation au-dessus.
fn section(ui: &mut egui::Ui, title: &str, default_open: bool, add: impl FnOnce(&mut egui::Ui)) {
    ui.add_space(4.0);
    let line = ui.max_rect().width();
    let y = ui.cursor().top();
    ui.painter().line_segment(
        [egui::pos2(ui.max_rect().left(), y), egui::pos2(ui.max_rect().left() + line, y)],
        egui::Stroke::new(1.0, BORDER),
    );
    ui.add_space(6.0);
    egui::CollapsingHeader::new(egui::RichText::new(t(title).to_uppercase()).size(11.5).strong().color(MUTED))
        .default_open(default_open)
        .show(ui, |ui| {
            ui.add_space(2.0);
            add(ui);
            ui.add_space(6.0);
        });
}

/// Onglets soulignés (CONVERSION / RETOUCHE).
fn tabs<T: PartialEq + Copy>(ui: &mut egui::Ui, value: &mut T, options: &[(T, &str)]) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 18.0;
        for (v, label) in options {
            let selected = *value == *v;
            let resp = ui.add(
                egui::Label::new(egui::RichText::new(t(*label)).size(12.0).strong().color(if selected { TEXT } else { MUTED }))
                    .sense(egui::Sense::click()),
            );
            if selected {
                let r = resp.rect;
                ui.painter().line_segment(
                    [egui::pos2(r.left(), r.bottom() + 3.0), egui::pos2(r.right(), r.bottom() + 3.0)],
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

/// Ligne « étiquette — contrôle » pour les listes et les cases.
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

/// Contrôle segmenté (choix exclusif à peu d'options).
fn segmented<T: PartialEq + Copy>(ui: &mut egui::Ui, value: &mut T, options: &[(T, &str)]) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 3.0;
        for (v, label) in options {
            let selected = *value == *v;
            let text = egui::RichText::new(t(*label)).color(if selected { egui::Color32::WHITE } else { MUTED });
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
    let current = options.iter().find(|(v, _)| *v == *value).map(|(_, l)| t(*l)).unwrap_or("");
    egui::ComboBox::from_id_salt(id)
        .width((ui.available_width() - 8.0).max(80.0))
        .selected_text(current)
        .show_ui(ui, |ui| {
            for (v, label) in options {
                ui.selectable_value(value, *v, t(*label));
            }
        });
}

/// Curseur fin : étiquette à gauche, piste, valeur à droite. Un double-clic
/// remet la valeur par défaut ; la piste se remplit à partir de cette valeur.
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
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 24.0), egui::Sense::hover());
    let track = egui::Rect::from_min_max(
        egui::pos2(rect.left() + 108.0, rect.top()),
        egui::pos2(rect.right() - 50.0, rect.bottom()),
    );
    let hit = track.expand2(egui::vec2(8.0, 0.0));
    let mut resp = ui.interact(hit, ui.id().with(("nlp", label)), egui::Sense::click_and_drag());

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
        p.line_segment([egui::pos2(x_default, cy), egui::pos2(x_value, cy)], egui::Stroke::new(2.0, ACCENT));
    }
    p.line_segment(
        [egui::pos2(x_default, cy - 4.0), egui::pos2(x_default, cy + 4.0)],
        egui::Stroke::new(1.0, BORDER_STRONG),
    );
    p.circle_filled(
        egui::pos2(x_value, cy),
        if hovered { 6.0 } else { 5.0 },
        if modified { ACCENT } else { egui::Color32::from_rgb(200, 200, 204) },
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

/// Curseur de retouche (-100..100 ou exposition) : défaut = 0.
fn adjust(ui: &mut egui::Ui, label: &str, value: &mut f32, range: std::ops::RangeInclusive<f32>, decimals: usize) {
    nlp_slider(ui, label, value, range, 0.0, decimals, false);
}

/// Histogramme RVB du positif affiché.
fn histogram(ui: &mut egui::Ui, hist: Option<&[[f32; HIST_BINS]; 3]>) {
    let w = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(w, 86.0), egui::Sense::hover());
    let p = ui.painter_at(rect);
    p.rect_filled(rect, 0.0, CANVAS);
    p.rect_stroke(rect, 0.0, egui::Stroke::new(1.0, BORDER));
    for k in 1..4 {
        let x = rect.left() + rect.width() * k as f32 / 4.0;
        p.line_segment([egui::pos2(x, rect.top()), egui::pos2(x, rect.bottom())], egui::Stroke::new(1.0, egui::Color32::from_rgb(24, 24, 26)));
    }
    let Some(h) = hist else {
        p.text(rect.center(), egui::Align2::CENTER_CENTER, t("Histogramme"), egui::FontId::proportional(12.0), MUTED);
        return;
    };
    // normalisation sur les bins intérieurs : les pics d'écrêtage ne l'écrasent pas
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
                    egui::Rect::from_min_max(egui::pos2(x, rect.bottom() - 3.0 - hh), egui::pos2(x + bw + 0.3, rect.bottom() - 3.0)),
                    0.0,
                    *color,
                );
            }
        }
    }
}

/// Éditeur de courbe : glisser un point, glisser dans le vide pour en ajouter
/// un, double-clic pour en supprimer un. Les extrémités ne bougent qu'en hauteur.
fn curve_editor(ui: &mut egui::Ui, pts: &mut Vec<(f32, f32)>, color: egui::Color32) {
    if pts.len() < 2 {
        *pts = identity_curve();
    }
    let w = ui.available_width().min(300.0);
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, w), egui::Sense::click_and_drag());
    let inner = rect.shrink(10.0);
    let to_screen = |p: (f32, f32)| egui::pos2(inner.left() + p.0 * inner.width(), inner.bottom() - p.1 * inner.height());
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
    let mut dragging: Option<usize> = ui.memory(|m| m.data.get_temp::<Option<usize>>(id)).flatten();
    if resp.drag_started() {
        if let Some(origin) = ui.input(|i| i.pointer.press_origin()) {
            dragging = nearest(origin, pts).or_else(|| {
                let (x, y) = to_norm(origin);
                let at = pts.iter().position(|p| p.0 > x).unwrap_or(pts.len() - 1).max(1);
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
    painter.line_segment([to_screen((0.0, 0.0)), to_screen((1.0, 1.0))], egui::Stroke::new(1.0, BORDER_STRONG));
    let lut = monotone_lut(pts, 128);
    let line: Vec<egui::Pos2> = (0..lut.len()).map(|k| to_screen((k as f32 / (lut.len() - 1) as f32, lut[k]))).collect();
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

/// Dossier où les presets importés sont conservés d'une session à l'autre.
/// Dossier temporaire des JPG générés (vidé au démarrage).
fn generated_dir() -> PathBuf {
    std::env::temp_dir().join("curve").join("generated")
}

/// Recopie les presets de l'ancien nom (negfix) vers le dossier actuel, une seule fois.
fn migrate_old_presets() {
    let Some(new_dir) = presets_dir() else { return };
    let Some(base) = new_dir.parent().and_then(|p| p.parent()).map(|p| p.to_path_buf()) else { return };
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

fn presets_dir() -> Option<PathBuf> {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("curve").join("presets"))
}

fn decode_text(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let u: Vec<u16> = bytes[2..].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        String::from_utf16_lossy(&u)
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    }
}

fn read_preset_file(path: &std::path::Path) -> Result<UserPreset, String> {
    let bytes = std::fs::read(path).map_err(|e| tf("lecture impossible ({0})", &[e.to_string()]))?;
    let parsed = parse_preset(&decode_text(&bytes))?;
    let name = parsed
        .name
        .filter(|n| !n.trim().is_empty())
        .or_else(|| path.file_stem().map(|s| s.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "Preset".to_string());
    Ok(UserPreset { name, path: path.to_path_buf(), retouch: parsed.retouch, ignored: parsed.ignored })
}

fn load_presets() -> Vec<UserPreset> {
    let Some(dir) = presets_dir() else { return Vec::new() };
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut out: Vec<UserPreset> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.extension().and_then(|e| e.to_str()).map_or(false, |e| e.eq_ignore_ascii_case("xmp") || e.eq_ignore_ascii_case("lrtemplate"))
        })
        .filter_map(|p| read_preset_file(&p).ok())
        .collect();
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    out
}

/// Pastille de texte posée sur l'image.
fn chip(painter: &egui::Painter, pos: egui::Pos2, text: &str, anchor: egui::Align2) {
    let font = egui::FontId::proportional(11.5);
    let galley = painter.layout_no_wrap(text.to_string(), font, egui::Color32::from_rgb(235, 237, 241));
    let pad = egui::vec2(8.0, 4.0);
    let rect = anchor.anchor_size(pos, galley.size() + pad * 2.0);
    painter.rect_filled(rect, 0.0, egui::Color32::from_black_alpha(185));
    painter.galley(rect.min + pad, galley, egui::Color32::WHITE);
}

/// Graphe de la courbe composée (profil film × tonalité), par canal.
fn curve_plot(ui: &mut egui::Ui, luts: &[Vec<f32>; 3]) {
    let w = ui.available_width().min(300.0);
    let (response, painter) = ui.allocate_painter(egui::vec2(w, w * 0.5), egui::Sense::hover());
    let rect = response.rect;
    painter.rect_filled(rect, 0.0, CANVAS);
    painter.rect_stroke(rect, 0.0, egui::Stroke::new(1.0, BORDER));
    let inner = rect.shrink(8.0);
    let to_screen = |x: f32, y: f32| egui::pos2(inner.left() + x * inner.width(), inner.bottom() - y * inner.height());
    for k in 1..4 {
        let t = k as f32 / 4.0;
        let g = egui::Stroke::new(1.0, egui::Color32::from_rgb(28, 28, 31));
        painter.line_segment([to_screen(t, 0.0), to_screen(t, 1.0)], g);
        painter.line_segment([to_screen(0.0, t), to_screen(1.0, t)], g);
    }
    painter.line_segment([to_screen(0.0, 0.0), to_screen(1.0, 1.0)], egui::Stroke::new(1.0, BORDER_STRONG));
    for (ci, col) in [[255, 100, 100], [100, 220, 130], [110, 150, 255]].iter().enumerate() {
        let lut = &luts[ci];
        let pts: Vec<egui::Pos2> = (0..=96)
            .map(|k| {
                let x = k as f32 / 96.0;
                let y = lut[(x * (curve_core::LUT_LEN - 1) as f32).round() as usize].clamp(0.0, 1.0);
                to_screen(x, y)
            })
            .collect();
        painter.add(egui::Shape::line(pts, egui::Stroke::new(1.6, egui::Color32::from_rgb(col[0], col[1], col[2]))));
    }
}

/// Rectangle de l'image ajustée à une zone, avec marge.
fn fit_rect(area: egui::Rect, tsz: egui::Vec2, margin: f32) -> egui::Rect {
    let avail = area.size() - egui::vec2(2.0 * margin, 2.0 * margin);
    let scale = (avail.x / tsz.x.max(1.0)).min(avail.y / tsz.y.max(1.0));
    egui::Rect::from_center_size(area.center(), tsz * scale)
}

fn norm_to_pos(rect: egui::Rect, n: egui::Pos2) -> egui::Pos2 {
    egui::pos2(rect.left() + n.x * rect.width(), rect.top() + n.y * rect.height())
}

fn pos_to_norm(rect: egui::Rect, p: egui::Pos2) -> egui::Pos2 {
    egui::pos2(
        ((p.x - rect.left()) / rect.width()).clamp(0.0, 1.0),
        ((p.y - rect.top()) / rect.height()).clamp(0.0, 1.0),
    )
}

/// Vignette de la pellicule (la version RAW, linéaire, est éclaircie pour être lisible).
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
                JobResult::Loaded { path, full, load_secs } => {
                    let full = Arc::new(full);
                    let thumb = make_thumb(ctx, &full, &path);
                    let origin = match self.pending_positive.take() {
                        Some((p, o)) if p == path => Some(o),
                        other => {
                            self.pending_positive = other;
                            None
                        }
                    };
                    // pas de suggestion de cadre pour un JPG généré : il est déjà recadré
                    let suggestion = if origin.is_some() {
                        None
                    } else {
                        curve_io::autocrop::detect_frame(&full)
                            .map(|c| egui::Rect::from_min_max(egui::pos2(c.x0, c.y0), egui::pos2(c.x1, c.y1)))
                    };
                    // l'image positive s'ouvre toujours ; sinon : première image, ou dernière de la file
                    let activate = self.docs.is_empty() || self.queue.is_empty() || origin.is_some();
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
                        tf("Image prête : {0} · Retouchez-la ici, puis Exporter.", &[path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()])
                    } else {
                        tf(
                            "Chargé en {0}s : {1} · Conseil : recadrez d'abord (Recadrer) pour retirer les bords de la pellicule.",
                            &[format!("{load_secs:.1}"), path.display().to_string()],
                        )
                    };
                    self.start_next();
                }
                JobResult::HiRes { gen, edge, rendered } => {
                    self.hires_busy = false;
                    // un résultat calculé pour d'anciens réglages est simplement écarté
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

        if self.thumb_dirty {
            self.thumb_dirty = false;
            if let (Some(full), Some(d)) = (self.full.clone(), self.docs.get_mut(self.current)) {
                d.thumb = make_thumb(ctx, &full, &d.path);
                d.full = full;
            }
        }

        if self.dirty {
            // l'aperçu ne doit jamais tuer l'application : panic isolée
            curve_io::log("refresh preview : début");
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.refresh_preview(ctx)));
            curve_io::log("refresh preview : fin");
            if let Ok(info) = LAST_ANALYSIS.lock() {
                self.analysis_info = info.clone();
            }
        }
        self.maybe_request_hires(ctx);
        if self.busy {
            ctx.request_repaint_after(Duration::from_millis(150));
        }
    }
}

/// Décodage RAW via le binaire curve.exe en sous-process : bloque ni ne
/// tue la GUI (timeout 90 s, kill).
fn decode_raw_via_subprocess(p: &std::path::Path) -> Result<Rgb16, String> {
    let exe_name = if cfg!(windows) { "curve.exe" } else { "curve" };
    let exe = std::env::current_exe().map_err(|e| e.to_string())?.with_file_name(exe_name);
    if !exe.exists() {
        // binaire absent (build partiel) : retombe sur le chargement in-process
        return curve_io::load_rgb16(p).map_err(|e| format!("{e}"));
    }
    let out = p.with_extension(format!("curve-{}", std::process::id()));
    let mut cmd = std::process::Command::new(&exe);
    cmd.args(["decode-raw", p.to_string_lossy().as_ref(), "--out", out.to_string_lossy().as_ref()])
        .stderr(std::process::Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW : pas de console qui clignote
    }
    let mut child = cmd.spawn().map_err(|e| tf("lancement décodeur : {0}", &[e.to_string()]))?;
    let mut stderr_pipe = child.stderr.take();

    let t0 = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut err_txt = String::new();
                if let Some(s) = stderr_pipe.as_mut() {
                    use std::io::Read;
                    let _ = s.read_to_string(&mut err_txt);
                }
                curve_io::log(&format!(
                    "sous-process fin : {} ; stderr : {}",
                    status,
                    if err_txt.trim().is_empty() { "(vide)" } else { err_txt.trim() }
                ));
                let _ = stderr_pipe;
                if !status.success() {
                    let _ = std::fs::remove_file(&out);
                    return Err(format!(
                        "décodeur isolé : {}",
                        if err_txt.trim().is_empty() { format!("échec ({})", status) } else { err_txt.trim().to_string() }
                    ));
                }
                break;
            }
            Ok(None) => {
                if t0.elapsed() > std::time::Duration::from_secs(90) {
                    let _ = child.kill();
                    let _ = std::fs::remove_file(&out);
                    return Err(t("décodage abandonné après 90 s (décodeur bloqué)").to_string());
                }
                std::thread::sleep(std::time::Duration::from_millis(120));
            }
            Err(e) => return Err(tf("attente décodeur : {0}", &[e.to_string()])),
        }
    }

    let result = curve_io::read_raw16_bin(&out).map_err(|e| tf("sortie du décodeur : {0}", &[e.to_string()]));
    let _ = std::fs::remove_file(&out);
    result
}

/// Export d'une image positive retouchée (JPG ou TIFF selon l'extension).
/// Ramène les points (coordonnées de l'image entière) dans le repère d'un cadre recadré ;
/// les points hors du cadre sont écartés.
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
            ((0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y)).then_some(Spot { x, y, r: s.r / cw })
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
    let rect = crop.map(|c| egui::Rect::from_min_max(egui::pos2(c.x0, c.y0), egui::pos2(c.x1, c.y1)));
    heal_spots(&mut img, &map_spots(spots, rect));
    retouch.apply(&mut img);
    curve_io::save_rgb16(path, &Rgb16 { w: img.w, h: img.h, data: img.to_rgb16() })
}

fn export_sync(
    full: &Rgb16,
    crop: Option<curve_io::CropNorm>,
    opts: ConvertOptions,
    film: Option<&'static FilmProfile>,
    tone: TonePreset,
    retouch: &Retouch,
    path: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {    let src: Rgb16 = match crop {
        Some(c) => curve_io::crop_rgb16(full, c),
        None => full.clone(),
    };
    let mut img = Image3::from_rgb16(src.w, src.h, &src.data);
    Pipeline::new()
        .push(Box::new(Linearize { gamma_in: opts.gamma_in }))
        .push(Box::new(ConvertNegative { opts }))
        .push(Box::new(ToneCurveApply { luts: compose_luts(film, tone) }))
        .push(Box::new(AutoTone))
        .push(Box::new(EncodeOutput))
        .push(Box::new(RetouchApply { settings: retouch.clone() }))
        .execute(&mut img);
    curve_io::save_rgb16(path, &Rgb16 { w: img.w, h: img.h, data: img.to_rgb16() })
}

fn main() -> Result<(), eframe::Error> {
    i18n::load_pref();
    curve_io::log("GUI : démarrage");
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        curve_io::log(&format!("PANIC : {info}"));
        default_hook(info);
    }));
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1360.0, 880.0])
            .with_min_inner_size([980.0, 620.0])
            .with_drag_and_drop(true),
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
            // fichiers passés en argument (« Ouvrir avec »)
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

    fn close(a: egui::Rect, b: egui::Rect) -> bool {
        (a.min - b.min).length() < 1e-5 && (a.max - b.max).length() < 1e-5
    }

    /// Le recadrage transformé doit désigner les mêmes pixels que l'image
    /// transformée : on recadre puis on tourne, ou on tourne puis on recadre.
    #[test]
    fn crop_follows_the_image() {
        let (w, h) = (8u32, 6u32);
        let data: Vec<u16> = (0..w * h).flat_map(|i| [i as u16; 3]).collect();
        let img = Rgb16 { w, h, data };
        let crop = egui::Rect::from_min_max(egui::pos2(0.25, 0.5), egui::pos2(0.75, 1.0));
        let norm = |r: egui::Rect| curve_io::CropNorm { x0: r.min.x, y0: r.min.y, x1: r.max.x, y1: r.max.y };
        for (t, turns) in [(Transform::RotateRight, Some(1u8)), (Transform::RotateLeft, Some(3)), (Transform::Mirror, None)] {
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
        // poignée 4 = coin bas-droit : les bords gauche et haut ne bougent pas
        let r = apply_crop_drag(CropDrag::Resize { handle: 4, orig }, egui::pos2(0.9, 0.95));
        assert_eq!((r.min.x, r.min.y, r.max.x, r.max.y), (0.2, 0.2, 0.9, 0.95));
        // poignée 3 = milieu du côté droit : la hauteur ne change pas
        let r = apply_crop_drag(CropDrag::Resize { handle: 3, orig }, egui::pos2(0.5, 0.1));
        assert_eq!((r.min.y, r.max.y, r.max.x), (0.2, 0.8, 0.5));
        // on ne peut pas retourner le cadre : taille minimale conservée
        let r = apply_crop_drag(CropDrag::Resize { handle: 4, orig }, egui::pos2(0.0, 0.0));
        assert!(r.width() >= 0.0199 && r.height() >= 0.0199 && r.min == orig.min, "{r:?}");
    }

    #[test]
    fn moving_the_crop_keeps_it_inside_the_image() {
        let orig = egui::Rect::from_min_max(egui::pos2(0.2, 0.2), egui::pos2(0.6, 0.5));
        let start = egui::pos2(0.4, 0.3);
        let r = apply_crop_drag(CropDrag::Move { start, orig }, egui::pos2(2.0, -2.0));
        assert!((r.width() - 0.4).abs() < 1e-6 && (r.height() - 0.3).abs() < 1e-6, "la taille ne change pas");
        assert!((r.max.x - 1.0).abs() < 1e-6 && r.min.y.abs() < 1e-6, "collé au bord : {r:?}");
        let r = apply_crop_drag(CropDrag::New(egui::pos2(0.7, 0.7)), egui::pos2(0.3, 0.4));
        assert_eq!((r.min.x, r.min.y, r.max.x, r.max.y), (0.3, 0.4, 0.7, 0.7));
    }

    #[test]
    fn crop_hit_finds_handles_before_the_inside() {
        let rect = egui::Rect::from_min_max(egui::pos2(100.0, 100.0), egui::pos2(500.0, 400.0));
        let crop = Some(egui::Rect::from_min_max(egui::pos2(0.25, 0.25), egui::pos2(0.75, 0.75)));
        // coin haut-gauche du cadre : (200, 175)
        assert!(matches!(crop_hit(rect, crop, egui::pos2(203.0, 178.0)), CropHit::Handle(0)));
        assert!(matches!(crop_hit(rect, crop, egui::pos2(300.0, 250.0)), CropHit::Inside));
        assert!(matches!(crop_hit(rect, crop, egui::pos2(120.0, 120.0)), CropHit::Outside));
        assert!(matches!(crop_hit(rect, None, egui::pos2(300.0, 250.0)), CropHit::Outside));
    }

    #[test]
    fn spots_follow_the_crop() {
        let spots = [
            Spot { x: 0.5, y: 0.5, r: 0.02 },
            Spot { x: 0.05, y: 0.05, r: 0.02 }, // hors du cadre
        ];
        assert_eq!(map_spots(&spots, None).len(), 2);
        let crop = egui::Rect::from_min_max(egui::pos2(0.25, 0.25), egui::pos2(0.75, 0.75));
        let m = map_spots(&spots, Some(crop));
        assert_eq!(m.len(), 1, "le point hors cadre est écarté");
        assert!((m[0].x - 0.5).abs() < 1e-6 && (m[0].y - 0.5).abs() < 1e-6);
        assert!((m[0].r - 0.04).abs() < 1e-6, "le rayon (fraction de largeur) suit le zoom du cadre");
    }

    #[test]
    fn four_rotations_restore_the_crop() {
        let crop = egui::Rect::from_min_max(egui::pos2(0.1, 0.2), egui::pos2(0.6, 0.9));
        let mut r = crop;
        for _ in 0..4 {
            r = Transform::RotateRight.map_rect(r);
        }
        assert!(close(r, crop));
        assert!(close(Transform::RotateLeft.map_rect(Transform::RotateRight.map_rect(crop)), crop));
        assert!(close(Transform::Mirror.map_rect(Transform::Mirror.map_rect(crop)), crop));
    }
}
