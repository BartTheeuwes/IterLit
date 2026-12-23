use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const ANALYSIS_VERSION: &str = "2.12";

pub fn default_highlight_labels() -> BTreeMap<String, String> {
    BTreeMap::from([
        ("yellow".to_string(), "Key Finding".to_string()),
        ("green".to_string(), "Methods".to_string()),
        ("blue".to_string(), "Background".to_string()),
        ("pink".to_string(), "Question".to_string()),
        ("orange".to_string(), "Important Quote".to_string()),
        ("purple".to_string(), "Figure Note".to_string()),
    ])
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PageSize {
    pub page: usize, // 1-indexed
    pub width: f32,
    pub height: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct PanelData {
    pub id: String,
    pub label: String,
    pub norm_label: String,
    pub bbox: [f32; 4], // normalized [x0, y0, x1, y1]
    pub label_bbox: Option<[f32; 4]>,
    pub subcaption: String,
    pub detection_method: String, // vector | ocr | hybrid | manual | vlm | neural | full
    pub confidence: f32,
    pub mention_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct FigureData {
    pub id: String, // fig_1, ext_fig_2, supp_fig_3
    pub kind: String, // "main" | "extended" | "supplementary"
    pub number: String,
    pub label: String,
    pub source_paper_id: String,
    pub source_is_supplement: bool,
    pub page: usize,         // 1-indexed graphic page
    pub caption_page: usize, // 1-indexed caption page
    pub bbox: [f32; 4],
    pub caption_bbox: Option<[f32; 4]>,
    pub page_width: f32,
    pub page_height: f32,
    pub title: String,
    pub caption: String,
    pub expected_panels: Vec<String>,
    pub needs_ai_refine: bool,
    pub refine_issues: Vec<String>,
    pub suspect_panels: Vec<String>,
    pub panels: Vec<PanelData>,
    pub mention_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct FigureMention {
    pub id: String,
    pub page: usize,
    pub raw_text: String,
    pub rects: Vec<[f32; 4]>,
    pub figure_id: String,
    pub figure_kind: String, // "main" | "extended" | "supplementary"
    pub figure_number: String,
    pub panel_labels: Vec<String>,
    pub excerpt: String,
    pub highlight_start: usize,
    pub highlight_end: usize,
    pub excerpt_rects: Vec<[f32; 4]>,
    pub section: Option<String>,
    pub resolved_paper_id: Option<String>,
    pub resolved_figure_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AcronymOccurrence {
    pub page: usize,
    pub bbox: [f32; 4],
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AcronymEntry {
    pub id: String,
    pub short: String,
    pub long: String,
    pub definition_page: usize,
    pub definition_excerpt: String,
    pub occurrences: Vec<AcronymOccurrence>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct CitationEntry {
    pub id: String,
    pub number: Option<i32>,
    pub first_author: String,
    pub year: Option<String>,
    pub raw_text: String,
    pub page: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct CitationMention {
    pub id: String,
    pub page: usize,
    pub raw_text: String,
    pub rects: Vec<[f32; 4]>,
    pub citation_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SupplementSummary {
    pub paper_id: String,
    pub filename: String,
    pub title: String,
    pub page_count: usize,
    pub figure_count: usize,
    pub figures: Vec<FigureData>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct PaperSummary {
    pub paper_id: String,
    pub filename: String,
    pub title: String,
    pub authors: String,
    pub authors_list: Vec<String>,
    pub journal: String,
    pub year: Option<i32>,
    pub volume: String,
    pub issue: String,
    pub pages: String,
    pub doi: Option<String>,
    pub pmid: Option<String>,
    pub pmcid: Option<String>,
    pub arxiv_id: Option<String>,
    #[serde(rename = "abstract")]
    pub abstract_text: String,
    pub publisher: String,
    pub url: String,
    pub citation_count: Option<i32>,
    pub metadata_status: String, // extracted | verified | manual | needs_review
    pub metadata_source: String,
    pub is_read: bool,
    pub is_starred: bool,
    pub added_at: String,
    pub downloaded_at: String,
    pub has_pdf: bool,
    pub page_count: usize,
    pub is_supplement: bool,
    pub parent_paper_id: Option<String>,
    pub analyzed: bool,
    pub figure_count: usize,
    pub panel_count: usize,
    pub mention_count: usize,
    pub acronym_count: usize,
    pub annotation_count: usize,
    pub has_notes: bool,
    pub download_status: String,
    pub download_error: String,
    pub is_retracted: bool,
    pub retraction_note: String,
    pub published_doi: String,
    pub published_journal: String,
    pub published_year: Option<i32>,
    pub search_score: Option<f64>,
    pub search_match_source: String,
    pub search_match_snippet: String,
    pub search_match_count: usize,
    pub tags: Vec<String>,
    pub collection_ids: Vec<String>,
    pub supplement_ids: Vec<String>,
}

impl PaperSummary {
    pub fn abstract_str(&self) -> &str {
        &self.abstract_text
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct PaperAnalysis {
    pub paper_id: String,
    pub filename: String,
    pub title: String,
    pub authors: String,
    pub doi: Option<String>,
    pub page_count: usize,
    pub page_sizes: Vec<PageSize>,
    pub is_supplement: bool,
    pub parent_paper_id: Option<String>,
    pub analysis_version: String,
    pub figures: Vec<FigureData>,
    pub mentions: Vec<FigureMention>,
    pub acronyms: Vec<AcronymEntry>,
    pub citations: Vec<CitationEntry>,
    pub citation_mentions: Vec<CitationMention>,
    pub supplements: Vec<SupplementSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AnalysisProgressEvent {
    pub stage: String, // text_annotations | figures_detected | panel | ai_refined | done
    pub completed_figures: usize,
    pub total_figures: usize,
    pub figure_id: Option<String>,
    pub figure_label: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct MetadataUpdate {
    pub title: Option<String>,
    pub authors: Option<String>,
    pub authors_list: Option<Vec<String>>,
    pub journal: Option<String>,
    pub year: Option<i32>,
    pub volume: Option<String>,
    pub issue: Option<String>,
    pub pages: Option<String>,
    pub doi: Option<String>,
    pub pmid: Option<String>,
    pub pmcid: Option<String>,
    pub arxiv_id: Option<String>,
    #[serde(rename = "abstract")]
    pub abstract_text: Option<String>,
    pub publisher: Option<String>,
    pub url: Option<String>,
    pub citation_count: Option<i32>,
    pub metadata_status: Option<String>,
    pub metadata_source: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct MetadataCandidate {
    pub title: String,
    pub authors: String,
    pub authors_list: Vec<String>,
    pub journal: String,
    pub year: Option<i32>,
    pub volume: String,
    pub issue: String,
    pub pages: String,
    pub doi: Option<String>,
    pub pmid: Option<String>,
    pub pmcid: Option<String>,
    pub arxiv_id: Option<String>,
    #[serde(rename = "abstract")]
    pub abstract_text: String,
    pub publisher: String,
    pub url: String,
    pub citation_count: Option<i32>,
    pub metadata_source: String,
    pub match_score: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct CollectionItem {
    pub id: String,
    pub name: String,
    pub color: String,
    pub paper_count: usize,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AnnotationItem {
    pub id: String,
    pub paper_id: String,
    #[serde(rename = "type")]
    pub ann_type: String, // "highlight" | "note" | "panel_note"
    pub page: usize,      // 1-indexed
    pub color: String,    // yellow | green | blue | pink | orange | purple
    pub rects: Vec<[f32; 4]>,
    pub selected_text: String,
    pub comment: String,
    pub figure_id: Option<String>,
    pub panel_label: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AnnotationCreate {
    #[serde(rename = "type")]
    pub ann_type: String,
    pub page: usize,
    pub color: String,
    pub rects: Vec<[f32; 4]>,
    pub selected_text: String,
    pub comment: String,
    pub figure_id: Option<String>,
    pub panel_label: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AnnotationUpdate {
    pub color: Option<String>,
    pub comment: Option<String>,
    pub rects: Option<Vec<[f32; 4]>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct PaperNoteData {
    pub paper_id: String,
    pub content: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct PdfSearchMatch {
    pub index: usize,
    pub page: usize, // 1-indexed
    pub rect: [f32; 4],
    pub snippet: String,
}

pub const MIN_MOUSE_SCROLL_SPEED: f32 = 0.25;
pub const MAX_MOUSE_SCROLL_SPEED: f32 = 4.0;

pub fn sanitize_mouse_scroll_speed(v: f32) -> f32 {
    if v.is_finite() {
        v.clamp(MIN_MOUSE_SCROLL_SPEED, MAX_MOUSE_SCROLL_SPEED)
    } else {
        1.0
    }
}

fn default_true() -> bool {
    true
}

fn default_one_f32() -> f32 {
    1.0
}

fn default_citation_style() -> String {
    "nature".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettingsData {
    pub watched_folder_enabled: bool,
    pub watched_folder_path: String,
    pub clipper_enabled: bool,
    pub auto_download_on_add: bool,
    pub auto_rename_pdfs: bool,
    #[serde(default = "default_true")]
    pub auto_check_duplicates: bool,
    #[serde(default = "default_true")]
    pub auto_check_retractions: bool,
    #[serde(default = "default_citation_style")]
    pub default_citation_style: String,
    pub auto_backup_enabled: bool,
    pub sync_folder_enabled: bool,
    pub sync_folder_path: String,
    pub highlight_labels: BTreeMap<String, String>,
    pub openai_api_key_set: bool,
    pub openai_api_key_masked: String,
    pub openai_api_key_source: String, // "settings" | "env" | ""
    pub auto_ai_refine_flagged: bool,
    pub hide_preprint_banners: bool,
    #[serde(default = "default_one_f32")]
    pub mouse_scroll_speed: f32,
    #[serde(default = "default_true")]
    pub smooth_mouse_scroll: bool,
    pub close_to_tray: bool,
    pub start_at_login: bool,
}

impl Default for AppSettingsData {
    fn default() -> Self {
        Self {
            watched_folder_enabled: false,
            watched_folder_path: String::new(),
            clipper_enabled: true,
            auto_download_on_add: true,
            auto_rename_pdfs: true,
            auto_check_duplicates: true,
            auto_check_retractions: true,
            default_citation_style: default_citation_style(),
            auto_backup_enabled: true,
            sync_folder_enabled: false,
            sync_folder_path: String::new(),
            highlight_labels: default_highlight_labels(),
            openai_api_key_set: false,
            openai_api_key_masked: String::new(),
            openai_api_key_source: String::new(),
            auto_ai_refine_flagged: false,
            hide_preprint_banners: true,
            mouse_scroll_speed: 1.0,
            smooth_mouse_scroll: true,
            close_to_tray: false,
            start_at_login: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SmartCollectionRules {
    pub query: String,
    pub year_min: Option<i32>,
    pub year_max: Option<i32>,
    pub tag: String,
    pub collection_id: String,
    pub read_status: String, // "all" | "unread" | "read"
    pub starred_only: bool,
    pub pdf_status: String, // "all" | "has_pdf" | "no_pdf"
    pub has_notes_only: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SmartCollectionItem {
    pub id: String,
    pub name: String,
    pub color: String,
    pub rules: SmartCollectionRules,
    pub match_count: usize,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct DuplicateGroupItem {
    pub reason: String,
    pub similarity: f64,
    pub papers: Vec<PaperSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct BackupEntry {
    pub filename: String,
    pub path: String,
    pub size_bytes: u64,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SyncRunReport {
    pub sync_dir: String,
    pub exported_papers: usize,
    pub exported_pdfs: usize,
    pub imported_papers: usize,
    pub imported_notes: usize,
    pub imported_annotations: usize,
    pub synced_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct HighlightsHubItem {
    pub kind: String, // "annotation" | "notebook"
    pub id: String,
    pub paper_id: String,
    pub paper_title: String,
    pub paper_authors: String,
    pub paper_year: Option<i32>,
    pub paper_journal: String,
    pub paper_has_pdf: bool,
    pub paper_tags: Vec<String>,
    pub paper_collection_ids: Vec<String>,
    #[serde(rename = "type")]
    pub item_type: String, // "highlight" | "note" | "panel_note" | "notebook"
    pub page: usize,
    pub color: String,
    pub selected_text: String,
    pub comment: String,
    pub figure_id: Option<String>,
    pub panel_label: Option<String>,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct CitationGraphNode {
    pub id: String,
    pub paper_id: Option<String>,
    pub openalex_id: String,
    pub in_library: bool,
    pub has_pdf: bool,
    pub role: String, // "library" | "seed" | "prior" | "citing" | "discovered"
    pub label: String,
    pub title: String,
    pub authors: String,
    pub journal: String,
    pub year: Option<i32>,
    pub doi: Option<String>,
    #[serde(rename = "abstract")]
    pub abstract_text: String,
    pub cited_by_count: i64,
    pub in_library_citations: usize,
    pub cited_by_library_titles: Vec<String>,
    pub cites_library_count: usize,
    pub cites_library_titles: Vec<String>,
    pub relevance_score: f64,
    pub is_retracted: bool,
    pub collection_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct CitationGraphEdge {
    pub source: String,
    pub target: String,
    pub kind: String, // "internal" | "discovery" | "prior" | "citing" | "cites"
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct CitationGraphStats {
    pub library_nodes: usize,
    pub discovered_nodes: usize,
    pub edges: usize,
    pub unverified_without_doi: usize,
    pub seed_node_id: Option<String>,
    pub seed_in_library: Option<bool>,
    pub citing_sort: Option<String>,
    pub total_discovered_available: usize,
    pub total_prior_available: usize,
    pub shown_prior: usize,
    pub total_citing_available: usize,
    pub shown_citing: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct CitationGraphResponse {
    pub mode: String, // "library" | "discovery" | "ego"
    pub nodes: Vec<CitationGraphNode>,
    pub edges: Vec<CitationGraphEdge>,
    pub stats: CitationGraphStats,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct WordCitationItem {
    pub paper_id: String,
    pub prefix: String,
    pub suffix: String,
    pub locator: String,
    pub suppress_author: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct WordCitationCluster {
    pub cluster_id: String,
    pub items: Vec<WordCitationItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct WordFormatRequest {
    pub style_id: String,
    pub clusters: Vec<WordCitationCluster>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct WordStyleInfo {
    pub id: String,
    pub name: String,
    pub category: String, // "numeric" | "author-year" | "note" | "label"
    pub example_intext: String,
    pub example_bib: String,
    /// Origin tier: "featured" | "builtin" | "installed"
    pub source: String,
    /// Canonical CSL style URI / identifier when known.
    pub csl_id: String,
}

/// Entry from the official 10,800+ CSL style repository catalog (Zotero/CSL Styles Repo).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct CslCatalogEntry {
    pub id: String,
    pub title: String,
    pub category: String, // "numeric" | "author-year" | "note" | "label"
    pub dependent: bool,
    pub fields: Vec<String>,
    pub installed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct PaperAlertUpdate {
    pub is_retracted: bool,
    pub retraction_note: String,
    pub published_doi: String,
    pub published_journal: String,
    pub published_year: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct DownloadPaperResult {
    pub status: String, // "downloaded" | "already_has_pdf" | "paywalled" | "not_found"
    pub message: String,
    pub paper: PaperSummary,
    pub supplements_downloaded: usize,
    pub source: String,
    pub combined_pdf: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ImportReferencesResult {
    pub imported: usize,
    pub skipped_duplicates: usize,
    pub pdfs_attached: usize,
    pub papers: Vec<PaperSummary>,
    pub attached_paper_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct OverlayVisibility {
    pub mentions: bool,
    pub panels: bool,
    pub acronyms: bool,
    pub citations: bool,
}

impl Default for OverlayVisibility {
    fn default() -> Self {
        Self {
            mentions: true,
            panels: true,
            acronyms: true,
            citations: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ReadingPosition {
    pub page: usize,
    pub frac: f32,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct WordFormattedCluster {
    pub cluster_id: String,
    pub html: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct WordBibliographyEntry {
    pub paper_id: String,
    pub index: usize,
    pub html: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct WordBibliographyBlock {
    pub count: usize,
    pub entries: Vec<WordBibliographyEntry>,
    pub html: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct WordFormatResponse {
    pub style: WordStyleInfo,
    pub clusters: Vec<WordFormattedCluster>,
    pub bibliography: WordBibliographyBlock,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct GraphPrefs {
    pub mode: String,             // "discovery" | "library" | "ego"
    pub layout: String,           // "timeline" | "force"
    pub size_by: String,          // "relevance" | "global" | "library"
    pub collection_id: String,
    pub min_shared: usize,
    pub max_discovered: usize,
    pub ego_max_prior: usize,
    pub ego_max_citing: usize,
    pub citing_sort: String,         // "cited" | "recent"
    pub cross_links_pref: String,    // "auto" | "all" | "hover"
    pub discovery_direction: String, // "both" | "cited" | "citing"
}

impl Default for GraphPrefs {
    fn default() -> Self {
        Self {
            mode: "discovery".to_string(),
            layout: "timeline".to_string(),
            size_by: "relevance".to_string(),
            collection_id: String::new(),
            min_shared: 2,
            max_discovered: 120,
            ego_max_prior: 50,
            ego_max_citing: 100,
            citing_sort: "cited".to_string(),
            cross_links_pref: "auto".to_string(),
            discovery_direction: "both".to_string(),
        }
    }
}

pub fn highlight_rgb_f32(color: &str) -> [f32; 3] {
    match color.to_ascii_lowercase().as_str() {
        "green" => [0.48, 0.92, 0.62],
        "blue" => [0.48, 0.78, 1.0],
        "pink" => [1.0, 0.58, 0.76],
        "orange" => [1.0, 0.74, 0.36],
        "purple" => [0.74, 0.58, 1.0],
        _ => [1.0, 0.92, 0.32], // yellow
    }
}

