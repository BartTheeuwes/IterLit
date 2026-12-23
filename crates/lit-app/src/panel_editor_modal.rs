//! Interactive 8-Handle Panel Editor Modal.
//!
//! Ported with full parity from `PanelEditorModal.tsx`:
//! - `Edit Panels` vs `Edit Full Figure BBox` modes
//! - Figure selector (`Prev` / dropdown / `Next` + `Flagged Only` filter) + Eye overlay toggle (`O`)
//! - High-DPI GPU figure/page canvas with 8 draggable handles (`n/s/e/w/nw/ne/sw/se/move`),
//!   **top-right panel label badges** (never obscuring top-left printed letters), and
//!   drag-on-empty-canvas / click-blank-panel box drawing
//! - Auto-populated blank placeholders for expected missing panels (`expected_panels` + caption fallback + alphabetical gaps)
//! - Undo stack (`Ctrl+Z`), Re-detect Panels, optional AI Vision Refine, Reset Auto, and Save.

use std::collections::{HashMap, HashSet};

use egui::{
    Align, Align2, Color32, ComboBox, CornerRadius, CursorIcon, FontFamily, FontId, Frame, Id, Key,
    Layout, Margin, Modal, Modifiers, Pos2, Rect, RichText, ScrollArea, Sense, Shadow, Stroke,
    StrokeKind, TextEdit, Ui, UiBuilder, Vec2, pos2, vec2,
};
use lit_core::models::{FigureData, PanelData};
use once_cell::sync::Lazy;
use regex::Regex;

use crate::icons::{self, Icon};
use crate::inspector_panel::{CropFetcher, fit_to_box};
use crate::reader_view::ReaderAction;
use crate::theme::{palette, pill_badge};

const MIN_BOX_REL: f32 = 0.025;
const MIN_FIG_BOX_REL: f32 = 0.05;

static RE_CAPTION_RANGE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?:^|[\s.;:!?])\(\s*([A-Za-z])[\u2018\u2019\u2032']*\s*(?:to|through|[\-\u2013\u2014])\s*([A-Za-z])[\u2018\u2019\u2032']*\s*\)",
    )
    .unwrap()
});
static RE_ISSUE_BOX: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\s+box\s*\[\d+,\s*\d+,\s*\d+,\s*\d+\]").unwrap());
static RE_ISSUE_AT: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\s+at\s*\(x=\d+,\s*y=\d+\)").unwrap());
static RE_ISSUE_PAIR: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)\bPanels\s+'([^']+)'\s+and\s+'([^']+)'").unwrap());
static RE_ISSUE_SINGLE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)\bPanel\s+'([^']+)'").unwrap());
static RE_ISSUE_SWALLOW: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)swallows\s+>\s*\d+%\s+of\s+panel\s+'([^']+)'").unwrap());
static RE_ISSUE_LIST: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)\b\d+\s+panels?\s*\(([^)]+)\)").unwrap());

#[inline]
fn round5(v: f32) -> f32 {
    (v * 100_000.0).round() / 100_000.0
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EditorMode {
    #[default]
    Panels,
    FullFigure,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandleDir {
    N,
    S,
    E,
    W,
    Nw,
    Ne,
    Sw,
    Se,
    Move,
}

impl HandleDir {
    pub fn cursor_icon(self) -> CursorIcon {
        match self {
            Self::N | Self::S => CursorIcon::ResizeVertical,
            Self::E | Self::W => CursorIcon::ResizeHorizontal,
            Self::Nw | Self::Se => CursorIcon::ResizeNwSe,
            Self::Ne | Self::Sw => CursorIcon::ResizeNeSw,
            Self::Move => CursorIcon::Grabbing,
        }
    }

    pub fn hover_cursor_icon(self) -> CursorIcon {
        match self {
            Self::Move => CursorIcon::Grab,
            other => other.cursor_icon(),
        }
    }
}

/// Editable panel row inside `PanelEditorState` (including blank placeholders for expected missing panels).
#[derive(Debug, Clone)]
pub struct EditorPanelItem {
    pub panel: PanelData,
    pub is_blank: bool,
}

#[derive(Debug, Clone)]
struct ActiveBoxEdit {
    is_figure: bool,
    panel_id: Option<String>,
    dir: HandleDir,
    start_pointer: Pos2,
    orig_rel: [f32; 4],
    moved: bool,
}

#[derive(Debug, Clone)]
struct HistorySnapshot {
    panels: Vec<EditorPanelItem>,
    figure_bbox: [f32; 4],
    figure_bbox_dirty: bool,
    suspect_panels: Vec<String>,
    refine_issues: Vec<String>,
    resolved_ids: HashSet<String>,
    dirty_after_undo: bool,
}

/// Convert page-normalized `bbox` into `[0..1]` coordinates relative to `fig_box`.
pub fn page_to_rel_with_box(fig_box: [f32; 4], bbox: [f32; 4]) -> [f32; 4] {
    let fw = (fig_box[2] - fig_box[0]).max(1e-4);
    let fh = (fig_box[3] - fig_box[1]).max(1e-4);
    [
        ((bbox[0] - fig_box[0]) / fw).clamp(0.0, 1.0),
        ((bbox[1] - fig_box[1]) / fh).clamp(0.0, 1.0),
        ((bbox[2] - fig_box[0]) / fw).clamp(0.0, 1.0),
        ((bbox[3] - fig_box[1]) / fh).clamp(0.0, 1.0),
    ]
}

/// Convert figure-relative `[0..1]` bbox back into page-normalized `[x0, y0, x1, y1]`.
pub fn rel_to_page_with_box(fig_box: [f32; 4], rel: [f32; 4]) -> [f32; 4] {
    let fw = (fig_box[2] - fig_box[0]).max(1e-4);
    let fh = (fig_box[3] - fig_box[1]).max(1e-4);
    [
        round5(fig_box[0] + rel[0] * fw),
        round5(fig_box[1] + rel[1] * fh),
        round5(fig_box[0] + rel[2] * fw),
        round5(fig_box[1] + rel[3] * fh),
    ]
}

/// Apply an interactive 8-handle resize or move delta `(dx, dy)` in normalized `[0..1]` stage space.
pub fn apply_handle_drag(
    orig: [f32; 4],
    dir: HandleDir,
    dx: f32,
    dy: f32,
    min_size: f32,
) -> [f32; 4] {
    let [mut l, mut t, mut r, mut b] = orig;
    match dir {
        HandleDir::Move => {
            let w = (r - l).max(min_size);
            let h = (b - t).max(min_size);
            l = (l + dx).clamp(0.0, (1.0 - w).max(0.0));
            t = (t + dy).clamp(0.0, (1.0 - h).max(0.0));
            r = (l + w).min(1.0);
            b = (t + h).min(1.0);
        }
        _ => {
            if matches!(dir, HandleDir::W | HandleDir::Nw | HandleDir::Sw) {
                l = (l + dx).clamp(0.0, (r - min_size).max(0.0));
            }
            if matches!(dir, HandleDir::E | HandleDir::Ne | HandleDir::Se) {
                r = (r + dx).clamp((l + min_size).min(1.0), 1.0);
            }
            if matches!(dir, HandleDir::N | HandleDir::Nw | HandleDir::Ne) {
                t = (t + dy).clamp(0.0, (b - min_size).max(0.0));
            }
            if matches!(dir, HandleDir::S | HandleDir::Sw | HandleDir::Se) {
                b = (b + dy).clamp((t + min_size).min(1.0), 1.0);
            }
        }
    }
    [round5(l), round5(t), round5(r), round5(b)]
}

fn infer_caption_panel_range_fallback(caption: &str) -> Vec<String> {
    if caption.is_empty() {
        return Vec::new();
    }
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    for cap in RE_CAPTION_RANGE.captures_iter(caption) {
        let Some(c1) = cap[1].chars().next() else {
            continue;
        };
        let Some(c2) = cap[2].chars().next() else {
            continue;
        };
        if c1.is_ascii_uppercase() != c2.is_ascii_uppercase() {
            continue;
        }
        let o1 = c1.to_ascii_lowercase() as u8;
        let o2 = c2.to_ascii_lowercase() as u8;
        if o1 < o2 && o2 - o1 <= 18 {
            let upper = c1.is_ascii_uppercase();
            for code in o1..=o2 {
                let ch = code as char;
                if seen.insert(ch) {
                    found.push(if upper {
                        ch.to_ascii_uppercase().to_string()
                    } else {
                        ch.to_string()
                    });
                }
            }
        }
    }
    found
}

/// Port of `PanelEditorModal.tsx::buildEditorPanels`:
/// merges detected panels with `expected_panels`, caption range fallback, and obvious alphabetical
/// gaps (`>= 2` missing letters), creating `is_blank = true` placeholders ready to click & draw.
pub fn build_editor_panels(fig: &FigureData, raw_panels: &[PanelData]) -> Vec<EditorPanelItem> {
    let cloned: Vec<EditorPanelItem> = raw_panels
        .iter()
        .cloned()
        .map(|panel| EditorPanelItem {
            panel,
            is_blank: false,
        })
        .collect();

    let non_full_detected: Vec<&EditorPanelItem> = cloned
        .iter()
        .filter(|p| {
            let nl = if p.panel.norm_label.trim().is_empty() {
                p.panel.label.trim().to_ascii_lowercase()
            } else {
                p.panel.norm_label.trim().to_ascii_lowercase()
            };
            nl != "full"
        })
        .collect();

    let detected_norms: HashSet<String> = if non_full_detected.is_empty() {
        cloned
            .iter()
            .map(|p| {
                if p.panel.norm_label.trim().is_empty() {
                    p.panel.label.trim().to_ascii_lowercase()
                } else {
                    p.panel.norm_label.trim().to_ascii_lowercase()
                }
            })
            .collect()
    } else {
        non_full_detected
            .iter()
            .map(|p| {
                if p.panel.norm_label.trim().is_empty() {
                    p.panel.label.trim().to_ascii_lowercase()
                } else {
                    p.panel.norm_label.trim().to_ascii_lowercase()
                }
            })
            .collect()
    };

    let mut combined_exp: Vec<String> = fig.expected_panels.clone();
    combined_exp.extend(infer_caption_panel_range_fallback(&fig.caption));

    // Detect obvious alphabetical gaps (>= 2 consecutive missing letters)
    let mut letter_pool: Vec<String> = combined_exp
        .iter()
        .chain(non_full_detected.iter().map(|p| &p.panel.label))
        .map(|s| s.trim().to_string())
        .filter(|s| s.len() == 1 && s.chars().next().is_some_and(|c| c.is_ascii_alphabetic()))
        .collect();
    if letter_pool.len() >= 2 {
        let upper_votes = letter_pool
            .iter()
            .filter(|s| s.chars().next().is_some_and(|c| c.is_ascii_uppercase()))
            .count();
        let use_upper = upper_votes * 2 >= letter_pool.len();
        let mut ords: Vec<u8> = letter_pool
            .drain(..)
            .filter_map(|s| s.chars().next().map(|c| c.to_ascii_lowercase() as u8))
            .collect();
        ords.sort_unstable();
        ords.dedup();
        for win in ords.windows(2) {
            let gap = win[1].saturating_sub(win[0]).saturating_sub(1);
            if (2..=12).contains(&gap) {
                for code in (win[0] + 1)..win[1] {
                    let ch = code as char;
                    combined_exp.push(if use_upper {
                        ch.to_ascii_uppercase().to_string()
                    } else {
                        ch.to_string()
                    });
                }
            }
        }
    }

    if combined_exp.is_empty() {
        return cloned;
    }

    let mut seen_exp = HashSet::new();
    let mut ordered_exp: Vec<(String, String)> = Vec::new();
    for raw in &combined_exp {
        let lbl = raw.trim();
        let nl = lbl.to_ascii_lowercase();
        if nl.is_empty() || seen_exp.contains(&nl) {
            continue;
        }
        if nl == "full" && (combined_exp.len() > 1 || !non_full_detected.is_empty()) {
            continue;
        }
        seen_exp.insert(nl.clone());
        ordered_exp.push((lbl.to_string(), nl));
    }

    if ordered_exp
        .iter()
        .all(|(_, nl)| nl.len() == 1 && nl.chars().next().is_some_and(|c| c.is_ascii_lowercase()))
    {
        ordered_exp.sort_by(|a, b| a.1.cmp(&b.1));
    }

    let mut by_norm: HashMap<String, Vec<EditorPanelItem>> = HashMap::new();
    for item in &cloned {
        let nl = if item.panel.norm_label.trim().is_empty() {
            item.panel.label.trim().to_ascii_lowercase()
        } else {
            item.panel.norm_label.trim().to_ascii_lowercase()
        };
        by_norm.entry(nl).or_default().push(item.clone());
    }

    let mut result = Vec::new();
    let mut used_ids = HashSet::new();

    for (exp_label, nl) in ordered_exp {
        if let Some(existing) = by_norm.get(&nl) {
            if !existing.is_empty() && detected_norms.contains(&nl) {
                for item in existing {
                    used_ids.insert(item.panel.id.clone());
                    result.push(item.clone());
                }
                continue;
            }
        }
        if !detected_norms.contains(&nl) {
            result.push(EditorPanelItem {
                panel: PanelData {
                    id: format!("{}_missing_{}", fig.id, nl),
                    label: exp_label,
                    norm_label: nl,
                    bbox: [0.0, 0.0, 0.0, 0.0],
                    label_bbox: None,
                    subcaption: String::new(),
                    detection_method: "manual".to_string(),
                    confidence: 0.0,
                    mention_ids: Vec::new(),
                },
                is_blank: true,
            });
        }
    }

    for item in cloned {
        if !used_ids.contains(&item.panel.id) {
            result.push(item);
        }
    }

    result
}

/// Map normalized panel labels to human-readable issue tooltips parsed from `refine_issues`.
pub fn build_suspect_reason_map(
    suspect_panels: &[String],
    refine_issues: &[String],
) -> HashMap<String, String> {
    let mut reasons: HashMap<String, Vec<String>> = HashMap::new();
    let mut add = |raw_label: &str, reason: &str| {
        let nl = raw_label.trim().to_ascii_lowercase();
        if nl.is_empty() {
            return;
        }
        let list = reasons.entry(nl).or_default();
        if !reason.is_empty() && !list.iter().any(|r| r == reason) {
            list.push(reason.to_string());
        }
    };

    for raw_issue in refine_issues {
        let issue = raw_issue.trim();
        if issue.is_empty() {
            continue;
        }
        let step1 = RE_ISSUE_BOX.replace_all(issue, "");
        let tip = RE_ISSUE_AT.replace_all(&step1, "").trim().to_string();

        for cap in RE_ISSUE_PAIR.captures_iter(issue) {
            add(&cap[1], &tip);
            add(&cap[2], &tip);
        }
        for cap in RE_ISSUE_SINGLE.captures_iter(issue) {
            add(&cap[1], &tip);
        }
        for cap in RE_ISSUE_SWALLOW.captures_iter(issue) {
            add(&cap[1], &tip);
        }
        for cap in RE_ISSUE_LIST.captures_iter(issue) {
            for part in cap[1].split(',') {
                let cleaned = part.trim().trim_matches(['\'', '"']);
                if !cleaned.is_empty() {
                    add(cleaned, &tip);
                }
            }
        }
    }

    for raw_lbl in suspect_panels {
        let nl = raw_lbl.trim().to_ascii_lowercase();
        if !nl.is_empty() {
            reasons
                .entry(nl)
                .or_insert_with(|| vec!["Check panel bounds".to_string()]);
        }
    }

    reasons
        .into_iter()
        .map(|(k, list)| {
            let joined = if list.is_empty() {
                "Check panel bounds".to_string()
            } else {
                list.join(" · ")
            };
            (k, joined)
        })
        .collect()
}

fn default_selected_id(list: &[EditorPanelItem]) -> Option<String> {
    list.iter()
        .find(|p| !p.is_blank)
        .or_else(|| list.first())
        .map(|p| p.panel.id.clone())
}

fn strip_blank_panels(list: &[EditorPanelItem]) -> Vec<PanelData> {
    list.iter()
        .filter(|p| !p.is_blank)
        .map(|p| p.panel.clone())
        .collect()
}

fn fig_key(f: &FigureData) -> String {
    format!("{}::{}", f.source_paper_id, f.id)
}

/// Interactive state for the open Panel Editor Modal.
#[derive(Debug, Clone)]
pub struct PanelEditorState {
    pub paper_id: String,
    pub figure: FigureData,
    pub all_figures: Vec<FigureData>,
    pub edit_mode: EditorMode,
    pub show_overlay: bool,
    pub figure_bbox: [f32; 4],
    pub figure_bbox_dirty: bool,
    pub panels: Vec<EditorPanelItem>,
    pub active_suspect_panels: Vec<String>,
    pub active_refine_issues: Vec<String>,
    pub resolved_ids: HashSet<String>,
    history: Vec<HistorySnapshot>,
    pub dirty: bool,
    pub selected_id: Option<String>,
    pub hovered_id: Option<String>,
    pub new_label: String,
    pub flagged_only: bool,
    pub initial_flagged_keys: HashSet<String>,
    pub vlm_available: bool,
    pub status_msg: Option<String>,
    pub error_msg: Option<String>,
    active_edit: Option<ActiveBoxEdit>,
    draw_drag: Option<(Pos2, Pos2)>,
    next_manual_seq: u64,
}

impl PanelEditorState {
    pub fn open(
        paper_id: String,
        figure: FigureData,
        all_figures: Vec<FigureData>,
        initial_flagged_only: bool,
        vlm_available: bool,
    ) -> Self {
        let initial_flagged_keys: HashSet<String> = all_figures
            .iter()
            .filter(|f| f.needs_ai_refine && !f.source_is_supplement)
            .map(fig_key)
            .collect();
        let panels = build_editor_panels(&figure, &figure.panels);
        let selected_id = default_selected_id(&panels);
        let flagged_only = initial_flagged_only && !initial_flagged_keys.is_empty();

        Self {
            paper_id,
            figure_bbox: figure.bbox,
            active_suspect_panels: figure.suspect_panels.clone(),
            active_refine_issues: figure.refine_issues.clone(),
            figure,
            all_figures,
            edit_mode: EditorMode::Panels,
            show_overlay: true,
            figure_bbox_dirty: false,
            panels,
            resolved_ids: HashSet::new(),
            history: Vec::new(),
            dirty: false,
            selected_id,
            hovered_id: None,
            new_label: String::new(),
            flagged_only,
            initial_flagged_keys,
            vlm_available,
            status_msg: None,
            error_msg: None,
            active_edit: None,
            draw_drag: None,
            next_manual_seq: 1,
        }
    }

    pub fn load_figure(&mut self, figure: FigureData) {
        let panels = build_editor_panels(&figure, &figure.panels);
        self.figure_bbox = figure.bbox;
        self.active_suspect_panels = figure.suspect_panels.clone();
        self.active_refine_issues = figure.refine_issues.clone();
        self.figure = figure;
        self.edit_mode = EditorMode::Panels;
        self.figure_bbox_dirty = false;
        self.selected_id = default_selected_id(&panels);
        self.panels = panels;
        self.resolved_ids.clear();
        self.history.clear();
        self.dirty = false;
        self.hovered_id = None;
        self.new_label.clear();
        self.status_msg = None;
        self.error_msg = None;
        self.active_edit = None;
        self.draw_drag = None;
    }

    /// Refresh an updated figure inside `all_figures` (and active `figure` if matching)
    /// after Save, Reset, VLM refine, or Re-detect finishes.
    pub fn sync_figure_into_list(&mut self, updated: FigureData) {
        let key = fig_key(&updated);
        if let Some(slot) = self.all_figures.iter_mut().find(|f| fig_key(f) == key) {
            *slot = updated.clone();
        } else {
            self.all_figures.push(updated.clone());
        }
        if fig_key(&self.figure) == key {
            self.figure = updated;
        }
    }

    /// Update the open modal when an async `RedetectFigurePanels` finishes.
    pub fn apply_redetected_panels(
        &mut self,
        panels: Vec<PanelData>,
        suspect_panels: Vec<String>,
        refine_issues: Vec<String>,
    ) {
        self.push_history(None);
        let merged = build_editor_panels(&self.figure, &panels);
        self.selected_id = default_selected_id(&merged);
        self.panels = merged;
        self.active_suspect_panels = suspect_panels;
        self.active_refine_issues = refine_issues;
        self.resolved_ids.clear();
        self.dirty = true;
        self.figure_bbox_dirty = true;
        self.edit_mode = EditorMode::Panels;
        self.status_msg = Some("Re-detected panels from updated figure bounds.".to_string());
        self.error_msg = None;
    }

    /// Update the open modal when an async `ResetPanelOverrides` finishes.
    pub fn apply_reset_figure(&mut self, fig: FigureData) {
        self.sync_figure_into_list(fig.clone());
        self.load_figure(fig);
        self.status_msg = Some("Reset to automatic detection.".to_string());
    }

    /// Update the open modal when an async `VlmRefineFigure` finishes.
    pub fn apply_vlm_panels(&mut self, panels: Vec<PanelData>) {
        self.push_history(Some(true));
        let merged = build_editor_panels(&self.figure, &panels);
        self.selected_id = default_selected_id(&merged);
        self.panels = merged;
        self.active_suspect_panels.clear();
        self.active_refine_issues.clear();
        self.resolved_ids.clear();
        self.dirty = false;
        self.status_msg = Some("AI Vision panel refinement applied.".to_string());
        self.error_msg = None;
    }

    fn flush_dirty_before_switch(&mut self, actions: &mut Vec<ReaderAction>) {
        if !self.dirty {
            return;
        }
        let saved_panels = strip_blank_panels(&self.panels);
        let updated_bbox = self.figure_bbox_dirty.then_some(self.figure_bbox);
        actions.push(ReaderAction::SavePanelOverrides {
            paper_id: self.figure.source_paper_id.clone(),
            figure_id: self.figure.id.clone(),
            panels: saved_panels.clone(),
            figure_bbox: updated_bbox,
        });
        let mut updated_fig = self.figure.clone();
        updated_fig.panels = saved_panels;
        if let Some(b) = updated_bbox {
            updated_fig.bbox = b;
        }
        updated_fig.needs_ai_refine = false;
        updated_fig.suspect_panels.clear();
        updated_fig.refine_issues.clear();
        self.sync_figure_into_list(updated_fig);
        self.dirty = false;
        self.figure_bbox_dirty = false;
    }

    fn push_history(&mut self, dirty_after_undo_override: Option<bool>) {
        let snap = HistorySnapshot {
            panels: self.panels.clone(),
            figure_bbox: self.figure_bbox,
            figure_bbox_dirty: self.figure_bbox_dirty,
            suspect_panels: self.active_suspect_panels.clone(),
            refine_issues: self.active_refine_issues.clone(),
            resolved_ids: self.resolved_ids.clone(),
            dirty_after_undo: dirty_after_undo_override.unwrap_or(self.dirty),
        };
        if self.history.len() >= 25 {
            self.history.remove(0);
        }
        self.history.push(snap);
        self.dirty = true;
    }

    pub fn undo(&mut self) {
        if let Some(last) = self.history.pop() {
            self.panels = last.panels;
            self.figure_bbox = last.figure_bbox;
            self.figure_bbox_dirty = last.figure_bbox_dirty;
            self.active_suspect_panels = last.suspect_panels;
            self.active_refine_issues = last.refine_issues;
            self.resolved_ids = last.resolved_ids;
            self.dirty = last.dirty_after_undo;
        }
    }

    fn nav_figures(&self) -> (Vec<FigureData>, Vec<FigureData>) {
        let cur_key = fig_key(&self.figure);
        let mut all_nav = if self.all_figures.is_empty() {
            vec![self.figure.clone()]
        } else {
            self.all_figures.clone()
        };
        if !all_nav.iter().any(|f| fig_key(f) == cur_key) {
            all_nav.insert(0, self.figure.clone());
        }
        let flagged_nav: Vec<FigureData> = all_nav
            .iter()
            .filter(|f| {
                (f.needs_ai_refine && !f.source_is_supplement)
                    || self.initial_flagged_keys.contains(&fig_key(f))
            })
            .cloned()
            .collect();
        let active_nav = if self.flagged_only && !flagged_nav.is_empty() {
            let mut v = flagged_nav.clone();
            if !v.iter().any(|f| fig_key(f) == cur_key) {
                v.insert(0, self.figure.clone());
            }
            v
        } else {
            all_nav.clone()
        };
        (all_nav, active_nav)
    }
}

/// Hit-test 8 resize handles + move body for a rectangle in screen pixels.
fn hit_test_box_handles(rect: Rect, pos: Pos2) -> Option<HandleDir> {
    let corner_r = 9.0;
    let edge_band = 6.5;

    let corners = [
        (Pos2::new(rect.left(), rect.top()), HandleDir::Nw),
        (Pos2::new(rect.right(), rect.top()), HandleDir::Ne),
        (Pos2::new(rect.left(), rect.bottom()), HandleDir::Sw),
        (Pos2::new(rect.right(), rect.bottom()), HandleDir::Se),
    ];
    for (pt, dir) in corners {
        if pos.distance(pt) <= corner_r {
            return Some(dir);
        }
    }

    let expanded = rect.expand(edge_band);
    if !expanded.contains(pos) {
        return None;
    }
    if (pos.y - rect.top()).abs() <= edge_band && pos.x >= rect.left() && pos.x <= rect.right() {
        return Some(HandleDir::N);
    }
    if (pos.y - rect.bottom()).abs() <= edge_band && pos.x >= rect.left() && pos.x <= rect.right() {
        return Some(HandleDir::S);
    }
    if (pos.x - rect.left()).abs() <= edge_band && pos.y >= rect.top() && pos.y <= rect.bottom() {
        return Some(HandleDir::W);
    }
    if (pos.x - rect.right()).abs() <= edge_band && pos.y >= rect.top() && pos.y <= rect.bottom() {
        return Some(HandleDir::E);
    }
    if rect.contains(pos) {
        return Some(HandleDir::Move);
    }
    None
}

/// Centered full-width button with leading vector icon (for Full Figure sidebar actions).
fn full_width_icon_button(
    ui: &mut Ui,
    icon: Icon,
    label: &str,
    height: f32,
    fill: Color32,
    fg: Color32,
    stroke: Stroke,
) -> egui::Response {
    let width = ui.available_width().max(80.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(width, height), Sense::click());
    if ui.is_rect_visible(rect) {
        let hovered = resp.hovered() && ui.is_enabled();
        let draw_fill = if hovered {
            if fill == ui.visuals().widgets.noninteractive.bg_fill || fill == Color32::TRANSPARENT {
                ui.visuals().widgets.hovered.bg_fill
            } else {
                fill.gamma_multiply(0.92)
            }
        } else {
            fill
        };
        ui.painter()
            .rect(rect, CornerRadius::same(6), draw_fill, stroke, StrokeKind::Inside);

        let icon_size = 13.5;
        let gap = 6.0;
        let galley = ui
            .painter()
            .layout_no_wrap(label.to_string(), FontId::proportional(12.0), fg);
        let content_w = icon_size + gap + galley.size().x;
        let start_x = rect.center().x - content_w * 0.5;
        let icon_rect = Rect::from_center_size(
            pos2(start_x + icon_size * 0.5, rect.center().y),
            vec2(icon_size, icon_size),
        );
        icons::paint_icon(ui.painter(), icon_rect, icon, fg);
        ui.painter().galley(
            pos2(icon_rect.right() + gap, rect.center().y - galley.size().y * 0.5),
            galley,
            fg,
        );
    }
    resp
}

/// Paint an editable bbox with 4 corner handles (visible on hover/select), edge indicators,
/// and a **top-right** label badge (never covering top-left printed panel letters).
#[allow(clippy::too_many_arguments)]
fn paint_editable_box(
    painter: &egui::Painter,
    rect: Rect,
    label: &str,
    border_col: Color32,
    fill_col: Color32,
    badge_bg: Color32,
    is_selected: bool,
    is_hovered: bool,
) {
    painter.rect(
        rect,
        CornerRadius::same(2),
        fill_col,
        Stroke::new(if is_selected { 2.2 } else { 1.7 }, border_col),
        StrokeKind::Inside,
    );

    // Top-right label badge (strictly top-right so top-left printed panel letters remain 100% visible!)
    let font = FontId::new(11.0, FontFamily::Proportional);
    let galley = painter.layout_no_wrap(label.to_string(), font, Color32::WHITE);
    let badge_w = (galley.size().x + 10.0).max(20.0);
    let badge_h = 17.0;
    let badge_rect = Rect::from_min_size(
        Pos2::new(
            (rect.right() - badge_w - 2.0).max(rect.left() + 1.0),
            rect.top() + 2.0,
        ),
        Vec2::new(badge_w, badge_h),
    );
    painter.rect_filled(badge_rect, CornerRadius::same(4), badge_bg);
    painter.galley(
        Pos2::new(
            badge_rect.center().x - galley.size().x * 0.5,
            badge_rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        Color32::WHITE,
    );

    // 4 corner square resize handles (visible on hover or select) + edge midpoint bars on select
    if is_selected || is_hovered {
        let hs = if is_selected { 4.2 } else { 3.5 };
        let handle_fill = Color32::WHITE;
        let handle_stroke = Stroke::new(1.5, border_col);

        for pt in [
            Pos2::new(rect.left(), rect.top()),
            Pos2::new(rect.right(), rect.top()),
            Pos2::new(rect.left(), rect.bottom()),
            Pos2::new(rect.right(), rect.bottom()),
        ] {
            painter.rect(
                Rect::from_center_size(pt, Vec2::splat(hs * 2.0)),
                CornerRadius::same(2),
                handle_fill,
                handle_stroke,
                StrokeKind::Middle,
            );
        }

        if is_selected && rect.width() > 32.0 && rect.height() > 32.0 {
            let mid_edges = [
                (Pos2::new(rect.center().x, rect.top()), Vec2::new(12.0, 4.5)),
                (
                    Pos2::new(rect.center().x, rect.bottom()),
                    Vec2::new(12.0, 4.5),
                ),
                (Pos2::new(rect.left(), rect.center().y), Vec2::new(4.5, 12.0)),
                (
                    Pos2::new(rect.right(), rect.center().y),
                    Vec2::new(4.5, 12.0),
                ),
            ];
            for (pt, sz) in mid_edges {
                painter.rect(
                    Rect::from_center_size(pt, sz),
                    CornerRadius::same(2),
                    handle_fill,
                    handle_stroke,
                    StrokeKind::Middle,
                );
            }
        }
    }
}

/// Show the interactive 8-Handle Panel Editor Modal.
/// Returns `true` if the modal should be closed.
pub fn show_panel_editor_modal(
    ctx: &egui::Context,
    state: &mut PanelEditorState,
    crop_fetcher: CropFetcher<'_>,
    actions: &mut Vec<ReaderAction>,
) -> bool {
    let mut should_close = false;
    let dark = ctx.global_style().visuals.dark_mode;
    let pal = palette(dark);
    let screen = ctx.content_rect();

    let modal_w = (screen.width() * 0.94)
        .min(1120.0)
        .max(520.0_f32.min((screen.width() - 16.0).max(240.0)));
    let modal_h = (screen.height() * 0.90)
        .min(820.0)
        .max(400.0_f32.min((screen.height() - 16.0).max(240.0)));

    let (all_nav, nav_figures) = state.nav_figures();
    let cur_key = fig_key(&state.figure);
    let nav_index = nav_figures
        .iter()
        .position(|f| fig_key(f) == cur_key)
        .unwrap_or(0);
    let flagged_count = all_nav
        .iter()
        .filter(|f| f.needs_ai_refine && !f.source_is_supplement)
        .count();
    let any_flagged_nav = all_nav.iter().any(|f| {
        (f.needs_ai_refine && !f.source_is_supplement)
            || state.initial_flagged_keys.contains(&fig_key(f))
    });

    // Global keyboard shortcuts when not typing in a text field
    let typing = ctx.egui_wants_keyboard_input();
    if !typing {
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Z)) {
            state.undo();
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::O)) {
            state.show_overlay = !state.show_overlay;
        }
        if nav_figures.len() > 1 {
            let step: Option<isize> =
                if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowLeft)) {
                    Some(-1)
                } else if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowRight)) {
                    Some(1)
                } else {
                    None
                };
            if let Some(delta) = step {
                state.flush_dirty_before_switch(actions);
                let next_idx =
                    ((nav_index as isize + delta).rem_euclid(nav_figures.len() as isize)) as usize;
                state.load_figure(nav_figures[next_idx].clone());
            }
        }
    }

    let modal_frame = Frame::NONE
        .fill(pal.bg_surface)
        .stroke(Stroke::new(1.0, pal.border_strong))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(0))
        .shadow(Shadow {
            offset: [0, 12],
            blur: 30,
            spread: 0,
            color: Color32::from_black_alpha(if dark { 150 } else { 96 }),
        });

    let modal_resp = Modal::new(Id::new("litreader_panel_editor_modal"))
        .backdrop_color(Color32::from_black_alpha(145))
        .frame(modal_frame)
        .show(ctx, |ui| {
            ui.set_min_size(vec2(modal_w, modal_h));
            ui.set_max_size(vec2(modal_w, modal_h));
            ui.spacing_mut().item_spacing = Vec2::ZERO;

            let modal_origin = ui.cursor().min;
            let modal_rect = Rect::from_min_size(modal_origin, vec2(modal_w, modal_h));

            // ==================== 1-ROW HEADER BAR (44px, NEVER CLIPPED) ====================
            let header_h = 44.0;
            let (header_rect, _) = ui.allocate_exact_size(vec2(modal_w, header_h), Sense::hover());
            ui.painter().rect_filled(
                header_rect,
                CornerRadius {
                    nw: 12,
                    ne: 12,
                    sw: 0,
                    se: 0,
                },
                pal.bg_subtle,
            );
            ui.painter().line_segment(
                [
                    pos2(header_rect.left(), header_rect.bottom() - 0.5),
                    pos2(header_rect.right(), header_rect.bottom() - 0.5),
                ],
                Stroke::new(1.0, pal.border),
            );

            let hdr_inner = header_rect.shrink2(vec2(12.0, 0.0));
            let mut hdr_ui = ui.new_child(
                UiBuilder::new()
                    .max_rect(hdr_inner)
                    .layout(Layout::right_to_left(Align::Center)),
            );
            hdr_ui.set_clip_rect(hdr_inner);
            hdr_ui.spacing_mut().item_spacing.x = 6.0;

            // Right side controls laid out first so they NEVER wrap or clip off-screen
            if icons::close_x_button(&mut hdr_ui, 26.0, "Close (Esc)").clicked() {
                should_close = true;
            }

            if icons::icon_button_styled(
                &mut hdr_ui,
                Icon::Save,
                "Save",
                26.0,
                13.0,
                pal.accent,
                Color32::WHITE,
                Stroke::NONE,
                false,
            )
            .on_hover_text("Save panel boundaries and close")
            .clicked()
            {
                let saved_panels = strip_blank_panels(&state.panels);
                let updated_bbox = state.figure_bbox_dirty.then_some(state.figure_bbox);
                actions.push(ReaderAction::SavePanelOverrides {
                    paper_id: state.figure.source_paper_id.clone(),
                    figure_id: state.figure.id.clone(),
                    panels: saved_panels.clone(),
                    figure_bbox: updated_bbox,
                });
                let mut updated_fig = state.figure.clone();
                updated_fig.panels = saved_panels;
                if let Some(b) = updated_bbox {
                    updated_fig.bbox = b;
                }
                updated_fig.needs_ai_refine = false;
                state.sync_figure_into_list(updated_fig);
                state.dirty = false;
                state.figure_bbox_dirty = false;
                should_close = true;
            }

            if icons::icon_button_styled(
                &mut hdr_ui,
                Icon::RotateCcw,
                "Reset Auto",
                26.0,
                12.5,
                pal.bg_surface,
                pal.text_primary,
                Stroke::new(1.0, pal.border_strong),
                false,
            )
            .on_hover_text("Discard manual overrides and restore automatic detection")
            .clicked()
            {
                actions.push(ReaderAction::ResetPanelOverrides {
                    paper_id: state.figure.source_paper_id.clone(),
                    figure_id: state.figure.id.clone(),
                });
            }

            if state.vlm_available && state.edit_mode == EditorMode::Panels {
                if icons::icon_button_styled(
                    &mut hdr_ui,
                    Icon::Sparkles,
                    "AI Refine",
                    26.0,
                    12.5,
                    pal.bg_surface,
                    pal.accent,
                    Stroke::new(1.0, pal.border_strong),
                    false,
                )
                .on_hover_text("Refine panel boxes using OpenAI Vision")
                .clicked()
                {
                    actions.push(ReaderAction::VlmRefineFigure {
                        paper_id: state.figure.source_paper_id.clone(),
                        figure_id: state.figure.id.clone(),
                    });
                    state.status_msg = Some("Running AI Vision refinement...".to_string());
                }
            }

            if !state.history.is_empty()
                && icons::icon_button_styled(
                    &mut hdr_ui,
                    Icon::Undo,
                    "Undo",
                    26.0,
                    12.5,
                    pal.bg_surface,
                    pal.text_primary,
                    Stroke::new(1.0, pal.border_strong),
                    false,
                )
                .on_hover_text("Undo last edit (Ctrl+Z)")
                .clicked()
            {
                state.undo();
            }

            let ov_icon = if state.show_overlay {
                Icon::Eye
            } else {
                Icon::EyeOff
            };
            let ov_fill = if state.show_overlay {
                pal.accent_soft(dark)
            } else {
                pal.bg_surface
            };
            let ov_fg = if state.show_overlay {
                pal.accent
            } else {
                pal.text_secondary
            };
            let ov_stroke = Stroke::new(
                1.0,
                if state.show_overlay {
                    pal.accent
                } else {
                    pal.border_strong
                },
            );
            if icons::icon_button_styled(
                &mut hdr_ui,
                ov_icon,
                "Overlay",
                26.0,
                13.0,
                ov_fill,
                ov_fg,
                ov_stroke,
                false,
            )
            .on_hover_text("Toggle box overlay visibility (O)")
            .clicked()
            {
                state.show_overlay = !state.show_overlay;
            }

            // Left side controls in the remaining horizontal space
            let rem_left = hdr_ui.available_rect_before_wrap();
            let left_rect = Rect::from_min_max(
                rem_left.min,
                pos2((rem_left.max.x - 8.0).max(rem_left.min.x), rem_left.max.y),
            );
            let mut left_ui = hdr_ui.new_child(
                UiBuilder::new()
                    .max_rect(left_rect)
                    .layout(Layout::left_to_right(Align::Center)),
            );
            left_ui.set_clip_rect(left_rect);
            left_ui.spacing_mut().item_spacing.x = 6.0;

            // Segmented mode tabs: Panels | Full Figure
            let panels_active = state.edit_mode == EditorMode::Panels;
            Frame::NONE
                .fill(pal.bg_app)
                .stroke(Stroke::new(1.0, pal.border))
                .corner_radius(CornerRadius::same(7))
                .inner_margin(Margin::same(2))
                .show(&mut left_ui, |ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    if icons::icon_button_styled(
                        ui,
                        Icon::LayoutGrid,
                        "Panels",
                        24.0,
                        12.5,
                        if panels_active {
                            pal.accent
                        } else {
                            Color32::TRANSPARENT
                        },
                        if panels_active {
                            Color32::WHITE
                        } else {
                            pal.text_secondary
                        },
                        Stroke::NONE,
                        !panels_active,
                    )
                    .clicked()
                    {
                        state.edit_mode = EditorMode::Panels;
                        state.active_edit = None;
                        state.draw_drag = None;
                    }
                    if icons::icon_button_styled(
                        ui,
                        Icon::Crop,
                        "Full Figure",
                        24.0,
                        12.5,
                        if !panels_active {
                            pal.accent
                        } else {
                            Color32::TRANSPARENT
                        },
                        if !panels_active {
                            Color32::WHITE
                        } else {
                            pal.text_secondary
                        },
                        Stroke::NONE,
                        panels_active,
                    )
                    .clicked()
                    {
                        state.edit_mode = EditorMode::FullFigure;
                        state.active_edit = None;
                        state.draw_drag = None;
                    }
                });

            // Figure Navigation (Prev / ComboBox / Next / Counter)
            let show_scope_toggle = any_flagged_nav && all_nav.len() > 1;
            if nav_figures.len() > 1 {
                if icons::icon_only_colored(
                    &mut left_ui,
                    Icon::ChevronLeft,
                    vec2(24.0, 26.0),
                    pal.text_secondary,
                    pal.bg_surface,
                    Stroke::new(1.0, pal.border_strong),
                    "Previous figure (Left Arrow)",
                )
                .clicked()
                {
                    state.flush_dirty_before_switch(actions);
                    let prev = (nav_index + nav_figures.len() - 1) % nav_figures.len();
                    state.load_figure(nav_figures[prev].clone());
                }

                let reserve_after = 24.0
                    + 42.0
                    + if show_scope_toggle { 150.0 } else { 0.0 }
                    + if state.dirty { 64.0 } else { 0.0 };
                let combo_w = (left_ui.available_width() - reserve_after).clamp(96.0, 200.0);
                let sel_txt = format!("{} (p. {})", state.figure.label, state.figure.page);
                ComboBox::from_id_salt("panel_editor_fig_select")
                    .selected_text(RichText::new(sel_txt).strong().size(12.0))
                    .width(combo_w)
                    .truncate()
                    .show_ui(&mut left_ui, |ui| {
                        for f in &nav_figures {
                            let k = fig_key(f);
                            let is_cur = k == cur_key;
                            let still_flagged = f.needs_ai_refine && !f.source_is_supplement;
                            let was_flagged = state.initial_flagged_keys.contains(&k);
                            let suffix = if still_flagged {
                                " [!]"
                            } else if was_flagged {
                                " [ok]"
                            } else {
                                ""
                            };
                            let lbl = format!("{} (p. {}){}", f.label, f.page, suffix);
                            if ui.selectable_label(is_cur, lbl).clicked() && !is_cur {
                                state.flush_dirty_before_switch(actions);
                                state.load_figure(f.clone());
                            }
                        }
                    });

                if icons::icon_only_colored(
                    &mut left_ui,
                    Icon::ChevronRight,
                    vec2(24.0, 26.0),
                    pal.text_secondary,
                    pal.bg_surface,
                    Stroke::new(1.0, pal.border_strong),
                    "Next figure (Right Arrow)",
                )
                .clicked()
                {
                    state.flush_dirty_before_switch(actions);
                    let next = (nav_index + 1) % nav_figures.len();
                    state.load_figure(nav_figures[next].clone());
                }

                left_ui.label(
                    RichText::new(format!("{} / {}", nav_index + 1, nav_figures.len()))
                        .size(11.5)
                        .color(pal.text_muted),
                );
            } else {
                left_ui.add(
                    egui::Label::new(
                        RichText::new(format!("{} (p. {})", state.figure.label, state.figure.page))
                            .strong()
                            .size(13.0)
                            .color(pal.text_primary),
                    )
                    .truncate(),
                );
            }

            // Conditional Flagged (N) | All (M) toggle
            if show_scope_toggle {
                Frame::NONE
                    .fill(pal.bg_app)
                    .stroke(Stroke::new(1.0, pal.border))
                    .corner_radius(CornerRadius::same(7))
                    .inner_margin(Margin::same(2))
                    .show(&mut left_ui, |ui| {
                        ui.spacing_mut().item_spacing.x = 2.0;
                        let flg_fill = if state.flagged_only {
                            Color32::from_rgba_unmultiplied(
                                pal.warning.r(),
                                pal.warning.g(),
                                pal.warning.b(),
                                if dark { 52 } else { 36 },
                            )
                        } else {
                            Color32::TRANSPARENT
                        };
                        let flg_fg = if state.flagged_only {
                            pal.warning
                        } else {
                            pal.text_secondary
                        };
                        if icons::icon_button_styled(
                            ui,
                            Icon::AlertTriangle,
                            &format!("Flagged ({flagged_count})"),
                            22.0,
                            11.5,
                            flg_fill,
                            flg_fg,
                            Stroke::NONE,
                            !state.flagged_only,
                        )
                        .clicked()
                        {
                            state.flagged_only = true;
                        }

                        let all_btn = egui::Button::new(
                            RichText::new(format!("All ({})", all_nav.len()))
                                .size(11.5)
                                .color(if !state.flagged_only {
                                    pal.accent
                                } else {
                                    pal.text_secondary
                                }),
                        )
                        .fill(if !state.flagged_only {
                            pal.accent_soft(dark)
                        } else {
                            Color32::TRANSPARENT
                        })
                        .stroke(Stroke::NONE)
                        .corner_radius(CornerRadius::same(5))
                        .min_size(vec2(0.0, 22.0));
                        if ui.add(all_btn).clicked() {
                            state.flagged_only = false;
                        }
                    });
            }

            if state.dirty {
                pill_badge(
                    &mut left_ui,
                    "Unsaved",
                    pal.warning,
                    Color32::from_rgba_unmultiplied(
                        pal.warning.r(),
                        pal.warning.g(),
                        pal.warning.b(),
                        if dark { 42 } else { 30 },
                    ),
                );
            }

            // ==================== OPTIONAL INLINE ERROR / STATUS STRIP ====================
            let status_strip_h = if state.error_msg.is_some() || state.status_msg.is_some() {
                26.0
            } else {
                0.0
            };
            if let Some(err) = state.error_msg.clone() {
                let (srect, _) = ui.allocate_exact_size(vec2(modal_w, status_strip_h), Sense::hover());
                ui.painter().rect_filled(
                    srect,
                    CornerRadius::ZERO,
                    Color32::from_rgba_unmultiplied(pal.danger.r(), pal.danger.g(), pal.danger.b(), if dark { 38 } else { 22 }),
                );
                ui.painter().line_segment(
                    [pos2(srect.left(), srect.bottom() - 0.5), pos2(srect.right(), srect.bottom() - 0.5)],
                    Stroke::new(1.0, pal.border),
                );
                let mut sui = ui.new_child(
                    UiBuilder::new()
                        .max_rect(srect.shrink2(vec2(12.0, 0.0)))
                        .layout(Layout::left_to_right(Align::Center)),
                );
                sui.spacing_mut().item_spacing.x = 6.0;
                icons::draw_icon(&mut sui, Icon::AlertCircle, 13.0, pal.danger);
                sui.add(egui::Label::new(RichText::new(err).size(11.5).color(pal.danger)).truncate());
            } else if let Some(msg) = state.status_msg.clone() {
                let (srect, _) = ui.allocate_exact_size(vec2(modal_w, status_strip_h), Sense::hover());
                ui.painter().rect_filled(
                    srect,
                    CornerRadius::ZERO,
                    Color32::from_rgba_unmultiplied(pal.panel.r(), pal.panel.g(), pal.panel.b(), if dark { 34 } else { 20 }),
                );
                ui.painter().line_segment(
                    [pos2(srect.left(), srect.bottom() - 0.5), pos2(srect.right(), srect.bottom() - 0.5)],
                    Stroke::new(1.0, pal.border),
                );
                let mut sui = ui.new_child(
                    UiBuilder::new()
                        .max_rect(srect.shrink2(vec2(12.0, 0.0)))
                        .layout(Layout::left_to_right(Align::Center)),
                );
                sui.spacing_mut().item_spacing.x = 6.0;
                icons::draw_icon(&mut sui, Icon::CheckCircle, 13.0, pal.panel);
                sui.add(egui::Label::new(RichText::new(msg).size(11.5).color(pal.panel)).truncate());
            }

            // ==================== MODAL BODY: CANVAS COLUMN + 1PX DIVIDER + SIDEBAR COLUMN ====================
            let sidebar_w = 270.0_f32.min((modal_w * 0.38).max(220.0));
            let canvas_col_w = (modal_w - sidebar_w - 1.0).max(260.0);
            let body_h = (modal_h - header_h - status_strip_h).max(200.0);

            let suspect_reason_map =
                build_suspect_reason_map(&state.active_suspect_panels, &state.active_refine_issues);

            let selected_is_blank = state
                .selected_id
                .as_deref()
                .and_then(|id| state.panels.iter().find(|p| p.panel.id == id))
                .is_some_and(|p| p.is_blank);
            let is_drawing_new = state.edit_mode == EditorMode::Panels
                && (!state.new_label.trim().is_empty() || selected_is_blank);

            let mut stage_was_hovered = false;

            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing = Vec2::ZERO;

                // ---------- LEFT: HIGH-RES GPU FIGURE / PAGE CANVAS COLUMN ----------
                ui.allocate_ui_with_layout(
                    vec2(canvas_col_w, body_h),
                    Layout::top_down(Align::Center),
                    |ui| {
                        ui.set_min_size(vec2(canvas_col_w, body_h));
                        ui.set_max_size(vec2(canvas_col_w, body_h));

                        let stage_bbox = match state.edit_mode {
                            EditorMode::Panels => state.figure_bbox,
                            EditorMode::FullFigure => [0.0, 0.0, 1.0, 1.0],
                        };
                        let stage_dpi = match state.edit_mode {
                            EditorMode::Panels => 225.0,
                            EditorMode::FullFigure => 150.0,
                        };
                        let tex = crop_fetcher(
                            &state.figure.source_paper_id,
                            state.figure.page,
                            stage_bbox,
                            stage_dpi,
                        );

                        let pw = if state.figure.page_width > 1.0 {
                            state.figure.page_width
                        } else {
                            612.0
                        };
                        let ph = if state.figure.page_height > 1.0 {
                            state.figure.page_height
                        } else {
                            792.0
                        };
                        let aspect = if let Some(t) = tex.as_ref() {
                            let s = t.size_vec2();
                            if s.y > 0.0 {
                                s.x / s.y
                            } else {
                                1.0
                            }
                        } else {
                            let bw = ((stage_bbox[2] - stage_bbox[0]) * pw).max(10.0);
                            let bh = ((stage_bbox[3] - stage_bbox[1]) * ph).max(10.0);
                            (bw / bh).clamp(0.15, 6.0)
                        };

                        let (outer_rect, _) =
                            ui.allocate_exact_size(vec2(canvas_col_w, body_h), Sense::hover());
                        let canvas_bg = if dark {
                            Color32::from_rgb(0x09, 0x0e, 0x1a)
                        } else {
                            Color32::from_rgb(0xe2, 0xe8, 0xf0)
                        };
                        let painter = ui.painter_at(outer_rect);
                        painter.rect_filled(
                            outer_rect,
                            CornerRadius {
                                nw: 0,
                                ne: 0,
                                sw: 12,
                                se: 0,
                            },
                            canvas_bg,
                        );

                        let fitted = fit_to_box(
                            aspect,
                            (canvas_col_w - 28.0).max(120.0),
                            (body_h - 28.0).max(120.0),
                        );
                        let stage_rect = Rect::from_center_size(outer_rect.center(), fitted);
                        let stage_resp = ui.interact(
                            stage_rect.expand(10.0),
                            Id::new("panel_editor_canvas_stage"),
                            Sense::click_and_drag(),
                        );

                        painter.rect_filled(stage_rect, CornerRadius::same(4), Color32::WHITE);
                        if let Some(t) = tex.as_ref() {
                            painter.image(
                                t.id(),
                                stage_rect,
                                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                                Color32::WHITE,
                            );
                        } else {
                            painter.text(
                                stage_rect.center(),
                                Align2::CENTER_CENTER,
                                "Rendering high-resolution figure...",
                                FontId::new(13.0, FontFamily::Proportional),
                                pal.text_muted,
                            );
                        }
                        painter.rect_stroke(
                            stage_rect,
                            CornerRadius::same(4),
                            Stroke::new(1.0, pal.border_strong),
                            StrokeKind::Outside,
                        );

                        let rel_to_screen = |rel: [f32; 4]| -> Rect {
                            Rect::from_min_max(
                                Pos2::new(
                                    stage_rect.left() + rel[0] * stage_rect.width(),
                                    stage_rect.top() + rel[1] * stage_rect.height(),
                                ),
                                Pos2::new(
                                    stage_rect.left() + rel[2] * stage_rect.width(),
                                    stage_rect.top() + rel[3] * stage_rect.height(),
                                ),
                            )
                        };
                        let screen_to_rel_pt = |pt: Pos2| -> Pos2 {
                            Pos2::new(
                                ((pt.x - stage_rect.left()) / stage_rect.width().max(1.0))
                                    .clamp(0.0, 1.0),
                                ((pt.y - stage_rect.top()) / stage_rect.height().max(1.0))
                                    .clamp(0.0, 1.0),
                            )
                        };

                        // ---------- POINTER INTERACTION ----------
                        let any_popup_open = egui::Popup::is_any_open(ctx);
                        let hover_pos = ctx.input(|i| i.pointer.hover_pos());
                        let latest_pos = ctx.input(|i| i.pointer.latest_pos());
                        let primary_pressed = ctx.input(|i| i.pointer.primary_pressed());
                        let primary_down = ctx.input(|i| i.pointer.primary_down());
                        let primary_released = ctx.input(|i| i.pointer.primary_released());
                        let shift_down = ctx.input(|i| i.modifiers.shift);

                        // Hover detection & drag initiation inside stage (guarded against open popups!)
                        if state.active_edit.is_none() && state.draw_drag.is_none() {
                            if !any_popup_open && stage_resp.hovered() {
                                stage_was_hovered = true;
                                if let Some(ppos) = hover_pos {
                                    match state.edit_mode {
                                        EditorMode::Panels => {
                                            let can_draw_panel = is_drawing_new
                                                || (shift_down && state.selected_id.is_some());
                                            if can_draw_panel {
                                                state.hovered_id = None;
                                                ctx.set_cursor_icon(CursorIcon::Crosshair);
                                                if primary_pressed && stage_rect.contains(ppos) {
                                                    let rp = screen_to_rel_pt(ppos);
                                                    state.draw_drag = Some((rp, rp));
                                                }
                                            } else if state.show_overlay {
                                                // Hit test handles: selected resize > any resize > selected move > smallest box
                                                let mut hit: Option<(String, HandleDir, f32)> = None;
                                                for item in state.panels.iter().filter(|p| !p.is_blank) {
                                                    let rel = page_to_rel_with_box(
                                                        state.figure_bbox,
                                                        item.panel.bbox,
                                                    );
                                                    let srect = rel_to_screen(rel);
                                                    if let Some(dir) = hit_test_box_handles(srect, ppos) {
                                                        let is_sel = state.selected_id.as_deref()
                                                            == Some(item.panel.id.as_str());
                                                        let is_resize = dir != HandleDir::Move;
                                                        let score = if is_sel && is_resize {
                                                            -1000.0
                                                        } else if is_resize {
                                                            -500.0
                                                        } else if is_sel {
                                                            -100.0
                                                        } else {
                                                            srect.area()
                                                        };
                                                        if hit.as_ref().is_none_or(|(_, _, bs)| score < *bs)
                                                        {
                                                            hit = Some((item.panel.id.clone(), dir, score));
                                                        }
                                                    }
                                                }

                                                if let Some((pid, dir, _)) = hit {
                                                    state.hovered_id = Some(pid.clone());
                                                    ctx.set_cursor_icon(dir.hover_cursor_icon());
                                                    if primary_pressed {
                                                        state.selected_id = Some(pid.clone());
                                                        if let Some(item) = state
                                                            .panels
                                                            .iter()
                                                            .find(|p| p.panel.id == pid)
                                                        {
                                                            state.active_edit = Some(ActiveBoxEdit {
                                                                is_figure: false,
                                                                panel_id: Some(pid),
                                                                dir,
                                                                start_pointer: ppos,
                                                                orig_rel: page_to_rel_with_box(
                                                                    state.figure_bbox,
                                                                    item.panel.bbox,
                                                                ),
                                                                moved: false,
                                                            });
                                                        }
                                                    }
                                                } else {
                                                    state.hovered_id = None;
                                                    // Plain click on empty canvas simply deselects (never creates stray panels!)
                                                    if primary_pressed && stage_rect.contains(ppos) {
                                                        state.selected_id = None;
                                                    }
                                                }
                                            }
                                        }
                                        EditorMode::FullFigure => {
                                            let fig_rect = rel_to_screen(state.figure_bbox);
                                            let hit_dir = if !shift_down && state.show_overlay {
                                                hit_test_box_handles(fig_rect, ppos)
                                            } else {
                                                None
                                            };
                                            if let Some(dir) = hit_dir {
                                                ctx.set_cursor_icon(dir.hover_cursor_icon());
                                                if primary_pressed {
                                                    state.active_edit = Some(ActiveBoxEdit {
                                                        is_figure: true,
                                                        panel_id: None,
                                                        dir,
                                                        start_pointer: ppos,
                                                        orig_rel: state.figure_bbox,
                                                        moved: false,
                                                    });
                                                }
                                            } else if stage_rect.contains(ppos) {
                                                ctx.set_cursor_icon(CursorIcon::Crosshair);
                                                if primary_pressed {
                                                    let rp = screen_to_rel_pt(ppos);
                                                    state.draw_drag = Some((rp, rp));
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        // Continue active 8-handle resize / move drag (uses latest_pos so drag never stalls near edges!)
                        if let Some(mut edit) = state.active_edit.take() {
                            ctx.set_cursor_icon(edit.dir.cursor_icon());
                            if primary_down {
                                if let Some(ppos) = latest_pos {
                                    let dist = ppos.distance(edit.start_pointer);
                                    if !edit.moved && dist > 2.0 {
                                        edit.moved = true;
                                        state.push_history(None);
                                        if let Some(pid) = edit.panel_id.as_ref() {
                                            state.resolved_ids.insert(pid.clone());
                                        }
                                    }
                                    if edit.moved {
                                        let dx = (ppos.x - edit.start_pointer.x)
                                            / stage_rect.width().max(1.0);
                                        let dy = (ppos.y - edit.start_pointer.y)
                                            / stage_rect.height().max(1.0);
                                        let min_sz = if edit.is_figure {
                                            MIN_FIG_BOX_REL
                                        } else {
                                            MIN_BOX_REL
                                        };
                                        let next_rel = apply_handle_drag(
                                            edit.orig_rel,
                                            edit.dir,
                                            dx,
                                            dy,
                                            min_sz,
                                        );
                                        if edit.is_figure {
                                            state.figure_bbox = next_rel;
                                            state.figure_bbox_dirty = true;
                                        } else if let Some(pid) = edit.panel_id.as_deref() {
                                            let next_page_box =
                                                rel_to_page_with_box(state.figure_bbox, next_rel);
                                            if let Some(item) = state
                                                .panels
                                                .iter_mut()
                                                .find(|p| p.panel.id == pid)
                                            {
                                                item.panel.bbox = next_page_box;
                                                item.panel.detection_method = "manual".to_string();
                                                item.panel.confidence = 1.0;
                                                item.is_blank = false;
                                            }
                                        }
                                    }
                                }
                                state.active_edit = Some(edit);
                            }
                        }

                        // Continue drag-to-draw new panel or full figure bbox (uses latest_pos!)
                        if let Some((start_rel, mut curr_rel)) = state.draw_drag.take() {
                            ctx.set_cursor_icon(CursorIcon::Crosshair);
                            if let Some(ppos) = latest_pos {
                                curr_rel = screen_to_rel_pt(ppos);
                            }
                            if primary_down && !primary_released {
                                state.draw_drag = Some((start_rel, curr_rel));
                            } else {
                                let rx0 = start_rel.x.min(curr_rel.x);
                                let ry0 = start_rel.y.min(curr_rel.y);
                                let rx1 = start_rel.x.max(curr_rel.x);
                                let ry1 = start_rel.y.max(curr_rel.y);
                                let rw = rx1 - rx0;
                                let rh = ry1 - ry0;

                                match state.edit_mode {
                                    EditorMode::FullFigure => {
                                        if rw >= MIN_FIG_BOX_REL && rh >= MIN_FIG_BOX_REL {
                                            state.push_history(None);
                                            state.figure_bbox = [
                                                round5(rx0),
                                                round5(ry0),
                                                round5(rx1),
                                                round5(ry1),
                                            ];
                                            state.figure_bbox_dirty = true;
                                            state.show_overlay = true;
                                        }
                                    }
                                    EditorMode::Panels => {
                                        if rw >= MIN_BOX_REL && rh >= MIN_BOX_REL {
                                            let page_box = rel_to_page_with_box(
                                                state.figure_bbox,
                                                [rx0, ry0, rx1, ry1],
                                            );
                                            let trimmed_new = state.new_label.trim().to_string();
                                            if !trimmed_new.is_empty() {
                                                state.push_history(None);
                                                let nl = trimmed_new.to_ascii_lowercase();
                                                if let Some(existing) =
                                                    state.panels.iter_mut().find(|p| {
                                                        p.is_blank
                                                            && p.panel
                                                                .norm_label
                                                                .to_ascii_lowercase()
                                                                == nl
                                                    })
                                                {
                                                    existing.panel.label = trimmed_new;
                                                    existing.panel.norm_label = nl;
                                                    existing.panel.bbox = page_box;
                                                    existing.panel.detection_method =
                                                        "manual".to_string();
                                                    existing.panel.confidence = 1.0;
                                                    existing.is_blank = false;
                                                    let id = existing.panel.id.clone();
                                                    state.resolved_ids.insert(id.clone());
                                                    state.selected_id = Some(id);
                                                } else {
                                                    let seq = state.next_manual_seq;
                                                    state.next_manual_seq += 1;
                                                    let id = format!(
                                                        "{}_{}_{}",
                                                        state.figure.id, nl, seq
                                                    );
                                                    state.panels.push(EditorPanelItem {
                                                        panel: PanelData {
                                                            id: id.clone(),
                                                            label: trimmed_new,
                                                            norm_label: nl,
                                                            bbox: page_box,
                                                            label_bbox: None,
                                                            subcaption: String::new(),
                                                            detection_method: "manual".to_string(),
                                                            confidence: 1.0,
                                                            mention_ids: Vec::new(),
                                                        },
                                                        is_blank: false,
                                                    });
                                                    state.resolved_ids.insert(id.clone());
                                                    state.selected_id = Some(id);
                                                }
                                                state.new_label.clear();
                                            } else if let Some(sel_id) = state.selected_id.clone() {
                                                state.push_history(None);
                                                if let Some(item) = state
                                                    .panels
                                                    .iter_mut()
                                                    .find(|p| p.panel.id == sel_id)
                                                {
                                                    item.panel.bbox = page_box;
                                                    item.panel.detection_method =
                                                        "manual".to_string();
                                                    item.panel.confidence = 1.0;
                                                    item.is_blank = false;
                                                    state.resolved_ids.insert(sel_id);
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        // ---------- PAINT OVERLAYS ----------
                        if state.show_overlay {
                            match state.edit_mode {
                                EditorMode::Panels => {
                                    // Draw unselected panels first, selected panel last on top
                                    let mut draw_order: Vec<&EditorPanelItem> =
                                        state.panels.iter().filter(|p| !p.is_blank).collect();
                                    draw_order.sort_by_key(|p| {
                                        usize::from(
                                            state.selected_id.as_deref()
                                                == Some(p.panel.id.as_str()),
                                        )
                                    });

                                    for item in draw_order {
                                        let rel =
                                            page_to_rel_with_box(state.figure_bbox, item.panel.bbox);
                                        let rect = rel_to_screen(rel);
                                        let is_sel = state.selected_id.as_deref()
                                            == Some(item.panel.id.as_str());
                                        let is_hov = state.hovered_id.as_deref()
                                            == Some(item.panel.id.as_str());
                                        let nl = item.panel.norm_label.trim().to_ascii_lowercase();
                                        let is_suspect = !state.resolved_ids.contains(&item.panel.id)
                                            && suspect_reason_map.contains_key(&nl);

                                        let border_col = if is_sel {
                                            pal.accent
                                        } else if is_suspect {
                                            pal.warning
                                        } else {
                                            pal.panel
                                        };
                                        let fill_alpha = if is_sel {
                                            34
                                        } else if is_hov {
                                            24
                                        } else if is_suspect {
                                            22
                                        } else {
                                            11
                                        };
                                        let fill_col = Color32::from_rgba_unmultiplied(
                                            border_col.r(),
                                            border_col.g(),
                                            border_col.b(),
                                            fill_alpha,
                                        );
                                        paint_editable_box(
                                            &painter,
                                            rect,
                                            &item.panel.label,
                                            border_col,
                                            fill_col,
                                            border_col,
                                            is_sel,
                                            is_hov,
                                        );
                                    }
                                }
                                EditorMode::FullFigure => {
                                    let fig_rect = rel_to_screen(state.figure_bbox);
                                    // Dark scrim outside the crop rectangle
                                    let scrim = Color32::from_rgba_unmultiplied(15, 23, 42, 112);
                                    if fig_rect.top() > stage_rect.top() {
                                        painter.rect_filled(
                                            Rect::from_min_max(
                                                stage_rect.min,
                                                pos2(stage_rect.right(), fig_rect.top()),
                                            ),
                                            CornerRadius::ZERO,
                                            scrim,
                                        );
                                    }
                                    if fig_rect.bottom() < stage_rect.bottom() {
                                        painter.rect_filled(
                                            Rect::from_min_max(
                                                pos2(stage_rect.left(), fig_rect.bottom()),
                                                stage_rect.max,
                                            ),
                                            CornerRadius::ZERO,
                                            scrim,
                                        );
                                    }
                                    if fig_rect.left() > stage_rect.left() {
                                        painter.rect_filled(
                                            Rect::from_min_max(
                                                pos2(stage_rect.left(), fig_rect.top()),
                                                pos2(fig_rect.left(), fig_rect.bottom()),
                                            ),
                                            CornerRadius::ZERO,
                                            scrim,
                                        );
                                    }
                                    if fig_rect.right() < stage_rect.right() {
                                        painter.rect_filled(
                                            Rect::from_min_max(
                                                pos2(fig_rect.right(), fig_rect.top()),
                                                pos2(stage_rect.right(), fig_rect.bottom()),
                                            ),
                                            CornerRadius::ZERO,
                                            scrim,
                                        );
                                    }

                                    paint_editable_box(
                                        &painter,
                                        fig_rect,
                                        &state.figure.label,
                                        pal.accent,
                                        Color32::from_rgba_unmultiplied(
                                            pal.accent.r(),
                                            pal.accent.g(),
                                            pal.accent.b(),
                                            18,
                                        ),
                                        pal.accent,
                                        true,
                                        true,
                                    );
                                }
                            }
                        }

                        // Active drag-draw rubberband rectangle
                        if let Some((s, c)) = state.draw_drag {
                            let r = rel_to_screen([
                                s.x.min(c.x),
                                s.y.min(c.y),
                                s.x.max(c.x),
                                s.y.max(c.y),
                            ]);
                            painter.rect(
                                r,
                                CornerRadius::same(2),
                                Color32::from_rgba_unmultiplied(79, 70, 229, 52),
                                Stroke::new(2.0, pal.accent),
                                StrokeKind::Inside,
                            );
                        }
                    },
                );

                // ---------- 1PX VERTICAL DIVIDER ----------
                let (div_rect, _) = ui.allocate_exact_size(vec2(1.0, body_h), Sense::hover());
                ui.painter()
                    .rect_filled(div_rect, CornerRadius::ZERO, pal.border);

                // ---------- RIGHT SIDEBAR COLUMN (STRICT TOP-DOWN LAYOUT!) ----------
                ui.allocate_ui_with_layout(
                    vec2(sidebar_w, body_h),
                    Layout::top_down(Align::Min),
                    |ui| {
                        ui.set_min_size(vec2(sidebar_w, body_h));
                        ui.set_max_size(vec2(sidebar_w, body_h));
                        ui.set_max_width(sidebar_w);

                        let sb_bg_rect = Rect::from_min_size(ui.cursor().min, vec2(sidebar_w, body_h));
                        ui.painter().rect_filled(
                            sb_bg_rect,
                            CornerRadius {
                                nw: 0,
                                ne: 0,
                                sw: 0,
                                se: 12,
                            },
                            pal.bg_surface,
                        );

                        let inner_w = (sidebar_w - 20.0).max(160.0);
                        let inner_h = (body_h - 20.0).max(120.0);

                        Frame::NONE
                            .inner_margin(Margin::same(10))
                            .show(ui, |ui| {
                                ui.set_min_size(vec2(inner_w, inner_h));
                                ui.set_max_size(vec2(inner_w, inner_h));
                                ui.spacing_mut().item_spacing = vec2(6.0, 5.0);

                                ui.vertical(|ui| {
                                    ui.set_width(inner_w);

                                    match state.edit_mode {
                                        EditorMode::Panels => {
                                            ui.label(
                                                RichText::new(format!(
                                                    "Panels ({})",
                                                    state.panels.len()
                                                ))
                                                .strong()
                                                .size(12.5)
                                                .color(pal.text_primary),
                                            );

                                            // Add new panel row
                                            ui.horizontal(|ui| {
                                                ui.spacing_mut().item_spacing.x = 5.0;
                                                let te = ui.add(
                                                    TextEdit::singleline(&mut state.new_label)
                                                        .desired_width((inner_w - 32.0).max(80.0))
                                                        .hint_text("Add panel (e.g. f)"),
                                                );
                                                let add_enter = te.lost_focus()
                                                    && ui.input(|i| i.key_pressed(Key::Enter));
                                                let add_btn = icons::icon_only_colored(
                                                    ui,
                                                    Icon::Plus,
                                                    vec2(26.0, 24.0),
                                                    Color32::WHITE,
                                                    pal.accent,
                                                    Stroke::NONE,
                                                    "Add blank panel slot and draw on canvas",
                                                )
                                                .clicked();
                                                if (add_enter || add_btn)
                                                    && !state.new_label.trim().is_empty()
                                                {
                                                    let lbl = state.new_label.trim().to_string();
                                                    let nl = lbl.to_ascii_lowercase();
                                                    state.new_label.clear();
                                                    if let Some(existing_blank) =
                                                        state.panels.iter().find(|p| {
                                                            p.is_blank
                                                                && p.panel
                                                                    .norm_label
                                                                    .to_ascii_lowercase()
                                                                    == nl
                                                        })
                                                    {
                                                        state.selected_id =
                                                            Some(existing_blank.panel.id.clone());
                                                    } else {
                                                        let seq = state.next_manual_seq;
                                                        state.next_manual_seq += 1;
                                                        let id = format!(
                                                            "{}_blank_{}_{}",
                                                            state.figure.id, nl, seq
                                                        );
                                                        state.panels.push(EditorPanelItem {
                                                            panel: PanelData {
                                                                id: id.clone(),
                                                                label: lbl,
                                                                norm_label: nl,
                                                                bbox: [0.0, 0.0, 0.0, 0.0],
                                                                label_bbox: None,
                                                                subcaption: String::new(),
                                                                detection_method: "manual"
                                                                    .to_string(),
                                                                confidence: 0.0,
                                                                mention_ids: Vec::new(),
                                                            },
                                                            is_blank: true,
                                                        });
                                                        state.selected_id = Some(id);
                                                    }
                                                }
                                            });

                                            ui.label(
                                                RichText::new(
                                                    "Drag edges to resize · Shift+drag to redraw",
                                                )
                                                .size(10.5)
                                                .color(pal.text_muted),
                                            );
                                            ui.add_space(2.0);

                                            let mut remove_id: Option<String> = None;
                                            let mut sidebar_hovered_id: Option<String> = None;
                                            let fig_box_copy = state.figure_bbox;

                                            ScrollArea::vertical()
                                                .id_salt("panel_editor_sidebar_list")
                                                .auto_shrink([false, false])
                                                .show(ui, |ui| {
                                                    let list_w = ui.available_width();
                                                    ui.vertical(|ui| {
                                                        ui.set_width(list_w);
                                                        ui.spacing_mut().item_spacing.y = 4.0;

                                                        for item in &mut state.panels {
                                                            let is_sel =
                                                                state.selected_id.as_deref()
                                                                    == Some(item.panel.id.as_str());
                                                            let is_hov =
                                                                state.hovered_id.as_deref()
                                                                    == Some(item.panel.id.as_str());
                                                            let nl = item
                                                                .panel
                                                                .norm_label
                                                                .trim()
                                                                .to_ascii_lowercase();
                                                            let suspect_reason = if !item.is_blank
                                                                && !state
                                                                    .resolved_ids
                                                                    .contains(&item.panel.id)
                                                            {
                                                                suspect_reason_map.get(&nl).cloned()
                                                            } else {
                                                                None
                                                            };

                                                            let row_bg = if item.is_blank {
                                                                Color32::from_rgba_unmultiplied(
                                                                    pal.warning.r(),
                                                                    pal.warning.g(),
                                                                    pal.warning.b(),
                                                                    if is_sel {
                                                                        if dark { 52 } else { 44 }
                                                                    } else if dark {
                                                                        28
                                                                    } else {
                                                                        20
                                                                    },
                                                                )
                                                            } else if is_sel {
                                                                pal.accent_soft(dark)
                                                            } else if suspect_reason.is_some() {
                                                                Color32::from_rgba_unmultiplied(
                                                                    pal.warning.r(),
                                                                    pal.warning.g(),
                                                                    pal.warning.b(),
                                                                    if dark { 32 } else { 22 },
                                                                )
                                                            } else if is_hov {
                                                                pal.bg_subtle
                                                            } else {
                                                                pal.bg_surface
                                                            };
                                                            let row_stroke = if item.is_blank && is_sel {
                                                                Stroke::new(1.5, pal.warning)
                                                            } else if is_sel {
                                                                Stroke::new(1.4, pal.accent)
                                                            } else if item.is_blank
                                                                || suspect_reason.is_some()
                                                            {
                                                                Stroke::new(1.0, pal.warning)
                                                            } else {
                                                                Stroke::new(1.0, pal.border)
                                                            };

                                                            // IMPORTANT: Never call frame.response.interact(Sense::click())
                                                            // after children — let TextEdit, middle selector, and Trash button
                                                            // each own their own non-overlapping hit regions!
                                                            Frame::NONE
                                                                .fill(row_bg)
                                                                .stroke(row_stroke)
                                                                .corner_radius(CornerRadius::same(6))
                                                                .inner_margin(Margin::symmetric(6, 3))
                                                                .show(ui, |ui| {
                                                                    let row_inner_w =
                                                                        (list_w - 14.0).max(120.0);
                                                                    ui.allocate_ui_with_layout(
                                                                        vec2(row_inner_w, 26.0),
                                                                        Layout::left_to_right(
                                                                            Align::Center,
                                                                        ),
                                                                        |ui| {
                                                                            ui.spacing_mut()
                                                                                .item_spacing
                                                                                .x = 6.0;

                                                                            // 1. Compact editable panel label (38px)
                                                                            let lbl_te = ui.add(
                                                                                TextEdit::singleline(
                                                                                    &mut item
                                                                                        .panel
                                                                                        .label,
                                                                                )
                                                                                .desired_width(38.0)
                                                                                .horizontal_align(
                                                                                    Align::Center,
                                                                                ),
                                                                            );
                                                                            if lbl_te.clicked()
                                                                                || lbl_te
                                                                                    .gained_focus()
                                                                            {
                                                                                state
                                                                                    .new_label
                                                                                    .clear();
                                                                                state.selected_id =
                                                                                    Some(
                                                                                        item.panel
                                                                                            .id
                                                                                            .clone(),
                                                                                    );
                                                                            }
                                                                            if lbl_te.changed() {
                                                                                item.panel
                                                                                    .norm_label =
                                                                                    item.panel
                                                                                        .label
                                                                                        .trim()
                                                                                        .to_ascii_lowercase(
                                                                                        );
                                                                                if !item.is_blank {
                                                                                    state.dirty =
                                                                                        true;
                                                                                }
                                                                            }

                                                                            // 2. Clickable middle area (status / Blank pill / suspect icon)
                                                                            let mid_w =
                                                                                (row_inner_w
                                                                                    - 38.0
                                                                                    - 24.0
                                                                                    - 12.0)
                                                                                .max(36.0);
                                                                            let (mid_rect, mid_resp) =
                                                                                ui.allocate_exact_size(
                                                                                    vec2(
                                                                                        mid_w, 24.0,
                                                                                    ),
                                                                                    Sense::click(),
                                                                                );
                                                                            let mp = ui.painter_at(
                                                                                mid_rect,
                                                                            );

                                                                            if item.is_blank {
                                                                                let pill_txt =
                                                                                    if is_sel {
                                                                                        "Draw"
                                                                                    } else {
                                                                                        "Blank"
                                                                                    };
                                                                                let pill_fg =
                                                                                    if is_sel {
                                                                                        pal.accent
                                                                                    } else {
                                                                                        pal.warning
                                                                                    };
                                                                                let pill_bg =
                                                                                    if is_sel {
                                                                                        pal.accent_soft(
                                                                                            dark,
                                                                                        )
                                                                                    } else {
                                                                                        Color32::from_rgba_unmultiplied(
                                                                                            pal.warning.r(),
                                                                                            pal.warning.g(),
                                                                                            pal.warning.b(),
                                                                                            34,
                                                                                        )
                                                                                    };
                                                                                let g = mp
                                                                                    .layout_no_wrap(
                                                                                        pill_txt
                                                                                            .to_string(),
                                                                                        FontId::proportional(
                                                                                            10.5,
                                                                                        ),
                                                                                        pill_fg,
                                                                                    );
                                                                                let pr = Rect::from_min_size(
                                                                                    pos2(
                                                                                        mid_rect.left(),
                                                                                        mid_rect.center().y - 9.0,
                                                                                    ),
                                                                                    vec2(
                                                                                        g.size().x
                                                                                            + 12.0,
                                                                                        18.0,
                                                                                    ),
                                                                                );
                                                                                mp.rect(
                                                                                    pr,
                                                                                    CornerRadius::same(
                                                                                        9,
                                                                                    ),
                                                                                    pill_bg,
                                                                                    Stroke::new(
                                                                                        1.0,
                                                                                        pill_fg.gamma_multiply(0.5),
                                                                                    ),
                                                                                    StrokeKind::Inside,
                                                                                );
                                                                                mp.galley(
                                                                                    pos2(
                                                                                        pr.center().x
                                                                                            - g.size().x
                                                                                                * 0.5,
                                                                                        pr.center().y
                                                                                            - g.size().y
                                                                                                * 0.5,
                                                                                    ),
                                                                                    g,
                                                                                    pill_fg,
                                                                                );
                                                                            } else if suspect_reason.is_some()
                                                                            {
                                                                                let icon_r = Rect::from_center_size(
                                                                                    pos2(
                                                                                        mid_rect.left()
                                                                                            + 7.0,
                                                                                        mid_rect.center().y,
                                                                                    ),
                                                                                    vec2(13.0, 13.0),
                                                                                );
                                                                                icons::paint_icon(
                                                                                    &mp,
                                                                                    icon_r,
                                                                                    Icon::AlertTriangle,
                                                                                    pal.warning,
                                                                                );
                                                                                mp.text(
                                                                                    pos2(
                                                                                        icon_r.right()
                                                                                            + 5.0,
                                                                                        mid_rect.center().y,
                                                                                    ),
                                                                                    Align2::LEFT_CENTER,
                                                                                    "Check bounds",
                                                                                    FontId::proportional(
                                                                                        11.0,
                                                                                    ),
                                                                                    pal.warning,
                                                                                );
                                                                            } else {
                                                                                let rel =
                                                                                    page_to_rel_with_box(
                                                                                        fig_box_copy,
                                                                                        item.panel
                                                                                            .bbox,
                                                                                    );
                                                                                let status_txt =
                                                                                    if is_sel {
                                                                                        format!(
                                                                                            "{}x{}%",
                                                                                            ((rel[2] - rel[0]) * 100.0).round() as i32,
                                                                                            ((rel[3] - rel[1]) * 100.0).round() as i32
                                                                                        )
                                                                                    } else {
                                                                                        "Click to select"
                                                                                            .to_string()
                                                                                    };
                                                                                let status_col =
                                                                                    if is_sel {
                                                                                        pal.accent
                                                                                    } else {
                                                                                        pal.text_muted
                                                                                    };
                                                                                mp.text(
                                                                                    pos2(
                                                                                        mid_rect.left()
                                                                                            + 2.0,
                                                                                        mid_rect.center().y,
                                                                                    ),
                                                                                    Align2::LEFT_CENTER,
                                                                                    status_txt,
                                                                                    FontId::proportional(
                                                                                        11.0,
                                                                                    ),
                                                                                    status_col,
                                                                                );
                                                                            }

                                                                            if mid_resp.hovered()
                                                                                && !item.is_blank
                                                                            {
                                                                                sidebar_hovered_id =
                                                                                    Some(
                                                                                        item.panel
                                                                                            .id
                                                                                            .clone(),
                                                                                    );
                                                                            }
                                                                            if mid_resp.clicked() {
                                                                                state
                                                                                    .new_label
                                                                                    .clear();
                                                                                if item.is_blank
                                                                                    && is_sel
                                                                                {
                                                                                    state.selected_id =
                                                                                        None;
                                                                                } else {
                                                                                    state.selected_id =
                                                                                        Some(
                                                                                            item.panel
                                                                                                .id
                                                                                                .clone(),
                                                                                        );
                                                                                }
                                                                            }
                                                                            if item.is_blank {
                                                                                mid_resp.on_hover_text(format!(
                                                                                    "Missing panel {} — click then drag on canvas to draw",
                                                                                    item.panel.label
                                                                                ));
                                                                            } else if let Some(
                                                                                reason,
                                                                            ) = suspect_reason
                                                                            {
                                                                                mid_resp
                                                                                    .on_hover_text(
                                                                                        reason,
                                                                                    );
                                                                            }

                                                                            // 3. Right-aligned Trash delete button (fires on first click!)
                                                                            if icons::icon_only_colored(
                                                                                ui,
                                                                                Icon::Trash,
                                                                                vec2(24.0, 24.0),
                                                                                pal.text_secondary,
                                                                                Color32::TRANSPARENT,
                                                                                Stroke::NONE,
                                                                                "Remove panel",
                                                                            )
                                                                            .clicked()
                                                                            {
                                                                                remove_id = Some(
                                                                                    item.panel
                                                                                        .id
                                                                                        .clone(),
                                                                                );
                                                                            }
                                                                        },
                                                                    );
                                                                });
                                                        }
                                                    });
                                                });

                                            if !stage_was_hovered {
                                                state.hovered_id = sidebar_hovered_id;
                                            }
                                            if let Some(rid) = remove_id {
                                                state.push_history(None);
                                                state.panels.retain(|p| p.panel.id != rid);
                                                if state.selected_id.as_deref()
                                                    == Some(rid.as_str())
                                                {
                                                    state.selected_id = None;
                                                }
                                            }
                                        }

                                        EditorMode::FullFigure => {
                                            ui.label(
                                                RichText::new(format!("Page {}", state.figure.page))
                                                    .strong()
                                                    .size(13.0)
                                                    .color(pal.text_primary),
                                            );
                                            ui.add_space(4.0);

                                            if full_width_icon_button(
                                                ui,
                                                Icon::Refresh,
                                                "Re-detect Panels",
                                                32.0,
                                                pal.accent,
                                                Color32::WHITE,
                                                Stroke::NONE,
                                            )
                                            .on_hover_text(
                                                "Re-run panel segmentation inside the adjusted full-figure box",
                                            )
                                            .clicked()
                                            {
                                                actions.push(ReaderAction::RedetectFigurePanels {
                                                    paper_id: state.figure.source_paper_id.clone(),
                                                    figure_id: state.figure.id.clone(),
                                                    figure_bbox: state.figure_bbox,
                                                });
                                                state.status_msg =
                                                    Some("Re-detecting panels...".to_string());
                                            }

                                            ui.add_space(2.0);
                                            if full_width_icon_button(
                                                ui,
                                                Icon::LayoutGrid,
                                                "Back to Panels",
                                                28.0,
                                                pal.bg_subtle,
                                                pal.text_primary,
                                                Stroke::new(1.0, pal.border_strong),
                                            )
                                            .clicked()
                                            {
                                                state.edit_mode = EditorMode::Panels;
                                                state.active_edit = None;
                                                state.draw_drag = None;
                                            }

                                            ui.add_space(8.0);
                                            ui.label(
                                                RichText::new(
                                                    "Drag any edge or corner handle to expand or tighten the full figure boundary, or drag anywhere on the page to draw a fresh box.",
                                                )
                                                .size(11.5)
                                                .color(pal.text_secondary),
                                            );
                                        }
                                    }
                                });
                            });
                    },
                );
            });

            // Crisp outer 1px border over the full modal rect so header/canvas/sidebar edges align cleanly
            ui.painter().rect_stroke(
                modal_rect,
                CornerRadius::same(12),
                Stroke::new(1.0, pal.border_strong),
                StrokeKind::Inside,
            );
        });

    if modal_resp.should_close() {
        should_close = true;
    }

    should_close
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_editor_panels_populates_missing_expected_and_alpha_gaps() {
        let fig = FigureData {
            id: "fig_2".to_string(),
            caption: "Figure 2. Overview (A to E).".to_string(),
            expected_panels: vec!["A".into(), "B".into(), "C".into(), "D".into(), "E".into()],
            panels: vec![
                PanelData {
                    id: "fig_2_a".to_string(),
                    label: "A".to_string(),
                    norm_label: "a".to_string(),
                    bbox: [0.1, 0.1, 0.4, 0.4],
                    ..Default::default()
                },
                PanelData {
                    id: "fig_2_e".to_string(),
                    label: "E".to_string(),
                    norm_label: "e".to_string(),
                    bbox: [0.5, 0.5, 0.9, 0.9],
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let items = build_editor_panels(&fig, &fig.panels);
        let labels: Vec<&str> = items.iter().map(|i| i.panel.label.as_str()).collect();
        assert_eq!(labels, vec!["A", "B", "C", "D", "E"]);
        assert!(!items[0].is_blank);
        assert!(items[1].is_blank);
        assert!(items[2].is_blank);
        assert!(items[3].is_blank);
        assert!(!items[4].is_blank);
    }

    #[test]
    fn handle_drag_clamps_and_preserves_minimum_size() {
        let orig = [0.2, 0.2, 0.6, 0.6];
        let resized_nw = apply_handle_drag(orig, HandleDir::Nw, 0.5, 0.5, 0.05);
        assert!((resized_nw[2] - resized_nw[0]) >= 0.0499);
        assert!((resized_nw[3] - resized_nw[1]) >= 0.0499);

        let moved = apply_handle_drag(orig, HandleDir::Move, 0.8, -0.5, 0.05);
        assert!((moved[2] - 1.0).abs() < 1e-4);
        assert!((moved[0] - 0.6).abs() < 1e-4);
        assert!((moved[1] - 0.0).abs() < 1e-4);
        assert!((moved[3] - 0.4).abs() < 1e-4);
    }

    #[test]
    fn suspect_reason_map_parses_panel_warnings() {
        let map = build_suspect_reason_map(
            &["c".into()],
            &[
                "Panels 'A' and 'B' overlap heavily box [10, 20, 30, 40]".into(),
                "Panel 'D' swallows >90% of panel 'E' at (x=10, y=20)".into(),
            ],
        );
        assert!(map.contains_key("a"));
        assert!(map.contains_key("b"));
        assert!(map.contains_key("c"));
        assert!(map.contains_key("d"));
        assert!(map.contains_key("e"));
        assert!(!map["a"].contains("box ["));
        assert!(!map["d"].contains("(x=10"));
    }
}
