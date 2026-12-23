use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;

use chrono::{Datelike, NaiveDate, NaiveDateTime, Timelike};
use egui::{
    Align, Align2, Color32, ComboBox, CornerRadius, CursorIcon, FontId, Frame, Id, Key, Layout,
    Margin, Modifiers, Rect, Response, RichText, ScrollArea, Sense, Stroke, StrokeKind, TextEdit,
    TextFormat, Ui, Vec2, pos2, text::LayoutJob, vec2,
};
use egui_extras::{Column, TableBuilder};
use lit_core::citation_styles::{
    format_bibliography_entry, format_bibliography_list, format_intext_citation_list,
    get_style_info,
};
use lit_core::models::{
    CollectionItem, MetadataUpdate, PaperSummary, SmartCollectionItem, SmartCollectionRules,
};

use crate::icons::{self, Icon};
use crate::theme::{self, LitPalette};

const COLLECTION_PALETTE: &[&str] = &[
    "#4f46e5", "#0d9488", "#059669", "#d97706", "#dc2626", "#7c3aed", "#2563eb",
];

const SURNAME_PARTICLES: &[&str] = &[
    "van", "von", "de", "del", "della", "der", "den", "ter", "ten", "la", "le", "du", "di", "da",
    "dos", "das", "st", "st.", "saint", "mc", "mac",
];

const NAME_SUFFIXES: &[&str] = &["jr", "jr.", "sr", "sr.", "ii", "iii", "iv", "v"];

const MONTHS_SHORT: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// Active left-sidebar filter in the Library view.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum LibraryFilter {
    #[default]
    All,
    Unread,
    Starred,
    NoPdf,
    HasNotes,
    RetractedOrUpdates,
    Collection(String),
    SmartCollection(String),
    Tag(String),
}

/// Sort ordering for the main paper table (when not overridden by FTS5 relevance).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LibrarySort {
    #[default]
    AddedDesc,
    AddedAsc,
    YearDesc,
    YearAsc,
    TitleAsc,
    TitleDesc,
    AuthorAsc,
    AuthorDesc,
    JournalAsc,
    JournalDesc,
    CitationsDesc,
}

impl LibrarySort {
    pub fn label(self) -> &'static str {
        match self {
            Self::AddedDesc => "Added (Newest)",
            Self::AddedAsc => "Added (Oldest)",
            Self::YearDesc => "Year (Newest)",
            Self::YearAsc => "Year (Oldest)",
            Self::TitleAsc => "Title (A-Z)",
            Self::TitleDesc => "Title (Z-A)",
            Self::AuthorAsc => "Authors (A-Z)",
            Self::AuthorDesc => "Authors (Z-A)",
            Self::JournalAsc => "Journal (A-Z)",
            Self::JournalDesc => "Journal (Z-A)",
            Self::CitationsDesc => "Citations (Highest)",
        }
    }

    pub const ALL: [Self; 11] = [
        Self::AddedDesc,
        Self::AddedAsc,
        Self::YearDesc,
        Self::YearAsc,
        Self::TitleAsc,
        Self::TitleDesc,
        Self::AuthorAsc,
        Self::AuthorDesc,
        Self::JournalAsc,
        Self::JournalDesc,
        Self::CitationsDesc,
    ];
}

/// Actions emitted by [`LibraryViewState::show`] for the host application to execute.
#[derive(Debug, Clone)]
pub enum LibraryAction {
    OpenPaper(String),
    OpenPaperInSplit(String),
    OpenCitationGraph(Option<String>),
    ImportPdfFiles(Vec<PathBuf>),
    AttachPdfToPaper(String, PathBuf),
    /// Emitted immediately as the user edits the search box so `app.rs` can trigger FTS5 search.
    SearchQueryChanged(String),
    ToggleRead(String, bool),
    ToggleStar(String, bool),
    /// `(paper_id, delete_reference_and_files)`.
    /// `true` deletes the reference and its PDFs; `false` removes only the main PDF file.
    DeletePaper(String, bool),
    VerifyMetadata(String),
    UpdateMetadata(String, MetadataUpdate),
    DownloadOa(String),
    RenameCleanPdf(String),
    CheckAlerts(Option<Vec<String>>),
    DismissPublishedAlert(String),
    UpgradePreprintToPublished(String),
    SetTags(String, Vec<String>),
    SetCollections(String, Vec<String>),
    CreateCollection(String, String),
    DeleteCollection(String),
    OpenSmartCollectionModal(Option<SmartCollectionItem>),
    DeleteSmartCollection(String),
    BulkAction {
        paper_ids: Vec<String>,
        action: String,
        value: Option<String>,
    },
    /// Ordered, deduplicated publisher/DOI/PMID/arXiv/Scholar URLs ready for `open_urls_staggered`.
    BulkOpenWebpages(Vec<String>),
    OpenDuplicatesModal,
    OpenImportModal,
    OpenSettingsModal,
    ScanWatchedFolder,
    ExportBibtex(Vec<String>),
    ExportRis(Vec<String>),
    ExportAnnotatedPdf(String),
    /// Emitted when text (e.g. BibTeX/RIS) is copied to the clipboard.
    CopyText(String),
}

/// Read-only snapshot of library data passed into [`LibraryViewState::show`].
pub struct LibraryViewContext<'a> {
    pub papers: &'a [PaperSummary],
    pub collections: &'a [CollectionItem],
    pub smart_collections: &'a [SmartCollectionItem],
    /// Ranked FTS5 search hits from `app.rs` when a search query is active.
    pub search_results: Option<&'a [PaperSummary]>,
    pub active_paper_id: Option<&'a str>,
    pub open_tab_ids: &'a [String],
    pub watched_folder_enabled: bool,
    pub busy_label: Option<&'a str>,
    pub duplicate_group_count: usize,
    pub default_citation_style: &'a str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum InspectorTab {
    #[default]
    Details,
    Files,
}

#[derive(Debug, Clone, Default)]
struct MetadataDraft {
    paper_id: String,
    source_fingerprint: String,
    title: String,
    authors_text: String,
    journal: String,
    year: String,
    volume: String,
    issue: String,
    pages: String,
    doi: String,
    pmid: String,
    pmcid: String,
    arxiv_id: String,
    publisher: String,
    url: String,
    abstract_text: String,
    dirty: bool,
}

impl MetadataDraft {
    fn from_paper(p: &PaperSummary) -> Self {
        let authors_text = if !p.authors_list.is_empty() {
            p.authors_list.join("; ")
        } else {
            p.authors.clone()
        };
        Self {
            paper_id: p.paper_id.clone(),
            source_fingerprint: Self::fingerprint(p),
            title: p.title.clone(),
            authors_text,
            journal: p.journal.clone(),
            year: p.year.map(|y| y.to_string()).unwrap_or_default(),
            volume: p.volume.clone(),
            issue: p.issue.clone(),
            pages: p.pages.clone(),
            doi: p.doi.clone().unwrap_or_default(),
            pmid: p.pmid.clone().unwrap_or_default(),
            pmcid: p.pmcid.clone().unwrap_or_default(),
            arxiv_id: p.arxiv_id.clone().unwrap_or_default(),
            publisher: p.publisher.clone(),
            url: p.url.clone(),
            abstract_text: p.abstract_text.clone(),
            dirty: false,
        }
    }

    fn fingerprint(p: &PaperSummary) -> String {
        format!(
            "{}|{}|{}|{}|{:?}|{}|{}|{}|{:?}|{:?}|{:?}|{:?}|{}|{}",
            p.title,
            p.authors,
            p.authors_list.join(";"),
            p.journal,
            p.year,
            p.volume,
            p.issue,
            p.pages,
            p.doi,
            p.pmid,
            p.pmcid,
            p.arxiv_id,
            p.metadata_status,
            p.abstract_text.len()
        )
    }

    fn to_update(&self, fallback_filename: &str) -> MetadataUpdate {
        let authors_list: Vec<String> = self
            .authors_text
            .split([';', '\n'])
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let authors_joined = authors_list.join(", ");
        let year = self.year.trim().parse::<i32>().ok();
        let title = {
            let trimmed = self.title.trim();
            if trimmed.is_empty() {
                fallback_filename.to_string()
            } else {
                trimmed.to_string()
            }
        };
        let opt = |s: &str| {
            let t = s.trim();
            if t.is_empty() {
                None
            } else {
                Some(t.to_string())
            }
        };
        MetadataUpdate {
            title: Some(title),
            authors: Some(authors_joined),
            authors_list: Some(authors_list),
            journal: Some(self.journal.trim().to_string()),
            year,
            volume: Some(self.volume.trim().to_string()),
            issue: Some(self.issue.trim().to_string()),
            pages: Some(self.pages.trim().to_string()),
            doi: opt(&self.doi),
            pmid: opt(&self.pmid),
            pmcid: opt(&self.pmcid),
            arxiv_id: opt(&self.arxiv_id),
            abstract_text: Some(self.abstract_text.trim().to_string()),
            publisher: Some(self.publisher.trim().to_string()),
            url: Some(self.url.trim().to_string()),
            citation_count: None,
            metadata_status: Some("manual".to_string()),
            metadata_source: Some("manual".to_string()),
        }
    }
}

/// Persistent UI state for the Library browser, search, bulk actions, and detail inspector.
pub struct LibraryViewState {
    pub filter: LibraryFilter,
    pub sort: LibrarySort,
    pub search_query: String,
    pub override_relevance_sort: bool,
    pub selected_paper_id: Option<String>,
    pub selected_ids: BTreeSet<String>,
    pub selection_anchor_id: Option<String>,
    pub inspector_open: bool,
    pub status_banner: Option<String>,

    last_emitted_search: String,
    inspector_tab: InspectorTab,
    adding_collection: bool,
    new_collection_name: String,
    new_collection_color_idx: usize,
    bulk_tag_input: String,
    bulk_confirm_delete: bool,
    bulk_confirm_open_web: bool,
    draft: Option<MetadataDraft>,
    tag_input: String,
    confirm_delete_paper_id: Option<String>,
    confirm_delete_main_pdf_id: Option<String>,
    copied_label_until: Option<(String, f64)>,
    hovered_table_row: Option<usize>,
    scroll_to_selected: bool,
    verify_all_queue: Vec<String>,
    verify_all_total: usize,
}

impl Default for LibraryViewState {
    fn default() -> Self {
        Self::new()
    }
}

impl LibraryViewState {
    pub fn new() -> Self {
        Self {
            filter: LibraryFilter::All,
            sort: LibrarySort::AddedDesc,
            search_query: String::new(),
            override_relevance_sort: false,
            selected_paper_id: None,
            selected_ids: BTreeSet::new(),
            selection_anchor_id: None,
            inspector_open: true,
            status_banner: None,
            last_emitted_search: String::new(),
            inspector_tab: InspectorTab::Details,
            adding_collection: false,
            new_collection_name: String::new(),
            new_collection_color_idx: 0,
            bulk_tag_input: String::new(),
            bulk_confirm_delete: false,
            bulk_confirm_open_web: false,
            draft: None,
            tag_input: String::new(),
            confirm_delete_paper_id: None,
            confirm_delete_main_pdf_id: None,
            copied_label_until: None,
            hovered_table_row: None,
            scroll_to_selected: false,
            verify_all_queue: Vec::new(),
            verify_all_total: 0,
        }
    }

    /// Focuses a specific paper in the library, resetting active filters so it is visible.
    pub fn focus_paper(&mut self, paper_id: impl Into<String>) {
        let pid = paper_id.into();
        self.filter = LibraryFilter::All;
        self.search_query.clear();
        self.selected_paper_id = Some(pid.clone());
        self.selection_anchor_id = Some(pid);
        self.inspector_open = true;
        self.inspector_tab = InspectorTab::Details;
        self.scroll_to_selected = true;
    }

    /// Clears the current bulk selection.
    pub fn clear_selection(&mut self) {
        self.selected_ids.clear();
        self.selection_anchor_id = None;
        self.bulk_confirm_delete = false;
        self.bulk_confirm_open_web = false;
    }

    /// Selects all currently visible rows in bulk selection (e.g. `Ctrl+A` / `Cmd+A`).
    pub fn select_all_visible(&mut self, visible_order: &[String]) {
        self.bulk_confirm_delete = false;
        self.bulk_confirm_open_web = false;
        self.selected_ids.clear();
        for id in visible_order {
            self.selected_ids.insert(id.clone());
        }
        if self.selection_anchor_id.is_none()
            && let Some(first) = visible_order.first()
        {
            self.selection_anchor_id = Some(first.clone());
        }
    }

    /// Updates single-row focus (`selected_paper_id`), multi-select (`selected_ids`), and range
    /// anchor (`selection_anchor_id`) for a row or checkbox click using desktop OS semantics.
    pub fn handle_row_selection(
        &mut self,
        clicked_id: &str,
        visible_order: &[String],
        shift: bool,
        ctrl_or_cmd: bool,
        is_checkbox: bool,
    ) {
        self.bulk_confirm_delete = false;
        self.bulk_confirm_open_web = false;

        if shift {
            let anchor_idx = self
                .selection_anchor_id
                .as_deref()
                .and_then(|aid| visible_order.iter().position(|id| id == aid))
                .or_else(|| {
                    self.selected_paper_id
                        .as_deref()
                        .and_then(|sid| visible_order.iter().position(|id| id == sid))
                });
            let clicked_idx = visible_order.iter().position(|id| id == clicked_id);

            match (anchor_idx, clicked_idx) {
                (Some(a), Some(b)) => {
                    let lo = a.min(b);
                    let hi = a.max(b);
                    if !ctrl_or_cmd && !is_checkbox {
                        self.selected_ids.clear();
                    }
                    for id in &visible_order[lo..=hi] {
                        self.selected_ids.insert(id.clone());
                    }
                    // Keep anchor fixed so repeated Shift+Clicks cleanly expand or shrink the range
                    self.selection_anchor_id = Some(visible_order[a].clone());
                }
                _ => {
                    if !ctrl_or_cmd && !is_checkbox {
                        self.selected_ids.clear();
                    }
                    self.selected_ids.insert(clicked_id.to_string());
                    self.selection_anchor_id = Some(clicked_id.to_string());
                }
            }
            self.selected_paper_id = Some(clicked_id.to_string());
        } else if ctrl_or_cmd || is_checkbox {
            if !is_checkbox
                && self.selected_ids.is_empty()
                && let Some(prev) = self.selected_paper_id.as_deref()
                && prev != clicked_id
                && visible_order.iter().any(|id| id == prev)
            {
                let prev_owned = prev.to_string();
                self.selected_ids.insert(prev_owned);
            }
            if !self.selected_ids.remove(clicked_id) {
                self.selected_ids.insert(clicked_id.to_string());
            }
            self.selection_anchor_id = Some(clicked_id.to_string());
            self.selected_paper_id = Some(clicked_id.to_string());
        } else {
            self.selected_ids.clear();
            self.selected_paper_id = Some(clicked_id.to_string());
            self.selection_anchor_id = Some(clicked_id.to_string());
        }
    }

    /// Renders the complete 3-pane Library View (Sidebar | Toolbar + 9-Column Table | Inspector).
    pub fn show(&mut self, ui: &mut Ui, ctx_data: &LibraryViewContext<'_>) -> Vec<LibraryAction> {
        let mut actions = Vec::new();
        let dark = ui.visuals().dark_mode;
        let pal = theme::palette(dark);
        let now = ui.ctx().input(|i| i.time);

        if let Some((_, until)) = &self.copied_label_until
            && now > *until
        {
            self.copied_label_until = None;
        }

        let main_papers: Vec<&PaperSummary> =
            ctx_data.papers.iter().filter(|p| !p.is_supplement).collect();

        // Advance sequential batch verification queue one paper at a time while host is idle
        if !self.verify_all_queue.is_empty() && ctx_data.busy_label.is_none() {
            while let Some(next_pid) = self.verify_all_queue.pop() {
                if main_papers
                    .iter()
                    .any(|p| p.paper_id == next_pid && p.metadata_status != "verified")
                {
                    actions.push(LibraryAction::VerifyMetadata(next_pid));
                    break;
                }
            }
            if self.verify_all_queue.is_empty() {
                self.verify_all_total = 0;
            }
        }

        // Keep selected_paper_id valid
        if let Some(sel_id) = &self.selected_paper_id
            && !ctx_data.papers.iter().any(|p| &p.paper_id == sel_id)
        {
            self.selected_paper_id = None;
        }
        if self.selected_paper_id.is_none() {
            if let Some(active) = ctx_data.active_paper_id
                && main_papers.iter().any(|p| p.paper_id == active)
            {
                self.selected_paper_id = Some(active.to_string());
            } else if let Some(first) = main_papers.first() {
                self.selected_paper_id = Some(first.paper_id.clone());
            }
        }

        // Remove stale IDs from bulk selection & anchor
        if !self.selected_ids.is_empty() {
            let valid_ids: HashSet<&str> =
                main_papers.iter().map(|p| p.paper_id.as_str()).collect();
            self.selected_ids.retain(|id| valid_ids.contains(id.as_str()));
        }
        if let Some(anchor_id) = &self.selection_anchor_id
            && !main_papers.iter().any(|p| &p.paper_id == anchor_id)
        {
            self.selection_anchor_id = None;
        }

        // Precompute sidebar stats & tags
        let total_count = main_papers.len();
        let unread_count = main_papers.iter().filter(|p| !p.is_read).count();
        let starred_count = main_papers.iter().filter(|p| p.is_starred).count();
        let no_pdf_count = main_papers.iter().filter(|p| !p.has_pdf).count();
        let has_notes_count = main_papers
            .iter()
            .filter(|p| p.has_notes || p.annotation_count > 0)
            .count();
        let alerts_count = main_papers
            .iter()
            .filter(|p| p.is_retracted || !p.published_doi.is_empty())
            .count();
        let unverified_ids: Vec<String> = main_papers
            .iter()
            .filter(|p| p.metadata_status != "verified")
            .map(|p| p.paper_id.clone())
            .collect();

        let mut tag_counts_map: BTreeMap<&str, usize> = BTreeMap::new();
        for p in &main_papers {
            for t in &p.tags {
                *tag_counts_map.entry(t.as_str()).or_insert(0) += 1;
            }
        }
        let mut all_tags: Vec<(&str, usize)> = tag_counts_map.into_iter().collect();
        all_tags.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));

        // Lookup map for FTS5 search hits when search is active
        let search_trimmed = self.search_query.trim();
        let fts_map: Option<HashMap<&str, (usize, &PaperSummary)>> = if !search_trimmed.is_empty() {
            ctx_data.search_results.map(|hits| {
                hits.iter()
                    .enumerate()
                    .map(|(idx, hit)| (hit.paper_id.as_str(), (idx, hit)))
                    .collect()
            })
        } else {
            None
        };

        let filtered = self.compute_filtered_papers(
            &main_papers,
            ctx_data.smart_collections,
            fts_map.as_ref(),
        );

        let open_tab_set: HashSet<&str> =
            ctx_data.open_tab_ids.iter().map(String::as_str).collect();

        // ---------------- 1. LEFT SIDEBAR ----------------
        egui::Panel::left(Id::new("lit_library_sidebar_v2"))
            .resizable(true)
            .default_size(235.0)
            .min_size(210.0)
            .max_size(300.0)
            .show_separator_line(true)
            .frame(
                Frame::NONE
                    .fill(pal.bg_surface)
                    .inner_margin(Margin::symmetric(10, 10)),
            )
            .show(ui, |outer_ui| {
                let avail = outer_ui.max_rect();
                let side_w = avail.width().floor().max(160.0);
                {
                    let mut child_ui = outer_ui.new_child(
                        egui::UiBuilder::new()
                            .max_rect(avail)
                            .layout(Layout::top_down(Align::Min)),
                    );
                    child_ui.set_clip_rect(avail.intersect(outer_ui.clip_rect()));
                    child_ui.set_max_width(side_w);
                    self.show_sidebar(
                        &mut child_ui,
                        dark,
                        pal,
                        side_w,
                        ctx_data,
                        &main_papers,
                        &filtered,
                        &all_tags,
                        SidebarCounts {
                            total: total_count,
                            unread: unread_count,
                            starred: starred_count,
                            no_pdf: no_pdf_count,
                            has_notes: has_notes_count,
                            alerts: alerts_count,
                        },
                        &mut actions,
                    );
                }
                outer_ui.advance_cursor_after_rect(avail);
            });

        // ---------------- 2. COLLAPSIBLE RIGHT INSPECTOR ----------------
        let selected_paper = self
            .selected_paper_id
            .as_deref()
            .and_then(|id| ctx_data.papers.iter().find(|p| p.paper_id == id));

        // Sync metadata draft when selected paper or its underlying metadata changed
        match selected_paper {
            Some(p) => {
                let fp = MetadataDraft::fingerprint(p);
                let needs_sync = match &self.draft {
                    None => true,
                    Some(d) => {
                        d.paper_id != p.paper_id || (!d.dirty && d.source_fingerprint != fp)
                    }
                };
                if needs_sync {
                    self.draft = Some(MetadataDraft::from_paper(p));
                    self.confirm_delete_paper_id = None;
                    self.confirm_delete_main_pdf_id = None;
                }
            }
            None => {
                self.draft = None;
            }
        }

        if self.inspector_open {
            egui::Panel::right(Id::new("lit_library_inspector_v2"))
                .resizable(true)
                .default_size(375.0)
                .min_size(240.0)
                .max_size(640.0)
                .show_separator_line(true)
                .frame(Frame::NONE.fill(pal.bg_surface).inner_margin(Margin::same(0)))
                .show(ui, |outer_ui| {
                    let avail = outer_ui.max_rect();
                    let panel_w = avail.width().floor().max(180.0);
                    {
                        let mut child_ui = outer_ui.new_child(
                            egui::UiBuilder::new()
                                .max_rect(avail)
                                .layout(Layout::top_down(Align::Min)),
                        );
                        child_ui.set_clip_rect(avail.intersect(outer_ui.clip_rect()));
                        child_ui.set_max_width(panel_w);
                        self.show_inspector(
                            &mut child_ui,
                            dark,
                            pal,
                            panel_w,
                            now,
                            selected_paper,
                            ctx_data.papers,
                            ctx_data.collections,
                            &open_tab_set,
                            &mut actions,
                        );
                    }
                    outer_ui.advance_cursor_after_rect(avail);
                });
        }

        // ---------------- 3. CENTRAL TOOLBAR + 9-COLUMN TABLE ----------------
        egui::CentralPanel::default()
            .frame(Frame::NONE.fill(pal.bg_surface).inner_margin(Margin::same(0)))
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;

                self.show_toolbar(
                    ui,
                    dark,
                    pal,
                    ctx_data,
                    filtered.len(),
                    total_count,
                    &unverified_ids,
                    fts_map.is_some(),
                    &mut actions,
                );

                if let Some(banner) = self.status_banner.clone() {
                    let banner_bg = if dark {
                        Color32::from_rgb(0x1e, 0x29, 0x3b)
                    } else {
                        Color32::from_rgb(0xee, 0xf2, 0xff)
                    };
                    let resp = Frame::NONE
                        .fill(banner_bg)
                        .inner_margin(Margin::symmetric(14, 6))
                        .show(ui, |ui| {
                            let w = ui.available_width();
                            ui.allocate_ui_with_layout(
                                vec2(w, 20.0),
                                Layout::right_to_left(Align::Center),
                                |ui| {
                                    if icons::close_x_button(ui, 20.0, "Dismiss").clicked() {
                                        self.status_banner = None;
                                    }
                                    ui.with_layout(
                                        Layout::left_to_right(Align::Center),
                                        |ui| {
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(banner)
                                                        .size(12.0)
                                                        .color(pal.text_primary),
                                                )
                                                .truncate(),
                                            );
                                        },
                                    );
                                },
                            );
                        });
                    ui.painter().hline(
                        resp.response.rect.x_range(),
                        resp.response.rect.bottom() - 0.5,
                        Stroke::new(1.0, pal.border),
                    );
                }

                // Keyboard multi-select shortcuts (never hijack text inputs or popups)
                if !ui.ctx().egui_wants_keyboard_input() && !egui::Popup::is_any_open(ui.ctx()) {
                    if !filtered.is_empty()
                        && ui.ctx().input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::A))
                    {
                        let visible_order: Vec<String> =
                            filtered.iter().map(|p| p.paper_id.clone()).collect();
                        self.select_all_visible(&visible_order);
                    } else if !self.selected_ids.is_empty()
                        && ui.ctx().input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape))
                    {
                        self.clear_selection();
                    }
                }

                if !self.selected_ids.is_empty() {
                    self.show_bulk_bar(
                        ui,
                        dark,
                        pal,
                        &filtered,
                        ctx_data.papers,
                        ctx_data.collections,
                        ctx_data.default_citation_style,
                        &mut actions,
                    );
                }

                self.show_paper_table(
                    ui,
                    dark,
                    pal,
                    &filtered,
                    fts_map.as_ref(),
                    &open_tab_set,
                    ctx_data.default_citation_style,
                    &mut actions,
                );
            });

        actions
    }

    fn compute_filtered_papers<'a>(
        &self,
        main_papers: &[&'a PaperSummary],
        smart_collections: &[SmartCollectionItem],
        fts_map: Option<&HashMap<&str, (usize, &PaperSummary)>>,
    ) -> Vec<&'a PaperSummary> {
        let mut list: Vec<&'a PaperSummary> = main_papers
            .iter()
            .copied()
            .filter(|p| match &self.filter {
                LibraryFilter::All => true,
                LibraryFilter::Unread => !p.is_read,
                LibraryFilter::Starred => p.is_starred,
                LibraryFilter::NoPdf => !p.has_pdf,
                LibraryFilter::HasNotes => p.has_notes || p.annotation_count > 0,
                LibraryFilter::RetractedOrUpdates => {
                    p.is_retracted || !p.published_doi.is_empty()
                }
                LibraryFilter::Collection(cid) => p.collection_ids.iter().any(|c| c == cid),
                LibraryFilter::SmartCollection(sc_id) => smart_collections
                    .iter()
                    .find(|sc| &sc.id == sc_id)
                    .is_some_and(|sc| matches_smart_rules(p, &sc.rules)),
                LibraryFilter::Tag(tag) => p.tags.iter().any(|t| t.eq_ignore_ascii_case(tag)),
            })
            .collect();

        let q = self.search_query.trim();
        if !q.is_empty() {
            if let Some(map) = fts_map {
                list.retain(|p| map.contains_key(p.paper_id.as_str()));
            } else {
                let tokens: Vec<String> = q
                    .to_lowercase()
                    .split_whitespace()
                    .map(str::to_string)
                    .collect();
                list.retain(|p| {
                    let hay = format!(
                        "{} {} {} {} {} {} {}",
                        p.title,
                        p.authors,
                        p.journal,
                        p.year.map(|y| y.to_string()).unwrap_or_default(),
                        p.doi.as_deref().unwrap_or(""),
                        p.abstract_text,
                        p.tags.join(" ")
                    )
                    .to_lowercase();
                    tokens.iter().all(|tok| hay.contains(tok.as_str()))
                });
            }
        }

        let use_relevance = fts_map.is_some() && !self.override_relevance_sort;
        list.sort_by(|a, b| {
            if use_relevance
                && let Some(map) = fts_map
            {
                let ra = map.get(a.paper_id.as_str()).map(|x| x.0).unwrap_or(usize::MAX);
                let rb = map.get(b.paper_id.as_str()).map(|x| x.0).unwrap_or(usize::MAX);
                return ra.cmp(&rb);
            }
            let title_tie = || a.title.to_lowercase().cmp(&b.title.to_lowercase());
            match self.sort {
                LibrarySort::AddedDesc => {
                    match (a.added_at.trim().is_empty(), b.added_at.trim().is_empty()) {
                        (true, true) => title_tie(),
                        (true, false) => std::cmp::Ordering::Greater,
                        (false, true) => std::cmp::Ordering::Less,
                        (false, false) => b.added_at.cmp(&a.added_at).then_with(title_tie),
                    }
                }
                LibrarySort::AddedAsc => {
                    match (a.added_at.trim().is_empty(), b.added_at.trim().is_empty()) {
                        (true, true) => title_tie(),
                        (true, false) => std::cmp::Ordering::Greater,
                        (false, true) => std::cmp::Ordering::Less,
                        (false, false) => a.added_at.cmp(&b.added_at).then_with(title_tie),
                    }
                }
                LibrarySort::YearDesc => b
                    .year
                    .unwrap_or(0)
                    .cmp(&a.year.unwrap_or(0))
                    .then_with(title_tie),
                LibrarySort::YearAsc => a
                    .year
                    .unwrap_or(i32::MAX)
                    .cmp(&b.year.unwrap_or(i32::MAX))
                    .then_with(title_tie),
                LibrarySort::TitleAsc => a.title.to_lowercase().cmp(&b.title.to_lowercase()),
                LibrarySort::TitleDesc => b.title.to_lowercase().cmp(&a.title.to_lowercase()),
                LibrarySort::AuthorAsc => {
                    let ka = first_author_surname_sort_key(a);
                    let kb = first_author_surname_sort_key(b);
                    match (ka.is_empty(), kb.is_empty()) {
                        (true, true) => title_tie(),
                        (true, false) => std::cmp::Ordering::Greater,
                        (false, true) => std::cmp::Ordering::Less,
                        (false, false) => ka.cmp(&kb).then_with(title_tie),
                    }
                }
                LibrarySort::AuthorDesc => {
                    let ka = first_author_surname_sort_key(a);
                    let kb = first_author_surname_sort_key(b);
                    match (ka.is_empty(), kb.is_empty()) {
                        (true, true) => title_tie(),
                        (true, false) => std::cmp::Ordering::Greater,
                        (false, true) => std::cmp::Ordering::Less,
                        (false, false) => kb.cmp(&ka).then_with(title_tie),
                    }
                }
                LibrarySort::JournalAsc => {
                    let ja = a.journal.trim().to_lowercase();
                    let jb = b.journal.trim().to_lowercase();
                    match (ja.is_empty(), jb.is_empty()) {
                        (true, true) => title_tie(),
                        (true, false) => std::cmp::Ordering::Greater,
                        (false, true) => std::cmp::Ordering::Less,
                        (false, false) => ja.cmp(&jb).then_with(title_tie),
                    }
                }
                LibrarySort::JournalDesc => {
                    let ja = a.journal.trim().to_lowercase();
                    let jb = b.journal.trim().to_lowercase();
                    match (ja.is_empty(), jb.is_empty()) {
                        (true, true) => title_tie(),
                        (true, false) => std::cmp::Ordering::Greater,
                        (false, true) => std::cmp::Ordering::Less,
                        (false, false) => jb.cmp(&ja).then_with(title_tie),
                    }
                }
                LibrarySort::CitationsDesc => b
                    .citation_count
                    .unwrap_or(-1)
                    .cmp(&a.citation_count.unwrap_or(-1))
                    .then_with(title_tie),
            }
        });

        list
    }

    /* ==================== LEFT SIDEBAR ==================== */

    #[allow(clippy::too_many_arguments)]
    fn show_sidebar(
        &mut self,
        ui: &mut Ui,
        dark: bool,
        pal: LitPalette,
        side_w: f32,
        ctx_data: &LibraryViewContext<'_>,
        main_papers: &[&PaperSummary],
        filtered: &[&PaperSummary],
        all_tags: &[(&str, usize)],
        counts: SidebarCounts,
        actions: &mut Vec<LibraryAction>,
    ) {
        ui.spacing_mut().item_spacing.y = 0.0;

        // Top row: full-width split [Add PDF (accent)] + [Import (outlined)]
        let top_gap = 6.0;
        let import_w = (side_w * 0.40).clamp(72.0, 92.0);
        let add_w = (side_w - import_w - top_gap).max(90.0);
        let accent_hover = if dark {
            Color32::from_rgb(0x63, 0x66, 0xf1)
        } else {
            Color32::from_rgb(0x43, 0x38, 0xca)
        };
        let subtle_hover = if dark {
            Color32::from_rgb(0x26, 0x34, 0x49)
        } else {
            Color32::from_rgb(0xee, 0xf2, 0xf7)
        };

        ui.allocate_ui_with_layout(
            vec2(side_w, 32.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.spacing_mut().item_spacing.x = top_gap;
                if full_width_icon_button(
                    ui,
                    add_w,
                    32.0,
                    Icon::Upload,
                    "Add PDF",
                    pal.accent,
                    accent_hover,
                    Color32::WHITE,
                    Stroke::NONE,
                )
                .on_hover_text("Import one or more PDF files")
                .clicked()
                    && let Some(paths) = rfd::FileDialog::new()
                        .set_title("Import PDF Files")
                        .add_filter("PDF Documents", &["pdf"])
                        .pick_files()
                    && !paths.is_empty()
                {
                    actions.push(LibraryAction::ImportPdfFiles(paths));
                }

                if full_width_icon_button(
                    ui,
                    import_w,
                    32.0,
                    Icon::FileUp,
                    "Import",
                    pal.bg_subtle,
                    subtle_hover,
                    pal.text_primary,
                    Stroke::new(1.0, pal.border_strong),
                )
                .on_hover_text("Import from Mendeley, Zotero, BibTeX (.bib) or RIS (.ris)")
                .clicked()
                {
                    actions.push(LibraryAction::OpenImportModal);
                }
            },
        );

        ui.add_space(10.0);

        // Reserve deterministic bottom height for pinned Tools + Export Footer
        let tool_count = if ctx_data.watched_folder_enabled { 4 } else { 3 };
        let footer_h = 10.0 + (tool_count as f32) * 30.0 + 14.0 + 28.0 + 2.0;
        let scroll_h = (ui.available_height() - footer_h).max(100.0);

        ScrollArea::vertical()
            .id_salt("lit_lib_sidebar_scroll_v2")
            .max_height(scroll_h)
            .min_scrolled_height(scroll_h)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let inner_w = ui.available_width().max(140.0);
                ui.set_min_width(inner_w);
                ui.set_max_width(inner_w);
                ui.spacing_mut().item_spacing.y = 2.0;

                // ---- Smart Filters ----
                self.sidebar_nav_item(
                    ui,
                    dark,
                    pal,
                    inner_w,
                    Icon::FileText,
                    None,
                    "All Papers",
                    counts.total,
                    None,
                    self.filter == LibraryFilter::All,
                    || LibraryFilter::All,
                );
                self.sidebar_nav_item(
                    ui,
                    dark,
                    pal,
                    inner_w,
                    Icon::BookOpen,
                    None,
                    "Unread",
                    counts.unread,
                    None,
                    self.filter == LibraryFilter::Unread,
                    || LibraryFilter::Unread,
                );
                let star_icon = if self.filter == LibraryFilter::Starred {
                    Icon::StarFilled
                } else {
                    Icon::Star
                };
                self.sidebar_nav_item(
                    ui,
                    dark,
                    pal,
                    inner_w,
                    star_icon,
                    Some(Color32::from_rgb(0xf5, 0x9e, 0x0b)),
                    "Starred",
                    counts.starred,
                    None,
                    self.filter == LibraryFilter::Starred,
                    || LibraryFilter::Starred,
                );
                self.sidebar_nav_item(
                    ui,
                    dark,
                    pal,
                    inner_w,
                    Icon::Download,
                    None,
                    "No PDF Yet",
                    counts.no_pdf,
                    None,
                    self.filter == LibraryFilter::NoPdf,
                    || LibraryFilter::NoPdf,
                );
                self.sidebar_nav_item(
                    ui,
                    dark,
                    pal,
                    inner_w,
                    Icon::StickyNote,
                    None,
                    "Has Notes",
                    counts.has_notes,
                    None,
                    self.filter == LibraryFilter::HasNotes,
                    || LibraryFilter::HasNotes,
                );
                let alert_tint = if counts.alerts > 0 {
                    Some(pal.danger)
                } else {
                    None
                };
                self.sidebar_nav_item(
                    ui,
                    dark,
                    pal,
                    inner_w,
                    Icon::ShieldAlert,
                    alert_tint,
                    "Alerts & Updates",
                    counts.alerts,
                    alert_tint,
                    self.filter == LibraryFilter::RetractedOrUpdates,
                    || LibraryFilter::RetractedOrUpdates,
                );

                ui.add_space(10.0);

                // ---- Collections ----
                let add_col_clicked = sidebar_section_header(
                    ui,
                    pal,
                    inner_w,
                    "COLLECTIONS",
                    Some((Icon::FolderPlus, "Create a new collection")),
                );
                if add_col_clicked {
                    self.adding_collection = !self.adding_collection;
                    self.new_collection_color_idx =
                        ctx_data.collections.len() % COLLECTION_PALETTE.len();
                }

                if self.adding_collection {
                    Frame::new()
                        .fill(pal.bg_subtle)
                        .stroke(Stroke::new(1.0, pal.border))
                        .corner_radius(CornerRadius::same(7))
                        .inner_margin(Margin::same(7))
                        .show(ui, |ui| {
                            let box_w = (inner_w - 14.0).max(120.0);
                            ui.set_min_width(box_w);
                            ui.set_max_width(box_w);
                            let resp = ui.add(
                                TextEdit::singleline(&mut self.new_collection_name)
                                    .hint_text("Collection name...")
                                    .desired_width(box_w),
                            );
                            ui.add_space(5.0);
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 5.0;
                                for (idx, hex) in COLLECTION_PALETTE.iter().enumerate() {
                                    let col = parse_hex_color(hex);
                                    let selected = self.new_collection_color_idx == idx;
                                    if color_swatch_dot(ui, col, selected, 12.0).clicked() {
                                        self.new_collection_color_idx = idx;
                                    }
                                }
                            });
                            ui.add_space(6.0);
                            let enter_pressed =
                                resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 5.0;
                                let create_btn = egui::Button::new(
                                    RichText::new("Add").size(11.5).color(Color32::WHITE).strong(),
                                )
                                .fill(pal.accent)
                                .corner_radius(CornerRadius::same(5));
                                if (ui.add(create_btn).clicked() || enter_pressed)
                                    && !self.new_collection_name.trim().is_empty()
                                {
                                    let name = self.new_collection_name.trim().to_string();
                                    let color = COLLECTION_PALETTE
                                        [self.new_collection_color_idx % COLLECTION_PALETTE.len()]
                                        .to_string();
                                    actions.push(LibraryAction::CreateCollection(name, color));
                                    self.new_collection_name.clear();
                                    self.adding_collection = false;
                                }
                                if ui.small_button("Cancel").clicked() {
                                    self.adding_collection = false;
                                    self.new_collection_name.clear();
                                }
                            });
                        });
                    ui.add_space(4.0);
                }

                if ctx_data.collections.is_empty() {
                    ui.add_space(2.0);
                    ui.horizontal(|ui| {
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new("No collections yet")
                                .size(11.5)
                                .color(pal.text_muted),
                        );
                    });
                } else {
                    for col in ctx_data.collections {
                        let is_active = self.filter == LibraryFilter::Collection(col.id.clone());
                        let folder_col = parse_hex_color(&col.color);
                        let count = main_papers
                            .iter()
                            .filter(|p| p.collection_ids.iter().any(|id| id == &col.id))
                            .count();

                        let row_act = sidebar_collection_row(
                            ui,
                            dark,
                            pal,
                            inner_w,
                            Icon::Folder,
                            folder_col,
                            &col.name,
                            count,
                            is_active,
                            false,
                            &col.id,
                        );
                        match row_act {
                            SidebarRowEvent::Select => {
                                self.filter = if is_active {
                                    LibraryFilter::All
                                } else {
                                    LibraryFilter::Collection(col.id.clone())
                                };
                            }
                            SidebarRowEvent::Delete => {
                                if is_active {
                                    self.filter = LibraryFilter::All;
                                }
                                actions.push(LibraryAction::DeleteCollection(col.id.clone()));
                            }
                            SidebarRowEvent::Edit | SidebarRowEvent::None => {}
                        }
                    }
                }

                ui.add_space(10.0);

                // ---- Smart Collections ----
                let add_sc_clicked = sidebar_section_header(
                    ui,
                    pal,
                    inner_w,
                    "SMART COLLECTIONS",
                    Some((Icon::Plus, "Create an auto-updating Smart Collection")),
                );
                if add_sc_clicked {
                    actions.push(LibraryAction::OpenSmartCollectionModal(None));
                }

                if ctx_data.smart_collections.is_empty() {
                    ui.add_space(2.0);
                    ui.horizontal(|ui| {
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new("No smart filters yet")
                                .size(11.5)
                                .color(pal.text_muted),
                        );
                    });
                } else {
                    for sc in ctx_data.smart_collections {
                        let is_active =
                            self.filter == LibraryFilter::SmartCollection(sc.id.clone());
                        let sc_col = parse_hex_color(&sc.color);
                        let live_matches = main_papers
                            .iter()
                            .filter(|p| matches_smart_rules(p, &sc.rules))
                            .count();
                        let display_count = if main_papers.is_empty() {
                            sc.match_count
                        } else {
                            live_matches
                        };

                        let row_act = sidebar_collection_row(
                            ui,
                            dark,
                            pal,
                            inner_w,
                            Icon::Sparkles,
                            sc_col,
                            &sc.name,
                            display_count,
                            is_active,
                            true,
                            &sc.id,
                        );
                        match row_act {
                            SidebarRowEvent::Select => {
                                self.filter = if is_active {
                                    LibraryFilter::All
                                } else {
                                    LibraryFilter::SmartCollection(sc.id.clone())
                                };
                            }
                            SidebarRowEvent::Edit => {
                                actions
                                    .push(LibraryAction::OpenSmartCollectionModal(Some(sc.clone())));
                            }
                            SidebarRowEvent::Delete => {
                                if is_active {
                                    self.filter = LibraryFilter::All;
                                }
                                actions.push(LibraryAction::DeleteSmartCollection(sc.id.clone()));
                            }
                            SidebarRowEvent::None => {}
                        }
                    }
                }

                ui.add_space(10.0);

                // ---- Tags Cloud ----
                let clear_tag_clicked = sidebar_section_header(
                    ui,
                    pal,
                    inner_w,
                    "TAGS",
                    if matches!(self.filter, LibraryFilter::Tag(_)) {
                        Some((Icon::Close, "Clear tag filter"))
                    } else {
                        None
                    },
                );
                if clear_tag_clicked {
                    self.filter = LibraryFilter::All;
                }
                ui.add_space(3.0);
                if all_tags.is_empty() {
                    ui.horizontal(|ui| {
                        ui.add_space(6.0);
                        ui.label(RichText::new("No tags yet").size(11.5).color(pal.text_muted));
                    });
                } else {
                    ui.horizontal_wrapped(|ui| {
                        ui.set_max_width(inner_w);
                        ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
                        for &(tag, cnt) in all_tags {
                            let active = matches!(
                                &self.filter,
                                LibraryFilter::Tag(t) if t.eq_ignore_ascii_case(tag)
                            );
                            if sidebar_tag_chip(ui, dark, pal, tag, cnt, active, inner_w).clicked()
                            {
                                self.filter = if active {
                                    LibraryFilter::All
                                } else {
                                    LibraryFilter::Tag(tag.to_string())
                                };
                            }
                        }
                    });
                }
                ui.add_space(8.0);
            });

        // ---------------- PINNED BOTTOM TOOLS & EXPORT FOOTER ----------------
        draw_hairline(ui, side_w, pal.border);
        ui.add_space(6.0);

        ui.spacing_mut().item_spacing.y = 2.0;
        if sidebar_tool_row(
            ui,
            pal,
            side_w,
            Icon::ShieldAlert,
            "Check Alerts & Updates",
            "Check library for retractions & published versions of preprints (OpenAlex & CrossRef)",
            None,
        )
        .clicked()
        {
            actions.push(LibraryAction::CheckAlerts(None));
        }

        let dup_count = ctx_data.duplicate_group_count;
        let dup_tooltip = if dup_count > 0 {
            format!("{dup_count} duplicate group(s) detected — click to review & merge")
        } else {
            "Scan library for duplicate references and merge them".to_string()
        };
        let dup_badge = (dup_count > 0).then_some((dup_count, pal.warning));
        if sidebar_tool_row(
            ui,
            pal,
            side_w,
            Icon::GitMerge,
            "Find Duplicates",
            &dup_tooltip,
            dup_badge,
        )
        .clicked()
        {
            actions.push(LibraryAction::OpenDuplicatesModal);
        }

        if ctx_data.watched_folder_enabled
            && sidebar_tool_row(
                ui,
                pal,
                side_w,
                Icon::FolderOpen,
                "Scan Watched Folder",
                "Import new PDFs from your configured watched folder",
                None,
            )
            .clicked()
        {
            actions.push(LibraryAction::ScanWatchedFolder);
        }

        if sidebar_tool_row(
            ui,
            pal,
            side_w,
            Icon::Settings,
            "Settings",
            "Open IterLit Settings & Integrations (Ctrl+,)",
            None,
        )
        .clicked()
        {
            actions.push(LibraryAction::OpenSettingsModal);
        }

        ui.add_space(6.0);
        draw_hairline(ui, side_w, pal.border);
        ui.add_space(7.0);

        // Export Footer: Copy Bib (CSL) | BibTeX | RIS
        let exp_gap = 5.0;
        let third_w = ((side_w - exp_gap * 2.0) / 3.0).floor().max(52.0);
        let visible_ids = || -> Vec<String> {
            filtered.iter().map(|p| p.paper_id.clone()).collect()
        };
        let style_name = get_style_info(ctx_data.default_citation_style).name;
        ui.allocate_ui_with_layout(
            vec2(side_w, 28.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.spacing_mut().item_spacing.x = exp_gap;
                if full_width_icon_button(
                    ui,
                    third_w,
                    28.0,
                    Icon::Copy,
                    "Copy Bib",
                    pal.bg_subtle,
                    subtle_hover,
                    pal.text_secondary,
                    Stroke::new(1.0, pal.border),
                )
                .on_hover_text(format!(
                    "Copy formatted bibliography for visible papers ({style_name} CSL style)"
                ))
                .clicked()
                {
                    let vis_papers: Vec<PaperSummary> =
                        filtered.iter().map(|p| (*p).clone()).collect();
                    let (_, plain) =
                        format_bibliography_list(&vis_papers, ctx_data.default_citation_style);
                    if !plain.is_empty() {
                        copy_to_clipboard(&plain);
                        actions.push(LibraryAction::CopyText(plain));
                    }
                }
                if full_width_icon_button(
                    ui,
                    third_w,
                    28.0,
                    Icon::Download,
                    "BibTeX",
                    pal.bg_subtle,
                    subtle_hover,
                    pal.text_secondary,
                    Stroke::new(1.0, pal.border),
                )
                .on_hover_text("Export visible papers as BibTeX (.bib)")
                .clicked()
                {
                    actions.push(LibraryAction::ExportBibtex(visible_ids()));
                }
                if full_width_icon_button(
                    ui,
                    (side_w - third_w * 2.0 - exp_gap * 2.0).max(48.0),
                    28.0,
                    Icon::Download,
                    "RIS",
                    pal.bg_subtle,
                    subtle_hover,
                    pal.text_secondary,
                    Stroke::new(1.0, pal.border),
                )
                .on_hover_text("Export visible papers as RIS (.ris)")
                .clicked()
                {
                    actions.push(LibraryAction::ExportRis(visible_ids()));
                }
            },
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn sidebar_nav_item(
        &mut self,
        ui: &mut Ui,
        dark: bool,
        pal: LitPalette,
        width: f32,
        icon: Icon,
        icon_tint: Option<Color32>,
        label: &str,
        count: usize,
        count_tint: Option<Color32>,
        is_active: bool,
        make_filter: impl FnOnce() -> LibraryFilter,
    ) {
        let (rect, resp) = ui.allocate_exact_size(vec2(width, 29.0), Sense::click());
        let resp = resp.on_hover_cursor(CursorIcon::PointingHand);

        if ui.is_rect_visible(rect) {
            let hovered = resp.hovered();
            let fill = if is_active {
                pal.accent_soft(dark)
            } else if hovered {
                pal.bg_subtle
            } else {
                Color32::TRANSPARENT
            };
            ui.painter().rect_filled(rect, CornerRadius::same(7), fill);

            let ic_col = if is_active {
                pal.accent
            } else if let Some(c) = icon_tint {
                c
            } else if hovered {
                pal.text_primary
            } else {
                pal.text_secondary
            };
            let ic_rect = Rect::from_center_size(
                pos2(rect.left() + 16.0, rect.center().y),
                vec2(14.0, 14.0),
            );
            icons::paint_icon(ui.painter(), ic_rect, icon, ic_col);

            let count_str = count.to_string();
            let count_col = count_tint.unwrap_or(pal.text_muted);
            let count_galley =
                ui.painter()
                    .layout_no_wrap(count_str, FontId::proportional(11.0), count_col);
            let count_pos = pos2(
                rect.right() - 9.0 - count_galley.size().x,
                rect.center().y - count_galley.size().y * 0.5,
            );

            let label_left = rect.left() + 30.0;
            let label_max_w = (count_pos.x - 6.0 - label_left).max(20.0);
            let text_col = if is_active {
                pal.accent
            } else if hovered {
                pal.text_primary
            } else {
                pal.text_secondary
            };
            let mut job = LayoutJob::single_section(
                label.to_string(),
                TextFormat {
                    font_id: FontId::proportional(12.5),
                    color: text_col,
                    ..Default::default()
                },
            );
            job.wrap = egui::text::TextWrapping {
                max_width: label_max_w,
                max_rows: 1,
                break_anywhere: true,
                overflow_character: Some('…'),
            };
            let galley = ui.fonts_mut(|f| f.layout_job(job));
            let label_pos = pos2(label_left, rect.center().y - galley.size().y * 0.5);
            ui.painter().galley(label_pos, galley, text_col);
            ui.painter().galley(count_pos, count_galley, count_col);
        }

        if resp.clicked() {
            self.filter = make_filter();
        }
    }

    /* ==================== CENTER SINGLE-ROW TOOLBAR ==================== */

    #[allow(clippy::too_many_arguments)]
    fn show_toolbar(
        &mut self,
        ui: &mut Ui,
        dark: bool,
        pal: LitPalette,
        ctx_data: &LibraryViewContext<'_>,
        shown_count: usize,
        total_count: usize,
        unverified_ids: &[String],
        has_fts: bool,
        actions: &mut Vec<LibraryAction>,
    ) {
        let tb_resp = Frame::NONE
            .fill(pal.bg_subtle)
            .inner_margin(Margin::symmetric(14, 9))
            .show(ui, |ui| {
                let bar_w = ui.available_width().max(260.0);
                ui.allocate_ui_with_layout(
                    vec2(bar_w, 32.0),
                    Layout::right_to_left(Align::Center),
                    |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;

                        // 1. Far right: Inspector toggle button
                        let insp_label = if bar_w >= 520.0 { "Inspector" } else { "" };
                        let insp_resp = icons::icon_button_styled(
                            ui,
                            Icon::PanelLeft,
                            insp_label,
                            30.0,
                            13.5,
                            if self.inspector_open {
                                pal.accent_soft(dark)
                            } else {
                                pal.bg_surface
                            },
                            if self.inspector_open {
                                pal.accent
                            } else {
                                pal.text_secondary
                            },
                            Stroke::new(
                                1.0,
                                if self.inspector_open {
                                    pal.accent
                                } else {
                                    pal.border_strong
                                },
                            ),
                            false,
                        )
                        .on_hover_text("Toggle right paper details inspector");
                        if insp_resp.clicked() {
                            self.inspector_open = !self.inspector_open;
                        }

                        // 2. Conditional busy / batch verify / Verify All button
                        let batch_remaining = self.verify_all_queue.len();
                        if batch_remaining > 0 || ctx_data.busy_label.is_some() {
                            let label_text = if batch_remaining > 0 {
                                let done = self.verify_all_total.saturating_sub(batch_remaining);
                                format!("Verifying {done}/{}...", self.verify_all_total)
                            } else {
                                ctx_data.busy_label.unwrap_or("Working...").to_string()
                            };
                            Frame::new()
                                .fill(pal.accent_soft(dark))
                                .stroke(Stroke::new(1.0, pal.accent.gamma_multiply(0.45)))
                                .corner_radius(CornerRadius::same(7))
                                .inner_margin(Margin::symmetric(8, 4))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 5.0;
                                        if batch_remaining > 0
                                            && icons::close_x_button(
                                                ui,
                                                16.0,
                                                "Cancel batch verification",
                                            )
                                            .clicked()
                                        {
                                            self.verify_all_queue.clear();
                                            self.verify_all_total = 0;
                                        }
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(label_text)
                                                    .size(11.5)
                                                    .strong()
                                                    .color(pal.accent),
                                            )
                                            .truncate(),
                                        );
                                        ui.add(egui::Spinner::new().size(12.0).color(pal.accent));
                                    });
                                });
                        } else if !unverified_ids.is_empty() && bar_w >= 580.0 {
                            let v_label = format!("Verify All ({})", unverified_ids.len());
                            if icons::icon_button_styled(
                                ui,
                                Icon::Globe,
                                &v_label,
                                30.0,
                                13.0,
                                pal.accent_soft(dark),
                                pal.accent,
                                Stroke::new(1.0, pal.accent.gamma_multiply(0.45)),
                                false,
                            )
                            .on_hover_text(
                                "Verify unverified papers via CrossRef & OpenAlex sequentially",
                            )
                            .clicked()
                            {
                                let mut q = unverified_ids.to_vec();
                                q.reverse();
                                self.verify_all_total = q.len();
                                if let Some(first) = q.pop() {
                                    self.verify_all_queue = q;
                                    actions.push(LibraryAction::VerifyMetadata(first));
                                }
                            }
                        }

                        // 3. Subtle Sort selector (synced with clickable table headers)
                        let prev_sort = self.sort;
                        let sort_text = if has_fts && !self.override_relevance_sort {
                            "Sort: Relevance".to_string()
                        } else {
                            format!("Sort: {}", self.sort.label())
                        };
                        ComboBox::from_id_salt("lit_library_sort_combo")
                            .selected_text(RichText::new(sort_text).size(12.0))
                            .width(138.0)
                            .show_ui(ui, |ui| {
                                if has_fts {
                                    let rel_selected = !self.override_relevance_sort;
                                    if ui
                                        .selectable_label(rel_selected, "Relevance (FTS5)")
                                        .clicked()
                                    {
                                        self.override_relevance_sort = false;
                                    }
                                    ui.separator();
                                }
                                for opt in LibrarySort::ALL {
                                    let is_cur = self.sort == opt
                                        && (!has_fts || self.override_relevance_sort);
                                    if ui.selectable_label(is_cur, opt.label()).clicked() {
                                        self.sort = opt;
                                        if has_fts {
                                            self.override_relevance_sort = true;
                                        }
                                    }
                                }
                            });
                        if self.sort != prev_sort && has_fts {
                            self.override_relevance_sort = true;
                        }

                        // 4. Full-flex Search Box taking all remaining left width
                        let search_box_w = ui.available_width().max(140.0);
                        let search_id = ui.id().with("lit_library_search_input");
                        let search_focused = ui.memory(|m| m.has_focus(search_id));

                        Frame::new()
                            .fill(pal.bg_surface)
                            .stroke(Stroke::new(
                                1.0,
                                if search_focused {
                                    pal.accent
                                } else {
                                    pal.border_strong
                                },
                            ))
                            .corner_radius(CornerRadius::same(8))
                            .inner_margin(Margin::symmetric(9, 4))
                            .show(ui, |ui| {
                                let inner_w = (search_box_w - 18.0).max(100.0);
                                ui.allocate_ui_with_layout(
                                    vec2(inner_w, 22.0),
                                    Layout::left_to_right(Align::Center),
                                    |ui| {
                                        ui.spacing_mut().item_spacing.x = 6.0;
                                        icons::draw_icon(
                                            ui,
                                            Icon::Search,
                                            13.5,
                                            if search_focused {
                                                pal.accent
                                            } else {
                                                pal.text_muted
                                            },
                                        );

                                        // Right-aligned accessories inside search box + flex input
                                        let rest_w = ui.available_width().max(60.0);
                                        ui.allocate_ui_with_layout(
                                            vec2(rest_w, 22.0),
                                            Layout::right_to_left(Align::Center),
                                            |ui| {
                                                ui.spacing_mut().item_spacing.x = 5.0;

                                                if !self.search_query.is_empty()
                                                    && icons::close_x_button(
                                                        ui,
                                                        19.0,
                                                        "Clear search",
                                                    )
                                                    .clicked()
                                                {
                                                    self.search_query.clear();
                                                    self.last_emitted_search.clear();
                                                    self.override_relevance_sort = false;
                                                    actions.push(LibraryAction::SearchQueryChanged(
                                                        String::new(),
                                                    ));
                                                }

                                                if has_fts {
                                                    let rel_active = !self.override_relevance_sort;
                                                    let rel_btn = egui::Button::new(
                                                        RichText::new(if rel_active {
                                                            "By relevance"
                                                        } else {
                                                            "Relevance"
                                                        })
                                                        .size(10.5)
                                                        .color(if rel_active {
                                                            pal.accent
                                                        } else {
                                                            pal.text_muted
                                                        }),
                                                    )
                                                    .fill(if rel_active {
                                                        pal.accent_soft(dark)
                                                    } else {
                                                        Color32::TRANSPARENT
                                                    })
                                                    .stroke(Stroke::new(
                                                        1.0,
                                                        if rel_active {
                                                            pal.accent.gamma_multiply(0.45)
                                                        } else {
                                                            pal.border
                                                        },
                                                    ))
                                                    .corner_radius(CornerRadius::same(10));
                                                    if ui
                                                        .add(rel_btn)
                                                        .on_hover_text(
                                                            "Ranked by Title/Authors, Abstract, Notes, and PDF full text",
                                                        )
                                                        .clicked()
                                                    {
                                                        self.override_relevance_sort = false;
                                                    }
                                                }

                                                let counter_txt = if !self.search_query.trim().is_empty()
                                                {
                                                    format!(
                                                        "{shown_count} match{}",
                                                        if shown_count == 1 { "" } else { "es" }
                                                    )
                                                } else if shown_count != total_count {
                                                    format!("{shown_count} / {total_count}")
                                                } else {
                                                    format!("{total_count} papers")
                                                };
                                                ui.label(
                                                    RichText::new(counter_txt)
                                                        .size(11.0)
                                                        .color(pal.text_muted),
                                                );

                                                let input_w = ui.available_width().max(40.0);
                                                let search_resp = ui.add(
                                                    TextEdit::singleline(&mut self.search_query)
                                                        .id(search_id)
                                                        .frame(Frame::NONE)
                                                        .hint_text(
                                                            "Search titles, authors, abstracts, notes, or full PDF text...",
                                                        )
                                                        .desired_width(input_w),
                                                );
                                                if search_resp.changed()
                                                    && self.search_query != self.last_emitted_search
                                                {
                                                    self.last_emitted_search =
                                                        self.search_query.clone();
                                                    self.override_relevance_sort = false;
                                                    actions.push(LibraryAction::SearchQueryChanged(
                                                        self.search_query.clone(),
                                                    ));
                                                }
                                            },
                                        );
                                    },
                                );
                            });
                    },
                );
            });

        ui.painter().hline(
            tb_resp.response.rect.x_range(),
            tb_resp.response.rect.bottom() - 0.5,
            Stroke::new(1.0, pal.border),
        );
    }

    /* ==================== BULK ACTION BAR ==================== */

    #[allow(clippy::too_many_arguments)]
    fn show_bulk_bar(
        &mut self,
        ui: &mut Ui,
        dark: bool,
        pal: LitPalette,
        filtered: &[&PaperSummary],
        all_papers: &[PaperSummary],
        collections: &[CollectionItem],
        default_citation_style: &str,
        actions: &mut Vec<LibraryAction>,
    ) {
        let bar_bg = if dark {
            Color32::from_rgb(0x1b, 0x22, 0x38)
        } else {
            Color32::from_rgb(0xee, 0xf2, 0xff)
        };
        let count = self.selected_ids.len();
        let selected_vec: Vec<String> = self.selected_ids.iter().cloned().collect();

        let resp = Frame::NONE
            .fill(bar_bg)
            .inner_margin(Margin::symmetric(14, 6))
            .show(ui, |ui| {
                let w = ui.available_width();
                ui.allocate_ui_with_layout(
                    vec2(w, 26.0),
                    Layout::right_to_left(Align::Center),
                    |ui| {
                        // Rightmost clear selection X
                        if icons::close_x_button(ui, 22.0, "Clear selection").clicked() {
                            self.clear_selection();
                        }

                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = vec2(6.0, 4.0);

                                // Count badge
                                compact_icon_badge(
                                    ui,
                                    None,
                                    &format!("{count} selected"),
                                    Color32::WHITE,
                                    pal.accent,
                                    None,
                                );

                                // Open Webpages (confirm when > 15)
                                if self.bulk_confirm_open_web {
                                    ui.label(
                                        RichText::new(format!("Open {count} tabs?"))
                                            .size(11.5)
                                            .strong(),
                                    );
                                    if icons::icon_button_styled(
                                        ui,
                                        Icon::ExternalLink,
                                        "Open All",
                                        24.0,
                                        11.5,
                                        pal.accent,
                                        Color32::WHITE,
                                        Stroke::NONE,
                                        false,
                                    )
                                    .clicked()
                                    {
                                        let urls = compute_bulk_urls(
                                            &self.selected_ids,
                                            filtered,
                                            all_papers,
                                        );
                                        if !urls.is_empty() {
                                            actions.push(LibraryAction::BulkOpenWebpages(urls));
                                        }
                                        self.bulk_confirm_open_web = false;
                                    }
                                    if ui.small_button("Cancel").clicked() {
                                        self.bulk_confirm_open_web = false;
                                    }
                                } else if icons::icon_button_styled(
                                    ui,
                                    Icon::ExternalLink,
                                    &format!("Open Webpages ({count})"),
                                    24.0,
                                    11.5,
                                    pal.accent,
                                    Color32::WHITE,
                                    Stroke::NONE,
                                    false,
                                )
                                .on_hover_text(
                                    "Open each selected paper's DOI/URL/PMID/arXiv/Scholar page in your browser",
                                )
                                .clicked()
                                {
                                    if count > 15 {
                                        self.bulk_confirm_delete = false;
                                        self.bulk_confirm_open_web = true;
                                    } else {
                                        let urls = compute_bulk_urls(
                                            &self.selected_ids,
                                            filtered,
                                            all_papers,
                                        );
                                        if !urls.is_empty() {
                                            actions.push(LibraryAction::BulkOpenWebpages(urls));
                                        }
                                    }
                                }

                                // + Collection dropdown
                                if !collections.is_empty() {
                                    ComboBox::from_id_salt("lit_bulk_add_col")
                                        .selected_text(RichText::new("+ Collection").size(11.5))
                                        .width(114.0)
                                        .show_ui(ui, |ui| {
                                            for c in collections {
                                                if ui.selectable_label(false, &c.name).clicked() {
                                                    actions.push(LibraryAction::BulkAction {
                                                        paper_ids: selected_vec.clone(),
                                                        action: "add_collection".to_string(),
                                                        value: Some(c.id.clone()),
                                                    });
                                                }
                                            }
                                        });
                                }

                                // + Tag inline input
                                let tag_resp = ui.add(
                                    TextEdit::singleline(&mut self.bulk_tag_input)
                                        .hint_text("+ Tag...")
                                        .desired_width(84.0),
                                );
                                let submit_tag = tag_resp.lost_focus()
                                    && ui.input(|i| i.key_pressed(Key::Enter));
                                if (submit_tag
                                    || (!self.bulk_tag_input.trim().is_empty()
                                        && ui.small_button("Apply").clicked()))
                                    && !self.bulk_tag_input.trim().is_empty()
                                {
                                    let tag = self.bulk_tag_input.trim().to_string();
                                    self.bulk_tag_input.clear();
                                    actions.push(LibraryAction::BulkAction {
                                        paper_ids: selected_vec.clone(),
                                        action: "add_tag".to_string(),
                                        value: Some(tag),
                                    });
                                }

                                if icons::icon_button_styled(
                                    ui,
                                    Icon::Check,
                                    "Mark Read",
                                    24.0,
                                    11.0,
                                    pal.bg_surface,
                                    pal.text_primary,
                                    Stroke::new(1.0, pal.border_strong),
                                    false,
                                )
                                .clicked()
                                {
                                    actions.push(LibraryAction::BulkAction {
                                        paper_ids: selected_vec.clone(),
                                        action: "mark_read".to_string(),
                                        value: None,
                                    });
                                }

                                if ui
                                    .add(
                                        egui::Button::new(RichText::new("Unread").size(11.5))
                                            .fill(pal.bg_surface)
                                            .stroke(Stroke::new(1.0, pal.border_strong))
                                            .corner_radius(CornerRadius::same(6)),
                                    )
                                    .clicked()
                                {
                                    actions.push(LibraryAction::BulkAction {
                                        paper_ids: selected_vec.clone(),
                                        action: "mark_unread".to_string(),
                                        value: None,
                                    });
                                }

                                if icons::icon_button_styled(
                                    ui,
                                    Icon::Copy,
                                    "Copy Bib",
                                    24.0,
                                    11.0,
                                    pal.bg_surface,
                                    pal.text_primary,
                                    Stroke::new(1.0, pal.border_strong),
                                    false,
                                )
                                .on_hover_text(format!(
                                    "Copy formatted bibliography ({}) for {count} selected paper(s)",
                                    get_style_info(default_citation_style).name
                                ))
                                .clicked()
                                {
                                    let chosen: Vec<PaperSummary> = all_papers
                                        .iter()
                                        .filter(|p| {
                                            !p.is_supplement
                                                && self.selected_ids.contains(&p.paper_id)
                                        })
                                        .cloned()
                                        .collect();
                                    let (_, plain) =
                                        format_bibliography_list(&chosen, default_citation_style);
                                    if !plain.is_empty() {
                                        copy_to_clipboard(&plain);
                                        actions.push(LibraryAction::CopyText(plain));
                                    }
                                }

                                // Delete with inline confirmation
                                if self.bulk_confirm_delete {
                                    ui.label(
                                        RichText::new(format!("Delete {count} & PDFs?"))
                                            .size(11.5)
                                            .color(pal.danger)
                                            .strong(),
                                    );
                                    if icons::icon_button_styled(
                                        ui,
                                        Icon::Trash,
                                        "Confirm",
                                        24.0,
                                        11.0,
                                        pal.danger,
                                        Color32::WHITE,
                                        Stroke::NONE,
                                        false,
                                    )
                                    .clicked()
                                    {
                                        actions.push(LibraryAction::BulkAction {
                                            paper_ids: selected_vec.clone(),
                                            action: "delete".to_string(),
                                            value: None,
                                        });
                                        self.clear_selection();
                                    }
                                    if ui.small_button("Cancel").clicked() {
                                        self.bulk_confirm_delete = false;
                                    }
                                } else if icons::icon_button_styled(
                                    ui,
                                    Icon::Trash,
                                    &format!("Delete ({count})"),
                                    24.0,
                                    11.0,
                                    pal.bg_surface,
                                    pal.danger,
                                    Stroke::new(1.0, pal.danger.gamma_multiply(0.55)),
                                    false,
                                )
                                .clicked()
                                {
                                    self.bulk_confirm_open_web = false;
                                    self.bulk_confirm_delete = true;
                                }
                            });
                        });
                    },
                );
            });

        ui.painter().hline(
            resp.response.rect.x_range(),
            resp.response.rect.bottom() - 0.5,
            Stroke::new(1.0, pal.border),
        );
    }

    /* ==================== 9-COLUMN SORTABLE TABLE ==================== */

    #[allow(clippy::too_many_arguments)]
    fn show_paper_table(
        &mut self,
        ui: &mut Ui,
        dark: bool,
        pal: LitPalette,
        filtered: &[&PaperSummary],
        fts_map: Option<&HashMap<&str, (usize, &PaperSummary)>>,
        open_tab_set: &HashSet<&str>,
        default_citation_style: &str,
        actions: &mut Vec<LibraryAction>,
    ) {
        let has_fts = fts_map.is_some();
        let active_sort = if has_fts && !self.override_relevance_sort {
            None
        } else {
            Some(self.sort)
        };

        let all_visible_selected = !filtered.is_empty()
            && filtered
                .iter()
                .all(|p| self.selected_ids.contains(&p.paper_id));

        let row_hairline = if dark {
            Color32::from_rgb(0x1e, 0x29, 0x3b)
        } else {
            Color32::from_rgb(0xee, 0xf2, 0xf6)
        };
        let row_hover_bg = if dark {
            Color32::from_rgba_unmultiplied(0x1e, 0x29, 0x3b, 217)
        } else {
            Color32::from_rgb(0xf8, 0xfa, 0xfc)
        };
        let row_selected_bg = if dark {
            Color32::from_rgba_unmultiplied(0x63, 0x66, 0xf1, 46)
        } else {
            pal.accent_soft(false)
        };
        let idle_star_col = if dark {
            Color32::from_rgb(0x47, 0x55, 0x69)
        } else {
            Color32::from_rgb(0xcb, 0xd5, 0xe1)
        };
        let read_dot_stroke = if dark {
            Color32::from_rgb(0x47, 0x55, 0x69)
        } else {
            Color32::from_rgb(0xcb, 0xd5, 0xe1)
        };

        // Paint full-width sticky header backdrop (including over the scrollbar gutter)
        let header_h = 30.0;
        let header_bg_rect = Rect::from_min_size(
            ui.cursor().min,
            vec2(ui.available_width(), header_h),
        );
        ui.painter()
            .rect_filled(header_bg_rect, CornerRadius::ZERO, pal.bg_subtle);
        ui.painter().hline(
            header_bg_rect.x_range(),
            header_bg_rect.bottom() - 0.5,
            Stroke::new(1.0, pal.border),
        );

        // Compute adaptive initial column widths so all 9 columns stay visible at any screen width
        let scroll_bar_w = ui.spacing().scroll.allocated_width();
        let table_avail = (ui.available_width() - scroll_bar_w).max(400.0);
        // Fixed columns: checkbox(28) + star(26) + dot(22) + year(54) + added(88) + status(76) = 294
        let flex_budget = (table_avail - 294.0).max(340.0);
        let (authors_init, journal_init, title_min) = if flex_budget >= 565.0 {
            (175.0, 150.0, 240.0)
        } else {
            let a = (flex_budget * 0.28).clamp(110.0, 175.0);
            let j = (flex_budget * 0.23).clamp(95.0, 150.0);
            let t = (flex_budget - a - j).clamp(140.0, 240.0);
            (a, j, t)
        };

        struct RowClickEvent {
            paper_id: String,
            shift: bool,
            ctrl_or_cmd: bool,
            is_checkbox: bool,
        }

        let (shift_held, ctrl_or_cmd_held) = ui.input(|i| {
            (i.modifiers.shift, i.modifiers.command || i.modifiers.ctrl)
        });

        let mut toggle_select_all: Option<bool> = None;
        let mut clicked_sort: Option<LibrarySort> = None;
        let mut row_click_events: Vec<RowClickEvent> = Vec::new();
        let prev_hovered_row = self.hovered_table_row;
        let mut next_hovered_row: Option<usize> = None;

        let scroll_target_idx = if self.scroll_to_selected {
            self.scroll_to_selected = false;
            self.selected_paper_id.as_deref().and_then(|sel| {
                filtered.iter().position(|p| p.paper_id == sel)
            })
        } else {
            None
        };

        // Precompute heterogeneous row heights based on whether each row has badges or FTS snippet
        let row_heights: Vec<f32> = filtered
            .iter()
            .map(|p| {
                let fts_hit = fts_map
                    .and_then(|m| m.get(p.paper_id.as_str()))
                    .map(|(_, h)| *h);
                let has_snippet = fts_hit.is_some_and(|h| !h.search_match_snippet.is_empty());
                let is_open_tab = p.has_pdf && open_tab_set.contains(p.paper_id.as_str());
                let has_badges = paper_has_inline_badges(p, fts_hit, is_open_tab);
                match (has_snippet, has_badges) {
                    (true, true) => 72.0,
                    (true, false) => 54.0,
                    (false, true) => 56.0,
                    (false, false) => 40.0,
                }
            })
            .collect();

        ui.scope(|ui| {
            ui.style_mut().interaction.selectable_labels = false;
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            // Crisp rounded-square checkboxes in column 1 (distinct from circular Read dot in column 3)
            let cb_r = CornerRadius::same(3);
            ui.visuals_mut().widgets.inactive.corner_radius = cb_r;
            ui.visuals_mut().widgets.hovered.corner_radius = cb_r;
            ui.visuals_mut().widgets.active.corner_radius = cb_r;
            ui.visuals_mut().selection.bg_fill = row_selected_bg;
            ui.visuals_mut().selection.stroke = Stroke::new(1.0, pal.text_primary);
            ui.visuals_mut().widgets.hovered.bg_fill = row_hover_bg;
            ui.visuals_mut().widgets.noninteractive.bg_stroke = Stroke::new(
                1.0,
                if dark {
                    Color32::from_rgba_unmultiplied(0x33, 0x41, 0x55, 85)
                } else {
                    Color32::from_rgba_unmultiplied(0xc9, 0xd3, 0xe3, 120)
                },
            );

            let mut builder = TableBuilder::new(ui)
                .id_salt("lit_library_table_v2")
                .striped(false)
                .resizable(false)
                .sense(Sense::click())
                .auto_shrink([false, filtered.is_empty()])
                .min_scrolled_height(if filtered.is_empty() { 0.0 } else { 200.0 })
                .cell_layout(Layout::left_to_right(Align::Center))
                // 1. Checkbox
                .column(Column::exact(28.0))
                // 2. Star
                .column(Column::exact(26.0))
                // 3. Read dot
                .column(Column::exact(22.0))
                // 4. Authors
                .column(
                    Column::initial(authors_init)
                        .at_least(110.0)
                        .resizable(true)
                        .clip(true),
                )
                // 5. Year
                .column(Column::exact(54.0))
                // 6. Title
                .column(Column::remainder().at_least(title_min).clip(true))
                // 7. Journal
                .column(
                    Column::initial(journal_init)
                        .at_least(95.0)
                        .resizable(true)
                        .clip(true),
                )
                // 8. Added
                .column(Column::exact(88.0))
                // 9. Status
                .column(Column::exact(76.0));

            if let Some(idx) = scroll_target_idx {
                builder = builder.scroll_to_row(idx, Some(Align::Center));
            }

            let table = builder.header(header_h, |mut header| {
                // 1. Select All checkbox
                header.col(|ui| {
                    ui.centered_and_justified(|ui| {
                        let mut sel_all = all_visible_selected;
                        if ui
                            .checkbox(&mut sel_all, "")
                            .on_hover_text("Select all visible papers")
                            .changed()
                        {
                            toggle_select_all = Some(sel_all);
                        }
                    });
                });
                // 2. Star header
                header.col(|ui| {
                    let (_, resp) = ui.allocate_exact_size(ui.available_size(), Sense::hover());
                    resp.on_hover_text("Starred");
                });
                // 3. Read dot header
                header.col(|ui| {
                    let (_, resp) = ui.allocate_exact_size(ui.available_size(), Sense::hover());
                    resp.on_hover_text("Read status");
                });
                // 4. Authors
                header.col(|ui| {
                    if let Some(s) = sortable_header_cell(
                        ui,
                        "AUTHORS",
                        LibrarySort::AuthorAsc,
                        LibrarySort::AuthorDesc,
                        false,
                        active_sort,
                        pal,
                        "Sort by first author surname",
                    ) {
                        clicked_sort = Some(s);
                    }
                });
                // 5. Year
                header.col(|ui| {
                    if let Some(s) = sortable_header_cell(
                        ui,
                        "YEAR",
                        LibrarySort::YearAsc,
                        LibrarySort::YearDesc,
                        true,
                        active_sort,
                        pal,
                        "Sort by publication year",
                    ) {
                        clicked_sort = Some(s);
                    }
                });
                // 6. Title
                header.col(|ui| {
                    if let Some(s) = sortable_header_cell(
                        ui,
                        "TITLE",
                        LibrarySort::TitleAsc,
                        LibrarySort::TitleDesc,
                        false,
                        active_sort,
                        pal,
                        "Sort by title",
                    ) {
                        clicked_sort = Some(s);
                    }
                });
                // 7. Journal
                header.col(|ui| {
                    if let Some(s) = sortable_header_cell(
                        ui,
                        "JOURNAL",
                        LibrarySort::JournalAsc,
                        LibrarySort::JournalDesc,
                        false,
                        active_sort,
                        pal,
                        "Sort by journal",
                    ) {
                        clicked_sort = Some(s);
                    }
                });
                // 8. Added
                header.col(|ui| {
                    if let Some(s) = sortable_header_cell(
                        ui,
                        "ADDED",
                        LibrarySort::AddedAsc,
                        LibrarySort::AddedDesc,
                        true,
                        active_sort,
                        pal,
                        "Date reference was added to your library",
                    ) {
                        clicked_sort = Some(s);
                    }
                });
                // 9. Status
                header.col(|ui| {
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new("STATUS")
                            .size(10.5)
                            .strong()
                            .color(pal.text_muted),
                    );
                });
            });

            if filtered.is_empty() {
                // Consume table builder with zero-height empty body, then render full-width empty state below header
                table.body(|_| {});
                ui.add_space(48.0);
                ui.vertical_centered(|ui| {
                    icons::draw_icon(ui, Icon::Library, 26.0, pal.text_muted);
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new("No papers match this filter.")
                            .size(13.5)
                            .strong()
                            .color(pal.text_muted),
                    );
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("Add PDFs, import BibTeX/RIS, or clear your search/filter.")
                            .size(12.0)
                            .color(pal.text_muted),
                    );
                });
                return;
            }

            let selected_pid_ref = self.selected_paper_id.as_deref();
            let selected_ids_ref = &self.selected_ids;
            let search_query_ref = &self.search_query;

            table.body(|body| {
                body.heterogeneous_rows(row_heights.into_iter(), |mut row| {
                    let row_idx = row.index();
                    let paper = filtered[row_idx];
                    let fts_hit = fts_map
                        .and_then(|m| m.get(paper.paper_id.as_str()))
                        .map(|(_, h)| *h);
                    let is_selected = selected_pid_ref == Some(paper.paper_id.as_str());
                    let is_checked = selected_ids_ref.contains(&paper.paper_id);
                    let is_row_highlighted = if selected_ids_ref.is_empty() {
                        is_selected
                    } else {
                        is_checked
                    };
                    let is_open_tab =
                        paper.has_pdf && open_tab_set.contains(paper.paper_id.as_str());
                    let is_hovered = prev_hovered_row == Some(row_idx);

                    row.set_selected(is_row_highlighted);
                    row.set_hovered(is_hovered);

                    let mut interactive_clicked = false;
                    let mut child_hovered = false;

                    let paint_cell_chrome = |ui: &mut Ui| {
                        ui.visuals_mut().override_text_color = None;
                        let r = ui.max_rect();
                        ui.painter().hline(
                            r.x_range(),
                            r.bottom() - 0.5,
                            Stroke::new(1.0, row_hairline),
                        );
                    };

                    // Col 1: Bulk checkbox
                    row.col(|ui| {
                        paint_cell_chrome(ui);
                        if is_selected && !is_row_highlighted {
                            let r = ui.max_rect();
                            ui.painter().rect_filled(
                                Rect::from_min_max(r.min, pos2(r.left() + 2.5, r.bottom())),
                                CornerRadius::ZERO,
                                pal.accent,
                            );
                        }
                        ui.centered_and_justified(|ui| {
                            let mut checked = is_checked;
                            let cb_resp = ui.checkbox(&mut checked, "");
                            if cb_resp.hovered() {
                                child_hovered = true;
                            }
                            if cb_resp.changed() {
                                interactive_clicked = true;
                                row_click_events.push(RowClickEvent {
                                    paper_id: paper.paper_id.clone(),
                                    shift: shift_held,
                                    ctrl_or_cmd: ctrl_or_cmd_held,
                                    is_checkbox: true,
                                });
                            }
                        });
                    });

                    // Col 2: Star toggle
                    row.col(|ui| {
                        paint_cell_chrome(ui);
                        ui.centered_and_justified(|ui| {
                            let (star_rect, star_resp) =
                                ui.allocate_exact_size(vec2(20.0, 20.0), Sense::click());
                            let star_resp = star_resp
                                .on_hover_cursor(CursorIcon::PointingHand)
                                .on_hover_text(if paper.is_starred {
                                    "Unstar paper"
                                } else {
                                    "Star paper"
                                });
                            if star_resp.hovered() {
                                child_hovered = true;
                            }
                            let star_col = if paper.is_starred || star_resp.hovered() {
                                Color32::from_rgb(0xf5, 0x9e, 0x0b)
                            } else {
                                idle_star_col
                            };
                            let icon = if paper.is_starred {
                                Icon::StarFilled
                            } else {
                                Icon::Star
                            };
                            icons::paint_icon(
                                ui.painter(),
                                Rect::from_center_size(star_rect.center(), vec2(13.5, 13.5)),
                                icon,
                                star_col,
                            );
                            if star_resp.clicked() {
                                interactive_clicked = true;
                                actions.push(LibraryAction::ToggleStar(
                                    paper.paper_id.clone(),
                                    !paper.is_starred,
                                ));
                            }
                        });
                    });

                    // Col 3: Read/Unread dot (9px painted circle)
                    row.col(|ui| {
                        paint_cell_chrome(ui);
                        ui.centered_and_justified(|ui| {
                            let (dot_rect, dot_resp) =
                                ui.allocate_exact_size(vec2(18.0, 18.0), Sense::click());
                            let dot_resp = dot_resp
                                .on_hover_cursor(CursorIcon::PointingHand)
                                .on_hover_text(if paper.is_read {
                                    "Read (click to mark unread)"
                                } else {
                                    "Unread (click to mark read)"
                                });
                            if dot_resp.hovered() {
                                child_hovered = true;
                            }
                            let center = dot_rect.center();
                            if paper.is_read {
                                let stroke_col = if dot_resp.hovered() {
                                    pal.accent
                                } else {
                                    read_dot_stroke
                                };
                                ui.painter()
                                    .circle_stroke(center, 4.2, Stroke::new(1.5, stroke_col));
                            } else {
                                ui.painter().circle_filled(center, 4.5, pal.accent);
                            }
                            if dot_resp.clicked() {
                                interactive_clicked = true;
                                actions.push(LibraryAction::ToggleRead(
                                    paper.paper_id.clone(),
                                    !paper.is_read,
                                ));
                            }
                        });
                    });

                    // Col 4: Authors
                    let full_authors = if !paper.authors_list.is_empty() {
                        paper.authors_list.join(", ")
                    } else if !paper.authors.trim().is_empty() {
                        paper.authors.clone()
                    } else {
                        paper.filename.clone()
                    };
                    let (_, authors_cell_resp) = row.col(|ui| {
                        paint_cell_chrome(ui);
                        ui.add_space(6.0);
                        let formatted = format_library_authors(paper);
                        let (txt, col) = if formatted.is_empty() {
                            ("-".to_string(), pal.text_muted)
                        } else {
                            (formatted, pal.text_secondary)
                        };
                        ui.add(
                            egui::Label::new(RichText::new(txt).size(12.0).color(col))
                                .truncate()
                                .selectable(false),
                        );
                    });
                    if !full_authors.is_empty() {
                        authors_cell_resp.on_hover_text(full_authors);
                    }

                    // Col 5: Year
                    row.col(|ui| {
                        paint_cell_chrome(ui);
                        ui.add_space(6.0);
                        let (yr_txt, yr_col) = match paper.year {
                            Some(y) => (y.to_string(), pal.text_secondary),
                            None => ("-".to_string(), pal.text_muted),
                        };
                        ui.add(
                            egui::Label::new(RichText::new(yr_txt).size(12.0).color(yr_col))
                                .truncate()
                                .selectable(false),
                        );
                    });

                    // Col 6: Title + optional FTS snippet + compact inline badge strip
                    let title_text = if paper.title.trim().is_empty() {
                        paper.filename.as_str()
                    } else {
                        paper.title.as_str()
                    };
                    row.col(|ui| {
                        paint_cell_chrome(ui);
                        let cell_rect = ui.max_rect();
                        let inner_rect = cell_rect.shrink2(vec2(8.0, 5.0));
                        let mut cell_ui = ui.new_child(
                            egui::UiBuilder::new()
                                .max_rect(inner_rect)
                                .layout(Layout::top_down(Align::Min)),
                        );
                        cell_ui.shrink_clip_rect(inner_rect);
                        cell_ui.spacing_mut().item_spacing = vec2(4.0, 3.0);

                        let has_snippet =
                            fts_hit.is_some_and(|h| !h.search_match_snippet.is_empty());
                        let has_badges = paper_has_inline_badges(paper, fts_hit, is_open_tab);

                        // Vertically center single-line title when no snippet & no badges
                        if !has_snippet && !has_badges {
                            let v_pad = ((inner_rect.height() - 16.0) * 0.5).max(0.0);
                            cell_ui.add_space(v_pad);
                        }

                        // Line 1: Title (bold primary when unread; regular secondary when read)
                        let mut title_rt = RichText::new(title_text).size(12.5).color(
                            if paper.is_read {
                                pal.text_secondary
                            } else {
                                pal.text_primary
                            },
                        );
                        if !paper.is_read {
                            title_rt = title_rt.strong();
                        }
                        cell_ui.add(egui::Label::new(title_rt).truncate().selectable(false));

                        // Optional Line 2: Highlighted FTS5 search snippet
                        if let Some(hit) = fts_hit
                            && !hit.search_match_snippet.is_empty()
                        {
                            let job = build_highlighted_snippet_job(
                                &hit.search_match_snippet,
                                search_query_ref,
                                pal.text_muted,
                                pal.text_primary,
                            );
                            cell_ui.add(egui::Label::new(job).truncate().selectable(false));
                        }

                        // Optional Line 3: Compact inline badge strip
                        if has_badges {
                            cell_ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 4.0;

                                // FTS match source pill
                                if let Some(hit) = fts_hit
                                    && !hit.search_match_source.is_empty()
                                {
                                    let badge_label = match hit.search_match_source.as_str() {
                                        "title" => "Title match".to_string(),
                                        "authors" => "Author match".to_string(),
                                        "abstract" => "Abstract match".to_string(),
                                        "journal" => "Journal match".to_string(),
                                        "tag" => "Tag match".to_string(),
                                        "notes" => "Notes match".to_string(),
                                        "fulltext" => {
                                            if hit.search_match_count > 1 {
                                                format!("PDF text ({}x)", hit.search_match_count)
                                            } else {
                                                "PDF text".to_string()
                                            }
                                        }
                                        other => format!("Match: {other}"),
                                    };
                                    let (fg, bg) = match hit.search_match_source.as_str() {
                                        "fulltext" => (
                                            if dark {
                                                Color32::from_rgb(0x6e, 0xe7, 0xb7)
                                            } else {
                                                Color32::from_rgb(0x04, 0x78, 0x57)
                                            },
                                            Color32::from_rgba_unmultiplied(0x05, 0x96, 0x69, 34),
                                        ),
                                        "abstract" => (
                                            if dark {
                                                Color32::from_rgb(0x7d, 0xd3, 0xfc)
                                            } else {
                                                Color32::from_rgb(0x03, 0x69, 0xa1)
                                            },
                                            Color32::from_rgba_unmultiplied(0x02, 0x84, 0xc7, 32),
                                        ),
                                        _ => (pal.accent, pal.accent_soft(dark)),
                                    };
                                    compact_icon_badge(ui, None, &badge_label, fg, bg, None);
                                }

                                // Retracted red pill
                                if paper.is_retracted {
                                    let fg = if dark {
                                        Color32::from_rgb(0xfc, 0xa5, 0xa5)
                                    } else {
                                        Color32::from_rgb(0xdc, 0x26, 0x26)
                                    };
                                    let bg = Color32::from_rgba_unmultiplied(
                                        0xdc,
                                        0x26,
                                        0x26,
                                        if dark { 52 } else { 32 },
                                    );
                                    compact_icon_badge(
                                        ui,
                                        Some(Icon::AlertTriangle),
                                        "Retracted",
                                        fg,
                                        bg,
                                        None,
                                    );
                                }

                                // Published blue pill
                                if !paper.is_retracted && !paper.published_doi.is_empty() {
                                    let fg = if dark {
                                        Color32::from_rgb(0x93, 0xc5, 0xfd)
                                    } else {
                                        Color32::from_rgb(0x1d, 0x4e, 0xd8)
                                    };
                                    let bg = Color32::from_rgba_unmultiplied(
                                        0x25,
                                        0x63,
                                        0xeb,
                                        if dark { 52 } else { 30 },
                                    );
                                    compact_icon_badge(
                                        ui,
                                        Some(Icon::Sparkles),
                                        "Published",
                                        fg,
                                        bg,
                                        None,
                                    );
                                }

                                // No PDF amber pill
                                if !paper.has_pdf {
                                    let fg = if dark {
                                        Color32::from_rgb(0xfc, 0xd3, 0x4d)
                                    } else {
                                        Color32::from_rgb(0xb4, 0x53, 0x09)
                                    };
                                    let bg = Color32::from_rgba_unmultiplied(
                                        0xd9,
                                        0x77,
                                        0x06,
                                        if dark { 48 } else { 34 },
                                    );
                                    compact_icon_badge(ui, None, "No PDF", fg, bg, None);
                                }

                                // Downloading / Analyzing / Queued indigo pill
                                match paper.download_status.as_str() {
                                    "downloading" => {
                                        compact_icon_badge(
                                            ui,
                                            Some(Icon::Loader),
                                            "Downloading...",
                                            pal.accent,
                                            pal.accent_soft(dark),
                                            None,
                                        );
                                    }
                                    "analyzing" => {
                                        compact_icon_badge(
                                            ui,
                                            Some(Icon::Loader),
                                            "Analyzing...",
                                            pal.accent,
                                            pal.accent_soft(dark),
                                            None,
                                        );
                                    }
                                    "queued" => {
                                        compact_icon_badge(
                                            ui,
                                            None,
                                            "Queued",
                                            pal.text_secondary,
                                            pal.bg_subtle,
                                            Some(pal.border),
                                        );
                                    }
                                    _ => {}
                                }

                                // Open tab emerald pill
                                if is_open_tab {
                                    let fg = if dark {
                                        Color32::from_rgb(0x6e, 0xe7, 0xb7)
                                    } else {
                                        Color32::from_rgb(0x04, 0x78, 0x57)
                                    };
                                    let bg = Color32::from_rgba_unmultiplied(
                                        0x05,
                                        0x96,
                                        0x69,
                                        if dark { 48 } else { 32 },
                                    );
                                    compact_icon_badge(ui, None, "Open tab", fg, bg, None);
                                }

                                // +Supp teal pill
                                if !paper.supplement_ids.is_empty() {
                                    let supp_lbl = if paper.supplement_ids.len() == 1 {
                                        "+Supp".to_string()
                                    } else {
                                        format!("+{} Supp", paper.supplement_ids.len())
                                    };
                                    let fg = if dark {
                                        Color32::from_rgb(0x5e, 0xea, 0xd4)
                                    } else {
                                        Color32::from_rgb(0x0f, 0x76, 0x6e)
                                    };
                                    let bg = Color32::from_rgba_unmultiplied(
                                        0x0d,
                                        0x94,
                                        0x88,
                                        if dark { 48 } else { 32 },
                                    );
                                    compact_icon_badge(
                                        ui,
                                        Some(Icon::Paperclip),
                                        &supp_lbl,
                                        fg,
                                        bg,
                                        None,
                                    );
                                }

                                // Highlights count pill
                                if paper.annotation_count > 0 {
                                    let bg = if dark {
                                        Color32::from_rgb(0x1e, 0x29, 0x3b)
                                    } else {
                                        Color32::from_rgb(0xf1, 0xf5, 0xf9)
                                    };
                                    compact_icon_badge(
                                        ui,
                                        Some(Icon::Highlighter),
                                        &paper.annotation_count.to_string(),
                                        pal.text_secondary,
                                        bg,
                                        None,
                                    );
                                }

                                // Notes pill
                                if paper.has_notes {
                                    let bg = if dark {
                                        Color32::from_rgb(0x1e, 0x29, 0x3b)
                                    } else {
                                        Color32::from_rgb(0xf1, 0xf5, 0xf9)
                                    };
                                    compact_icon_badge(
                                        ui,
                                        Some(Icon::StickyNote),
                                        "Notes",
                                        pal.text_secondary,
                                        bg,
                                        None,
                                    );
                                }

                                // Up to 3 tag pills
                                for tag in paper.tags.iter().take(3) {
                                    compact_icon_badge(
                                        ui,
                                        None,
                                        tag,
                                        pal.accent,
                                        pal.accent_soft(dark),
                                        None,
                                    );
                                }
                            });
                        }
                    });

                    // Col 7: Journal
                    let (_, journal_cell_resp) = row.col(|ui| {
                        paint_cell_chrome(ui);
                        ui.add_space(6.0);
                        let (j_txt, j_col) = if paper.journal.trim().is_empty() {
                            ("-", pal.text_muted)
                        } else {
                            (paper.journal.as_str(), pal.text_secondary)
                        };
                        ui.add(
                            egui::Label::new(RichText::new(j_txt).size(12.0).color(j_col))
                                .truncate()
                                .selectable(false),
                        );
                    });
                    if !paper.journal.trim().is_empty() {
                        journal_cell_resp.on_hover_text(&paper.journal);
                    }

                    // Col 8: Added date
                    let added_fmt = format_added_date(&paper.added_at);
                    let (_, added_cell_resp) = row.col(|ui| {
                        paint_cell_chrome(ui);
                        ui.add_space(6.0);
                        let (d_txt, d_col) = match &added_fmt {
                            Some((short, _)) => (short.as_str(), pal.text_secondary),
                            None => ("-", pal.text_muted),
                        };
                        ui.add(
                            egui::Label::new(RichText::new(d_txt).size(11.5).color(d_col))
                                .truncate()
                                .selectable(false),
                        );
                    });
                    if let Some((_, full)) = added_fmt {
                        added_cell_resp.on_hover_text(format!("Added {full}"));
                    }

                    // Col 9: Status pill (.meta-pill)
                    let (_, status_cell_resp) = row.col(|ui| {
                        paint_cell_chrome(ui);
                        ui.add_space(4.0);
                        paint_status_meta_pill(ui, dark, paper);
                    });
                    let status_tip = match paper.metadata_status.as_str() {
                        "verified" => {
                            if paper.metadata_source.is_empty() {
                                "Verified metadata".to_string()
                            } else {
                                format!("Verified via {}", paper.metadata_source)
                            }
                        }
                        "manual" => "Manually edited metadata".to_string(),
                        "needs_review" => "Metadata needs review".to_string(),
                        _ if !paper.has_pdf => "No PDF attached yet".to_string(),
                        _ => "Extracted from PDF".to_string(),
                    };
                    status_cell_resp.on_hover_text(status_tip);

                    // Full-row interactions across ALL 9 columns
                    let row_resp = row.response();
                    if row_resp.hovered() || child_hovered {
                        next_hovered_row = Some(row_idx);
                    }
                    if !interactive_clicked && row_resp.clicked() {
                        row_click_events.push(RowClickEvent {
                            paper_id: paper.paper_id.clone(),
                            shift: shift_held,
                            ctrl_or_cmd: ctrl_or_cmd_held,
                            is_checkbox: false,
                        });
                    }
                    if !interactive_clicked
                        && !shift_held
                        && !ctrl_or_cmd_held
                        && row_resp.double_clicked()
                    {
                        if paper.has_pdf {
                            actions.push(LibraryAction::OpenPaper(paper.paper_id.clone()));
                        } else {
                            actions.push(LibraryAction::BulkOpenWebpages(vec![paper_online_url(
                                paper,
                            )]));
                        }
                    }
                    if row_resp.middle_clicked() && paper.has_pdf {
                        actions.push(LibraryAction::OpenPaperInSplit(paper.paper_id.clone()));
                    }

                    row_resp.context_menu(|ui| {
                        ui.set_min_width(196.0);
                        if paper.has_pdf {
                            if icon_menu_item(ui, pal, Icon::BookOpen, "Open in Reader", None) {
                                actions.push(LibraryAction::OpenPaper(paper.paper_id.clone()));
                                ui.close();
                            }
                            if icon_menu_item(ui, pal, Icon::Columns, "Open in Split View", None) {
                                actions
                                    .push(LibraryAction::OpenPaperInSplit(paper.paper_id.clone()));
                                ui.close();
                            }
                        } else if icon_menu_item(ui, pal, Icon::Download, "Download OA PDF", None) {
                            actions.push(LibraryAction::DownloadOa(paper.paper_id.clone()));
                            ui.close();
                        }
                        if icon_menu_item(ui, pal, Icon::ExternalLink, "Open Online", None) {
                            actions.push(LibraryAction::BulkOpenWebpages(vec![paper_online_url(
                                paper,
                            )]));
                            ui.close();
                        }
                        if icon_menu_item(ui, pal, Icon::Globe, "Verify Online", None) {
                            actions.push(LibraryAction::VerifyMetadata(paper.paper_id.clone()));
                            ui.close();
                        }
                        if icon_menu_item(ui, pal, Icon::Network, "Focus Citation Graph", None) {
                            actions.push(LibraryAction::OpenCitationGraph(Some(
                                paper.paper_id.clone(),
                            )));
                            ui.close();
                        }
                        ui.separator();
                        let style_short = get_style_info(default_citation_style).name;
                        let cite_label = format!("Copy Reference ({style_short})");
                        if icon_menu_item(ui, pal, Icon::Copy, &cite_label, None) {
                            let (_, plain) = format_bibliography_entry(
                                paper,
                                default_citation_style,
                                None,
                                "",
                            );
                            copy_to_clipboard(&plain);
                            actions.push(LibraryAction::CopyText(plain));
                            ui.close();
                        }
                        if icon_menu_item(ui, pal, Icon::Copy, "Copy In-Text Citation", None) {
                            let (_, plain) = format_intext_citation_list(
                                std::slice::from_ref(paper),
                                default_citation_style,
                            );
                            copy_to_clipboard(&plain);
                            actions.push(LibraryAction::CopyText(plain));
                            ui.close();
                        }
                        if icon_menu_item(ui, pal, Icon::Copy, "Copy BibTeX", None) {
                            let bib = format_paper_bibtex(paper);
                            copy_to_clipboard(&bib);
                            actions.push(LibraryAction::CopyText(bib));
                            ui.close();
                        }
                        if icon_menu_item(ui, pal, Icon::Copy, "Copy RIS", None) {
                            let ris = format_paper_ris(paper);
                            copy_to_clipboard(&ris);
                            actions.push(LibraryAction::CopyText(ris));
                            ui.close();
                        }
                        ui.separator();
                        if icon_menu_item(
                            ui,
                            pal,
                            if paper.is_read {
                                Icon::EyeOff
                            } else {
                                Icon::Check
                            },
                            if paper.is_read {
                                "Mark as Unread"
                            } else {
                                "Mark as Read"
                            },
                            None,
                        ) {
                            actions.push(LibraryAction::ToggleRead(
                                paper.paper_id.clone(),
                                !paper.is_read,
                            ));
                            ui.close();
                        }
                        if icon_menu_item(
                            ui,
                            pal,
                            if paper.is_starred {
                                Icon::Star
                            } else {
                                Icon::StarFilled
                            },
                            if paper.is_starred {
                                "Unstar Paper"
                            } else {
                                "Star Paper"
                            },
                            None,
                        ) {
                            actions.push(LibraryAction::ToggleStar(
                                paper.paper_id.clone(),
                                !paper.is_starred,
                            ));
                            ui.close();
                        }
                        ui.separator();
                        if icon_menu_item(
                            ui,
                            pal,
                            Icon::Trash,
                            "Delete Paper",
                            Some(pal.danger),
                        ) {
                            actions.push(LibraryAction::DeletePaper(paper.paper_id.clone(), true));
                            ui.close();
                        }
                    });
                });
            });
        });

        // Apply deferred state mutations outside TableBuilder borrows
        self.hovered_table_row = next_hovered_row;
        if let Some(sel_all) = toggle_select_all {
            self.bulk_confirm_delete = false;
            self.bulk_confirm_open_web = false;
            if sel_all {
                for p in filtered {
                    self.selected_ids.insert(p.paper_id.clone());
                }
                if self.selection_anchor_id.is_none()
                    && let Some(first) = filtered.first()
                {
                    self.selection_anchor_id = Some(first.paper_id.clone());
                }
            } else {
                for p in filtered {
                    self.selected_ids.remove(&p.paper_id);
                }
                if self.selected_ids.is_empty() {
                    self.selection_anchor_id = None;
                }
            }
        }
        if let Some(next_sort) = clicked_sort {
            self.sort = next_sort;
            if has_fts {
                self.override_relevance_sort = true;
            }
        }
        if !row_click_events.is_empty() {
            let visible_order: Vec<String> =
                filtered.iter().map(|p| p.paper_id.clone()).collect();
            for ev in row_click_events {
                self.handle_row_selection(
                    &ev.paper_id,
                    &visible_order,
                    ev.shift,
                    ev.ctrl_or_cmd,
                    ev.is_checkbox,
                );
            }
        }
    }

    /* ==================== RIGHT PAPER DETAILS INSPECTOR ==================== */

    #[allow(clippy::too_many_arguments)]
    fn show_inspector(
        &mut self,
        ui: &mut Ui,
        dark: bool,
        pal: LitPalette,
        panel_w: f32,
        now: f64,
        selected_paper: Option<&PaperSummary>,
        all_papers: &[PaperSummary],
        collections: &[CollectionItem],
        open_tab_set: &HashSet<&str>,
        actions: &mut Vec<LibraryAction>,
    ) {
        ui.spacing_mut().item_spacing.y = 0.0;

        let Some(paper) = selected_paper else {
            ui.add_space(44.0);
            Frame::NONE
                .inner_margin(Margin::symmetric(20, 0))
                .show(ui, |ui| {
                    ui.set_max_width((panel_w - 40.0).max(160.0));
                    ui.vertical_centered(|ui| {
                        icons::draw_icon(ui, Icon::FileText, 24.0, pal.text_muted);
                        ui.add_space(8.0);
                        ui.add(
                            egui::Label::new(
                                RichText::new(
                                    "Select a paper to inspect metadata, tags, files & supplements.",
                                )
                                .size(12.5)
                                .color(pal.text_muted),
                            )
                            .wrap(),
                        );
                    });
                });
            return;
        };

        let accent_hover = if dark {
            Color32::from_rgb(0x63, 0x66, 0xf1)
        } else {
            Color32::from_rgb(0x43, 0x38, 0xca)
        };

        // ---- 1. Inspector Header Action Bar (padding: 10px 12px, bg_subtle, bottom hairline) ----
        let hdr_resp = Frame::NONE
            .fill(pal.bg_subtle)
            .inner_margin(Margin::symmetric(12, 10))
            .show(ui, |ui| {
                let hdr_w = (panel_w - 24.0).max(160.0);
                ui.set_min_width(hdr_w);
                ui.set_max_width(hdr_w);

                ui.allocate_ui_with_layout(
                    vec2(hdr_w, 28.0),
                    Layout::right_to_left(Align::Center),
                    |ui| {
                        ui.spacing_mut().item_spacing.x = 5.0;

                        // Delete icon-only button (red hover)
                        let del_open = self.confirm_delete_paper_id.as_deref()
                            == Some(paper.paper_id.as_str());
                        if danger_icon_only_button(
                            ui,
                            pal,
                            Icon::Trash,
                            vec2(28.0, 28.0),
                            del_open,
                            "Delete reference from library",
                        )
                        .clicked()
                        {
                            self.confirm_delete_paper_id = if del_open {
                                None
                            } else {
                                Some(paper.paper_id.clone())
                            };
                        }

                        // Graph icon-only button
                        if icons::icon_only_colored(
                            ui,
                            Icon::Network,
                            vec2(28.0, 28.0),
                            pal.text_secondary,
                            pal.bg_surface,
                            Stroke::new(1.0, pal.border_strong),
                            "Explore Citation Network Graph for this paper",
                        )
                        .clicked()
                        {
                            actions.push(LibraryAction::OpenCitationGraph(Some(
                                paper.paper_id.clone(),
                            )));
                        }

                        // BibTeX copy button (full label >= 318px inner, icon-only if ultra-narrow)
                        let bib_copied = self
                            .copied_label_until
                            .as_ref()
                            .is_some_and(|(k, _)| k == "bib");
                        let bib_clicked = if hdr_w >= 312.0 {
                            icons::icon_button_styled(
                                ui,
                                if bib_copied { Icon::Check } else { Icon::Copy },
                                if bib_copied { "Copied" } else { "BibTeX" },
                                28.0,
                                12.0,
                                pal.bg_surface,
                                if bib_copied {
                                    pal.panel
                                } else {
                                    pal.text_primary
                                },
                                Stroke::new(1.0, pal.border_strong),
                                false,
                            )
                            .on_hover_text("Copy BibTeX citation")
                            .clicked()
                        } else {
                            icons::icon_only_colored(
                                ui,
                                if bib_copied { Icon::Check } else { Icon::Copy },
                                vec2(28.0, 28.0),
                                if bib_copied {
                                    pal.panel
                                } else {
                                    pal.text_secondary
                                },
                                pal.bg_surface,
                                Stroke::new(1.0, pal.border_strong),
                                "Copy BibTeX citation",
                            )
                            .clicked()
                        };
                        if bib_clicked {
                            let bib = format_paper_bibtex(paper);
                            copy_to_clipboard(&bib);
                            self.copied_label_until = Some(("bib".to_string(), now + 1.8));
                            actions.push(LibraryAction::CopyText(bib));
                        }

                        // Online (when has_pdf) or Download PDF (when !has_pdf)
                        if paper.has_pdf {
                            let online_clicked = if hdr_w >= 332.0 {
                                icons::icon_button_styled(
                                    ui,
                                    Icon::ExternalLink,
                                    "Online",
                                    28.0,
                                    12.0,
                                    pal.bg_surface,
                                    pal.text_primary,
                                    Stroke::new(1.0, pal.border_strong),
                                    false,
                                )
                                .on_hover_text("Open paper webpage online")
                                .clicked()
                            } else {
                                icons::icon_only_colored(
                                    ui,
                                    Icon::ExternalLink,
                                    vec2(28.0, 28.0),
                                    pal.text_secondary,
                                    pal.bg_surface,
                                    Stroke::new(1.0, pal.border_strong),
                                    "Open paper webpage online",
                                )
                                .clicked()
                            };
                            if online_clicked {
                                actions.push(LibraryAction::BulkOpenWebpages(vec![
                                    paper_online_url(paper),
                                ]));
                            }
                        } else {
                            let dl_clicked = if hdr_w >= 336.0 {
                                icons::icon_button_styled(
                                    ui,
                                    Icon::Download,
                                    "Get PDF",
                                    28.0,
                                    12.0,
                                    pal.bg_surface,
                                    pal.text_primary,
                                    Stroke::new(1.0, pal.border_strong),
                                    false,
                                )
                                .on_hover_text("Attempt Open-Access PDF download")
                                .clicked()
                            } else {
                                icons::icon_only_colored(
                                    ui,
                                    Icon::Download,
                                    vec2(28.0, 28.0),
                                    pal.text_secondary,
                                    pal.bg_surface,
                                    Stroke::new(1.0, pal.border_strong),
                                    "Attempt Open-Access PDF download",
                                )
                                .clicked()
                            };
                            if dl_clicked {
                                actions.push(LibraryAction::DownloadOa(paper.paper_id.clone()));
                            }
                        }

                        // Primary CTA fills remaining left width (ZERO overflow!)
                        let cta_w = ui.available_width().max(56.0);
                        if paper.has_pdf {
                            let is_open = open_tab_set.contains(paper.paper_id.as_str());
                            let cta_lbl = if is_open {
                                if cta_w >= 92.0 {
                                    "Go to Tab"
                                } else {
                                    "Tab"
                                }
                            } else if cta_w >= 122.0 {
                                "Open in Reader"
                            } else {
                                "Reader"
                            };
                            if full_width_icon_button(
                                ui,
                                cta_w,
                                28.0,
                                Icon::BookOpen,
                                cta_lbl,
                                pal.accent,
                                accent_hover,
                                Color32::WHITE,
                                Stroke::NONE,
                            )
                            .on_hover_text("Open paper in Reader")
                            .clicked()
                            {
                                actions.push(LibraryAction::OpenPaper(paper.paper_id.clone()));
                            }
                        } else {
                            let cta_lbl = if cta_w >= 104.0 {
                                "Open Online"
                            } else {
                                "Online"
                            };
                            if full_width_icon_button(
                                ui,
                                cta_w,
                                28.0,
                                Icon::ExternalLink,
                                cta_lbl,
                                pal.accent,
                                accent_hover,
                                Color32::WHITE,
                                Stroke::NONE,
                            )
                            .on_hover_text("Open article webpage in browser")
                            .clicked()
                            {
                                actions.push(LibraryAction::BulkOpenWebpages(vec![
                                    paper_online_url(paper),
                                ]));
                            }
                        }
                    },
                );
            });
        ui.painter().hline(
            hdr_resp.response.rect.x_range(),
            hdr_resp.response.rect.bottom() - 0.5,
            Stroke::new(1.0, pal.border),
        );

        // ---- 2. Inline Confirmation / Alert Banners (width strictly clamped to panel_w) ----
        let banner_inner_w = (panel_w - 24.0).max(160.0);

        if self.confirm_delete_paper_id.as_deref() == Some(paper.paper_id.as_str()) {
            let del_bar = Frame::NONE
                .fill(Color32::from_rgba_unmultiplied(
                    pal.danger.r(),
                    pal.danger.g(),
                    pal.danger.b(),
                    if dark { 38 } else { 24 },
                ))
                .inner_margin(Margin::symmetric(12, 8))
                .show(ui, |ui| {
                    ui.set_min_width(banner_inner_w);
                    ui.set_max_width(banner_inner_w);
                    ui.spacing_mut().item_spacing = vec2(6.0, 5.0);
                    let files_cnt = usize::from(paper.has_pdf) + paper.supplement_ids.len();
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!(
                                "Delete this reference{}?",
                                if files_cnt > 0 {
                                    format!(
                                        " and {files_cnt} PDF file{}",
                                        if files_cnt == 1 { "" } else { "s" }
                                    )
                                } else {
                                    String::new()
                                }
                            ))
                            .size(12.0)
                            .strong()
                            .color(pal.text_primary),
                        )
                        .wrap(),
                    );
                    ui.horizontal_wrapped(|ui| {
                        if icons::icon_button_styled(
                            ui,
                            Icon::Trash,
                            "Delete Permanently",
                            25.0,
                            11.5,
                            pal.danger,
                            Color32::WHITE,
                            Stroke::NONE,
                            false,
                        )
                        .clicked()
                        {
                            actions.push(LibraryAction::DeletePaper(paper.paper_id.clone(), true));
                            self.confirm_delete_paper_id = None;
                        }
                        if ui.button("Cancel").clicked() {
                            self.confirm_delete_paper_id = None;
                        }
                    });
                });
            ui.painter().hline(
                del_bar.response.rect.x_range(),
                del_bar.response.rect.bottom() - 0.5,
                Stroke::new(1.0, pal.danger.gamma_multiply(0.45)),
            );
        }

        if paper.is_retracted {
            let ret_bar = Frame::NONE
                .fill(Color32::from_rgba_unmultiplied(
                    0xdc,
                    0x26,
                    0x26,
                    if dark { 42 } else { 22 },
                ))
                .inner_margin(Margin::symmetric(12, 8))
                .show(ui, |ui| {
                    ui.set_min_width(banner_inner_w);
                    ui.set_max_width(banner_inner_w);
                    ui.spacing_mut().item_spacing = vec2(6.0, 3.0);
                    ui.horizontal(|ui| {
                        icons::draw_icon(ui, Icon::AlertTriangle, 13.5, pal.danger);
                        ui.label(
                            RichText::new("Retracted Publication")
                                .size(12.0)
                                .strong()
                                .color(pal.danger),
                        );
                    });
                    ui.add(
                        egui::Label::new(
                            RichText::new(if paper.retraction_note.is_empty() {
                                "Flagged as retracted in OpenAlex/CrossRef. Verify before citing."
                            } else {
                                paper.retraction_note.as_str()
                            })
                            .size(11.5)
                            .color(pal.text_secondary),
                        )
                        .wrap(),
                    );
                });
            ui.painter().hline(
                ret_bar.response.rect.x_range(),
                ret_bar.response.rect.bottom() - 0.5,
                Stroke::new(1.0, pal.danger.gamma_multiply(0.4)),
            );
        }

        if !paper.is_retracted && !paper.published_doi.is_empty() {
            let pub_bar = Frame::NONE
                .fill(Color32::from_rgba_unmultiplied(
                    0x0d,
                    0x94,
                    0x88,
                    if dark { 38 } else { 22 },
                ))
                .inner_margin(Margin::symmetric(12, 8))
                .show(ui, |ui| {
                    ui.set_min_width(banner_inner_w);
                    ui.set_max_width(banner_inner_w);
                    ui.spacing_mut().item_spacing = vec2(6.0, 4.0);
                    ui.allocate_ui_with_layout(
                        vec2(banner_inner_w, 18.0),
                        Layout::right_to_left(Align::Center),
                        |ui| {
                            if icons::close_x_button(
                                ui,
                                18.0,
                                "Dismiss published version alert",
                            )
                            .clicked()
                            {
                                actions.push(LibraryAction::DismissPublishedAlert(
                                    paper.paper_id.clone(),
                                ));
                            }
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                icons::draw_icon(ui, Icon::Sparkles, 13.0, pal.supp);
                                ui.add(
                                    egui::Label::new(
                                        RichText::new("Published version available")
                                            .size(12.0)
                                            .strong()
                                            .color(pal.text_primary),
                                    )
                                    .truncate(),
                                );
                            });
                        },
                    );
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!(
                                "{}{} - {}",
                                paper.published_journal,
                                paper
                                    .published_year
                                    .map(|y| format!(" ({y})"))
                                    .unwrap_or_default(),
                                paper.published_doi
                            ))
                            .size(11.0)
                            .color(pal.text_secondary),
                        )
                        .wrap(),
                    );
                    if icons::icon_button_styled(
                        ui,
                        Icon::Sparkles,
                        "Upgrade Metadata",
                        24.0,
                        11.5,
                        pal.supp,
                        Color32::WHITE,
                        Stroke::NONE,
                        false,
                    )
                    .clicked()
                    {
                        actions.push(LibraryAction::UpgradePreprintToPublished(
                            paper.paper_id.clone(),
                        ));
                    }
                });
            ui.painter().hline(
                pub_bar.response.rect.x_range(),
                pub_bar.response.rect.bottom() - 0.5,
                Stroke::new(1.0, pal.supp.gamma_multiply(0.4)),
            );
        }

        // ---- 3. Inspector Sub-Tabs (Details | Files (N)) ----
        let files_count = usize::from(paper.has_pdf) + paper.supplement_ids.len();
        let files_tab_lbl = if files_count > 0 {
            format!("Files ({files_count})")
        } else {
            "Files".to_string()
        };

        let (tabs_rect, _) = ui.allocate_exact_size(vec2(panel_w, 34.0), Sense::hover());
        ui.painter()
            .rect_filled(tabs_rect, CornerRadius::ZERO, pal.bg_subtle);
        ui.painter().hline(
            tabs_rect.x_range(),
            tabs_rect.bottom() - 0.5,
            Stroke::new(1.0, pal.border),
        );

        let half_tab_w = panel_w * 0.5;
        let tab_specs = [
            (
                InspectorTab::Details,
                "Details",
                Rect::from_min_size(tabs_rect.min, vec2(half_tab_w, 34.0)),
                "insp_tab_details",
            ),
            (
                InspectorTab::Files,
                files_tab_lbl.as_str(),
                Rect::from_min_size(
                    pos2(tabs_rect.min.x + half_tab_w, tabs_rect.min.y),
                    vec2(panel_w - half_tab_w, 34.0),
                ),
                "insp_tab_files",
            ),
        ];
        for (tab_kind, tab_label, tab_rect, id_salt) in tab_specs {
            let active = self.inspector_tab == tab_kind;
            let resp = ui
                .interact(tab_rect, ui.id().with(id_salt), Sense::click())
                .on_hover_cursor(CursorIcon::PointingHand);
            let txt_col = if active {
                pal.accent
            } else if resp.hovered() {
                pal.text_primary
            } else {
                pal.text_secondary
            };
            ui.painter().text(
                tab_rect.center(),
                Align2::CENTER_CENTER,
                tab_label,
                FontId::proportional(12.0),
                txt_col,
            );
            if active {
                ui.painter().rect_filled(
                    Rect::from_min_max(
                        pos2(tab_rect.left() + 12.0, tab_rect.bottom() - 2.0),
                        pos2(tab_rect.right() - 12.0, tab_rect.bottom()),
                    ),
                    CornerRadius::ZERO,
                    pal.accent,
                );
            }
            if resp.clicked() {
                self.inspector_tab = tab_kind;
            }
        }

        // ---- 4. Scrollable Inspector Body (STRICT width clamp accounting for solid scrollbar -> ZERO overflow!) ----
        let scroll_bar_w = ui.spacing().scroll.allocated_width();
        ScrollArea::vertical()
            .id_salt("lit_library_inspector_scroll_v2")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let scroll_avail_w = (panel_w - scroll_bar_w - 2.0)
                    .min(ui.available_width())
                    .floor()
                    .max(160.0);
                Frame::NONE
                    .inner_margin(Margin::same(12))
                    .show(ui, |ui| {
                        let inner_w = (scroll_avail_w - 24.0).max(140.0);
                        ui.set_max_width(inner_w);
                        ui.spacing_mut().item_spacing = vec2(6.0, 5.0);

                        match self.inspector_tab {
                            InspectorTab::Details => {
                                self.show_inspector_details(
                                    ui,
                                    dark,
                                    pal,
                                    inner_w,
                                    paper,
                                    collections,
                                    actions,
                                );
                            }
                            InspectorTab::Files => {
                                self.show_inspector_files(
                                    ui,
                                    dark,
                                    pal,
                                    inner_w,
                                    paper,
                                    all_papers,
                                    actions,
                                );
                            }
                        }
                    });
            });
    }

    #[allow(clippy::too_many_arguments)]
    fn show_inspector_details(
        &mut self,
        ui: &mut Ui,
        dark: bool,
        pal: LitPalette,
        inner_w: f32,
        paper: &PaperSummary,
        collections: &[CollectionItem],
        actions: &mut Vec<LibraryAction>,
    ) {
        // ---- Verification status card (.lib-verify-card) ----
        Frame::new()
            .fill(pal.bg_subtle)
            .stroke(Stroke::new(1.0, pal.border))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(Margin::symmetric(10, 8))
            .show(ui, |ui| {
                let card_w = (inner_w - 20.0).max(140.0);
                ui.set_min_width(card_w);
                ui.set_max_width(card_w);

                ui.allocate_ui_with_layout(
                    vec2(card_w, 24.0),
                    Layout::right_to_left(Align::Center),
                    |ui| {
                        if icons::icon_button_styled(
                            ui,
                            Icon::Globe,
                            "Verify",
                            24.0,
                            11.5,
                            pal.bg_surface,
                            pal.text_primary,
                            Stroke::new(1.0, pal.border_strong),
                            false,
                        )
                        .on_hover_text("Look up exact metadata via CrossRef & OpenAlex")
                        .clicked()
                        {
                            actions.push(LibraryAction::VerifyMetadata(paper.paper_id.clone()));
                        }

                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 5.0;
                            let (ic, txt, fg) = match paper.metadata_status.as_str() {
                                "verified" => (
                                    Some(Icon::CheckCircle),
                                    if paper.metadata_source.is_empty() {
                                        "Verified".to_string()
                                    } else {
                                        format!("Verified ({})", paper.metadata_source)
                                    },
                                    if dark {
                                        Color32::from_rgb(0x6e, 0xe7, 0xb7)
                                    } else {
                                        Color32::from_rgb(0x04, 0x78, 0x57)
                                    },
                                ),
                                "manual" => (
                                    Some(Icon::Edit),
                                    "Manually edited".to_string(),
                                    pal.accent,
                                ),
                                "needs_review" => (
                                    Some(Icon::AlertCircle),
                                    "Needs review".to_string(),
                                    pal.warning,
                                ),
                                _ => (None, "Extracted from PDF".to_string(), pal.text_muted),
                            };
                            if let Some(icon) = ic {
                                icons::draw_icon(ui, icon, 12.5, fg);
                            }
                            ui.add(
                                egui::Label::new(RichText::new(txt).size(11.5).strong().color(fg))
                                    .truncate(),
                            );
                        });
                    },
                );
            });

        ui.add_space(6.0);

        // ---- Editable Metadata Form ----
        let input_full_w = (inner_w - 8.0).max(100.0);
        if let Some(draft) = &mut self.draft {
            // Title (3 rows)
            field_label(ui, pal, "TITLE");
            if ui
                .add(
                    TextEdit::multiline(&mut draft.title)
                        .desired_rows(3)
                        .desired_width(input_full_w),
                )
                .changed()
            {
                draft.dirty = true;
            }
            ui.add_space(5.0);

            // Authors (dynamic rows so all authors are comfortably visible)
            field_label(ui, pal, "AUTHORS (SEPARATE WITH ; )");
            let author_rows = (draft.authors_text.chars().count() / 34 + 1).clamp(2, 6);
            if ui
                .add(
                    TextEdit::multiline(&mut draft.authors_text)
                        .desired_rows(author_rows)
                        .desired_width(input_full_w),
                )
                .changed()
            {
                draft.dirty = true;
            }
            ui.add_space(5.0);

            // Journal (1 line)
            field_label(ui, pal, "JOURNAL");
            if ui
                .add(TextEdit::singleline(&mut draft.journal).desired_width(input_full_w))
                .changed()
            {
                draft.dirty = true;
            }
            ui.add_space(5.0);

            // 4-column metadata grid (Year | Vol | Issue | Pages) — strictly computed from inner_w!
            let gap4 = if inner_w < 220.0 { 4.0 } else { 6.0 };
            let col4_w = ((inner_w - gap4 * 3.0) / 4.0).floor().max(32.0);
            let col4_input_w = (col4_w - 8.0).max(24.0);
            egui::Grid::new("lit_meta_grid_1")
                .num_columns(4)
                .striped(false)
                .spacing(vec2(gap4, 3.0))
                .min_col_width(col4_w)
                .max_col_width(col4_w)
                .show(ui, |ui| {
                    field_label(ui, pal, "YEAR");
                    field_label(ui, pal, "VOL");
                    field_label(ui, pal, "ISSUE");
                    field_label(ui, pal, "PAGES");
                    ui.end_row();

                    if ui
                        .add(TextEdit::singleline(&mut draft.year).desired_width(col4_input_w))
                        .changed()
                    {
                        draft.dirty = true;
                    }
                    if ui
                        .add(TextEdit::singleline(&mut draft.volume).desired_width(col4_input_w))
                        .changed()
                    {
                        draft.dirty = true;
                    }
                    if ui
                        .add(TextEdit::singleline(&mut draft.issue).desired_width(col4_input_w))
                        .changed()
                    {
                        draft.dirty = true;
                    }
                    if ui
                        .add(TextEdit::singleline(&mut draft.pages).desired_width(col4_input_w))
                        .changed()
                    {
                        draft.dirty = true;
                    }
                    ui.end_row();
                });

            ui.add_space(5.0);

            // DOI with right-aligned Open icon button
            ui.allocate_ui_with_layout(
                vec2(inner_w, 18.0),
                Layout::right_to_left(Align::Center),
                |ui| {
                    if !draft.doi.trim().is_empty()
                        && icons::icon_button_styled(
                            ui,
                            Icon::ExternalLink,
                            "Open",
                            18.0,
                            10.5,
                            Color32::TRANSPARENT,
                            pal.accent,
                            Stroke::NONE,
                            true,
                        )
                        .on_hover_text("Open DOI in browser")
                        .clicked()
                    {
                        actions.push(LibraryAction::BulkOpenWebpages(vec![paper_online_url(
                            paper,
                        )]));
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        field_label(ui, pal, "DOI");
                    });
                },
            );
            if ui
                .add(TextEdit::singleline(&mut draft.doi).desired_width(input_full_w))
                .changed()
            {
                draft.dirty = true;
            }

            ui.add_space(5.0);

            // 3-column ID grid (PMID | PMCID | arXiv) — strictly computed from inner_w!
            let gap3 = if inner_w < 220.0 { 4.0 } else { 6.0 };
            let col3_w = ((inner_w - gap3 * 2.0) / 3.0).floor().max(44.0);
            let col3_input_w = (col3_w - 8.0).max(34.0);
            egui::Grid::new("lit_meta_grid_ids")
                .num_columns(3)
                .striped(false)
                .spacing(vec2(gap3, 3.0))
                .min_col_width(col3_w)
                .max_col_width(col3_w)
                .show(ui, |ui| {
                    field_label(ui, pal, "PMID");
                    field_label(ui, pal, "PMCID");
                    field_label(ui, pal, "ARXIV");
                    ui.end_row();

                    if ui
                        .add(TextEdit::singleline(&mut draft.pmid).desired_width(col3_input_w))
                        .changed()
                    {
                        draft.dirty = true;
                    }
                    if ui
                        .add(TextEdit::singleline(&mut draft.pmcid).desired_width(col3_input_w))
                        .changed()
                    {
                        draft.dirty = true;
                    }
                    if ui
                        .add(TextEdit::singleline(&mut draft.arxiv_id).desired_width(col3_input_w))
                        .changed()
                    {
                        draft.dirty = true;
                    }
                    ui.end_row();
                });

            if let Some(cites) = paper.citation_count {
                ui.add_space(5.0);
                Frame::new()
                    .fill(pal.bg_subtle)
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::symmetric(8, 5))
                    .show(ui, |ui| {
                        let stat_w = (inner_w - 16.0).max(120.0);
                        ui.set_min_width(stat_w);
                        ui.set_max_width(stat_w);
                        ui.add(
                            egui::Label::new(
                                RichText::new(format!("Cited by {cites}"))
                                    .size(11.5)
                                    .color(pal.text_secondary),
                            )
                            .truncate(),
                        );
                    });
            }

            ui.add_space(5.0);

            // Abstract (4 rows)
            field_label(ui, pal, "ABSTRACT");
            if ui
                .add(
                    TextEdit::multiline(&mut draft.abstract_text)
                        .hint_text("Verify online to fetch abstract, or enter manually...")
                        .desired_rows(4)
                        .desired_width(input_full_w),
                )
                .changed()
            {
                draft.dirty = true;
            }

            if draft.dirty {
                ui.add_space(7.0);
                let btn_gap = 6.0;
                let discard_w = if inner_w < 220.0 { 62.0 } else { 72.0 };
                let save_w = (inner_w - discard_w - btn_gap).max(80.0);
                let save_lbl = if save_w >= 165.0 {
                    "Save Metadata Changes"
                } else {
                    "Save Changes"
                };
                let accent_hover = if dark {
                    Color32::from_rgb(0x63, 0x66, 0xf1)
                } else {
                    Color32::from_rgb(0x43, 0x38, 0xca)
                };
                ui.allocate_ui_with_layout(
                    vec2(inner_w, 30.0),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.spacing_mut().item_spacing.x = btn_gap;
                        if full_width_icon_button(
                            ui,
                            save_w,
                            30.0,
                            Icon::Save,
                            save_lbl,
                            pal.accent,
                            accent_hover,
                            Color32::WHITE,
                            Stroke::NONE,
                        )
                        .clicked()
                        {
                            let update = draft.to_update(&paper.filename);
                            draft.dirty = false;
                            actions.push(LibraryAction::UpdateMetadata(
                                paper.paper_id.clone(),
                                update,
                            ));
                        }
                        if ui
                            .add_sized(
                                vec2(discard_w, 30.0),
                                egui::Button::new(RichText::new("Discard").size(12.0)),
                            )
                            .clicked()
                        {
                            *draft = MetadataDraft::from_paper(paper);
                        }
                    },
                );
            }
        }

        // ---- Tags section (ZERO overflow right-to-left Add row!) ----
        ui.add_space(8.0);
        draw_hairline(ui, inner_w, pal.border);
        ui.add_space(6.0);
        field_label(ui, pal, "TAGS");

        if !paper.tags.is_empty() {
            let mut remove_tag: Option<String> = None;
            ui.horizontal_wrapped(|ui| {
                ui.set_max_width(inner_w);
                ui.spacing_mut().item_spacing = vec2(5.0, 5.0);
                for t in &paper.tags {
                    Frame::new()
                        .fill(pal.accent_soft(dark))
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(Margin::symmetric(8, 2))
                        .show(ui, |ui| {
                            ui.set_max_width((inner_w - 20.0).max(60.0));
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 4.0;
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(t)
                                            .size(11.5)
                                            .strong()
                                            .color(pal.accent),
                                    )
                                    .truncate(),
                                );
                                if icons::close_x_button(ui, 15.0, "Remove tag").clicked() {
                                    remove_tag = Some(t.clone());
                                }
                            });
                        });
                }
            });
            if let Some(tag_to_rm) = remove_tag {
                let next: Vec<String> = paper
                    .tags
                    .iter()
                    .filter(|t| *t != &tag_to_rm)
                    .cloned()
                    .collect();
                actions.push(LibraryAction::SetTags(paper.paper_id.clone(), next));
            }
            ui.add_space(4.0);
        }

        // Tags "+ Add" row: right_to_left layout guarantees exact fit inside inner_w with 0.0px overflow!
        ui.allocate_ui_with_layout(
            vec2(inner_w, 26.0),
            Layout::right_to_left(Align::Center),
            |ui| {
                ui.set_max_width(inner_w);
                ui.spacing_mut().item_spacing.x = 6.0;
                let add_clicked = icons::icon_button_styled(
                    ui,
                    Icon::Plus,
                    "Add",
                    26.0,
                    11.5,
                    pal.bg_subtle,
                    pal.text_primary,
                    Stroke::new(1.0, pal.border_strong),
                    false,
                )
                .clicked();
                let field_w = (ui.available_width() - 8.0).max(52.0);
                let resp = ui.add(
                    TextEdit::singleline(&mut self.tag_input)
                        .hint_text("Add tag...")
                        .desired_width(field_w),
                );
                let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                if (add_clicked || enter) && !self.tag_input.trim().is_empty() {
                    let new_tag = self.tag_input.trim().to_string();
                    self.tag_input.clear();
                    let mut next = paper.tags.clone();
                    if !next.iter().any(|t| t.eq_ignore_ascii_case(&new_tag)) {
                        next.push(new_tag);
                        actions.push(LibraryAction::SetTags(paper.paper_id.clone(), next));
                    }
                }
            },
        );

        // ---- Collections assignment (always truncated cleanly inside inner_w) ----
        if !collections.is_empty() {
            ui.add_space(8.0);
            draw_hairline(ui, inner_w, pal.border);
            ui.add_space(6.0);
            field_label(ui, pal, "COLLECTIONS");
            for col in collections {
                let mut member = paper.collection_ids.iter().any(|id| id == &col.id);
                let col_color = parse_hex_color(&col.color);
                ui.allocate_ui_with_layout(
                    vec2(inner_w, 22.0),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.set_max_width(inner_w);
                        ui.spacing_mut().item_spacing.x = 6.0;
                        let cb_changed = ui.checkbox(&mut member, "").changed();
                        icons::draw_icon(ui, Icon::Folder, 12.5, col_color);
                        let lbl_resp = ui.add(
                            egui::Label::new(
                                RichText::new(&col.name)
                                    .size(12.5)
                                    .color(pal.text_primary),
                            )
                            .truncate()
                            .sense(Sense::click()),
                        );
                        if lbl_resp.clicked() {
                            member = !member;
                        }
                        if cb_changed || lbl_resp.clicked() {
                            let mut next = paper.collection_ids.clone();
                            if member {
                                if !next.iter().any(|id| id == &col.id) {
                                    next.push(col.id.clone());
                                }
                            } else {
                                next.retain(|id| id != &col.id);
                            }
                            actions
                                .push(LibraryAction::SetCollections(paper.paper_id.clone(), next));
                        }
                    },
                );
            }
        }

        // ---- Associated PDFs quick summary + Manage files link (NO duplicated file buttons!) ----
        ui.add_space(8.0);
        draw_hairline(ui, inner_w, pal.border);
        ui.add_space(6.0);
        field_label(ui, pal, "ASSOCIATED PDFS");

        let summary_str = format!(
            "{}{}",
            if paper.has_pdf {
                "1 main PDF"
            } else {
                "No main PDF"
            },
            if !paper.supplement_ids.is_empty() {
                format!(
                    " - {} supplement{}",
                    paper.supplement_ids.len(),
                    if paper.supplement_ids.len() == 1 {
                        ""
                    } else {
                        "s"
                    }
                )
            } else {
                String::new()
            }
        );

        ui.allocate_ui_with_layout(
            vec2(inner_w, 26.0),
            Layout::right_to_left(Align::Center),
            |ui| {
                ui.set_max_width(inner_w);
                if trailing_icon_button(
                    ui,
                    pal,
                    "Manage files",
                    Icon::ArrowRight,
                    25.0,
                )
                .on_hover_text("Open Files tab to rename, attach, export, or manage supplements")
                .clicked()
                {
                    self.inspector_tab = InspectorTab::Files;
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new(summary_str)
                                .size(12.0)
                                .color(pal.text_secondary),
                        )
                        .truncate(),
                    );
                });
            },
        );

        // ---- Clean bottom Delete Reference trigger ----
        ui.add_space(8.0);
        draw_hairline(ui, inner_w, pal.border);
        ui.add_space(8.0);
        if icons::icon_button_styled(
            ui,
            Icon::Trash,
            "Delete Reference",
            28.0,
            12.0,
            pal.bg_surface,
            pal.danger,
            Stroke::new(1.0, pal.danger.gamma_multiply(0.5)),
            false,
        )
        .clicked()
        {
            self.confirm_delete_paper_id = Some(paper.paper_id.clone());
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn show_inspector_files(
        &mut self,
        ui: &mut Ui,
        dark: bool,
        pal: LitPalette,
        inner_w: f32,
        paper: &PaperSummary,
        all_papers: &[PaperSummary],
        actions: &mut Vec<LibraryAction>,
    ) {
        field_label(ui, pal, "MAIN PDF");
        ui.add_space(2.0);

        if paper.has_pdf {
            Frame::new()
                .fill(pal.bg_subtle)
                .stroke(Stroke::new(1.0, pal.border))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::same(10))
                .show(ui, |ui| {
                    let card_w = (inner_w - 20.0).max(140.0);
                    ui.set_min_width(card_w);
                    ui.set_max_width(card_w);
                    ui.spacing_mut().item_spacing = vec2(6.0, 5.0);

                    ui.allocate_ui_with_layout(
                        vec2(card_w, 20.0),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            ui.set_max_width(card_w);
                            icons::draw_icon(ui, Icon::FileText, 13.5, pal.accent);
                            compact_icon_badge(
                                ui,
                                None,
                                "Main",
                                pal.accent,
                                pal.accent_soft(dark),
                                None,
                            );
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&paper.filename)
                                        .size(12.0)
                                        .strong()
                                        .color(pal.text_primary),
                                )
                                .truncate(),
                            )
                            .on_hover_text(&paper.filename);
                        },
                    );

                    let dl_suffix = format_added_date(&paper.downloaded_at)
                        .map(|(s, _)| format!(" - Downloaded {s}"))
                        .unwrap_or_default();
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!(
                                "{} pp - {} figures - {} panels{dl_suffix}",
                                paper.page_count, paper.figure_count, paper.panel_count
                            ))
                            .size(11.0)
                            .color(pal.text_muted),
                        )
                        .wrap(),
                    );

                    ui.add_space(2.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.set_max_width(card_w);
                        ui.spacing_mut().item_spacing = vec2(5.0, 5.0);
                        if icons::icon_button_styled(
                            ui,
                            Icon::BookOpen,
                            "Open",
                            24.0,
                            11.5,
                            pal.bg_surface,
                            pal.text_primary,
                            Stroke::new(1.0, pal.border_strong),
                            false,
                        )
                        .clicked()
                        {
                            actions.push(LibraryAction::OpenPaper(paper.paper_id.clone()));
                        }
                        if icons::icon_button_styled(
                            ui,
                            Icon::Columns,
                            "Split",
                            24.0,
                            11.5,
                            pal.bg_surface,
                            pal.text_primary,
                            Stroke::new(1.0, pal.border_strong),
                            false,
                        )
                        .clicked()
                        {
                            actions.push(LibraryAction::OpenPaperInSplit(paper.paper_id.clone()));
                        }
                        if icons::icon_button_styled(
                            ui,
                            Icon::Refresh,
                            "Clean Rename",
                            24.0,
                            11.5,
                            pal.bg_surface,
                            pal.text_primary,
                            Stroke::new(1.0, pal.border_strong),
                            false,
                        )
                        .on_hover_text("Rename cleanly to FirstAuthor_Year_Short_Title.pdf")
                        .clicked()
                        {
                            actions.push(LibraryAction::RenameCleanPdf(paper.paper_id.clone()));
                        }
                        if icons::icon_button_styled(
                            ui,
                            Icon::Download,
                            "Annotated PDF",
                            24.0,
                            11.5,
                            pal.bg_surface,
                            pal.text_primary,
                            Stroke::new(1.0, pal.border_strong),
                            false,
                        )
                        .on_hover_text("Export PDF with embedded highlights & notes")
                        .clicked()
                        {
                            actions.push(LibraryAction::ExportAnnotatedPdf(paper.paper_id.clone()));
                        }
                        if icons::icon_button_styled(
                            ui,
                            Icon::Trash,
                            "Remove PDF",
                            24.0,
                            11.5,
                            pal.bg_surface,
                            pal.danger,
                            Stroke::new(1.0, pal.danger.gamma_multiply(0.5)),
                            false,
                        )
                        .on_hover_text("Delete PDF file from disk (keeps reference metadata)")
                        .clicked()
                        {
                            self.confirm_delete_main_pdf_id = Some(paper.paper_id.clone());
                        }
                    });

                    if self.confirm_delete_main_pdf_id.as_deref() == Some(paper.paper_id.as_str()) {
                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.set_max_width(card_w);
                            ui.label(
                                RichText::new("Delete PDF file only? (Metadata is kept)")
                                    .size(11.5)
                                    .color(pal.danger)
                                    .strong(),
                            );
                            if icons::icon_button_styled(
                                ui,
                                Icon::Trash,
                                "Confirm",
                                24.0,
                                11.0,
                                pal.danger,
                                Color32::WHITE,
                                Stroke::NONE,
                                false,
                            )
                            .clicked()
                            {
                                actions.push(LibraryAction::DeletePaper(
                                    paper.paper_id.clone(),
                                    false,
                                ));
                                self.confirm_delete_main_pdf_id = None;
                            }
                            if ui.small_button("Cancel").clicked() {
                                self.confirm_delete_main_pdf_id = None;
                            }
                        });
                    }
                });
        } else {
            Frame::new()
                .fill(pal.bg_subtle)
                .stroke(Stroke::new(1.0, pal.border))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::same(10))
                .show(ui, |ui| {
                    let card_w = (inner_w - 20.0).max(140.0);
                    ui.set_min_width(card_w);
                    ui.set_max_width(card_w);
                    ui.spacing_mut().item_spacing = vec2(6.0, 5.0);

                    ui.add(
                        egui::Label::new(
                            RichText::new("No main PDF attached yet.")
                                .size(12.0)
                                .color(pal.text_secondary),
                        )
                        .wrap(),
                    );
                    if !paper.download_error.is_empty() {
                        ui.add(
                            egui::Label::new(
                                RichText::new(&paper.download_error)
                                    .size(11.0)
                                    .color(pal.warning),
                            )
                            .wrap(),
                        );
                    }
                    ui.add_space(2.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.set_max_width(card_w);
                        if icons::icon_button_styled(
                            ui,
                            Icon::Download,
                            "Download OA",
                            26.0,
                            12.0,
                            pal.accent,
                            Color32::WHITE,
                            Stroke::NONE,
                            false,
                        )
                        .on_hover_text("Attempt Open-Access PDF download")
                        .clicked()
                        {
                            actions.push(LibraryAction::DownloadOa(paper.paper_id.clone()));
                        }
                        if icons::icon_button_styled(
                            ui,
                            Icon::Upload,
                            "Attach Local PDF...",
                            26.0,
                            12.0,
                            pal.bg_surface,
                            pal.text_primary,
                            Stroke::new(1.0, pal.border_strong),
                            false,
                        )
                        .clicked()
                            && let Some(path) = rfd::FileDialog::new()
                                .set_title("Attach PDF to Paper")
                                .add_filter("PDF Document", &["pdf"])
                                .pick_file()
                        {
                            actions.push(LibraryAction::AttachPdfToPaper(
                                paper.paper_id.clone(),
                                path,
                            ));
                        }
                    });
                });
        }

        ui.add_space(10.0);
        draw_hairline(ui, inner_w, pal.border);
        ui.add_space(6.0);
        field_label(
            ui,
            pal,
            &format!("LINKED SUPPLEMENTS ({})", paper.supplement_ids.len()),
        );
        ui.add_space(2.0);

        let linked_supps: Vec<&PaperSummary> = paper
            .supplement_ids
            .iter()
            .filter_map(|sid| all_papers.iter().find(|p| &p.paper_id == sid))
            .collect();

        if linked_supps.is_empty() {
            ui.add(
                egui::Label::new(
                    RichText::new("No supplementary PDFs linked to this paper.")
                        .size(11.5)
                        .color(pal.text_muted),
                )
                .wrap(),
            );
        } else {
            for supp in linked_supps {
                Frame::new()
                    .fill(pal.bg_subtle)
                    .stroke(Stroke::new(1.0, pal.border))
                    .corner_radius(CornerRadius::same(7))
                    .inner_margin(Margin::same(8))
                    .show(ui, |ui| {
                        let card_w = (inner_w - 16.0).max(140.0);
                        ui.set_min_width(card_w);
                        ui.set_max_width(card_w);
                        ui.spacing_mut().item_spacing = vec2(6.0, 4.0);

                        ui.allocate_ui_with_layout(
                            vec2(card_w, 20.0),
                            Layout::left_to_right(Align::Center),
                            |ui| {
                                ui.set_max_width(card_w);
                                icons::draw_icon(ui, Icon::Paperclip, 12.5, pal.supp);
                                compact_icon_badge(
                                    ui,
                                    None,
                                    "Supp",
                                    Color32::WHITE,
                                    pal.supp,
                                    None,
                                );
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&supp.filename)
                                            .size(12.0)
                                            .color(pal.text_primary),
                                    )
                                    .truncate(),
                                )
                                .on_hover_text(&supp.filename);
                            },
                        );

                        ui.allocate_ui_with_layout(
                            vec2(card_w, 24.0),
                            Layout::right_to_left(Align::Center),
                            |ui| {
                                ui.set_max_width(card_w);
                                if icons::icon_button_styled(
                                    ui,
                                    Icon::Columns,
                                    "Split",
                                    22.0,
                                    11.0,
                                    pal.bg_surface,
                                    pal.text_primary,
                                    Stroke::new(1.0, pal.border_strong),
                                    false,
                                )
                                .clicked()
                                {
                                    actions.push(LibraryAction::OpenPaperInSplit(
                                        supp.paper_id.clone(),
                                    ));
                                }
                                if icons::icon_button_styled(
                                    ui,
                                    Icon::BookOpen,
                                    "Open",
                                    22.0,
                                    11.0,
                                    pal.bg_surface,
                                    pal.text_primary,
                                    Stroke::new(1.0, pal.border_strong),
                                    false,
                                )
                                .clicked()
                                {
                                    actions.push(LibraryAction::OpenPaper(supp.paper_id.clone()));
                                }
                                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(format!(
                                                "{} pp - {} figs",
                                                supp.page_count, supp.figure_count
                                            ))
                                            .size(11.0)
                                            .color(pal.text_muted),
                                        )
                                        .truncate(),
                                    );
                                });
                            },
                        );
                    });
                ui.add_space(4.0);
            }
        }
    }
}

struct SidebarCounts {
    total: usize,
    unread: usize,
    starred: usize,
    no_pdf: usize,
    has_notes: usize,
    alerts: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SidebarRowEvent {
    None,
    Select,
    Edit,
    Delete,
}

/* ==================== PUBLIC DOMAIN HELPERS ==================== */

/// Evaluates whether `paper` satisfies a Smart Collection's rules.
pub fn matches_smart_rules(paper: &PaperSummary, rules: &SmartCollectionRules) -> bool {
    if paper.is_supplement {
        return false;
    }
    match rules.read_status.as_str() {
        "unread" if paper.is_read => return false,
        "read" if !paper.is_read => return false,
        _ => {}
    }
    if rules.starred_only && !paper.is_starred {
        return false;
    }
    match rules.pdf_status.as_str() {
        "has_pdf" if !paper.has_pdf => return false,
        "no_pdf" if paper.has_pdf => return false,
        _ => {}
    }
    if rules.has_notes_only && !(paper.has_notes || paper.annotation_count > 0) {
        return false;
    }
    if let Some(ymin) = rules.year_min
        && paper.year.is_none_or(|y| y < ymin)
    {
        return false;
    }
    if let Some(ymax) = rules.year_max
        && paper.year.is_none_or(|y| y > ymax)
    {
        return false;
    }
    let tag_filter = rules.tag.trim();
    if !tag_filter.is_empty()
        && !paper
            .tags
            .iter()
            .any(|t| t.eq_ignore_ascii_case(tag_filter))
    {
        return false;
    }
    if !rules.collection_id.is_empty()
        && !paper
            .collection_ids
            .iter()
            .any(|cid| cid == &rules.collection_id)
    {
        return false;
    }
    let q = rules.query.trim().to_lowercase();
    if !q.is_empty() {
        let hay = format!(
            "{} {} {} {} {} {}",
            paper.title,
            paper.authors,
            paper.journal,
            paper.abstract_text,
            paper.tags.join(" "),
            paper.year.map(|y| y.to_string()).unwrap_or_default()
        )
        .to_lowercase();
        if !hay.contains(&q) {
            return false;
        }
    }
    true
}

/// Resolves the best publisher/online webpage URL for a paper (DOI -> URL -> PMID -> arXiv -> Google Scholar).
pub fn paper_online_url(paper: &PaperSummary) -> String {
    if let Some(doi) = paper.doi.as_deref() {
        let trimmed = doi.trim();
        if !trimmed.is_empty() {
            let clean = strip_doi_prefix(trimmed);
            return format!("https://doi.org/{clean}");
        }
    }
    let url_trimmed = paper.url.trim();
    if url_trimmed.starts_with("http://") || url_trimmed.starts_with("https://") {
        return url_trimmed.to_string();
    }
    if let Some(pmid) = paper.pmid.as_deref() {
        let trimmed = pmid.trim();
        if !trimmed.is_empty() {
            return format!("https://pubmed.ncbi.nlm.nih.gov/{trimmed}/");
        }
    }
    if let Some(arxiv) = paper.arxiv_id.as_deref() {
        let trimmed = arxiv.trim();
        if !trimmed.is_empty() {
            return format!("https://arxiv.org/abs/{trimmed}");
        }
    }
    let q = if !paper.title.trim().is_empty() {
        paper.title.trim()
    } else {
        paper.filename.trim()
    };
    format!(
        "https://scholar.google.com/scholar?q={}",
        percent_encode_query(q)
    )
}

/// Computes ordered, deduplicated URLs for bulk-selected papers (table order first, then any hidden selections).
pub fn compute_bulk_urls(
    selected_ids: &BTreeSet<String>,
    visible_ordered: &[&PaperSummary],
    all_papers: &[PaperSummary],
) -> Vec<String> {
    let mut seen_ids = HashSet::new();
    let mut seen_urls = HashSet::new();
    let mut urls = Vec::new();

    for p in visible_ordered {
        if selected_ids.contains(&p.paper_id) && seen_ids.insert(p.paper_id.as_str()) {
            let url = paper_online_url(p);
            if !url.is_empty() && seen_urls.insert(url.clone()) {
                urls.push(url);
            }
        }
    }
    for p in all_papers {
        if selected_ids.contains(&p.paper_id) && seen_ids.insert(p.paper_id.as_str()) {
            let url = paper_online_url(p);
            if !url.is_empty() && seen_urls.insert(url.clone()) {
                urls.push(url);
            }
        }
    }
    urls
}

/// Formats a paper's authors concisely as `"Surname, F. M.; Surname2, A.; Surname3, B.; …; Last2, Y.; Last1, Z."`.
/// Shows all authors when 5 or fewer; otherwise shows the first 3 and last 2 separated by `…`.
pub fn format_library_authors(paper: &PaperSummary) -> String {
    let (list, had_ellipsis) = extract_author_entries(paper);
    if list.is_empty() {
        return String::new();
    }
    let parsed: Vec<ParsedAuthor> = list
        .iter()
        .map(|s| parse_author_name(s))
        .filter(|a| !a.formatted.is_empty())
        .collect();
    if parsed.is_empty() {
        return paper.authors.clone();
    }
    if parsed.len() > 5 || (had_ellipsis && parsed.len() >= 5) {
        let head = parsed[..3]
            .iter()
            .map(|a| a.formatted.as_str())
            .collect::<Vec<_>>()
            .join("; ");
        let tail = parsed[parsed.len() - 2..]
            .iter()
            .map(|a| a.formatted.as_str())
            .collect::<Vec<_>>()
            .join("; ");
        return format!("{head}; \u{2026}; {tail}");
    }
    if had_ellipsis && parsed.len() >= 2 {
        let head = parsed[..parsed.len() - 1]
            .iter()
            .map(|a| a.formatted.as_str())
            .collect::<Vec<_>>()
            .join("; ");
        let tail = &parsed[parsed.len() - 1].formatted;
        return format!("{head}; \u{2026}; {tail}");
    }
    parsed
        .iter()
        .map(|a| a.formatted.as_str())
        .collect::<Vec<_>>()
        .join("; ")
}

/// Returns a lowercase sort key derived strictly from the first author's surname.
pub fn first_author_surname_sort_key(paper: &PaperSummary) -> String {
    let (list, _) = extract_author_entries(paper);
    if list.is_empty() {
        return String::new();
    }
    let first = parse_author_name(&list[0]);
    if first.sort_key.is_empty() {
        return String::new();
    }
    format!("{} {}", first.sort_key, first.initials.to_lowercase())
}

/// Formats a single paper as a clean BibTeX `@article{...}` entry.
pub fn format_paper_bibtex(paper: &PaperSummary) -> String {
    let first_surname = first_author_surname_sort_key(paper)
        .split_whitespace()
        .next()
        .unwrap_or("paper")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>();
    let key_author = if first_surname.is_empty() {
        "paper".to_string()
    } else {
        first_surname
    };
    let year_str = paper.year.map(|y| y.to_string()).unwrap_or_default();
    let cite_key = format!("{key_author}{year_str}");

    let authors_bib = if !paper.authors_list.is_empty() {
        paper.authors_list.join(" and ")
    } else {
        paper.authors.replace(';', " and ")
    };

    let mut out = format!("@article{{{cite_key},\n");
    out.push_str(&format!("  title = {{{}}},\n", paper.title.trim()));
    if !authors_bib.trim().is_empty() {
        out.push_str(&format!("  author = {{{}}},\n", authors_bib.trim()));
    }
    if !paper.journal.trim().is_empty() {
        out.push_str(&format!("  journal = {{{}}},\n", paper.journal.trim()));
    }
    if let Some(y) = paper.year {
        out.push_str(&format!("  year = {{{y}}},\n"));
    }
    if !paper.volume.trim().is_empty() {
        out.push_str(&format!("  volume = {{{}}},\n", paper.volume.trim()));
    }
    if !paper.issue.trim().is_empty() {
        out.push_str(&format!("  number = {{{}}},\n", paper.issue.trim()));
    }
    if !paper.pages.trim().is_empty() {
        out.push_str(&format!("  pages = {{{}}},\n", paper.pages.trim()));
    }
    if let Some(doi) = paper.doi.as_deref()
        && !doi.trim().is_empty()
    {
        out.push_str(&format!("  doi = {{{}}},\n", doi.trim()));
    }
    if !paper.url.trim().is_empty() {
        out.push_str(&format!("  url = {{{}}},\n", paper.url.trim()));
    }
    out.push('}');
    out
}

/// Formats a single paper as a standard RIS reference block.
pub fn format_paper_ris(paper: &PaperSummary) -> String {
    let mut lines = vec!["TY  - JOUR".to_string()];
    if !paper.title.trim().is_empty() {
        lines.push(format!("TI  - {}", paper.title.trim()));
    }
    let (authors, _) = extract_author_entries(paper);
    for a in authors {
        lines.push(format!("AU  - {a}"));
    }
    if !paper.journal.trim().is_empty() {
        lines.push(format!("JO  - {}", paper.journal.trim()));
    }
    if let Some(y) = paper.year {
        lines.push(format!("PY  - {y}"));
    }
    if !paper.volume.trim().is_empty() {
        lines.push(format!("VL  - {}", paper.volume.trim()));
    }
    if !paper.issue.trim().is_empty() {
        lines.push(format!("IS  - {}", paper.issue.trim()));
    }
    if !paper.pages.trim().is_empty() {
        lines.push(format!("SP  - {}", paper.pages.trim()));
    }
    if let Some(doi) = paper.doi.as_deref()
        && !doi.trim().is_empty()
    {
        lines.push(format!("DO  - {}", doi.trim()));
    }
    if !paper.abstract_text.trim().is_empty() {
        lines.push(format!(
            "AB  - {}",
            paper.abstract_text.trim().replace('\n', " ")
        ));
    }
    lines.push("ER  - ".to_string());
    lines.join("\n")
}

/* ==================== UI PRIMITIVES & WIDGET HELPERS ==================== */

fn paper_has_inline_badges(
    p: &PaperSummary,
    fts_hit: Option<&PaperSummary>,
    is_open_tab: bool,
) -> bool {
    fts_hit.is_some_and(|h| !h.search_match_source.is_empty())
        || p.is_retracted
        || (!p.is_retracted && !p.published_doi.is_empty())
        || !p.has_pdf
        || matches!(
            p.download_status.as_str(),
            "downloading" | "analyzing" | "queued"
        )
        || is_open_tab
        || !p.supplement_ids.is_empty()
        || p.annotation_count > 0
        || p.has_notes
        || !p.tags.is_empty()
}

fn format_added_date(iso: &str) -> Option<(String, String)> {
    let s = iso.trim();
    if s.is_empty() {
        return None;
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(s) {
        let mon = MONTHS_SHORT[(dt.month0() as usize).min(11)];
        let short = format!("{mon} {}, {}", dt.day(), dt.year());
        let full = format!("{short} {:02}:{:02}", dt.hour(), dt.minute());
        return Some((short, full));
    }
    for fmt in [
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%dT%H:%M:%S",
    ] {
        if let Ok(dt) = NaiveDateTime::parse_from_str(s, fmt) {
            let mon = MONTHS_SHORT[(dt.month0() as usize).min(11)];
            let short = format!("{mon} {}, {}", dt.day(), dt.year());
            let full = format!("{short} {:02}:{:02}", dt.hour(), dt.minute());
            return Some((short, full));
        }
    }
    let date_prefix = s.get(..10).unwrap_or(s);
    if let Ok(d) = NaiveDate::parse_from_str(date_prefix, "%Y-%m-%d") {
        let mon = MONTHS_SHORT[(d.month0() as usize).min(11)];
        let short = format!("{mon} {}, {}", d.day(), d.year());
        return Some((short.clone(), short));
    }
    let fallback = s.chars().take(10).collect::<String>();
    Some((fallback.clone(), s.to_string()))
}

fn draw_hairline(ui: &mut Ui, width: f32, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(vec2(width, 1.0), Sense::hover());
    if ui.is_rect_visible(rect) {
        ui.painter()
            .hline(rect.x_range(), rect.center().y, Stroke::new(1.0, color));
    }
}

fn field_label(ui: &mut Ui, pal: LitPalette, text: &str) {
    ui.label(
        RichText::new(text)
            .size(10.5)
            .strong()
            .color(pal.text_muted),
    );
}

#[allow(clippy::too_many_arguments)]
fn full_width_icon_button(
    ui: &mut Ui,
    width: f32,
    height: f32,
    icon: Icon,
    label: &str,
    fill: Color32,
    hover_fill: Color32,
    fg: Color32,
    border: Stroke,
) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(width.max(24.0), height), Sense::click());
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    if ui.is_rect_visible(rect) {
        let hovered = resp.hovered() && ui.is_enabled();
        let draw_fill = if hovered { hover_fill } else { fill };
        ui.painter().rect(
            rect,
            CornerRadius::same(7),
            draw_fill,
            border,
            StrokeKind::Inside,
        );

        let icon_side = 13.0_f32.min(height * 0.5);
        let gap = if label.is_empty() { 0.0 } else { 5.0 };
        let max_text_w = (rect.width() - 12.0 - icon_side - gap).max(0.0);

        let mut job = LayoutJob::single_section(
            label.to_string(),
            TextFormat {
                font_id: FontId::proportional(12.0),
                color: fg,
                ..Default::default()
            },
        );
        job.wrap = egui::text::TextWrapping {
            max_width: max_text_w,
            max_rows: 1,
            break_anywhere: true,
            overflow_character: Some('…'),
        };
        let galley = ui.fonts_mut(|f| f.layout_job(job));
        let total_w = icon_side + if label.is_empty() { 0.0 } else { gap + galley.size().x };
        let start_x = rect.center().x - total_w * 0.5;
        let ic_rect = Rect::from_center_size(
            pos2(start_x + icon_side * 0.5, rect.center().y),
            vec2(icon_side, icon_side),
        );
        icons::paint_icon(ui.painter(), ic_rect, icon, fg);
        if !label.is_empty() && max_text_w > 4.0 {
            let txt_pos = pos2(
                ic_rect.right() + gap,
                rect.center().y - galley.size().y * 0.5,
            );
            ui.painter().galley(txt_pos, galley, fg);
        }
    }
    resp
}

fn trailing_icon_button(
    ui: &mut Ui,
    pal: LitPalette,
    label: &str,
    icon: Icon,
    height: f32,
) -> Response {
    let galley =
        ui.painter()
            .layout_no_wrap(label.to_string(), FontId::proportional(11.5), pal.text_primary);
    let icon_side = 11.5;
    let pad_x = 8.0;
    let gap = 5.0;
    let width = (pad_x * 2.0 + galley.size().x + gap + icon_side).ceil();
    let (rect, resp) = ui.allocate_exact_size(vec2(width, height), Sense::click());
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    if ui.is_rect_visible(rect) {
        let hovered = resp.hovered();
        let fill = if hovered {
            ui.visuals().widgets.hovered.bg_fill
        } else {
            pal.bg_surface
        };
        let fg = if hovered { pal.accent } else { pal.text_primary };
        let border = Stroke::new(1.0, if hovered { pal.accent } else { pal.border_strong });
        ui.painter()
            .rect(rect, CornerRadius::same(6), fill, border, StrokeKind::Inside);
        let txt_pos = pos2(
            rect.left() + pad_x,
            rect.center().y - galley.size().y * 0.5,
        );
        let draw_galley = if fg == pal.text_primary {
            galley
        } else {
            ui.painter()
                .layout_no_wrap(label.to_string(), FontId::proportional(11.5), fg)
        };
        ui.painter().galley(txt_pos, draw_galley, fg);
        let ic_rect = Rect::from_center_size(
            pos2(rect.right() - pad_x - icon_side * 0.5, rect.center().y),
            vec2(icon_side, icon_side),
        );
        icons::paint_icon(ui.painter(), ic_rect, icon, fg);
    }
    resp
}

fn danger_icon_only_button(
    ui: &mut Ui,
    pal: LitPalette,
    icon: Icon,
    size: Vec2,
    active: bool,
    tooltip: &str,
) -> Response {
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    if ui.is_rect_visible(rect) {
        let hovered = resp.hovered();
        let fill = if active || hovered {
            Color32::from_rgba_unmultiplied(pal.danger.r(), pal.danger.g(), pal.danger.b(), 32)
        } else {
            pal.bg_surface
        };
        let stroke = Stroke::new(
            1.0,
            if active || hovered {
                pal.danger.gamma_multiply(0.75)
            } else {
                pal.border_strong
            },
        );
        let fg = if active || hovered {
            pal.danger
        } else {
            pal.text_secondary
        };
        ui.painter()
            .rect(rect, CornerRadius::same(6), fill, stroke, StrokeKind::Inside);
        let side = (size.x.min(size.y) * 0.54).clamp(10.0, 15.0);
        icons::paint_icon(
            ui.painter(),
            Rect::from_center_size(rect.center(), vec2(side, side)),
            icon,
            fg,
        );
    }
    resp.on_hover_text(tooltip)
}

fn sidebar_section_header(
    ui: &mut Ui,
    pal: LitPalette,
    width: f32,
    title: &str,
    action: Option<(Icon, &str)>,
) -> bool {
    let mut clicked = false;
    ui.allocate_ui_with_layout(
        vec2(width, 22.0),
        Layout::right_to_left(Align::Center),
        |ui| {
            if let Some((icon, tip)) = action
                && icons::icon_only_button(ui, icon, vec2(20.0, 20.0), false, tip).clicked()
            {
                clicked = true;
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                ui.add_space(6.0);
                ui.label(
                    RichText::new(title)
                        .size(10.5)
                        .strong()
                        .color(pal.text_muted),
                );
            });
        },
    );
    clicked
}

#[allow(clippy::too_many_arguments)]
fn sidebar_collection_row(
    ui: &mut Ui,
    dark: bool,
    pal: LitPalette,
    width: f32,
    icon: Icon,
    icon_color: Color32,
    name: &str,
    count: usize,
    is_active: bool,
    show_edit: bool,
    id_key: &str,
) -> SidebarRowEvent {
    let (rect, row_resp) = ui.allocate_exact_size(vec2(width, 29.0), Sense::click());
    let row_resp = row_resp.on_hover_cursor(CursorIcon::PointingHand);
    let hovered = row_resp.hovered() || ui.rect_contains_pointer(rect);

    let mut event = SidebarRowEvent::None;
    let mut action_btn_clicked = false;
    let mut right_cursor = rect.right() - 8.0;

    if ui.is_rect_visible(rect) {
        let fill = if is_active {
            pal.accent_soft(dark)
        } else if hovered {
            pal.bg_subtle
        } else {
            Color32::TRANSPARENT
        };
        ui.painter().rect_filled(rect, CornerRadius::same(7), fill);
    }

    if hovered {
        // Delete icon (rightmost)
        let del_rect = Rect::from_center_size(
            pos2(right_cursor - 9.0, rect.center().y),
            vec2(18.0, 18.0),
        );
        let del_resp = ui
            .interact(del_rect, ui.id().with(("del_row", id_key)), Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand)
            .on_hover_text(if show_edit {
                "Delete smart collection"
            } else {
                "Delete collection"
            });
        if ui.is_rect_visible(del_rect) {
            let fg = if del_resp.hovered() {
                pal.danger
            } else {
                pal.text_muted
            };
            if del_resp.hovered() {
                ui.painter().rect_filled(
                    del_rect,
                    CornerRadius::same(4),
                    Color32::from_rgba_unmultiplied(pal.danger.r(), pal.danger.g(), pal.danger.b(), 28),
                );
            }
            icons::paint_icon(
                ui.painter(),
                Rect::from_center_size(del_rect.center(), vec2(11.5, 11.5)),
                Icon::Trash,
                fg,
            );
        }
        if del_resp.clicked() {
            action_btn_clicked = true;
            event = SidebarRowEvent::Delete;
        }
        right_cursor = del_rect.left() - 2.0;

        // Optional Edit icon for Smart Collections
        if show_edit {
            let edit_rect = Rect::from_center_size(
                pos2(right_cursor - 9.0, rect.center().y),
                vec2(18.0, 18.0),
            );
            let edit_resp = ui
                .interact(edit_rect, ui.id().with(("edit_row", id_key)), Sense::click())
                .on_hover_cursor(CursorIcon::PointingHand)
                .on_hover_text("Edit smart collection rules");
            if ui.is_rect_visible(edit_rect) {
                let fg = if edit_resp.hovered() {
                    pal.accent
                } else {
                    pal.text_muted
                };
                if edit_resp.hovered() {
                    ui.painter().rect_filled(
                        edit_rect,
                        CornerRadius::same(4),
                        pal.accent_soft(dark),
                    );
                }
                icons::paint_icon(
                    ui.painter(),
                    Rect::from_center_size(edit_rect.center(), vec2(11.0, 11.0)),
                    Icon::Edit,
                    fg,
                );
            }
            if edit_resp.clicked() {
                action_btn_clicked = true;
                event = SidebarRowEvent::Edit;
            }
            right_cursor = edit_rect.left() - 4.0;
        }
    }

    if ui.is_rect_visible(rect) {
        // Leading colored icon
        let ic_rect = Rect::from_center_size(
            pos2(rect.left() + 16.0, rect.center().y),
            vec2(13.5, 13.5),
        );
        icons::paint_icon(ui.painter(), ic_rect, icon, icon_color);

        // Right-aligned count
        let count_galley = ui.painter().layout_no_wrap(
            count.to_string(),
            FontId::proportional(11.0),
            pal.text_muted,
        );
        let count_pos = pos2(
            right_cursor - count_galley.size().x,
            rect.center().y - count_galley.size().y * 0.5,
        );

        // Truncated name in remaining middle rect
        let label_left = rect.left() + 30.0;
        let label_max_w = (count_pos.x - 6.0 - label_left).max(16.0);
        let txt_col = if is_active {
            pal.accent
        } else if hovered {
            pal.text_primary
        } else {
            pal.text_secondary
        };
        let mut job = LayoutJob::single_section(
            name.to_string(),
            TextFormat {
                font_id: FontId::proportional(12.5),
                color: txt_col,
                ..Default::default()
            },
        );
        job.wrap = egui::text::TextWrapping {
            max_width: label_max_w,
            max_rows: 1,
            break_anywhere: true,
            overflow_character: Some('…'),
        };
        let galley = ui.fonts_mut(|f| f.layout_job(job));
        ui.painter().galley(
            pos2(label_left, rect.center().y - galley.size().y * 0.5),
            galley,
            txt_col,
        );
        ui.painter().galley(count_pos, count_galley, pal.text_muted);
    }

    if !action_btn_clicked && row_resp.clicked() {
        event = SidebarRowEvent::Select;
    }
    event
}

fn sidebar_tag_chip(
    ui: &mut Ui,
    dark: bool,
    pal: LitPalette,
    tag: &str,
    count: usize,
    active: bool,
    max_w: f32,
) -> Response {
    let fg = if active {
        pal.accent
    } else {
        pal.text_secondary
    };
    let label = format!("{tag} {count}");
    let icon_side = 10.0;
    let pad_x = 7.0;
    let gap = 4.0;
    let text_max = (max_w - pad_x * 2.0 - icon_side - gap).max(24.0);
    let mut job = LayoutJob::single_section(
        label,
        TextFormat {
            font_id: FontId::proportional(11.0),
            color: fg,
            ..Default::default()
        },
    );
    job.wrap = egui::text::TextWrapping {
        max_width: text_max,
        max_rows: 1,
        break_anywhere: true,
        overflow_character: Some('…'),
    };
    let galley = ui.fonts_mut(|f| f.layout_job(job));
    let chip_w = (pad_x * 2.0 + icon_side + gap + galley.size().x)
        .ceil()
        .min(max_w);
    let (rect, resp) = ui.allocate_exact_size(vec2(chip_w, 21.0), Sense::click());
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    if ui.is_rect_visible(rect) {
        let hovered = resp.hovered();
        let fill = if active {
            pal.accent_soft(dark)
        } else if hovered {
            ui.visuals().widgets.hovered.bg_fill
        } else {
            pal.bg_subtle
        };
        let border = Stroke::new(
            1.0,
            if active {
                pal.accent.gamma_multiply(0.55)
            } else {
                pal.border
            },
        );
        ui.painter()
            .rect(rect, CornerRadius::same(10), fill, border, StrokeKind::Inside);
        let ic_rect = Rect::from_center_size(
            pos2(rect.left() + pad_x + icon_side * 0.5, rect.center().y),
            vec2(icon_side, icon_side),
        );
        icons::paint_icon(ui.painter(), ic_rect, Icon::Tag, fg);
        ui.painter().galley(
            pos2(
                ic_rect.right() + gap,
                rect.center().y - galley.size().y * 0.5,
            ),
            galley,
            fg,
        );
    }
    resp
}

fn sidebar_tool_row(
    ui: &mut Ui,
    pal: LitPalette,
    width: f32,
    icon: Icon,
    label: &str,
    tooltip: &str,
    badge: Option<(usize, Color32)>,
) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 28.0), Sense::click());
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    if ui.is_rect_visible(rect) {
        let hovered = resp.hovered();
        if let Some((_, tint)) = badge {
            let row_fill = if hovered {
                Color32::from_rgba_unmultiplied(tint.r(), tint.g(), tint.b(), 30)
            } else {
                Color32::from_rgba_unmultiplied(tint.r(), tint.g(), tint.b(), 16)
            };
            ui.painter()
                .rect_filled(rect, CornerRadius::same(7), row_fill);
        } else if hovered {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(7), pal.bg_subtle);
        }

        let icon_fg = if let Some((_, tint)) = badge {
            tint
        } else if hovered {
            pal.text_primary
        } else {
            pal.text_secondary
        };
        let label_fg = if hovered || badge.is_some() {
            pal.text_primary
        } else {
            pal.text_secondary
        };

        let ic_rect = Rect::from_center_size(
            pos2(rect.left() + 16.0, rect.center().y),
            vec2(13.5, 13.5),
        );
        icons::paint_icon(ui.painter(), ic_rect, icon, icon_fg);

        let mut label_right = rect.right() - 8.0;
        if let Some((count, tint)) = badge {
            let badge_galley = ui.painter().layout_no_wrap(
                count.to_string(),
                FontId::proportional(10.5),
                tint,
            );
            let pill_w = (badge_galley.size().x + 11.0).max(19.0);
            let pill_h = 17.0;
            let pill_rect = Rect::from_min_size(
                pos2(rect.right() - 8.0 - pill_w, rect.center().y - pill_h * 0.5),
                vec2(pill_w, pill_h),
            );
            let pill_fill = Color32::from_rgba_unmultiplied(tint.r(), tint.g(), tint.b(), 36);
            let pill_stroke = Stroke::new(
                1.0,
                Color32::from_rgba_unmultiplied(tint.r(), tint.g(), tint.b(), 96),
            );
            ui.painter().rect(
                pill_rect,
                CornerRadius::same(8),
                pill_fill,
                pill_stroke,
                StrokeKind::Inside,
            );
            ui.painter().galley(
                pos2(
                    pill_rect.center().x - badge_galley.size().x * 0.5,
                    pill_rect.center().y - badge_galley.size().y * 0.5,
                ),
                badge_galley,
                tint,
            );
            label_right = pill_rect.left() - 6.0;
        }

        let label_left = rect.left() + 30.0;
        let max_w = (label_right - label_left).max(20.0);
        let mut job = LayoutJob::single_section(
            label.to_string(),
            TextFormat {
                font_id: FontId::proportional(12.0),
                color: label_fg,
                ..Default::default()
            },
        );
        job.wrap = egui::text::TextWrapping {
            max_width: max_w,
            max_rows: 1,
            break_anywhere: true,
            overflow_character: Some('…'),
        };
        let galley = ui.fonts_mut(|f| f.layout_job(job));
        ui.painter().galley(
            pos2(label_left, rect.center().y - galley.size().y * 0.5),
            galley,
            label_fg,
        );
    }
    resp.on_hover_text(tooltip)
}

#[allow(clippy::too_many_arguments)]
fn sortable_header_cell(
    ui: &mut Ui,
    label: &str,
    asc_sort: LibrarySort,
    desc_sort: LibrarySort,
    default_desc: bool,
    active_sort: Option<LibrarySort>,
    pal: LitPalette,
    tooltip: &str,
) -> Option<LibrarySort> {
    let (rect, resp) = ui.allocate_exact_size(ui.available_size(), Sense::click());
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);

    let is_asc = active_sort == Some(asc_sort);
    let is_desc = active_sort == Some(desc_sort);
    let is_sorted = is_asc || is_desc;

    if ui.is_rect_visible(rect) {
        let fg = if is_sorted || resp.hovered() {
            pal.text_primary
        } else {
            pal.text_muted
        };
        let galley = ui
            .painter()
            .layout_no_wrap(label.to_string(), FontId::proportional(10.5), fg);
        let txt_pos = pos2(rect.left() + 6.0, rect.center().y - galley.size().y * 0.5);
        let arrow_x = txt_pos.x + galley.size().x + 4.0;
        ui.painter().galley(txt_pos, galley, fg);

        if is_sorted && arrow_x + 10.0 <= rect.right() {
            let icon = if is_asc {
                Icon::ChevronUp
            } else {
                Icon::ChevronDown
            };
            icons::paint_icon(
                ui.painter(),
                Rect::from_center_size(pos2(arrow_x + 5.0, rect.center().y), vec2(10.5, 10.5)),
                icon,
                pal.accent,
            );
        }
    }

    if resp.on_hover_text(tooltip).clicked() {
        let next = if is_asc {
            desc_sort
        } else if is_desc {
            asc_sort
        } else if default_desc {
            desc_sort
        } else {
            asc_sort
        };
        Some(next)
    } else {
        None
    }
}

fn compact_icon_badge(
    ui: &mut Ui,
    icon: Option<Icon>,
    text: &str,
    fg: Color32,
    bg: Color32,
    border: Option<Color32>,
) {
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_string(), FontId::proportional(10.5), fg);
    let icon_w = if icon.is_some() { 10.0 } else { 0.0 };
    let gap = if icon.is_some() && !text.is_empty() {
        3.0
    } else {
        0.0
    };
    let pad_x = 6.0;
    let width = (pad_x * 2.0 + icon_w + gap + galley.size().x).ceil();
    let (_, rect) = ui.allocate_space(vec2(width, 17.5));

    if ui.is_rect_visible(rect) {
        let stroke = border
            .map(|c| Stroke::new(1.0, c))
            .unwrap_or(Stroke::NONE);
        ui.painter()
            .rect(rect, CornerRadius::same(9), bg, stroke, StrokeKind::Inside);
        let mut cur_x = rect.left() + pad_x;
        if let Some(ic) = icon {
            let ic_rect = Rect::from_center_size(
                pos2(cur_x + icon_w * 0.5, rect.center().y),
                vec2(icon_w, icon_w),
            );
            icons::paint_icon(ui.painter(), ic_rect, ic, fg);
            cur_x += icon_w + gap;
        }
        ui.painter().galley(
            pos2(cur_x, rect.center().y - galley.size().y * 0.5),
            galley,
            fg,
        );
    }
}

fn paint_status_meta_pill(ui: &mut Ui, dark: bool, paper: &PaperSummary) {
    match paper.metadata_status.as_str() {
        "verified" => {
            let fg = if dark {
                Color32::from_rgb(0x6e, 0xe7, 0xb7)
            } else {
                Color32::from_rgb(0x04, 0x78, 0x57)
            };
            let bg = Color32::from_rgba_unmultiplied(0x05, 0x96, 0x69, if dark { 48 } else { 32 });
            compact_icon_badge(ui, Some(Icon::CheckCircle), "Verified", fg, bg, None);
        }
        "manual" => {
            let fg = if dark {
                Color32::from_rgb(0xa5, 0xb4, 0xfc)
            } else {
                Color32::from_rgb(0x43, 0x38, 0xca)
            };
            let bg = Color32::from_rgba_unmultiplied(0x4f, 0x46, 0xe5, if dark { 52 } else { 30 });
            compact_icon_badge(ui, None, "Edited", fg, bg, None);
        }
        "needs_review" => {
            let fg = if dark {
                Color32::from_rgb(0xfc, 0xd3, 0x4d)
            } else {
                Color32::from_rgb(0xb4, 0x53, 0x09)
            };
            let bg = Color32::from_rgba_unmultiplied(0xd9, 0x77, 0x06, if dark { 48 } else { 36 });
            compact_icon_badge(ui, None, "Review", fg, bg, None);
        }
        _ if !paper.has_pdf => {
            let fg = if dark {
                Color32::from_rgb(0xfc, 0xd3, 0x4d)
            } else {
                Color32::from_rgb(0xb4, 0x53, 0x09)
            };
            let bg = Color32::from_rgba_unmultiplied(0xd9, 0x77, 0x06, if dark { 48 } else { 36 });
            compact_icon_badge(ui, None, "No PDF", fg, bg, None);
        }
        _ => {
            let fg = if dark {
                Color32::from_rgb(0xcb, 0xd5, 0xe1)
            } else {
                Color32::from_rgb(0x64, 0x74, 0x8b)
            };
            let bg = if dark {
                Color32::from_rgb(0x1e, 0x29, 0x3b)
            } else {
                Color32::from_rgb(0xf1, 0xf5, 0xf9)
            };
            compact_icon_badge(ui, None, "PDF", fg, bg, None);
        }
    }
}

fn icon_menu_item(
    ui: &mut Ui,
    pal: LitPalette,
    icon: Icon,
    label: &str,
    text_color: Option<Color32>,
) -> bool {
    let w = ui.available_width().max(176.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 26.0), Sense::click());
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    if ui.is_rect_visible(rect) {
        let hovered = resp.hovered();
        if hovered {
            let hover_bg = if text_color == Some(pal.danger) {
                Color32::from_rgba_unmultiplied(pal.danger.r(), pal.danger.g(), pal.danger.b(), 28)
            } else {
                ui.visuals().widgets.hovered.bg_fill
            };
            ui.painter().rect_filled(rect, CornerRadius::same(5), hover_bg);
        }
        let fg = text_color.unwrap_or(pal.text_primary);
        let ic_col = text_color.unwrap_or(if hovered {
            pal.text_primary
        } else {
            pal.text_secondary
        });
        icons::paint_icon(
            ui.painter(),
            Rect::from_center_size(pos2(rect.left() + 14.0, rect.center().y), vec2(13.0, 13.0)),
            icon,
            ic_col,
        );
        let galley = ui
            .painter()
            .layout_no_wrap(label.to_string(), FontId::proportional(12.0), fg);
        ui.painter().galley(
            pos2(rect.left() + 28.0, rect.center().y - galley.size().y * 0.5),
            galley,
            fg,
        );
    }
    resp.clicked()
}

/* ==================== INTERNAL TEXT & COLOR HELPERS ==================== */

struct ParsedAuthor {
    initials: String,
    formatted: String,
    sort_key: String,
}

fn to_initials(given_raw: &str) -> String {
    let cleaned = given_raw.replace(['\u{2010}', '\u{2011}', '\u{2013}', '\u{2014}'], "-");
    let mut out = Vec::new();
    for raw_tok in cleaned.split_whitespace() {
        let tok = raw_tok.trim_matches(|c| c == ',' || c == ';');
        if tok.is_empty() {
            continue;
        }
        if tok.contains('-') {
            let parts: Vec<String> = tok
                .split('-')
                .map(|p| p.replace('.', "").trim().to_string())
                .filter(|p| !p.is_empty())
                .filter_map(|p| p.chars().next().map(|ch| format!("{}.", ch.to_uppercase())))
                .collect();
            if !parts.is_empty() {
                out.push(parts.join("-"));
                continue;
            }
        }
        let stripped = tok.trim_matches('.');
        if stripped.is_empty() {
            continue;
        }
        if stripped.len() <= 3 && stripped.chars().all(|c| c.is_ascii_uppercase()) {
            for ch in stripped.chars() {
                out.push(format!("{ch}."));
            }
            continue;
        }
        if let Some(ch) = stripped.chars().next() {
            out.push(format!("{}.", ch.to_uppercase()));
        }
    }
    out.join(" ")
}

fn parse_author_name(raw: &str) -> ParsedAuthor {
    let norm = raw
        .replace(['\u{2010}', '\u{2011}', '\u{2013}', '\u{2014}'], "-")
        .trim_start_matches([' ', '…', '.'])
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if norm.is_empty() {
        return ParsedAuthor {
            initials: String::new(),
            formatted: String::new(),
            sort_key: String::new(),
        };
    }

    let (surname, given) = if let Some((s, g)) = norm.split_once(',') {
        (s.trim().to_string(), g.trim().to_string())
    } else {
        let tokens: Vec<&str> = norm.split(' ').filter(|s| !s.is_empty()).collect();
        if tokens.len() == 1 {
            (tokens[0].trim_end_matches('.').to_string(), String::new())
        } else {
            let mut end = tokens.len() - 1;
            let mut suffixes = Vec::new();
            while end > 0 && NAME_SUFFIXES.contains(&tokens[end].to_lowercase().as_str()) {
                suffixes.push(tokens[end]);
                end -= 1;
            }
            suffixes.reverse();
            let mut surname_tokens = vec![tokens[end]];
            let mut i = end;
            while i > 1 && SURNAME_PARTICLES.contains(&tokens[i - 1].to_lowercase().as_str()) {
                i -= 1;
                surname_tokens.insert(0, tokens[i]);
            }
            surname_tokens.extend(suffixes);
            let given_part = tokens[..i].join(" ");
            (surname_tokens.join(" "), given_part)
        }
    };

    let initials = to_initials(&given);
    let formatted = if initials.is_empty() {
        surname.clone()
    } else {
        format!("{surname}, {initials}")
    };
    let sort_key = surname.to_lowercase();
    ParsedAuthor {
        initials,
        formatted,
        sort_key,
    }
}

fn extract_author_entries(paper: &PaperSummary) -> (Vec<String>, bool) {
    if !paper.authors_list.is_empty() {
        let clean: Vec<String> = paper
            .authors_list
            .iter()
            .map(|a| a.trim().to_string())
            .filter(|a| !a.is_empty())
            .collect();
        if !clean.is_empty() {
            return (clean, false);
        }
    }
    let raw = paper.authors.trim();
    if raw.is_empty() {
        return (Vec::new(), false);
    }
    let had_ellipsis = raw.contains('…') || raw.contains("...");
    let sep = if raw.contains(';') { ';' } else { ',' };
    let replaced = raw.replace("...", "…");
    let parts: Vec<String> = replaced
        .split(sep)
        .map(|s| s.trim().trim_matches('…').trim().to_string())
        .filter(|s| {
            !s.is_empty() && !s.eq_ignore_ascii_case("et al.") && !s.eq_ignore_ascii_case("et al")
        })
        .collect();
    (parts, had_ellipsis)
}

fn strip_doi_prefix(raw: &str) -> &str {
    for prefix in [
        "https://doi.org/",
        "http://doi.org/",
        "https://dx.doi.org/",
        "http://dx.doi.org/",
        "doi:",
        "DOI:",
    ] {
        if let Some(rest) = raw.strip_prefix(prefix) {
            return rest.trim();
        }
    }
    raw
}

fn percent_encode_query(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 16);
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn copy_to_clipboard(text: &str) {
    if let Ok(mut cb) = arboard::Clipboard::new() {
        let _ = cb.set_text(text.to_string());
    }
}

fn build_highlighted_snippet_job(
    snippet: &str,
    query: &str,
    normal_color: Color32,
    bold_color: Color32,
) -> LayoutJob {
    let mut job = LayoutJob::default();
    let normal_fmt = TextFormat {
        font_id: FontId::proportional(11.0),
        color: normal_color,
        ..Default::default()
    };
    let bold_fmt = TextFormat {
        font_id: FontId::proportional(11.0),
        color: bold_color,
        background: Color32::from_rgba_unmultiplied(99, 102, 241, 45),
        ..Default::default()
    };

    let clean_snippet = snippet.replace('\n', " ");
    let tokens: Vec<String> = query
        .split_whitespace()
        .map(|t| t.trim().to_lowercase())
        .filter(|t| t.len() >= 2)
        .collect();

    if tokens.is_empty() {
        job.append(&clean_snippet, 0.0, normal_fmt);
        return job;
    }

    let lower = clean_snippet.to_lowercase();
    if lower.len() != clean_snippet.len() {
        job.append(&clean_snippet, 0.0, normal_fmt);
        return job;
    }

    let mut cursor = 0usize;
    while cursor < clean_snippet.len() {
        let mut best: Option<(usize, usize)> = None;
        for tok in &tokens {
            if let Some(rel) = lower[cursor..].find(tok.as_str()) {
                let start = cursor + rel;
                let end = start + tok.len();
                if end <= clean_snippet.len()
                    && clean_snippet.is_char_boundary(start)
                    && clean_snippet.is_char_boundary(end)
                    && best.is_none_or(|(bs, _)| start < bs)
                {
                    best = Some((start, end));
                }
            }
        }
        match best {
            Some((start, end)) => {
                if start > cursor {
                    job.append(&clean_snippet[cursor..start], 0.0, normal_fmt.clone());
                }
                job.append(&clean_snippet[start..end], 0.0, bold_fmt.clone());
                cursor = end;
            }
            None => {
                job.append(&clean_snippet[cursor..], 0.0, normal_fmt);
                break;
            }
        }
    }
    job
}

fn parse_hex_color(hex: &str) -> Color32 {
    let h = hex.trim().trim_start_matches('#');
    if h.len() == 6
        && let (Ok(r), Ok(g), Ok(b)) = (
            u8::from_str_radix(&h[0..2], 16),
            u8::from_str_radix(&h[2..4], 16),
            u8::from_str_radix(&h[4..6], 16),
        )
    {
        return Color32::from_rgb(r, g, b);
    }
    Color32::from_rgb(79, 70, 229)
}

fn color_swatch_dot(ui: &mut Ui, color: Color32, selected: bool, diameter: f32) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(diameter + 4.0), Sense::click());
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    let center = rect.center();
    ui.painter().circle_filled(center, diameter * 0.5, color);
    if selected {
        ui.painter().circle_stroke(
            center,
            diameter * 0.5 + 1.5,
            Stroke::new(2.0, ui.visuals().text_color()),
        );
    }
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_paper(id: &str) -> PaperSummary {
        PaperSummary {
            paper_id: id.to_string(),
            filename: format!("{id}.pdf"),
            title: "Lineage tracing in neural crest development".to_string(),
            authors: "Alexander van Oudenaarden; Marie-Jose de Bruijn".to_string(),
            authors_list: vec![
                "Alexander van Oudenaarden".to_string(),
                "Marie-Jose de Bruijn".to_string(),
            ],
            journal: "Nature".to_string(),
            year: Some(2024),
            doi: Some("https://doi.org/10.1038/s41586-024-00001-x".to_string()),
            has_pdf: true,
            is_read: false,
            is_starred: true,
            added_at: "2026-12-15T14:32:00Z".to_string(),
            tags: vec!["crispr".to_string(), "lineage".to_string()],
            collection_ids: vec!["col1".to_string()],
            ..Default::default()
        }
    }

    #[test]
    fn online_url_prefers_clean_doi_then_fallbacks() {
        let mut p = sample_paper("p1");
        assert_eq!(
            paper_online_url(&p),
            "https://doi.org/10.1038/s41586-024-00001-x"
        );
        p.doi = None;
        p.url = "https://cell.com/article/123".to_string();
        assert_eq!(paper_online_url(&p), "https://cell.com/article/123");
        p.url.clear();
        p.pmid = Some("38123456".to_string());
        assert_eq!(
            paper_online_url(&p),
            "https://pubmed.ncbi.nlm.nih.gov/38123456/"
        );
        p.pmid = None;
        p.arxiv_id = Some("2401.00001".to_string());
        assert_eq!(paper_online_url(&p), "https://arxiv.org/abs/2401.00001");
        p.arxiv_id = None;
        assert!(paper_online_url(&p).starts_with("https://scholar.google.com/scholar?q="));
    }

    #[test]
    fn smart_collection_rules_match_accurately() {
        let p = sample_paper("p1");
        let rules = SmartCollectionRules {
            query: "neural crest".to_string(),
            year_min: Some(2023),
            year_max: Some(2025),
            tag: "CRISPR".to_string(),
            collection_id: "col1".to_string(),
            read_status: "unread".to_string(),
            starred_only: true,
            pdf_status: "has_pdf".to_string(),
            has_notes_only: false,
        };
        assert!(matches_smart_rules(&p, &rules));

        let mut fail_rules = rules.clone();
        fail_rules.has_notes_only = true;
        assert!(!matches_smart_rules(&p, &fail_rules));
    }

    #[test]
    fn author_formatting_handles_particles_and_initials() {
        let p = sample_paper("p1");
        assert_eq!(
            format_library_authors(&p),
            "van Oudenaarden, A.; de Bruijn, M.-J."
        );
        assert!(first_author_surname_sort_key(&p).starts_with("van oudenaarden"));

        // 5 authors -> all 5 shown (no ellipsis)
        let mut p5 = sample_paper("p5");
        p5.authors_list = vec![
            "Alice Adams".into(),
            "Bob Baker".into(),
            "Carol Clark".into(),
            "David Davis".into(),
            "Eve Evans".into(),
        ];
        p5.authors = p5.authors_list.join("; ");
        let f5 = format_library_authors(&p5);
        assert_eq!(f5, "Adams, A.; Baker, B.; Clark, C.; Davis, D.; Evans, E.");
        assert!(!f5.contains('\u{2026}'));

        // 8 authors -> first 3 authors, …, last 2 authors
        let mut p8 = sample_paper("p8");
        p8.authors_list = vec![
            "Alice Adams".into(),
            "Bob Baker".into(),
            "Carol Clark".into(),
            "David Davis".into(),
            "Eve Evans".into(),
            "Frank Foster".into(),
            "Grace Green".into(),
            "Henry Hall".into(),
        ];
        p8.authors = p8.authors_list.join("; ");
        assert_eq!(
            format_library_authors(&p8),
            "Adams, A.; Baker, B.; Clark, C.; \u{2026}; Green, G.; Hall, H."
        );

        // Pre-ellipsized legacy string with 5 names preserves first 3 … last 2
        let mut p_legacy = sample_paper("pl");
        p_legacy.authors_list.clear();
        p_legacy.authors = "Alice Adams, Bob Baker, Carol Clark, \u{2026}, Grace Green, Henry Hall".into();
        assert_eq!(
            format_library_authors(&p_legacy),
            "Adams, A.; Baker, B.; Clark, C.; \u{2026}; Green, G.; Hall, H."
        );
    }

    #[test]
    fn bibtex_and_ris_formatters_include_core_fields() {
        let p = sample_paper("p1");
        let bib = format_paper_bibtex(&p);
        assert!(bib.contains("@article{"));
        assert!(bib.contains("journal = {Nature}"));
        assert!(bib.contains("year = {2024}"));
        let ris = format_paper_ris(&p);
        assert!(ris.contains("TY  - JOUR"));
        assert!(ris.contains("JO  - Nature"));
        assert!(ris.contains("ER  - "));
    }

    #[test]
    fn bulk_urls_preserves_order_and_deduplicates() {
        let p1 = sample_paper("p1");
        let mut p2 = sample_paper("p2");
        p2.doi = Some("10.1016/j.cell.2024.01.001".to_string());
        let mut p3 = sample_paper("p3");
        p3.doi = p1.doi.clone(); // duplicate URL
        let all = vec![p1.clone(), p2.clone(), p3.clone()];
        let visible = vec![&all[1], &all[0]];
        let sel = BTreeSet::from(["p1".to_string(), "p2".to_string(), "p3".to_string()]);
        let urls = compute_bulk_urls(&sel, &visible, &all);
        assert_eq!(
            urls,
            vec![
                "https://doi.org/10.1016/j.cell.2024.01.001",
                "https://doi.org/10.1038/s41586-024-00001-x",
            ]
        );
    }

    #[test]
    fn added_date_formats_rfc3339_and_sqlite_timestamps() {
        let (short, full) = format_added_date("2026-12-15T14:32:00Z").unwrap();
        assert_eq!(short, "Dec 15, 2026");
        assert_eq!(full, "Dec 15, 2026 14:32");

        let (short2, _) = format_added_date("2024-03-07 09:05:11").unwrap();
        assert_eq!(short2, "Mar 7, 2024");

        let (short3, _) = format_added_date("2021-01-20").unwrap();
        assert_eq!(short3, "Jan 20, 2021");

        assert!(format_added_date("").is_none());
    }

    fn visible_ids() -> Vec<String> {
        ["a", "b", "c", "d", "e", "f"]
            .into_iter()
            .map(str::to_string)
            .collect()
    }

    fn id_set(ids: &[&str]) -> BTreeSet<String> {
        ids.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn plain_click_sets_anchor_and_clears_multi_selection() {
        let order = visible_ids();
        let mut st = LibraryViewState::new();
        st.selected_ids = id_set(&["a", "b", "c"]);

        st.handle_row_selection("d", &order, false, false, false);

        assert_eq!(st.selected_paper_id.as_deref(), Some("d"));
        assert_eq!(st.selection_anchor_id.as_deref(), Some("d"));
        assert!(st.selected_ids.is_empty());
    }

    #[test]
    fn ctrl_click_adds_prior_focused_paper_and_toggles_individual_rows() {
        let order = visible_ids();
        let mut st = LibraryViewState::new();

        // Plain click A -> focused A, anchor A, no bulk checks
        st.handle_row_selection("a", &order, false, false, false);
        assert_eq!(st.selected_paper_id.as_deref(), Some("a"));
        assert_eq!(st.selection_anchor_id.as_deref(), Some("a"));
        assert!(st.selected_ids.is_empty());

        // Ctrl+Click B -> selects BOTH A and B
        st.handle_row_selection("b", &order, false, true, false);
        assert_eq!(st.selected_ids, id_set(&["a", "b"]));
        assert_eq!(st.selected_paper_id.as_deref(), Some("b"));
        assert_eq!(st.selection_anchor_id.as_deref(), Some("b"));

        // Ctrl+Click A again -> removes A leaving B
        st.handle_row_selection("a", &order, false, true, false);
        assert_eq!(st.selected_ids, id_set(&["b"]));
        assert_eq!(st.selected_paper_id.as_deref(), Some("a"));
        assert_eq!(st.selection_anchor_id.as_deref(), Some("a"));
    }

    #[test]
    fn shift_click_selects_range_and_preserves_anchor_when_shrinking() {
        let order = visible_ids();
        let mut st = LibraryViewState::new();

        st.handle_row_selection("a", &order, false, false, false);
        st.handle_row_selection("d", &order, true, false, false);
        assert_eq!(st.selected_ids, id_set(&["a", "b", "c", "d"]));
        assert_eq!(st.selection_anchor_id.as_deref(), Some("a"));
        assert_eq!(st.selected_paper_id.as_deref(), Some("d"));

        // Subsequent Shift+Click on B shrinks range to [A, B] while preserving anchor A
        st.handle_row_selection("b", &order, true, false, false);
        assert_eq!(st.selected_ids, id_set(&["a", "b"]));
        assert_eq!(st.selection_anchor_id.as_deref(), Some("a"));
        assert_eq!(st.selected_paper_id.as_deref(), Some("b"));
    }

    #[test]
    fn reverse_shift_click_selects_upward_range() {
        let order = visible_ids();
        let mut st = LibraryViewState::new();

        st.handle_row_selection("d", &order, false, false, false);
        st.handle_row_selection("b", &order, true, false, false);
        assert_eq!(st.selected_ids, id_set(&["b", "c", "d"]));
        assert_eq!(st.selection_anchor_id.as_deref(), Some("d"));
        assert_eq!(st.selected_paper_id.as_deref(), Some("b"));
    }

    #[test]
    fn ctrl_shift_click_unions_second_contiguous_range() {
        let order = visible_ids();
        let mut st = LibraryViewState::new();

        // First range: [a, b]
        st.handle_row_selection("a", &order, false, false, false);
        st.handle_row_selection("b", &order, true, false, false);
        assert_eq!(st.selected_ids, id_set(&["a", "b"]));

        // Ctrl+Click d -> keeps {a, b}, adds d, moves anchor to d
        st.handle_row_selection("d", &order, false, true, false);
        assert_eq!(st.selected_ids, id_set(&["a", "b", "d"]));
        assert_eq!(st.selection_anchor_id.as_deref(), Some("d"));

        // Ctrl+Shift+Click f -> unions [d, e, f] with existing {a, b, d}
        st.handle_row_selection("f", &order, true, true, false);
        assert_eq!(st.selected_ids, id_set(&["a", "b", "d", "e", "f"]));
        assert_eq!(st.selection_anchor_id.as_deref(), Some("d"));
        assert_eq!(st.selected_paper_id.as_deref(), Some("f"));
    }

    #[test]
    fn checkbox_click_and_shift_checkbox_union_cleanly() {
        let order = visible_ids();
        let mut st = LibraryViewState::new();
        // Simulate auto-focused first paper on load with no checkboxes checked
        st.selected_paper_id = Some("a".to_string());

        // Clicking checkbox C checks only C without pulling in auto-focused A
        st.handle_row_selection("c", &order, false, false, true);
        assert_eq!(st.selected_ids, id_set(&["c"]));
        assert_eq!(st.selection_anchor_id.as_deref(), Some("c"));

        // Shift+Click checkbox E unions [c, d, e]
        st.handle_row_selection("e", &order, true, false, true);
        assert_eq!(st.selected_ids, id_set(&["c", "d", "e"]));
        assert_eq!(st.selection_anchor_id.as_deref(), Some("c"));
        assert_eq!(st.selected_paper_id.as_deref(), Some("e"));
    }

    #[test]
    fn select_all_visible_and_clear_selection_work() {
        let order = visible_ids();
        let mut st = LibraryViewState::new();
        st.selected_ids = id_set(&["stale_hidden"]);

        st.select_all_visible(&order);
        assert_eq!(st.selected_ids, id_set(&["a", "b", "c", "d", "e", "f"]));
        assert_eq!(st.selection_anchor_id.as_deref(), Some("a"));

        st.clear_selection();
        assert!(st.selected_ids.is_empty());
        assert!(st.selection_anchor_id.is_none());
    }

    #[test]
    fn right_inspector_panel_never_runaway_expands_and_resizes_both_ways() {
        let ctx = egui::Context::default();
        crate::theme::apply_theme(&ctx, true);

        let paper = PaperSummary {
            paper_id: "p1".to_string(),
            filename: "Smith_2025_Lineage.pdf".to_string(),
            title: "Lineage tracing with high clonal barcode diversity across mammalian development".to_string(),
            authors: "Smith, J. A.; Doe, B. C.; Nguyen, K.".to_string(),
            journal: "Nature Biotechnology".to_string(),
            year: Some(2025),
            volume: "43".to_string(),
            issue: "5".to_string(),
            pages: "512-525".to_string(),
            doi: Some("10.1038/s41587-025-00001-x".to_string()),
            abstract_text: "A long abstract describing lineage tracing across tissues and timepoints with clonal barcoding.".to_string(),
            has_pdf: true,
            metadata_status: "verified".to_string(),
            metadata_source: "crossref+openalex".to_string(),
            citation_count: Some(128),
            tags: vec!["lineage tracing".to_string(), "barcoding".to_string()],
            ..Default::default()
        };
        let papers = vec![paper];
        let collections = vec![CollectionItem {
            id: "c1".to_string(),
            name: "Core Lineage".to_string(),
            paper_count: 1,
            ..Default::default()
        }];

        let mut st = LibraryViewState::new();
        st.inspector_open = true;
        st.selected_paper_id = Some("p1".to_string());

        let run_frame = |st: &mut LibraryViewState, raw: egui::RawInput| -> f32 {
            let mut panel_w = 0.0_f32;
            let mut out = ctx.run_ui(raw, |ui| {
                let ctx_data = LibraryViewContext {
                    papers: &papers,
                    collections: &collections,
                    smart_collections: &[],
                    search_results: None,
                    active_paper_id: None,
                    open_tab_ids: &[],
                    watched_folder_enabled: false,
                    busy_label: None,
                    duplicate_group_count: 0,
                    default_citation_style: "nature",
                };
                let _ = st.show(ui, &ctx_data);
                if let Some(ps) = egui::containers::panel::PanelState::load(
                    ui,
                    Id::new("lit_library_inspector_v2"),
                ) {
                    panel_w = ps.outer_rect.width();
                }
            });
            out.textures_delta.clear();
            panel_w
        };

        let make_raw = |events: Vec<egui::Event>| {
            let mut raw = egui::RawInput::default();
            raw.screen_rect = Some(Rect::from_min_size(
                egui::Pos2::ZERO,
                Vec2::new(1400.0, 820.0),
            ));
            raw.events = events;
            raw
        };

        // 1. Idle stability across 10 frames: zero runaway expansion!
        let _ = run_frame(&mut st, make_raw(vec![]));
        let w_initial = run_frame(&mut st, make_raw(vec![]));
        let mut w_after = w_initial;
        for _ in 0..10 {
            w_after = run_frame(&mut st, make_raw(vec![]));
        }
        assert!(
            (w_after - w_initial).abs() < 0.5,
            "Library right inspector drifted when idle: initial={w_initial:.2}, after 10 frames={w_after:.2}"
        );

        // 2. Drag left edge leftward by 70px -> expands & stays stable!
        let left_x = 1400.0 - w_after;
        let y = 400.0;
        let _ = run_frame(&mut st, make_raw(vec![egui::Event::PointerMoved(pos2(left_x, y))]));
        let _ = run_frame(
            &mut st,
            make_raw(vec![egui::Event::PointerButton {
                pos: pos2(left_x, y),
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::NONE,
            }]),
        );
        let _ = run_frame(
            &mut st,
            make_raw(vec![egui::Event::PointerMoved(pos2(left_x - 70.0, y))]),
        );
        let _ = run_frame(
            &mut st,
            make_raw(vec![egui::Event::PointerButton {
                pos: pos2(left_x - 70.0, y),
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: Modifiers::NONE,
            }]),
        );
        let w_expanded = run_frame(&mut st, make_raw(vec![]));
        let mut w_expanded_idle = w_expanded;
        for _ in 0..6 {
            w_expanded_idle = run_frame(&mut st, make_raw(vec![]));
        }
        assert!(
            w_expanded > w_after + 50.0,
            "Library inspector failed to expand: before={w_after:.2}, after={w_expanded:.2}"
        );
        assert!(
            (w_expanded_idle - w_expanded).abs() < 0.5,
            "Library inspector kept expanding after release: expanded={w_expanded:.2}, idle={w_expanded_idle:.2}"
        );

        // 3. Drag left edge rightward by 90px -> shrinks cleanly & stays stable!
        let left_x2 = 1400.0 - w_expanded_idle;
        let _ = run_frame(&mut st, make_raw(vec![egui::Event::PointerMoved(pos2(left_x2, y))]));
        let _ = run_frame(
            &mut st,
            make_raw(vec![egui::Event::PointerButton {
                pos: pos2(left_x2, y),
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::NONE,
            }]),
        );
        let _ = run_frame(
            &mut st,
            make_raw(vec![egui::Event::PointerMoved(pos2(left_x2 + 90.0, y))]),
        );
        let _ = run_frame(
            &mut st,
            make_raw(vec![egui::Event::PointerButton {
                pos: pos2(left_x2 + 90.0, y),
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: Modifiers::NONE,
            }]),
        );
        let w_shrunk = run_frame(&mut st, make_raw(vec![]));
        let mut w_shrunk_idle = w_shrunk;
        for _ in 0..6 {
            w_shrunk_idle = run_frame(&mut st, make_raw(vec![]));
        }
        assert!(
            w_shrunk < w_expanded_idle - 60.0,
            "Library inspector failed to shrink: before={w_expanded_idle:.2}, after={w_shrunk:.2}"
        );
        assert!(
            (w_shrunk_idle - w_shrunk).abs() < 0.5,
            "Library inspector re-expanded after shrink: shrunk={w_shrunk:.2}, idle={w_shrunk_idle:.2}"
        );

        // 4. Drag left edge far rightward (attempting to shrink well past min_size=240px down to 80px)
        //    -> inspector MUST stay open (never auto-collapse!) and clamp cleanly around 240px!
        let left_x3 = 1400.0 - w_shrunk_idle;
        let _ = run_frame(&mut st, make_raw(vec![egui::Event::PointerMoved(pos2(left_x3, y))]));
        let _ = run_frame(
            &mut st,
            make_raw(vec![egui::Event::PointerButton {
                pos: pos2(left_x3, y),
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::NONE,
            }]),
        );
        let _ = run_frame(
            &mut st,
            make_raw(vec![egui::Event::PointerMoved(pos2(1400.0 - 200.0, y))]),
        );
        let _ = run_frame(
            &mut st,
            make_raw(vec![egui::Event::PointerMoved(pos2(1400.0 - 80.0, y))]),
        );
        let _ = run_frame(
            &mut st,
            make_raw(vec![egui::Event::PointerButton {
                pos: pos2(1400.0 - 80.0, y),
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: Modifiers::NONE,
            }]),
        );
        let w_clamped = run_frame(&mut st, make_raw(vec![]));
        let mut w_clamped_idle = w_clamped;
        for _ in 0..6 {
            w_clamped_idle = run_frame(&mut st, make_raw(vec![]));
        }
        assert!(
            st.inspector_open,
            "Library right inspector disappeared/auto-collapsed when dragged past min_size"
        );
        assert!(
            (238.0..=245.0).contains(&w_clamped),
            "Library inspector did not clamp cleanly at min_size=240: got {w_clamped:.2}"
        );
        assert!(
            (w_clamped_idle - w_clamped).abs() < 0.5,
            "Library inspector drifted after clamping at min_size: clamped={w_clamped:.2}, idle={w_clamped_idle:.2}"
        );
    }

    #[test]
    fn sidebar_renders_duplicate_count_badge_cleanly() {
        let ctx = egui::Context::default();
        crate::theme::apply_theme(&ctx, true);
        let papers = vec![sample_paper("p1")];
        let mut st = LibraryViewState::new();
        let mut raw = egui::RawInput::default();
        raw.screen_rect = Some(Rect::from_min_size(
            egui::Pos2::ZERO,
            Vec2::new(1280.0, 800.0),
        ));
        let mut out = ctx.run_ui(raw, |ui| {
            let ctx_data = LibraryViewContext {
                papers: &papers,
                collections: &[],
                smart_collections: &[],
                search_results: None,
                active_paper_id: None,
                open_tab_ids: &[],
                watched_folder_enabled: false,
                busy_label: None,
                duplicate_group_count: 3,
                default_citation_style: "nature",
            };
            let _ = st.show(ui, &ctx_data);
        });
        out.textures_delta.clear();
        assert!(!out.shapes.is_empty());
    }
}
