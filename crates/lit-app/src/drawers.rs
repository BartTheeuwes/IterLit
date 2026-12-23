//! Collapsible right-hand Reader Metadata Drawer & Notes/Annotations Drawer.
//!
//! Ported with full parity from `ReaderMetadataDrawer.tsx` and `NotesDrawer.tsx`.

use std::collections::{BTreeMap, HashMap};

use egui::{
    Align, Color32, ComboBox, CornerRadius, CursorIcon, FontId, Frame, Grid, Key, Layout, Margin,
    Panel, Pos2, Rect, RichText, ScrollArea, Sense, Stroke, StrokeKind, TextEdit, Ui, Vec2, pos2,
    vec2,
};
use lit_core::models::{
    AnnotationCreate, AnnotationItem, AnnotationUpdate, CollectionItem, FigureData, MetadataUpdate,
    PanelData, PaperAnalysis, PaperSummary,
};

use crate::icons::{self, Icon};
use crate::inspector_panel::CropFetcher;
use crate::reader_view::ReaderAction;
use crate::theme::{highlight_color32, palette, pill_badge};

pub const HIGHLIGHT_COLOR_IDS: [&str; 6] = ["yellow", "green", "blue", "pink", "orange", "purple"];

/// Compact pill badge with a leading crisp vector icon (replaces Unicode ✓ / ⚠ inside pills).
fn icon_pill_badge(ui: &mut Ui, icon: Icon, text: &str, fg: Color32, bg: Color32) {
    let border_col = Color32::from_rgba_unmultiplied(fg.r(), fg.g(), fg.b(), 64);
    Frame::NONE
        .fill(bg)
        .stroke(Stroke::new(1.0, border_col))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::symmetric(8, 2))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                icons::draw_icon(ui, icon, 11.5, fg);
                ui.label(RichText::new(text).color(fg).size(11.0).strong());
            });
        });
}

/// Centered full-width button with leading vector icon.
fn drawer_full_width_button(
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
        let draw_fill = if resp.hovered() && ui.is_enabled() {
            ui.visuals().widgets.hovered.bg_fill
        } else {
            fill
        };
        ui.painter()
            .rect(rect, CornerRadius::same(6), draw_fill, stroke, StrokeKind::Inside);
        let icon_size = 13.0;
        let gap = 6.0;
        let galley = ui
            .painter()
            .layout_no_wrap(label.to_string(), FontId::proportional(12.0), fg);
        let total_w = icon_size + gap + galley.size().x;
        let start_x = rect.center().x - total_w * 0.5;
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

/// Build a direct online URL for a paper summary (DOI -> URL -> PMID -> arXiv -> Google Scholar).
pub fn online_paper_url(paper: &PaperSummary) -> String {
    if let Some(doi) = paper.doi.as_deref() {
        let d = doi.trim();
        if !d.is_empty() {
            let clean = d
                .trim_start_matches("https://doi.org/")
                .trim_start_matches("http://doi.org/")
                .trim_start_matches("https://dx.doi.org/")
                .trim_start_matches("http://dx.doi.org/");
            return format!("https://doi.org/{clean}");
        }
    }
    let url = paper.url.trim();
    if url.starts_with("http://") || url.starts_with("https://") {
        return url.to_string();
    }
    if let Some(pmid) = paper.pmid.as_deref() {
        let p = pmid.trim();
        if !p.is_empty() {
            return format!("https://pubmed.ncbi.nlm.nih.gov/{p}/");
        }
    }
    if let Some(arxiv) = paper.arxiv_id.as_deref() {
        let a = arxiv.trim().trim_start_matches("arXiv:").trim_start_matches("arxiv:");
        if !a.is_empty() {
            return format!("https://arxiv.org/abs/{a}");
        }
    }
    let query: String = if !paper.title.trim().is_empty() {
        paper.title.trim().to_string()
    } else {
        paper.filename.trim().to_string()
    };
    let encoded: String = query
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.') {
                (b as char).to_string()
            } else if b == b' ' {
                "+".to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect();
    format!("https://scholar.google.com/scholar?q={encoded}")
}

/// Generate a clean BibTeX entry for a paper so the user can copy it with one click.
pub fn format_bibtex(paper: &PaperSummary) -> String {
    let first_author = paper
        .authors_list
        .first()
        .map(|s| s.as_str())
        .or_else(|| paper.authors.split([',', ';']).next())
        .unwrap_or("Unknown")
        .split_whitespace()
        .last()
        .unwrap_or("paper")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_lowercase();
    let yr = paper
        .year
        .map(|y| y.to_string())
        .unwrap_or_else(|| "nd".to_string());
    let key = format!(
        "{}{}",
        if first_author.is_empty() {
            "paper".to_string()
        } else {
            first_author
        },
        yr
    );

    let authors = if !paper.authors_list.is_empty() {
        paper.authors_list.join(" and ")
    } else {
        paper.authors.clone()
    };

    let mut lines = vec![format!("@article{{{key},")];
    lines.push(format!("  title = {{{}}},", paper.title.trim()));
    if !authors.trim().is_empty() {
        lines.push(format!("  author = {{{}}},", authors.trim()));
    }
    if !paper.journal.trim().is_empty() {
        lines.push(format!("  journal = {{{}}},", paper.journal.trim()));
    }
    if let Some(y) = paper.year {
        lines.push(format!("  year = {{{y}}},"));
    }
    if !paper.volume.trim().is_empty() {
        lines.push(format!("  volume = {{{}}},", paper.volume.trim()));
    }
    if !paper.issue.trim().is_empty() {
        lines.push(format!("  number = {{{}}},", paper.issue.trim()));
    }
    if !paper.pages.trim().is_empty() {
        lines.push(format!("  pages = {{{}}},", paper.pages.trim()));
    }
    if let Some(doi) = paper.doi.as_deref() {
        if !doi.trim().is_empty() {
            lines.push(format!("  doi = {{{}}},", doi.trim()));
        }
    }
    if !paper.url.trim().is_empty() {
        lines.push(format!("  url = {{{}}},", paper.url.trim()));
    }
    lines.push("}".to_string());
    lines.join("\n")
}

/// Persistent draft state for the right-hand Metadata Drawer.
#[derive(Debug, Clone, Default)]
pub struct MetadataDrawerState {
    pub synced_paper_id: String,
    pub synced_fingerprint: String,
    pub title: String,
    pub authors_text: String,
    pub journal: String,
    pub year: String,
    pub volume: String,
    pub issue: String,
    pub pages: String,
    pub doi: String,
    pub pmid: String,
    pub arxiv_id: String,
    pub url: String,
    pub abstract_text: String,
    pub dirty: bool,
    pub tag_input: String,
    pub selected_supp_to_link: Option<String>,
    pub copied_bib_until: Option<f64>,
}

impl MetadataDrawerState {
    fn sync_from_paper(&mut self, paper: &PaperSummary) {
        let fp = format!(
            "{}|{}|{}|{}|{}|{:?}|{}|{}|{}|{:?}|{:?}|{:?}|{}|{}",
            paper.paper_id,
            paper.title,
            paper.authors,
            paper.authors_list.join(";"),
            paper.journal,
            paper.year,
            paper.volume,
            paper.issue,
            paper.pages,
            paper.doi,
            paper.pmid,
            paper.arxiv_id,
            paper.url,
            paper.abstract_text
        );
        let paper_switched = self.synced_paper_id != paper.paper_id;
        if paper_switched || (!self.dirty && self.synced_fingerprint != fp) {
            self.synced_paper_id = paper.paper_id.clone();
            self.synced_fingerprint = fp;
            self.title = paper.title.clone();
            self.authors_text = if !paper.authors_list.is_empty() {
                paper.authors_list.join("; ")
            } else {
                paper.authors.clone()
            };
            self.journal = paper.journal.clone();
            self.year = paper.year.map(|y| y.to_string()).unwrap_or_default();
            self.volume = paper.volume.clone();
            self.issue = paper.issue.clone();
            self.pages = paper.pages.clone();
            self.doi = paper.doi.clone().unwrap_or_default();
            self.pmid = paper.pmid.clone().unwrap_or_default();
            self.arxiv_id = paper.arxiv_id.clone().unwrap_or_default();
            self.url = paper.url.clone();
            self.abstract_text = paper.abstract_text.clone();
            self.dirty = false;
            if paper_switched {
                self.tag_input.clear();
                self.selected_supp_to_link = None;
            }
        }
    }

    fn build_update(&self, fallback_filename: &str) -> MetadataUpdate {
        let authors_list: Vec<String> = self
            .authors_text
            .split([';', '\n'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        let authors_joined = authors_list.join(", ");
        let parsed_year = self.year.trim().parse::<i32>().ok();
        let clean_opt = |s: &str| {
            let t = s.trim();
            if t.is_empty() {
                None
            } else {
                Some(t.to_string())
            }
        };
        let title_trimmed = self.title.trim();
        MetadataUpdate {
            title: Some(if title_trimmed.is_empty() {
                fallback_filename.to_string()
            } else {
                title_trimmed.to_string()
            }),
            authors: Some(authors_joined),
            authors_list: Some(authors_list),
            journal: Some(self.journal.trim().to_string()),
            year: parsed_year,
            volume: Some(self.volume.trim().to_string()),
            issue: Some(self.issue.trim().to_string()),
            pages: Some(self.pages.trim().to_string()),
            doi: clean_opt(&self.doi),
            pmid: clean_opt(&self.pmid),
            pmcid: None,
            arxiv_id: clean_opt(&self.arxiv_id),
            abstract_text: Some(self.abstract_text.trim().to_string()),
            publisher: None,
            url: Some(self.url.trim().to_string()),
            citation_count: None,
            metadata_status: Some("manual".to_string()),
            metadata_source: Some("manual".to_string()),
        }
    }
}

/// Show the collapsible right-hand Metadata Drawer.
/// Returns `true` if the user requested closing the drawer.
#[allow(clippy::too_many_arguments)]
pub fn show_metadata_drawer(
    ui: &mut Ui,
    paper: &PaperSummary,
    collections: &[CollectionItem],
    all_papers: &[PaperSummary],
    state: &mut MetadataDrawerState,
    actions: &mut Vec<ReaderAction>,
) -> bool {
    state.sync_from_paper(paper);

    let mut close_requested = false;
    let dark = ui.visuals().dark_mode;
    let pal = palette(dark);
    let now = ui.ctx().input(|i| i.time);

    let frame = Frame::NONE
        .fill(pal.bg_surface)
        .inner_margin(Margin::symmetric(12, 10));

    Panel::right("reader_metadata_drawer")
        .resizable(true)
        .default_size(360.0)
        .size_range(300.0..=480.0)
        .frame(frame)
        .show(ui, |ui| {
            // ---------- HEADER ----------
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 5.0;
                ui.label(
                    RichText::new("Metadata")
                        .strong()
                        .size(14.0)
                        .color(pal.text_primary),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    if icons::close_x_button(ui, 24.0, "Close Metadata drawer").clicked() {
                        close_requested = true;
                    }
                    let copied = state.copied_bib_until.is_some_and(|t| now < t);
                    if icons::icon_button_styled(
                        ui,
                        if copied { Icon::Check } else { Icon::Copy },
                        if copied { "Copied" } else { "BibTeX" },
                        24.0,
                        11.5,
                        if copied {
                            Color32::from_rgba_unmultiplied(
                                pal.panel.r(),
                                pal.panel.g(),
                                pal.panel.b(),
                                if dark { 42 } else { 26 },
                            )
                        } else {
                            pal.bg_subtle
                        },
                        if copied {
                            pal.panel
                        } else {
                            pal.text_secondary
                        },
                        Stroke::new(1.0, if copied { pal.panel } else { pal.border }),
                        false,
                    )
                    .on_hover_text("Copy BibTeX citation to clipboard")
                    .clicked()
                    {
                        actions.push(ReaderAction::CopyText(format_bibtex(paper)));
                        state.copied_bib_until = Some(now + 1.8);
                    }
                    if icons::icon_button_styled(
                        ui,
                        Icon::ExternalLink,
                        "Online",
                        24.0,
                        11.5,
                        pal.bg_subtle,
                        pal.text_secondary,
                        Stroke::new(1.0, pal.border),
                        false,
                    )
                    .on_hover_text("Open article online (DOI / PMID / arXiv / Scholar)")
                    .clicked()
                    {
                        actions.push(ReaderAction::OpenUrl(online_paper_url(paper)));
                    }
                });
            });

            ui.separator();

            ScrollArea::vertical()
                .id_salt(("metadata_drawer_scroll", &paper.paper_id))
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    // Retraction Alert
                    if paper.is_retracted {
                        Frame::new()
                            .fill(Color32::from_rgba_unmultiplied(220, 38, 38, if dark { 42 } else { 26 }))
                            .stroke(Stroke::new(1.0, pal.danger))
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::same(8))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 5.0;
                                    icons::draw_icon(ui, Icon::AlertTriangle, 13.5, pal.danger);
                                    ui.label(
                                        RichText::new("Retracted Publication")
                                            .strong()
                                            .size(12.0)
                                            .color(pal.danger),
                                    );
                                });
                                let note = if paper.retraction_note.trim().is_empty() {
                                    "Flagged as retracted in OpenAlex/CrossRef. Verify before citing."
                                } else {
                                    paper.retraction_note.as_str()
                                };
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(note).size(11.5).color(pal.text_primary),
                                    )
                                    .wrap(),
                                );
                            });
                        ui.add_space(6.0);
                    }

                    // Published Version Alert (for preprints)
                    if !paper.is_retracted && !paper.published_doi.trim().is_empty() {
                        Frame::new()
                            .fill(pal.accent_soft(dark))
                            .stroke(Stroke::new(1.0, pal.accent))
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::same(8))
                            .show(ui, |ui| {
                                ui.allocate_ui_with_layout(
                                    vec2(ui.available_width(), 20.0),
                                    Layout::right_to_left(Align::Center),
                                    |ui| {
                                        if icons::close_x_button(
                                            ui,
                                            20.0,
                                            "Dismiss published version suggestion permanently",
                                        )
                                        .clicked()
                                        {
                                            actions.push(ReaderAction::DismissPublishedAlert(
                                                paper.paper_id.clone(),
                                            ));
                                        }
                                        let rem_w = ui.available_width().max(60.0);
                                        ui.allocate_ui_with_layout(
                                            vec2(rem_w, 20.0),
                                            Layout::left_to_right(Align::Center),
                                            |ui| {
                                                ui.spacing_mut().item_spacing.x = 5.0;
                                                icons::draw_icon(
                                                    ui,
                                                    Icon::Sparkles,
                                                    13.0,
                                                    pal.accent,
                                                );
                                                ui.add(
                                                    egui::Label::new(
                                                        RichText::new(
                                                            "Published version available",
                                                        )
                                                        .strong()
                                                        .size(12.0)
                                                        .color(pal.accent),
                                                    )
                                                    .truncate(),
                                                );
                                            },
                                        );
                                    },
                                );
                                let yr_str = paper
                                    .published_year
                                    .map(|y| format!(" ({y})"))
                                    .unwrap_or_default();
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(format!(
                                            "{}{} · {}",
                                            paper.published_journal, yr_str, paper.published_doi
                                        ))
                                        .size(11.5)
                                        .color(pal.text_secondary),
                                    )
                                    .wrap(),
                                );
                                ui.add_space(4.0);
                                ui.horizontal_wrapped(|ui| {
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new("Upgrade Metadata")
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
                                        24.0,
                                        11.5,
                                        pal.bg_surface,
                                        pal.text_primary,
                                        Stroke::new(1.0, pal.border_strong),
                                        false,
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
                        ui.add_space(6.0);
                    }

                    // Verification Status Card
                    Frame::new()
                        .fill(pal.bg_subtle)
                        .stroke(Stroke::new(1.0, pal.border))
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin::same(8))
                        .show(ui, |ui| {
                            ui.allocate_ui_with_layout(
                                vec2(ui.available_width(), 24.0),
                                Layout::right_to_left(Align::Center),
                                |ui| {
                                    if icons::icon_button_styled(
                                        ui,
                                        Icon::Globe,
                                        "Verify Online",
                                        24.0,
                                        12.0,
                                        pal.bg_surface,
                                        pal.text_primary,
                                        Stroke::new(1.0, pal.border_strong),
                                        false,
                                    )
                                    .on_hover_text(
                                        "Look up exact DOI/title on CrossRef, OpenAlex & PubMed",
                                    )
                                    .clicked()
                                    {
                                        actions.push(ReaderAction::VerifyMetadata(
                                            paper.paper_id.clone(),
                                        ));
                                    }

                                    let rem_w = ui.available_width().max(60.0);
                                    ui.allocate_ui_with_layout(
                                        vec2(rem_w, 24.0),
                                        Layout::left_to_right(Align::Center),
                                        |ui| match paper.metadata_status.as_str() {
                                            "verified" => {
                                                let src = if paper.metadata_source.is_empty() {
                                                    "online"
                                                } else {
                                                    &paper.metadata_source
                                                };
                                                icon_pill_badge(
                                                    ui,
                                                    Icon::Check,
                                                    &format!("Verified ({src})"),
                                                    pal.panel,
                                                    Color32::from_rgba_unmultiplied(
                                                        pal.panel.r(),
                                                        pal.panel.g(),
                                                        pal.panel.b(),
                                                        if dark { 38 } else { 28 },
                                                    ),
                                                );
                                            }
                                            "manual" => {
                                                pill_badge(
                                                    ui,
                                                    "Manually edited",
                                                    pal.accent,
                                                    pal.accent_soft(dark),
                                                );
                                            }
                                            "needs_review" => {
                                                icon_pill_badge(
                                                    ui,
                                                    Icon::AlertTriangle,
                                                    "Needs review",
                                                    pal.warning,
                                                    Color32::from_rgba_unmultiplied(
                                                        pal.warning.r(),
                                                        pal.warning.g(),
                                                        pal.warning.b(),
                                                        30,
                                                    ),
                                                );
                                            }
                                            _ => {
                                                pill_badge(
                                                    ui,
                                                    "Extracted from PDF",
                                                    pal.text_secondary,
                                                    pal.bg_surface,
                                                );
                                            }
                                        },
                                    );
                                },
                            );

                            if paper.citation_count.is_some()
                                || paper.pmid.is_some()
                                || paper.pmcid.is_some()
                            {
                                ui.add_space(4.0);
                                let mut parts = Vec::new();
                                if let Some(c) = paper.citation_count {
                                    parts.push(format!("Cited by {c}"));
                                }
                                if let Some(pm) = paper.pmid.as_deref() {
                                    if !pm.is_empty() {
                                        parts.push(format!("PMID {pm}"));
                                    }
                                }
                                if let Some(pmc) = paper.pmcid.as_deref() {
                                    if !pmc.is_empty() {
                                        parts.push(pmc.to_string());
                                    }
                                }
                                if !parts.is_empty() {
                                    ui.label(
                                        RichText::new(parts.join(" · "))
                                            .size(11.5)
                                            .color(pal.text_muted),
                                    );
                                }
                            }
                        });

                    ui.add_space(8.0);

                    // Editable Bibliographic Fields
                    let lbl = |ui: &mut Ui, text: &str| {
                        ui.label(
                            RichText::new(text)
                                .size(11.0)
                                .strong()
                                .color(pal.text_muted),
                        );
                    };

                    lbl(ui, "Title");
                    if ui
                        .add(
                            TextEdit::multiline(&mut state.title)
                                .desired_rows(3)
                                .desired_width(f32::INFINITY),
                        )
                        .changed()
                    {
                        state.dirty = true;
                    }
                    ui.add_space(5.0);

                    lbl(ui, "Authors (separate with ; )");
                    let author_rows = (state.authors_text.chars().count() / 34 + 1).clamp(2, 6);
                    if ui
                        .add(
                            TextEdit::multiline(&mut state.authors_text)
                                .desired_rows(author_rows)
                                .desired_width(f32::INFINITY),
                        )
                        .changed()
                    {
                        state.dirty = true;
                    }
                    ui.add_space(5.0);

                    lbl(ui, "Journal");
                    if ui
                        .add(TextEdit::singleline(&mut state.journal).desired_width(f32::INFINITY))
                        .changed()
                    {
                        state.dirty = true;
                    }
                    ui.add_space(5.0);

                    let grid_w = ui.available_width();
                    let col_gap = 6.0;
                    let col_w = ((grid_w - col_gap * 3.0) / 4.0).max(48.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = col_gap;
                        for (title, buf) in [
                            ("Year", &mut state.year),
                            ("Vol", &mut state.volume),
                            ("Issue", &mut state.issue),
                            ("Pages", &mut state.pages),
                        ] {
                            ui.allocate_ui_with_layout(
                                vec2(col_w, 40.0),
                                Layout::top_down(Align::Min),
                                |ui| {
                                    lbl(ui, title);
                                    if ui
                                        .add(TextEdit::singleline(buf).desired_width(col_w))
                                        .changed()
                                    {
                                        state.dirty = true;
                                    }
                                },
                            );
                        }
                    });
                    ui.add_space(5.0);

                    ui.horizontal(|ui| {
                        lbl(ui, "DOI");
                        if !state.doi.trim().is_empty() {
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if icons::icon_button_styled(
                                    ui,
                                    Icon::ExternalLink,
                                    "Open",
                                    20.0,
                                    11.0,
                                    pal.bg_subtle,
                                    pal.text_secondary,
                                    Stroke::new(1.0, pal.border),
                                    false,
                                )
                                .clicked()
                                {
                                    let clean = state
                                        .doi
                                        .trim()
                                        .trim_start_matches("https://doi.org/");
                                    actions.push(ReaderAction::OpenUrl(format!(
                                        "https://doi.org/{clean}"
                                    )));
                                }
                            });
                        }
                    });
                    if ui
                        .add(TextEdit::singleline(&mut state.doi).desired_width(f32::INFINITY))
                        .changed()
                    {
                        state.dirty = true;
                    }
                    ui.add_space(5.0);

                    let ids_w = ui.available_width();
                    let id_gap = 8.0;
                    let half_w = ((ids_w - id_gap) / 2.0).max(80.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = id_gap;
                        for (title, buf) in [
                            ("PMID", &mut state.pmid),
                            ("arXiv ID", &mut state.arxiv_id),
                        ] {
                            ui.allocate_ui_with_layout(
                                vec2(half_w, 40.0),
                                Layout::top_down(Align::Min),
                                |ui| {
                                    lbl(ui, title);
                                    if ui
                                        .add(TextEdit::singleline(buf).desired_width(half_w))
                                        .changed()
                                    {
                                        state.dirty = true;
                                    }
                                },
                            );
                        }
                    });
                    ui.add_space(5.0);

                    lbl(ui, "URL");
                    if ui
                        .add(
                            TextEdit::singleline(&mut state.url)
                                .desired_width(f32::INFINITY)
                                .hint_text("https://..."),
                        )
                        .changed()
                    {
                        state.dirty = true;
                    }
                    ui.add_space(5.0);

                    lbl(ui, "Abstract");
                    if ui
                        .add(
                            TextEdit::multiline(&mut state.abstract_text)
                                .desired_rows(4)
                                .desired_width(f32::INFINITY)
                                .hint_text("Verify online to fetch abstract, or enter manually..."),
                        )
                        .changed()
                    {
                        state.dirty = true;
                    }

                    if state.dirty {
                        ui.add_space(8.0);
                        let save_btn = egui::Button::new(
                            RichText::new("Save Metadata Changes")
                                .strong()
                                .color(Color32::WHITE),
                        )
                        .fill(pal.accent)
                        .min_size(Vec2::new(ui.available_width(), 30.0));
                        if ui.add(save_btn).clicked() {
                            actions.push(ReaderAction::UpdateMetadata {
                                paper_id: paper.paper_id.clone(),
                                fields: state.build_update(&paper.filename),
                            });
                            state.dirty = false;
                        }
                    }

                    ui.add_space(10.0);
                    ui.separator();

                    // ---------- TAGS CHIPS EDITOR ----------
                    lbl(ui, "Tags");
                    ui.add_space(3.0);
                    if !paper.tags.is_empty() {
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = Vec2::new(5.0, 5.0);
                            for tag in &paper.tags {
                                Frame::new()
                                    .fill(pal.accent_soft(dark))
                                    .stroke(Stroke::new(1.0, pal.accent))
                                    .corner_radius(CornerRadius::same(12))
                                    .inner_margin(Margin::symmetric(8, 2))
                                    .show(ui, |ui| {
                                        ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing.x = 4.0;
                                            ui.label(
                                                RichText::new(tag)
                                                    .size(11.5)
                                                    .color(pal.accent),
                                            );
                                            if icons::icon_only_colored(
                                                ui,
                                                Icon::Close,
                                                vec2(16.0, 16.0),
                                                pal.accent,
                                                Color32::TRANSPARENT,
                                                Stroke::NONE,
                                                "Remove tag",
                                            )
                                            .clicked()
                                            {
                                                let next: Vec<String> = paper
                                                    .tags
                                                    .iter()
                                                    .filter(|t| *t != tag)
                                                    .cloned()
                                                    .collect();
                                                actions.push(ReaderAction::SetTags(
                                                    paper.paper_id.clone(),
                                                    next,
                                                ));
                                            }
                                        });
                                    });
                            }
                        });
                        ui.add_space(4.0);
                    }
                    ui.horizontal(|ui| {
                        let te = ui.add(
                            TextEdit::singleline(&mut state.tag_input)
                                .desired_width((ui.available_width() - 36.0).max(80.0))
                                .hint_text("Add tag..."),
                        );
                        let enter = te.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                        let add_click = icons::icon_only_colored(
                            ui,
                            Icon::Plus,
                            vec2(26.0, 22.0),
                            Color32::WHITE,
                            pal.accent,
                            Stroke::NONE,
                            "Add tag",
                        )
                        .clicked();
                        if (enter || add_click) && !state.tag_input.trim().is_empty() {
                            let new_tag = state.tag_input.trim().to_string();
                            state.tag_input.clear();
                            let mut next = paper.tags.clone();
                            if !next.iter().any(|t| t.eq_ignore_ascii_case(&new_tag)) {
                                next.push(new_tag);
                                actions.push(ReaderAction::SetTags(paper.paper_id.clone(), next));
                            }
                        }
                    });

                    // ---------- COLLECTIONS CHECKBOXES ----------
                    if !collections.is_empty() {
                        ui.add_space(10.0);
                        ui.separator();
                        lbl(ui, "Collections");
                        ui.add_space(3.0);
                        for col in collections {
                            let mut checked = paper.collection_ids.iter().any(|id| id == &col.id);
                            let row_w = ui.available_width().max(80.0);
                            ui.allocate_ui_with_layout(
                                vec2(row_w, 22.0),
                                Layout::left_to_right(Align::Center),
                                |ui| {
                                    ui.spacing_mut().item_spacing.x = 6.0;
                                    let cb_changed = ui.checkbox(&mut checked, "").changed();
                                    let lbl_resp = ui
                                        .add(
                                            egui::Label::new(
                                                RichText::new(&col.name)
                                                    .size(12.0)
                                                    .color(pal.text_primary),
                                            )
                                            .truncate()
                                            .sense(Sense::click()),
                                        )
                                        .on_hover_text(&col.name);
                                    let toggled = if cb_changed {
                                        true
                                    } else if lbl_resp.clicked() {
                                        checked = !checked;
                                        true
                                    } else {
                                        false
                                    };
                                    if toggled {
                                        let mut next = paper.collection_ids.clone();
                                        if checked {
                                            if !next.contains(&col.id) {
                                                next.push(col.id.clone());
                                            }
                                        } else {
                                            next.retain(|id| id != &col.id);
                                        }
                                        actions.push(ReaderAction::SetCollections(
                                            paper.paper_id.clone(),
                                            next,
                                        ));
                                    }
                                },
                            );
                        }
                    }

                    // ---------- LINKED SUPPLEMENTS MANAGER ----------
                    ui.add_space(10.0);
                    ui.separator();
                    lbl(ui, "Linked Supplements");
                    ui.add_space(3.0);

                    let papers_by_id: HashMap<&str, &PaperSummary> =
                        all_papers.iter().map(|p| (p.paper_id.as_str(), p)).collect();

                    if paper.supplement_ids.is_empty() {
                        ui.label(
                            RichText::new("No supplementary PDFs linked yet.")
                                .size(11.5)
                                .color(pal.text_muted),
                        );
                    } else {
                        for sid in &paper.supplement_ids {
                            let sp = papers_by_id.get(sid.as_str()).copied();
                            let name = sp
                                .map(|p| {
                                    if !p.title.trim().is_empty() {
                                        p.title.as_str()
                                    } else {
                                        p.filename.as_str()
                                    }
                                })
                                .unwrap_or(sid.as_str());
                            Frame::new()
                                .fill(pal.bg_subtle)
                                .stroke(Stroke::new(1.0, pal.border))
                                .corner_radius(CornerRadius::same(6))
                                .inner_margin(Margin::symmetric(8, 5))
                                .show(ui, |ui| {
                                    let row_w = ui.available_width().max(80.0);
                                    ui.allocate_ui_with_layout(
                                        vec2(row_w, 22.0),
                                        Layout::right_to_left(Align::Center),
                                        |ui| {
                                            ui.spacing_mut().item_spacing.x = 4.0;
                                            if ui
                                                .small_button("Unlink")
                                                .on_hover_text("Unlink supplementary PDF")
                                                .clicked()
                                            {
                                                actions.push(ReaderAction::UnlinkSupplement(
                                                    sid.clone(),
                                                ));
                                            }
                                            if sp.is_some_and(|p| p.has_pdf)
                                                && ui
                                                    .small_button("Open")
                                                    .on_hover_text("Open supplement in Reader")
                                                    .clicked()
                                            {
                                                actions.push(ReaderAction::OpenPaper(sid.clone()));
                                            }
                                            let rem_w = ui.available_width().max(40.0);
                                            ui.allocate_ui_with_layout(
                                                vec2(rem_w, 20.0),
                                                Layout::left_to_right(Align::Center),
                                                |ui| {
                                                    ui.spacing_mut().item_spacing.x = 5.0;
                                                    icons::draw_icon(
                                                        ui,
                                                        Icon::Paperclip,
                                                        13.0,
                                                        pal.supp,
                                                    );
                                                    ui.add(
                                                        egui::Label::new(
                                                            RichText::new(name)
                                                                .size(11.8)
                                                                .color(pal.supp),
                                                        )
                                                        .truncate(),
                                                    )
                                                    .on_hover_text(name);
                                                },
                                            );
                                        },
                                    );
                                });
                            ui.add_space(3.0);
                        }
                    }

                    // Link another PDF as supplement
                    let link_candidates: Vec<&PaperSummary> = all_papers
                        .iter()
                        .filter(|p| {
                            p.has_pdf
                                && p.paper_id != paper.paper_id
                                && !paper.supplement_ids.contains(&p.paper_id)
                                && p.parent_paper_id.is_none()
                        })
                        .collect();
                    if !link_candidates.is_empty() && !paper.is_supplement {
                        ui.add_space(4.0);
                        let avail = ui.available_width();
                        ui.horizontal(|ui| {
                            let selected_label = state
                                .selected_supp_to_link
                                .as_deref()
                                .and_then(|id| papers_by_id.get(id))
                                .map(|p| {
                                    if p.filename.is_empty() {
                                        p.title.as_str()
                                    } else {
                                        p.filename.as_str()
                                    }
                                })
                                .unwrap_or("Select PDF to link as supplement...");
                            ComboBox::from_id_salt("link_supp_combo")
                                .selected_text(selected_label)
                                .width((avail - 64.0).max(100.0))
                                .truncate()
                                .show_ui(ui, |ui| {
                                    for cand in &link_candidates {
                                        let lbl = if !cand.filename.is_empty() {
                                            &cand.filename
                                        } else {
                                            &cand.title
                                        };
                                        let is_sel = state.selected_supp_to_link.as_deref()
                                            == Some(cand.paper_id.as_str());
                                        if ui.selectable_label(is_sel, lbl).clicked() {
                                            state.selected_supp_to_link =
                                                Some(cand.paper_id.clone());
                                        }
                                    }
                                });
                            let can_link = state.selected_supp_to_link.is_some();
                            if ui
                                .add_enabled(can_link, egui::Button::new("Link"))
                                .clicked()
                            {
                                if let Some(supp_id) = state.selected_supp_to_link.take() {
                                    actions.push(ReaderAction::LinkSupplement {
                                        parent_id: paper.paper_id.clone(),
                                        supp_id,
                                    });
                                }
                            }
                        });
                    }

                    // ---------- EXPORT ANNOTATED PDF ----------
                    ui.add_space(12.0);
                    ui.separator();
                    ui.add_space(4.0);
                    if drawer_full_width_button(
                        ui,
                        Icon::Download,
                        "Export Annotated PDF",
                        28.0,
                        pal.bg_subtle,
                        pal.text_primary,
                        Stroke::new(1.0, pal.border_strong),
                    )
                    .on_hover_text(
                        "Export PDF with highlights, comments & figure-panel notes embedded",
                    )
                    .clicked()
                    {
                        actions.push(ReaderAction::ExportAnnotatedPdf(paper.paper_id.clone()));
                    }
                    ui.add_space(6.0);
                });
        });

    close_requested
}

// =================================================================================================
// NOTES & ANNOTATIONS DRAWER
// =================================================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NotesDrawerTab {
    #[default]
    Annotations,
    Notebook,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NotesFilter {
    #[default]
    All,
    Highlights,
    TextComments,
    PinNotes,
    PanelNotes,
}

/// Persistent UI state for the right-hand Notes & Annotations Drawer.
#[derive(Debug, Clone, Default)]
pub struct NotesDrawerState {
    pub active_tab: NotesDrawerTab,
    pub filter: NotesFilter,
    pub search_query: String,
    pub editing_ann_id: Option<String>,
    pub editing_comment_draft: String,
    pub note_dirty_since: Option<f64>,
    pub panel_note_target: Option<(FigureData, PanelData)>,
    pub panel_note_draft: String,
}

/// Navigation event emitted from the Notes Drawer.
#[derive(Debug, Clone)]
pub enum NotesDrawerEvent {
    Close,
    JumpToPage { page: usize, label: String },
}

fn is_text_anchored_comment(ann: &AnnotationItem) -> bool {
    if ann.ann_type != "note" {
        return false;
    }
    if !ann.selected_text.trim().is_empty() {
        return true;
    }
    ann.rects.iter().any(|r| r[2] - r[0] > 0.008)
}

/// Show the collapsible right-hand Notes & Annotations Drawer.
#[allow(clippy::too_many_arguments)]
pub fn show_notes_drawer(
    ui: &mut Ui,
    paper_id: &str,
    analysis: Option<&PaperAnalysis>,
    annotations: &[AnnotationItem],
    note_content: &mut String,
    note_updated_at: &str,
    highlight_labels: &BTreeMap<String, String>,
    state: &mut NotesDrawerState,
    crop_fetcher: CropFetcher<'_>,
    actions: &mut Vec<ReaderAction>,
) -> Vec<NotesDrawerEvent> {
    let mut events = Vec::new();
    let dark = ui.visuals().dark_mode;
    let pal = palette(dark);
    let now = ui.ctx().input(|i| i.time);

    // Flush debounced notebook auto-save (~700ms after last keystroke)
    if let Some(dirty_at) = state.note_dirty_since {
        if now - dirty_at >= 0.7 {
            state.note_dirty_since = None;
            actions.push(ReaderAction::SaveNote {
                paper_id: paper_id.to_string(),
                content: note_content.clone(),
            });
        } else {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(120));
        }
    }

    let mut figure_map: HashMap<&str, &FigureData> = HashMap::new();
    if let Some(an) = analysis {
        for f in &an.figures {
            figure_map.insert(f.id.as_str(), f);
        }
        for s in &an.supplements {
            for f in &s.figures {
                figure_map.insert(f.id.as_str(), f);
            }
        }
    }

    let frame = Frame::NONE
        .fill(pal.bg_surface)
        .inner_margin(Margin::symmetric(12, 10));

    Panel::right("reader_notes_drawer")
        .resizable(true)
        .default_size(370.0)
        .size_range(300.0..=500.0)
        .frame(frame)
        .show(ui, |ui| {
            // ---------- HEADER ----------
            ui.allocate_ui_with_layout(
                vec2(ui.available_width(), 26.0),
                Layout::right_to_left(Align::Center),
                |ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    if icons::close_x_button(ui, 24.0, "Close Notes drawer").clicked() {
                        events.push(NotesDrawerEvent::Close);
                    }
                    if icons::icon_button_styled(
                        ui,
                        Icon::Download,
                        ".md",
                        24.0,
                        11.5,
                        pal.bg_subtle,
                        pal.text_secondary,
                        Stroke::new(1.0, pal.border),
                        false,
                    )
                    .on_hover_text("Export notebook, highlights & figure notes as Markdown")
                    .clicked()
                    {
                        actions.push(ReaderAction::ExportNotesMarkdown(paper_id.to_string()));
                    }
                    if icons::icon_button_styled(
                        ui,
                        Icon::Download,
                        "PDF",
                        24.0,
                        11.5,
                        pal.bg_subtle,
                        pal.text_secondary,
                        Stroke::new(1.0, pal.border),
                        false,
                    )
                    .on_hover_text("Export annotated PDF")
                    .clicked()
                    {
                        actions.push(ReaderAction::ExportAnnotatedPdf(paper_id.to_string()));
                    }

                    let rem_w = ui.available_width().max(60.0);
                    ui.allocate_ui_with_layout(
                        vec2(rem_w, 24.0),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            ui.set_max_width(rem_w);
                            pill_badge(
                                ui,
                                &annotations.len().to_string(),
                                pal.accent,
                                pal.accent_soft(dark),
                            );
                            ui.add(
                                egui::Label::new(
                                    RichText::new("Notes & Annotations")
                                        .strong()
                                        .size(13.5)
                                        .color(pal.text_primary),
                                )
                                .truncate(),
                            );
                        },
                    );
                },
            );

            ui.add_space(6.0);

            // ---------- TABS ----------
            ui.horizontal(|ui| {
                if ui
                    .selectable_label(
                        state.active_tab == NotesDrawerTab::Annotations,
                        format!("Annotations ({})", annotations.len()),
                    )
                    .clicked()
                {
                    state.active_tab = NotesDrawerTab::Annotations;
                }
                if ui
                    .selectable_label(
                        state.active_tab == NotesDrawerTab::Notebook,
                        "Paper Notebook",
                    )
                    .clicked()
                {
                    state.active_tab = NotesDrawerTab::Notebook;
                }
            });
            ui.separator();

            match state.active_tab {
                // ==================== NOTEBOOK TAB ====================
                NotesDrawerTab::Notebook => {
                    ui.allocate_ui_with_layout(
                        vec2(ui.available_width(), 22.0),
                        Layout::right_to_left(Align::Center),
                        |ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            if state.note_dirty_since.is_some() {
                                if ui.small_button("Save now").clicked() {
                                    state.note_dirty_since = None;
                                    actions.push(ReaderAction::SaveNote {
                                        paper_id: paper_id.to_string(),
                                        content: note_content.clone(),
                                    });
                                }
                                ui.label(RichText::new("Saving...").size(11.0).color(pal.warning));
                            } else if !note_updated_at.is_empty() {
                                ui.label(RichText::new("Auto-saved").size(11.0).color(pal.panel));
                                icons::draw_icon(ui, Icon::Check, 11.5, pal.panel);
                            }
                            let rem_w = ui.available_width().max(60.0);
                            ui.allocate_ui_with_layout(
                                vec2(rem_w, 20.0),
                                Layout::left_to_right(Align::Center),
                                |ui| {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new("Paper Summary & Notes (Markdown)")
                                                .size(11.5)
                                                .strong()
                                                .color(pal.text_secondary),
                                        )
                                        .truncate(),
                                    );
                                },
                            );
                        },
                    );
                    ui.add_space(5.0);
                    ScrollArea::vertical()
                        .id_salt(("paper_notebook_scroll", paper_id))
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            // Measure available_size INSIDE ScrollArea so scrollbar width is already accounted for!
                            let inner_avail = ui.available_size();
                            let te = ui.add_sized(
                                Vec2::new(
                                    (inner_avail.x - 2.0).max(120.0),
                                    (inner_avail.y - 8.0).max(200.0),
                                ),
                                TextEdit::multiline(note_content)
                                    .hint_text(
                                        "Write your summary, methods critique, follow-up questions, or takeaways for this paper...",
                                    )
                                    .desired_width(f32::INFINITY),
                            );
                            if te.changed() {
                                state.note_dirty_since = Some(now);
                            }
                        });
                }

                // ==================== ANNOTATIONS TAB ====================
                NotesDrawerTab::Annotations => {
                    // Filter chips
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = Vec2::new(4.0, 4.0);
                        for (flt, lbl) in [
                            (NotesFilter::All, "All"),
                            (NotesFilter::Highlights, "Highlights"),
                            (NotesFilter::TextComments, "Comments"),
                            (NotesFilter::PinNotes, "Pin Notes"),
                            (NotesFilter::PanelNotes, "Panel Notes"),
                        ] {
                            let sel = state.filter == flt;
                            let btn = egui::Button::new(
                                RichText::new(lbl).size(11.0).color(if sel {
                                    Color32::WHITE
                                } else {
                                    pal.text_secondary
                                }),
                            )
                            .fill(if sel { pal.accent } else { pal.bg_subtle })
                            .corner_radius(CornerRadius::same(12));
                            if ui.add(btn).clicked() {
                                state.filter = flt;
                            }
                        }
                    });
                    ui.add_space(4.0);
                    ui.add(
                        TextEdit::singleline(&mut state.search_query)
                            .desired_width(f32::INFINITY)
                            .hint_text("Filter highlights & comments..."),
                    );
                    ui.add_space(6.0);

                    // Optional pending panel note composer
                    if let Some((fig, pnl)) = state.panel_note_target.clone() {
                        Frame::new()
                            .fill(pal.bg_subtle)
                            .stroke(Stroke::new(1.0, pal.accent))
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::same(8))
                            .show(ui, |ui| {
                                ui.allocate_ui_with_layout(
                                    vec2(ui.available_width(), 22.0),
                                    Layout::right_to_left(Align::Center),
                                    |ui| {
                                        if icons::close_x_button(ui, 20.0, "Cancel").clicked() {
                                            state.panel_note_target = None;
                                            state.panel_note_draft.clear();
                                        }
                                        let hdr = if pnl.norm_label != "full" {
                                            format!("Note on {} · Panel {}", fig.label, pnl.label)
                                        } else {
                                            format!("Note on {}", fig.label)
                                        };
                                        let rem_w = ui.available_width().max(60.0);
                                        ui.allocate_ui_with_layout(
                                            vec2(rem_w, 20.0),
                                            Layout::left_to_right(Align::Center),
                                            |ui| {
                                                ui.add(
                                                    egui::Label::new(
                                                        RichText::new(&hdr).strong().size(12.0),
                                                    )
                                                    .truncate(),
                                                );
                                            },
                                        );
                                    },
                                );
                                ui.add(
                                    TextEdit::multiline(&mut state.panel_note_draft)
                                        .desired_rows(3)
                                        .desired_width(f32::INFINITY)
                                        .hint_text("Write your observation about this figure panel..."),
                                );
                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        let can = !state.panel_note_draft.trim().is_empty();
                                        if ui
                                            .add_enabled(
                                                can,
                                                egui::Button::new(
                                                    RichText::new("Save Panel Note")
                                                        .color(Color32::WHITE)
                                                        .size(11.5),
                                                )
                                                .fill(pal.accent),
                                            )
                                            .clicked()
                                        {
                                            actions.push(ReaderAction::CreateAnnotation {
                                                paper_id: paper_id.to_string(),
                                                req: AnnotationCreate {
                                                    ann_type: "panel_note".to_string(),
                                                    page: fig.page,
                                                    color: "purple".to_string(),
                                                    rects: vec![pnl.bbox],
                                                    selected_text: String::new(),
                                                    comment: state.panel_note_draft.trim().to_string(),
                                                    figure_id: Some(fig.id.clone()),
                                                    panel_label: Some(pnl.norm_label.clone()),
                                                },
                                            });
                                            state.panel_note_draft.clear();
                                            state.panel_note_target = None;
                                        }
                                    });
                                });
                            });
                        ui.add_space(6.0);
                    }

                    let q = state.search_query.trim().to_lowercase();
                    let filtered: Vec<&AnnotationItem> = annotations
                        .iter()
                        .filter(|a| match state.filter {
                            NotesFilter::All => true,
                            NotesFilter::Highlights => a.ann_type == "highlight",
                            NotesFilter::TextComments => is_text_anchored_comment(a),
                            NotesFilter::PinNotes => {
                                a.ann_type == "note" && !is_text_anchored_comment(a)
                            }
                            NotesFilter::PanelNotes => a.ann_type == "panel_note",
                        })
                        .filter(|a| {
                            if q.is_empty() {
                                true
                            } else {
                                a.selected_text.to_lowercase().contains(&q)
                                    || a.comment.to_lowercase().contains(&q)
                                    || a.figure_id
                                        .as_deref()
                                        .is_some_and(|f| f.to_lowercase().contains(&q))
                            }
                        })
                        .collect();

                    ScrollArea::vertical()
                        .id_salt(("notes_annotations_scroll", paper_id))
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            if filtered.is_empty() {
                                ui.label(
                                    RichText::new(if annotations.is_empty() {
                                        "No highlights or notes yet. Select text in the PDF to highlight, or switch to Comment / Pin Note mode."
                                    } else {
                                        "No annotations match the current filter."
                                    })
                                    .size(12.0)
                                    .color(pal.text_muted),
                                );
                                return;
                            }

                            for ann in filtered {
                                let bar_col = highlight_color32(&ann.color, 255);
                                let card_resp = Frame::new()
                                    .fill(pal.bg_subtle)
                                    .stroke(Stroke::new(1.0, pal.border))
                                    .corner_radius(CornerRadius::same(6))
                                    .inner_margin(Margin {
                                        left: 11,
                                        right: 8,
                                        top: 7,
                                        bottom: 7,
                                    })
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());

                                        // Top row: Jump chip (truncated) + color swatches + delete (zero overflow at 300px)
                                        let fig = ann
                                            .figure_id
                                            .as_deref()
                                            .and_then(|fid| figure_map.get(fid).copied());
                                        let chip_label = if ann.ann_type == "panel_note" {
                                            let fl = fig
                                                .map(|f| f.label.as_str())
                                                .or(ann.figure_id.as_deref())
                                                .unwrap_or("Figure");
                                            let pl = ann
                                                .panel_label
                                                .as_deref()
                                                .filter(|s| !s.is_empty() && *s != "full")
                                                .map(|s| format!(" · {}", s.to_uppercase()))
                                                .unwrap_or_default();
                                            format!("{fl}{pl} · p. {}", ann.page)
                                        } else if ann.ann_type == "highlight" {
                                            let hl_name = highlight_labels
                                                .get(&ann.color)
                                                .map(String::as_str)
                                                .unwrap_or("Highlight");
                                            format!("{hl_name} · p. {}", ann.page)
                                        } else if is_text_anchored_comment(ann) {
                                            format!("Comment · p. {}", ann.page)
                                        } else {
                                            format!("Pin Note · p. {}", ann.page)
                                        };

                                        ui.allocate_ui_with_layout(
                                            vec2(ui.available_width(), 22.0),
                                            Layout::right_to_left(Align::Center),
                                            |ui| {
                                                ui.spacing_mut().item_spacing.x = 3.0;
                                                if icons::icon_only_colored(
                                                    ui,
                                                    Icon::Trash,
                                                    vec2(20.0, 20.0),
                                                    pal.text_secondary,
                                                    Color32::TRANSPARENT,
                                                    Stroke::NONE,
                                                    "Delete annotation",
                                                )
                                                .clicked()
                                                {
                                                    actions.push(ReaderAction::DeleteAnnotation {
                                                        paper_id: paper_id.to_string(),
                                                        id: ann.id.clone(),
                                                    });
                                                }

                                                // Color swatch dots for highlights & text/pin comments
                                                if ann.ann_type != "panel_note" {
                                                    for cid in HIGHLIGHT_COLOR_IDS.iter().rev() {
                                                        let is_cur = ann.color == *cid;
                                                        let dot_col = highlight_color32(cid, 255);
                                                        let (dr, dresp) = ui.allocate_exact_size(
                                                            Vec2::splat(12.0),
                                                            Sense::click(),
                                                        );
                                                        ui.painter().circle_filled(
                                                            dr.center(),
                                                            if is_cur { 5.0 } else { 4.2 },
                                                            dot_col,
                                                        );
                                                        if is_cur {
                                                            ui.painter().circle_stroke(
                                                                dr.center(),
                                                                5.5,
                                                                Stroke::new(1.5, pal.text_primary),
                                                            );
                                                        }
                                                        if dresp.hovered() {
                                                            ui.ctx().set_cursor_icon(
                                                                CursorIcon::PointingHand,
                                                            );
                                                        }
                                                        let tip = highlight_labels
                                                            .get(*cid)
                                                            .map(String::as_str)
                                                            .unwrap_or(cid);
                                                        if dresp
                                                            .on_hover_text(format!("Color: {tip}"))
                                                            .clicked()
                                                        {
                                                            actions.push(
                                                                ReaderAction::UpdateAnnotation {
                                                                    paper_id: paper_id.to_string(),
                                                                    id: ann.id.clone(),
                                                                    req: AnnotationUpdate {
                                                                        color: Some(
                                                                            (*cid).to_string(),
                                                                        ),
                                                                        comment: None,
                                                                        rects: None,
                                                                    },
                                                                },
                                                            );
                                                        }
                                                    }
                                                }

                                                // Left-aligned truncated jump button in remaining width
                                                let chip_w = ui.available_width().max(48.0);
                                                ui.allocate_ui_with_layout(
                                                    vec2(chip_w, 20.0),
                                                    Layout::left_to_right(Align::Center),
                                                    |ui| {
                                                        ui.spacing_mut().item_spacing.x = 3.0;
                                                        let arrow_resp = icons::draw_icon(
                                                            ui,
                                                            Icon::ArrowRight,
                                                            11.0,
                                                            pal.accent,
                                                        )
                                                        .interact(Sense::click());
                                                        let jump_lbl = ui
                                                            .add(
                                                                egui::Label::new(
                                                                    RichText::new(&chip_label)
                                                                        .size(11.0)
                                                                        .strong()
                                                                        .color(pal.accent),
                                                                )
                                                                .truncate()
                                                                .sense(Sense::click()),
                                                            )
                                                            .on_hover_text(format!(
                                                                "Jump to {chip_label}"
                                                            ));
                                                        if jump_lbl.clicked()
                                                            || arrow_resp.clicked()
                                                        {
                                                            events.push(
                                                                NotesDrawerEvent::JumpToPage {
                                                                    page: ann.page,
                                                                    label: format!(
                                                                        "p. {}",
                                                                        ann.page
                                                                    ),
                                                                },
                                                            );
                                                        }
                                                    },
                                                );
                                            },
                                        );

                                        // Optional GPU panel thumbnail for panel_note
                                        if ann.ann_type == "panel_note" {
                                            if let Some(fig) = ann
                                                .figure_id
                                                .as_deref()
                                                .and_then(|fid| figure_map.get(fid).copied())
                                            {
                                                let bbox = ann
                                                    .panel_label
                                                    .as_deref()
                                                    .and_then(|pl| {
                                                        fig.panels
                                                            .iter()
                                                            .find(|p| p.norm_label == pl)
                                                    })
                                                    .map(|p| p.bbox)
                                                    .unwrap_or(fig.bbox);
                                                if let Some(tex) = crop_fetcher(
                                                    &fig.source_paper_id,
                                                    fig.page,
                                                    bbox,
                                                    120.0,
                                                ) {
                                                    let sz = tex.size_vec2();
                                                    let aspect = if sz.y > 0.0 { sz.x / sz.y } else { 1.5 };
                                                    let draw_w = ui.available_width().min(190.0);
                                                    let draw_h = (draw_w / aspect.max(0.3)).min(95.0);
                                                    let (tr, tresp) = ui.allocate_exact_size(
                                                        Vec2::new(draw_w, draw_h),
                                                        Sense::click(),
                                                    );
                                                    ui.painter().rect_filled(
                                                        tr,
                                                        CornerRadius::same(4),
                                                        Color32::WHITE,
                                                    );
                                                    ui.painter().image(
                                                        tex.id(),
                                                        tr,
                                                        Rect::from_min_max(
                                                            Pos2::ZERO,
                                                            Pos2::new(1.0, 1.0),
                                                        ),
                                                        Color32::WHITE,
                                                    );
                                                    ui.painter().rect_stroke(
                                                        tr,
                                                        CornerRadius::same(4),
                                                        Stroke::new(1.0, pal.border),
                                                        StrokeKind::Inside,
                                                    );
                                                    if tresp.clicked() {
                                                        events.push(NotesDrawerEvent::JumpToPage {
                                                            page: ann.page,
                                                            label: fig.label.clone(),
                                                        });
                                                    }
                                                }
                                            }
                                        }

                                        // Quoted selected text
                                        if !ann.selected_text.trim().is_empty() {
                                            ui.add_space(3.0);
                                            ui.label(
                                                RichText::new(format!(
                                                    "“{}”",
                                                    ann.selected_text.trim()
                                                ))
                                                .italics()
                                                .size(11.8)
                                                .color(pal.text_secondary),
                                            );
                                        }

                                        // Comment view / inline editor
                                        ui.add_space(3.0);
                                        let is_editing =
                                            state.editing_ann_id.as_deref() == Some(ann.id.as_str());
                                        if is_editing {
                                            let te = ui.add(
                                                TextEdit::multiline(&mut state.editing_comment_draft)
                                                    .desired_rows(2)
                                                    .desired_width(f32::INFINITY)
                                                    .hint_text("Add or edit comment... (Ctrl+Enter)"),
                                            );
                                            let submit_key = te.has_focus()
                                                && ui.input(|i| {
                                                    i.modifiers.command && i.key_pressed(Key::Enter)
                                                });
                                            if te.has_focus() && ui.input(|i| i.key_pressed(Key::Escape)) {
                                                state.editing_ann_id = None;
                                            }
                                            ui.add_space(3.0);
                                            ui.horizontal(|ui| {
                                                ui.with_layout(
                                                    Layout::right_to_left(Align::Center),
                                                    |ui| {
                                                        if ui
                                                            .add(
                                                                egui::Button::new(
                                                                    RichText::new("Save")
                                                                        .color(Color32::WHITE)
                                                                        .size(11.0),
                                                                )
                                                                .fill(pal.accent),
                                                            )
                                                            .clicked()
                                                            || submit_key
                                                        {
                                                            actions.push(
                                                                ReaderAction::UpdateAnnotation {
                                                                    paper_id: paper_id.to_string(),
                                                                    id: ann.id.clone(),
                                                                    req: AnnotationUpdate {
                                                                        color: None,
                                                                        comment: Some(
                                                                            state
                                                                                .editing_comment_draft
                                                                                .trim()
                                                                                .to_string(),
                                                                        ),
                                                                        rects: None,
                                                                    },
                                                                },
                                                            );
                                                            state.editing_ann_id = None;
                                                        }
                                                        if ui.small_button("Cancel").clicked() {
                                                            state.editing_ann_id = None;
                                                        }
                                                    },
                                                );
                                            });
                                        } else {
                                            let comment_txt = if ann.comment.trim().is_empty() {
                                                RichText::new("+ Add comment...")
                                                    .size(11.5)
                                                    .color(pal.text_muted)
                                            } else {
                                                RichText::new(&ann.comment)
                                                    .size(12.0)
                                                    .color(pal.text_primary)
                                            };
                                            let c_resp = ui
                                                .add(
                                                    egui::Label::new(comment_txt)
                                                        .sense(Sense::click()),
                                                )
                                                .on_hover_text("Click to edit comment");
                                            if c_resp.clicked() {
                                                state.editing_ann_id = Some(ann.id.clone());
                                                state.editing_comment_draft = ann.comment.clone();
                                            }
                                        }
                                    })
                                    .response;

                                // Left colored accent bar
                                let bar_rect = Rect::from_min_max(
                                    card_resp.rect.min,
                                    Pos2::new(card_resp.rect.left() + 3.5, card_resp.rect.bottom()),
                                );
                                ui.painter().rect_filled(
                                    bar_rect,
                                    CornerRadius {
                                        nw: 6,
                                        sw: 6,
                                        ne: 0,
                                        se: 0,
                                    },
                                    bar_col,
                                );
                                ui.add_space(6.0);
                            }
                        });
                }
            }
        });

    events
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bibtex_formatter_outputs_valid_article_entry() {
        let paper = PaperSummary {
            paper_id: "p1".to_string(),
            title: "Neural Lineage Tracing".to_string(),
            authors_list: vec!["Alice Smith".to_string(), "Bob Jones".to_string()],
            journal: "Nature".to_string(),
            year: Some(2024),
            volume: "620".to_string(),
            pages: "10-20".to_string(),
            doi: Some("10.1038/s41586-024-00001-x".to_string()),
            ..Default::default()
        };
        let bib = format_bibtex(&paper);
        assert!(bib.starts_with("@article{smith2024,"));
        assert!(bib.contains("title = {Neural Lineage Tracing},"));
        assert!(bib.contains("author = {Alice Smith and Bob Jones},"));
        assert!(bib.contains("doi = {10.1038/s41586-024-00001-x},"));
    }

    #[test]
    fn online_paper_url_prefers_doi_then_url_then_pmid_then_arxiv() {
        let mut p = PaperSummary {
            title: "Test Paper".to_string(),
            doi: Some("https://doi.org/10.1000/xyz".to_string()),
            ..Default::default()
        };
        assert_eq!(online_paper_url(&p), "https://doi.org/10.1000/xyz");

        p.doi = None;
        p.pmid = Some("12345678".to_string());
        assert_eq!(
            online_paper_url(&p),
            "https://pubmed.ncbi.nlm.nih.gov/12345678/"
        );

        p.pmid = None;
        p.arxiv_id = Some("arXiv:2401.12345".to_string());
        assert_eq!(online_paper_url(&p), "https://arxiv.org/abs/2401.12345");
    }
}
