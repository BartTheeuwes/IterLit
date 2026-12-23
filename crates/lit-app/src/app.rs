use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, unbounded};
use eframe::egui;
use egui::{
    Align, Color32, Context, CornerRadius, FontId, Frame, Id, Key, Layout, Margin, Modifiers,
    Popup, PopupCloseBehavior, Rect, RichText, ScrollArea, Sense, Stroke, StrokeKind, TextEdit,
    Vec2, ViewportCommand, pos2, vec2,
};
use lit_analyze::citation_graph::{GraphQuery, build_citation_graph};
use lit_analyze::neural_panels::clear_neural_models_cache;
use lit_analyze::ocr::{clear_ocr_cache, find_ort_dylib};
use lit_analyze::pipeline::{
    AnalyzeOptions, analyze_pdf_progressive, attach_supplements_to_analysis,
    resegment_single_figure,
};
use lit_analyze::vlm_optional::refine_figure_panels_with_openai;
use lit_bridge::{
    BridgeEvent, BridgeHandle, WordPickerResolution, WordSidebarCommand, start_embedded_bridge,
};
use lit_core::alerts::{check_library_alerts, check_papers_retractions_only};
use lit_core::backup::{create_rolling_backup, ensure_daily_backup, list_backups};
use lit_core::citation_styles::{
    import_local_csl_file, install_csl_style, remove_installed_csl_style, search_csl_catalog,
    set_styles_dir,
};
use lit_core::db::Database;
use lit_core::importers::{
    ImportReferencesOptions, format_library_bibtex, format_library_ris,
    import_references_with_options,
};
use lit_core::metadata::{resolve_citation_reference, verify_paper_metadata};
use lit_core::model_assets::{
    ModelDownloadProgress, PanelModelsStatus, download_and_install_panel_models,
    inspect_panel_models, install_panel_models_from_zip, resolve_writable_models_dir,
};
use lit_core::models::{
    ANALYSIS_VERSION, AnalysisProgressEvent, AppSettingsData, BackupEntry,
    CitationGraphResponse, CollectionItem, CslCatalogEntry, DuplicateGroupItem, FigureData,
    GraphPrefs, HighlightsHubItem, MetadataUpdate, PageSize, PanelData, PaperAnalysis,
    PaperSummary, ReadingPosition, SmartCollectionItem, WordStyleInfo,
};
use lit_core::oa_download::download_open_access_paper;
use lit_core::paths::RuntimePaths;
use lit_core::rename::rename_paper_pdf_clean;
use lit_core::sync::{scan_watched_folder_new_pdfs, sync_library_with_folder};
use lit_core::word_docx::{
    create_litreader_starter_docx, enable_litreader_in_docx,
    install_litreader_in_normal_template, remove_litreader_from_normal_template,
};
use lit_core::word_setup::{
    WordSetupStatus, get_word_setup_status, install_global_word_plugin,
    remove_all_word_integrations, remove_global_word_plugin, run_one_click_word_setup,
};
use lit_pdf::annot_export::export_annotated_pdf_bytes;
use lit_pdf::annot_import::import_embedded_annotations_into_db;
use lit_pdf::renderer::PdfEngine;
use lit_pdf::text::RawPageData;
use tracing::{error, info, warn};

use crate::citation_graph_view::{CitationGraphState, EgoSeed, GraphAction};
use crate::command_palette::{CommandPaletteState, PaletteAction, PaletteContext};
use crate::icons::{self, Icon};
use crate::inspector_panel::PinnedItem;
use crate::library_view::{LibraryAction, LibraryViewContext, LibraryViewState};
use crate::modals::{
    DuplicatesModalState, ImportModalState, ModalAction, SettingsModalState,
    SmartCollectionModalState, WordCiteModalState,
};
use crate::notes_hub::{NotesHubAction, NotesHubState};
use crate::os_integration::{
    SingleInstanceGuard, TrayCommand, TrayController, WindowState, open_urls_staggered,
    set_auto_start_login,
};
use crate::reader_view::{
    ReaderAction, ReaderContext, ReaderTabState, ReaderViewState, TextureCache, show_reader_view,
};
use crate::theme;
use crate::word_sidebar::{
    WordSidebarAction, WordSidebarState, spawn_trigger_word_apply_pending,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppMode {
    Library,
    Reader,
    Graph,
    NotesHub,
}

#[derive(Clone, Debug)]
enum ToastAction {
    OpenDuplicates,
    OpenSettings,
}

/// Asynchronous background job results delivered to the GPU UI thread without ever blocking rendering.
enum BgMessage {
    Toast {
        is_error: bool,
        text: String,
    },
    LibraryRefreshed,
    TabPagesLoaded {
        paper_id: String,
        page_sizes: Vec<PageSize>,
        raw_pages: Vec<RawPageData>,
    },
    PdfLoadFailed {
        paper_id: String,
        error: String,
    },
    AnalysisProgress {
        paper_id: String,
        analysis: PaperAnalysis,
        event: AnalysisProgressEvent,
    },
    AnalysisFinished {
        paper_id: String,
        result: Result<PaperAnalysis, String>,
    },
    FigureRedetected {
        paper_id: String,
        figure_id: String,
        figure_bbox: [f32; 4],
        panels: Vec<PanelData>,
        suspect_panels: Vec<String>,
        refine_issues: Vec<String>,
    },
    FigureRedetectFailed {
        paper_id: String,
        figure_id: String,
        error: String,
    },
    FigureVlmRefined {
        paper_id: String,
        figure_id: String,
        panels: Result<Option<Vec<PanelData>>, String>,
    },
    CitationGraphLoaded(Result<CitationGraphResponse, String>),
    ExternalNodeAdded {
        node_id: String,
        paper: PaperSummary,
    },
    DuplicatesLoaded(Vec<DuplicateGroupItem>),
    BackgroundDuplicatesChecked {
        groups: Vec<DuplicateGroupItem>,
        notify: bool,
    },
    AutoCheckDuplicates,
    SettingsStatus {
        is_error: bool,
        text: String,
        backups: Option<Vec<BackupEntry>>,
    },
    WordSetupDone {
        is_error: bool,
        text: String,
        status: Option<WordSetupStatus>,
        https_running: Option<bool>,
    },
    ImportStatus {
        is_error: bool,
        text: String,
    },
    OpenPaperAfterImport(String),
    ModelsDownloadProgress(ModelDownloadProgress),
    ModelsInstallFinished {
        target_dir: PathBuf,
        result: Result<PanelModelsStatus, String>,
        manual: bool,
    },
    CslCatalogLoaded {
        for_sidebar: bool,
        result: Result<Vec<CslCatalogEntry>, String>,
    },
    CslStyleInstalled {
        for_sidebar: bool,
        set_as_default: bool,
        result: Result<WordStyleInfo, String>,
    },
    AutoCheckRetractions(Vec<String>),
}

pub struct LitReaderApp {
    paths: RuntimePaths,
    db: Database,
    pdf_engine: Option<PdfEngine>,
    pdf_init_error: Option<String>,
    bridge: Option<BridgeHandle>,
    tray: Option<TrayController>,
    single_instance: Option<SingleInstanceGuard>,

    // UI mode & global appearance
    mode: AppMode,
    dark_mode: bool,
    settings: AppSettingsData,
    scroll_normalizer: ScrollNormalizer,
    quitting: bool,
    window_hidden_to_tray: bool,

    // Cached library state (reloaded cleanly on mutation)
    papers: Vec<PaperSummary>,
    paper_paths: HashMap<String, PathBuf>,
    collections: Vec<CollectionItem>,
    smart_collections: Vec<SmartCollectionItem>,
    hub_items: Vec<HighlightsHubItem>,
    search_query: String,
    search_results: Option<Vec<PaperSummary>>,
    reading_positions: HashMap<String, ReadingPosition>,

    // Multi-tab Reader state
    open_tab_ids: Vec<String>,
    active_paper_id: Option<String>,
    tabs: HashMap<String, ReaderTabState>,
    textures: TextureCache,
    reader_view: ReaderViewState,
    analyzing_ids: HashSet<String>,
    failed_analysis_ids: HashSet<String>,

    // Cached duplicate-detection state
    duplicate_group_count: usize,
    cached_duplicate_groups: Vec<DuplicateGroupItem>,
    last_notified_dup_sig: String,

    // Offline panel-detection ONNX model state
    models_status: PanelModelsStatus,
    models_downloading: bool,
    models_download_label: Option<String>,

    // Other views & modals
    library_view: LibraryViewState,
    graph_view: CitationGraphState,
    notes_hub: NotesHubState,
    command_palette: CommandPaletteState,
    settings_modal: SettingsModalState,
    import_modal: ImportModalState,
    duplicates_modal: DuplicatesModalState,
    smart_modal: SmartCollectionModalState,
    word_cite_modal: WordCiteModalState,
    word_sidebar: WordSidebarState,

    // Background worker messaging & UX status
    bg_tx: Sender<BgMessage>,
    bg_rx: Receiver<BgMessage>,
    busy_tasks: usize,
    busy_label: Option<String>,
    toast: Option<(bool, String, Instant)>,
    toast_action: Option<ToastAction>,
    last_watched_scan: Instant,
    last_window_save: Instant,
    startup_pdfs: Vec<PathBuf>,
    screenshot_tour: Option<ScreenshotTour>,
}

struct ScreenshotTour {
    out_dir: PathBuf,
    step: usize,
    step_started: Instant,
    frames_in_step: u32,
    waiting_capture: bool,
    pending_filename: Option<String>,
    paper1_id: Option<String>,
    paper2_id: Option<String>,
}

impl LitReaderApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        paths: RuntimePaths,
        single_instance: Option<SingleInstanceGuard>,
        startup_pdfs: Vec<PathBuf>,
    ) -> Self {
        let _ = paths.ensure_dirs();
        let db = Database::open(&paths.db_path).expect("Failed to open LitReader SQLite database");

        let settings = db.get_settings().unwrap_or_default();
        let dark_mode = db
            .get_setting_raw("ui_dark_mode")
            .ok()
            .flatten()
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);

        theme::apply_theme(&cc.egui_ctx, dark_mode);

        // Daily rolling atomic SQLite backup (non-blocking background thread)
        if settings.auto_backup_enabled {
            let db_path = paths.db_path.clone();
            std::thread::Builder::new()
                .name("litreader-daily-backup".into())
                .spawn(move || {
                    if let Err(err) = ensure_daily_backup(&db_path, 7) {
                        warn!("Daily rolling backup skipped: {err}");
                    }
                })
                .ok();
        }

        // Register CSL styles cache directory globally before starting bridge or UI
        set_styles_dir(paths.styles_dir.clone());

        // Initialize native PDFium engine on dedicated preemptive worker thread
        let (pdf_engine, pdf_init_error) = match PdfEngine::new(Some(&paths.bin_dir)) {
            Ok(eng) => (Some(eng), None),
            Err(err) => {
                error!("Failed to bind PDFium: {err}");
                (None, Some(err.to_string()))
            }
        };

        // Start embedded local HTTP/HTTPS bridge for Chrome/Edge Web Clipper & Microsoft Word Add-in
        let bridge = match start_embedded_bridge(db.clone(), paths.clone(), pdf_engine.clone()) {
            Ok(handle) => {
                info!(
                    "Embedded extension/Word bridge active on HTTP :{} (HTTPS :{})",
                    handle.http_port, handle.https_port
                );
                // Wake the UI thread immediately when Word or the Browser Extension sends an event
                let mut wake_rx = handle.state.events_tx.subscribe();
                let wake_ctx = cc.egui_ctx.clone();
                std::thread::Builder::new()
                    .name("iterlit-bridge-waker".to_string())
                    .spawn(move || {
                        loop {
                            match wake_rx.blocking_recv() {
                                Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                                    wake_ctx.request_repaint_of(egui::ViewportId::ROOT);
                                    wake_ctx.request_repaint();
                                }
                                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                            }
                        }
                    })
                    .ok();
                Some(handle)
            }
            Err(err) => {
                warn!("Embedded bridge unavailable: {err}");
                None
            }
        };

        let tray = TrayController::new(
            &paths.assets_dir,
            settings.close_to_tray,
            settings.start_at_login,
        );

        let graph_prefs: GraphPrefs = db
            .get_setting_raw("citation_graph_prefs_v1")
            .ok()
            .flatten()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();

        let reading_positions: HashMap<String, ReadingPosition> = db
            .get_setting_raw("reading_positions_v1")
            .ok()
            .flatten()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();

        let (bg_tx, bg_rx) = unbounded();

        let mut reader_view = ReaderViewState::default();
        reader_view.hide_preprint_banners = settings.hide_preprint_banners;

        let mut app = Self {
            paths,
            db,
            pdf_engine,
            pdf_init_error,
            bridge,
            tray,
            single_instance,
            mode: AppMode::Library,
            dark_mode,
            settings,
            scroll_normalizer: ScrollNormalizer::default(),
            quitting: false,
            window_hidden_to_tray: false,
            papers: Vec::new(),
            paper_paths: HashMap::new(),
            collections: Vec::new(),
            smart_collections: Vec::new(),
            hub_items: Vec::new(),
            search_query: String::new(),
            search_results: None,
            reading_positions,
            open_tab_ids: Vec::new(),
            active_paper_id: None,
            tabs: HashMap::new(),
            textures: TextureCache::new(),
            reader_view,
            analyzing_ids: HashSet::new(),
            failed_analysis_ids: HashSet::new(),
            duplicate_group_count: 0,
            cached_duplicate_groups: Vec::new(),
            last_notified_dup_sig: String::new(),
            models_status: PanelModelsStatus::default(),
            models_downloading: false,
            models_download_label: None,
            library_view: LibraryViewState::new(),
            graph_view: CitationGraphState::new(graph_prefs),
            notes_hub: NotesHubState::new(),
            command_palette: CommandPaletteState::new(),
            settings_modal: SettingsModalState::new(),
            import_modal: ImportModalState::new(),
            duplicates_modal: DuplicatesModalState::new(),
            smart_modal: SmartCollectionModalState::new(),
            word_cite_modal: WordCiteModalState::new(),
            word_sidebar: WordSidebarState::new(),
            bg_tx,
            bg_rx,
            busy_tasks: 0,
            busy_label: None,
            toast: None,
            toast_action: None,
            last_watched_scan: Instant::now(),
            last_window_save: Instant::now(),
            startup_pdfs,
            screenshot_tour: None,
        };

        app.reload_library_cache();

        // Restore previously open reader tabs if any still exist in the library
        if let Ok(Some(raw_tabs)) = app.db.get_setting_raw("open_tabs_v1") {
            if let Ok(saved_ids) = serde_json::from_str::<Vec<String>>(&raw_tabs) {
                for pid in saved_ids.into_iter().take(8) {
                    if app.papers.iter().any(|p| p.paper_id == pid && p.has_pdf) {
                        app.open_paper_tab(&pid, false);
                    }
                }
            }
        }

        // Import any PDFs passed on the CLI / OS file association
        let cli_pdfs = std::mem::take(&mut app.startup_pdfs);
        if !cli_pdfs.is_empty() {
            app.import_pdf_files(cli_pdfs, true);
        }

        // Silently populate duplicate badge count on startup when enabled
        if app.settings.auto_check_duplicates {
            app.spawn_background_duplicate_check(false);
        }

        // Inspect offline neural panel-detection models and auto-download in background if missing
        app.models_status = inspect_panel_models(&app.paths.models_dir);
        let is_headless = std::env::var("ITERLIT_HEADLESS")
            .or_else(|_| std::env::var("LITREADER_HEADLESS"))
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        let is_tour = std::env::args().any(|a| a == "--screenshot-tour");
        if !app.models_status.all_installed && !is_headless && !is_tour {
            app.spawn_panel_models_download(false);
        }

        app
    }

    /// Enable automated visual QA screenshot capture across all core views (`--screenshot-tour <dir>`).
    pub fn enable_screenshot_tour(&mut self, out_dir: PathBuf, ctx: &Context) {
        let _ = std::fs::create_dir_all(&out_dir);
        self.dark_mode = false;
        theme::apply_theme(ctx, false);
        self.mode = AppMode::Library;
        self.library_view.inspector_open = true;

        // Pick two real papers with PDFs (prefer one with figures for Panel Editor test)
        let pdf_papers: Vec<String> = self
            .papers
            .iter()
            .filter(|p| p.has_pdf && !p.is_supplement)
            .map(|p| p.paper_id.clone())
            .collect();
        let paper1_id = pdf_papers
            .iter()
            .find(|id| {
                self.db
                    .get_analysis(id)
                    .ok()
                    .flatten()
                    .is_some_and(|a| !a.figures.is_empty())
            })
            .cloned()
            .or_else(|| pdf_papers.first().cloned());
        let paper2_id = pdf_papers
            .iter()
            .find(|id| Some(*id) != paper1_id.as_ref())
            .cloned();

        if let Some(ref pid) = paper1_id {
            self.library_view.selected_paper_id = Some(pid.clone());
            self.open_paper_tab(pid, false);
        }
        if let Some(ref pid2) = paper2_id {
            self.open_paper_tab(pid2, false);
        }
        self.mode = AppMode::Library;

        self.screenshot_tour = Some(ScreenshotTour {
            out_dir,
            step: 0,
            step_started: Instant::now(),
            frames_in_step: 0,
            waiting_capture: false,
            pending_filename: None,
            paper1_id,
            paper2_id,
        });
    }

    fn step_screenshot_tour(&mut self, ctx: &Context) {
        let Some(mut tour) = self.screenshot_tour.take() else {
            return;
        };

        // 1. Collect any screenshot image returned by egui this frame
        let captured: Option<std::sync::Arc<egui::ColorImage>> = ctx.input(|i| {
            i.events.iter().find_map(|ev| match ev {
                egui::Event::Screenshot { image, .. } => Some(std::sync::Arc::clone(image)),
                _ => None,
            })
        });
        if let Some(img) = captured
            && let Some(fname) = tour.pending_filename.take()
        {
            let dest = tour.out_dir.join(&fname);
            let [w, h] = img.size;
            if let Err(err) =
                image::save_buffer(&dest, img.as_raw(), w as u32, h as u32, image::ColorType::Rgba8)
            {
                warn!("Screenshot save failed for {}: {err}", dest.display());
            } else {
                info!("Saved visual QA screenshot: {} ({w}x{h})", dest.display());
            }
            tour.waiting_capture = false;
            tour.step += 1;
            tour.step_started = Instant::now();
            tour.frames_in_step = 0;

            // Transition to next step's view immediately
            match tour.step {
                1 => {
                    // Open Paper #1 in Reader + zoom to bump generation (testing Bug 1A fix!)
                    if let Some(ref pid1) = tour.paper1_id {
                        self.open_paper_tab(pid1, true);
                        self.reader_view.dark_pdf = false;
                        self.reader_view.show_metadata_drawer = true;
                        self.reader_view.show_notes_drawer = false;
                        if let Some(tab) = self.tabs.get_mut(pid1) {
                            tab.scale = 1.35;
                            tab.target_scale = 1.35;
                            tab.auto_fit_done = true;
                            tab.render_generation = tab.render_generation.saturating_add(3);
                            if let (Some(engine), Some(path)) =
                                (self.pdf_engine.as_ref(), tab.pdf_path.as_ref())
                            {
                                engine.cancel_doc_generation_below(path, tab.render_generation);
                                self.textures.clear_in_flight_for_doc(path);
                            }
                        }
                    }
                }
                2 => {
                    // Switch to Paper #2 AFTER zooming Paper #1 + enable Dark PDF!
                    if let Some(ref pid2) = tour.paper2_id {
                        self.open_paper_tab(pid2, true);
                        self.reader_view.dark_pdf = true;
                        self.reader_view.show_metadata_drawer = false;
                        self.reader_view.show_notes_drawer = false;
                    }
                }
                3 => {
                    // Open Refine Figure Panels modal on Paper #1
                    if let Some(ref pid1) = tour.paper1_id {
                        self.open_paper_tab(pid1, true);
                        self.reader_view.dark_pdf = false;
                        self.reader_view.show_metadata_drawer = false;
                        if let Some(tab) = self.tabs.get(pid1)
                            && let Some(ref analysis) = tab.analysis
                            && let Some(fig) = analysis.figures.first().cloned()
                        {
                            self.reader_view.panel_editor =
                                Some(crate::panel_editor_modal::PanelEditorState::open(
                                    pid1.clone(),
                                    fig,
                                    analysis.figures.clone(),
                                    false,
                                    false,
                                ));
                        }
                    }
                }
                4 => {
                    // Close modal and show Citation Graph
                    self.reader_view.panel_editor = None;
                    self.mode = AppMode::Graph;
                    self.graph_view.prefs.mode = "library".to_string();
                    self.handle_graph_actions(vec![GraphAction::RequestFetch {
                        mode: "library".to_string(),
                        collection_id: None,
                        ego_seed: None,
                        min_shared: 1,
                        max_discovered: 100,
                        ego_max_prior: 50,
                        ego_max_citing: 50,
                        citing_sort: "cited_by_count".to_string(),
                        discovery_direction: self.graph_view.prefs.discovery_direction.clone(),
                    }]);
                }
                5 => {
                    // Switch to Dark Mode + Notes Hub
                    self.dark_mode = true;
                    theme::apply_theme(ctx, true);
                    self.mode = AppMode::NotesHub;
                }
                _ => {
                    self.quitting = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    return;
                }
            }
        }

        // 2. Decide when current view has settled and trigger capture
        tour.frames_in_step += 1;
        let elapsed = tour.step_started.elapsed().as_secs_f32();
        let ready = match tour.step {
            0 => tour.frames_in_step >= 10,
            1 => {
                let page_ready = tour
                    .paper1_id
                    .as_deref()
                    .and_then(|id| self.tabs.get(id))
                    .and_then(|t| t.pdf_path.as_ref())
                    .is_some_and(|p| self.textures.has_page_for_doc(p));
                (page_ready && tour.frames_in_step >= 8) || elapsed > 4.0
            }
            2 => {
                let page_ready = tour
                    .paper2_id
                    .as_deref()
                    .and_then(|id| self.tabs.get(id))
                    .and_then(|t| t.pdf_path.as_ref())
                    .is_some_and(|p| self.textures.has_page_for_doc(p));
                (page_ready && tour.frames_in_step >= 8) || elapsed > 4.0
            }
            3 => (self.textures.crop_count() > 0 && tour.frames_in_step >= 10) || elapsed > 3.5,
            4 => (!self.graph_view.loading && tour.frames_in_step >= 18) || elapsed > 4.0,
            5 => tour.frames_in_step >= 10,
            _ => true,
        };

        if !tour.waiting_capture && ready {
            let fname = match tour.step {
                0 => "01_library_light.png",
                1 => "02_reader_paper1_metadata.png",
                2 => "03_reader_paper2_darkpdf.png",
                3 => "04_refine_panel_modal.png",
                4 => "05_citation_graph.png",
                5 => "06_notes_hub_dark.png",
                _ => "extra.png",
            };
            tour.waiting_capture = true;
            tour.pending_filename = Some(fname.to_string());
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
        }

        ctx.request_repaint_after(Duration::from_millis(50));
        self.screenshot_tour = Some(tour);
    }

    fn push_toast(&mut self, is_error: bool, msg: impl Into<String>) {
        self.toast = Some((is_error, msg.into(), Instant::now() + Duration::from_secs(5)));
        self.toast_action = None;
    }

    fn push_toast_with_action(
        &mut self,
        is_error: bool,
        text: impl Into<String>,
        action: ToastAction,
    ) {
        self.toast = Some((is_error, text.into(), Instant::now() + Duration::from_secs(10)));
        self.toast_action = Some(action);
    }

    fn spawn_background_duplicate_check(&self, notify: bool) {
        let db = self.db.clone();
        let tx = self.bg_tx.clone();
        std::thread::Builder::new()
            .name("litreader-dup-check".into())
            .spawn(move || {
                let groups = db.find_duplicates().unwrap_or_default();
                let _ = tx.send(BgMessage::BackgroundDuplicatesChecked { groups, notify });
            })
            .ok();
    }

    fn resolve_local_pdf_path(&self, paper_id: &str, filename: &str) -> Option<PathBuf> {
        if let Ok(Some(p)) = self.db.get_paper_filepath(paper_id) {
            if p.is_file() {
                return Some(p);
            }
            // Fallback for copied DB whose stored `filepath` pointed to the original repo's `pdfs/`
            if let Some(fname) = p.file_name() {
                let candidate = self.paths.pdfs_dir.join(fname);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
        if !filename.trim().is_empty() {
            let candidate = self.paths.pdfs_dir.join(filename);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        None
    }

    fn reload_library_cache(&mut self) {
        match self.db.list_papers() {
            Ok(mut papers) => {
                let mut paths_map = HashMap::new();
                for p in &mut papers {
                    if let Some(local) = self.resolve_local_pdf_path(&p.paper_id, &p.filename) {
                        paths_map.insert(p.paper_id.clone(), local);
                        p.has_pdf = true;
                    } else {
                        p.has_pdf = false;
                    }
                }
                self.papers = papers;
                self.paper_paths = paths_map;

                // Keep open reader tabs in sync if a PDF was renamed on disk (e.g. after
                // background metadata verification + clean rename) or metadata was updated.
                let papers_by_id: HashMap<&str, &PaperSummary> = self
                    .papers
                    .iter()
                    .map(|p| (p.paper_id.as_str(), p))
                    .collect();
                for (pid, tab) in &mut self.tabs {
                    if let Some(new_path) = self.paper_paths.get(pid) {
                        if tab.pdf_path.as_ref() != Some(new_path) {
                            if let Some(old_path) = tab.pdf_path.as_ref() {
                                self.textures.clear_in_flight_for_doc(old_path);
                            }
                            tab.pdf_path = Some(new_path.clone());
                            tab.load_error = None;
                            if let Some(ref engine) = self.pdf_engine {
                                engine.reset_doc_generation(new_path);
                            }
                            self.textures.clear_in_flight_for_doc(new_path);
                        }
                    }
                    if let Some(p) = papers_by_id.get(pid.as_str()) {
                        if let Some(ref mut analysis) = tab.analysis {
                            if !p.title.trim().is_empty() {
                                analysis.title = p.title.clone();
                            }
                            if !p.filename.trim().is_empty() {
                                analysis.filename = p.filename.clone();
                            }
                        }
                    }
                }
            }
            Err(err) => warn!("Failed to list papers: {err}"),
        }

        if let Ok(cols) = self.db.list_collections() {
            self.collections = cols;
        }
        if let Ok(smarts) = self.db.list_smart_collections() {
            self.smart_collections = smarts;
        }
        if let Ok(hub) = self.db.list_highlights_hub("", "", "", "") {
            self.hub_items = hub;
        }
        if !self.search_query.trim().is_empty() {
            self.run_fts_search(&self.search_query.clone());
        }
        self.sync_open_tabs_supplements();
    }

    fn run_fts_search(&mut self, query: &str) {
        self.search_query = query.to_string();
        let trimmed = query.trim();
        if trimmed.is_empty() {
            self.search_results = None;
            return;
        }
        match self.db.list_papers_with_search(Some(trimmed)) {
            Ok(mut hits) => {
                for p in &mut hits {
                    p.has_pdf = self.paper_paths.contains_key(&p.paper_id);
                }
                self.search_results = Some(hits);
            }
            Err(err) => {
                warn!("FTS5 search error: {err}");
                self.search_results = None;
            }
        }
    }

    fn persist_open_tabs(&self) {
        if let Ok(raw) = serde_json::to_string(&self.open_tab_ids) {
            let _ = self.db.set_setting_raw("open_tabs_v1", &raw);
        }
    }

    fn persist_reading_positions(&self) {
        if let Ok(raw) = serde_json::to_string(&self.reading_positions) {
            let _ = self.db.set_setting_raw("reading_positions_v1", &raw);
        }
    }

    fn ensure_tab_loaded(&mut self, paper_id: &str) {
        let pdf_path = self.paper_paths.get(paper_id).cloned();

        if !self.tabs.contains_key(paper_id) {
            let mut tab = ReaderTabState::new(paper_id.to_string(), pdf_path.clone());
            if let Ok(anns) = self.db.list_annotations(paper_id) {
                tab.annotations = anns;
            }
            if let Ok(note) = self.db.get_paper_note(paper_id) {
                tab.note_content = note.content;
                tab.note_updated_at = note.updated_at;
            }
            if let Ok(Some(mut analysis)) = self.db.get_analysis(paper_id) {
                analysis = self.merge_supplements_into_analysis(paper_id, analysis);
                if !analysis.page_sizes.is_empty() {
                    tab.page_sizes = analysis.page_sizes.clone();
                }
                tab.analysis = Some(analysis);
            }
            if let Some(pos) = self.reading_positions.get(paper_id) {
                if pos.page >= 1 {
                    tab.current_page = pos.page;
                    tab.jump_to_page(pos.page, None, None, 0.0);
                }
            }
            self.tabs.insert(paper_id.to_string(), tab);

            // Load page sizes + native text/char boxes asynchronously on background thread
            if let (Some(engine), Some(path)) = (self.pdf_engine.clone(), pdf_path.clone()) {
                engine.reset_doc_generation(&path);
                self.textures.clear_in_flight_for_doc(&path);
                let hide_banners = self.settings.hide_preprint_banners;
                let pid = paper_id.to_string();
                let tx = self.bg_tx.clone();
                let db = self.db.clone();
                std::thread::Builder::new()
                    .name(format!("litreader-text-{pid}"))
                    .spawn(move || {
                        match engine.extract_all_pages_data(&path, hide_banners) {
                            Ok((meta, raw_pages)) => {
                                let page_texts: Vec<String> =
                                    raw_pages.iter().map(|p| p.full_text.clone()).collect();
                                let _ = db.index_paper_fulltext_pages(&pid, &path, &page_texts);
                                let _ = tx.send(BgMessage::TabPagesLoaded {
                                    paper_id: pid,
                                    page_sizes: meta.page_sizes,
                                    raw_pages,
                                });
                            }
                            Err(err) => {
                                warn!("Failed extracting PDF pages for {pid}: {err}");
                                let _ = tx.send(BgMessage::PdfLoadFailed {
                                    paper_id: pid,
                                    error: err.to_string(),
                                });
                            }
                        }
                    })
                    .ok();
            }

            // Trigger progressive analysis automatically if paper has a PDF and isn't analyzed at current version
            let needs_analysis = self
                .tabs
                .get(paper_id)
                .and_then(|t| t.analysis.as_ref())
                .map(|a| a.analysis_version != ANALYSIS_VERSION)
                .unwrap_or(true);
            if pdf_path.is_some() && needs_analysis {
                self.start_analysis_job(paper_id, false);
            }
        }
        self.sync_open_tabs_supplements();
    }

    fn has_active_analysis_for_tab(&self, tab_paper_id: &str) -> bool {
        if self.analyzing_ids.contains(tab_paper_id) {
            return true;
        }
        self.papers
            .iter()
            .find(|p| p.paper_id == tab_paper_id)
            .is_some_and(|p| {
                p.supplement_ids
                    .iter()
                    .any(|sid| self.analyzing_ids.contains(sid))
            })
    }

    fn sync_open_tabs_supplements(&mut self) {
        let tab_supps: Vec<(String, Vec<String>)> = self
            .tabs
            .keys()
            .map(|tid| {
                let supp_ids = self
                    .papers
                    .iter()
                    .find(|p| p.paper_id == *tid)
                    .map(|p| p.supplement_ids.clone())
                    .unwrap_or_default();
                (tid.clone(), supp_ids)
            })
            .collect();

        for (tid, supp_ids) in tab_supps {
            let mut any_supp_analyzing = false;
            let mut started_new_supp = false;
            let mut needs_remerge = self
                .tabs
                .get(&tid)
                .and_then(|t| t.analysis.as_ref())
                .is_some_and(|an| {
                    an.supplements
                        .iter()
                        .any(|s| !supp_ids.iter().any(|id| id == &s.paper_id))
                });

            for sid in &supp_ids {
                if !self.paper_paths.contains_key(sid) {
                    continue;
                }
                if self.analyzing_ids.contains(sid) {
                    any_supp_analyzing = true;
                } else if let Ok(Some(sa)) = self.db.get_analysis(sid)
                    && sa.analysis_version == ANALYSIS_VERSION
                {
                    let already_attached = self
                        .tabs
                        .get(&tid)
                        .and_then(|t| t.analysis.as_ref())
                        .is_some_and(|an| an.supplements.iter().any(|s| s.paper_id == *sid));
                    if !already_attached {
                        needs_remerge = true;
                    }
                } else if self.pdf_engine.is_some() && !self.failed_analysis_ids.contains(sid) {
                    self.start_analysis_job(sid, false);
                    if self.analyzing_ids.contains(sid) {
                        any_supp_analyzing = true;
                        started_new_supp = true;
                    }
                }
            }

            if needs_remerge {
                let base_opt = self
                    .db
                    .get_analysis(&tid)
                    .ok()
                    .flatten()
                    .or_else(|| self.tabs.get(&tid).and_then(|t| t.analysis.clone()));
                if let Some(base) = base_opt {
                    let merged = if supp_ids.is_empty() {
                        attach_supplements_to_analysis(&base, &[])
                    } else {
                        self.merge_supplements_into_analysis(&tid, base)
                    };
                    if let Some(tab) = self.tabs.get_mut(&tid) {
                        tab.analysis = Some(merged);
                    }
                }
            }

            if let Some(tab) = self.tabs.get_mut(&tid) {
                if started_new_supp {
                    if !self.analyzing_ids.contains(&tid) || tab.analysis_status_msg.is_none() {
                        tab.analysis_status_msg = Some("Detecting supplementary figures...".into());
                    }
                } else if any_supp_analyzing && tab.analysis_status_msg.is_none() {
                    tab.analysis_status_msg = Some("Detecting supplementary figures...".into());
                }
            }
        }
    }

    fn merge_supplements_into_analysis(
        &self,
        paper_id: &str,
        analysis: PaperAnalysis,
    ) -> PaperAnalysis {
        let supp_ids: Vec<String> = self
            .papers
            .iter()
            .find(|p| p.paper_id == paper_id)
            .map(|p| p.supplement_ids.clone())
            .unwrap_or_default();
        if supp_ids.is_empty() {
            return analysis;
        }
        let mut supp_analyses = Vec::new();
        for sid in supp_ids {
            if let Ok(Some(sa)) = self.db.get_analysis(&sid) {
                supp_analyses.push(sa);
            }
        }
        if supp_analyses.is_empty() {
            analysis
        } else {
            attach_supplements_to_analysis(&analysis, &supp_analyses)
        }
    }

    fn open_paper_tab(&mut self, paper_id: &str, activate: bool) {
        if !self.open_tab_ids.iter().any(|id| id == paper_id) {
            self.open_tab_ids.push(paper_id.to_string());
        }
        self.ensure_tab_loaded(paper_id);
        if activate {
            self.active_paper_id = Some(paper_id.to_string());
            self.mode = AppMode::Reader;
        }
        self.persist_open_tabs();
    }

    fn close_paper_tab(&mut self, paper_id: &str) {
        self.open_tab_ids.retain(|id| id != paper_id);
        self.tabs.remove(paper_id);
        if self.reader_view.split_paper_id.as_deref() == Some(paper_id) {
            self.reader_view.split_paper_id = None;
        }
        if self.active_paper_id.as_deref() == Some(paper_id) {
            self.active_paper_id = self.open_tab_ids.last().cloned();
            if self.active_paper_id.is_none() && self.mode == AppMode::Reader {
                self.mode = AppMode::Library;
            }
        }
        self.persist_open_tabs();
    }

    fn start_analysis_job(&mut self, paper_id: &str, force: bool) {
        if self.analyzing_ids.contains(paper_id) {
            return;
        }
        if force {
            self.failed_analysis_ids.remove(paper_id);
        }
        let Some(engine) = self.pdf_engine.clone() else {
            self.push_toast(true, "PDFium engine is unavailable for analysis.");
            return;
        };
        let Some(pdf_path) = self.paper_paths.get(paper_id).cloned() else {
            return;
        };
        let paper = self.papers.iter().find(|p| p.paper_id == paper_id).cloned();
        let is_supplement = paper.as_ref().map(|p| p.is_supplement).unwrap_or(false);
        let parent_paper_id = paper.as_ref().and_then(|p| p.parent_paper_id.clone());

        if !force {
            if let Ok(Some(existing)) = self.db.get_analysis(paper_id) {
                if existing.analysis_version == ANALYSIS_VERSION {
                    let merged = self.merge_supplements_into_analysis(paper_id, existing);
                    if let Some(tab) = self.tabs.get_mut(paper_id) {
                        tab.analysis = Some(merged);
                    }
                    return;
                }
            }
        }

        self.analyzing_ids.insert(paper_id.to_string());
        if let Some(tab) = self.tabs.get_mut(paper_id) {
            tab.analysis_status_msg = Some("Extracting text, references & abbreviations...".into());
        }

        let (api_key, _) = self.db.get_openai_api_key();
        let opts = AnalyzeOptions {
            models_dir: self.paths.models_dir.clone(),
            is_supplement,
            parent_paper_id,
            hide_preprint_banners: self.settings.hide_preprint_banners,
            auto_ai_refine: self.settings.auto_ai_refine_flagged,
            openai_api_key: api_key,
        };
        let pid = paper_id.to_string();
        let db = self.db.clone();
        let tx = self.bg_tx.clone();

        std::thread::Builder::new()
            .name(format!("litreader-analyze-{pid}"))
            .spawn(move || {
                let res = analyze_pdf_progressive(&engine, &pdf_path, &pid, &opts, |snap, evt| {
                    let _ = tx.send(BgMessage::AnalysisProgress {
                        paper_id: pid.clone(),
                        analysis: snap.clone(),
                        event: evt.clone(),
                    });
                });
                match res {
                    Ok(analysis) => {
                        if let Err(err) = db.save_analysis(&analysis) {
                            warn!("Failed to persist analysis for {pid}: {err}");
                        }
                        let final_analysis = db.get_analysis(&pid).ok().flatten().unwrap_or(analysis);
                        let _ = tx.send(BgMessage::AnalysisFinished {
                            paper_id: pid,
                            result: Ok(final_analysis),
                        });
                    }
                    Err(err) => {
                        let _ = tx.send(BgMessage::AnalysisFinished {
                            paper_id: pid,
                            result: Err(err.to_string()),
                        });
                    }
                }
            })
            .ok();
    }

    fn import_pdf_files(&mut self, paths: Vec<PathBuf>, open_last: bool) {
        if paths.is_empty() {
            return;
        }
        let db = self.db.clone();
        let pdfs_dir = self.paths.pdfs_dir.clone();
        let engine = self.pdf_engine.clone();
        let auto_rename = self.settings.auto_rename_pdfs;
        let hide_banners = self.settings.hide_preprint_banners;
        let tx = self.bg_tx.clone();
        self.busy_tasks += 1;
        self.busy_label = Some(format!("Importing {} PDF(s)...", paths.len()));

        std::thread::Builder::new()
            .name("litreader-import-pdfs".into())
            .spawn(move || {
                let mut imported_pids: Vec<String> = Vec::new();
                let mut last_pid: Option<String> = None;

                for src in paths {
                    if !src.is_file() {
                        continue;
                    }
                    let Some(fname) = src.file_name().map(|s| s.to_string_lossy().into_owned())
                    else {
                        continue;
                    };
                    let mut dst = pdfs_dir.join(&fname);
                    if src != dst {
                        if dst.exists() {
                            let stem = src
                                .file_stem()
                                .map(|s| s.to_string_lossy().into_owned())
                                .unwrap_or_else(|| "paper".into());
                            let mut idx = 2usize;
                            while pdfs_dir.join(format!("{stem}_{idx}.pdf")).exists() {
                                idx += 1;
                            }
                            dst = pdfs_dir.join(format!("{stem}_{idx}.pdf"));
                        }
                        if let Err(err) = std::fs::copy(&src, &dst) {
                            warn!("Failed copying {}: {err}", src.display());
                            continue;
                        }
                    }

                    if let Some(pid) = register_local_pdf_in_db(
                        &db,
                        &pdfs_dir,
                        engine.as_ref(),
                        &dst,
                        hide_banners,
                        auto_rename,
                    ) {
                        imported_pids.push(pid.clone());
                        last_pid = Some(pid);
                    }
                }

                let imported = imported_pids.len();
                let _ = tx.send(BgMessage::LibraryRefreshed);
                if imported > 0 {
                    let _ = tx.send(BgMessage::AutoCheckDuplicates);
                }
                let _ = tx.send(BgMessage::Toast {
                    is_error: false,
                    text: if imported > 0 {
                        format!("Imported {imported} PDF(s) — verifying metadata...")
                    } else {
                        "Imported 0 PDF(s).".to_string()
                    },
                });
                if open_last {
                    if let Some(pid) = last_pid {
                        let _ = tx.send(BgMessage::OpenPaperAfterImport(pid));
                    }
                }

                spawn_background_verify_batch(
                    "litreader-auto-verify-import",
                    db,
                    pdfs_dir,
                    tx,
                    imported_pids,
                    auto_rename,
                    120,
                    1,
                );
            })
            .ok();
    }

    fn poll_background_events(&mut self, ctx: &Context) {
        // 1. Poll GPU-ready PDF bitmaps and failures from dedicated PDFium worker
        if let Some(ref engine) = self.pdf_engine {
            self.textures.pump_ready(ctx, engine);
        }

        // 2. Poll embedded HTTP/HTTPS bridge events (Browser Clipper & Microsoft Word Add-in)
        let mut trigger_auto_dup_check = false;
        let mut trigger_retraction_ids: Vec<String> = Vec::new();
        let mut bridge_events = Vec::new();
        if let Some(ref mut bridge) = self.bridge {
            while let Ok(evt) = bridge.events_rx.try_recv() {
                bridge_events.push(evt);
            }
        }
        for evt in bridge_events {
            match evt {
                BridgeEvent::LibraryChanged { reason } => {
                    self.reload_library_cache();
                    let msg = if reason == "clipper_verified" {
                        "Verified clipped paper metadata.".to_string()
                    } else {
                        format!("Library updated ({reason}).")
                    };
                    self.push_toast(false, msg);
                    if self.settings.auto_check_duplicates
                        && (reason == "clipper_import" || reason == "clipper_verified")
                    {
                        trigger_auto_dup_check = true;
                    }
                    if self.settings.auto_check_retractions
                        && (reason == "clipper_import" || reason == "clipper_verified")
                    {
                        // Check the most recently added 3 papers cleanly against Retraction Watch
                        let mut recent: Vec<&PaperSummary> = self
                            .papers
                            .iter()
                            .filter(|p| !p.is_supplement && !p.is_retracted)
                            .collect();
                        recent.sort_by(|a, b| b.added_at.cmp(&a.added_at));
                        for p in recent.into_iter().take(3) {
                            trigger_retraction_ids.push(p.paper_id.clone());
                        }
                    }
                }
                BridgeEvent::OpenPaperInApp { paper_id } => {
                    self.reload_library_cache();
                    self.open_paper_tab(&paper_id, true);
                    self.window_hidden_to_tray = false;
                    ctx.send_viewport_cmd(ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(ViewportCommand::Focus);
                }
                BridgeEvent::FocusAppWindow => {
                    self.window_hidden_to_tray = false;
                    ctx.send_viewport_cmd(ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(ViewportCommand::Focus);
                }
                BridgeEvent::WordPickerRequested(req) => {
                    self.reload_library_cache();
                    // Open ONLY the docked Word companion sidebar (never raise the main IterLit app!)
                    self.word_sidebar.open_for_picker_request(req);
                }
                BridgeEvent::WordSidebarToggle { snapshot } => {
                    self.reload_library_cache();
                    if let Some(cancelled_sid) = self.word_sidebar.handle_toggle(snapshot)
                        && let Some(ref bridge) = self.bridge
                    {
                        let _ = bridge
                            .resolve_word_picker(&cancelled_sid, WordPickerResolution::Cancel);
                    }
                }
                BridgeEvent::WordDocStateUpdated {
                    snapshot,
                    status_msg,
                } => {
                    self.word_sidebar.apply_snapshot(snapshot, status_msg);
                }
            }
            ctx.request_repaint();
        }

        // 3. Poll single-instance IPC (second launch opening a .pdf via OS association)
        let mut incoming_pdfs = Vec::new();
        let mut show_req = false;
        if let Some(ref guard) = self.single_instance {
            incoming_pdfs = guard.poll_incoming_pdfs();
            show_req = guard.take_show_request();
        }
        if show_req || !incoming_pdfs.is_empty() {
            self.window_hidden_to_tray = false;
            ctx.send_viewport_cmd(ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(ViewportCommand::Focus);
        }
        if !incoming_pdfs.is_empty() {
            self.import_pdf_files(incoming_pdfs, true);
        }

        // 4. Poll system tray menu commands
        let tray_cmds = self
            .tray
            .as_ref()
            .map(|t| t.poll_commands())
            .unwrap_or_default();
        for cmd in tray_cmds {
            match cmd {
                TrayCommand::ShowWindow => {
                    self.window_hidden_to_tray = false;
                    ctx.send_viewport_cmd(ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(ViewportCommand::Focus);
                }
                TrayCommand::ToggleCloseToTray(v) => {
                    self.settings.close_to_tray = v;
                    let _ = self.db.save_settings(&self.settings, None);
                    if let Some(ref t) = self.tray {
                        t.sync_checks(self.settings.close_to_tray, self.settings.start_at_login);
                    }
                }
                TrayCommand::ToggleStartAtLogin(v) => {
                    self.settings.start_at_login = v;
                    let _ = set_auto_start_login(v);
                    let _ = self.db.save_settings(&self.settings, None);
                    if let Some(ref t) = self.tray {
                        t.sync_checks(self.settings.close_to_tray, self.settings.start_at_login);
                    }
                }
                TrayCommand::OpenPdfsFolder => {
                    let _ = open::that_detached(&self.paths.pdfs_dir);
                }
                TrayCommand::Quit => {
                    self.quitting = true;
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
            }
        }

        // 5. Poll background worker messages
        while let Ok(msg) = self.bg_rx.try_recv() {
            match msg {
                BgMessage::Toast { is_error, text } => {
                    self.busy_tasks = self.busy_tasks.saturating_sub(1);
                    if self.busy_tasks == 0 {
                        self.busy_label = None;
                    }
                    self.push_toast(is_error, text);
                }
                BgMessage::LibraryRefreshed => {
                    self.reload_library_cache();
                }
                BgMessage::TabPagesLoaded {
                    paper_id,
                    page_sizes,
                    raw_pages,
                } => {
                    if let Some(tab) = self.tabs.get_mut(&paper_id) {
                        tab.load_error = None;
                        if !page_sizes.is_empty() {
                            tab.page_sizes = page_sizes;
                        }
                        for rp in raw_pages {
                            tab.raw_pages.insert(rp.page, rp);
                        }
                    }
                }
                BgMessage::PdfLoadFailed { paper_id, error } => {
                    if let Some(tab) = self.tabs.get_mut(&paper_id) {
                        tab.load_error = Some(error);
                    }
                }
                BgMessage::AnalysisProgress {
                    paper_id,
                    analysis,
                    event,
                } => {
                    let progress_msg = event.message;
                    let merged = self.merge_supplements_into_analysis(&paper_id, analysis);
                    if let Some(tab) = self.tabs.get_mut(&paper_id) {
                        if !merged.page_sizes.is_empty() {
                            tab.page_sizes = merged.page_sizes.clone();
                        }
                        tab.analysis = Some(merged);
                        tab.analysis_status_msg = Some(progress_msg.clone());
                    }
                    let parent_tab_ids: Vec<String> = self
                        .tabs
                        .keys()
                        .filter(|tid| {
                            self.papers.iter().any(|p| {
                                p.paper_id == **tid
                                    && p.supplement_ids.iter().any(|s| s == &paper_id)
                            })
                        })
                        .cloned()
                        .collect();
                    for parent_tid in parent_tab_ids {
                        if !self.analyzing_ids.contains(&parent_tid) {
                            if let Some(parent_tab) = self.tabs.get_mut(&parent_tid) {
                                parent_tab.analysis_status_msg =
                                    Some(format!("Supplement: {progress_msg}"));
                            }
                        }
                    }
                }
                BgMessage::AnalysisFinished { paper_id, result } => {
                    self.analyzing_ids.remove(&paper_id);
                    let parent_tab_ids: Vec<String> = self
                        .tabs
                        .keys()
                        .filter(|tid| {
                            self.papers.iter().any(|p| {
                                p.paper_id == **tid
                                    && p.supplement_ids.iter().any(|s| s == &paper_id)
                            })
                        })
                        .cloned()
                        .collect();
                    match result {
                        Ok(analysis) => {
                            self.failed_analysis_ids.remove(&paper_id);
                            let is_supp = analysis.is_supplement
                                || self
                                    .papers
                                    .iter()
                                    .find(|p| p.paper_id == paper_id)
                                    .is_some_and(|p| {
                                        p.is_supplement || p.parent_paper_id.is_some()
                                    })
                                || !parent_tab_ids.is_empty();
                            let supp_fig_count = analysis.figures.len();
                            let supp_tab_open = self.tabs.contains_key(&paper_id);
                            let merged = self.merge_supplements_into_analysis(&paper_id, analysis);
                            let n_figs = merged.figures.len();
                            let n_refs = merged.citations.len();
                            let own_still_active = self.has_active_analysis_for_tab(&paper_id);
                            if let Some(tab) = self.tabs.get_mut(&paper_id) {
                                if !merged.page_sizes.is_empty() {
                                    tab.page_sizes = merged.page_sizes.clone();
                                }
                                tab.analysis = Some(merged);
                                tab.analysis_status_msg = if own_still_active {
                                    Some("Detecting supplementary figures...".into())
                                } else {
                                    None
                                };
                            }
                            for parent_tid in &parent_tab_ids {
                                let base_opt = self
                                    .db
                                    .get_analysis(parent_tid)
                                    .ok()
                                    .flatten()
                                    .or_else(|| {
                                        self.tabs
                                            .get(parent_tid)
                                            .and_then(|t| t.analysis.clone())
                                    });
                                if let Some(base) = base_opt {
                                    let parent_merged =
                                        self.merge_supplements_into_analysis(parent_tid, base);
                                    if let Some(parent_tab) = self.tabs.get_mut(parent_tid) {
                                        parent_tab.analysis = Some(parent_merged);
                                    }
                                }
                                if !self.has_active_analysis_for_tab(parent_tid) {
                                    if let Some(parent_tab) = self.tabs.get_mut(parent_tid) {
                                        parent_tab.analysis_status_msg = None;
                                    }
                                }
                            }
                            self.reload_library_cache();
                            if is_supp {
                                if supp_fig_count > 0 {
                                    self.push_toast(
                                        false,
                                        format!("Linked {supp_fig_count} supplementary figure(s)."),
                                    );
                                } else if supp_tab_open {
                                    self.push_toast(
                                        false,
                                        format!(
                                            "Analysis ready: {n_figs} figures, {n_refs} references."
                                        ),
                                    );
                                }
                            } else {
                                self.push_toast(
                                    false,
                                    format!(
                                        "Analysis ready: {n_figs} figures, {n_refs} references."
                                    ),
                                );
                            }
                        }
                        Err(err) => {
                            self.failed_analysis_ids.insert(paper_id.clone());
                            let own_still_active = self.has_active_analysis_for_tab(&paper_id);
                            if let Some(tab) = self.tabs.get_mut(&paper_id) {
                                tab.analysis_status_msg = if own_still_active {
                                    Some("Detecting supplementary figures...".into())
                                } else {
                                    None
                                };
                            }
                            for parent_tid in &parent_tab_ids {
                                if !self.has_active_analysis_for_tab(parent_tid) {
                                    if let Some(parent_tab) = self.tabs.get_mut(parent_tid) {
                                        parent_tab.analysis_status_msg = None;
                                    }
                                }
                            }
                            self.push_toast(true, format!("Analysis error: {err}"));
                        }
                    }
                }
                BgMessage::FigureRedetected {
                    paper_id,
                    figure_id,
                    figure_bbox,
                    panels,
                    suspect_panels,
                    refine_issues,
                } => {
                    if let Some(ref mut ed) = self.reader_view.panel_editor {
                        if ed.figure.id == figure_id
                            && (ed.figure.source_paper_id == paper_id || ed.paper_id == paper_id)
                        {
                            ed.figure.bbox = figure_bbox;
                            ed.apply_redetected_panels(panels, suspect_panels, refine_issues);
                        }
                    }
                }
                BgMessage::FigureRedetectFailed {
                    paper_id,
                    figure_id,
                    error,
                } => {
                    if let Some(ref mut ed) = self.reader_view.panel_editor {
                        if ed.figure.id == figure_id
                            && (ed.figure.source_paper_id == paper_id || ed.paper_id == paper_id)
                        {
                            ed.status_msg = None;
                            ed.error_msg = Some(format!("Re-detect failed: {error}"));
                        }
                    }
                    self.push_toast(true, format!("Re-detect failed: {error}"));
                }
                BgMessage::FigureVlmRefined {
                    paper_id,
                    figure_id,
                    panels,
                } => match panels {
                    Ok(Some(new_panels)) => {
                        match self
                            .db
                            .save_manual_panel_override(&paper_id, &figure_id, &new_panels, None)
                        {
                            Ok(()) => {
                                if let Some(ref mut ed) = self.reader_view.panel_editor {
                                    if ed.figure.id == figure_id
                                        && (ed.figure.source_paper_id == paper_id
                                            || ed.paper_id == paper_id)
                                    {
                                        ed.apply_vlm_panels(new_panels);
                                    }
                                }
                                self.sync_updated_figure_across_ui(&paper_id, &figure_id);
                                self.push_toast(false, "OpenAI Vision panel refinement saved.");
                            }
                            Err(err) => {
                                if let Some(ref mut ed) = self.reader_view.panel_editor {
                                    ed.status_msg = None;
                                    ed.error_msg =
                                        Some(format!("Failed saving AI refined panels: {err}"));
                                }
                                self.push_toast(
                                    true,
                                    format!("Failed saving AI refined panels: {err}"),
                                );
                            }
                        }
                    }
                    Ok(None) => {
                        if let Some(ref mut ed) = self.reader_view.panel_editor {
                            ed.error_msg = None;
                            ed.status_msg =
                                Some("OpenAI Vision returned no panel changes.".into());
                        }
                        self.push_toast(false, "OpenAI Vision returned no panel changes.");
                    }
                    Err(err) => {
                        if let Some(ref mut ed) = self.reader_view.panel_editor {
                            ed.status_msg = None;
                            ed.error_msg = Some(format!("AI refine failed: {err}"));
                        }
                        self.push_toast(true, format!("AI refine failed: {err}"));
                    }
                },
                BgMessage::CitationGraphLoaded(res) => match res {
                    Ok(resp) => {
                        self.graph_view.apply_response(resp);
                    }
                    Err(err) => {
                        self.graph_view.loading = false;
                        self.graph_view.error = Some(err);
                    }
                },
                BgMessage::ExternalNodeAdded { node_id, paper } => {
                    self.graph_view.mark_node_in_library(&node_id, &paper);
                    self.reload_library_cache();
                    self.push_toast(false, format!("Added \"{}\" to Library.", paper.title));
                    if self.settings.auto_check_duplicates {
                        trigger_auto_dup_check = true;
                    }
                }
                BgMessage::DuplicatesLoaded(groups) => {
                    self.duplicate_group_count = groups.len();
                    self.cached_duplicate_groups = groups.clone();
                    if self.duplicate_group_count == 0 {
                        self.last_notified_dup_sig.clear();
                    } else {
                        self.last_notified_dup_sig = duplicate_groups_signature(&groups);
                    }
                    self.duplicates_modal.set_groups(groups);
                }
                BgMessage::BackgroundDuplicatesChecked { groups, notify } => {
                    self.duplicate_group_count = groups.len();
                    self.cached_duplicate_groups = groups.clone();
                    if self.duplicates_modal.open {
                        self.duplicates_modal.set_groups(groups.clone());
                    }
                    let sig = duplicate_groups_signature(&groups);
                    if groups.is_empty() {
                        self.last_notified_dup_sig.clear();
                    } else if notify
                        && !self.duplicates_modal.open
                        && sig != self.last_notified_dup_sig
                    {
                        self.last_notified_dup_sig = sig;
                        self.push_toast_with_action(
                            false,
                            format!("Found {} duplicate paper group(s).", groups.len()),
                            ToastAction::OpenDuplicates,
                        );
                    }
                }
                BgMessage::AutoCheckDuplicates => {
                    if self.settings.auto_check_duplicates {
                        trigger_auto_dup_check = true;
                    }
                }
                BgMessage::AutoCheckRetractions(pids) => {
                    if self.settings.auto_check_retractions {
                        trigger_retraction_ids.extend(pids);
                    }
                }
                BgMessage::CslCatalogLoaded {
                    for_sidebar,
                    result,
                } => {
                    if for_sidebar {
                        self.word_sidebar.catalog_loading = false;
                        match result {
                            Ok(entries) => {
                                self.word_sidebar.catalog_results = entries;
                                self.word_sidebar.catalog_error = None;
                            }
                            Err(err) => {
                                self.word_sidebar.catalog_error = Some(err);
                            }
                        }
                    } else {
                        self.settings_modal.csl_catalog_loading = false;
                        match result {
                            Ok(entries) => {
                                self.settings_modal.csl_catalog_results = entries;
                                self.settings_modal.csl_catalog_error = None;
                            }
                            Err(err) => {
                                self.settings_modal.csl_catalog_error = Some(err);
                            }
                        }
                    }
                }
                BgMessage::CslStyleInstalled {
                    for_sidebar,
                    set_as_default,
                    result,
                } => {
                    if for_sidebar {
                        self.word_sidebar.installing_style_id = None;
                        match result {
                            Ok(info) => {
                                self.word_sidebar.style_id = info.id.clone();
                                for e in &mut self.word_sidebar.catalog_results {
                                    if e.id == info.id {
                                        e.installed = true;
                                    }
                                }
                                self.word_sidebar.set_status(
                                    false,
                                    format!("Installed & applied {}", info.name),
                                );
                                if let Some(sid) = self.word_sidebar.active_session_id.take() {
                                    if let Some(ref bridge) = self.bridge {
                                        let _ = bridge.resolve_word_picker(
                                            &sid,
                                            WordPickerResolution::ChangeStyle {
                                                style_id: info.id.clone(),
                                            },
                                        );
                                    }
                                } else if let Some(ref bridge) = self.bridge {
                                    self.word_sidebar.note_word_command_dispatched();
                                    bridge.queue_word_sidebar_command(
                                        WordSidebarCommand::ChangeStyle {
                                            style_id: info.id.clone(),
                                        },
                                    );
                                    spawn_trigger_word_apply_pending(&self.paths.data_dir, true);
                                }
                            }
                            Err(err) => {
                                self.word_sidebar
                                    .set_status(true, format!("Style install failed: {err}"));
                            }
                        }
                    } else {
                        self.settings_modal.csl_installing_id = None;
                        match result {
                            Ok(info) => {
                                for e in &mut self.settings_modal.csl_catalog_results {
                                    if e.id == info.id {
                                        e.installed = true;
                                    }
                                }
                                if set_as_default {
                                    self.settings_modal.draft.default_citation_style =
                                        info.id.clone();
                                    self.settings.default_citation_style = info.id.clone();
                                    let _ = self.db.save_settings(&self.settings, None);
                                }
                                self.settings_modal.set_status(
                                    false,
                                    format!("Installed CSL style: {}", info.name),
                                );
                            }
                            Err(err) => {
                                self.settings_modal
                                    .set_status(true, format!("Style install failed: {err}"));
                            }
                        }
                    }
                }
                BgMessage::SettingsStatus {
                    is_error,
                    text,
                    backups,
                } => {
                    self.settings_modal.busy = false;
                    self.settings_modal.set_status(is_error, text);
                    if let Some(b) = backups {
                        self.settings_modal.backups = b;
                    }
                }
                BgMessage::WordSetupDone {
                    is_error,
                    text,
                    status,
                    https_running,
                } => {
                    self.settings_modal.busy = false;
                    if let Some(st) = status {
                        self.settings_modal.word_global_installed = st.global_plugin.installed;
                        self.settings_modal.word_global_supported = st.global_plugin.supported;
                        self.settings_modal.word_startup_dir = st.global_plugin.startup_dir;
                        self.settings_modal.word_cert_trusted = st.cert_trusted;
                        self.settings_modal.word_manifest_registered = st.manifest_registered;
                        self.settings_modal.word_normal_installed =
                            st.normal_template.normal_template_installed;
                    }
                    if let Some(running) = https_running {
                        self.settings_modal.word_https_running = running;
                    } else if let Some(ref b) = self.bridge {
                        self.settings_modal.word_https_running = b
                            .state
                            .https_running
                            .load(std::sync::atomic::Ordering::Relaxed);
                    }
                    self.settings_modal.set_status(is_error, text);
                }
                BgMessage::ImportStatus { is_error, text } => {
                    self.import_modal.busy = false;
                    self.import_modal.set_status(is_error, text);
                    self.reload_library_cache();
                    if !is_error && self.settings.auto_check_duplicates {
                        trigger_auto_dup_check = true;
                    }
                }
                BgMessage::OpenPaperAfterImport(pid) => {
                    self.reload_library_cache();
                    self.open_paper_tab(&pid, true);
                }
                BgMessage::ModelsDownloadProgress(prog) => {
                    let label = if prog.stage == "extracting" {
                        "Extracting AI panel models...".to_string()
                    } else if let Some(frac) = prog.fraction {
                        format!("Downloading AI models ({:.0}%)...", frac * 100.0)
                    } else {
                        let mb = prog.downloaded_bytes as f64 / (1024.0 * 1024.0);
                        format!("Downloading AI models ({mb:.1} MB)...")
                    };
                    self.models_download_label = Some(label.clone());
                    self.settings_modal.models_downloading = true;
                    self.settings_modal.models_download_progress = prog.fraction;
                    self.settings_modal.models_download_label = Some(label);
                }
                BgMessage::ModelsInstallFinished {
                    target_dir,
                    result,
                    manual,
                } => {
                    self.models_downloading = false;
                    self.models_download_label = None;
                    self.settings_modal.models_downloading = false;
                    self.settings_modal.models_download_progress = None;
                    self.settings_modal.models_download_label = None;
                    match result {
                        Ok(status) => {
                            self.paths.models_dir = target_dir;
                            clear_neural_models_cache();
                            clear_ocr_cache();
                            self.models_status = status.clone();
                            self.settings_modal.models_status = status.clone();
                            let msg = format!(
                                "Offline panel-detection AI models ready ({}/{})!",
                                status.installed_count, status.total_count
                            );
                            if manual || self.settings_modal.open {
                                self.settings_modal.set_status(false, msg.clone());
                            }
                            self.push_toast(false, msg);
                        }
                        Err(err) => {
                            warn!("AI panel models install failed: {err}");
                            self.models_status = inspect_panel_models(&self.paths.models_dir);
                            self.settings_modal.models_status = self.models_status.clone();
                            if manual || self.settings_modal.open {
                                self.settings_modal.set_status(
                                    true,
                                    format!("AI models download failed: {err}"),
                                );
                            }
                            if manual {
                                self.push_toast(true, format!("AI models install failed: {err}"));
                            } else {
                                self.push_toast_with_action(
                                    false,
                                    "Offline AI panel models not installed yet — download or import in Settings.",
                                    ToastAction::OpenSettings,
                                );
                            }
                        }
                    }
                }
            }
            ctx.request_repaint();
        }

        if trigger_auto_dup_check {
            self.spawn_background_duplicate_check(true);
            ctx.request_repaint();
        }
        if !trigger_retraction_ids.is_empty() && self.settings.auto_check_retractions {
            self.spawn_lightweight_retraction_check(trigger_retraction_ids);
            ctx.request_repaint();
        }

        // 6. Periodic watched-folder scan (every 30s if enabled)
        if self.settings.watched_folder_enabled
            && !self.settings.watched_folder_path.trim().is_empty()
            && self.last_watched_scan.elapsed() >= Duration::from_secs(30)
        {
            self.last_watched_scan = Instant::now();
            self.spawn_watched_folder_scan(false);
        }

        // Clear expired toast
        if let Some((_, _, until)) = &self.toast {
            if Instant::now() > *until {
                self.toast = None;
                self.toast_action = None;
            }
        }
    }

    fn spawn_watched_folder_scan(&mut self, notify_if_zero: bool) {
        let dir = PathBuf::from(self.settings.watched_folder_path.trim());
        if !dir.is_dir() {
            if notify_if_zero {
                self.push_toast(true, "Watched folder path does not exist.");
            }
            return;
        }
        let db = self.db.clone();
        let pdfs_dir = self.paths.pdfs_dir.clone();
        let engine = self.pdf_engine.clone();
        let auto_rename = self.settings.auto_rename_pdfs;
        let hide_banners = self.settings.hide_preprint_banners;
        let tx = self.bg_tx.clone();
        std::thread::Builder::new()
            .name("litreader-watched-scan".into())
            .spawn(move || match scan_watched_folder_new_pdfs(&db, &dir, &pdfs_dir) {
                Ok(added_paths) => {
                    let mut imported_pids: Vec<String> = Vec::new();
                    for dst in added_paths {
                        if let Some(pid) = register_local_pdf_in_db(
                            &db,
                            &pdfs_dir,
                            engine.as_ref(),
                            &dst,
                            hide_banners,
                            auto_rename,
                        ) {
                            imported_pids.push(pid);
                        }
                    }
                    if !imported_pids.is_empty() {
                        let count = imported_pids.len();
                        let _ = tx.send(BgMessage::LibraryRefreshed);
                        let _ = tx.send(BgMessage::AutoCheckDuplicates);
                        let _ = tx.send(BgMessage::Toast {
                            is_error: false,
                            text: format!(
                                "Imported {count} new PDF(s) from watched folder — verifying metadata..."
                            ),
                        });
                        spawn_background_verify_batch(
                            "litreader-auto-verify-watched",
                            db,
                            pdfs_dir,
                            tx,
                            imported_pids,
                            auto_rename,
                            120,
                            1,
                        );
                    } else if notify_if_zero {
                        let _ = tx.send(BgMessage::Toast {
                            is_error: false,
                            text: "No new PDFs found in watched folder.".into(),
                        });
                    }
                }
                Err(err) => {
                    if notify_if_zero {
                        let _ = tx.send(BgMessage::Toast {
                            is_error: true,
                            text: format!("Watched folder scan failed: {err}"),
                        });
                    }
                }
            })
            .ok();
    }

    fn spawn_panel_models_download(&mut self, manual: bool) {
        if self.models_downloading {
            return;
        }
        self.models_downloading = true;
        self.models_download_label = Some("Downloading AI models...".to_string());
        self.settings_modal.models_downloading = true;
        self.settings_modal.models_download_progress = Some(0.0);
        self.settings_modal.models_download_label =
            Some("Connecting to GitHub Releases...".to_string());
        if manual {
            self.settings_modal
                .set_status(false, "Downloading offline panel-detection AI models (~100 MB)...");
        }

        let target_dir = resolve_writable_models_dir(&self.paths);
        let tx = self.bg_tx.clone();
        std::thread::Builder::new()
            .name("iterlit-models-download".into())
            .spawn(move || {
                let tx_prog = tx.clone();
                let res = download_and_install_panel_models(&target_dir, None, move |prog| {
                    let _ = tx_prog.send(BgMessage::ModelsDownloadProgress(prog));
                })
                .map_err(|e| e.to_string());
                let _ = tx.send(BgMessage::ModelsInstallFinished {
                    target_dir,
                    result: res,
                    manual,
                });
            })
            .ok();
    }

    fn spawn_panel_models_zip_install(&mut self, zip_path: PathBuf) {
        if self.models_downloading {
            return;
        }
        self.models_downloading = true;
        self.models_download_label = Some("Extracting AI panel models...".to_string());
        self.settings_modal.models_downloading = true;
        self.settings_modal.models_download_progress = Some(0.5);
        self.settings_modal.models_download_label =
            Some("Extracting AI panel models from ZIP...".to_string());
        self.settings_modal
            .set_status(false, format!("Installing models from {}...", zip_path.display()));

        let target_dir = resolve_writable_models_dir(&self.paths);
        let tx = self.bg_tx.clone();
        std::thread::Builder::new()
            .name("iterlit-models-zip-install".into())
            .spawn(move || {
                // Allow custom or official ZIP archives when manually imported by the user
                let res = install_panel_models_from_zip(&zip_path, &target_dir, false)
                    .map_err(|e| e.to_string());
                let _ = tx.send(BgMessage::ModelsInstallFinished {
                    target_dir,
                    result: res,
                    manual: true,
                });
            })
            .ok();
    }

    fn open_settings_modal(&mut self) {
        self.settings = self.db.get_settings().unwrap_or_default();
        let backups = list_backups(&self.paths.db_path).unwrap_or_default();
        self.models_status = inspect_panel_models(&self.paths.models_dir);
        self.settings_modal.models_status = self.models_status.clone();
        self.settings_modal.models_ort_available = find_ort_dylib().is_some();
        self.settings_modal.models_downloading = self.models_downloading;
        self.settings_modal.models_download_label = self.models_download_label.clone();
        self.settings_modal.extension_dir = Some(self.paths.extension_dir.clone());
        self.settings_modal.word_addin_dir = Some(self.paths.word_addin_dir.clone());
        self.settings_modal.styles_dir = Some(self.paths.styles_dir.clone());
        let ws = get_word_setup_status(&self.paths.certs_dir, &self.paths.word_addin_dir);
        self.settings_modal.word_global_installed = ws.global_plugin.installed;
        self.settings_modal.word_global_supported = ws.global_plugin.supported;
        self.settings_modal.word_startup_dir = ws.global_plugin.startup_dir;
        self.settings_modal.word_normal_installed = ws.normal_template.normal_template_installed;
        self.settings_modal.word_cert_trusted = ws.cert_trusted;
        self.settings_modal.word_manifest_registered = ws.manifest_registered;
        if let Some(ref b) = self.bridge {
            self.settings_modal.word_https_running = b
                .state
                .https_running
                .load(std::sync::atomic::Ordering::Relaxed);
            self.settings_modal.word_https_port = b.https_port;
        }
        self.settings_modal.open_with(self.settings.clone(), backups);
    }

    fn handle_global_shortcuts(&mut self, ctx: &Context) {
        self.command_palette.handle_shortcut(ctx);
        if self.command_palette.open || ctx.egui_wants_keyboard_input() {
            return;
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::L)) {
            self.mode = AppMode::Library;
        } else if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::G)) {
            self.mode = AppMode::Graph;
        } else if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND | Modifiers::SHIFT, Key::H)) {
            self.mode = AppMode::NotesHub;
        } else if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Comma)) {
            self.open_settings_modal();
        } else if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::W)) {
            if self.mode == AppMode::Reader {
                if let Some(pid) = self.active_paper_id.clone() {
                    self.close_paper_tab(&pid);
                }
            }
        } else if ctx.input_mut(|i| i.consume_key(Modifiers::CTRL, Key::Tab)) {
            if self.open_tab_ids.len() > 1 {
                if let Some(cur) = &self.active_paper_id {
                    if let Some(idx) = self.open_tab_ids.iter().position(|id| id == cur) {
                        let next = (idx + 1) % self.open_tab_ids.len();
                        let pid = self.open_tab_ids[next].clone();
                        self.open_paper_tab(&pid, true);
                    }
                }
            }
        }
    }

    fn handle_library_actions(&mut self, actions: Vec<LibraryAction>, ctx: &Context) {
        for act in actions {
            match act {
                LibraryAction::OpenPaper(pid) => self.open_paper_tab(&pid, true),
                LibraryAction::OpenPaperInSplit(pid) => {
                    self.ensure_tab_loaded(&pid);
                    self.reader_view.split_paper_id = Some(pid);
                    self.mode = AppMode::Reader;
                }
                LibraryAction::OpenCitationGraph(seed_pid) => {
                    if let Some(pid) = seed_pid {
                        self.graph_view.focus_library_paper(pid);
                    }
                    self.mode = AppMode::Graph;
                }
                LibraryAction::ImportPdfFiles(paths) => self.import_pdf_files(paths, true),
                LibraryAction::AttachPdfToPaper(pid, src) => {
                    if src.is_file() {
                        let fname = src
                            .file_name()
                            .map(|s| s.to_string_lossy().into_owned())
                            .unwrap_or_else(|| format!("{pid}.pdf"));
                        let dst = self.paths.pdfs_dir.join(&fname);
                        if src == dst || std::fs::copy(&src, &dst).is_ok() {
                            let mut pages = 1usize;
                            let mut raw_pages_opt: Option<Vec<RawPageData>> = None;
                            if let Some(ref eng) = self.pdf_engine
                                && let Ok((meta, raw_pages)) =
                                    eng.extract_all_pages_data(&dst, self.settings.hide_preprint_banners)
                            {
                                pages = meta.page_count.max(1);
                                let page_texts: Vec<String> =
                                    raw_pages.iter().map(|p| p.full_text.clone()).collect();
                                let _ = self.db.index_paper_fulltext_pages(&pid, &dst, &page_texts);
                                raw_pages_opt = Some(raw_pages);
                            }
                            let _ = self.db.attach_pdf_to_paper(&pid, &dst, pages);
                            let anns = import_embedded_annotations_into_db(
                                &self.db,
                                &pid,
                                &dst,
                                raw_pages_opt.as_deref(),
                            )
                            .unwrap_or(0);
                            if self.settings.auto_rename_pdfs {
                                let _ = rename_paper_pdf_clean(&self.db, &self.paths.pdfs_dir, &pid);
                            }
                            self.reload_library_cache();
                            let msg = if anns > 0 {
                                format!("Attached PDF & imported {anns} embedded annotation(s).")
                            } else {
                                "Attached PDF to paper.".to_string()
                            };
                            self.push_toast(false, msg);
                        }
                    }
                }
                LibraryAction::SearchQueryChanged(q) => self.run_fts_search(&q),
                LibraryAction::ToggleRead(pid, is_read) => {
                    let _ = self.db.update_paper_status(&pid, Some(is_read), None);
                    self.reload_library_cache();
                }
                LibraryAction::ToggleStar(pid, is_starred) => {
                    let _ = self.db.update_paper_status(&pid, None, Some(is_starred));
                    self.reload_library_cache();
                }
                LibraryAction::DeletePaper(pid, delete_ref) => {
                    if delete_ref {
                        self.close_paper_tab(&pid);
                        let _ = self.db.delete_paper(&pid, true);
                    } else {
                        self.close_paper_tab(&pid);
                        let _ = self.db.remove_paper_pdf(&pid, Some(&self.paths.pdfs_dir));
                    }
                    self.reload_library_cache();
                    if delete_ref
                        && (self.duplicate_group_count > 0 || self.settings.auto_check_duplicates)
                    {
                        self.spawn_background_duplicate_check(false);
                    }
                }
                LibraryAction::VerifyMetadata(pid) => self.spawn_verify_metadata(pid),
                LibraryAction::UpdateMetadata(pid, fields) => {
                    let _ = self.db.update_paper_metadata(&pid, &fields);
                    if self.settings.auto_rename_pdfs {
                        let _ = rename_paper_pdf_clean(&self.db, &self.paths.pdfs_dir, &pid);
                    }
                    self.reload_library_cache();
                    self.push_toast(false, "Metadata saved.");
                }
                LibraryAction::DownloadOa(pid) => self.spawn_oa_download(pid),
                LibraryAction::RenameCleanPdf(pid) => {
                    match rename_paper_pdf_clean(&self.db, &self.paths.pdfs_dir, &pid) {
                        Ok(Some(new_p)) => {
                            self.reload_library_cache();
                            self.push_toast(
                                false,
                                format!(
                                    "Renamed to {}",
                                    new_p.file_name().unwrap_or_default().to_string_lossy()
                                ),
                            );
                        }
                        Ok(None) => self.push_toast(false, "PDF filename is already clean."),
                        Err(err) => self.push_toast(true, format!("Rename failed: {err}")),
                    }
                }
                LibraryAction::CheckAlerts(ids) => self.spawn_check_alerts(ids),
                LibraryAction::DismissPublishedAlert(pid) => {
                    let _ = self.db.dismiss_published_alert(&pid);
                    self.reload_library_cache();
                }
                LibraryAction::UpgradePreprintToPublished(pid) => self.spawn_upgrade_preprint(pid),
                LibraryAction::SetTags(pid, tags) => {
                    let _ = self.db.set_paper_tags(&pid, &tags);
                    self.reload_library_cache();
                }
                LibraryAction::SetCollections(pid, cids) => {
                    let _ = self.db.set_paper_collections(&pid, &cids);
                    self.reload_library_cache();
                }
                LibraryAction::CreateCollection(name, color) => {
                    let _ = self.db.create_collection(&name, &color);
                    self.reload_library_cache();
                }
                LibraryAction::DeleteCollection(cid) => {
                    let _ = self.db.delete_collection(&cid);
                    self.reload_library_cache();
                }
                LibraryAction::OpenSmartCollectionModal(edit_item) => match edit_item {
                    Some(item) => self.smart_modal.open_edit(&item),
                    None => self.smart_modal.open_new(),
                },
                LibraryAction::DeleteSmartCollection(id) => {
                    let _ = self.db.delete_smart_collection(&id);
                    self.reload_library_cache();
                }
                LibraryAction::BulkAction {
                    paper_ids,
                    action,
                    value,
                } => {
                    let is_delete = action == "delete";
                    if is_delete {
                        for pid in &paper_ids {
                            self.close_paper_tab(pid);
                        }
                    }
                    let _ = self.db.bulk_action(&paper_ids, &action, value.as_deref());
                    self.reload_library_cache();
                    if is_delete
                        && (self.duplicate_group_count > 0 || self.settings.auto_check_duplicates)
                    {
                        self.spawn_background_duplicate_check(false);
                    }
                }
                LibraryAction::BulkOpenWebpages(urls) => {
                    let count = urls.len().min(50);
                    open_urls_staggered(urls);
                    self.push_toast(false, format!("Opening {count} webpage(s) in browser..."));
                }
                LibraryAction::OpenDuplicatesModal => {
                    if matches!(self.toast_action, Some(ToastAction::OpenDuplicates)) {
                        self.toast = None;
                        self.toast_action = None;
                    }
                    self.duplicates_modal.open_loading();
                    let db = self.db.clone();
                    let tx = self.bg_tx.clone();
                    std::thread::spawn(move || {
                        let groups = db.find_duplicates().unwrap_or_default();
                        let _ = tx.send(BgMessage::DuplicatesLoaded(groups));
                    });
                }
                LibraryAction::OpenImportModal => self.import_modal.open_fresh(),
                LibraryAction::OpenSettingsModal => self.open_settings_modal(),
                LibraryAction::ScanWatchedFolder => self.spawn_watched_folder_scan(true),
                LibraryAction::ExportBibtex(ids) => {
                    let chosen: Vec<PaperSummary> = self
                        .papers
                        .iter()
                        .filter(|p| !p.is_supplement && (ids.is_empty() || ids.contains(&p.paper_id)))
                        .cloned()
                        .collect();
                    let content = format_library_bibtex(&chosen);
                    if let Some(path) = rfd::FileDialog::new()
                        .set_file_name("iterlit_library.bib")
                        .add_filter("BibTeX", &["bib"])
                        .save_file()
                    {
                        if std::fs::write(&path, content).is_ok() {
                            self.push_toast(false, format!("Exported {} papers to BibTeX.", chosen.len()));
                        }
                    }
                }
                LibraryAction::ExportRis(ids) => {
                    let chosen: Vec<PaperSummary> = self
                        .papers
                        .iter()
                        .filter(|p| !p.is_supplement && (ids.is_empty() || ids.contains(&p.paper_id)))
                        .cloned()
                        .collect();
                    let content = format_library_ris(&chosen);
                    if let Some(path) = rfd::FileDialog::new()
                        .set_file_name("iterlit_library.ris")
                        .add_filter("RIS", &["ris"])
                        .save_file()
                    {
                        if std::fs::write(&path, content).is_ok() {
                            self.push_toast(false, format!("Exported {} papers to RIS.", chosen.len()));
                        }
                    }
                }
                LibraryAction::ExportAnnotatedPdf(pid) => self.export_annotated_pdf(&pid),
                LibraryAction::CopyText(text) => {
                    if let Ok(mut cb) = arboard::Clipboard::new() {
                        let _ = cb.set_text(text);
                    }
                    self.push_toast(false, "Copied to clipboard.");
                }
            }
        }
        ctx.request_repaint();
    }

    fn handle_reader_actions(&mut self, actions: Vec<ReaderAction>, ctx: &Context) {
        for act in actions {
            match act {
                ReaderAction::BackToLibrary => self.mode = AppMode::Library,
                ReaderAction::SelectTab(pid) => self.open_paper_tab(&pid, true),
                ReaderAction::CloseTab(pid) => self.close_paper_tab(&pid),
                ReaderAction::OpenPaper(pid) => self.open_paper_tab(&pid, true),
                ReaderAction::OpenPaperInBackground(pid) => self.open_paper_tab(&pid, false),
                ReaderAction::SetSplitPaper(opt_pid) => {
                    if let Some(ref pid) = opt_pid {
                        self.ensure_tab_loaded(pid);
                    }
                    self.reader_view.split_paper_id = opt_pid;
                }
                ReaderAction::CreateAnnotation { paper_id, req } => {
                    if let Ok(created) = self.db.create_annotation(&paper_id, &req) {
                        let created_clone = created.clone();
                        let new_count = if let Some(tab) = self.tabs.get_mut(&paper_id) {
                            tab.undo_stack.push(created.id.clone());
                            tab.annotations.push(created);
                            Some(tab.annotations.len())
                        } else {
                            None
                        };
                        let paper_snap = if let Some(p) =
                            self.papers.iter_mut().find(|p| p.paper_id == paper_id)
                        {
                            p.annotation_count =
                                new_count.unwrap_or_else(|| p.annotation_count.saturating_add(1));
                            Some(p.clone())
                        } else {
                            None
                        };
                        if let Some(hits) = self.search_results.as_mut() {
                            if let Some(p) = hits.iter_mut().find(|p| p.paper_id == paper_id) {
                                p.annotation_count = new_count
                                    .unwrap_or_else(|| p.annotation_count.saturating_add(1));
                            }
                        }
                        if let Some(p) = paper_snap
                            && !p.is_supplement
                        {
                            self.hub_items.insert(
                                0,
                                HighlightsHubItem {
                                    kind: "annotation".to_string(),
                                    id: created_clone.id,
                                    paper_id: created_clone.paper_id,
                                    paper_title: p.title,
                                    paper_authors: p.authors,
                                    paper_year: p.year,
                                    paper_journal: p.journal,
                                    paper_has_pdf: p.has_pdf,
                                    paper_tags: p.tags,
                                    paper_collection_ids: p.collection_ids,
                                    item_type: created_clone.ann_type,
                                    page: created_clone.page,
                                    color: created_clone.color,
                                    selected_text: created_clone.selected_text,
                                    comment: created_clone.comment,
                                    figure_id: created_clone.figure_id,
                                    panel_label: created_clone.panel_label,
                                    updated_at: created_clone.updated_at,
                                },
                            );
                        }
                        ctx.request_repaint();
                    }
                }
                ReaderAction::UpdateAnnotation { paper_id, id, req } => {
                    if let Ok(Some(updated)) = self.db.update_annotation(&id, &req) {
                        if let Some(h) = self
                            .hub_items
                            .iter_mut()
                            .find(|h| h.kind == "annotation" && h.id == id)
                        {
                            h.color = updated.color.clone();
                            h.comment = updated.comment.clone();
                            h.updated_at = updated.updated_at.clone();
                        }
                        if let Some(tab) = self.tabs.get_mut(&paper_id) {
                            if let Some(slot) = tab.annotations.iter_mut().find(|a| a.id == id) {
                                *slot = updated;
                            }
                        }
                        ctx.request_repaint();
                    }
                }
                ReaderAction::DeleteAnnotation { paper_id, id } => {
                    let _ = self.db.delete_annotation(&id);
                    let new_count = if let Some(tab) = self.tabs.get_mut(&paper_id) {
                        tab.annotations.retain(|a| a.id != id);
                        tab.undo_stack.retain(|uid| uid != &id);
                        Some(tab.annotations.len())
                    } else {
                        None
                    };
                    if let Some(p) = self.papers.iter_mut().find(|p| p.paper_id == paper_id) {
                        p.annotation_count =
                            new_count.unwrap_or_else(|| p.annotation_count.saturating_sub(1));
                    }
                    if let Some(hits) = self.search_results.as_mut() {
                        if let Some(p) = hits.iter_mut().find(|p| p.paper_id == paper_id) {
                            p.annotation_count =
                                new_count.unwrap_or_else(|| p.annotation_count.saturating_sub(1));
                        }
                    }
                    self.hub_items
                        .retain(|h| !(h.kind == "annotation" && h.id == id));
                    ctx.request_repaint();
                }
                ReaderAction::SaveNote { paper_id, content } => {
                    if let Ok(saved) = self.db.save_paper_note(&paper_id, &content) {
                        if let Some(tab) = self.tabs.get_mut(&paper_id) {
                            tab.note_content = saved.content;
                            tab.note_updated_at = saved.updated_at;
                        }
                        self.reload_library_cache();
                    }
                }
                ReaderAction::UpdateMetadata { paper_id, fields } => {
                    let _ = self.db.update_paper_metadata(&paper_id, &fields);
                    self.reload_library_cache();
                    self.push_toast(false, "Paper metadata updated.");
                }
                ReaderAction::VerifyMetadata(pid) => self.spawn_verify_metadata(pid),
                ReaderAction::SetTags(pid, tags) => {
                    let _ = self.db.set_paper_tags(&pid, &tags);
                    self.reload_library_cache();
                }
                ReaderAction::SetCollections(pid, cids) => {
                    let _ = self.db.set_paper_collections(&pid, &cids);
                    self.reload_library_cache();
                }
                ReaderAction::LinkSupplement { parent_id, supp_id } => {
                    let dup_existing = self
                        .paper_paths
                        .get(&supp_id)
                        .cloned()
                        .or_else(|| self.resolve_local_pdf_path(&supp_id, ""))
                        .and_then(|p| std::fs::read(&p).ok())
                        .and_then(|bytes| {
                            self.db
                                .find_duplicate_supplement_by_hash(
                                    &parent_id,
                                    &bytes,
                                    &self.paths.pdfs_dir,
                                )
                                .ok()
                                .flatten()
                        });
                    if dup_existing.is_some() {
                        self.push_toast(
                            false,
                            "That supplementary PDF is already attached to this paper.",
                        );
                        continue;
                    }
                    let _ = self.db.link_supplement(&supp_id, &parent_id);
                    self.reload_library_cache();
                    if let Ok(Some(a)) = self.db.get_analysis(&parent_id) {
                        let merged = self.merge_supplements_into_analysis(&parent_id, a);
                        if let Some(tab) = self.tabs.get_mut(&parent_id) {
                            tab.analysis = Some(merged);
                        }
                    }
                }
                ReaderAction::UnlinkSupplement(supp_id) => {
                    let _ = self.db.unlink_supplement(&supp_id);
                    self.reload_library_cache();
                }
                ReaderAction::TriggerAnalyze { paper_id, force } => {
                    self.start_analysis_job(&paper_id, force);
                }
                ReaderAction::SavePanelOverrides {
                    paper_id,
                    figure_id,
                    panels,
                    figure_bbox,
                } => {
                    match self.db.save_manual_panel_override(
                        &paper_id,
                        &figure_id,
                        &panels,
                        figure_bbox,
                    ) {
                        Ok(()) => {
                            self.sync_updated_figure_across_ui(&paper_id, &figure_id);
                            if let Some(ref mut ed) = self.reader_view.panel_editor {
                                ed.error_msg = None;
                                ed.status_msg = Some("Saved panel boundaries.".into());
                            }
                            self.push_toast(false, "Saved panel boundaries.");
                        }
                        Err(err) => {
                            if let Some(ref mut ed) = self.reader_view.panel_editor {
                                ed.status_msg = None;
                                ed.error_msg = Some(format!("Failed saving panels: {err}"));
                            }
                            self.push_toast(true, format!("Failed saving panels: {err}"));
                        }
                    }
                }
                ReaderAction::ResetPanelOverrides {
                    paper_id,
                    figure_id,
                } => {
                    match self.db.delete_manual_panel_override(&paper_id, &figure_id) {
                        Ok(()) => {
                            let reset_fig =
                                self.sync_updated_figure_across_ui(&paper_id, &figure_id);
                            if let Some(ref mut ed) = self.reader_view.panel_editor {
                                if let Some(fig) = reset_fig {
                                    if ed.figure.id == figure_id
                                        && (ed.figure.source_paper_id == paper_id
                                            || ed.paper_id == paper_id)
                                    {
                                        ed.apply_reset_figure(fig);
                                    }
                                }
                                ed.error_msg = None;
                            }
                            self.push_toast(false, "Reset panels to auto-detected boxes.");
                        }
                        Err(err) => {
                            if let Some(ref mut ed) = self.reader_view.panel_editor {
                                ed.status_msg = None;
                                ed.error_msg = Some(format!("Failed resetting panels: {err}"));
                            }
                            self.push_toast(true, format!("Failed resetting panels: {err}"));
                        }
                    }
                }
                ReaderAction::RedetectFigurePanels {
                    paper_id,
                    figure_id,
                    figure_bbox,
                } => {
                    let Some(engine) = self.pdf_engine.clone() else {
                        if let Some(ref mut ed) = self.reader_view.panel_editor {
                            ed.status_msg = None;
                            ed.error_msg = Some("PDFium engine is unavailable.".into());
                        }
                        continue;
                    };
                    let Some(path) = self
                        .paper_paths
                        .get(&paper_id)
                        .cloned()
                        .or_else(|| self.resolve_local_pdf_path(&paper_id, ""))
                    else {
                        if let Some(ref mut ed) = self.reader_view.panel_editor {
                            ed.status_msg = None;
                            ed.error_msg =
                                Some("Source PDF file for this figure was not found on disk.".into());
                        }
                        continue;
                    };
                    let Some(fig) = self.find_figure_for_editor(&paper_id, &figure_id) else {
                        if let Some(ref mut ed) = self.reader_view.panel_editor {
                            ed.status_msg = None;
                            ed.error_msg = Some(format!("Could not locate figure '{figure_id}'."));
                        }
                        continue;
                    };
                    let models_dir = self.paths.models_dir.clone();
                    let hide_banners = self.settings.hide_preprint_banners;
                    let tx = self.bg_tx.clone();
                    std::thread::spawn(move || {
                        match resegment_single_figure(
                            &engine,
                            &path,
                            &fig,
                            figure_bbox,
                            &models_dir,
                            hide_banners,
                        ) {
                            Ok((panels, report)) => {
                                let _ = tx.send(BgMessage::FigureRedetected {
                                    paper_id,
                                    figure_id,
                                    figure_bbox,
                                    panels,
                                    suspect_panels: report.suspect_panels,
                                    refine_issues: report.issues,
                                });
                            }
                            Err(err) => {
                                let _ = tx.send(BgMessage::FigureRedetectFailed {
                                    paper_id,
                                    figure_id,
                                    error: err.to_string(),
                                });
                            }
                        }
                    });
                }
                ReaderAction::VlmRefineFigure {
                    paper_id,
                    figure_id,
                } => {
                    let (api_key, _) = self.db.get_openai_api_key();
                    if api_key.is_empty() {
                        if let Some(ref mut ed) = self.reader_view.panel_editor {
                            ed.status_msg = None;
                            ed.error_msg =
                                Some("Set your OpenAI API key in Settings first.".into());
                        }
                        self.push_toast(true, "Set your OpenAI API key in Settings first.");
                        continue;
                    }
                    let Some(engine) = self.pdf_engine.clone() else {
                        if let Some(ref mut ed) = self.reader_view.panel_editor {
                            ed.status_msg = None;
                            ed.error_msg = Some("PDFium engine is unavailable.".into());
                        }
                        continue;
                    };
                    let Some(path) = self
                        .paper_paths
                        .get(&paper_id)
                        .cloned()
                        .or_else(|| self.resolve_local_pdf_path(&paper_id, ""))
                    else {
                        if let Some(ref mut ed) = self.reader_view.panel_editor {
                            ed.status_msg = None;
                            ed.error_msg =
                                Some("Source PDF file for this figure was not found on disk.".into());
                        }
                        continue;
                    };
                    let Some(fig) = self.find_figure_for_editor(&paper_id, &figure_id) else {
                        if let Some(ref mut ed) = self.reader_view.panel_editor {
                            ed.status_msg = None;
                            ed.error_msg = Some(format!("Could not locate figure '{figure_id}'."));
                        }
                        continue;
                    };
                    let models_dir = self.paths.models_dir.clone();
                    let hide_banners = self.settings.hide_preprint_banners;
                    let tx = self.bg_tx.clone();
                    std::thread::spawn(move || {
                        let res = refine_figure_panels_with_openai(
                            &engine,
                            &path,
                            &fig,
                            &models_dir,
                            &api_key,
                            hide_banners,
                            None,
                        )
                        .map(|(p, _)| p)
                        .map_err(|e| e.to_string());
                        let _ = tx.send(BgMessage::FigureVlmRefined {
                            paper_id,
                            figure_id,
                            panels: res,
                        });
                    });
                }
                ReaderAction::DismissPublishedAlert(pid) => {
                    let _ = self.db.dismiss_published_alert(&pid);
                    self.reload_library_cache();
                }
                ReaderAction::UpgradePreprintToPublished(pid) => self.spawn_upgrade_preprint(pid),
                ReaderAction::AddCitationToLibrary {
                    source_paper_id: _,
                    entry,
                } => {
                    let db = self.db.clone();
                    let pdfs_dir = self.paths.pdfs_dir.clone();
                    let auto_dl = self.settings.auto_download_on_add;
                    let auto_rename = self.settings.auto_rename_pdfs;
                    let tx = self.bg_tx.clone();
                    std::thread::Builder::new()
                        .name("litreader-add-citation".into())
                        .spawn(move || {
                            let (meta, _) = resolve_citation_reference(
                                &entry.raw_text,
                                &entry.first_author,
                                entry.year.as_deref(),
                            );
                            match db.create_reference_record(&meta) {
                                Ok(paper) => {
                                    let _ = tx.send(BgMessage::LibraryRefreshed);
                                    let _ = tx.send(BgMessage::AutoCheckDuplicates);
                                    let _ = tx.send(BgMessage::Toast {
                                        is_error: false,
                                        text: format!(
                                            "Added reference \"{}\" to Library.",
                                            paper.title
                                        ),
                                    });
                                    match verify_paper_metadata(
                                        &db,
                                        &paper.paper_id,
                                        None,
                                        None,
                                        true,
                                    ) {
                                        Ok(res) => {
                                            if res.verified && auto_rename && res.paper.has_pdf {
                                                let _ = rename_paper_pdf_clean(
                                                    &db,
                                                    &pdfs_dir,
                                                    &paper.paper_id,
                                                );
                                            }
                                            let _ = tx.send(BgMessage::LibraryRefreshed);
                                            let _ = tx.send(BgMessage::AutoCheckDuplicates);
                                        }
                                        Err(err) => {
                                            warn!(
                                                "Auto-verify after citation add failed for {}: {err}",
                                                paper.paper_id
                                            );
                                        }
                                    }
                                    if auto_dl {
                                        let _ = download_open_access_paper(
                                            &db,
                                            &pdfs_dir,
                                            &paper.paper_id,
                                        );
                                        if auto_rename {
                                            let _ = rename_paper_pdf_clean(
                                                &db,
                                                &pdfs_dir,
                                                &paper.paper_id,
                                            );
                                        }
                                        let _ = tx.send(BgMessage::LibraryRefreshed);
                                    }
                                }
                                Err(err) => {
                                    let _ = tx.send(BgMessage::Toast {
                                        is_error: true,
                                        text: format!("Could not add reference: {err}"),
                                    });
                                }
                            }
                        })
                        .ok();
                }
                ReaderAction::ExportAnnotatedPdf(pid) => self.export_annotated_pdf(&pid),
                ReaderAction::ExportNotesMarkdown(pid) => {
                    let note = self.db.get_paper_note(&pid).unwrap_or_default();
                    let anns = self.db.list_annotations(&pid).unwrap_or_default();
                    let title = self
                        .papers
                        .iter()
                        .find(|p| p.paper_id == pid)
                        .map(|p| p.title.clone())
                        .unwrap_or_else(|| pid.clone());
                    let mut md = format!("# {title}\n\n");
                    if !note.content.trim().is_empty() {
                        md.push_str("## Paper Notebook\n\n");
                        md.push_str(&note.content);
                        md.push_str("\n\n");
                    }
                    if !anns.is_empty() {
                        md.push_str("## Highlights & Notes\n\n");
                        for a in anns {
                            md.push_str(&format!("- **p. {}** [{}]", a.page, a.ann_type));
                            if !a.selected_text.is_empty() {
                                md.push_str(&format!(": > {}", a.selected_text));
                            }
                            if !a.comment.is_empty() {
                                md.push_str(&format!(" — {}", a.comment));
                            }
                            md.push('\n');
                        }
                    }
                    if let Some(path) = rfd::FileDialog::new()
                        .set_file_name(format!("{pid}_notes.md"))
                        .add_filter("Markdown", &["md"])
                        .save_file()
                    {
                        if std::fs::write(&path, md).is_ok() {
                            self.push_toast(false, "Exported paper notes to Markdown.");
                        }
                    }
                }
                ReaderAction::OpenUrl(url) => {
                    let _ = open::that_detached(&url);
                }
                ReaderAction::CopyText(text) => {
                    let already_queued = ctx.output(|o| {
                        o.commands.iter().any(|cmd| {
                            matches!(cmd, egui::OutputCommand::CopyText(existing) if existing == &text)
                        })
                    });
                    if !already_queued {
                        ctx.copy_text(text);
                    }
                    self.push_toast(false, "Copied to clipboard");
                }
                ReaderAction::ToggleDarkPdf(enabled) => {
                    self.reader_view.dark_pdf = enabled;
                    self.textures.clear_in_flight_pages();
                }
                ReaderAction::SaveReadingPos(pid, pos) => {
                    self.reading_positions.insert(pid, pos);
                    self.persist_reading_positions();
                }
            }
        }
        ctx.request_repaint();
    }

    fn handle_modal_actions(&mut self, actions: Vec<ModalAction>) {
        for act in actions {
            match act {
                ModalAction::SaveSettings {
                    settings,
                    new_openai_key,
                } => {
                    let prev_login = self.settings.start_at_login;
                    let prev_banners = self.settings.hide_preprint_banners;
                    let prev_auto_dup = self.settings.auto_check_duplicates;
                    match self.db.save_settings(&settings, new_openai_key.as_deref()) {
                        Ok(saved) => {
                            if saved.start_at_login != prev_login {
                                let _ = set_auto_start_login(saved.start_at_login);
                            }
                            if saved.hide_preprint_banners != prev_banners {
                                self.reader_view.hide_preprint_banners =
                                    saved.hide_preprint_banners;
                                self.textures.clear_all();
                            }
                            if let Some(ref t) = self.tray {
                                t.sync_checks(saved.close_to_tray, saved.start_at_login);
                            }
                            let auto_dup_enabled_now =
                                !prev_auto_dup && saved.auto_check_duplicates;
                            self.settings = saved.clone();
                            self.settings_modal.draft = saved;
                            if auto_dup_enabled_now {
                                self.spawn_background_duplicate_check(false);
                            }
                            self.settings_modal
                                .set_status(false, "Settings saved successfully.");
                        }
                        Err(err) => {
                            self.settings_modal
                                .set_status(true, format!("Failed saving settings: {err}"));
                        }
                    }
                }
                ModalAction::RunBackupNow => {
                    self.settings_modal.busy = true;
                    let db_path = self.paths.db_path.clone();
                    let tx = self.bg_tx.clone();
                    std::thread::spawn(move || match create_rolling_backup(&db_path, 7) {
                        Ok(entry) => {
                            let backups = list_backups(&db_path).unwrap_or_default();
                            let _ = tx.send(BgMessage::SettingsStatus {
                                is_error: false,
                                text: format!("Backup created: {}", entry.filename),
                                backups: Some(backups),
                            });
                        }
                        Err(err) => {
                            let _ = tx.send(BgMessage::SettingsStatus {
                                is_error: true,
                                text: format!("Backup failed: {err}"),
                                backups: None,
                            });
                        }
                    });
                }
                ModalAction::RunSyncNow => {
                    let sync_path = PathBuf::from(self.settings_modal.draft.sync_folder_path.trim());
                    if sync_path.as_os_str().is_empty() {
                        self.settings_modal
                            .set_status(true, "Choose a Sync Folder first.");
                        continue;
                    }
                    self.settings_modal.busy = true;
                    let db = self.db.clone();
                    let pdfs_dir = self.paths.pdfs_dir.clone();
                    let tx = self.bg_tx.clone();
                    std::thread::spawn(move || {
                        match sync_library_with_folder(&db, &sync_path, &pdfs_dir) {
                            Ok(rep) => {
                                let _ = tx.send(BgMessage::LibraryRefreshed);
                                if rep.imported_papers > 0 {
                                    let _ = tx.send(BgMessage::AutoCheckDuplicates);
                                }
                                let _ = tx.send(BgMessage::SettingsStatus {
                                    is_error: false,
                                    text: format!(
                                        "Synced: {} exported, {} PDFs copied, {} imported.",
                                        rep.exported_papers, rep.exported_pdfs, rep.imported_papers
                                    ),
                                    backups: None,
                                });
                            }
                            Err(err) => {
                                let _ = tx.send(BgMessage::SettingsStatus {
                                    is_error: true,
                                    text: format!("Sync failed: {err}"),
                                    backups: None,
                                });
                            }
                        }
                    });
                }
                ModalAction::ScanWatchedNow => self.spawn_watched_folder_scan(true),
                ModalAction::OpenPath(p) => {
                    let _ = open::that_detached(&p);
                }
                ModalAction::OpenUrl(url) => {
                    let _ = open::that_detached(&url);
                }
                ModalAction::DownloadPanelModels => {
                    self.spawn_panel_models_download(true);
                }
                ModalAction::InstallPanelModelsZip(zip_path) => {
                    self.spawn_panel_models_zip_install(zip_path);
                }
                ModalAction::InstallGlobalWordPlugin => {
                    match install_global_word_plugin(&self.paths.word_addin_dir) {
                        Ok(st) => {
                            self.settings_modal.word_global_installed = st.installed;
                            self.settings_modal.word_global_supported = st.supported;
                            self.settings_modal.word_startup_dir = st.startup_dir;
                            self.settings_modal.set_status(
                                false,
                                st.message.unwrap_or_else(|| {
                                    "Installed Global Word Plugin (IterLit.dotm)!".into()
                                }),
                            );
                        }
                        Err(err) => self.settings_modal.set_status(true, err.to_string()),
                    }
                }
                ModalAction::RemoveGlobalWordPlugin => match remove_global_word_plugin() {
                    Ok(st) => {
                        self.settings_modal.word_global_installed = st.installed;
                        self.settings_modal.word_startup_dir = st.startup_dir;
                        self.settings_modal.set_status(
                            false,
                            st.message.unwrap_or_else(|| {
                                "Removed Global Word Plugin (IterLit.dotm).".into()
                            }),
                        );
                    }
                    Err(err) => self.settings_modal.set_status(true, err.to_string()),
                },
                ModalAction::RemoveAllWordIntegrations => match remove_all_word_integrations() {
                    Ok(msg) => {
                        let ws = get_word_setup_status(
                            &self.paths.certs_dir,
                            &self.paths.word_addin_dir,
                        );
                        self.settings_modal.word_global_installed = ws.global_plugin.installed;
                        self.settings_modal.word_normal_installed =
                            ws.normal_template.normal_template_installed;
                        self.settings_modal.word_manifest_registered = ws.manifest_registered;
                        self.settings_modal.set_status(false, msg);
                    }
                    Err(err) => self.settings_modal.set_status(true, err.to_string()),
                },
                ModalAction::ResolveWordCite {
                    session_id,
                    style_id,
                    items,
                } => {
                    if let Some(ref bridge) = self.bridge {
                        let _ = bridge.resolve_word_picker(
                            &session_id,
                            WordPickerResolution::InsertOrUpdate { style_id, items },
                        );
                    }
                }
                ModalAction::ResolveWordStyle {
                    session_id,
                    style_id,
                } => {
                    if let Some(ref bridge) = self.bridge {
                        let _ = bridge.resolve_word_picker(
                            &session_id,
                            WordPickerResolution::ChangeStyle { style_id },
                        );
                    }
                }
                ModalAction::CancelWordPicker { session_id } => {
                    if let Some(ref bridge) = self.bridge {
                        let _ = bridge
                            .resolve_word_picker(&session_id, WordPickerResolution::Cancel);
                    }
                }
                ModalAction::RunOneClickWordSetup => {
                    self.settings_modal.busy = true;
                    self.settings_modal.set_status(
                        false,
                        "Setting up IterLit Cite for Microsoft Word... (click Yes if Windows asks to trust the localhost certificate)",
                    );
                    let certs_dir = self.paths.certs_dir.clone();
                    let word_addin_dir = self.paths.word_addin_dir.clone();
                    let https_starter = self.bridge.as_ref().map(|b| b.https_starter());
                    let https_running_flag = self
                        .bridge
                        .as_ref()
                        .map(|b| b.state.https_running.clone());
                    let tx = self.bg_tx.clone();
                    std::thread::Builder::new()
                        .name("iterlit-word-setup".into())
                        .spawn(move || match run_one_click_word_setup(&certs_dir, &word_addin_dir) {
                            Ok(res) => {
                                // Wake the embedded HTTPS listener immediately
                                let mut https_ok = https_running_flag
                                    .as_ref()
                                    .is_some_and(|f| f.load(std::sync::atomic::Ordering::Relaxed));
                                if !https_ok
                                    && let Some(ref starter) = https_starter
                                    && let Ok(started) = starter.start_https_now()
                                {
                                    https_ok = started;
                                }
                                let _ = tx.send(BgMessage::WordSetupDone {
                                    is_error: false,
                                    text: res.message,
                                    status: Some(res.status),
                                    https_running: Some(https_ok),
                                });
                            }
                            Err(err) => {
                                let status = get_word_setup_status(&certs_dir, &word_addin_dir);
                                let _ = tx.send(BgMessage::WordSetupDone {
                                    is_error: true,
                                    text: format!("Word setup incomplete: {err}"),
                                    status: Some(status),
                                    https_running: None,
                                });
                            }
                        })
                        .ok();
                }
                ModalAction::InstallNormalTemplate => match install_litreader_in_normal_template(false) {
                    Ok(st) => {
                        self.settings_modal.word_normal_installed = st.normal_template_installed;
                        self.settings_modal.set_status(
                            false,
                            st.message
                                .unwrap_or_else(|| "Installed IterLit Cite in Normal.dotm.".into()),
                        );
                    }
                    Err(err) => self.settings_modal.set_status(true, err.to_string()),
                },
                ModalAction::RemoveNormalTemplate => match remove_litreader_from_normal_template() {
                    Ok(st) => {
                        self.settings_modal.word_normal_installed = st.normal_template_installed;
                        self.settings_modal.set_status(
                            false,
                            st.message
                                .unwrap_or_else(|| "Removed IterLit Cite from Normal.dotm.".into()),
                        );
                    }
                    Err(err) => self.settings_modal.set_status(true, err.to_string()),
                },
                ModalAction::OpenStarterDoc => {
                    let out = self.paths.data_dir.join("New IterLit Document.docx");
                    match create_litreader_starter_docx(&out) {
                        Ok(_) => {
                            let _ = open::that_detached(&out);
                            self.settings_modal
                                .set_status(false, format!("Opened {}", out.display()));
                        }
                        Err(err) => self.settings_modal.set_status(true, err.to_string()),
                    }
                }
                ModalAction::EnableDocxFile(path) => match enable_litreader_in_docx(&path, None, true) {
                    Ok((_, already)) => {
                        let msg = if already {
                            "IterLit Cite was already enabled in this document."
                        } else {
                            "Enabled IterLit Cite in document!"
                        };
                        self.settings_modal.set_status(false, msg);
                    }
                    Err(err) => self.settings_modal.set_status(true, err.to_string()),
                },
                ModalAction::ImportReferencesFile {
                    filename,
                    content,
                    bib_source_dir,
                    pdf_search_dir,
                    import_embedded_annotations,
                } => {
                    let db = self.db.clone();
                    let pdfs_dir = self.paths.pdfs_dir.clone();
                    let engine = self.pdf_engine.clone();
                    let hide_banners = self.settings.hide_preprint_banners;
                    let auto_rename = self.settings.auto_rename_pdfs;
                    let tx = self.bg_tx.clone();
                    std::thread::Builder::new()
                        .name("iterlit-import-bib".into())
                        .spawn(move || {
                            let opts = ImportReferencesOptions {
                                collection_id: None,
                                pdfs_dir: Some(&pdfs_dir),
                                bib_source_dir: bib_source_dir.as_deref(),
                                pdf_search_dir: pdf_search_dir.as_deref(),
                            };
                            match import_references_with_options(&db, &filename, &content, opts) {
                                Ok(res) => {
                                    // For every attached PDF: extract page count, index fulltext, and optionally import embedded PDF highlights & notes!
                                    let mut anns_imported = 0usize;
                                    for pid in &res.attached_paper_ids {
                                        if let Ok(Some(ppath)) = db.get_paper_filepath(pid) {
                                            if !ppath.is_file() {
                                                continue;
                                            }
                                            let mut raw_pages_opt: Option<Vec<RawPageData>> = None;
                                            if let Some(ref eng) = engine
                                                && let Ok((meta, raw_pages)) =
                                                    eng.extract_all_pages_data(&ppath, hide_banners)
                                            {
                                                let _ = db.attach_pdf_to_paper(
                                                    pid,
                                                    &ppath,
                                                    meta.page_count,
                                                );
                                                let page_texts: Vec<String> = raw_pages
                                                    .iter()
                                                    .map(|p| p.full_text.clone())
                                                    .collect();
                                                let _ = db.index_paper_fulltext_pages(
                                                    pid,
                                                    &ppath,
                                                    &page_texts,
                                                );
                                                raw_pages_opt = Some(raw_pages);
                                            }
                                            if import_embedded_annotations
                                                && let Ok(n) = import_embedded_annotations_into_db(
                                                    &db,
                                                    pid,
                                                    &ppath,
                                                    raw_pages_opt.as_deref(),
                                                )
                                            {
                                                anns_imported += n;
                                            }
                                            if auto_rename {
                                                let _ = rename_paper_pdf_clean(&db, &pdfs_dir, pid);
                                            }
                                        }
                                    }

                                    let paper_ids: Vec<String> = res
                                        .papers
                                        .iter()
                                        .map(|p| p.paper_id.clone())
                                        .collect();
                                    let pdf_part = if res.pdfs_attached > 0 {
                                        if anns_imported > 0 {
                                            format!(
                                                ", attached {} PDF(s) & imported {} embedded annotation(s)",
                                                res.pdfs_attached, anns_imported
                                            )
                                        } else {
                                            format!(", attached {} PDF(s)", res.pdfs_attached)
                                        }
                                    } else {
                                        String::new()
                                    };
                                    let status_msg = if !paper_ids.is_empty() {
                                        format!(
                                            "Imported {} reference(s){pdf_part} ({} duplicate(s) skipped) — verifying metadata...",
                                            res.imported, res.skipped_duplicates
                                        )
                                    } else if res.pdfs_attached > 0 {
                                        format!(
                                            "Attached {} PDF(s) to existing references{} ({} duplicate(s)).",
                                            res.pdfs_attached,
                                            if anns_imported > 0 {
                                                format!(" & imported {anns_imported} embedded annotation(s)")
                                            } else {
                                                String::new()
                                            },
                                            res.skipped_duplicates
                                        )
                                    } else {
                                        format!(
                                            "Imported {} reference(s) ({} duplicate(s) skipped).",
                                            res.imported, res.skipped_duplicates
                                        )
                                    };
                                    let _ = tx.send(BgMessage::ImportStatus {
                                        is_error: false,
                                        text: status_msg,
                                    });
                                    if !paper_ids.is_empty() {
                                        let refresh_every = if paper_ids.len() <= 3 { 1 } else { 3 };
                                        spawn_background_verify_batch(
                                            "iterlit-auto-verify-bib",
                                            db,
                                            pdfs_dir,
                                            tx,
                                            paper_ids,
                                            auto_rename,
                                            150,
                                            refresh_every,
                                        );
                                    }
                                }
                                Err(err) => {
                                    let _ = tx.send(BgMessage::ImportStatus {
                                        is_error: true,
                                        text: format!("Import failed: {err}"),
                                    });
                                }
                            }
                        })
                        .ok();
                }
                ModalAction::ImportPdfFolder {
                    folder,
                    import_embedded_annotations,
                } => {
                    let db = self.db.clone();
                    let pdfs_dir = self.paths.pdfs_dir.clone();
                    let engine = self.pdf_engine.clone();
                    let hide_banners = self.settings.hide_preprint_banners;
                    let auto_rename = self.settings.auto_rename_pdfs;
                    let tx = self.bg_tx.clone();
                    std::thread::Builder::new()
                        .name("iterlit-import-pdf-folder".into())
                        .spawn(move || {
                            let pdf_files: Vec<PathBuf> = walkdir::WalkDir::new(&folder)
                                .follow_links(false)
                                .max_depth(8)
                                .into_iter()
                                .filter_map(Result::ok)
                                .filter(|e| {
                                    e.path().is_file()
                                        && e.path()
                                            .extension()
                                            .and_then(|s| s.to_str())
                                            .is_some_and(|s| s.eq_ignore_ascii_case("pdf"))
                                })
                                .map(|e| e.into_path())
                                .collect();

                            if pdf_files.is_empty() {
                                let _ = tx.send(BgMessage::ImportStatus {
                                    is_error: true,
                                    text: format!(
                                        "No PDF files found inside {}.",
                                        folder.display()
                                    ),
                                });
                                return;
                            }

                            let _ = std::fs::create_dir_all(&pdfs_dir);
                            let mut imported_pids: Vec<String> = Vec::new();
                            let mut skipped_existing = 0usize;
                            let mut anns_imported = 0usize;

                            for src in pdf_files {
                                if let Ok(src_pid) = Database::compute_paper_id(&src)
                                    && db.get_paper(&src_pid).ok().flatten().is_some()
                                {
                                    skipped_existing += 1;
                                    continue;
                                }
                                let Some(fname) =
                                    src.file_name().map(|s| s.to_string_lossy().into_owned())
                                else {
                                    continue;
                                };
                                let mut dst = pdfs_dir.join(&fname);
                                if src != dst {
                                    if dst.exists() {
                                        let stem = src
                                            .file_stem()
                                            .map(|s| s.to_string_lossy().into_owned())
                                            .unwrap_or_else(|| "paper".into());
                                        let mut idx = 2usize;
                                        while pdfs_dir.join(format!("{stem}_{idx}.pdf")).exists() {
                                            idx += 1;
                                        }
                                        dst = pdfs_dir.join(format!("{stem}_{idx}.pdf"));
                                    }
                                    if std::fs::copy(&src, &dst).is_err() {
                                        continue;
                                    }
                                }

                                if let Some((pid, ann_cnt)) = register_local_pdf_in_db_ex(
                                    &db,
                                    &pdfs_dir,
                                    engine.as_ref(),
                                    &dst,
                                    hide_banners,
                                    auto_rename,
                                    import_embedded_annotations,
                                ) {
                                    anns_imported += ann_cnt;
                                    imported_pids.push(pid);
                                }
                            }

                            let imported = imported_pids.len();
                            let ann_note = if anns_imported > 0 {
                                format!(" & {anns_imported} embedded annotation(s)")
                            } else {
                                String::new()
                            };
                            let msg = if imported > 0 {
                                format!(
                                    "Imported {imported} PDF(s){ann_note} ({skipped_existing} already in library) — verifying metadata..."
                                )
                            } else {
                                format!(
                                    "All {skipped_existing} PDF(s) in that folder are already in your library."
                                )
                            };
                            let _ = tx.send(BgMessage::ImportStatus {
                                is_error: false,
                                text: msg,
                            });
                            if !imported_pids.is_empty() {
                                let refresh_every = if imported_pids.len() <= 3 { 1 } else { 3 };
                                spawn_background_verify_batch(
                                    "iterlit-auto-verify-folder",
                                    db,
                                    pdfs_dir,
                                    tx,
                                    imported_pids,
                                    auto_rename,
                                    150,
                                    refresh_every,
                                );
                            }
                        })
                        .ok();
                }
                ModalAction::MergeDuplicates { keep_id, merge_ids } => {
                    for mid in &merge_ids {
                        self.close_paper_tab(mid);
                    }
                    let _ = self.db.merge_duplicates(&keep_id, &merge_ids);
                    self.reload_library_cache();
                    let groups = self.db.find_duplicates().unwrap_or_default();
                    self.duplicate_group_count = groups.len();
                    self.cached_duplicate_groups = groups.clone();
                    if self.duplicate_group_count == 0 {
                        self.last_notified_dup_sig.clear();
                    } else {
                        self.last_notified_dup_sig = duplicate_groups_signature(&groups);
                    }
                    self.duplicates_modal.set_groups(groups);
                    self.push_toast(false, "Merged duplicate references.");
                }
                ModalAction::MergeAllDuplicates(pairs) => {
                    let mut merged_count = 0usize;
                    for (keep_id, merge_ids) in pairs {
                        if keep_id.is_empty() || merge_ids.is_empty() {
                            continue;
                        }
                        for mid in &merge_ids {
                            self.close_paper_tab(mid);
                        }
                        let _ = self.db.merge_duplicates(&keep_id, &merge_ids);
                        merged_count += 1;
                    }
                    self.reload_library_cache();
                    let groups = self.db.find_duplicates().unwrap_or_default();
                    self.duplicate_group_count = groups.len();
                    self.cached_duplicate_groups = groups.clone();
                    if self.duplicate_group_count == 0 {
                        self.last_notified_dup_sig.clear();
                    } else {
                        self.last_notified_dup_sig = duplicate_groups_signature(&groups);
                    }
                    self.duplicates_modal.set_groups(groups);
                    self.push_toast(false, format!("Merged {merged_count} duplicate group(s)."));
                }
                ModalAction::DeleteDuplicatePaper {
                    paper_id,
                    delete_reference,
                } => {
                    self.close_paper_tab(&paper_id);
                    if delete_reference {
                        let _ = self.db.delete_paper(&paper_id, true);
                    } else {
                        let _ = self.db.remove_paper_pdf(&paper_id, Some(&self.paths.pdfs_dir));
                    }
                    self.reload_library_cache();
                    let groups = self.db.find_duplicates().unwrap_or_default();
                    self.duplicate_group_count = groups.len();
                    self.cached_duplicate_groups = groups.clone();
                    if self.duplicate_group_count == 0 {
                        self.last_notified_dup_sig.clear();
                    } else {
                        self.last_notified_dup_sig = duplicate_groups_signature(&groups);
                    }
                    self.duplicates_modal.set_groups(groups);
                    let msg = if delete_reference {
                        "Deleted duplicate paper and PDF file(s)."
                    } else {
                        "Removed PDF file from duplicate entry."
                    };
                    self.duplicates_modal.set_status(false, msg);
                    self.push_toast(false, msg);
                }
                ModalAction::SearchCslCatalog { query, for_sidebar } => {
                    self.spawn_csl_catalog_search(query, for_sidebar);
                }
                ModalAction::InstallCslStyle {
                    style_id,
                    set_as_default,
                } => {
                    self.spawn_csl_style_install(style_id, false, set_as_default);
                }
                ModalAction::ImportCslFile {
                    path,
                    set_as_default,
                } => {
                    self.spawn_csl_file_import(path, false, set_as_default);
                }
                ModalAction::RemoveCslStyle { style_id } => {
                    match remove_installed_csl_style(&self.paths.styles_dir, &style_id) {
                        Ok(true) => {
                            if self.settings_modal.draft.default_citation_style == style_id {
                                self.settings_modal.draft.default_citation_style =
                                    "nature".to_string();
                            }
                            if self.settings.default_citation_style == style_id {
                                self.settings.default_citation_style = "nature".to_string();
                                let _ = self.db.save_settings(&self.settings, None);
                            }
                            for e in &mut self.settings_modal.csl_catalog_results {
                                if e.id == style_id {
                                    e.installed = false;
                                }
                            }
                            self.settings_modal
                                .set_status(false, format!("Removed custom style '{style_id}'."));
                        }
                        Ok(false) => {
                            self.settings_modal
                                .set_status(true, "Style file was not found on disk.");
                        }
                        Err(err) => {
                            self.settings_modal
                                .set_status(true, format!("Could not remove style: {err}"));
                        }
                    }
                }
                ModalAction::CheckRetractionsNow => {
                    self.spawn_check_alerts(None);
                    self.settings_modal.set_status(
                        false,
                        "Running Retraction Watch & preprint alert check across library...",
                    );
                }
                ModalAction::SaveSmartCollection {
                    id,
                    name,
                    color,
                    rules,
                } => {
                    if let Some(eid) = id {
                        let _ = self
                            .db
                            .update_smart_collection(&eid, Some(&name), Some(&color), Some(&rules));
                    } else {
                        let _ = self.db.create_smart_collection(&name, &color, &rules);
                    }
                    self.smart_modal.open = false;
                    self.reload_library_cache();
                }
                ModalAction::CloseModal => {
                    self.settings_modal.open = false;
                    self.import_modal.open = false;
                    self.duplicates_modal.open = false;
                    self.smart_modal.open = false;
                }
            }
        }
    }

    fn handle_graph_actions(&mut self, actions: Vec<GraphAction>) {
        for act in actions {
            match act {
                GraphAction::RequestFetch {
                    mode,
                    collection_id,
                    ego_seed,
                    min_shared,
                    max_discovered,
                    ego_max_prior,
                    ego_max_citing,
                    citing_sort,
                    discovery_direction,
                } => {
                    self.graph_view.loading = true;
                    self.graph_view.error = None;
                    let (seed_paper_id, seed_openalex_id) = match ego_seed {
                        Some(EgoSeed::Library { paper_id }) => (Some(paper_id), None),
                        Some(EgoSeed::External { openalex_id, .. }) => (None, Some(openalex_id)),
                        None => (None, None),
                    };
                    let query = GraphQuery {
                        mode,
                        collection_id,
                        seed_paper_id,
                        seed_openalex_id,
                        min_shared,
                        max_discovered,
                        ego_max_prior,
                        ego_max_citing,
                        citing_sort,
                        discovery_direction,
                        offline_only: false,
                    };
                    let db_path = self.paths.db_path.clone();
                    let papers = self.papers.clone();
                    let tx = self.bg_tx.clone();
                    std::thread::Builder::new()
                        .name("litreader-citation-graph".into())
                        .spawn(move || {
                            let res = build_citation_graph(&db_path, &papers, &query)
                                .map_err(|e| e.to_string());
                            let _ = tx.send(BgMessage::CitationGraphLoaded(res));
                        })
                        .ok();
                }
                GraphAction::OpenPaper(pid) => self.open_paper_tab(&pid, true),
                GraphAction::SelectInLibrary(pid) => {
                    self.library_view.focus_paper(pid);
                    self.mode = AppMode::Library;
                }
                GraphAction::AddExternalWork(node) => {
                    let db = self.db.clone();
                    let pdfs_dir = self.paths.pdfs_dir.clone();
                    let auto_dl = self.settings.auto_download_on_add;
                    let auto_rename = self.settings.auto_rename_pdfs;
                    let tx = self.bg_tx.clone();
                    std::thread::Builder::new()
                        .name("litreader-graph-add".into())
                        .spawn(move || {
                            let raw_parts: Vec<&str> = if node.authors.contains(';') {
                                node.authors.split(';').collect()
                            } else {
                                node.authors.split(',').collect()
                            };
                            let authors_list: Vec<String> = raw_parts
                                .into_iter()
                                .map(|s| {
                                    s.trim()
                                        .trim_start_matches('…')
                                        .trim_start_matches("...")
                                        .trim()
                                })
                                .filter(|s| {
                                    !s.is_empty()
                                        && !s.eq_ignore_ascii_case("et al.")
                                        && !s.eq_ignore_ascii_case("et al")
                                })
                                .map(str::to_string)
                                .collect();
                            let meta = MetadataUpdate {
                                title: Some(node.title.clone()),
                                authors: Some(lit_core::metadata::format_authors_compact_str(
                                    &node.authors,
                                )),
                                authors_list: (!authors_list.is_empty()).then_some(authors_list),
                                journal: Some(node.journal.clone()),
                                year: node.year,
                                doi: node.doi.clone(),
                                abstract_text: Some(node.abstract_text.clone()),
                                citation_count: Some(node.cited_by_count as i32),
                                metadata_status: Some("pending".into()),
                                metadata_source: Some("openalex_graph".into()),
                                ..Default::default()
                            };
                            if let Ok(paper) = db.create_reference_record(&meta) {
                                let _ = tx.send(BgMessage::ExternalNodeAdded {
                                    node_id: node.id.clone(),
                                    paper: paper.clone(),
                                });
                                match verify_paper_metadata(&db, &paper.paper_id, None, None, true)
                                {
                                    Ok(res) => {
                                        if res.verified && auto_rename && res.paper.has_pdf {
                                            let _ = rename_paper_pdf_clean(
                                                &db,
                                                &pdfs_dir,
                                                &paper.paper_id,
                                            );
                                        }
                                        let _ = tx.send(BgMessage::LibraryRefreshed);
                                        let _ = tx.send(BgMessage::AutoCheckDuplicates);
                                    }
                                    Err(err) => {
                                        warn!(
                                            "Auto-verify after citation graph add failed for {}: {err}",
                                            paper.paper_id
                                        );
                                    }
                                }
                                if auto_dl {
                                    let _ = download_open_access_paper(
                                        &db,
                                        &pdfs_dir,
                                        &paper.paper_id,
                                    );
                                    if auto_rename {
                                        let _ = rename_paper_pdf_clean(
                                            &db,
                                            &pdfs_dir,
                                            &paper.paper_id,
                                        );
                                    }
                                    let _ = tx.send(BgMessage::LibraryRefreshed);
                                }
                            }
                        })
                        .ok();
                }
                GraphAction::OpenUrl(url) => {
                    let _ = open::that_detached(&url);
                }
                GraphAction::SavePrefs(prefs) => {
                    if let Ok(raw) = serde_json::to_string(&prefs) {
                        let _ = self.db.set_setting_raw("citation_graph_prefs_v1", &raw);
                    }
                }
            }
        }
    }

    fn handle_notes_hub_actions(&mut self, actions: Vec<NotesHubAction>) {
        for act in actions {
            match act {
                NotesHubAction::OpenPaperAtPage(pid, page) => {
                    self.open_paper_tab(&pid, true);
                    if let Some(tab) = self.tabs.get_mut(&pid) {
                        if page >= 1 {
                            tab.jump_to_page(page, None, None, 0.0);
                        }
                    }
                }
                NotesHubAction::UpdateAnnotation(id, req) => {
                    let _ = self.db.update_annotation(&id, &req);
                    self.reload_library_cache();
                }
                NotesHubAction::DeleteAnnotation(id) => {
                    let _ = self.db.delete_annotation(&id);
                    for tab in self.tabs.values_mut() {
                        tab.annotations.retain(|a| a.id != id);
                    }
                    self.reload_library_cache();
                }
                NotesHubAction::ExportMarkdown(saved_path) => {
                    self.push_toast(false, format!("Exported Markdown digest to {saved_path}"));
                }
                NotesHubAction::CopyMarkdown(_) => {
                    self.push_toast(false, "Copied Markdown digest to clipboard.");
                }
                NotesHubAction::Refresh => self.reload_library_cache(),
            }
        }
    }

    fn handle_palette_action(&mut self, action: PaletteAction, ctx: &Context) {
        match action {
            PaletteAction::OpenPaper(pid) => self.open_paper_tab(&pid, true),
            PaletteAction::GoLibrary => self.mode = AppMode::Library,
            PaletteAction::GoReader => self.mode = AppMode::Reader,
            PaletteAction::GoGraph => self.mode = AppMode::Graph,
            PaletteAction::GoNotesHub => self.mode = AppMode::NotesHub,
            PaletteAction::OpenSettings => self.open_settings_modal(),
            PaletteAction::ToggleTheme => {
                self.dark_mode = !self.dark_mode;
                theme::apply_theme(ctx, self.dark_mode);
                let _ = self
                    .db
                    .set_setting_raw("ui_dark_mode", if self.dark_mode { "1" } else { "0" });
            }
            PaletteAction::ToggleDarkPdf => {
                self.reader_view.dark_pdf = !self.reader_view.dark_pdf;
                self.textures.clear_in_flight_pages();
            }
            PaletteAction::ToggleSplitView => {
                if self.reader_view.split_paper_id.is_some() {
                    self.reader_view.split_paper_id = None;
                } else if let Some(other) = self
                    .open_tab_ids
                    .iter()
                    .find(|id| Some(id.as_str()) != self.active_paper_id.as_deref())
                    .cloned()
                {
                    self.reader_view.split_paper_id = Some(other);
                    self.mode = AppMode::Reader;
                }
            }
            PaletteAction::ImportPdf => {
                if let Some(files) = rfd::FileDialog::new()
                    .add_filter("PDF Documents", &["pdf"])
                    .pick_files()
                {
                    self.import_pdf_files(files, true);
                }
            }
            PaletteAction::CheckAlerts => self.spawn_check_alerts(None),
            PaletteAction::SyncNow => {
                self.open_settings_modal();
                self.handle_modal_actions(vec![ModalAction::RunSyncNow]);
            }
            PaletteAction::CloseActiveTab => {
                if let Some(pid) = self.active_paper_id.clone() {
                    self.close_paper_tab(&pid);
                }
            }
        }
    }

    fn export_annotated_pdf(&mut self, paper_id: &str) {
        let Some(pdf_path) = self.paper_paths.get(paper_id).cloned() else {
            self.push_toast(true, "No PDF file attached to export.");
            return;
        };
        let anns = self.db.list_annotations(paper_id).unwrap_or_default();
        let figs: Vec<FigureData> = self
            .db
            .get_analysis(paper_id)
            .ok()
            .flatten()
            .map(|a| a.figures)
            .unwrap_or_default();
        match export_annotated_pdf_bytes(&pdf_path, &anns, &figs, &self.settings.highlight_labels) {
            Ok(bytes) => {
                let stem = pdf_path
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| paper_id.to_string());
                if let Some(save_path) = rfd::FileDialog::new()
                    .set_file_name(format!("{stem}_annotated.pdf"))
                    .add_filter("PDF Document", &["pdf"])
                    .save_file()
                {
                    match std::fs::write(&save_path, bytes) {
                        Ok(_) => self.push_toast(
                            false,
                            format!("Exported annotated PDF ({} annotations).", anns.len()),
                        ),
                        Err(err) => self.push_toast(true, format!("Write failed: {err}")),
                    }
                }
            }
            Err(err) => self.push_toast(true, format!("Annotated PDF export failed: {err}")),
        }
    }

    fn spawn_verify_metadata(&mut self, pid: String) {
        let db = self.db.clone();
        let pdfs_dir = self.paths.pdfs_dir.clone();
        let auto_rename = self.settings.auto_rename_pdfs;
        let tx = self.bg_tx.clone();
        self.busy_tasks += 1;
        self.busy_label = Some("Verifying metadata online...".into());
        std::thread::spawn(move || {
            match verify_paper_metadata(&db, &pid, None, None, true) {
                Ok(res) => {
                    if res.verified && auto_rename {
                        let _ = rename_paper_pdf_clean(&db, &pdfs_dir, &pid);
                    }
                    let _ = tx.send(BgMessage::LibraryRefreshed);
                    let _ = tx.send(BgMessage::AutoCheckDuplicates);
                    if res.verified {
                        let _ = tx.send(BgMessage::AutoCheckRetractions(vec![pid.clone()]));
                    }
                    let _ = tx.send(BgMessage::Toast {
                        is_error: false,
                        text: if res.verified {
                            format!("Verified metadata: {}", res.paper.title)
                        } else {
                            format!("Found {} candidate(s) (no exact auto-match).", res.candidates.len())
                        },
                    });
                }
                Err(err) => {
                    let _ = tx.send(BgMessage::Toast {
                        is_error: true,
                        text: format!("Verify failed: {err}"),
                    });
                }
            }
        });
    }

    fn spawn_oa_download(&mut self, pid: String) {
        let db = self.db.clone();
        let pdfs_dir = self.paths.pdfs_dir.clone();
        let tx = self.bg_tx.clone();
        self.busy_tasks += 1;
        self.busy_label = Some("Downloading open-access PDF...".into());
        std::thread::spawn(move || match download_open_access_paper(&db, &pdfs_dir, &pid) {
            Ok(res) => {
                let _ = tx.send(BgMessage::LibraryRefreshed);
                let _ = tx.send(BgMessage::Toast {
                    is_error: res.status != "downloaded" && res.status != "already_has_pdf",
                    text: res.message,
                });
            }
            Err(err) => {
                let _ = tx.send(BgMessage::Toast {
                    is_error: true,
                    text: format!("OA download failed: {err}"),
                });
            }
        });
    }

    fn spawn_check_alerts(&mut self, ids: Option<Vec<String>>) {
        let papers: Vec<PaperSummary> = self
            .papers
            .iter()
            .filter(|p| {
                !p.is_supplement
                    && ids
                        .as_ref()
                        .map(|list| list.contains(&p.paper_id))
                        .unwrap_or(true)
            })
            .cloned()
            .collect();
        let db = self.db.clone();
        let tx = self.bg_tx.clone();
        self.busy_tasks += 1;
        self.busy_label = Some(format!("Checking {} papers for alerts...", papers.len()));
        std::thread::spawn(move || {
            let alerts = check_library_alerts(&papers);
            let mut retracted = 0usize;
            let mut updates = 0usize;
            for (pid, upd) in &alerts {
                let _ = db.update_paper_alerts(pid, upd);
                if upd.is_retracted {
                    retracted += 1;
                }
                if !upd.published_doi.is_empty() {
                    updates += 1;
                }
            }
            let _ = tx.send(BgMessage::LibraryRefreshed);
            let _ = tx.send(BgMessage::Toast {
                is_error: false,
                text: format!(
                    "Retraction Watch & alert check complete: {retracted} retracted, {updates} peer-reviewed preprint update(s)."
                ),
            });
        });
    }

    /// Ultra-lightweight silent Retraction Watch check for newly added or verified papers
    /// (batched Crossref Retraction Watch `updated-by` + OpenAlex + Europe PMC, zero bulk files).
    fn spawn_lightweight_retraction_check(&mut self, ids: Vec<String>) {
        let mut seen = HashSet::new();
        let papers: Vec<PaperSummary> = ids
            .into_iter()
            .filter(|id| seen.insert(id.clone()))
            .filter_map(|id| self.db.get_paper(&id).ok().flatten())
            .filter(|p| {
                !p.is_supplement
                    && !p.is_retracted
                    && (p.doi.as_deref().is_some_and(|d| !d.trim().is_empty())
                        || p.pmid.as_deref().is_some_and(|m| !m.trim().is_empty()))
            })
            .collect();
        if papers.is_empty() {
            return;
        }
        let db = self.db.clone();
        let tx = self.bg_tx.clone();
        std::thread::Builder::new()
            .name("iterlit-retraction-watch".to_string())
            .spawn(move || {
                let alerts = check_papers_retractions_only(&papers);
                let mut newly_retracted = 0usize;
                for (pid, upd) in &alerts {
                    if upd.is_retracted {
                        let _ = db.update_paper_alerts(pid, upd);
                        newly_retracted += 1;
                    }
                }
                if newly_retracted > 0 {
                    let _ = tx.send(BgMessage::LibraryRefreshed);
                    let _ = tx.send(BgMessage::Toast {
                        is_error: true,
                        text: format!(
                            "Retraction Watch Alert: {newly_retracted} newly added paper{} flagged as retracted!",
                            if newly_retracted == 1 { "" } else { "s" }
                        ),
                    });
                }
            })
            .ok();
    }

    fn spawn_csl_catalog_search(&mut self, query: String, for_sidebar: bool) {
        let styles_dir = self.paths.styles_dir.clone();
        let tx = self.bg_tx.clone();
        std::thread::Builder::new()
            .name("iterlit-csl-catalog".to_string())
            .spawn(move || {
                let res = search_csl_catalog(&styles_dir, &query, 40, false)
                    .map_err(|e| e.to_string());
                let _ = tx.send(BgMessage::CslCatalogLoaded {
                    for_sidebar,
                    result: res,
                });
            })
            .ok();
    }

    fn spawn_csl_style_install(
        &mut self,
        style_id: String,
        for_sidebar: bool,
        set_as_default: bool,
    ) {
        let styles_dir = self.paths.styles_dir.clone();
        let tx = self.bg_tx.clone();
        std::thread::Builder::new()
            .name("iterlit-csl-install".to_string())
            .spawn(move || {
                let res = install_csl_style(&styles_dir, &style_id).map_err(|e| e.to_string());
                let _ = tx.send(BgMessage::CslStyleInstalled {
                    for_sidebar,
                    set_as_default,
                    result: res,
                });
            })
            .ok();
    }

    fn spawn_csl_file_import(
        &mut self,
        path: PathBuf,
        for_sidebar: bool,
        set_as_default: bool,
    ) {
        let styles_dir = self.paths.styles_dir.clone();
        let tx = self.bg_tx.clone();
        std::thread::Builder::new()
            .name("iterlit-csl-import".to_string())
            .spawn(move || {
                let res = import_local_csl_file(&styles_dir, &path).map_err(|e| e.to_string());
                let _ = tx.send(BgMessage::CslStyleInstalled {
                    for_sidebar,
                    set_as_default,
                    result: res,
                });
            })
            .ok();
    }

    fn spawn_upgrade_preprint(&mut self, pid: String) {
        let Some(paper) = self.papers.iter().find(|p| p.paper_id == pid).cloned() else {
            return;
        };
        if paper.published_doi.trim().is_empty() {
            return;
        }
        let pub_doi = paper.published_doi.clone();
        let db = self.db.clone();
        let pdfs_dir = self.paths.pdfs_dir.clone();
        let auto_rename = self.settings.auto_rename_pdfs;
        let tx = self.bg_tx.clone();
        self.busy_tasks += 1;
        self.busy_label = Some("Upgrading preprint to published version...".into());
        std::thread::spawn(move || {
            match verify_paper_metadata(&db, &pid, Some(&pub_doi), None, true) {
                Ok(_) => {
                    let _ = db.dismiss_published_alert(&pid);
                    let _ = download_open_access_paper(&db, &pdfs_dir, &pid);
                    if auto_rename {
                        let _ = rename_paper_pdf_clean(&db, &pdfs_dir, &pid);
                    }
                    let _ = tx.send(BgMessage::LibraryRefreshed);
                    let _ = tx.send(BgMessage::AutoCheckDuplicates);
                    let _ = tx.send(BgMessage::AutoCheckRetractions(vec![pid.clone()]));
                    let _ = tx.send(BgMessage::Toast {
                        is_error: false,
                        text: format!("Upgraded preprint to published DOI {pub_doi}."),
                    });
                }
                Err(err) => {
                    let _ = tx.send(BgMessage::Toast {
                        is_error: true,
                        text: format!("Preprint upgrade failed: {err}"),
                    });
                }
            }
        });
    }

    fn find_figure_for_editor(
        &self,
        source_paper_id: &str,
        figure_id: &str,
    ) -> Option<FigureData> {
        if let Some(fig) = self
            .tabs
            .get(source_paper_id)
            .and_then(|t| t.analysis.as_ref())
            .and_then(|a| a.figures.iter().find(|f| f.id == figure_id).cloned())
        {
            return Some(fig);
        }
        for tab in self.tabs.values() {
            if let Some(fig) = tab
                .all_figures()
                .into_iter()
                .find(|f| f.id == figure_id && f.source_paper_id == source_paper_id)
            {
                return Some(fig);
            }
        }
        if let Some(ref ed) = self.reader_view.panel_editor {
            if ed.figure.id == figure_id
                && (ed.figure.source_paper_id == source_paper_id
                    || ed.figure.source_paper_id.is_empty()
                    || ed.paper_id == source_paper_id)
            {
                return Some(ed.figure.clone());
            }
            if let Some(fig) = ed
                .all_figures
                .iter()
                .find(|f| f.id == figure_id && f.source_paper_id == source_paper_id)
                .or_else(|| ed.all_figures.iter().find(|f| f.id == figure_id))
                .cloned()
            {
                return Some(fig);
            }
        }
        self.db
            .get_analysis(source_paper_id)
            .ok()
            .flatten()
            .and_then(|a| a.figures.into_iter().find(|f| f.id == figure_id))
    }

    fn sync_updated_figure_across_ui(
        &mut self,
        source_paper_id: &str,
        figure_id: &str,
    ) -> Option<FigureData> {
        let mut best_fresh: Option<FigureData> = self
            .db
            .get_analysis(source_paper_id)
            .ok()
            .flatten()
            .and_then(|a| a.figures.into_iter().find(|f| f.id == figure_id));

        let editor_paper_id = self
            .reader_view
            .panel_editor
            .as_ref()
            .map(|ed| ed.paper_id.clone());

        let affected_tab_ids: Vec<String> = self
            .tabs
            .keys()
            .filter(|tid| {
                tid.as_str() == source_paper_id
                    || editor_paper_id.as_deref() == Some(tid.as_str())
                    || self.papers.iter().any(|p| {
                        p.paper_id == **tid && p.supplement_ids.iter().any(|s| s == source_paper_id)
                    })
            })
            .cloned()
            .collect();

        for tid in affected_tab_ids {
            if let Ok(Some(base)) = self.db.get_analysis(&tid) {
                let merged = self.merge_supplements_into_analysis(&tid, base);
                let fresh_in_merged = merged
                    .figures
                    .iter()
                    .find(|f| {
                        f.id == figure_id
                            && (f.source_paper_id == source_paper_id
                                || f.source_paper_id.is_empty())
                    })
                    .or_else(|| {
                        merged.supplements.iter().find_map(|s| {
                            s.figures.iter().find(|f| {
                                f.id == figure_id
                                    && (f.source_paper_id == source_paper_id
                                        || f.source_paper_id.is_empty())
                            })
                        })
                    })
                    .cloned();

                if let Some(ref fm) = fresh_in_merged {
                    best_fresh = Some(fm.clone());
                }
                let fig_for_pin = fresh_in_merged.as_ref().or(best_fresh.as_ref());

                if let Some(tab) = self.tabs.get_mut(&tid) {
                    tab.analysis = Some(merged);
                    if let (Some(fresh), Some(pinned)) = (fig_for_pin, tab.pinned.as_mut()) {
                        match pinned {
                            PinnedItem::Figure { figure, .. } => {
                                if figure.id == figure_id
                                    && (figure.source_paper_id == source_paper_id
                                        || figure.source_paper_id.is_empty())
                                {
                                    *figure = fresh.clone();
                                }
                            }
                            PinnedItem::PanelExcerpts { figure, panel, .. } => {
                                if figure.id == figure_id
                                    && (figure.source_paper_id == source_paper_id
                                        || figure.source_paper_id.is_empty())
                                {
                                    *figure = fresh.clone();
                                    if let Some(upd_p) = fresh.panels.iter().find(|p| {
                                        p.id == panel.id || p.norm_label == panel.norm_label
                                    }) {
                                        *panel = upd_p.clone();
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        if let Some(ref mut ed) = self.reader_view.panel_editor {
            ed.error_msg = None;
            if let Some(ref fresh) = best_fresh {
                for slot in &mut ed.all_figures {
                    if slot.id == figure_id
                        && (slot.source_paper_id == source_paper_id
                            || slot.source_paper_id.is_empty())
                    {
                        *slot = fresh.clone();
                    }
                }
                if ed.figure.id == figure_id
                    && (ed.figure.source_paper_id == source_paper_id
                        || ed.figure.source_paper_id.is_empty())
                {
                    ed.figure.bbox = fresh.bbox;
                    ed.figure.panels = fresh.panels.clone();
                    ed.figure.needs_ai_refine = fresh.needs_ai_refine;
                    ed.figure.suspect_panels = fresh.suspect_panels.clone();
                    ed.figure.refine_issues = fresh.refine_issues.clone();
                }
            }
        }

        best_fresh
    }

    fn handle_word_sidebar_actions(
        &mut self,
        sidebar_actions: Vec<WordSidebarAction>,
        ctx: &Context,
    ) {
        for sact in sidebar_actions {
            match sact {
                WordSidebarAction::ResolveSessionCite {
                    session_id,
                    style_id,
                    items,
                } => {
                    self.word_sidebar.note_word_command_dispatched();
                    if let Some(ref bridge) = self.bridge {
                        let _ = bridge.resolve_word_picker(
                            &session_id,
                            WordPickerResolution::InsertOrUpdate { style_id, items },
                        );
                    }
                }
                WordSidebarAction::ResolveSessionStyle {
                    session_id,
                    style_id,
                } => {
                    self.word_sidebar.note_word_command_dispatched();
                    if let Some(ref bridge) = self.bridge {
                        let _ = bridge.resolve_word_picker(
                            &session_id,
                            WordPickerResolution::ChangeStyle { style_id },
                        );
                    }
                }
                WordSidebarAction::CancelSession { session_id } => {
                    if let Some(ref bridge) = self.bridge {
                        let _ = bridge
                            .resolve_word_picker(&session_id, WordPickerResolution::Cancel);
                    }
                }
                WordSidebarAction::RunDirectWordCommand(cmd) => {
                    self.word_sidebar.note_word_command_dispatched();
                    let refocus_word = !matches!(cmd, WordSidebarCommand::SyncState);
                    if let Some(ref bridge) = self.bridge {
                        bridge.queue_word_sidebar_command(cmd);
                        spawn_trigger_word_apply_pending(&self.paths.data_dir, refocus_word);
                    }
                }
                WordSidebarAction::OpenPaperInMainApp(pid) => {
                    self.open_paper_tab(&pid, true);
                    self.window_hidden_to_tray = false;
                    ctx.send_viewport_cmd(ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(ViewportCommand::Focus);
                }
                WordSidebarAction::OpenMainApp => {
                    self.window_hidden_to_tray = false;
                    ctx.send_viewport_cmd(ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(ViewportCommand::Focus);
                }
                WordSidebarAction::SearchCslCatalog { query } => {
                    self.spawn_csl_catalog_search(query, true);
                }
                WordSidebarAction::InstallAndApplyCslStyle { style_id } => {
                    self.spawn_csl_style_install(style_id, true, false);
                }
                WordSidebarAction::ImportCslFile(path) => {
                    self.spawn_csl_file_import(path, true, false);
                }
                WordSidebarAction::CopyText(text) => {
                    if let Ok(mut cb) = arboard::Clipboard::new() {
                        let _ = cb.set_text(text);
                    }
                }
            }
        }
    }

    fn save_window_bounds_if_due(&mut self, ctx: &Context, force: bool) {
        if !force && self.last_window_save.elapsed() < Duration::from_secs(3) {
            return;
        }
        self.last_window_save = Instant::now();
        let info = ctx.input(|i| i.viewport().clone());
        let outer = info.outer_rect;
        let inner = info.inner_rect;
        if let Some(rect) = inner.or(outer) {
            let st = WindowState {
                width: rect.width().max(960.0),
                height: rect.height().max(620.0),
                x: outer.map(|r| r.min.x),
                y: outer.map(|r| r.min.y),
                maximized: info.maximized.unwrap_or(false),
            };
            let _ = st.save(&self.paths.data_dir);
        }
    }
}

impl eframe::App for LitReaderApp {
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        let (scroll_speed, smooth_mouse_scroll) = if self.settings_modal.open {
            (
                self.settings_modal.draft.mouse_scroll_speed,
                self.settings_modal.draft.smooth_mouse_scroll,
            )
        } else {
            (
                self.settings.mouse_scroll_speed,
                self.settings.smooth_mouse_scroll,
            )
        };
        if self.scroll_normalizer.process_raw_input(
            raw_input,
            scroll_speed,
            smooth_mouse_scroll,
        ) {
            ctx.request_repaint_after(Duration::from_millis(60));
        }
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_background_events(ctx);
        let bg_sidebar_actions = self.word_sidebar.tick_native_host(ctx);
        if !bg_sidebar_actions.is_empty() {
            self.handle_word_sidebar_actions(bg_sidebar_actions, ctx);
        }
        if self.word_sidebar.open {
            ctx.request_repaint_after(Duration::from_millis(60));
        } else if self.window_hidden_to_tray {
            ctx.request_repaint_after(Duration::from_millis(350));
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();

        // Intercept close-to-tray when tray icon is active
        if ctx.input(|i| i.viewport().close_requested()) {
            self.save_window_bounds_if_due(&ctx, true);
            if !self.quitting && self.settings.close_to_tray && self.tray.is_some() {
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                ctx.send_viewport_cmd(ViewportCommand::Visible(false));
                self.window_hidden_to_tray = true;
                return;
            }
        }

        self.handle_global_shortcuts(&ctx);
        self.save_window_bounds_if_due(&ctx, false);

        // Keep light repaint cadence when background work, tray, or bridge events are active
        if self.busy_tasks > 0 || !self.analyzing_ids.is_empty() || self.textures.has_in_flight() {
            ctx.request_repaint_after(Duration::from_millis(40));
        } else {
            ctx.request_repaint_after(Duration::from_millis(350));
        }

        let pal = theme::palette(self.dark_mode);
        let strip_bg = if self.dark_mode {
            Color32::from_rgb(0x0f, 0x17, 0x2a) // #0f172a
        } else {
            Color32::from_rgb(0xe9, 0xee, 0xf5) // #e9eef5
        };

        // ---- Unified Row-1 Global Tab Strip (38px, matching App.tsx .tabstrip) ----
        let mut tab_to_activate: Option<String> = None;
        let mut tab_to_close: Option<String> = None;
        let mut picker_open_active: Option<String> = None;
        let mut picker_open_bg: Option<String> = None;
        let mut open_settings_req = false;
        let mut toggle_theme_req = false;
        let mut open_cmd_palette_req = false;
        let mut switch_mode_req: Option<AppMode> = None;

        egui::Panel::top("lit_global_nav_bar")
            .exact_size(38.0)
            .frame(
                Frame::NONE
                    .fill(strip_bg)
                    .inner_margin(Margin {
                        left: 10,
                        right: 10,
                        top: 0,
                        bottom: 0,
                    }),
            )
            .show(ui, |ui| {
                let panel_rect = ui.max_rect();
                // Paint single 1px bottom border across full window width BEFORE tabs so
                // active bottom-joined tabs cleanly merge into the view below.
                ui.painter().line_segment(
                    [
                        pos2(panel_rect.left() - 10.0, panel_rect.bottom() - 0.5),
                        pos2(panel_rect.right() + 10.0, panel_rect.bottom() - 0.5),
                    ],
                    Stroke::new(1.0, pal.border),
                );

                ui.horizontal_centered(|ui| {
                    ui.set_height(38.0);
                    ui.spacing_mut().item_spacing.x = 4.0;

                    // 1. IterLit indigo-to-teal 24x24 brand badge
                    let (badge_rect, badge_resp) =
                        ui.allocate_exact_size(vec2(24.0, 24.0), Sense::hover());
                    icons::paint_brand_mark(ui.painter(), badge_rect);
                    badge_resp.on_hover_text("IterLit Reference Manager");

                    ui.add_space(4.0);

                    // 2. Three pinned App Tabs (Library, Graph, Notes) - bottom-joined 32px tall
                    if paint_pinned_app_tab(
                        ui,
                        Icon::Library,
                        "Library",
                        self.mode == AppMode::Library,
                        &pal,
                        self.dark_mode,
                    )
                    .on_hover_text("Library overview (Ctrl+L)")
                    .clicked()
                    {
                        switch_mode_req = Some(AppMode::Library);
                    }
                    if paint_pinned_app_tab(
                        ui,
                        Icon::Network,
                        "Graph",
                        self.mode == AppMode::Graph,
                        &pal,
                        self.dark_mode,
                    )
                    .on_hover_text("Citation Network Graph (Ctrl+G)")
                    .clicked()
                    {
                        switch_mode_req = Some(AppMode::Graph);
                    }
                    if paint_pinned_app_tab(
                        ui,
                        Icon::Highlighter,
                        "Notes",
                        self.mode == AppMode::NotesHub,
                        &pal,
                        self.dark_mode,
                    )
                    .on_hover_text("Cross-Paper Highlights & Notes Hub (Ctrl+Shift+H)")
                    .clicked()
                    {
                        switch_mode_req = Some(AppMode::NotesHub);
                    }

                    // 3. Subtle 1px x 18px vertical divider
                    {
                        let (drect, _) = ui.allocate_exact_size(vec2(9.0, 38.0), Sense::hover());
                        let cx = drect.center().x;
                        let cy = drect.center().y;
                        ui.painter().line_segment(
                            [pos2(cx, cy - 9.0), pos2(cx, cy + 9.0)],
                            Stroke::new(1.0, pal.border_strong),
                        );
                    }

                    // Compute exact width budget for horizontal paper tab strip so right controls never clip or overlap
                    let status_pill: Option<(Icon, String, Color32, Color32, Stroke)> =
                        if self.pdf_init_error.is_some() {
                            Some((
                                Icon::AlertTriangle,
                                "PDFium missing".to_string(),
                                pal.danger,
                                Color32::WHITE,
                                Stroke::NONE,
                            ))
                        } else if let Some(ref label) = self.models_download_label {
                            Some((
                                Icon::Loader,
                                label.clone(),
                                pal.accent_soft(self.dark_mode),
                                pal.accent,
                                Stroke::new(1.0, pal.accent.gamma_multiply(0.45)),
                            ))
                        } else if let Some(ref label) = self.busy_label {
                            Some((
                                Icon::Loader,
                                label.clone(),
                                pal.accent_soft(self.dark_mode),
                                pal.accent,
                                Stroke::new(1.0, pal.accent.gamma_multiply(0.45)),
                            ))
                        } else if self.busy_tasks > 0 {
                            Some((
                                Icon::Loader,
                                "Working...".to_string(),
                                pal.accent_soft(self.dark_mode),
                                pal.accent,
                                Stroke::new(1.0, pal.accent.gamma_multiply(0.45)),
                            ))
                        } else if !self.analyzing_ids.is_empty() {
                            Some((
                                Icon::Loader,
                                format!("Analyzing {}...", self.analyzing_ids.len()),
                                pal.accent_soft(self.dark_mode),
                                pal.supp,
                                Stroke::new(1.0, pal.supp.gamma_multiply(0.45)),
                            ))
                        } else {
                            None
                        };
                    let status_reserve = status_pill
                        .as_ref()
                        .map(|(_, text, _, fg, _)| {
                            let tw = ui
                                .painter()
                                .layout_no_wrap(text.clone(), FontId::proportional(11.0), *fg)
                                .size()
                                .x;
                            (16.0 + 11.5 + 5.0 + tw + 12.0).ceil().max(125.0)
                        })
                        .unwrap_or(0.0);
                    let right_controls_reserve = 220.0 + status_reserve;
                    let plus_btn_reserve = 34.0;
                    let tabs_budget =
                        (ui.available_width() - right_controls_reserve - plus_btn_reserve).max(0.0);

                    // 4. Open Paper Tabs RIGHT IN ROW 1
                    if !self.open_tab_ids.is_empty() && tabs_budget >= 60.0 {
                        let papers_by_id: HashMap<&str, &PaperSummary> = self
                            .papers
                            .iter()
                            .map(|p| (p.paper_id.as_str(), p))
                            .collect();

                        ui.scope(|ui| {
                            ui.spacing_mut().scroll.floating = true;
                            ui.spacing_mut().scroll.bar_width = 3.0;
                            ScrollArea::horizontal()
                                .id_salt("global_open_paper_tabs_scroll")
                                .auto_shrink([true, false])
                                .max_width(tabs_budget)
                                .show(ui, |ui| {
                                    ui.horizontal_centered(|ui| {
                                        ui.set_height(38.0);
                                        ui.spacing_mut().item_spacing.x = 3.0;

                                        for tid in &self.open_tab_ids {
                                            let is_active = self.mode == AppMode::Reader
                                                && self.active_paper_id.as_deref()
                                                    == Some(tid.as_str());
                                            let summary = papers_by_id.get(tid.as_str()).copied();
                                            let tab_analysis = self
                                                .tabs
                                                .get(tid.as_str())
                                                .and_then(|t| t.analysis.as_ref());
                                            let (short_lbl, full_tip) =
                                                format_tab_label(summary, tab_analysis, tid);
                                            let is_analyzing = self.analyzing_ids.contains(tid);
                                            let is_supp = summary
                                                .map(|s| s.is_supplement)
                                                .unwrap_or(false)
                                                || tab_analysis
                                                    .map(|a| a.is_supplement)
                                                    .unwrap_or(false);

                                            let font_id = FontId::proportional(11.5);
                                            let natural_text_w = ui
                                                .painter()
                                                .layout_no_wrap(
                                                    short_lbl.clone(),
                                                    font_id.clone(),
                                                    pal.text_primary,
                                                )
                                                .size()
                                                .x;
                                            let tab_w = (8.0 + 13.0 + 5.0 + natural_text_w + 6.0 + 18.0 + 4.0)
                                                .clamp(115.0, 215.0);

                                            let (slot_rect, _) = ui.allocate_exact_size(
                                                vec2(tab_w, 38.0),
                                                Sense::hover(),
                                            );
                                            let vis_rect = Rect::from_min_max(
                                                pos2(slot_rect.left(), slot_rect.bottom() - 30.0),
                                                slot_rect.max,
                                            );
                                            let close_rect = Rect::from_center_size(
                                                pos2(vis_rect.right() - 13.0, vis_rect.center().y),
                                                vec2(18.0, 18.0),
                                            );
                                            let body_rect = Rect::from_min_max(
                                                vis_rect.min,
                                                pos2(close_rect.left() - 1.0, vis_rect.max.y),
                                            );

                                            let tab_hovered = ui
                                                .ctx()
                                                .input(|i| i.pointer.hover_pos())
                                                .is_some_and(|p| vis_rect.contains(p));

                                            let tab_radius = CornerRadius {
                                                nw: 6,
                                                ne: 6,
                                                sw: 0,
                                                se: 0,
                                            };
                                            let bg = if is_active {
                                                pal.bg_surface
                                            } else if tab_hovered {
                                                if self.dark_mode {
                                                    Color32::from_rgb(0x1e, 0x29, 0x3b)
                                                } else {
                                                    Color32::from_rgb(0xdc, 0xe3, 0xee)
                                                }
                                            } else {
                                                Color32::TRANSPARENT
                                            };

                                            if is_active {
                                                ui.painter().rect(
                                                    vis_rect,
                                                    tab_radius,
                                                    bg,
                                                    Stroke::new(1.0, pal.border),
                                                    StrokeKind::Inside,
                                                );
                                                // Seamlessly blend bottom edge with surface below
                                                ui.painter().rect_filled(
                                                    Rect::from_min_max(
                                                        pos2(vis_rect.left() + 1.0, vis_rect.bottom() - 2.0),
                                                        pos2(vis_rect.right() - 1.0, vis_rect.bottom()),
                                                    ),
                                                    CornerRadius::ZERO,
                                                    pal.bg_surface,
                                                );
                                                // Crisp 2px top accent bar
                                                ui.painter().rect_filled(
                                                    Rect::from_min_max(
                                                        pos2(vis_rect.left() + 3.0, vis_rect.top()),
                                                        pos2(vis_rect.right() - 3.0, vis_rect.top() + 2.0),
                                                    ),
                                                    CornerRadius::same(1),
                                                    pal.accent,
                                                );
                                            } else if bg != Color32::TRANSPARENT {
                                                ui.painter().rect_filled(vis_rect, tab_radius, bg);
                                            }

                                            // Leading icon
                                            let (lead_icon, lead_col) = if is_analyzing {
                                                (Icon::Loader, pal.accent)
                                            } else if is_supp {
                                                (Icon::Paperclip, pal.supp)
                                            } else if is_active {
                                                (Icon::FileText, pal.accent)
                                            } else {
                                                (Icon::FileText, pal.text_muted)
                                            };
                                            let icon_rect = Rect::from_center_size(
                                                pos2(vis_rect.left() + 14.0, vis_rect.center().y),
                                                vec2(12.5, 12.5),
                                            );
                                            icons::paint_icon(
                                                ui.painter(),
                                                icon_rect,
                                                lead_icon,
                                                lead_col,
                                            );

                                            // Concise truncated tab label
                                            let text_x = icon_rect.right() + 5.0;
                                            let text_max_w = (close_rect.left() - text_x - 3.0).max(16.0);
                                            let display_lbl = truncate_tab_text(
                                                ui.painter(),
                                                &short_lbl,
                                                font_id.clone(),
                                                text_max_w,
                                            );
                                            let text_col = if is_active {
                                                pal.text_primary
                                            } else if tab_hovered {
                                                pal.text_primary
                                            } else {
                                                pal.text_secondary
                                            };
                                            let galley = ui.painter().layout_no_wrap(
                                                display_lbl,
                                                font_id,
                                                text_col,
                                            );
                                            let tpos = pos2(
                                                text_x,
                                                vis_rect.center().y - galley.size().y * 0.5,
                                            );
                                            ui.painter().galley(tpos, galley.clone(), text_col);
                                            if is_active {
                                                // Subtle crisp bolding for active tab label
                                                ui.painter().galley(
                                                    pos2(tpos.x + 0.35, tpos.y),
                                                    galley,
                                                    text_col,
                                                );
                                            }

                                            let body_resp = ui
                                                .interact(
                                                    body_rect,
                                                    Id::new(("global_paper_tab_body", tid)),
                                                    Sense::click(),
                                                )
                                                .on_hover_text(format!(
                                                    "{full_tip}\n(Middle-click to close)"
                                                ));

                                            let mut close_ui = ui.new_child(
                                                egui::UiBuilder::new()
                                                    .max_rect(close_rect)
                                                    .layout(Layout::left_to_right(Align::Center)),
                                            );
                                            let close_resp = icons::close_x_button(
                                                &mut close_ui,
                                                18.0,
                                                "Close tab",
                                            );

                                            if close_resp.clicked()
                                                || close_resp.middle_clicked()
                                                || body_resp.middle_clicked()
                                            {
                                                tab_to_close = Some(tid.clone());
                                            } else if body_resp.clicked() {
                                                tab_to_activate = Some(tid.clone());
                                            }
                                        }
                                    });
                                });
                        });
                    }

                    // 5. Quick-Open "+" button right after paper tabs
                    let plus_resp = icons::icon_only_button(
                        ui,
                        Icon::Plus,
                        vec2(26.0, 26.0),
                        false,
                        "Open another paper in a new tab",
                    );
                    Popup::menu(&plus_resp)
                        .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
                        .show(|ui| {
                            ui.set_min_width(340.0);
                            ui.horizontal(|ui| {
                                icons::draw_icon(ui, Icon::Search, 13.0, pal.text_muted);
                                ui.add(
                                    TextEdit::singleline(&mut self.reader_view.tab_picker_query)
                                        .desired_width(f32::INFINITY)
                                        .hint_text("Open paper in tab... (Shift+click = background)"),
                                );
                            });
                            ui.add_space(4.0);
                            let q = self.reader_view.tab_picker_query.trim().to_lowercase();
                            let pdf_papers: Vec<&PaperSummary> = self
                                .papers
                                .iter()
                                .filter(|p| p.has_pdf)
                                .filter(|p| {
                                    q.is_empty()
                                        || p.title.to_lowercase().contains(&q)
                                        || p.authors.to_lowercase().contains(&q)
                                        || p.filename.to_lowercase().contains(&q)
                                        || p.year.is_some_and(|y| y.to_string().contains(&q))
                                })
                                .take(35)
                                .collect();
                            ScrollArea::vertical()
                                .id_salt("global_tab_picker_list_scroll")
                                .max_height(300.0)
                                .show(ui, |ui| {
                                    if pdf_papers.is_empty() {
                                        ui.label(
                                            RichText::new("No matching PDFs in library.")
                                                .size(12.0)
                                                .color(pal.text_muted),
                                        );
                                    } else {
                                        for p in pdf_papers {
                                            let already_open =
                                                self.open_tab_ids.contains(&p.paper_id);
                                            let is_cur = self.mode == AppMode::Reader
                                                && self.active_paper_id.as_deref()
                                                    == Some(p.paper_id.as_str());
                                            let title_str = if !p.title.trim().is_empty() {
                                                p.title.as_str()
                                            } else {
                                                p.filename.as_str()
                                            };
                                            let short: String = if title_str.chars().count() > 40 {
                                                format!(
                                                    "{}...",
                                                    title_str.chars().take(38).collect::<String>()
                                                )
                                            } else {
                                                title_str.to_string()
                                            };
                                            ui.horizontal(|ui| {
                                                let ic = if p.is_supplement {
                                                    Icon::Paperclip
                                                } else {
                                                    Icon::FileText
                                                };
                                                let ic_col = if p.is_supplement {
                                                    pal.supp
                                                } else {
                                                    pal.text_muted
                                                };
                                                icons::draw_icon(ui, ic, 12.0, ic_col);
                                                if ui
                                                    .selectable_label(is_cur, &short)
                                                    .on_hover_text(title_str)
                                                    .clicked()
                                                {
                                                    let bg = ui.input(|i| i.modifiers.shift);
                                                    if bg {
                                                        picker_open_bg = Some(p.paper_id.clone());
                                                    } else {
                                                        picker_open_active =
                                                            Some(p.paper_id.clone());
                                                        ui.close();
                                                    }
                                                }
                                                ui.with_layout(
                                                    Layout::right_to_left(Align::Center),
                                                    |ui| {
                                                        if already_open {
                                                            ui.horizontal(|ui| {
                                                                icons::draw_icon(
                                                                    ui,
                                                                    Icon::Check,
                                                                    10.5,
                                                                    pal.panel,
                                                                );
                                                                ui.label(
                                                                    RichText::new("Open")
                                                                        .size(10.5)
                                                                        .color(pal.panel),
                                                                );
                                                            });
                                                        } else if icons::icon_only_button(
                                                            ui,
                                                            Icon::Plus,
                                                            vec2(20.0, 20.0),
                                                            false,
                                                            "Open in background tab",
                                                        )
                                                        .clicked()
                                                        {
                                                            picker_open_bg =
                                                                Some(p.paper_id.clone());
                                                        }
                                                    },
                                                );
                                            });
                                        }
                                    }
                                });
                        });

                    // 6. Right-aligned controls (added right-to-left)
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 5.0;

                        // Dark/Light toggle (amber Sun in dark mode, Moon in light mode)
                        let (theme_icon, theme_col, theme_tip) = if self.dark_mode {
                            (
                                Icon::Sun,
                                Color32::from_rgb(0xfb, 0xbf, 0x24),
                                "Switch to Light Mode",
                            )
                        } else {
                            (Icon::Moon, pal.text_secondary, "Switch to Dark Mode")
                        };
                        if icons::icon_only_colored(
                            ui,
                            theme_icon,
                            vec2(28.0, 28.0),
                            theme_col,
                            Color32::TRANSPARENT,
                            Stroke::NONE,
                            theme_tip,
                        )
                        .clicked()
                        {
                            toggle_theme_req = true;
                        }

                        // Settings quick icon
                        if icons::icon_only_button(
                            ui,
                            Icon::Settings,
                            vec2(28.0, 28.0),
                            self.settings_modal.open,
                            "Settings & Integrations (Ctrl+,)",
                        )
                        .clicked()
                        {
                            open_settings_req = true;
                        }

                        // Command Palette pill: allocated directly in right-to-left layout so sibling
                        // pills (e.g. "Analyzing...") always get a clean non-overlapping slot to its left
                        if paint_cmd_palette_pill(ui, &pal).clicked() {
                            open_cmd_palette_req = true;
                        }

                        // Subtle busy / analyzing / PDFium-missing status pill (cleanly left of Jump...)
                        if let Some((icon, text, fill, fg, stroke)) = status_pill {
                            paint_nav_status_pill(ui, icon, &text, fill, fg, stroke);
                        }
                    });
                });
            });

        // Apply deferred Row-1 tab strip actions cleanly outside borrows
        if let Some(m) = switch_mode_req {
            self.mode = m;
            if m == AppMode::NotesHub {
                self.reload_library_cache();
            }
        }
        if let Some(pid) = tab_to_activate {
            self.open_paper_tab(&pid, true);
        }
        if let Some(pid) = tab_to_close {
            self.close_paper_tab(&pid);
        }
        if let Some(pid) = picker_open_active {
            self.open_paper_tab(&pid, true);
            self.reader_view.tab_picker_query.clear();
        }
        if let Some(pid) = picker_open_bg {
            self.open_paper_tab(&pid, false);
        }
        if open_settings_req {
            self.open_settings_modal();
        }
        if toggle_theme_req {
            self.dark_mode = !self.dark_mode;
            theme::apply_theme(&ctx, self.dark_mode);
            let _ = self
                .db
                .set_setting_raw("ui_dark_mode", if self.dark_mode { "1" } else { "0" });
        }
        if open_cmd_palette_req {
            self.command_palette.open();
        }

        // ---- Main Active View ----
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(pal.bg_app))
            .show(ui, |ui| match self.mode {
                AppMode::Library => {
                    let lib_ctx = LibraryViewContext {
                        papers: &self.papers,
                        collections: &self.collections,
                        smart_collections: &self.smart_collections,
                        search_results: self.search_results.as_deref(),
                        active_paper_id: self.active_paper_id.as_deref(),
                        open_tab_ids: &self.open_tab_ids,
                        watched_folder_enabled: self.settings.watched_folder_enabled,
                        busy_label: self.busy_label.as_deref(),
                        duplicate_group_count: self.duplicate_group_count,
                        default_citation_style: &self.settings.default_citation_style,
                    };
                    let actions = self.library_view.show(ui, &lib_ctx);
                    if !actions.is_empty() {
                        self.handle_library_actions(actions, &ctx);
                    }
                }
                AppMode::Reader => {
                    if let Some(engine) = self.pdf_engine.clone() {
                        let vlm_avail = !self.db.get_openai_api_key().0.is_empty();
                        let reader_ctx = ReaderContext {
                            engine: &engine,
                            textures: &mut self.textures,
                            papers: &self.papers,
                            paper_paths: &self.paper_paths,
                            collections: &self.collections,
                            open_tab_ids: &self.open_tab_ids,
                            active_paper_id: self.active_paper_id.as_deref(),
                            tabs: &mut self.tabs,
                            highlight_labels: &self.settings.highlight_labels,
                            vlm_available: vlm_avail,
                        };
                        let actions = show_reader_view(ui, &mut self.reader_view, reader_ctx);
                        if !actions.is_empty() {
                            self.handle_reader_actions(actions, &ctx);
                        }
                    } else {
                        ui.centered_and_justified(|ui| {
                            ui.vertical_centered(|ui| {
                                ui.heading("PDFium library not loaded");
                                if let Some(ref e) = self.pdf_init_error {
                                    ui.label(e);
                                }
                                ui.label(format!(
                                    "Expected pdfium.dll in {}",
                                    self.paths.bin_dir.display()
                                ));
                            });
                        });
                    }
                }
                AppMode::Graph => {
                    let actions = self.graph_view.show(
                        ui,
                        self.dark_mode,
                        &self.papers,
                        &self.collections,
                    );
                    if !actions.is_empty() {
                        self.handle_graph_actions(actions);
                    }
                }
                AppMode::NotesHub => {
                    let actions = self.notes_hub.show(
                        ui,
                        &self.hub_items,
                        &self.collections,
                        &self.settings.highlight_labels,
                    );
                    if !actions.is_empty() {
                        self.handle_notes_hub_actions(actions);
                    }
                }
            });

        // ---- Global Modals & Overlays ----
        let all_tags: Vec<String> = self
            .papers
            .iter()
            .flat_map(|p| p.tags.iter().cloned())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();

        let mut modal_actions = Vec::new();
        modal_actions.extend(self.settings_modal.show(&ctx));
        modal_actions.extend(self.import_modal.show(&ctx));
        modal_actions.extend(self.duplicates_modal.show(&ctx));
        modal_actions.extend(
            self.smart_modal
                .show(&ctx, &self.collections, &all_tags),
        );
        modal_actions.extend(
            self.word_cite_modal
                .show(&ctx, &self.papers, &self.collections),
        );
        if !modal_actions.is_empty() {
            self.handle_modal_actions(modal_actions);
        }

        // ---- Independent Word-Docked Companion Sidebar Viewport ----
        let sidebar_actions = self.word_sidebar.show(
            &ctx,
            self.dark_mode,
            &self.papers,
            &self.collections,
        );
        if !sidebar_actions.is_empty() {
            self.handle_word_sidebar_actions(sidebar_actions, &ctx);
        }

        let pal_ctx = PaletteContext {
            is_dark: self.dark_mode,
            dark_pdf_pages: self.reader_view.dark_pdf,
            split_active: self.reader_view.split_paper_id.is_some(),
            has_active_tab: self.active_paper_id.is_some(),
        };
        if let Some(pact) = self.command_palette.show(&ctx, &self.papers, &pal_ctx) {
            self.handle_palette_action(pact, &ctx);
        }

        // ---- Floating Toast Banner ----
        let mut toast_clicked_action: Option<ToastAction> = None;
        if let Some((is_error, ref text, _)) = self.toast {
            let bg = if is_error {
                Color32::from_rgb(185, 28, 28)
            } else {
                Color32::from_rgb(30, 41, 59)
            };
            let pending_action = self.toast_action.clone();
            egui::Area::new(egui::Id::new("lit_global_toast"))
                .order(egui::Order::Tooltip)
                .interactable(true)
                .anchor(egui::Align2::RIGHT_BOTTOM, Vec2::new(-16.0, -16.0))
                .show(&ctx, |ui| {
                    egui::Frame::NONE
                        .fill(bg)
                        .corner_radius(8.0)
                        .inner_margin(egui::Margin::symmetric(14, 9))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 10.0;
                                ui.label(RichText::new(text).color(Color32::WHITE).size(12.5));
                                if let Some(ToastAction::OpenDuplicates) = pending_action {
                                    let btn = egui::Button::new(
                                        RichText::new("Review & Merge")
                                            .color(Color32::WHITE)
                                            .size(11.5)
                                            .strong(),
                                    )
                                    .fill(pal.accent)
                                    .corner_radius(CornerRadius::same(5));
                                    if ui.add(btn).clicked() {
                                        toast_clicked_action = Some(ToastAction::OpenDuplicates);
                                    }
                                } else if let Some(ToastAction::OpenSettings) = pending_action {
                                    let btn = egui::Button::new(
                                        RichText::new("Open Settings")
                                            .color(Color32::WHITE)
                                            .size(11.5)
                                            .strong(),
                                    )
                                    .fill(pal.accent)
                                    .corner_radius(CornerRadius::same(5));
                                    if ui.add(btn).clicked() {
                                        toast_clicked_action = Some(ToastAction::OpenSettings);
                                    }
                                }
                            });
                        });
                });
        }
        if let Some(action) = toast_clicked_action {
            match action {
                ToastAction::OpenDuplicates => {
                    self.duplicates_modal.open = true;
                    self.duplicates_modal.status_message = None;
                    self.duplicates_modal
                        .set_groups(self.cached_duplicate_groups.clone());
                    self.toast = None;
                    self.toast_action = None;
                    ctx.request_repaint();
                }
                ToastAction::OpenSettings => {
                    self.open_settings_modal();
                    self.toast = None;
                    self.toast_action = None;
                    ctx.request_repaint();
                }
            }
        }
        // ---- Automated Visual QA Screenshot Tour (only active with --screenshot-tour) ----
        self.step_screenshot_tour(&ctx);
    }
}

fn duplicate_groups_signature(groups: &[DuplicateGroupItem]) -> String {
    let mut group_sigs: Vec<String> = groups
        .iter()
        .map(|g| {
            let mut ids: Vec<&str> = g.papers.iter().map(|p| p.paper_id.as_str()).collect();
            ids.sort_unstable();
            ids.join(",")
        })
        .collect();
    group_sigs.sort_unstable();
    group_sigs.join("|")
}

fn format_tab_label(
    p: Option<&PaperSummary>,
    analysis: Option<&PaperAnalysis>,
    fallback_id: &str,
) -> (String, String) {
    let raw_title = p
        .map(|x| x.title.trim())
        .filter(|s| !s.is_empty())
        .or_else(|| analysis.map(|a| a.title.trim()).filter(|s| !s.is_empty()))
        .or_else(|| p.map(|x| x.filename.trim()).filter(|s| !s.is_empty()))
        .or_else(|| analysis.map(|a| a.filename.trim()).filter(|s| !s.is_empty()))
        .unwrap_or(fallback_id);
    let title = raw_title
        .strip_suffix(".pdf")
        .or_else(|| raw_title.strip_suffix(".PDF"))
        .unwrap_or(raw_title);

    let mut prefix = String::new();
    if let Some(paper) = p {
        if !paper.authors.trim().is_empty() {
            let first = paper
                .authors
                .split([',', ';'])
                .next()
                .unwrap_or("")
                .trim();
            let first = first.split(" and ").next().unwrap_or(first).trim();
            let parts: Vec<&str> = first.split_whitespace().collect();
            let surname = if parts.len() >= 2
                && parts
                    .last()
                    .is_some_and(|last| last.replace('.', "").len() <= 2)
            {
                parts[0]
            } else {
                parts.last().copied().unwrap_or(first)
            };
            if !surname.is_empty() {
                prefix = match paper.year {
                    Some(y) => format!("{surname} {y}"),
                    None => surname.to_string(),
                };
            }
        } else if let Some(y) = paper.year {
            prefix = y.to_string();
        }
    }

    let short = if prefix.is_empty() {
        title.to_string()
    } else {
        format!("{prefix} · {title}")
    };

    let mut full_parts = vec![title.to_string()];
    if let Some(paper) = p {
        let from_list = lit_core::metadata::format_authors_display(&paper.authors_list);
        let compact_authors = if !from_list.is_empty() {
            from_list
        } else {
            lit_core::metadata::format_authors_compact_str(&paper.authors)
        };
        if !compact_authors.trim().is_empty() {
            full_parts.push(compact_authors);
        }
        if let Some(y) = paper.year {
            full_parts.push(format!("({y})"));
        }
    }
    (short, full_parts.join(" - "))
}

fn register_local_pdf_in_db(
    db: &Database,
    pdfs_dir: &Path,
    engine: Option<&PdfEngine>,
    dst: &Path,
    hide_banners: bool,
    auto_rename: bool,
) -> Option<String> {
    register_local_pdf_in_db_ex(db, pdfs_dir, engine, dst, hide_banners, auto_rename, true)
        .map(|(pid, _)| pid)
}

fn register_local_pdf_in_db_ex(
    db: &Database,
    pdfs_dir: &Path,
    engine: Option<&PdfEngine>,
    dst: &Path,
    hide_banners: bool,
    auto_rename: bool,
    import_embedded_annotations: bool,
) -> Option<(String, usize)> {
    let fname = dst
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "paper.pdf".into());
    let pid = Database::compute_paper_id(dst).ok()?;

    let mut page_count = 0usize;
    let mut title = dst
        .file_stem()
        .map(|s| s.to_string_lossy().replace('_', " "))
        .unwrap_or_else(|| fname.clone());
    let mut authors = String::new();
    let mut doi: Option<String> = None;
    let mut extracted_pages: Option<Vec<RawPageData>> = None;

    if let Some(eng) = engine {
        if let Ok((meta, raw_pages)) = eng.extract_all_pages_data(dst, hide_banners) {
            page_count = meta.page_count;
            if !meta.title.trim().is_empty() {
                title = meta.title.trim().to_string();
            }
            if !meta.author.trim().is_empty() {
                authors = meta.author.trim().to_string();
            }
            let p1_text = raw_pages
                .first()
                .map(|p| p.full_text.as_str())
                .unwrap_or("");
            doi = lit_core::metadata::extract_doi_from_text(&meta.xmp_xml)
                .or_else(|| lit_core::metadata::extract_doi_from_text(p1_text));
            let page_texts: Vec<String> =
                raw_pages.iter().map(|p| p.full_text.clone()).collect();
            let _ = db.index_paper_fulltext_pages(&pid, dst, &page_texts);
            extracted_pages = Some(raw_pages);
        }
    }

    let meta_upd = MetadataUpdate {
        title: Some(title),
        authors: Some(authors),
        doi,
        ..Default::default()
    };
    if db
        .upsert_paper_record(
            &pid,
            &fname,
            dst,
            page_count,
            false,
            None,
            Some(&meta_upd),
        )
        .is_ok()
    {
        let anns = if import_embedded_annotations {
            import_embedded_annotations_into_db(db, &pid, dst, extracted_pages.as_deref())
                .unwrap_or(0)
        } else {
            0
        };
        if auto_rename {
            let _ = rename_paper_pdf_clean(db, pdfs_dir, &pid);
        }
        Some((pid, anns))
    } else {
        None
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_background_verify_batch(
    thread_name: &'static str,
    db: Database,
    pdfs_dir: PathBuf,
    tx: Sender<BgMessage>,
    paper_ids: Vec<String>,
    auto_rename: bool,
    delay_ms: u64,
    refresh_every: usize,
) {
    if paper_ids.is_empty() {
        return;
    }
    let stride = refresh_every.max(1);
    let _ = std::thread::Builder::new()
        .name(thread_name.to_string())
        .spawn(move || {
            let total = paper_ids.len();
            let mut pending_refresh = false;
            let mut verified_pids: Vec<String> = Vec::new();
            for (idx, pid) in paper_ids.into_iter().enumerate() {
                match verify_paper_metadata(&db, &pid, None, None, true) {
                    Ok(res) => {
                        if res.verified && auto_rename && res.paper.has_pdf {
                            let _ = rename_paper_pdf_clean(&db, &pdfs_dir, &pid);
                        }
                        if res.verified || res.paper.doi.is_some() || res.paper.pmid.is_some() {
                            verified_pids.push(pid.clone());
                        }
                        pending_refresh = true;
                        if (idx + 1) % stride == 0 || idx + 1 == total {
                            let _ = tx.send(BgMessage::LibraryRefreshed);
                            pending_refresh = false;
                        }
                    }
                    Err(err) => {
                        warn!(
                            "Background metadata verify ({thread_name}) failed for {pid}: {err}"
                        );
                    }
                }
                if total > 1 && idx + 1 < total && delay_ms > 0 {
                    std::thread::sleep(Duration::from_millis(delay_ms));
                }
            }
            if pending_refresh {
                let _ = tx.send(BgMessage::LibraryRefreshed);
            }
            let _ = tx.send(BgMessage::AutoCheckDuplicates);
            if !verified_pids.is_empty() {
                let _ = tx.send(BgMessage::AutoCheckRetractions(verified_pids));
            }
        });
}

fn truncate_tab_text(
    painter: &egui::Painter,
    text: &str,
    font_id: FontId,
    max_w: f32,
) -> String {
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
        let cand: String = chars[..mid].iter().collect::<String>() + "...";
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
        chars[..lo].iter().collect::<String>() + "..."
    }
}

fn paint_pinned_app_tab(
    ui: &mut egui::Ui,
    icon: Icon,
    label: &str,
    active: bool,
    pal: &theme::LitPalette,
    dark: bool,
) -> egui::Response {
    let font_id = FontId::proportional(12.0);
    let fg = if active {
        pal.accent
    } else {
        pal.text_secondary
    };
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), font_id.clone(), fg);
    let pad_x = 10.0;
    let icon_sz = 13.0;
    let gap = 5.0;
    let width = (pad_x * 2.0 + icon_sz + gap + galley.size().x).ceil();

    let (slot_rect, resp) = ui.allocate_exact_size(vec2(width, 38.0), Sense::click());
    let vis_rect = Rect::from_min_max(
        pos2(slot_rect.left(), slot_rect.bottom() - 32.0),
        slot_rect.max,
    );

    if ui.is_rect_visible(vis_rect) {
        let hovered = resp.hovered();
        let tab_radius = CornerRadius {
            nw: 7,
            ne: 7,
            sw: 0,
            se: 0,
        };
        if active {
            ui.painter().rect(
                vis_rect,
                tab_radius,
                pal.bg_surface,
                Stroke::new(1.0, pal.border),
                StrokeKind::Inside,
            );
            // Seamlessly join bottom of active pinned tab into surface below
            ui.painter().rect_filled(
                Rect::from_min_max(
                    pos2(vis_rect.left() + 1.0, vis_rect.bottom() - 2.0),
                    pos2(vis_rect.right() - 1.0, vis_rect.bottom()),
                ),
                CornerRadius::ZERO,
                pal.bg_surface,
            );
        } else if hovered {
            let hover_fill = if dark {
                Color32::from_rgb(0x1e, 0x29, 0x3b)
            } else {
                Color32::from_rgb(0xdc, 0xe3, 0xee)
            };
            ui.painter().rect_filled(vis_rect, tab_radius, hover_fill);
        }

        let draw_fg = if active {
            pal.accent
        } else if hovered {
            pal.text_primary
        } else {
            pal.text_secondary
        };

        let icon_rect = Rect::from_center_size(
            pos2(vis_rect.left() + pad_x + icon_sz * 0.5, vis_rect.center().y),
            vec2(icon_sz, icon_sz),
        );
        icons::paint_icon(ui.painter(), icon_rect, icon, draw_fg);

        let draw_galley = if draw_fg == fg {
            galley
        } else {
            ui.painter()
                .layout_no_wrap(label.to_string(), font_id, draw_fg)
        };
        let tpos = pos2(
            icon_rect.right() + gap,
            vis_rect.center().y - draw_galley.size().y * 0.5,
        );
        ui.painter().galley(tpos, draw_galley.clone(), draw_fg);
        if active {
            ui.painter()
                .galley(pos2(tpos.x + 0.35, tpos.y), draw_galley, draw_fg);
        }
    }

    resp
}

/// Self-contained right-to-left-safe `"Jump... Ctrl+K"` command palette pill.
fn paint_cmd_palette_pill(ui: &mut egui::Ui, pal: &theme::LitPalette) -> egui::Response {
    let pad_x = 8.0;
    let icon_sz = 12.0;
    let gap = 5.0;
    let lbl_galley = ui.painter().layout_no_wrap(
        "Jump...".to_string(),
        FontId::proportional(11.5),
        pal.text_muted,
    );
    let key_galley = ui.painter().layout_no_wrap(
        "Ctrl+K".to_string(),
        FontId::proportional(10.0),
        pal.text_muted,
    );
    let key_w = (key_galley.size().x + 8.0).ceil();
    let total_w = (pad_x * 2.0 + icon_sz + gap + lbl_galley.size().x + gap + key_w).ceil();
    let (rect, resp) = ui.allocate_exact_size(vec2(total_w, 24.0), Sense::click());

    if ui.is_rect_visible(rect) {
        let fill = if resp.hovered() {
            ui.visuals().widgets.hovered.bg_fill
        } else {
            pal.bg_surface
        };
        ui.painter().rect(
            rect,
            CornerRadius::same(7),
            fill,
            Stroke::new(1.0, pal.border_strong),
            StrokeKind::Inside,
        );

        let icon_rect = Rect::from_center_size(
            pos2(rect.left() + pad_x + icon_sz * 0.5, rect.center().y),
            vec2(icon_sz, icon_sz),
        );
        icons::paint_icon(ui.painter(), icon_rect, Icon::Search, pal.text_muted);

        let lbl_x = icon_rect.right() + gap;
        let lbl_w = lbl_galley.size().x;
        let lbl_pos = pos2(lbl_x, rect.center().y - lbl_galley.size().y * 0.5);
        ui.painter().galley(lbl_pos, lbl_galley, pal.text_muted);

        let key_rect = Rect::from_center_size(
            pos2(lbl_x + lbl_w + gap + key_w * 0.5, rect.center().y),
            vec2(key_w, 16.0),
        );
        ui.painter().rect(
            key_rect,
            CornerRadius::same(4),
            pal.bg_subtle,
            Stroke::new(1.0, pal.border),
            StrokeKind::Inside,
        );
        let key_pos = pos2(
            key_rect.center().x - key_galley.size().x * 0.5,
            key_rect.center().y - key_galley.size().y * 0.5,
        );
        ui.painter().galley(key_pos, key_galley, pal.text_muted);
    }

    resp.on_hover_text("Quick Command Palette (Ctrl+K)")
}

/// Self-contained right-to-left-safe top-bar status pill (`Analyzing N...`, busy task, or error).
fn paint_nav_status_pill(
    ui: &mut egui::Ui,
    icon: Icon,
    label: &str,
    fill: Color32,
    fg: Color32,
    stroke: Stroke,
) -> egui::Response {
    let pad_x = 8.0;
    let icon_sz = 11.5;
    let gap = 5.0;
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), FontId::proportional(11.0), fg);
    let total_w = (pad_x * 2.0 + icon_sz + gap + galley.size().x).ceil();
    let (rect, resp) = ui.allocate_exact_size(vec2(total_w, 22.0), Sense::hover());

    if ui.is_rect_visible(rect) {
        ui.painter()
            .rect(rect, CornerRadius::same(10), fill, stroke, StrokeKind::Inside);
        let icon_rect = Rect::from_center_size(
            pos2(rect.left() + pad_x + icon_sz * 0.5, rect.center().y),
            vec2(icon_sz, icon_sz),
        );
        icons::paint_icon(ui.painter(), icon_rect, icon, fg);
        let tpos = pos2(
            icon_rect.right() + gap,
            rect.center().y - galley.size().y * 0.5,
        );
        ui.painter().galley(tpos, galley.clone(), fg);
        ui.painter().galley(pos2(tpos.x + 0.35, tpos.y), galley, fg);
    }

    resp
}

/// Normalizes `Event::MouseWheel` streams before egui's `WheelState` processes them.
///
/// Why this exists (fixing upstream `egui#8215` on Windows trackpads + adding configurable speed):
/// - On Windows, `winit` translates Precision Touchpad two-finger scrolling (`WM_MOUSEWHEEL`) into
///   `MouseWheelUnit::Line` + `TouchPhase::Move` (never `TouchPhase::Start`/`End` or `Point`).
/// - `egui::WheelState::on_wheel_event` routes all `MouseWheelUnit::Line` events outside
///   `Status::InTouch` into its ~100ms exponential `unprocessed_wheel_delta` animation buffer.
///   During a fast or long trackpad swipe, hundreds of pixels of lag accumulate in that buffer
///   and surge forward AFTER the user lifts their fingers ("bigger swipe -> bigger jump at end").
/// - By detecting continuous/trackpad scroll streams (fractional `Line` deltas, `Point` deltas,
///   simultaneous X+Y deltas, rapid multi-event bursts, or `smooth_mouse_scroll == false`) and
///   wrapping them in `TouchPhase::Start` -> `MouseWheelUnit::Point` (`Move`) -> idle `End`,
///   `egui` enters `Status::InTouch`, applies every pixel 1:1 immediately with `unprocessed_wheel_delta == 0`,
///   and produces **0.0 px** of post-release jump — while keeping `Ctrl+Scroll` zoom untouched!
const BASE_LINE_SCROLL_PX: f32 = 40.0;
const TRACKPAD_STICKY_SECS: f64 = 0.35;
const DIRECT_TOUCH_IDLE_SECS: f64 = 0.055;
const RAPID_WHEEL_GAP_SECS: f64 = 0.038;

#[derive(Debug, Default)]
pub(crate) struct ScrollNormalizer {
    in_direct_touch: bool,
    in_direct_touch_modifiers: egui::Modifiers,
    current_modifiers: egui::Modifiers,
    native_touch_active: bool,
    trackpad_sticky_until: f64,
    last_direct_event_time: f64,
    last_line_event_time: f64,
    consecutive_rapid_lines: u32,
}

impl ScrollNormalizer {
    /// Rewrite `raw_input.events` in-place. Returns `true` when synthetic `InTouch` is active
    /// and the caller should schedule a short delayed repaint (~60ms) so idle `TouchPhase::End`
    /// cleanup runs promptly after fingers lift.
    pub(crate) fn process_raw_input(
        &mut self,
        raw_input: &mut egui::RawInput,
        scroll_speed: f32,
        smooth_mouse_scroll: bool,
    ) -> bool {
        let speed = lit_core::models::sanitize_mouse_scroll_speed(scroll_speed);
        let now = raw_input
            .time
            .unwrap_or(self.last_direct_event_time + raw_input.predicted_dt as f64);

        let mut frame_ctrl = self.current_modifiers.ctrl || self.current_modifiers.command;
        for e in &raw_input.events {
            match e {
                egui::Event::ModifiersChanged(m) => {
                    frame_ctrl = m.ctrl || m.command;
                }
                egui::Event::WindowFocused(false) => {
                    frame_ctrl = false;
                }
                _ => {}
            }
        }

        let move_wheels_in_frame = raw_input
            .events
            .iter()
            .filter(|e| {
                matches!(
                    e,
                    egui::Event::MouseWheel {
                        phase: egui::TouchPhase::Move,
                        modifiers,
                        ..
                    } if !modifiers.ctrl && !modifiers.command && !frame_ctrl
                )
            })
            .count();

        let mut new_events = Vec::with_capacity(raw_input.events.len() + 3);
        let mut emitted_direct_this_frame = false;
        let mut had_interrupting_event = false;

        for ev in raw_input.events.drain(..) {
            match ev {
                egui::Event::ModifiersChanged(m) => {
                    self.current_modifiers = m;
                    new_events.push(egui::Event::ModifiersChanged(m));
                }
                egui::Event::MouseWheel {
                    unit,
                    delta,
                    phase,
                    modifiers,
                } => {
                    let is_zoom = modifiers.ctrl
                        || modifiers.command
                        || self.current_modifiers.ctrl
                        || self.current_modifiers.command;
                    match phase {
                        egui::TouchPhase::Start => {
                            if self.in_direct_touch {
                                new_events.push(Self::synthetic_end());
                                self.in_direct_touch = false;
                            }
                            self.native_touch_active = true;
                            self.trackpad_sticky_until = now + TRACKPAD_STICKY_SECS;
                            new_events.push(egui::Event::MouseWheel {
                                unit,
                                delta,
                                phase,
                                modifiers,
                            });
                        }
                        egui::TouchPhase::End | egui::TouchPhase::Cancel => {
                            self.native_touch_active = false;
                            self.in_direct_touch = false;
                            new_events.push(egui::Event::MouseWheel {
                                unit,
                                delta,
                                phase,
                                modifiers,
                            });
                        }
                        egui::TouchPhase::Move => {
                            if is_zoom {
                                if self.in_direct_touch {
                                    new_events.push(Self::synthetic_end());
                                    self.in_direct_touch = false;
                                }
                                new_events.push(egui::Event::MouseWheel {
                                    unit,
                                    delta,
                                    phase,
                                    modifiers,
                                });
                            } else if self.native_touch_active {
                                new_events.push(egui::Event::MouseWheel {
                                    unit,
                                    delta: delta * speed,
                                    phase,
                                    modifiers,
                                });
                            } else {
                                let is_fractional_line = unit == egui::MouseWheelUnit::Line
                                    && ((delta.x - delta.x.round()).abs() > 1e-3
                                        || (delta.y - delta.y.round()).abs() > 1e-3);
                                let is_both_axes =
                                    delta.x.abs() > 1e-4 && delta.y.abs() > 1e-4;
                                let is_point = unit == egui::MouseWheelUnit::Point;

                                if unit == egui::MouseWheelUnit::Line {
                                    let dt_line = now - self.last_line_event_time;
                                    if move_wheels_in_frame >= 2
                                        || (self.last_line_event_time > 0.0
                                            && dt_line >= 0.0
                                            && dt_line < RAPID_WHEEL_GAP_SECS)
                                    {
                                        self.consecutive_rapid_lines =
                                            self.consecutive_rapid_lines.saturating_add(1);
                                    } else {
                                        self.consecutive_rapid_lines = 0;
                                    }
                                    self.last_line_event_time = now;
                                }

                                if is_fractional_line
                                    || is_point
                                    || is_both_axes
                                    || self.consecutive_rapid_lines >= 2
                                {
                                    self.trackpad_sticky_until = now + TRACKPAD_STICKY_SECS;
                                }

                                let use_direct =
                                    !smooth_mouse_scroll || now <= self.trackpad_sticky_until;

                                if use_direct {
                                    let point_delta = match unit {
                                        egui::MouseWheelUnit::Point => delta * speed,
                                        egui::MouseWheelUnit::Line => {
                                            delta * (BASE_LINE_SCROLL_PX * speed)
                                        }
                                        egui::MouseWheelUnit::Page => {
                                            delta * (BASE_LINE_SCROLL_PX * 12.0 * speed)
                                        }
                                    };
                                    if !self.in_direct_touch
                                        || self.in_direct_touch_modifiers != modifiers
                                    {
                                        // End clears any stale unprocessed_wheel_delta & latched modifiers
                                        new_events.push(Self::synthetic_end());
                                        new_events.push(egui::Event::MouseWheel {
                                            unit: egui::MouseWheelUnit::Point,
                                            delta: Vec2::ZERO,
                                            phase: egui::TouchPhase::Start,
                                            modifiers,
                                        });
                                        self.in_direct_touch = true;
                                        self.in_direct_touch_modifiers = modifiers;
                                    }
                                    new_events.push(egui::Event::MouseWheel {
                                        unit: egui::MouseWheelUnit::Point,
                                        delta: point_delta,
                                        phase: egui::TouchPhase::Move,
                                        modifiers,
                                    });
                                    self.last_direct_event_time = now;
                                    emitted_direct_this_frame = true;
                                } else {
                                    if self.in_direct_touch {
                                        new_events.push(Self::synthetic_end());
                                        self.in_direct_touch = false;
                                    }
                                    new_events.push(egui::Event::MouseWheel {
                                        unit,
                                        delta: delta * speed,
                                        phase,
                                        modifiers,
                                    });
                                }
                            }
                        }
                    }
                }
                other @ egui::Event::WindowFocused(false) => {
                    self.current_modifiers = egui::Modifiers::NONE;
                    had_interrupting_event = true;
                    new_events.push(other);
                }
                other @ (egui::Event::PointerButton { .. } | egui::Event::Key { .. }) => {
                    had_interrupting_event = true;
                    new_events.push(other);
                }
                other => new_events.push(other),
            }
        }

        let cur_ctrl = self.current_modifiers.ctrl || self.current_modifiers.command;
        if self.in_direct_touch
            && !emitted_direct_this_frame
            && (had_interrupting_event
                || cur_ctrl
                || (now - self.last_direct_event_time) >= DIRECT_TOUCH_IDLE_SECS)
        {
            new_events.push(Self::synthetic_end());
            self.in_direct_touch = false;
        }

        raw_input.events = new_events;
        self.in_direct_touch
    }

    fn synthetic_end() -> egui::Event {
        egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: Vec2::ZERO,
            phase: egui::TouchPhase::End,
            modifiers: egui::Modifiers::NONE,
        }
    }
}

#[cfg(test)]
mod scroll_normalizer_tests {
    use super::*;

    fn run_scroll_frame(
        ctx: &egui::Context,
        normalizer: Option<&mut ScrollNormalizer>,
        time: f64,
        events: Vec<egui::Event>,
        modifiers: egui::Modifiers,
        scroll_speed: f32,
        smooth_mouse_scroll: bool,
    ) -> (f32, f32, f32) {
        let mut raw = egui::RawInput::default();
        raw.screen_rect = Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 600.0)));
        raw.time = Some(time);
        raw.predicted_dt = 1.0 / 60.0;
        let mut evs = Vec::with_capacity(events.len() + 1);
        evs.push(egui::Event::ModifiersChanged(modifiers));
        evs.extend(events);
        raw.events = evs;
        if let Some(norm) = normalizer {
            let _ = norm.process_raw_input(&mut raw, scroll_speed, smooth_mouse_scroll);
        }
        let mut offset_y = 0.0_f32;
        let mut offset_x = 0.0_f32;
        let mut zoom_delta = 1.0_f32;
        let mut out = ctx.run_ui(raw, |ui| {
            zoom_delta = ui.ctx().input(|i| i.zoom_delta());
            egui::CentralPanel::default().show(ui, |ui| {
                let so = egui::ScrollArea::both()
                    .id_salt("test_scroll_area")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.allocate_exact_size(vec2(3000.0, 12_000.0), Sense::hover());
                    });
                offset_x = so.state.offset.x;
                offset_y = so.state.offset.y;
            });
        });
        out.textures_delta.clear();
        (offset_x, offset_y, zoom_delta)
    }

    #[test]
    fn windows_trackpad_big_swipe_has_zero_post_release_jump() {
        let pointer = egui::Event::PointerMoved(pos2(400.0, 300.0));

        // 1. Confirm baseline egui WITHOUT ScrollNormalizer exhibits large post-release jump
        let ctx_raw = egui::Context::default();
        let mut t = 0.0;
        let _ = run_scroll_frame(&ctx_raw, None, t, vec![pointer.clone()], Default::default(), 1.0, true);
        let mut last_during_raw = 0.0;
        for step in 1..=20 {
            t = step as f64 / 60.0;
            let ev = egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Line,
                delta: vec2(0.0, -0.75), // typical fast Windows Precision Touchpad fractional Line delta
                phase: egui::TouchPhase::Move,
                modifiers: Default::default(),
            };
            let (_, oy, _) = run_scroll_frame(&ctx_raw, None, t, vec![ev], Default::default(), 1.0, true);
            last_during_raw = oy;
        }
        let mut after_raw = last_during_raw;
        for step in 21..=35 {
            t = step as f64 / 60.0;
            let (_, oy, _) = run_scroll_frame(&ctx_raw, None, t, vec![], Default::default(), 1.0, true);
            after_raw = oy;
        }
        assert!(
            after_raw - last_during_raw > 50.0,
            "Baseline egui should reproduce the post-release jump (got {:.1}px)",
            after_raw - last_during_raw
        );

        // 2. With ScrollNormalizer, the exact same big Windows trackpad swipe has ZERO post-release jump!
        let ctx = egui::Context::default();
        let mut norm = ScrollNormalizer::default();
        t = 0.0;
        let _ = run_scroll_frame(&ctx, Some(&mut norm), t, vec![pointer], Default::default(), 1.0, true);
        let mut last_during = 0.0;
        for step in 1..=20 {
            t = step as f64 / 60.0;
            let ev = egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Line,
                delta: vec2(0.0, -0.75),
                phase: egui::TouchPhase::Move,
                modifiers: Default::default(),
            };
            let (_, oy, _) = run_scroll_frame(&ctx, Some(&mut norm), t, vec![ev], Default::default(), 1.0, true);
            last_during = oy;
        }
        // Expected exact distance: 20 * 0.75 * 40.0 = 600.0 px already applied by release!
        assert!(
            (last_during - 600.0).abs() < 1.0,
            "Trackpad should apply 1:1 immediately during swipe: got {last_during:.2}, expected 600.0"
        );
        // After fingers lift (15 frames with zero events): ZERO extra movement!
        for step in 21..=35 {
            t = step as f64 / 60.0;
            let (_, oy, _) = run_scroll_frame(&ctx, Some(&mut norm), t, vec![], Default::default(), 1.0, true);
            assert!(
                (oy - last_during).abs() < 0.01,
                "Post-release jump detected on frame {step}: during={last_during:.2}, after={oy:.2}"
            );
        }
        assert!(!norm.in_direct_touch, "Idle cleanup must close synthetic InTouch");
    }

    #[test]
    fn mouse_scroll_speed_scales_scroll_without_affecting_ctrl_zoom() {
        let pointer = egui::Event::PointerMoved(pos2(400.0, 300.0));

        // 1x vs 2.5x scroll speed (instant mode for exact distance check)
        let measure_scroll = |speed: f32| -> f32 {
            let ctx = egui::Context::default();
            let mut norm = ScrollNormalizer::default();
            let _ = run_scroll_frame(&ctx, Some(&mut norm), 0.0, vec![pointer.clone()], Default::default(), speed, false);
            let ev = egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Line,
                delta: vec2(0.0, -1.0),
                phase: egui::TouchPhase::Move,
                modifiers: Default::default(),
            };
            let (_, oy, _) = run_scroll_frame(&ctx, Some(&mut norm), 0.1, vec![ev], Default::default(), speed, false);
            oy
        };
        let d_1x = measure_scroll(1.0);
        let d_25x = measure_scroll(2.5);
        assert!((d_1x - 40.0).abs() < 0.5, "1x notch should move 40px, got {d_1x}");
        assert!((d_25x - 100.0).abs() < 0.5, "2.5x notch should move 100px, got {d_25x}");

        // Ctrl+Scroll zoom must NOT be affected by mouse_scroll_speed
        let measure_zoom = |speed: f32| -> f32 {
            let ctx = egui::Context::default();
            let mut norm = ScrollNormalizer::default();
            let ctrl = egui::Modifiers {
                ctrl: true,
                command: true,
                ..Default::default()
            };
            let _ = run_scroll_frame(&ctx, Some(&mut norm), 0.0, vec![pointer.clone()], ctrl, speed, true);
            let ev = egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Line,
                delta: vec2(0.0, 1.0),
                phase: egui::TouchPhase::Move,
                modifiers: ctrl,
            };
            let (_, _, zd) = run_scroll_frame(&ctx, Some(&mut norm), 0.1, vec![ev], ctrl, speed, true);
            zd
        };
        let z_1x = measure_zoom(1.0);
        let z_3x = measure_zoom(3.0);
        assert!(z_1x > 1.01);
        assert!(
            (z_1x - z_3x).abs() < 1e-4,
            "Ctrl+Scroll zoom must remain independent of mouse_scroll_speed: 1x={z_1x}, 3x={z_3x}"
        );
    }

    #[test]
    fn shift_modifier_mid_trackpad_gesture_never_latches() {
        let pointer = egui::Event::PointerMoved(pos2(400.0, 300.0));
        let ctx = egui::Context::default();
        let mut norm = ScrollNormalizer::default();
        let _ = run_scroll_frame(&ctx, Some(&mut norm), 0.0, vec![pointer], Default::default(), 1.0, true);

        // Step 1: trackpad scroll with Shift -> moves horizontally
        let shift = egui::Modifiers {
            shift: true,
            ..Default::default()
        };
        let (ox1, oy1, _) = run_scroll_frame(
            &ctx,
            Some(&mut norm),
            0.016,
            vec![egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Line,
                delta: vec2(0.0, -0.5),
                phase: egui::TouchPhase::Move,
                modifiers: shift,
            }],
            shift,
            1.0,
            true,
        );
        assert!(ox1 > 10.0 && oy1.abs() < 0.1, "Shift+trackpad should scroll horizontally: ox={ox1}, oy={oy1}");

        // Step 2: immediately release Shift on next frame -> must scroll vertically, NOT stay latched horizontal!
        let (ox2, oy2, _) = run_scroll_frame(
            &ctx,
            Some(&mut norm),
            0.032,
            vec![egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Line,
                delta: vec2(0.0, -0.5),
                phase: egui::TouchPhase::Move,
                modifiers: Default::default(),
            }],
            Default::default(),
            1.0,
            true,
        );
        assert!((ox2 - ox1).abs() < 0.1, "Shift must NOT stay latched after release: ox1={ox1}, ox2={ox2}");
        assert!(oy2 > 10.0, "Releasing Shift must immediately resume vertical scroll: oy2={oy2}");
    }
}
