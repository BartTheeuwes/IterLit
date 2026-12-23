//! GPU-accelerated interactive Citation Network Graph view for LitReader RS.
//!
//! Features:
//! - Three exploration modes: Key Unread (`discovery`), Library Only (`library`), and Single Paper (`ego`)
//! - Chronological Timeline layout (monotone compressed year spacing + Ego seed spine)
//!   and Force-Directed Cluster layout (Ego community seeding + Spatial-Grid Multipole repulsion)
//! - Smooth cursor-anchored zoom, drag-to-pan, individual node dragging, and double-click Ego pivoting
//! - Smart screen-space label culling for up to 1,000+ nodes at 60 FPS
//! - Collapsible right-side inspector with paper actions, citing library papers, abstract, and Top Unread list

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::Datelike;
use egui::{
    Align, Align2, Color32, ComboBox, CornerRadius, CursorIcon, FontId, Frame, Id, Label, Layout,
    Margin, Panel, Pos2, Rect, RichText, ScrollArea, Sense, Shape, Slider, Stroke, StrokeKind,
    TextEdit, Ui, UiBuilder, Vec2,
    epaint::{PathStroke, QuadraticBezierShape},
    pos2, vec2,
};
use lit_core::models::{
    CitationGraphEdge, CitationGraphNode, CitationGraphResponse, CollectionItem, GraphPrefs,
    PaperSummary,
};

use crate::icons::{self, Icon};
use crate::theme::{self, LitPalette};

const WORLD_W: f32 = 1280.0;
const WORLD_H: f32 = 740.0;
const MIN_ZOOM: f32 = 0.07;
const MAX_ZOOM: f32 = 3.8;
const MAX_HISTORY: usize = 25;

// Hover intent & animation timing constants (matching CitationGraphView.tsx's smooth ~140ms feel)
const HOVER_DWELL: Duration = Duration::from_millis(75);
const HOVER_SWITCH_DWELL: Duration = Duration::from_millis(55);
const HOVER_LEAVE_GRACE: Duration = Duration::from_millis(110);
const ALPHA_TAU_SECS: f32 = 0.055;
const CAMERA_TAU_SECS: f32 = 0.065;
const ANIM_EPSILON: f32 = 0.004;

/// Seed specification for Single Paper (`ego`) citation graph mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EgoSeed {
    Library {
        paper_id: String,
    },
    External {
        openalex_id: String,
        title: String,
        year: Option<i32>,
    },
}

/// Snapshot of a prior citation graph view pushed onto the Back navigation stack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphHistoryEntry {
    pub mode: String,
    pub ego_seed: Option<EgoSeed>,
}

/// Actions emitted by [`CitationGraphState::show`] for the parent application shell to execute.
#[derive(Debug, Clone)]
pub enum GraphAction {
    RequestFetch {
        mode: String,
        collection_id: Option<String>,
        ego_seed: Option<EgoSeed>,
        min_shared: usize,
        max_discovered: usize,
        ego_max_prior: usize,
        ego_max_citing: usize,
        citing_sort: String,
        discovery_direction: String,
    },
    OpenPaper(String),
    SelectInLibrary(String),
    AddExternalWork(CitationGraphNode),
    OpenUrl(String),
    SavePrefs(GraphPrefs),
}

/// Complete interactive state for the Citation Network Graph view.
pub struct CitationGraphState {
    pub prefs: GraphPrefs,
    pub ego_seed: Option<EgoSeed>,
    pub history: Vec<GraphHistoryEntry>,
    pub response: Option<CitationGraphResponse>,
    pub loading: bool,
    pub error: Option<String>,
    /// Node world coordinates & visual radius: `node_id -> (x, y, radius)`.
    pub positions: HashMap<String, (f32, f32, f32)>,
    /// Sorted chronological ticks `(year, world_x)` populated in Timeline layout.
    pub year_ticks: Vec<(i32, f32)>,
    pub world_size: (f32, f32),
    pub pan: Vec2,
    pub zoom: f32,
    pub hovered_id: Option<String>,
    pub selected_id: Option<String>,
    pub search_filter: String,
    pub needs_fit: bool,
    pub needs_fetch: bool,

    // Smooth hover intent dwell & leave-grace state
    raw_hover_id: Option<String>,
    raw_hover_since: Option<Instant>,
    hover_left_since: Option<Instant>,
    active_hover_id: Option<String>,

    // Frame-rate-independent visual easing state
    node_opacity: HashMap<String, f32>,
    focus_blend: f32,
    last_focus_id: Option<String>,
    hover_card_alpha: f32,
    last_hover_card_id: Option<String>,
    legend_pill_width: f32,

    // Smooth camera easing state
    anim_target_pan: Option<Vec2>,
    anim_target_zoom: Option<f32>,
    animate_next_fit: bool,
    has_fitted_once: bool,

    // Internal UI helpers
    timeline_mid_y: f32,
    inspector_open: bool,
    dragging_node_id: Option<String>,
    panning_canvas: bool,
    last_canvas_size: Vec2,
}

impl CitationGraphState {
    /// Construct a new Citation Graph view initialized from persisted [`GraphPrefs`].
    pub fn new(mut prefs: GraphPrefs) -> Self {
        sanitize_prefs(&mut prefs);
        Self {
            prefs,
            ego_seed: None,
            history: Vec::new(),
            response: None,
            loading: false,
            error: None,
            positions: HashMap::new(),
            year_ticks: Vec::new(),
            world_size: (WORLD_W, WORLD_H),
            pan: Vec2::ZERO,
            zoom: 1.0,
            hovered_id: None,
            selected_id: None,
            search_filter: String::new(),
            needs_fit: true,
            needs_fetch: true,
            raw_hover_id: None,
            raw_hover_since: None,
            hover_left_since: None,
            active_hover_id: None,
            node_opacity: HashMap::new(),
            focus_blend: 0.0,
            last_focus_id: None,
            hover_card_alpha: 0.0,
            last_hover_card_id: None,
            legend_pill_width: 0.0,
            anim_target_pan: None,
            anim_target_zoom: None,
            animate_next_fit: false,
            has_fitted_once: false,
            timeline_mid_y: WORLD_H * 0.5,
            inspector_open: true,
            dragging_node_id: None,
            panning_canvas: false,
            last_canvas_size: Vec2::new(960.0, 620.0),
        }
    }

    fn clear_hover_state(&mut self) {
        self.hovered_id = None;
        self.raw_hover_id = None;
        self.raw_hover_since = None;
        self.hover_left_since = None;
        self.active_hover_id = None;
        self.hover_card_alpha = 0.0;
        self.last_hover_card_id = None;
    }

    fn cancel_camera_animation(&mut self) {
        self.anim_target_pan = None;
        self.anim_target_zoom = None;
    }

    /// Pivot the graph to Single Paper (`ego`) mode centered on a library paper.
    pub fn focus_library_paper(&mut self, paper_id: String) {
        if self.prefs.mode == "ego"
            && matches!(&self.ego_seed, Some(EgoSeed::Library { paper_id: cur }) if cur == &paper_id)
        {
            if self.response.is_none() {
                self.needs_fetch = true;
            }
            return;
        }
        self.push_history();
        self.prefs.mode = "ego".to_string();
        self.ego_seed = Some(EgoSeed::Library { paper_id });
        self.selected_id = None;
        self.clear_hover_state();
        self.cancel_camera_animation();
        self.needs_fetch = true;
        self.needs_fit = true;
        self.animate_next_fit = self.has_fitted_once;
    }

    /// Pivot the graph to Single Paper (`ego`) mode centered on any library or external OpenAlex node.
    fn focus_ego_on_node(&mut self, node: &CitationGraphNode) -> bool {
        if self.prefs.mode == "ego" && node.role == "seed" {
            return false;
        }
        let next_seed = if node.in_library
            && let Some(pid) = node.paper_id.as_ref().filter(|s| !s.is_empty())
        {
            EgoSeed::Library {
                paper_id: pid.clone(),
            }
        } else if !node.openalex_id.is_empty() {
            EgoSeed::External {
                openalex_id: node.openalex_id.clone(),
                title: node.title.clone(),
                year: node.year,
            }
        } else {
            return false;
        };

        self.push_history();
        self.prefs.mode = "ego".to_string();
        self.ego_seed = Some(next_seed);
        self.selected_id = None;
        self.clear_hover_state();
        self.cancel_camera_animation();
        self.needs_fetch = true;
        self.needs_fit = true;
        self.animate_next_fit = self.has_fitted_once;
        true
    }

    fn push_history(&mut self) {
        if self.response.is_none() && self.ego_seed.is_none() && self.history.is_empty() {
            return;
        }
        if self.history.len() >= MAX_HISTORY {
            let overflow = self.history.len() + 1 - MAX_HISTORY;
            self.history.drain(0..overflow);
        }
        self.history.push(GraphHistoryEntry {
            mode: self.prefs.mode.clone(),
            ego_seed: self.ego_seed.clone(),
        });
    }

    /// Apply a freshly fetched [`CitationGraphResponse`], recompute node layout, and request auto-fit.
    pub fn apply_response(&mut self, resp: CitationGraphResponse) {
        self.loading = false;
        self.error = None;
        self.dragging_node_id = None;
        self.panning_canvas = false;
        self.node_opacity.clear();
        self.legend_pill_width = 0.0;

        let contains = |id: &str| resp.nodes.iter().any(|n| n.id == id);

        if self.selected_id.as_deref().is_some_and(|s| !contains(s)) {
            self.selected_id = None;
        }
        if self.active_hover_id.as_deref().is_some_and(|h| !contains(h)) {
            self.active_hover_id = None;
            self.hovered_id = None;
        }
        if self.raw_hover_id.as_deref().is_some_and(|h| !contains(h)) {
            self.raw_hover_id = None;
            self.raw_hover_since = None;
        }
        if self.last_focus_id.as_deref().is_some_and(|f| !contains(f)) {
            self.last_focus_id = None;
            self.focus_blend = 0.0;
        }
        if self.last_hover_card_id.as_deref().is_some_and(|c| !contains(c)) {
            self.last_hover_card_id = None;
            self.hover_card_alpha = 0.0;
        }

        self.response = Some(resp);
        self.recompute_layout();
        self.needs_fit = true;
        self.animate_next_fit = self.has_fitted_once;
    }

    /// Update an external node in-place after it has been added to the user's library.
    pub fn mark_node_in_library(&mut self, node_id: &str, paper: &PaperSummary) {
        let mut matched_oa: Option<String> = None;
        if let Some(resp) = &mut self.response {
            for nd in &mut resp.nodes {
                if nd.id == node_id {
                    nd.in_library = true;
                    nd.paper_id = Some(paper.paper_id.clone());
                    nd.has_pdf = paper.has_pdf;
                    if !nd.openalex_id.is_empty() {
                        matched_oa = Some(nd.openalex_id.clone());
                    }
                    break;
                }
            }
        }
        if let (Some(oa), Some(EgoSeed::External { openalex_id, .. })) =
            (matched_oa, &self.ego_seed)
            && *openalex_id == oa
        {
            self.ego_seed = Some(EgoSeed::Library {
                paper_id: paper.paper_id.clone(),
            });
        }
    }

    /// Self-contained deterministic layout engine (Timeline & Spatial-Grid Multipole Force Cluster).
    pub fn recompute_layout(&mut self) {
        self.positions.clear();
        self.year_ticks.clear();

        let Some(resp) = &self.response else {
            self.world_size = (WORLD_W, WORLD_H);
            self.timeline_mid_y = WORLD_H * 0.5;
            return;
        };

        if resp.nodes.is_empty() {
            self.world_size = (WORLD_W, WORLD_H);
            self.timeline_mid_y = WORLD_H * 0.5;
            return;
        }

        let mode = if resp.mode.is_empty() {
            self.prefs.mode.as_str()
        } else {
            resp.mode.as_str()
        };

        if self.prefs.layout == "force" {
            let (positions, world_size) =
                compute_force_layout(&resp.nodes, &resp.edges, &self.prefs.size_by, mode);
            self.positions = positions;
            self.world_size = world_size;
            self.timeline_mid_y = world_size.1 * 0.5;
        } else {
            let (positions, ticks, mid_y, world_size) =
                compute_timeline_layout(&resp.nodes, &self.prefs.size_by, mode);
            self.positions = positions;
            self.year_ticks = ticks;
            self.timeline_mid_y = mid_y;
            self.world_size = world_size;
        }
    }

    /// Compute `(pan, zoom)` that cleanly fits and centers all current node positions inside `canvas_size`.
    fn compute_fit_transform(&self, canvas_size: Vec2) -> Option<(Vec2, f32)> {
        if self.positions.is_empty() || canvas_size.x < 60.0 || canvas_size.y < 60.0 {
            return None;
        }
        let mut min_x = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_y = f32::NEG_INFINITY;

        for &(x, y, r) in self.positions.values() {
            min_x = min_x.min(x - r);
            max_x = max_x.max(x + r);
            min_y = min_y.min(y - r);
            max_y = max_y.max(y + r);
        }

        let pad_x = 76.0;
        let pad_y = 62.0;
        let bw = (max_x - min_x + pad_x * 2.0).max(220.0);
        let bh = (max_y - min_y + pad_y * 2.0).max(180.0);

        let top_offset = if self.prefs.layout == "timeline" {
            36.0
        } else {
            16.0
        };
        let bottom_reserve = 56.0;
        let avail_w = (canvas_size.x - 36.0).max(140.0);
        let avail_h = (canvas_size.y - top_offset - bottom_reserve).max(140.0);

        let fit_zoom = (avail_w / bw).min(avail_h / bh).clamp(0.09, 1.25);
        let cx_world = (min_x + max_x) * 0.5;
        let cy_world = (min_y + max_y) * 0.5;
        let cx_screen = canvas_size.x * 0.5;
        let cy_screen = top_offset + avail_h * 0.5;

        let target_pan = Vec2::new(
            cx_screen - cx_world * fit_zoom,
            cy_screen - cy_world * fit_zoom,
        );
        Some((target_pan, fit_zoom))
    }

    /// Apply fit immediately (first layout) or smoothly animate to fit the current node positions.
    fn apply_fit_to_viewport(&mut self, canvas_size: Vec2, animate: bool) {
        let Some((target_pan, target_zoom)) = self.compute_fit_transform(canvas_size) else {
            return;
        };
        if animate && self.has_fitted_once {
            self.anim_target_pan = Some(target_pan);
            self.anim_target_zoom = Some(target_zoom);
        } else {
            self.pan = target_pan;
            self.zoom = target_zoom;
            self.cancel_camera_animation();
        }
        self.has_fitted_once = true;
        self.needs_fit = false;
        self.animate_next_fit = false;
    }

    /// Smoothly ease zoom around a viewport-local point (used by toolbar/pill zoom buttons).
    fn zoom_at_local_point_smooth(&mut self, local_pos: Vec2, factor: f32) {
        let base_zoom = self.anim_target_zoom.unwrap_or(self.zoom);
        let base_pan = self.anim_target_pan.unwrap_or(self.pan);
        let next_zoom = (base_zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        let ratio = next_zoom / base_zoom.max(1e-4);
        let next_pan = local_pos - (local_pos - base_pan) * ratio;
        self.anim_target_pan = Some(next_pan);
        self.anim_target_zoom = Some(next_zoom);
    }

    /// Instant cursor-anchored zoom for direct scroll-wheel / trackpad pinch manipulation.
    fn zoom_at_local_point(&mut self, local_pos: Vec2, factor: f32) {
        self.cancel_camera_animation();
        let next_zoom = (self.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        let ratio = next_zoom / self.zoom.max(1e-4);
        self.pan = local_pos - (local_pos - self.pan) * ratio;
        self.zoom = next_zoom;
    }

    /// Smoothly pan (and gently ensure legible zoom) to center the given node inside `canvas_size`.
    fn pan_to_node_smooth(&mut self, node_id: &str, canvas_size: Vec2) {
        let Some(&(wx, wy, _)) = self.positions.get(node_id) else {
            return;
        };
        if canvas_size.x < 60.0 || canvas_size.y < 60.0 {
            return;
        }
        let target_zoom = self
            .anim_target_zoom
            .unwrap_or(self.zoom)
            .max(0.65)
            .clamp(MIN_ZOOM, MAX_ZOOM);
        let top_offset = if self.prefs.layout == "timeline" {
            16.0
        } else {
            0.0
        };
        let target_pan = Vec2::new(
            canvas_size.x * 0.5 - wx * target_zoom,
            (canvas_size.y + top_offset) * 0.5 - wy * target_zoom,
        );
        self.anim_target_pan = Some(target_pan);
        self.anim_target_zoom = Some(target_zoom);
        self.has_fitted_once = true;
    }

    /// Update hover intent dwell (75ms initial, 55ms node-to-node switch) and leave grace (110ms).
    /// Returns `true` while a dwell or grace timer is still pending.
    fn update_hover_dwell(&mut self, candidate: Option<String>, now: Instant) -> bool {
        if let Some(drag_id) = &self.dragging_node_id {
            let id = Some(drag_id.clone());
            self.raw_hover_id = id.clone();
            self.active_hover_id = id.clone();
            self.hovered_id = id;
            self.raw_hover_since = None;
            self.hover_left_since = None;
            return false;
        }

        let mut timer_pending = false;

        if candidate == self.active_hover_id {
            self.raw_hover_id = candidate;
            self.raw_hover_since = None;
            self.hover_left_since = None;
        } else if let Some(cand_id) = candidate {
            if self.raw_hover_id.as_deref() != Some(cand_id.as_str()) {
                self.raw_hover_id = Some(cand_id);
                self.raw_hover_since = Some(now);
            }
            if self.active_hover_id.is_some() {
                let left_since = *self.hover_left_since.get_or_insert(now);
                if now.saturating_duration_since(left_since) >= HOVER_LEAVE_GRACE {
                    self.active_hover_id = None;
                    self.hover_left_since = None;
                }
            }
            let dwell_needed = if self.active_hover_id.is_some() {
                HOVER_SWITCH_DWELL
            } else {
                HOVER_DWELL
            };
            let elapsed = self
                .raw_hover_since
                .map_or(Duration::ZERO, |t| now.saturating_duration_since(t));
            if elapsed >= dwell_needed {
                self.active_hover_id = self.raw_hover_id.clone();
                self.raw_hover_since = None;
                self.hover_left_since = None;
            } else {
                timer_pending = true;
            }
        } else {
            self.raw_hover_id = None;
            self.raw_hover_since = None;
            let left_since = *self.hover_left_since.get_or_insert(now);
            if now.saturating_duration_since(left_since) >= HOVER_LEAVE_GRACE {
                self.active_hover_id = None;
                self.hover_left_since = None;
            } else {
                timer_pending = true;
            }
        }

        self.hovered_id = self.active_hover_id.clone();
        timer_pending
    }

    /// Hit-test canvas nodes with tight visual radius and draw-order priority (Seed > Selected > Library > External).
    fn hit_test_node(&self, canvas_min: Pos2, pointer_pos: Pos2) -> Option<String> {
        let resp = self.response.as_ref()?;
        let mut best: Option<(u8, f32, &str)> = None;
        for nd in &resp.nodes {
            let Some(&(wx, wy, r_world)) = self.positions.get(&nd.id) else {
                continue;
            };
            let sp = world_to_screen(canvas_min, self.pan, self.zoom, wx, wy);
            let r_screen = (r_world * self.zoom).max(2.2);
            let hit_r = (r_screen + 2.5).max(5.0);
            let d = sp.distance(pointer_pos);
            if d <= hit_r {
                let priority = if nd.role == "seed" {
                    3u8
                } else if self.selected_id.as_deref() == Some(nd.id.as_str()) {
                    2u8
                } else if nd.in_library || nd.role == "library" {
                    1u8
                } else {
                    0u8
                };
                let better = match best {
                    None => true,
                    Some((best_prio, best_d, _)) => {
                        priority > best_prio || (priority == best_prio && d < best_d)
                    }
                };
                if better {
                    best = Some((priority, d, nd.id.as_str()));
                }
            }
        }
        best.map(|(_, _, id)| id.to_string())
    }

    /// Advance smooth camera easing (`pan`, `zoom`). Returns `true` if still in motion.
    fn step_camera_animation(&mut self, dt: f32) -> bool {
        let cam_rate = 1.0 - (-dt / CAMERA_TAU_SECS).exp();
        let mut active = false;

        if let Some(t_pan) = self.anim_target_pan {
            self.pan += (t_pan - self.pan) * cam_rate;
            if (t_pan - self.pan).length() <= 0.35 {
                self.pan = t_pan;
                self.anim_target_pan = None;
            } else {
                active = true;
            }
        }
        if let Some(t_zoom) = self.anim_target_zoom {
            self.zoom += (t_zoom - self.zoom) * cam_rate;
            if (t_zoom - self.zoom).abs() <= 0.002 {
                self.zoom = t_zoom;
                self.anim_target_zoom = None;
            } else {
                active = true;
            }
        }
        active
    }

    /// Advance frame-rate-independent visual easing for `focus_blend`, `hover_card_alpha`, and `node_opacity`.
    /// Returns `true` while any animated value is still > `ANIM_EPSILON` away from its target.
    fn step_visual_animations(
        &mut self,
        dt: f32,
        canvas_rect: Rect,
        search_lc: &str,
        popup_open: bool,
    ) -> bool {
        let alpha_rate = 1.0 - (-dt / ALPHA_TAU_SECS).exp();
        let mut animating = false;

        let current_focus = self
            .active_hover_id
            .as_deref()
            .or(self.selected_id.as_deref())
            .map(str::to_string);

        if let Some(ref fid) = current_focus {
            self.last_focus_id = Some(fid.clone());
        }

        let focus_target = if current_focus.is_some() { 1.0 } else { 0.0 };
        self.focus_blend += (focus_target - self.focus_blend) * alpha_rate;
        if (focus_target - self.focus_blend).abs() <= ANIM_EPSILON {
            self.focus_blend = focus_target;
            if current_focus.is_none() {
                self.last_focus_id = None;
            }
        } else {
            animating = true;
        }

        // Hover preview card smooth alpha & target tracking
        let card_node_id = if self.dragging_node_id.is_none() && !popup_open {
            self.active_hover_id.as_deref().filter(|hid| {
                self.positions.get(*hid).is_some_and(|&(wx, wy, _)| {
                    let sp = world_to_screen(canvas_rect.min, self.pan, self.zoom, wx, wy);
                    canvas_rect.contains(sp)
                })
            })
        } else {
            None
        };

        let card_target = if let Some(cid) = card_node_id {
            if self.last_hover_card_id.as_deref() != Some(cid) {
                self.hover_card_alpha = self.hover_card_alpha.min(0.20);
                self.last_hover_card_id = Some(cid.to_string());
            }
            1.0
        } else {
            0.0
        };
        self.hover_card_alpha += (card_target - self.hover_card_alpha) * alpha_rate;
        if (card_target - self.hover_card_alpha).abs() <= ANIM_EPSILON {
            self.hover_card_alpha = card_target;
            if self.hover_card_alpha <= 0.0 {
                self.last_hover_card_id = None;
            }
        } else {
            animating = true;
        }

        // Smooth per-node opacity easing between 1.0 and 0.20
        if let Some(resp) = &self.response {
            let connected_ids: Option<HashSet<&str>> = current_focus.as_deref().map(|fid| {
                let mut set = HashSet::new();
                set.insert(fid);
                for e in &resp.edges {
                    if e.source == fid {
                        set.insert(e.target.as_str());
                    }
                    if e.target == fid {
                        set.insert(e.source.as_str());
                    }
                }
                set
            });

            for nd in &resp.nodes {
                let is_connected = connected_ids
                    .as_ref()
                    .is_none_or(|set| set.contains(nd.id.as_str()));
                let is_search_hit = search_lc.is_empty() || node_matches_filter(nd, search_lc);
                let target_op = if !is_connected || !is_search_hit {
                    0.20
                } else {
                    1.0
                };
                let entry = self.node_opacity.entry(nd.id.clone()).or_insert(target_op);
                *entry += (target_op - *entry) * alpha_rate;
                if (target_op - *entry).abs() <= ANIM_EPSILON {
                    *entry = target_op;
                } else {
                    animating = true;
                }
            }
        }

        animating
    }

    fn build_fetch_action(&self) -> GraphAction {
        let collection_id = if self.prefs.mode == "ego" || self.prefs.collection_id.is_empty() {
            None
        } else {
            Some(self.prefs.collection_id.clone())
        };
        GraphAction::RequestFetch {
            mode: self.prefs.mode.clone(),
            collection_id,
            ego_seed: if self.prefs.mode == "ego" {
                self.ego_seed.clone()
            } else {
                None
            },
            min_shared: self.prefs.min_shared,
            max_discovered: self.prefs.max_discovered,
            ego_max_prior: self.prefs.ego_max_prior,
            ego_max_citing: self.prefs.ego_max_citing,
            citing_sort: self.prefs.citing_sort.clone(),
            discovery_direction: self.prefs.discovery_direction.clone(),
        }
    }

    fn begin_canvas_drag(&mut self, hit_node: Option<String>) {
        if self.prefs.layout != "timeline" && hit_node.is_some() {
            self.dragging_node_id = hit_node;
            self.panning_canvas = false;
        } else {
            self.dragging_node_id = None;
            self.panning_canvas = true;
            self.cancel_camera_animation();
        }
    }

    fn apply_canvas_drag(&mut self, delta: Vec2) {
        if self.prefs.layout != "timeline"
            && let Some(drag_id) = &self.dragging_node_id
        {
            if let Some(entry) = self.positions.get_mut(drag_id) {
                entry.0 += delta.x / self.zoom.max(1e-4);
                entry.1 += delta.y / self.zoom.max(1e-4);
            }
        } else if self.panning_canvas {
            self.cancel_camera_animation();
            self.pan += delta;
        }
    }

    fn cross_link_stats(&self, resp: &CitationGraphResponse) -> (usize, bool) {
        let mode = if resp.mode.is_empty() {
            self.prefs.mode.as_str()
        } else {
            resp.mode.as_str()
        };
        let toggleable_count = resp
            .edges
            .iter()
            .filter(|e| {
                (mode == "ego" && e.kind == "cites")
                    || (mode == "discovery" && (e.kind == "discovery" || e.kind == "citing"))
            })
            .count();

        let effective_show = match self.prefs.cross_links_pref.as_str() {
            "all" => true,
            "hover" => false,
            _ => {
                if mode == "library" {
                    true
                } else if mode == "discovery" {
                    resp.nodes.len() <= 220 && toggleable_count <= 360
                } else if self.prefs.layout == "force" {
                    toggleable_count <= 750
                } else {
                    resp.nodes.len() <= 90 && toggleable_count <= 120
                }
            }
        };
        (toggleable_count, effective_show)
    }

    /// Render the complete Citation Network Graph view and return any emitted [`GraphAction`]s.
    pub fn show(
        &mut self,
        ui: &mut Ui,
        dark: bool,
        papers: &[PaperSummary],
        collections: &[CollectionItem],
    ) -> Vec<GraphAction> {
        let pal = theme::palette(dark);
        let mut actions = Vec::new();
        let main_papers: Vec<&PaperSummary> =
            papers.iter().filter(|p| !p.is_supplement).collect();

        // Keep persisted collection / library seed valid when library changes.
        if !self.prefs.collection_id.is_empty()
            && !collections.is_empty()
            && !collections.iter().any(|c| c.id == self.prefs.collection_id)
        {
            self.prefs.collection_id.clear();
            actions.push(GraphAction::SavePrefs(self.prefs.clone()));
            self.needs_fetch = true;
        }
        if let Some(EgoSeed::Library { paper_id }) = &self.ego_seed
            && !main_papers.is_empty()
            && !main_papers.iter().any(|p| &p.paper_id == paper_id)
        {
            self.ego_seed = Some(EgoSeed::Library {
                paper_id: main_papers[0].paper_id.clone(),
            });
            self.needs_fetch = true;
        }
        if self.prefs.mode == "ego" && self.ego_seed.is_none() && !main_papers.is_empty() {
            self.ego_seed = Some(EgoSeed::Library {
                paper_id: main_papers[0].paper_id.clone(),
            });
            self.needs_fetch = true;
        }

        // 1. Streamlined Top Control Toolbar (44px clean bar matching CitationGraphView.tsx)
        let mut prefs_changed = false;
        let mut layout_changed = false;
        let mut request_refresh = false;
        let mut request_fit = false;

        let (toggleable_edge_count, effective_show_cross_links) = self
            .response
            .as_ref()
            .map(|r| self.cross_link_stats(r))
            .unwrap_or((0, self.prefs.cross_links_pref != "hover"));

        let toolbar_resp = Panel::top(Id::new("citation_graph_toolbar"))
            .show_separator_line(false)
            .frame(
                Frame::NONE
                    .fill(pal.bg_surface)
                    .inner_margin(Margin::symmetric(12, 6)),
            )
            .show(ui, |ui| {
                ui.set_min_height(32.0);
                ui.spacing_mut().item_spacing = Vec2::new(6.0, 5.0);

                let single_row_min = match self.prefs.mode.as_str() {
                    "ego" => 1460.0,
                    "discovery" => 1440.0,
                    _ => 1150.0,
                };
                let use_single_row = ui.available_width() >= single_row_min;

                let render_left = |ui: &mut Ui,
                                   state: &mut CitationGraphState,
                                   prefs_changed: &mut bool,
                                   request_refresh: &mut bool,
                                   actions: &mut Vec<GraphAction>| {
                    // Mode segmented control: Key Unread / Library Only / Single Paper
                    let mode_clicked = seg_control(
                        ui,
                        [
                            (
                                Some(Icon::Sparkles),
                                "Key Unread",
                                state.prefs.mode == "discovery",
                                "Library papers + co-cited unread papers worth reading",
                            ),
                            (
                                Some(Icon::Network),
                                "Library Only",
                                state.prefs.mode == "library",
                                "Only directed citation links inside your library",
                            ),
                            (
                                Some(Icon::GitBranch),
                                "Single Paper",
                                state.prefs.mode == "ego",
                                "References & follow-up citing papers around one paper",
                            ),
                        ],
                        pal,
                        dark,
                    );
                    if let Some(idx) = mode_clicked {
                        let next_mode = match idx {
                            0 => "discovery",
                            1 => "library",
                            _ => "ego",
                        };
                        if state.prefs.mode != next_mode {
                            state.prefs.mode = next_mode.to_string();
                            if next_mode == "ego"
                                && state.ego_seed.is_none()
                                && !main_papers.is_empty()
                            {
                                state.ego_seed = Some(EgoSeed::Library {
                                    paper_id: main_papers[0].paper_id.clone(),
                                });
                            }
                            *prefs_changed = true;
                            *request_refresh = true;
                        }
                    }

                    // Conditional Back button when navigation history exists
                    if !state.history.is_empty()
                        && icons::outlined_icon_button(ui, Icon::ArrowLeft, "Back", false)
                            .on_hover_text("Return to previous citation graph view")
                            .clicked()
                        && let Some(prev) = state.history.pop()
                    {
                        state.prefs.mode = prev.mode;
                        if let Some(seed) = prev.ego_seed {
                            state.ego_seed = Some(seed);
                        }
                        state.selected_id = None;
                        state.clear_hover_state();
                        state.cancel_camera_animation();
                        *prefs_changed = true;
                        *request_refresh = true;
                    }

                    // Compact mode-specific filters
                    if state.prefs.mode == "ego" {
                        let current_seed_node = state
                            .response
                            .as_ref()
                            .and_then(|r| r.nodes.iter().find(|n| n.role == "seed").cloned());

                        let seed_label = match &state.ego_seed {
                            Some(EgoSeed::External { title, year, .. }) => {
                                let t = current_seed_node
                                    .as_ref()
                                    .map(|n| n.title.as_str())
                                    .unwrap_or(title.as_str());
                                let yr = year.map(|y| format!("[{y}] ")).unwrap_or_default();
                                format!("[External] {yr}{}", truncate_chars(t, 38))
                            }
                            Some(EgoSeed::Library { paper_id }) => main_papers
                                .iter()
                                .find(|p| &p.paper_id == paper_id)
                                .map(|p| {
                                    let yr = p.year.map(|y| format!("[{y}] ")).unwrap_or_default();
                                    format!("{yr}{}", truncate_chars(&p.title, 42))
                                })
                                .unwrap_or_else(|| "Select paper...".to_string()),
                            None => "Select paper...".to_string(),
                        };

                        ComboBox::from_id_salt("graph_ego_seed_combo")
                            .width(205.0)
                            .selected_text(seed_label)
                            .show_ui(ui, |ui| {
                                for p in &main_papers {
                                    let is_cur = matches!(
                                        &state.ego_seed,
                                        Some(EgoSeed::Library { paper_id }) if paper_id == &p.paper_id
                                    );
                                    let yr = p.year.map(|y| format!("[{y}] ")).unwrap_or_default();
                                    let text = format!("{yr}{}", truncate_chars(&p.title, 60));
                                    if ui.selectable_label(is_cur, text).clicked() && !is_cur {
                                        state.push_history();
                                        state.ego_seed = Some(EgoSeed::Library {
                                            paper_id: p.paper_id.clone(),
                                        });
                                        state.selected_id = None;
                                        state.clear_hover_state();
                                        *request_refresh = true;
                                    }
                                }
                            });

                        if let Some(seed_nd) = current_seed_node
                            && !seed_nd.in_library
                        {
                            let (pill_fill, pill_fg, pill_border) = if dark {
                                (
                                    Color32::from_rgba_unmultiplied(0xf5, 0x9e, 0x0b, 42),
                                    Color32::from_rgb(0xfd, 0xe6, 0x8a),
                                    Color32::from_rgb(0xd9, 0x77, 0x06),
                                )
                            } else {
                                (
                                    Color32::from_rgb(0xfe, 0xf3, 0xc7),
                                    Color32::from_rgb(0x92, 0x40, 0x0e),
                                    Color32::from_rgb(0xf5, 0x9e, 0x0b),
                                )
                            };
                            if icons::icon_button_styled(
                                ui,
                                Icon::Plus,
                                "Add Seed",
                                26.0,
                                11.5,
                                pill_fill,
                                pill_fg,
                                Stroke::new(1.0, pill_border),
                                false,
                            )
                            .on_hover_text("Save this external focus paper to your library")
                            .clicked()
                            {
                                actions.push(GraphAction::AddExternalWork(seed_nd));
                            }
                        }

                        // Refs count selector: All / Top 25 / Top 50 / Top 100
                        ui.label(RichText::new("Refs:").size(11.5).color(pal.text_secondary));
                        let prior_txt = match state.prefs.ego_max_prior {
                            0 => "All",
                            25 => "Top 25",
                            50 => "Top 50",
                            100 => "Top 100",
                            _ => "All",
                        };
                        ComboBox::from_id_salt("graph_ego_prior_combo")
                            .width(68.0)
                            .selected_text(prior_txt)
                            .show_ui(ui, |ui| {
                                for (val, lbl) in [
                                    (0usize, "All"),
                                    (25, "Top 25"),
                                    (50, "Top 50"),
                                    (100, "Top 100"),
                                ] {
                                    if ui
                                        .selectable_label(state.prefs.ego_max_prior == val, lbl)
                                        .clicked()
                                        && state.prefs.ego_max_prior != val
                                    {
                                        state.prefs.ego_max_prior = val;
                                        *prefs_changed = true;
                                        *request_refresh = true;
                                    }
                                }
                            });

                        // Citing slider pill (10..=300, step 10)
                        slider_pill(ui, pal, "Citing:", |ui| {
                            ui.spacing_mut().slider_width = 74.0;
                            let mut citing_val = state.prefs.ego_max_citing.clamp(10, 300);
                            let citing_resp = ui
                                .add(
                                    Slider::new(&mut citing_val, 10..=300)
                                        .step_by(10.0)
                                        .clamping(egui::SliderClamping::Always),
                                )
                                .on_hover_text("Number of follow-up citing papers to fetch");
                            if citing_val != state.prefs.ego_max_citing {
                                state.prefs.ego_max_citing = citing_val;
                            }
                            if citing_resp.drag_stopped()
                                || (citing_resp.changed() && !citing_resp.dragged())
                            {
                                *prefs_changed = true;
                                *request_refresh = true;
                            }
                        });

                        // Citing sort
                        let sort_lbl = if state.prefs.citing_sort == "recent" {
                            "Most Recent"
                        } else {
                            "Most Cited"
                        };
                        ComboBox::from_id_salt("graph_citing_sort_combo")
                            .width(94.0)
                            .selected_text(sort_lbl)
                            .show_ui(ui, |ui| {
                                for (val, lbl) in
                                    [("cited", "Most Cited"), ("recent", "Most Recent")]
                                {
                                    if ui
                                        .selectable_label(state.prefs.citing_sort == val, lbl)
                                        .clicked()
                                        && state.prefs.citing_sort != val
                                    {
                                        state.prefs.citing_sort = val.to_string();
                                        *prefs_changed = true;
                                        *request_refresh = true;
                                    }
                                }
                            });
                    } else {
                        // Collection filter dropdown
                        let col_label = if state.prefs.collection_id.is_empty() {
                            format!("All Library ({})", main_papers.len())
                        } else {
                            collections
                                .iter()
                                .find(|c| c.id == state.prefs.collection_id)
                                .map(|c| format!("{} ({})", c.name, c.paper_count))
                                .unwrap_or_else(|| format!("All Library ({})", main_papers.len()))
                        };
                        ComboBox::from_id_salt("graph_collection_combo")
                            .width(148.0)
                            .selected_text(col_label)
                            .show_ui(ui, |ui| {
                                if ui
                                    .selectable_label(
                                        state.prefs.collection_id.is_empty(),
                                        format!("All Library ({})", main_papers.len()),
                                    )
                                    .clicked()
                                    && !state.prefs.collection_id.is_empty()
                                {
                                    state.prefs.collection_id.clear();
                                    *prefs_changed = true;
                                    *request_refresh = true;
                                }
                                for col in collections {
                                    let is_cur = state.prefs.collection_id == col.id;
                                    if ui
                                        .selectable_label(
                                            is_cur,
                                            format!("{} ({})", col.name, col.paper_count),
                                        )
                                        .clicked()
                                        && !is_cur
                                    {
                                        state.prefs.collection_id = col.id.clone();
                                        *prefs_changed = true;
                                        *request_refresh = true;
                                    }
                                }
                            });

                        if state.prefs.mode == "discovery" {
                            // Min shared selector (compact dropdown matching CitationGraphView.tsx)
                            ui.label(
                                RichText::new("Min shared:")
                                    .size(11.5)
                                    .color(pal.text_secondary),
                            );
                            let cur_ms = state.prefs.min_shared.clamp(1, 10);
                            ComboBox::from_id_salt("graph_min_shared_combo")
                                .width(48.0)
                                .selected_text(format!("{cur_ms}+"))
                                .show_ui(ui, |ui| {
                                    for val in [1usize, 2, 3, 4, 5, 6, 8, 10] {
                                        if ui
                                            .selectable_label(cur_ms == val, format!("{val}+"))
                                            .clicked()
                                            && state.prefs.min_shared != val
                                        {
                                            state.prefs.min_shared = val;
                                            *prefs_changed = true;
                                            *request_refresh = true;
                                        }
                                    }
                                });

                            // Direction filter toggle: All | Cited by Lib | Citing Lib
                            if let Some(idx) = seg_control(
                                ui,
                                [
                                    (
                                        None,
                                        "All",
                                        state.prefs.discovery_direction == "both",
                                        "Show both foundational (cited by library) and follow-up (citing library) unread papers ranked by relevance",
                                    ),
                                    (
                                        None,
                                        "Cited by Lib",
                                        state.prefs.discovery_direction == "cited",
                                        "Only foundational unread papers cited by papers in your library",
                                    ),
                                    (
                                        None,
                                        "Citing Lib",
                                        state.prefs.discovery_direction == "citing",
                                        "Only follow-up unread papers citing papers in your library",
                                    ),
                                ],
                                pal,
                                dark,
                            ) {
                                let next = match idx {
                                    0 => "both",
                                    1 => "cited",
                                    _ => "citing",
                                };
                                if state.prefs.discovery_direction != next {
                                    state.prefs.discovery_direction = next.to_string();
                                    *prefs_changed = true;
                                    *request_refresh = true;
                                }
                            }

                            // Unread slider pill (20..=1000)
                            slider_pill(ui, pal, "Unread:", |ui| {
                                ui.spacing_mut().slider_width = 76.0;
                                let mut md = state.prefs.max_discovered.clamp(20, 1000);
                                let md_resp = ui
                                    .add(
                                        Slider::new(&mut md, 20..=1000)
                                            .step_by(10.0)
                                            .clamping(egui::SliderClamping::Always),
                                    )
                                    .on_hover_text(
                                        "Maximum number of key unread papers to fetch (up to 1,000)",
                                    );
                                if md != state.prefs.max_discovered {
                                    state.prefs.max_discovered = md;
                                }
                                if md_resp.drag_stopped()
                                    || (md_resp.changed() && !md_resp.dragged())
                                {
                                    *prefs_changed = true;
                                    *request_refresh = true;
                                }
                            });
                        }
                    }
                };

                let render_links_toggle =
                    |ui: &mut Ui, state: &mut CitationGraphState, prefs_changed: &mut bool| {
                        if state.prefs.mode != "library" {
                            let tip = if effective_show_cross_links {
                                format!(
                                    "Showing all {} {} links (click to hide until hover)",
                                    format_with_commas(toggleable_edge_count as u64),
                                    if state.prefs.mode == "ego" {
                                        "cross-citation"
                                    } else {
                                        "discovery"
                                    }
                                )
                            } else {
                                format!(
                                    "{} {} links hidden until hover (click to show all)",
                                    format_with_commas(toggleable_edge_count as u64),
                                    if state.prefs.mode == "ego" {
                                        "cross-citation"
                                    } else {
                                        "discovery"
                                    }
                                )
                            };
                            if toolbar_toggle_btn(
                                ui,
                                Icon::Link,
                                "Links",
                                effective_show_cross_links,
                                pal,
                                dark,
                            )
                            .on_hover_text(tip)
                            .clicked()
                            {
                                state.prefs.cross_links_pref = if effective_show_cross_links {
                                    "hover".to_string()
                                } else {
                                    "all".to_string()
                                };
                                *prefs_changed = true;
                            }
                        }
                    };

                let render_size_seg = |ui: &mut Ui,
                                       state: &mut CitationGraphState,
                                       prefs_changed: &mut bool,
                                       layout_changed: &mut bool| {
                    if let Some(idx) = seg_control(
                        ui,
                        [
                            (
                                None,
                                "Relevance",
                                state.prefs.size_by == "relevance",
                                "Scale node size and visual glow by Relevance score (library overlap + citation rate per year)",
                            ),
                            (
                                None,
                                "Times Cited",
                                state.prefs.size_by == "global",
                                "Scale node size by total citations received in OpenAlex",
                            ),
                            (
                                None,
                                "Lib Links",
                                state.prefs.size_by == "library",
                                "Scale node size by number of citation links to your library",
                            ),
                        ],
                        pal,
                        dark,
                    ) {
                        let next = match idx {
                            0 => "relevance",
                            1 => "global",
                            _ => "library",
                        };
                        if state.prefs.size_by != next {
                            state.prefs.size_by = next.to_string();
                            *prefs_changed = true;
                            *layout_changed = true;
                        }
                    }
                };

                let render_layout_seg = |ui: &mut Ui,
                                         state: &mut CitationGraphState,
                                         prefs_changed: &mut bool,
                                         layout_changed: &mut bool| {
                    if let Some(idx) = seg_control(
                        ui,
                        [
                            (
                                None,
                                "Timeline",
                                state.prefs.layout == "timeline",
                                "Arrange papers chronologically from older (left) to newer (right)",
                            ),
                            (
                                None,
                                "Force",
                                state.prefs.layout == "force",
                                "Cluster closely citing papers using multipole physics",
                            ),
                        ],
                        pal,
                        dark,
                    ) {
                        let next = if idx == 0 { "timeline" } else { "force" };
                        if state.prefs.layout != next {
                            state.prefs.layout = next.to_string();
                            *prefs_changed = true;
                            *layout_changed = true;
                        }
                    }
                };

                let render_fit_btn = |ui: &mut Ui, request_fit: &mut bool| {
                    if icons::icon_only_colored(
                        ui,
                        Icon::Maximize,
                        Vec2::splat(28.0),
                        pal.text_secondary,
                        pal.bg_surface,
                        Stroke::new(1.0, pal.border),
                        "Fit & center graph in viewport",
                    )
                    .clicked()
                    {
                        *request_fit = true;
                    }
                };

                let render_refresh_btn =
                    |ui: &mut Ui, loading: bool, request_refresh: &mut bool| {
                        ui.add_enabled_ui(!loading, |ui| {
                            if icons::icon_only_colored(
                                ui,
                                Icon::Refresh,
                                Vec2::splat(28.0),
                                pal.text_secondary,
                                pal.bg_surface,
                                Stroke::new(1.0, pal.border),
                                "Rebuild citation graph from local cache / OpenAlex",
                            )
                            .clicked()
                            {
                                *request_refresh = true;
                            }
                        });
                    };

                let render_inspector_btn = |ui: &mut Ui, inspector_open: &mut bool| {
                    let (fg, fill, border) = if *inspector_open {
                        (pal.accent, pal.accent_soft(dark), pal.accent)
                    } else {
                        (pal.text_secondary, pal.bg_surface, pal.border)
                    };
                    if icons::icon_only_colored(
                        ui,
                        Icon::PanelLeft,
                        Vec2::splat(28.0),
                        fg,
                        fill,
                        Stroke::new(1.0, border),
                        if *inspector_open {
                            "Hide detail inspector panel"
                        } else {
                            "Show detail inspector panel"
                        },
                    )
                    .clicked()
                    {
                        *inspector_open = !*inspector_open;
                    }
                };

                if use_single_row {
                    ui.horizontal(|ui| {
                        render_left(
                            ui,
                            self,
                            &mut prefs_changed,
                            &mut request_refresh,
                            &mut actions,
                        );
                        ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                            render_inspector_btn(ui, &mut self.inspector_open);
                            render_refresh_btn(ui, self.loading, &mut request_refresh);
                            render_fit_btn(ui, &mut request_fit);
                            render_layout_seg(ui, self, &mut prefs_changed, &mut layout_changed);
                            render_size_seg(ui, self, &mut prefs_changed, &mut layout_changed);
                            render_links_toggle(ui, self, &mut prefs_changed);
                        });
                    });
                } else {
                    ui.horizontal_wrapped(|ui| {
                        render_left(
                            ui,
                            self,
                            &mut prefs_changed,
                            &mut request_refresh,
                            &mut actions,
                        );
                        ui.separator();
                        render_links_toggle(ui, self, &mut prefs_changed);
                        render_size_seg(ui, self, &mut prefs_changed, &mut layout_changed);
                        render_layout_seg(ui, self, &mut prefs_changed, &mut layout_changed);
                        render_fit_btn(ui, &mut request_fit);
                        render_refresh_btn(ui, self.loading, &mut request_refresh);
                        render_inspector_btn(ui, &mut self.inspector_open);
                    });
                }
            });

        // Clean bottom border only (matching .graph-toolbar border-bottom)
        let tb_rect = toolbar_resp.response.rect;
        ui.painter().hline(
            tb_rect.x_range(),
            tb_rect.max.y - 0.5,
            Stroke::new(1.0, pal.border),
        );

        if layout_changed {
            self.recompute_layout();
            self.needs_fit = true;
            self.animate_next_fit = self.has_fitted_once;
        }
        if prefs_changed {
            actions.push(GraphAction::SavePrefs(self.prefs.clone()));
        }
        if request_refresh {
            self.needs_fetch = true;
        }
        if request_fit {
            // Fit ONLY animates/fits camera to current positions — NEVER wipes out dragged positions!
            self.needs_fit = true;
            self.animate_next_fit = true;
        }

        // Emit RequestFetch automatically when needed
        if self.needs_fetch && !self.loading {
            let can_fetch = self.prefs.mode != "ego" || self.ego_seed.is_some();
            if can_fetch {
                self.needs_fetch = false;
                self.loading = true;
                self.error = None;
                actions.push(self.build_fetch_action());
            }
        }

        // 2. Right Collapsible & Resizable Detail Panel (cleanly BEFORE CentralPanel so canvas resizes alongside it)
        let mut pivot_node: Option<CitationGraphNode> = None;
        let mut inspector_actions = Vec::new();
        let mut inspector_select: Option<String> = None;
        let mut center_on_node: Option<String> = None;
        let mut inspector_hover: Option<String> = None;
        let mut close_inspector = false;

        if self.inspector_open {
            let max_panel_w = (ui.available_width() - 220.0).clamp(280.0, 580.0);
            let min_panel_w = 280.0_f32.min(max_panel_w);
            let default_panel_w = 350.0_f32.clamp(min_panel_w, max_panel_w);
            let panel_frame = Frame::NONE
                .fill(pal.bg_surface)
                .inner_margin(Margin::symmetric(12, 12));

            Panel::right("citation_graph_inspector")
                .resizable(true)
                .default_size(default_panel_w)
                .min_size(min_panel_w)
                .max_size(max_panel_w)
                .show_separator_line(true)
                .frame(panel_frame)
                .show(ui, |outer_ui| {
                    let avail = outer_ui.max_rect();
                    let panel_w = avail.width().floor().max(200.0);
                    {
                        let mut child_ui = outer_ui.new_child(
                            UiBuilder::new()
                                .max_rect(avail)
                                .layout(egui::Layout::top_down(Align::Min)),
                        );
                        child_ui.set_clip_rect(avail.intersect(outer_ui.clip_rect()));
                        child_ui.set_max_width(panel_w);
                        let ui = &mut child_ui;

                    // Header row (bounded strictly to `panel_w`)
                    ui.allocate_ui_with_layout(
                        vec2(panel_w, 26.0),
                        Layout::right_to_left(Align::Center),
                        |ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            if icons::close_x_button(ui, 22.0, "Collapse panel").clicked() {
                                close_inspector = true;
                            }
                            if self.selected_id.is_some()
                                && icons::icon_button_styled(
                                    ui,
                                    Icon::ArrowLeft,
                                    if panel_w >= 260.0 { "Top Unread" } else { "Back" },
                                    24.0,
                                    12.0,
                                    Color32::TRANSPARENT,
                                    pal.text_secondary,
                                    Stroke::NONE,
                                    true,
                                )
                                .on_hover_text("Clear selection and view top unread papers")
                                .clicked()
                            {
                                inspector_select = Some(String::new());
                            }
                            let rem_w = ui.available_width().max(40.0);
                            ui.allocate_ui_with_layout(
                                vec2(rem_w, 24.0),
                                Layout::left_to_right(Align::Center),
                                |ui| {
                                    ui.set_max_width(rem_w);
                                    if self.selected_id.is_none() {
                                        icons::draw_icon(ui, Icon::Sparkles, 14.0, pal.acronym);
                                    }
                                    ui.add(
                                        Label::new(
                                            RichText::new(if self.selected_id.is_some() {
                                                "Paper Details"
                                            } else {
                                                "Citation Explorer"
                                            })
                                            .strong()
                                            .size(14.0)
                                            .color(pal.text_primary),
                                        )
                                        .truncate(),
                                    );
                                },
                            );
                        },
                    );

                    ui.add_space(6.0);

                    // Sleek node search filter bar sized cleanly inside `panel_w`
                    Frame::new()
                        .fill(if dark { pal.bg_canvas } else { pal.bg_subtle })
                        .stroke(Stroke::new(1.0, pal.border))
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin::symmetric(8, 5))
                        .show(ui, |ui| {
                            let inner_w = (panel_w - 18.0).max(120.0);
                            ui.set_max_width(inner_w);
                            ui.allocate_ui_with_layout(
                                vec2(inner_w, 20.0),
                                Layout::left_to_right(Align::Center),
                                |ui| {
                                    ui.spacing_mut().item_spacing.x = 5.0;
                                    icons::draw_icon(ui, Icon::Search, 12.5, pal.text_muted);
                                    let clear_w = if self.search_filter.is_empty() {
                                        0.0
                                    } else {
                                        23.0
                                    };
                                    let input_w = (inner_w - 12.5 - 5.0 - clear_w - 10.0).max(60.0);
                                    ui.add(
                                        TextEdit::singleline(&mut self.search_filter)
                                            .frame(Frame::NONE)
                                            .desired_width(input_w)
                                            .hint_text("Filter nodes by title, author, year..."),
                                    );
                                    if !self.search_filter.is_empty()
                                        && icons::close_x_button(ui, 18.0, "Clear node filter")
                                            .clicked()
                                    {
                                        self.search_filter.clear();
                                    }
                                },
                            );
                        });

                    ui.add_space(6.0);
                    ui.separator();
                    ui.add_space(4.0);

                    let search_lc_local = self.search_filter.trim().to_ascii_lowercase();

                    let scroll_bar_w = ui.spacing().scroll.allocated_width();
                    ScrollArea::vertical()
                        .id_salt("citation_graph_inspector_scroll")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            let content_w = (panel_w - scroll_bar_w - 4.0)
                                .min(ui.available_width())
                                .floor()
                                .max(180.0);
                            ui.set_max_width(content_w);

                            let selected_node = self.selected_id.as_ref().and_then(|sid| {
                                self.response
                                    .as_ref()
                                    .and_then(|r| r.nodes.iter().find(|n| &n.id == sid).cloned())
                            });

                            if let Some(nd) = selected_node {
                                let graph_nodes =
                                    self.response.as_ref().map(|r| r.nodes.as_slice());
                                render_selected_node_inspector(
                                    ui,
                                    content_w,
                                    &nd,
                                    graph_nodes,
                                    pal,
                                    dark,
                                    &mut inspector_actions,
                                    &mut inspector_select,
                                    &mut center_on_node,
                                    &mut pivot_node,
                                );
                            } else if let Some(resp) = &self.response {
                                render_unread_list_inspector(
                                    ui,
                                    content_w,
                                    resp,
                                    &self.prefs.mode,
                                    &search_lc_local,
                                    pal,
                                    dark,
                                    &mut inspector_actions,
                                    &mut inspector_select,
                                    &mut center_on_node,
                                    &mut inspector_hover,
                                    &mut pivot_node,
                                );
                            } else if self.loading {
                                ui.horizontal(|ui| {
                                    icons::draw_icon(ui, Icon::Loader, 14.0, pal.accent);
                                    ui.add(
                                        Label::new(
                                            RichText::new("Loading citation graph...")
                                                .color(pal.text_muted),
                                        )
                                        .wrap(),
                                    );
                                });
                            } else {
                                ui.add(
                                    Label::new(
                                        RichText::new("Select any paper node on the canvas to inspect its metadata, abstract, and citation links.")
                                            .color(pal.text_muted),
                                    )
                                    .wrap(),
                                );
                            }
                        });
                    }
                    outer_ui.advance_cursor_after_rect(avail);
                });
        }

        if close_inspector {
            self.inspector_open = false;
        }
        if let Some(sel) = inspector_select {
            if sel.is_empty() {
                self.selected_id = None;
            } else {
                self.selected_id = Some(sel);
            }
        }
        actions.extend(inspector_actions);

        let search_lc = self.search_filter.trim().to_ascii_lowercase();

        // 3. Main GPU-rendered Interactive Canvas
        egui::CentralPanel::no_frame().show(ui, |ui| {
            let canvas_rect = ui.available_rect_before_wrap();
            let canvas_size = canvas_rect.size();
            self.last_canvas_size = canvas_size;

            // Leave a 4px clear strip along the right divider when the inspector is open so the
            // canvas drag sensor never steals pointer grabs from `Panel::right`'s resize handle.
            let interact_rect = if self.inspector_open {
                Rect::from_min_max(
                    canvas_rect.min,
                    pos2(
                        (canvas_rect.right() - 4.0).max(canvas_rect.left() + 10.0),
                        canvas_rect.bottom(),
                    ),
                )
            } else {
                canvas_rect
            };
            let response = ui.allocate_rect(interact_rect, Sense::click_and_drag());
            let painter = ui.painter_at(canvas_rect);

            // Auto-fit (snap on first load, smooth ease on subsequent fits / Fit clicks)
            if self.needs_fit
                && !self.positions.is_empty()
                && canvas_size.x > 60.0
                && canvas_size.y > 60.0
            {
                let animate = self.animate_next_fit;
                self.apply_fit_to_viewport(canvas_size, animate);
            }

            // Clicking an Unread card smoothly pans/centers the camera onto that node
            if let Some(target_id) = center_on_node {
                self.pan_to_node_smooth(&target_id, canvas_size);
            }

            // Canvas backdrop (matching CitationGraphView.tsx clean white / dark slate)
            let canvas_bg = if dark {
                Color32::from_rgb(0x0f, 0x17, 0x2a)
            } else {
                Color32::WHITE
            };
            painter.rect_filled(canvas_rect, CornerRadius::ZERO, canvas_bg);

            // Precompute exact overlay rects for hit-test isolation
            let zoom_pill_rect = Rect::from_min_size(
                Pos2::new(canvas_rect.max.x - 14.0 - 94.0, canvas_rect.max.y - 14.0 - 32.0),
                Vec2::new(94.0, 32.0),
            );
            let timeline_header_rect =
                (self.prefs.layout == "timeline" && !self.year_ticks.is_empty()).then(|| {
                    Rect::from_min_size(canvas_rect.min, Vec2::new(canvas_rect.width(), 28.0))
                });
            let prev_legend_rect = self.response.as_ref().map(|resp| {
                self.build_legend_layout(&painter, canvas_rect, resp, pal, dark)
                    .bg_rect
            });

            let popup_open = egui::Popup::is_any_open(ui.ctx());
            let pointer_pos = ui.input(|i| i.pointer.hover_pos());
            let in_overlay = pointer_pos.is_some_and(|p| {
                zoom_pill_rect.contains(p)
                    || prev_legend_rect.is_some_and(|r| r.contains(p))
                    || timeline_header_rect.is_some_and(|r| r.contains(p))
            });
            let canvas_pointer_active = response.hovered() && !popup_open && !in_overlay;

            // Hit-test canvas node (tight visual radius + Seed/Selected/Library draw priority)
            let canvas_hovered = if canvas_pointer_active
                && let Some(ppos) = pointer_pos
            {
                self.hit_test_node(canvas_rect.min, ppos)
            } else {
                None
            };

            // Timeline view keeps nodes strictly fixed in place (drags pan canvas instead)
            if self.prefs.layout == "timeline" {
                self.dragging_node_id = None;
            }

            // Cursor feedback
            if self.dragging_node_id.is_some() || self.panning_canvas {
                ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
            } else if canvas_hovered.is_some() {
                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            }

            // Smooth cursor-anchored zoom via scroll wheel or trackpad pinch (cancels camera easing immediately)
            if canvas_pointer_active && let Some(ppos) = pointer_pos {
                let (scroll_y, pinch_zoom) =
                    ui.input(|i| (i.smooth_scroll_delta.y, i.zoom_delta()));
                let local_mouse = ppos - canvas_rect.min;
                if (pinch_zoom - 1.0).abs() > 0.001 {
                    self.zoom_at_local_point(local_mouse, pinch_zoom);
                } else if scroll_y.abs() > 0.05 {
                    let clamped_dy = scroll_y.clamp(-140.0, 140.0);
                    let factor = (clamped_dy * 0.0026).exp();
                    self.zoom_at_local_point(local_mouse, factor);
                }
            }

            // Drag handling: individual node drag (Force Cluster only) vs canvas pan
            if response.drag_started() && !popup_open && !in_overlay {
                self.begin_canvas_drag(canvas_hovered.clone());
            }
            if response.dragged() {
                self.apply_canvas_drag(response.drag_delta());
            }
            if response.drag_stopped() {
                self.dragging_node_id = None;
                self.panning_canvas = false;
            }

            // Click & double-click handling (isolated from popups & canvas overlays)
            if !popup_open && !in_overlay {
                if response.double_clicked() {
                    if let Some(hit_id) = &canvas_hovered
                        && let Some(resp) = &self.response
                        && let Some(nd) = resp.nodes.iter().find(|n| &n.id == hit_id)
                    {
                        pivot_node = Some(nd.clone());
                    }
                } else if response.clicked() {
                    if let Some(hit_id) = &canvas_hovered {
                        self.selected_id = Some(hit_id.clone());
                        self.inspector_open = true;
                        if self.active_hover_id.as_deref() != Some(hit_id.as_str()) {
                            self.active_hover_id = None;
                            self.hovered_id = None;
                            self.hover_left_since = None;
                        }
                    } else {
                        self.selected_id = None;
                        if self.raw_hover_id.is_none() {
                            self.active_hover_id = None;
                            self.hovered_id = None;
                            self.hover_left_since = None;
                        }
                    }
                }
            }

            // Feed canvas hover AND inspector unread-card hover into the unified dwell/grace pipeline
            let now = Instant::now();
            let raw_candidate = inspector_hover.or_else(|| canvas_hovered.clone());
            let dwell_or_grace_pending = self.update_hover_dwell(raw_candidate, now);

            // Frame-rate-independent smooth exponential interpolation
            let dt = ui.input(|i| i.stable_dt).clamp(0.001, 0.05);
            let mut animating = self.step_camera_animation(dt);
            if self.step_visual_animations(dt, canvas_rect, &search_lc, popup_open) {
                animating = true;
            }

            // Paint graph content
            if let Some(resp) = &self.response {
                if resp.nodes.is_empty() && !self.loading {
                    paint_centered_message(
                        &painter,
                        canvas_rect,
                        "No Citation Links Yet",
                        "Verify DOIs for papers in your Library so IterLit can map citations and discover key unread works.",
                        pal,
                    );
                } else {
                    self.paint_graph_scene(&painter, canvas_rect, resp, &search_lc, pal, dark);
                }
            } else if !self.loading && self.error.is_none() {
                paint_centered_message(
                    &painter,
                    canvas_rect,
                    "Citation Network Graph",
                    "Click Refresh or pick a mode above to visualize your library's citation network.",
                    pal,
                );
            }

            // Steady Hover Preview Card anchored softly beside the hovered node's screen position
            if self.hover_card_alpha > ANIM_EPSILON
                && let Some(card_id) = &self.last_hover_card_id
                && let Some(&(wx, wy, r_world)) = self.positions.get(card_id)
                && let Some(resp) = &self.response
                && let Some(nd) = resp.nodes.iter().find(|n| &n.id == card_id)
            {
                let node_pos = world_to_screen(canvas_rect.min, self.pan, self.zoom, wx, wy);
                let r_screen = (r_world * self.zoom).max(2.2);
                paint_hover_preview(
                    &painter,
                    canvas_rect,
                    node_pos,
                    r_screen,
                    self.hover_card_alpha,
                    nd,
                    pal,
                    dark,
                );
            }

            // Bottom-left compact color-coded Legend overlay (with smooth pill width easing)
            let legend_layout_opt = self
                .response
                .as_ref()
                .map(|resp| self.build_legend_layout(&painter, canvas_rect, resp, pal, dark));
            if let Some(mut legend_layout) = legend_layout_opt {
                let alpha_rate = 1.0 - (-dt / ALPHA_TAU_SECS).exp();
                if self.legend_pill_width <= 1.0 {
                    self.legend_pill_width = legend_layout.target_w;
                } else {
                    self.legend_pill_width +=
                        (legend_layout.target_w - self.legend_pill_width) * alpha_rate;
                    if (legend_layout.target_w - self.legend_pill_width).abs() <= 0.5 {
                        self.legend_pill_width = legend_layout.target_w;
                    } else {
                        animating = true;
                    }
                }
                let max_w = (canvas_rect.width() - 134.0).max(160.0);
                let draw_w = self.legend_pill_width.min(max_w);
                legend_layout.bg_rect = Rect::from_min_size(
                    Pos2::new(canvas_rect.min.x + 14.0, canvas_rect.max.y - 14.0 - 32.0),
                    Vec2::new(draw_w, 32.0),
                );
                paint_legend_overlay(&painter, &legend_layout, pal, dark);
            }

            // Bottom-right crisp 30x30px vector icon Zoom & Fit pill
            self.paint_and_interact_zoom_pill(ui, &painter, zoom_pill_rect, canvas_size, pal, dark);

            // Loading / Error banners floating cleanly at top-center
            if self.loading {
                paint_top_banner(
                    &painter,
                    canvas_rect,
                    Icon::Loader,
                    "Building citation graph via OpenAlex (cached locally)...",
                    pal.accent,
                    pal.bg_surface,
                    pal.text_primary,
                );
            } else if let Some(err) = &self.error {
                paint_top_banner(
                    &painter,
                    canvas_rect,
                    Icon::AlertTriangle,
                    err,
                    pal.danger,
                    pal.bg_surface,
                    pal.danger,
                );
            }

            // Request repaint ONLY while an animation or dwell/grace timer is active (0% idle CPU/GPU)
            if animating || dwell_or_grace_pending {
                ui.ctx().request_repaint();
            }
        });

        // Handle double-click or inspector Focus Ego pivot
        if let Some(nd) = pivot_node
            && self.focus_ego_on_node(&nd)
        {
            actions.push(GraphAction::SavePrefs(self.prefs.clone()));
            self.needs_fetch = false;
            self.loading = true;
            self.error = None;
            actions.push(self.build_fetch_action());
        }

        actions
    }

    fn paint_and_interact_zoom_pill(
        &mut self,
        ui: &mut Ui,
        painter: &egui::Painter,
        pill_rect: Rect,
        canvas_size: Vec2,
        pal: LitPalette,
        dark: bool,
    ) {
        // Subtle drop shadow + crisp rounded pill frame
        painter.rect_filled(
            pill_rect.translate(Vec2::new(0.0, 2.0)),
            CornerRadius::same(9),
            Color32::from_black_alpha(if dark { 72 } else { 18 }),
        );
        painter.rect(
            pill_rect,
            CornerRadius::same(9),
            pal.bg_surface.gamma_multiply(0.95),
            Stroke::new(1.0, pal.border),
            StrokeKind::Inside,
        );

        let inner = pill_rect.shrink(1.0);
        let mut zoom_ui = ui.new_child(
            UiBuilder::new()
                .max_rect(inner)
                .layout(egui::Layout::left_to_right(Align::Center)),
        );
        zoom_ui.spacing_mut().item_spacing = Vec2::ZERO;

        let fit_tip = format!(
            "Fit & center graph ({}%)",
            (self.zoom * 100.0).round() as i32
        );
        let buttons = [
            (
                Icon::ZoomOut,
                CornerRadius {
                    nw: 8,
                    ne: 0,
                    sw: 8,
                    se: 0,
                },
                "Zoom out",
            ),
            (Icon::Maximize, CornerRadius::ZERO, fit_tip.as_str()),
            (
                Icon::ZoomIn,
                CornerRadius {
                    nw: 0,
                    ne: 8,
                    sw: 0,
                    se: 8,
                },
                "Zoom in",
            ),
        ];

        for (idx, (icon, cr, tip)) in buttons.into_iter().enumerate() {
            if idx > 0 {
                let (div_rect, _) = zoom_ui.allocate_exact_size(Vec2::new(1.0, 30.0), Sense::hover());
                zoom_ui.painter().vline(
                    div_rect.center().x,
                    div_rect.y_range(),
                    Stroke::new(1.0, pal.border),
                );
            }
            let (btn_rect, resp) = zoom_ui.allocate_exact_size(Vec2::splat(30.0), Sense::click());
            let hovered = resp.hovered();
            if hovered {
                zoom_ui.painter().rect_filled(btn_rect, cr, pal.bg_subtle);
            }
            let icon_col = if hovered {
                pal.accent
            } else {
                pal.text_secondary
            };
            icons::paint_icon(
                zoom_ui.painter(),
                Rect::from_center_size(btn_rect.center(), Vec2::splat(14.0)),
                icon,
                icon_col,
            );
            let resp = resp.on_hover_text(tip);
            if resp.clicked() {
                match idx {
                    0 => self.zoom_at_local_point_smooth(canvas_size * 0.5, 0.82),
                    1 => self.apply_fit_to_viewport(canvas_size, true),
                    _ => self.zoom_at_local_point_smooth(canvas_size * 0.5, 1.22),
                }
            }
        }
    }

    fn paint_graph_scene(
        &self,
        painter: &egui::Painter,
        canvas_rect: Rect,
        resp: &CitationGraphResponse,
        search_lc: &str,
        pal: LitPalette,
        dark: bool,
    ) {
        let mode = if resp.mode.is_empty() {
            self.prefs.mode.as_str()
        } else {
            resp.mode.as_str()
        };

        // 1. Timeline gridlines & header bar
        if self.prefs.layout == "timeline" && !self.year_ticks.is_empty() {
            let grid_col = if dark {
                Color32::from_rgb(0x1e, 0x29, 0x3b)
            } else {
                Color32::from_rgb(0xee, 0xf2, 0xf7)
            };
            let header_h = 28.0;
            let header_rect =
                Rect::from_min_size(canvas_rect.min, Vec2::new(canvas_rect.width(), header_h));

            // Vertical year lines
            for &(_yr, wx) in &self.year_ticks {
                let sx = canvas_rect.min.x + self.pan.x + wx * self.zoom;
                if sx < canvas_rect.min.x - 2.0 || sx > canvas_rect.max.x + 2.0 {
                    continue;
                }
                painter.vline(
                    sx,
                    (canvas_rect.min.y + header_h)..=canvas_rect.max.y,
                    Stroke::new(1.0, grid_col),
                );
            }

            // Subtle dashed horizontal center spine in Ego Timeline mode
            if mode == "ego" {
                let sy = canvas_rect.min.y + self.pan.y + self.timeline_mid_y * self.zoom;
                if sy >= canvas_rect.min.y + header_h && sy <= canvas_rect.max.y {
                    let dashed = Shape::dashed_line(
                        &[
                            Pos2::new(canvas_rect.min.x, sy),
                            Pos2::new(canvas_rect.max.x, sy),
                        ],
                        Stroke::new(1.0, grid_col),
                        6.0,
                        6.0,
                    );
                    painter.extend(dashed);
                }
            }

            // Sticky top timeline year header bar
            painter.rect_filled(
                header_rect,
                CornerRadius::ZERO,
                pal.bg_surface.gamma_multiply(0.94),
            );
            painter.hline(
                header_rect.x_range(),
                header_rect.max.y,
                Stroke::new(1.0, pal.border),
            );

            let mut last_sx = f32::NEG_INFINITY;
            for &(yr, wx) in &self.year_ticks {
                let sx = canvas_rect.min.x + self.pan.x + wx * self.zoom;
                if sx < canvas_rect.min.x + 22.0 || sx > canvas_rect.max.x - 22.0 {
                    continue;
                }
                if sx - last_sx < 46.0 {
                    continue;
                }
                painter.text(
                    Pos2::new(sx, header_rect.center().y),
                    Align2::CENTER_CENTER,
                    yr.to_string(),
                    FontId::proportional(11.0),
                    pal.text_muted,
                );
                last_sx = sx;
            }
        }

        // 2. Focus neighborhood (uses active dwell hover -> selected -> fading last focus)
        let active_focus_id = self
            .active_hover_id
            .as_deref()
            .or(self.selected_id.as_deref());
        let edge_focus_id = active_focus_id.or(self.last_focus_id.as_deref());
        let fb = if edge_focus_id.is_some() {
            self.focus_blend.clamp(0.0, 1.0)
        } else {
            0.0
        };

        let connected_ids: Option<HashSet<&str>> = active_focus_id.map(|fid| {
            let mut set = HashSet::new();
            set.insert(fid);
            for e in &resp.edges {
                if e.source == fid {
                    set.insert(e.target.as_str());
                }
                if e.target == fid {
                    set.insert(e.source.as_str());
                }
            }
            set
        });

        let search_matches: Option<HashSet<&str>> = if search_lc.is_empty() {
            None
        } else {
            Some(
                resp.nodes
                    .iter()
                    .filter(|nd| node_matches_filter(nd, search_lc))
                    .map(|nd| nd.id.as_str())
                    .collect(),
            )
        };

        let (_, effective_show_cross_links) = self.cross_link_stats(resp);

        // 3. Directed Citation Edges (non-direct first, direct amber/emerald edges on top)
        let mut bg_edges: Vec<&CitationGraphEdge> = Vec::new();
        let mut direct_edges: Vec<&CitationGraphEdge> = Vec::new();
        for e in &resp.edges {
            let is_direct =
                edge_focus_id.is_some_and(|fid| e.source == fid || e.target == fid);
            let is_toggleable = (mode == "ego" && e.kind == "cites")
                || (mode == "discovery" && (e.kind == "discovery" || e.kind == "citing"));
            if is_toggleable && !effective_show_cross_links {
                if is_direct && fb > ANIM_EPSILON {
                    direct_edges.push(e);
                }
            } else if is_direct && fb > ANIM_EPSILON {
                direct_edges.push(e);
            } else {
                bg_edges.push(e);
            }
        }

        let total_drawn = bg_edges.len() + direct_edges.len();
        let draw_curves = total_drawn <= 450;
        let draw_bg_arrows = total_drawn <= 260;
        let cull_rect = canvas_rect.expand(80.0);

        let amber_edge = if dark {
            Color32::from_rgb(0xfb, 0xbf, 0x24)
        } else {
            Color32::from_rgb(0xd9, 0x77, 0x06)
        };
        let emerald_edge = if dark {
            Color32::from_rgb(0x34, 0xd3, 0x99)
        } else {
            Color32::from_rgb(0x05, 0x96, 0x69)
        };

        let paint_edge = |e: &CitationGraphEdge, is_direct_pass: bool| {
            let (Some(&(sx_w, sy_w, sr)), Some(&(tx_w, ty_w, tr))) =
                (self.positions.get(&e.source), self.positions.get(&e.target))
            else {
                return;
            };
            let s_pos = world_to_screen(canvas_rect.min, self.pan, self.zoom, sx_w, sy_w);
            let t_pos = world_to_screen(canvas_rect.min, self.pan, self.zoom, tx_w, ty_w);
            if !cull_rect.intersects(Rect::from_two_pos(s_pos, t_pos)) {
                return;
            }

            let is_outgoing = is_direct_pass && edge_focus_id.is_some_and(|fid| e.source == fid);
            let is_incoming = is_direct_pass && edge_focus_id.is_some_and(|fid| e.target == fid);
            let is_direct = is_outgoing || is_incoming;
            let is_internal = e.kind == "internal";
            let is_cross_cites = mode == "ego" && e.kind == "cites";
            let is_toggleable = is_cross_cites
                || (mode == "discovery" && (e.kind == "discovery" || e.kind == "citing"));
            let is_ego_force_spoke = mode == "ego"
                && self.prefs.layout == "force"
                && (e.kind == "prior" || e.kind == "citing");

            let delta = t_pos - s_pos;
            let dist = delta.length();
            let sr_s = (sr * self.zoom).max(2.2);
            let tr_s = (tr * self.zoom).max(2.2);
            if dist <= sr_s + tr_s + 4.0 {
                return;
            }
            let dir = delta / dist;
            let start = s_pos + dir * (sr_s + 1.5);
            let end = t_pos - dir * (tr_s + 4.0);

            let unfocused_col = if is_internal {
                pal.accent
            } else if is_cross_cites {
                if dark {
                    Color32::from_rgb(0x47, 0x55, 0x69)
                } else {
                    Color32::from_rgb(0x94, 0xa3, 0xb8)
                }
            } else if dark {
                Color32::from_rgb(0x47, 0x55, 0x69)
            } else {
                Color32::from_rgb(0xcb, 0xd5, 0xe1)
            };

            let unfocused_alpha = if is_internal {
                0.72
            } else if is_cross_cites {
                0.34
            } else if is_ego_force_spoke {
                0.18
            } else {
                0.52
            };
            let unfocused_w = if is_internal {
                1.5
            } else if is_cross_cites || is_ego_force_spoke {
                0.9
            } else {
                1.1
            };

            let (edge_col, stroke_w) = if is_direct {
                let direct_col = if is_outgoing { amber_edge } else { emerald_edge };
                if is_toggleable && !effective_show_cross_links {
                    (
                        direct_col.gamma_multiply((0.95 * fb).clamp(0.0, 1.0)),
                        1.4 + 0.8 * fb,
                    )
                } else {
                    let col = lerp_color(unfocused_col, direct_col, fb);
                    let a = (unfocused_alpha + (0.95 - unfocused_alpha) * fb).clamp(0.0, 1.0);
                    (col.gamma_multiply(a), unfocused_w + (2.2 - unfocused_w) * fb)
                }
            } else {
                let dim_target = if is_toggleable { 0.05 } else { 0.08 };
                let a = (unfocused_alpha + (dim_target - unfocused_alpha) * fb).clamp(0.0, 1.0);
                (unfocused_col.gamma_multiply(a), unfocused_w)
            };

            let perp = Vec2::new(-dir.y, dir.x);
            let curve_offset =
                (if is_cross_cites { 16.0 } else { 10.0 }) * self.zoom.clamp(0.45, 1.3);
            let ctrl = Pos2::new(
                (start.x + end.x) * 0.5 + perp.x * curve_offset,
                (start.y + end.y) * 0.5 + perp.y * curve_offset,
            );

            if draw_curves || is_direct {
                painter.add(Shape::QuadraticBezier(
                    QuadraticBezierShape::from_points_stroke(
                        [start, ctrl, end],
                        false,
                        Color32::TRANSPARENT,
                        PathStroke::new(stroke_w, edge_col),
                    ),
                ));
            } else {
                painter.line_segment([start, end], Stroke::new(stroke_w, edge_col));
            }

            let show_bg_arrow =
                is_internal || (!is_cross_cites && !is_ego_force_spoke && draw_bg_arrows);
            let tangent = if draw_curves || is_direct {
                let t_vec = end - ctrl;
                let len = t_vec.length();
                if len > 0.5 { t_vec / len } else { dir }
            } else {
                dir
            };
            if is_direct && fb > 0.08 {
                let arrow_sz = 5.8 + (7.5 - 5.8) * fb;
                paint_arrowhead(painter, end, tangent, arrow_sz, edge_col);
            } else if !is_direct && show_bg_arrow {
                let bg_arrow_fade = (1.0 - fb).clamp(0.0, 1.0);
                if bg_arrow_fade > 0.08 {
                    paint_arrowhead(
                        painter,
                        end,
                        tangent,
                        5.8,
                        edge_col.gamma_multiply(bg_arrow_fade),
                    );
                }
            }
        };

        for e in &bg_edges {
            paint_edge(e, false);
        }
        for e in &direct_edges {
            paint_edge(e, true);
        }

        // 4. Graph Nodes (with frustum culling, smooth opacity easing, zero geometric hover pop)
        let n_nodes = resp.nodes.len();
        let is_large = n_nodes > 220;
        let radius_scale = GraphRadiusScale::from_nodes(&resp.nodes, mode);
        let mut occupied_labels: Vec<Rect> = Vec::with_capacity(128);

        // Draw non-highlighted nodes first, then important/selected/hovered nodes on top,
        // drawing smaller circles before larger ones within each tier so hubs stay prominent.
        let mut draw_order: Vec<&CitationGraphNode> = resp.nodes.iter().collect();
        draw_order.sort_by(|a, b| {
            let tier = |nd: &CitationGraphNode| -> u8 {
                let is_sel = self.selected_id.as_deref() == Some(nd.id.as_str());
                let is_hov = self.active_hover_id.as_deref() == Some(nd.id.as_str());
                if is_hov {
                    4
                } else if is_sel {
                    3
                } else if nd.role == "seed" {
                    2
                } else if nd.in_library || nd.role == "library" {
                    1
                } else {
                    0
                }
            };
            let r_a = self.positions.get(&a.id).map_or(0.0, |p| p.2);
            let r_b = self.positions.get(&b.id).map_or(0.0, |p| p.2);
            tier(a)
                .cmp(&tier(b))
                .then_with(|| r_a.total_cmp(&r_b))
                .then_with(|| a.id.cmp(&b.id))
        });

        for nd in draw_order {
            let Some(&(wx, wy, r_world)) = self.positions.get(&nd.id) else {
                continue;
            };
            let pos = world_to_screen(canvas_rect.min, self.pan, self.zoom, wx, wy);
            // Zero geometric pop: radius is strictly determined by world radius & zoom
            let r_screen = (r_world * self.zoom).max(2.2);
            if !canvas_rect.expand(r_screen + 40.0).contains(pos) {
                continue;
            }

            let is_selected = self.selected_id.as_deref() == Some(nd.id.as_str());
            let is_hovered = self.active_hover_id.as_deref() == Some(nd.id.as_str());
            let is_connected = connected_ids
                .as_ref()
                .is_none_or(|set| set.contains(nd.id.as_str()));
            let is_search_hit = search_matches
                .as_ref()
                .is_none_or(|set| set.contains(nd.id.as_str()));

            let opacity = self
                .node_opacity
                .get(&nd.id)
                .copied()
                .unwrap_or(1.0)
                .clamp(0.0, 1.0);

            let is_unread_ranked = !nd.in_library
                && nd.role != "seed"
                && nd.relevance_score > 0.0
                && nd.relevance_score.is_finite();
            let rel_t = if is_unread_ranked {
                radius_scale.rel_norm(nd.relevance_score)
            } else {
                0.0
            };
            let is_low_rel_resting = is_unread_ranked
                && self.prefs.size_by == "relevance"
                && rel_t < 0.25
                && !is_selected
                && !is_hovered
                && active_focus_id.is_none()
                && search_matches.is_none();
            let visual_opacity = if is_low_rel_resting {
                opacity * 0.72
            } else {
                opacity
            };

            let style = node_role_style(nd, dark);
            let fill = style.fill.gamma_multiply(visual_opacity);
            let stroke_col = style.stroke.gamma_multiply(visual_opacity);
            let text_col = style.text.gamma_multiply(visual_opacity);
            let stroke_w = if is_unread_ranked && rel_t >= 0.45 {
                style.stroke_w + 0.8 * rel_t
            } else {
                style.stroke_w
            };

            // Seed outer soft amber halo ring (matching CitationGraphView.tsx)
            if nd.role == "seed" {
                let ring_fill = Color32::from_rgba_unmultiplied(
                    style.fill.r(),
                    style.fill.g(),
                    style.fill.b(),
                    if dark { 52 } else { 36 },
                )
                .gamma_multiply(opacity);
                painter.circle(
                    pos,
                    r_screen + 6.0,
                    ring_fill,
                    Stroke::new(1.5, style.ring.gamma_multiply(opacity)),
                );
            }

            // Soft luminous outer aura halo for high-relevance unread papers
            if is_unread_ranked && rel_t >= 0.45 {
                let aura_alpha = ((0.14 + 0.16 * rel_t) * opacity).clamp(0.0, 1.0);
                if aura_alpha > 0.01 {
                    painter.circle_filled(
                        pos,
                        r_screen + 3.0 + 4.5 * rel_t,
                        style.ring.gamma_multiply(aura_alpha),
                    );
                }
            }

            // Search match ring
            if search_matches.is_some() && is_search_hit && !is_selected {
                painter.circle_stroke(pos, r_screen + 4.0, Stroke::new(1.8, pal.accent));
            }

            // Subtle soft outer focus halo on hovered node (eases with focus_blend, zero radius pop!)
            let hover_halo_alpha = if self.dragging_node_id.as_deref() == Some(nd.id.as_str()) {
                fb
            } else if is_hovered {
                fb.min(self.hover_card_alpha.max(if self.selected_id.is_none() {
                    fb
                } else {
                    0.0
                }))
            } else if self.active_hover_id.is_none()
                && self.last_hover_card_id.as_deref() == Some(nd.id.as_str())
            {
                self.hover_card_alpha
            } else {
                0.0
            }
            .clamp(0.0, 1.0);

            if hover_halo_alpha > 0.01 {
                let glow_fill = Color32::from_rgba_unmultiplied(
                    pal.accent.r(),
                    pal.accent.g(),
                    pal.accent.b(),
                    (40.0 * hover_halo_alpha) as u8,
                );
                painter.circle_filled(pos, r_screen + 6.0, glow_fill);
                if !is_selected {
                    painter.circle_stroke(
                        pos,
                        r_screen + 3.5,
                        Stroke::new(1.8, pal.accent.gamma_multiply(0.75 * hover_halo_alpha)),
                    );
                }
            }

            // Persistent dashed selection ring (stays visible even while hovering other nodes!)
            if is_selected {
                paint_dashed_circle(
                    painter,
                    pos,
                    r_screen + 5.0,
                    Stroke::new(2.2, pal.accent),
                    4.5,
                    2.5,
                );
            }

            // Node circle body
            painter.circle(pos, r_screen, fill, Stroke::new(stroke_w, stroke_col));

            // Compact metric inside sufficiently large circles
            if r_screen >= 12.0
                && (!is_large || self.zoom >= 0.35 || nd.in_library || nd.role == "seed")
            {
                let metric = if self.prefs.size_by == "relevance" && nd.relevance_score > 0.0 {
                    if nd.relevance_score >= 10.0 {
                        format!("{:.0}", nd.relevance_score)
                    } else {
                        format!("{:.1}", nd.relevance_score)
                    }
                } else if self.prefs.size_by == "library" {
                    let lib_links = nd.in_library_citations + nd.cites_library_count;
                    if lib_links > 0 {
                        lib_links.to_string()
                    } else {
                        String::new()
                    }
                } else if nd.cited_by_count > 0 {
                    format_compact_count(nd.cited_by_count)
                } else {
                    String::new()
                };
                if !metric.is_empty() {
                    let font_sz = if r_screen >= 24.0 {
                        12.0
                    } else if r_screen >= 17.0 {
                        10.5
                    } else {
                        8.5
                    };
                    painter.text(
                        pos,
                        Align2::CENTER_CENTER,
                        metric,
                        FontId::proportional(font_sz),
                        style.inner_text.gamma_multiply(visual_opacity),
                    );
                }
            }

            // Smart label culling for up to 1,000 nodes
            let must_label = nd.role == "seed"
                || is_selected
                || is_hovered
                || (search_matches.is_some() && is_search_hit);
            let eligible_label = must_label
                || (!is_large && self.zoom >= 0.30)
                || (self.zoom >= 0.55)
                || (self.zoom >= 0.36 && (nd.in_library || r_world >= 18.0))
                || (self.zoom >= 0.32 && rel_t >= 0.65)
                || (active_focus_id.is_some() && is_connected && opacity > 0.5);

            if eligible_label && !nd.label.is_empty() {
                let label_pos = Pos2::new(pos.x, pos.y + r_screen + 9.0);
                let font = FontId::proportional(if nd.role == "seed" || is_selected {
                    11.0
                } else {
                    10.2
                });
                let galley = painter.layout_no_wrap(nd.label.clone(), font, text_col);
                let lbl_rect = Align2::CENTER_CENTER
                    .anchor_size(label_pos, galley.size())
                    .expand2(Vec2::new(3.0, 1.0));

                let overlaps =
                    !must_label && occupied_labels.iter().any(|r| r.intersects(lbl_rect));
                if !overlaps {
                    occupied_labels.push(lbl_rect);
                    let backdrop = if dark {
                        Color32::from_rgba_unmultiplied(0x0f, 0x17, 0x2a, 190)
                    } else {
                        Color32::from_rgba_unmultiplied(0xff, 0xff, 0xff, 215)
                    };
                    painter.rect_filled(
                        lbl_rect,
                        CornerRadius::same(3),
                        backdrop.gamma_multiply(opacity),
                    );
                    painter.galley(
                        Pos2::new(lbl_rect.min.x + 3.0, lbl_rect.min.y + 1.0),
                        galley,
                        text_col,
                    );
                }
            }
        }
    }

    fn build_legend_layout(
        &self,
        painter: &egui::Painter,
        canvas_rect: Rect,
        resp: &CitationGraphResponse,
        pal: LitPalette,
        dark: bool,
    ) -> LegendLayout {
        let mode = if resp.mode.is_empty() {
            self.prefs.mode.as_str()
        } else {
            resp.mode.as_str()
        };
        let font = FontId::proportional(11.2);
        let mut dots: Vec<LegendDotItem> = Vec::with_capacity(4);

        // Library dot
        dots.push(LegendDotItem {
            fill: if dark {
                Color32::from_rgb(0x63, 0x66, 0xf1)
            } else {
                Color32::from_rgb(0x4f, 0x46, 0xe5)
            },
            stroke: if dark {
                Color32::from_rgb(0xc7, 0xd2, 0xfe)
            } else {
                Color32::from_rgb(0x31, 0x2e, 0x81)
            },
            halo: None,
            galley: painter.layout_no_wrap(
                format!("Library ({})", resp.stats.library_nodes),
                font.clone(),
                pal.text_secondary,
            ),
        });

        if mode == "ego" {
            dots.push(LegendDotItem {
                fill: Color32::from_rgb(0xf5, 0x9e, 0x0b),
                stroke: if dark {
                    Color32::from_rgb(0xfe, 0xf3, 0xc7)
                } else {
                    Color32::from_rgb(0x92, 0x40, 0x0e)
                },
                halo: Some(Color32::from_rgba_unmultiplied(0xf5, 0x9e, 0x0b, 70)),
                galley: painter.layout_no_wrap(
                    "Seed".to_string(),
                    font.clone(),
                    pal.text_secondary,
                ),
            });
            dots.push(LegendDotItem {
                fill: if dark {
                    Color32::from_rgb(0x45, 0x1a, 0x03)
                } else {
                    Color32::from_rgb(0xff, 0xfb, 0xeb)
                },
                stroke: if dark {
                    Color32::from_rgb(0xfb, 0xbf, 0x24)
                } else {
                    Color32::from_rgb(0xd9, 0x77, 0x06)
                },
                halo: None,
                galley: painter.layout_no_wrap(
                    format!(
                        "Refs ({}/{})",
                        resp.stats.shown_prior, resp.stats.total_prior_available
                    ),
                    font.clone(),
                    pal.text_secondary,
                ),
            });
            dots.push(LegendDotItem {
                fill: if dark {
                    Color32::from_rgb(0x06, 0x4e, 0x3b)
                } else {
                    Color32::from_rgb(0xec, 0xfd, 0xf5)
                },
                stroke: if dark {
                    Color32::from_rgb(0x34, 0xd3, 0x99)
                } else {
                    Color32::from_rgb(0x05, 0x96, 0x69)
                },
                halo: None,
                galley: painter.layout_no_wrap(
                    format!(
                        "Citing ({}/{})",
                        resp.stats.shown_citing,
                        format_compact_count(resp.stats.total_citing_available as i64)
                    ),
                    font.clone(),
                    pal.text_secondary,
                ),
            });
        } else if mode == "discovery" {
            let citing_unread_count = resp
                .nodes
                .iter()
                .filter(|n| !n.in_library && n.role == "citing")
                .count();
            let foundational_unread_count = resp
                .nodes
                .iter()
                .filter(|n| !n.in_library && n.role != "citing")
                .count();

            if foundational_unread_count > 0 || citing_unread_count == 0 {
                let label = if citing_unread_count > 0 {
                    format!("Foundational ({foundational_unread_count})")
                } else {
                    format!(
                        "Key Unread ({}/{})",
                        resp.stats.discovered_nodes, resp.stats.total_discovered_available
                    )
                };
                dots.push(LegendDotItem {
                    fill: if dark {
                        Color32::from_rgb(0x45, 0x1a, 0x03)
                    } else {
                        Color32::from_rgb(0xff, 0xfb, 0xeb)
                    },
                    stroke: if dark {
                        Color32::from_rgb(0xfb, 0xbf, 0x24)
                    } else {
                        Color32::from_rgb(0xd9, 0x77, 0x06)
                    },
                    halo: None,
                    galley: painter.layout_no_wrap(label, font.clone(), pal.text_secondary),
                });
            }

            if citing_unread_count > 0 {
                dots.push(LegendDotItem {
                    fill: if dark {
                        Color32::from_rgb(0x06, 0x4e, 0x3b)
                    } else {
                        Color32::from_rgb(0xec, 0xfd, 0xf5)
                    },
                    stroke: if dark {
                        Color32::from_rgb(0x34, 0xd3, 0x99)
                    } else {
                        Color32::from_rgb(16, 185, 129)
                    },
                    halo: None,
                    galley: painter.layout_no_wrap(
                        format!("Follow-up ({citing_unread_count})"),
                        font.clone(),
                        pal.text_secondary,
                    ),
                });
            }
        }

        let mut left_w = 12.0; // left inner padding
        for item in &dots {
            left_w += 14.0 + item.galley.size().x + 11.0;
        }
        left_w += 10.0; // vertical divider + gap

        let amber_fg = if dark {
            Color32::from_rgb(0xfb, 0xbf, 0x24)
        } else {
            Color32::from_rgb(0xd9, 0x77, 0x06)
        };
        let amber_bg = if dark {
            Color32::from_rgba_unmultiplied(0xd9, 0x77, 0x06, 48)
        } else {
            Color32::from_rgb(0xfe, 0xf3, 0xc7)
        };
        let emerald_fg = if dark {
            Color32::from_rgb(0x34, 0xd3, 0x99)
        } else {
            Color32::from_rgb(0x05, 0x96, 0x69)
        };
        let emerald_bg = if dark {
            Color32::from_rgba_unmultiplied(0x05, 0x96, 0x69, 48)
        } else {
            Color32::from_rgb(0xd1, 0xfa, 0xe5)
        };

        let edges_galley = painter.layout_no_wrap(
            format!("{} edges", resp.edges.len()),
            font.clone(),
            pal.text_muted,
        );
        let edges_w = edges_galley.size().x + 12.0;

        let eff_focus = self
            .active_hover_id
            .as_deref()
            .or(self.selected_id.as_deref())
            .or(self.last_focus_id.as_deref());
        let fb = if eff_focus.is_some() {
            self.focus_blend.clamp(0.0, 1.0)
        } else {
            0.0
        };

        let (cites_galley, cited_by_galley, focus_tail_w) = if let Some(fid) = eff_focus {
            let out_c = resp.edges.iter().filter(|e| e.source == fid).count();
            let in_c = resp.edges.iter().filter(|e| e.target == fid).count();
            let cg = painter.layout_no_wrap(
                format!("References ({out_c})"),
                FontId::proportional(11.0),
                amber_fg,
            );
            let bg = painter.layout_no_wrap(
                format!("Cited by ({in_c})"),
                FontId::proportional(11.0),
                emerald_fg,
            );
            let c_pill_w = 6.0 + 11.0 + 4.0 + cg.size().x + 7.0;
            let b_pill_w = 6.0 + 11.0 + 4.0 + bg.size().x + 7.0;
            (Some(cg), Some(bg), c_pill_w + 6.0 + b_pill_w + 10.0)
        } else {
            (None, None, edges_w)
        };

        let tail_w = edges_w + (focus_tail_w - edges_w) * fb;
        let target_w = left_w + tail_w;
        let max_w = (canvas_rect.width() - 134.0).max(160.0);
        let draw_w = if self.legend_pill_width > 1.0 {
            self.legend_pill_width.min(max_w)
        } else {
            target_w.min(max_w)
        };

        let bg_rect = Rect::from_min_size(
            Pos2::new(canvas_rect.min.x + 14.0, canvas_rect.max.y - 14.0 - 32.0),
            Vec2::new(draw_w, 32.0),
        );

        LegendLayout {
            bg_rect,
            target_w,
            dots,
            edges_galley,
            cites_galley,
            cited_by_galley,
            focus_blend: fb,
            amber_fg,
            amber_bg,
            emerald_fg,
            emerald_bg,
        }
    }
}

struct LegendDotItem {
    fill: Color32,
    stroke: Color32,
    halo: Option<Color32>,
    galley: Arc<egui::Galley>,
}

struct LegendLayout {
    bg_rect: Rect,
    target_w: f32,
    dots: Vec<LegendDotItem>,
    edges_galley: Arc<egui::Galley>,
    cites_galley: Option<Arc<egui::Galley>>,
    cited_by_galley: Option<Arc<egui::Galley>>,
    focus_blend: f32,
    amber_fg: Color32,
    amber_bg: Color32,
    emerald_fg: Color32,
    emerald_bg: Color32,
}

fn paint_legend_overlay(
    painter: &egui::Painter,
    layout: &LegendLayout,
    pal: LitPalette,
    dark: bool,
) {
    let bg_rect = layout.bg_rect;
    let cy = bg_rect.center().y;

    painter.rect_filled(
        bg_rect.translate(Vec2::new(0.0, 2.0)),
        CornerRadius::same(9),
        Color32::from_black_alpha(if dark { 68 } else { 16 }),
    );
    painter.rect(
        bg_rect,
        CornerRadius::same(9),
        pal.bg_surface.gamma_multiply(0.94),
        Stroke::new(1.0, pal.border),
        StrokeKind::Inside,
    );

    let clipped = painter.with_clip_rect(bg_rect.shrink2(Vec2::new(6.0, 2.0)));
    let mut x = bg_rect.min.x + 12.0;

    for item in &layout.dots {
        let dot_c = Pos2::new(x + 4.5, cy);
        if let Some(halo) = item.halo {
            clipped.circle_filled(dot_c, 6.5, halo);
        }
        clipped.circle(dot_c, 4.2, item.fill, Stroke::new(1.6, item.stroke));
        x += 14.0;
        let w = item.galley.size().x;
        let h = item.galley.size().y;
        clipped.galley(
            Pos2::new(x, cy - h * 0.5),
            Arc::clone(&item.galley),
            pal.text_secondary,
        );
        x += w + 11.0;
    }

    // Crisp 1px vertical separator
    clipped.vline(x, (cy - 7.0)..=(cy + 7.0), Stroke::new(1.0, pal.border));
    x += 10.0;

    let fb = layout.focus_blend.clamp(0.0, 1.0);
    let edges_alpha = (1.0 - fb).clamp(0.0, 1.0);

    // Cross-fade muted edge count out while amber/emerald citation pills fade in
    if edges_alpha > 0.02 {
        let col = pal.text_muted.gamma_multiply(edges_alpha);
        let eg = clipped.layout_no_wrap(
            layout.edges_galley.text().to_string(),
            FontId::proportional(11.2),
            col,
        );
        let h = eg.size().y;
        clipped.galley(Pos2::new(x, cy - h * 0.5), eg, col);
    }

    if fb > 0.02
        && let (Some(cites_g), Some(cited_by_g)) = (&layout.cites_galley, &layout.cited_by_galley)
    {
        let mut px = x;

        // Amber "References (N)" pill with crisp Icon::ArrowRight
        let cites_fg = layout.amber_fg.gamma_multiply(fb);
        let cites_bg = layout.amber_bg.gamma_multiply(fb);
        let cites_border = layout.amber_fg.gamma_multiply((0.35 * fb).clamp(0.0, 1.0));
        let cg = clipped.layout_no_wrap(
            cites_g.text().to_string(),
            FontId::proportional(11.0),
            cites_fg,
        );
        let c_pill_w = 6.0 + 11.0 + 4.0 + cg.size().x + 7.0;
        let c_pill_rect =
            Rect::from_min_size(Pos2::new(px, cy - 10.0), Vec2::new(c_pill_w, 20.0));
        clipped.rect(
            c_pill_rect,
            CornerRadius::same(10),
            cites_bg,
            Stroke::new(1.0, cites_border),
            StrokeKind::Inside,
        );
        icons::paint_icon(
            &clipped,
            Rect::from_center_size(Pos2::new(px + 11.5, cy), Vec2::splat(11.0)),
            Icon::ArrowRight,
            cites_fg,
        );
        let ch = cg.size().y;
        clipped.galley(Pos2::new(px + 21.0, cy - ch * 0.5), cg, cites_fg);
        px += c_pill_w + 6.0;

        // Emerald "Cited by (N)" pill with crisp Icon::ArrowLeft
        let cited_fg = layout.emerald_fg.gamma_multiply(fb);
        let cited_bg = layout.emerald_bg.gamma_multiply(fb);
        let cited_border = layout.emerald_fg.gamma_multiply((0.35 * fb).clamp(0.0, 1.0));
        let bg = clipped.layout_no_wrap(
            cited_by_g.text().to_string(),
            FontId::proportional(11.0),
            cited_fg,
        );
        let b_pill_w = 6.0 + 11.0 + 4.0 + bg.size().x + 7.0;
        let b_pill_rect =
            Rect::from_min_size(Pos2::new(px, cy - 10.0), Vec2::new(b_pill_w, 20.0));
        clipped.rect(
            b_pill_rect,
            CornerRadius::same(10),
            cited_bg,
            Stroke::new(1.0, cited_border),
            StrokeKind::Inside,
        );
        icons::paint_icon(
            &clipped,
            Rect::from_center_size(Pos2::new(px + 11.5, cy), Vec2::splat(11.0)),
            Icon::ArrowLeft,
            cited_fg,
        );
        let bh = bg.size().y;
        clipped.galley(Pos2::new(px + 21.0, cy - bh * 0.5), bg, cited_fg);
    }
}

/* ---------------- Node Role Palette ---------------- */

struct NodeVisualStyle {
    fill: Color32,
    stroke: Color32,
    stroke_w: f32,
    ring: Color32,
    text: Color32,
    inner_text: Color32,
}

fn node_role_style(nd: &CitationGraphNode, dark: bool) -> NodeVisualStyle {
    // Matches CitationGraphView.tsx getNodeColors()
    if nd.is_retracted {
        return if dark {
            NodeVisualStyle {
                fill: Color32::from_rgb(0x45, 0x0a, 0x0a),
                stroke: Color32::from_rgb(0xf8, 0x71, 0x71),
                stroke_w: 2.6,
                ring: Color32::from_rgb(0xf8, 0x71, 0x71),
                text: Color32::from_rgb(0xfc, 0xa5, 0xa5),
                inner_text: Color32::from_rgb(0xfc, 0xa5, 0xa5),
            }
        } else {
            NodeVisualStyle {
                fill: Color32::from_rgb(0xfe, 0xe2, 0xe2),
                stroke: Color32::from_rgb(0xdc, 0x26, 0x26),
                stroke_w: 2.6,
                ring: Color32::from_rgb(0xdc, 0x26, 0x26),
                text: Color32::from_rgb(0x99, 0x1b, 0x1b),
                inner_text: Color32::from_rgb(0x99, 0x1b, 0x1b),
            }
        };
    }

    if nd.role == "seed" {
        // Seed = warm amber-gold + outer halo ring
        if dark {
            NodeVisualStyle {
                fill: Color32::from_rgb(0xf5, 0x9e, 0x0b),
                stroke: Color32::from_rgb(0xfe, 0xf3, 0xc7),
                stroke_w: 2.8,
                ring: Color32::from_rgb(0xf5, 0x9e, 0x0b),
                text: Color32::from_rgb(0xfe, 0xf3, 0xc7),
                inner_text: Color32::WHITE,
            }
        } else {
            NodeVisualStyle {
                fill: Color32::from_rgb(0xf5, 0x9e, 0x0b),
                stroke: Color32::from_rgb(0x92, 0x40, 0x0e),
                stroke_w: 2.8,
                ring: Color32::from_rgb(0xf5, 0x9e, 0x0b),
                text: Color32::from_rgb(0x0f, 0x17, 0x2a),
                inner_text: Color32::WHITE,
            }
        }
    } else if nd.in_library || nd.role == "library" {
        // Library = indigo
        if dark {
            NodeVisualStyle {
                fill: Color32::from_rgb(0x63, 0x66, 0xf1),
                stroke: Color32::from_rgb(0xc7, 0xd2, 0xfe),
                stroke_w: 1.8,
                ring: Color32::from_rgb(0x81, 0x8c, 0xf8),
                text: Color32::from_rgb(0xf1, 0xf5, 0xf9),
                inner_text: Color32::WHITE,
            }
        } else {
            NodeVisualStyle {
                fill: Color32::from_rgb(0x4f, 0x46, 0xe5),
                stroke: Color32::from_rgb(0x31, 0x2e, 0x81),
                stroke_w: 1.8,
                ring: Color32::from_rgb(0x63, 0x66, 0xf1),
                text: Color32::from_rgb(0x1e, 0x29, 0x3b),
                inner_text: Color32::WHITE,
            }
        }
    } else if nd.role == "citing" {
        // Follow-up citing = teal/emerald (#10B981)
        if dark {
            NodeVisualStyle {
                fill: Color32::from_rgb(0x06, 0x4e, 0x3b),
                stroke: Color32::from_rgb(0x34, 0xd3, 0x99),
                stroke_w: 2.2,
                ring: Color32::from_rgb(0x34, 0xd3, 0x99),
                text: Color32::from_rgb(0xa7, 0xf3, 0xd0),
                inner_text: Color32::from_rgb(0xa7, 0xf3, 0xd0),
            }
        } else {
            NodeVisualStyle {
                fill: Color32::from_rgb(0xec, 0xfd, 0xf5),
                stroke: Color32::from_rgb(16, 185, 129),
                stroke_w: 2.2,
                ring: Color32::from_rgb(16, 185, 129),
                text: Color32::from_rgb(0x06, 0x5f, 0x46),
                inner_text: Color32::from_rgb(0x06, 0x5f, 0x46),
            }
        }
    } else {
        // Referenced (prior) & Key Unread (discovered) = amber
        if dark {
            NodeVisualStyle {
                fill: Color32::from_rgb(0x45, 0x1a, 0x03),
                stroke: Color32::from_rgb(0xfb, 0xbf, 0x24),
                stroke_w: 2.2,
                ring: Color32::from_rgb(0xfb, 0xbf, 0x24),
                text: Color32::from_rgb(0xfd, 0xe6, 0x8a),
                inner_text: Color32::from_rgb(0xfd, 0xe6, 0x8a),
            }
        } else {
            NodeVisualStyle {
                fill: Color32::from_rgb(0xff, 0xfb, 0xeb),
                stroke: Color32::from_rgb(0xd9, 0x77, 0x06),
                stroke_w: 2.2,
                ring: Color32::from_rgb(0xf5, 0x9e, 0x0b),
                text: Color32::from_rgb(0x78, 0x35, 0x0f),
                inner_text: Color32::from_rgb(0x78, 0x35, 0x0f),
            }
        }
    }
}

/* ---------------- Inspector Sub-Views ---------------- */

#[allow(clippy::too_many_arguments)]
fn render_selected_node_inspector(
    ui: &mut Ui,
    content_w: f32,
    nd: &CitationGraphNode,
    graph_nodes: Option<&[CitationGraphNode]>,
    pal: LitPalette,
    dark: bool,
    actions: &mut Vec<GraphAction>,
    select_out: &mut Option<String>,
    center_out: &mut Option<String>,
    pivot_node: &mut Option<CitationGraphNode>,
) {
    // Role + Year + Relevance + Retracted pills
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(5.0, 4.0);
        let (role_lbl, fg, bg) = role_badge_info(nd, dark);
        theme::pill_badge(ui, role_lbl, fg, bg);

        if let Some(yr) = nd.year {
            theme::pill_badge(ui, &yr.to_string(), pal.text_secondary, pal.bg_subtle);
        }
        if nd.relevance_score > 0.0 {
            theme::pill_badge(
                ui,
                &format!("Relevance: {:.1}", nd.relevance_score),
                pal.accent,
                pal.accent_soft(dark),
            );
        }
        if nd.is_retracted {
            let r_bg = if dark {
                Color32::from_rgb(0x45, 0x0a, 0x0a)
            } else {
                Color32::from_rgb(0xfe, 0xe2, 0xe2)
            };
            pill_badge_with_icon(ui, Icon::AlertTriangle, "Retracted", pal.danger, r_bg);
        }
    });

    ui.add_space(6.0);
    ui.add(
        Label::new(
            RichText::new(&nd.title)
                .strong()
                .size(14.5)
                .color(pal.text_primary),
        )
        .wrap(),
    );
    let compact_authors = lit_core::metadata::format_authors_compact_str(&nd.authors);
    if !compact_authors.is_empty() {
        ui.add_space(3.0);
        ui.add(
            Label::new(
                RichText::new(compact_authors)
                    .size(12.0)
                    .color(pal.text_secondary),
            )
            .wrap(),
        );
    }
    if !nd.journal.is_empty() {
        ui.add_space(2.0);
        ui.add(
            Label::new(
                RichText::new(&nd.journal)
                    .italics()
                    .size(11.5)
                    .color(pal.text_muted),
            )
            .wrap(),
        );
    }

    ui.add_space(10.0);

    // Responsive 2-column stat cards strictly sized to `content_w`
    let card_w = ((content_w - 8.0) * 0.5).floor().max(84.0);
    let times_cited_label = match format_citation_rate(nd.cited_by_count, nd.year) {
        Some(rate) => format!("Times Cited ({rate})"),
        None => "Times Cited".to_string(),
    };
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        metric_box(
            ui,
            card_w,
            &format_with_commas(nd.cited_by_count.max(0) as u64),
            &times_cited_label,
            pal,
        );
        metric_box(
            ui,
            card_w,
            &nd.in_library_citations.to_string(),
            "Cited by Your Library",
            pal,
        );
    });
    if nd.cites_library_count > 0 || nd.relevance_score > 0.0 {
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if nd.cites_library_count > 0 {
                metric_box(
                    ui,
                    card_w,
                    &nd.cites_library_count.to_string(),
                    "Cites Your Library",
                    pal,
                );
            }
            if nd.relevance_score > 0.0 {
                metric_box(
                    ui,
                    card_w,
                    &format!("{:.1}", nd.relevance_score),
                    "Relevance Score",
                    pal,
                );
            }
        });
    }

    ui.add_space(10.0);

    // Crisp vector icon action buttons (wrapped neatly so narrow panels never clip)
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
        if nd.in_library
            && let Some(pid) = nd.paper_id.as_ref().filter(|s| !s.is_empty())
        {
            if nd.has_pdf {
                if icons::icon_button_colored(
                    ui,
                    Icon::BookOpen,
                    "Open PDF",
                    pal.accent,
                    Color32::WHITE,
                    Stroke::NONE,
                )
                .clicked()
                {
                    actions.push(GraphAction::OpenPaper(pid.clone()));
                }
                if icons::outlined_icon_button(ui, Icon::Library, "Library", false).clicked() {
                    actions.push(GraphAction::SelectInLibrary(pid.clone()));
                }
            } else if icons::icon_button_colored(
                ui,
                Icon::Library,
                "View in Library",
                pal.accent,
                Color32::WHITE,
                Stroke::NONE,
            )
            .clicked()
            {
                actions.push(GraphAction::SelectInLibrary(pid.clone()));
            }
        } else if icons::icon_button_colored(
            ui,
            Icon::Plus,
            "Library",
            pal.accent,
            Color32::WHITE,
            Stroke::NONE,
        )
        .on_hover_text("Add paper to your library")
        .clicked()
        {
            actions.push(GraphAction::AddExternalWork(nd.clone()));
        }

        let can_focus = nd.role != "seed"
            && ((nd.in_library && nd.paper_id.as_ref().is_some_and(|s| !s.is_empty()))
                || !nd.openalex_id.is_empty());
        if can_focus
            && icons::outlined_icon_button(ui, Icon::GitBranch, "Focus Ego", false)
                .on_hover_text("Explore references and follow-up citing papers around this paper")
                .clicked()
        {
            *pivot_node = Some(nd.clone());
        }

        let online_url = nd
            .doi
            .as_ref()
            .filter(|d| !d.trim().is_empty())
            .map(|d| format!("https://doi.org/{}", d.trim()))
            .or_else(|| {
                (!nd.openalex_id.trim().is_empty())
                    .then(|| format!("https://openalex.org/{}", nd.openalex_id.trim()))
            });
        if let Some(url) = online_url
            && icons::outlined_icon_button(ui, Icon::ExternalLink, "Online", false)
                .on_hover_text(&url)
                .clicked()
        {
            actions.push(GraphAction::OpenUrl(url));
        }
    });

    // Library papers citing this node
    render_library_title_list(
        ui,
        content_w,
        &format!("CITED BY {} IN YOUR LIBRARY", nd.cited_by_library_titles.len()),
        pal.acronym,
        &nd.cited_by_library_titles,
        graph_nodes,
        pal,
        dark,
        select_out,
        center_out,
    );

    // Library papers cited by this node
    let cites_dot = if dark {
        Color32::from_rgb(0x34, 0xd3, 0x99)
    } else {
        Color32::from_rgb(16, 185, 129)
    };
    render_library_title_list(
        ui,
        content_w,
        &format!("CITES {} IN YOUR LIBRARY", nd.cites_library_titles.len()),
        cites_dot,
        &nd.cites_library_titles,
        graph_nodes,
        pal,
        dark,
        select_out,
        center_out,
    );

    // Abstract
    if !nd.abstract_text.trim().is_empty() {
        ui.add_space(12.0);
        ui.separator();
        ui.add_space(4.0);
        ui.add(
            Label::new(
                RichText::new("ABSTRACT")
                    .strong()
                    .size(11.0)
                    .color(pal.text_muted),
            )
            .wrap(),
        );
        ui.add_space(5.0);
        ui.add(
            Label::new(
                RichText::new(nd.abstract_text.trim())
                    .size(12.0)
                    .color(pal.text_secondary),
            )
            .wrap(),
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn render_library_title_list(
    ui: &mut Ui,
    content_w: f32,
    heading: &str,
    dot_color: Color32,
    titles: &[String],
    graph_nodes: Option<&[CitationGraphNode]>,
    pal: LitPalette,
    dark: bool,
    select_out: &mut Option<String>,
    center_out: &mut Option<String>,
) {
    if titles.is_empty() {
        return;
    }
    ui.add_space(12.0);
    ui.separator();
    ui.add_space(4.0);
    ui.add(
        Label::new(
            RichText::new(heading)
                .strong()
                .size(11.0)
                .color(pal.text_muted),
        )
        .wrap(),
    );
    ui.add_space(5.0);

    let row_inner_w = (content_w - 8.0).max(120.0);
    let text_w = (row_inner_w - 14.0).max(100.0);

    for (idx, title) in titles.iter().enumerate() {
        let matched_id = graph_nodes.and_then(|nodes| {
            nodes
                .iter()
                .find(|n| n.in_library && n.title.eq_ignore_ascii_case(title.trim()))
                .map(|n| n.id.clone())
        });
        let row_ir = ui.scope_builder(
            UiBuilder::new()
                .id_salt((heading, idx))
                .sense(if matched_id.is_some() {
                    Sense::click()
                } else {
                    Sense::hover()
                }),
            |ui| {
                let hovered = matched_id.is_some() && ui.response().hovered();
                let row_bg = if hovered {
                    if dark {
                        Color32::from_rgba_unmultiplied(0x1e, 0x29, 0x3b, 185)
                    } else {
                        pal.bg_subtle
                    }
                } else {
                    Color32::TRANSPARENT
                };
                Frame::NONE
                    .fill(row_bg)
                    .corner_radius(CornerRadius::same(5))
                    .inner_margin(Margin::symmetric(4, 3))
                    .show(ui, |ui| {
                        ui.set_min_width(row_inner_w);
                        ui.set_max_width(row_inner_w);
                        ui.horizontal_top(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            let (dot_r, _) =
                                ui.allocate_exact_size(vec2(6.0, 14.0), Sense::hover());
                            ui.painter().circle_filled(
                                pos2(dot_r.center().x, dot_r.top() + 7.0),
                                2.3,
                                dot_color,
                            );
                            ui.allocate_ui_with_layout(
                                vec2(text_w, 0.0),
                                Layout::top_down(Align::LEFT),
                                |ui| {
                                    ui.set_min_width(text_w);
                                    ui.set_max_width(text_w);
                                    let text_col = if hovered {
                                        pal.accent
                                    } else {
                                        pal.text_secondary
                                    };
                                    ui.add(
                                        Label::new(
                                            RichText::new(title).size(11.8).color(text_col),
                                        )
                                        .wrap(),
                                    );
                                },
                            );
                        });
                    });
            },
        );
        if let Some(target_id) = matched_id {
            let resp = row_ir
                .response
                .on_hover_cursor(CursorIcon::PointingHand)
                .on_hover_text("Click to inspect & center this library paper");
            if resp.clicked() {
                *select_out = Some(target_id.clone());
                *center_out = Some(target_id);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_unread_list_inspector(
    ui: &mut Ui,
    content_w: f32,
    resp: &CitationGraphResponse,
    mode: &str,
    search_lc: &str,
    pal: LitPalette,
    dark: bool,
    actions: &mut Vec<GraphAction>,
    select_out: &mut Option<String>,
    center_out: &mut Option<String>,
    hover_out: &mut Option<String>,
    pivot_node: &mut Option<CitationGraphNode>,
) {
    let heading = match mode {
        "library" => "Click any paper to inspect",
        "ego" => "Top Unread Referenced & Citing Papers",
        _ => "Key Unread Papers to Consider",
    };
    let subtitle = match mode {
        "library" => {
            "Hover a dot to trace its citation links, double-click any paper to focus its ego graph, or switch to Key Unread to discover foundational & follow-up works."
        }
        "ego" => {
            "Double-click any paper — even external ones — to pivot the ego graph without adding it to your library."
        }
        _ => {
            "Ranked by citation relevance to your library (cited by & citing your papers). Click to inspect & center, or double-click to focus Ego."
        }
    };

    ui.add(
        Label::new(
            RichText::new(heading)
                .strong()
                .size(13.5)
                .color(pal.text_primary),
        )
        .wrap(),
    );
    ui.add_space(2.0);
    ui.add(Label::new(RichText::new(subtitle).size(11.5).color(pal.text_muted)).wrap());
    ui.add_space(8.0);

    let mut unread: Vec<&CitationGraphNode> = resp
        .nodes
        .iter()
        .filter(|n| !n.in_library && (search_lc.is_empty() || node_matches_filter(n, search_lc)))
        .collect();
    unread.sort_by(|a, b| {
        b.relevance_score
            .total_cmp(&a.relevance_score)
            .then_with(|| {
                (b.in_library_citations + b.cites_library_count)
                    .cmp(&(a.in_library_citations + a.cites_library_count))
            })
            .then_with(|| b.cited_by_count.cmp(&a.cited_by_count))
            .then_with(|| a.id.cmp(&b.id))
    });
    unread.truncate(20);

    if unread.is_empty() {
        ui.add(
            Label::new(
                RichText::new(if mode == "library" {
                    "Select any dot on the canvas to inspect metadata and jump to its PDF."
                } else {
                    "No matching unread papers. Try lowering Min shared or clearing the filter."
                })
                .size(12.0)
                .color(pal.text_muted),
            )
            .wrap(),
        );
        return;
    }

    let card_inner_w = (content_w - 20.0).max(140.0);
    let title_w = (card_inner_w - 68.0).max(80.0);

    for nd in unread {
        // Use UiBuilder::sense(Sense::click()) so the card's WidgetRect is registered BEFORE
        // the inner "+ Add" button — clicking "+ Add" ALWAYS adds without ever being stolen!
        let card_ir = ui.scope_builder(
            UiBuilder::new()
                .id_salt(("unread_item", &nd.id))
                .sense(Sense::click()),
            |ui| {
                let card_hovered = ui.response().contains_pointer();
                let card_fill = if card_hovered {
                    if dark {
                        Color32::from_rgba_unmultiplied(0x1e, 0x29, 0x3b, 225)
                    } else {
                        Color32::WHITE
                    }
                } else {
                    pal.bg_subtle
                };
                let card_border = if card_hovered {
                    pal.accent
                } else {
                    pal.border
                };

                let mut add_clicked = false;
                Frame::new()
                    .fill(card_fill)
                    .stroke(Stroke::new(1.0, card_border))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        ui.set_min_width(card_inner_w);
                        ui.set_max_width(card_inner_w);
                        ui.horizontal_top(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            ui.allocate_ui_with_layout(
                                vec2(title_w, 0.0),
                                Layout::top_down(Align::LEFT),
                                |ui| {
                                    ui.set_min_width(title_w);
                                    ui.set_max_width(title_w);
                                    ui.add(
                                        Label::new(
                                            RichText::new(&nd.title)
                                                .strong()
                                                .size(12.2)
                                                .color(pal.text_primary),
                                        )
                                        .wrap(),
                                    );
                                },
                            );
                            ui.with_layout(Layout::right_to_left(Align::TOP), |ui| {
                                if icons::icon_button_styled(
                                    ui,
                                    Icon::Plus,
                                    "Add",
                                    22.0,
                                    11.0,
                                    pal.bg_surface,
                                    pal.text_primary,
                                    Stroke::new(1.0, pal.border_strong),
                                    false,
                                )
                                .on_hover_text("Add paper to your library")
                                .clicked()
                                {
                                    add_clicked = true;
                                    actions.push(GraphAction::AddExternalWork(nd.clone()));
                                }
                            });
                        });
                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = vec2(5.0, 3.0);
                            ui.label(RichText::new(&nd.label).size(11.0).color(pal.text_muted));
                            if nd.in_library_citations > 0 {
                                let bg = if dark {
                                    Color32::from_rgb(0x45, 0x1a, 0x03)
                                } else {
                                    Color32::from_rgb(0xfe, 0xf3, 0xc7)
                                };
                                theme::pill_badge(
                                    ui,
                                    &format!("Cited by {} in lib", nd.in_library_citations),
                                    pal.acronym,
                                    bg,
                                );
                            }
                            if nd.cites_library_count > 0 {
                                let (fg, bg) = if dark {
                                    (
                                        Color32::from_rgb(0x34, 0xd3, 0x99),
                                        Color32::from_rgb(0x06, 0x4e, 0x3b),
                                    )
                                } else {
                                    (
                                        Color32::from_rgb(0x04, 0x78, 0x57),
                                        Color32::from_rgb(0xd1, 0xfa, 0xe5),
                                    )
                                };
                                theme::pill_badge(
                                    ui,
                                    &format!("Cites {} in lib", nd.cites_library_count),
                                    fg,
                                    bg,
                                );
                            }
                            if nd.relevance_score > 0.0 {
                                theme::pill_badge(
                                    ui,
                                    &format!("Rel {:.1}", nd.relevance_score),
                                    pal.accent,
                                    pal.accent_soft(dark),
                                );
                            }
                            let citations_text =
                                match format_citation_rate(nd.cited_by_count, nd.year) {
                                    Some(rate) => format!(
                                        "{} citations ({rate})",
                                        format_compact_count(nd.cited_by_count)
                                    ),
                                    None => format!(
                                        "{} citations",
                                        format_compact_count(nd.cited_by_count)
                                    ),
                                };
                            ui.label(
                                RichText::new(citations_text)
                                    .size(11.0)
                                    .color(pal.text_secondary),
                            );
                        });
                    });
                add_clicked
            },
        );

        let add_clicked = card_ir.inner;
        let card_resp = card_ir.response;
        if card_resp.contains_pointer() {
            *hover_out = Some(nd.id.clone());
        }
        if !add_clicked {
            if card_resp.double_clicked() {
                *pivot_node = Some(nd.clone());
            } else if card_resp.clicked() {
                *select_out = Some(nd.id.clone());
                *center_out = Some(nd.id.clone());
            }
        }

        ui.add_space(6.0);
    }
}

/* ---------------- Painter Helpers ---------------- */

#[inline]
fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    a.lerp_to_gamma(b, t.clamp(0.0, 1.0))
}

fn paint_arrowhead(painter: &egui::Painter, tip: Pos2, dir: Vec2, size: f32, color: Color32) {
    let perp = Vec2::new(-dir.y, dir.x);
    let back = tip - dir * size;
    let left = back + perp * (size * 0.45);
    let right = back - perp * (size * 0.45);
    painter.add(Shape::convex_polygon(
        vec![tip, left, right],
        color,
        PathStroke::NONE,
    ));
}

fn paint_dashed_circle(
    painter: &egui::Painter,
    center: Pos2,
    radius: f32,
    stroke: Stroke,
    dash_len: f32,
    gap_len: f32,
) {
    let circumference = std::f32::consts::TAU * radius.max(1.0);
    let period = (dash_len + gap_len).max(2.0);
    let dash_count = (circumference / period).round().max(6.0) as usize;
    let step_angle = std::f32::consts::TAU / dash_count as f32;
    let dash_angle = step_angle * (dash_len / period).clamp(0.2, 0.85);
    let segs_per_dash = ((radius * dash_angle) / 3.0).ceil().clamp(2.0, 8.0) as usize;

    for i in 0..dash_count {
        let a0 = i as f32 * step_angle;
        let mut pts = Vec::with_capacity(segs_per_dash + 1);
        for s in 0..=segs_per_dash {
            let a = a0 + dash_angle * (s as f32 / segs_per_dash as f32);
            pts.push(Pos2::new(
                center.x + a.cos() * radius,
                center.y + a.sin() * radius,
            ));
        }
        painter.add(Shape::line(pts, stroke));
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_hover_preview(
    painter: &egui::Painter,
    canvas_rect: Rect,
    node_pos: Pos2,
    r_screen: f32,
    alpha: f32,
    nd: &CitationGraphNode,
    pal: LitPalette,
    dark: bool,
) {
    let alpha = alpha.clamp(0.0, 1.0);
    if alpha <= ANIM_EPSILON {
        return;
    }

    let max_w = 282.0_f32;
    let pad = 11.0_f32;
    let wrap_w = max_w - pad * 2.0;

    let (role_lbl, role_fg, _) = role_badge_info(nd, dark);
    let title_col = pal.text_primary.gamma_multiply(alpha);
    let sub_col = pal.text_secondary.gamma_multiply(alpha);
    let muted_col = pal.text_muted.gamma_multiply(alpha);
    let stats_col = role_fg.gamma_multiply(alpha);

    let title_g = painter.layout(
        truncate_chars(&nd.title, 130),
        FontId::proportional(12.2),
        title_col,
        wrap_w,
    );

    let compact_authors = lit_core::metadata::format_authors_compact_str(&nd.authors);
    let sub_text = match (compact_authors.is_empty(), nd.year) {
        (false, Some(y)) => format!("{compact_authors} ({y})"),
        (false, None) => compact_authors,
        (true, Some(y)) => format!("{y}"),
        (true, None) => String::new(),
    };
    let sub_g = (!sub_text.is_empty()).then(|| {
        painter.layout(sub_text, FontId::proportional(11.0), sub_col, wrap_w)
    });

    let journal_trimmed = nd.journal.trim();
    let journal_g = (!journal_trimmed.is_empty()).then(|| {
        painter.layout(
            truncate_chars(journal_trimmed, 72),
            FontId::proportional(10.6),
            muted_col,
            wrap_w,
        )
    });

    let cites_str = match format_citation_rate(nd.cited_by_count, nd.year) {
        Some(rate) => format!(
            "{} times cited ({rate})",
            format_with_commas(nd.cited_by_count.max(0) as u64)
        ),
        None => format!(
            "{} times cited",
            format_with_commas(nd.cited_by_count.max(0) as u64)
        ),
    };
    let mut stat_parts: Vec<String> = vec![role_lbl.to_string(), cites_str];
    if nd.in_library_citations > 0 {
        stat_parts.push(format!("Cited by {} in library", nd.in_library_citations));
    }
    if nd.cites_library_count > 0 {
        stat_parts.push(format!("Cites {} in library", nd.cites_library_count));
    }
    if nd.relevance_score > 0.0 {
        stat_parts.push(format!("Relevance: {:.1}", nd.relevance_score));
    }
    let stats_text = stat_parts.join("  ·  ");
    let stats_g = painter.layout(stats_text, FontId::proportional(10.8), stats_col, wrap_w);

    let hint_g = (nd.role != "seed").then(|| {
        painter.layout_no_wrap(
            "Double-click to focus Ego graph".to_string(),
            FontId::proportional(10.0),
            muted_col,
        )
    });

    let mut content_h = title_g.size().y;
    let mut content_w = title_g.size().x;
    if let Some(sg) = &sub_g {
        content_h += 4.0 + sg.size().y;
        content_w = content_w.max(sg.size().x);
    }
    if let Some(jg) = &journal_g {
        content_h += 2.5 + jg.size().y;
        content_w = content_w.max(jg.size().x);
    }
    content_h += 5.5 + stats_g.size().y;
    content_w = content_w.max(stats_g.size().x);
    if let Some(hg) = &hint_g {
        content_h += 4.0 + hg.size().y;
        content_w = content_w.max(hg.size().x);
    }

    let box_size = Vec2::new((content_w + pad * 2.0).min(max_w), content_h + pad * 2.0);

    // Anchor steadily beside the hovered node's screen position (zero mouse jitter!)
    let mut origin = node_pos + vec2(r_screen + 14.0, -24.0);
    if origin.x + box_size.x > canvas_rect.max.x - 12.0 {
        origin.x = node_pos.x - r_screen - 14.0 - box_size.x;
    }
    let min_x = canvas_rect.min.x + 10.0;
    let max_x = (canvas_rect.max.x - box_size.x - 10.0).max(min_x);
    origin.x = origin.x.clamp(min_x, max_x);

    let min_y = canvas_rect.min.y + 34.0;
    let max_y = (canvas_rect.max.y - box_size.y - 54.0).max(min_y);
    origin.y = origin.y.clamp(min_y, max_y);

    // Gentle 4px upward glide as the card eases in
    origin.y += (1.0 - alpha) * 4.0;

    let rect = Rect::from_min_size(origin, box_size);

    // Soft layered drop shadow faded smoothly with `alpha`
    painter.rect_filled(
        rect.expand(1.5).translate(vec2(0.0, 5.0)),
        CornerRadius::same(10),
        Color32::from_black_alpha(((if dark { 64.0 } else { 14.0 }) * alpha) as u8),
    );
    painter.rect_filled(
        rect.translate(vec2(0.0, 2.0)),
        CornerRadius::same(9),
        Color32::from_black_alpha(((if dark { 86.0 } else { 22.0 }) * alpha) as u8),
    );
    painter.rect(
        rect,
        CornerRadius::same(9),
        pal.bg_surface.gamma_multiply(alpha),
        Stroke::new(1.0, pal.border_strong.gamma_multiply(alpha)),
        StrokeKind::Inside,
    );

    let mut y = rect.min.y + pad;
    let x = rect.min.x + pad;

    let h_title = title_g.size().y;
    painter.galley(pos2(x, y), title_g, title_col);
    y += h_title;

    if let Some(sg) = sub_g {
        y += 4.0;
        let h = sg.size().y;
        painter.galley(pos2(x, y), sg, sub_col);
        y += h;
    }
    if let Some(jg) = journal_g {
        y += 2.5;
        let h = jg.size().y;
        painter.galley(pos2(x, y), jg, muted_col);
        y += h;
    }
    y += 5.5;
    let h_stats = stats_g.size().y;
    painter.galley(pos2(x, y), stats_g, stats_col);
    if let Some(hg) = hint_g {
        y += h_stats + 4.0;
        painter.galley(pos2(x, y), hg, muted_col);
    }
}

fn paint_top_banner(
    painter: &egui::Painter,
    canvas_rect: Rect,
    icon: Icon,
    text: &str,
    border: Color32,
    fill: Color32,
    fg: Color32,
) {
    let galley = painter.layout(
        text.to_string(),
        FontId::proportional(12.0),
        fg,
        (canvas_rect.width() - 104.0).max(160.0),
    );
    let icon_sz = 14.0;
    let size = Vec2::new(
        galley.size().x + icon_sz + 32.0,
        galley.size().y.max(icon_sz) + 12.0,
    );
    let rect = Rect::from_center_size(
        pos2(canvas_rect.center().x, canvas_rect.min.y + 48.0),
        size,
    );
    painter.rect_filled(
        rect.translate(vec2(0.0, 2.0)),
        CornerRadius::same(8),
        Color32::from_black_alpha(26),
    );
    painter.rect(
        rect,
        CornerRadius::same(8),
        fill,
        Stroke::new(1.2, border),
        StrokeKind::Inside,
    );
    let icon_rect = Rect::from_center_size(
        pos2(rect.min.x + 12.0 + icon_sz * 0.5, rect.center().y),
        Vec2::splat(icon_sz),
    );
    icons::paint_icon(painter, icon_rect, icon, border);
    let text_y = rect.center().y - galley.size().y * 0.5;
    painter.galley(pos2(icon_rect.max.x + 8.0, text_y), galley, fg);
}

fn paint_centered_message(
    painter: &egui::Painter,
    canvas_rect: Rect,
    title: &str,
    subtitle: &str,
    pal: LitPalette,
) {
    let center = canvas_rect.center();
    icons::paint_icon(
        painter,
        Rect::from_center_size(pos2(center.x, center.y - 44.0), Vec2::splat(28.0)),
        Icon::Network,
        pal.text_muted,
    );
    painter.text(
        pos2(center.x, center.y - 12.0),
        Align2::CENTER_CENTER,
        title,
        FontId::proportional(16.0),
        pal.text_primary,
    );
    let sub_g = painter.layout(
        subtitle.to_string(),
        FontId::proportional(12.5),
        pal.text_muted,
        360.0,
    );
    let sub_rect = Align2::CENTER_TOP.anchor_size(pos2(center.x, center.y + 8.0), sub_g.size());
    painter.galley(sub_rect.min, sub_g, pal.text_muted);
}

/* ---------------- Small UI Widget Helpers ---------------- */

/// Self-contained segmented control pill matching `.graph-seg-control` in `CitationGraphView.tsx`.
/// Allocates one exact rect so it works seamlessly in left-to-right, right-to-left, and wrapped rows.
fn seg_control<const N: usize>(
    ui: &mut Ui,
    items: [(Option<Icon>, &str, bool, &str); N],
    pal: LitPalette,
    dark: bool,
) -> Option<usize> {
    let font_id = FontId::proportional(11.5);
    let pad_x = 8.0_f32;
    let icon_sz = 12.5_f32;
    let icon_gap = 4.5_f32;
    let item_gap = 2.0_f32;

    let mut widths = [0.0_f32; N];
    let mut total_w = 4.0_f32; // 2px inner padding on left & right
    for (i, &(icon, label, _, _)) in items.iter().enumerate() {
        let g = ui
            .painter()
            .layout_no_wrap(label.to_string(), font_id.clone(), pal.text_secondary);
        let w = (pad_x * 2.0
            + if icon.is_some() {
                icon_sz + icon_gap
            } else {
                0.0
            }
            + g.size().x)
            .ceil();
        widths[i] = w;
        total_w += w;
        if i + 1 < N {
            total_w += item_gap;
        }
    }

    let (outer_rect, _) = ui.allocate_exact_size(vec2(total_w, 28.0), Sense::hover());
    if ui.is_rect_visible(outer_rect) {
        ui.painter().rect(
            outer_rect,
            CornerRadius::same(7),
            pal.bg_subtle,
            Stroke::new(1.0, pal.border),
            StrokeKind::Inside,
        );
    }

    let mut clicked = None;
    let mut x = outer_rect.min.x + 2.0;
    let y = outer_rect.min.y + 2.0;

    for (i, &(icon, label, active, tip)) in items.iter().enumerate() {
        let item_rect = Rect::from_min_size(pos2(x, y), vec2(widths[i], 24.0));
        let resp = ui
            .interact(
                item_rect,
                ui.id().with(("graph_seg", label, i)),
                Sense::click(),
            )
            .on_hover_text(tip);

        if ui.is_rect_visible(item_rect) {
            let hovered = resp.hovered();
            if active {
                if !dark {
                    ui.painter().rect_filled(
                        item_rect.translate(vec2(0.0, 1.0)),
                        CornerRadius::same(5),
                        Color32::from_black_alpha(14),
                    );
                }
                ui.painter().rect(
                    item_rect,
                    CornerRadius::same(5),
                    pal.bg_surface,
                    Stroke::new(1.0, pal.border),
                    StrokeKind::Inside,
                );
            } else if hovered {
                let hover_fill = if dark {
                    Color32::from_rgba_unmultiplied(0xff, 0xff, 0xff, 14)
                } else {
                    Color32::from_rgba_unmultiplied(0x0f, 0x17, 0x2a, 12)
                };
                ui.painter()
                    .rect_filled(item_rect, CornerRadius::same(5), hover_fill);
            }

            let fg = if active {
                pal.accent
            } else if hovered {
                pal.text_primary
            } else {
                pal.text_secondary
            };

            let mut cx = item_rect.min.x + pad_x;
            if let Some(ic) = icon {
                let ic_rect = Rect::from_center_size(
                    pos2(cx + icon_sz * 0.5, item_rect.center().y),
                    Vec2::splat(icon_sz),
                );
                icons::paint_icon(ui.painter(), ic_rect, ic, fg);
                cx += icon_sz + icon_gap;
            }
            let g = ui
                .painter()
                .layout_no_wrap(label.to_string(), font_id.clone(), fg);
            ui.painter()
                .galley(pos2(cx, item_rect.center().y - g.size().y * 0.5), g, fg);
        }

        if resp.clicked() {
            clicked = Some(i);
        }
        x += widths[i] + item_gap;
    }

    clicked
}

fn toolbar_toggle_btn(
    ui: &mut Ui,
    icon: Icon,
    label: &str,
    active: bool,
    pal: LitPalette,
    dark: bool,
) -> egui::Response {
    let fill = if active {
        if dark {
            pal.accent_soft(dark)
        } else {
            pal.bg_surface
        }
    } else {
        pal.bg_subtle
    };
    let fg = if active {
        pal.accent
    } else {
        pal.text_secondary
    };
    let border = Stroke::new(1.0, if active { pal.border_strong } else { pal.border });
    icons::icon_button_styled(ui, icon, label, 28.0, 12.5, fill, fg, border, false)
}

fn slider_pill(ui: &mut Ui, pal: LitPalette, label: &str, add_slider: impl FnOnce(&mut Ui)) {
    Frame::new()
        .fill(pal.bg_subtle)
        .stroke(Stroke::new(1.0, pal.border))
        .corner_radius(CornerRadius::same(7))
        .inner_margin(Margin::symmetric(8, 2))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 5.0;
                ui.label(RichText::new(label).size(11.5).color(pal.text_secondary));
                add_slider(ui);
            });
        });
}

fn pill_badge_with_icon(ui: &mut Ui, icon: Icon, text: &str, fg: Color32, bg: Color32) {
    let border_col = Color32::from_rgba_unmultiplied(fg.r(), fg.g(), fg.b(), 64);
    Frame::new()
        .fill(bg)
        .stroke(Stroke::new(1.0, border_col))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::symmetric(7, 2))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                icons::draw_icon(ui, icon, 11.0, fg);
                ui.label(RichText::new(text).color(fg).size(11.0).strong());
            });
        });
}

fn metric_box(ui: &mut Ui, width: f32, value: &str, label: &str, pal: LitPalette) {
    let inner_w = (width - 20.0).max(60.0);
    Frame::new()
        .fill(pal.bg_subtle)
        .stroke(Stroke::new(1.0, pal.border))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(10, 7))
        .show(ui, |ui| {
            ui.set_min_width(inner_w);
            ui.set_max_width(inner_w);
            ui.add(
                Label::new(
                    RichText::new(value)
                        .strong()
                        .size(16.0)
                        .color(pal.text_primary),
                )
                .truncate(),
            );
            ui.add(
                Label::new(RichText::new(label).size(10.8).color(pal.text_muted)).wrap(),
            );
        });
}

fn role_badge_info(nd: &CitationGraphNode, dark: bool) -> (&'static str, Color32, Color32) {
    if nd.role == "seed" {
        let label = if nd.in_library {
            "Selected Focus Paper"
        } else {
            "External Focus Paper"
        };
        if dark {
            (
                label,
                Color32::from_rgb(0xfb, 0xbf, 0x24),
                Color32::from_rgb(0x45, 0x1a, 0x03),
            )
        } else {
            (
                label,
                Color32::from_rgb(0xb4, 0x53, 0x09),
                Color32::from_rgb(0xfe, 0xf3, 0xc7),
            )
        }
    } else if nd.in_library || nd.role == "library" {
        if dark {
            (
                "In Your Library",
                Color32::from_rgb(0xa5, 0xb4, 0xfc),
                Color32::from_rgb(0x1e, 0x1b, 0x4b),
            )
        } else {
            (
                "In Your Library",
                Color32::from_rgb(0x43, 0x38, 0xca),
                Color32::from_rgb(0xe0, 0xe7, 0xff),
            )
        }
    } else if nd.role == "citing" {
        if dark {
            (
                "Follow-up Citing Work",
                Color32::from_rgb(0x34, 0xd3, 0x99),
                Color32::from_rgb(0x06, 0x4e, 0x3b),
            )
        } else {
            (
                "Follow-up Citing Work",
                Color32::from_rgb(0x04, 0x78, 0x57),
                Color32::from_rgb(0xd1, 0xfa, 0xe5),
            )
        }
    } else if nd.role == "prior" {
        if dark {
            (
                "Referenced Work",
                Color32::from_rgb(0xfb, 0xbf, 0x24),
                Color32::from_rgb(0x45, 0x1a, 0x03),
            )
        } else {
            (
                "Referenced Work",
                Color32::from_rgb(0xb4, 0x53, 0x09),
                Color32::from_rgb(0xfe, 0xf3, 0xc7),
            )
        }
    } else if dark {
        (
            "Key Unread Paper",
            Color32::from_rgb(0xfb, 0xbf, 0x24),
            Color32::from_rgb(0x45, 0x1a, 0x03),
        )
    } else {
        (
            "Key Unread Paper",
            Color32::from_rgb(0xb4, 0x53, 0x09),
            Color32::from_rgb(0xfe, 0xf3, 0xc7),
        )
    }
}

/* ---------------- Self-Contained Layout Engine ---------------- */

#[inline]
fn world_to_screen(origin: Pos2, pan: Vec2, zoom: f32, wx: f32, wy: f32) -> Pos2 {
    Pos2::new(origin.x + pan.x + wx * zoom, origin.y + pan.y + wy * zoom)
}

const MIN_NODE_R: f32 = 4.2;
const MAX_NODE_R: f32 = 40.0;

/// Per-graph robust radius normalization scale for Relevance, Times Cited, and Library Links.
#[derive(Debug, Clone, Copy)]
struct GraphRadiusScale {
    min_rel: f32,
    hi_rel: f32,
    min_ln_gc: f32,
    hi_ln_gc: f32,
    max_lib_links: f32,
}

fn percentile_sorted(sorted: &[f32], p: f32) -> f32 {
    if sorted.is_empty() {
        return 0.0;
    }
    if sorted.len() == 1 {
        return sorted[0];
    }
    let idx = p.clamp(0.0, 1.0) * (sorted.len() - 1) as f32;
    let lo = idx.floor() as usize;
    let hi = (lo + 1).min(sorted.len() - 1);
    let frac = idx - lo as f32;
    sorted[lo] + (sorted[hi] - sorted[lo]) * frac
}

impl GraphRadiusScale {
    fn from_nodes(nodes: &[CitationGraphNode], mode: &str) -> Self {
        // 1. Relevance scale: in discovery mode, use unread ranked nodes when >= 3 exist
        // so a giant library hub never crushes size variance across unread candidates.
        let mut unread_rels: Vec<f32> = if mode == "discovery" {
            nodes
                .iter()
                .filter(|n| {
                    !n.in_library
                        && n.role != "seed"
                        && n.relevance_score > 0.0
                        && n.relevance_score.is_finite()
                })
                .map(|n| n.relevance_score as f32)
                .collect()
        } else {
            Vec::new()
        };

        let rels: Vec<f32> = if unread_rels.len() >= 3 {
            unread_rels.sort_by(f32::total_cmp);
            unread_rels
        } else {
            let mut all: Vec<f32> = nodes
                .iter()
                .filter(|n| n.relevance_score > 0.0 && n.relevance_score.is_finite())
                .map(|n| n.relevance_score as f32)
                .collect();
            all.sort_by(f32::total_cmp);
            all
        };

        let (min_rel, hi_rel) = if rels.is_empty() {
            (0.0, 0.0)
        } else {
            let min_v = rels[0];
            let max_v = *rels.last().unwrap_or(&min_v);
            if max_v <= min_v + 1e-3 {
                (min_v, min_v)
            } else {
                let p95 = percentile_sorted(&rels, 0.95);
                let hi = (0.60 * p95 + 0.40 * max_v).max(min_v + 1.0);
                (min_v, hi)
            }
        };

        // 2. Global citations scale (log-space)
        let mut ln_gcs: Vec<f32> = nodes
            .iter()
            .map(|n| (n.cited_by_count.max(0) as f32 + 1.0).ln())
            .collect();
        ln_gcs.sort_by(f32::total_cmp);

        let (min_ln_gc, hi_ln_gc) = if ln_gcs.is_empty() {
            (0.0, 1.5)
        } else {
            let min_ln = ln_gcs[0];
            let max_ln = *ln_gcs.last().unwrap_or(&min_ln);
            let p96 = percentile_sorted(&ln_gcs, 0.96);
            let hi = (0.70 * p96 + 0.30 * max_ln).max(min_ln + 1.5);
            (min_ln, hi)
        };

        // 3. Library links scale
        let mut lib_links: Vec<f32> = nodes
            .iter()
            .map(|n| (n.in_library_citations + n.cites_library_count) as f32)
            .collect();
        lib_links.sort_by(f32::total_cmp);

        let max_lib_links = if lib_links.is_empty() {
            3.0
        } else {
            let max_v = *lib_links.last().unwrap_or(&0.0);
            if lib_links.len() > 10 {
                let p98 = percentile_sorted(&lib_links, 0.98);
                (0.65 * p98 + 0.35 * max_v).max(3.0)
            } else {
                max_v.max(3.0)
            }
        };

        Self {
            min_rel,
            hi_rel,
            min_ln_gc,
            hi_ln_gc,
            max_lib_links,
        }
    }

    fn rel_norm(&self, score: f64) -> f32 {
        if !score.is_finite() || score <= 0.0 {
            return 0.0;
        }
        if self.hi_rel <= self.min_rel + 1e-3 {
            return 0.5;
        }
        ((score as f32 - self.min_rel) / (self.hi_rel - self.min_rel)).clamp(0.0, 1.0)
    }

    fn global_norm(&self, cited_by_count: i64) -> f32 {
        let span = self.hi_ln_gc - self.min_ln_gc;
        if span <= 1e-3 {
            return 0.0;
        }
        let ln_v = (cited_by_count.max(0) as f32 + 1.0).ln();
        ((ln_v - self.min_ln_gc) / span).clamp(0.0, 1.0)
    }
}

fn compute_node_radius(
    node: &CitationGraphNode,
    size_by: &str,
    scale: &GraphRadiusScale,
) -> f32 {
    let span = MAX_NODE_R - MIN_NODE_R;
    let base = if size_by == "relevance" {
        if node.relevance_score > 0.0 && node.relevance_score.is_finite() {
            let t = scale.rel_norm(node.relevance_score);
            MIN_NODE_R + t.powf(1.05) * span
        } else {
            4.5 + scale.global_norm(node.cited_by_count).powf(1.3) * 7.5
        }
    } else if size_by == "library" {
        let c = (node.in_library_citations + node.cites_library_count) as f32;
        let t = (c / scale.max_lib_links.max(3.0)).clamp(0.0, 1.0);
        MIN_NODE_R + t.powf(1.05) * span
    } else {
        let t = scale.global_norm(node.cited_by_count);
        MIN_NODE_R + t.powf(1.55) * span
    };
    if node.role == "seed" {
        (base + 3.0).clamp(24.0, 42.0)
    } else {
        base
    }
}

/// Chronological Timeline layout with monotone compressed year spacing, Ego seed spine anchoring,
/// and deterministic zero-overlap beeswarm circle-packing around each year's vertical guide line.
fn compute_timeline_layout(
    nodes: &[CitationGraphNode],
    size_by: &str,
    mode: &str,
) -> (HashMap<String, (f32, f32, f32)>, Vec<(i32, f32)>, f32, (f32, f32)) {
    if nodes.is_empty() {
        return (HashMap::new(), Vec::new(), WORLD_H * 0.5, (WORLD_W, WORLD_H));
    }

    let scale = GraphRadiusScale::from_nodes(nodes, mode);

    let seed_node = if mode == "ego" {
        nodes.iter().find(|n| n.role == "seed")
    } else {
        None
    };

    let fallback_year = nodes
        .iter()
        .filter_map(|n| n.year.filter(|&y| y > 1950))
        .max()
        .unwrap_or(2025);

    let node_year = |nd: &CitationGraphNode| nd.year.filter(|&y| y > 1950).unwrap_or(fallback_year);

    let mut count_by_year: BTreeMap<i32, usize> = BTreeMap::new();
    for nd in nodes {
        *count_by_year.entry(node_year(nd)).or_insert(0) += 1;
    }
    let unique_years: Vec<i32> = count_by_year.keys().copied().collect();

    let target_w = WORLD_W.max(
        unique_years.len() as f32 * 115.0 + (nodes.len() as f32 * 5.5).min(3200.0),
    );
    let pad_l = 100.0;
    let pad_r = 120.0;
    let usable_w = (target_w - pad_l - pad_r).max(240.0);

    let mut year_to_x: HashMap<i32, f32> = HashMap::with_capacity(unique_years.len());
    if unique_years.len() == 1 {
        year_to_x.insert(unique_years[0], pad_l + usable_w * 0.5);
    } else {
        let mut cum_w = Vec::with_capacity(unique_years.len());
        cum_w.push(0.0_f32);
        for i in 1..unique_years.len() {
            let dy = (unique_years[i] - unique_years[i - 1]).max(1) as f32;
            let density = (*count_by_year.get(&unique_years[i - 1]).unwrap_or(&1) as f32).sqrt()
                + (*count_by_year.get(&unique_years[i]).unwrap_or(&1) as f32).sqrt();
            let seg = dy.powf(0.48) + 0.72 * density;
            cum_w.push(cum_w[i - 1] + seg);
        }
        let total_w = (*cum_w.last().unwrap_or(&1.0)).max(1.0);
        for (idx, &yr) in unique_years.iter().enumerate() {
            year_to_x.insert(yr, pad_l + (cum_w[idx] / total_w) * usable_w);
        }
    }

    // Horizontal half-slot available around each year tick without intruding on adjacent years
    let mut year_half_slot: HashMap<i32, f32> = HashMap::with_capacity(unique_years.len());
    for (idx, &yr) in unique_years.iter().enumerate() {
        let x = year_to_x[&yr];
        let left_gap = if idx > 0 {
            (x - year_to_x[&unique_years[idx - 1]]).max(16.0)
        } else {
            f32::INFINITY
        };
        let right_gap = if idx + 1 < unique_years.len() {
            (year_to_x[&unique_years[idx + 1]] - x).max(16.0)
        } else {
            f32::INFINITY
        };
        let col_spacing = match (left_gap.is_finite(), right_gap.is_finite()) {
            (true, true) => left_gap.min(right_gap),
            (true, false) => left_gap,
            (false, true) => right_gap,
            (false, false) => 220.0,
        };
        let half_slot = (0.44 * col_spacing).clamp(18.0, 135.0);
        year_half_slot.insert(yr, half_slot);
    }

    // Group into chronological (year, role-band) clusters
    struct ColGroup<'a> {
        base_x: f32,
        half_slot: f32,
        role_band: u8, // 0 = normal, 1 = seed, 2 = ego prior, 3 = ego citing
        items: Vec<&'a CitationGraphNode>,
    }
    let seed_yr = seed_node.map(node_year);
    let seed_x_opt = seed_yr.and_then(|sy| year_to_x.get(&sy).copied());
    let mut groups: BTreeMap<String, ColGroup<'_>> = BTreeMap::new();

    for nd in nodes {
        let yr = node_year(nd);
        let mut x = *year_to_x.get(&yr).unwrap_or(&(pad_l + usable_w * 0.5));
        let half_slot = *year_half_slot.get(&yr).unwrap_or(&45.0);
        let mut key = format!("{yr:06}");
        let mut role_band = 0u8;

        if mode == "ego"
            && let (Some(s_yr), Some(seed_x)) = (seed_yr, seed_x_opt)
        {
            if nd.role == "seed" {
                key = format!("{yr:06}_0_seed");
                role_band = 1;
            } else if nd.role == "citing" {
                if yr <= s_yr || x - seed_x < 115.0 {
                    x = seed_x + 115.0;
                }
                key = format!("{yr:06}_2_citing");
                role_band = 3;
            } else if nd.role == "prior" {
                if yr >= s_yr || seed_x - x < 115.0 {
                    x = seed_x - 115.0;
                }
                key = format!("{yr:06}_1_prior");
                role_band = 2;
            }
        }

        groups
            .entry(key)
            .or_insert_with(|| ColGroup {
                base_x: x,
                half_slot,
                role_band,
                items: Vec::new(),
            })
            .items
            .push(nd);
    }

    for g in groups.values_mut() {
        g.items.sort_by(|a, b| {
            if a.role == "seed" {
                return std::cmp::Ordering::Less;
            }
            if b.role == "seed" {
                return std::cmp::Ordering::Greater;
            }
            let score = |n: &CitationGraphNode| -> f64 {
                (if n.in_library { 10_000.0 } else { 0.0 })
                    + n.relevance_score * 120.0
                    + (n.in_library_citations + n.cites_library_count) as f64 * 80.0
                    + ((n.cited_by_count.max(0) as f64) + 1.0).log10() * 20.0
            };
            score(b)
                .total_cmp(&score(a))
                .then_with(|| a.id.cmp(&b.id))
        });
    }

    const MIN_GAP: f32 = 6.0;
    const STEP_X: f32 = 6.0;
    const STEP_Y: f32 = 6.0;
    let base_mid_y = WORLD_H * 0.5;

    let mut pts: Vec<(String, f32, f32, f32)> = Vec::with_capacity(nodes.len());

    // Anchor Ego seed node first at exact (seed_x, base_mid_y)
    for g in groups.values() {
        for nd in &g.items {
            if nd.role == "seed" {
                let r = compute_node_radius(nd, size_by, &scale);
                pts.push((nd.id.clone(), g.base_x, base_mid_y, r));
            }
        }
    }

    // Deterministic greedy beeswarm circle-packing per (year, band) group
    for g in groups.values() {
        let non_seed: Vec<&CitationGraphNode> = g
            .items
            .iter()
            .copied()
            .filter(|nd| nd.role != "seed")
            .collect();
        let m = non_seed.len();
        if m == 0 {
            continue;
        }

        let avg_r = non_seed
            .iter()
            .map(|nd| compute_node_radius(nd, size_by, &scale))
            .sum::<f32>()
            / (m as f32);
        let target_cols = (m as f32).sqrt().clamp(1.0, 6.0);
        let desired_half = if m <= 2 {
            0.0
        } else {
            ((target_cols - 1.0) * (avg_r + 4.5)).max(14.0)
        };
        let eff_half = g.half_slot.min(desired_half);
        let mut min_x = g.base_x - eff_half;
        let mut max_x = g.base_x + eff_half;
        if let Some(seed_x) = seed_x_opt {
            if g.role_band == 2 {
                max_x = max_x.min(seed_x - 58.0);
                min_x = min_x.min(max_x);
            } else if g.role_band == 3 {
                min_x = min_x.max(seed_x + 58.0);
                max_x = max_x.max(min_x);
            }
        }

        // Exact collision neighborhood: max node radius is 42px, so 42 + 42 + 6 = 90px < 105px
        let mut nearby: Vec<(f32, f32, f32)> = pts
            .iter()
            .filter(|(_, ox, _, _)| *ox >= min_x - 105.0 && *ox <= max_x + 105.0)
            .map(|(_, ox, oy, or)| (*ox, *oy, *or))
            .collect();

        for (item_idx, nd) in non_seed.iter().enumerate() {
            let r = compute_node_radius(nd, size_by, &scale);
            let fits = |cx: f32, cy: f32, placed: &[(f32, f32, f32)]| -> bool {
                !placed.iter().any(|&(ox, oy, or)| {
                    let dx = cx - ox;
                    let dy = cy - oy;
                    let min_d = r + or + MIN_GAP;
                    dx * dx + dy * dy < min_d * min_d
                })
            };

            let mut chosen: Option<(f32, f32)> = None;
            let center_x = g.base_x.clamp(min_x, max_x);
            let span_half = (max_x - min_x) * 0.5;

            'rows: for row_idx in 0..=600usize {
                let y_candidates: [Option<f32>; 2] = if row_idx == 0 {
                    [Some(base_mid_y), None]
                } else {
                    let dy = row_idx as f32 * STEP_Y;
                    if item_idx.is_multiple_of(2) {
                        [Some(base_mid_y - dy), Some(base_mid_y + dy)]
                    } else {
                        [Some(base_mid_y + dy), Some(base_mid_y - dy)]
                    }
                };

                for cy in y_candidates.into_iter().flatten() {
                    if span_half <= 0.5 {
                        if fits(center_x, cy, &nearby) {
                            chosen = Some((center_x, cy));
                            break 'rows;
                        }
                        continue;
                    }

                    let phase = if row_idx % 2 == 1 { STEP_X * 0.5 } else { 0.0 };
                    let prefer_left = (item_idx + row_idx).is_multiple_of(2);
                    let max_k = ((span_half / STEP_X).ceil() as usize) + 1;

                    for k in 0..=max_k {
                        let mag = k as f32 * STEP_X + phase;
                        if mag <= 1e-3 {
                            if fits(center_x, cy, &nearby) {
                                chosen = Some((center_x, cy));
                                break 'rows;
                            }
                            continue;
                        }
                        let (first_x, second_x) = if prefer_left {
                            (center_x - mag, center_x + mag)
                        } else {
                            (center_x + mag, center_x - mag)
                        };
                        let mut any_in_bounds = false;
                        for cx in [first_x, second_x] {
                            if cx >= min_x - 1e-3 && cx <= max_x + 1e-3 {
                                any_in_bounds = true;
                                let cx_c = cx.clamp(min_x, max_x);
                                if fits(cx_c, cy, &nearby) {
                                    chosen = Some((cx_c, cy));
                                    break 'rows;
                                }
                            }
                        }
                        if !any_in_bounds {
                            break;
                        }
                    }

                    // Also test exact slot edges so boundary capacity is never wasted
                    let edge_pair = if prefer_left {
                        [min_x, max_x]
                    } else {
                        [max_x, min_x]
                    };
                    for cx in edge_pair {
                        if fits(cx, cy, &nearby) {
                            chosen = Some((cx, cy));
                            break 'rows;
                        }
                    }
                }
            }

            let (px, py) = chosen.unwrap_or((center_x, base_mid_y + 601.0 * STEP_Y));
            pts.push((nd.id.clone(), px, py, r));
            nearby.push((px, py, r));
        }
    }

    // Symmetrically shift Y so coordinates stay cleanly positive and seed remains on `mid_y`
    let mut min_y = f32::INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for (_, _, y, r) in &pts {
        min_y = min_y.min(*y - *r);
        max_y = max_y.max(*y + *r);
    }
    let max_half = if min_y.is_finite() && max_y.is_finite() {
        (base_mid_y - min_y).max(max_y - base_mid_y).max(0.0)
    } else {
        0.0
    };
    let world_h = (max_half * 2.0 + 160.0).max(WORLD_H);
    let mid_y = world_h * 0.5;
    let shift_y = mid_y - base_mid_y;

    let positions: HashMap<String, (f32, f32, f32)> = pts
        .into_iter()
        .map(|(id, x, y, r)| (id, (x, y + shift_y, r)))
        .collect();
    let ticks: Vec<(i32, f32)> = unique_years
        .into_iter()
        .map(|yr| (yr, *year_to_x.get(&yr).unwrap_or(&pad_l)))
        .collect();

    (positions, ticks, mid_y, (target_w, world_h))
}

/// Deterministic Force-Directed Cluster layout with Ego community label propagation,
/// co-citation affinity virtual links, and Spatial-Grid Multipole repulsion above 260 nodes.
fn compute_force_layout(
    nodes: &[CitationGraphNode],
    edges: &[CitationGraphEdge],
    size_by: &str,
    mode: &str,
) -> (HashMap<String, (f32, f32, f32)>, (f32, f32)) {
    let n = nodes.len();
    if n == 0 {
        return (HashMap::new(), (WORLD_W, WORLD_H));
    }

    let mut sorted: Vec<&CitationGraphNode> = nodes.iter().collect();
    sorted.sort_by(|a, b| {
        a.year
            .unwrap_or(2020)
            .cmp(&b.year.unwrap_or(2020))
            .then_with(|| a.id.cmp(&b.id))
    });

    let scale = if n > 90 {
        (1.0 + (n as f32 - 90.0) / 185.0).min(3.4)
    } else {
        1.0
    };
    let world_w = WORLD_W * scale;
    let world_h = WORLD_H * scale;
    let cx = world_w * 0.5;
    let cy = world_h * 0.5;
    let init_r = world_w.min(world_h) * if n > 45 { 0.42 } else { 0.34 };

    let id_to_idx: HashMap<&str, usize> = sorted
        .iter()
        .enumerate()
        .map(|(i, nd)| (nd.id.as_str(), i))
        .collect();
    let radius_scale = GraphRadiusScale::from_nodes(nodes, mode);
    let is_seed: Vec<bool> = sorted.iter().map(|nd| nd.role == "seed").collect();
    let radii: Vec<f32> = sorted
        .iter()
        .map(|nd| compute_node_radius(nd, size_by, &radius_scale))
        .collect();

    // Build inter-paper cross-citation graph and co-citation virtual links for Ego mode
    let mut cross_adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut cross_deg: Vec<usize> = vec![0; n];
    let mut virtual_links: Vec<(usize, usize, f32)> = Vec::new();

    if mode == "ego" {
        let mut adj_sets: Vec<HashSet<usize>> = vec![HashSet::new(); n];
        let mut direct_pairs: HashSet<(usize, usize)> = HashSet::new();

        for e in edges {
            if e.kind != "cites" {
                continue;
            }
            let (Some(&si), Some(&ti)) = (
                id_to_idx.get(e.source.as_str()),
                id_to_idx.get(e.target.as_str()),
            ) else {
                continue;
            };
            if si == ti || is_seed[si] || is_seed[ti] {
                continue;
            }
            adj_sets[si].insert(ti);
            adj_sets[ti].insert(si);
            let pair = if si < ti { (si, ti) } else { (ti, si) };
            direct_pairs.insert(pair);
        }

        for i in 0..n {
            let mut v: Vec<usize> = adj_sets[i].iter().copied().collect();
            v.sort_unstable();
            cross_deg[i] = v.len();
            cross_adj[i] = v;
        }

        // Shared-neighbor co-citation soft ties
        let mut shared_counts: HashMap<(usize, usize), usize> = HashMap::new();
        for i in 0..n {
            if is_seed[i] {
                continue;
            }
            let nbrs = &cross_adj[i];
            if nbrs.len() < 2 || nbrs.len() > 42 {
                continue;
            }
            for a_idx in 0..nbrs.len() {
                for b_idx in (a_idx + 1)..nbrs.len() {
                    let a = nbrs[a_idx];
                    let b = nbrs[b_idx];
                    let pk = if a < b { (a, b) } else { (b, a) };
                    if direct_pairs.contains(&pk) {
                        continue;
                    }
                    *shared_counts.entry(pk).or_insert(0) += 1;
                }
            }
        }

        let mut per_node: Vec<Vec<(usize, f32)>> = vec![Vec::new(); n];
        for ((a, b), cnt) in shared_counts {
            if cnt < 2 {
                continue;
            }
            let da = cross_deg[a].max(1) as f32;
            let db = cross_deg[b].max(1) as f32;
            let w = cnt as f32 / (da * db).sqrt();
            if w < 0.2 {
                continue;
            }
            per_node[a].push((b, w));
            per_node[b].push((a, w));
        }

        let mut added_v: HashSet<(usize, usize)> = HashSet::new();
        for (a, list) in per_node.iter_mut().enumerate() {
            list.sort_by(|x, y| y.1.total_cmp(&x.1).then_with(|| x.0.cmp(&y.0)));
            for &(b, w) in list.iter().take(4) {
                let pk = if a < b { (a, b) } else { (b, a) };
                if added_v.insert(pk) {
                    virtual_links.push((a, b, w.min(1.0)));
                }
            }
        }
    }

    #[derive(Clone, Copy)]
    struct Body {
        x: f32,
        y: f32,
        vx: f32,
        vy: f32,
        r: f32,
    }
    let mut bodies: Vec<Body> = (0..n)
        .map(|i| Body {
            x: cx,
            y: cy,
            vx: 0.0,
            vy: 0.0,
            r: radii[i],
        })
        .collect();

    // Deterministic initial placement
    if mode == "ego" {
        let mut labels: Vec<usize> = (0..n).collect();
        let mut connected: Vec<usize> = Vec::new();
        let mut isolated: Vec<usize> = Vec::new();
        for i in 0..n {
            if is_seed[i] {
                continue;
            }
            if cross_deg[i] > 0 {
                connected.push(i);
            } else {
                isolated.push(i);
            }
        }

        // 8 passes of degree-weighted deterministic label propagation
        for _ in 0..8 {
            let mut changed = false;
            for &i in &connected {
                let mut scores: HashMap<usize, f32> = HashMap::new();
                for &nb in &cross_adj[i] {
                    let lb = labels[nb];
                    let w = 1.0 / (cross_deg[nb].max(1) as f32).powf(0.35);
                    *scores.entry(lb).or_insert(0.0) += w;
                }
                let mut best_lb = labels[i];
                let mut best_sc = -1.0_f32;
                for (lb, sc) in scores {
                    if sc > best_sc + 1e-6 || ((sc - best_sc).abs() <= 1e-6 && lb < best_lb) {
                        best_sc = sc;
                        best_lb = lb;
                    }
                }
                if best_lb != labels[i] {
                    labels[i] = best_lb;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }

        let mut comm_map: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for &i in &connected {
            comm_map.entry(labels[i]).or_default().push(i);
        }
        let mut comms: Vec<Vec<usize>> = comm_map.into_values().collect();
        comms.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a[0].cmp(&b[0])));

        let total_conn = connected.len().max(1) as f32;
        let mut ang_cursor = -std::f32::consts::FRAC_PI_4 * 3.0;
        for mut grp in comms {
            let wedge = (grp.len() as f32 / total_conn) * std::f32::consts::TAU;
            let center_ang = ang_cursor + wedge * 0.5;
            grp.sort_by(|&a, &b| cross_deg[b].cmp(&cross_deg[a]).then_with(|| a.cmp(&b)));
            let comm_dist = init_r * if grp.len() >= 6 { 0.58 } else { 0.72 };
            let comm_cx = cx + center_ang.cos() * comm_dist;
            let comm_cy = cy + center_ang.sin() * comm_dist;
            let local_spread = (32.0 + (grp.len() as f32).sqrt() * 26.0).min(130.0);
            let glen = grp.len().max(1) as f32;
            for (idx, &ni) in grp.iter().enumerate() {
                let a = (idx as f32 / glen) * std::f32::consts::TAU + center_ang;
                let rad = if grp.len() == 1 {
                    0.0
                } else {
                    local_spread * (0.35 + 0.65 * ((idx as f32 + 0.5) / glen).sqrt())
                };
                bodies[ni].x = comm_cx + a.cos() * rad;
                bodies[ni].y = comm_cy + a.sin() * rad;
            }
            ang_cursor += wedge;
        }

        let iso_len = isolated.len().max(1) as f32;
        for (idx, &ni) in isolated.iter().enumerate() {
            let ang = (idx as f32 / iso_len) * std::f32::consts::TAU - std::f32::consts::FRAC_PI_2;
            let ring = init_r * (1.06 + (idx % 2) as f32 * 0.12);
            bodies[ni].x = cx + ang.cos() * ring;
            bodies[ni].y = cy + ang.sin() * ring;
        }
    } else {
        for (i, nd) in sorted.iter().enumerate() {
            let ang = (i as f32 / n.max(1) as f32) * std::f32::consts::TAU;
            let rad = if nd.in_library {
                init_r * 0.72
            } else {
                init_r * 1.05
            };
            bodies[i].x = cx + ang.cos() * rad;
            bodies[i].y = cy + ang.sin() * rad;
        }
    }

    struct EdgeForce {
        s: usize,
        t: usize,
        kind: u8, // 0=other, 1=internal, 2=cites
        cites_stiff: f32,
        other_isolated: bool,
    }
    let edge_forces: Vec<EdgeForce> = edges
        .iter()
        .filter_map(|e| {
            let &s = id_to_idx.get(e.source.as_str())?;
            let &t = id_to_idx.get(e.target.as_str())?;
            if s == t {
                return None;
            }
            let deg_min = cross_deg[s].min(cross_deg[t]).max(1) as f32;
            let other_idx = if is_seed[s] { t } else { s };
            let kind = match e.kind.as_str() {
                "internal" => 1,
                "cites" => 2,
                _ => 0,
            };
            Some(EdgeForce {
                s,
                t,
                kind,
                cites_stiff: 20.0 / deg_min.powf(0.3),
                other_isolated: cross_deg[other_idx] == 0,
            })
        })
        .collect();

    let k = ((world_w * world_h) / (n.max(4) as f32)).sqrt()
        * if mode == "ego" { 0.58 } else { 0.68 };
    let use_grid = n > 260;
    let iters = if n <= 100 {
        (n * 2).clamp(95, 150)
    } else if n <= 180 {
        110
    } else if use_grid {
        68
    } else {
        (17500 / n).max(60)
    };
    let rep_scale = if mode == "ego" { 0.085 } else { 0.13 };
    let k2_rep = k * k * rep_scale;
    let pad_sep = if n > 160 { 28.0 } else { 38.0 };
    let gravity = if mode == "ego" { 0.012 } else { 0.02 };

    struct GridCell {
        gx: i32,
        gy: i32,
        sx: f32,
        sy: f32,
        items: Vec<usize>,
    }

    let apply_pair_repulsion = |bodies: &mut [Body], i: usize, j: usize| {
        let mut dx = bodies[i].x - bodies[j].x;
        let mut dy = bodies[i].y - bodies[j].y;
        let mut dist = (dx * dx + dy * dy).sqrt();
        if dist < 0.01 {
            dx = if i.is_multiple_of(2) { 0.6 } else { -0.6 };
            dy = if j.is_multiple_of(2) { 0.6 } else { -0.6 };
            dist = 0.85;
        }
        let hard_sep = bodies[i].r + bodies[j].r + 8.0;
        let min_sep = bodies[i].r + bodies[j].r + pad_sep;
        let size_factor = ((bodies[i].r + bodies[j].r) / 28.0).clamp(0.75, 2.6);
        let mut rep = (k2_rep * size_factor) / dist.max(24.0);
        if dist < min_sep {
            rep += (min_sep - dist) * 0.55;
        }
        if dist < hard_sep {
            rep += (hard_sep - dist) * 1.15;
        }
        let inv = rep / dist;
        let fx = dx * inv;
        let fy = dy * inv;
        bodies[i].vx += fx;
        bodies[i].vy += fy;
        bodies[j].vx -= fx;
        bodies[j].vy -= fy;
    };

    for step in 0..iters {
        let temp = (1.0 - step as f32 / iters as f32) * 28.0 + 1.4;

        // 1. Repulsion (exact O(n^2) up to 260 nodes, Spatial-Grid Multipole above 260 nodes)
        if !use_grid {
            for i in 0..n {
                for j in (i + 1)..n {
                    apply_pair_repulsion(&mut bodies, i, j);
                }
            }
        } else {
            let cell_size = (k * 1.55).max(140.0);
            let mut grid: HashMap<(i32, i32), usize> = HashMap::new();
            let mut cells: Vec<GridCell> = Vec::new();

            for (i, b) in bodies.iter().enumerate() {
                let gx = (b.x / cell_size).floor() as i32;
                let gy = (b.y / cell_size).floor() as i32;
                if let Some(&ci) = grid.get(&(gx, gy)) {
                    let c = &mut cells[ci];
                    c.sx += b.x;
                    c.sy += b.y;
                    c.items.push(i);
                } else {
                    let ci = cells.len();
                    grid.insert((gx, gy), ci);
                    cells.push(GridCell {
                        gx,
                        gy,
                        sx: b.x,
                        sy: b.y,
                        items: vec![i],
                    });
                }
            }

            let num_cells = cells.len();
            for ci in 0..num_cells {
                let items_a = &cells[ci].items;
                // Exact pairwise within same cell
                for (ii, &i) in items_a.iter().enumerate() {
                    for &j in &items_a[(ii + 1)..] {
                        apply_pair_repulsion(&mut bodies, i, j);
                    }
                }

                let cnt_a = cells[ci].items.len() as f32;
                let ax_avg = cells[ci].sx / cnt_a;
                let ay_avg = cells[ci].sy / cnt_a;
                let gxa = cells[ci].gx;
                let gya = cells[ci].gy;

                for cj in (ci + 1)..num_cells {
                    let near = (gxa - cells[cj].gx).abs() <= 1 && (gya - cells[cj].gy).abs() <= 1;
                    if near {
                        for &i in &cells[ci].items {
                            for &j in &cells[cj].items {
                                apply_pair_repulsion(&mut bodies, i, j);
                            }
                        }
                    } else {
                        let cnt_b = cells[cj].items.len() as f32;
                        let bx_avg = cells[cj].sx / cnt_b;
                        let by_avg = cells[cj].sy / cnt_b;
                        let dx = ax_avg - bx_avg;
                        let dy = ay_avg - by_avg;
                        let dist = (dx * dx + dy * dy).sqrt().max(1.0);
                        let base = k2_rep / dist;
                        let fx_a = dx * (base * cnt_b / dist);
                        let fy_a = dy * (base * cnt_b / dist);
                        let fx_b = -dx * (base * cnt_a / dist);
                        let fy_b = -dy * (base * cnt_a / dist);
                        for &i in &cells[ci].items {
                            bodies[i].vx += fx_a;
                            bodies[i].vy += fy_a;
                        }
                        for &j in &cells[cj].items {
                            bodies[j].vx += fx_b;
                            bodies[j].vy += fy_b;
                        }
                    }
                }
            }
        }

        // 2. Citation spring forces
        for ef in &edge_forces {
            let dx = bodies[ef.t].x - bodies[ef.s].x;
            let dy = bodies[ef.t].y - bodies[ef.s].y;
            let dist = (dx * dx + dy * dy).sqrt().max(1.0);
            let sum_r = bodies[ef.s].r + bodies[ef.t].r;

            let mag = if mode == "ego" {
                if ef.kind == 2 {
                    let ideal = (sum_r + 28.0).max(78.0);
                    let diff = dist - ideal;
                    if diff > 0.0 {
                        ((diff / ideal) * ef.cites_stiff).min(28.0)
                    } else {
                        (diff / ideal) * (ef.cites_stiff * 0.2)
                    }
                } else if ef.other_isolated {
                    let ideal = (init_r * 1.02).max(sum_r + 36.0);
                    ((dist - ideal) / ideal) * 4.2
                } else {
                    let ideal = (init_r * 0.62).max(sum_r + 36.0);
                    ((dist - ideal) / ideal) * 1.1
                }
            } else {
                let (ideal, stiff) = if ef.kind == 1 {
                    ((sum_r + 36.0).max(120.0), 13.0)
                } else {
                    ((sum_r + 48.0).max(165.0), 9.5)
                };
                ((dist - ideal) / ideal) * stiff
            };

            let inv = mag / dist;
            let fx = dx * inv;
            let fy = dy * inv;
            bodies[ef.s].vx += fx;
            bodies[ef.s].vy += fy;
            bodies[ef.t].vx -= fx;
            bodies[ef.t].vy -= fy;
        }

        // 3. Co-citation soft attraction (Ego mode)
        for &(s, t, w) in &virtual_links {
            let dx = bodies[t].x - bodies[s].x;
            let dy = bodies[t].y - bodies[s].y;
            let dist = (dx * dx + dy * dy).sqrt().max(1.0);
            let ideal = (bodies[s].r + bodies[t].r + 32.0).max(92.0);
            if dist > ideal {
                let mag = (((dist - ideal) / ideal) * 7.5 * w).min(10.0);
                let inv = mag / dist;
                let fx = dx * inv;
                let fy = dy * inv;
                bodies[s].vx += fx;
                bodies[s].vy += fy;
                bodies[t].vx -= fx;
                bodies[t].vy -= fy;
            }
        }

        // 4. Velocity integration + centering gravity
        for (i, b) in bodies.iter_mut().enumerate() {
            if is_seed[i] {
                b.x = cx;
                b.y = cy;
                b.vx = 0.0;
                b.vy = 0.0;
                continue;
            }
            b.vx += (cx - b.x) * gravity;
            b.vy += (cy - b.y) * gravity;
            let vlen = (b.vx * b.vx + b.vy * b.vy).sqrt();
            if vlen > temp {
                let s = temp / vlen;
                b.vx *= s;
                b.vy *= s;
            }
            b.x += b.vx;
            b.y += b.vy;
            b.vx *= 0.68;
            b.vy *= 0.68;
        }
    }

    // 5. Post-relaxation collision separation pass (r_i + r_j + 8.0 clearance for large nodes)
    let resolve_pair_overlap = |bodies: &mut [Body], i: usize, j: usize| -> bool {
        let mut dx = bodies[i].x - bodies[j].x;
        let mut dy = bodies[i].y - bodies[j].y;
        let mut dist = dx.hypot(dy);
        let min_sep = bodies[i].r + bodies[j].r + 8.0;
        if dist >= min_sep {
            return false;
        }
        if dist < 1e-3 {
            let angle = ((i.wrapping_mul(31) ^ j.wrapping_mul(17)) % 360) as f32
                * (std::f32::consts::TAU / 360.0);
            dx = angle.cos();
            dy = angle.sin();
            dist = 1.0;
        }
        let push = min_sep - dist + 0.05;
        let ux = dx / dist;
        let uy = dy / dist;
        if is_seed[i] && !is_seed[j] {
            bodies[j].x -= ux * push;
            bodies[j].y -= uy * push;
        } else if is_seed[j] && !is_seed[i] {
            bodies[i].x += ux * push;
            bodies[i].y += uy * push;
        } else {
            let half = push * 0.5;
            bodies[i].x += ux * half;
            bodies[i].y += uy * half;
            bodies[j].x -= ux * half;
            bodies[j].y -= uy * half;
        }
        true
    };

    for _ in 0..16 {
        let mut any_overlap = false;
        if !use_grid {
            for i in 0..n {
                for j in (i + 1)..n {
                    if resolve_pair_overlap(&mut bodies, i, j) {
                        any_overlap = true;
                    }
                }
            }
        } else {
            let sep_cell = 110.0_f32;
            let mut grid: HashMap<(i32, i32), usize> = HashMap::new();
            let mut cells: Vec<(i32, i32, Vec<usize>)> = Vec::new();
            for (i, b) in bodies.iter().enumerate() {
                let gx = (b.x / sep_cell).floor() as i32;
                let gy = (b.y / sep_cell).floor() as i32;
                if let Some(&ci) = grid.get(&(gx, gy)) {
                    cells[ci].2.push(i);
                } else {
                    let ci = cells.len();
                    grid.insert((gx, gy), ci);
                    cells.push((gx, gy, vec![i]));
                }
            }
            for (gx, gy, items_a) in &cells {
                for (ii, &i) in items_a.iter().enumerate() {
                    for &j in &items_a[(ii + 1)..] {
                        if resolve_pair_overlap(&mut bodies, i, j) {
                            any_overlap = true;
                        }
                    }
                }
                for (dx, dy) in [(1, 0), (-1, 1), (0, 1), (1, 1)] {
                    if let Some(&cj) = grid.get(&(gx + dx, gy + dy)) {
                        for &i in items_a {
                            for &j in &cells[cj].2 {
                                if resolve_pair_overlap(&mut bodies, i, j) {
                                    any_overlap = true;
                                }
                            }
                        }
                    }
                }
            }
        }
        if !any_overlap {
            break;
        }
    }

    let positions: HashMap<String, (f32, f32, f32)> = sorted
        .iter()
        .enumerate()
        .map(|(i, nd)| (nd.id.clone(), (bodies[i].x, bodies[i].y, bodies[i].r)))
        .collect();

    (positions, (world_w, world_h))
}

/* ---------------- General Utilities ---------------- */

fn sanitize_prefs(prefs: &mut GraphPrefs) {
    if !matches!(prefs.mode.as_str(), "discovery" | "library" | "ego") {
        prefs.mode = "discovery".to_string();
    }
    if !matches!(prefs.layout.as_str(), "timeline" | "force") {
        prefs.layout = "timeline".to_string();
    }
    if !matches!(prefs.size_by.as_str(), "relevance" | "global" | "library") {
        prefs.size_by = if prefs.mode == "discovery" {
            "relevance"
        } else {
            "global"
        }
        .to_string();
    }
    if !matches!(prefs.citing_sort.as_str(), "cited" | "recent") {
        prefs.citing_sort = "cited".to_string();
    }
    if !matches!(prefs.cross_links_pref.as_str(), "auto" | "all" | "hover") {
        prefs.cross_links_pref = "auto".to_string();
    }
    if !matches!(prefs.discovery_direction.as_str(), "both" | "cited" | "citing") {
        prefs.discovery_direction = "both".to_string();
    }
    prefs.min_shared = prefs.min_shared.clamp(1, 10);
    prefs.max_discovered = prefs.max_discovered.clamp(20, 1000);
    if !matches!(prefs.ego_max_prior, 0 | 25 | 50 | 100) {
        prefs.ego_max_prior = 50;
    }
    prefs.ego_max_citing = prefs.ego_max_citing.clamp(10, 300);
}

fn node_matches_filter(nd: &CitationGraphNode, filter_lc: &str) -> bool {
    nd.title.to_ascii_lowercase().contains(filter_lc)
        || nd.authors.to_ascii_lowercase().contains(filter_lc)
        || nd.journal.to_ascii_lowercase().contains(filter_lc)
        || nd.label.to_ascii_lowercase().contains(filter_lc)
        || nd.year.is_some_and(|y| y.to_string().contains(filter_lc))
}

fn format_citation_rate(cited_by: i64, year: Option<i32>) -> Option<String> {
    format_citation_rate_at(cited_by, year, chrono::Utc::now().year())
}

fn format_citation_rate_at(cited_by: i64, year: Option<i32>, current_year: i32) -> Option<String> {
    if cited_by <= 0 {
        return None;
    }
    let yr = year.filter(|&y| y > 1900 && y <= current_year + 1)?;
    let age = ((current_year - yr).max(0) as f64) + 1.0;
    let rate = cited_by as f64 / age;
    if rate >= 10.0 {
        Some(format!("{rate:.0}/yr"))
    } else {
        Some(format!("{rate:.1}/yr"))
    }
}

fn format_compact_count(n: i64) -> String {
    if n >= 10_000 {
        format!("{}k", n / 1000)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1000.0)
    } else {
        n.to_string()
    }
}

fn format_with_commas(n: u64) -> String {
    let s = n.to_string();
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, &b) in bytes.iter().enumerate() {
        if i > 0 && (bytes.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(b as char);
    }
    out
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lit_core::models::CitationGraphStats;

    fn sample_node(id: &str, role: &str, year: i32, cites: i64, in_lib: bool) -> CitationGraphNode {
        CitationGraphNode {
            id: id.to_string(),
            paper_id: in_lib.then(|| format!("paper_{id}")),
            openalex_id: format!("W{id}"),
            in_library: in_lib,
            has_pdf: in_lib,
            role: role.to_string(),
            label: format!("Author {year}"),
            title: format!("Sample Paper {id}"),
            authors: "Jane Doe, John Smith".to_string(),
            journal: "Nature".to_string(),
            year: Some(year),
            doi: Some(format!("10.1000/{id}")),
            abstract_text: "Sample abstract.".to_string(),
            cited_by_count: cites,
            in_library_citations: if in_lib { 2 } else { 3 },
            cited_by_library_titles: vec!["Paper A".to_string()],
            cites_library_count: 0,
            cites_library_titles: Vec::new(),
            relevance_score: 0.0,
            is_retracted: false,
            collection_ids: Vec::new(),
        }
    }

    #[test]
    fn timeline_layout_orders_years_monotonically_and_anchors_ego_seed() {
        let nodes = vec![
            sample_node("p1", "prior", 2010, 400, false),
            sample_node("seed", "seed", 2018, 900, true),
            sample_node("c1", "citing", 2018, 50, false),
            sample_node("c2", "citing", 2024, 120, false),
        ];
        let (pos, ticks, mid_y, _) = compute_timeline_layout(&nodes, "global", "ego");
        assert_eq!(pos.len(), 4);
        assert_eq!(ticks.len(), 3);
        assert!(ticks[0].1 < ticks[1].1 && ticks[1].1 < ticks[2].1);

        let seed_p = pos["seed"];
        let prior_p = pos["p1"];
        let same_yr_citing = pos["c1"];
        let later_citing = pos["c2"];

        assert!((seed_p.1 - mid_y).abs() < 1e-3);
        assert!(prior_p.0 < seed_p.0);
        assert!(same_yr_citing.0 > seed_p.0);
        assert!(later_citing.0 > seed_p.0);
    }

    #[test]
    fn force_layout_handles_large_multipole_graph_cleanly() {
        let mut nodes = Vec::with_capacity(320);
        let mut edges = Vec::with_capacity(400);
        nodes.push(sample_node("seed", "seed", 2020, 1200, true));
        for i in 1..320 {
            let role = if i % 2 == 0 { "citing" } else { "prior" };
            let yr = if role == "prior" { 2015 + (i % 5) as i32 } else { 2021 + (i % 4) as i32 };
            let id = format!("n{i}");
            nodes.push(sample_node(&id, role, yr, (i * 17) as i64, i % 9 == 0));
            edges.push(CitationGraphEdge {
                source: if role == "citing" { id.clone() } else { "seed".to_string() },
                target: if role == "citing" { "seed".to_string() } else { id.clone() },
                kind: role.to_string(),
            });
            if i > 3 {
                edges.push(CitationGraphEdge {
                    source: id,
                    target: format!("n{}", i - 2),
                    kind: "cites".to_string(),
                });
            }
        }

        let (pos, world) = compute_force_layout(&nodes, &edges, "global", "ego");
        assert_eq!(pos.len(), 320);
        assert!(world.0 > WORLD_W);
        for &(x, y, r) in pos.values() {
            assert!(x.is_finite() && y.is_finite() && r > 0.0);
        }
    }

    #[test]
    fn focus_library_paper_and_apply_response_update_state() {
        let mut state = CitationGraphState::new(GraphPrefs::default());
        assert!(state.needs_fetch);

        let resp = CitationGraphResponse {
            mode: "discovery".to_string(),
            nodes: vec![
                sample_node("a", "library", 2019, 200, true),
                sample_node("b", "discovered", 2015, 5000, false),
            ],
            edges: vec![CitationGraphEdge {
                source: "a".to_string(),
                target: "b".to_string(),
                kind: "discovery".to_string(),
            }],
            stats: CitationGraphStats {
                library_nodes: 1,
                discovered_nodes: 1,
                edges: 1,
                ..Default::default()
            },
        };
        state.apply_response(resp);
        assert!(!state.loading);
        assert_eq!(state.positions.len(), 2);
        assert!(state.needs_fit);

        state.focus_library_paper("paper_a".to_string());
        assert_eq!(state.prefs.mode, "ego");
        assert_eq!(
            state.ego_seed,
            Some(EgoSeed::Library {
                paper_id: "paper_a".to_string()
            })
        );
        assert_eq!(state.history.len(), 1);
        assert_eq!(state.history[0].mode, "discovery");
        assert!(state.needs_fetch);
    }

    #[test]
    fn compact_and_comma_formatters_work() {
        assert_eq!(format_compact_count(42), "42");
        assert_eq!(format_compact_count(1_540), "1.5k");
        assert_eq!(format_compact_count(23_400), "23k");
        assert_eq!(format_with_commas(1234567), "1,234,567");
    }

    #[test]
    fn show_renders_cleanly_in_headless_egui_for_timeline_and_force() {
        let ctx = egui::Context::default();
        crate::theme::apply_theme(&ctx, false);

        let papers = vec![PaperSummary {
            paper_id: "paper_seed".to_string(),
            title: "Seed Paper".to_string(),
            year: Some(2020),
            has_pdf: true,
            ..Default::default()
        }];
        let collections = vec![CollectionItem {
            id: "col_1".to_string(),
            name: "Core".to_string(),
            paper_count: 1,
            ..Default::default()
        }];

        let mut state = CitationGraphState::new(GraphPrefs::default());
        state.needs_fetch = false;
        let resp = CitationGraphResponse {
            mode: "ego".to_string(),
            nodes: vec![
                sample_node("p1", "prior", 2014, 320, false),
                sample_node("seed", "seed", 2020, 880, true),
                sample_node("c1", "citing", 2023, 45, false),
            ],
            edges: vec![
                CitationGraphEdge {
                    source: "seed".to_string(),
                    target: "p1".to_string(),
                    kind: "prior".to_string(),
                },
                CitationGraphEdge {
                    source: "c1".to_string(),
                    target: "seed".to_string(),
                    kind: "citing".to_string(),
                },
            ],
            stats: CitationGraphStats {
                library_nodes: 1,
                discovered_nodes: 2,
                edges: 2,
                total_prior_available: 1,
                shown_prior: 1,
                total_citing_available: 1,
                shown_citing: 1,
                ..Default::default()
            },
        };
        state.prefs.mode = "ego".to_string();
        state.ego_seed = Some(EgoSeed::Library {
            paper_id: "paper_seed".to_string(),
        });
        state.apply_response(resp);
        state.selected_id = Some("seed".to_string());

        let mut raw_input = egui::RawInput::default();
        raw_input.screen_rect = Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 800.0)));

        // Timeline light pass with selected node
        let mut out1 = ctx.run_ui(raw_input.clone(), |ui| {
            let actions = state.show(ui, false, &papers, &collections);
            assert!(actions.is_empty());
        });
        assert!(!out1.shapes.is_empty());
        assert!(!state.needs_fit);
        out1.textures_delta.clear();

        // Force Cluster dark pass with unread list (no selected node)
        crate::theme::apply_theme(&ctx, true);
        state.prefs.layout = "force".to_string();
        state.selected_id = None;
        state.recompute_layout();
        let mut out2 = ctx.run_ui(raw_input, |ui| {
            let _ = state.show(ui, true, &papers, &collections);
        });
        assert!(!out2.shapes.is_empty());
        out2.textures_delta.clear();
    }

    #[test]
    fn hover_dwell_switch_and_leave_grace_prevent_strobe() {
        let mut state = CitationGraphState::new(GraphPrefs::default());
        state.selected_id = Some("sel".to_string());
        let t0 = Instant::now();

        // Brief hover (< 75ms) does not activate or hijack selected_id
        assert!(state.update_hover_dwell(Some("a".to_string()), t0));
        assert_eq!(state.active_hover_id, None);
        assert!(state.update_hover_dwell(Some("a".to_string()), t0 + Duration::from_millis(50)));
        assert_eq!(state.active_hover_id, None);

        // Reaching 75ms dwell activates "a"
        assert!(!state.update_hover_dwell(Some("a".to_string()), t0 + Duration::from_millis(80)));
        assert_eq!(state.active_hover_id.as_deref(), Some("a"));
        assert_eq!(state.hovered_id.as_deref(), Some("a"));

        // Moving directly onto "b" requires shorter 55ms switch dwell
        let t1 = t0 + Duration::from_millis(100);
        assert!(state.update_hover_dwell(Some("b".to_string()), t1));
        assert_eq!(state.active_hover_id.as_deref(), Some("a"));
        assert!(state.update_hover_dwell(Some("b".to_string()), t1 + Duration::from_millis(40)));
        assert_eq!(state.active_hover_id.as_deref(), Some("a"));
        assert!(!state.update_hover_dwell(Some("b".to_string()), t1 + Duration::from_millis(60)));
        assert_eq!(state.active_hover_id.as_deref(), Some("b"));

        // Leaving into empty space preserves "b" for 110ms leave grace, then clears
        let t2 = t1 + Duration::from_millis(100);
        assert!(state.update_hover_dwell(None, t2));
        assert_eq!(state.active_hover_id.as_deref(), Some("b"));
        assert!(state.update_hover_dwell(None, t2 + Duration::from_millis(90)));
        assert_eq!(state.active_hover_id.as_deref(), Some("b"));
        assert!(!state.update_hover_dwell(None, t2 + Duration::from_millis(115)));
        assert_eq!(state.active_hover_id, None);
        assert_eq!(state.hovered_id, None);
    }

    #[test]
    fn camera_easing_converges_cancels_on_manual_zoom_and_fit_preserves_dragged_positions() {
        let mut state = CitationGraphState::new(GraphPrefs::default());
        let resp = CitationGraphResponse {
            mode: "discovery".to_string(),
            nodes: vec![
                sample_node("a", "library", 2019, 200, true),
                sample_node("b", "discovered", 2015, 5000, false),
            ],
            edges: Vec::new(),
            stats: CitationGraphStats::default(),
        };
        state.apply_response(resp);
        state.apply_fit_to_viewport(Vec2::new(900.0, 600.0), false);

        // Simulate user dragging node "a" to a custom position
        state.positions.insert("a".to_string(), (420.0, 310.0, 14.0));
        // Smooth Fit must NOT overwrite manually dragged node positions
        state.apply_fit_to_viewport(Vec2::new(900.0, 600.0), true);
        assert_eq!(state.positions.get("a"), Some(&(420.0, 310.0, 14.0)));
        assert!(state.anim_target_pan.is_some());
        assert!(state.anim_target_zoom.is_some());

        // Step camera animation to convergence
        for _ in 0..40 {
            if !state.step_camera_animation(0.016) {
                break;
            }
        }
        assert!(state.anim_target_pan.is_none());
        assert!(state.anim_target_zoom.is_none());

        // Smooth zoom button followed by manual scroll immediately cancels easing
        state.zoom_at_local_point_smooth(Vec2::new(450.0, 300.0), 1.22);
        assert!(state.anim_target_zoom.is_some());
        state.zoom_at_local_point(Vec2::new(450.0, 300.0), 1.05);
        assert!(state.anim_target_zoom.is_none());
        assert!(state.anim_target_pan.is_none());
    }

    #[test]
    fn hit_test_prioritizes_seed_and_library_over_overlapping_external_nodes() {
        let mut state = CitationGraphState::new(GraphPrefs::default());
        state.pan = Vec2::ZERO;
        state.zoom = 1.0;
        state.response = Some(CitationGraphResponse {
            mode: "ego".to_string(),
            nodes: vec![
                sample_node("ext", "prior", 2012, 100, false),
                sample_node("lib", "library", 2018, 200, true),
                sample_node("seed", "seed", 2020, 500, true),
            ],
            edges: Vec::new(),
            stats: CitationGraphStats::default(),
        });
        // Place external slightly closer to pointer, but seed and library overlap it
        state.positions.insert("ext".to_string(), (100.0, 100.0, 12.0));
        state.positions.insert("lib".to_string(), (104.0, 100.0, 12.0));
        state.positions.insert("seed".to_string(), (108.0, 100.0, 18.0));

        assert_eq!(
            state.hit_test_node(Pos2::ZERO, Pos2::new(100.0, 100.0)).as_deref(),
            Some("seed")
        );

        // Move seed away: library beats closer overlapping external
        state.positions.insert("seed".to_string(), (400.0, 400.0, 18.0));
        assert_eq!(
            state.hit_test_node(Pos2::ZERO, Pos2::new(100.0, 100.0)).as_deref(),
            Some("lib")
        );
    }

    #[test]
    fn timeline_beeswarm_packs_dense_year_compactly_with_zero_overlap() {
        let mut nodes = Vec::with_capacity(32);
        nodes.push(sample_node("y2019", "library", 2019, 300, true));
        for i in 0..30 {
            let mut nd = sample_node(
                &format!("y2020_{i:02}"),
                if i % 3 == 0 { "citing" } else { "discovered" },
                2020,
                (100 + i * 45) as i64,
                i < 4,
            );
            nd.relevance_score = (30 - i) as f64 * 0.8;
            nodes.push(nd);
        }
        nodes.push(sample_node("y2021", "library", 2021, 250, true));

        let (pos, ticks, _mid_y, _world) = compute_timeline_layout(&nodes, "global", "discovery");
        assert_eq!(pos.len(), 32);
        assert_eq!(ticks.len(), 3);
        assert!(ticks[0].1 < ticks[1].1 && ticks[1].1 < ticks[2].1);

        let tick_2020_x = ticks[1].1;
        let mut min_y = f32::INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        let mut sum_x = 0.0_f32;
        let mut sum_diam_with_gap = 0.0_f32;
        let mut min_x = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_r = 0.0_f32;

        for i in 0..30 {
            let (x, y, r) = pos[&format!("y2020_{i:02}")];
            assert!(x.is_finite() && y.is_finite() && r > 0.0);
            min_y = min_y.min(y - r);
            max_y = max_y.max(y + r);
            min_x = min_x.min(x);
            max_x = max_x.max(x);
            max_r = max_r.max(r);
            sum_x += x;
            sum_diam_with_gap += 2.0 * r + 5.0;
        }

        // Top cited node reaches ~40px radius
        assert!(
            max_r >= 39.0,
            "expected top beeswarm node to reach ~40px radius, got {max_r:.2}"
        );
        // Beeswarm packs into multiple columns: dramatically shorter vertically than a 1-column stack
        let vertical_span = max_y - min_y;
        assert!(
            vertical_span < sum_diam_with_gap * 0.45,
            "expected compact beeswarm height ({vertical_span:.1}) << 1-col stack ({sum_diam_with_gap:.1})"
        );
        // Centered tightly around the 2020 year tick and spreading across > 1 column
        let mean_x = sum_x / 30.0;
        assert!((mean_x - tick_2020_x).abs() < 20.0);
        assert!(max_x - min_x > 40.0);
        assert!(min_x >= tick_2020_x - 136.0 && max_x <= tick_2020_x + 136.0);

        // Zero circle overlap across ALL placed nodes (same year and adjacent years), even with 40px nodes
        for (mode_name, layout_pos) in [
            ("global", pos),
            (
                "relevance",
                compute_timeline_layout(&nodes, "relevance", "discovery").0,
            ),
        ] {
            let mode_max_r = layout_pos
                .values()
                .map(|p| p.2)
                .fold(0.0_f32, f32::max);
            assert!(
                mode_max_r >= 39.0,
                "{mode_name}: expected top node radius >= 39px, got {mode_max_r:.2}"
            );
            let all_pts: Vec<(&String, &(f32, f32, f32))> = layout_pos.iter().collect();
            for i in 0..all_pts.len() {
                let (id_a, &(ax, ay, ar)) = all_pts[i];
                for &(id_b, &(bx, by, br)) in &all_pts[(i + 1)..] {
                    let dist = (ax - bx).hypot(ay - by);
                    let min_dist = ar + br + 5.9;
                    assert!(
                        dist + 1e-3 >= min_dist,
                        "{mode_name}: nodes {id_a} and {id_b} overlap: dist={dist:.2} < {min_dist:.2}"
                    );
                }
            }
        }
    }

    #[test]
    fn timeline_mode_disables_node_dragging_and_pans_instead() {
        let mut state = CitationGraphState::new(GraphPrefs::default());
        assert_eq!(state.prefs.layout, "timeline");
        state.positions.insert("a".to_string(), (200.0, 300.0, 14.0));
        state.pan = Vec2::new(10.0, 20.0);
        state.zoom = 1.0;

        // Starting a drag over node "a" in Timeline mode MUST NOT drag the node
        state.begin_canvas_drag(Some("a".to_string()));
        assert_eq!(state.dragging_node_id, None);
        assert!(state.panning_canvas);

        state.apply_canvas_drag(Vec2::new(35.0, -15.0));
        assert_eq!(state.positions.get("a"), Some(&(200.0, 300.0, 14.0)));
        assert_eq!(state.pan, Vec2::new(45.0, 5.0));

        // Switching to Force mode re-enables individual node dragging
        state.prefs.layout = "force".to_string();
        state.begin_canvas_drag(Some("a".to_string()));
        assert_eq!(state.dragging_node_id.as_deref(), Some("a"));
        assert!(!state.panning_canvas);

        state.apply_canvas_drag(Vec2::new(20.0, 10.0));
        assert_eq!(state.positions.get("a"), Some(&(220.0, 310.0, 14.0)));
        assert_eq!(state.pan, Vec2::new(45.0, 5.0));
    }

    #[test]
    fn right_inspector_renders_cleanly_at_narrow_and_wide_widths_with_forward_citing() {
        let ctx = egui::Context::default();
        crate::theme::apply_theme(&ctx, false);
        let pal = theme::palette(false);

        let long_title_1 = "Clonal lineage tracing reveals evolutionary dynamics of metastatic cancer cells across multiple organ microenvironments";
        let long_title_2 = "Single-cell spatial transcriptomics uncovers distinct therapeutic resistance trajectories in primary human tumors";

        let mut lib_nd = sample_node("lib1", "library", 2020, 450, true);
        lib_nd.title = long_title_1.to_string();

        let mut citing_nd = sample_node("cit1", "citing", 2024, 68, false);
        citing_nd.title = "Hallmarks of Cancer: New Dimensions and Follow-up Synthesis".to_string();
        citing_nd.in_library_citations = 2;
        citing_nd.cited_by_library_titles = vec![long_title_1.to_string()];
        citing_nd.cites_library_count = 3;
        citing_nd.cites_library_titles = vec![long_title_1.to_string(), long_title_2.to_string()];
        citing_nd.relevance_score = 14.6;

        let mut found_nd = sample_node("disc1", "discovered", 2016, 2800, false);
        found_nd.in_library_citations = 4;
        found_nd.relevance_score = 9.2;

        let resp = CitationGraphResponse {
            mode: "discovery".to_string(),
            nodes: vec![lib_nd, citing_nd.clone(), found_nd],
            edges: vec![
                CitationGraphEdge {
                    source: "cit1".to_string(),
                    target: "lib1".to_string(),
                    kind: "citing".to_string(),
                },
                CitationGraphEdge {
                    source: "lib1".to_string(),
                    target: "disc1".to_string(),
                    kind: "discovery".to_string(),
                },
            ],
            stats: CitationGraphStats {
                library_nodes: 1,
                discovered_nodes: 2,
                total_discovered_available: 2,
                edges: 2,
                ..Default::default()
            },
        };

        // Test both 280px (min width) and 450px (wide) inspector renders with zero horizontal overflow
        for panel_w in [280.0_f32, 450.0_f32] {
            let content_w = panel_w - 32.0;
            let mut raw = egui::RawInput::default();
            raw.screen_rect = Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(panel_w, 720.0)));

            let mut used_sel_w = 0.0_f32;
            let mut out_sel = ctx.run_ui(raw.clone(), |ui| {
                egui::CentralPanel::no_frame().show(ui, |ui| {
                    Frame::NONE.inner_margin(Margin::same(12)).show(ui, |ui| {
                        ui.set_min_width(content_w);
                        ui.set_max_width(content_w);
                        let mut acts = Vec::new();
                        let mut sel = None;
                        let mut ctr = None;
                        let mut piv = None;
                        render_selected_node_inspector(
                            ui,
                            content_w,
                            &citing_nd,
                            Some(&resp.nodes),
                            pal,
                            false,
                            &mut acts,
                            &mut sel,
                            &mut ctr,
                            &mut piv,
                        );
                        used_sel_w = ui.min_rect().width();
                    });
                });
            });
            out_sel.textures_delta.clear();
            assert!(!out_sel.shapes.is_empty());
            assert!(
                used_sel_w <= content_w + 4.0,
                "selected inspector overflowed at {panel_w}px: used={used_sel_w:.1} > {content_w:.1}"
            );

            let mut used_list_w = 0.0_f32;
            let mut out_list = ctx.run_ui(raw, |ui| {
                egui::CentralPanel::no_frame().show(ui, |ui| {
                    Frame::NONE.inner_margin(Margin::same(12)).show(ui, |ui| {
                        ui.set_min_width(content_w);
                        ui.set_max_width(content_w);
                        let mut acts = Vec::new();
                        let mut sel = None;
                        let mut ctr = None;
                        let mut hov = None;
                        let mut piv = None;
                        render_unread_list_inspector(
                            ui,
                            content_w,
                            &resp,
                            "discovery",
                            "",
                            pal,
                            false,
                            &mut acts,
                            &mut sel,
                            &mut ctr,
                            &mut hov,
                            &mut piv,
                        );
                        used_list_w = ui.min_rect().width();
                    });
                });
            });
            out_list.textures_delta.clear();
            assert!(!out_list.shapes.is_empty());
            assert!(
                used_list_w <= content_w + 4.0,
                "unread list inspector overflowed at {panel_w}px: used={used_list_w:.1} > {content_w:.1}"
            );
        }

        // Verify full CitationGraphState::show & RequestFetch carry discovery_direction
        let mut state = CitationGraphState::new(GraphPrefs {
            discovery_direction: "citing".to_string(),
            ..Default::default()
        });
        let fetch_act = state.build_fetch_action();
        match fetch_act {
            GraphAction::RequestFetch {
                discovery_direction,
                ..
            } => assert_eq!(discovery_direction, "citing"),
            other => panic!("expected RequestFetch, got {other:?}"),
        }
        state.needs_fetch = false;
        state.apply_response(resp);
        state.selected_id = Some("cit1".to_string());
        let mut full_raw = egui::RawInput::default();
        full_raw.screen_rect = Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 800.0)));
        let mut out_full = ctx.run_ui(full_raw, |ui| {
            let _ = state.show(ui, false, &[], &[]);
        });
        out_full.textures_delta.clear();
        assert!(!out_full.shapes.is_empty());
    }

    #[test]
    fn sanitize_prefs_normalizes_discovery_direction() {
        for valid in ["both", "cited", "citing"] {
            let mut p = GraphPrefs {
                discovery_direction: valid.to_string(),
                ..Default::default()
            };
            sanitize_prefs(&mut p);
            assert_eq!(p.discovery_direction, valid);
        }
        for invalid in ["", "forward", "ALL", "unknown"] {
            let mut p = GraphPrefs {
                discovery_direction: invalid.to_string(),
                ..Default::default()
            };
            sanitize_prefs(&mut p);
            assert_eq!(p.discovery_direction, "both");
        }

        // size_by accepts relevance, global, and library; unknown defaults by mode
        for valid in ["relevance", "global", "library"] {
            let mut p = GraphPrefs {
                size_by: valid.to_string(),
                ..Default::default()
            };
            sanitize_prefs(&mut p);
            assert_eq!(p.size_by, valid);
        }
        let mut p_disc = GraphPrefs {
            mode: "discovery".to_string(),
            size_by: "unknown".to_string(),
            ..Default::default()
        };
        sanitize_prefs(&mut p_disc);
        assert_eq!(p_disc.size_by, "relevance");

        let mut p_lib = GraphPrefs {
            mode: "library".to_string(),
            size_by: "unknown".to_string(),
            ..Default::default()
        };
        sanitize_prefs(&mut p_lib);
        assert_eq!(p_lib.size_by, "global");
    }

    #[test]
    fn size_by_relevance_creates_strong_radius_contrast() {
        let mut top = sample_node("top", "discovered", 2021, 600, false);
        top.relevance_score = 80.0;
        top.authors =
            "Alice One, Bob Two, Carol Three, Dave Four, Eve Five, Frank Six, Grace Seven, Heidi Eight"
                .to_string();
        let mut mid = sample_node("mid", "citing", 2023, 180, false);
        mid.relevance_score = 32.0;
        let mut low = sample_node("low", "discovered", 2015, 2500, false);
        low.relevance_score = 4.0;
        // Giant library hub with huge relevance score MUST NOT crush unread variance in discovery mode
        let mut lib_hub = sample_node("lib_hub", "library", 2018, 1200, true);
        lib_hub.relevance_score = 400.0;
        let lib_unranked = sample_node("lib", "library", 2019, 900, true);

        let nodes = vec![
            top.clone(),
            mid.clone(),
            low.clone(),
            lib_hub.clone(),
            lib_unranked.clone(),
        ];
        let scale = GraphRadiusScale::from_nodes(&nodes, "discovery");

        let r_top = compute_node_radius(&top, "relevance", &scale);
        let r_mid = compute_node_radius(&mid, "relevance", &scale);
        let r_low = compute_node_radius(&low, "relevance", &scale);
        let r_lib = compute_node_radius(&lib_unranked, "relevance", &scale);

        assert!(
            r_top >= 34.0,
            "top-relevance unread node should be huge (>= 34px), got {r_top:.2}"
        );
        assert!(
            r_low <= 7.5,
            "low-relevance unread node should be tiny (<= 7.5px), got {r_low:.2}"
        );
        assert!(
            r_top / r_low > 4.5,
            "expected >4.5x diameter contrast in relevance mode, got {:.2}x ({r_top:.2} / {r_low:.2})",
            r_top / r_low
        );
        assert!(
            r_mid >= 14.0,
            "giant library hub should not crush mid unread node (>= 14px), got {r_mid:.2}"
        );
        assert!(r_top > r_mid && r_mid > r_low);
        assert!(
            (4.5..=12.0).contains(&r_lib),
            "unranked library node should stay in compact 4.5..=12.0px band, got {r_lib:.2}"
        );

        // Seed node clamps to 24.0..=42.0
        let mut seed_low = sample_node("seed_lo", "seed", 2018, 50, true);
        seed_low.relevance_score = 4.0;
        let mut seed_hi = sample_node("seed_hi", "seed", 2018, 5000, true);
        seed_hi.relevance_score = 80.0;
        assert!((compute_node_radius(&seed_low, "relevance", &scale) - 24.0).abs() < 1e-4);
        assert!((compute_node_radius(&seed_hi, "relevance", &scale) - 42.0).abs() < 1e-4);

        // Strong variance in "global" (Times Cited) mode: 5000 >= 35px vs 5 <= 6px
        let g_nodes = vec![
            sample_node("g5", "discovered", 2022, 5, false),
            sample_node("g100", "discovered", 2020, 100, false),
            sample_node("g500", "discovered", 2018, 500, false),
            sample_node("g5000", "discovered", 2015, 5000, false),
        ];
        let scale_g = GraphRadiusScale::from_nodes(&g_nodes, "discovery");
        let r_g5 = compute_node_radius(&g_nodes[0], "global", &scale_g);
        let r_g100 = compute_node_radius(&g_nodes[1], "global", &scale_g);
        let r_g500 = compute_node_radius(&g_nodes[2], "global", &scale_g);
        let r_g5000 = compute_node_radius(&g_nodes[3], "global", &scale_g);
        assert!(
            r_g5000 >= 35.0,
            "5000-citation node should be >= 35px, got {r_g5000:.2}"
        );
        assert!(
            r_g5 <= 6.0,
            "5-citation node should be <= 6px, got {r_g5:.2}"
        );
        assert!(r_g5000 > r_g500 && r_g500 > r_g100 && r_g100 > r_g5);

        // Strong variance in "library" (Lib Links) mode: 10 links >= 35px vs 1 link <= 9px
        let mut l_lo = sample_node("l1", "discovered", 2020, 100, false);
        l_lo.in_library_citations = 1;
        l_lo.cites_library_count = 0;
        let mut l_mid = sample_node("l4", "discovered", 2020, 100, false);
        l_mid.in_library_citations = 3;
        l_mid.cites_library_count = 1;
        let mut l_hi = sample_node("l10", "discovered", 2020, 100, false);
        l_hi.in_library_citations = 6;
        l_hi.cites_library_count = 4;
        let l_nodes = vec![l_lo.clone(), l_mid.clone(), l_hi.clone()];
        let scale_l = GraphRadiusScale::from_nodes(&l_nodes, "discovery");
        let r_l1 = compute_node_radius(&l_lo, "library", &scale_l);
        let r_l4 = compute_node_radius(&l_mid, "library", &scale_l);
        let r_l10 = compute_node_radius(&l_hi, "library", &scale_l);
        assert!(
            r_l10 >= 35.0,
            "10-link node should be >= 35px, got {r_l10:.2}"
        );
        assert!(
            r_l1 <= 9.0,
            "1-link node should be <= 9px, got {r_l1:.2}"
        );
        assert!(r_l10 > r_l4 && r_l4 > r_l1);

        // Verify both layout engines propagate relevance-scaled radii and separate 40px nodes cleanly
        let (tl_pos, _, _, _) = compute_timeline_layout(&nodes, "relevance", "discovery");
        assert!((tl_pos["top"].2 - r_top).abs() < 1e-4);
        assert!((tl_pos["low"].2 - r_low).abs() < 1e-4);

        let edges = vec![CitationGraphEdge {
            source: "lib_hub".to_string(),
            target: "top".to_string(),
            kind: "discovery".to_string(),
        }];
        let (fc_pos, _) = compute_force_layout(&nodes, &edges, "relevance", "discovery");
        assert!((fc_pos["top"].2 - r_top).abs() < 1e-4);
        assert!((fc_pos["low"].2 - r_low).abs() < 1e-4);
        let fc_pts: Vec<(&String, &(f32, f32, f32))> = fc_pos.iter().collect();
        for i in 0..fc_pts.len() {
            let (id_a, &(ax, ay, ar)) = fc_pts[i];
            for &(id_b, &(bx, by, br)) in &fc_pts[(i + 1)..] {
                let dist = (ax - bx).hypot(ay - by);
                let min_dist = ar + br + 8.0;
                assert!(
                    dist + 1e-2 >= min_dist,
                    "force nodes {id_a} and {id_b} overlap: dist={dist:.2} < {min_dist:.2}"
                );
            }
        }

        // Verify citation velocity formatting
        assert_eq!(
            format_citation_rate_at(500, Some(2017), 2026).as_deref(),
            Some("50/yr")
        );
        assert_eq!(
            format_citation_rate_at(1500, Some(2017), 2026).as_deref(),
            Some("150/yr")
        );
        assert_eq!(
            format_citation_rate_at(35, Some(2017), 2026).as_deref(),
            Some("3.5/yr")
        );
        assert_eq!(format_citation_rate_at(0, Some(2020), 2026), None);
        assert_eq!(format_citation_rate_at(100, None, 2026), None);
        assert_eq!(format_citation_rate_at(100, Some(1895), 2026), None);

        let cur_yr = chrono::Utc::now().year();
        assert_eq!(
            format_citation_rate(120, Some(cur_yr)).as_deref(),
            Some("120/yr")
        );
        assert_eq!(
            format_citation_rate(9, Some(cur_yr - 1)).as_deref(),
            Some("4.5/yr")
        );

        // Exercise relevance visual rendering (aura halo, inside-node metric, compact author list, hover card)
        let ctx = egui::Context::default();
        crate::theme::apply_theme(&ctx, true);
        let mut state = CitationGraphState::new(GraphPrefs {
            mode: "discovery".to_string(),
            size_by: "relevance".to_string(),
            ..Default::default()
        });
        state.needs_fetch = false;
        state.apply_response(CitationGraphResponse {
            mode: "discovery".to_string(),
            nodes,
            edges,
            stats: CitationGraphStats::default(),
        });
        state.selected_id = Some("top".to_string());
        state.last_hover_card_id = Some("top".to_string());
        state.hover_card_alpha = 1.0;
        let mut raw = egui::RawInput::default();
        raw.screen_rect = Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1480.0, 820.0)));
        let mut out = ctx.run_ui(raw, |ui| {
            let _ = state.show(ui, true, &[], &[]);
        });
        out.textures_delta.clear();
        assert!(!out.shapes.is_empty());
    }

    #[test]
    fn graph_right_inspector_never_runaway_expands_and_resizes_both_ways() {
        let ctx = egui::Context::default();
        crate::theme::apply_theme(&ctx, true);

        let mut nodes = vec![sample_node("lib1", "library", 2020, 200, true)];
        for i in 0..18 {
            let mut n = sample_node(
                &format!("disc_{i}"),
                if i % 2 == 0 { "discovered" } else { "citing" },
                2016 + (i % 8) as i32,
                400 - i as i64 * 10,
                false,
            );
            n.title = format!(
                "Single-cell lineage tracing study {i} revealing clonal dynamics in mammalian embryogenesis"
            );
            n.in_library_citations = 2;
            n.cites_library_count = 1;
            n.relevance_score = 42.0 - i as f64;
            n.cited_by_library_titles = vec!["Lineage tracing study A".to_string()];
            n.cites_library_titles = vec!["Lineage tracing study B".to_string()];
            nodes.push(n);
        }
        let resp = CitationGraphResponse {
            mode: "discovery".to_string(),
            nodes,
            edges: vec![CitationGraphEdge {
                source: "lib1".to_string(),
                target: "disc_0".to_string(),
                kind: "discovery".to_string(),
            }],
            stats: Default::default(),
        };

        let mut state = CitationGraphState::new(GraphPrefs::default());
        state.needs_fetch = false;
        state.inspector_open = true;
        state.apply_response(resp);

        let make_raw = |events: Vec<egui::Event>| {
            let mut raw = egui::RawInput::default();
            raw.screen_rect = Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1400.0, 820.0)));
            raw.events = events;
            raw
        };
        let run_frame = |st: &mut CitationGraphState, raw: egui::RawInput| -> f32 {
            let mut out = ctx.run_ui(raw, |ui| {
                let _ = st.show(ui, true, &[], &[]);
            });
            out.textures_delta.clear();
            1400.0 - st.last_canvas_size.x
        };

        // 1. Idle stability across 10 frames (Top Unread list with solid scrollbar)
        let _ = run_frame(&mut state, make_raw(vec![]));
        let w_initial = run_frame(&mut state, make_raw(vec![]));
        let mut w_after = w_initial;
        for _ in 0..10 {
            w_after = run_frame(&mut state, make_raw(vec![]));
        }
        assert!(
            (w_after - w_initial).abs() < 0.5,
            "Graph right inspector drifted when idle: initial={w_initial:.2}, after 10 frames={w_after:.2}"
        );

        // 2. Drag left edge leftward by 80px -> expands & stays stable!
        let left_x = 1400.0 - w_after;
        let y = 400.0;
        let _ = run_frame(&mut state, make_raw(vec![egui::Event::PointerMoved(pos2(left_x, y))]));
        let _ = run_frame(
            &mut state,
            make_raw(vec![egui::Event::PointerButton {
                pos: pos2(left_x, y),
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            }]),
        );
        let _ = run_frame(
            &mut state,
            make_raw(vec![egui::Event::PointerMoved(pos2(left_x - 80.0, y))]),
        );
        let _ = run_frame(
            &mut state,
            make_raw(vec![egui::Event::PointerButton {
                pos: pos2(left_x - 80.0, y),
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }]),
        );
        let w_expanded = run_frame(&mut state, make_raw(vec![]));
        let mut w_expanded_idle = w_expanded;
        for _ in 0..6 {
            w_expanded_idle = run_frame(&mut state, make_raw(vec![]));
        }
        assert!(
            w_expanded > w_after + 60.0,
            "Graph inspector failed to expand: before={w_after:.2}, after={w_expanded:.2}"
        );
        assert!(
            (w_expanded_idle - w_expanded).abs() < 0.5,
            "Graph inspector kept expanding after release: expanded={w_expanded:.2}, idle={w_expanded_idle:.2}"
        );

        // 3. Drag left edge rightward by 100px -> shrinks cleanly & stays stable!
        let left_x2 = 1400.0 - w_expanded_idle;
        let _ = run_frame(&mut state, make_raw(vec![egui::Event::PointerMoved(pos2(left_x2, y))]));
        let _ = run_frame(
            &mut state,
            make_raw(vec![egui::Event::PointerButton {
                pos: pos2(left_x2, y),
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            }]),
        );
        let _ = run_frame(
            &mut state,
            make_raw(vec![egui::Event::PointerMoved(pos2(left_x2 + 100.0, y))]),
        );
        let _ = run_frame(
            &mut state,
            make_raw(vec![egui::Event::PointerButton {
                pos: pos2(left_x2 + 100.0, y),
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }]),
        );
        let w_shrunk = run_frame(&mut state, make_raw(vec![]));
        let mut w_shrunk_idle = w_shrunk;
        for _ in 0..6 {
            w_shrunk_idle = run_frame(&mut state, make_raw(vec![]));
        }
        assert!(
            w_shrunk < w_expanded_idle - 70.0,
            "Graph inspector failed to shrink: before={w_expanded_idle:.2}, after={w_shrunk:.2}"
        );
        assert!(
            (w_shrunk_idle - w_shrunk).abs() < 0.5,
            "Graph inspector re-expanded after shrink: shrunk={w_shrunk:.2}, idle={w_shrunk_idle:.2}"
        );
    }
}
