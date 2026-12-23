//! Collapsible right-hand Figure Inspector Panel & GPU Zoomable/Pannable Figure Widget.
//!
//! Ported with full parity from `InspectorPanel.tsx`, `ZoomableFigureImage.tsx`, and `figureView.ts`.

use std::collections::{HashMap, HashSet};

use egui::{
    Align, Align2, Color32, ComboBox, CornerRadius, CursorIcon, FontFamily, FontId, Frame, Id,
    Layout, Margin, Panel, Pos2, Rect, RichText, ScrollArea, Sense, Stroke, StrokeKind, TextEdit,
    TextureHandle, Ui, Vec2, pos2, vec2,
};
use lit_core::models::{AnnotationCreate, AnnotationItem, FigureData, FigureMention, PanelData};

use crate::hover_card::render_highlighted_excerpt_job;
use crate::icons::{self, Icon};
use crate::reader_view::ReaderAction;
use crate::theme::{LitPalette, palette, pill_badge};

/// Callback for requesting/fetching a GPU crop texture:
/// `(source_paper_id, page_1based, norm_bbox [x0, y0, x1, y1], target_dpi) -> Option<TextureHandle>`.
pub type CropFetcher<'a> =
    &'a mut dyn FnMut(&str, usize, [f32; 4], f32) -> Option<TextureHandle>;

/// Item currently pinned in the collapsible right Inspector Panel.
#[derive(Debug, Clone)]
pub enum PinnedItem {
    Figure {
        figure: FigureData,
        selected_panel: Option<String>,
    },
    PanelExcerpts {
        figure: FigureData,
        panel: PanelData,
        #[allow(dead_code)]
        mentions: Vec<FigureMention>,
    },
}

impl PinnedItem {
    pub fn figure(&self) -> &FigureData {
        match self {
            Self::Figure { figure, .. } => figure,
            Self::PanelExcerpts { figure, .. } => figure,
        }
    }

    pub fn unique_key(&self) -> String {
        match self {
            Self::Figure {
                figure,
                selected_panel,
            } => format!(
                "fig::{}::{}::{}",
                figure.source_paper_id,
                figure.id,
                selected_panel.as_deref().unwrap_or("")
            ),
            Self::PanelExcerpts { figure, panel, .. } => format!(
                "panel::{}::{}::{}",
                figure.source_paper_id, figure.id, panel.id
            ),
        }
    }
}

/// Computed crop geometry for displaying a full figure, single panel, or combined panel union.
#[derive(Debug, Clone)]
pub struct FigureCropView {
    pub bbox: [f32; 4],
    /// Optional sub-panel bboxes (in page normalized coords) to highlight while dimming the rest.
    pub highlights: Option<Vec<[f32; 4]>>,
    pub aspect: f32,
    pub width_pt: f32,
    pub height_pt: f32,
}

impl FigureCropView {
    /// Compute crisp target DPI for rendering this crop at `display_width_px`, quantized to 25 DPI
    /// steps for efficient GPU texture cache reuse.
    pub fn target_dpi(&self, display_width_px: f32) -> f32 {
        let inches = (self.width_pt / 72.0).max(0.2);
        let raw = (display_width_px * 2.2) / inches;
        let quantized = (raw / 25.0).round() * 25.0;
        quantized.clamp(150.0, 425.0)
    }
}

#[inline]
pub fn bbox_area(b: [f32; 4]) -> f32 {
    (b[2] - b[0]).max(0.0) * (b[3] - b[1]).max(0.0)
}

pub fn union_bbox(boxes: &[[f32; 4]]) -> [f32; 4] {
    if boxes.is_empty() {
        return [0.0, 0.0, 1.0, 1.0];
    }
    let mut x0 = f32::INFINITY;
    let mut y0 = f32::INFINITY;
    let mut x1 = f32::NEG_INFINITY;
    let mut y1 = f32::NEG_INFINITY;
    for b in boxes {
        x0 = x0.min(b[0]);
        y0 = y0.min(b[1]);
        x1 = x1.max(b[2]);
        y1 = y1.max(b[3]);
    }
    [
        x0.clamp(0.0, 1.0),
        y0.clamp(0.0, 1.0),
        x1.clamp(0.0, 1.0),
        y1.clamp(0.0, 1.0),
    ]
}

/// Port of `figureView.ts::figureView`:
/// - `full_mode == true` or no real panels: whole figure bbox, with selected panels highlighted.
/// - 1 real panel: that panel's bbox.
/// - 2+ real panels: union bbox; if union contains >15% extra area, highlight referenced panels.
pub fn compute_figure_view(
    fig: &FigureData,
    panels: &[PanelData],
    full_mode: bool,
) -> FigureCropView {
    let real: Vec<&PanelData> = panels.iter().filter(|p| p.norm_label != "full").collect();
    let (bbox, highlights) = if full_mode || real.is_empty() {
        let hl = if real.is_empty() {
            None
        } else {
            Some(real.iter().map(|p| p.bbox).collect::<Vec<_>>())
        };
        (fig.bbox, hl)
    } else if real.len() == 1 {
        (real[0].bbox, None)
    } else {
        let boxes: Vec<[f32; 4]> = real.iter().map(|p| p.bbox).collect();
        let u = union_bbox(&boxes);
        let covered: f32 = boxes.iter().map(|b| bbox_area(*b)).sum();
        let hl = if bbox_area(u) > covered * 1.15 {
            Some(boxes)
        } else {
            None
        };
        (u, hl)
    };

    let pw = if fig.page_width > 1.0 {
        fig.page_width
    } else {
        612.0
    };
    let ph = if fig.page_height > 1.0 {
        fig.page_height
    } else {
        792.0
    };
    let width_pt = ((bbox[2] - bbox[0]) * pw).max(10.0);
    let height_pt = ((bbox[3] - bbox[1]) * ph).max(10.0);
    let aspect = (width_pt / height_pt.max(1e-6)).clamp(0.15, 8.0);

    FigureCropView {
        bbox,
        highlights,
        aspect,
        width_pt,
        height_pt,
    }
}

/// Largest `(w, h)` with the given aspect ratio that fits inside `max_w x max_h`.
pub fn fit_to_box(aspect: f32, max_w: f32, max_h: f32) -> Vec2 {
    let aspect = aspect.max(0.1);
    let mut w = max_w.max(60.0);
    let mut h = w / aspect;
    if h > max_h.max(50.0) {
        h = max_h.max(50.0);
        w = h * aspect;
    }
    Vec2::new(w.round(), h.round())
}

/// Port of `figureView.ts::sizeToPhysical`: sizes a figure/panel popup proportionally to its
/// physical dimensions in the PDF while honoring user scale and viewport limits.
pub fn size_to_physical(
    view: &FigureCropView,
    pdf_scale: f32,
    user_scale: f32,
    max_w: f32,
    max_h: f32,
) -> Vec2 {
    let eff_pdf_scale = pdf_scale.clamp(1.05, 1.65);
    let mut w = view.width_pt * eff_pdf_scale * 0.88;
    let mut h = view.height_pt * eff_pdf_scale * 0.88;

    let longest = w.max(h).max(1.0);
    if longest < 220.0 {
        let boost = (220.0 / longest).min(1.35);
        w *= boost;
        h *= boost;
    }

    w *= user_scale;
    h *= user_scale;

    if w > max_w || h > max_h {
        return fit_to_box(view.aspect, max_w, max_h);
    }
    Vec2::new(w.round().max(90.0), h.round().max(70.0))
}

/// Interactive zoom & pan state for a GPU figure/panel stage.
#[derive(Debug, Clone)]
pub struct ZoomableFigureState {
    pub zoom: f32,
    pub pan: Vec2,
    pub source_key: String,
}

impl Default for ZoomableFigureState {
    fn default() -> Self {
        Self {
            zoom: 1.0,
            pan: Vec2::ZERO,
            source_key: String::new(),
        }
    }
}

impl ZoomableFigureState {
    pub fn reset(&mut self) {
        self.zoom = 1.0;
        self.pan = Vec2::ZERO;
    }

    pub fn sync_source(&mut self, key: &str) {
        if self.source_key != key {
            self.source_key = key.to_string();
            self.reset();
        }
    }
}

/// Render a high-DPI GPU figure/panel image with smooth cursor-anchored mouse wheel zoom
/// (`1.0x..=6.0x`), click-and-drag pan, double-click/pill reset, and optional sub-panel
/// highlight framing.
///
/// Returns `true` if the user is actively dragging/interacting inside the image stage (used by
/// `HoverCard` to lock the card open during panning).
#[allow(clippy::too_many_arguments)]
pub fn show_zoomable_figure(
    ui: &mut Ui,
    id: Id,
    stage_size: Vec2,
    texture: Option<&TextureHandle>,
    crop_bbox: [f32; 4],
    highlights: Option<&[[f32; 4]]>,
    state: &mut ZoomableFigureState,
    source_key: &str,
    dark_pdf: bool,
) -> bool {
    state.sync_source(source_key);

    let dark = ui.visuals().dark_mode;
    let pal = palette(dark);

    let (stage_rect, response) = ui.allocate_exact_size(stage_size, Sense::click_and_drag());
    let painter = ui.painter_at(stage_rect);

    // Match the active PDF page backdrop (dark slate #121826 in Dark PDF mode, crisp paper white otherwise)
    let stage_bg = if dark_pdf {
        Color32::from_rgb(18, 24, 38)
    } else if dark {
        Color32::from_rgb(0x16, 0x1e, 0x2e)
    } else {
        Color32::WHITE
    };
    painter.rect(
        stage_rect,
        CornerRadius::same(6),
        stage_bg,
        Stroke::new(1.0, pal.border),
        StrokeKind::Inside,
    );

    // Handle cursor-anchored wheel/pinch zoom (1.0x..=6.0x) and consume scroll delta so parent doesn't scroll
    let hovered = response.hovered();
    let mut zoomed_this_frame = false;
    if hovered {
        let (scroll_y, pinch_delta, pointer_pos) = ui.ctx().input_mut(|i| {
            let sy = i.smooth_scroll_delta.y;
            let zd = i.zoom_delta();
            let pos = i.pointer.hover_pos();
            if sy.abs() > 0.01 || (zd - 1.0).abs() > 1e-4 {
                i.smooth_scroll_delta = Vec2::ZERO;
            }
            (sy, zd, pos)
        });

        let factor = if (pinch_delta - 1.0).abs() > 1e-4 {
            pinch_delta
        } else if scroll_y.abs() > 0.01 {
            (scroll_y * 0.0045).exp()
        } else {
            1.0
        };

        if (factor - 1.0).abs() > 1e-4 {
            zoomed_this_frame = true;
            let prev_zoom = state.zoom;
            let next_zoom = (prev_zoom * factor).clamp(1.0, 6.0);
            if next_zoom <= 1.005 {
                state.reset();
            } else {
                let ratio = next_zoom / prev_zoom.max(0.001);
                let center = stage_rect.center();
                let cursor_rel = pointer_pos.unwrap_or(center) - center;
                state.pan.x = cursor_rel.x - (cursor_rel.x - state.pan.x) * ratio;
                state.pan.y = cursor_rel.y - (cursor_rel.y - state.pan.y) * ratio;
                state.zoom = next_zoom;
            }
        }
    }

    // Double-click resets zoom & pan
    if response.double_clicked() {
        state.reset();
    }

    // Drag-to-pan when zoomed in
    let dragging = response.dragged() && state.zoom > 1.01;
    if dragging {
        state.pan += response.drag_delta();
        ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
    } else if hovered && state.zoom > 1.01 {
        ui.ctx().set_cursor_icon(CursorIcon::Grab);
    }

    // Clamp pan gently so the figure never gets lost off-screen
    if state.zoom > 1.01 {
        let max_pan_x = stage_rect.width() * (state.zoom - 0.5) * 0.65;
        let max_pan_y = stage_rect.height() * (state.zoom - 0.5) * 0.65;
        state.pan.x = state.pan.x.clamp(-max_pan_x, max_pan_x);
        state.pan.y = state.pan.y.clamp(-max_pan_y, max_pan_y);
    }

    if let Some(tex) = texture {
        let tex_size = tex.size_vec2();
        let inner = stage_rect.shrink(4.0);
        let tex_aspect = if tex_size.y > 0.0 {
            tex_size.x / tex_size.y
        } else {
            1.0
        };
        let base_fit = fit_to_box(tex_aspect, inner.width(), inner.height());
        let drawn_size = base_fit * state.zoom;
        let img_rect = Rect::from_center_size(inner.center() + state.pan, drawn_size);

        // Backdrop pad behind the bitmap matching Dark PDF slate (#121826) or crisp white paper
        let img_pad_bg = if dark_pdf {
            Color32::from_rgb(18, 24, 38)
        } else {
            Color32::WHITE
        };
        painter.rect_filled(img_rect, CornerRadius::same(2), img_pad_bg);
        painter.image(
            tex.id(),
            img_rect,
            Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(1.0, 1.0)),
            Color32::WHITE,
        );

        // Optional highlight boxes when showing full figure / multi-panel union with gaps
        if let Some(hl_boxes) = highlights {
            if !hl_boxes.is_empty() {
                let cw = (crop_bbox[2] - crop_bbox[0]).max(1e-4);
                let ch = (crop_bbox[3] - crop_bbox[1]).max(1e-4);
                let mut rel_rects: Vec<Rect> = Vec::with_capacity(hl_boxes.len());
                for hb in hl_boxes {
                    let rx0 = ((hb[0] - crop_bbox[0]) / cw).clamp(0.0, 1.0);
                    let ry0 = ((hb[1] - crop_bbox[1]) / ch).clamp(0.0, 1.0);
                    let rx1 = ((hb[2] - crop_bbox[0]) / cw).clamp(0.0, 1.0);
                    let ry1 = ((hb[3] - crop_bbox[1]) / ch).clamp(0.0, 1.0);
                    let r = Rect::from_min_max(
                        Pos2::new(
                            img_rect.left() + rx0 * img_rect.width(),
                            img_rect.top() + ry0 * img_rect.height(),
                        ),
                        Pos2::new(
                            img_rect.left() + rx1 * img_rect.width(),
                            img_rect.top() + ry1 * img_rect.height(),
                        ),
                    );
                    if r.width() > 2.0 && r.height() > 2.0 {
                        rel_rects.push(r);
                    }
                }
                // Subtle translucent dim around single-or-union highlight region + crisp indigo frame
                if rel_rects.len() == 1 {
                    let r = rel_rects[0];
                    let veil = if dark_pdf {
                        Color32::from_rgba_unmultiplied(6, 10, 20, 128)
                    } else {
                        Color32::from_rgba_unmultiplied(15, 23, 42, 72)
                    };
                    // Top, bottom, left, right bands outside r
                    painter.rect_filled(
                        Rect::from_min_max(img_rect.min, Pos2::new(img_rect.right(), r.top())),
                        CornerRadius::ZERO,
                        veil,
                    );
                    painter.rect_filled(
                        Rect::from_min_max(Pos2::new(img_rect.left(), r.bottom()), img_rect.max),
                        CornerRadius::ZERO,
                        veil,
                    );
                    painter.rect_filled(
                        Rect::from_min_max(
                            Pos2::new(img_rect.left(), r.top()),
                            Pos2::new(r.left(), r.bottom()),
                        ),
                        CornerRadius::ZERO,
                        veil,
                    );
                    painter.rect_filled(
                        Rect::from_min_max(
                            Pos2::new(r.right(), r.top()),
                            Pos2::new(img_rect.right(), r.bottom()),
                        ),
                        CornerRadius::ZERO,
                        veil,
                    );
                }
                for r in rel_rects {
                    painter.rect_stroke(
                        r,
                        CornerRadius::same(3),
                        Stroke::new(2.0, pal.accent),
                        StrokeKind::Outside,
                    );
                }
            }
        }
    } else {
        // Loading placeholder while PDFium renders crisp crop in background
        painter.text(
            stage_rect.center(),
            Align2::CENTER_CENTER,
            "Rendering figure...",
            FontId::new(12.0, FontFamily::Proportional),
            pal.text_muted,
        );
    }

    // Bottom-right overlay pill: zoom percentage + Reset button (or subtle scroll hint)
    if state.zoom > 1.02 {
        let pill_rect = Rect::from_min_size(
            Pos2::new(stage_rect.right() - 88.0, stage_rect.bottom() - 26.0),
            Vec2::new(82.0, 20.0),
        );
        let pill_resp = ui.interact(pill_rect, id.with("zoom_reset_pill"), Sense::click());
        let pill_bg = if pill_resp.hovered() {
            pal.accent
        } else {
            Color32::from_rgba_unmultiplied(15, 23, 42, 205)
        };
        painter.rect_filled(pill_rect, CornerRadius::same(10), pill_bg);
        painter.text(
            pill_rect.center(),
            Align2::CENTER_CENTER,
            format!("{}%  Reset", (state.zoom * 100.0).round() as i32),
            FontId::new(10.5, FontFamily::Proportional),
            Color32::WHITE,
        );
        if pill_resp.clicked() {
            state.reset();
        }
        if pill_resp.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
    } else if hovered {
        let hint_rect = Rect::from_min_size(
            Pos2::new(stage_rect.right() - 102.0, stage_rect.bottom() - 24.0),
            Vec2::new(96.0, 18.0),
        );
        painter.rect_filled(
            hint_rect,
            CornerRadius::same(9),
            Color32::from_rgba_unmultiplied(15, 23, 42, 165),
        );
        painter.text(
            hint_rect.center(),
            Align2::CENTER_CENTER,
            "Scroll to zoom",
            FontId::new(10.0, FontFamily::Proportional),
            Color32::from_rgb(0xe2, 0xe8, 0xf0),
        );
    }

    dragging || zoomed_this_frame || response.is_pointer_button_down_on()
}

/// Persistent UI state for the collapsible right-hand Figure Inspector Panel.
#[derive(Debug, Clone)]
pub struct InspectorPanelState {
    pub view_mode_full: bool,
    pub active_norms: Vec<String>,
    pub show_caption: bool,
    pub show_excerpts: bool,
    pub custom_stage_height: Option<f32>,
    pub zoom_state: ZoomableFigureState,
    pub tile_zoom_states: HashMap<String, ZoomableFigureState>,
    pub composing_note: bool,
    pub note_draft: String,
    pub last_pinned_key: String,
}

impl Default for InspectorPanelState {
    fn default() -> Self {
        Self {
            view_mode_full: false,
            active_norms: Vec::new(),
            show_caption: false,
            show_excerpts: true,
            custom_stage_height: None,
            zoom_state: ZoomableFigureState::default(),
            tile_zoom_states: HashMap::new(),
            composing_note: false,
            note_draft: String::new(),
            last_pinned_key: String::new(),
        }
    }
}

impl InspectorPanelState {
    fn sync_from_pinned(&mut self, pinned: &PinnedItem) {
        let key = pinned.unique_key();
        if self.last_pinned_key == key {
            return;
        }
        self.last_pinned_key = key;
        self.show_caption = false;
        self.show_excerpts = true;
        self.custom_stage_height = None;
        self.composing_note = false;
        self.note_draft.clear();
        self.zoom_state.reset();
        self.tile_zoom_states.clear();

        match pinned {
            PinnedItem::Figure {
                figure,
                selected_panel,
            } => {
                let existing: HashSet<&str> =
                    figure.panels.iter().map(|p| p.norm_label.as_str()).collect();
                if let Some(sp) = selected_panel.as_deref() {
                    if sp != "full" && existing.contains(sp) {
                        self.active_norms = vec![sp.to_string()];
                        self.view_mode_full = false;
                        return;
                    }
                }
                self.active_norms.clear();
                self.view_mode_full = true;
            }
            PinnedItem::PanelExcerpts { panel, .. } => {
                if panel.norm_label != "full" {
                    self.active_norms = vec![panel.norm_label.clone()];
                    self.view_mode_full = false;
                } else {
                    self.active_norms.clear();
                    self.view_mode_full = true;
                }
            }
        }
    }
}

/// Local navigation events produced by `show_inspector_panel`.
#[derive(Debug, Clone)]
pub enum InspectorEvent {
    Close,
    SelectFigure(FigureData),
    JumpToPage {
        page: usize,
        label: String,
        highlight_mention_id: Option<String>,
    },
    EditFigurePanels(FigureData),
}

/// Clean flat disclosure row using crisp vector `ChevronDown` / `ChevronRight` (no tofu glyphs).
fn disclosure_toggle_row(
    ui: &mut Ui,
    expanded: bool,
    label: &str,
    color: Color32,
    bold: bool,
) -> egui::Response {
    let font_id = FontId::new(if bold { 12.2 } else { 12.0 }, FontFamily::Proportional);
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), font_id, color);
    let icon_sz = 12.0;
    let gap = 4.0;
    let size = vec2((icon_sz + gap + galley.size().x + 4.0).ceil(), 20.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    if ui.is_rect_visible(rect) {
        let fg = if resp.hovered() {
            ui.visuals().widgets.hovered.fg_stroke.color
        } else {
            color
        };
        let icon = if expanded {
            Icon::ChevronDown
        } else {
            Icon::ChevronRight
        };
        let icon_rect = Rect::from_center_size(
            pos2(rect.left() + icon_sz * 0.5, rect.center().y),
            vec2(icon_sz, icon_sz),
        );
        icons::paint_icon(ui.painter(), icon_rect, icon, fg);
        let text_galley = if fg == color {
            galley
        } else {
            ui.painter().layout_no_wrap(
                label.to_string(),
                FontId::new(if bold { 12.2 } else { 12.0 }, FontFamily::Proportional),
                fg,
            )
        };
        ui.painter().galley(
            pos2(icon_rect.right() + gap, rect.center().y - text_galley.size().y * 0.5),
            text_galley,
            fg,
        );
    }
    resp
}

/// Compact rounded panel pill with optional vector warning triangle when flagged as suspect.
fn panel_selector_pill(
    ui: &mut Ui,
    label: &str,
    is_on: bool,
    is_suspect: bool,
    pal: LitPalette,
    dark: bool,
) -> egui::Response {
    let fill = if is_on {
        pal.accent
    } else if is_suspect {
        Color32::from_rgba_unmultiplied(
            pal.warning.r(),
            pal.warning.g(),
            pal.warning.b(),
            if dark { 42 } else { 32 },
        )
    } else {
        pal.bg_subtle
    };
    let fg = if is_on {
        Color32::WHITE
    } else if is_suspect {
        pal.warning
    } else {
        pal.text_secondary
    };
    let stroke = if is_suspect && !is_on {
        Stroke::new(1.0, pal.warning)
    } else if is_on {
        Stroke::NONE
    } else {
        Stroke::new(1.0, pal.border)
    };

    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), FontId::proportional(11.5), fg);
    let pad_x = 9.0;
    let icon_sz = if is_suspect { 11.0 } else { 0.0 };
    let icon_gap = if is_suspect { 4.0 } else { 0.0 };
    let w = (pad_x * 2.0 + galley.size().x + icon_gap + icon_sz).max(26.0).ceil();
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 22.0), Sense::click());
    if ui.is_rect_visible(rect) {
        let draw_fill = if resp.hovered() && !is_on {
            ui.visuals().widgets.hovered.bg_fill
        } else {
            fill
        };
        ui.painter()
            .rect(rect, CornerRadius::same(11), draw_fill, stroke, StrokeKind::Inside);
        let content_w = galley.size().x + icon_gap + icon_sz;
        let x0 = rect.center().x - content_w * 0.5;
        ui.painter().galley(
            pos2(x0, rect.center().y - galley.size().y * 0.5),
            galley,
            fg,
        );
        if is_suspect {
            let ir = Rect::from_center_size(
                pos2(rect.center().x + content_w * 0.5 - icon_sz * 0.5, rect.center().y),
                vec2(icon_sz, icon_sz),
            );
            icons::paint_icon(ui.painter(), ir, Icon::AlertTriangle, fg);
        }
    }
    resp
}

/// Show the collapsible, resizable right-hand Inspector Panel (25% default width, freely resizable).
#[allow(clippy::too_many_arguments)]
pub fn show_inspector_panel(
    ui: &mut Ui,
    active_paper_id: &str,
    pinned: &PinnedItem,
    all_figures: &[FigureData],
    all_mentions: &[FigureMention],
    annotations: &[AnnotationItem],
    dark_pdf: bool,
    width: &mut f32,
    state: &mut InspectorPanelState,
    crop_fetcher: CropFetcher<'_>,
    actions: &mut Vec<ReaderAction>,
) -> Vec<InspectorEvent> {
    state.sync_from_pinned(pinned);

    let mut events = Vec::new();
    let dark = ui.visuals().dark_mode;
    let pal = palette(dark);
    let fig = pinned.figure();

    let panel_frame = Frame::NONE
        .fill(pal.bg_surface)
        .inner_margin(Margin::symmetric(10, 8));

    let screen_w = ui.ctx().content_rect().width().max(960.0);
    let default_w = (screen_w * 0.25).clamp(260.0, 540.0);
    let min_w = 240.0;
    let max_w = (screen_w * 0.65).max(360.0);

    let panel_resp = Panel::right("reader_inspector_panel_v2")
        .resizable(true)
        .default_size(default_w)
        .min_size(min_w)
        .max_size(max_w)
        .frame(panel_frame)
        .show(ui, |outer_ui| {
            let avail = outer_ui.max_rect();
            let panel_width = avail.width().floor().max(180.0);
            let avail_h = avail.height().floor();
            {
                let mut child_ui = outer_ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(avail)
                        .layout(Layout::top_down(Align::Min)),
                );
                child_ui.set_clip_rect(avail.intersect(outer_ui.clip_rect()));
                child_ui.set_max_width(panel_width);
                let ui = &mut child_ui;
            let compact_header = panel_width < 295.0;

            // ---------- HEADER: Prev/Next, Truncated Figure ComboBox, Note, Edit, Close ----------
            ui.allocate_ui_with_layout(
                vec2(panel_width, 26.0),
                Layout::right_to_left(Align::Center),
                |ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;

                    if icons::close_x_button(ui, 24.0, "Close Inspector").clicked() {
                        events.push(InspectorEvent::Close);
                    }

                    if !fig.source_is_supplement {
                        let edit_icon = if fig.needs_ai_refine {
                            Icon::AlertTriangle
                        } else {
                            Icon::Edit
                        };
                        let edit_fill = if fig.needs_ai_refine {
                            Color32::from_rgba_unmultiplied(
                                pal.warning.r(),
                                pal.warning.g(),
                                pal.warning.b(),
                                if dark { 42 } else { 28 },
                            )
                        } else {
                            pal.bg_subtle
                        };
                        let edit_fg = if fig.needs_ai_refine {
                            pal.warning
                        } else {
                            pal.text_secondary
                        };
                        let edit_stroke = Stroke::new(
                            1.0,
                            if fig.needs_ai_refine {
                                pal.warning
                            } else {
                                pal.border
                            },
                        );
                        let edit_clicked = if compact_header {
                            icons::icon_only_colored(
                                ui,
                                edit_icon,
                                vec2(24.0, 24.0),
                                edit_fg,
                                edit_fill,
                                edit_stroke,
                                "Open interactive 8-handle Panel Editor",
                            )
                            .clicked()
                        } else {
                            icons::icon_button_styled(
                                ui,
                                edit_icon,
                                "Edit",
                                24.0,
                                12.0,
                                edit_fill,
                                edit_fg,
                                edit_stroke,
                                false,
                            )
                            .on_hover_text("Open interactive 8-handle Panel Editor")
                            .clicked()
                        };
                        if edit_clicked {
                            events.push(InspectorEvent::EditFigurePanels(fig.clone()));
                        }
                    }

                    let note_fill = if state.composing_note {
                        pal.accent_soft(dark)
                    } else {
                        pal.bg_subtle
                    };
                    let note_fg = if state.composing_note {
                        pal.accent
                    } else {
                        pal.text_secondary
                    };
                    let note_stroke = Stroke::new(
                        1.0,
                        if state.composing_note {
                            pal.accent
                        } else {
                            pal.border
                        },
                    );
                    let note_clicked = if compact_header {
                        icons::icon_only_colored(
                            ui,
                            Icon::MessageSquare,
                            vec2(24.0, 24.0),
                            note_fg,
                            note_fill,
                            note_stroke,
                            "Add a personal comment to this figure panel",
                        )
                        .clicked()
                    } else {
                        icons::icon_button_styled(
                            ui,
                            Icon::MessageSquare,
                            "Note",
                            24.0,
                            12.0,
                            note_fill,
                            note_fg,
                            note_stroke,
                            false,
                        )
                        .on_hover_text("Add a personal comment to this figure panel")
                        .clicked()
                    };
                    if note_clicked {
                        state.composing_note = !state.composing_note;
                    }

                    // Left navigation group strictly bounded to remaining width
                    let left_w = ui.available_width().max(64.0);
                    ui.allocate_ui_with_layout(
                        vec2(left_w, 24.0),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;

                            let cur_idx = all_figures.iter().position(|f| {
                                f.id == fig.id && f.source_paper_id == fig.source_paper_id
                            });
                            let can_step = all_figures.len() > 1 && cur_idx.is_some();

                            if can_step {
                                let idx = cur_idx.unwrap_or(0);
                                if icons::icon_only_colored(
                                    ui,
                                    Icon::ChevronLeft,
                                    vec2(22.0, 22.0),
                                    pal.text_secondary,
                                    pal.bg_subtle,
                                    Stroke::new(1.0, pal.border),
                                    "Previous figure",
                                )
                                .clicked()
                                {
                                    let prev = (idx + all_figures.len() - 1) % all_figures.len();
                                    events.push(InspectorEvent::SelectFigure(
                                        all_figures[prev].clone(),
                                    ));
                                }
                            }

                            let show_supp_badge = fig.source_is_supplement && left_w >= 175.0;
                            if all_figures.len() > 1 {
                                let reserve = if can_step { 52.0 } else { 0.0 }
                                    + if show_supp_badge { 46.0 } else { 0.0 };
                                let combo_w = (left_w - reserve).clamp(54.0, 200.0);
                                let selected_lbl = format!(
                                    "{}{}",
                                    fig.label,
                                    if fig.source_is_supplement {
                                        " (Supp)"
                                    } else {
                                        ""
                                    }
                                );
                                ComboBox::from_id_salt("inspector_figure_switcher")
                                    .selected_text(RichText::new(selected_lbl).strong().size(12.0))
                                    .width(combo_w)
                                    .truncate()
                                    .show_ui(ui, |ui| {
                                        for candidate in all_figures {
                                            let is_cur = candidate.id == fig.id
                                                && candidate.source_paper_id == fig.source_paper_id;
                                            let mut lbl = candidate.label.clone();
                                            if candidate.source_is_supplement {
                                                lbl.push_str(" (Supp)");
                                            }
                                            if candidate.needs_ai_refine
                                                && !candidate.source_is_supplement
                                            {
                                                lbl.push_str(" [!]");
                                            }
                                            if ui.selectable_label(is_cur, lbl).clicked() && !is_cur
                                            {
                                                events.push(InspectorEvent::SelectFigure(
                                                    candidate.clone(),
                                                ));
                                            }
                                        }
                                    });
                            } else {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&fig.label)
                                            .strong()
                                            .size(13.0)
                                            .color(pal.text_primary),
                                    )
                                    .truncate(),
                                );
                            }

                            if can_step {
                                let idx = cur_idx.unwrap_or(0);
                                if icons::icon_only_colored(
                                    ui,
                                    Icon::ChevronRight,
                                    vec2(22.0, 22.0),
                                    pal.text_secondary,
                                    pal.bg_subtle,
                                    Stroke::new(1.0, pal.border),
                                    "Next figure",
                                )
                                .clicked()
                                {
                                    let next = (idx + 1) % all_figures.len();
                                    events.push(InspectorEvent::SelectFigure(
                                        all_figures[next].clone(),
                                    ));
                                }
                            }

                            if show_supp_badge {
                                pill_badge(
                                    ui,
                                    "Supp",
                                    pal.supp,
                                    Color32::from_rgba_unmultiplied(
                                        pal.supp.r(),
                                        pal.supp.g(),
                                        pal.supp.b(),
                                        28,
                                    ),
                                );
                            }
                        },
                    );
                },
            );

            ui.add_space(4.0);

            // ---------- PANEL LETTER SELECTOR PILLS ----------
            let suspect_set: HashSet<String> = fig
                .suspect_panels
                .iter()
                .map(|s| s.trim().to_ascii_lowercase())
                .collect();

            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(4.0, 4.0);

                let full_selected = state.view_mode_full || state.active_norms.is_empty();
                if panel_selector_pill(ui, "Full", full_selected, false, pal, dark)
                    .on_hover_text("Show full figure (all panels)")
                    .clicked()
                {
                    state.active_norms.clear();
                    state.view_mode_full = true;
                }

                for panel in fig.panels.iter().filter(|p| p.norm_label != "full") {
                    let is_on =
                        !state.view_mode_full && state.active_norms.contains(&panel.norm_label);
                    let is_suspect = suspect_set.contains(&panel.norm_label.to_ascii_lowercase());
                    let resp =
                        panel_selector_pill(ui, &panel.label, is_on, is_suspect, pal, dark)
                            .on_hover_text(if is_suspect {
                                "Flagged panel bounds — click to toggle, double-click to solo"
                            } else {
                                "Click to toggle panel in/out of view · Double-click to solo"
                            });
                    if resp.double_clicked() {
                        state.active_norms = vec![panel.norm_label.clone()];
                        state.view_mode_full = false;
                    } else if resp.clicked() {
                        if state.view_mode_full {
                            state.active_norms = vec![panel.norm_label.clone()];
                            state.view_mode_full = false;
                        } else if let Some(pos) =
                            state.active_norms.iter().position(|n| n == &panel.norm_label)
                        {
                            state.active_norms.remove(pos);
                            if state.active_norms.is_empty() {
                                state.view_mode_full = true;
                            }
                        } else {
                            state.active_norms.push(panel.norm_label.clone());
                            state.view_mode_full = false;
                        }
                    }
                }

                if !fig.source_is_supplement {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if icons::icon_button_styled(
                            ui,
                            Icon::ArrowUpRight,
                            &format!("p. {}", fig.page),
                            22.0,
                            11.0,
                            pal.bg_subtle,
                            pal.text_secondary,
                            Stroke::new(1.0, pal.border),
                            false,
                        )
                        .on_hover_text(format!("Jump to {} on page {}", fig.label, fig.page))
                        .clicked()
                        {
                            events.push(InspectorEvent::JumpToPage {
                                page: fig.page,
                                label: fig.label.clone(),
                                highlight_mention_id: None,
                            });
                        }
                    });
                }
            });

            ui.add_space(6.0);

            // Compute active panels & linked mentions
            let active_panels: Vec<PanelData> = fig
                .panels
                .iter()
                .filter(|p| state.active_norms.contains(&p.norm_label))
                .cloned()
                .collect();
            let real_active_panels: Vec<PanelData> = active_panels
                .iter()
                .filter(|p| p.norm_label != "full")
                .cloned()
                .collect();

            let mention_by_id: HashMap<&str, &FigureMention> =
                all_mentions.iter().map(|m| (m.id.as_str(), m)).collect();
            let mut mention_ids: HashSet<&str> = HashSet::new();
            if active_panels.is_empty() {
                for id in &fig.mention_ids {
                    mention_ids.insert(id.as_str());
                }
            } else {
                for p in &active_panels {
                    for id in &p.mention_ids {
                        mention_ids.insert(id.as_str());
                    }
                }
            }
            let mut panel_mentions: Vec<&FigureMention> = mention_ids
                .into_iter()
                .filter_map(|id| mention_by_id.get(id).copied())
                .collect();
            panel_mentions.sort_by(|a, b| {
                let ay = a.rects.first().map(|r| r[1]).unwrap_or(0.0);
                let by = b.rects.first().map(|r| r[1]).unwrap_or(0.0);
                a.page
                    .cmp(&b.page)
                    .then_with(|| ay.partial_cmp(&by).unwrap_or(std::cmp::Ordering::Equal))
            });

            // Non-contiguous multi-panel collage check (matches InspectorPanel.tsx)
            let use_tiled_multi = if !state.view_mode_full && real_active_panels.len() >= 2 {
                let boxes: Vec<[f32; 4]> = real_active_panels.iter().map(|p| p.bbox).collect();
                let u = union_bbox(&boxes);
                let covered: f32 = boxes.iter().map(|b| bbox_area(*b)).sum();
                bbox_area(u) > covered * 1.24
            } else {
                false
            };

            let view = compute_figure_view(fig, &active_panels, state.view_mode_full);

            // Compute auto-fitted stage height
            let stage_inner_w = (panel_width - 4.0).max(160.0);
            let natural_h = if use_tiled_multi {
                let rows = if real_active_panels.len() <= 2 {
                    1
                } else {
                    real_active_panels.len().div_ceil(2)
                };
                (rows as f32 * (stage_inner_w * 0.48).clamp(160.0, 240.0)).min(avail_h * 0.54)
            } else {
                (stage_inner_w / view.aspect.max(0.25)) + 12.0
            };
            let max_auto_h = if state.show_excerpts && !panel_mentions.is_empty() {
                (avail_h * 0.52).max(160.0)
            } else {
                (avail_h * 0.68).max(200.0)
            };
            let stage_h = state
                .custom_stage_height
                .unwrap_or_else(|| natural_h.clamp(110.0, max_auto_h));

            // ---------- PRIORITY 1: ZOOMABLE GPU FIGURE STAGE ----------
            if use_tiled_multi {
                let cols = if real_active_panels.len() <= 4 { 2 } else { 3 };
                let tile_w = ((stage_inner_w - (cols as f32 - 1.0) * 6.0) / cols as f32).max(90.0);
                let rows = real_active_panels.len().div_ceil(cols);
                let tile_h = ((stage_h - (rows as f32 - 1.0) * 6.0) / rows as f32).max(100.0);

                for row_panels in real_active_panels.chunks(cols) {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        for p in row_panels {
                            ui.vertical(|ui| {
                                ui.set_width(tile_w);
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(format!("Panel {}", p.label))
                                            .size(11.0)
                                            .strong()
                                            .color(pal.text_secondary),
                                    );
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if icons::close_x_button(ui, 18.0, "Remove panel from view")
                                            .clicked()
                                            && state.active_norms.len() > 1
                                        {
                                            state.active_norms.retain(|n| n != &p.norm_label);
                                        }
                                    });
                                });
                                let pv = compute_figure_view(fig, std::slice::from_ref(p), false);
                                let dpi = pv.target_dpi(tile_w);
                                let tex = crop_fetcher(&fig.source_paper_id, fig.page, pv.bbox, dpi);
                                let src_key = format!("{}::{}::{}", fig.source_paper_id, fig.id, p.id);
                                let tz = state.tile_zoom_states.entry(p.id.clone()).or_default();
                                show_zoomable_figure(
                                    ui,
                                    Id::new(("insp_tile", &p.id)),
                                    Vec2::new(tile_w, (tile_h - 22.0).max(76.0)),
                                    tex.as_ref(),
                                    pv.bbox,
                                    None,
                                    tz,
                                    &src_key,
                                    dark_pdf,
                                );
                            });
                        }
                    });
                }
            } else {
                let dpi = view.target_dpi(stage_inner_w);
                let tex = crop_fetcher(&fig.source_paper_id, fig.page, view.bbox, dpi);
                let src_key = format!(
                    "{}::{}::{}::{:.4},{:.4},{:.4},{:.4}",
                    fig.source_paper_id,
                    fig.id,
                    state.view_mode_full,
                    view.bbox[0],
                    view.bbox[1],
                    view.bbox[2],
                    view.bbox[3]
                );
                show_zoomable_figure(
                    ui,
                    Id::new("inspector_main_figure_stage"),
                    Vec2::new(stage_inner_w, stage_h),
                    tex.as_ref(),
                    view.bbox,
                    view.highlights.as_deref(),
                    &mut state.zoom_state,
                    &src_key,
                    dark_pdf,
                );
            }

            // ---------- DRAGGABLE VERTICAL SPLITTER ----------
            let (split_rect, split_resp) = ui.allocate_exact_size(
                Vec2::new(stage_inner_w, 8.0),
                Sense::click_and_drag(),
            );
            let split_col = if split_resp.hovered() || split_resp.dragged() {
                ui.ctx().set_cursor_icon(CursorIcon::ResizeVertical);
                pal.accent
            } else {
                pal.border
            };
            ui.painter().line_segment(
                [
                    Pos2::new(split_rect.center().x - 24.0, split_rect.center().y),
                    Pos2::new(split_rect.center().x + 24.0, split_rect.center().y),
                ],
                Stroke::new(2.0, split_col),
            );
            if split_resp.dragged() {
                let next_h = (stage_h + split_resp.drag_delta().y).clamp(100.0, (avail_h * 0.76).max(160.0));
                state.custom_stage_height = Some(next_h);
            }
            if split_resp.double_clicked() {
                state.custom_stage_height = None;
            }
            split_resp.on_hover_text("Drag to resize figure area · Double-click to auto-fit");

            // ---------- PRIORITY 2: SCROLLABLE BOTTOM DRAWER ----------
            ScrollArea::vertical()
                .id_salt("inspector_bottom_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    // Quick Add Panel Note composer
                    if state.composing_note {
                        let target_panel_lbl = real_active_panels
                            .first()
                            .map(|p| p.norm_label.clone())
                            .unwrap_or_else(|| "full".to_string());
                        Frame::new()
                            .fill(pal.bg_subtle)
                            .stroke(Stroke::new(1.0, pal.accent))
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::same(8))
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new(if target_panel_lbl == "full" {
                                        format!("Add note on {}", fig.label)
                                    } else {
                                        format!(
                                            "Add note on {} · Panel {}",
                                            fig.label,
                                            target_panel_lbl.to_uppercase()
                                        )
                                    })
                                    .size(11.5)
                                    .strong()
                                    .color(pal.text_primary),
                                );
                                ui.add_space(4.0);
                                let te = ui.add(
                                    TextEdit::multiline(&mut state.note_draft)
                                        .desired_rows(2)
                                        .desired_width(f32::INFINITY)
                                        .hint_text("Write your observation about this panel..."),
                                );
                                let submit_shortcut = te.has_focus()
                                    && ui.input(|i| {
                                        i.modifiers.command && i.key_pressed(egui::Key::Enter)
                                    });
                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        let can_save = !state.note_draft.trim().is_empty();
                                        let save_clicked = ui
                                            .add_enabled(
                                                can_save,
                                                egui::Button::new(
                                                    RichText::new("Save Note")
                                                        .color(Color32::WHITE)
                                                        .size(11.5),
                                                )
                                                .fill(pal.accent),
                                            )
                                            .clicked();
                                        if (save_clicked || submit_shortcut) && can_save {
                                            let target_bbox = real_active_panels
                                                .first()
                                                .map(|p| p.bbox)
                                                .unwrap_or(fig.bbox);
                                            actions.push(ReaderAction::CreateAnnotation {
                                                paper_id: active_paper_id.to_string(),
                                                req: AnnotationCreate {
                                                    ann_type: "panel_note".to_string(),
                                                    page: fig.page,
                                                    color: "purple".to_string(),
                                                    rects: vec![target_bbox],
                                                    selected_text: String::new(),
                                                    comment: state.note_draft.trim().to_string(),
                                                    figure_id: Some(fig.id.clone()),
                                                    panel_label: Some(target_panel_lbl.clone()),
                                                },
                                            });
                                            state.note_draft.clear();
                                            state.composing_note = false;
                                        }
                                        if ui.small_button("Cancel").clicked() {
                                            state.note_draft.clear();
                                            state.composing_note = false;
                                        }
                                    });
                                });
                            });
                        ui.add_space(6.0);
                    }

                    // Existing Panel Notes
                    let matching_notes: Vec<&AnnotationItem> = annotations
                        .iter()
                        .filter(|a| {
                            a.ann_type == "panel_note"
                                && a.figure_id.as_deref() == Some(fig.id.as_str())
                                && (state.active_norms.is_empty()
                                    || a.panel_label
                                        .as_deref()
                                        .is_some_and(|pl| {
                                            pl == "full"
                                                || state.active_norms.iter().any(|n| n == pl)
                                        }))
                        })
                        .collect();

                    if !matching_notes.is_empty() {
                        Frame::new()
                            .fill(Color32::from_rgba_unmultiplied(196, 181, 253, if dark { 24 } else { 40 }))
                            .stroke(Stroke::new(1.0, Color32::from_rgba_unmultiplied(139, 92, 246, 90)))
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::same(8))
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new(format!("Panel Notes ({})", matching_notes.len()))
                                        .size(11.5)
                                        .strong()
                                        .color(pal.accent),
                                );
                                ui.add_space(3.0);
                                for note in &matching_notes {
                                    ui.horizontal_wrapped(|ui| {
                                        if let Some(pl) = note.panel_label.as_deref() {
                                            if pl != "full" && !pl.is_empty() {
                                                ui.label(
                                                    RichText::new(format!("{}: ", pl.to_uppercase()))
                                                        .strong()
                                                        .size(12.0)
                                                        .color(pal.accent),
                                                );
                                            }
                                        }
                                        ui.label(
                                            RichText::new(&note.comment)
                                                .size(12.0)
                                                .color(pal.text_primary),
                                        );
                                        if icons::icon_only_colored(
                                            ui,
                                            Icon::Trash,
                                            vec2(20.0, 20.0),
                                            pal.text_secondary,
                                            Color32::TRANSPARENT,
                                            Stroke::NONE,
                                            "Delete panel note",
                                        )
                                        .clicked()
                                        {
                                            actions.push(ReaderAction::DeleteAnnotation {
                                                paper_id: active_paper_id.to_string(),
                                                id: note.id.clone(),
                                            });
                                        }
                                    });
                                }
                            });
                        ui.add_space(6.0);
                    }

                    // Expandable Subcaption / Full Caption
                    let caption_text = if !state.view_mode_full && !active_panels.is_empty() {
                        let mut uniq = Vec::new();
                        for p in &active_panels {
                            let s = p.subcaption.trim();
                            if !s.is_empty() && !uniq.contains(&s) {
                                uniq.push(s);
                            }
                        }
                        if !uniq.is_empty() {
                            uniq.join("\n\n")
                        } else if !fig.caption.trim().is_empty() {
                            fig.caption.clone()
                        } else {
                            fig.title.clone()
                        }
                    } else if !fig.caption.trim().is_empty() {
                        fig.caption.clone()
                    } else {
                        fig.title.clone()
                    };

                    if !caption_text.trim().is_empty() {
                        let cap_lbl = if state.show_caption {
                            "Hide caption"
                        } else {
                            "Show caption"
                        };
                        if disclosure_toggle_row(
                            ui,
                            state.show_caption,
                            cap_lbl,
                            pal.text_secondary,
                            false,
                        )
                        .clicked()
                        {
                            state.show_caption = !state.show_caption;
                        }
                        if state.show_caption {
                            Frame::new()
                                .fill(pal.bg_subtle)
                                .stroke(Stroke::new(1.0, pal.border))
                                .corner_radius(CornerRadius::same(6))
                                .inner_margin(Margin::same(8))
                                .show(ui, |ui| {
                                    ui.label(
                                        RichText::new(&caption_text)
                                            .size(12.0)
                                            .color(pal.text_secondary),
                                    );
                                });
                        }
                        ui.add_space(6.0);
                    }

                    // In-Text Mentions Excerpts List
                    ui.horizontal(|ui| {
                        if disclosure_toggle_row(
                            ui,
                            state.show_excerpts,
                            &format!("In-Text Excerpts ({})", panel_mentions.len()),
                            pal.text_primary,
                            true,
                        )
                        .clicked()
                        {
                            state.show_excerpts = !state.show_excerpts;
                        }
                        if active_panels.len() == 1 {
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.label(
                                    RichText::new(&active_panels[0].detection_method)
                                        .size(10.5)
                                        .color(pal.text_muted),
                                );
                            });
                        }
                    });

                    if state.show_excerpts {
                        ui.add_space(4.0);
                        if panel_mentions.is_empty() {
                            ui.label(
                                RichText::new("No direct text mentions linked to this panel.")
                                    .size(12.0)
                                    .color(pal.text_muted),
                            );
                        } else {
                            let selection_lbl: String = active_panels
                                .iter()
                                .filter(|p| p.norm_label != "full")
                                .map(|p| p.label.as_str())
                                .collect::<Vec<_>>()
                                .join(", ");
                            let hl_bg = Color32::from_rgba_unmultiplied(
                                pal.accent.r(),
                                pal.accent.g(),
                                pal.accent.b(),
                                if dark { 70 } else { 42 },
                            );

                            for m in &panel_mentions {
                                let card_resp = Frame::new()
                                    .fill(pal.bg_subtle)
                                    .stroke(Stroke::new(1.0, pal.border))
                                    .corner_radius(CornerRadius::same(6))
                                    .inner_margin(Margin::same(8))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.horizontal(|ui| {
                                            ui.label(
                                                RichText::new(
                                                    m.section.as_deref().unwrap_or("Body text"),
                                                )
                                                .size(11.0)
                                                .strong()
                                                .color(pal.text_muted),
                                            );
                                            ui.with_layout(
                                                Layout::right_to_left(Align::Center),
                                                |ui| {
                                                    ui.spacing_mut().item_spacing.x = 3.0;
                                                    icons::draw_icon(
                                                        ui,
                                                        Icon::ArrowRight,
                                                        11.0,
                                                        pal.accent,
                                                    );
                                                    ui.label(
                                                        RichText::new(format!("p. {}", m.page))
                                                            .size(11.0)
                                                            .strong()
                                                            .color(pal.accent),
                                                    );
                                                },
                                            );
                                        });
                                        ui.add_space(2.0);
                                        let job = render_highlighted_excerpt_job(
                                            &m.excerpt,
                                            m.highlight_start,
                                            m.highlight_end,
                                            FontId::new(12.0, FontFamily::Proportional),
                                            pal.text_primary,
                                            hl_bg,
                                            pal.accent,
                                        );
                                        ui.label(job);
                                    })
                                    .response
                                    .interact(Sense::click());

                                if card_resp.hovered() {
                                    ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                                    ui.painter().rect_stroke(
                                        card_resp.rect,
                                        CornerRadius::same(6),
                                        Stroke::new(1.2, pal.accent),
                                        StrokeKind::Inside,
                                    );
                                }
                                if card_resp.clicked() {
                                    events.push(InspectorEvent::JumpToPage {
                                        page: m.page,
                                        label: format!("{}{}", fig.label, selection_lbl),
                                        highlight_mention_id: Some(m.id.clone()),
                                    });
                                }
                                ui.add_space(5.0);
                            }
                        }
                    }
                });
            }
            outer_ui.advance_cursor_after_rect(avail);
        });

    *width = panel_resp.response.rect.width().clamp(min_w, max_w);
    events
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_fig() -> FigureData {
        FigureData {
            id: "fig_1".to_string(),
            kind: "main".to_string(),
            number: "1".to_string(),
            label: "Fig. 1".to_string(),
            source_paper_id: "p1".to_string(),
            page: 2,
            caption_page: 2,
            bbox: [0.1, 0.1, 0.9, 0.6],
            page_width: 600.0,
            page_height: 800.0,
            panels: vec![
                PanelData {
                    id: "fig_1_a".to_string(),
                    label: "A".to_string(),
                    norm_label: "a".to_string(),
                    bbox: [0.1, 0.1, 0.45, 0.35],
                    ..Default::default()
                },
                PanelData {
                    id: "fig_1_b".to_string(),
                    label: "B".to_string(),
                    norm_label: "b".to_string(),
                    bbox: [0.55, 0.38, 0.9, 0.6],
                    ..Default::default()
                },
            ],
            ..Default::default()
        }
    }

    #[test]
    fn figure_view_single_and_union_highlights() {
        let fig = sample_fig();
        let single = compute_figure_view(&fig, &[fig.panels[0].clone()], false);
        assert_eq!(single.bbox, fig.panels[0].bbox);
        assert!(single.highlights.is_none());

        let multi = compute_figure_view(&fig, &fig.panels, false);
        assert_eq!(multi.bbox, [0.1, 0.1, 0.9, 0.6]);
        // Non-contiguous diagonal panels leave large gap -> highlights enabled
        assert_eq!(multi.highlights.as_ref().map(|v| v.len()), Some(2));

        let full = compute_figure_view(&fig, &[fig.panels[0].clone()], true);
        assert_eq!(full.bbox, fig.bbox);
        assert_eq!(full.highlights.as_ref().map(|v| v.len()), Some(1));
    }

    #[test]
    fn size_to_physical_respects_bounds() {
        let fig = sample_fig();
        let view = compute_figure_view(&fig, &fig.panels, true);
        let sz = size_to_physical(&view, 1.5, 1.0, 500.0, 400.0);
        assert!(sz.x <= 500.0 && sz.y <= 400.0);
        assert!(sz.x >= 90.0 && sz.y >= 70.0);
    }
}
