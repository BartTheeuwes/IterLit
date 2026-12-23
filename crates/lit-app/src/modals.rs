use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

use egui::{
    Align, Color32, ComboBox, Context, CornerRadius, Frame, Id, Key, Layout, Margin, Modal,
    Modifiers, RichText, ScrollArea, Sense, Stroke, TextEdit, Ui, Vec2,
};
use crate::icons::{self, Icon};
use lit_bridge::{WordPickerMode, WordPickerRequest};
use lit_core::citation_styles::{
    format_document_citations, get_style_info, list_installed_custom_styles, list_styles,
    short_authors_display,
};
use lit_core::model_assets::PanelModelsStatus;
use lit_core::models::{
    AppSettingsData, BackupEntry, CollectionItem, CslCatalogEntry, DuplicateGroupItem,
    PaperSummary, SmartCollectionItem, SmartCollectionRules, WordCitationCluster,
    WordCitationItem, default_highlight_labels, highlight_rgb_f32,
};

const HIGHLIGHT_COLOR_IDS: [&str; 6] = ["yellow", "green", "blue", "pink", "orange", "purple"];

const SMART_COLLECTION_COLORS: [&str; 8] = [
    "#0ea5e9", "#8b5cf6", "#10b981", "#f59e0b", "#ec4899", "#6366f1", "#0d9488", "#dc2626",
];

/// Actions emitted by the Settings, Import, Duplicates, and Smart Collection modals.
#[derive(Debug, Clone)]
pub enum ModalAction {
    /// Save updated settings.
    /// - `new_openai_key: None` leaves the saved OpenAI key untouched.
    /// - `new_openai_key: Some("")` clears the saved OpenAI key.
    /// - `new_openai_key: Some(key)` saves/replaces the local OpenAI key.
    SaveSettings {
        settings: AppSettingsData,
        new_openai_key: Option<String>,
    },
    RunBackupNow,
    RunSyncNow,
    ScanWatchedNow,
    OpenPath(PathBuf),
    OpenUrl(String),
    DownloadPanelModels,
    InstallPanelModelsZip(PathBuf),
    InstallGlobalWordPlugin,
    RemoveGlobalWordPlugin,
    RemoveAllWordIntegrations,
    RunOneClickWordSetup,
    InstallNormalTemplate,
    RemoveNormalTemplate,
    OpenStarterDoc,
    EnableDocxFile(PathBuf),
    ResolveWordCite {
        session_id: String,
        style_id: String,
        items: Vec<WordCitationItem>,
    },
    ResolveWordStyle {
        session_id: String,
        style_id: String,
    },
    CancelWordPicker {
        session_id: String,
    },
    ImportReferencesFile {
        filename: String,
        content: String,
        bib_source_dir: Option<PathBuf>,
        pdf_search_dir: Option<PathBuf>,
        import_embedded_annotations: bool,
    },
    ImportPdfFolder {
        folder: PathBuf,
        import_embedded_annotations: bool,
    },
    MergeDuplicates {
        keep_id: String,
        merge_ids: Vec<String>,
    },
    MergeAllDuplicates(Vec<(String, Vec<String>)>),
    /// Delete a duplicate entry directly from the Duplicates modal.
    /// `delete_reference = true` removes the DB entry & PDF files from disk;
    /// `delete_reference = false` deletes only the attached main PDF file.
    DeleteDuplicatePaper {
        paper_id: String,
        delete_reference: bool,
    },
    SearchCslCatalog {
        query: String,
        for_sidebar: bool,
    },
    InstallCslStyle {
        style_id: String,
        set_as_default: bool,
    },
    ImportCslFile {
        path: PathBuf,
        set_as_default: bool,
    },
    RemoveCslStyle {
        style_id: String,
    },
    CheckRetractionsNow,
    SaveSmartCollection {
        id: Option<String>,
        name: String,
        color: String,
        rules: SmartCollectionRules,
    },
    CloseModal,
}

/* ==================== 1. SETTINGS & INTEGRATIONS MODAL ==================== */

/// State for the Settings & Optional Integrations modal dialog.
#[derive(Debug, Clone)]
pub struct SettingsModalState {
    pub open: bool,
    pub draft: AppSettingsData,
    pub openai_key_input: String,
    pub show_openai_key: bool,
    pub backups: Vec<BackupEntry>,
    pub extension_dir: Option<PathBuf>,
    pub word_addin_dir: Option<PathBuf>,
    pub word_global_installed: bool,
    pub word_global_supported: bool,
    pub word_startup_dir: String,
    pub word_normal_installed: bool,
    pub word_https_running: bool,
    pub word_manifest_registered: bool,
    pub word_cert_trusted: bool,
    pub word_https_port: u16,
    pub models_status: PanelModelsStatus,
    pub models_ort_available: bool,
    pub models_downloading: bool,
    pub models_download_progress: Option<f32>,
    pub models_download_label: Option<String>,
    pub styles_dir: Option<PathBuf>,
    pub style_filter_query: String,
    pub csl_catalog_query: String,
    pub csl_catalog_results: Vec<CslCatalogEntry>,
    pub csl_catalog_loading: bool,
    pub csl_catalog_error: Option<String>,
    pub csl_installing_id: Option<String>,
    pub status_message: Option<(bool, String)>, // (is_error, message)
    pub busy: bool,
}

impl Default for SettingsModalState {
    fn default() -> Self {
        Self {
            open: false,
            draft: AppSettingsData::default(),
            openai_key_input: String::new(),
            show_openai_key: false,
            backups: Vec::new(),
            extension_dir: None,
            word_addin_dir: None,
            word_global_installed: false,
            word_global_supported: true,
            word_startup_dir: String::new(),
            word_normal_installed: false,
            word_https_running: false,
            word_manifest_registered: false,
            word_cert_trusted: false,
            word_https_port: 8443,
            models_status: PanelModelsStatus::default(),
            models_ort_available: false,
            models_downloading: false,
            models_download_progress: None,
            models_download_label: None,
            styles_dir: None,
            style_filter_query: String::new(),
            csl_catalog_query: String::new(),
            csl_catalog_results: Vec::new(),
            csl_catalog_loading: false,
            csl_catalog_error: None,
            csl_installing_id: None,
            status_message: None,
            busy: false,
        }
    }
}

impl SettingsModalState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Opens the settings modal initialized with the current settings snapshot and backups list.
    pub fn open_with(&mut self, mut settings: AppSettingsData, backups: Vec<BackupEntry>) {
        let defaults = default_highlight_labels();
        for (k, v) in defaults {
            settings.highlight_labels.entry(k).or_insert(v);
        }
        self.draft = settings;
        self.backups = backups;
        self.openai_key_input.clear();
        self.show_openai_key = false;
        self.status_message = None;
        self.busy = false;
        self.open = true;
    }

    #[allow(dead_code)]
    pub fn set_status(&mut self, is_error: bool, message: impl Into<String>) {
        self.status_message = Some((is_error, message.into()));
    }

    /// Renders the Settings modal when `self.open` is true.
    pub fn show(&mut self, ctx: &Context) -> Vec<ModalAction> {
        let mut actions = Vec::new();
        if !self.open {
            return actions;
        }

        let dark = ctx.global_style().visuals.dark_mode;
        let accent = accent_indigo(dark);
        let muted = muted_color(dark);
        let viewport_h = ctx.content_rect().height().max(480.0);
        let modal_w = (ctx.content_rect().width() - 60.0).clamp(480.0, 680.0);

        let modal_resp = Modal::new(Id::new("lit_settings_modal"))
            .backdrop_color(Color32::from_black_alpha(125))
            .frame(modal_card_frame(dark))
            .show(ctx, |ui| {
                ui.set_width(modal_w);

                // Header
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("Settings & Optional Integrations")
                            .size(16.0)
                            .strong(),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if icons::close_x_button(ui, 24.0, "Close").clicked() {
                            self.open = false;
                            actions.push(ModalAction::CloseModal);
                        }
                    });
                });
                ui.label(
                    RichText::new(
                        "All settings & API keys are stored locally on this machine only.",
                    )
                    .size(11.5)
                    .color(muted),
                );
                ui.separator();

                // Scrollable body
                ScrollArea::vertical()
                    .id_salt("lit_settings_body_scroll")
                    .max_height((viewport_h * 0.72).max(280.0))
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 8.0;

                        // ---- Section 1: Desktop Background & System Tray ----
                        section_card(ui, dark, "Desktop Background & System Tray", Some(if self.draft.close_to_tray { "Tray Active" } else { "Standard Close" }), |ui| {
                            ui.label(
                                RichText::new("Keep IterLit's local bridge running silently in the System Tray so the Browser Extension and Word Add-in work anytime.")
                                    .size(11.5)
                                    .color(muted),
                            );
                            ui.checkbox(
                                &mut self.draft.close_to_tray,
                                "Keep running in System Tray when window is closed",
                            );
                            ui.checkbox(
                                &mut self.draft.start_at_login,
                                "Start silently in background when I log in",
                            );
                        });

                        // ---- Section 2: Offline Automatic Figure Panel Detection Models ----
                        let models_badge = if self.models_downloading {
                            self.models_download_label
                                .clone()
                                .unwrap_or_else(|| "Downloading...".to_string())
                        } else if self.models_status.all_installed {
                            format!(
                                "Ready ({}/{})",
                                self.models_status.installed_count,
                                self.models_status.total_count.max(4)
                            )
                        } else {
                            format!(
                                "Missing ({}/{})",
                                self.models_status.installed_count,
                                self.models_status.total_count.max(4)
                            )
                        };
                        section_card(
                            ui,
                            dark,
                            "Offline Figure Panel Detection Models (Local AI)",
                            Some(models_badge.as_str()),
                            |ui| {
                                let ok_col = Color32::from_rgb(16, 185, 129);
                                let off_col = Color32::from_rgb(148, 163, 184);
                                let warn_col = Color32::from_rgb(217, 119, 6);
                                ui.label(
                                    RichText::new("Powers IterLit's automatic multi-panel figure cropping and panel-letter OCR completely offline on CPU (~100 MB download, zero API key required).")
                                        .size(11.5)
                                        .color(muted),
                                );

                                ui.horizontal_wrapped(|ui| {
                                    paint_dot(
                                        ui,
                                        if self.models_ort_available { ok_col } else { warn_col },
                                        4.0,
                                    );
                                    ui.label(
                                        RichText::new(if self.models_ort_available {
                                            "ONNX Runtime"
                                        } else {
                                            "ONNX Runtime missing"
                                        })
                                        .size(11.0)
                                        .color(if self.models_ort_available { ok_col } else { warn_col }),
                                    );
                                    ui.add_space(6.0);

                                    for f in &self.models_status.files {
                                        paint_dot(
                                            ui,
                                            if f.installed { ok_col } else { off_col },
                                            4.0,
                                        );
                                        ui.label(
                                            RichText::new(&f.display_name)
                                                .size(11.0)
                                                .color(if f.installed { ok_col } else { muted }),
                                        );
                                        ui.add_space(5.0);
                                    }
                                });

                                if self.models_downloading {
                                    ui.add_space(2.0);
                                    let frac = self.models_download_progress.unwrap_or(0.0).clamp(0.0, 1.0);
                                    let label = self
                                        .models_download_label
                                        .as_deref()
                                        .unwrap_or("Downloading AI panel models...");
                                    ui.add(
                                        egui::ProgressBar::new(frac)
                                            .text(label)
                                            .animate(true)
                                            .desired_width(ui.available_width()),
                                    );
                                }

                                ui.add_space(2.0);
                                ui.horizontal_wrapped(|ui| {
                                    let dl_label = if self.models_downloading {
                                        "Downloading..."
                                    } else if self.models_status.all_installed {
                                        "Re-download / Repair Models"
                                    } else {
                                        "Download AI Models (~100 MB)"
                                    };
                                    let dl_btn = if self.models_status.all_installed {
                                        egui::Button::new(dl_label)
                                    } else {
                                        egui::Button::new(
                                            RichText::new(dl_label)
                                                .color(Color32::WHITE)
                                                .strong(),
                                        )
                                        .fill(accent)
                                    };
                                    if ui
                                        .add_enabled(!self.models_downloading && !self.busy, dl_btn)
                                        .on_hover_text("Downloads and verifies IterLit-AI-Models.zip from GitHub Releases (models-v1)")
                                        .clicked()
                                    {
                                        actions.push(ModalAction::DownloadPanelModels);
                                    }

                                    if ui
                                        .add_enabled(
                                            !self.models_downloading && !self.busy,
                                            egui::Button::new("Import Models ZIP..."),
                                        )
                                        .on_hover_text("Install offline from a local IterLit-AI-Models.zip file")
                                        .clicked()
                                        && let Some(zip_path) = rfd::FileDialog::new()
                                            .set_title("Select IterLit-AI-Models.zip")
                                            .add_filter("ZIP Archive", &["zip"])
                                            .pick_file()
                                    {
                                        actions.push(ModalAction::InstallPanelModelsZip(zip_path));
                                    }

                                    if !self.models_status.models_dir.as_os_str().is_empty()
                                        && ui.button("Open Models Folder").clicked()
                                    {
                                        actions.push(ModalAction::OpenPath(
                                            self.models_status.models_dir.clone(),
                                        ));
                                    }
                                });
                            },
                        );

                        // ---- Section 3: AI Figure Panel Refinement (OpenAI) ----
                        let key_badge = if self.draft.openai_api_key_set {
                            let masked = if self.draft.openai_api_key_masked.is_empty() {
                                "configured"
                            } else {
                                self.draft.openai_api_key_masked.as_str()
                            };
                            format!("Active · {masked}")
                        } else {
                            "Optional · Not set".to_string()
                        };
                        section_card(
                            ui,
                            dark,
                            "AI Figure Panel Refinement (OpenAI)",
                            Some(key_badge.as_str()),
                            |ui| {
                                ui.label(
                                    RichText::new("Stored locally on this machine only (never synced). Enables optional Vision AI refinement (~$0.004/figure) for complex multi-panel figures.")
                                        .size(11.5)
                                        .color(muted),
                                );

                                // Clear step-by-step instructions for obtaining an OpenAI API key
                                let guide_bg = if dark {
                                    Color32::from_rgb(24, 32, 48)
                                } else {
                                    Color32::from_rgb(238, 242, 255)
                                };
                                let guide_border = if dark {
                                    Color32::from_rgb(55, 65, 92)
                                } else {
                                    Color32::from_rgb(199, 210, 254)
                                };
                                Frame::new()
                                    .fill(guide_bg)
                                    .stroke(Stroke::new(1.0, guide_border))
                                    .corner_radius(CornerRadius::same(6))
                                    .inner_margin(Margin::symmetric(10, 8))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.label(
                                            RichText::new("How to get an OpenAI API key (takes ~2 minutes):")
                                                .size(11.5)
                                                .strong(),
                                        );
                                        ui.label(
                                            RichText::new(
                                                "1. Sign in (or create an account) at platform.openai.com  (API accounts are separate from a ChatGPT Plus subscription).\n\
                                                 2. Open Billing and add a small prepaid credit (e.g. $5 covers ~1,200+ figures).\n\
                                                 3. Open API keys → click \"Create new secret key\" → copy the key starting with sk-...\n\
                                                 4. Paste it in the box below and click Save Settings."
                                            )
                                            .size(11.0)
                                            .color(muted),
                                        );
                                        ui.add_space(2.0);
                                        ui.horizontal_wrapped(|ui| {
                                            if ui
                                                .small_button("Open OpenAI API Keys Page ↗")
                                                .on_hover_text("https://platform.openai.com/api-keys")
                                                .clicked()
                                            {
                                                actions.push(ModalAction::OpenUrl(
                                                    "https://platform.openai.com/api-keys".to_string(),
                                                ));
                                            }
                                            if ui
                                                .small_button("Open OpenAI Billing ↗")
                                                .on_hover_text("https://platform.openai.com/settings/organization/billing")
                                                .clicked()
                                            {
                                                actions.push(ModalAction::OpenUrl(
                                                    "https://platform.openai.com/settings/organization/billing".to_string(),
                                                ));
                                            }
                                        });
                                    });

                                ui.horizontal(|ui| {
                                    let hint = if self.draft.openai_api_key_set {
                                        format!(
                                            "Saved ({}) — paste new key to replace",
                                            if self.draft.openai_api_key_masked.is_empty() {
                                                "configured"
                                            } else {
                                                self.draft.openai_api_key_masked.as_str()
                                            }
                                        )
                                    } else {
                                        "sk-...".to_string()
                                    };
                                    let key_w = (ui.available_width() - 132.0).max(160.0);
                                    ui.add(
                                        TextEdit::singleline(&mut self.openai_key_input)
                                            .password(!self.show_openai_key)
                                            .hint_text(hint)
                                            .desired_width(key_w),
                                    );
                                    if ui
                                        .button(if self.show_openai_key { "Hide" } else { "Show" })
                                        .clicked()
                                    {
                                        self.show_openai_key = !self.show_openai_key;
                                    }
                                    if self.draft.openai_api_key_set
                                        && (self.draft.openai_api_key_source == "settings"
                                            || self.draft.openai_api_key_source.is_empty())
                                        && ui
                                            .add_enabled(
                                                !self.busy,
                                                egui::Button::new(
                                                    RichText::new("Clear Key")
                                                        .color(danger_red(dark)),
                                                ),
                                            )
                                            .on_hover_text(
                                                "Remove saved OpenAI API key from local settings",
                                            )
                                            .clicked()
                                    {
                                        self.openai_key_input.clear();
                                        self.show_openai_key = false;
                                        self.draft.openai_api_key_set = false;
                                        self.draft.openai_api_key_masked.clear();
                                        self.draft.openai_api_key_source.clear();
                                        actions.push(ModalAction::SaveSettings {
                                            settings: self.draft.clone(),
                                            new_openai_key: Some(String::new()),
                                        });
                                    }
                                });
                                if self.draft.openai_api_key_source == "env" {
                                    ui.label(
                                        RichText::new("Currently using OPENAI_API_KEY from environment/.env. Saving a key here overrides it locally.")
                                            .size(11.0)
                                            .color(muted),
                                    );
                                }
                                ui.checkbox(
                                    &mut self.draft.auto_ai_refine_flagged,
                                    "Automatically refine flagged figures with AI during analysis",
                                );
                            },
                        );

                        // ---- Section 3: PDF Reading & Library Automation ----
                        section_card(ui, dark, "PDF Reading & Library Automation", None, |ui| {
                            ui.checkbox(
                                &mut self.draft.hide_preprint_banners,
                                "Hide bioRxiv / medRxiv preprint header banners (in memory only; original PDFs unchanged)",
                            );
                            ui.add_space(2.0);
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("Mouse scroll speed").size(12.5));
                                let prev_slider_w = ui.spacing().slider_width;
                                ui.spacing_mut().slider_width = 180.0;
                                ui.add(
                                    egui::Slider::new(
                                        &mut self.draft.mouse_scroll_speed,
                                        lit_core::models::MIN_MOUSE_SCROLL_SPEED
                                            ..=lit_core::models::MAX_MOUSE_SCROLL_SPEED,
                                    )
                                    .step_by(0.05)
                                    .fixed_decimals(2)
                                    .suffix("×"),
                                )
                                .on_hover_text(
                                    "Adjusts how fast mouse wheel and scroll input moves (0.25× – 4.0×; does not affect Ctrl+Scroll zoom).",
                                );
                                ui.spacing_mut().slider_width = prev_slider_w;
                                if (self.draft.mouse_scroll_speed - 1.0).abs() > 0.01
                                    && ui.small_button("Reset").clicked()
                                {
                                    self.draft.mouse_scroll_speed = 1.0;
                                }
                            });
                            ui.checkbox(
                                &mut self.draft.smooth_mouse_scroll,
                                "Smooth animation for notched mouse-wheel clicks (trackpad swipes are always direct 1:1)",
                            )
                            .on_hover_text(
                                "Trackpad scrolling always bypasses animation buffering to prevent post-release jumps. Uncheck this to also make discrete mouse-wheel clicks instant.",
                            );
                            ui.add_space(2.0);
                            ui.checkbox(
                                &mut self.draft.auto_download_on_add,
                                "Auto-download Open-Access PDFs & supplements when adding references",
                            );
                            ui.checkbox(
                                &mut self.draft.auto_rename_pdfs,
                                "Automatically rename PDFs cleanly (FirstAuthor_Year_Short_Title.pdf)",
                            );
                            ui.checkbox(
                                &mut self.draft.auto_check_duplicates,
                                "Automatically check for duplicates in the background when adding new papers",
                            );
                            ui.horizontal_wrapped(|ui| {
                                ui.checkbox(
                                    &mut self.draft.auto_check_retractions,
                                    "Automatically check new papers against Retraction Watch (lightweight online lookup)",
                                )
                                .on_hover_text(
                                    "Uses batched Crossref Retraction Watch + OpenAlex + Europe PMC lookups (zero bulk downloads) to flag retractions & expressions of concern.",
                                );
                                if ui
                                    .add_enabled(
                                        !self.busy,
                                        egui::Button::new("Check Library Now").small(),
                                    )
                                    .clicked()
                                {
                                    actions.push(ModalAction::CheckRetractionsNow);
                                }
                            });
                        });

                        // ---- Section 3b: Bibliography & Citation Styles (CSL) ----
                        let cur_style_info = get_style_info(&self.draft.default_citation_style);
                        let all_styles = list_styles();
                        let csl_badge = format!("{} styles offline", all_styles.len());
                        section_card(
                            ui,
                            dark,
                            "Bibliography & Citation Styles (CSL)",
                            Some(csl_badge.as_str()),
                            |ui| {
                                ui.label(
                                    RichText::new("Powers Quick Copy in IterLit and citations/bibliographies in Microsoft Word. Includes 80+ built-in official CSL styles offline plus 10,000+ journal styles installable on demand.")
                                        .size(11.5)
                                        .color(muted),
                                );

                                // Default style selector with filter
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(RichText::new("Default Style:").size(12.0).strong());
                                    ComboBox::from_id_salt("lit_settings_default_csl_combo")
                                        .selected_text(RichText::new(&cur_style_info.name).size(12.0))
                                        .width(265.0)
                                        .show_ui(ui, |ui| {
                                            ui.add(
                                                TextEdit::singleline(&mut self.style_filter_query)
                                                    .hint_text("Filter styles...")
                                                    .desired_width(245.0),
                                            );
                                            ui.separator();
                                            let fq = self.style_filter_query.trim().to_ascii_lowercase();
                                            let tokens: Vec<&str> = fq.split_whitespace().collect();
                                            for st in &all_styles {
                                                if !tokens.is_empty() {
                                                    let hay = format!("{} {} {}", st.name, st.id, st.category)
                                                        .to_ascii_lowercase();
                                                    if !tokens.iter().all(|t| hay.contains(t)) {
                                                        continue;
                                                    }
                                                }
                                                let tag = if st.source == "installed" {
                                                    " ★"
                                                } else {
                                                    ""
                                                };
                                                ui.selectable_value(
                                                    &mut self.draft.default_citation_style,
                                                    st.id.clone(),
                                                    format!("{}{} ({})", st.name, tag, st.category),
                                                );
                                            }
                                        });
                                    if ui
                                        .add_enabled(!self.busy, egui::Button::new("Import .csl..."))
                                        .on_hover_text("Import any custom CSL 1.0 journal style file from disk")
                                        .clicked()
                                        && let Some(path) = rfd::FileDialog::new()
                                            .set_title("Import Citation Style (.csl)")
                                            .add_filter("CSL Style", &["csl", "xml"])
                                            .pick_file()
                                    {
                                        actions.push(ModalAction::ImportCslFile {
                                            path,
                                            set_as_default: true,
                                        });
                                    }
                                    if let Some(ref sdir) = self.styles_dir
                                        && ui.button("Styles Folder").clicked()
                                    {
                                        actions.push(ModalAction::OpenPath(sdir.clone()));
                                    }
                                });

                                // Live preview card for the currently chosen style
                                let prev_bg = if dark {
                                    Color32::from_rgb(22, 28, 42)
                                } else {
                                    Color32::from_rgb(241, 245, 249)
                                };
                                Frame::new()
                                    .fill(prev_bg)
                                    .corner_radius(CornerRadius::same(6))
                                    .inner_margin(Margin::symmetric(8, 6))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.label(
                                            RichText::new(format!(
                                                "In-text: {}",
                                                cur_style_info.example_intext
                                            ))
                                            .size(11.5)
                                            .color(accent),
                                        );
                                        ui.label(
                                            RichText::new(&cur_style_info.example_bib)
                                                .size(11.0)
                                                .color(muted),
                                        );
                                    });

                                // Online 10,000+ CSL Repository Search
                                ui.add_space(2.0);
                                ui.label(
                                    RichText::new("Install Additional Journal Styles (10,000+ Official CSL Repository)")
                                        .size(11.5)
                                        .strong(),
                                );
                                ui.horizontal(|ui| {
                                    let q_w = (ui.available_width() - 92.0).max(160.0);
                                    let resp = ui.add(
                                        TextEdit::singleline(&mut self.csl_catalog_query)
                                            .hint_text("Search e.g. Nature Genetics, Neuron, JACS, NEJM, BMJ...")
                                            .desired_width(q_w),
                                    );
                                    let enter_pressed = resp.lost_focus()
                                        && ui.input(|i| i.key_pressed(Key::Enter));
                                    let can_search = !self.csl_catalog_loading
                                        && !self.csl_catalog_query.trim().is_empty();
                                    if (enter_pressed && can_search)
                                        || ui
                                            .add_enabled(
                                                can_search,
                                                egui::Button::new(if self.csl_catalog_loading {
                                                    "Searching..."
                                                } else {
                                                    "Search"
                                                }),
                                            )
                                            .clicked()
                                    {
                                        self.csl_catalog_loading = true;
                                        self.csl_catalog_error = None;
                                        actions.push(ModalAction::SearchCslCatalog {
                                            query: self.csl_catalog_query.trim().to_string(),
                                            for_sidebar: false,
                                        });
                                    }
                                });

                                if let Some(ref err) = self.csl_catalog_error {
                                    ui.label(
                                        RichText::new(err)
                                            .size(11.0)
                                            .color(danger_red(dark)),
                                    );
                                } else if !self.csl_catalog_results.is_empty() {
                                    ScrollArea::vertical()
                                        .id_salt("lit_settings_csl_catalog_scroll")
                                        .max_height(150.0)
                                        .show(ui, |ui| {
                                            ui.spacing_mut().item_spacing.y = 4.0;
                                            for entry in &self.csl_catalog_results {
                                                let installing = self
                                                    .csl_installing_id
                                                    .as_deref()
                                                    == Some(entry.id.as_str());
                                                ui.horizontal(|ui| {
                                                    ui.vertical(|ui| {
                                                        ui.label(
                                                            RichText::new(truncate_chars(
                                                                &entry.title,
                                                                56,
                                                            ))
                                                            .size(11.5)
                                                            .strong(),
                                                        );
                                                        ui.label(
                                                            RichText::new(format!(
                                                                "{}{}",
                                                                entry.category,
                                                                if entry.dependent {
                                                                    " · journal alias"
                                                                } else {
                                                                    ""
                                                                }
                                                            ))
                                                            .size(10.0)
                                                            .color(muted),
                                                        );
                                                    });
                                                    ui.with_layout(
                                                        Layout::right_to_left(Align::Center),
                                                        |ui| {
                                                            if entry.installed {
                                                                if ui.small_button("Use Default").clicked() {
                                                                    self.draft.default_citation_style =
                                                                        entry.id.clone();
                                                                }
                                                            } else if ui
                                                                .add_enabled(
                                                                    !installing && self.csl_installing_id.is_none(),
                                                                    egui::Button::new(if installing {
                                                                        "Installing..."
                                                                    } else {
                                                                        "Install"
                                                                    })
                                                                    .small(),
                                                                )
                                                                .clicked()
                                                            {
                                                                self.csl_installing_id =
                                                                    Some(entry.id.clone());
                                                                actions.push(
                                                                    ModalAction::InstallCslStyle {
                                                                        style_id: entry.id.clone(),
                                                                        set_as_default: true,
                                                                    },
                                                                );
                                                            }
                                                        },
                                                    );
                                                });
                                            }
                                        });
                                }

                                // User-installed custom `.csl` styles management
                                if let Some(ref sdir) = self.styles_dir {
                                    let custom = list_installed_custom_styles(sdir);
                                    if !custom.is_empty() {
                                        ui.add_space(2.0);
                                        ui.label(
                                            RichText::new(format!(
                                                "Installed Custom Styles ({})",
                                                custom.len()
                                            ))
                                            .size(11.0)
                                            .strong()
                                            .color(muted),
                                        );
                                        for st in &custom {
                                            ui.horizontal(|ui| {
                                                ui.label(
                                                    RichText::new(truncate_chars(&st.name, 48))
                                                        .size(11.0),
                                                );
                                                ui.label(
                                                    RichText::new(format!("({})", st.category))
                                                        .size(10.5)
                                                        .color(muted),
                                                );
                                                ui.with_layout(
                                                    Layout::right_to_left(Align::Center),
                                                    |ui| {
                                                        if ui
                                                            .small_button(
                                                                RichText::new("Remove")
                                                                    .color(danger_red(dark)),
                                                            )
                                                            .clicked()
                                                        {
                                                            actions.push(
                                                                ModalAction::RemoveCslStyle {
                                                                    style_id: st.id.clone(),
                                                                },
                                                            );
                                                        }
                                                        if self.draft.default_citation_style != st.id
                                                            && ui.small_button("Use").clicked()
                                                        {
                                                            self.draft.default_citation_style =
                                                                st.id.clone();
                                                        }
                                                    },
                                                );
                                            });
                                        }
                                    }
                                }
                            },
                        );

                        // ---- Section 4: Named Highlight Colors ----
                        section_card(ui, dark, "Named Highlight Colors", None, |ui| {
                            ui.label(
                                RichText::new("Customize what each highlight color represents across the Reader, Notes drawer, and Cross-Paper Highlights Hub.")
                                    .size(11.5)
                                    .color(muted),
                            );
                            let defaults = default_highlight_labels();
                            egui::Grid::new("lit_settings_hl_grid")
                                .num_columns(2)
                                .spacing(Vec2::new(14.0, 6.0))
                                .show(ui, |ui| {
                                    for (idx, color_id) in HIGHLIGHT_COLOR_IDS.iter().enumerate() {
                                        let fallback = defaults
                                            .get(*color_id)
                                            .cloned()
                                            .unwrap_or_else(|| (*color_id).to_string());
                                        let entry = self
                                            .draft
                                            .highlight_labels
                                            .entry((*color_id).to_string())
                                            .or_insert_with(|| fallback.clone());
                                        ui.horizontal(|ui| {
                                            paint_dot(ui, highlight_color32(color_id), 6.0);
                                            ui.add(
                                                TextEdit::singleline(entry)
                                                    .hint_text(&fallback)
                                                    .desired_width(210.0),
                                            );
                                        });
                                        if idx % 2 == 1 {
                                            ui.end_row();
                                        }
                                    }
                                });
                        });

                        // ---- Section 5: Rolling Backups ----
                        let backup_badge = if self.draft.auto_backup_enabled {
                            "Daily (keep 7)"
                        } else {
                            "Off"
                        };
                        section_card(
                            ui,
                            dark,
                            "Automatic Rolling Backups",
                            Some(backup_badge),
                            |ui| {
                                ui.checkbox(
                                    &mut self.draft.auto_backup_enabled,
                                    "Automatically create daily SQLite backup snapshots (keep 7)",
                                );
                                ui.horizontal(|ui| {
                                    if ui
                                        .add_enabled(!self.busy, egui::Button::new("Backup Now"))
                                        .clicked()
                                    {
                                        actions.push(ModalAction::RunBackupNow);
                                    }
                                    if let Some(first) = self.backups.first()
                                        && let Some(parent) = PathBuf::from(&first.path).parent()
                                        && ui.button("Open Backups Folder").clicked()
                                    {
                                        actions.push(ModalAction::OpenPath(parent.to_path_buf()));
                                    }
                                });
                                if self.backups.is_empty() {
                                    ui.label(
                                        RichText::new("No backup snapshots recorded yet.")
                                            .size(11.5)
                                            .color(muted),
                                    );
                                } else {
                                    for b in self.backups.iter().take(5) {
                                        ui.horizontal(|ui| {
                                            ui.label(RichText::new(&b.filename).size(11.5).strong());
                                            ui.label(
                                                RichText::new(format!(
                                                    "· {} · {}",
                                                    format_bytes(b.size_bytes),
                                                    b.created_at
                                                ))
                                                .size(11.0)
                                                .color(muted),
                                            );
                                        });
                                    }
                                }
                            },
                        );

                        // ---- Section 6: Watched Downloads Folder ----
                        section_card(
                            ui,
                            dark,
                            "Watched Downloads Folder",
                            Some(if self.draft.watched_folder_enabled {
                                "Enabled"
                            } else {
                                "Off"
                            }),
                            |ui| {
                                ui.checkbox(
                                    &mut self.draft.watched_folder_enabled,
                                    "Watch a folder for newly downloaded PDFs",
                                );
                                ui.add_enabled_ui(self.draft.watched_folder_enabled, |ui| {
                                    ui.horizontal(|ui| {
                                        let path_w = (ui.available_width() - 250.0).max(140.0);
                                        ui.add(
                                            TextEdit::singleline(
                                                &mut self.draft.watched_folder_path,
                                            )
                                            .hint_text("e.g. C:\\Users\\You\\Downloads")
                                            .desired_width(path_w),
                                        );
                                        if ui.button("Browse...").clicked()
                                            && let Some(dir) = rfd::FileDialog::new()
                                                .set_title("Select Watched Downloads Folder")
                                                .pick_folder()
                                        {
                                            self.draft.watched_folder_path =
                                                dir.to_string_lossy().into_owned();
                                        }
                                        if ui.button("Downloads").clicked()
                                            && let Some(user_dirs) = directories::UserDirs::new()
                                            && let Some(dl) = user_dirs.download_dir()
                                        {
                                            self.draft.watched_folder_path =
                                                dl.to_string_lossy().into_owned();
                                        }
                                        let can_scan = !self.busy
                                            && !self.draft.watched_folder_path.trim().is_empty();
                                        if ui
                                            .add_enabled(can_scan, egui::Button::new("Scan Now"))
                                            .clicked()
                                        {
                                            actions.push(ModalAction::SaveSettings {
                                                settings: self.draft.clone(),
                                                new_openai_key: None,
                                            });
                                            actions.push(ModalAction::ScanWatchedNow);
                                        }
                                    });
                                });
                            },
                        );

                        // ---- Section 7: Sync-Ready Folder ----
                        section_card(
                            ui,
                            dark,
                            "Sync-Ready Folder (OneDrive / Google Drive / Syncthing / Tablet)",
                            Some(if self.draft.sync_folder_enabled {
                                "Enabled"
                            } else {
                                "Off"
                            }),
                            |ui| {
                                ui.label(
                                    RichText::new("Exports conflict-free per-paper JSON, Markdown notes, highlights, and PDFs without risking SQLite lock corruption.")
                                        .size(11.5)
                                        .color(muted),
                                );
                                ui.checkbox(
                                    &mut self.draft.sync_folder_enabled,
                                    "Enable Sync-Ready Folder",
                                );
                                ui.add_enabled_ui(self.draft.sync_folder_enabled, |ui| {
                                    ui.horizontal(|ui| {
                                        let path_w = (ui.available_width() - 165.0).max(160.0);
                                        ui.add(
                                            TextEdit::singleline(&mut self.draft.sync_folder_path)
                                                .hint_text(
                                                    "e.g. C:\\Users\\You\\OneDrive\\IterLitSync",
                                                )
                                                .desired_width(path_w),
                                        );
                                        if ui.button("Browse...").clicked()
                                            && let Some(dir) = rfd::FileDialog::new()
                                                .set_title("Select Sync Folder")
                                                .pick_folder()
                                        {
                                            self.draft.sync_folder_path =
                                                dir.to_string_lossy().into_owned();
                                        }
                                        let can_sync = !self.busy
                                            && !self.draft.sync_folder_path.trim().is_empty();
                                        if ui
                                            .add_enabled(can_sync, egui::Button::new("Sync Now"))
                                            .clicked()
                                        {
                                            actions.push(ModalAction::SaveSettings {
                                                settings: self.draft.clone(),
                                                new_openai_key: None,
                                            });
                                            actions.push(ModalAction::RunSyncNow);
                                        }
                                    });
                                });
                            },
                        );

                        // ---- Section 8: Browser Extension (Web Clipper) ----
                        section_card(
                            ui,
                            dark,
                            "Browser Extension (IterLit Web Clipper)",
                            Some(if self.draft.clipper_enabled {
                                "Enabled"
                            } else {
                                "Off"
                            }),
                            |ui| {
                                ui.checkbox(
                                    &mut self.draft.clipper_enabled,
                                    "Accept incoming clips from Chrome / Edge / Firefox Web Clipper",
                                );
                                ui.label(
                                    RichText::new("Install from the browser store (see README), or load locally:\n1. Open chrome://extensions (or edge://extensions) and enable Developer mode.\n2. Click Load unpacked and select the browser_extension folder.")
                                        .size(11.5)
                                        .color(muted),
                                );
                                if ui.button("Open Extension Folder").clicked() {
                                    let dir = self
                                        .extension_dir
                                        .clone()
                                        .unwrap_or_else(|| PathBuf::from("browser_extension"));
                                    actions.push(ModalAction::OpenPath(dir));
                                }
                            },
                        );

                        // ---- Section 9: Microsoft Word Integration ----
                        let word_all_ready = self.word_https_running
                            && self.word_manifest_registered
                            && self.word_cert_trusted;
                        let word_badge = if self.word_global_installed {
                            "Global Plugin Active".to_string()
                        } else if word_all_ready && self.word_normal_installed {
                            format!("Web Add-in Active (:{})", self.word_https_port)
                        } else if word_all_ready {
                            format!("Web Add-in Ready (:{})", self.word_https_port)
                        } else {
                            "Not installed".to_string()
                        };
                        section_card(
                            ui,
                            dark,
                            "Microsoft Word Integration",
                            Some(word_badge.as_str()),
                            |ui| {
                                let ok_col = Color32::from_rgb(16, 185, 129);
                                let off_col = Color32::from_rgb(148, 163, 184);
                                let danger_fill = if dark {
                                    Color32::from_rgb(153, 27, 27)
                                } else {
                                    Color32::from_rgb(220, 38, 38)
                                };

                                // Primary: Zotero-style Global Word STARTUP Plugin (IterLit.dotm)
                                ui.label(
                                    RichText::new("Global Word Plugin (Recommended — works on all documents & university/work accounts)")
                                        .size(12.0)
                                        .strong(),
                                );
                                ui.label(
                                    RichText::new("Adds a permanent 'IterLit' tab right next to References across every new and existing Word document. Zero Microsoft Store, zero admin rights, and zero HTTPS certificates — and removable in one click.")
                                        .size(11.5)
                                        .color(muted),
                                );

                                ui.horizontal_wrapped(|ui| {
                                    paint_dot(
                                        ui,
                                        if self.word_global_installed { ok_col } else { off_col },
                                        4.5,
                                    );
                                    let status_lbl = if self.word_global_installed {
                                        "Installed in Word STARTUP (IterLit.dotm)"
                                    } else {
                                        "Not installed in Word STARTUP"
                                    };
                                    let lbl_resp = ui.label(
                                        RichText::new(status_lbl)
                                            .size(11.5)
                                            .color(if self.word_global_installed { ok_col } else { muted }),
                                    );
                                    if !self.word_startup_dir.is_empty() {
                                        lbl_resp.on_hover_text(format!(
                                            "Word Startup folder: {}",
                                            self.word_startup_dir
                                        ));
                                    }
                                });

                                ui.add_space(2.0);
                                ui.horizontal_wrapped(|ui| {
                                    let install_label = if self.word_global_installed {
                                        "Update / Reinstall Global Plugin"
                                    } else {
                                        "Install Global Word Plugin"
                                    };
                                    let install_btn = if self.word_global_installed {
                                        egui::Button::new(install_label)
                                    } else {
                                        egui::Button::new(
                                            RichText::new(install_label)
                                                .color(Color32::WHITE)
                                                .strong(),
                                        )
                                        .fill(accent)
                                    };
                                    if ui
                                        .add_enabled(
                                            !self.busy && self.word_global_supported,
                                            install_btn,
                                        )
                                        .on_hover_text(
                                            "Copies IterLit.dotm into Microsoft Word's Startup folder so the IterLit tab appears automatically on every document.",
                                        )
                                        .clicked()
                                    {
                                        actions.push(ModalAction::InstallGlobalWordPlugin);
                                    }

                                    if self.word_global_installed {
                                        let remove_btn = egui::Button::new(
                                            RichText::new("Remove Word Plugin")
                                                .color(Color32::WHITE)
                                                .strong(),
                                        )
                                        .fill(danger_fill);
                                        if ui
                                            .add_enabled(!self.busy, remove_btn)
                                            .on_hover_text(
                                                "Cleanly deletes IterLit.dotm from Word's Startup folder so the IterLit tab is completely removed (close Word first).",
                                            )
                                            .clicked()
                                        {
                                            actions.push(ModalAction::RemoveGlobalWordPlugin);
                                        }
                                    }

                                    if self.word_normal_installed
                                        || self.word_manifest_registered
                                        || self.word_global_installed
                                    {
                                        let has_legacy = self.word_normal_installed
                                            || self.word_manifest_registered;
                                        if has_legacy
                                            && ui
                                                .add_enabled(
                                                    !self.busy,
                                                    egui::Button::new(
                                                        "Remove All Word Integrations",
                                                    ),
                                                )
                                                .on_hover_text(
                                                    "Removes IterLit.dotm, Normal.dotm entry, and Office.js manifest registration cleanly (close Word first).",
                                                )
                                                .clicked()
                                        {
                                            actions.push(ModalAction::RemoveAllWordIntegrations);
                                        }
                                    }

                                    if !self.word_startup_dir.is_empty()
                                        && ui.button("Open Word Startup Folder").clicked()
                                    {
                                        actions.push(ModalAction::OpenPath(PathBuf::from(
                                            &self.word_startup_dir,
                                        )));
                                    }
                                });

                                ui.add_space(4.0);
                                ui.collapsing(
                                    "Optional: Word Web Add-in (Taskpane / Word Online)",
                                    |ui| {
                                        ui.label(
                                            RichText::new("Alternative browser-based side panel for Word Online or local Office.js testing. Uses the exact same .docx citation format as the Global Plugin.")
                                                .size(11.0)
                                                .color(muted),
                                        );

                                        ui.horizontal_wrapped(|ui| {
                                            for (label, ok) in [
                                                ("HTTPS Bridge", self.word_https_running),
                                                ("Cert Trusted", self.word_cert_trusted),
                                                ("Word Registered", self.word_manifest_registered),
                                                ("Normal.dotm", self.word_normal_installed),
                                            ] {
                                                paint_dot(
                                                    ui,
                                                    if ok { ok_col } else { off_col },
                                                    4.0,
                                                );
                                                ui.label(
                                                    RichText::new(label)
                                                        .size(11.0)
                                                        .color(if ok { ok_col } else { muted }),
                                                );
                                                ui.add_space(5.0);
                                            }
                                        });

                                        ui.add_space(2.0);
                                        ui.horizontal_wrapped(|ui| {
                                            let setup_label = if word_all_ready
                                                && self.word_normal_installed
                                            {
                                                "Re-run Web Add-in Setup"
                                            } else {
                                                "Set Up Web Add-in"
                                            };
                                            if ui
                                                .add_enabled(
                                                    !self.busy,
                                                    egui::Button::new(setup_label),
                                                )
                                                .clicked()
                                            {
                                                actions.push(ModalAction::RunOneClickWordSetup);
                                            }

                                            if self.word_normal_installed {
                                                if ui
                                                    .add_enabled(
                                                        !self.busy,
                                                        egui::Button::new("Remove from Normal.dotm"),
                                                    )
                                                    .clicked()
                                                {
                                                    actions.push(ModalAction::RemoveNormalTemplate);
                                                }
                                            } else if ui
                                                .add_enabled(
                                                    !self.busy,
                                                    egui::Button::new("Install in Normal.dotm"),
                                                )
                                                .clicked()
                                            {
                                                actions.push(ModalAction::InstallNormalTemplate);
                                            }

                                            if ui
                                                .add_enabled(
                                                    !self.busy,
                                                    egui::Button::new("Open Starter .docx"),
                                                )
                                                .clicked()
                                            {
                                                actions.push(ModalAction::OpenStarterDoc);
                                            }

                                            if ui
                                                .add_enabled(
                                                    !self.busy,
                                                    egui::Button::new("Enable Existing .docx..."),
                                                )
                                                .clicked()
                                                && let Some(path) = rfd::FileDialog::new()
                                                    .set_title("Select Word Manuscript (.docx)")
                                                    .add_filter("Word Document", &["docx"])
                                                    .pick_file()
                                            {
                                                actions.push(ModalAction::EnableDocxFile(path));
                                            }

                                            if ui.button("Open Word Add-in Folder").clicked() {
                                                let dir = self
                                                    .word_addin_dir
                                                    .clone()
                                                    .unwrap_or_else(|| PathBuf::from("word_addin"));
                                                actions.push(ModalAction::OpenPath(dir));
                                            }
                                        });
                                    },
                                );
                            },
                        );
                    });

                // Status feedback banner
                if let Some((is_err, text)) = &self.status_message {
                    ui.add_space(6.0);
                    status_alert(ui, dark, *is_err, text);
                }

                ui.add_space(6.0);
                ui.separator();
                ui.add_space(4.0);

                // Footer
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let save_btn = egui::Button::new(
                            RichText::new("Save Settings")
                                .color(Color32::WHITE)
                                .strong(),
                        )
                        .fill(accent);
                        if ui.add_enabled(!self.busy, save_btn).clicked() {
                            let key_trimmed = self.openai_key_input.trim().to_string();
                            let new_openai_key = if key_trimmed.is_empty() {
                                None
                            } else {
                                Some(key_trimmed)
                            };
                            self.openai_key_input.clear();
                            self.show_openai_key = false;
                            actions.push(ModalAction::SaveSettings {
                                settings: self.draft.clone(),
                                new_openai_key,
                            });
                        }
                        if ui.button("Close").clicked() {
                            self.open = false;
                            actions.push(ModalAction::CloseModal);
                        }
                    });
                });
            });

        if modal_resp.should_close() {
            self.open = false;
            actions.push(ModalAction::CloseModal);
        }

        actions
    }
}

/* ==================== 2. BIBTEX / RIS / LIBRARY MIGRATION MODAL ==================== */

/// State for the BibTeX / RIS / Mendeley / Zotero library import modal.
#[derive(Debug, Clone)]
pub struct ImportModalState {
    pub open: bool,
    pub guide_tab: u8, // 0 = Zotero, 1 = Mendeley, 2 = EndNote / Folder of PDFs
    pub filename: String,
    pub bib_source_dir: Option<PathBuf>,
    pub pdf_search_dir: Option<PathBuf>,
    pub import_embedded_annotations: bool,
    pub raw_content: String,
    pub status_message: Option<(bool, String)>,
    pub busy: bool,
}

impl Default for ImportModalState {
    fn default() -> Self {
        Self {
            open: false,
            guide_tab: 0,
            filename: String::new(),
            bib_source_dir: None,
            pdf_search_dir: None,
            import_embedded_annotations: true,
            raw_content: String::new(),
            status_message: None,
            busy: false,
        }
    }
}

impl ImportModalState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn open_fresh(&mut self) {
        self.filename.clear();
        self.bib_source_dir = None;
        self.pdf_search_dir = None;
        self.import_embedded_annotations = true;
        self.raw_content.clear();
        self.status_message = None;
        self.busy = false;
        self.open = true;
    }

    #[allow(dead_code)]
    pub fn set_status(&mut self, is_error: bool, message: impl Into<String>) {
        self.status_message = Some((is_error, message.into()));
    }

    /// Estimates the number of BibTeX or RIS reference entries in `content` and detects format.
    pub fn preview_entry_count(content: &str) -> (usize, &'static str) {
        let trimmed = content.trim();
        if trimmed.is_empty() {
            return (0, "Empty");
        }
        let ris_count = trimmed
            .lines()
            .filter(|l| {
                let t = l.trim_start();
                t.starts_with("TY  -") || t.starts_with("TY -")
            })
            .count();
        let bib_count = trimmed
            .lines()
            .filter(|l| {
                let t = l.trim_start();
                t.starts_with('@')
                    && t.contains('{')
                    && !t.to_ascii_lowercase().starts_with("@comment")
                    && !t.to_ascii_lowercase().starts_with("@string")
                    && !t.to_ascii_lowercase().starts_with("@preamble")
            })
            .count();

        if ris_count > 0 && ris_count >= bib_count {
            (ris_count, "RIS")
        } else if bib_count > 0 {
            (bib_count, "BibTeX")
        } else {
            (0, "Unknown format")
        }
    }

    pub fn show(&mut self, ctx: &Context) -> Vec<ModalAction> {
        let mut actions = Vec::new();
        if !self.open {
            return actions;
        }

        let dark = ctx.global_style().visuals.dark_mode;
        let accent = accent_indigo(dark);
        let muted = muted_color(dark);
        let viewport_h = ctx.content_rect().height().max(480.0);
        let modal_w = (ctx.content_rect().width() - 60.0).clamp(500.0, 660.0);

        let modal_resp = Modal::new(Id::new("lit_import_modal"))
            .backdrop_color(Color32::from_black_alpha(125))
            .frame(modal_card_frame(dark))
            .show(ctx, |ui| {
                ui.set_width(modal_w);

                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("Import Library (Zotero, Mendeley, BibTeX, RIS & PDFs)")
                            .size(15.5)
                            .strong(),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if icons::close_x_button(ui, 24.0, "Close").clicked() {
                            self.open = false;
                            actions.push(ModalAction::CloseModal);
                        }
                    });
                });
                ui.label(
                    RichText::new("Bring over your references, PDFs, and existing PDF highlights/notes cleanly. Duplicates are skipped automatically (and missing PDFs are attached to existing references).")
                        .size(11.5)
                        .color(muted),
                );
                ui.separator();

                ScrollArea::vertical()
                    .id_salt("lit_import_modal_body")
                    .max_height((viewport_h * 0.72).max(320.0))
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 7.0;

                        // ---- Tabbed Migration Guide ----
                        let guide_bg = if dark {
                            Color32::from_rgb(24, 32, 48)
                        } else {
                            Color32::from_rgb(241, 245, 249)
                        };
                        let guide_border = if dark {
                            Color32::from_rgb(55, 65, 92)
                        } else {
                            Color32::from_rgb(203, 213, 225)
                        };
                        Frame::new()
                            .fill(guide_bg)
                            .stroke(Stroke::new(1.0, guide_border))
                            .corner_radius(CornerRadius::same(7))
                            .inner_margin(Margin::symmetric(10, 8))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(RichText::new("Migration guide:").size(11.5).strong());
                                    for (idx, label) in [
                                        (0u8, "From Zotero"),
                                        (1u8, "From Mendeley"),
                                        (2u8, "EndNote / PDF Folder"),
                                    ] {
                                        let active = self.guide_tab == idx;
                                        let btn = if active {
                                            egui::Button::new(
                                                RichText::new(label).size(11.0).color(Color32::WHITE).strong(),
                                            )
                                            .fill(accent)
                                        } else {
                                            egui::Button::new(RichText::new(label).size(11.0))
                                        };
                                        if ui.add(btn).clicked() {
                                            self.guide_tab = idx;
                                        }
                                    }
                                });
                                ui.add_space(2.0);
                                let guide_text = match self.guide_tab {
                                    0 => "1. In Zotero: File → Export Library… → choose BibTeX (or RIS).\n\
                                          2. Check \"Export Files\" so Zotero exports your PDFs (with annotations included!) into a sibling files/ folder.\n\
                                          3. Click \"Choose .bib / .ris File…\" below — IterLit automatically finds every PDF inside files/ and imports embedded highlights & notes.\n\
                                          Tip: If your PDFs live in Zotero's storage/ folder instead, pick that folder under \"Optional PDFs Folder\" below.",
                                    1 => "1. Export references: select all papers in Mendeley → Export → BibTeX (.bib).\n\
                                          2. Export PDFs (with annotations!): in Mendeley Reference Manager, select papers → Export → \"PDFs with annotations\" into a folder (or use your existing Mendeley Desktop PDFs folder).\n\
                                          3. Pick your .bib file AND select that PDFs folder under \"Optional PDFs Folder\" below — IterLit matches each PDF to its reference and imports embedded highlights & notes automatically.\n\
                                          Tip: You can also skip BibTeX and click \"Import Folder of PDFs…\" directly!",
                                    _ => "1. Export .ris or .bib from EndNote / Papers / ReadCube and pick it below (optionally selecting your PDFs folder too).\n\
                                          2. Or skip reference files completely and click \"Import Folder of PDFs…\" — IterLit recursively imports every PDF, extracts embedded PDF highlights/notes, and looks up full DOI/CrossRef/OpenAlex metadata automatically.",
                                };
                                ui.label(RichText::new(guide_text).size(11.0).color(muted));
                            });

                        // ---- Option A: Direct Folder of PDFs Import ----
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new("Option 1 — Import a folder of PDFs directly:").size(12.0).strong());
                            if ui
                                .add_enabled(
                                    !self.busy,
                                    egui::Button::new("Import Folder of PDFs..."),
                                )
                                .on_hover_text("Recursively imports all PDFs (including annotated Mendeley/Zotero PDFs) and looks up metadata automatically")
                                .clicked()
                                && let Some(dir) = rfd::FileDialog::new()
                                    .set_title("Select Folder Containing PDFs (e.g. Mendeley or Zotero PDFs)")
                                    .pick_folder()
                            {
                                self.busy = true;
                                self.status_message = Some((
                                    false,
                                    format!("Scanning {} for PDFs...", dir.display()),
                                ));
                                actions.push(ModalAction::ImportPdfFolder {
                                    folder: dir,
                                    import_embedded_annotations: self.import_embedded_annotations,
                                });
                            }
                        });

                        ui.separator();

                        // ---- Option B: BibTeX / RIS + Optional External PDFs Folder ----
                        ui.label(
                            RichText::new("Option 2 — Import BibTeX / RIS (plus optional PDFs folder):")
                                .size(12.0)
                                .strong(),
                        );

                        // File picker row
                        ui.horizontal_wrapped(|ui| {
                            if ui
                                .add_enabled(
                                    !self.busy,
                                    egui::Button::new(
                                        RichText::new("Choose .bib / .ris File...").color(Color32::WHITE),
                                    )
                                    .fill(accent),
                                )
                                .clicked()
                                && let Some(path) = rfd::FileDialog::new()
                                    .set_title("Select BibTeX or RIS File")
                                    .add_filter("References", &["bib", "ris", "txt"])
                                    .pick_file()
                            {
                                match std::fs::read_to_string(&path) {
                                    Ok(text) => {
                                        self.filename = path
                                            .file_name()
                                            .map(|s| s.to_string_lossy().into_owned())
                                            .unwrap_or_else(|| "import.bib".to_string());
                                        self.bib_source_dir = path.parent().map(PathBuf::from);
                                        self.raw_content = text;
                                        self.status_message = None;
                                    }
                                    Err(err) => {
                                        self.status_message =
                                            Some((true, format!("Could not read file: {err}")));
                                    }
                                }
                            }

                            if !self.filename.is_empty() {
                                ui.label(RichText::new(&self.filename).strong().size(12.0));
                            }
                            if !self.raw_content.is_empty() && ui.small_button("Clear").clicked() {
                                self.filename.clear();
                                self.bib_source_dir = None;
                                self.raw_content.clear();
                                self.status_message = None;
                            }
                        });

                        // Optional PDFs folder row
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new("Optional PDFs Folder:").size(11.5).strong());
                            if ui
                                .add_enabled(!self.busy, egui::Button::new("Select PDFs Folder..."))
                                .on_hover_text(
                                    "Pick your Mendeley exported PDFs folder, Zotero storage/ folder, or any folder of PDFs to automatically match & attach to references.",
                                )
                                .clicked()
                                && let Some(dir) = rfd::FileDialog::new()
                                    .set_title("Select Folder Containing Your Mendeley / Zotero PDFs")
                                    .pick_folder()
                            {
                                self.pdf_search_dir = Some(dir);
                            }
                            if let Some(ref pdir) = self.pdf_search_dir {
                                ui.label(
                                    RichText::new(pdir.to_string_lossy())
                                        .size(11.0)
                                        .color(Color32::from_rgb(16, 185, 129)),
                                );
                                if ui.small_button("Clear").clicked() {
                                    self.pdf_search_dir = None;
                                }
                            } else {
                                ui.label(
                                    RichText::new("(Auto-checks sibling files/ folder & paths in .bib/.ris)")
                                        .size(11.0)
                                        .color(muted),
                                );
                            }
                        });

                        ui.checkbox(
                            &mut self.import_embedded_annotations,
                            "Import embedded PDF highlights & sticky notes (from Mendeley / Zotero / Acrobat) into IterLit Notes",
                        );

                        ui.label(
                            RichText::new("Or paste BibTeX / RIS text directly:")
                                .size(11.5)
                                .color(muted),
                        );

                        ScrollArea::vertical()
                            .id_salt("lit_import_raw_scroll")
                            .max_height(155.0)
                            .show(ui, |ui| {
                                ui.add(
                                    TextEdit::multiline(&mut self.raw_content)
                                        .code_editor()
                                        .hint_text("@article{smith2024,\n  title = {...},\n  author = {...},\n  year = {2024}\n}")
                                        .desired_rows(7)
                                        .desired_width(f32::INFINITY),
                                );
                            });

                        let (preview_count, format_label) =
                            Self::preview_entry_count(&self.raw_content);
                        if !self.raw_content.trim().is_empty() {
                            let preview_col = if preview_count > 0 {
                                Color32::from_rgb(5, 150, 105)
                            } else {
                                Color32::from_rgb(217, 119, 6)
                            };
                            ui.label(
                                RichText::new(format!(
                                    "Preview: detected {preview_count} reference{} ({format_label})",
                                    if preview_count == 1 { "" } else { "s" }
                                ))
                                .size(12.0)
                                .strong()
                                .color(preview_col),
                            );
                        }
                    });

                if let Some((is_err, text)) = &self.status_message {
                    ui.add_space(4.0);
                    status_alert(ui, dark, *is_err, text);
                }

                ui.add_space(6.0);
                ui.separator();
                ui.add_space(4.0);

                let (preview_count, format_label) = Self::preview_entry_count(&self.raw_content);
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let can_import = !self.busy && !self.raw_content.trim().is_empty();
                        let import_btn = egui::Button::new(
                            RichText::new(if self.busy {
                                "Importing..."
                            } else if preview_count > 0 {
                                "Import References & PDFs"
                            } else {
                                "Import"
                            })
                            .color(Color32::WHITE)
                            .strong(),
                        )
                        .fill(accent);
                        if ui.add_enabled(can_import, import_btn).clicked() {
                            let fname = if !self.filename.is_empty() {
                                self.filename.clone()
                            } else if format_label == "RIS" {
                                "pasted_references.ris".to_string()
                            } else {
                                "pasted_references.bib".to_string()
                            };
                            self.busy = true;
                            actions.push(ModalAction::ImportReferencesFile {
                                filename: fname,
                                content: self.raw_content.clone(),
                                bib_source_dir: self.bib_source_dir.clone(),
                                pdf_search_dir: self.pdf_search_dir.clone(),
                                import_embedded_annotations: self.import_embedded_annotations,
                            });
                        }
                        if ui.button("Close").clicked() {
                            self.open = false;
                            actions.push(ModalAction::CloseModal);
                        }
                    });
                });
            });

        if modal_resp.should_close() {
            self.open = false;
            actions.push(ModalAction::CloseModal);
        }

        actions
    }
}

/* ==================== 3. DUPLICATE DETECTOR & MERGER MODAL ==================== */

/// State for the Duplicate Papers detector & merger modal.
#[derive(Debug, Clone, Default)]
pub struct DuplicatesModalState {
    pub open: bool,
    pub groups: Vec<DuplicateGroupItem>,
    pub keep_by_group: BTreeMap<usize, String>,
    pub confirm_delete_id: Option<String>,
    pub confirm_delete_pdf_only_id: Option<String>,
    pub loading: bool,
    pub status_message: Option<(bool, String)>,
}

impl DuplicatesModalState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn open_loading(&mut self) {
        self.open = true;
        self.loading = true;
        self.groups.clear();
        self.keep_by_group.clear();
        self.confirm_delete_id = None;
        self.confirm_delete_pdf_only_id = None;
        self.status_message = None;
    }

    pub fn set_groups(&mut self, groups: Vec<DuplicateGroupItem>) {
        self.keep_by_group.clear();
        self.confirm_delete_id = None;
        self.confirm_delete_pdf_only_id = None;
        for (idx, g) in groups.iter().enumerate() {
            if let Some(first) = g.papers.first() {
                self.keep_by_group.insert(idx, first.paper_id.clone());
            }
        }
        self.groups = groups;
        self.loading = false;
    }

    #[allow(dead_code)]
    pub fn set_status(&mut self, is_error: bool, message: impl Into<String>) {
        self.status_message = Some((is_error, message.into()));
    }

    /// Builds the `(keep_id, merge_ids)` batch for all duplicate groups according to each group's
    /// currently selected Keep record, skipping any group with fewer than two entries.
    pub fn build_merge_all_batch(&self) -> Vec<(String, Vec<String>)> {
        let mut pairs = Vec::new();
        for (idx, group) in self.groups.iter().enumerate() {
            let keep_id = self
                .keep_by_group
                .get(&idx)
                .filter(|id| group.papers.iter().any(|p| p.paper_id.as_str() == id.as_str()))
                .cloned()
                .or_else(|| group.papers.first().map(|p| p.paper_id.clone()))
                .unwrap_or_default();
            if keep_id.is_empty() {
                continue;
            }
            let merge_ids: Vec<String> = group
                .papers
                .iter()
                .filter(|p| p.paper_id != keep_id)
                .map(|p| p.paper_id.clone())
                .collect();
            if !merge_ids.is_empty() {
                pairs.push((keep_id, merge_ids));
            }
        }
        pairs
    }

    pub fn show(&mut self, ctx: &Context) -> Vec<ModalAction> {
        let mut actions = Vec::new();
        if !self.open {
            return actions;
        }

        let dark = ctx.global_style().visuals.dark_mode;
        let accent = accent_indigo(dark);
        let muted = muted_color(dark);
        let viewport_h = ctx.content_rect().height().max(480.0);
        let modal_w = (ctx.content_rect().width() - 60.0).clamp(500.0, 680.0);

        let modal_resp = Modal::new(Id::new("lit_duplicates_modal"))
            .backdrop_color(Color32::from_black_alpha(125))
            .frame(modal_card_frame(dark))
            .show(ctx, |ui| {
                ui.set_width(modal_w);

                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("Find & Merge Duplicate Papers")
                            .size(15.5)
                            .strong(),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if icons::close_x_button(ui, 24.0, "Close").clicked() {
                            self.open = false;
                            actions.push(ModalAction::CloseModal);
                        }
                    });
                });
                ui.label(
                    RichText::new("Choose the primary record to Keep to merge metadata, notes & PDFs safely, or delete unwanted duplicate entries / PDF files directly.")
                        .size(11.5)
                        .color(muted),
                );
                ui.separator();

                if let Some((is_err, text)) = &self.status_message {
                    ui.add_space(4.0);
                    status_alert(ui, dark, *is_err, text);
                }

                ui.add_space(6.0);

                if self.loading {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Scanning library for duplicate papers...");
                    });
                } else if self.groups.is_empty() {
                    Frame::new()
                        .fill(Color32::from_rgb(5, 150, 105).gamma_multiply(0.12))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::same(16))
                        .show(ui, |ui| {
                            ui.vertical_centered(|ui| {
                                ui.horizontal(|ui| {
                                    icons::draw_icon(
                                        ui,
                                        Icon::CheckCircle,
                                        15.0,
                                        Color32::from_rgb(5, 150, 105),
                                    );
                                    ui.label(
                                        RichText::new("No duplicate papers detected in your library!")
                                            .size(13.5)
                                            .strong()
                                            .color(Color32::from_rgb(5, 150, 105)),
                                    );
                                });
                            });
                        });
                } else {
                    ScrollArea::vertical()
                        .id_salt("lit_duplicates_list_scroll")
                        .max_height((viewport_h * 0.65).max(260.0))
                        .show(ui, |ui| {
                            for (idx, group) in self.groups.iter().enumerate() {
                                let chosen_keep = self
                                    .keep_by_group
                                    .get(&idx)
                                    .cloned()
                                    .or_else(|| group.papers.first().map(|p| p.paper_id.clone()))
                                    .unwrap_or_default();

                                Frame::group(ui.style())
                                    .corner_radius(CornerRadius::same(7))
                                    .inner_margin(Margin::same(10))
                                    .show(ui, |ui| {
                                        ui.horizontal(|ui| {
                                            let pct = (group.similarity * 100.0).round() as i32;
                                            Frame::new()
                                                .fill(accent.gamma_multiply(0.18))
                                                .corner_radius(CornerRadius::same(10))
                                                .inner_margin(Margin::symmetric(8, 2))
                                                .show(ui, |ui| {
                                                    ui.label(
                                                        RichText::new(format!(
                                                            "{} ({pct}%)",
                                                            group.reason
                                                        ))
                                                        .size(11.5)
                                                        .strong()
                                                        .color(accent),
                                                    );
                                                });

                                            ui.with_layout(
                                                Layout::right_to_left(Align::Center),
                                                |ui| {
                                                    let merge_btn = egui::Button::new(
                                                        RichText::new(format!(
                                                            "Merge {} entries",
                                                            group.papers.len()
                                                        ))
                                                        .color(Color32::WHITE)
                                                        .size(12.0),
                                                    )
                                                    .fill(accent);
                                                    if ui.add(merge_btn).clicked()
                                                        && !chosen_keep.is_empty()
                                                    {
                                                        let merge_ids: Vec<String> = group
                                                            .papers
                                                            .iter()
                                                            .filter(|p| p.paper_id != chosen_keep)
                                                            .map(|p| p.paper_id.clone())
                                                            .collect();
                                                        if !merge_ids.is_empty() {
                                                            actions.push(
                                                                ModalAction::MergeDuplicates {
                                                                    keep_id: chosen_keep.clone(),
                                                                    merge_ids,
                                                                },
                                                            );
                                                        }
                                                    }
                                                },
                                            );
                                        });

                                        ui.add_space(6.0);
                                        for p in &group.papers {
                                            let is_keep = chosen_keep == p.paper_id;
                                            let row_fill = if is_keep {
                                                accent.gamma_multiply(0.10)
                                            } else {
                                                Color32::TRANSPARENT
                                            };
                                            Frame::new()
                                                .fill(row_fill)
                                                .corner_radius(CornerRadius::same(5))
                                                .inner_margin(Margin::symmetric(6, 4))
                                                .show(ui, |ui| {
                                                    ui.horizontal(|ui| {
                                                        if ui.radio(is_keep, "").clicked() {
                                                            self.keep_by_group
                                                                .insert(idx, p.paper_id.clone());
                                                        }
                                                        ui.vertical(|ui| {
                                                            ui.horizontal(|ui| {
                                                                ui.label(
                                                                    RichText::new(&p.title)
                                                                        .size(12.5)
                                                                        .strong(),
                                                                );
                                                                if is_keep {
                                                                    Frame::new()
                                                                        .fill(accent)
                                                                        .corner_radius(
                                                                            CornerRadius::same(8),
                                                                        )
                                                                        .inner_margin(
                                                                            Margin::symmetric(6, 1),
                                                                        )
                                                                        .show(ui, |ui| {
                                                                            ui.label(
                                                                                RichText::new(
                                                                                    "Keep",
                                                                                )
                                                                                .size(10.0)
                                                                                .color(
                                                                                    Color32::WHITE,
                                                                                )
                                                                                .strong(),
                                                                            );
                                                                        });
                                                                }
                                                            });
                                                            let mut meta_parts = Vec::new();
                                                            if p.has_pdf {
                                                                meta_parts.push(format!(
                                                                    "PDF: {}",
                                                                    p.filename
                                                                ));
                                                            } else {
                                                                meta_parts
                                                                    .push("No PDF".to_string());
                                                            }
                                                            if !p.journal.trim().is_empty() {
                                                                meta_parts.push(
                                                                    p.journal.trim().to_string(),
                                                                );
                                                            }
                                                            if let Some(y) = p.year {
                                                                meta_parts.push(y.to_string());
                                                            }
                                                            if let Some(doi) = &p.doi
                                                                && !doi.is_empty()
                                                            {
                                                                meta_parts
                                                                    .push(format!("DOI {doi}"));
                                                            }
                                                            if p.annotation_count > 0 {
                                                                meta_parts.push(format!(
                                                                    "{} highlights/notes",
                                                                    p.annotation_count
                                                                ));
                                                            }
                                                            if !p.tags.is_empty() {
                                                                meta_parts
                                                                    .push(p.tags.join(", "));
                                                            }
                                                            ui.label(
                                                                RichText::new(
                                                                    meta_parts.join(" · "),
                                                                )
                                                                .size(11.0)
                                                                .color(muted),
                                                            );
                                                        });

                                                        // Right-aligned direct Delete Entry / Delete PDF controls
                                                        ui.with_layout(
                                                            Layout::right_to_left(Align::Center),
                                                            |ui| {
                                                                let red = danger_red(dark);
                                                                let amber = Color32::from_rgb(217, 119, 6);
                                                                let is_confirm_del = self
                                                                    .confirm_delete_id
                                                                    .as_deref()
                                                                    == Some(p.paper_id.as_str());
                                                                let is_confirm_pdf = self
                                                                    .confirm_delete_pdf_only_id
                                                                    .as_deref()
                                                                    == Some(p.paper_id.as_str());

                                                                if is_confirm_del {
                                                                    if ui.small_button("Cancel").clicked() {
                                                                        self.confirm_delete_id = None;
                                                                    }
                                                                    let confirm_lbl = if p.has_pdf {
                                                                        "Delete + PDF"
                                                                    } else {
                                                                        "Delete Entry"
                                                                    };
                                                                    let cbtn = egui::Button::new(
                                                                        RichText::new(confirm_lbl)
                                                                            .size(10.5)
                                                                            .color(Color32::WHITE)
                                                                            .strong(),
                                                                    )
                                                                    .fill(Color32::from_rgb(220, 38, 38))
                                                                    .small();
                                                                    if ui.add(cbtn).clicked() {
                                                                        self.confirm_delete_id = None;
                                                                        actions.push(
                                                                            ModalAction::DeleteDuplicatePaper {
                                                                                paper_id: p.paper_id.clone(),
                                                                                delete_reference: true,
                                                                            },
                                                                        );
                                                                    }
                                                                } else if is_confirm_pdf {
                                                                    if ui.small_button("Cancel").clicked() {
                                                                        self.confirm_delete_pdf_only_id = None;
                                                                    }
                                                                    let cbtn = egui::Button::new(
                                                                        RichText::new("Confirm PDF Delete")
                                                                            .size(10.5)
                                                                            .color(Color32::WHITE)
                                                                            .strong(),
                                                                    )
                                                                    .fill(amber)
                                                                    .small();
                                                                    if ui.add(cbtn).clicked() {
                                                                        self.confirm_delete_pdf_only_id = None;
                                                                        actions.push(
                                                                            ModalAction::DeleteDuplicatePaper {
                                                                                paper_id: p.paper_id.clone(),
                                                                                delete_reference: false,
                                                                            },
                                                                        );
                                                                    }
                                                                } else {
                                                                    let del_btn = egui::Button::new(
                                                                        RichText::new("Delete")
                                                                            .size(10.5)
                                                                            .color(red),
                                                                    )
                                                                    .stroke(Stroke::new(
                                                                        1.0,
                                                                        red.gamma_multiply(0.45),
                                                                    ))
                                                                    .small();
                                                                    if ui
                                                                        .add(del_btn)
                                                                        .on_hover_text(if p.has_pdf {
                                                                            "Delete this duplicate reference and its PDF file(s) from disk"
                                                                        } else {
                                                                            "Delete this duplicate reference entry"
                                                                        })
                                                                        .clicked()
                                                                    {
                                                                        self.confirm_delete_pdf_only_id = None;
                                                                        self.confirm_delete_id =
                                                                            Some(p.paper_id.clone());
                                                                    }
                                                                    if p.has_pdf
                                                                        && ui
                                                                            .add(
                                                                                egui::Button::new(
                                                                                    RichText::new("Delete PDF")
                                                                                        .size(10.5)
                                                                                        .color(amber),
                                                                                )
                                                                                .stroke(Stroke::new(
                                                                                    1.0,
                                                                                    amber.gamma_multiply(0.45),
                                                                                ))
                                                                                .small(),
                                                                            )
                                                                            .on_hover_text(
                                                                                "Delete only the PDF file from disk (keeps this metadata entry)",
                                                                            )
                                                                            .clicked()
                                                                    {
                                                                        self.confirm_delete_id = None;
                                                                        self.confirm_delete_pdf_only_id =
                                                                            Some(p.paper_id.clone());
                                                                    }
                                                                }
                                                            },
                                                        );
                                                    });
                                                });
                                        }
                                    });
                                ui.add_space(6.0);
                            }
                        });
                }

                ui.add_space(6.0);
                ui.separator();
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if !self.loading && self.groups.len() >= 2 {
                            let merge_all_btn = egui::Button::new(
                                RichText::new(format!("Merge All ({} groups)", self.groups.len()))
                                    .color(Color32::WHITE)
                                    .strong(),
                            )
                            .fill(accent);
                            if ui
                                .add(merge_all_btn)
                                .on_hover_text(
                                    "Merge every duplicate group above using each group's selected Keep record",
                                )
                                .clicked()
                            {
                                let pairs = self.build_merge_all_batch();
                                if !pairs.is_empty() {
                                    actions.push(ModalAction::MergeAllDuplicates(pairs));
                                }
                            }
                        }
                        if ui.button("Close").clicked() {
                            self.open = false;
                            actions.push(ModalAction::CloseModal);
                        }
                    });
                });
            });

        if modal_resp.should_close() {
            self.open = false;
            actions.push(ModalAction::CloseModal);
        }

        actions
    }
}

/* ==================== 4. SMART COLLECTION EDITOR MODAL ==================== */

/// State for creating or editing an auto-updating Smart Collection.
#[derive(Debug, Clone)]
pub struct SmartCollectionModalState {
    pub open: bool,
    pub editing_id: Option<String>,
    pub name: String,
    pub color: String,
    pub query: String,
    pub year_min_text: String,
    pub year_max_text: String,
    pub tag: String,
    pub collection_id: String,
    pub read_status: String, // "all" | "unread" | "read"
    pub pdf_status: String,  // "all" | "has_pdf" | "no_pdf"
    pub starred_only: bool,
    pub has_notes_only: bool,
}

impl Default for SmartCollectionModalState {
    fn default() -> Self {
        Self {
            open: false,
            editing_id: None,
            name: String::new(),
            color: SMART_COLLECTION_COLORS[0].to_string(),
            query: String::new(),
            year_min_text: String::new(),
            year_max_text: String::new(),
            tag: String::new(),
            collection_id: String::new(),
            read_status: "all".to_string(),
            pdf_status: "all".to_string(),
            starred_only: false,
            has_notes_only: false,
        }
    }
}

impl SmartCollectionModalState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn open_new(&mut self) {
        *self = Self {
            open: true,
            ..Self::default()
        };
    }

    pub fn open_edit(&mut self, item: &SmartCollectionItem) {
        self.open = true;
        self.editing_id = Some(item.id.clone());
        self.name = item.name.clone();
        self.color = if item.color.is_empty() {
            SMART_COLLECTION_COLORS[0].to_string()
        } else {
            item.color.clone()
        };
        self.query = item.rules.query.clone();
        self.year_min_text = item
            .rules
            .year_min
            .map(|y| y.to_string())
            .unwrap_or_default();
        self.year_max_text = item
            .rules
            .year_max
            .map(|y| y.to_string())
            .unwrap_or_default();
        self.tag = item.rules.tag.clone();
        self.collection_id = item.rules.collection_id.clone();
        self.read_status = if item.rules.read_status.is_empty() {
            "all".to_string()
        } else {
            item.rules.read_status.clone()
        };
        self.pdf_status = if item.rules.pdf_status.is_empty() {
            "all".to_string()
        } else {
            item.rules.pdf_status.clone()
        };
        self.starred_only = item.rules.starred_only;
        self.has_notes_only = item.rules.has_notes_only;
    }

    pub fn build_rules(&self) -> SmartCollectionRules {
        SmartCollectionRules {
            query: self.query.trim().to_string(),
            year_min: self.year_min_text.trim().parse::<i32>().ok(),
            year_max: self.year_max_text.trim().parse::<i32>().ok(),
            tag: self.tag.trim().to_string(),
            collection_id: self.collection_id.clone(),
            read_status: self.read_status.clone(),
            starred_only: self.starred_only,
            pdf_status: self.pdf_status.clone(),
            has_notes_only: self.has_notes_only,
        }
    }

    pub fn show(
        &mut self,
        ctx: &Context,
        collections: &[CollectionItem],
        all_tags: &[String],
    ) -> Vec<ModalAction> {
        let mut actions = Vec::new();
        if !self.open {
            return actions;
        }

        let dark = ctx.global_style().visuals.dark_mode;
        let accent = accent_indigo(dark);
        let muted = muted_color(dark);
        let modal_w = (ctx.content_rect().width() - 60.0).clamp(420.0, 520.0);

        let modal_resp = Modal::new(Id::new("lit_smart_collection_modal"))
            .backdrop_color(Color32::from_black_alpha(125))
            .frame(modal_card_frame(dark))
            .show(ctx, |ui| {
                ui.set_width(modal_w);

                let heading = if self.editing_id.is_some() {
                    "Edit Smart Collection"
                } else {
                    "New Smart Collection"
                };
                ui.horizontal(|ui| {
                    paint_dot(ui, parse_hex_color(&self.color), 6.0);
                    ui.label(RichText::new(heading).size(15.5).strong());
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if icons::close_x_button(ui, 24.0, "Close").clicked() {
                            self.open = false;
                            actions.push(ModalAction::CloseModal);
                        }
                    });
                });
                ui.label(
                    RichText::new("Smart Collections stay automatically updated whenever papers matching these rules are added, tagged, or marked as read.")
                        .size(11.5)
                        .color(muted),
                );
                ui.separator();
                ui.add_space(6.0);

                // Name
                ui.label(RichText::new("Name").size(11.5).strong().color(muted));
                ui.add(
                    TextEdit::singleline(&mut self.name)
                        .hint_text("e.g. Unread Lineage Tracing (2023+)")
                        .desired_width(f32::INFINITY),
                );
                ui.add_space(6.0);

                // Color swatch picker
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Color:").size(11.5).strong().color(muted));
                    for hex in SMART_COLLECTION_COLORS {
                        let c = parse_hex_color(hex);
                        let selected = self.color.eq_ignore_ascii_case(hex);
                        if color_swatch_dot(ui, c, selected, 16.0).clicked() {
                            self.color = hex.to_string();
                        }
                    }
                });
                ui.add_space(6.0);

                // Query rule
                ui.label(
                    RichText::new("Keyword in Title / Authors / Journal / Abstract")
                        .size(11.5)
                        .strong()
                        .color(muted),
                );
                ui.add(
                    TextEdit::singleline(&mut self.query)
                        .hint_text("Optional keyword (e.g. CRISPR, neural crest, Nature)")
                        .desired_width(f32::INFINITY),
                );
                ui.add_space(6.0);

                // Year range + Read/PDF Status + Tag/Collection grid
                egui::Grid::new("lit_smart_rules_grid")
                    .num_columns(2)
                    .spacing(Vec2::new(14.0, 6.0))
                    .show(ui, |ui| {
                        ui.label(RichText::new("Year From").size(11.0).color(muted));
                        ui.label(RichText::new("Year To").size(11.0).color(muted));
                        ui.end_row();

                        ui.add(
                            TextEdit::singleline(&mut self.year_min_text)
                                .hint_text("e.g. 2022")
                                .desired_width(210.0),
                        );
                        ui.add(
                            TextEdit::singleline(&mut self.year_max_text)
                                .hint_text("e.g. 2026")
                                .desired_width(210.0),
                        );
                        ui.end_row();

                        ui.label(RichText::new("Read Status").size(11.0).color(muted));
                        ui.label(RichText::new("PDF Status").size(11.0).color(muted));
                        ui.end_row();

                        ComboBox::from_id_salt("lit_smart_read_status")
                            .width(210.0)
                            .selected_text(match self.read_status.as_str() {
                                "unread" => "Unread only",
                                "read" => "Read only",
                                _ => "Any",
                            })
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut self.read_status, "all".into(), "Any");
                                ui.selectable_value(
                                    &mut self.read_status,
                                    "unread".into(),
                                    "Unread only",
                                );
                                ui.selectable_value(
                                    &mut self.read_status,
                                    "read".into(),
                                    "Read only",
                                );
                            });

                        ComboBox::from_id_salt("lit_smart_pdf_status")
                            .width(210.0)
                            .selected_text(match self.pdf_status.as_str() {
                                "has_pdf" => "Has PDF",
                                "no_pdf" => "Missing PDF",
                                _ => "Any",
                            })
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut self.pdf_status, "all".into(), "Any");
                                ui.selectable_value(
                                    &mut self.pdf_status,
                                    "has_pdf".into(),
                                    "Has PDF",
                                );
                                ui.selectable_value(
                                    &mut self.pdf_status,
                                    "no_pdf".into(),
                                    "Missing PDF",
                                );
                            });
                        ui.end_row();

                        ui.label(RichText::new("Tag").size(11.0).color(muted));
                        ui.label(RichText::new("Collection").size(11.0).color(muted));
                        ui.end_row();

                        ComboBox::from_id_salt("lit_smart_tag_combo")
                            .width(210.0)
                            .selected_text(if self.tag.is_empty() {
                                "Any tag".to_string()
                            } else {
                                format!("#{}", self.tag)
                            })
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut self.tag, String::new(), "Any tag");
                                for t in all_tags {
                                    ui.selectable_value(&mut self.tag, t.clone(), format!("#{t}"));
                                }
                            });

                        let col_label = if self.collection_id.is_empty() {
                            "Any collection".to_string()
                        } else {
                            collections
                                .iter()
                                .find(|c| c.id == self.collection_id)
                                .map(|c| c.name.clone())
                                .unwrap_or_else(|| self.collection_id.clone())
                        };
                        ComboBox::from_id_salt("lit_smart_col_combo")
                            .width(210.0)
                            .selected_text(col_label)
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    &mut self.collection_id,
                                    String::new(),
                                    "Any collection",
                                );
                                for c in collections {
                                    ui.selectable_value(
                                        &mut self.collection_id,
                                        c.id.clone(),
                                        &c.name,
                                    );
                                }
                            });
                        ui.end_row();
                    });

                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.checkbox(&mut self.starred_only, "Starred only");
                    ui.add_space(12.0);
                    ui.checkbox(&mut self.has_notes_only, "Has highlights or notes");
                });

                ui.add_space(8.0);
                ui.separator();
                ui.add_space(4.0);

                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let can_save = !self.name.trim().is_empty();
                        let save_lbl = if self.editing_id.is_some() {
                            "Save Rules"
                        } else {
                            "Create Smart Collection"
                        };
                        let save_btn = egui::Button::new(
                            RichText::new(save_lbl).color(Color32::WHITE).strong(),
                        )
                        .fill(accent);
                        if ui.add_enabled(can_save, save_btn).clicked() {
                            actions.push(ModalAction::SaveSmartCollection {
                                id: self.editing_id.clone(),
                                name: self.name.trim().to_string(),
                                color: self.color.clone(),
                                rules: self.build_rules(),
                            });
                            self.open = false;
                        }
                        if ui.button("Cancel").clicked() {
                            self.open = false;
                            actions.push(ModalAction::CloseModal);
                        }
                    });
                });
            });

        if modal_resp.should_close() {
            self.open = false;
            actions.push(ModalAction::CloseModal);
        }

        actions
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

fn modal_card_frame(dark: bool) -> Frame {
    Frame::new()
        .fill(if dark {
            Color32::from_rgb(22, 26, 35)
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
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(16))
}

fn section_card(
    ui: &mut Ui,
    dark: bool,
    title: &str,
    badge: Option<&str>,
    body: impl FnOnce(&mut Ui),
) {
    let fill = if dark {
        Color32::from_rgb(29, 34, 46)
    } else {
        Color32::from_rgb(248, 250, 252)
    };
    let stroke = if dark {
        Color32::from_rgb(48, 56, 74)
    } else {
        Color32::from_rgb(226, 232, 240)
    };
    Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0, stroke))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new(title).size(13.0).strong());
                if let Some(b) = badge {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        Frame::new()
                            .fill(accent_indigo(dark).gamma_multiply(0.16))
                            .corner_radius(CornerRadius::same(8))
                            .inner_margin(Margin::symmetric(7, 1))
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new(b)
                                        .size(10.5)
                                        .strong()
                                        .color(accent_indigo(dark)),
                                );
                            });
                    });
                }
            });
            ui.add_space(4.0);
            body(ui);
        });
}

fn status_alert(ui: &mut Ui, dark: bool, is_error: bool, text: &str) {
    let col = if is_error {
        danger_red(dark)
    } else {
        Color32::from_rgb(5, 150, 105)
    };
    Frame::new()
        .fill(col.gamma_multiply(0.14))
        .stroke(Stroke::new(1.0, col.gamma_multiply(0.5)))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(10, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(text).size(12.0).color(col));
        });
}

fn highlight_color32(color: &str) -> Color32 {
    let [r, g, b] = highlight_rgb_f32(color);
    Color32::from_rgb(
        (r * 255.0).round() as u8,
        (g * 255.0).round() as u8,
        (b * 255.0).round() as u8,
    )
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
    Color32::from_rgb(14, 165, 233)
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

/* ==================== 5. MICROSOFT WORD QUICK CITE & STYLE PICKER MODAL ==================== */

/// Native Zotero-style Quick Cite & Citation Style picker opened when a user clicks
/// "Add / Edit Citation" or "Citation Style" on Microsoft Word's global IterLit ribbon tab.
#[derive(Debug, Clone)]
pub struct WordCiteModalState {
    pub open: bool,
    pub session_id: String,
    pub mode: WordPickerMode,
    pub style_id: String,
    pub active_cluster_id: Option<String>,
    pub items: Vec<WordCitationItem>,
    pub cited_order: Vec<String>,
    pub search_query: String,
    pub collection_filter: String, // "" = all, "__cited__" = cited in doc, else collection_id
    pub show_item_options: bool,
    pub just_opened: bool,
}

impl Default for WordCiteModalState {
    fn default() -> Self {
        Self {
            open: false,
            session_id: String::new(),
            mode: WordPickerMode::Cite,
            style_id: "nature".to_string(),
            active_cluster_id: None,
            items: Vec::new(),
            cited_order: Vec::new(),
            search_query: String::new(),
            collection_filter: String::new(),
            show_item_options: false,
            just_opened: false,
        }
    }
}

impl WordCiteModalState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn open_for_request(&mut self, req: WordPickerRequest) {
        self.open = true;
        self.session_id = req.session_id;
        self.mode = req.mode;
        self.style_id = if req.style_id.trim().is_empty() {
            "nature".to_string()
        } else {
            req.style_id
        };
        self.active_cluster_id = req.active_cluster_id;
        self.show_item_options = req.initial_items.iter().any(|it| {
            !it.prefix.is_empty()
                || !it.suffix.is_empty()
                || !it.locator.is_empty()
                || it.suppress_author
        });
        self.items = req.initial_items;
        self.cited_order = req.cited_paper_ids;
        self.search_query.clear();
        self.collection_filter.clear();
        self.just_opened = true;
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

    pub fn show(
        &mut self,
        ctx: &Context,
        papers: &[PaperSummary],
        collections: &[CollectionItem],
    ) -> Vec<ModalAction> {
        let mut actions = Vec::new();
        if !self.open {
            return actions;
        }

        let dark = ctx.global_style().visuals.dark_mode;
        let accent = accent_indigo(dark);
        let muted = muted_color(dark);
        let ok_col = Color32::from_rgb(16, 185, 129);
        let styles = list_styles();

        // Keyboard shortcuts: Esc cancels cleanly; Ctrl+Enter commits immediately
        let esc_pressed = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
        let ctrl_enter = ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Enter));
        if esc_pressed {
            let sid = std::mem::take(&mut self.session_id);
            self.open = false;
            if !sid.is_empty() {
                actions.push(ModalAction::CancelWordPicker { session_id: sid });
            }
            return actions;
        }

        let viewport_h = ctx.content_rect().height().max(500.0);
        let modal_w = match self.mode {
            WordPickerMode::Style => (ctx.content_rect().width() - 60.0).clamp(480.0, 620.0),
            WordPickerMode::Cite => (ctx.content_rect().width() - 60.0).clamp(560.0, 720.0),
        };

        let mut commit_cite = false;
        let mut commit_style = false;
        let mut cancel_now = false;

        let modal_resp = Modal::new(Id::new("lit_word_cite_modal"))
            .backdrop_color(Color32::from_black_alpha(135))
            .frame(modal_card_frame(dark))
            .show(ctx, |ui| {
                ui.set_width(modal_w);

                // ---- Header ----
                ui.horizontal(|ui| {
                    let heading = match self.mode {
                        WordPickerMode::Style => "Word Citation Style",
                        WordPickerMode::Cite if self.active_cluster_id.is_some() => {
                            "Edit Citation in Microsoft Word"
                        }
                        WordPickerMode::Cite => "Insert Citation into Microsoft Word",
                    };
                    ui.label(RichText::new(heading).size(15.5).strong());

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if icons::close_x_button(ui, 24.0, "Cancel (Esc)").clicked() {
                            cancel_now = true;
                        }
                        if self.mode == WordPickerMode::Cite {
                            let cur_style_name = styles
                                .iter()
                                .find(|s| s.id == self.style_id)
                                .map(|s| s.name.as_str())
                                .unwrap_or("Nature");
                            ComboBox::from_id_salt("word_cite_style_combo")
                                .selected_text(RichText::new(cur_style_name).size(11.5))
                                .width(175.0)
                                .show_ui(ui, |ui| {
                                    for st in &styles {
                                        ui.selectable_value(
                                            &mut self.style_id,
                                            st.id.clone(),
                                            format!("{} ({})", st.name, st.category),
                                        );
                                    }
                                });
                            ui.label(RichText::new("Style:").size(11.5).color(muted));
                        }
                    });
                });
                ui.separator();

                match self.mode {
                    WordPickerMode::Style => {
                        ui.label(
                            RichText::new("Choose a citation style — every citation and bibliography entry in your Word document will reformat instantly.")
                                .size(11.5)
                                .color(muted),
                        );
                        ui.add_space(4.0);

                        ScrollArea::vertical()
                            .id_salt("word_style_picker_scroll")
                            .max_height((viewport_h * 0.62).max(260.0))
                            .show(ui, |ui| {
                                ui.spacing_mut().item_spacing.y = 6.0;
                                for st in &styles {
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
                                                Color32::from_rgb(51, 65, 85)
                                            } else {
                                                Color32::from_rgb(226, 232, 240)
                                            },
                                        )
                                    };
                                    let resp = Frame::new()
                                        .fill(fill)
                                        .stroke(stroke)
                                        .corner_radius(CornerRadius::same(7))
                                        .inner_margin(Margin::symmetric(10, 7))
                                        .show(ui, |ui| {
                                            ui.set_width(ui.available_width());
                                            ui.horizontal(|ui| {
                                                ui.label(RichText::new(&st.name).strong().size(12.5));
                                                ui.label(
                                                    RichText::new(format!("· {}", st.category))
                                                        .size(11.0)
                                                        .color(muted),
                                                );
                                                ui.with_layout(
                                                    Layout::right_to_left(Align::Center),
                                                    |ui| {
                                                        ui.label(
                                                            RichText::new(&st.example_intext)
                                                                .size(11.5)
                                                                .color(accent),
                                                        );
                                                    },
                                                );
                                            });
                                            ui.label(
                                                RichText::new(&st.example_bib)
                                                    .size(10.5)
                                                    .color(muted),
                                            );
                                        })
                                        .response
                                        .interact(Sense::click());
                                    if resp.clicked() {
                                        self.style_id = st.id.clone();
                                    }
                                    if resp.double_clicked() {
                                        self.style_id = st.id.clone();
                                        commit_style = true;
                                    }
                                }
                            });

                        if ctrl_enter {
                            commit_style = true;
                        }

                        ui.add_space(6.0);
                        ui.separator();
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("Double-click a style or press Ctrl+Enter to apply")
                                    .size(11.0)
                                    .color(muted),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let apply_btn = egui::Button::new(
                                    RichText::new("Apply Style to Word")
                                        .color(Color32::WHITE)
                                        .strong(),
                                )
                                .fill(accent);
                                if ui.add(apply_btn).clicked() {
                                    commit_style = true;
                                }
                                if ui.button("Cancel").clicked() {
                                    cancel_now = true;
                                }
                            });
                        });
                    }
                    WordPickerMode::Cite => {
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

                        // ---- Selected Cluster Card ----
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
                            .inner_margin(Margin::symmetric(10, 7))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(format!(
                                            "Selected for citation ({})",
                                            self.items.len()
                                        ))
                                        .size(12.0)
                                        .strong(),
                                    );
                                    if !self.items.is_empty() {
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
                                                    .size(11.5)
                                                    .strong()
                                                    .color(accent),
                                            );
                                        }
                                    }
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if !self.items.is_empty() {
                                            if ui.small_button("Clear").clicked() {
                                                self.items.clear();
                                            }
                                            let opt_lbl = if self.show_item_options {
                                                "Hide prefix / pages"
                                            } else {
                                                "Prefix / pages"
                                            };
                                            if ui.small_button(opt_lbl).clicked() {
                                                self.show_item_options = !self.show_item_options;
                                            }
                                        }
                                    });
                                });

                                if self.items.is_empty() {
                                    ui.label(
                                        RichText::new("Click papers below to build a single or multi-paper citation (double-click to insert immediately).")
                                            .size(11.0)
                                            .color(muted),
                                    );
                                } else {
                                    let mut move_up: Option<usize> = None;
                                    let mut move_dn: Option<usize> = None;
                                    let mut remove_idx: Option<usize> = None;
                                    let total_items = self.items.len();

                                    for (idx, item) in self.items.iter_mut().enumerate() {
                                        let label = if let Some(p) = papers_by_id.get(&item.paper_id)
                                        {
                                            let yr = p
                                                .year
                                                .map(|y| y.to_string())
                                                .unwrap_or_else(|| "n.d.".into());
                                            format!(
                                                "{}, {} — {}",
                                                short_authors_display(p),
                                                yr,
                                                truncate_chars(&p.title, 62)
                                            )
                                        } else {
                                            item.paper_id.clone()
                                        };
                                        ui.horizontal(|ui| {
                                            ui.label(RichText::new(label).size(11.5).strong());
                                            ui.with_layout(
                                                Layout::right_to_left(Align::Center),
                                                |ui| {
                                                    if ui.small_button("×").clicked() {
                                                        remove_idx = Some(idx);
                                                    }
                                                    if idx + 1 < total_items
                                                        && ui.small_button("↓").clicked()
                                                    {
                                                        move_dn = Some(idx);
                                                    }
                                                    if idx > 0 && ui.small_button("↑").clicked() {
                                                        move_up = Some(idx);
                                                    }
                                                },
                                            );
                                        });

                                        if self.show_item_options {
                                            ui.horizontal_wrapped(|ui| {
                                                ui.add(
                                                    TextEdit::singleline(&mut item.prefix)
                                                        .hint_text("Prefix (e.g. see)")
                                                        .desired_width(115.0),
                                                );
                                                ui.add(
                                                    TextEdit::singleline(&mut item.locator)
                                                        .hint_text("Pages / Fig.")
                                                        .desired_width(105.0),
                                                );
                                                ui.add(
                                                    TextEdit::singleline(&mut item.suffix)
                                                        .hint_text("Suffix")
                                                        .desired_width(115.0),
                                                );
                                                ui.checkbox(
                                                    &mut item.suppress_author,
                                                    "Suppress author",
                                                );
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
                                }
                            });

                        ui.add_space(6.0);

                        // ---- Search & Filter Row ----
                        ui.horizontal(|ui| {
                            let search_w = (ui.available_width() - 210.0).max(200.0);
                            let search_resp = ui.add(
                                TextEdit::singleline(&mut self.search_query)
                                    .hint_text("Search title, authors, year, journal, DOI, tags...")
                                    .desired_width(search_w),
                            );
                            if self.just_opened {
                                search_resp.request_focus();
                                self.just_opened = false;
                            }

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
                            ComboBox::from_id_salt("word_cite_filter_combo")
                                .selected_text(RichText::new(cur_filter_lbl).size(11.5))
                                .width(195.0)
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(
                                        &mut self.collection_filter,
                                        String::new(),
                                        "All Library",
                                    );
                                    ui.selectable_value(
                                        &mut self.collection_filter,
                                        "__cited__".to_string(),
                                        format!("Cited in Doc ({})", self.cited_order.len()),
                                    );
                                    for c in collections {
                                        ui.selectable_value(
                                            &mut self.collection_filter,
                                            c.id.clone(),
                                            &c.name,
                                        );
                                    }
                                });
                        });

                        ui.add_space(4.0);

                        // ---- Filtered Library Paper List ----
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
                            .id_salt("word_cite_papers_scroll")
                            .max_height((viewport_h * 0.44).max(210.0))
                            .show(ui, |ui| {
                                ui.spacing_mut().item_spacing.y = 4.0;
                                if filtered.is_empty() {
                                    ui.add_space(16.0);
                                    ui.vertical_centered(|ui| {
                                        ui.label(
                                            RichText::new("No matching papers in your library.")
                                                .size(12.0)
                                                .color(muted),
                                        );
                                    });
                                } else {
                                    for p in filtered.iter().take(250) {
                                        let is_sel = self
                                            .items
                                            .iter()
                                            .any(|it| it.paper_id == p.paper_id);
                                        let fill = if is_sel {
                                            accent.gamma_multiply(if dark { 0.22 } else { 0.11 })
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
                                            .inner_margin(Margin::symmetric(9, 6))
                                            .show(ui, |ui| {
                                                ui.set_width(ui.available_width());
                                                ui.horizontal(|ui| {
                                                    let title = if p.title.is_empty() {
                                                        p.filename.as_str()
                                                    } else {
                                                        p.title.as_str()
                                                    };
                                                    ui.label(
                                                        RichText::new(truncate_chars(title, 82))
                                                            .size(12.0)
                                                            .strong(),
                                                    );
                                                    ui.with_layout(
                                                        Layout::right_to_left(Align::Center),
                                                        |ui| {
                                                            let badge_lbl = if is_sel {
                                                                "Selected ✓"
                                                            } else {
                                                                "+ Add"
                                                            };
                                                            ui.label(
                                                                RichText::new(badge_lbl)
                                                                    .size(11.0)
                                                                    .strong()
                                                                    .color(if is_sel {
                                                                        accent
                                                                    } else {
                                                                        muted
                                                                    }),
                                                            );
                                                        },
                                                    );
                                                });
                                                ui.horizontal(|ui| {
                                                    if let Some(&rank) =
                                                        cited_rank.get(p.paper_id.as_str())
                                                    {
                                                        Frame::new()
                                                            .fill(ok_col.gamma_multiply(0.18))
                                                            .corner_radius(CornerRadius::same(4))
                                                            .inner_margin(Margin::symmetric(5, 1))
                                                            .show(ui, |ui| {
                                                                ui.label(
                                                                    RichText::new(format!(
                                                                        "Cited #{rank}"
                                                                    ))
                                                                    .size(10.0)
                                                                    .strong()
                                                                    .color(ok_col),
                                                                );
                                                            });
                                                    }
                                                    let yr = p
                                                        .year
                                                        .map(|y| y.to_string())
                                                        .unwrap_or_default();
                                                    let meta = [
                                                        short_authors_display(p),
                                                        yr,
                                                        p.journal.clone(),
                                                    ]
                                                    .into_iter()
                                                    .filter(|s| !s.is_empty())
                                                    .collect::<Vec<_>>()
                                                    .join(" · ");
                                                    ui.label(
                                                        RichText::new(truncate_chars(&meta, 88))
                                                            .size(11.0)
                                                            .color(muted),
                                                    );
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

                        if ctrl_enter
                            && (!self.items.is_empty() || self.active_cluster_id.is_some())
                        {
                            commit_cite = true;
                        }

                        ui.add_space(6.0);
                        ui.separator();
                        ui.add_space(4.0);

                        // ---- Footer ----
                        let is_editing = self.active_cluster_id.is_some();
                        let can_submit = !self.items.is_empty() || is_editing;
                        let submit_label = if is_editing && self.items.is_empty() {
                            "Remove Citation from Word"
                        } else if is_editing {
                            "Update Citation in Word"
                        } else if self.items.len() > 1 {
                            "Insert Citations into Word"
                        } else {
                            "Insert Citation into Word"
                        };

                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("Ctrl+Enter to insert · Esc to cancel")
                                    .size(11.0)
                                    .color(muted),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let fill = if is_editing && self.items.is_empty() {
                                    Color32::from_rgb(220, 38, 38)
                                } else {
                                    accent
                                };
                                let btn = egui::Button::new(
                                    RichText::new(submit_label).color(Color32::WHITE).strong(),
                                )
                                .fill(fill);
                                if ui.add_enabled(can_submit, btn).clicked() {
                                    commit_cite = true;
                                }
                                if ui.button("Cancel").clicked() {
                                    cancel_now = true;
                                }
                            });
                        });
                    }
                }
            });

        if modal_resp.should_close() {
            cancel_now = true;
        }

        if commit_cite {
            let sid = std::mem::take(&mut self.session_id);
            let style_id = self.style_id.clone();
            let items = std::mem::take(&mut self.items);
            self.open = false;
            actions.push(ModalAction::ResolveWordCite {
                session_id: sid,
                style_id,
                items,
            });
        } else if commit_style {
            let sid = std::mem::take(&mut self.session_id);
            let style_id = self.style_id.clone();
            self.open = false;
            actions.push(ModalAction::ResolveWordStyle {
                session_id: sid,
                style_id,
            });
        } else if cancel_now {
            let sid = std::mem::take(&mut self.session_id);
            self.open = false;
            if !sid.is_empty() {
                actions.push(ModalAction::CancelWordPicker { session_id: sid });
            }
        }

        actions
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

fn format_bytes(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{} KB", (bytes / 1024).max(1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn import_preview_counts_bibtex_and_ris_entries() {
        let bib = r#"
@comment{ignore me}
@article{smith2024,
  title = {One},
  year = {2024}
}
@inproceedings{doe2025,
  title = {Two},
  year = {2025}
}
"#;
        assert_eq!(ImportModalState::preview_entry_count(bib), (2, "BibTeX"));

        let ris = "TY  - JOUR\nTI  - Alpha\nER  - \n\nTY  - JOUR\nTI  - Beta\nER  - \n";
        assert_eq!(ImportModalState::preview_entry_count(ris), (2, "RIS"));
        assert_eq!(ImportModalState::preview_entry_count("   "), (0, "Empty"));
    }

    #[test]
    fn smart_collection_modal_roundtrips_rules() {
        let item = SmartCollectionItem {
            id: "sc_1".to_string(),
            name: "Recent Starred".to_string(),
            color: "#8b5cf6".to_string(),
            rules: SmartCollectionRules {
                query: "crispr".to_string(),
                year_min: Some(2023),
                year_max: Some(2026),
                tag: "genetics".to_string(),
                collection_id: "c_1".to_string(),
                read_status: "unread".to_string(),
                starred_only: true,
                pdf_status: "has_pdf".to_string(),
                has_notes_only: true,
            },
            match_count: 5,
            created_at: String::new(),
        };
        let mut st = SmartCollectionModalState::new();
        st.open_edit(&item);
        let built = st.build_rules();
        assert_eq!(built.query, "crispr");
        assert_eq!(built.year_min, Some(2023));
        assert_eq!(built.year_max, Some(2026));
        assert_eq!(built.tag, "genetics");
        assert_eq!(built.collection_id, "c_1");
        assert_eq!(built.read_status, "unread");
        assert_eq!(built.pdf_status, "has_pdf");
        assert!(built.starred_only);
        assert!(built.has_notes_only);
    }

    #[test]
    fn settings_modal_populates_missing_highlight_labels() {
        let mut st = SettingsModalState::new();
        let mut s = AppSettingsData::default();
        s.highlight_labels.clear();
        st.open_with(s, Vec::new());
        assert_eq!(st.draft.highlight_labels.len(), 6);
        assert_eq!(
            st.draft.highlight_labels.get("yellow").map(String::as_str),
            Some("Key Finding")
        );
    }

    #[test]
    fn duplicates_modal_builds_merge_all_batch_and_renders_headless() {
        use lit_core::models::PaperSummary;

        let make_paper = |id: &str, title: &str, journal: &str, year: i32, has_pdf: bool| {
            PaperSummary {
                paper_id: id.to_string(),
                filename: if has_pdf {
                    format!("{id}.pdf")
                } else {
                    String::new()
                },
                title: title.to_string(),
                journal: journal.to_string(),
                year: Some(year),
                doi: Some(format!("10.1000/{id}")),
                has_pdf,
                ..Default::default()
            }
        };

        let groups = vec![
            DuplicateGroupItem {
                reason: "Published version & preprint".to_string(),
                similarity: 0.96,
                papers: vec![
                    make_paper(
                        "p1",
                        "Single-cell lineage atlas",
                        "Nature Genetics",
                        2025,
                        true,
                    ),
                    make_paper("p2", "Single-cell lineage atlas", "bioRxiv", 2024, false),
                ],
            },
            DuplicateGroupItem {
                reason: "Same DOI".to_string(),
                similarity: 1.0,
                papers: vec![
                    make_paper("p3", "Spatial transcriptomics", "Cell", 2024, false),
                    make_paper("p4", "Spatial transcriptomics", "Cell", 2024, true),
                    make_paper("p5", "Spatial transcriptomics", "bioRxiv", 2023, false),
                ],
            },
            DuplicateGroupItem {
                reason: "Singleton".to_string(),
                similarity: 1.0,
                papers: vec![make_paper("p6", "Lonely paper", "Science", 2025, true)],
            },
        ];

        let mut st = DuplicatesModalState::new();
        st.open_loading();
        st.set_groups(groups);

        // Default selection keeps the first paper in each group and skips singletons.
        assert_eq!(
            st.build_merge_all_batch(),
            vec![
                ("p1".to_string(), vec!["p2".to_string()]),
                ("p3".to_string(), vec!["p4".to_string(), "p5".to_string()]),
            ]
        );

        // Respects user-changed Keep radio selection and falls back to first when unset.
        st.keep_by_group.insert(1, "p4".to_string());
        st.keep_by_group.remove(&0);
        let batch = st.build_merge_all_batch();
        assert_eq!(
            batch,
            vec![
                ("p1".to_string(), vec!["p2".to_string()]),
                ("p4".to_string(), vec!["p3".to_string(), "p5".to_string()]),
            ]
        );

        let action = ModalAction::MergeAllDuplicates(batch.clone());
        assert!(matches!(action, ModalAction::MergeAllDuplicates(ref v) if v == &batch));

        let ctx = Context::default();
        crate::theme::apply_theme(&ctx, true);
        let mut raw = egui::RawInput::default();
        raw.screen_rect = Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            Vec2::new(1200.0, 800.0),
        ));
        let mut emitted = Vec::new();
        let mut out = ctx.run_ui(raw, |ui| {
            emitted = st.show(ui.ctx());
        });
        out.textures_delta.clear();
        assert!(!out.shapes.is_empty());
        assert!(emitted.is_empty());
    }

    #[test]
    fn word_cite_modal_renders_cite_and_style_modes_headless() {
        let papers = vec![PaperSummary {
            paper_id: "p_qiu".to_string(),
            title: "A single-cell time-lapse of mouse prenatal development".to_string(),
            authors: "Chengxiang Qiu; Jay Shendure".to_string(),
            journal: "Nature".to_string(),
            year: Some(2024),
            ..Default::default()
        }];

        let mut st = WordCiteModalState::new();
        st.open_for_request(WordPickerRequest {
            session_id: "sess_1".to_string(),
            mode: WordPickerMode::Cite,
            doc_name: "draft.docx".to_string(),
            style_id: "nature".to_string(),
            active_cluster_id: None,
            initial_items: vec![WordCitationItem {
                paper_id: "p_qiu".to_string(),
                ..Default::default()
            }],
            cited_paper_ids: vec!["p_qiu".to_string()],
            has_bib: false,
        });

        let ctx = Context::default();
        crate::theme::apply_theme(&ctx, false);
        let mut raw = egui::RawInput::default();
        raw.screen_rect = Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            Vec2::new(1200.0, 800.0),
        ));
        let mut out = ctx.run_ui(raw.clone(), |ui| {
            let _ = st.show(ui.ctx(), &papers, &[]);
        });
        out.textures_delta.clear();
        assert!(!out.shapes.is_empty());

        st.open_for_request(WordPickerRequest {
            session_id: "sess_2".to_string(),
            mode: WordPickerMode::Style,
            doc_name: "draft.docx".to_string(),
            style_id: "apa".to_string(),
            active_cluster_id: None,
            initial_items: Vec::new(),
            cited_paper_ids: Vec::new(),
            has_bib: false,
        });
        let mut out2 = ctx.run_ui(raw, |ui| {
            let _ = st.show(ui.ctx(), &papers, &[]);
        });
        out2.textures_delta.clear();
        assert!(!out2.shapes.is_empty());
    }

    #[test]
    fn duplicates_modal_confirm_delete_states_render_cleanly() {
        let mut st = DuplicatesModalState::new();
        st.open = true;
        st.set_groups(vec![DuplicateGroupItem {
            reason: "Matching DOI".into(),
            similarity: 1.0,
            papers: vec![
                PaperSummary {
                    paper_id: "dup_1".into(),
                    title: "Alpha Paper".into(),
                    has_pdf: true,
                    filename: "Alpha_2024.pdf".into(),
                    ..Default::default()
                },
                PaperSummary {
                    paper_id: "dup_2".into(),
                    title: "Alpha Paper".into(),
                    has_pdf: true,
                    filename: "Alpha_2024_copy.pdf".into(),
                    ..Default::default()
                },
            ],
        }]);
        st.confirm_delete_id = Some("dup_2".into());

        let ctx = Context::default();
        crate::theme::apply_theme(&ctx, false);
        let mut raw = egui::RawInput::default();
        raw.screen_rect = Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            Vec2::new(1200.0, 800.0),
        ));
        let mut out = ctx.run_ui(raw.clone(), |ui| {
            let _ = st.show(ui.ctx());
        });
        out.textures_delta.clear();
        assert!(!out.shapes.is_empty());

        st.confirm_delete_id = None;
        st.confirm_delete_pdf_only_id = Some("dup_1".into());
        let mut out2 = ctx.run_ui(raw, |ui| {
            let _ = st.show(ui.ctx());
        });
        out2.textures_delta.clear();
        assert!(!out2.shapes.is_empty());
    }
}
