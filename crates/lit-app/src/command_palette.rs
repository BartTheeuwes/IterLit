use egui::{
    Align, Align2, Area, Color32, Context, CornerRadius, Frame, Id, Key, Layout, Margin, Modal,
    Modifiers, Order, RichText, ScrollArea, Sense, Stroke, TextEdit, Vec2,
};
use crate::icons::{self, Icon};
use lit_core::models::PaperSummary;

/// Actions emitted when the user selects a paper or command in the `Ctrl+K` Command Palette.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaletteAction {
    OpenPaper(String),
    GoLibrary,
    GoReader,
    GoGraph,
    GoNotesHub,
    OpenSettings,
    ToggleTheme,
    ToggleDarkPdf,
    ToggleSplitView,
    ImportPdf,
    CheckAlerts,
    SyncNow,
    CloseActiveTab,
}

/// Optional live UI context so quick commands display accurate dynamic labels.
#[derive(Debug, Clone, Default)]
pub struct PaletteContext {
    pub is_dark: bool,
    pub dark_pdf_pages: bool,
    pub split_active: bool,
    pub has_active_tab: bool,
}

/// Category header displayed inside the Command Palette result list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaletteGroup {
    Commands,
    Papers,
}

impl PaletteGroup {
    pub fn label(self) -> &'static str {
        match self {
            Self::Commands => "COMMANDS",
            Self::Papers => "PAPERS",
        }
    }
}

/// A single searchable item in the Command Palette.
#[derive(Debug, Clone)]
pub struct PaletteEntry {
    #[allow(dead_code)]
    pub id: String,
    pub group: PaletteGroup,
    pub title: String,
    pub subtitle: String,
    pub keywords: String,
    pub badge: Option<String>,
    pub action: PaletteAction,
}

/// State for the modal `Ctrl+K` Command Palette overlay.
#[derive(Debug, Clone, Default)]
pub struct CommandPaletteState {
    pub open: bool,
    pub query: String,
    pub selected_idx: usize,
    focus_requested: bool,
    last_query: String,
}

impl CommandPaletteState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Opens the palette, clears the query, and requests keyboard focus for the search input.
    pub fn open(&mut self) {
        self.open = true;
        self.query.clear();
        self.last_query.clear();
        self.selected_idx = 0;
        self.focus_requested = true;
    }

    /// Closes the palette and resets transient search state.
    pub fn close(&mut self) {
        self.open = false;
        self.query.clear();
        self.last_query.clear();
        self.selected_idx = 0;
        self.focus_requested = false;
    }

    pub fn toggle(&mut self) {
        if self.open {
            self.close();
        } else {
            self.open();
        }
    }

    /// Handles the global `Ctrl+K` (or `Cmd+K` on macOS) shortcut to open/close the palette.
    /// Call once per frame from the root `eframe::App::update`.
    pub fn handle_shortcut(&mut self, ctx: &Context) {
        let triggered = ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::K));
        if triggered {
            self.toggle();
        }
    }

    /// Builds and ranks matching entries across app commands and all library papers.
    pub fn search_entries(
        &self,
        papers: &[PaperSummary],
        pal_ctx: &PaletteContext,
    ) -> Vec<PaletteEntry> {
        let mut all_entries = Vec::with_capacity(16 + papers.len());

        // ---- Quick App Commands ----
        all_entries.push(PaletteEntry {
            id: "cmd_library".into(),
            group: PaletteGroup::Commands,
            title: "Go to Library".into(),
            subtitle: "Browse papers, collections, tags & metadata".into(),
            keywords: "home papers references browser".into(),
            badge: Some("View".into()),
            action: PaletteAction::GoLibrary,
        });
        all_entries.push(PaletteEntry {
            id: "cmd_reader".into(),
            group: PaletteGroup::Commands,
            title: "Go to PDF Reader".into(),
            subtitle: "Return to active paper reading tabs".into(),
            keywords: "pdf read paper document tabs".into(),
            badge: Some("View".into()),
            action: PaletteAction::GoReader,
        });
        all_entries.push(PaletteEntry {
            id: "cmd_graph".into(),
            group: PaletteGroup::Commands,
            title: "Open Citation Network Graph".into(),
            subtitle: "Explore citation links & discover key unread papers".into(),
            keywords: "network connected papers map discovery ego".into(),
            badge: Some("View".into()),
            action: PaletteAction::GoGraph,
        });
        all_entries.push(PaletteEntry {
            id: "cmd_notes_hub".into(),
            group: PaletteGroup::Commands,
            title: "Open Highlights & Notes Hub".into(),
            subtitle: "Search highlights, figure comments & notebooks across all papers".into(),
            keywords: "annotations digest markdown highlights notes".into(),
            badge: Some("View".into()),
            action: PaletteAction::GoNotesHub,
        });
        all_entries.push(PaletteEntry {
            id: "cmd_import_pdf".into(),
            group: PaletteGroup::Commands,
            title: "Import PDF Files...".into(),
            subtitle: "Add one or more PDF papers into your library".into(),
            keywords: "add upload open file pdf".into(),
            badge: Some("Action".into()),
            action: PaletteAction::ImportPdf,
        });
        all_entries.push(PaletteEntry {
            id: "cmd_split".into(),
            group: PaletteGroup::Commands,
            title: if pal_ctx.split_active {
                "Close Side-by-Side Split View".into()
            } else {
                "Toggle Side-by-Side Split View".into()
            },
            subtitle: "Read two PDFs or paper + supplement side-by-side".into(),
            keywords: "split compare dual pane supplement".into(),
            badge: Some("Reader".into()),
            action: PaletteAction::ToggleSplitView,
        });
        if pal_ctx.has_active_tab {
            all_entries.push(PaletteEntry {
                id: "cmd_close_tab".into(),
                group: PaletteGroup::Commands,
                title: "Close Active Reader Tab".into(),
                subtitle: "Close the currently focused PDF tab".into(),
                keywords: "close tab exit reader".into(),
                badge: Some("Reader".into()),
                action: PaletteAction::CloseActiveTab,
            });
        }
        all_entries.push(PaletteEntry {
            id: "cmd_alerts".into(),
            group: PaletteGroup::Commands,
            title: "Check Retractions & Preprint Updates".into(),
            subtitle: "Scan library via OpenAlex & CrossRef".into(),
            keywords: "retract biorxiv published alert verify".into(),
            badge: Some("Action".into()),
            action: PaletteAction::CheckAlerts,
        });
        all_entries.push(PaletteEntry {
            id: "cmd_sync".into(),
            group: PaletteGroup::Commands,
            title: "Run Sync Folder Now".into(),
            subtitle: "Sync conflict-free JSON, notes & PDFs with your sync folder".into(),
            keywords: "sync onedrive syncthing tablet cloud".into(),
            badge: Some("Action".into()),
            action: PaletteAction::SyncNow,
        });
        all_entries.push(PaletteEntry {
            id: "cmd_theme".into(),
            group: PaletteGroup::Commands,
            title: if pal_ctx.is_dark {
                "Switch to Light Mode".into()
            } else {
                "Switch to Dark Mode".into()
            },
            subtitle: "Toggle application theme between light and dark".into(),
            keywords: "theme dark light night appearance color".into(),
            badge: Some("Theme".into()),
            action: PaletteAction::ToggleTheme,
        });
        all_entries.push(PaletteEntry {
            id: "cmd_dark_pdf".into(),
            group: PaletteGroup::Commands,
            title: if pal_ctx.dark_pdf_pages {
                "Disable Night Paper (White PDF Pages)".into()
            } else {
                "Enable Night Paper (Dark Inverted PDF Pages)".into()
            },
            subtitle: "Invert PDF page luminance while keeping figures true-color".into(),
            keywords: "night paper invert dark pdf reading".into(),
            badge: Some("Reader".into()),
            action: PaletteAction::ToggleDarkPdf,
        });
        all_entries.push(PaletteEntry {
            id: "cmd_settings".into(),
            group: PaletteGroup::Commands,
            title: "Open Settings".into(),
            subtitle: "Watched folder, OpenAI key, Backups, Sync, Clipper & Word Add-in".into(),
            keywords: "preferences options config integrations".into(),
            badge: Some("Prefs".into()),
            action: PaletteAction::OpenSettings,
        });

        // ---- Library Papers (non-supplements) ----
        for p in papers.iter().filter(|x| !x.is_supplement) {
            let mut sub_parts = Vec::new();
            let compact_auth = if !p.authors_list.is_empty() {
                lit_core::metadata::format_authors_display(&p.authors_list)
            } else {
                lit_core::metadata::format_authors_compact_str(&p.authors)
            };
            if !compact_auth.trim().is_empty() {
                sub_parts.push(compact_auth);
            }
            if let Some(y) = p.year {
                sub_parts.push(y.to_string());
            }
            if !p.journal.trim().is_empty() {
                sub_parts.push(p.journal.trim().to_string());
            }
            let title = if p.title.trim().is_empty() {
                p.filename.clone()
            } else {
                p.title.clone()
            };
            let full_authors_kw = if !p.authors_list.is_empty() {
                p.authors_list.join(" ")
            } else {
                p.authors.clone()
            };
            let keywords = format!(
                "{} {} {} {} {}",
                p.doi.as_deref().unwrap_or(""),
                p.pmid.as_deref().unwrap_or(""),
                p.tags.join(" "),
                p.filename,
                full_authors_kw
            );
            all_entries.push(PaletteEntry {
                id: format!("paper_{}", p.paper_id),
                group: PaletteGroup::Papers,
                title,
                subtitle: sub_parts.join(" · "),
                keywords,
                badge: Some(if p.has_pdf {
                    "PDF".into()
                } else {
                    "No PDF".into()
                }),
                action: PaletteAction::OpenPaper(p.paper_id.clone()),
            });
        }

        let q = self.query.trim();
        if q.is_empty() {
            // Show top quick commands + a few recent papers cleanly
            let mut default_list = Vec::new();
            let mut cmd_cnt = 0usize;
            let mut paper_cnt = 0usize;
            for entry in all_entries {
                match entry.group {
                    PaletteGroup::Commands if cmd_cnt < 10 => {
                        default_list.push(entry);
                        cmd_cnt += 1;
                    }
                    PaletteGroup::Papers if paper_cnt < 10 => {
                        default_list.push(entry);
                        paper_cnt += 1;
                    }
                    _ => {}
                }
            }
            return default_list;
        }

        let mut scored: Vec<(i64, usize, PaletteEntry)> = all_entries
            .into_iter()
            .enumerate()
            .filter_map(|(idx, entry)| {
                let title_score = fuzzy_match_score(q, &entry.title).map(|s| s + 40);
                let combined = format!(
                    "{} {} {} {}",
                    entry.title,
                    entry.subtitle,
                    entry.keywords,
                    entry.group.label()
                );
                let full_score = fuzzy_match_score(q, &combined);
                let best = match (title_score, full_score) {
                    (Some(a), Some(b)) => Some(a.max(b)),
                    (Some(a), None) => Some(a),
                    (None, Some(b)) => Some(b),
                    (None, None) => None,
                }?;
                // Slight tie-breaker preference for direct commands on short queries
                let group_bonus = if entry.group == PaletteGroup::Commands && q.len() <= 5 {
                    8
                } else {
                    0
                };
                Some((best + group_bonus, idx, entry))
            })
            .collect();

        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        scored.into_iter().take(28).map(|(_, _, e)| e).collect()
    }

    /// Renders the `Ctrl+K` Command Palette overlay when `self.open` is true.
    /// Returns `Some(PaletteAction)` when the user activates an item via Enter or click.
    pub fn show(
        &mut self,
        ctx: &Context,
        papers: &[PaperSummary],
        pal_ctx: &PaletteContext,
    ) -> Option<PaletteAction> {
        if !self.open {
            return None;
        }

        let entries = self.search_entries(papers, pal_ctx);
        if self.query != self.last_query {
            self.last_query = self.query.clone();
            self.selected_idx = 0;
        }
        if !entries.is_empty() && self.selected_idx >= entries.len() {
            self.selected_idx = entries.len() - 1;
        }

        // Consume navigation keys BEFORE TextEdit processes them
        let mut keyboard_moved = false;
        let mut chosen_action: Option<PaletteAction> = None;

        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            self.close();
            return None;
        }
        if !entries.is_empty() {
            if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowDown)) {
                self.selected_idx = (self.selected_idx + 1) % entries.len();
                keyboard_moved = true;
            }
            if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowUp)) {
                self.selected_idx = if self.selected_idx == 0 {
                    entries.len() - 1
                } else {
                    self.selected_idx - 1
                };
                keyboard_moved = true;
            }
            if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter)) {
                chosen_action = Some(entries[self.selected_idx].action.clone());
                self.close();
                return chosen_action;
            }
        }

        let dark = ctx.global_style().visuals.dark_mode;
        let accent = if dark {
            Color32::from_rgb(129, 140, 248)
        } else {
            Color32::from_rgb(79, 70, 229)
        };
        let muted = if dark {
            Color32::from_rgb(148, 163, 184)
        } else {
            Color32::from_rgb(100, 116, 139)
        };

        let palette_w = (ctx.content_rect().width() - 48.0).clamp(380.0, 580.0);
        let top_offset = (ctx.content_rect().height() * 0.12).clamp(40.0, 110.0);

        let area = Area::new(Id::new("lit_command_palette_area"))
            .order(Order::Foreground)
            .anchor(Align2::CENTER_TOP, Vec2::new(0.0, top_offset))
            .interactable(true);

        let frame = Frame::new()
            .fill(if dark {
                Color32::from_rgb(22, 26, 36)
            } else {
                Color32::from_rgb(255, 255, 255)
            })
            .stroke(Stroke::new(
                1.0,
                if dark {
                    Color32::from_rgb(55, 65, 81)
                } else {
                    Color32::from_rgb(203, 213, 225)
                },
            ))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::same(12));

        let modal_resp = Modal::new(Id::new("lit_command_palette_modal"))
            .area(area)
            .backdrop_color(Color32::from_black_alpha(120))
            .frame(frame)
            .show(ctx, |ui| {
                ui.set_width(palette_w);

                // Search input row
                ui.horizontal(|ui| {
                    icons::draw_icon(ui, Icon::Search, 14.0, muted);
                    let input_w = (ui.available_width() - 44.0).max(200.0);
                    let resp = ui.add(
                        TextEdit::singleline(&mut self.query)
                            .id(Id::new("lit_command_palette_input"))
                            .hint_text("Jump to paper (title, author, year, DOI) or command...")
                            .desired_width(input_w),
                    );
                    if self.focus_requested {
                        resp.request_focus();
                        self.focus_requested = false;
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        icons::keycap_badge(ui, "Esc");
                    });
                });

                ui.add_space(6.0);
                ui.separator();
                ui.add_space(4.0);

                // Scrollable results
                let max_list_h = (ctx.content_rect().height() * 0.52).clamp(200.0, 420.0);
                ScrollArea::vertical()
                    .id_salt("lit_command_palette_results")
                    .max_height(max_list_h)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        if entries.is_empty() {
                            ui.add_space(20.0);
                            ui.vertical_centered(|ui| {
                                ui.label(
                                    RichText::new("No matching papers or commands.")
                                        .size(13.0)
                                        .color(muted),
                                );
                            });
                            ui.add_space(20.0);
                            return;
                        }

                        let mut prev_group: Option<PaletteGroup> = None;
                        for (idx, entry) in entries.iter().enumerate() {
                            if prev_group != Some(entry.group) {
                                if prev_group.is_some() {
                                    ui.add_space(6.0);
                                }
                                ui.label(
                                    RichText::new(entry.group.label())
                                        .size(10.0)
                                        .strong()
                                        .color(muted),
                                );
                                ui.add_space(2.0);
                                prev_group = Some(entry.group);
                            }

                            let is_selected = idx == self.selected_idx;
                            let row_fill = if is_selected {
                                if dark {
                                    Color32::from_rgb(42, 50, 78)
                                } else {
                                    Color32::from_rgb(238, 242, 255)
                                }
                            } else {
                                Color32::TRANSPARENT
                            };
                            let row_stroke = if is_selected {
                                Stroke::new(1.0, accent.gamma_multiply(0.55))
                            } else {
                                Stroke::NONE
                            };

                            let resp = Frame::new()
                                .fill(row_fill)
                                .stroke(row_stroke)
                                .corner_radius(CornerRadius::same(6))
                                .inner_margin(Margin::symmetric(8, 5))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.horizontal(|ui| {
                                        let icon = match entry.group {
                                            PaletteGroup::Commands => Icon::Command,
                                            PaletteGroup::Papers => Icon::FileText,
                                        };
                                        icons::draw_icon(
                                            ui,
                                            icon,
                                            13.5,
                                            if is_selected { accent } else { muted },
                                        );
                                        ui.vertical(|ui| {
                                            ui.horizontal(|ui| {
                                                ui.add(
                                                    egui::Label::new(
                                                        RichText::new(&entry.title)
                                                            .size(13.0)
                                                            .strong()
                                                            .color(if is_selected {
                                                                accent
                                                            } else {
                                                                ui.visuals().text_color()
                                                            }),
                                                    )
                                                    .truncate(),
                                                );
                                                if let Some(badge) = &entry.badge {
                                                    ui.with_layout(
                                                        Layout::right_to_left(Align::Center),
                                                        |ui| {
                                                            Frame::new()
                                                                .fill(if dark {
                                                                    Color32::from_rgb(39, 46, 61)
                                                                } else {
                                                                    Color32::from_rgb(241, 245, 249)
                                                                })
                                                                .corner_radius(
                                                                    CornerRadius::same(8),
                                                                )
                                                                .inner_margin(
                                                                    Margin::symmetric(6, 1),
                                                                )
                                                                .show(ui, |ui| {
                                                                    ui.label(
                                                                        RichText::new(badge)
                                                                            .size(10.0)
                                                                            .color(muted),
                                                                    );
                                                                });
                                                        },
                                                    );
                                                }
                                            });
                                            if !entry.subtitle.is_empty() {
                                                ui.add(
                                                    egui::Label::new(
                                                        RichText::new(&entry.subtitle)
                                                            .size(11.0)
                                                            .color(muted),
                                                    )
                                                    .truncate(),
                                                );
                                            }
                                        });
                                    });
                                })
                                .response
                                .interact(Sense::click());

                            if is_selected && keyboard_moved {
                                resp.scroll_to_me(Some(Align::Center));
                            }
                            if resp.hovered() && !keyboard_moved {
                                self.selected_idx = idx;
                            }
                            if resp.clicked() {
                                chosen_action = Some(entry.action.clone());
                            }
                        }
                    });

                ui.add_space(6.0);
                ui.separator();
                ui.add_space(3.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 5.0;
                    icons::keycap_badge(ui, "Up/Down");
                    ui.label(RichText::new("Navigate").size(10.5).color(muted));
                    ui.add_space(6.0);
                    icons::keycap_badge(ui, "Enter");
                    ui.label(RichText::new("Execute").size(10.5).color(muted));
                    ui.add_space(6.0);
                    icons::keycap_badge(ui, "Esc");
                    ui.label(RichText::new("Close").size(10.5).color(muted));
                    ui.add_space(6.0);
                    icons::keycap_badge(ui, "Ctrl+K");
                    ui.label(RichText::new("Toggle").size(10.5).color(muted));
                });
            });

        if chosen_action.is_some() || modal_resp.should_close() {
            self.close();
        }

        chosen_action
    }
}

/// Multi-token fuzzy matcher returning a higher score for exact/prefix/contiguous/word-boundary matches.
/// Returns `None` if any whitespace-separated token in `query` fails to match `haystack`.
pub fn fuzzy_match_score(query: &str, haystack: &str) -> Option<i64> {
    let q_lower = query.trim().to_lowercase();
    if q_lower.is_empty() {
        return Some(0);
    }
    let hay_lower = haystack.to_lowercase();
    let hay_chars: Vec<char> = hay_lower.chars().collect();
    let mut total_score = 0i64;

    for token in q_lower.split_whitespace() {
        if token.is_empty() {
            continue;
        }
        // Fast exact substring match receives a high bonus
        if let Some(byte_pos) = hay_lower.find(token) {
            let boundary_bonus = if byte_pos == 0 {
                45
            } else {
                let prev = hay_lower[..byte_pos].chars().next_back();
                if prev.is_some_and(|c| !c.is_alphanumeric()) {
                    30
                } else {
                    10
                }
            };
            total_score += 80 + boundary_bonus - (byte_pos as i64).min(40);
            continue;
        }

        // Purely numeric tokens (e.g. years like "2022" or PMIDs) must match contiguously
        // rather than scattering digits across unrelated DOI/number strings.
        if token.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }

        // Ordered subsequence fuzzy match (e.g., "crsp" -> "CRISPR", "clb" -> "CRISPR Lineage Barcoding")
        let tok_chars: Vec<char> = token.chars().collect();
        let mut h_idx = 0usize;
        let mut first_match: Option<usize> = None;
        let mut last_match: Option<usize> = None;
        let mut boundary_hits = 0usize;
        let mut token_score = 0i64;
        for &tc in &tok_chars {
            let mut found = None;
            while h_idx < hay_chars.len() {
                if hay_chars[h_idx] == tc {
                    found = Some(h_idx);
                    h_idx += 1;
                    break;
                }
                h_idx += 1;
            }
            let pos = found?;
            if first_match.is_none() {
                first_match = Some(pos);
            }
            token_score += 12;
            if let Some(prev) = last_match {
                if pos == prev + 1 {
                    token_score += 10; // contiguous bonus
                } else {
                    token_score -= ((pos - prev - 1) as i64).min(6);
                }
            }
            if pos == 0 || !hay_chars[pos - 1].is_alphanumeric() {
                token_score += 8; // word boundary bonus
                boundary_hits += 1;
            }
            last_match = Some(pos);
        }
        // Avoid noisy scattered matches across unrelated words unless it's an acronym/initialism match
        if let (Some(first), Some(last)) = (first_match, last_match) {
            let span = last - first + 1;
            let is_acronym = boundary_hits == tok_chars.len();
            if !is_acronym && span > tok_chars.len() * 3 {
                return None;
            }
        }
        total_score += token_score;
    }

    Some(total_score)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_papers() -> Vec<PaperSummary> {
        vec![
            PaperSummary {
                paper_id: "p1".into(),
                filename: "smith_2024.pdf".into(),
                title: "CRISPR Lineage Barcoding in Mouse Embryogenesis".into(),
                authors: "Smith, A.; Jones, B.".into(),
                journal: "Nature".into(),
                year: Some(2024),
                doi: Some("10.1038/s41586-024-12345-6".into()),
                has_pdf: true,
                ..Default::default()
            },
            PaperSummary {
                paper_id: "p2".into(),
                filename: "doe_2022.pdf".into(),
                title: "Spatial Transcriptomics of Neural Crest".into(),
                authors: "Doe, J.".into(),
                journal: "Cell".into(),
                year: Some(2022),
                doi: Some("10.1016/j.cell.2022.05.001".into()),
                has_pdf: false,
                ..Default::default()
            },
            PaperSummary {
                paper_id: "supp1".into(),
                filename: "supp.pdf".into(),
                title: "Supplementary Figures".into(),
                is_supplement: true,
                ..Default::default()
            },
        ]
    }

    #[test]
    fn fuzzy_matcher_ranks_exact_prefix_over_scattered_subsequence() {
        let exact = fuzzy_match_score("crispr", "CRISPR Lineage Barcoding").unwrap();
        let subseq = fuzzy_match_score("clb", "CRISPR Lineage Barcoding").unwrap();
        assert!(exact > subseq);
        assert!(fuzzy_match_score("zzz", "CRISPR Lineage Barcoding").is_none());
    }

    #[test]
    fn palette_searches_papers_by_title_author_year_doi_and_skips_supplements() {
        let papers = sample_papers();
        let pal_ctx = PaletteContext::default();
        let mut pal = CommandPaletteState::new();

        // Search by DOI
        pal.query = "s41586-024".into();
        let res = pal.search_entries(&papers, &pal_ctx);
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].action, PaletteAction::OpenPaper("p1".into()));

        // Search by author + year
        pal.query = "doe 2022".into();
        let res = pal.search_entries(&papers, &pal_ctx);
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].action, PaletteAction::OpenPaper("p2".into()));

        // Supplements excluded
        pal.query = "Supplementary".into();
        let res = pal.search_entries(&papers, &pal_ctx);
        assert!(res.iter().all(|e| e.action != PaletteAction::OpenPaper("supp1".into())));

        // Commands searchable
        pal.query = "split".into();
        let res = pal.search_entries(&papers, &pal_ctx);
        assert!(res.iter().any(|e| e.action == PaletteAction::ToggleSplitView));
    }
}
