//! Word-Docked Companion Sidebar ("IterLit Cite").
//!
//! Renders an independent borderless secondary `egui` OS viewport (`ViewportId`)
//! snapped pixel-exact to the right edge of Microsoft Word's document canvas
//! (`_WwG` child HWND inside `OpusApp` — directly below Word's Ribbon and above
//! Word's status bar) WITHOUT ever raising or disturbing the main IterLit window.
//!
//! Automatically floats `AlwaysOnTop` while Microsoft Word or the sidebar itself
//! is focused, and drops to `WindowLevel::Normal` whenever the user switches to
//! another application. Every open/reopen mints a fresh `ViewportId` generation so
//! closing and reopening the sidebar works reliably every time.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use egui::{
    Align, Color32, ComboBox, Context, CornerRadius, CursorIcon, Frame, Id, Key, Layout, Margin,
    Modifiers, Pos2, Rect, RichText, ScrollArea, Sense, Stroke, TextEdit, Vec2, ViewportBuilder,
    ViewportClass, ViewportCommand, ViewportId, pos2, vec2,
};
#[cfg(not(target_os = "windows"))]
use egui::WindowLevel;
use lit_bridge::{WordDocSnapshot, WordPickerMode, WordPickerRequest, WordSidebarCommand};
use lit_core::citation_styles::{
    format_bibliography_list, format_document_citations, list_styles, short_authors_display,
};
use lit_core::models::{
    CollectionItem, CslCatalogEntry, PaperSummary, WordCitationCluster, WordCitationItem,
};

use crate::icons::{self, Icon};
use crate::theme;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidebarTab {
    References,
    StyleBib,
    Document,
}

#[derive(Debug, Clone)]
pub enum WordSidebarAction {
    /// Resolve an active blocking Ribbon session (`Add / Edit Citation` or `Citation Style`).
    ResolveSessionCite {
        session_id: String,
        style_id: String,
        items: Vec<WordCitationItem>,
    },
    ResolveSessionStyle {
        session_id: String,
        style_id: String,
    },
    CancelSession {
        session_id: String,
    },
    /// Execute a live command directly inside the active Microsoft Word window via COM -> `IterLit_ApplyPending`.
    RunDirectWordCommand(WordSidebarCommand),
    /// Explicitly open a cited paper in the full IterLit desktop reader window.
    OpenPaperInMainApp(String),
    /// Explicitly bring the full IterLit desktop window to the front.
    OpenMainApp,
    /// Search the official 10,800+ CSL style catalog in the background.
    SearchCslCatalog { query: String },
    /// Download/install a CSL style from the catalog and apply it to the active Word document.
    InstallAndApplyCslStyle { style_id: String },
    /// Import a local `.csl` file and apply it to the active Word document.
    ImportCslFile(PathBuf),
    /// Copy plain text (e.g. formatted bibliography) to the OS clipboard.
    CopyText(String),
}

pub struct WordSidebarState {
    pub open: bool,
    pub tab: SidebarTab,
    pub doc_name: String,
    pub style_id: String,
    pub active_session_id: Option<String>,
    pub editing_cluster_id: Option<String>,
    pub items: Vec<WordCitationItem>,
    pub cited_order: Vec<String>,
    pub has_bib: bool,
    pub search_query: String,
    pub style_search_query: String,
    pub catalog_query: String,
    pub catalog_loading: bool,
    pub catalog_results: Vec<CslCatalogEntry>,
    pub catalog_error: Option<String>,
    pub installing_style_id: Option<String>,
    pub collection_filter: String,
    pub show_item_options: bool,
    pub auto_dock: bool,
    pub sidebar_width: f32,
    pub status_msg: Option<(bool, String, Instant)>,

    // Fresh ViewportId generation minted on every open so closing & reopening never hits
    // stale closed-viewport state inside eframe / egui_winit.
    viewport_gen: u64,
    open_frames: u32,
    last_rendered_at: Option<Instant>,
    needs_dock_snap: bool,
    initial_builder_pos: Option<Pos2>,
    initial_builder_size: Vec2,
    native_hidden: bool,
    sb_keyboard_mode: bool,
    last_word_hwnd: isize,
    last_word_title: String,
    last_word_rect: Option<[i32; 4]>,
    #[cfg(not(target_os = "windows"))]
    last_level_top: Option<bool>,
    last_word_cmd_at: Option<Instant>,
    non_word_since: Option<Instant>,
    auto_sync_due_at: Option<Instant>,
    last_track_check: Instant,
}

impl Default for WordSidebarState {
    fn default() -> Self {
        Self::new()
    }
}

impl WordSidebarState {
    pub fn new() -> Self {
        Self {
            open: false,
            tab: SidebarTab::References,
            doc_name: String::new(),
            style_id: "nature".to_string(),
            active_session_id: None,
            editing_cluster_id: None,
            items: Vec::new(),
            cited_order: Vec::new(),
            has_bib: false,
            search_query: String::new(),
            style_search_query: String::new(),
            catalog_query: String::new(),
            catalog_loading: false,
            catalog_results: Vec::new(),
            catalog_error: None,
            installing_style_id: None,
            collection_filter: String::new(),
            show_item_options: false,
            auto_dock: true,
            sidebar_width: 372.0,
            status_msg: None,
            viewport_gen: 1,
            open_frames: 0,
            last_rendered_at: None,
            needs_dock_snap: false,
            initial_builder_pos: None,
            initial_builder_size: vec2(372.0, 680.0),
            native_hidden: false,
            sb_keyboard_mode: false,
            last_word_hwnd: 0,
            last_word_title: String::new(),
            last_word_rect: None,
            #[cfg(not(target_os = "windows"))]
            last_level_top: None,
            last_word_cmd_at: None,
            non_word_since: None,
            auto_sync_due_at: None,
            last_track_check: Instant::now() - Duration::from_secs(10),
        }
    }

    fn current_viewport_id(&self) -> ViewportId {
        ViewportId::from_hash_of(("iterlit_word_companion_sidebar", self.viewport_gen))
    }

    /// Record that we just dispatched a COM/VBA command to Word so transient focus handoffs
    /// never cause the docked sidebar to flicker or hide.
    pub fn note_word_command_dispatched(&mut self) {
        self.last_word_cmd_at = Some(Instant::now());
        self.non_word_since = None;
    }

    fn begin_fresh_open(&mut self) {
        self.viewport_gen = self.viewport_gen.wrapping_add(1);
        self.open = true;
        self.open_frames = 0;
        self.needs_dock_snap = true;
        self.auto_dock = true;
        self.native_hidden = false;
        self.sb_keyboard_mode = false;
        self.last_word_rect = None;
        #[cfg(not(target_os = "windows"))]
        {
            self.last_level_top = None;
        }
        self.non_word_since = None;
        self.auto_sync_due_at = None;
        self.last_word_cmd_at = Some(Instant::now());

        let geom = compute_docked_geometry(self.sidebar_width, 1.0);
        self.initial_builder_pos = geom.pos;
        self.initial_builder_size = geom.size;
    }

    fn close_cleanly(&mut self) -> Option<String> {
        self.open = false;
        self.open_frames = 0;
        self.needs_dock_snap = false;
        self.native_hidden = false;
        self.sb_keyboard_mode = false;
        self.editing_cluster_id = None;
        self.last_rendered_at = None;
        self.last_word_rect = None;
        #[cfg(not(target_os = "windows"))]
        {
            self.last_level_top = None;
        }
        self.non_word_since = None;
        self.auto_sync_due_at = None;
        // Bump generation immediately so the next reopen is guaranteed a clean brand-new OS window
        self.viewport_gen = self.viewport_gen.wrapping_add(1);
        self.active_session_id.take()
    }

    /// Toggle or reopen the docked Word sidebar when the user clicks "IterLit Sidebar" on Word's ribbon.
    pub fn handle_toggle(&mut self, snapshot: WordDocSnapshot) -> Option<String> {
        let actually_shown = self.open
            && !self.native_hidden
            && is_sidebar_currently_visible(self.last_rendered_at);
        if actually_shown {
            return self.close_cleanly();
        }
        let cancelled = self.active_session_id.take();
        self.apply_snapshot(snapshot, None);
        self.tab = SidebarTab::References;
        self.begin_fresh_open();
        cancelled
    }

    /// Open (or focus) ONLY the docked sidebar for a Ribbon `Add / Edit Citation` or `Citation Style` click.
    pub fn open_for_picker_request(&mut self, req: WordPickerRequest) {
        self.doc_name = req.doc_name;
        self.style_id = if req.style_id.trim().is_empty() {
            "nature".to_string()
        } else {
            req.style_id
        };
        self.active_session_id = Some(req.session_id);
        self.editing_cluster_id = req.active_cluster_id;
        self.show_item_options = req.initial_items.iter().any(|it| {
            !it.prefix.is_empty()
                || !it.suffix.is_empty()
                || !it.locator.is_empty()
                || it.suppress_author
        });
        self.items = req.initial_items;
        self.cited_order = req.cited_paper_ids;
        self.has_bib = req.has_bib;
        self.tab = match req.mode {
            WordPickerMode::Style => SidebarTab::StyleBib,
            WordPickerMode::Cite => SidebarTab::References,
        };
        let actually_shown = self.open
            && !self.native_hidden
            && is_sidebar_currently_visible(self.last_rendered_at);
        if !actually_shown {
            self.begin_fresh_open();
        } else {
            self.needs_dock_snap = true;
            self.last_word_cmd_at = Some(Instant::now());
        }
    }

    /// Update live citation state pushed from Word after any insert/edit/style/bib/sync operation.
    pub fn apply_snapshot(&mut self, snapshot: WordDocSnapshot, status_msg: Option<String>) {
        if !snapshot.doc_name.is_empty() {
            self.doc_name = snapshot.doc_name;
        }
        if !snapshot.style_id.trim().is_empty() {
            self.style_id = snapshot.style_id;
        }
        self.cited_order = snapshot.cited_paper_ids;
        self.has_bib = snapshot.has_bib;
        if let Some(cid) = snapshot.active_cluster_id {
            self.editing_cluster_id = Some(cid);
            self.items = snapshot.active_cluster_items;
            self.show_item_options = self.items.iter().any(|it| {
                !it.prefix.is_empty()
                    || !it.suffix.is_empty()
                    || !it.locator.is_empty()
                    || it.suppress_author
            });
        } else {
            self.editing_cluster_id = None;
        }
        if let Some(msg) = status_msg {
            self.set_status(false, msg);
        }
    }

    pub fn set_status(&mut self, is_error: bool, msg: impl Into<String>) {
        self.status_msg = Some((is_error, msg.into(), Instant::now()));
    }

    fn toggle_paper(&mut self, paper_id: &str) {
        if let Some(pos) = self.items.iter().position(|it| it.paper_id == paper_id) {
            self.items.remove(pos);
        } else {
            self.items.push(WordCitationItem {
                paper_id: paper_id.to_string(),
                ..Default::default()
            });
        }
    }

    /// Background host tick called from `eframe::App::logic` so Word visibility, Backstage hiding,
    /// Alt+Tab hiding, and multi-document switches (`Document1` -> `Document2`) stay 100% live
    /// even while the sidebar is hidden (`SW_HIDE`) or the main IterLit window is minimized/in tray.
    pub fn tick_native_host(&mut self, root_ctx: &Context) -> Vec<WordSidebarAction> {
        let mut actions = Vec::new();
        if !self.open {
            return actions;
        }

        let now = Instant::now();
        let poll_ms = if self.auto_dock { 50 } else { 100 };
        let due_auto_sync = self.auto_sync_due_at.is_some_and(|t| now >= t);
        let should_poll = self.needs_dock_snap
            || due_auto_sync
            || self.open_frames <= 5
            || now.duration_since(self.last_track_check) >= Duration::from_millis(poll_ms);
        if !should_poll {
            return actions;
        }
        self.last_track_check = now;

        #[cfg(target_os = "windows")]
        {
            match inspect_word_host(self.last_word_hwnd) {
                WordHostSnapshot::ActiveDocument {
                    word_hwnd,
                    doc_title,
                    canvas_phys_rect,
                    word_scale,
                    ..
                } => {
                    self.non_word_since = None;

                    // Detect switching to another open Word document (e.g. Document1 -> Document2)
                    let hwnd_changed = word_hwnd != 0 && word_hwnd != self.last_word_hwnd;
                    let title_changed = !doc_title.is_empty() && doc_title != self.last_word_title;
                    if hwnd_changed || title_changed {
                        let had_prior = self.last_word_hwnd != 0 || !self.last_word_title.is_empty();
                        self.last_word_hwnd = word_hwnd;
                        if !doc_title.is_empty() {
                            self.last_word_title = doc_title.clone();
                            self.doc_name = doc_title;
                        }
                        self.last_word_rect = None;
                        self.needs_dock_snap = true;
                        if had_prior && self.active_session_id.is_none() {
                            self.auto_sync_due_at = Some(now + Duration::from_millis(220));
                        }
                    }

                    // Trigger background SyncState after document switch debounce settles
                    if self.auto_sync_due_at.is_some_and(|t| now >= t)
                        && self.active_session_id.is_none()
                    {
                        self.auto_sync_due_at = None;
                        actions.push(WordSidebarAction::RunDirectWordCommand(
                            WordSidebarCommand::SyncState,
                        ));
                    }

                    // Snap & show (never stealing Word activation unless TextEdit typing is active)
                    let rect_changed = self.last_word_rect != Some(canvas_phys_rect);
                    let reposition = self.auto_dock || self.needs_dock_snap || self.open_frames <= 4;
                    let should_apply = self.native_hidden
                        || self.needs_dock_snap
                        || self.open_frames <= 4
                        || (self.auto_dock && rect_changed);
                    if should_apply {
                        let snapped = apply_native_show_and_dock(
                            canvas_phys_rect,
                            word_scale,
                            self.sidebar_width,
                            !self.sb_keyboard_mode,
                            reposition,
                        );
                        if snapped {
                            self.last_word_rect = Some(canvas_phys_rect);
                            if self.native_hidden {
                                self.native_hidden = false;
                                root_ctx.request_repaint_of(self.current_viewport_id());
                            }
                            if self.open_frames >= 3 {
                                self.needs_dock_snap = false;
                            }
                        }
                    }
                }
                WordHostSnapshot::BackstageOrStartScreen => {
                    // Word is showing File / Home / Start Screen — hide immediately so the
                    // sidebar NEVER floats over Backstage or outside an actual open document.
                    self.non_word_since = None;
                    self.auto_sync_due_at = None;
                    if !self.native_hidden {
                        hide_native_sidebar();
                        self.native_hidden = true;
                        self.sb_keyboard_mode = false;
                    }
                }
                WordHostSnapshot::NotWordForeground => {
                    // Hide cleanly when the user switches to Chrome, another tab, desktop,
                    // IterLit main app, or a Word modal dialog (Save As / Options).
                    let in_cmd_grace = self
                        .last_word_cmd_at
                        .is_some_and(|t| t.elapsed() < Duration::from_millis(700));
                    if !in_cmd_grace {
                        let since = *self.non_word_since.get_or_insert(now);
                        if !self.native_hidden
                            && now.duration_since(since) >= Duration::from_millis(80)
                        {
                            hide_native_sidebar();
                            self.native_hidden = true;
                            self.sb_keyboard_mode = false;
                        }
                    }
                }
                WordHostSnapshot::TransientHandoff => {
                    // `GetForegroundWindow() == 0` briefly during Windows focus transitions:
                    // wait 300ms before hiding so citation insertion never causes a flicker.
                    let since = *self.non_word_since.get_or_insert(now);
                    if !self.native_hidden
                        && now.duration_since(since) >= Duration::from_millis(300)
                    {
                        hide_native_sidebar();
                        self.native_hidden = true;
                        self.sb_keyboard_mode = false;
                    }
                }
            }
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = root_ctx;
        }

        actions
    }

    /// Render the independent borderless secondary Word-docked sidebar viewport when `self.open` is true.
    pub fn show(
        &mut self,
        root_ctx: &Context,
        dark_mode: bool,
        papers: &[PaperSummary],
        collections: &[CollectionItem],
    ) -> Vec<WordSidebarAction> {
        let mut actions = Vec::new();
        if !self.open {
            return actions;
        }

        // Expire transient status toast after 4 seconds
        if let Some((_, _, ts)) = &self.status_msg
            && ts.elapsed() > Duration::from_secs(4)
        {
            self.status_msg = None;
        }

        // Keep ViewportBuilder fields CONSTANT per open generation so eframe's
        // `builder.patch()` never emits spurious OuterPosition / InnerSize / WindowLevel
        // commands that fight our authoritative Win32 dock controller.
        let mut builder = ViewportBuilder::default()
            .with_title("IterLit Cite")
            .with_inner_size(self.initial_builder_size)
            .with_min_inner_size(vec2(300.0, 380.0))
            .with_decorations(false)
            .with_has_shadow(false)
            .with_resizable(true)
            .with_minimize_button(false)
            .with_maximize_button(false)
            .with_taskbar(false)
            .with_active(false);

        #[cfg(not(target_os = "windows"))]
        {
            builder = builder.with_always_on_top();
        }

        if let Some(pos) = self.initial_builder_pos {
            builder = builder.with_position(pos);
        }

        // Keep periodic Word window tracking smooth while sidebar is open
        root_ctx.request_repaint_after(Duration::from_millis(if self.auto_dock { 50 } else { 120 }));

        let viewport_id = self.current_viewport_id();
        let mut close_requested_now = false;

        root_ctx.show_viewport_immediate(viewport_id, builder, |sb_ctx, class| {
            self.open_frames = self.open_frames.saturating_add(1);
            self.last_rendered_at = Some(Instant::now());

            // Apply matching IterLit light/dark theme to the secondary viewport
            theme::apply_theme(sb_ctx, dark_mode);

            if !matches!(class, ViewportClass::Immediate | ViewportClass::Deferred) {
                // Fallback when running in headless tests without native multi-viewport
                egui::Window::new("IterLit Cite")
                    .default_width(self.sidebar_width)
                    .show(sb_ctx, |ui| {
                        let inner_ctx = ui.ctx().clone();
                        self.render_sidebar_contents(
                            &inner_ctx,
                            ui,
                            dark_mode,
                            papers,
                            collections,
                            &mut actions,
                            &mut close_requested_now,
                        );
                    });
                return;
            }

            // Handle OS close (Alt+F4, etc.) cleanly — ignore on first 2 frames of a fresh open
            if self.open_frames > 2 && sb_ctx.input(|i| i.viewport().close_requested()) {
                close_requested_now = true;
                return;
            }

            // Non-Windows platforms still update docking via ViewportCommands
            #[cfg(not(target_os = "windows"))]
            self.sync_dock_and_z_order_fallback(sb_ctx.ctx());

            // Escape cancels an active blocking Ribbon session (without closing the docked sidebar)
            if sb_ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape))
                && let Some(sid) = self.active_session_id.take()
            {
                self.editing_cluster_id = None;
                self.set_status(false, "Cancelled pending Word selection.");
                actions.push(WordSidebarAction::CancelSession { session_id: sid });
            }

            let pal = theme::palette(dark_mode);
            let outer_frame = Frame::new()
                .fill(pal.bg_surface)
                .stroke(Stroke::NONE)
                .inner_margin(Margin::symmetric(10, 8));

            egui::CentralPanel::default()
                .frame(outer_frame)
                .show(sb_ctx, |ui| {
                    let inner_ctx = ui.ctx().clone();

                    // Paint a crisp 1px native task-pane divider strictly along the left edge
                    let full_rect = ui.ctx().content_rect();
                    ui.painter().line_segment(
                        [full_rect.left_top(), full_rect.left_bottom()],
                        Stroke::new(1.0, pal.border),
                    );

                    // Smooth left-edge resize handle so users can resize the borderless panel
                    let panel_rect = ui.max_rect();
                    let left_grip = Rect::from_min_max(
                        pos2(panel_rect.left() - 10.0, panel_rect.top()),
                        pos2(panel_rect.left() - 2.0, panel_rect.bottom()),
                    );
                    let grip_resp = ui.interact(
                        left_grip,
                        Id::new("word_sb_left_resize_grip"),
                        Sense::drag(),
                    );
                    if grip_resp.hovered() || grip_resp.dragged() {
                        ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
                    }
                    if grip_resp.dragged() {
                        let dx = grip_resp.drag_delta().x;
                        if dx.abs() > 0.1 {
                            self.sidebar_width = (self.sidebar_width - dx).clamp(300.0, 620.0);
                            self.needs_dock_snap = true;
                        }
                    }

                    let before_actions = actions.len();
                    self.render_sidebar_contents(
                        &inner_ctx,
                        ui,
                        dark_mode,
                        papers,
                        collections,
                        &mut actions,
                        &mut close_requested_now,
                    );

                    // If a button triggered a Word action (Insert, Cite, Bib, Refresh, Style),
                    // release any active search TextEdit focus so Word immediately stays active.
                    if actions.len() > before_actions
                        && let Some(fid) = inner_ctx.memory(|m| m.focused())
                    {
                        inner_ctx.memory_mut(|m| m.surrender_focus(fid));
                    }
                });

            // Sync WS_EX_NOACTIVATE so button clicks never steal Word's foreground activation
            // (keeping Word's gray Mica background intact!), while TextEdit clicks seamlessly
            // accept keyboard typing and hand focus straight back to Word afterward.
            #[cfg(target_os = "windows")]
            {
                let mut wants_kb = sb_ctx.egui_wants_keyboard_input();
                if wants_kb && self.sb_keyboard_mode && is_word_foreground_now() {
                    // User clicked back into the Word document while a TextEdit was focused
                    if let Some(fid) = sb_ctx.ctx().memory(|m| m.focused()) {
                        sb_ctx.ctx().memory_mut(|m| m.surrender_focus(fid));
                    }
                    wants_kb = false;
                }
                if wants_kb && !self.sb_keyboard_mode {
                    if set_native_keyboard_focus_mode(true, self.last_word_hwnd) {
                        self.sb_keyboard_mode = true;
                    }
                } else if !wants_kb && self.sb_keyboard_mode {
                    let _ = set_native_keyboard_focus_mode(false, self.last_word_hwnd);
                    self.sb_keyboard_mode = false;
                }
            }
        });

        if close_requested_now {
            if let Some(sid) = self.close_cleanly() {
                actions.push(WordSidebarAction::CancelSession { session_id: sid });
            }
            // Request one immediate root repaint so eframe destroys the old viewport cleanly right away
            root_ctx.request_repaint();
        }

        actions
    }

    #[cfg(not(target_os = "windows"))]
    fn sync_dock_and_z_order_fallback(&mut self, sb_ctx: &Context) {
        let now = Instant::now();
        if !self.needs_dock_snap
            && now.duration_since(self.last_track_check) < Duration::from_millis(200)
        {
            return;
        }
        self.last_track_check = now;
        if self.last_level_top != Some(true) {
            self.last_level_top = Some(true);
            sb_ctx.send_viewport_cmd(ViewportCommand::WindowLevel(WindowLevel::AlwaysOnTop));
        }
        if self.needs_dock_snap && self.open_frames >= 2 {
            self.needs_dock_snap = false;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_sidebar_contents(
        &mut self,
        sb_ctx: &Context,
        ui: &mut egui::Ui,
        dark: bool,
        papers: &[PaperSummary],
        collections: &[CollectionItem],
        actions: &mut Vec<WordSidebarAction>,
        close_requested_now: &mut bool,
    ) {
        let pal = theme::palette(dark);
        let accent = pal.accent;
        let muted = pal.text_muted;
        let ok_col = Color32::from_rgb(16, 185, 129);
        let styles = list_styles();

        // ---- 1. Compact Draggable Header Bar ----
        ui.horizontal(|ui| {
            let (mark_rect, _) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::hover());
            icons::paint_brand_mark(ui.painter(), mark_rect);
            let title_resp = ui
                .label(RichText::new("IterLit Cite").size(13.5).strong())
                .interact(Sense::drag());
            if title_resp.drag_started() {
                self.auto_dock = false;
                sb_ctx.send_viewport_cmd(ViewportCommand::StartDrag);
            }

            if !self.doc_name.is_empty() {
                Frame::new()
                    .fill(accent.gamma_multiply(if dark { 0.22 } else { 0.12 }))
                    .corner_radius(CornerRadius::same(4))
                    .inner_margin(Margin::symmetric(5, 1))
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new(truncate_chars(&self.doc_name, 16))
                                .size(10.0)
                                .color(accent),
                        );
                    });
            }

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 3.0;

                if icons::close_x_button(ui, 22.0, "Close Sidebar").clicked() {
                    *close_requested_now = true;
                }

                if ui
                    .small_button("App ↗")
                    .on_hover_text("Bring the full IterLit library window to the front")
                    .clicked()
                {
                    actions.push(WordSidebarAction::OpenMainApp);
                }

                let (dock_label, dock_tip) = if self.auto_dock {
                    (
                        "Docked",
                        "Locked to Microsoft Word's right edge (click to re-snap now; drag header to undock)",
                    )
                } else {
                    ("Dock", "Snap sidebar flush to Microsoft Word's right edge")
                };
                let dock_btn = if self.auto_dock {
                    egui::Button::new(RichText::new(dock_label).size(11.0).color(accent))
                        .fill(accent.gamma_multiply(if dark { 0.22 } else { 0.12 }))
                        .stroke(Stroke::new(1.0, accent.gamma_multiply(0.45)))
                } else {
                    egui::Button::new(RichText::new(dock_label).size(11.0))
                };
                if ui.add(dock_btn).on_hover_text(dock_tip).clicked() {
                    self.auto_dock = true;
                    self.needs_dock_snap = true;
                    self.last_word_rect = None;
                    sb_ctx.request_repaint();
                }

                if icons::icon_only_button(
                    ui,
                    Icon::Refresh,
                    vec2(22.0, 22.0),
                    false,
                    "Sync citations & cursor from active Word document",
                )
                .clicked()
                {
                    actions.push(WordSidebarAction::RunDirectWordCommand(
                        WordSidebarCommand::SyncState,
                    ));
                }

                // Fill ONLY the unused gap between doc badge and right-side buttons as a drag handle
                let gap = vec2(ui.available_width().max(0.0), 22.0);
                if gap.x > 4.0 {
                    let drag_resp = ui.allocate_response(gap, Sense::drag());
                    if drag_resp.drag_started() {
                        self.auto_dock = false;
                        sb_ctx.send_viewport_cmd(ViewportCommand::StartDrag);
                    }
                }
            });
        });

        ui.add_space(4.0);

        // ---- 2. Three Sleek Tabs ----
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let tabs = [
                (SidebarTab::References, "References".to_string()),
                (SidebarTab::StyleBib, "Style & Bib".to_string()),
                (
                    SidebarTab::Document,
                    format!("Document ({})", self.cited_order.len()),
                ),
            ];
            let tab_w = ((ui.available_width() - 8.0) / 3.0).max(80.0);
            for (t, label) in tabs {
                let active = self.tab == t;
                let btn = if active {
                    egui::Button::new(
                        RichText::new(label).size(11.5).strong().color(Color32::WHITE),
                    )
                    .fill(accent)
                    .corner_radius(CornerRadius::same(6))
                    .min_size(vec2(tab_w, 25.0))
                } else {
                    egui::Button::new(RichText::new(label).size(11.5))
                        .corner_radius(CornerRadius::same(6))
                        .min_size(vec2(tab_w, 25.0))
                };
                if ui.add(btn).clicked() {
                    self.tab = t;
                }
            }
        });

        ui.add_space(4.0);
        ui.separator();
        ui.add_space(4.0);

        // Reserve space at bottom for the 1-line status bar
        let status_reserve = 26.0;
        let body_h = (ui.available_height() - status_reserve).max(160.0);

        ui.allocate_ui_with_layout(
            vec2(ui.available_width(), body_h),
            Layout::top_down(Align::LEFT),
            |ui| match self.tab {
                SidebarTab::References => {
                    self.render_references_tab(
                        sb_ctx,
                        ui,
                        dark,
                        accent,
                        muted,
                        ok_col,
                        papers,
                        collections,
                        actions,
                    );
                }
                SidebarTab::StyleBib => {
                    self.render_style_bib_tab(ui, dark, accent, muted, &styles, actions);
                }
                SidebarTab::Document => {
                    self.render_document_tab(ui, dark, accent, muted, ok_col, papers, actions);
                }
            },
        );

        // ---- 3. Bottom Compact Status Bar ----
        ui.separator();
        ui.horizontal(|ui| {
            let cur_style = styles
                .iter()
                .find(|s| s.id == self.style_id)
                .map(|s| s.name.as_str())
                .unwrap_or("Nature");
            if let Some((is_err, ref msg, _)) = self.status_msg {
                let col = if is_err {
                    Color32::from_rgb(239, 68, 68)
                } else {
                    ok_col
                };
                ui.label(RichText::new(truncate_chars(msg, 46)).size(10.5).color(col));
            } else {
                ui.label(
                    RichText::new(format!(
                        "Style: {cur_style} · {} cited",
                        self.cited_order.len()
                    ))
                    .size(10.5)
                    .color(muted),
                );
            }
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn render_references_tab(
        &mut self,
        sb_ctx: &Context,
        ui: &mut egui::Ui,
        dark: bool,
        accent: Color32,
        muted: Color32,
        ok_col: Color32,
        papers: &[PaperSummary],
        collections: &[CollectionItem],
        actions: &mut Vec<WordSidebarAction>,
    ) {
        let papers_by_id: HashMap<String, PaperSummary> = papers
            .iter()
            .filter(|p| !p.is_supplement)
            .map(|p| (p.paper_id.clone(), p.clone()))
            .collect();
        let cited_rank: HashMap<&str, usize> = self
            .cited_order
            .iter()
            .enumerate()
            .map(|(i, id)| (id.as_str(), i + 1))
            .collect();

        let ctrl_enter = sb_ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Enter));
        let mut commit_cite = false;

        // ---- Selected Citation Cluster Card ----
        let is_editing = self.editing_cluster_id.is_some();
        let card_bg = if dark {
            Color32::from_rgb(24, 32, 48)
        } else {
            Color32::from_rgb(238, 242, 255)
        };
        let card_border = if dark {
            Color32::from_rgb(55, 65, 92)
        } else {
            Color32::from_rgb(199, 210, 254)
        };

        Frame::new()
            .fill(card_bg)
            .stroke(Stroke::new(1.0, card_border))
            .corner_radius(CornerRadius::same(7))
            .inner_margin(Margin::symmetric(8, 6))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let hdr = if is_editing {
                        format!("Editing citation ({})", self.items.len())
                    } else {
                        format!("Selected ({})", self.items.len())
                    };
                    ui.label(RichText::new(hdr).size(11.5).strong());
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if !self.items.is_empty() {
                            if ui.small_button("Clear").clicked() {
                                self.items.clear();
                            }
                            let opt_lbl = if self.show_item_options {
                                "Hide opts"
                            } else {
                                "Prefix/pp."
                            };
                            if ui.small_button(opt_lbl).clicked() {
                                self.show_item_options = !self.show_item_options;
                            }
                        }
                    });
                });

                if self.items.is_empty() {
                    ui.label(
                        RichText::new("Click papers below to queue, or double-click to insert right away.")
                            .size(10.5)
                            .color(muted),
                    );
                } else {
                    let preview = format_document_citations(
                        &papers_by_id,
                        &self.style_id,
                        &[WordCitationCluster {
                            cluster_id: "preview".to_string(),
                            items: self.items.clone(),
                        }],
                    );
                    if let Some(cl) = preview.clusters.first() {
                        ui.label(
                            RichText::new(format!("Preview: {}", cl.text))
                                .size(11.0)
                                .strong()
                                .color(accent),
                        );
                    }

                    let mut move_up: Option<usize> = None;
                    let mut move_dn: Option<usize> = None;
                    let mut remove_idx: Option<usize> = None;
                    let total_items = self.items.len();

                    for (idx, item) in self.items.iter_mut().enumerate() {
                        let label = if let Some(p) = papers_by_id.get(&item.paper_id) {
                            let yr = p
                                .year
                                .map(|y| y.to_string())
                                .unwrap_or_else(|| "n.d.".into());
                            format!("{}, {}", short_authors_display(p), yr)
                        } else {
                            item.paper_id.clone()
                        };
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(truncate_chars(&label, 30)).size(11.0).strong());
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui.small_button("×").clicked() {
                                    remove_idx = Some(idx);
                                }
                                if idx + 1 < total_items && ui.small_button("↓").clicked() {
                                    move_dn = Some(idx);
                                }
                                if idx > 0 && ui.small_button("↑").clicked() {
                                    move_up = Some(idx);
                                }
                            });
                        });

                        if self.show_item_options {
                            ui.horizontal_wrapped(|ui| {
                                ui.add(
                                    TextEdit::singleline(&mut item.prefix)
                                        .hint_text("Prefix")
                                        .desired_width(82.0),
                                );
                                ui.add(
                                    TextEdit::singleline(&mut item.locator)
                                        .hint_text("pp. / Fig.")
                                        .desired_width(78.0),
                                );
                                ui.add(
                                    TextEdit::singleline(&mut item.suffix)
                                        .hint_text("Suffix")
                                        .desired_width(82.0),
                                );
                                ui.checkbox(&mut item.suppress_author, "No author");
                            });
                        }
                    }

                    if let Some(i) = remove_idx {
                        self.items.remove(i);
                    } else if let Some(i) = move_up
                        && i > 0
                    {
                        self.items.swap(i - 1, i);
                    } else if let Some(i) = move_dn
                        && i + 1 < self.items.len()
                    {
                        self.items.swap(i, i + 1);
                    }

                    ui.add_space(3.0);
                    let submit_label = if is_editing && self.items.is_empty() {
                        "Remove Citation from Word"
                    } else if is_editing {
                        "Update Citation in Word"
                    } else if self.items.len() > 1 {
                        "Insert Citations into Word"
                    } else {
                        "Insert Citation into Word"
                    };
                    let fill = if is_editing && self.items.is_empty() {
                        Color32::from_rgb(220, 38, 38)
                    } else {
                        accent
                    };
                    let insert_btn = egui::Button::new(
                        RichText::new(submit_label)
                            .size(12.0)
                            .color(Color32::WHITE)
                            .strong(),
                    )
                    .fill(fill)
                    .corner_radius(CornerRadius::same(6))
                    .min_size(vec2(ui.available_width(), 28.0));
                    if ui.add(insert_btn).clicked() {
                        commit_cite = true;
                    }
                }

                if is_editing && self.items.is_empty() {
                    let del_btn = egui::Button::new(
                        RichText::new("Remove Citation from Word")
                            .size(11.5)
                            .color(Color32::WHITE)
                            .strong(),
                    )
                    .fill(Color32::from_rgb(220, 38, 38))
                    .min_size(vec2(ui.available_width(), 26.0));
                    if ui.add(del_btn).clicked() {
                        commit_cite = true;
                    }
                }
            });

        ui.add_space(6.0);

        // ---- Search & Filter Controls ----
        let _search_resp = ui.add(
            TextEdit::singleline(&mut self.search_query)
                .hint_text("Search title, authors, year, journal, DOI...")
                .desired_width(ui.available_width()),
        );

        ui.add_space(3.0);
        ui.horizontal(|ui| {
            let cur_filter_lbl = if self.collection_filter.is_empty() {
                "All Library".to_string()
            } else if self.collection_filter == "__cited__" {
                format!("Cited in Doc ({})", self.cited_order.len())
            } else {
                collections
                    .iter()
                    .find(|c| c.id == self.collection_filter)
                    .map(|c| c.name.clone())
                    .unwrap_or_else(|| "Collection".to_string())
            };
            ComboBox::from_id_salt("word_sb_filter_combo")
                .selected_text(RichText::new(cur_filter_lbl).size(11.0))
                .width((ui.available_width() - 60.0).max(140.0))
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.collection_filter, String::new(), "All Library");
                    ui.selectable_value(
                        &mut self.collection_filter,
                        "__cited__".to_string(),
                        format!("Cited in Doc ({})", self.cited_order.len()),
                    );
                    for c in collections {
                        ui.selectable_value(&mut self.collection_filter, c.id.clone(), &c.name);
                    }
                });

            if !self.search_query.is_empty() && ui.small_button("Clear").clicked() {
                self.search_query.clear();
            }
        });

        ui.add_space(4.0);

        // ---- Filtered Papers List ----
        let q_tokens: Vec<String> = self
            .search_query
            .split_whitespace()
            .map(|s| s.to_ascii_lowercase())
            .collect();
        let mut filtered: Vec<&PaperSummary> = papers
            .iter()
            .filter(|p| !p.is_supplement)
            .filter(|p| {
                if self.collection_filter == "__cited__" {
                    if !cited_rank.contains_key(p.paper_id.as_str()) {
                        return false;
                    }
                } else if !self.collection_filter.is_empty()
                    && !p.collection_ids.iter().any(|c| c == &self.collection_filter)
                {
                    return false;
                }
                if q_tokens.is_empty() {
                    return true;
                }
                let hay = format!(
                    "{} {} {} {} {} {}",
                    p.title,
                    p.authors,
                    p.journal,
                    p.year.map(|y| y.to_string()).unwrap_or_default(),
                    p.doi.as_deref().unwrap_or(""),
                    p.tags.join(" ")
                )
                .to_ascii_lowercase();
                q_tokens.iter().all(|tok| hay.contains(tok))
            })
            .collect();

        filtered.sort_by(|a, b| {
            let ra = cited_rank.get(a.paper_id.as_str()).copied();
            let rb = cited_rank.get(b.paper_id.as_str()).copied();
            if self.collection_filter == "__cited__" {
                ra.cmp(&rb)
            } else {
                b.year
                    .unwrap_or(0)
                    .cmp(&a.year.unwrap_or(0))
                    .then_with(|| {
                        a.title
                            .to_ascii_lowercase()
                            .cmp(&b.title.to_ascii_lowercase())
                    })
            }
        });

        let mut toggle_pid: Option<String> = None;
        let mut quick_insert_pid: Option<String> = None;

        ScrollArea::vertical()
            .id_salt("word_sb_papers_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 4.0;
                if filtered.is_empty() {
                    ui.add_space(18.0);
                    ui.vertical_centered(|ui| {
                        ui.label(
                            RichText::new("No matching papers in your library.")
                                .size(11.5)
                                .color(muted),
                        );
                    });
                } else {
                    for p in filtered.iter().take(250) {
                        let is_sel = self.items.iter().any(|it| it.paper_id == p.paper_id);
                        let fill = if is_sel {
                            accent.gamma_multiply(if dark { 0.24 } else { 0.12 })
                        } else if dark {
                            Color32::from_rgb(24, 30, 44)
                        } else {
                            Color32::from_rgb(248, 250, 252)
                        };
                        let stroke = if is_sel {
                            Stroke::new(1.2, accent)
                        } else {
                            Stroke::new(
                                1.0,
                                if dark {
                                    Color32::from_rgb(45, 55, 72)
                                } else {
                                    Color32::from_rgb(226, 232, 240)
                                },
                            )
                        };

                        let resp = Frame::new()
                            .fill(fill)
                            .stroke(stroke)
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::symmetric(8, 6))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                let title = if p.title.is_empty() {
                                    p.filename.as_str()
                                } else {
                                    p.title.as_str()
                                };
                                ui.label(
                                    RichText::new(truncate_chars(title, 78))
                                        .size(11.5)
                                        .strong(),
                                );
                                ui.add_space(2.0);
                                ui.horizontal(|ui| {
                                    if let Some(&rank) = cited_rank.get(p.paper_id.as_str()) {
                                        Frame::new()
                                            .fill(ok_col.gamma_multiply(0.18))
                                            .corner_radius(CornerRadius::same(4))
                                            .inner_margin(Margin::symmetric(5, 1))
                                            .show(ui, |ui| {
                                                ui.label(
                                                    RichText::new(format!("Cited #{rank}"))
                                                        .size(9.5)
                                                        .strong()
                                                        .color(ok_col),
                                                );
                                            });
                                    }
                                    let yr = p
                                        .year
                                        .map(|y| y.to_string())
                                        .unwrap_or_default();
                                    let meta = [short_authors_display(p), yr, p.journal.clone()]
                                        .into_iter()
                                        .filter(|s| !s.is_empty())
                                        .collect::<Vec<_>>()
                                        .join(" · ");
                                    ui.label(
                                        RichText::new(truncate_chars(&meta, 34))
                                            .size(10.5)
                                            .color(muted),
                                    );
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        ui.label(
                                            RichText::new(if is_sel { "✓" } else { "+ Cite" })
                                                .size(10.5)
                                                .strong()
                                                .color(if is_sel { accent } else { muted }),
                                        );
                                    });
                                });
                            })
                            .response
                            .interact(Sense::click());

                        if resp.double_clicked() {
                            quick_insert_pid = Some(p.paper_id.clone());
                        } else if resp.clicked() {
                            toggle_pid = Some(p.paper_id.clone());
                        }
                    }
                }
            });

        if let Some(pid) = quick_insert_pid {
            if !self.items.iter().any(|it| it.paper_id == pid) {
                self.items.push(WordCitationItem {
                    paper_id: pid,
                    ..Default::default()
                });
            }
            commit_cite = true;
        } else if let Some(pid) = toggle_pid {
            self.toggle_paper(&pid);
        }

        if ctrl_enter && (!self.items.is_empty() || self.editing_cluster_id.is_some()) {
            commit_cite = true;
        }

        if commit_cite {
            let style_id = self.style_id.clone();
            let items = std::mem::take(&mut self.items);
            let edit_cid = self.editing_cluster_id.take();
            if let Some(sid) = self.active_session_id.take() {
                actions.push(WordSidebarAction::ResolveSessionCite {
                    session_id: sid,
                    style_id,
                    items,
                });
            } else {
                actions.push(WordSidebarAction::RunDirectWordCommand(
                    WordSidebarCommand::InsertOrUpdate {
                        style_id,
                        items,
                        edit_cluster_id: edit_cid,
                    },
                ));
            }
            self.set_status(false, "Sending citation to Word...");
        }
    }

    fn render_style_bib_tab(
        &mut self,
        ui: &mut egui::Ui,
        dark: bool,
        accent: Color32,
        muted: Color32,
        styles: &[lit_core::models::WordStyleInfo],
        actions: &mut Vec<WordSidebarAction>,
    ) {
        ui.horizontal(|ui| {
            let half_w = ((ui.available_width() - 6.0) * 0.5).max(110.0);
            let bib_btn = egui::Button::new(
                RichText::new(if self.has_bib {
                    "Update Bibliography"
                } else {
                    "Insert Bibliography"
                })
                .size(11.5)
                .color(Color32::WHITE)
                .strong(),
            )
            .fill(accent)
            .corner_radius(CornerRadius::same(6))
            .min_size(vec2(half_w, 28.0));
            if ui.add(bib_btn).clicked() {
                actions.push(WordSidebarAction::RunDirectWordCommand(
                    WordSidebarCommand::InsertBibliography {
                        style_id: self.style_id.clone(),
                    },
                ));
                self.set_status(false, "Updating bibliography in Word...");
            }

            let ref_btn = egui::Button::new(RichText::new("Refresh All").size(11.5))
                .corner_radius(CornerRadius::same(6))
                .min_size(vec2(half_w, 28.0));
            if ui.add(ref_btn).clicked() {
                actions.push(WordSidebarAction::RunDirectWordCommand(
                    WordSidebarCommand::Refresh {
                        style_id: Some(self.style_id.clone()),
                    },
                ));
                self.set_status(false, "Refreshing citations in Word...");
            }
        });

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let search_w = (ui.available_width() - 90.0).max(130.0);
            ui.add(
                TextEdit::singleline(&mut self.style_search_query)
                    .hint_text("Filter installed styles...")
                    .desired_width(search_w),
            );
            if ui
                .button("Import .csl")
                .on_hover_text("Import a custom journal .csl file from your computer")
                .clicked()
                && let Some(path) = rfd::FileDialog::new()
                    .set_title("Import CSL Citation Style")
                    .add_filter("CSL Style", &["csl", "xml"])
                    .pick_file()
            {
                actions.push(WordSidebarAction::ImportCslFile(path));
                self.set_status(false, "Importing custom .csl style...");
            }
        });
        ui.add_space(4.0);

        // Online 10,800+ CSL Style Catalog Search (Zotero/CSL Repository)
        ui.collapsing("Search 10,800+ Online Journal Styles (CSL)", |ui| {
            ui.horizontal(|ui| {
                let cw = (ui.available_width() - 68.0).max(120.0);
                let resp = ui.add(
                    TextEdit::singleline(&mut self.catalog_query)
                        .hint_text("e.g. Lancet, Neuron, Nature Genetics...")
                        .desired_width(cw),
                );
                let enter_search =
                    resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                if (ui.add_enabled(!self.catalog_loading, egui::Button::new("Search")).clicked()
                    || enter_search)
                    && !self.catalog_query.trim().is_empty()
                {
                    self.catalog_loading = true;
                    self.catalog_error = None;
                    actions.push(WordSidebarAction::SearchCslCatalog {
                        query: self.catalog_query.trim().to_string(),
                    });
                }
            });
            if self.catalog_loading {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new("Searching CSL catalog...").size(10.5).color(muted));
                });
            }
            if let Some(ref err) = self.catalog_error {
                ui.label(
                    RichText::new(truncate_chars(err, 90))
                        .size(10.5)
                        .color(Color32::from_rgb(239, 68, 68)),
                );
            }
            if !self.catalog_results.is_empty() {
                ScrollArea::vertical()
                    .id_salt("word_sb_csl_catalog_scroll")
                    .max_height(145.0)
                    .show(ui, |ui| {
                        let results_clone = self.catalog_results.clone();
                        for entry in results_clone.iter().take(30) {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(truncate_chars(&entry.title, 30))
                                        .size(10.5)
                                        .strong(),
                                )
                                .on_hover_text(&entry.title);
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    let installing = self.installing_style_id.as_deref()
                                        == Some(entry.id.as_str());
                                    let lbl = if installing {
                                        "Installing..."
                                    } else if entry.installed {
                                        "Apply"
                                    } else {
                                        "Install & Apply"
                                    };
                                    if ui
                                        .add_enabled(!installing, egui::Button::new(RichText::new(lbl).size(10.0)))
                                        .clicked()
                                    {
                                        self.installing_style_id = Some(entry.id.clone());
                                        actions.push(WordSidebarAction::InstallAndApplyCslStyle {
                                            style_id: entry.id.clone(),
                                        });
                                        self.set_status(
                                            false,
                                            format!("Installing {}...", entry.title),
                                        );
                                    }
                                });
                            });
                        }
                    });
            }
        });
        ui.add_space(4.0);

        let sq = self.style_search_query.trim().to_ascii_lowercase();
        let filtered_styles: Vec<&lit_core::models::WordStyleInfo> = styles
            .iter()
            .filter(|st| {
                sq.is_empty()
                    || st.name.to_ascii_lowercase().contains(&sq)
                    || st.id.to_ascii_lowercase().contains(&sq)
                    || st.category.to_ascii_lowercase().contains(&sq)
            })
            .collect();

        ScrollArea::vertical()
            .id_salt("word_sb_styles_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 5.0;
                for st in filtered_styles {
                    let selected = self.style_id == st.id;
                    let fill = if selected {
                        accent.gamma_multiply(if dark { 0.24 } else { 0.12 })
                    } else if dark {
                        Color32::from_rgb(24, 30, 44)
                    } else {
                        Color32::from_rgb(248, 250, 252)
                    };
                    let stroke = if selected {
                        Stroke::new(1.5, accent)
                    } else {
                        Stroke::new(
                            1.0,
                            if dark {
                                Color32::from_rgb(45, 55, 72)
                            } else {
                                Color32::from_rgb(226, 232, 240)
                            },
                        )
                    };
                    let resp = Frame::new()
                        .fill(fill)
                        .stroke(stroke)
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin::symmetric(8, 6))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(&st.name).size(11.5).strong());
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.label(
                                        RichText::new(&st.category).size(10.0).color(muted),
                                    );
                                });
                            });
                            if !st.example_intext.is_empty() {
                                ui.label(
                                    RichText::new(&st.example_intext)
                                        .size(10.5)
                                        .color(accent),
                                );
                            }
                            if !st.example_bib.is_empty() {
                                ui.label(
                                    RichText::new(truncate_chars(&st.example_bib, 68))
                                        .size(10.0)
                                        .color(muted),
                                );
                            }
                        })
                        .response
                        .interact(Sense::click());

                    if resp.clicked() {
                        self.style_id = st.id.clone();
                        if let Some(sid) = self.active_session_id.take() {
                            actions.push(WordSidebarAction::ResolveSessionStyle {
                                session_id: sid,
                                style_id: st.id.clone(),
                            });
                        } else {
                            actions.push(WordSidebarAction::RunDirectWordCommand(
                                WordSidebarCommand::ChangeStyle {
                                    style_id: st.id.clone(),
                                },
                            ));
                        }
                        self.set_status(false, format!("Applying {} style...", st.name));
                    }
                }
            });
    }

    #[allow(clippy::too_many_arguments)]
    fn render_document_tab(
        &mut self,
        ui: &mut egui::Ui,
        dark: bool,
        accent: Color32,
        muted: Color32,
        ok_col: Color32,
        papers: &[PaperSummary],
        actions: &mut Vec<WordSidebarAction>,
    ) {
        let papers_by_id: HashMap<&str, &PaperSummary> = papers
            .iter()
            .map(|p| (p.paper_id.as_str(), p))
            .collect();

        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format!(
                    "{} paper{} cited in this document",
                    self.cited_order.len(),
                    if self.cited_order.len() == 1 { "" } else { "s" }
                ))
                .size(11.5)
                .strong(),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.small_button("Sync").clicked() {
                    actions.push(WordSidebarAction::RunDirectWordCommand(
                        WordSidebarCommand::SyncState,
                    ));
                }
                if !self.cited_order.is_empty()
                    && ui
                        .small_button("Copy Bib")
                        .on_hover_text("Copy formatted plain-text bibliography to clipboard")
                        .clicked()
                {
                    let cited_papers: Vec<PaperSummary> = self
                        .cited_order
                        .iter()
                        .filter_map(|pid| papers_by_id.get(pid.as_str()).map(|p| (*p).clone()))
                        .collect();
                    let (_html, plain_text) = format_bibliography_list(&cited_papers, &self.style_id);
                    if !plain_text.is_empty() {
                        actions.push(WordSidebarAction::CopyText(plain_text));
                        self.set_status(false, "Copied formatted bibliography to clipboard.");
                    }
                }
            });
        });
        ui.add_space(4.0);

        ScrollArea::vertical()
            .id_salt("word_sb_doc_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 5.0;
                if self.cited_order.is_empty() {
                    ui.add_space(18.0);
                    ui.vertical_centered(|ui| {
                        ui.label(
                            RichText::new("No IterLit citations in this document yet.\nSwitch to References to insert your first citation.")
                                .size(11.0)
                                .color(muted),
                        );
                    });
                } else {
                    let cited_ids = self.cited_order.clone();
                    for (idx, pid) in cited_ids.iter().enumerate() {
                        let rank = idx + 1;
                        let fill = if dark {
                            Color32::from_rgb(24, 30, 44)
                        } else {
                            Color32::from_rgb(248, 250, 252)
                        };
                        let stroke = Stroke::new(
                            1.0,
                            if dark {
                                Color32::from_rgb(45, 55, 72)
                            } else {
                                Color32::from_rgb(226, 232, 240)
                            },
                        );
                        Frame::new()
                            .fill(fill)
                            .stroke(stroke)
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::symmetric(8, 6))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                if let Some(p) = papers_by_id.get(pid.as_str()) {
                                    ui.horizontal(|ui| {
                                        Frame::new()
                                            .fill(ok_col.gamma_multiply(0.18))
                                            .corner_radius(CornerRadius::same(4))
                                            .inner_margin(Margin::symmetric(5, 1))
                                            .show(ui, |ui| {
                                                ui.label(
                                                    RichText::new(format!("#{rank}"))
                                                        .size(10.0)
                                                        .strong()
                                                        .color(ok_col),
                                                );
                                            });
                                        let yr = p
                                            .year
                                            .map(|y| y.to_string())
                                            .unwrap_or_default();
                                        ui.label(
                                            RichText::new(format!(
                                                "{} ({yr})",
                                                short_authors_display(p)
                                            ))
                                            .size(11.0)
                                            .strong(),
                                        );
                                        ui.with_layout(
                                            Layout::right_to_left(Align::Center),
                                            |ui| {
                                                if ui
                                                    .small_button("Open ↗")
                                                    .on_hover_text(
                                                        "Open this paper inside IterLit Reader",
                                                    )
                                                    .clicked()
                                                {
                                                    actions.push(
                                                        WordSidebarAction::OpenPaperInMainApp(
                                                            p.paper_id.clone(),
                                                        ),
                                                    );
                                                }
                                                if ui
                                                    .small_button("+ Cite")
                                                    .on_hover_text(
                                                        "Add to citation queue in References tab",
                                                    )
                                                    .clicked()
                                                {
                                                    if !self
                                                        .items
                                                        .iter()
                                                        .any(|it| it.paper_id == p.paper_id)
                                                    {
                                                        self.items.push(WordCitationItem {
                                                            paper_id: p.paper_id.clone(),
                                                            ..Default::default()
                                                        });
                                                    }
                                                    self.tab = SidebarTab::References;
                                                }
                                            },
                                        );
                                    });
                                    ui.label(
                                        RichText::new(truncate_chars(&p.title, 82))
                                            .size(11.0)
                                            .color(muted),
                                    );
                                } else {
                                    ui.label(
                                        RichText::new(format!("#{rank} · {pid} (missing from library)"))
                                            .size(11.0)
                                            .color(accent),
                                    );
                                }
                            });
                    }
                }
            });
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

/* ==================== Docked Geometry & Direct Word Trigger ==================== */

struct DockedGeom {
    pos: Option<Pos2>,
    size: Vec2,
}

#[cfg(target_os = "windows")]
#[derive(Debug, Clone)]
enum WordHostSnapshot {
    ActiveDocument {
        word_hwnd: isize,
        doc_title: String,
        canvas_phys_rect: [i32; 4],
        word_scale: f32,
        #[allow(dead_code)]
        fg_is_sidebar: bool,
    },
    BackstageOrStartScreen,
    NotWordForeground,
    TransientHandoff,
}

/// Extract a clean document title from Microsoft Word's window title bar
/// (e.g. `"Document2 - Word"` -> `"Document2"`, `"Thesis.docx - Saved - Word"` -> `"Thesis.docx"`).
pub(crate) fn parse_word_window_doc_title(raw: &str) -> String {
    let mut s = raw.trim();
    if s.is_empty() || s.eq_ignore_ascii_case("Word") || s.eq_ignore_ascii_case("Microsoft Word") {
        return String::new();
    }
    const SUFFIXES: &[&str] = &[
        " - Microsoft Word",
        " - Word",
        " - Saved to this PC",
        " - Saved",
        " - Unsaved",
        " - Compatibility Mode",
        " [Compatibility Mode]",
        " - Read-Only",
        " [Read-Only]",
        " - Protected View",
        " [Protected View]",
    ];
    loop {
        let mut stripped = false;
        for suf in SUFFIXES {
            if let Some(prefix) = s.strip_suffix(suf) {
                s = prefix.trim();
                stripped = true;
                break;
            }
        }
        if !stripped {
            break;
        }
    }
    if s.eq_ignore_ascii_case("Word") || s.eq_ignore_ascii_case("Microsoft Word") {
        String::new()
    } else {
        s.to_string()
    }
}

fn docked_geometry_from_canvas_rect(canvas_rect: [i32; 4], sidebar_w: f32, scale: f32) -> DockedGeom {
    let s = scale.max(0.5);
    let left = canvas_rect[0] as f32 / s;
    let top = canvas_rect[1] as f32 / s;
    let right = canvas_rect[2] as f32 / s;
    let bottom = canvas_rect[3] as f32 / s;

    let w = sidebar_w.clamp(300.0, 620.0);
    let x = (right - w).max(left + 120.0);
    let h = (bottom - top).clamp(380.0, 1600.0);
    DockedGeom {
        pos: Some(pos2(x, top)),
        size: vec2(w, h),
    }
}

fn compute_docked_geometry(sidebar_w: f32, fallback_scale: f32) -> DockedGeom {
    #[cfg(target_os = "windows")]
    if let WordHostSnapshot::ActiveDocument {
        canvas_phys_rect,
        word_scale,
        ..
    } = inspect_word_host(0)
    {
        let s = if word_scale > 0.5 {
            word_scale
        } else {
            fallback_scale
        };
        return docked_geometry_from_canvas_rect(canvas_phys_rect, sidebar_w, s);
    }
    let _ = fallback_scale;
    DockedGeom {
        pos: None,
        size: vec2(sidebar_w.clamp(300.0, 620.0), 680.0),
    }
}

/// Trigger `IterLitProject.IterLitCite.IterLit_ApplyPending` inside the user's already-running
/// Microsoft Word instance (returns immediately from a background thread; ~25ms via Windows WSH).
pub fn spawn_trigger_word_apply_pending(data_dir: &Path, refocus_word: bool) {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let vbs_path = data_dir.join("iterlit_word_trigger.vbs");
        std::thread::Builder::new()
            .name("iterlit-word-trigger".to_string())
            .spawn(move || {
                const VBS: &str = "On Error Resume Next\r\n\
Set w = GetObject(, \"Word.Application\")\r\n\
If Not w Is Nothing Then\r\n\
  w.Run \"IterLitProject.IterLitCite.IterLit_ApplyPending\"\r\n\
  If Err.Number = 0 Then WScript.Quit 0\r\n\
End If\r\n\
WScript.Quit 1\r\n";
                let _ = std::fs::write(&vbs_path, VBS);

                let ok = std::process::Command::new("cscript.exe")
                    .args(["//nologo", "//B"])
                    .arg(&vbs_path)
                    .creation_flags(CREATE_NO_WINDOW)
                    .status()
                    .map(|s| s.success())
                    .unwrap_or(false);

                if !ok {
                    let _ = std::process::Command::new("powershell.exe")
                        .args([
                            "-NoProfile",
                            "-WindowStyle",
                            "Hidden",
                            "-Command",
                            "try { [Runtime.InteropServices.Marshal]::GetActiveObject('Word.Application').Run('IterLitProject.IterLitCite.IterLit_ApplyPending') } catch {}",
                        ])
                        .creation_flags(CREATE_NO_WINDOW)
                        .status();
                }

                // Hand keyboard focus cleanly back to Word after insert/edit/bib/style actions
                if refocus_word {
                    focus_word_window_native(0);
                }
            })
            .ok();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = (data_dir, refocus_word);
        std::thread::Builder::new()
            .name("iterlit-word-trigger".to_string())
            .spawn(move || {
                let _ = std::process::Command::new("osascript")
                    .args([
                        "-e",
                        "tell application \"Microsoft Word\" to run VB macro macro name \"IterLitProject.IterLitCite.IterLit_ApplyPending\"",
                    ])
                    .status();
            })
            .ok();
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let _ = (data_dir, refocus_word);
    }
}

fn is_sidebar_currently_visible(last_rendered_at: Option<Instant>) -> bool {
    #[cfg(target_os = "windows")]
    {
        if let Some(vis) = win32_word::is_sidebar_window_visible() {
            return vis;
        }
    }
    last_rendered_at.is_some_and(|t| t.elapsed() < Duration::from_secs(2))
}

#[cfg(target_os = "windows")]
fn inspect_word_host(preferred_word_hwnd: isize) -> WordHostSnapshot {
    win32_word::inspect_word_host(preferred_word_hwnd)
}

#[cfg(target_os = "windows")]
fn apply_native_show_and_dock(
    canvas_phys_rect: [i32; 4],
    word_scale: f32,
    sidebar_w_logical: f32,
    no_activate: bool,
    reposition: bool,
) -> bool {
    win32_word::apply_native_show_and_dock(
        canvas_phys_rect,
        word_scale,
        sidebar_w_logical,
        no_activate,
        reposition,
    )
}

#[cfg(target_os = "windows")]
fn hide_native_sidebar() {
    win32_word::hide_native_sidebar();
}

#[cfg(target_os = "windows")]
fn set_native_keyboard_focus_mode(typing_in_sidebar: bool, preferred_word_hwnd: isize) -> bool {
    win32_word::set_native_keyboard_focus_mode(typing_in_sidebar, preferred_word_hwnd)
}

#[cfg(target_os = "windows")]
fn is_word_foreground_now() -> bool {
    win32_word::is_word_foreground_now()
}

#[cfg(target_os = "windows")]
fn focus_word_window_native(preferred_word_hwnd: isize) {
    win32_word::focus_word_window(preferred_word_hwnd);
}

#[cfg(target_os = "windows")]
mod win32_word {
    use super::{WordHostSnapshot, parse_word_window_doc_title};
    use std::ffi::c_void;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    const DWMWA_EXTENDED_FRAME_BOUNDS: u32 = 9;
    const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
    const DWMWCP_DONOTROUND: u32 = 1;
    const GWL_STYLE: i32 = -16;
    const GWL_EXSTYLE: i32 = -20;
    const WS_CAPTION: u32 = 0x00C0_0000;
    const WS_THICKFRAME: u32 = 0x0004_0000;
    const WS_SYSMENU: u32 = 0x0008_0000;
    const WS_MINIMIZEBOX: u32 = 0x0002_0000;
    const WS_MAXIMIZEBOX: u32 = 0x0001_0000;
    const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
    const WS_EX_APPWINDOW: u32 = 0x0004_0000;
    const WS_EX_NOACTIVATE: u32 = 0x0800_0000;
    const HWND_TOPMOST: isize = -1;
    const HWND_NOTOPMOST: isize = -2;
    const SWP_NOSIZE: u32 = 0x0001;
    const SWP_NOMOVE: u32 = 0x0002;
    const SWP_NOZORDER: u32 = 0x0004;
    const SWP_NOACTIVATE: u32 = 0x0010;
    const SWP_FRAMECHANGED: u32 = 0x0020;
    const SW_HIDE: i32 = 0;
    const SW_SHOWNOACTIVATE: i32 = 4;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn EnumWindows(cb: unsafe extern "system" fn(isize, isize) -> i32, lparam: isize) -> i32;
        fn EnumChildWindows(
            parent: isize,
            cb: unsafe extern "system" fn(isize, isize) -> i32,
            lparam: isize,
        ) -> i32;
        fn IsWindow(hwnd: isize) -> i32;
        fn IsWindowVisible(hwnd: isize) -> i32;
        fn IsIconic(hwnd: isize) -> i32;
        fn GetParent(hwnd: isize) -> isize;
        fn GetClassNameW(hwnd: isize, buf: *mut u16, max_count: i32) -> i32;
        fn GetWindowTextW(hwnd: isize, buf: *mut u16, max_count: i32) -> i32;
        fn GetWindowRect(hwnd: isize, rect: *mut Rect) -> i32;
        fn GetWindowLongW(hwnd: isize, index: i32) -> i32;
        fn SetWindowLongW(hwnd: isize, index: i32, new_long: i32) -> i32;
        fn GetDpiForWindow(hwnd: isize) -> u32;
        fn GetForegroundWindow() -> isize;
        fn GetWindowThreadProcessId(hwnd: isize, pid: *mut u32) -> u32;
        fn SetForegroundWindow(hwnd: isize) -> i32;
        fn ShowWindow(hwnd: isize, cmd_show: i32) -> i32;
        fn SetWindowPos(
            hwnd: isize,
            insert_after: isize,
            x: i32,
            y: i32,
            cx: i32,
            cy: i32,
            flags: u32,
        ) -> i32;
    }

    #[link(name = "dwmapi")]
    unsafe extern "system" {
        fn DwmGetWindowAttribute(
            hwnd: isize,
            attr: u32,
            pv_attr: *mut c_void,
            cb_attr: u32,
        ) -> i32;
        fn DwmSetWindowAttribute(
            hwnd: isize,
            attr: u32,
            pv_attr: *const c_void,
            cb_attr: u32,
        ) -> i32;
    }

    fn class_name(hwnd: isize) -> String {
        let mut buf = [0u16; 64];
        let len = unsafe { GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
        if len <= 0 {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..len as usize])
    }

    fn window_title(hwnd: isize) -> String {
        let mut buf = [0u16; 256];
        let len = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
        if len <= 0 {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..len as usize])
    }

    fn window_pid(hwnd: isize) -> u32 {
        let mut pid: u32 = 0;
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        pid
    }

    fn is_valid_visible_word_hwnd(hwnd: isize) -> bool {
        hwnd != 0
            && unsafe { IsWindow(hwnd) } != 0
            && unsafe { IsWindowVisible(hwnd) } != 0
            && unsafe { IsIconic(hwnd) } == 0
            && class_name(hwnd) == "OpusApp"
    }

    fn is_ancestor_chain_visible(mut hwnd: isize, stop_at: isize) -> bool {
        let mut depth = 0;
        while hwnd != 0 && depth < 12 {
            if unsafe { IsWindowVisible(hwnd) } == 0 {
                return false;
            }
            if hwnd == stop_at {
                return true;
            }
            hwnd = unsafe { GetParent(hwnd) };
            depth += 1;
        }
        true
    }

    fn visible_rect(hwnd: isize) -> Option<[i32; 4]> {
        let mut rect = Rect::default();
        let hr = unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                (&mut rect as *mut Rect).cast::<c_void>(),
                std::mem::size_of::<Rect>() as u32,
            )
        };
        if hr != 0 && unsafe { GetWindowRect(hwnd, &mut rect) } == 0 {
            return None;
        }
        if rect.right <= rect.left || rect.bottom <= rect.top {
            return None;
        }
        Some([rect.left, rect.top, rect.right, rect.bottom])
    }

    struct CanvasSearch {
        word_hwnd: isize,
        word_w: i32,
        word_h: i32,
        best_rect: Option<[i32; 4]>,
        best_area: i64,
        has_backstage: bool,
    }

    unsafe extern "system" fn enum_canvas_proc(hwnd: isize, lparam: isize) -> i32 {
        if unsafe { IsWindowVisible(hwnd) } == 0 {
            return 1;
        }
        let st = unsafe { &mut *(lparam as *mut CanvasSearch) };
        let cls = class_name(hwnd);

        // Detect Microsoft Word File / Backstage / Home / Start Screen overlays!
        // When Backstage is open, Office hosts it inside `FullpageUIHost` or a full-window
        // `NetUIHWND` (>60% of both Word width and height). Hide the sidebar immediately.
        if cls == "FullpageUIHost" || cls == "NetUIHWND" {
            let mut r = Rect::default();
            if unsafe { GetWindowRect(hwnd, &mut r) } != 0 {
                let w = r.right - r.left;
                let h = r.bottom - r.top;
                if cls == "FullpageUIHost" && w > 240 && h > 240 {
                    st.has_backstage = true;
                    return 0;
                }
                if cls == "NetUIHWND"
                    && st.word_w > 0
                    && st.word_h > 0
                    && w * 10 >= st.word_w * 6
                    && h * 10 >= st.word_h * 6
                {
                    st.has_backstage = true;
                    return 0;
                }
            }
        }

        // `_WwG` is Microsoft Word's document viewport canvas (sits strictly below the
        // Ribbon/bars and strictly above the status bar at any Ribbon density or DPI).
        if cls == "_WwG" && is_ancestor_chain_visible(hwnd, st.word_hwnd) {
            let mut r = Rect::default();
            if unsafe { GetWindowRect(hwnd, &mut r) } != 0 {
                let w = i64::from(r.right - r.left).max(0);
                let h = i64::from(r.bottom - r.top).max(0);
                let area = w.saturating_mul(h);
                if w > 120 && h > 120 && area > st.best_area {
                    st.best_area = area;
                    st.best_rect = Some([r.left, r.top, r.right, r.bottom]);
                }
            }
        }
        1
    }

    fn find_active_word_canvas_rect(word_hwnd: isize) -> Option<[i32; 4]> {
        let word_outer = visible_rect(word_hwnd)?;
        let word_w = word_outer[2] - word_outer[0];
        let word_h = word_outer[3] - word_outer[1];
        let mut search = CanvasSearch {
            word_hwnd,
            word_w,
            word_h,
            best_rect: None,
            best_area: 0,
            has_backstage: false,
        };
        let ptr = &mut search as *mut CanvasSearch as isize;
        let _ = unsafe { EnumChildWindows(word_hwnd, enum_canvas_proc, ptr) };
        if search.has_backstage {
            return None;
        }
        // Strictly require a real visible `_WwG` document canvas (never show on Start Screen!)
        let wwg = search.best_rect?;
        let left = word_outer[0].min(wwg[0]);
        let right = word_outer[2].max(wwg[2]);
        Some([left, wwg[1], right, wwg[3]])
    }

    unsafe extern "system" fn enum_word_proc(hwnd: isize, lparam: isize) -> i32 {
        if is_valid_visible_word_hwnd(hwnd) {
            let slot = unsafe { &mut *(lparam as *mut isize) };
            if *slot == 0 {
                *slot = hwnd;
                return 0;
            }
        }
        1
    }

    struct SidebarSearch {
        visible_match: isize,
        hidden_match: isize,
    }

    unsafe extern "system" fn enum_sidebar_proc(hwnd: isize, lparam: isize) -> i32 {
        if window_pid(hwnd) == std::process::id() && window_title(hwnd) == "IterLit Cite" {
            let st = unsafe { &mut *(lparam as *mut SidebarSearch) };
            if unsafe { IsWindowVisible(hwnd) } != 0 {
                st.visible_match = hwnd;
                return 0;
            } else if st.hidden_match == 0 {
                st.hidden_match = hwnd;
            }
        }
        1
    }

    fn find_any_word_hwnd(preferred: isize) -> isize {
        if is_valid_visible_word_hwnd(preferred) {
            return preferred;
        }
        let mut found: isize = 0;
        let ptr = &mut found as *mut isize as isize;
        let _ = unsafe { EnumWindows(enum_word_proc, ptr) };
        found
    }

    fn find_sidebar_hwnd() -> isize {
        let mut search = SidebarSearch {
            visible_match: 0,
            hidden_match: 0,
        };
        let ptr = &mut search as *mut SidebarSearch as isize;
        let _ = unsafe { EnumWindows(enum_sidebar_proc, ptr) };
        if search.visible_match != 0 {
            search.visible_match
        } else {
            search.hidden_match
        }
    }

    pub(super) fn is_sidebar_window_visible() -> Option<bool> {
        let sb_hwnd = find_sidebar_hwnd();
        if sb_hwnd == 0 {
            return None;
        }
        Some(unsafe { IsWindowVisible(sb_hwnd) } != 0)
    }

    fn is_word_modal_dialog_class(cls: &str) -> bool {
        matches!(cls, "#32770" | "bosa_sdm_msword" | "NUIDialog" | "MsoSplash")
    }

    pub(super) fn is_word_foreground_now() -> bool {
        let fg = unsafe { GetForegroundWindow() };
        fg != 0 && class_name(fg) == "OpusApp"
    }

    pub(super) fn inspect_word_host(preferred_word_hwnd: isize) -> WordHostSnapshot {
        let fg = unsafe { GetForegroundWindow() };
        if fg == 0 {
            return WordHostSnapshot::TransientHandoff;
        }

        let sb_hwnd = find_sidebar_hwnd();
        let fg_cls = class_name(fg);
        let mut fg_is_sidebar = false;

        let word_hwnd = if fg_cls == "OpusApp" && is_valid_visible_word_hwnd(fg) {
            fg
        } else if sb_hwnd != 0 && fg == sb_hwnd {
            fg_is_sidebar = true;
            find_any_word_hwnd(preferred_word_hwnd)
        } else {
            // Check whether `fg` is an in-process Word Ribbon/tooltip/dropdown (same PID as Word,
            // excluding modal dialogs like Save As / Options where the sidebar should hide).
            let candidate = find_any_word_hwnd(preferred_word_hwnd);
            if candidate != 0
                && window_pid(fg) == window_pid(candidate)
                && !is_word_modal_dialog_class(&fg_cls)
            {
                candidate
            } else {
                return WordHostSnapshot::NotWordForeground;
            }
        };

        if word_hwnd == 0 {
            return WordHostSnapshot::NotWordForeground;
        }

        let Some(canvas_phys_rect) = find_active_word_canvas_rect(word_hwnd) else {
            return WordHostSnapshot::BackstageOrStartScreen;
        };

        let dpi = unsafe { GetDpiForWindow(word_hwnd) };
        let word_scale = if dpi >= 48 { dpi as f32 / 96.0 } else { 1.0 };
        let doc_title = parse_word_window_doc_title(&window_title(word_hwnd));

        WordHostSnapshot::ActiveDocument {
            word_hwnd,
            doc_title,
            canvas_phys_rect,
            word_scale,
            fg_is_sidebar,
        }
    }

    fn enforce_pane_styles(sb_hwnd: isize, no_activate: bool) -> u32 {
        // Disable Windows 11 rounded corners so the sidebar sits razor-flush against Word
        let corner_pref = DWMWCP_DONOTROUND;
        let _ = unsafe {
            DwmSetWindowAttribute(
                sb_hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                (&corner_pref as *const u32).cast::<c_void>(),
                std::mem::size_of::<u32>() as u32,
            )
        };

        let mut frame_flag = 0;

        // Strip any native title bar / thick resize frame bits so the sidebar is strictly borderless
        let style = unsafe { GetWindowLongW(sb_hwnd, GWL_STYLE) } as u32;
        let unwanted = WS_CAPTION | WS_THICKFRAME | WS_SYSMENU | WS_MINIMIZEBOX | WS_MAXIMIZEBOX;
        if (style & unwanted) != 0 {
            let clean = (style & !unwanted) as i32;
            unsafe { SetWindowLongW(sb_hwnd, GWL_STYLE, clean) };
            frame_flag = SWP_FRAMECHANGED;
        }

        // Enforce WS_EX_TOOLWINDOW (never appears in Alt+Tab / taskbar) and conditional
        // WS_EX_NOACTIVATE (clicking buttons never deactivates Word / turns Mica black!)
        let ex_style = unsafe { GetWindowLongW(sb_hwnd, GWL_EXSTYLE) } as u32;
        let mut desired_ex = (ex_style | WS_EX_TOOLWINDOW) & !WS_EX_APPWINDOW;
        if no_activate {
            desired_ex |= WS_EX_NOACTIVATE;
        } else {
            desired_ex &= !WS_EX_NOACTIVATE;
        }
        if desired_ex != ex_style {
            unsafe { SetWindowLongW(sb_hwnd, GWL_EXSTYLE, desired_ex as i32) };
            frame_flag = SWP_FRAMECHANGED;
        }

        frame_flag
    }

    pub(super) fn apply_native_show_and_dock(
        canvas_phys_rect: [i32; 4],
        word_scale: f32,
        sidebar_w_logical: f32,
        no_activate: bool,
        reposition: bool,
    ) -> bool {
        let sb_hwnd = find_sidebar_hwnd();
        if sb_hwnd == 0 {
            return false;
        }
        let frame_flag = enforce_pane_styles(sb_hwnd, no_activate);
        if unsafe { IsWindowVisible(sb_hwnd) } == 0 {
            unsafe { ShowWindow(sb_hwnd, SW_SHOWNOACTIVATE) };
        }
        if reposition {
            let w_phys =
                (sidebar_w_logical.clamp(300.0, 620.0) * word_scale.max(0.5)).round() as i32;
            let left = canvas_phys_rect[0];
            let top = canvas_phys_rect[1];
            let right = canvas_phys_rect[2];
            let bottom = canvas_phys_rect[3];
            let x = (right - w_phys).max(left + 120);
            let h = (bottom - top).max(320);
            unsafe {
                SetWindowPos(
                    sb_hwnd,
                    HWND_TOPMOST,
                    x,
                    top,
                    w_phys,
                    h,
                    SWP_NOACTIVATE | frame_flag,
                ) != 0
            }
        } else {
            unsafe {
                SetWindowPos(
                    sb_hwnd,
                    HWND_TOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | frame_flag,
                ) != 0
            }
        }
    }

    pub(super) fn hide_native_sidebar() {
        let sb_hwnd = find_sidebar_hwnd();
        if sb_hwnd == 0 {
            return;
        }
        unsafe {
            let _ = SetWindowPos(
                sb_hwnd,
                HWND_NOTOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
            let _ = ShowWindow(sb_hwnd, SW_HIDE);
        }
    }

    pub(super) fn set_native_keyboard_focus_mode(
        typing_in_sidebar: bool,
        preferred_word_hwnd: isize,
    ) -> bool {
        let sb_hwnd = find_sidebar_hwnd();
        if sb_hwnd == 0 {
            return false;
        }
        let frame_flag = enforce_pane_styles(sb_hwnd, !typing_in_sidebar);
        if frame_flag != 0 {
            unsafe {
                let _ = SetWindowPos(
                    sb_hwnd,
                    0,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | frame_flag,
                );
            }
        }
        if typing_in_sidebar {
            unsafe {
                let _ = SetForegroundWindow(sb_hwnd);
            }
        } else {
            focus_word_window(preferred_word_hwnd);
        }
        true
    }

    pub(super) fn focus_word_window(preferred_word_hwnd: isize) {
        let hwnd = find_any_word_hwnd(preferred_word_hwnd);
        if hwnd != 0 {
            let _ = unsafe { SetForegroundWindow(hwnd) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn docked_geometry_snaps_pixel_exact_to_word_canvas_right_edge() {
        let geom = docked_geometry_from_canvas_rect([0, 148, 1920, 1054], 372.0, 1.0);
        let pos = geom.pos.expect("position");
        assert!((pos.x - (1920.0 - 372.0)).abs() < 0.5);
        assert!((pos.y - 148.0).abs() < 0.5);
        assert!((geom.size.x - 372.0).abs() < 0.5);
        assert!((geom.size.y - (1054.0 - 148.0)).abs() < 0.5);
    }

    #[test]
    fn parse_word_window_doc_title_strips_word_chrome_suffixes() {
        assert_eq!(parse_word_window_doc_title("Document2 - Word"), "Document2");
        assert_eq!(
            parse_word_window_doc_title("Thesis_v3.docx - Saved - Word"),
            "Thesis_v3.docx"
        );
        assert_eq!(
            parse_word_window_doc_title("Paper.docx - Compatibility Mode - Word"),
            "Paper.docx"
        );
        assert_eq!(
            parse_word_window_doc_title("Draft.docx [Read-Only] - Microsoft Word"),
            "Draft.docx"
        );
        assert_eq!(parse_word_window_doc_title("Word"), "");
    }

    #[test]
    fn hidden_sidebar_reopens_instead_of_closing_on_toggle() {
        let mut sb = WordSidebarState::new();
        let snap = WordDocSnapshot {
            doc_name: "Document1".to_string(),
            style_id: "nature".to_string(),
            ..Default::default()
        };
        sb.handle_toggle(snap.clone());
        assert!(sb.open);
        // Simulate sidebar auto-hidden while user was on Backstage or in Chrome
        sb.native_hidden = true;
        sb.last_rendered_at = Some(Instant::now());
        // Clicking IterLit Sidebar on the Ribbon must reopen/show, NOT close!
        sb.handle_toggle(snap);
        assert!(sb.open);
        assert!(!sb.native_hidden);
    }

    #[test]
    fn sidebar_reopen_mints_fresh_viewport_id_after_close() {
        let mut sb = WordSidebarState::new();
        let snap = WordDocSnapshot {
            doc_name: "paper.docx".to_string(),
            style_id: "nature".to_string(),
            ..Default::default()
        };

        // 1st open
        sb.handle_toggle(snap.clone());
        assert!(sb.open);
        let id1 = sb.current_viewport_id();

        // Simulate close -> mints fresh generation
        sb.close_cleanly();
        assert!(!sb.open);

        // 2nd open -> must produce a distinct ViewportId so eframe creates a fresh OS window
        sb.handle_toggle(snap);
        assert!(sb.open);
        let id2 = sb.current_viewport_id();
        assert_ne!(id1, id2);
    }

    #[test]
    fn word_sidebar_renders_all_three_tabs_headless() {
        let papers = vec![PaperSummary {
            paper_id: "p_qiu".to_string(),
            title: "A single-cell time-lapse of mouse prenatal development".to_string(),
            authors: "Chengxiang Qiu; Jay Shendure".to_string(),
            journal: "Nature".to_string(),
            year: Some(2024),
            ..Default::default()
        }];

        let mut sb = WordSidebarState::new();
        sb.handle_toggle(WordDocSnapshot {
            doc_name: "manuscript.docx".to_string(),
            style_id: "nature".to_string(),
            cited_paper_ids: vec!["p_qiu".to_string()],
            has_bib: true,
            ..Default::default()
        });
        assert!(sb.open);

        let ctx = Context::default();
        theme::apply_theme(&ctx, false);
        let mut raw = egui::RawInput::default();
        raw.screen_rect = Some(egui::Rect::from_min_size(
            Pos2::ZERO,
            vec2(1200.0, 800.0),
        ));

        for tab in [SidebarTab::References, SidebarTab::StyleBib, SidebarTab::Document] {
            sb.tab = tab;
            let mut out = ctx.run_ui(raw.clone(), |ui| {
                let _ = sb.show(ui.ctx(), false, &papers, &[]);
            });
            out.textures_delta.clear();
            assert!(!out.shapes.is_empty());
        }
    }
}
