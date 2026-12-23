//! Native GPU Multi-Tab PDF Reader, Split View, Texture LRU Cache, Smooth Cursor-Anchored Zoom,
//! Native Text Selection, Ctrl+F Search, and Interactive Linkage Overlays.
//!
//! Ported with full parity from `PdfViewer.tsx` and `App.tsx`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::time::Duration;

use egui::{
    Align, Align2, Area, Color32, ColorImage, CornerRadius, CursorIcon, FontFamily, FontId, Frame,
    Id, Key, Layout, Margin, Modifiers, Order, Panel, Popup, PopupCloseBehavior, Pos2, Rect,
    RichText, ScrollArea, Sense, Shadow, Stroke, StrokeKind, TextEdit, TextureHandle,
    TextureOptions, Ui, Vec2,
};
use lit_core::models::{
    AcronymEntry, AnnotationCreate, AnnotationItem, AnnotationUpdate, CitationEntry,
    CitationMention, CollectionItem, FigureData, FigureMention, MetadataUpdate, OverlayVisibility,
    PageSize, PanelData, PaperAnalysis, PaperSummary, PdfSearchMatch, ReadingPosition,
};
use lit_pdf::renderer::{
    MAX_CANVAS_PIXELS, PdfEngine, RenderKey, RenderPriority, RenderRequest, RenderedBitmap,
};
use lit_pdf::text::{RawPageData, search_in_pages, select_text_between};
use lru::LruCache;

use crate::drawers::{
    HIGHLIGHT_COLOR_IDS, MetadataDrawerState, NotesDrawerEvent, NotesDrawerState,
    show_metadata_drawer, show_notes_drawer,
};
use crate::hover_card::{HoverCardEvent, HoverCardState, HoverTarget, show_hover_card};
use crate::icons::{self, Icon};
use crate::inspector_panel::{
    InspectorEvent, InspectorPanelState, PinnedItem, show_inspector_panel,
};
use crate::panel_editor_modal::{PanelEditorState, show_panel_editor_modal};
use crate::theme::{highlight_color32, palette};

const PAGE_GAP: f32 = 16.0;
const PAGE_PAD_TOP: f32 = 14.0;
const PAGE_PAD_BOTTOM: f32 = 40.0;
const MIN_ZOOM_SCALE: f32 = 0.55;
const MAX_ZOOM_SCALE: f32 = 3.5;
const ZOOM_SETTLE_DELAY_SECS: f64 = 0.18;
const ZOOM_EASE_TAU_SECS: f32 = 0.042;
const MAX_PAGE_TEXTURES: usize = 18;
const MAX_CROP_TEXTURES: usize = 24;
const MAX_FALLBACK_TEXTURES: usize = 24;

/// Active interaction tool in the PDF Reader toolbar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReaderToolMode {
    #[default]
    Read,
    Highlight,
    Comment,
    #[allow(dead_code)]
    PinNote,
}

/// High-level actions emitted by the Reader view (and its drawers/modals/hover cards)
/// for the application shell (`main.rs`) to execute against `lit-core`, `lit-analyze`, or OS.
#[derive(Debug, Clone)]
pub enum ReaderAction {
    BackToLibrary,
    #[allow(dead_code)]
    SelectTab(String),
    #[allow(dead_code)]
    CloseTab(String),
    OpenPaper(String),
    #[allow(dead_code)]
    OpenPaperInBackground(String),
    SetSplitPaper(Option<String>),
    CreateAnnotation {
        paper_id: String,
        req: AnnotationCreate,
    },
    UpdateAnnotation {
        paper_id: String,
        id: String,
        req: AnnotationUpdate,
    },
    DeleteAnnotation {
        paper_id: String,
        id: String,
    },
    SaveNote {
        paper_id: String,
        content: String,
    },
    UpdateMetadata {
        paper_id: String,
        fields: MetadataUpdate,
    },
    VerifyMetadata(String),
    SetTags(String, Vec<String>),
    SetCollections(String, Vec<String>),
    LinkSupplement {
        parent_id: String,
        supp_id: String,
    },
    UnlinkSupplement(String),
    TriggerAnalyze {
        paper_id: String,
        force: bool,
    },
    SavePanelOverrides {
        paper_id: String,
        figure_id: String,
        panels: Vec<PanelData>,
        figure_bbox: Option<[f32; 4]>,
    },
    ResetPanelOverrides {
        paper_id: String,
        figure_id: String,
    },
    RedetectFigurePanels {
        paper_id: String,
        figure_id: String,
        figure_bbox: [f32; 4],
    },
    VlmRefineFigure {
        paper_id: String,
        figure_id: String,
    },
    DismissPublishedAlert(String),
    UpgradePreprintToPublished(String),
    AddCitationToLibrary {
        #[allow(dead_code)]
        source_paper_id: String,
        entry: CitationEntry,
    },
    ExportAnnotatedPdf(String),
    ExportNotesMarkdown(String),
    OpenUrl(String),
    CopyText(String),
    ToggleDarkPdf(bool),
    SaveReadingPos(String, ReadingPosition),
}

// =================================================================================================
// BOUNDED GPU TEXTURE LRU CACHE
// =================================================================================================

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CropCacheKey {
    path: PathBuf,
    page: usize,
    bbox_q: [i32; 4],
    width_px: u32,
    height_px: u32,
    hide_banners: bool,
    dark_invert: bool,
}

impl CropCacheKey {
    fn from_parts(
        path: PathBuf,
        page: usize,
        crop_norm: [f32; 4],
        width_px: u32,
        height_px: u32,
        hide_banners: bool,
        dark_invert: bool,
    ) -> Self {
        Self {
            path,
            page,
            bbox_q: [
                (crop_norm[0] * 10_000.0).round() as i32,
                (crop_norm[1] * 10_000.0).round() as i32,
                (crop_norm[2] * 10_000.0).round() as i32,
                (crop_norm[3] * 10_000.0).round() as i32,
            ],
            width_px,
            height_px,
            hide_banners,
            dark_invert,
        }
    }
}

/// Bounded GPU `egui::TextureHandle` LRU cache.
///
/// - Keeps at most `MAX_PAGE_TEXTURES` (~18) full-page textures + `MAX_CROP_TEXTURES` (~24)
///   high-DPI figure/panel crop textures in VRAM so multi-tab memory stays ~80-150 MB.
/// - Also caches the latest rendered fallback texture per `(path, page, dark_invert)` so during
///   smooth `Ctrl+Wheel` zooming the existing GPU texture scales instantaneously with zero blank flash!
pub struct TextureCache {
    pages: LruCache<RenderKey, TextureHandle>,
    page_fallbacks: LruCache<(PathBuf, usize, bool), TextureHandle>,
    crops: LruCache<CropCacheKey, TextureHandle>,
    in_flight_pages: HashSet<RenderKey>,
    in_flight_crops: HashSet<CropCacheKey>,
    pub failed_pages: HashMap<RenderKey, String>,
    next_job_id: u64,
}

impl Default for TextureCache {
    fn default() -> Self {
        Self::new()
    }
}

impl TextureCache {
    pub fn new() -> Self {
        Self {
            pages: LruCache::new(NonZeroUsize::new(MAX_PAGE_TEXTURES).unwrap()),
            page_fallbacks: LruCache::new(NonZeroUsize::new(MAX_FALLBACK_TEXTURES).unwrap()),
            crops: LruCache::new(NonZeroUsize::new(MAX_CROP_TEXTURES).unwrap()),
            in_flight_pages: HashSet::new(),
            in_flight_crops: HashSet::new(),
            failed_pages: HashMap::new(),
            next_job_id: 1,
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    pub fn crop_count(&self) -> usize {
        self.crops.len()
    }

    pub fn has_page_for_doc(&self, pdf_path: &Path) -> bool {
        self.pages.iter().any(|(k, _)| k.path == pdf_path)
    }

    pub fn has_in_flight(&self) -> bool {
        !self.in_flight_pages.is_empty() || !self.in_flight_crops.is_empty()
    }

    pub fn clear_in_flight_pages(&mut self) {
        self.in_flight_pages.clear();
        self.failed_pages.clear();
    }

    /// Remove all in-flight page/crop requests and recorded failures belonging to `pdf_path`.
    pub fn clear_in_flight_for_doc(&mut self, pdf_path: &Path) {
        self.in_flight_pages.retain(|k| k.path != pdf_path);
        self.in_flight_crops.retain(|k| k.path != pdf_path);
        self.failed_pages.retain(|k, _| k.path != pdf_path);
    }

    pub fn clear_all(&mut self) {
        self.pages.clear();
        self.page_fallbacks.clear();
        self.crops.clear();
        self.in_flight_pages.clear();
        self.in_flight_crops.clear();
        self.failed_pages.clear();
    }

    /// Poll completed bitmaps and render errors from `PdfEngine`, uploading completed textures
    /// and recording failed render keys so pages never stall indefinitely.
    pub fn pump_ready(&mut self, ctx: &egui::Context, engine: &PdfEngine) -> usize {
        let bitmaps = engine.poll_rendered();
        let uploaded = if bitmaps.is_empty() {
            0
        } else {
            self.ingest_rendered(ctx, bitmaps)
        };

        let failed = engine.drain_failed();
        let had_failed = !failed.is_empty();
        for (key, err) in failed {
            self.in_flight_pages.remove(&key);
            self.in_flight_crops.retain(|ck| {
                !(ck.path == key.path
                    && ck.page == key.page
                    && ck.width_px == key.width_px
                    && ck.height_px == key.height_px
                    && ck.hide_banners == key.hide_banners
                    && ck.dark_invert == key.dark_invert)
            });
            self.failed_pages.insert(key, err);
        }

        if uploaded > 0 || had_failed {
            ctx.request_repaint();
        }
        uploaded
    }

/// Convert a rendered full-page PDF RGBA8 bitmap into a paper-transparent premultiplied
/// `ColorImage` so highlights painted beneath the page shine cleanly through paper pixels
/// while text glyphs stay 100% razor-sharp on top (and unhighlighted pixels composite back
/// onto `page_bg` bit-for-bit identically).
fn rgba_to_paper_transparent_image(
    width: usize,
    height: usize,
    rgba: &[u8],
    dark_invert: bool,
) -> ColorImage {
    let mut premul = Vec::with_capacity(rgba.len());
    if !dark_invert {
        // White paper (255, 255, 255) -> alpha = 0; pure black ink (0, 0, 0) -> alpha = 255, premul = (0, 0, 0).
        // Exact mathematical Color-to-Alpha identity: src_pre + (1 - a) * 255 == (r - min) + min == r.
        for px in rgba.chunks_exact(4) {
            let r = px[0];
            let g = px[1];
            let b = px[2];
            let min_c = r.min(g).min(b);
            premul.push(r - min_c);
            premul.push(g - min_c);
            premul.push(b - min_c);
            premul.push(255 - min_c);
        }
    } else {
        // Dark PDF paper is #121826 (18, 24, 38) -> alpha = 0; crisp bright text (~236, 240, 246) -> ~opaque.
        const BG: [f32; 3] = [18.0, 24.0, 38.0];
        for px in rgba.chunks_exact(4) {
            let rgb = [px[0] as f32, px[1] as f32, px[2] as f32];
            let mut af = 0.0_f32;
            for i in 0..3 {
                let c = rgb[i];
                let b = BG[i];
                let req = if c > b {
                    (c - b) / (255.0 - b)
                } else if c < b {
                    (b - c) / b
                } else {
                    0.0
                };
                if req > af {
                    af = req;
                }
            }
            let a_u8 = (af.clamp(0.0, 1.0) * 255.0).round() as u8;
            let inv_a = 1.0 - (a_u8 as f32 / 255.0);
            let max_pre = a_u8 as f32;
            premul.push((rgb[0] - inv_a * BG[0]).clamp(0.0, max_pre).round() as u8);
            premul.push((rgb[1] - inv_a * BG[1]).clamp(0.0, max_pre).round() as u8);
            premul.push((rgb[2] - inv_a * BG[2]).clamp(0.0, max_pre).round() as u8);
            premul.push(a_u8);
        }
    }
    ColorImage::from_rgba_premultiplied([width, height], &premul)
}

    /// Upload any completed RGBA8 bitmaps from `PdfEngine::poll_rendered()` into GPU textures.
    pub fn ingest_rendered(&mut self, ctx: &egui::Context, bitmaps: Vec<RenderedBitmap>) -> usize {
        let mut uploaded = 0usize;
        for bmp in bitmaps {
            let expected = (bmp.width as usize)
                .saturating_mul(bmp.height as usize)
                .saturating_mul(4);
            if bmp.width == 0 || bmp.height == 0 || bmp.rgba.len() != expected {
                continue;
            }
            let color_img = if bmp.crop_norm.is_some() {
                ColorImage::from_rgba_unmultiplied(
                    [bmp.width as usize, bmp.height as usize],
                    &bmp.rgba,
                )
            } else {
                Self::rgba_to_paper_transparent_image(
                    bmp.width as usize,
                    bmp.height as usize,
                    &bmp.rgba,
                    bmp.key.dark_invert,
                )
            };
            let name = match bmp.crop_norm {
                Some(c) => format!(
                    "pdf_crop_{}_p{}_{}x{}_{:.3}_{:.3}_d{}",
                    bmp.job_id,
                    bmp.key.page,
                    bmp.width,
                    bmp.height,
                    c[0],
                    c[1],
                    u8::from(bmp.key.dark_invert)
                ),
                None => format!(
                    "pdf_page_{}_p{}_{}x{}_d{}",
                    bmp.job_id,
                    bmp.key.page,
                    bmp.width,
                    bmp.height,
                    u8::from(bmp.key.dark_invert)
                ),
            };
            let handle = ctx.load_texture(name, color_img, TextureOptions::LINEAR);
            if let Some(crop_norm) = bmp.crop_norm {
                let ckey = CropCacheKey::from_parts(
                    bmp.key.path.clone(),
                    bmp.key.page,
                    crop_norm,
                    bmp.key.width_px,
                    bmp.key.height_px,
                    bmp.key.hide_banners,
                    bmp.key.dark_invert,
                );
                self.in_flight_crops.remove(&ckey);
                self.crops.put(ckey, handle);
            } else {
                self.in_flight_pages.remove(&bmp.key);
                self.failed_pages.remove(&bmp.key);
                let fb_key = (bmp.key.path.clone(), bmp.key.page, bmp.key.dark_invert);
                self.page_fallbacks.put(fb_key, handle.clone());
                self.pages.put(bmp.key, handle);
            }
            uploaded += 1;
        }
        uploaded
    }

    /// Fetch exact cached page texture (updating LRU recency).
    pub fn get_page(&mut self, key: &RenderKey) -> Option<TextureHandle> {
        self.pages.get(key).cloned()
    }

    /// Fetch most recent fallback texture for `(path, page, dark_invert)` to scale smoothly
    /// while a higher/lower DPI re-render is in flight.
    pub fn get_page_fallback(
        &mut self,
        path: &Path,
        page: usize,
        dark_invert: bool,
    ) -> Option<TextureHandle> {
        let k = (path.to_path_buf(), page, dark_invert);
        self.page_fallbacks.get(&k).cloned()
    }

    /// Enqueue an async full-page render request if not already cached or in flight.
    pub fn request_page(
        &mut self,
        engine: &PdfEngine,
        generation: u64,
        priority: RenderPriority,
        key: RenderKey,
    ) {
        if self.pages.contains(&key) || self.failed_pages.contains_key(&key) {
            return;
        }
        // Always allow promoting a Prefetch job to Visible; otherwise skip duplicate in-flight
        if self.in_flight_pages.contains(&key) && priority != RenderPriority::Visible {
            return;
        }
        let job_id = self.next_job_id;
        self.next_job_id = self.next_job_id.wrapping_add(1);
        self.in_flight_pages.insert(key.clone());
        engine.request_render(RenderRequest {
            job_id,
            generation,
            priority,
            key,
            crop_norm: None,
        });
    }

    /// Fetch or asynchronously enqueue a high-DPI GPU crop texture for a figure/panel,
    /// honoring `dark_invert` so crops match the Reader's Dark PDF mode.
    #[allow(clippy::too_many_arguments)]
    pub fn get_or_request_crop(
        &mut self,
        engine: &PdfEngine,
        generation: u64,
        path: &Path,
        page: usize,
        crop_norm: [f32; 4],
        page_pt: (f32, f32),
        dpi: f32,
        hide_banners: bool,
        dark_invert: bool,
    ) -> Option<TextureHandle> {
        let x0 = crop_norm[0].min(crop_norm[2]).clamp(0.0, 1.0);
        let y0 = crop_norm[1].min(crop_norm[3]).clamp(0.0, 1.0);
        let x1 = crop_norm[0].max(crop_norm[2]).clamp(0.0, 1.0);
        let y1 = crop_norm[1].max(crop_norm[3]).clamp(0.0, 1.0);
        let clean_crop = [x0, y0, x1, y1];

        let scale = dpi.clamp(72.0, 425.0) / 72.0;
        let raw_w = ((x1 - x0).max(0.01) * page_pt.0.max(100.0) * scale)
            .round()
            .max(16.0) as u32;
        let raw_h = ((y1 - y0).max(0.01) * page_pt.1.max(100.0) * scale)
            .round()
            .max(16.0) as u32;
        let (width_px, height_px) = clamp_render_dims(raw_w, raw_h);

        let ckey = CropCacheKey::from_parts(
            path.to_path_buf(),
            page,
            clean_crop,
            width_px,
            height_px,
            hide_banners,
            dark_invert,
        );
        if let Some(tex) = self.crops.get(&ckey) {
            return Some(tex.clone());
        }
        let fallback_bbox = ckey.bbox_q;
        if !self.in_flight_crops.contains(&ckey) {
            let job_id = self.next_job_id;
            self.next_job_id = self.next_job_id.wrapping_add(1);
            self.in_flight_crops.insert(ckey);
            engine.request_render(RenderRequest {
                job_id,
                generation,
                priority: RenderPriority::Crop,
                key: RenderKey {
                    path: path.to_path_buf(),
                    page,
                    width_px,
                    height_px,
                    hide_banners,
                    dark_invert,
                },
                crop_norm: Some(clean_crop),
            });
        }
        // Fallback to any already-cached resolution of the exact same crop & dark-mode setting so
        // live HoverCard resizing scales smoothly at 60 FPS with zero blank flash while higher DPI renders.
        self.crops
            .iter()
            .find(|(k, _)| {
                k.path == path
                    && k.page == page
                    && k.bbox_q == fallback_bbox
                    && k.hide_banners == hide_banners
                    && k.dark_invert == dark_invert
            })
            .map(|(_, tex)| tex.clone())
    }
}

/// Compute pixel dimensions for rendering a page at `scale * dpr`, capped cleanly at `MAX_CANVAS_PIXELS`.
pub fn clamp_render_dims(w: u32, h: u32) -> (u32, u32) {
    let w = w.max(1);
    let h = h.max(1);
    let pixels = (w as u64) * (h as u64);
    if pixels <= MAX_CANVAS_PIXELS as u64 {
        return (w, h);
    }
    let ratio = ((MAX_CANVAS_PIXELS as f64) / (pixels as f64)).sqrt();
    (
        ((w as f64) * ratio).floor().max(1.0) as u32,
        ((h as f64) * ratio).floor().max(1.0) as u32,
    )
}

fn compute_page_render_px(base_w: f32, base_h: f32, scale: f32, dpr: f32) -> (u32, u32) {
    let eff_dpr = dpr.clamp(1.0, 2.0).min((2.5 / scale.max(0.5)).max(1.0));
    let w = (base_w * scale * eff_dpr).round().max(16.0) as u32;
    let h = (base_h * scale * eff_dpr).round().max(16.0) as u32;
    clamp_render_dims(w, h)
}

// =================================================================================================
// TAB & READER STATE
// =================================================================================================

/// Active text selection dragged on a PDF page.
#[derive(Debug, Clone)]
pub struct TextSelection {
    pub page: usize,
    pub text: String,
    pub rects: Vec<[f32; 4]>,
    pub start_norm: [f32; 2],
    pub end_norm: [f32; 2],
    pub is_dragging: bool,
}

/// Floating popover state for creating a new comment OR editing an existing highlight/comment.
#[derive(Debug, Clone)]
pub struct NoteComposerState {
    pub existing_id: Option<String>,
    pub ann_type: String,
    pub page: usize,
    pub rects: Vec<[f32; 4]>,
    pub selected_text: String,
    pub comment: String,
    pub color: String,
    pub anchor_pos: Pos2,
    pub copied_until: Option<f64>,
    pub needs_focus: bool,
}

/// Per-pane middle-mouse fast drag panning and click-to-autoscroll state.
#[derive(Debug, Clone, Default)]
pub struct PdfPaneScrollState {
    pub middle_drag_active: bool,
    pub middle_press_pos: Option<Pos2>,
    pub middle_last_pos: Option<Pos2>,
    pub middle_moved_distance: f32,
    pub autoscroll_anchor: Option<Pos2>,
}

/// Per-paper persistent reader tab state.
#[derive(Debug, Clone, Copy)]
pub struct ZoomAnchor {
    pub page: usize,
    pub frac_x: f32,
    pub frac_y: f32,
    pub rel_x: f32,
    pub rel_y: f32,
}

#[derive(Debug, Clone)]
pub struct ReaderTabState {
    pub paper_id: String,
    pub pdf_path: Option<PathBuf>,
    pub load_error: Option<String>,
    pub page_sizes: Vec<PageSize>,
    pub raw_pages: HashMap<usize, RawPageData>,
    pub analysis: Option<PaperAnalysis>,
    pub analysis_status_msg: Option<String>,
    pub annotations: Vec<AnnotationItem>,
    pub undo_stack: Vec<String>,
    pub note_content: String,
    pub note_updated_at: String,
    pub scale: f32,
    pub target_scale: f32,
    pub visual_scale: f32,
    pub zoom_anchor: Option<ZoomAnchor>,
    pub zoom_settle_at: Option<f64>,
    pub scroll_y: f32,
    pub scroll_x: f32,
    pub pending_scroll_y: Option<f32>,
    pub pending_scroll_x: Option<f32>,
    pub middle_scroll: PdfPaneScrollState,
    pub current_page: usize,
    pub page_jump_input: String,
    pub pinned: Option<PinnedItem>,
    pub return_stack: Vec<(usize, String)>,
    pub search_open: bool,
    pub search_query: String,
    pub search_matches: Vec<PdfSearchMatch>,
    pub search_cursor: usize,
    pub last_searched_query: String,
    pub active_selection: Option<TextSelection>,
    pub selection_popover_pos: Option<Pos2>,
    pub show_selection_colors: bool,
    pub editing_note_popover: Option<NoteComposerState>,
    pub hover_target: Option<HoverTarget>,
    pub hover_locked: bool,
    pub hover_close_at: Option<f64>,
    pub hover_pending: Option<(HoverTarget, f64)>,
    pub hover_pointer_inside_card: bool,
    pub flash_mention_id: Option<(String, f64)>,
    pub render_generation: u64,
    pub auto_fit_done: bool,
    pub last_fitted_viewport_w: f32,
    pub hover_image_scale: f32,
    pub hover_text_scale: f32,
    pub last_saved_reading_pos: Option<(usize, f32)>,
    pub reading_pos_dirty_at: Option<f64>,
    pub pending_restore_pos: Option<ReadingPosition>,
    pub search_focus_requested: bool,
}

impl ReaderTabState {
    pub fn new(paper_id: String, pdf_path: Option<PathBuf>) -> Self {
        Self {
            paper_id,
            pdf_path,
            load_error: None,
            page_sizes: Vec::new(),
            raw_pages: HashMap::new(),
            analysis: None,
            analysis_status_msg: None,
            annotations: Vec::new(),
            undo_stack: Vec::new(),
            note_content: String::new(),
            note_updated_at: String::new(),
            scale: 1.5,
            target_scale: 1.5,
            visual_scale: 1.5,
            zoom_anchor: None,
            zoom_settle_at: None,
            scroll_y: 0.0,
            scroll_x: 0.0,
            pending_scroll_y: None,
            pending_scroll_x: None,
            middle_scroll: PdfPaneScrollState::default(),
            current_page: 1,
            page_jump_input: "1".to_string(),
            pinned: None,
            return_stack: Vec::new(),
            search_open: false,
            search_query: String::new(),
            search_matches: Vec::new(),
            search_cursor: 0,
            last_searched_query: String::new(),
            active_selection: None,
            selection_popover_pos: None,
            show_selection_colors: false,
            editing_note_popover: None,
            hover_target: None,
            hover_locked: false,
            hover_close_at: None,
            hover_pending: None,
            hover_pointer_inside_card: false,
            flash_mention_id: None,
            render_generation: 1,
            auto_fit_done: false,
            last_fitted_viewport_w: 0.0,
            hover_image_scale: 1.0,
            hover_text_scale: 1.0,
            last_saved_reading_pos: None,
            reading_pos_dirty_at: None,
            pending_restore_pos: None,
            search_focus_requested: false,
        }
    }

    pub fn page_count(&self) -> usize {
        if !self.page_sizes.is_empty() {
            self.page_sizes.len()
        } else if let Some(an) = &self.analysis {
            an.page_count.max(an.page_sizes.len())
        } else {
            self.raw_pages.len()
        }
    }

    pub fn page_size_pt(&self, page_1based: usize) -> (f32, f32) {
        if let Some(ps) = self.page_sizes.iter().find(|p| p.page == page_1based) {
            return (ps.width.max(100.0), ps.height.max(100.0));
        }
        if let Some(an) = &self.analysis {
            if let Some(ps) = an.page_sizes.iter().find(|p| p.page == page_1based) {
                return (ps.width.max(100.0), ps.height.max(100.0));
            }
        }
        if let Some(rp) = self.raw_pages.get(&page_1based) {
            return (rp.width.max(100.0), rp.height.max(100.0));
        }
        (595.0, 842.0)
    }

    /// Compute vertical layout `(page_1based, y_top, width_px, height_px)` for all pages at `scale`.
    pub fn compute_page_layout(&self, scale: f32) -> (Vec<(usize, f32, f32, f32)>, f32, f32) {
        let count = self.page_count();
        let mut y = PAGE_PAD_TOP;
        let mut max_w = 0.0_f32;
        let mut layout = Vec::with_capacity(count);
        for pno in 1..=count {
            let (bw, bh) = self.page_size_pt(pno);
            let w = (bw * scale).round();
            let h = (bh * scale).round();
            layout.push((pno, y, w, h));
            max_w = max_w.max(w);
            y += h + PAGE_GAP;
        }
        let total_h = (y + PAGE_PAD_BOTTOM).max(200.0);
        (layout, max_w, total_h)
    }

    /// Scroll to `target_page` (optionally highlighting a mention sentence and recording return stack).
    pub fn jump_to_page(
        &mut self,
        target_page: usize,
        label: Option<&str>,
        highlight_mention_id: Option<String>,
        now: f64,
    ) {
        let total = self.page_count().max(1);
        let page = target_page.clamp(1, total);

        if let Some(lbl) = label {
            if page != self.current_page {
                if self.return_stack.len() >= 8 {
                    self.return_stack.remove(0);
                }
                self.return_stack
                    .push((self.current_page, format!("p. {} ({lbl})", self.current_page)));
            }
        }

        let (layout, _, _) = self.compute_page_layout(self.target_scale);
        if let Some(&(_, y_top, _, h)) = layout.iter().find(|(p, _, _, _)| *p == page) {
            let mut desired_y = (y_top - 12.0).max(0.0);
            if let Some(ref mid) = highlight_mention_id {
                if let Some(an) = &self.analysis {
                    if let Some(m) = an.mentions.iter().find(|m| m.id == *mid) {
                        let rects = if !m.excerpt_rects.is_empty() {
                            &m.excerpt_rects
                        } else {
                            &m.rects
                        };
                        if let Some(y_norm) = rects.iter().map(|r| r[1]).reduce(f32::min) {
                            desired_y = (y_top + y_norm * h - 180.0).max(0.0);
                        }
                    }
                }
                self.flash_mention_id = Some((mid.clone(), now + 2.6));
            }
            self.pending_scroll_y = Some(desired_y);
            self.current_page = page;
            self.page_jump_input = page.to_string();
        }
        self.hover_target = None;
        self.hover_pending = None;
        self.hover_locked = false;
    }

    pub fn jump_back(&mut self, now: f64) {
        if let Some((page, _)) = self.return_stack.pop() {
            self.jump_to_page(page, None, None, now);
        }
    }

    /// Return all figures for this paper (main + extended + linked supplementary figures).
    pub fn all_figures(&self) -> Vec<FigureData> {
        let Some(an) = &self.analysis else {
            return Vec::new();
        };
        let mut all = an.figures.clone();
        for s in &an.supplements {
            all.extend(s.figures.iter().cloned());
        }
        all
    }
}

/// Shared chrome/toolbar state for the native GPU Reader view.
#[derive(Debug, Clone)]
pub struct ReaderViewState {
    pub tool_mode: ReaderToolMode,
    pub highlight_color: String,
    pub overlays: OverlayVisibility,
    pub show_sidebar: bool,
    pub show_hints: bool,
    pub dark_pdf: bool,
    pub hide_preprint_banners: bool,
    pub split_paper_id: Option<String>,
    pub split_ratio: f32,
    pub inspector_width: f32,
    pub metadata_drawer_width: f32,
    pub notes_drawer_width: f32,
    pub show_metadata_drawer: bool,
    pub show_notes_drawer: bool,
    pub metadata_drawer: MetadataDrawerState,
    pub notes_drawer: NotesDrawerState,
    pub inspector: InspectorPanelState,
    pub hover_card: HoverCardState,
    pub panel_editor: Option<PanelEditorState>,
    pub tab_picker_query: String,
    pub dismissed_refine_banners: HashSet<String>,
}

impl Default for ReaderViewState {
    fn default() -> Self {
        Self {
            tool_mode: ReaderToolMode::Read,
            highlight_color: "yellow".to_string(),
            overlays: OverlayVisibility::default(),
            show_sidebar: false,
            show_hints: false,
            dark_pdf: false,
            hide_preprint_banners: true,
            split_paper_id: None,
            split_ratio: 0.5,
            inspector_width: 320.0,
            metadata_drawer_width: 360.0,
            notes_drawer_width: 370.0,
            show_metadata_drawer: false,
            show_notes_drawer: false,
            metadata_drawer: MetadataDrawerState::default(),
            notes_drawer: NotesDrawerState::default(),
            inspector: InspectorPanelState::default(),
            hover_card: HoverCardState::default(),
            panel_editor: None,
            tab_picker_query: String::new(),
            dismissed_refine_banners: HashSet::new(),
        }
    }
}

// =================================================================================================
// MAIN READER VIEW ENTRYPOINT
// =================================================================================================

/// Context arguments passed each frame into `show_reader_view`.
pub struct ReaderContext<'a> {
    pub engine: &'a PdfEngine,
    pub textures: &'a mut TextureCache,
    pub papers: &'a [PaperSummary],
    pub paper_paths: &'a HashMap<String, PathBuf>,
    pub collections: &'a [CollectionItem],
    #[allow(dead_code)]
    pub open_tab_ids: &'a [String],
    pub active_paper_id: Option<&'a str>,
    pub tabs: &'a mut HashMap<String, ReaderTabState>,
    pub highlight_labels: &'a BTreeMap<String, String>,
    pub vlm_available: bool,
}

fn resolve_crop_path_size_gen(
    source_paper_id: &str,
    page: usize,
    paper_paths: &HashMap<String, PathBuf>,
    tabs: &HashMap<String, ReaderTabState>,
) -> Option<(PathBuf, (f32, f32), u64)> {
    let path = paper_paths
        .get(source_paper_id)
        .cloned()
        .or_else(|| tabs.get(source_paper_id).and_then(|t| t.pdf_path.clone()))?;
    let (pt, render_gen) = tabs
        .get(source_paper_id)
        .map(|t| (t.page_size_pt(page), t.render_generation))
        .unwrap_or(((612.0, 792.0), 1));
    Some((path, pt, render_gen))
}

fn pt_in_norm_rect(nx: f32, ny: f32, r: [f32; 4], pad: f32) -> bool {
    nx >= r[0] - pad && nx <= r[2] + pad && ny >= r[1] - pad && ny <= r[3] + pad
}

fn pt_in_norm_rect_xy(nx: f32, ny: f32, r: [f32; 4], pad_x: f32, pad_y: f32) -> bool {
    nx >= r[0] - pad_x && nx <= r[2] + pad_x && ny >= r[1] - pad_y && ny <= r[3] + pad_y
}

fn norm_to_screen_rect(r: [f32; 4], page_rect: Rect) -> Rect {
    Rect::from_min_max(
        Pos2::new(
            page_rect.left() + r[0] * page_rect.width(),
            page_rect.top() + r[1] * page_rect.height(),
        ),
        Pos2::new(
            page_rect.left() + r[2] * page_rect.width(),
            page_rect.top() + r[3] * page_rect.height(),
        ),
    )
}

/// Enforced minimum screen rect for citation mentions (`minW = 0.006`, `minH = 0.008`, and
/// at least `8.0 x 10.0 px` centered on the rect) so tiny Nature/Science superscripts are clear.
fn citation_screen_rect(r: [f32; 4], page_rect: Rect) -> Rect {
    let w_norm = (r[2] - r[0]).max(0.006);
    let h_norm = (r[3] - r[1]).max(0.008);
    let cx = page_rect.left() + 0.5 * (r[0] + r[2]) * page_rect.width();
    let cy = page_rect.top() + 0.5 * (r[1] + r[3]) * page_rect.height();
    let w_px = (w_norm * page_rect.width()).max(8.0);
    let h_px = (h_norm * page_rect.height()).max(10.0);
    Rect::from_center_size(Pos2::new(cx, cy), Vec2::new(w_px, h_px))
}

/// Hit-test a citation rect with generous screen-pixel padding for narrow superscript digits.
/// Returns `(is_hit, is_narrow_superscript)`.
fn citation_rect_hit(nx: f32, ny: f32, r: [f32; 4], page_rect: Rect) -> (bool, bool) {
    let raw_sr_w = (r[2] - r[0]).max(0.0) * page_rect.width();
    let is_narrow = raw_sr_w < 18.0;
    let (pad_x, pad_y) = if is_narrow {
        (
            3.5 / page_rect.width().max(1.0),
            3.0 / page_rect.height().max(1.0),
        )
    } else {
        (0.002, 0.002)
    };
    (pt_in_norm_rect_xy(nx, ny, r, pad_x, pad_y), is_narrow)
}

/// Draw crisp dashed line segments from `a` to `b`.
fn paint_dashed_line(
    painter: &egui::Painter,
    a: Pos2,
    b: Pos2,
    dash: f32,
    gap: f32,
    stroke: Stroke,
) {
    let delta = b - a;
    let total_len = delta.length();
    if total_len <= 0.5 || dash <= 0.0 {
        return;
    }
    let dir = delta / total_len;
    let step = dash + gap.max(0.0);
    let mut dist = 0.0_f32;
    while dist < total_len {
        let seg_end = (dist + dash).min(total_len);
        painter.line_segment([a + dir * dist, a + dir * seg_end], stroke);
        dist += step;
    }
}

/// Draw crisp dashed segments cleanly along all 4 edges (top, right, bottom, left) of `rect`.
fn paint_dashed_rect(
    painter: &egui::Painter,
    rect: Rect,
    dash: f32,
    gap: f32,
    stroke: Stroke,
) {
    let tl = rect.left_top();
    let tr = rect.right_top();
    let br = rect.right_bottom();
    let bl = rect.left_bottom();
    paint_dashed_line(painter, tl, tr, dash, gap, stroke);
    paint_dashed_line(painter, tr, br, dash, gap, stroke);
    paint_dashed_line(painter, br, bl, dash, gap, stroke);
    paint_dashed_line(painter, bl, tl, dash, gap, stroke);
}

/// Saturated accent color corresponding to a named highlight/comment swatch for crisp underlines,
/// outlines, badge halos, and floating preview card accent bars.
fn comment_accent_color(color_name: &str, dark_surface: bool) -> Color32 {
    match color_name.trim().to_ascii_lowercase().as_str() {
        "green" => {
            if dark_surface {
                Color32::from_rgb(0x4a, 0xde, 0x80)
            } else {
                Color32::from_rgb(0x16, 0xa3, 0x4a)
            }
        }
        "blue" => {
            if dark_surface {
                Color32::from_rgb(0x60, 0xa5, 0xfa)
            } else {
                Color32::from_rgb(0x25, 0x63, 0xeb)
            }
        }
        "pink" => {
            if dark_surface {
                Color32::from_rgb(0xf4, 0x72, 0xb6)
            } else {
                Color32::from_rgb(0xdb, 0x27, 0x77)
            }
        }
        "orange" => {
            if dark_surface {
                Color32::from_rgb(0xfb, 0x92, 0x3c)
            } else {
                Color32::from_rgb(0xea, 0x58, 0x0c)
            }
        }
        "purple" => {
            if dark_surface {
                Color32::from_rgb(0xa7, 0x8b, 0xfa)
            } else {
                Color32::from_rgb(0x7c, 0x3a, 0xed)
            }
        }
        _ => {
            if dark_surface {
                Color32::from_rgb(0xfa, 0xcc, 0x15)
            } else {
                Color32::from_rgb(0xca, 0x8a, 0x04)
            }
        }
    }
}

/// Screen center of a comment badge (`ann_type == "note"`):
/// - Text-anchored comments sit at the right end of the last line of the commented text.
/// - Point comments sit right at the clicked `(first[0], first[1])` point.
fn comment_badge_center(ann: &AnnotationItem, page_rect: Rect) -> (Pos2, bool) {
    let anchored = is_text_anchored_note(ann);
    let (nx, ny) = if anchored {
        let last_r = ann.rects.last().copied().unwrap_or([0.5, 0.5, 0.5, 0.5]);
        ((last_r[2] + 0.008).min(0.982), 0.5 * (last_r[1] + last_r[3]))
    } else {
        let first_r = ann.rects.first().copied().unwrap_or([0.5, 0.5, 0.5, 0.5]);
        (first_r[0], first_r[1])
    };
    (
        Pos2::new(
            page_rect.left() + nx * page_rect.width(),
            page_rect.top() + ny * page_rect.height(),
        ),
        anchored,
    )
}

/// Fast check whether normalized page coordinates `(nx, ny)` lie over selectable PDF text.
fn is_over_page_text(raw_page: &RawPageData, nx: f32, ny: f32) -> bool {
    if !raw_page.words.is_empty() {
        raw_page
            .words
            .iter()
            .any(|w| pt_in_norm_rect_xy(nx, ny, w.bbox, 0.005, 0.003))
    } else {
        raw_page.chars.iter().any(|c| {
            !c.ch.is_whitespace()
                && (c.bbox[2] - c.bbox[0]) > 1e-5
                && pt_in_norm_rect_xy(nx, ny, c.bbox, 0.004, 0.003)
        })
    }
}

/// Fit `tab` cleanly to `viewport_w`, advancing `render_generation` for immediate crisp rendering
/// while preserving the exact vertical reading anchor `(page, frac)`.
fn refit_tab_to_viewport(
    tab: &mut ReaderTabState,
    viewport_w: f32,
    engine: &PdfEngine,
    textures: &mut TextureCache,
) {
    let old_anchor = if tab.auto_fit_done && tab.pending_restore_pos.is_none() {
        let (old_layout, _, _) = tab.compute_page_layout(tab.target_scale);
        let cur_y = tab.pending_scroll_y.unwrap_or(tab.scroll_y);
        old_layout.iter().find_map(|&(pno, y_top, _, h)| {
            if y_top + h > cur_y + 8.0 {
                let frac = ((cur_y - y_top) / h.max(1.0)).clamp(0.0, 0.995);
                Some((pno, frac))
            } else {
                None
            }
        })
    } else {
        None
    };

    let (page_w, _) = tab.page_size_pt(tab.current_page.max(1));
    let fit_s = ((viewport_w - 56.0) / page_w.max(200.0)).clamp(MIN_ZOOM_SCALE, 2.4);
    tab.scale = fit_s;
    tab.target_scale = fit_s;
    tab.visual_scale = fit_s;
    tab.zoom_anchor = None;
    tab.auto_fit_done = true;
    tab.last_fitted_viewport_w = viewport_w;
    tab.zoom_settle_at = None;
    tab.render_generation = tab.render_generation.wrapping_add(1);
    if let Some(ref pdf_path) = tab.pdf_path {
        engine.cancel_doc_generation_below(pdf_path, tab.render_generation);
        textures.clear_in_flight_for_doc(pdf_path);
    }

    if let Some((apage, afrac)) = old_anchor {
        let (new_layout, _, _) = tab.compute_page_layout(fit_s);
        if let Some(&(_, y_top, _, h)) = new_layout.iter().find(|(p, _, _, _)| *p == apage) {
            tab.pending_scroll_y = Some((y_top + afrac * h).max(0.0));
            tab.pending_scroll_x = Some(0.0);
        }
    }
}

/// Real-time proportional PDF zoom refit while dragging a side panel divider (Inspector,
/// sidebar, split pane) or resizing the window.
///
/// Updates `tab.target_scale` immediately on every frame so cached GPU textures stretch/shrink
/// smoothly at 60–120 FPS while preserving vertical reading position, and schedules debounced
/// high-DPI re-rasterization via `zoom_settle_at` (~100ms after width stops changing).
fn apply_live_viewport_width_resize(
    tab: &mut ReaderTabState,
    viewport_w: f32,
    now: f64,
) -> bool {
    let old_w = tab.last_fitted_viewport_w;
    if old_w <= 0.0 || viewport_w <= 160.0 || (viewport_w - old_w).abs() <= 1.0 {
        return false;
    }

    let old_anchor = if tab.auto_fit_done && tab.pending_restore_pos.is_none() {
        let (old_layout, _, _) = tab.compute_page_layout(tab.target_scale);
        let cur_y = tab.pending_scroll_y.unwrap_or(tab.scroll_y);
        old_layout.iter().find_map(|&(pno, y_top, _, h)| {
            if y_top + h > cur_y + 8.0 {
                let frac = ((cur_y - y_top) / h.max(1.0)).clamp(0.0, 0.995);
                Some((pno, frac))
            } else {
                None
            }
        })
    } else {
        None
    };

    let old_eff = (old_w - 56.0).max(120.0);
    let new_eff = (viewport_w - 56.0).max(120.0);
    let next_scale = (tab.target_scale * (new_eff / old_eff))
        .clamp(MIN_ZOOM_SCALE, MAX_ZOOM_SCALE);
    tab.last_fitted_viewport_w = viewport_w;

    if (next_scale - tab.target_scale).abs() <= 1e-4 {
        return false;
    }

    tab.target_scale = next_scale;
    tab.visual_scale = next_scale;
    tab.zoom_anchor = None;
    tab.zoom_settle_at = Some(now + 0.12);

    if let Some((apage, afrac)) = old_anchor {
        let (new_layout, _, _) = tab.compute_page_layout(next_scale);
        if let Some(&(_, y_top, _, h)) = new_layout.iter().find(|(p, _, _, _)| *p == apage) {
            tab.pending_scroll_y = Some((y_top + afrac * h).max(0.0));
        }
    }
    let (page_w, _) = tab.page_size_pt(tab.current_page.max(1));
    if page_w * next_scale + 16.0 <= (viewport_w - 16.0).max(120.0) {
        tab.pending_scroll_x = Some(0.0);
    }
    true
}

/// Whether a saved text-anchored comment should draw its anchored text underline/highlight.
///
/// Only visible when hovered or actively being edited, unless toolbar `Hints` is toggled ON.
fn should_show_text_comment_underline(
    is_hovered: bool,
    is_editing: bool,
    show_hints: bool,
) -> bool {
    is_hovered || is_editing || show_hints
}

/// Capture the exact normalized PDF point `(page, frac_x, frac_y)` under a viewport-relative
/// cursor coordinate `(rel_x, rel_y)` so zooming keeps that exact word pinned with zero
/// horizontal centering snap or inter-page gap drift.
fn capture_zoom_anchor(
    tab: &ReaderTabState,
    scale: f32,
    scroll_x: f32,
    scroll_y: f32,
    rel_x: f32,
    rel_y: f32,
    avail_inner_w: f32,
) -> Option<ZoomAnchor> {
    let (layout, max_page_w, _) = tab.compute_page_layout(scale);
    if layout.is_empty() {
        return None;
    }
    let needs_h_scroll = max_page_w + 16.0 > avail_inner_w;
    let canvas_w = if needs_h_scroll {
        (max_page_w + 32.0).max(avail_inner_w)
    } else {
        avail_inner_w
    };
    let content_x = if needs_h_scroll { scroll_x } else { 0.0 } + rel_x;
    let content_y = scroll_y + rel_y;

    // Pick page containing `content_y`, or nearest page vertically if pointer is in a gap.
    let &(page, y_top, page_w, page_h) = layout
        .iter()
        .min_by(|a, b| {
            let da = if content_y < a.1 {
                a.1 - content_y
            } else if content_y > a.1 + a.3 {
                content_y - (a.1 + a.3)
            } else {
                0.0
            };
            let db = if content_y < b.1 {
                b.1 - content_y
            } else if content_y > b.1 + b.3 {
                content_y - (b.1 + b.3)
            } else {
                0.0
            };
            da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
        })?;

    let page_x = ((canvas_w - page_w) * 0.5).max(8.0);
    Some(ZoomAnchor {
        page,
        frac_x: (content_x - page_x) / page_w.max(1.0),
        frac_y: (content_y - y_top) / page_h.max(1.0),
        rel_x,
        rel_y,
    })
}

/// Compute exact `(scroll_x, scroll_y)` at `scale` that pins `anchor` directly under
/// `(anchor.rel_x, anchor.rel_y)` inside the viewport.
fn scroll_for_zoom_anchor(
    tab: &ReaderTabState,
    anchor: ZoomAnchor,
    scale: f32,
    avail_inner_w: f32,
    viewport_h: f32,
) -> Option<(f32, f32)> {
    let (layout, max_page_w, total_h) = tab.compute_page_layout(scale);
    let &(_, y_top, page_w, page_h) = layout.iter().find(|&&(p, _, _, _)| p == anchor.page)?;
    let needs_h_scroll = max_page_w + 16.0 > avail_inner_w;
    let canvas_w = if needs_h_scroll {
        (max_page_w + 32.0).max(avail_inner_w)
    } else {
        avail_inner_w
    };
    let page_x = ((canvas_w - page_w) * 0.5).max(8.0);
    let max_sx = if needs_h_scroll {
        (canvas_w - avail_inner_w).max(0.0)
    } else {
        0.0
    };
    let max_sy = (total_h - viewport_h + 16.0).max(0.0);
    let sx = if needs_h_scroll {
        (page_x + anchor.frac_x * page_w - anchor.rel_x).clamp(0.0, max_sx)
    } else {
        0.0
    };
    let sy = (y_top + anchor.frac_y * page_h - anchor.rel_y).clamp(0.0, max_sy);
    Some((sx, sy))
}

/// Compute single-press middle-mouse autoscroll velocity delta.
///
/// Strictly vertical-only (`x == 0.0`) so slight lateral hand motion never causes sideways drift.
fn compute_middle_autoscroll_delta(anchor: Pos2, pointer: Pos2, dt: f32) -> Vec2 {
    let dy = pointer.y - anchor.y;
    let abs_y = dy.abs();
    if abs_y <= 10.0 {
        return Vec2::ZERO;
    }
    Vec2::new(0.0, dy * (abs_y * 0.045) * dt)
}

/// Sleek non-interactive floating Comment Preview Card rendered on hover over a comment badge,
/// text-anchored comment span, or commented highlight.
fn show_comment_preview_card(
    ctx: &egui::Context,
    pane_id: &str,
    ann: &AnnotationItem,
    anchor_rect: Rect,
    dark: bool,
) {
    let pal = palette(dark);
    let accent_col = comment_accent_color(&ann.color, dark);
    let screen_rect = ctx.content_rect();
    let card_w = 290.0_f32.min((screen_rect.width() - 24.0).max(180.0));

    let has_quote = !ann.selected_text.trim().is_empty();
    let est_h = if has_quote { 155.0 } else { 96.0 };

    let min_x = screen_rect.left() + 10.0;
    let max_x = (screen_rect.right() - card_w - 10.0).max(min_x);
    let prefer_right = anchor_rect.right() + 12.0;
    let x = if prefer_right + card_w <= screen_rect.right() - 10.0 {
        prefer_right
    } else {
        (anchor_rect.left() - card_w - 12.0).clamp(min_x, max_x)
    };
    let min_y = screen_rect.top() + 50.0;
    let max_y = (screen_rect.bottom() - est_h - 12.0).max(min_y);
    let y = (anchor_rect.top() - 8.0).clamp(min_y, max_y);

    Area::new(Id::new(("comment_hover_preview_card", pane_id)))
        .order(Order::Tooltip)
        .interactable(false)
        .fixed_pos(Pos2::new(x, y))
        .movable(false)
        .constrain_to(screen_rect)
        .show(ctx, |ui| {
            let card_resp = Frame::new()
                .fill(pal.bg_surface)
                .stroke(Stroke::new(1.0, pal.border_strong))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin {
                    left: 13,
                    right: 10,
                    top: 8,
                    bottom: 8,
                })
                .shadow(Shadow {
                    offset: [0, 6],
                    blur: 18,
                    spread: 0,
                    color: Color32::from_black_alpha(if dark { 110 } else { 42 }),
                })
                .show(ui, |ui| {
                    ui.set_width(card_w - 23.0);

                    // Header row: icon + title
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 5.0;
                        icons::draw_icon(ui, Icon::MessageSquare, 12.5, accent_col);
                        let hdr = if ann.ann_type == "highlight" {
                            format!("Highlight Note · p. {}", ann.page)
                        } else {
                            format!("Comment · p. {}", ann.page)
                        };
                        ui.label(
                            RichText::new(hdr)
                                .size(11.5)
                                .strong()
                                .color(accent_col),
                        );
                    });

                    ui.add_space(4.0);

                    // Full comment body
                    let comment_trimmed = ann.comment.trim();
                    if comment_trimmed.is_empty() {
                        ui.label(
                            RichText::new("(Empty comment — click to edit)")
                                .size(12.0)
                                .italics()
                                .color(pal.text_muted),
                        );
                    } else {
                        ui.label(
                            RichText::new(comment_trimmed)
                                .size(12.5)
                                .color(pal.text_primary),
                        );
                    }

                    // Quoted anchored text block
                    if has_quote {
                        ui.add_space(6.0);
                        let sel_trimmed = ann.selected_text.trim();
                        let excerpt = if sel_trimmed.chars().count() > 200 {
                            format!("{}...", sel_trimmed.chars().take(197).collect::<String>())
                        } else {
                            sel_trimmed.to_string()
                        };
                        let quote_bg = Color32::from_rgba_unmultiplied(
                            accent_col.r(),
                            accent_col.g(),
                            accent_col.b(),
                            if dark { 24 } else { 18 },
                        );
                        let quote_border = Color32::from_rgba_unmultiplied(
                            accent_col.r(),
                            accent_col.g(),
                            accent_col.b(),
                            if dark { 70 } else { 58 },
                        );
                        Frame::new()
                            .fill(quote_bg)
                            .stroke(Stroke::new(1.0, quote_border))
                            .corner_radius(CornerRadius::same(5))
                            .inner_margin(Margin::symmetric(7, 5))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.label(
                                    RichText::new(format!("\"{excerpt}\""))
                                        .size(11.3)
                                        .italics()
                                        .color(pal.text_secondary),
                                );
                            });
                    }

                    ui.add_space(5.0);
                    ui.label(
                        RichText::new("Click to edit")
                            .size(10.5)
                            .color(pal.text_muted),
                    );
                })
                .response;

            // Colored left accent bar
            let bar_rect = Rect::from_min_max(
                card_resp.rect.min,
                Pos2::new(card_resp.rect.left() + 3.5, card_resp.rect.bottom()),
            );
            ui.painter().rect_filled(
                bar_rect,
                CornerRadius {
                    nw: 8,
                    sw: 8,
                    ne: 0,
                    se: 0,
                },
                accent_col,
            );
        });
}

fn is_text_anchored_note(ann: &AnnotationItem) -> bool {
    if ann.ann_type != "note" {
        return false;
    }
    if !ann.selected_text.trim().is_empty() {
        return true;
    }
    ann.rects.iter().any(|r| r[2] - r[0] > 0.008)
}

fn truncate_to_width(painter: &egui::Painter, text: &str, font_id: FontId, max_w: f32) -> String {
    if max_w <= 12.0 || text.is_empty() {
        return String::new();
    }
    let full = painter.layout_no_wrap(text.to_string(), font_id.clone(), Color32::WHITE);
    if full.size().x <= max_w {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut lo = 0usize;
    let mut hi = chars.len();
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let cand: String = chars[..mid].iter().collect::<String>() + "…";
        let w = painter
            .layout_no_wrap(cand, font_id.clone(), Color32::WHITE)
            .size()
            .x;
        if w <= max_w {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    if lo == 0 {
        String::new()
    } else {
        chars[..lo].iter().collect::<String>() + "…"
    }
}

fn paint_toolbar_divider(ui: &mut Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(7.0, 28.0), Sense::hover());
    if ui.is_rect_visible(rect) {
        let x = rect.center().x;
        ui.painter().line_segment(
            [Pos2::new(x, rect.center().y - 9.0), Pos2::new(x, rect.center().y + 9.0)],
            Stroke::new(1.0, color),
        );
    }
}

fn reader_toolbar_btn(ui: &mut Ui, icon: Icon, label: &str, active: bool) -> egui::Response {
    let dark = ui.visuals().dark_mode;
    let pal = palette(dark);
    let fill = if active {
        pal.accent_soft(dark)
    } else {
        Color32::TRANSPARENT
    };
    let fg = if active {
        pal.accent
    } else {
        pal.text_secondary
    };
    let stroke = if active {
        Stroke::new(1.0, pal.accent)
    } else {
        Stroke::new(0.0, Color32::TRANSPARENT)
    };
    let font_id = FontId::proportional(12.0);
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), font_id.clone(), fg);
    let pad_x = 6.0;
    let icon_size = 13.5;
    let gap = if label.is_empty() { 0.0 } else { 4.5 };
    let width = (pad_x * 2.0 + icon_size + gap + galley.size().x).ceil();
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, 28.0), Sense::click());

    if ui.is_rect_visible(rect) {
        let hovered = resp.hovered() && ui.is_enabled();
        let draw_fill = if !ui.is_enabled() {
            fill.gamma_multiply(0.5)
        } else if hovered && fill == Color32::TRANSPARENT {
            if dark {
                Color32::from_rgb(0x1e, 0x29, 0x3b)
            } else {
                Color32::from_rgb(0xf1, 0xf5, 0xf9)
            }
        } else if hovered {
            fill.gamma_multiply(0.92)
        } else {
            fill
        };
        let draw_stroke = if hovered && stroke.width == 0.0 {
            Stroke::new(1.0, pal.border)
        } else {
            stroke
        };
        let draw_fg = if !ui.is_enabled() {
            fg.gamma_multiply(0.45)
        } else if hovered && !active {
            pal.text_primary
        } else {
            fg
        };
        ui.painter()
            .rect(rect, CornerRadius::same(6), draw_fill, draw_stroke, StrokeKind::Inside);
        let icon_rect = Rect::from_center_size(
            Pos2::new(rect.left() + pad_x + icon_size * 0.5, rect.center().y),
            Vec2::splat(icon_size),
        );
        icons::paint_icon(ui.painter(), icon_rect, icon, draw_fg);
        if !label.is_empty() {
            let final_galley = if draw_fg == fg {
                galley
            } else {
                ui.painter()
                    .layout_no_wrap(label.to_string(), font_id, draw_fg)
            };
            let text_pos = Pos2::new(
                icon_rect.right() + gap,
                rect.center().y - final_galley.size().y * 0.5,
            );
            ui.painter().galley(text_pos, final_galley, draw_fg);
        }
    }
    resp
}

/// Render the full native GPU Multi-Tab PDF Reader workspace, including:
/// - Contextual 42px single-row Reader toolbar + optional collapsible Outline/Figures left sidebar
/// - Dismissible retraction / published-version / flagged-figures alerts
/// - Single or Side-by-Side Split PDF viewports with smooth cursor-anchored Ctrl+Wheel zoom
///   and middle-mouse drag panning / autoscroll
/// - Collapsible Inspector Panel, Metadata Drawer, and Notes Drawer
/// - Floating smart non-overlapping HoverCards
/// - Interactive 8-handle Panel Editor Modal
pub fn show_reader_view(
    ui: &mut Ui,
    view_state: &mut ReaderViewState,
    ctx_data: ReaderContext<'_>,
) -> Vec<ReaderAction> {
    let mut actions = Vec::new();
    let egui_ctx = ui.ctx().clone();
    let now = egui_ctx.input(|i| i.time);
    let dark = ui.visuals().dark_mode;
    let pal = palette(dark);

    // 1. Poll newly completed bitmaps and failures from PDFium worker!
    ctx_data.textures.pump_ready(&egui_ctx, ctx_data.engine);

    let papers_by_id: HashMap<&str, &PaperSummary> = ctx_data
        .papers
        .iter()
        .map(|p| (p.paper_id.as_str(), p))
        .collect();

    let active_pid_owned = ctx_data.active_paper_id.map(str::to_string);

    // Keyboard shortcuts for Reader (Ctrl+C copy PDF selection, Ctrl+F, Ctrl+Z undo annotation, Escape)
    if let Some(ref active_pid) = active_pid_owned {
        if view_state.panel_editor.is_none() {
            if !egui_ctx.egui_wants_keyboard_input() {
                let copy_candidate: Option<String> = {
                    let active_tab = ctx_data.tabs.get(active_pid);
                    let split_tab = view_state
                        .split_paper_id
                        .as_deref()
                        .filter(|sid| *sid != active_pid.as_str())
                        .and_then(|sid| ctx_data.tabs.get(sid));

                    active_tab
                        .and_then(|t| t.active_selection.as_ref())
                        .map(|s| s.text.trim())
                        .filter(|s| !s.is_empty())
                        .or_else(|| {
                            split_tab
                                .and_then(|t| t.active_selection.as_ref())
                                .map(|s| s.text.trim())
                                .filter(|s| !s.is_empty())
                        })
                        .or_else(|| {
                            active_tab
                                .and_then(|t| t.editing_note_popover.as_ref())
                                .map(|c| c.selected_text.trim())
                                .filter(|s| !s.is_empty())
                        })
                        .or_else(|| {
                            split_tab
                                .and_then(|t| t.editing_note_popover.as_ref())
                                .map(|c| c.selected_text.trim())
                                .filter(|s| !s.is_empty())
                        })
                        .map(str::to_string)
                };

                if let Some(copy_text) = copy_candidate {
                    let copy_triggered = egui_ctx.input_mut(|i| {
                        let mut had_copy_event = false;
                        i.events.retain(|ev| {
                            if matches!(ev, egui::Event::Copy) {
                                had_copy_event = true;
                                false
                            } else {
                                true
                            }
                        });
                        let had_key_c = i.consume_key(Modifiers::COMMAND, Key::C);
                        had_copy_event || had_key_c
                    });
                    if copy_triggered {
                        egui_ctx.copy_text(copy_text.clone());
                        actions.push(ReaderAction::CopyText(copy_text));
                    }
                }
            }
            if egui_ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::F)) {
                if let Some(tab) = ctx_data.tabs.get_mut(active_pid) {
                    tab.search_open = true;
                    tab.search_focus_requested = true;
                }
            }
            if !egui_ctx.egui_wants_keyboard_input()
                && egui_ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Z))
            {
                if let Some(tab) = ctx_data.tabs.get_mut(active_pid) {
                    if let Some(last_ann_id) = tab.undo_stack.pop() {
                        actions.push(ReaderAction::DeleteAnnotation {
                            paper_id: active_pid.clone(),
                            id: last_ann_id,
                        });
                    }
                }
            }
            if !egui_ctx.egui_wants_keyboard_input()
                && egui_ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape))
            {
                let mut cancelled_autoscroll = false;
                if let Some(ref spid) = view_state.split_paper_id {
                    if let Some(stab) = ctx_data.tabs.get_mut(spid) {
                        if stab.middle_scroll.autoscroll_anchor.take().is_some() {
                            cancelled_autoscroll = true;
                        }
                    }
                }
                if let Some(tab) = ctx_data.tabs.get_mut(active_pid) {
                    if tab.middle_scroll.autoscroll_anchor.take().is_some() {
                        cancelled_autoscroll = true;
                    }
                    let closed_transient = cancelled_autoscroll
                        || tab.active_selection.is_some()
                        || tab.editing_note_popover.is_some()
                        || tab.search_open;
                    tab.active_selection = None;
                    tab.selection_popover_pos = None;
                    tab.show_selection_colors = false;
                    tab.editing_note_popover = None;
                    if tab.search_open {
                        tab.search_open = false;
                    }
                    if !closed_transient && view_state.tool_mode != ReaderToolMode::Read {
                        view_state.tool_mode = ReaderToolMode::Read;
                    }
                }
            }
        }
    }

    // If no active paper is open, show friendly empty state
    let Some(active_pid) = active_pid_owned else {
        egui::CentralPanel::default()
            .frame(Frame::new().fill(pal.bg_canvas))
            .show(ui, |ui| {
                ui.centered_and_justified(|ui| {
                    ui.vertical_centered(|ui| {
                        ui.label(
                            RichText::new("No paper open in Reader")
                                .size(16.0)
                                .strong()
                                .color(pal.text_secondary),
                        );
                        ui.add_space(8.0);
                        if icons::outlined_icon_button(ui, Icon::ArrowLeft, "Go to Library", false)
                            .clicked()
                        {
                            actions.push(ReaderAction::BackToLibrary);
                        }
                    });
                });
            });
        return actions;
    };

    // =============================================================================================
    // CONTEXTUAL READER TOOLBAR (42px single row, bg_surface, single 1px bottom border)
    // =============================================================================================
    let (
        ann_count,
        fig_count,
        has_pinned,
        last_return_label,
        is_analyzing,
        can_undo,
        search_open,
    ) = if let Some(tab) = ctx_data.tabs.get(&active_pid) {
        (
            tab.annotations.len(),
            tab.all_figures().len(),
            tab.pinned.is_some(),
            tab.return_stack.last().map(|(_, lbl)| lbl.clone()),
            tab.analysis_status_msg.is_some(),
            !tab.undo_stack.is_empty(),
            tab.search_open,
        )
    } else {
        (0, 0, false, None, false, false, false)
    };

    let active_doc_title: String = papers_by_id
        .get(active_pid.as_str())
        .map(|p| {
            if !p.title.trim().is_empty() {
                p.title.clone()
            } else {
                p.filename.clone()
            }
        })
        .or_else(|| {
            ctx_data
                .tabs
                .get(&active_pid)
                .and_then(|t| t.analysis.as_ref())
                .map(|a| a.title.clone())
        })
        .unwrap_or_default();

    let mut toggle_find_req = false;
    let mut toggle_figures_req = false;
    let mut jump_back_req = false;
    let mut undo_req = false;

    let toolbar_resp = Panel::top("reader_toolbar_panel")
        .exact_size(42.0)
        .frame(
            Frame::NONE
                .fill(pal.bg_surface)
                .inner_margin(Margin::symmetric(10, 0)),
        )
        .show(ui, |ui| {
            let bar_rect = ui.max_rect();
            ui.horizontal_centered(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;

                // 1. Sidebar toggle
                if icons::icon_only_button(
                    ui,
                    Icon::PanelLeft,
                    Vec2::splat(28.0),
                    view_state.show_sidebar,
                    "Toggle Figures & Supplements sidebar",
                )
                .clicked()
                {
                    view_state.show_sidebar = !view_state.show_sidebar;
                }

                paint_toolbar_divider(ui, pal.border_strong);

                // 2. Split Highlight button: [Icon::Highlighter + "Highlight" + 10px color dot] + [caret]
                let hl_active = view_state.tool_mode == ReaderToolMode::Highlight;
                let swatch_col = highlight_color32(&view_state.highlight_color, 255);
                {
                    let fill = if hl_active {
                        pal.accent_soft(dark)
                    } else {
                        Color32::TRANSPARENT
                    };
                    let fg = if hl_active {
                        pal.accent
                    } else {
                        pal.text_secondary
                    };
                    let border = if hl_active {
                        Stroke::new(1.0, pal.accent)
                    } else {
                        Stroke::new(0.0, Color32::TRANSPARENT)
                    };
                    let font_id = FontId::proportional(12.0);
                    let galley = ui
                        .painter()
                        .layout_no_wrap("Highlight".to_string(), font_id.clone(), fg);
                    let main_w = (6.0 + 13.5 + 4.5 + galley.size().x + 6.0 + 10.0 + 6.0).ceil();
                    let (main_rect, main_resp) =
                        ui.allocate_exact_size(Vec2::new(main_w, 28.0), Sense::click());
                    if ui.is_rect_visible(main_rect) {
                        let hov = main_resp.hovered();
                        let draw_fill = if hov && fill == Color32::TRANSPARENT {
                            if dark {
                                Color32::from_rgb(0x1e, 0x29, 0x3b)
                            } else {
                                Color32::from_rgb(0xf1, 0xf5, 0xf9)
                            }
                        } else {
                            fill
                        };
                        let draw_stroke = if hov && border.width == 0.0 {
                            Stroke::new(1.0, pal.border)
                        } else {
                            border
                        };
                        let draw_fg = if hov && !hl_active { pal.text_primary } else { fg };
                        ui.painter().rect(
                            main_rect,
                            CornerRadius {
                                nw: 6,
                                sw: 6,
                                ne: 0,
                                se: 0,
                            },
                            draw_fill,
                            draw_stroke,
                            StrokeKind::Inside,
                        );
                        let icon_rect = Rect::from_center_size(
                            Pos2::new(main_rect.left() + 6.0 + 6.75, main_rect.center().y),
                            Vec2::splat(13.5),
                        );
                        icons::paint_icon(ui.painter(), icon_rect, Icon::Highlighter, draw_fg);
                        let g = if draw_fg == fg {
                            galley
                        } else {
                            ui.painter()
                                .layout_no_wrap("Highlight".to_string(), font_id, draw_fg)
                        };
                        let tpos = Pos2::new(
                            icon_rect.right() + 4.5,
                            main_rect.center().y - g.size().y * 0.5,
                        );
                        let dot_x = tpos.x + g.size().x + 6.0 + 5.0;
                        ui.painter().galley(tpos, g, draw_fg);
                        let dot_center = Pos2::new(dot_x, main_rect.center().y);
                        ui.painter().circle(
                            dot_center,
                            5.0,
                            swatch_col,
                            Stroke::new(1.0, Color32::from_black_alpha(70)),
                        );
                    }
                    if main_resp
                        .on_hover_text(
                            "Highlight mode: drag text to instantly highlight (hovering figures still works)",
                        )
                        .clicked()
                    {
                        view_state.tool_mode = if hl_active {
                            ReaderToolMode::Read
                        } else {
                            ReaderToolMode::Highlight
                        };
                    }

                    // Attached caret button for 6-color highlight palette
                    let (caret_rect, caret_resp) =
                        ui.allocate_exact_size(Vec2::new(20.0, 28.0), Sense::click());
                    if ui.is_rect_visible(caret_rect) {
                        let hov = caret_resp.hovered();
                        let draw_fill = if hov {
                            if dark {
                                Color32::from_rgb(0x1e, 0x29, 0x3b)
                            } else {
                                Color32::from_rgb(0xf1, 0xf5, 0xf9)
                            }
                        } else {
                            fill
                        };
                        let draw_stroke = if hl_active {
                            Stroke::new(1.0, pal.accent)
                        } else if hov {
                            Stroke::new(1.0, pal.border)
                        } else {
                            Stroke::NONE
                        };
                        ui.painter().rect(
                            caret_rect,
                            CornerRadius {
                                nw: 0,
                                sw: 0,
                                ne: 6,
                                se: 6,
                            },
                            draw_fill,
                            draw_stroke,
                            StrokeKind::Inside,
                        );
                        icons::paint_icon(
                            ui.painter(),
                            Rect::from_center_size(caret_rect.center(), Vec2::splat(10.0)),
                            Icon::ChevronDown,
                            if hov { pal.text_primary } else { fg },
                        );
                    }
                    let caret_resp = caret_resp.on_hover_text("Choose highlight color");
                    Popup::menu(&caret_resp)
                        .close_behavior(PopupCloseBehavior::CloseOnClick)
                        .show(|ui| {
                            ui.label(
                                RichText::new("Highlight Color")
                                    .size(11.0)
                                    .strong()
                                    .color(pal.text_muted),
                            );
                            ui.add_space(3.0);
                            for cid in HIGHLIGHT_COLOR_IDS {
                                let c32 = highlight_color32(cid, 255);
                                let lbl = ctx_data
                                    .highlight_labels
                                    .get(cid)
                                    .map(String::as_str)
                                    .unwrap_or(cid);
                                let is_cur = view_state.highlight_color == cid;
                                ui.horizontal(|ui| {
                                    let (r, _) =
                                        ui.allocate_exact_size(Vec2::splat(12.0), Sense::hover());
                                    ui.painter().circle_filled(r.center(), 5.0, c32);
                                    if ui.selectable_label(is_cur, lbl).clicked() {
                                        view_state.highlight_color = cid.to_string();
                                    }
                                });
                            }
                        });
                }

                // 3. Comment tool (unified: drag across text OR click anywhere on the page)
                let comment_active = matches!(
                    view_state.tool_mode,
                    ReaderToolMode::Comment | ReaderToolMode::PinNote
                );
                if reader_toolbar_btn(ui, Icon::MessageSquare, "Comment", comment_active)
                    .on_hover_text(
                        "Comment mode: drag across text or click anywhere on the page to add a comment",
                    )
                    .clicked()
                {
                    view_state.tool_mode = if comment_active {
                        ReaderToolMode::Read
                    } else {
                        ReaderToolMode::Comment
                    };
                }

                // 4. Undo button (only when recent annotation can be undone)
                if can_undo
                    && icons::icon_only_button(
                        ui,
                        Icon::Undo,
                        Vec2::splat(28.0),
                        false,
                        "Undo last highlight or comment (Ctrl+Z)",
                    )
                    .clicked()
                {
                    undo_req = true;
                }

                // 6. Notes drawer toggle
                let notes_lbl = if ann_count > 0 {
                    format!("Notes ({ann_count})")
                } else {
                    "Notes".to_string()
                };
                if reader_toolbar_btn(
                    ui,
                    Icon::StickyNote,
                    &notes_lbl,
                    view_state.show_notes_drawer,
                )
                .on_hover_text("Open paper notes, figure-panel notes & highlights")
                .clicked()
                {
                    view_state.show_notes_drawer = !view_state.show_notes_drawer;
                    if view_state.show_notes_drawer {
                        view_state.show_metadata_drawer = false;
                        if let Some(tab) = ctx_data.tabs.get_mut(&active_pid) {
                            tab.pinned = None;
                        }
                    }
                }

                // 7. Return breadcrumb pill (if jump history non-empty)
                if let Some(ref ret_lbl) = last_return_label {
                    if icons::icon_button_styled(
                        ui,
                        Icon::ArrowLeft,
                        &format!("Back to {ret_lbl}"),
                        26.0,
                        12.0,
                        pal.accent_soft(dark),
                        pal.accent,
                        Stroke::new(1.0, pal.accent.gamma_multiply(0.5)),
                        false,
                    )
                    .on_hover_text("Jump back to where you were reading")
                    .clicked()
                    {
                        jump_back_req = true;
                    }
                }

                // Measure right edge of left tool cluster before laying out right-aligned tools
                let left_end_x = ui.min_rect().right();

                // ----- RIGHT-ALIGNED CONTROLS (added right-to-left) -----
                let right_start_x = ui
                    .with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;

                    // Figures Inspector toggle
                    let figs_lbl = if fig_count > 0 {
                        format!("Figures ({fig_count})")
                    } else {
                        "Figures".to_string()
                    };
                    let fig_resp = ui
                        .add_enabled_ui(fig_count > 0 || has_pinned, |ui| {
                            reader_toolbar_btn(ui, Icon::Layers, &figs_lbl, has_pinned)
                        })
                        .inner
                        .on_hover_text("Toggle Figure Inspector panel");
                    if fig_resp.clicked() {
                        toggle_figures_req = true;
                    }

                    // Metadata Drawer toggle
                    if reader_toolbar_btn(
                        ui,
                        Icon::FileText,
                        "Metadata",
                        view_state.show_metadata_drawer,
                    )
                    .on_hover_text("View & edit paper metadata")
                    .clicked()
                    {
                        view_state.show_metadata_drawer = !view_state.show_metadata_drawer;
                        if view_state.show_metadata_drawer {
                            view_state.show_notes_drawer = false;
                            if let Some(tab) = ctx_data.tabs.get_mut(&active_pid) {
                                tab.pinned = None;
                            }
                        }
                    }

                    // Re-analyze icon button
                    let reanalyze_resp = ui
                        .add_enabled_ui(!is_analyzing, |ui| {
                            icons::icon_only_button(
                                ui,
                                Icon::Refresh,
                                Vec2::splat(28.0),
                                false,
                                "Re-analyze figures, panels, acronyms & citations",
                            )
                        })
                        .inner;
                    if reanalyze_resp.clicked() {
                        actions.push(ReaderAction::TriggerAnalyze {
                            paper_id: active_pid.clone(),
                            force: true,
                        });
                    }

                    // Find button (Ctrl+F)
                    if reader_toolbar_btn(ui, Icon::Search, "Find", search_open)
                        .on_hover_text("Find text in PDF (Ctrl+F)")
                        .clicked()
                    {
                        toggle_find_req = true;
                    }

                    // Dark PDF toggle (available in BOTH light and dark mode!)
                    if reader_toolbar_btn(ui, Icon::Contrast, "Dark PDF", view_state.dark_pdf)
                        .on_hover_text(
                            "Hue-preserving dark PDF inversion for pages, figure previews & inspector crops",
                        )
                        .clicked()
                    {
                        view_state.dark_pdf = !view_state.dark_pdf;
                        actions.push(ReaderAction::ToggleDarkPdf(view_state.dark_pdf));
                    }

                    // Split View Picker
                    let is_split = view_state.split_paper_id.is_some();
                    let split_resp = reader_toolbar_btn(
                        ui,
                        Icon::Columns,
                        if is_split { "Unsplit" } else { "Split" },
                        is_split,
                    )
                    .on_hover_text("Side-by-side split view with a supplement or second paper");
                    if is_split {
                        if split_resp.clicked() {
                            view_state.split_paper_id = None;
                            actions.push(ReaderAction::SetSplitPaper(None));
                        }
                    } else {
                        Popup::menu(&split_resp)
                            .close_behavior(PopupCloseBehavior::CloseOnClick)
                            .show(|ui| {
                                ui.set_min_width(290.0);
                                ui.label(
                                    RichText::new("Open alongside current PDF")
                                        .strong()
                                        .size(11.5)
                                        .color(pal.text_muted),
                                );
                                ui.add_space(4.0);
                                let active_summary =
                                    papers_by_id.get(active_pid.as_str()).copied();
                                let supp_ids: HashSet<&str> = active_summary
                                    .map(|p| p.supplement_ids.iter().map(String::as_str).collect())
                                    .unwrap_or_default();
                                let supps: Vec<&PaperSummary> = ctx_data
                                    .papers
                                    .iter()
                                    .filter(|p| p.has_pdf && supp_ids.contains(p.paper_id.as_str()))
                                    .collect();
                                let others: Vec<&PaperSummary> = ctx_data
                                    .papers
                                    .iter()
                                    .filter(|p| {
                                        p.has_pdf
                                            && p.paper_id != active_pid
                                            && !supp_ids.contains(p.paper_id.as_str())
                                    })
                                    .take(25)
                                    .collect();

                                ScrollArea::vertical()
                                    .id_salt("split_picker_scroll")
                                    .max_height(260.0)
                                    .show(ui, |ui| {
                                        if !supps.is_empty() {
                                            ui.label(
                                                RichText::new("Linked Supplements")
                                                    .size(10.5)
                                                    .strong()
                                                    .color(pal.supp),
                                            );
                                            for s in supps {
                                                let lbl = if !s.filename.is_empty() {
                                                    &s.filename
                                                } else {
                                                    &s.title
                                                };
                                                ui.horizontal(|ui| {
                                                    icons::draw_icon(
                                                        ui,
                                                        Icon::Paperclip,
                                                        12.0,
                                                        pal.supp,
                                                    );
                                                    if ui.selectable_label(false, lbl).clicked() {
                                                        view_state.split_paper_id =
                                                            Some(s.paper_id.clone());
                                                        view_state.show_metadata_drawer = false;
                                                        view_state.show_notes_drawer = false;
                                                        actions.push(ReaderAction::SetSplitPaper(
                                                            Some(s.paper_id.clone()),
                                                        ));
                                                    }
                                                });
                                            }
                                            ui.separator();
                                        }
                                        ui.label(
                                            RichText::new("Other Papers")
                                                .size(10.5)
                                                .strong()
                                                .color(pal.text_muted),
                                        );
                                        if others.is_empty() {
                                            ui.label(
                                                RichText::new("No other PDFs in library.")
                                                    .size(11.5)
                                                    .color(pal.text_muted),
                                            );
                                        } else {
                                            for p in others {
                                                let yr = p
                                                    .year
                                                    .map(|y| format!("[{y}] "))
                                                    .unwrap_or_default();
                                                let short: String = if p.title.chars().count() > 36
                                                {
                                                    format!(
                                                        "{yr}{}...",
                                                        p.title.chars().take(34).collect::<String>()
                                                    )
                                                } else {
                                                    format!("{yr}{}", p.title)
                                                };
                                                ui.horizontal(|ui| {
                                                    icons::draw_icon(
                                                        ui,
                                                        Icon::FileText,
                                                        12.0,
                                                        pal.text_muted,
                                                    );
                                                    if ui.selectable_label(false, short).clicked() {
                                                        view_state.split_paper_id =
                                                            Some(p.paper_id.clone());
                                                        view_state.show_metadata_drawer = false;
                                                        view_state.show_notes_drawer = false;
                                                        actions.push(ReaderAction::SetSplitPaper(
                                                            Some(p.paper_id.clone()),
                                                        ));
                                                    }
                                                });
                                            }
                                        }
                                    });
                            });
                    }

                    // Linkage dropdown button with Icon::Link + optional N/4 badge + ChevronDown
                    let enabled_links = [
                        view_state.overlays.acronyms,
                        view_state.overlays.citations,
                        view_state.overlays.mentions,
                        view_state.overlays.panels,
                    ]
                    .into_iter()
                    .filter(|b| *b)
                    .count();
                    let link_partial = enabled_links < 4;
                    let link_resp = {
                        let fill = if link_partial {
                            pal.accent_soft(dark)
                        } else {
                            Color32::TRANSPARENT
                        };
                        let fg = if link_partial {
                            pal.accent
                        } else {
                            pal.text_secondary
                        };
                        let stroke = if link_partial {
                            Stroke::new(1.0, pal.accent)
                        } else {
                            Stroke::new(0.0, Color32::TRANSPARENT)
                        };
                        let font_id = FontId::proportional(12.0);
                        let lbl_galley = ui.painter().layout_no_wrap(
                            "Linkage".to_string(),
                            font_id.clone(),
                            fg,
                        );
                        let badge_txt = if link_partial {
                            Some(format!("{enabled_links}/4"))
                        } else {
                            None
                        };
                        let badge_galley = badge_txt.as_ref().map(|b| {
                            ui.painter().layout_no_wrap(
                                b.clone(),
                                FontId::proportional(10.0),
                                pal.accent,
                            )
                        });
                        let badge_w = badge_galley
                            .as_ref()
                            .map(|g| g.size().x + 12.0)
                            .unwrap_or(0.0);
                        let w = (6.0 + 13.5 + 4.5 + lbl_galley.size().x + badge_w + 14.0 + 6.0)
                            .ceil();
                        let (rect, resp) =
                            ui.allocate_exact_size(Vec2::new(w, 28.0), Sense::click());
                        if ui.is_rect_visible(rect) {
                            let hov = resp.hovered();
                            let draw_fill = if hov && fill == Color32::TRANSPARENT {
                                if dark {
                                    Color32::from_rgb(0x1e, 0x29, 0x3b)
                                } else {
                                    Color32::from_rgb(0xf1, 0xf5, 0xf9)
                                }
                            } else {
                                fill
                            };
                            let draw_stroke = if hov && stroke.width == 0.0 {
                                Stroke::new(1.0, pal.border)
                            } else {
                                stroke
                            };
                            let draw_fg = if hov && !link_partial {
                                pal.text_primary
                            } else {
                                fg
                            };
                            ui.painter().rect(
                                rect,
                                CornerRadius::same(6),
                                draw_fill,
                                draw_stroke,
                                StrokeKind::Inside,
                            );
                            let ir = Rect::from_center_size(
                                Pos2::new(rect.left() + 6.0 + 6.75, rect.center().y),
                                Vec2::splat(13.5),
                            );
                            icons::paint_icon(ui.painter(), ir, Icon::Link, draw_fg);
                            let g = if draw_fg == fg {
                                lbl_galley
                            } else {
                                ui.painter()
                                    .layout_no_wrap("Linkage".to_string(), font_id, draw_fg)
                            };
                            let tx = ir.right() + 4.5;
                            let mut cur_x = tx + g.size().x;
                            ui.painter().galley(
                                Pos2::new(tx, rect.center().y - g.size().y * 0.5),
                                g,
                                draw_fg,
                            );
                            if let Some(bg) = badge_galley {
                                cur_x += 4.0;
                                let bw = bg.size().x + 8.0;
                                let brect = Rect::from_center_size(
                                    Pos2::new(cur_x + bw * 0.5, rect.center().y),
                                    Vec2::new(bw, 16.0),
                                );
                                ui.painter().rect_filled(
                                    brect,
                                    CornerRadius::same(8),
                                    pal.accent_soft(dark),
                                );
                                ui.painter().galley(
                                    Pos2::new(
                                        brect.center().x - bg.size().x * 0.5,
                                        brect.center().y - bg.size().y * 0.5,
                                    ),
                                    bg,
                                    pal.accent,
                                );
                                cur_x = brect.right();
                            }
                            let chev_rect = Rect::from_center_size(
                                Pos2::new(cur_x + 7.5, rect.center().y),
                                Vec2::splat(10.0),
                            );
                            icons::paint_icon(ui.painter(), chev_rect, Icon::ChevronDown, draw_fg);
                        }
                        resp.on_hover_text("Toggle interactive PDF hover linkage layers")
                    };
                    Popup::menu(&link_resp)
                        .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
                        .show(|ui| {
                            ui.set_min_width(225.0);
                            ui.label(
                                RichText::new("Interactive Linkages")
                                    .strong()
                                    .size(11.5)
                                    .color(pal.text_muted),
                            );
                            ui.add_space(4.0);
                            ui.checkbox(
                                &mut view_state.overlays.acronyms,
                                "Abbreviations (expand on hover)",
                            );
                            ui.checkbox(
                                &mut view_state.overlays.citations,
                                "References (citation preview)",
                            );
                            ui.checkbox(
                                &mut view_state.overlays.mentions,
                                "Figure on text hover",
                            );
                            ui.checkbox(
                                &mut view_state.overlays.panels,
                                "Text on figure hover",
                            );
                        });

                    // Hints toggle
                    let hints_resp = reader_toolbar_btn(
                        ui,
                        if view_state.show_hints {
                            Icon::Eye
                        } else {
                            Icon::EyeOff
                        },
                        "Hints",
                        view_state.show_hints,
                    )
                    .on_hover_text("Show/hide visual underlines & figure panel boundary frames");
                    if hints_resp.clicked() {
                        view_state.show_hints = !view_state.show_hints;
                    }

                    hints_resp.rect.left()
                })
                .inner;

                // Horizontally center paper title strictly inside free span [left_end_x + 12 .. right_start_x - 12]
                let free_left = left_end_x + 12.0;
                let free_right = right_start_x - 12.0;
                let free_w = free_right - free_left;
                if free_w > 48.0 && !active_doc_title.is_empty() {
                    let title_rect = Rect::from_min_max(
                        Pos2::new(free_left, bar_rect.top()),
                        Pos2::new(free_right, bar_rect.bottom()),
                    );
                    let font_id = FontId::proportional(12.0);
                    let trimmed = truncate_to_width(
                        ui.painter(),
                        &active_doc_title,
                        font_id.clone(),
                        free_w,
                    );
                    if !trimmed.is_empty() {
                        let galley = ui
                            .painter()
                            .layout_no_wrap(trimmed, font_id, pal.text_muted);
                        let text_w = galley.size().x;
                        let text_x = (title_rect.center().x - text_w * 0.5).clamp(
                            title_rect.left(),
                            (title_rect.right() - text_w).max(title_rect.left()),
                        );
                        let text_y = title_rect.center().y - galley.size().y * 0.5;
                        let clipped_painter = ui
                            .painter()
                            .with_clip_rect(title_rect.intersect(ui.clip_rect()));
                        clipped_painter.galley(Pos2::new(text_x, text_y), galley, pal.text_muted);

                        let hover_rect = Rect::from_min_size(
                            Pos2::new(text_x, title_rect.top() + 6.0),
                            Vec2::new(text_w.min(free_w), (title_rect.height() - 12.0).max(16.0)),
                        );
                        ui.interact(
                            hover_rect,
                            Id::new("reader_toolbar_centered_title"),
                            Sense::hover(),
                        )
                        .on_hover_text(&active_doc_title);
                    }
                }
            });
        });

    // Crisp single 1px bottom border for the Reader toolbar (no 4-sided double border)
    let tb_rect = toolbar_resp.response.rect;
    ui.painter().line_segment(
        [
            Pos2::new(tb_rect.left(), tb_rect.bottom() - 0.5),
            Pos2::new(tb_rect.right(), tb_rect.bottom() - 0.5),
        ],
        Stroke::new(1.0, pal.border),
    );

    // Apply toolbar commands to active tab
    if let Some(tab) = ctx_data.tabs.get_mut(&active_pid) {
        if undo_req {
            if let Some(last_ann_id) = tab.undo_stack.pop() {
                actions.push(ReaderAction::DeleteAnnotation {
                    paper_id: active_pid.clone(),
                    id: last_ann_id,
                });
            }
        }
        if jump_back_req {
            tab.jump_back(now);
        }
        if toggle_find_req {
            tab.search_open = !tab.search_open;
            if tab.search_open {
                tab.search_focus_requested = true;
            }
        }
        if toggle_figures_req {
            if tab.pinned.is_some() {
                tab.pinned = None;
            } else {
                let figs = tab.all_figures();
                if let Some(first) = figs
                    .iter()
                    .find(|f| f.kind == "main" && f.number == "1")
                    .or_else(|| figs.iter().find(|f| f.kind == "main"))
                    .or_else(|| figs.first())
                    .cloned()
                {
                    view_state.show_metadata_drawer = false;
                    view_state.show_notes_drawer = false;
                    tab.pinned = Some(PinnedItem::Figure {
                        figure: first,
                        selected_panel: None,
                    });
                }
            }
        }
    }

    // =============================================================================================
    // DISMISSIBLE TOP ALERTS INSIDE READER (Retraction / Published Version / Flagged Figs)
    // Note: Live analysis progress renders as a compact floating top-right pill (0px layout shift).
    // =============================================================================================
    if let Some(paper) = papers_by_id.get(active_pid.as_str()).copied() {
        let flagged_figs: Vec<FigureData> = ctx_data
            .tabs
            .get(&active_pid)
            .and_then(|t| t.analysis.as_ref())
            .map(|a| {
                a.figures
                    .iter()
                    .filter(|f| f.needs_ai_refine && !f.source_is_supplement)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        let show_flagged_banner = !is_analyzing
            && !flagged_figs.is_empty()
            && !view_state.dismissed_refine_banners.contains(&active_pid);
        let show_retracted = paper.is_retracted;
        let show_published = !paper.is_retracted && !paper.published_doi.trim().is_empty();

        if show_retracted || show_published || show_flagged_banner {
            Panel::top("reader_alerts_panel")
                .frame(
                    Frame::new()
                        .fill(pal.bg_app)
                        .inner_margin(Margin::symmetric(10, 4)),
                )
                .show(ui, |ui| {
                    if show_retracted {
                        Frame::new()
                            .fill(Color32::from_rgba_unmultiplied(
                                220,
                                38,
                                38,
                                if dark { 52 } else { 30 },
                            ))
                            .stroke(Stroke::new(1.0, pal.danger))
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::symmetric(10, 6))
                            .show(ui, |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    icons::draw_icon(ui, Icon::AlertTriangle, 14.0, pal.danger);
                                    ui.label(
                                        RichText::new("Retracted Publication:")
                                            .strong()
                                            .size(12.0)
                                            .color(pal.danger),
                                    );
                                    let note = if paper.retraction_note.trim().is_empty() {
                                        "This article has been flagged as retracted in OpenAlex/CrossRef. Verify before citing."
                                    } else {
                                        paper.retraction_note.as_str()
                                    };
                                    ui.label(RichText::new(note).size(12.0).color(pal.text_primary));
                                });
                            });
                    }

                    if show_published {
                        Frame::new()
                            .fill(pal.accent_soft(dark))
                            .stroke(Stroke::new(1.0, pal.accent))
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::symmetric(10, 5))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    let yr = paper
                                        .published_year
                                        .map(|y| format!(" ({y})"))
                                        .unwrap_or_default();
                                    icons::draw_icon(ui, Icon::Sparkles, 13.5, pal.accent);
                                    ui.label(
                                        RichText::new(format!(
                                            "Peer-reviewed version published in {}{} · {}",
                                            paper.published_journal, yr, paper.published_doi
                                        ))
                                        .size(12.0)
                                        .strong()
                                        .color(pal.accent),
                                    );
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if icons::close_x_button(
                                            ui,
                                            20.0,
                                            "Permanently dismiss this banner",
                                        )
                                        .clicked()
                                        {
                                            actions.push(ReaderAction::DismissPublishedAlert(
                                                paper.paper_id.clone(),
                                            ));
                                        }
                                        if ui
                                            .add(
                                                egui::Button::new(
                                                    RichText::new("Upgrade")
                                                        .size(11.5)
                                                        .color(Color32::WHITE),
                                                )
                                                .fill(pal.accent),
                                            )
                                            .clicked()
                                        {
                                            actions.push(ReaderAction::UpgradePreprintToPublished(
                                                paper.paper_id.clone(),
                                            ));
                                        }
                                        if icons::icon_button_styled(
                                            ui,
                                            Icon::ExternalLink,
                                            "Open Published",
                                            22.0,
                                            11.5,
                                            Color32::TRANSPARENT,
                                            pal.accent,
                                            Stroke::new(1.0, pal.accent.gamma_multiply(0.45)),
                                            true,
                                        )
                                        .clicked()
                                        {
                                            let clean = paper
                                                .published_doi
                                                .trim()
                                                .trim_start_matches("https://doi.org/");
                                            actions.push(ReaderAction::OpenUrl(format!(
                                                "https://doi.org/{clean}"
                                            )));
                                        }
                                    });
                                });
                            });
                    }

                    if show_flagged_banner {
                        Frame::new()
                            .fill(Color32::from_rgba_unmultiplied(
                                pal.warning.r(),
                                pal.warning.g(),
                                pal.warning.b(),
                                if dark { 34 } else { 24 },
                            ))
                            .stroke(Stroke::new(1.0, pal.warning))
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::symmetric(10, 5))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    let msg = if flagged_figs.len() == 1 {
                                        format!("{} may need panel refinement", flagged_figs[0].label)
                                    } else {
                                        format!(
                                            "{} figures may need panel refinement",
                                            flagged_figs.len()
                                        )
                                    };
                                    icons::draw_icon(ui, Icon::AlertTriangle, 13.5, pal.warning);
                                    ui.label(
                                        RichText::new(&msg)
                                            .size(12.0)
                                            .strong()
                                            .color(pal.warning),
                                    );
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if icons::close_x_button(ui, 20.0, "Dismiss").clicked() {
                                            view_state
                                                .dismissed_refine_banners
                                                .insert(active_pid.clone());
                                        }
                                        if icons::icon_button_styled(
                                            ui,
                                            Icon::Edit,
                                            "Review Panels",
                                            22.0,
                                            11.5,
                                            Color32::TRANSPARENT,
                                            pal.warning,
                                            Stroke::new(1.0, pal.warning.gamma_multiply(0.55)),
                                            true,
                                        )
                                        .clicked()
                                        {
                                            if let Some(tab) = ctx_data.tabs.get(&active_pid) {
                                                let all_figs = tab.all_figures();
                                                if let Some(first) = flagged_figs.first().cloned() {
                                                    view_state.panel_editor =
                                                        Some(PanelEditorState::open(
                                                            active_pid.clone(),
                                                            first,
                                                            all_figs,
                                                            flagged_figs.len() > 1,
                                                            ctx_data.vlm_available,
                                                        ));
                                                }
                                            }
                                        }
                                    });
                                });
                            });
                    }
                });
        }
    }

    // =============================================================================================
    // OPTIONAL COLLAPSIBLE LEFT SIDEBAR (FIGURES & SUPPLEMENTS)
    // =============================================================================================
    if view_state.show_sidebar {
        let sidebar_figs: Vec<FigureData> = ctx_data
            .tabs
            .get(&active_pid)
            .map(|t| t.all_figures())
            .unwrap_or_default();
        let active_summary = papers_by_id.get(active_pid.as_str()).copied();
        let supp_summaries: Vec<&PaperSummary> = active_summary
            .map(|p| {
                p.supplement_ids
                    .iter()
                    .filter_map(|sid| papers_by_id.get(sid.as_str()).copied())
                    .collect()
            })
            .unwrap_or_default();

        let mut sidebar_pin_fig: Option<FigureData> = None;
        let mut sidebar_jump_page: Option<(usize, String)> = None;

        Panel::left("reader_left_sidebar")
            .resizable(true)
            .default_size(230.0)
            .size_range(180.0..=320.0)
            .frame(
                Frame::NONE
                    .fill(pal.bg_surface)
                    .stroke(Stroke::new(1.0, pal.border))
                    .inner_margin(Margin::symmetric(10, 8)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    icons::draw_icon(ui, Icon::Layers, 13.5, pal.accent);
                    ui.label(
                        RichText::new("Figures & Supplements")
                            .strong()
                            .size(12.5)
                            .color(pal.text_primary),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if icons::close_x_button(ui, 20.0, "Close sidebar").clicked() {
                            view_state.show_sidebar = false;
                        }
                    });
                });
                ui.separator();

                ScrollArea::vertical()
                    .id_salt(("reader_left_sidebar_scroll", &active_pid))
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new(format!("FIGURES ({})", sidebar_figs.len()))
                                .size(10.0)
                                .strong()
                                .color(pal.text_muted),
                        );
                        ui.add_space(4.0);
                        if sidebar_figs.is_empty() {
                            ui.label(
                                RichText::new("No figures detected yet.")
                                    .size(11.5)
                                    .color(pal.text_muted),
                            );
                        } else {
                            for fig in &sidebar_figs {
                                let row = ui.horizontal(|ui| {
                                    let icon = if fig.source_is_supplement {
                                        Icon::Paperclip
                                    } else {
                                        Icon::Layers
                                    };
                                    let col = if fig.source_is_supplement {
                                        pal.supp
                                    } else {
                                        pal.accent
                                    };
                                    icons::draw_icon(ui, icon, 12.0, col);
                                    let sub = format!("{} (p. {})", fig.label, fig.page.max(1));
                                    if ui
                                        .selectable_label(false, sub)
                                        .on_hover_text(if fig.title.is_empty() {
                                            fig.label.as_str()
                                        } else {
                                            fig.title.as_str()
                                        })
                                        .clicked()
                                    {
                                        sidebar_pin_fig = Some(fig.clone());
                                        if !fig.source_is_supplement {
                                            sidebar_jump_page =
                                                Some((fig.page.max(1), fig.label.clone()));
                                        }
                                    }
                                });
                                let _ = row;
                            }
                        }

                        if !supp_summaries.is_empty() {
                            ui.add_space(10.0);
                            ui.separator();
                            ui.add_space(6.0);
                            ui.label(
                                RichText::new(format!("SUPPLEMENTS ({})", supp_summaries.len()))
                                    .size(10.0)
                                    .strong()
                                    .color(pal.supp),
                            );
                            ui.add_space(4.0);
                            for s in &supp_summaries {
                                ui.horizontal(|ui| {
                                    icons::draw_icon(ui, Icon::Paperclip, 12.0, pal.supp);
                                    let lbl = if !s.filename.is_empty() {
                                        s.filename.as_str()
                                    } else {
                                        s.title.as_str()
                                    };
                                    if ui
                                        .add(
                                            egui::Label::new(
                                                RichText::new(lbl)
                                                    .size(11.5)
                                                    .color(pal.text_primary),
                                            )
                                            .truncate()
                                            .sense(Sense::click()),
                                        )
                                        .on_hover_text("Click to open in Split View")
                                        .clicked()
                                        && s.has_pdf
                                    {
                                        view_state.split_paper_id = Some(s.paper_id.clone());
                                        actions.push(ReaderAction::SetSplitPaper(Some(
                                            s.paper_id.clone(),
                                        )));
                                    }
                                });
                            }
                        }
                    });
            });

        if let Some(fig) = sidebar_pin_fig {
            view_state.show_metadata_drawer = false;
            view_state.show_notes_drawer = false;
            if let Some(tab) = ctx_data.tabs.get_mut(&active_pid) {
                tab.pinned = Some(PinnedItem::Figure {
                    figure: fig,
                    selected_panel: None,
                });
                if let Some((pg, lbl)) = sidebar_jump_page {
                    tab.jump_to_page(pg, Some(&lbl), None, now);
                }
            }
        }
    }

    // =============================================================================================
    // RIGHT SIDEBARS: METADATA DRAWER / NOTES DRAWER / COLLAPSIBLE INSPECTOR PANEL
    // =============================================================================================
    let mut right_sidebar_offset = 0.0_f32;

    if view_state.show_metadata_drawer {
        if let Some(paper) = papers_by_id.get(active_pid.as_str()).copied() {
            let before_w = ui.available_width();
            let close = show_metadata_drawer(
                ui,
                paper,
                ctx_data.collections,
                ctx_data.papers,
                &mut view_state.metadata_drawer,
                &mut actions,
            );
            let measured = (before_w - ui.available_width()).max(0.0);
            if measured > 1.0 {
                view_state.metadata_drawer_width = measured;
            }
            right_sidebar_offset = view_state.metadata_drawer_width + 6.0;
            if close {
                view_state.show_metadata_drawer = false;
            }
        }
    } else if view_state.show_notes_drawer {
        if let Some(tab) = ctx_data.tabs.get_mut(&active_pid) {
            let mut note_buf = tab.note_content.clone();
            let analysis_clone = tab.analysis.clone();
            let anns_clone = tab.annotations.clone();
            let updated_at = tab.note_updated_at.clone();

            let hide_banners = view_state.hide_preprint_banners;
            let dark_pdf = view_state.dark_pdf;
            let mut crop_fn = |source_pid: &str, page: usize, bbox: [f32; 4], dpi: f32| {
                let (path, pt, render_gen) = resolve_crop_path_size_gen(
                    source_pid,
                    page,
                    ctx_data.paper_paths,
                    ctx_data.tabs,
                )?;
                ctx_data.textures.get_or_request_crop(
                    ctx_data.engine,
                    render_gen,
                    &path,
                    page,
                    bbox,
                    pt,
                    dpi,
                    hide_banners,
                    dark_pdf,
                )
            };

            let before_w = ui.available_width();
            let events = show_notes_drawer(
                ui,
                &active_pid,
                analysis_clone.as_ref(),
                &anns_clone,
                &mut note_buf,
                &updated_at,
                ctx_data.highlight_labels,
                &mut view_state.notes_drawer,
                &mut crop_fn,
                &mut actions,
            );
            let measured = (before_w - ui.available_width()).max(0.0);
            if measured > 1.0 {
                view_state.notes_drawer_width = measured;
            }
            if let Some(tab) = ctx_data.tabs.get_mut(&active_pid) {
                tab.note_content = note_buf;
                for ev in events {
                    match ev {
                        NotesDrawerEvent::Close => view_state.show_notes_drawer = false,
                        NotesDrawerEvent::JumpToPage { page, label } => {
                            tab.jump_to_page(page, Some(&label), None, now);
                        }
                    }
                }
            }
            right_sidebar_offset = view_state.notes_drawer_width + 6.0;
        }
    } else if let Some(pinned_clone) = ctx_data
        .tabs
        .get(&active_pid)
        .and_then(|t| t.pinned.clone())
    {
        let (all_figs, all_mentions, anns) = ctx_data
            .tabs
            .get(&active_pid)
            .map(|t| {
                (
                    t.all_figures(),
                    t.analysis
                        .as_ref()
                        .map(|a| a.mentions.clone())
                        .unwrap_or_default(),
                    t.annotations.clone(),
                )
            })
            .unwrap_or_default();

        let hide_banners = view_state.hide_preprint_banners;
        let dark_pdf = view_state.dark_pdf;
        let mut crop_fn = |source_pid: &str, page: usize, bbox: [f32; 4], dpi: f32| {
            let (path, pt, render_gen) = resolve_crop_path_size_gen(
                source_pid,
                page,
                ctx_data.paper_paths,
                ctx_data.tabs,
            )?;
            ctx_data.textures.get_or_request_crop(
                ctx_data.engine,
                render_gen,
                &path,
                page,
                bbox,
                pt,
                dpi,
                hide_banners,
                dark_pdf,
            )
        };

        let events = show_inspector_panel(
            ui,
            &active_pid,
            &pinned_clone,
            &all_figs,
            &all_mentions,
            &anns,
            dark_pdf,
            &mut view_state.inspector_width,
            &mut view_state.inspector,
            &mut crop_fn,
            &mut actions,
        );
        right_sidebar_offset = view_state.inspector_width + 6.0;

        for ev in events {
            match ev {
                InspectorEvent::Close => {
                    if let Some(tab) = ctx_data.tabs.get_mut(&active_pid) {
                        tab.pinned = None;
                    }
                }
                InspectorEvent::SelectFigure(fig) => {
                    if let Some(tab) = ctx_data.tabs.get_mut(&active_pid) {
                        tab.pinned = Some(PinnedItem::Figure {
                            figure: fig,
                            selected_panel: None,
                        });
                    }
                }
                InspectorEvent::JumpToPage {
                    page,
                    label,
                    highlight_mention_id,
                } => {
                    if let Some(tab) = ctx_data.tabs.get_mut(&active_pid) {
                        tab.jump_to_page(page, Some(&label), highlight_mention_id, now);
                    }
                }
                InspectorEvent::EditFigurePanels(fig) => {
                    view_state.panel_editor = Some(PanelEditorState::open(
                        active_pid.clone(),
                        fig,
                        all_figs.clone(),
                        false,
                        ctx_data.vlm_available,
                    ));
                }
            }
        }
    }

    // =============================================================================================
    // CENTRAL WORKSPACE: SINGLE PDF PANE OR SIDE-BY-SIDE SPLIT VIEW
    // =============================================================================================
    let split_pid_opt = view_state
        .split_paper_id
        .clone()
        .filter(|sid| sid != &active_pid && ctx_data.tabs.contains_key(sid));

    let mut open_editor_for: Option<(String, FigureData)> = None;

    egui::CentralPanel::default()
        .frame(Frame::new().fill(pal.bg_canvas).inner_margin(Margin::ZERO))
        .show(ui, |ui| {
            let full_rect = ui.available_rect_before_wrap();
            if let Some(split_pid) = split_pid_opt {
                let divider_w = 6.0;
                let left_w = ((full_rect.width() - divider_w) * view_state.split_ratio)
                    .clamp(220.0, (full_rect.width() - divider_w - 220.0).max(220.0));
                let left_rect = Rect::from_min_size(full_rect.min, Vec2::new(left_w, full_rect.height()));
                let div_rect = Rect::from_min_size(
                    Pos2::new(left_rect.right(), full_rect.top()),
                    Vec2::new(divider_w, full_rect.height()),
                );
                let right_rect = Rect::from_min_max(
                    Pos2::new(div_rect.right(), full_rect.top()),
                    full_rect.max,
                );

                // Primary pane (left)
                let mut left_ui = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(left_rect)
                        .layout(Layout::top_down(Align::Min)),
                );
                left_ui.set_clip_rect(left_rect);
                if let Some(tab) = ctx_data.tabs.get_mut(&active_pid) {
                    if let Some(fig) = render_pdf_pane(
                        &mut left_ui,
                        "primary_pdf_pane",
                        tab,
                        true,
                        false,
                        view_state,
                        ctx_data.engine,
                        ctx_data.textures,
                        ctx_data.highlight_labels,
                        &mut actions,
                    ) {
                        open_editor_for = Some((active_pid.clone(), fig));
                    }
                }

                // Draggable split divider (ratio clamped to 0.25..=0.75)
                let div_resp =
                    ui.interact(div_rect, Id::new("reader_split_divider"), Sense::drag());
                let div_col = if div_resp.hovered() || div_resp.dragged() {
                    ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
                    pal.accent
                } else {
                    pal.border_strong
                };
                ui.painter().rect_filled(div_rect, CornerRadius::ZERO, pal.bg_surface);
                ui.painter().line_segment(
                    [
                        Pos2::new(div_rect.center().x, div_rect.top()),
                        Pos2::new(div_rect.center().x, div_rect.bottom()),
                    ],
                    Stroke::new(2.0, div_col),
                );
                if div_resp.dragged() {
                    if let Some(ppos) = ui.ctx().input(|i| i.pointer.hover_pos()) {
                        let ratio = (ppos.x - full_rect.left()) / full_rect.width().max(1.0);
                        view_state.split_ratio = ratio.clamp(0.25, 0.75);
                    }
                }

                // Secondary split pane (right)
                let mut right_ui = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(right_rect)
                        .layout(Layout::top_down(Align::Min)),
                );
                right_ui.set_clip_rect(right_rect);
                // Compact header bar for split pane
                let split_title = papers_by_id
                    .get(split_pid.as_str())
                    .map(|p| {
                        if !p.title.trim().is_empty() {
                            p.title.as_str()
                        } else {
                            p.filename.as_str()
                        }
                    })
                    .unwrap_or(split_pid.as_str());
                Frame::new()
                    .fill(pal.bg_surface)
                    .stroke(Stroke::new(1.0, pal.border))
                    .inner_margin(Margin::symmetric(8, 3))
                    .show(&mut right_ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!("Split: {split_title}"))
                                    .size(11.5)
                                    .strong()
                                    .color(pal.text_secondary),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if icons::close_x_button(ui, 20.0, "Close split pane").clicked() {
                                    view_state.split_paper_id = None;
                                    actions.push(ReaderAction::SetSplitPaper(None));
                                }
                            });
                        });
                    });

                if let Some(split_tab) = ctx_data.tabs.get_mut(&split_pid) {
                    if let Some(fig) = render_pdf_pane(
                        &mut right_ui,
                        "split_pdf_pane",
                        split_tab,
                        false,
                        false,
                        view_state,
                        ctx_data.engine,
                        ctx_data.textures,
                        ctx_data.highlight_labels,
                        &mut actions,
                    ) {
                        open_editor_for = Some((split_pid.clone(), fig));
                    }
                }
            } else if let Some(tab) = ctx_data.tabs.get_mut(&active_pid) {
                if let Some(fig) = render_pdf_pane(
                    ui,
                    "primary_pdf_pane",
                    tab,
                    true,
                    false,
                    view_state,
                    ctx_data.engine,
                    ctx_data.textures,
                    ctx_data.highlight_labels,
                    &mut actions,
                ) {
                    open_editor_for = Some((active_pid.clone(), fig));
                }
            }
        });

    if let Some((pid, fig)) = open_editor_for {
        let all_figs = ctx_data
            .tabs
            .get(&pid)
            .map(|t| t.all_figures())
            .unwrap_or_default();
        view_state.panel_editor = Some(PanelEditorState::open(
            pid,
            fig,
            all_figs,
            false,
            ctx_data.vlm_available,
        ));
    }

    // =============================================================================================
    // FLOATING SMART NON-OVERLAPPING HOVERCARD (ACTIVE TAB)
    // =============================================================================================
    if view_state.panel_editor.is_none() {
        let hover_snapshot = ctx_data.tabs.get(&active_pid).and_then(|t| {
            t.hover_target.clone().map(|ht| {
                (
                    ht,
                    t.target_scale,
                    t.hover_image_scale,
                    t.hover_text_scale,
                    t.annotations.clone(),
                    t.render_generation,
                )
            })
        });

        if let Some((target, pdf_scale, img_scale, txt_scale, anns, _render_gen)) = hover_snapshot {
            let hide_banners = view_state.hide_preprint_banners;
            let dark_pdf = view_state.dark_pdf;
            let mut crop_fn = |source_pid: &str, page: usize, bbox: [f32; 4], dpi: f32| {
                let (path, pt, render_gen) = resolve_crop_path_size_gen(
                    source_pid,
                    page,
                    ctx_data.paper_paths,
                    ctx_data.tabs,
                )?;
                ctx_data.textures.get_or_request_crop(
                    ctx_data.engine,
                    render_gen,
                    &path,
                    page,
                    bbox,
                    pt,
                    dpi,
                    hide_banners,
                    dark_pdf,
                )
            };

            let hc_events = show_hover_card(
                &egui_ctx,
                &active_pid,
                &target,
                right_sidebar_offset,
                pdf_scale,
                img_scale,
                txt_scale,
                dark_pdf,
                &anns,
                ctx_data.papers,
                &mut view_state.hover_card,
                &mut crop_fn,
                &mut actions,
            );

            for ev in hc_events {
                match ev {
                    HoverCardEvent::PointerInside(inside) => {
                        if let Some(tab) = ctx_data.tabs.get_mut(&active_pid) {
                            if tab.hover_target.is_some() {
                                tab.hover_pointer_inside_card = inside;
                                if inside {
                                    tab.hover_close_at = None;
                                } else if !tab.hover_locked {
                                    tab.hover_close_at = Some(now + 0.28);
                                    egui_ctx.request_repaint_after(Duration::from_millis(50));
                                }
                            }
                        }
                    }
                    HoverCardEvent::SetLocked(locked) => {
                        if let Some(tab) = ctx_data.tabs.get_mut(&active_pid) {
                            if tab.hover_target.is_some() {
                                tab.hover_locked = locked;
                                if locked {
                                    tab.hover_close_at = None;
                                }
                            }
                        }
                    }
                    HoverCardEvent::SetImageScale(scale) => {
                        if let Some(tab) = ctx_data.tabs.get_mut(&active_pid) {
                            tab.hover_image_scale = scale.clamp(0.45, 2.4);
                        }
                    }
                    HoverCardEvent::SetTextScale(scale) => {
                        if let Some(tab) = ctx_data.tabs.get_mut(&active_pid) {
                            tab.hover_text_scale = scale.clamp(0.65, 1.8);
                        }
                    }
                    HoverCardEvent::Close => {
                        if let Some(tab) = ctx_data.tabs.get_mut(&active_pid) {
                            tab.hover_target = None;
                            tab.hover_pending = None;
                            tab.hover_close_at = None;
                            tab.hover_locked = false;
                            tab.hover_pointer_inside_card = false;
                        }
                        view_state.hover_card.clear_active();
                    }
                    HoverCardEvent::PinFigure {
                        figure,
                        selected_panel,
                    } => {
                        view_state.show_metadata_drawer = false;
                        view_state.show_notes_drawer = false;
                        if let Some(tab) = ctx_data.tabs.get_mut(&active_pid) {
                            tab.pinned = Some(PinnedItem::Figure {
                                figure,
                                selected_panel,
                            });
                            tab.hover_target = None;
                            tab.hover_pending = None;
                            tab.hover_close_at = None;
                            tab.hover_locked = false;
                            tab.hover_pointer_inside_card = false;
                        }
                        view_state.hover_card.clear_active();
                    }
                    HoverCardEvent::PinPanelExcerpts {
                        figure,
                        panel,
                        mentions,
                    } => {
                        view_state.show_metadata_drawer = false;
                        view_state.show_notes_drawer = false;
                        if let Some(tab) = ctx_data.tabs.get_mut(&active_pid) {
                            tab.pinned = Some(PinnedItem::PanelExcerpts {
                                figure,
                                panel,
                                mentions,
                            });
                            tab.hover_target = None;
                            tab.hover_pending = None;
                            tab.hover_close_at = None;
                            tab.hover_locked = false;
                            tab.hover_pointer_inside_card = false;
                        }
                        view_state.hover_card.clear_active();
                    }
                    HoverCardEvent::JumpToPage {
                        page,
                        label,
                        highlight_mention_id,
                    } => {
                        if let Some(tab) = ctx_data.tabs.get_mut(&active_pid) {
                            tab.jump_to_page(page, Some(&label), highlight_mention_id, now);
                            tab.hover_pointer_inside_card = false;
                        }
                        view_state.hover_card.clear_active();
                    }
                    HoverCardEvent::EditFigurePanels(fig) => {
                        let all_figs = ctx_data
                            .tabs
                            .get(&active_pid)
                            .map(|t| t.all_figures())
                            .unwrap_or_default();
                        if let Some(tab) = ctx_data.tabs.get_mut(&active_pid) {
                            tab.hover_target = None;
                            tab.hover_pending = None;
                            tab.hover_close_at = None;
                            tab.hover_locked = false;
                            tab.hover_pointer_inside_card = false;
                        }
                        view_state.hover_card.clear_active();
                        view_state.panel_editor = Some(PanelEditorState::open(
                            active_pid.clone(),
                            fig,
                            all_figs,
                            false,
                            ctx_data.vlm_available,
                        ));
                    }
                }
            }
        } else {
            view_state.hover_card.clear_active();
        }
    }

    // =============================================================================================
    // INTERACTIVE 8-HANDLE PANEL EDITOR MODAL
    // =============================================================================================
    if let Some(mut editor_state) = view_state.panel_editor.take() {
        let hide_banners = view_state.hide_preprint_banners;
        let dark_pdf = view_state.dark_pdf;
        let mut crop_fn = |source_pid: &str, page: usize, bbox: [f32; 4], dpi: f32| {
            let (path, pt, render_gen) = resolve_crop_path_size_gen(
                source_pid,
                page,
                ctx_data.paper_paths,
                ctx_data.tabs,
            )?;
            ctx_data.textures.get_or_request_crop(
                ctx_data.engine,
                render_gen,
                &path,
                page,
                bbox,
                pt,
                dpi,
                hide_banners,
                dark_pdf,
            )
        };
        let should_close =
            show_panel_editor_modal(&egui_ctx, &mut editor_state, &mut crop_fn, &mut actions);
        if !should_close {
            view_state.panel_editor = Some(editor_state);
        }
    }

    // Keep repainting smoothly while background PDFium renders are in flight
    if ctx_data.textures.has_in_flight() {
        egui_ctx.request_repaint_after(Duration::from_millis(16));
    }

    actions
}

// =================================================================================================
// SINGLE PDF VIEWPORT PANE (GPU CANVAS + ZOOM + SELECTION + SEARCH + HOVER + POPOVERS)
// =================================================================================================

/// Return the pointer position inside `viewport_rect` ONLY when the PDF pane is not occluded by
/// a floating overlay (`HoverCard`, modal, popup, find bar, etc.).
fn pointer_in_unoccluded_pdf_viewport(
    ctx: &egui::Context,
    pane_layer_id: egui::LayerId,
    viewport_rect: Rect,
    panel_editor_open: bool,
    active_hover_card_rect: Option<Rect>,
    hover_pointer_inside_card: bool,
) -> Option<Pos2> {
    if panel_editor_open || hover_pointer_inside_card {
        return None;
    }
    let ppos = ctx.input(|i| i.pointer.hover_pos())?;
    if !viewport_rect.contains(ppos) {
        return None;
    }
    if active_hover_card_rect.is_some_and(|r| r.expand(4.0).contains(ppos)) {
        return None;
    }
    if ctx.layer_id_at(ppos).is_some_and(|top| top != pane_layer_id) {
        return None;
    }
    Some(ppos)
}

#[allow(clippy::too_many_arguments)]
fn render_pdf_pane(
    ui: &mut Ui,
    pane_id: &str,
    tab: &mut ReaderTabState,
    is_primary: bool,
    fit_width_req: bool,
    view_state: &mut ReaderViewState,
    engine: &PdfEngine,
    textures: &mut TextureCache,
    highlight_labels: &BTreeMap<String, String>,
    actions: &mut Vec<ReaderAction>,
) -> Option<FigureData> {
    let mut open_editor_fig: Option<FigureData> = None;
    let ctx = ui.ctx().clone();
    let now = ctx.input(|i| i.time);
    let dpr = ctx.pixels_per_point();
    let dark = ui.visuals().dark_mode;
    let pal = palette(dark);

    let viewport_rect = ui.available_rect_before_wrap();

    // Auto-fit on initial open or explicit Fit Width, and live-refit proportionally on EVERY
    // frame whenever the PDF pane width changes (dragging Inspector/sidebar/split/window edge).
    let viewport_w = viewport_rect.width();
    if tab.page_count() > 0 && viewport_w > 160.0 {
        if fit_width_req || !tab.auto_fit_done {
            refit_tab_to_viewport(tab, viewport_w, engine, textures);
        } else if tab.last_fitted_viewport_w <= 0.0 {
            tab.last_fitted_viewport_w = viewport_w;
        } else if (viewport_w - tab.last_fitted_viewport_w).abs() > 1.0
            && apply_live_viewport_width_resize(tab, viewport_w, now)
        {
            ctx.request_repaint();
        }
    }

    // Restore saved reading position once layout is ready
    if let Some(pos) = tab.pending_restore_pos.take() {
        let (layout, _, _) = tab.compute_page_layout(tab.target_scale);
        let p = pos.page.clamp(1, tab.page_count().max(1));
        if let Some(&(_, y_top, _, h)) = layout.iter().find(|(pno, _, _, _)| *pno == p) {
            tab.pending_scroll_y = Some((y_top + pos.frac.clamp(0.0, 0.99) * h).max(0.0));
            tab.current_page = p;
            tab.page_jump_input = p.to_string();
        }
    }

    // Pre-check whether the pointer has already arrived inside the active HoverCard rect before
    // expiring grace timers or activating pending targets, preventing a 1-frame vanish on arrival.
    if is_primary && view_state.panel_editor.is_none() {
        let pointer_in_active_card = tab.hover_target.as_ref().is_some_and(|ht| {
            let key = ht.key();
            view_state
                .hover_card
                .active_card_rect(&key)
                .is_some_and(|rect| {
                    ctx.input(|i| {
                        i.pointer
                            .hover_pos()
                            .is_some_and(|p| rect.expand(4.0).contains(p))
                    })
                })
        });
        if pointer_in_active_card {
            tab.hover_pointer_inside_card = true;
            tab.hover_close_at = None;
            tab.hover_pending = None;
        }
    }

    // Hover debounce timers (smooth open delay + close grace period)
    if let Some((pending_target, open_at)) = tab.hover_pending.clone() {
        if now >= open_at {
            tab.hover_pending = None;
            if !tab.hover_locked {
                tab.hover_target = Some(pending_target);
                tab.hover_close_at = None;
            }
        } else {
            ctx.request_repaint_after(Duration::from_millis(25));
        }
    }
    if let Some(close_at) = tab.hover_close_at {
        if tab.hover_locked || tab.hover_pointer_inside_card {
            tab.hover_close_at = None;
        } else if now >= close_at {
            tab.hover_close_at = None;
            tab.hover_target = None;
            tab.hover_pointer_inside_card = false;
            if is_primary {
                view_state.hover_card.clear_active();
            }
        } else {
            ctx.request_repaint_after(Duration::from_millis(30));
        }
    }

    // Expire sentence jump flash after 2.6s
    if let Some((_, until)) = &tab.flash_mention_id {
        if now >= *until {
            tab.flash_mention_id = None;
        } else {
            ctx.request_repaint_after(Duration::from_millis(33));
        }
    }

    // Smooth Ctrl+Wheel / Pinch cursor-anchored zoom (exact page-relative anchor + smooth easing!).
    // Guard against floating overlays (HoverCard, modals, popups) so touchpad pinch-zooming a figure
    // inside a HoverCard never leaks through and zooms the underlying PDF pane at the same time.
    let scroll_bar_w_early = ui.spacing().scroll.allocated_width();
    let avail_inner_w_early = (viewport_rect.width() - scroll_bar_w_early - 2.0).max(120.0);
    let active_hover_card_rect = if view_state.panel_editor.is_none() {
        view_state.hover_card.last_card_rect.as_ref().map(|(_, r)| *r)
    } else {
        None
    };
    let pointer_in_vp = pointer_in_unoccluded_pdf_viewport(
        &ctx,
        ui.layer_id(),
        viewport_rect,
        view_state.panel_editor.is_some(),
        active_hover_card_rect,
        is_primary && tab.hover_pointer_inside_card,
    );
    let mut zooming_this_frame = false;
    if let Some(ppos) = pointer_in_vp {
        let (zoom_delta, ctrl_held, had_non_ctrl_scroll) = ctx.input_mut(|i| {
            let zd = i.zoom_delta();
            let ctrl = i.modifiers.ctrl || i.modifiers.command;
            let has_scroll = i.smooth_scroll_delta.length_sq() > 1e-4
                || i.events.iter().any(|e| {
                    matches!(
                        e,
                        egui::Event::MouseWheel {
                            phase: egui::TouchPhase::Move,
                            delta,
                            ..
                        } if delta.length_sq() > 1e-6
                    )
                });
            if ctrl {
                // Suppress ScrollArea wheel & inertia deltas completely while Ctrl is held so
                // vertical scrolling never fights our cursor-anchored zoom offset!
                i.smooth_scroll_delta = Vec2::ZERO;
            }
            (zd, ctrl, !ctrl && has_scroll)
        });

        if had_non_ctrl_scroll {
            tab.zoom_anchor = None;
        }

        if (zoom_delta - 1.0).abs() > 1e-4 {
            // Dampen discrete Ctrl+Wheel notches (~13%/notch instead of egui's harsh ~28%/notch)
            // while keeping smooth trackpad pinch responsive.
            let eff_zd = if ctrl_held {
                zoom_delta.powf(0.52).clamp(0.75, 1.35)
            } else {
                zoom_delta.clamp(0.75, 1.35)
            };
            let prev_target = tab.target_scale;
            let next_target = (prev_target * eff_zd).clamp(MIN_ZOOM_SCALE, MAX_ZOOM_SCALE);
            if (next_target - prev_target).abs() > 1e-4 {
                let rel_x = (ppos.x - viewport_rect.left()).clamp(0.0, viewport_rect.width());
                let rel_y = (ppos.y - viewport_rect.top()).clamp(0.0, viewport_rect.height());
                let cur_sx = tab.pending_scroll_x.unwrap_or(tab.scroll_x);
                let cur_sy = tab.pending_scroll_y.unwrap_or(tab.scroll_y);
                let need_new_anchor = match tab.zoom_anchor {
                    None => true,
                    Some(a) => (a.rel_x - rel_x).hypot(a.rel_y - rel_y) > 6.0,
                };
                if need_new_anchor {
                    tab.zoom_anchor = capture_zoom_anchor(
                        tab,
                        tab.visual_scale,
                        cur_sx,
                        cur_sy,
                        rel_x,
                        rel_y,
                        avail_inner_w_early,
                    );
                }
                tab.target_scale = next_target;
                tab.zoom_settle_at = Some(now + ZOOM_SETTLE_DELAY_SECS);
                zooming_this_frame = true;
            }
        }
    }

    // Frame-rate-independent smooth exponential easing for `visual_scale -> target_scale`
    if (tab.visual_scale - tab.target_scale).abs() > 1e-4 {
        let dt = ctx.input(|i| i.stable_dt).clamp(1.0 / 240.0, 0.05);
        let alpha = 1.0 - (-dt / ZOOM_EASE_TAU_SECS).exp();
        let next_vis = if (tab.target_scale - tab.visual_scale).abs() < 0.002 {
            tab.target_scale
        } else {
            tab.visual_scale + (tab.target_scale - tab.visual_scale) * alpha
        };
        tab.visual_scale = next_vis;
        if let Some(anchor) = tab.zoom_anchor {
            if let Some((sx, sy)) = scroll_for_zoom_anchor(
                tab,
                anchor,
                next_vis,
                avail_inner_w_early,
                viewport_rect.height(),
            ) {
                tab.pending_scroll_x = Some(sx);
                tab.pending_scroll_y = Some(sy);
                tab.scroll_x = sx;
                tab.scroll_y = sy;
            }
        }
        ctx.request_repaint();
    } else if !zooming_this_frame {
        tab.visual_scale = tab.target_scale;
        if tab.zoom_settle_at.is_none() {
            tab.zoom_anchor = None;
        }
    }

    // Zoom debounce settlement: only kick off crisp high-DPI PDFium re-rasterization once
    // `visual_scale` has finished easing AND the wheel debounce window has elapsed.
    if let Some(settle_at) = tab.zoom_settle_at {
        let settled_visually = (tab.visual_scale - tab.target_scale).abs() <= 2e-3;
        if settled_visually && now >= settle_at {
            tab.zoom_settle_at = None;
            tab.zoom_anchor = None;
            if (tab.scale - tab.target_scale).abs() > 1e-3 {
                tab.scale = tab.target_scale;
                tab.render_generation = tab.render_generation.wrapping_add(1);
                if let Some(ref pdf_path) = tab.pdf_path {
                    engine.cancel_doc_generation_below(pdf_path, tab.render_generation);
                    textures.clear_in_flight_for_doc(pdf_path);
                }
            }
        } else {
            ctx.request_repaint_after(Duration::from_millis(20));
        }
    }

    // =============================================================================================
    // IN-PDF SEARCH BAR (Ctrl+F)
    // =============================================================================================
    if tab.search_open && is_primary {
        let q_trimmed = tab.search_query.trim().to_string();
        if q_trimmed != tab.last_searched_query {
            tab.last_searched_query = q_trimmed.clone();
            if q_trimmed.chars().count() >= 2 {
                let mut ordered_pages: Vec<RawPageData> =
                    tab.raw_pages.values().cloned().collect();
                ordered_pages.sort_by_key(|p| p.page);
                tab.search_matches = search_in_pages(&ordered_pages, &q_trimmed);
                tab.search_cursor = 0;
                if let Some(first) = tab.search_matches.first().cloned() {
                    scroll_to_search_match(tab, &first, viewport_rect.height());
                }
            } else {
                tab.search_matches.clear();
                tab.search_cursor = 0;
            }
        }

        let bar_pos = Pos2::new((viewport_rect.right() - 350.0).max(viewport_rect.left() + 12.0), viewport_rect.top() + 10.0);
        Area::new(Id::new(("pdf_find_bar", pane_id)))
            .order(Order::Foreground)
            .fixed_pos(bar_pos)
            .movable(false)
            .show(&ctx, |ui| {
                Frame::new()
                    .fill(pal.bg_surface)
                    .stroke(Stroke::new(1.0, pal.border_strong))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::symmetric(8, 5))
                    .shadow(Shadow {
                        offset: [0, 4],
                        blur: 14,
                        spread: 0,
                        color: Color32::from_black_alpha(48),
                    })
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 5.0;
                            let te = ui.add(
                                TextEdit::singleline(&mut tab.search_query)
                                    .desired_width(175.0)
                                    .hint_text("Find in PDF..."),
                            );
                            if tab.search_focus_requested {
                                te.request_focus();
                                tab.search_focus_requested = false;
                            }
                            if te.has_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                                let shift = ui.input(|i| i.modifiers.shift);
                                step_search_match(
                                    tab,
                                    if shift { -1 } else { 1 },
                                    viewport_rect.height(),
                                );
                                te.request_focus();
                            }
                            if te.has_focus() && ui.input(|i| i.key_pressed(Key::Escape)) {
                                tab.search_open = false;
                            }

                            let count_txt = if tab.search_query.trim().chars().count() >= 2 {
                                if tab.search_matches.is_empty() {
                                    "0 matches".to_string()
                                } else {
                                    format!("{} / {}", tab.search_cursor + 1, tab.search_matches.len())
                                }
                            } else {
                                String::new()
                            };
                            ui.label(
                                RichText::new(count_txt)
                                    .size(11.0)
                                    .color(pal.text_muted),
                            );

                            let has_hits = !tab.search_matches.is_empty();
                            if ui
                                .add_enabled_ui(has_hits, |ui| {
                                    icons::icon_only_button(
                                        ui,
                                        Icon::ChevronUp,
                                        Vec2::splat(22.0),
                                        false,
                                        "Previous match (Shift+Enter)",
                                    )
                                })
                                .inner
                                .clicked()
                            {
                                step_search_match(tab, -1, viewport_rect.height());
                            }
                            if ui
                                .add_enabled_ui(has_hits, |ui| {
                                    icons::icon_only_button(
                                        ui,
                                        Icon::ChevronDown,
                                        Vec2::splat(22.0),
                                        false,
                                        "Next match (Enter)",
                                    )
                                })
                                .inner
                                .clicked()
                            {
                                step_search_match(tab, 1, viewport_rect.height());
                            }
                            if icons::close_x_button(ui, 22.0, "Close (Esc)").clicked() {
                                tab.search_open = false;
                                tab.search_query.clear();
                                tab.search_matches.clear();
                                tab.last_searched_query.clear();
                            }
                        });
                    });
            });
    }

    // =============================================================================================
    // FLOATING TOP-RIGHT ANALYSIS PROGRESS PILL (0px layout/toolbar space)
    // =============================================================================================
    let scroll_bar_w = ui.spacing().scroll.allocated_width();
    if is_primary && view_state.panel_editor.is_none() {
        if let Some(ref status_msg) = tab.analysis_status_msg {
            let max_text_w = (viewport_rect.width() - 96.0).clamp(120.0, 340.0);
            let font_id = FontId::proportional(11.5);
            let display_msg =
                truncate_to_width(ui.painter(), status_msg, font_id.clone(), max_text_w);
            if !display_msg.is_empty() {
                let galley = ui
                    .painter()
                    .layout_no_wrap(display_msg.clone(), font_id, pal.accent);
                let pill_w = (12.0 + 13.0 + 6.0 + galley.size().x + 12.0 + 2.0).ceil();
                let right_pad = if tab.page_count() > 0 {
                    scroll_bar_w + 14.0
                } else {
                    16.0
                };
                let pill_x = (viewport_rect.right() - right_pad - pill_w)
                    .max(viewport_rect.left() + 12.0);
                let pill_y = viewport_rect.top() + if tab.search_open { 56.0 } else { 12.0 };

                Area::new(Id::new(("pdf_analysis_status_pill", pane_id)))
                    .order(Order::Foreground)
                    .interactable(false)
                    .fixed_pos(Pos2::new(pill_x, pill_y))
                    .movable(false)
                    .constrain_to(viewport_rect)
                    .show(&ctx, |ui| {
                        Frame::new()
                            .fill(if dark {
                                Color32::from_rgba_unmultiplied(17, 24, 39, 226)
                            } else {
                                Color32::from_rgba_unmultiplied(255, 255, 255, 236)
                            })
                            .stroke(Stroke::new(1.0, pal.accent.gamma_multiply(0.55)))
                            .corner_radius(CornerRadius::same(16))
                            .inner_margin(Margin::symmetric(12, 6))
                            .shadow(Shadow {
                                offset: [0, 4],
                                blur: 14,
                                spread: 0,
                                color: Color32::from_black_alpha(if dark { 80 } else { 26 }),
                            })
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 6.0;
                                    ui.add(egui::Spinner::new().size(13.0).color(pal.accent));
                                    ui.label(
                                        RichText::new(&display_msg)
                                            .size(11.5)
                                            .color(pal.text_primary),
                                    );
                                });
                            });
                    });
            }
        }
    }

    // Empty / missing file / load error state if PDF has no page sizes yet
    let page_count = tab.page_count();
    if page_count == 0 {
        ui.centered_and_justified(|ui| {
            if tab.pdf_path.is_none() {
                Frame::new()
                    .fill(pal.bg_surface)
                    .stroke(Stroke::new(1.0, pal.border_strong))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(20, 16))
                    .show(ui, |ui| {
                        ui.vertical_centered(|ui| {
                            icons::draw_icon(ui, Icon::AlertTriangle, 24.0, pal.warning);
                            ui.add_space(6.0);
                            ui.label(
                                RichText::new("PDF file not found on disk")
                                    .size(14.5)
                                    .strong()
                                    .color(pal.text_primary),
                            );
                            ui.add_space(3.0);
                            ui.label(
                                RichText::new(
                                    "Re-attach or download this PDF from the Library view to read it.",
                                )
                                .size(12.0)
                                .color(pal.text_muted),
                            );
                        });
                    });
            } else if let Some(ref err) = tab.load_error {
                Frame::new()
                    .fill(pal.bg_surface)
                    .stroke(Stroke::new(1.0, pal.danger))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(20, 16))
                    .show(ui, |ui| {
                        ui.vertical_centered(|ui| {
                            icons::draw_icon(ui, Icon::AlertCircle, 24.0, pal.danger);
                            ui.add_space(6.0);
                            ui.label(
                                RichText::new("Failed to load PDF document")
                                    .size(14.5)
                                    .strong()
                                    .color(pal.danger),
                            );
                            ui.add_space(4.0);
                            ui.label(RichText::new(err).size(12.0).color(pal.text_secondary));
                        });
                    });
            } else {
                ui.horizontal(|ui| {
                    icons::draw_icon(ui, Icon::Loader, 16.0, pal.accent);
                    ui.label(
                        RichText::new("Loading PDF document...")
                            .size(14.0)
                            .color(pal.text_muted),
                    );
                });
            }
        });
        return None;
    }

    // =============================================================================================
    // PRE-INDEX OVERLAYS BY PAGE (temporarily move `analysis` out so `show_viewport` can mutate `tab` cleanly)
    // =============================================================================================
    let page_pts: HashMap<usize, (f32, f32)> = (1..=page_count)
        .map(|p| (p, tab.page_size_pt(p)))
        .collect();
    let visual_scale = tab.visual_scale;
    let render_scale = tab.scale; // Settled render DPI scale; texture stretches smoothly while zooming!
    let (layout, max_page_w, total_h) = tab.compute_page_layout(visual_scale);
    // Reserve the vertical scrollbar track width so fitting pages never trigger an unnecessary
    // horizontal scrollbar at the bottom of the PDF canvas.
    let avail_inner_w = (viewport_rect.width() - scroll_bar_w - 2.0).max(120.0);
    let needs_h_scroll = max_page_w + 16.0 > avail_inner_w;
    let canvas_w = if needs_h_scroll {
        (max_page_w + 32.0).max(avail_inner_w)
    } else {
        avail_inner_w
    };

    let analysis_opt = tab.analysis.take();

    let mut figures_by_page: HashMap<usize, Vec<&FigureData>> = HashMap::new();
    let mut mentions_by_page: HashMap<usize, Vec<&FigureMention>> = HashMap::new();
    let mut acronyms_by_page: HashMap<usize, Vec<(&AcronymEntry, [f32; 4])>> = HashMap::new();
    let mut cites_by_page: HashMap<usize, Vec<&CitationMention>> = HashMap::new();
    let mut all_figure_map: HashMap<String, &FigureData> = HashMap::new();
    let mut mention_by_id: HashMap<&str, &FigureMention> = HashMap::new();
    let mut citation_by_id: HashMap<&str, &CitationEntry> = HashMap::new();

    if let Some(an) = &analysis_opt {
        for f in &an.figures {
            all_figure_map.insert(format!("{}:{}", f.source_paper_id, f.id), f);
            all_figure_map.insert(f.id.clone(), f);
            figures_by_page.entry(f.page).or_default().push(f);
        }
        for s in &an.supplements {
            for sf in &s.figures {
                all_figure_map.insert(format!("{}:{}", sf.source_paper_id, sf.id), sf);
                all_figure_map.entry(sf.id.clone()).or_insert(sf);
            }
        }
        for m in &an.mentions {
            mention_by_id.insert(m.id.as_str(), m);
            mentions_by_page.entry(m.page).or_default().push(m);
        }
        for a in &an.acronyms {
            for occ in &a.occurrences {
                acronyms_by_page
                    .entry(occ.page)
                    .or_default()
                    .push((a, occ.bbox));
            }
        }
        for c in &an.citations {
            citation_by_id.insert(c.id.as_str(), c);
        }
        for cm in &an.citation_mentions {
            cites_by_page.entry(cm.page).or_default().push(cm);
        }
    }

    let mut anns_by_page: HashMap<usize, Vec<AnnotationItem>> = HashMap::new();
    for a in &tab.annotations {
        anns_by_page.entry(a.page).or_default().push(a.clone());
    }

    let mut search_by_page: HashMap<usize, Vec<PdfSearchMatch>> = HashMap::new();
    if tab.search_open {
        for sm in &tab.search_matches {
            search_by_page.entry(sm.page).or_default().push(sm.clone());
        }
    }
    let active_search_idx = if tab.search_open {
        tab.search_matches.get(tab.search_cursor).map(|m| m.index)
    } else {
        None
    };

    // =============================================================================================
    // MIDDLE-MOUSE FAST DRAG PANNING (1.85x) & CLICK-TO-AUTOSCROLL (WINDOWS/CHROME STYLE)
    // =============================================================================================
    let mut middle_scroll_delta = Vec2::ZERO;
    let pointer_latest = ctx.input(|i| i.pointer.latest_pos());
    let mid_pressed = ctx.input(|i| i.pointer.button_pressed(egui::PointerButton::Middle));
    let mid_down = ctx.input(|i| i.pointer.button_down(egui::PointerButton::Middle));
    let mid_released = ctx.input(|i| i.pointer.button_released(egui::PointerButton::Middle));
    let cancel_click = ctx.input(|i| {
        i.pointer.button_pressed(egui::PointerButton::Primary)
            || i.pointer.button_pressed(egui::PointerButton::Secondary)
    });
    let esc_pressed = ctx.input(|i| i.key_pressed(Key::Escape));
    let dt = ctx.input(|i| i.unstable_dt).clamp(0.001, 0.05);

    let mut autoscroll_just_cancelled = false;
    if mid_pressed {
        if tab.middle_scroll.autoscroll_anchor.is_some() {
            tab.middle_scroll.autoscroll_anchor = None;
            autoscroll_just_cancelled = true;
        } else if view_state.panel_editor.is_none()
            && pointer_in_vp.is_some()
            && pointer_latest.is_some_and(|p| viewport_rect.contains(p))
        {
            tab.middle_scroll.middle_press_pos = pointer_latest;
            tab.middle_scroll.middle_last_pos = pointer_latest;
            tab.middle_scroll.middle_drag_active = true;
            tab.middle_scroll.middle_moved_distance = 0.0;
        }
    }

    if tab.middle_scroll.middle_drag_active {
        if mid_down {
            if let (Some(cur_pos), Some(last_pos)) =
                (pointer_latest, tab.middle_scroll.middle_last_pos)
            {
                let delta = cur_pos - last_pos;
                tab.middle_scroll.middle_moved_distance += delta.length();
                tab.middle_scroll.middle_last_pos = Some(cur_pos);
                if delta.length_sq() > 1e-6 {
                    middle_scroll_delta -= delta * 1.85;
                }
            }
            ctx.set_cursor_icon(CursorIcon::Grabbing);
            ctx.request_repaint();
        }
        if mid_released || !mid_down {
            if tab.middle_scroll.middle_moved_distance < 6.0 {
                tab.middle_scroll.autoscroll_anchor = tab.middle_scroll.middle_press_pos;
            }
            tab.middle_scroll.middle_drag_active = false;
            tab.middle_scroll.middle_last_pos = None;
        }
    }

    if !autoscroll_just_cancelled {
        if let Some(anchor) = tab.middle_scroll.autoscroll_anchor {
            if cancel_click || esc_pressed || view_state.panel_editor.is_some() {
                tab.middle_scroll.autoscroll_anchor = None;
            } else {
                if let Some(ppos) = pointer_latest {
                    // Single-press middle-mouse autoscroll is strictly vertical-only (no sideways drift).
                    middle_scroll_delta += compute_middle_autoscroll_delta(anchor, ppos, dt);
                    ctx.set_cursor_icon(CursorIcon::ResizeVertical);
                }
                ctx.request_repaint();
            }
        }
    }

    if middle_scroll_delta.length_sq() > 1e-6 {
        let max_x = if needs_h_scroll {
            (canvas_w - avail_inner_w).max(0.0)
        } else {
            0.0
        };
        let max_y = (total_h - viewport_rect.height() + 16.0).max(0.0);
        let base_x = tab.pending_scroll_x.unwrap_or(tab.scroll_x);
        let base_y = tab.pending_scroll_y.unwrap_or(tab.scroll_y);
        if needs_h_scroll && middle_scroll_delta.x.abs() > 1e-6 {
            tab.pending_scroll_x = Some((base_x + middle_scroll_delta.x).clamp(0.0, max_x));
        }
        tab.pending_scroll_y = Some((base_y + middle_scroll_delta.y).clamp(0.0, max_y));
    }

    let middle_scroll_busy =
        tab.middle_scroll.middle_drag_active || tab.middle_scroll.autoscroll_anchor.is_some();

    // =============================================================================================
    // VIRTUALIZED SCROLLABLE PDF PAGES CANVAS
    // =============================================================================================

    let mut scroll_builder = ScrollArea::new([needs_h_scroll, true])
        .id_salt(("pdf_scroll_area", pane_id, &tab.paper_id))
        .auto_shrink([false, false])
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded);
    if let Some(sx) = tab.pending_scroll_x.take() {
        if needs_h_scroll {
            scroll_builder = scroll_builder.horizontal_scroll_offset(sx);
        }
    }
    if let Some(sy) = tab.pending_scroll_y.take() {
        scroll_builder = scroll_builder.vertical_scroll_offset(sy);
    }

    let mut visible_pages: Vec<usize> = Vec::new();
    let mut hit_hover_this_frame: Option<HoverTarget> = None;
    let mut hovered_comment_preview: Option<(AnnotationItem, Rect)> = None;
    let mut hovered_comment_badge_any = false;
    let mut pin_figure_req: Option<(FigureData, Option<String>)> = None;
    let mut pin_panel_req: Option<(FigureData, PanelData, Vec<FigureMention>)> = None;
    let mut drop_pin_req: Option<(usize, f32, f32, Pos2)> = None;
    let mut open_ann_req: Option<(AnnotationItem, Pos2)> = None;
    let mut new_selection_finish: Option<(usize, String, Vec<[f32; 4]>, Pos2)> = None;
    let mut clear_popovers = false;

    let pointer_hover_pos = ctx.input(|i| i.pointer.hover_pos());
    let any_btn_down = ctx.input(|i| i.pointer.any_down());

    let scroll_out = scroll_builder.show_viewport(ui, |ui, vp_local| {
        let (canvas_rect, _) =
            ui.allocate_exact_size(Vec2::new(canvas_w, total_h), Sense::hover());

        // Determine visible pages in viewport (+ small buffer for smooth entry)
        let vis_top = vp_local.top() - 120.0;
        let vis_bot = vp_local.bottom() + 120.0;

        for &(pno, y_top, page_w, page_h) in &layout {
            let y_bot = y_top + page_h;
            if y_bot < vis_top || y_top > vis_bot {
                continue;
            }
            visible_pages.push(pno);

            let page_x = canvas_rect.left() + ((canvas_w - page_w) * 0.5).max(8.0);
            let page_rect = Rect::from_min_size(
                Pos2::new(page_x, canvas_rect.top() + y_top),
                Vec2::new(page_w, page_h),
            );

            // Subtle page drop shadow + Layer 1: solid paper fill
            let painter = ui.painter();
            let shadow_rect = page_rect.translate(Vec2::new(0.0, 2.0)).expand(1.0);
            painter.rect_filled(
                shadow_rect,
                CornerRadius::same(3),
                Color32::from_black_alpha(if dark { 80 } else { 22 }),
            );
            let page_bg = if view_state.dark_pdf {
                Color32::from_rgb(18, 24, 38)
            } else {
                Color32::WHITE
            };
            painter.rect_filled(page_rect, CornerRadius::same(2), page_bg);

            // Prepare page overlays & hovered annotation BEFORE painting the PDF ink texture so
            // all highlight fills render in Layer 2 cleanly BENEATH the crisp PDF text glyphs!
            let page_anns = anns_by_page.get(&pno);
            let page_figs = figures_by_page.get(&pno);
            let page_mentions = mentions_by_page.get(&pno);
            let page_acronyms = acronyms_by_page.get(&pno);
            let page_cites = cites_by_page.get(&pno);
            let hovered_key = tab.hover_target.as_ref().map(|h| h.key());

            let mut hovered_ann_id: Option<String> = None;
            let mut hovered_ann_is_badge = false;
            if tab.editing_note_popover.is_none()
                && view_state.panel_editor.is_none()
                && !middle_scroll_busy
                && !any_btn_down
                && !tab.hover_pointer_inside_card
            {
                if let (Some(anns), Some(ppos)) = (page_anns, pointer_hover_pos) {
                    if viewport_rect.contains(ppos) && page_rect.expand(14.0).contains(ppos) {
                        // 1. Comment badges (highest priority)
                        for ann in anns.iter().rev().filter(|a| a.ann_type == "note") {
                            let (center, anchored) = comment_badge_center(ann, page_rect);
                            let hit_r = if anchored { 11.5 } else { 12.0 };
                            if center.distance(ppos) <= hit_r {
                                hovered_ann_id = Some(ann.id.clone());
                                hovered_ann_is_badge = true;
                                hovered_comment_badge_any = true;
                                hovered_comment_preview = Some((
                                    ann.clone(),
                                    Rect::from_center_size(center, Vec2::splat(18.0)),
                                ));
                                break;
                            }
                        }

                        // 2. Text-anchored comment rects (only when Hints is ON) OR highlights with non-empty comments
                        if hovered_ann_id.is_none() && page_rect.contains(ppos) {
                            let hnx = ((ppos.x - page_rect.left()) / page_rect.width()).clamp(0.0, 1.0);
                            let hny = ((ppos.y - page_rect.top()) / page_rect.height()).clamp(0.0, 1.0);

                            'ann_text_hit: for ann in anns.iter().rev() {
                                let eligible = (view_state.show_hints
                                    && ann.ann_type == "note"
                                    && is_text_anchored_note(ann))
                                    || (ann.ann_type == "highlight" && !ann.comment.trim().is_empty());
                                if !eligible {
                                    continue;
                                }
                                for r in &ann.rects {
                                    if pt_in_norm_rect(hnx, hny, *r, 0.002) {
                                        hovered_ann_id = Some(ann.id.clone());
                                        hovered_comment_preview =
                                            Some((ann.clone(), norm_to_screen_rect(*r, page_rect)));
                                        break 'ann_text_hit;
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // ---------------- LAYER 2: UNDER-TEXT HIGHLIGHT & TINT FILLS ----------------
            // Drawn directly onto the paper fill BEFORE the paper-transparent PDF ink layer so
            // black/white text glyphs stay 100% razor-sharp above every highlight!
            if let Some(anns) = page_anns {
                // 2a. Saved user highlights
                for ann in anns.iter().filter(|a| a.ann_type == "highlight") {
                    let is_hov = hovered_ann_id.as_deref() == Some(ann.id.as_str());
                    let base_alpha = if view_state.dark_pdf { 112 } else { 155 };
                    let fill = highlight_color32(&ann.color, base_alpha);
                    let hov_fill = highlight_color32(&ann.color, if view_state.dark_pdf { 64 } else { 72 });
                    for r in &ann.rects {
                        let sr = norm_to_screen_rect(*r, page_rect);
                        painter.rect_filled(sr, CornerRadius::same(2), fill);
                        if is_hov {
                            painter.rect_filled(sr, CornerRadius::same(2), hov_fill);
                        }
                    }
                }

                // 2b. Hovered/editing text-anchored comment fill tint
                for ann in anns
                    .iter()
                    .filter(|a| a.ann_type == "note" && is_text_anchored_note(a))
                {
                    let is_hov = hovered_ann_id.as_deref() == Some(ann.id.as_str());
                    let is_editing = tab
                        .editing_note_popover
                        .as_ref()
                        .and_then(|e| e.existing_id.as_deref())
                        == Some(ann.id.as_str());
                    if is_hov || is_editing {
                        let tint = highlight_color32(&ann.color, if view_state.dark_pdf { 96 } else { 120 });
                        for r in &ann.rects {
                            let sr = norm_to_screen_rect(*r, page_rect);
                            painter.rect_filled(sr, CornerRadius::same(2), tint);
                        }
                    }
                }
            }

            // 2c. Newly composed (unsaved) text-anchored comment fill tint
            if let Some(comp) = &tab.editing_note_popover {
                if comp.existing_id.is_none()
                    && comp.page == pno
                    && !comp.selected_text.trim().is_empty()
                {
                    let tint = highlight_color32(&comp.color, if view_state.dark_pdf { 96 } else { 120 });
                    for r in &comp.rects {
                        let sr = norm_to_screen_rect(*r, page_rect);
                        painter.rect_filled(sr, CornerRadius::same(2), tint);
                    }
                }
            }

            // 2d. Jump-to-sentence yellow flash highlight fill
            if let Some((ref flash_id, until)) = tab.flash_mention_id {
                if let Some(m) = mention_by_id.get(flash_id.as_str()) {
                    if m.page == pno {
                        let alpha = (((until - now) / 2.6).clamp(0.0, 1.0) * 185.0) as u8;
                        let flash_col = Color32::from_rgba_unmultiplied(250, 204, 21, alpha);
                        let rects = if !m.excerpt_rects.is_empty() {
                            &m.excerpt_rects
                        } else {
                            &m.rects
                        };
                        for r in rects {
                            let sr = norm_to_screen_rect(*r, page_rect);
                            painter.rect_filled(sr, CornerRadius::same(2), flash_col);
                        }
                    }
                }
            }

            // 2e. Mention / Acronym / Citation hover & passive tint fills
            if view_state.overlays.mentions {
                if let Some(mentions) = page_mentions {
                    for m in mentions {
                        let is_hov =
                            hovered_key.as_deref() == Some(format!("mention:{}", m.id).as_str());
                        if !view_state.show_hints && !is_hov {
                            continue;
                        }
                        let col = if m.figure_kind == "supplementary" {
                            pal.supp
                        } else {
                            pal.accent
                        };
                        let alpha = if is_hov { 76 } else { 36 };
                        for r in &m.rects {
                            let sr = norm_to_screen_rect(*r, page_rect);
                            painter.rect_filled(
                                sr,
                                CornerRadius::same(2),
                                Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), alpha),
                            );
                        }
                    }
                }
            }
            if view_state.overlays.acronyms {
                if let Some(acrs) = page_acronyms {
                    for (acr, bbox) in acrs {
                        let sr = norm_to_screen_rect(*bbox, page_rect);
                        let is_hov = hovered_key.as_deref()
                            == Some(
                                format!(
                                    "acronym:{}:{:.0}:{:.0}",
                                    acr.id,
                                    sr.left(),
                                    sr.top()
                                )
                                .as_str(),
                            );
                        if !view_state.show_hints && !is_hov {
                            continue;
                        }
                        painter.rect_filled(
                            sr,
                            CornerRadius::same(2),
                            Color32::from_rgba_unmultiplied(
                                pal.acronym.r(),
                                pal.acronym.g(),
                                pal.acronym.b(),
                                if is_hov { 72 } else { 30 },
                            ),
                        );
                    }
                }
            }
            if view_state.overlays.citations {
                if let Some(cites) = page_cites {
                    let (cr, cg, cb) = if view_state.dark_pdf {
                        (0xa5, 0xb4, 0xfc)
                    } else {
                        (0x4f, 0x46, 0xe5)
                    };
                    for cm in cites {
                        let is_hov =
                            hovered_key.as_deref() == Some(format!("cite:{}", cm.id).as_str());
                        if !view_state.show_hints && !is_hov {
                            continue;
                        }
                        let tint = Color32::from_rgba_unmultiplied(
                            cr,
                            cg,
                            cb,
                            if is_hov { 84 } else { 34 },
                        );
                        for r in &cm.rects {
                            let sr = citation_screen_rect(*r, page_rect);
                            painter.rect_filled(sr, CornerRadius::same(2), tint);
                        }
                    }
                }
            }

            // 2f. Ctrl+F Search Match highlight fills (under text)
            if let Some(smatches) = search_by_page.get(&pno) {
                for sm in smatches {
                    let sr = norm_to_screen_rect(sm.rect, page_rect);
                    let is_active = active_search_idx == Some(sm.index);
                    let fill = if is_active {
                        Color32::from_rgba_unmultiplied(249, 115, 22, 165)
                    } else {
                        Color32::from_rgba_unmultiplied(251, 191, 36, 130)
                    };
                    painter.rect_filled(sr, CornerRadius::same(2), fill);
                }
            }

            // 2g. Active Text Drag Selection fills (under text)
            if let Some(sel) = &tab.active_selection {
                if sel.page == pno {
                    let sel_fill = Color32::from_rgba_unmultiplied(
                        59,
                        130,
                        246,
                        if view_state.dark_pdf { 105 } else { 112 },
                    );
                    for r in &sel.rects {
                        let sr = norm_to_screen_rect(*r, page_rect);
                        painter.rect_filled(sr, CornerRadius::same(2), sel_fill);
                    }
                }
            }

            // ---------------- LAYER 3: PAPER-TRANSPARENT PDF INK LAYER ----------------
            // Fetch or request GPU page texture (with instant fallback scaling during Ctrl+Wheel zoom!)
            let mut retry_page_clicked = false;
            if let Some(ref pdf_path) = tab.pdf_path {
                let (bw, bh) = page_pts.get(&pno).copied().unwrap_or((595.0, 842.0));
                let (w_px, h_px) = compute_page_render_px(bw, bh, render_scale, dpr);
                let rkey = RenderKey {
                    path: pdf_path.clone(),
                    page: pno,
                    width_px: w_px,
                    height_px: h_px,
                    hide_banners: view_state.hide_preprint_banners,
                    dark_invert: view_state.dark_pdf,
                };

                if let Some(err_msg) = textures.failed_pages.get(&rkey).cloned() {
                    let card_w = (page_rect.width() - 32.0).clamp(200.0, 340.0);
                    let card_rect = Rect::from_center_size(page_rect.center(), Vec2::new(card_w, 108.0));
                    painter.rect(
                        card_rect,
                        CornerRadius::same(8),
                        pal.bg_surface,
                        Stroke::new(1.0, pal.danger),
                        StrokeKind::Inside,
                    );
                    icons::paint_icon(
                        painter,
                        Rect::from_center_size(
                            Pos2::new(card_rect.center().x, card_rect.top() + 20.0),
                            Vec2::splat(16.0),
                        ),
                        Icon::AlertCircle,
                        pal.danger,
                    );
                    let short_err = truncate_to_width(
                        painter,
                        &format!("Render error: {err_msg}"),
                        FontId::new(11.5, FontFamily::Proportional),
                        card_w - 24.0,
                    );
                    painter.text(
                        Pos2::new(card_rect.center().x, card_rect.top() + 46.0),
                        Align2::CENTER_CENTER,
                        short_err,
                        FontId::new(11.5, FontFamily::Proportional),
                        pal.text_secondary,
                    );
                    let retry_rect = Rect::from_center_size(
                        Pos2::new(card_rect.center().x, card_rect.bottom() - 22.0),
                        Vec2::new(82.0, 26.0),
                    );
                    let retry_resp = ui.interact(
                        retry_rect,
                        Id::new(("pdf_page_retry_btn", pane_id, &tab.paper_id, pno)),
                        Sense::click(),
                    );
                    painter.rect(
                        retry_rect,
                        CornerRadius::same(6),
                        if retry_resp.hovered() {
                            pal.accent
                        } else {
                            pal.accent_soft(dark)
                        },
                        Stroke::new(1.0, pal.accent),
                        StrokeKind::Inside,
                    );
                    let fg = if retry_resp.hovered() {
                        Color32::WHITE
                    } else {
                        pal.accent
                    };
                    icons::paint_icon(
                        painter,
                        Rect::from_center_size(
                            Pos2::new(retry_rect.left() + 18.0, retry_rect.center().y),
                            Vec2::splat(12.0),
                        ),
                        Icon::Refresh,
                        fg,
                    );
                    painter.text(
                        Pos2::new(retry_rect.left() + 30.0, retry_rect.center().y),
                        Align2::LEFT_CENTER,
                        "Retry",
                        FontId::new(11.5, FontFamily::Proportional),
                        fg,
                    );
                    if retry_resp.hovered() {
                        ctx.set_cursor_icon(CursorIcon::PointingHand);
                    }
                    if retry_resp.clicked() {
                        textures.failed_pages.remove(&rkey);
                        textures.request_page(
                            engine,
                            tab.render_generation,
                            RenderPriority::Visible,
                            rkey,
                        );
                        retry_page_clicked = true;
                    }
                } else {
                    let tex = textures.get_page(&rkey).or_else(|| {
                        textures.request_page(
                            engine,
                            tab.render_generation,
                            RenderPriority::Visible,
                            rkey,
                        );
                        textures.get_page_fallback(pdf_path, pno, view_state.dark_pdf)
                    });

                    if let Some(tex_handle) = tex {
                        painter.image(
                            tex_handle.id(),
                            page_rect,
                            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                            Color32::WHITE,
                        );
                    } else {
                        let c = page_rect.center();
                        icons::paint_icon(
                            painter,
                            Rect::from_center_size(
                                Pos2::new(c.x, c.y - 16.0),
                                Vec2::splat(18.0),
                            ),
                            Icon::Loader,
                            pal.text_muted,
                        );
                        painter.text(
                            Pos2::new(c.x, c.y + 8.0),
                            Align2::CENTER_CENTER,
                            format!("Rendering page {pno}..."),
                            FontId::new(12.5, FontFamily::Proportional),
                            pal.text_muted,
                        );
                    }
                }
            } else {
                let card_w = (page_rect.width() - 32.0).clamp(190.0, 300.0);
                let card_rect = Rect::from_center_size(page_rect.center(), Vec2::new(card_w, 82.0));
                painter.rect(
                    card_rect,
                    CornerRadius::same(8),
                    pal.bg_surface,
                    Stroke::new(1.0, pal.border_strong),
                    StrokeKind::Inside,
                );
                icons::paint_icon(
                    painter,
                    Rect::from_center_size(
                        Pos2::new(card_rect.center().x, card_rect.top() + 24.0),
                        Vec2::splat(18.0),
                    ),
                    Icon::AlertTriangle,
                    pal.warning,
                );
                painter.text(
                    Pos2::new(card_rect.center().x, card_rect.bottom() - 22.0),
                    Align2::CENTER_CENTER,
                    "PDF file not found on disk",
                    FontId::new(12.5, FontFamily::Proportional),
                    pal.text_secondary,
                );
            }

            // Crisp page border & subtle page number badge
            painter.rect_stroke(
                page_rect,
                CornerRadius::same(2),
                Stroke::new(1.0, pal.border),
                StrokeKind::Outside,
            );
            painter.text(
                Pos2::new(page_rect.right() - 8.0, page_rect.top() + 8.0),
                Align2::RIGHT_TOP,
                format!("{pno}"),
                FontId::new(10.5, FontFamily::Proportional),
                Color32::from_rgba_unmultiplied(100, 116, 139, 150),
            );

            // ---------------- LAYER 4: CRISP UNDERLINES, OUTLINES & INTERACTIVE CHROME ----------------
            // 1. Saved highlight underlines & active/hover outlines (fills already painted under text)
            if let Some(anns) = page_anns {
                for ann in anns.iter().filter(|a| a.ann_type == "highlight") {
                    let is_active = tab
                        .editing_note_popover
                        .as_ref()
                        .and_then(|e| e.existing_id.as_deref())
                        == Some(ann.id.as_str());
                    let is_hov = hovered_ann_id.as_deref() == Some(ann.id.as_str());
                    let has_comment = !ann.comment.trim().is_empty();
                    let accent_col = comment_accent_color(&ann.color, view_state.dark_pdf);
                    let outline_col = Color32::from_rgba_unmultiplied(
                        accent_col.r(),
                        accent_col.g(),
                        accent_col.b(),
                        160,
                    );
                    for r in &ann.rects {
                        let sr = norm_to_screen_rect(*r, page_rect);
                        if is_hov {
                            painter.line_segment(
                                [
                                    Pos2::new(sr.left(), sr.bottom()),
                                    Pos2::new(sr.right(), sr.bottom()),
                                ],
                                Stroke::new(1.5, accent_col),
                            );
                            painter.rect_stroke(
                                sr,
                                CornerRadius::same(2),
                                Stroke::new(1.0, outline_col),
                                StrokeKind::Outside,
                            );
                        } else if has_comment {
                            painter.line_segment(
                                [
                                    Pos2::new(sr.left(), sr.bottom()),
                                    Pos2::new(sr.right(), sr.bottom()),
                                ],
                                Stroke::new(
                                    1.2,
                                    Color32::from_rgba_unmultiplied(
                                        accent_col.r(),
                                        accent_col.g(),
                                        accent_col.b(),
                                        165,
                                    ),
                                ),
                            );
                        }
                        if is_active {
                            painter.rect_stroke(
                                sr,
                                CornerRadius::same(2),
                                Stroke::new(1.4, pal.accent),
                                StrokeKind::Outside,
                            );
                        }
                    }
                }
            }

            // 1b. Saved text-anchored comment underlines & outlines (hover/edit fill already under text)
            if let Some(anns) = page_anns {
                for ann in anns
                    .iter()
                    .filter(|a| a.ann_type == "note" && is_text_anchored_note(a))
                {
                    let is_hov = hovered_ann_id.as_deref() == Some(ann.id.as_str());
                    let is_editing = tab
                        .editing_note_popover
                        .as_ref()
                        .and_then(|e| e.existing_id.as_deref())
                        == Some(ann.id.as_str());
                    if !should_show_text_comment_underline(is_hov, is_editing, view_state.show_hints)
                    {
                        continue;
                    }
                    let accent_col = comment_accent_color(&ann.color, view_state.dark_pdf);
                    if is_hov || is_editing {
                        let outline_col = Color32::from_rgba_unmultiplied(
                            accent_col.r(),
                            accent_col.g(),
                            accent_col.b(),
                            155,
                        );
                        for r in &ann.rects {
                            let sr = norm_to_screen_rect(*r, page_rect);
                            painter.line_segment(
                                [
                                    Pos2::new(sr.left(), sr.bottom()),
                                    Pos2::new(sr.right(), sr.bottom()),
                                ],
                                Stroke::new(1.5, accent_col),
                            );
                            painter.rect_stroke(
                                sr,
                                CornerRadius::same(2),
                                Stroke::new(1.0, outline_col),
                                StrokeKind::Outside,
                            );
                        }
                    } else {
                        let passive_ul = Color32::from_rgba_unmultiplied(
                            accent_col.r(),
                            accent_col.g(),
                            accent_col.b(),
                            170,
                        );
                        for r in &ann.rects {
                            let sr = norm_to_screen_rect(*r, page_rect);
                            painter.line_segment(
                                [
                                    Pos2::new(sr.left(), sr.bottom()),
                                    Pos2::new(sr.right(), sr.bottom()),
                                ],
                                Stroke::new(1.2, passive_ul),
                            );
                        }
                    }
                }
            }

            // 2. Underline beneath a newly composed (unsaved) text-anchored comment (fill already under text)
            if let Some(comp) = &tab.editing_note_popover {
                if comp.existing_id.is_none()
                    && comp.page == pno
                    && !comp.selected_text.trim().is_empty()
                {
                    let accent_col = comment_accent_color(&comp.color, view_state.dark_pdf);
                    for r in &comp.rects {
                        let sr = norm_to_screen_rect(*r, page_rect);
                        painter.line_segment(
                            [Pos2::new(sr.left(), sr.bottom()), Pos2::new(sr.right(), sr.bottom())],
                            Stroke::new(1.8, accent_col),
                        );
                    }
                }
            }

            // 4. Figure panel frames: ALWAYS transparent fill + crisp dashed green outline!
            if view_state.overlays.panels {
                if let Some(figs) = page_figs {
                    let panel_green = if view_state.dark_pdf {
                        Color32::from_rgba_unmultiplied(0x34, 0xd3, 0x99, 235)
                    } else {
                        Color32::from_rgba_unmultiplied(0x05, 0x96, 0x69, 225)
                    };
                    let panel_green_soft = if view_state.dark_pdf {
                        Color32::from_rgba_unmultiplied(0x34, 0xd3, 0x99, 130)
                    } else {
                        Color32::from_rgba_unmultiplied(0x05, 0x96, 0x69, 130)
                    };

                    for fig in figs {
                        for panel in &fig.panels {
                            let is_hov = hovered_key.as_deref()
                                == Some(format!("panel:{}", panel.id).as_str());
                            let note_cnt = page_anns
                                .map(|list| {
                                    list.iter()
                                        .filter(|a| {
                                            a.ann_type == "panel_note"
                                                && a.figure_id.as_deref() == Some(fig.id.as_str())
                                                && a.panel_label.as_deref()
                                                    == Some(panel.norm_label.as_str())
                                        })
                                        .count()
                                })
                                .unwrap_or(0);

                            if view_state.show_hints || is_hov || note_cnt > 0 {
                                let pr = norm_to_screen_rect(panel.bbox, page_rect);
                                if is_hov {
                                    paint_dashed_rect(
                                        painter,
                                        pr,
                                        14.0,
                                        7.0,
                                        Stroke::new(2.0, panel_green),
                                    );
                                } else if view_state.show_hints {
                                    paint_dashed_rect(
                                        painter,
                                        pr,
                                        8.0,
                                        5.0,
                                        Stroke::new(1.3, panel_green_soft),
                                    );
                                    let badge_lbl = if panel.norm_label == "full" {
                                        fig.label.as_str()
                                    } else {
                                        panel.label.as_str()
                                    };
                                    let badge_font = FontId::new(10.0, FontFamily::Proportional);
                                    let badge_galley = painter.layout_no_wrap(
                                        badge_lbl.to_string(),
                                        badge_font,
                                        Color32::WHITE,
                                    );
                                    let badge_w = (badge_galley.size().x + 10.0).max(20.0);
                                    let br = Rect::from_min_size(
                                        Pos2::new(pr.left() + 3.0, pr.top() + 3.0),
                                        Vec2::new(badge_w, 16.0),
                                    );
                                    painter.rect_filled(br, CornerRadius::same(3), pal.panel);
                                    painter.galley(
                                        Pos2::new(
                                            br.center().x - badge_galley.size().x * 0.5,
                                            br.center().y - badge_galley.size().y * 0.5,
                                        ),
                                        badge_galley,
                                        Color32::WHITE,
                                    );
                                }
                                if note_cnt > 0 {
                                    let nr = Rect::from_min_size(
                                        Pos2::new(pr.left() + 4.0, pr.bottom() - 20.0),
                                        Vec2::new(34.0, 16.0),
                                    );
                                    painter.rect_filled(nr, CornerRadius::same(8), pal.accent);
                                    icons::paint_icon(
                                        painter,
                                        Rect::from_center_size(
                                            Pos2::new(nr.left() + 10.0, nr.center().y),
                                            Vec2::splat(10.0),
                                        ),
                                        Icon::MessageSquare,
                                        Color32::WHITE,
                                    );
                                    painter.text(
                                        Pos2::new(nr.left() + 18.0, nr.center().y),
                                        Align2::LEFT_CENTER,
                                        format!("{note_cnt}"),
                                        FontId::new(10.0, FontFamily::Proportional),
                                        Color32::WHITE,
                                    );
                                }
                            }
                        }
                    }
                }
            }

            // 5. Crisp underlines for Figure Mentions (background tint already painted under text)
            if view_state.overlays.mentions {
                if let Some(mentions) = page_mentions {
                    for m in mentions {
                        let is_hov =
                            hovered_key.as_deref() == Some(format!("mention:{}", m.id).as_str());
                        if !view_state.show_hints && !is_hov {
                            continue;
                        }
                        let col = if m.figure_kind == "supplementary" {
                            pal.supp
                        } else {
                            pal.accent
                        };
                        for r in &m.rects {
                            let sr = norm_to_screen_rect(*r, page_rect);
                            painter.line_segment(
                                [
                                    Pos2::new(sr.left(), sr.bottom()),
                                    Pos2::new(sr.right(), sr.bottom()),
                                ],
                                Stroke::new(if is_hov { 1.6 } else { 1.0 }, col),
                            );
                        }
                    }
                }
            }

            // 6. Crisp underlines for Acronyms (background tint already painted under text)
            if view_state.overlays.acronyms {
                if let Some(acrs) = page_acronyms {
                    for (acr, bbox) in acrs {
                        let sr = norm_to_screen_rect(*bbox, page_rect);
                        let is_hov = hovered_key.as_deref()
                            == Some(
                                format!(
                                    "acronym:{}:{:.0}:{:.0}",
                                    acr.id,
                                    sr.left(),
                                    sr.top()
                                )
                                .as_str(),
                            );
                        if !view_state.show_hints && !is_hov {
                            continue;
                        }
                        painter.line_segment(
                            [Pos2::new(sr.left(), sr.bottom()), Pos2::new(sr.right(), sr.bottom())],
                            Stroke::new(1.0, pal.acronym),
                        );
                    }
                }
            }

            // 7. Crisp dashed underlines & hover outlines for Citation Mentions (tint already under text)
            if view_state.overlays.citations {
                if let Some(cites) = page_cites {
                    let (cr, cg, cb, ul_alpha) = if view_state.dark_pdf {
                        (0xa5, 0xb4, 0xfc, 235)
                    } else {
                        (0x4f, 0x46, 0xe5, 215)
                    };
                    let underline_col = Color32::from_rgba_unmultiplied(cr, cg, cb, ul_alpha);
                    for cm in cites {
                        let is_hov =
                            hovered_key.as_deref() == Some(format!("cite:{}", cm.id).as_str());
                        if !view_state.show_hints && !is_hov {
                            continue;
                        }
                        for r in &cm.rects {
                            let sr = citation_screen_rect(*r, page_rect);
                            paint_dashed_line(
                                painter,
                                Pos2::new(sr.left(), sr.bottom()),
                                Pos2::new(sr.right(), sr.bottom()),
                                3.0,
                                2.0,
                                Stroke::new(1.6, underline_col),
                            );
                            if is_hov {
                                painter.rect_stroke(
                                    sr,
                                    CornerRadius::same(2),
                                    Stroke::new(1.0, underline_col),
                                    StrokeKind::Outside,
                                );
                            }
                        }
                    }
                }
            }

            // 8. Active Ctrl+F Search Match outline (fill already painted under text)
            if let Some(smatches) = search_by_page.get(&pno) {
                for sm in smatches {
                    if active_search_idx == Some(sm.index) {
                        let sr = norm_to_screen_rect(sm.rect, page_rect);
                        painter.rect_stroke(
                            sr,
                            CornerRadius::same(2),
                            Stroke::new(1.6, Color32::from_rgb(234, 88, 12)),
                            StrokeKind::Outside,
                        );
                    }
                }
            }

            // Register page interaction BEFORE foreground chips/badges so small foreground
            // buttons win hit-testing cleanly above the full-page rect!
            let page_resp = ui.interact(
                page_rect,
                Id::new(("pdf_page_interact", pane_id, pno)),
                Sense::click_and_drag(),
            );

            // 10a. Compact Figure Edit chips above figures when show_hints is ON
            let mut chip_clicked = false;
            let mut chip_hovered = false;
            if view_state.overlays.panels && view_state.show_hints {
                if let Some(figs) = page_figs {
                    for fig in figs.iter().filter(|f| !f.source_is_supplement) {
                        let frect = norm_to_screen_rect(fig.bbox, page_rect);
                        let chip_rect = Rect::from_min_size(
                            Pos2::new(
                                frect.left(),
                                (frect.top() - 20.0).max(page_rect.top() + 2.0),
                            ),
                            Vec2::new(98.0, 18.0),
                        );
                        let chip_resp = ui.interact(
                            chip_rect,
                            Id::new(("fig_edit_chip", pane_id, &fig.id)),
                            Sense::click(),
                        );
                        painter.rect_filled(
                            chip_rect,
                            CornerRadius::same(4),
                            if chip_resp.hovered() {
                                pal.accent
                            } else {
                                Color32::from_rgba_unmultiplied(15, 23, 42, 200)
                            },
                        );
                        icons::paint_icon(
                            painter,
                            Rect::from_center_size(
                                Pos2::new(chip_rect.left() + 10.0, chip_rect.center().y),
                                Vec2::splat(10.0),
                            ),
                            Icon::Edit,
                            Color32::WHITE,
                        );
                        painter.text(
                            Pos2::new(chip_rect.left() + 18.0, chip_rect.center().y),
                            Align2::LEFT_CENTER,
                            format!("{} · Edit", fig.label),
                            FontId::new(10.0, FontFamily::Proportional),
                            Color32::WHITE,
                        );
                        if chip_resp.hovered() {
                            chip_hovered = true;
                            ctx.set_cursor_icon(CursorIcon::PointingHand);
                        }
                        if chip_resp.clicked() {
                            open_editor_fig = Some((*fig).clone());
                            chip_clicked = true;
                        }
                    }
                }
            }

            // 10b. Interactive Comment badges (text-anchored at right end of last line; point at click pos)
            let mut pin_marker_clicked = false;
            let mut pin_marker_hovered = false;
            if let Some(anns) = page_anns {
                for ann in anns.iter().filter(|a| a.ann_type == "note") {
                    let (center, anchored) = comment_badge_center(ann, page_rect);
                    let badge_sz = if anchored { 18.0 } else { 20.0 };
                    let badge_radius = badge_sz * 0.5;
                    let pin_rect = Rect::from_center_size(center, Vec2::splat(badge_sz));
                    let pin_resp = ui.interact(
                        pin_rect,
                        Id::new(("ann_pin_marker", pane_id, &ann.id)),
                        Sense::click(),
                    );
                    let col = highlight_color32(&ann.color, 255);
                    let accent_col = comment_accent_color(&ann.color, view_state.dark_pdf);
                    let is_sel = tab
                        .editing_note_popover
                        .as_ref()
                        .and_then(|e| e.existing_id.as_deref())
                        == Some(ann.id.as_str());
                    let is_hov = hovered_ann_id.as_deref() == Some(ann.id.as_str())
                        || pin_resp.hovered();

                    if is_hov {
                        painter.circle(
                            center,
                            badge_radius + 3.5,
                            Color32::from_rgba_unmultiplied(
                                accent_col.r(),
                                accent_col.g(),
                                accent_col.b(),
                                58,
                            ),
                            Stroke::new(1.5, accent_col),
                        );
                    }
                    painter.circle(
                        center,
                        badge_radius,
                        col,
                        Stroke::new(
                            if is_sel || is_hov { 1.8 } else { 1.2 },
                            Color32::from_rgb(30, 41, 59),
                        ),
                    );
                    icons::paint_icon(
                        painter,
                        Rect::from_center_size(
                            center,
                            Vec2::splat(if anchored { 10.0 } else { 11.0 }),
                        ),
                        Icon::MessageSquare,
                        Color32::from_rgb(15, 23, 42),
                    );
                    if pin_resp.hovered() {
                        pin_marker_hovered = true;
                        ctx.set_cursor_icon(CursorIcon::PointingHand);
                    }
                    if pin_resp.clicked() {
                        open_ann_req = Some((ann.clone(), center));
                        pin_marker_clicked = true;
                    }
                }
            }

            // ---------------- PAGE POINTER INTERACTION (SELECTION, HOVER, CLICK) ----------------
            if !pin_marker_clicked
                && !chip_clicked
                && !retry_page_clicked
                && !middle_scroll_busy
                && open_editor_fig.is_none()
            {
                // Text Drag Selection mapped against `RawPageData`
                if page_resp.drag_started_by(egui::PointerButton::Primary) {
                    let start_pos = ctx
                        .input(|i| i.pointer.press_origin())
                        .or_else(|| page_resp.interact_pointer_pos());
                    if let Some(spos) = start_pos {
                        let cur_pos = page_resp.interact_pointer_pos().unwrap_or(spos);
                        let snx =
                            ((spos.x - page_rect.left()) / page_rect.width()).clamp(0.0, 1.0);
                        let sny =
                            ((spos.y - page_rect.top()) / page_rect.height()).clamp(0.0, 1.0);
                        let enx =
                            ((cur_pos.x - page_rect.left()) / page_rect.width()).clamp(0.0, 1.0);
                        let eny =
                            ((cur_pos.y - page_rect.top()) / page_rect.height()).clamp(0.0, 1.0);

                        // On-demand single-page extraction if bulk ExtractAllPagesData hasn't finished yet
                        if !tab.raw_pages.contains_key(&pno) {
                            if let Some(ref pdf_path) = tab.pdf_path {
                                if let Ok(raw_page) = engine.extract_page_data(
                                    pdf_path,
                                    pno,
                                    view_state.hide_preprint_banners,
                                ) {
                                    tab.raw_pages.insert(pno, raw_page);
                                }
                            }
                        }

                        let (init_text, init_rects) = tab
                            .raw_pages
                            .get(&pno)
                            .and_then(|rp| select_text_between(rp, [snx, sny], [enx, eny]))
                            .unwrap_or_default();

                        tab.active_selection = Some(TextSelection {
                            page: pno,
                            text: init_text,
                            rects: init_rects,
                            start_norm: [snx, sny],
                            end_norm: [enx, eny],
                            is_dragging: true,
                        });
                        tab.selection_popover_pos = None;
                        tab.show_selection_colors = false;
                        tab.editing_note_popover = None;
                        tab.hover_target = None;
                        tab.hover_pending = None;
                        ctx.set_cursor_icon(CursorIcon::Text);
                    }
                } else if page_resp.dragged_by(egui::PointerButton::Primary) {
                    let cur_pos = page_resp
                        .interact_pointer_pos()
                        .or_else(|| ctx.input(|i| i.pointer.latest_pos()));
                    if let (Some(ppos), Some(sel)) = (cur_pos, tab.active_selection.as_mut()) {
                        if sel.is_dragging && sel.page == pno {
                            let nx =
                                ((ppos.x - page_rect.left()) / page_rect.width()).clamp(0.0, 1.0);
                            let ny =
                                ((ppos.y - page_rect.top()) / page_rect.height()).clamp(0.0, 1.0);
                            sel.end_norm = [nx, ny];
                            if !tab.raw_pages.contains_key(&pno) {
                                if let Some(ref pdf_path) = tab.pdf_path {
                                    if let Ok(raw_page) = engine.extract_page_data(
                                        pdf_path,
                                        pno,
                                        view_state.hide_preprint_banners,
                                    ) {
                                        tab.raw_pages.insert(pno, raw_page);
                                    }
                                }
                            }
                            if let Some(raw_page) = tab.raw_pages.get(&pno) {
                                if let Some((text, rects)) =
                                    select_text_between(raw_page, sel.start_norm, sel.end_norm)
                                {
                                    sel.text = text;
                                    sel.rects = rects;
                                }
                            }
                            ctx.set_cursor_icon(CursorIcon::Text);
                        }
                    }
                } else if page_resp.drag_stopped_by(egui::PointerButton::Primary) {
                    let final_pos = page_resp
                        .interact_pointer_pos()
                        .or_else(|| ctx.input(|i| i.pointer.latest_pos()));
                    if let Some(sel) = tab.active_selection.as_mut() {
                        if sel.is_dragging && sel.page == pno {
                            sel.is_dragging = false;
                            if let Some(ppos) = final_pos {
                                let nx = ((ppos.x - page_rect.left()) / page_rect.width())
                                    .clamp(0.0, 1.0);
                                let ny = ((ppos.y - page_rect.top()) / page_rect.height())
                                    .clamp(0.0, 1.0);
                                sel.end_norm = [nx, ny];
                                if let Some(raw_page) = tab.raw_pages.get(&pno) {
                                    if let Some((text, rects)) =
                                        select_text_between(raw_page, sel.start_norm, sel.end_norm)
                                    {
                                        sel.text = text;
                                        sel.rects = rects;
                                    }
                                }
                            }
                            let trimmed_len = sel.text.trim().chars().count();
                            let single_char_near = trimmed_len > 1
                                || sel.rects.first().is_some_and(|r| {
                                    pt_in_norm_rect(sel.start_norm[0], sel.start_norm[1], *r, 0.025)
                                        || pt_in_norm_rect(
                                            sel.end_norm[0],
                                            sel.end_norm[1],
                                            *r,
                                            0.025,
                                        )
                                });
                            if trimmed_len >= 1 && single_char_near && !sel.rects.is_empty() {
                                let anchor_rect = norm_to_screen_rect(sel.rects[0], page_rect);
                                let pop_pos = Pos2::new(
                                    (anchor_rect.center().x - 110.0).clamp(
                                        viewport_rect.left() + 12.0,
                                        (viewport_rect.right() - 250.0)
                                            .max(viewport_rect.left() + 12.0),
                                    ),
                                    (anchor_rect.top() - 42.0).max(viewport_rect.top() + 8.0),
                                );
                                new_selection_finish =
                                    Some((pno, sel.text.clone(), sel.rects.clone(), pop_pos));
                            } else {
                                tab.active_selection = None;
                            }
                        }
                    }
                }

                // Hover hit-testing & tool-aware cursor icons (only when not dragging)
                if page_resp.hovered()
                    && !any_btn_down
                    && !pin_marker_hovered
                    && !chip_hovered
                {
                    if let Some(ppos) = pointer_hover_pos {
                        let nx = ((ppos.x - page_rect.left()) / page_rect.width()).clamp(0.0, 1.0);
                        let ny = ((ppos.y - page_rect.top()) / page_rect.height()).clamp(0.0, 1.0);

                        if is_primary && !tab.hover_pointer_inside_card && !hovered_ann_is_badge {
                            // Priority 1: Figure Mentions
                            if hit_hover_this_frame.is_none() && view_state.overlays.mentions {
                                if let Some(mentions) = page_mentions {
                                    'm_outer: for m in mentions {
                                        for r in &m.rects {
                                            if pt_in_norm_rect(nx, ny, *r, 0.002) {
                                                let target_fig = m.resolved_figure_id.as_deref().and_then(
                                                    |fid| {
                                                        m.resolved_paper_id
                                                            .as_deref()
                                                            .and_then(|pid| {
                                                                all_figure_map
                                                                    .get(&format!("{pid}:{fid}"))
                                                                    .copied()
                                                            })
                                                            .or_else(|| {
                                                                all_figure_map.get(fid).copied()
                                                            })
                                                    },
                                                );
                                                let mut matched_panels = Vec::new();
                                                if let Some(tf) = target_fig {
                                                    for pl in &m.panel_labels {
                                                        if let Some(hit) = tf
                                                            .panels
                                                            .iter()
                                                            .find(|p| p.norm_label == *pl)
                                                        {
                                                            if !matched_panels
                                                                .iter()
                                                                .any(|x: &PanelData| x.id == hit.id)
                                                            {
                                                                matched_panels.push(hit.clone());
                                                            }
                                                        }
                                                    }
                                                    if matched_panels.is_empty()
                                                        && tf.panels.len() == 1
                                                    {
                                                        matched_panels.push(tf.panels[0].clone());
                                                    }
                                                }
                                                let ex_rects: Vec<Rect> =
                                                    if !m.excerpt_rects.is_empty() {
                                                        m.excerpt_rects
                                                            .iter()
                                                            .map(|er| {
                                                                norm_to_screen_rect(*er, page_rect)
                                                            })
                                                            .collect()
                                                    } else {
                                                        m.rects
                                                            .iter()
                                                            .map(|mr| {
                                                                norm_to_screen_rect(*mr, page_rect)
                                                            })
                                                            .collect()
                                                    };
                                                hit_hover_this_frame =
                                                    Some(HoverTarget::Mention {
                                                        mention: (*m).clone(),
                                                        figure: target_fig.cloned(),
                                                        panels: matched_panels,
                                                        anchor_pos: ppos,
                                                        anchor_rect: norm_to_screen_rect(
                                                            *r, page_rect,
                                                        ),
                                                        excerpt_rects: ex_rects,
                                                        page_rect,
                                                    });
                                                break 'm_outer;
                                            }
                                        }
                                    }
                                }
                            }

                            // Priority 2a: Narrow superscript Citations checked AHEAD of Acronyms
                            // so e.g. `RNA12` never lets the acronym's right edge steal superscript `12`!
                            if hit_hover_this_frame.is_none() && view_state.overlays.citations {
                                if let Some(cites) = page_cites {
                                    'c_super_outer: for cm in cites {
                                        for r in &cm.rects {
                                            let (hit, is_narrow) =
                                                citation_rect_hit(nx, ny, *r, page_rect);
                                            if is_narrow && hit {
                                                let entries: Vec<CitationEntry> = cm
                                                    .citation_ids
                                                    .iter()
                                                    .filter_map(|id| {
                                                        citation_by_id
                                                            .get(id.as_str())
                                                            .map(|e| (*e).clone())
                                                    })
                                                    .collect();
                                                if !entries.is_empty() {
                                                    hit_hover_this_frame =
                                                        Some(HoverTarget::Citation {
                                                            citation_mention: (*cm).clone(),
                                                            entries,
                                                            anchor_pos: ppos,
                                                            anchor_rect: citation_screen_rect(
                                                                *r, page_rect,
                                                            ),
                                                            page_rect,
                                                        });
                                                    break 'c_super_outer;
                                                }
                                            }
                                        }
                                    }
                                }
                            }

                            // Priority 2b: Acronyms
                            if hit_hover_this_frame.is_none() && view_state.overlays.acronyms {
                                if let Some(acrs) = page_acronyms {
                                    for (acr, bbox) in acrs {
                                        if pt_in_norm_rect(nx, ny, *bbox, 0.002) {
                                            hit_hover_this_frame = Some(HoverTarget::Acronym {
                                                acronym: (*acr).clone(),
                                                anchor_pos: ppos,
                                                anchor_rect: norm_to_screen_rect(*bbox, page_rect),
                                                page_rect,
                                            });
                                            break;
                                        }
                                    }
                                }
                            }

                            // Priority 3: Standard Citations
                            if hit_hover_this_frame.is_none() && view_state.overlays.citations {
                                if let Some(cites) = page_cites {
                                    'c_outer: for cm in cites {
                                        for r in &cm.rects {
                                            let (hit, _) =
                                                citation_rect_hit(nx, ny, *r, page_rect);
                                            if hit {
                                                let entries: Vec<CitationEntry> = cm
                                                    .citation_ids
                                                    .iter()
                                                    .filter_map(|id| {
                                                        citation_by_id
                                                            .get(id.as_str())
                                                            .map(|e| (*e).clone())
                                                    })
                                                    .collect();
                                                if !entries.is_empty() {
                                                    hit_hover_this_frame =
                                                        Some(HoverTarget::Citation {
                                                            citation_mention: (*cm).clone(),
                                                            entries,
                                                            anchor_pos: ppos,
                                                            anchor_rect: citation_screen_rect(
                                                                *r, page_rect,
                                                            ),
                                                            page_rect,
                                                        });
                                                    break 'c_outer;
                                                }
                                            }
                                        }
                                    }
                                }
                            }

                            // Priority 4: Figure Panels (smallest-area panel wins!)
                            if hit_hover_this_frame.is_none() && view_state.overlays.panels {
                                if let Some(figs) = page_figs {
                                    let mut best: Option<(&FigureData, &PanelData, f32)> = None;
                                    for fig in figs {
                                        for panel in &fig.panels {
                                            if pt_in_norm_rect(nx, ny, panel.bbox, 0.0) {
                                                let area = (panel.bbox[2] - panel.bbox[0])
                                                    * (panel.bbox[3] - panel.bbox[1]);
                                                if best.is_none_or(|(_, _, a)| area < a) {
                                                    best = Some((fig, panel, area));
                                                }
                                            }
                                        }
                                    }
                                    if let Some((fig, panel, _)) = best {
                                        let p_mentions: Vec<FigureMention> = panel
                                            .mention_ids
                                            .iter()
                                            .filter_map(|id| {
                                                mention_by_id.get(id.as_str()).map(|m| (*m).clone())
                                            })
                                            .collect();
                                        hit_hover_this_frame = Some(HoverTarget::Panel {
                                            figure: fig.clone(),
                                            panel: panel.clone(),
                                            mentions: p_mentions,
                                            anchor_pos: ppos,
                                            anchor_rect: norm_to_screen_rect(
                                                panel.bbox, page_rect,
                                            ),
                                            page_rect,
                                        });
                                    }
                                }
                            }
                        }

                        // Deterministic cursor icon for current Reader tool mode over the PDF page
                        let raw_page_opt = tab.raw_pages.get(&pno);
                        let over_text =
                            raw_page_opt.is_some_and(|rp| is_over_page_text(rp, nx, ny));
                        let over_pdf_link = raw_page_opt.is_some_and(|rp| {
                            rp.links
                                .iter()
                                .any(|(_, lrect)| pt_in_norm_rect(nx, ny, *lrect, 0.002))
                        });

                        let cursor = match view_state.tool_mode {
                            ReaderToolMode::Highlight => CursorIcon::Text,
                            ReaderToolMode::Comment | ReaderToolMode::PinNote => {
                                if over_text {
                                    CursorIcon::Text
                                } else {
                                    CursorIcon::Crosshair
                                }
                            }
                            ReaderToolMode::Read => {
                                if hit_hover_this_frame.is_some() || over_pdf_link {
                                    CursorIcon::PointingHand
                                } else if over_text {
                                    CursorIcon::Text
                                } else {
                                    CursorIcon::Default
                                }
                            }
                        };
                        ctx.set_cursor_icon(cursor);
                    }
                }

                // Click handling (non-drag click)
                if page_resp.clicked() {
                    if let Some(ppos) = page_resp.interact_pointer_pos() {
                        let nx = ((ppos.x - page_rect.left()) / page_rect.width()).clamp(0.01, 0.99);
                        let ny = ((ppos.y - page_rect.top()) / page_rect.height()).clamp(0.01, 0.99);
                        clear_popovers = true;

                        // 1. Click existing highlight (or text-anchored comment when Hints is ON) -> open popover
                        let mut handled = false;
                        if let Some(anns) = page_anns {
                            for ann in anns.iter().rev().filter(|a| {
                                a.ann_type == "highlight"
                                    || (view_state.show_hints && is_text_anchored_note(a))
                            }) {
                                if ann.rects.iter().any(|r| pt_in_norm_rect(nx, ny, *r, 0.002)) {
                                    open_ann_req = Some((ann.clone(), ppos));
                                    handled = true;
                                    break;
                                }
                            }
                        }

                        // 2. Unified Comment mode -> click anywhere on the paper to place a comment
                        if !handled
                            && matches!(
                                view_state.tool_mode,
                                ReaderToolMode::Comment | ReaderToolMode::PinNote
                            )
                        {
                            drop_pin_req = Some((pno, nx, ny, ppos));
                            handled = true;
                        }

                        // 3. Click Figure Mention -> pin figure/panel to Inspector
                        if !handled && view_state.overlays.mentions && is_primary {
                            if let Some(mentions) = page_mentions {
                                'click_m: for m in mentions {
                                    if m.rects.iter().any(|r| pt_in_norm_rect(nx, ny, *r, 0.002)) {
                                        let target_fig = m.resolved_figure_id.as_deref().and_then(
                                            |fid| {
                                                m.resolved_paper_id
                                                    .as_deref()
                                                    .and_then(|pid| {
                                                        all_figure_map
                                                            .get(&format!("{pid}:{fid}"))
                                                            .copied()
                                                    })
                                                    .or_else(|| all_figure_map.get(fid).copied())
                                            },
                                        );
                                        if let Some(tf) = target_fig {
                                            let first_pl = m
                                                .panel_labels
                                                .iter()
                                                .find(|pl| {
                                                    tf.panels.iter().any(|p| p.norm_label == **pl)
                                                })
                                                .cloned();
                                            pin_figure_req = Some((tf.clone(), first_pl));
                                            handled = true;
                                            break 'click_m;
                                        }
                                    }
                                }
                            }
                        }

                        // 4. Click Figure Panel -> pin panel excerpts to Inspector
                        if !handled && view_state.overlays.panels && is_primary {
                            if let Some(figs) = page_figs {
                                let mut best: Option<(&FigureData, &PanelData, f32)> = None;
                                for fig in figs {
                                    for panel in &fig.panels {
                                        if pt_in_norm_rect(nx, ny, panel.bbox, 0.0) {
                                            let area = (panel.bbox[2] - panel.bbox[0])
                                                * (panel.bbox[3] - panel.bbox[1]);
                                            if best.is_none_or(|(_, _, a)| area < a) {
                                                best = Some((fig, panel, area));
                                            }
                                        }
                                    }
                                }
                                if let Some((fig, panel, _)) = best {
                                    let p_mentions: Vec<FigureMention> = panel
                                        .mention_ids
                                        .iter()
                                        .filter_map(|id| {
                                            mention_by_id.get(id.as_str()).map(|m| (*m).clone())
                                        })
                                        .collect();
                                    pin_panel_req = Some((fig.clone(), panel.clone(), p_mentions));
                                    handled = true;
                                }
                            }
                        }

                        // 5. Click PDF embedded hyperlink
                        if !handled {
                            if let Some(raw_page) = tab.raw_pages.get(&pno) {
                                for (url, lrect) in &raw_page.links {
                                    if pt_in_norm_rect(nx, ny, *lrect, 0.002) {
                                        actions.push(ReaderAction::OpenUrl(url.clone()));
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    });

    // Drop borrowed overlay maps and restore `tab.analysis` without cloning!
    drop(figures_by_page);
    drop(mentions_by_page);
    drop(acronyms_by_page);
    drop(cites_by_page);
    drop(all_figure_map);
    drop(mention_by_id);
    drop(citation_by_id);
    tab.analysis = analysis_opt;

    // Update live scroll offsets & track current visible page + reading position auto-save
    tab.scroll_x = if needs_h_scroll {
        scroll_out.state.offset.x
    } else {
        0.0
    };
    tab.scroll_y = scroll_out.state.offset.y;

    let vp_mid_y = tab.scroll_y + scroll_out.inner_rect.height() * 0.30;
    let mut best_page = tab.current_page;
    let mut best_dist = f32::INFINITY;
    let mut top_anchor: Option<(usize, f32)> = None;
    for &(pno, y_top, _, h) in &layout {
        let dist = (y_top - vp_mid_y).abs();
        if dist < best_dist {
            best_dist = dist;
            best_page = pno;
        }
        if top_anchor.is_none() && y_top + h > tab.scroll_y + 8.0 {
            let frac = ((tab.scroll_y - y_top) / h.max(1.0)).clamp(0.0, 0.99);
            top_anchor = Some((pno, frac));
        }
    }
    if best_page != tab.current_page {
        tab.current_page = best_page;
    }

    // Debounced reading position persistence (~450ms after scrolling settles)
    if let Some((apage, afrac)) = top_anchor {
        let changed = tab.last_saved_reading_pos.is_none_or(|(lp, lf)| {
            lp != apage || (lf - afrac).abs() > 0.015
        });
        if changed {
            match tab.reading_pos_dirty_at {
                None => tab.reading_pos_dirty_at = Some(now),
                Some(t0) if now - t0 >= 0.45 => {
                    tab.reading_pos_dirty_at = None;
                    tab.last_saved_reading_pos = Some((apage, afrac));
                    actions.push(ReaderAction::SaveReadingPos(
                        tab.paper_id.clone(),
                        ReadingPosition {
                            page: apage,
                            frac: afrac,
                            updated_at: chrono::Utc::now().timestamp_millis(),
                        },
                    ));
                }
                _ => {
                    ctx.request_repaint_after(Duration::from_millis(120));
                }
            }
        }
    }

    // Paint crisp translucent 26px autoscroll indicator overlay when active
    if let Some(anchor) = tab.middle_scroll.autoscroll_anchor {
        if viewport_rect.contains(anchor) {
            let ind_painter = ui.painter().with_clip_rect(viewport_rect);
            paint_autoscroll_indicator(&ind_painter, anchor, pointer_latest, dark);
        }
    }

    // Floating bottom-center PDF viewport HUD (Page jump + Zoom Out / % / Zoom In / Fit Width)
    if is_primary
        && page_count > 0
        && viewport_rect.width() > 300.0
        && view_state.panel_editor.is_none()
    {
        let hud_y = (viewport_rect.bottom() - 44.0).max(viewport_rect.top() + 12.0);
        let hud_w = 248.0;
        let hud_x = (viewport_rect.center().x - hud_w * 0.5)
            .clamp(viewport_rect.left() + 8.0, (viewport_rect.right() - hud_w - 8.0).max(viewport_rect.left() + 8.0));
        let cur_scale_pct = (tab.target_scale * 100.0).round() as i32;
        let mut hud_zoom_factor: Option<f32> = None;
        let mut hud_fit_width = false;
        let mut hud_jump_page: Option<usize> = None;

        Area::new(Id::new(("pdf_viewport_hud", pane_id)))
            .order(Order::Foreground)
            .fixed_pos(Pos2::new(hud_x, hud_y))
            .movable(false)
            .show(&ctx, |ui| {
                Frame::new()
                    .fill(if dark {
                        Color32::from_rgba_unmultiplied(17, 24, 39, 236)
                    } else {
                        Color32::from_rgba_unmultiplied(255, 255, 255, 240)
                    })
                    .stroke(Stroke::new(1.0, pal.border_strong))
                    .corner_radius(CornerRadius::same(16))
                    .inner_margin(Margin::symmetric(10, 3))
                    .shadow(Shadow {
                        offset: [0, 4],
                        blur: 14,
                        spread: 0,
                        color: Color32::from_black_alpha(if dark { 80 } else { 28 }),
                    })
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            let te = ui.add(
                                TextEdit::singleline(&mut tab.page_jump_input)
                                    .desired_width(32.0)
                                    .horizontal_align(Align::Center),
                            );
                            if te.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                                if let Ok(p) = tab.page_jump_input.trim().parse::<usize>() {
                                    hud_jump_page = Some(p.clamp(1, page_count));
                                } else {
                                    tab.page_jump_input = tab.current_page.to_string();
                                }
                            } else if !te.has_focus() {
                                tab.page_jump_input = tab.current_page.to_string();
                            }
                            ui.label(
                                RichText::new(format!("/ {page_count}"))
                                    .size(11.5)
                                    .color(pal.text_muted),
                            );

                            paint_toolbar_divider(ui, pal.border_strong);

                            if icons::icon_only_button(
                                ui,
                                Icon::ZoomOut,
                                Vec2::splat(24.0),
                                false,
                                "Zoom out",
                            )
                            .clicked()
                            {
                                hud_zoom_factor = Some(1.0 / 1.15);
                            }
                            ui.label(
                                RichText::new(format!("{cur_scale_pct}%"))
                                    .size(11.5)
                                    .color(pal.text_secondary),
                            );
                            if icons::icon_only_button(
                                ui,
                                Icon::ZoomIn,
                                Vec2::splat(24.0),
                                false,
                                "Zoom in",
                            )
                            .clicked()
                            {
                                hud_zoom_factor = Some(1.15);
                            }
                            if icons::icon_only_button(
                                ui,
                                Icon::Maximize,
                                Vec2::splat(24.0),
                                false,
                                "Fit page width",
                            )
                            .clicked()
                            {
                                hud_fit_width = true;
                            }
                        });
                    });
            });

        if let Some(p) = hud_jump_page {
            tab.jump_to_page(p, None, None, now);
        }
        if let Some(factor) = hud_zoom_factor {
            let next = (tab.target_scale * factor).clamp(MIN_ZOOM_SCALE, MAX_ZOOM_SCALE);
            let cur_sx = tab.pending_scroll_x.unwrap_or(tab.scroll_x);
            let cur_sy = tab.pending_scroll_y.unwrap_or(tab.scroll_y);
            tab.zoom_anchor = capture_zoom_anchor(
                tab,
                tab.visual_scale,
                cur_sx,
                cur_sy,
                avail_inner_w * 0.5,
                viewport_rect.height() * 0.5,
                avail_inner_w,
            );
            tab.target_scale = next;
            tab.zoom_settle_at = Some(now + ZOOM_SETTLE_DELAY_SECS);
            ctx.request_repaint();
        }
        if hud_fit_width && viewport_rect.width() > 160.0 {
            refit_tab_to_viewport(tab, viewport_rect.width(), engine, textures);
        }
    }

    // Preemptive +/-2 adjacent page prefetch scheduling at `RenderPriority::Prefetch`!
    if let (Some(pdf_path), Some(&first_vis), Some(&last_vis)) = (
        tab.pdf_path.as_ref(),
        visible_pages.first(),
        visible_pages.last(),
    ) {
        let lo = first_vis.saturating_sub(2).max(1);
        let hi = (last_vis + 2).min(page_count);
        for pno in lo..=hi {
            if visible_pages.contains(&pno) {
                continue;
            }
            let (bw, bh) = tab.page_size_pt(pno);
            let (w_px, h_px) = compute_page_render_px(bw, bh, render_scale, dpr);
            textures.request_page(
                engine,
                tab.render_generation,
                RenderPriority::Prefetch,
                RenderKey {
                    path: pdf_path.clone(),
                    page: pno,
                    width_px: w_px,
                    height_px: h_px,
                    hide_banners: view_state.hide_preprint_banners,
                    dark_invert: view_state.dark_pdf,
                },
            );
        }
    }

    // Reconcile hover target transitions cleanly (with debounce & lock protection)
    if is_primary {
        if hovered_comment_badge_any && !tab.hover_locked {
            tab.hover_pending = None;
        }
        if let Some(hit) = hit_hover_this_frame {
            let hit_key = hit.key();
            let already_showing = tab.hover_target.as_ref().map(|h| h.key()).as_deref()
                == Some(hit_key.as_str());
            if already_showing {
                tab.hover_close_at = None;
            } else if !tab.hover_locked {
                let already_pending = tab
                    .hover_pending
                    .as_ref()
                    .map(|(h, _)| h.key())
                    .as_deref()
                    == Some(hit_key.as_str());
                if !already_pending {
                    let delay = if hit.is_acronym() {
                        if tab.hover_target.as_ref().is_some_and(|t| !t.is_acronym()) {
                            0.26
                        } else {
                            0.11
                        }
                    } else {
                        0.18
                    };
                    tab.hover_pending = Some((hit, now + delay));
                    ctx.request_repaint_after(Duration::from_millis(40));
                }
            }
        } else if !tab.hover_pointer_inside_card && !tab.hover_locked {
            tab.hover_pending = None;
            if tab.hover_target.is_some() && tab.hover_close_at.is_none() {
                let delay = if tab.hover_target.as_ref().is_some_and(|t| t.is_acronym()) {
                    0.08
                } else {
                    0.48
                };
                tab.hover_close_at = Some(now + delay);
                ctx.request_repaint_after(Duration::from_millis(50));
            }
        }
    }

    // Apply click/selection outcomes
    if clear_popovers {
        tab.active_selection = None;
        tab.selection_popover_pos = None;
        tab.show_selection_colors = false;
        tab.editing_note_popover = None;
    }
    if let Some((fig, pl)) = pin_figure_req {
        view_state.show_metadata_drawer = false;
        view_state.show_notes_drawer = false;
        tab.pinned = Some(PinnedItem::Figure {
            figure: fig,
            selected_panel: pl,
        });
        tab.hover_target = None;
        tab.hover_pending = None;
    }
    if let Some((fig, pnl, mentions)) = pin_panel_req {
        view_state.show_metadata_drawer = false;
        view_state.show_notes_drawer = false;
        tab.pinned = Some(PinnedItem::PanelExcerpts {
            figure: fig,
            panel: pnl,
            mentions,
        });
        tab.hover_target = None;
        tab.hover_pending = None;
    }
    if let Some((pno, nx, ny, pos)) = drop_pin_req {
        tab.editing_note_popover = Some(NoteComposerState {
            existing_id: None,
            ann_type: "note".to_string(),
            page: pno,
            rects: vec![[nx, ny, nx, ny]],
            selected_text: String::new(),
            comment: String::new(),
            color: view_state.highlight_color.clone(),
            anchor_pos: Pos2::new(pos.x, pos.y + 12.0),
            copied_until: None,
            needs_focus: true,
        });
    }
    if let Some((ann, pos)) = open_ann_req {
        tab.editing_note_popover = Some(NoteComposerState {
            existing_id: Some(ann.id.clone()),
            ann_type: ann.ann_type.clone(),
            page: ann.page,
            rects: ann.rects.clone(),
            selected_text: ann.selected_text.clone(),
            comment: ann.comment.clone(),
            color: ann.color.clone(),
            anchor_pos: Pos2::new(pos.x, pos.y + 14.0),
            copied_until: None,
            needs_focus: true,
        });
    }
    if let Some((pno, text, rects, pop_pos)) = new_selection_finish {
        match view_state.tool_mode {
            ReaderToolMode::Highlight => {
                actions.push(ReaderAction::CreateAnnotation {
                    paper_id: tab.paper_id.clone(),
                    req: AnnotationCreate {
                        ann_type: "highlight".to_string(),
                        page: pno,
                        color: view_state.highlight_color.clone(),
                        rects,
                        selected_text: text,
                        comment: String::new(),
                        figure_id: None,
                        panel_label: None,
                    },
                });
                tab.active_selection = None;
            }
            ReaderToolMode::Comment | ReaderToolMode::PinNote => {
                tab.editing_note_popover = Some(NoteComposerState {
                    existing_id: None,
                    ann_type: "note".to_string(),
                    page: pno,
                    rects,
                    selected_text: text,
                    comment: String::new(),
                    color: view_state.highlight_color.clone(),
                    anchor_pos: pop_pos,
                    copied_until: None,
                    needs_focus: true,
                });
                tab.active_selection = None;
            }
            ReaderToolMode::Read => {
                tab.selection_popover_pos = Some(pop_pos);
            }
        }
    }

    // =============================================================================================
    // FLOATING COMMENT PREVIEW CARD (NON-INTERACTIVE TOOLTIP ON HOVER)
    // =============================================================================================
    if tab.editing_note_popover.is_none() && view_state.panel_editor.is_none() {
        if let Some((ref ann, anchor_rect)) = hovered_comment_preview {
            show_comment_preview_card(&ctx, pane_id, ann, anchor_rect, dark);
        }
    }

    // =============================================================================================
    // FLOATING TEXT-SELECTION TOOLBAR (READ MODE)
    // =============================================================================================
    if let (Some(sel), Some(pop_pos)) = (tab.active_selection.clone(), tab.selection_popover_pos) {
        if !sel.is_dragging && !sel.text.is_empty() {
            Area::new(Id::new(("selection_toolbar", pane_id)))
                .order(Order::Foreground)
                .fixed_pos(pop_pos)
                .movable(false)
                .constrain(true)
                .show(&ctx, |ui| {
                    Frame::new()
                        .fill(pal.bg_surface)
                        .stroke(Stroke::new(1.0, pal.border_strong))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::symmetric(8, 5))
                        .shadow(Shadow {
                            offset: [0, 4],
                            blur: 14,
                            spread: 0,
                            color: Color32::from_black_alpha(52),
                        })
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 5.0;
                                // Quick Highlight swatches right in the bar
                                for cid in HIGHLIGHT_COLOR_IDS {
                                    let col = highlight_color32(cid, 255);
                                    let (dr, dresp) =
                                        ui.allocate_exact_size(Vec2::splat(16.0), Sense::click());
                                    ui.painter().circle_filled(dr.center(), 6.5, col);
                                    if view_state.highlight_color == cid {
                                        ui.painter().circle_stroke(
                                            dr.center(),
                                            7.2,
                                            Stroke::new(1.4, pal.text_primary),
                                        );
                                    }
                                    if dresp.hovered() {
                                        ctx.set_cursor_icon(CursorIcon::PointingHand);
                                    }
                                    let tip = highlight_labels
                                        .get(cid)
                                        .map(String::as_str)
                                        .unwrap_or(cid);
                                    if dresp.on_hover_text(format!("Highlight ({tip})")).clicked() {
                                        view_state.highlight_color = cid.to_string();
                                        actions.push(ReaderAction::CreateAnnotation {
                                            paper_id: tab.paper_id.clone(),
                                            req: AnnotationCreate {
                                                ann_type: "highlight".to_string(),
                                                page: sel.page,
                                                color: cid.to_string(),
                                                rects: sel.rects.clone(),
                                                selected_text: sel.text.clone(),
                                                comment: String::new(),
                                                figure_id: None,
                                                panel_label: None,
                                            },
                                        });
                                        tab.active_selection = None;
                                        tab.selection_popover_pos = None;
                                    }
                                }

                                ui.separator();

                                if icons::icon_button_styled(
                                    ui,
                                    Icon::MessageSquare,
                                    "Comment",
                                    24.0,
                                    12.0,
                                    Color32::TRANSPARENT,
                                    pal.text_primary,
                                    Stroke::NONE,
                                    true,
                                )
                                .on_hover_text("Attach comment to this text without highlighting")
                                .clicked()
                                {
                                    tab.editing_note_popover = Some(NoteComposerState {
                                        existing_id: None,
                                        ann_type: "note".to_string(),
                                        page: sel.page,
                                        rects: sel.rects.clone(),
                                        selected_text: sel.text.clone(),
                                        comment: String::new(),
                                        color: view_state.highlight_color.clone(),
                                        anchor_pos: Pos2::new(pop_pos.x, pop_pos.y + 42.0),
                                        copied_until: None,
                                        needs_focus: true,
                                    });
                                    tab.active_selection = None;
                                    tab.selection_popover_pos = None;
                                }

                                if icons::icon_button_styled(
                                    ui,
                                    Icon::Copy,
                                    "Copy",
                                    24.0,
                                    12.0,
                                    Color32::TRANSPARENT,
                                    pal.text_primary,
                                    Stroke::NONE,
                                    true,
                                )
                                .on_hover_text("Copy selected text")
                                .clicked()
                                {
                                    ctx.copy_text(sel.text.clone());
                                    actions.push(ReaderAction::CopyText(sel.text.clone()));
                                    tab.active_selection = None;
                                    tab.selection_popover_pos = None;
                                }
                            });
                        });
                });
        }
    }

    // =============================================================================================
    // FLOATING NOTE / HIGHLIGHT COMPOSER & EDITOR POPOVER
    // =============================================================================================
    if let Some(mut comp) = tab.editing_note_popover.take() {
        let mut keep_open = true;
        Area::new(Id::new(("note_composer_popover", pane_id)))
            .order(Order::Foreground)
            .fixed_pos(comp.anchor_pos)
            .movable(false)
            .constrain(true)
            .show(&ctx, |ui| {
                Frame::new()
                    .fill(pal.bg_surface)
                    .stroke(Stroke::new(1.0, pal.border_strong))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::same(10))
                    .shadow(Shadow {
                        offset: [0, 6],
                        blur: 18,
                        spread: 0,
                        color: Color32::from_black_alpha(if dark { 105 } else { 42 }),
                    })
                    .show(ui, |ui| {
                        ui.set_width(300.0);
                        ui.horizontal(|ui| {
                            let hdr = match comp.existing_id {
                                Some(_) if comp.ann_type == "highlight" => {
                                    format!("Highlight · p. {}", comp.page)
                                }
                                Some(_) if !comp.selected_text.is_empty() => {
                                    format!("Text Comment · p. {}", comp.page)
                                }
                                Some(_) => format!("Comment · p. {}", comp.page),
                                None if !comp.selected_text.is_empty() => {
                                    format!("Comment on text · p. {}", comp.page)
                                }
                                None => format!("New Comment · p. {}", comp.page),
                            };
                            ui.label(RichText::new(hdr).strong().size(12.0));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if icons::close_x_button(ui, 22.0, "Close").clicked() {
                                    keep_open = false;
                                }
                                if let Some(ref eid) = comp.existing_id {
                                    if icons::icon_button_styled(
                                        ui,
                                        Icon::Trash,
                                        "Delete",
                                        22.0,
                                        11.5,
                                        Color32::TRANSPARENT,
                                        pal.danger,
                                        Stroke::NONE,
                                        true,
                                    )
                                    .clicked()
                                    {
                                        actions.push(ReaderAction::DeleteAnnotation {
                                            paper_id: tab.paper_id.clone(),
                                            id: eid.clone(),
                                        });
                                        keep_open = false;
                                    }
                                }
                                if !comp.selected_text.trim().is_empty() {
                                    let copied = comp.copied_until.is_some_and(|t| now < t);
                                    if icons::icon_button_styled(
                                        ui,
                                        if copied { Icon::Check } else { Icon::Copy },
                                        if copied { "Copied" } else { "Copy" },
                                        22.0,
                                        11.5,
                                        Color32::TRANSPARENT,
                                        if copied { pal.panel } else { pal.text_secondary },
                                        Stroke::NONE,
                                        true,
                                    )
                                    .clicked()
                                    {
                                        ctx.copy_text(comp.selected_text.clone());
                                        actions.push(ReaderAction::CopyText(
                                            comp.selected_text.clone(),
                                        ));
                                        comp.copied_until = Some(now + 1.5);
                                    }
                                }
                            });
                        });

                        if !comp.selected_text.trim().is_empty() {
                            ui.add_space(4.0);
                            let quote: String = comp.selected_text.chars().take(190).collect();
                            Frame::new()
                                .fill(pal.bg_subtle)
                                .corner_radius(CornerRadius::same(4))
                                .inner_margin(Margin::symmetric(6, 4))
                                .show(ui, |ui| {
                                    ui.label(
                                        RichText::new(format!("\"{quote}\""))
                                            .italics()
                                            .size(11.5)
                                            .color(pal.text_secondary),
                                    );
                                });
                        }

                        ui.add_space(5.0);
                        let te_id = ui.make_persistent_id(("note_composer_te", pane_id));
                        let te_had_focus = ctx.memory(|m| m.focused() == Some(te_id));
                        let submit_key = te_had_focus
                            && ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Enter));
                        let esc_key = te_had_focus
                            && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
                        if esc_key {
                            keep_open = false;
                        }
                        let te = ui.add(
                            TextEdit::multiline(&mut comp.comment)
                                .id(te_id)
                                .desired_rows(3)
                                .desired_width(f32::INFINITY)
                                .hint_text("Write comment... (Ctrl+Enter to save)"),
                        );
                        if comp.needs_focus {
                            te.request_focus();
                            comp.needs_focus = false;
                            ctx.request_repaint();
                        }

                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            for cid in HIGHLIGHT_COLOR_IDS {
                                let col = highlight_color32(cid, 255);
                                let (dr, dresp) =
                                    ui.allocate_exact_size(Vec2::splat(15.0), Sense::click());
                                ui.painter().circle_filled(dr.center(), 5.5, col);
                                if comp.color == cid {
                                    ui.painter().circle_stroke(
                                        dr.center(),
                                        6.3,
                                        Stroke::new(1.5, pal.text_primary),
                                    );
                                }
                                if dresp.clicked() {
                                    comp.color = cid.to_string();
                                    if let Some(ref eid) = comp.existing_id {
                                        actions.push(ReaderAction::UpdateAnnotation {
                                            paper_id: tab.paper_id.clone(),
                                            id: eid.clone(),
                                            req: AnnotationUpdate {
                                                color: Some(cid.to_string()),
                                                comment: None,
                                                rects: None,
                                            },
                                        });
                                    }
                                }
                            }

                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let can_save = comp.existing_id.is_some()
                                    || !comp.comment.trim().is_empty();
                                let save_btn = ui
                                    .add_enabled(
                                        can_save,
                                        egui::Button::new(
                                            RichText::new("Save")
                                                .size(11.5)
                                                .color(Color32::WHITE),
                                        )
                                        .fill(pal.accent),
                                    )
                                    .clicked();
                                if (save_btn || submit_key) && can_save {
                                    if let Some(ref eid) = comp.existing_id {
                                        actions.push(ReaderAction::UpdateAnnotation {
                                            paper_id: tab.paper_id.clone(),
                                            id: eid.clone(),
                                            req: AnnotationUpdate {
                                                color: Some(comp.color.clone()),
                                                comment: Some(comp.comment.trim().to_string()),
                                                rects: None,
                                            },
                                        });
                                    } else {
                                        actions.push(ReaderAction::CreateAnnotation {
                                            paper_id: tab.paper_id.clone(),
                                            req: AnnotationCreate {
                                                ann_type: comp.ann_type.clone(),
                                                page: comp.page,
                                                color: comp.color.clone(),
                                                rects: comp.rects.clone(),
                                                selected_text: comp.selected_text.clone(),
                                                comment: comp.comment.trim().to_string(),
                                                figure_id: None,
                                                panel_label: None,
                                            },
                                        });
                                    }
                                    keep_open = false;
                                }
                                if ui.small_button("Cancel").clicked() {
                                    keep_open = false;
                                }
                            });
                        });
                    });
            });
        if keep_open {
            tab.editing_note_popover = Some(comp);
        }
    }

    open_editor_fig
}

fn paint_autoscroll_indicator(
    painter: &egui::Painter,
    anchor: Pos2,
    pointer_pos: Option<Pos2>,
    dark: bool,
) {
    let pal = palette(dark);
    let offset = pointer_pos.map(|p| p - anchor).unwrap_or(Vec2::ZERO);
    let active = offset.y.abs() > 10.0;
    let fill = if dark {
        Color32::from_rgba_unmultiplied(15, 23, 42, 212)
    } else {
        Color32::from_rgba_unmultiplied(255, 255, 255, 232)
    };
    let border_col = if active { pal.accent } else { pal.border_strong };
    painter.circle(anchor, 13.0, fill, Stroke::new(1.25, border_col));
    painter.circle_filled(anchor, 2.3, pal.text_primary);

    let up_col = if active && offset.y < -10.0 {
        pal.accent
    } else {
        pal.text_secondary
    };
    let dn_col = if active && offset.y > 10.0 {
        pal.accent
    } else {
        pal.text_secondary
    };

    // Vertical-only Up chevron
    painter.line_segment(
        [Pos2::new(anchor.x - 3.5, anchor.y - 5.5), Pos2::new(anchor.x, anchor.y - 9.0)],
        Stroke::new(1.4, up_col),
    );
    painter.line_segment(
        [Pos2::new(anchor.x, anchor.y - 9.0), Pos2::new(anchor.x + 3.5, anchor.y - 5.5)],
        Stroke::new(1.4, up_col),
    );
    // Vertical-only Down chevron
    painter.line_segment(
        [Pos2::new(anchor.x - 3.5, anchor.y + 5.5), Pos2::new(anchor.x, anchor.y + 9.0)],
        Stroke::new(1.4, dn_col),
    );
    painter.line_segment(
        [Pos2::new(anchor.x, anchor.y + 9.0), Pos2::new(anchor.x + 3.5, anchor.y + 5.5)],
        Stroke::new(1.4, dn_col),
    );
}

fn scroll_to_search_match(tab: &mut ReaderTabState, m: &PdfSearchMatch, viewport_h: f32) {
    let (layout, _, _) = tab.compute_page_layout(tab.target_scale);
    if let Some(&(_, y_top, _, h)) = layout.iter().find(|(p, _, _, _)| *p == m.page) {
        let desired = (y_top + m.rect[1] * h - viewport_h * 0.32).max(0.0);
        tab.pending_scroll_y = Some(desired);
        tab.current_page = m.page;
        tab.page_jump_input = m.page.to_string();
    }
}

fn step_search_match(tab: &mut ReaderTabState, delta: isize, viewport_h: f32) {
    if tab.search_matches.is_empty() {
        return;
    }
    let len = tab.search_matches.len() as isize;
    tab.search_cursor = ((tab.search_cursor as isize + delta).rem_euclid(len)) as usize;
    if let Some(hit) = tab.search_matches.get(tab.search_cursor).cloned() {
        scroll_to_search_match(tab, &hit, viewport_h);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_render_dims_caps_total_pixels_within_budget() {
        let (w, h) = clamp_render_dims(4000, 5000);
        assert!((w as u64) * (h as u64) <= MAX_CANVAS_PIXELS as u64);
        assert!(w > 1000 && h > 1000);

        let (sw, sh) = clamp_render_dims(800, 1100);
        assert_eq!((sw, sh), (800, 1100));
    }

    #[test]
    fn texture_cache_enforces_lru_bounds_and_fallback_lookup() {
        let ctx = egui::Context::default();
        let mut cache = TextureCache::new();
        assert_eq!(cache.page_count(), 0);
        assert_eq!(cache.crop_count(), 0);

        // Ingest 24 distinct page bitmaps; page LRU must stay bounded at MAX_PAGE_TEXTURES (18)
        let mut bitmaps = Vec::new();
        for p in 1..=24 {
            bitmaps.push(RenderedBitmap {
                job_id: p as u64,
                generation: 1,
                key: RenderKey {
                    path: PathBuf::from("paper.pdf"),
                    page: p,
                    width_px: 4,
                    height_px: 4,
                    hide_banners: false,
                    dark_invert: false,
                },
                crop_norm: None,
                width: 4,
                height: 4,
                rgba: vec![255u8; 4 * 4 * 4],
            });
        }
        let uploaded = cache.ingest_rendered(&ctx, bitmaps);
        assert_eq!(uploaded, 24);
        assert_eq!(cache.page_count(), MAX_PAGE_TEXTURES);
        assert!(cache
            .get_page_fallback(Path::new("paper.pdf"), 24, false)
            .is_some());
    }

    #[test]
    fn tab_state_page_layout_and_jump_return_stack() {
        let mut tab = ReaderTabState::new("p1".to_string(), None);
        tab.page_sizes = vec![
            PageSize {
                page: 1,
                width: 600.0,
                height: 800.0,
            },
            PageSize {
                page: 2,
                width: 600.0,
                height: 800.0,
            },
            PageSize {
                page: 3,
                width: 600.0,
                height: 800.0,
            },
        ];
        let (layout, max_w, total_h) = tab.compute_page_layout(1.0);
        assert_eq!(layout.len(), 3);
        assert_eq!(max_w, 600.0);
        assert!(total_h > 2400.0);

        tab.jump_to_page(3, Some("Fig. 2"), None, 10.0);
        assert_eq!(tab.current_page, 3);
        assert_eq!(tab.return_stack.len(), 1);
        assert_eq!(tab.return_stack[0].0, 1);

        tab.jump_back(12.0);
        assert_eq!(tab.current_page, 1);
        assert!(tab.return_stack.is_empty());
    }

    #[test]
    fn citation_min_rect_and_narrow_superscript_hit_test() {
        let page_rect = Rect::from_min_size(Pos2::new(100.0, 50.0), Vec2::new(600.0, 800.0));
        // Tiny superscript digit `1` (~2.4px x 4.8px raw)
        let tiny = [0.500, 0.200, 0.504, 0.206];
        let sr = citation_screen_rect(tiny, page_rect);
        assert!(sr.width() >= 8.0);
        assert!(sr.height() >= 10.0);

        // Hit-test with expanded screen-pixel padding catches nearby hover and flags narrow
        let (hit, is_narrow) = citation_rect_hit(0.508, 0.203, tiny, page_rect);
        assert!(hit);
        assert!(is_narrow);

        // Wide author-year citation is not flagged as narrow superscript
        let wide = [0.20, 0.30, 0.35, 0.32];
        let (hit_w, is_narrow_w) = citation_rect_hit(0.25, 0.31, wide, page_rect);
        assert!(hit_w);
        assert!(!is_narrow_w);
    }

    #[test]
    fn comment_badge_placement_distinguishes_text_anchored_and_point() {
        let page_rect = Rect::from_min_size(Pos2::ZERO, Vec2::new(1000.0, 1000.0));
        let anchored_ann = AnnotationItem {
            id: "a1".into(),
            paper_id: "p1".into(),
            ann_type: "note".into(),
            page: 1,
            color: "yellow".into(),
            rects: vec![[0.1, 0.2, 0.4, 0.22], [0.1, 0.23, 0.35, 0.25]],
            selected_text: "selected phrase".into(),
            comment: "my note".into(),
            ..Default::default()
        };
        let (pos, anchored) = comment_badge_center(&anchored_ann, page_rect);
        assert!(anchored);
        assert!((pos.x - 358.0).abs() < 0.1);
        assert!((pos.y - 240.0).abs() < 0.1);

        let point_ann = AnnotationItem {
            id: "a2".into(),
            paper_id: "p1".into(),
            ann_type: "note".into(),
            page: 1,
            color: "blue".into(),
            rects: vec![[0.6, 0.7, 0.6, 0.7]],
            selected_text: String::new(),
            comment: "point comment".into(),
            ..Default::default()
        };
        let (ppos, is_anch) = comment_badge_center(&point_ann, page_rect);
        assert!(!is_anch);
        assert!((ppos.x - 600.0).abs() < 0.1);
        assert!((ppos.y - 700.0).abs() < 0.1);
    }

    #[test]
    fn crop_cache_key_distinguishes_dark_invert_and_caches_separately() {
        let light_k = CropCacheKey::from_parts(
            PathBuf::from("paper.pdf"),
            3,
            [0.1, 0.2, 0.5, 0.6],
            400,
            300,
            true,
            false,
        );
        let dark_k = CropCacheKey::from_parts(
            PathBuf::from("paper.pdf"),
            3,
            [0.1, 0.2, 0.5, 0.6],
            400,
            300,
            true,
            true,
        );
        assert_ne!(light_k, dark_k);

        let ctx = egui::Context::default();
        let mut cache = TextureCache::new();
        let make_crop = |job_id: u64, dark_invert: bool| RenderedBitmap {
            job_id,
            generation: 1,
            key: RenderKey {
                path: PathBuf::from("paper.pdf"),
                page: 3,
                width_px: 4,
                height_px: 4,
                hide_banners: true,
                dark_invert,
            },
            crop_norm: Some([0.1, 0.2, 0.5, 0.6]),
            width: 4,
            height: 4,
            rgba: vec![200u8; 4 * 4 * 4],
        };
        let uploaded = cache.ingest_rendered(&ctx, vec![make_crop(1, false), make_crop(2, true)]);
        assert_eq!(uploaded, 2);
        assert_eq!(cache.crop_count(), 2);
    }

    #[test]
    fn live_viewport_width_resize_updates_zoom_proportionally_and_preserves_anchor() {
        let mut tab = ReaderTabState::new("p1".to_string(), None);
        tab.page_sizes = vec![
            PageSize {
                page: 1,
                width: 600.0,
                height: 800.0,
            },
            PageSize {
                page: 2,
                width: 600.0,
                height: 800.0,
            },
        ];
        tab.auto_fit_done = true;
        tab.scale = 1.5;
        tab.target_scale = 1.5;
        tab.last_fitted_viewport_w = 1056.0; // eff_w = 1000.0
        tab.scroll_y = 600.0;

        // Shrinking viewport while dragging side inspector divider updates target_scale immediately
        let changed = apply_live_viewport_width_resize(&mut tab, 806.0, 12.5); // eff_w = 750.0 (0.75x)
        assert!(changed);
        assert!((tab.target_scale - 1.125).abs() < 1e-4);
        // Settled `scale` stays at old DPI until debounce expires so GPU texture scales smoothly
        assert!((tab.scale - 1.5).abs() < 1e-4);
        assert!(tab.zoom_settle_at.is_some());
        assert!((tab.last_fitted_viewport_w - 806.0).abs() < 1e-4);
        assert!(tab.pending_scroll_y.is_some());

        // Tiny sub-pixel jitter does not trigger redundant resize work
        assert!(!apply_live_viewport_width_resize(&mut tab, 806.4, 12.6));
    }

    #[test]
    fn middle_mouse_autoscroll_is_strictly_vertical_only() {
        let anchor = Pos2::new(500.0, 400.0);

        // Large sideways displacement with vertical inside deadzone produces zero scroll
        let dead = compute_middle_autoscroll_delta(anchor, Pos2::new(820.0, 406.0), 0.016);
        assert_eq!(dead, Vec2::ZERO);

        // Diagonal downward-right movement scrolls strictly downward (`x == 0.0`)
        let down = compute_middle_autoscroll_delta(anchor, Pos2::new(760.0, 520.0), 0.016);
        assert_eq!(down.x, 0.0);
        assert!(down.y > 0.0);

        // Diagonal upward-left movement scrolls strictly upward (`x == 0.0`)
        let up = compute_middle_autoscroll_delta(anchor, Pos2::new(220.0, 260.0), 0.016);
        assert_eq!(up.x, 0.0);
        assert!(up.y < 0.0);
    }

    #[test]
    fn text_comment_underline_visibility_respects_hover_edit_and_hints() {
        // Passive unhovered comment with Hints OFF -> hidden
        assert!(!should_show_text_comment_underline(false, false, false));
        // Hovered comment with Hints OFF -> visible
        assert!(should_show_text_comment_underline(true, false, false));
        // Actively edited comment with Hints OFF -> visible
        assert!(should_show_text_comment_underline(false, true, false));
        // Unhovered comment with Hints ON -> visible
        assert!(should_show_text_comment_underline(false, false, true));
    }

    #[test]
    fn zoom_anchor_pins_exact_pdf_point_across_pages_and_horizontal_overflow() {
        let mut tab = ReaderTabState::new("p1".to_string(), None);
        tab.page_sizes = (0..12)
            .map(|idx| PageSize {
                page: idx + 1,
                width: 600.0,
                height: 800.0,
            })
            .collect();

        let avail_inner_w = 1000.0;
        let viewport_h = 800.0;
        // Start centered (page_w = 600 < 1000 -> page_x = 200) on page 8
        let s0 = 1.0_f32;
        let (lay0, _, _) = tab.compute_page_layout(s0);
        let p8_y0 = lay0[7].1;
        let scroll_y0 = p8_y0 + 100.0;
        let rel_x = 440.0; // 240px into page 8 (frac_x = 0.40)
        let rel_y = 220.0; // 320px into page 8 (frac_y = 0.40)

        let anchor = capture_zoom_anchor(&tab, s0, 0.0, scroll_y0, rel_x, rel_y, avail_inner_w)
            .expect("anchor captured");
        assert_eq!(anchor.page, 8);
        assert!((anchor.frac_x - 0.40).abs() < 1e-4);
        assert!((anchor.frac_y - 0.40).abs() < 1e-4);

        // Zoom in past horizontal overflow (s1 = 2.5 -> page_w = 1500 > 1000, needs_h_scroll = true)
        let s1 = 2.5_f32;
        let (sx1, sy1) = scroll_for_zoom_anchor(&tab, anchor, s1, avail_inner_w, viewport_h)
            .expect("scroll computed");
        let (lay1, max_w1, _) = tab.compute_page_layout(s1);
        let canvas_w1 = (max_w1 + 32.0).max(avail_inner_w);
        let (_, p8_y1, p8_w1, p8_h1) = lay1[7];
        let page_x1 = ((canvas_w1 - p8_w1) * 0.5).max(8.0);
        let screen_x = page_x1 + anchor.frac_x * p8_w1 - sx1;
        let screen_y = p8_y1 + anchor.frac_y * p8_h1 - sy1;
        assert!(
            (screen_x - rel_x).abs() < 1e-2,
            "horizontal point jumped: screen_x={screen_x:.2} vs rel_x={rel_x:.2}"
        );
        assert!(
            (screen_y - rel_y).abs() < 1e-2,
            "vertical point drifted across 7 inter-page gaps: screen_y={screen_y:.2} vs rel_y={rel_y:.2}"
        );
    }

    #[test]
    fn paper_transparent_ink_keeps_text_sharp_above_highlights() {
        // Light PDF: [white paper, black text, colored pastel blue plot pixel]
        let light_rgba: Vec<u8> = vec![
            255, 255, 255, 255, // paper
            0, 0, 0, 255, // crisp black ink
            120, 180, 240, 255, // pastel blue figure pixel
        ];
        let light_img = TextureCache::rgba_to_paper_transparent_image(3, 1, &light_rgba, false);

        // 1. White paper becomes fully transparent so yellow highlight underneath is 100% pure
        assert_eq!(light_img.pixels[0].a(), 0);
        // 2. Black ink stays 100% opaque pure black (0, 0, 0, 255) on top of any highlight!
        assert_eq!(light_img.pixels[1].to_array(), [0, 0, 0, 255]);
        // 3. Pastel blue pixel composites over white paper bit-for-bit identically: pre + (255 - a) == orig
        let [pr, pg, pb, pa] = light_img.pixels[2].to_array();
        let inv = 255 - pa;
        assert_eq!([pr + inv, pg + inv, pb + inv], [120, 180, 240]);

        // Dark PDF: [dark slate paper (18,24,38), crisp light text (236,240,246)]
        let dark_rgba: Vec<u8> = vec![
            18, 24, 38, 255, // dark paper
            236, 240, 246, 255, // crisp dark-mode text
        ];
        let dark_img = TextureCache::rgba_to_paper_transparent_image(2, 1, &dark_rgba, true);
        assert_eq!(dark_img.pixels[0].a(), 0);
        assert!(dark_img.pixels[1].a() >= 240, "dark-mode ink must stay opaque above highlights");
    }

    #[test]
    fn pinch_zoom_over_hover_card_does_not_zoom_underlying_pdf() {
        let ctx = egui::Context::default();
        let viewport = Rect::from_min_size(Pos2::ZERO, Vec2::new(1200.0, 800.0));
        let card_pos = Pos2::new(360.0, 220.0);
        let card_size = Vec2::new(340.0, 260.0);
        let mut pane_layer = egui::LayerId::background();
        let mut card_rect = Rect::from_min_size(card_pos, card_size);

        // Run two layout frames (sizing pass + settled interactive pass, matching egui Area lifecycle)
        for _ in 0..2 {
            let mut frame = egui::RawInput {
                screen_rect: Some(viewport),
                ..Default::default()
            };
            frame
                .events
                .push(egui::Event::PointerMoved(Pos2::new(500.0, 340.0)));
            let mut out = ctx.run_ui(frame, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    pane_layer = ui.layer_id();
                    ui.allocate_exact_size(ui.available_size(), Sense::hover());
                });
                let area = egui::Area::new(Id::new("litreader_hover_card"))
                    .order(egui::Order::Foreground)
                    .fixed_pos(card_pos)
                    .default_size(card_size)
                    .show(ui.ctx(), |ui| {
                        ui.allocate_exact_size(card_size, Sense::click_and_drag());
                    });
                card_rect = area.response.rect;
            });
            out.textures_delta.clear();
        }

        // Frame 2: pointer inside the HoverCard while pinching -> underlying PDF must NOT receive zoom
        let mut pinch_inside = egui::RawInput {
            screen_rect: Some(viewport),
            ..Default::default()
        };
        pinch_inside
            .events
            .push(egui::Event::PointerMoved(card_rect.center()));
        pinch_inside.events.push(egui::Event::Zoom(1.25));
        let mut inside_result = None;
        let mut out2 = ctx.run_ui(pinch_inside, |ui| {
            inside_result = pointer_in_unoccluded_pdf_viewport(
                ui.ctx(),
                pane_layer,
                viewport,
                false,
                Some(card_rect),
                false,
            );
            // Even without `active_hover_card_rect` (e.g. split pane or modal), layer occlusion blocks it
            assert!(
                pointer_in_unoccluded_pdf_viewport(
                    ui.ctx(),
                    pane_layer,
                    viewport,
                    false,
                    None,
                    false,
                )
                .is_none(),
                "egui foreground layer must occlude PDF zoom underneath"
            );
        });
        out2.textures_delta.clear();
        assert!(
            inside_result.is_none(),
            "pointer inside HoverCard must not pass pinch-zoom to underlying PDF"
        );

        // Frame 3: pointer on uncovered PDF area outside HoverCard -> PDF zoom is allowed
        let uncovered_pt = Pos2::new(120.0, 120.0);
        let mut pinch_outside = egui::RawInput {
            screen_rect: Some(viewport),
            ..Default::default()
        };
        pinch_outside
            .events
            .push(egui::Event::PointerMoved(uncovered_pt));
        pinch_outside.events.push(egui::Event::Zoom(1.25));
        let mut outside_result = None;
        let mut out3 = ctx.run_ui(pinch_outside, |ui| {
            outside_result = pointer_in_unoccluded_pdf_viewport(
                ui.ctx(),
                pane_layer,
                viewport,
                false,
                Some(card_rect),
                false,
            );
        });
        out3.textures_delta.clear();
        assert_eq!(outside_result, Some(uncovered_pt));
    }
}
