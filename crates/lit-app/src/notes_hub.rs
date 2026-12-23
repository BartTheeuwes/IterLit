use std::collections::{BTreeMap, BTreeSet};

use egui::{
    Align, Color32, ComboBox, CornerRadius, Frame, Id, Layout, Margin, RichText, ScrollArea, Sense,
    Stroke, TextEdit, Ui, Vec2,
};
use crate::icons::{self, Icon};
use lit_core::models::{
    AnnotationUpdate, CollectionItem, HighlightsHubItem, default_highlight_labels,
    highlight_rgb_f32,
};

const HIGHLIGHT_COLORS: [&str; 6] = ["yellow", "green", "blue", "pink", "orange", "purple"];

/// Filter category for items in the Highlights & Notes Hub.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NotesHubItemType {
    #[default]
    All,
    Highlights,
    Comments,
    PanelNotes,
    Notebooks,
}

impl NotesHubItemType {
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All Items",
            Self::Highlights => "Highlights",
            Self::Comments => "Comments",
            Self::PanelNotes => "Figure Panel Notes",
            Self::Notebooks => "Paper Notebooks",
        }
    }

    pub fn matches_item(self, item: &HighlightsHubItem) -> bool {
        match self {
            Self::All => true,
            Self::Highlights => item.item_type == "highlight",
            Self::Comments => item.item_type == "note",
            Self::PanelNotes => item.item_type == "panel_note",
            Self::Notebooks => item.item_type == "notebook" || item.kind == "notebook",
        }
    }

    pub const ALL: [Self; 5] = [
        Self::All,
        Self::Highlights,
        Self::Comments,
        Self::PanelNotes,
        Self::Notebooks,
    ];
}

/// Actions emitted by [`NotesHubState::show`] for the host application.
#[derive(Debug, Clone)]
pub enum NotesHubAction {
    OpenPaperAtPage(String, usize),
    UpdateAnnotation(String, AnnotationUpdate),
    DeleteAnnotation(String),
    /// Emitted after exporting a Markdown digest via `rfd::FileDialog` (carries saved file path).
    ExportMarkdown(String),
    /// Emitted after copying a Markdown digest via `arboard` (carries the rendered Markdown text).
    #[allow(dead_code)]
    CopyMarkdown(String),
    Refresh,
}

/// Persistent UI state for the Cross-Paper Highlights & Notes Hub.
#[derive(Debug, Clone)]
pub struct NotesHubState {
    pub query: String,
    pub color_filter: Option<String>,
    pub item_type_filter: NotesHubItemType,
    pub collection_filter: Option<String>,
    pub tag_filter: Option<String>,
    pub group_by_paper: bool,

    editing_id: Option<String>,
    editing_comment: String,
    editing_color: String,
    confirm_delete_id: Option<String>,
    toast: Option<(String, bool, f64)>, // (text, is_error, until_time)
}

impl Default for NotesHubState {
    fn default() -> Self {
        Self::new()
    }
}

impl NotesHubState {
    pub fn new() -> Self {
        Self {
            query: String::new(),
            color_filter: None,
            item_type_filter: NotesHubItemType::All,
            collection_filter: None,
            tag_filter: None,
            group_by_paper: true,
            editing_id: None,
            editing_comment: String::new(),
            editing_color: "yellow".to_string(),
            confirm_delete_id: None,
            toast: None,
        }
    }

    pub fn has_active_filters(&self) -> bool {
        !self.query.trim().is_empty()
            || self.color_filter.is_some()
            || self.item_type_filter != NotesHubItemType::All
            || self.collection_filter.is_some()
            || self.tag_filter.is_some()
    }

    pub fn clear_filters(&mut self) {
        self.query.clear();
        self.color_filter = None;
        self.item_type_filter = NotesHubItemType::All;
        self.collection_filter = None;
        self.tag_filter = None;
    }

    /// Returns all items matching the current search query, type, color, collection, and tag filters.
    pub fn filter_items<'a>(&self, items: &'a [HighlightsHubItem]) -> Vec<&'a HighlightsHubItem> {
        let tokens: Vec<String> = self
            .query
            .trim()
            .to_lowercase()
            .split_whitespace()
            .map(str::to_string)
            .collect();

        items
            .iter()
            .filter(|item| {
                if !self.item_type_filter.matches_item(item) {
                    return false;
                }
                if let Some(col) = &self.color_filter
                    && !item.color.eq_ignore_ascii_case(col)
                {
                    return false;
                }
                if let Some(cid) = &self.collection_filter
                    && !item.paper_collection_ids.iter().any(|id| id == cid)
                {
                    return false;
                }
                if let Some(tag) = &self.tag_filter
                    && !item
                        .paper_tags
                        .iter()
                        .any(|t| t.eq_ignore_ascii_case(tag))
                {
                    return false;
                }
                if !tokens.is_empty() {
                    let hay = format!(
                        "{} {} {} {} {} {} {}",
                        item.selected_text,
                        item.comment,
                        item.paper_title,
                        item.paper_authors,
                        item.paper_journal,
                        item.figure_id.as_deref().unwrap_or(""),
                        item.paper_tags.join(" ")
                    )
                    .to_lowercase();
                    if !tokens.iter().all(|t| hay.contains(t.as_str())) {
                        return false;
                    }
                }
                true
            })
            .collect()
    }

    /// Counts occurrences of each highlight color across `items`.
    pub fn compute_color_counts(items: &[HighlightsHubItem]) -> BTreeMap<String, usize> {
        let mut counts = BTreeMap::new();
        for c in HIGHLIGHT_COLORS {
            counts.insert(c.to_string(), 0);
        }
        for item in items {
            if !item.color.is_empty() {
                let key = item.color.to_ascii_lowercase();
                *counts.entry(key).or_insert(0) += 1;
            }
        }
        counts
    }

    /// Renders a clean Markdown digest grouped by paper for export or clipboard copy.
    pub fn render_markdown_digest(
        items: &[&HighlightsHubItem],
        highlight_labels: &BTreeMap<String, String>,
    ) -> String {
        let defaults = default_highlight_labels();
        let mut grouped: Vec<(String, Vec<&HighlightsHubItem>)> = Vec::new();
        let mut index_map: BTreeMap<String, usize> = BTreeMap::new();

        for &item in items {
            if let Some(&idx) = index_map.get(&item.paper_id) {
                grouped[idx].1.push(item);
            } else {
                let idx = grouped.len();
                index_map.insert(item.paper_id.clone(), idx);
                grouped.push((item.paper_id.clone(), vec![item]));
            }
        }

        let mut out = String::new();
        out.push_str("# IterLit Highlights & Notes Digest\n\n");
        out.push_str(&format!(
            "_{} item{} across {} paper{}_\n\n",
            items.len(),
            if items.len() == 1 { "" } else { "s" },
            grouped.len(),
            if grouped.len() == 1 { "" } else { "s" }
        ));

        for (_, paper_items) in grouped {
            let first = paper_items[0];
            out.push_str(&format!(
                "## {}{}\n",
                first.paper_title,
                first
                    .paper_year
                    .map(|y| format!(" ({y})"))
                    .unwrap_or_default()
            ));
            let mut meta_parts = Vec::new();
            let compact_authors = lit_core::metadata::format_authors_compact_str(&first.paper_authors);
            if !compact_authors.is_empty() {
                meta_parts.push(compact_authors);
            }
            if !first.paper_journal.trim().is_empty() {
                meta_parts.push(first.paper_journal.trim().to_string());
            }
            if !meta_parts.is_empty() {
                out.push_str(&format!("_{}_\n\n", meta_parts.join(" · ")));
            } else {
                out.push('\n');
            }

            for item in paper_items {
                let kind_tag = match item.item_type.as_str() {
                    "highlight" => {
                        let color_key = item.color.to_ascii_lowercase();
                        let label = highlight_labels
                            .get(&color_key)
                            .or_else(|| defaults.get(&color_key))
                            .map(String::as_str)
                            .unwrap_or("Highlight");
                        format!("**{label}** (p. {})", item.page.max(1))
                    }
                    "note" => format!("**Comment** (p. {})", item.page.max(1)),
                    "panel_note" => {
                        let fig = item.figure_id.as_deref().unwrap_or("Figure");
                        let panel = item
                            .panel_label
                            .as_deref()
                            .filter(|p| !p.is_empty() && !p.eq_ignore_ascii_case("full"))
                            .map(|p| format!(" · Panel {}", p.to_uppercase()))
                            .unwrap_or_default();
                        format!("**{fig}{panel}** (p. {})", item.page.max(1))
                    }
                    _ => "**Paper Notebook**".to_string(),
                };

                out.push_str(&format!("- {kind_tag}\n"));
                if !item.selected_text.trim().is_empty() {
                    let quote = item.selected_text.trim().replace('\n', "\n  > ");
                    out.push_str(&format!("  > {quote}\n"));
                }
                if !item.comment.trim().is_empty() {
                    let body = item.comment.trim().replace('\n', "\n  ");
                    out.push_str(&format!("  {body}\n"));
                }
                out.push('\n');
            }
        }

        out
    }

    /// Renders the full Cross-Paper Highlights & Notes Hub view.
    pub fn show(
        &mut self,
        ui: &mut Ui,
        items: &[HighlightsHubItem],
        collections: &[CollectionItem],
        highlight_labels: &BTreeMap<String, String>,
    ) -> Vec<NotesHubAction> {
        let mut actions = Vec::new();
        let dark = ui.visuals().dark_mode;
        let accent = accent_indigo(dark);
        let muted = muted_color(dark);
        let now = ui.ctx().input(|i| i.time);

        if let Some((_, _, until)) = &self.toast
            && now > *until
        {
            self.toast = None;
        }

        let defaults = default_highlight_labels();
        let color_counts = Self::compute_color_counts(items);
        let filtered = self.filter_items(items);

        // Unique sorted tags across all hub items
        let all_tags: Vec<String> = items
            .iter()
            .flat_map(|i| i.paper_tags.iter().cloned())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();

        // Group filtered items by paper_id preserving appearance order
        let mut grouped: Vec<(String, Vec<&HighlightsHubItem>)> = Vec::new();
        let mut paper_idx: BTreeMap<&str, usize> = BTreeMap::new();
        for &it in &filtered {
            if let Some(&idx) = paper_idx.get(it.paper_id.as_str()) {
                grouped[idx].1.push(it);
            } else {
                let idx = grouped.len();
                paper_idx.insert(it.paper_id.as_str(), idx);
                grouped.push((it.paper_id.clone(), vec![it]));
            }
        }

        // ---------------- LEFT FILTER SIDEBAR ----------------
        egui::Panel::left(Id::new("lit_notes_hub_sidebar"))
            .resizable(true)
            .default_size(236.0)
            .size_range(190.0..=320.0)
            .show(ui, |ui| {
                ScrollArea::vertical()
                    .id_salt("lit_notes_hub_sidebar_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.add_space(4.0);
                        // Search box
                        ui.horizontal(|ui| {
                            let w = (ui.available_width() - 24.0).max(120.0);
                            ui.add(
                                TextEdit::singleline(&mut self.query)
                                    .hint_text("Search highlights & notes...")
                                    .desired_width(w),
                            );
                            if !self.query.is_empty()
                                && icons::close_x_button(ui, 20.0, "Clear search").clicked()
                            {
                                self.query.clear();
                            }
                        });

                        ui.add_space(10.0);
                        ui.label(
                            RichText::new("ITEM TYPE")
                                .size(10.5)
                                .strong()
                                .color(muted),
                        );
                        ui.add_space(4.0);
                        for ty in NotesHubItemType::ALL {
                            let cnt = items.iter().filter(|i| ty.matches_item(i)).count();
                            let active = self.item_type_filter == ty;
                            let fill = if active {
                                active_nav_bg(dark)
                            } else {
                                Color32::TRANSPARENT
                            };
                            let resp = Frame::new()
                                .fill(fill)
                                .corner_radius(CornerRadius::same(5))
                                .inner_margin(Margin::symmetric(8, 4))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new(ty.label()).size(12.5).color(if active {
                                                accent
                                            } else {
                                                ui.visuals().text_color()
                                            }),
                                        );
                                        ui.with_layout(
                                            Layout::right_to_left(Align::Center),
                                            |ui| {
                                                ui.label(
                                                    RichText::new(cnt.to_string())
                                                        .size(11.0)
                                                        .color(muted),
                                                );
                                            },
                                        );
                                    });
                                })
                                .response
                                .interact(Sense::click());
                            if resp.clicked() {
                                self.item_type_filter = ty;
                                if ty == NotesHubItemType::Notebooks {
                                    self.color_filter = None;
                                }
                            }
                        }

                        ui.add_space(10.0);
                        ui.separator();
                        ui.add_space(6.0);

                        // Highlight colors with live counts
                        ui.label(
                            RichText::new("HIGHLIGHT COLORS")
                                .size(10.5)
                                .strong()
                                .color(muted),
                        );
                        ui.add_space(4.0);

                        let all_colors_active = self.color_filter.is_none();
                        let all_resp = Frame::new()
                            .fill(if all_colors_active {
                                active_nav_bg(dark)
                            } else {
                                Color32::TRANSPARENT
                            })
                            .corner_radius(CornerRadius::same(5))
                            .inner_margin(Margin::symmetric(8, 4))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.label(
                                    RichText::new("All Colors").size(12.5).color(
                                        if all_colors_active {
                                            accent
                                        } else {
                                            ui.visuals().text_color()
                                        },
                                    ),
                                );
                            })
                            .response
                            .interact(Sense::click());
                        if all_resp.clicked() {
                            self.color_filter = None;
                        }

                        for color_id in HIGHLIGHT_COLORS {
                            let label = highlight_labels
                                .get(color_id)
                                .or_else(|| defaults.get(color_id))
                                .map(String::as_str)
                                .unwrap_or(color_id);
                            let cnt = color_counts.get(color_id).copied().unwrap_or(0);
                            let active = self.color_filter.as_deref() == Some(color_id);
                            let resp = Frame::new()
                                .fill(if active {
                                    active_nav_bg(dark)
                                } else {
                                    Color32::TRANSPARENT
                                })
                                .corner_radius(CornerRadius::same(5))
                                .inner_margin(Margin::symmetric(8, 4))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.horizontal(|ui| {
                                        paint_dot(ui, highlight_color32(color_id), 5.0);
                                        ui.label(RichText::new(label).size(12.5).color(
                                            if active {
                                                accent
                                            } else {
                                                ui.visuals().text_color()
                                            },
                                        ));
                                        ui.with_layout(
                                            Layout::right_to_left(Align::Center),
                                            |ui| {
                                                ui.label(
                                                    RichText::new(cnt.to_string())
                                                        .size(11.0)
                                                        .color(muted),
                                                );
                                            },
                                        );
                                    });
                                })
                                .response
                                .interact(Sense::click());
                            if resp.clicked() {
                                if active {
                                    self.color_filter = None;
                                } else {
                                    self.color_filter = Some(color_id.to_string());
                                    if self.item_type_filter == NotesHubItemType::Notebooks {
                                        self.item_type_filter = NotesHubItemType::All;
                                    }
                                }
                            }
                        }

                        ui.add_space(10.0);
                        ui.separator();
                        ui.add_space(6.0);

                        // Collection dropdown
                        ui.label(
                            RichText::new("COLLECTION & TAG")
                                .size(10.5)
                                .strong()
                                .color(muted),
                        );
                        ui.add_space(4.0);
                        let col_text = match &self.collection_filter {
                            None => "All Collections".to_string(),
                            Some(cid) => collections
                                .iter()
                                .find(|c| &c.id == cid)
                                .map(|c| c.name.clone())
                                .unwrap_or_else(|| cid.clone()),
                        };
                        ComboBox::from_id_salt("lit_hub_col_filter")
                            .width(ui.available_width())
                            .selected_text(col_text)
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    &mut self.collection_filter,
                                    None,
                                    "All Collections",
                                );
                                for c in collections {
                                    ui.selectable_value(
                                        &mut self.collection_filter,
                                        Some(c.id.clone()),
                                        &c.name,
                                    );
                                }
                            });

                        ui.add_space(4.0);
                        let tag_text = match &self.tag_filter {
                            None => "All Tags".to_string(),
                            Some(t) => format!("#{t}"),
                        };
                        ComboBox::from_id_salt("lit_hub_tag_filter")
                            .width(ui.available_width())
                            .selected_text(tag_text)
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut self.tag_filter, None, "All Tags");
                                for t in &all_tags {
                                    ui.selectable_value(
                                        &mut self.tag_filter,
                                        Some(t.clone()),
                                        format!("#{t}"),
                                    );
                                }
                            });

                        if self.has_active_filters() {
                            ui.add_space(8.0);
                            if ui.button("Reset Filters").clicked() {
                                self.clear_filters();
                            }
                        }
                    });
            });

        // ---------------- MAIN NOTES HUB CONTENT ----------------
        egui::CentralPanel::default().show(ui, |ui| {
            // Header bar
            ui.horizontal_wrapped(|ui| {
                ui.vertical(|ui| {
                    ui.label(RichText::new("Highlights & Notes Hub").size(17.0).strong());
                    ui.label(
                        RichText::new(format!(
                            "{} item{} across {} paper{}",
                            filtered.len(),
                            if filtered.len() == 1 { "" } else { "s" },
                            grouped.len(),
                            if grouped.len() == 1 { "" } else { "s" }
                        ))
                        .size(12.0)
                        .color(muted),
                    );
                });

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    // Export filtered digest via rfd
                    let export_btn = egui::Button::new(
                        RichText::new("Export Filtered (.md)")
                            .color(Color32::WHITE)
                            .strong(),
                    )
                    .fill(accent);
                    if ui
                        .add_enabled(!filtered.is_empty(), export_btn)
                        .on_hover_text("Save filtered highlights & notes as a Markdown file")
                        .clicked()
                    {
                        let md = Self::render_markdown_digest(&filtered, highlight_labels);
                        if let Some(path) = rfd::FileDialog::new()
                            .set_title("Export Highlights & Notes Digest")
                            .set_file_name("iterlit_notes_digest.md")
                            .add_filter("Markdown", &["md"])
                            .save_file()
                        {
                            match std::fs::write(&path, &md) {
                                Ok(()) => {
                                    let pstr = path.to_string_lossy().into_owned();
                                    self.toast =
                                        Some((format!("Exported digest to {pstr}"), false, now + 3.5));
                                    actions.push(NotesHubAction::ExportMarkdown(pstr));
                                }
                                Err(err) => {
                                    self.toast =
                                        Some((format!("Failed to export: {err}"), true, now + 4.0));
                                }
                            }
                        }
                    }

                    // Export all digest when filters narrow the list
                    if self.has_active_filters()
                        && !items.is_empty()
                        && ui
                            .button("Export All (.md)")
                            .on_hover_text("Save all library highlights & notes to Markdown")
                            .clicked()
                    {
                        let all_refs: Vec<&HighlightsHubItem> = items.iter().collect();
                        let md = Self::render_markdown_digest(&all_refs, highlight_labels);
                        if let Some(path) = rfd::FileDialog::new()
                            .set_title("Export All Highlights & Notes")
                            .set_file_name("iterlit_all_notes.md")
                            .add_filter("Markdown", &["md"])
                            .save_file()
                        {
                            match std::fs::write(&path, &md) {
                                Ok(()) => {
                                    let pstr = path.to_string_lossy().into_owned();
                                    self.toast = Some((
                                        format!("Exported all notes to {pstr}"),
                                        false,
                                        now + 3.5,
                                    ));
                                    actions.push(NotesHubAction::ExportMarkdown(pstr));
                                }
                                Err(err) => {
                                    self.toast =
                                        Some((format!("Failed to export: {err}"), true, now + 4.0));
                                }
                            }
                        }
                    }

                    // Copy Markdown to clipboard via arboard
                    if ui
                        .add_enabled(!filtered.is_empty(), egui::Button::new("Copy Markdown"))
                        .on_hover_text("Copy the filtered Markdown digest to clipboard")
                        .clicked()
                    {
                        let md = Self::render_markdown_digest(&filtered, highlight_labels);
                        if let Ok(mut cb) = arboard::Clipboard::new() {
                            let _ = cb.set_text(md.clone());
                        }
                        self.toast =
                            Some(("Copied Markdown digest to clipboard!".to_string(), false, now + 2.5));
                        actions.push(NotesHubAction::CopyMarkdown(md));
                    }

                    if ui.button("Refresh").clicked() {
                        actions.push(NotesHubAction::Refresh);
                    }

                    // Group by Paper vs Chronological Feed segmented toggle
                    ui.selectable_value(&mut self.group_by_paper, false, "Chronological");
                    ui.selectable_value(&mut self.group_by_paper, true, "Group by Paper");
                });
            });

            if let Some((msg, is_err, _)) = &self.toast {
                ui.add_space(4.0);
                let col = if *is_err {
                    danger_red(dark)
                } else {
                    Color32::from_rgb(5, 150, 105)
                };
                Frame::new()
                    .fill(col.gamma_multiply(0.14))
                    .stroke(Stroke::new(1.0, col.gamma_multiply(0.45)))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::symmetric(10, 5))
                    .show(ui, |ui| {
                        ui.label(RichText::new(msg).size(12.0).color(col));
                    });
            }

            ui.add_space(6.0);
            ui.separator();
            ui.add_space(6.0);

            if filtered.is_empty() {
                ui.add_space(48.0);
                ui.vertical_centered(|ui| {
                    ui.label(
                        RichText::new("No matching highlights or notes")
                            .size(15.0)
                            .strong()
                            .color(muted),
                    );
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("Highlight passages, leave figure-panel comments, or write paper notebooks while reading - everything stays searchable here.")
                            .size(12.0)
                            .color(muted),
                    );
                });
                return;
            }

            ScrollArea::vertical()
                .id_salt("lit_notes_hub_feed_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    if self.group_by_paper {
                        for (pid, paper_items) in &grouped {
                            let first = paper_items[0];
                            Frame::new()
                                .fill(if dark {
                                    Color32::from_rgb(24, 28, 38)
                                } else {
                                    Color32::from_rgb(248, 250, 252)
                                })
                                .stroke(Stroke::new(
                                    1.0,
                                    if dark {
                                        Color32::from_rgb(44, 52, 68)
                                    } else {
                                        Color32::from_rgb(226, 232, 240)
                                    },
                                ))
                                .corner_radius(CornerRadius::same(8))
                                .inner_margin(Margin::same(12))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.horizontal(|ui| {
                                        ui.vertical(|ui| {
                                            ui.label(
                                                RichText::new(format!(
                                                    "{}{}",
                                                    first.paper_title,
                                                    first
                                                        .paper_year
                                                        .map(|y| format!(" ({y})"))
                                                        .unwrap_or_default()
                                                ))
                                                .size(14.0)
                                                .strong(),
                                            );
                                            let compact_authors =
                                                lit_core::metadata::format_authors_compact_str(
                                                    &first.paper_authors,
                                                );
                                            let meta = [
                                                compact_authors.as_str(),
                                                first.paper_journal.as_str(),
                                            ]
                                            .into_iter()
                                            .filter(|s| !s.trim().is_empty())
                                            .collect::<Vec<_>>()
                                            .join(" · ");
                                            if !meta.is_empty() {
                                                ui.label(
                                                    RichText::new(meta).size(11.5).color(muted),
                                                );
                                            }
                                        });
                                        if first.paper_has_pdf {
                                            ui.with_layout(
                                                Layout::right_to_left(Align::Center),
                                                |ui| {
                                                    if ui.button("Open PDF").clicked() {
                                                        actions.push(
                                                            NotesHubAction::OpenPaperAtPage(
                                                                pid.clone(),
                                                                first.page.max(1),
                                                            ),
                                                        );
                                                    }
                                                },
                                            );
                                        }
                                    });
                                    ui.add_space(8.0);
                                    for &it in paper_items {
                                        self.render_hub_card(
                                            ui,
                                            dark,
                                            it,
                                            false,
                                            highlight_labels,
                                            &defaults,
                                            &mut actions,
                                        );
                                        ui.add_space(6.0);
                                    }
                                });
                            ui.add_space(10.0);
                        }
                    } else {
                        // Chronological list (most recently updated first)
                        let mut chrono_items = filtered.clone();
                        chrono_items.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
                        for it in chrono_items {
                            self.render_hub_card(
                                ui,
                                dark,
                                it,
                                true,
                                highlight_labels,
                                &defaults,
                                &mut actions,
                            );
                            ui.add_space(8.0);
                        }
                    }
                });
        });

        actions
    }

    #[allow(clippy::too_many_arguments)]
    fn render_hub_card(
        &mut self,
        ui: &mut Ui,
        dark: bool,
        item: &HighlightsHubItem,
        show_paper_header: bool,
        highlight_labels: &BTreeMap<String, String>,
        defaults: &BTreeMap<String, String>,
        actions: &mut Vec<NotesHubAction>,
    ) {
        let accent = accent_indigo(dark);
        let muted = muted_color(dark);

        let stripe_color = match item.item_type.as_str() {
            "notebook" => accent,
            "panel_note" => Color32::from_rgb(139, 92, 246),
            _ if !item.color.is_empty() => highlight_color32(&item.color),
            _ => accent,
        };

        let card_bg = if dark {
            Color32::from_rgb(30, 35, 47)
        } else {
            Color32::from_rgb(255, 255, 255)
        };
        let card_border = if dark {
            Color32::from_rgb(48, 56, 74)
        } else {
            Color32::from_rgb(226, 232, 240)
        };

        let card_resp = Frame::new()
            .fill(card_bg)
            .stroke(Stroke::new(1.0, card_border))
            .corner_radius(CornerRadius::same(7))
            .inner_margin(Margin {
                left: 14,
                right: 10,
                top: 8,
                bottom: 8,
            })
            .show(ui, |ui| {
                ui.set_width(ui.available_width());

                // Top row: badge + optional paper reference + jump/edit/delete actions
                ui.horizontal(|ui| {
                    let badge_text = match item.item_type.as_str() {
                        "highlight" => {
                            let ck = item.color.to_ascii_lowercase();
                            highlight_labels
                                .get(&ck)
                                .or_else(|| defaults.get(&ck))
                                .cloned()
                                .unwrap_or_else(|| "Highlight".to_string())
                        }
                        "note" => "Comment".to_string(),
                        "panel_note" => {
                            let fig = item.figure_id.as_deref().unwrap_or("Figure");
                            let panel = item
                                .panel_label
                                .as_deref()
                                .filter(|p| !p.is_empty() && !p.eq_ignore_ascii_case("full"))
                                .map(|p| format!(" · Panel {}", p.to_uppercase()))
                                .unwrap_or_default();
                            format!("{fig}{panel}")
                        }
                        _ => "Paper Notebook".to_string(),
                    };

                    paint_dot(ui, stripe_color, 4.5);
                    ui.label(RichText::new(badge_text).size(11.5).strong());

                    if show_paper_header {
                        ui.label(RichText::new("·").color(muted));
                        ui.add(
                            egui::Label::new(
                                RichText::new(format!(
                                    "{}{}",
                                    item.paper_title,
                                    item.paper_year
                                        .map(|y| format!(" ({y})"))
                                        .unwrap_or_default()
                                ))
                                .size(11.5)
                                .color(muted),
                            )
                            .truncate(),
                        );
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if item.kind == "annotation" {
                            if self.confirm_delete_id.as_deref() == Some(item.id.as_str()) {
                                if ui.small_button("No").clicked() {
                                    self.confirm_delete_id = None;
                                }
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new("Delete")
                                                .color(Color32::WHITE)
                                                .size(11.0),
                                        )
                                        .fill(danger_red(dark)),
                                    )
                                    .clicked()
                                {
                                    actions.push(NotesHubAction::DeleteAnnotation(item.id.clone()));
                                    self.confirm_delete_id = None;
                                    if self.editing_id.as_deref() == Some(item.id.as_str()) {
                                        self.editing_id = None;
                                    }
                                }
                            } else if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("Delete").size(11.0).color(danger_red(dark)),
                                    )
                                    .frame(false),
                                )
                                .clicked()
                            {
                                self.confirm_delete_id = Some(item.id.clone());
                            }

                            let is_editing = self.editing_id.as_deref() == Some(item.id.as_str());
                            if ui
                                .small_button(if is_editing { "Cancel" } else { "Edit" })
                                .clicked()
                            {
                                if is_editing {
                                    self.editing_id = None;
                                } else {
                                    self.editing_id = Some(item.id.clone());
                                    self.editing_comment = item.comment.clone();
                                    self.editing_color = if item.color.is_empty() {
                                        "yellow".to_string()
                                    } else {
                                        item.color.clone()
                                    };
                                }
                            }
                        }

                        if item.paper_has_pdf {
                            let (jump_icon, jump_lbl) = if item.item_type == "notebook" {
                                (Icon::FileText, "Open PDF".to_string())
                            } else {
                                (Icon::ArrowRight, format!("p. {}", item.page.max(1)))
                            };
                            if icons::icon_button_styled(
                                ui,
                                jump_icon,
                                &jump_lbl,
                                22.0,
                                11.5,
                                Color32::TRANSPARENT,
                                accent,
                                Stroke::new(1.0, accent.gamma_multiply(0.45)),
                                true,
                            )
                            .on_hover_text("Jump directly to this location in Reader")
                            .clicked()
                            {
                                actions.push(NotesHubAction::OpenPaperAtPage(
                                    item.paper_id.clone(),
                                    item.page.max(1),
                                ));
                            }
                        }
                    });
                });

                // Quoted passage
                if !item.selected_text.trim().is_empty() {
                    ui.add_space(5.0);
                    Frame::new()
                        .fill(stripe_color.gamma_multiply(if dark { 0.14 } else { 0.22 }))
                        .corner_radius(CornerRadius::same(5))
                        .inner_margin(Margin::symmetric(9, 6))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(
                                RichText::new(format!("\"{}\"", item.selected_text.trim()))
                                    .size(12.5)
                                    .italics(),
                            );
                        });
                }

                // Inline edit form or rendered comment/notebook text
                if self.editing_id.as_deref() == Some(item.id.as_str()) {
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Color:").size(11.5).color(muted));
                        for cid in HIGHLIGHT_COLORS {
                            let sel = self.editing_color.eq_ignore_ascii_case(cid);
                            if color_swatch_dot(ui, highlight_color32(cid), sel, 14.0).clicked() {
                                self.editing_color = cid.to_string();
                            }
                        }
                    });
                    ui.add_space(4.0);
                    ui.add(
                        TextEdit::multiline(&mut self.editing_comment)
                            .hint_text("Add or edit note comment...")
                            .desired_rows(3)
                            .desired_width(f32::INFINITY),
                    );
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("Save Changes").color(Color32::WHITE),
                                )
                                .fill(accent),
                            )
                            .clicked()
                        {
                            actions.push(NotesHubAction::UpdateAnnotation(
                                item.id.clone(),
                                AnnotationUpdate {
                                    color: Some(self.editing_color.clone()),
                                    comment: Some(self.editing_comment.clone()),
                                    rects: None,
                                },
                            ));
                            self.editing_id = None;
                        }
                        if ui.button("Cancel").clicked() {
                            self.editing_id = None;
                        }
                    });
                } else if !item.comment.trim().is_empty() {
                    ui.add_space(5.0);
                    ui.label(RichText::new(item.comment.trim()).size(12.5));
                }
            })
            .response;

        // Paint vertical left accent stripe inside the card
        let rect = card_resp.rect;
        let stripe_rect = egui::Rect::from_min_max(
            egui::pos2(rect.left() + 1.0, rect.top() + 3.0),
            egui::pos2(rect.left() + 5.0, rect.bottom() - 3.0),
        );
        ui.painter()
            .rect_filled(stripe_rect, CornerRadius::same(2), stripe_color);
    }
}

/* ==================== LOCAL VISUAL HELPERS ==================== */

fn accent_indigo(dark: bool) -> Color32 {
    if dark {
        Color32::from_rgb(129, 140, 248)
    } else {
        Color32::from_rgb(79, 70, 229)
    }
}

fn danger_red(dark: bool) -> Color32 {
    if dark {
        Color32::from_rgb(248, 113, 113)
    } else {
        Color32::from_rgb(220, 38, 38)
    }
}

fn muted_color(dark: bool) -> Color32 {
    if dark {
        Color32::from_rgb(148, 163, 184)
    } else {
        Color32::from_rgb(100, 116, 139)
    }
}

fn active_nav_bg(dark: bool) -> Color32 {
    if dark {
        Color32::from_rgb(40, 48, 72)
    } else {
        Color32::from_rgb(238, 242, 255)
    }
}

fn highlight_color32(color: &str) -> Color32 {
    let [r, g, b] = highlight_rgb_f32(color);
    Color32::from_rgb(
        (r * 255.0).round() as u8,
        (g * 255.0).round() as u8,
        (b * 255.0).round() as u8,
    )
}

fn paint_dot(ui: &mut Ui, color: Color32, radius: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(radius * 2.0 + 2.0), Sense::hover());
    ui.painter().circle_filled(rect.center(), radius, color);
}

fn color_swatch_dot(ui: &mut Ui, color: Color32, selected: bool, diameter: f32) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(diameter + 5.0), Sense::click());
    let center = rect.center();
    ui.painter().circle_filled(center, diameter * 0.5, color);
    if selected {
        ui.painter().circle_stroke(
            center,
            diameter * 0.5 + 1.8,
            Stroke::new(2.0, ui.visuals().text_color()),
        );
    }
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_hub_items() -> Vec<HighlightsHubItem> {
        vec![
            HighlightsHubItem {
                kind: "annotation".to_string(),
                id: "a1".to_string(),
                paper_id: "p1".to_string(),
                paper_title: "Neural Crest Fate Map".to_string(),
                paper_authors: "Smith, J.".to_string(),
                paper_year: Some(2024),
                paper_journal: "Cell".to_string(),
                paper_has_pdf: true,
                paper_tags: vec!["lineage".to_string()],
                paper_collection_ids: vec!["col1".to_string()],
                item_type: "highlight".to_string(),
                page: 3,
                color: "yellow".to_string(),
                selected_text: "Single-cell barcoding revealed multipotent progenitors.".to_string(),
                comment: "Key mechanistic insight".to_string(),
                figure_id: None,
                panel_label: None,
                updated_at: "2025-05-01T12:00:00Z".to_string(),
            },
            HighlightsHubItem {
                kind: "notebook".to_string(),
                id: "nb1".to_string(),
                paper_id: "p1".to_string(),
                paper_title: "Neural Crest Fate Map".to_string(),
                paper_authors: "Smith, J.".to_string(),
                paper_year: Some(2024),
                paper_journal: "Cell".to_string(),
                paper_has_pdf: true,
                paper_tags: vec!["lineage".to_string()],
                paper_collection_ids: vec!["col1".to_string()],
                item_type: "notebook".to_string(),
                page: 1,
                color: String::new(),
                selected_text: String::new(),
                comment: "Overall summary of clonal tracking experiments.".to_string(),
                figure_id: None,
                panel_label: None,
                updated_at: "2025-05-02T12:00:00Z".to_string(),
            },
        ]
    }

    #[test]
    fn filters_by_query_color_type_and_collection() {
        let items = sample_hub_items();
        let mut hub = NotesHubState::new();
        assert_eq!(hub.filter_items(&items).len(), 2);

        hub.color_filter = Some("yellow".to_string());
        assert_eq!(hub.filter_items(&items).len(), 1);

        hub.color_filter = None;
        hub.item_type_filter = NotesHubItemType::Notebooks;
        assert_eq!(hub.filter_items(&items).len(), 1);
        assert_eq!(hub.filter_items(&items)[0].id, "nb1");

        hub.item_type_filter = NotesHubItemType::All;
        hub.query = "barcoding".to_string();
        assert_eq!(hub.filter_items(&items).len(), 1);
        assert_eq!(hub.filter_items(&items)[0].id, "a1");
    }

    #[test]
    fn markdown_digest_formats_grouped_output() {
        let items = sample_hub_items();
        let refs: Vec<&HighlightsHubItem> = items.iter().collect();
        let labels = default_highlight_labels();
        let md = NotesHubState::render_markdown_digest(&refs, &labels);
        assert!(md.contains("# IterLit Highlights & Notes Digest"));
        assert!(md.contains("## Neural Crest Fate Map (2024)"));
        assert!(md.contains("**Key Finding** (p. 3)"));
        assert!(md.contains("> Single-cell barcoding revealed multipotent progenitors."));
        assert!(md.contains("**Paper Notebook**"));
    }

    #[test]
    fn color_counts_include_all_six_colors() {
        let items = sample_hub_items();
        let counts = NotesHubState::compute_color_counts(&items);
        assert_eq!(counts.get("yellow"), Some(&1));
        assert_eq!(counts.get("green"), Some(&0));
        assert_eq!(counts.len(), 6);
    }
}
