use crate::metadata::{clean_doi, format_authors_display, sequence_similarity};
use crate::models::{
    ANALYSIS_VERSION, AnnotationCreate, AnnotationItem, AnnotationUpdate, AppSettingsData,
    CollectionItem, DuplicateGroupItem, FigureData, FigureMention, HighlightsHubItem,
    MetadataUpdate, PanelData, PaperAlertUpdate, PaperAnalysis, PaperNoteData, PaperSummary,
    SmartCollectionItem, SmartCollectionRules, default_highlight_labels,
};
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use once_cell::sync::Lazy;
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, params, types::Value as SqlValue};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};
use uuid::Uuid;

const PAPER_EXTRA_COLS: &[(&str, &str)] = &[
    ("authors_json", "TEXT NOT NULL DEFAULT '[]'"),
    ("journal", "TEXT NOT NULL DEFAULT ''"),
    ("year", "INTEGER"),
    ("volume", "TEXT NOT NULL DEFAULT ''"),
    ("issue", "TEXT NOT NULL DEFAULT ''"),
    ("pages", "TEXT NOT NULL DEFAULT ''"),
    ("pmid", "TEXT"),
    ("pmcid", "TEXT"),
    ("arxiv_id", "TEXT"),
    ("abstract", "TEXT NOT NULL DEFAULT ''"),
    ("publisher", "TEXT NOT NULL DEFAULT ''"),
    ("url", "TEXT NOT NULL DEFAULT ''"),
    ("citation_count", "INTEGER"),
    ("metadata_status", "TEXT NOT NULL DEFAULT 'extracted'"),
    ("metadata_source", "TEXT NOT NULL DEFAULT 'pdf'"),
    ("is_read", "INTEGER NOT NULL DEFAULT 0"),
    ("is_starred", "INTEGER NOT NULL DEFAULT 0"),
    ("download_status", "TEXT NOT NULL DEFAULT ''"),
    ("download_error", "TEXT NOT NULL DEFAULT ''"),
    ("downloaded_at", "TEXT NOT NULL DEFAULT ''"),
    ("added_at", "TEXT NOT NULL DEFAULT ''"),
    ("is_retracted", "INTEGER NOT NULL DEFAULT 0"),
    ("retraction_note", "TEXT NOT NULL DEFAULT ''"),
    ("published_doi", "TEXT NOT NULL DEFAULT ''"),
    ("published_journal", "TEXT NOT NULL DEFAULT ''"),
    ("published_year", "INTEGER"),
    ("dismissed_published_doi", "TEXT NOT NULL DEFAULT ''"),
];

static MULTI_WS_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\s+").unwrap());
static HORIZ_WS_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"[ \t]+").unwrap());
static MULTI_NL_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\n{3,}").unwrap());
static DEHYPH_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"-\s*\n\s*").unwrap());
static NON_ALNUM_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"[^a-z0-9]+").unwrap());
static SEARCH_TERM_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"[a-z0-9]+(?:[-'][a-z0-9]+)*").unwrap());
static FTS_TOKEN_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"[a-z0-9]+").unwrap());
static SURNAME_TOK_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"[a-z]{3,}").unwrap());
static ET_AL_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)^(?:et\s+al\.?|…|\.\.\.)$").unwrap());

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SearchHit {
    pub paper_id: String,
    pub score: f64,
    pub match_source: String,
    pub match_snippet: String,
    pub match_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct BulkActionResult {
    pub affected: usize,
    pub deleted_paper_ids: Vec<String>,
}

/// Deterministic short paper ID from filename + file size + first 64KB SHA-256 hash
/// (100% compatible with `backend/db.py::compute_paper_id`).
pub fn compute_paper_id(pdf_path: &Path) -> Result<String> {
    let fname = pdf_path
        .file_name()
        .and_then(|n| n.to_str())
        .with_context(|| format!("Invalid PDF filename: {}", pdf_path.display()))?;
    let meta = fs::metadata(pdf_path)
        .with_context(|| format!("Failed to stat PDF: {}", pdf_path.display()))?;
    let mut file = File::open(pdf_path)
        .with_context(|| format!("Failed to open PDF: {}", pdf_path.display()))?;
    let mut buf = vec![0u8; 65536];
    let n = file.read(&mut buf)?;
    buf.truncate(n);

    let mut hasher = Sha256::new();
    hasher.update(fname.as_bytes());
    hasher.update(meta.len().to_string().as_bytes());
    hasher.update(&buf);
    let digest = hex::encode(hasher.finalize());
    Ok(digest[..12].to_string())
}

/// Compute the full SHA-256 digest of an in-memory byte slice.
pub fn sha256_bytes(bytes: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(digest.as_ref());
    out
}

/// Stream a file's contents through SHA-256, returning `None` if the file does not exist or cannot be read.
pub fn sha256_file_bytes(path: &Path) -> Option<[u8; 32]> {
    if !path.is_file() {
        return None;
    }
    let mut file = File::open(path).ok()?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = file.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(digest.as_ref());
    Some(out)
}

fn now_utc_iso() -> String {
    Utc::now().to_rfc3339()
}

fn mtime_to_iso(path: &Path) -> String {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .map(|st| {
            let dt: DateTime<Utc> = st.into();
            dt.to_rfc3339()
        })
        .unwrap_or_else(|_| now_utc_iso())
}

fn mtime_secs(path: &Path) -> f64 {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|st| st.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn mask_api_key(key: &str) -> String {
    let k = key.trim();
    if k.is_empty() {
        return String::new();
    }
    let chars: Vec<char> = k.chars().collect();
    if chars.len() > 10 {
        let head: String = chars[..7].iter().collect();
        let tail: String = chars[chars.len() - 4..].iter().collect();
        format!("{head}…{tail}")
    } else {
        "••••".to_string()
    }
}

fn norm_title_simple(t: &str) -> String {
    let low = t.to_ascii_lowercase();
    NON_ALNUM_RE.replace_all(&low, " ").trim().to_string()
}

fn split_authors_string(raw: &str) -> Vec<String> {
    let mut parts = Vec::new();
    for semi_seg in raw.split(';') {
        let bytes = semi_seg.as_bytes();
        let mut start = 0usize;
        let mut i = 0usize;
        while i < bytes.len() {
            if bytes[i] == b',' {
                let rest = semi_seg[i + 1..].trim_start();
                if rest.chars().next().is_some_and(|c| c.is_ascii_uppercase()) {
                    parts.push(&semi_seg[start..i]);
                    start = i + 1;
                }
            }
            i += 1;
        }
        parts.push(&semi_seg[start..]);
    }
    parts
        .into_iter()
        .map(|p| p.trim_matches([' ', ',', ';', '.']))
        .filter(|p| !p.is_empty() && !ET_AL_RE.is_match(p))
        .map(String::from)
        .collect()
}

fn truncate_chars(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

/// Evaluate whether a `PaperSummary` satisfies a `SmartCollectionRules` filter.
pub fn matches_smart_rules(paper: &PaperSummary, rules: &SmartCollectionRules) -> bool {
    if paper.is_supplement {
        return false;
    }
    if rules.read_status == "unread" && paper.is_read {
        return false;
    }
    if rules.read_status == "read" && !paper.is_read {
        return false;
    }
    if rules.starred_only && !paper.is_starred {
        return false;
    }
    if rules.pdf_status == "has_pdf" && !paper.has_pdf {
        return false;
    }
    if rules.pdf_status == "no_pdf" && paper.has_pdf {
        return false;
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
    let want_tag = rules.tag.trim().to_ascii_lowercase();
    if !want_tag.is_empty()
        && !paper
            .tags
            .iter()
            .any(|t| t.to_ascii_lowercase() == want_tag)
    {
        return false;
    }
    if !rules.collection_id.is_empty()
        && !paper.collection_ids.iter().any(|c| c == &rules.collection_id)
    {
        return false;
    }
    let q = rules.query.trim().to_ascii_lowercase();
    if !q.is_empty() {
        let yr = paper.year.map(|y| y.to_string()).unwrap_or_default();
        let hay = format!(
            "{} {} {} {} {} {}",
            paper.title,
            paper.authors,
            paper.journal,
            paper.abstract_text,
            paper.tags.join(" "),
            yr
        )
        .to_ascii_lowercase();
        if !hay.contains(&q) {
            return false;
        }
    }
    true
}

/// Bidirectionally relink `mentions` <-> `figures` & `panels` (parity with `references.py`).
fn relink_mentions_and_figures(figures: &mut [FigureData], mentions: &mut [FigureMention]) {
    let mut fig_index_by_id: HashMap<String, usize> = HashMap::new();
    for (idx, f) in figures.iter_mut().enumerate() {
        f.mention_ids.clear();
        for p in &mut f.panels {
            p.mention_ids.clear();
        }
        if !fig_index_by_id.contains_key(&f.id) || !f.source_is_supplement {
            fig_index_by_id.insert(f.id.clone(), idx);
        }
    }

    let mut supp_by_num: HashMap<String, usize> = HashMap::new();
    for (idx, f) in figures.iter().enumerate() {
        if f.source_is_supplement {
            let clean_num = f.number.to_ascii_uppercase().trim_start_matches('S').to_string();
            supp_by_num.entry(clean_num).or_insert(idx);
        }
    }

    for m in mentions.iter_mut() {
        let target_idx = fig_index_by_id.get(&m.figure_id).copied().or_else(|| {
            if m.figure_kind == "supplementary" {
                let clean_num = m
                    .figure_number
                    .to_ascii_uppercase()
                    .trim_start_matches('S')
                    .to_string();
                supp_by_num.get(&clean_num).copied()
            } else {
                None
            }
        });

        let Some(idx) = target_idx else {
            m.resolved_paper_id = None;
            m.resolved_figure_id = None;
            continue;
        };

        let target = &mut figures[idx];
        m.resolved_paper_id = Some(target.source_paper_id.clone());
        m.resolved_figure_id = Some(target.id.clone());

        if !target.mention_ids.iter().any(|id| id == &m.id) {
            target.mention_ids.push(m.id.clone());
        }

        if !m.panel_labels.is_empty() {
            for pl in &m.panel_labels {
                for p in &mut target.panels {
                    if p.norm_label == *pl && !p.mention_ids.iter().any(|id| id == &m.id) {
                        p.mention_ids.push(m.id.clone());
                    }
                }
            }
        } else if target.panels.len() == 1 {
            let p = &mut target.panels[0];
            if !p.mention_ids.iter().any(|id| id == &m.id) {
                p.mention_ids.push(m.id.clone());
            }
        }
    }
}

struct PaperRowRaw {
    paper_id: String,
    filename: String,
    filepath: String,
    title: String,
    authors: String,
    authors_json: String,
    journal: String,
    year: Option<i32>,
    volume: String,
    issue: String,
    pages: String,
    doi: Option<String>,
    pmid: Option<String>,
    pmcid: Option<String>,
    arxiv_id: Option<String>,
    abstract_text: String,
    publisher: String,
    url: String,
    citation_count: Option<i32>,
    metadata_status: String,
    metadata_source: String,
    is_read: bool,
    is_starred: bool,
    added_at: String,
    downloaded_at: String,
    updated_at: String,
    page_count: usize,
    is_supplement: bool,
    parent_paper_id: Option<String>,
    analysis_version: Option<String>,
    analysis_json: Option<String>,
    download_status: String,
    download_error: String,
    is_retracted: bool,
    retraction_note: String,
    published_doi: String,
    published_journal: String,
    published_year: Option<i32>,
}

const SELECT_PAPER_COLS: &str = "
    paper_id, filename, filepath, title, authors, authors_json,
    journal, year, volume, issue, pages, doi, pmid, pmcid, arxiv_id,
    abstract, publisher, url, citation_count, metadata_status, metadata_source,
    is_read, is_starred, added_at, downloaded_at, updated_at,
    page_count, is_supplement, parent_paper_id, analysis_version, analysis_json,
    download_status, download_error, is_retracted, retraction_note,
    published_doi, published_journal, published_year
";

fn read_paper_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<PaperRowRaw> {
    Ok(PaperRowRaw {
        paper_id: row.get(0)?,
        filename: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
        filepath: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
        title: row.get::<_, Option<String>>(3)?.unwrap_or_default(),
        authors: row.get::<_, Option<String>>(4)?.unwrap_or_default(),
        authors_json: row
            .get::<_, Option<String>>(5)?
            .unwrap_or_else(|| "[]".to_string()),
        journal: row.get::<_, Option<String>>(6)?.unwrap_or_default(),
        year: row.get(7)?,
        volume: row.get::<_, Option<String>>(8)?.unwrap_or_default(),
        issue: row.get::<_, Option<String>>(9)?.unwrap_or_default(),
        pages: row.get::<_, Option<String>>(10)?.unwrap_or_default(),
        doi: row.get(11)?,
        pmid: row.get(12)?,
        pmcid: row.get(13)?,
        arxiv_id: row.get(14)?,
        abstract_text: row.get::<_, Option<String>>(15)?.unwrap_or_default(),
        publisher: row.get::<_, Option<String>>(16)?.unwrap_or_default(),
        url: row.get::<_, Option<String>>(17)?.unwrap_or_default(),
        citation_count: row.get(18)?,
        metadata_status: row
            .get::<_, Option<String>>(19)?
            .unwrap_or_else(|| "extracted".to_string()),
        metadata_source: row
            .get::<_, Option<String>>(20)?
            .unwrap_or_else(|| "pdf".to_string()),
        is_read: row.get::<_, i64>(21).unwrap_or(0) != 0,
        is_starred: row.get::<_, i64>(22).unwrap_or(0) != 0,
        added_at: row.get::<_, Option<String>>(23)?.unwrap_or_default(),
        downloaded_at: row.get::<_, Option<String>>(24)?.unwrap_or_default(),
        updated_at: row.get::<_, Option<String>>(25)?.unwrap_or_default(),
        page_count: row.get::<_, i64>(26).unwrap_or(0).max(0) as usize,
        is_supplement: row.get::<_, i64>(27).unwrap_or(0) != 0,
        parent_paper_id: row.get(28)?,
        analysis_version: row.get(29)?,
        analysis_json: row.get(30)?,
        download_status: row.get::<_, Option<String>>(31)?.unwrap_or_default(),
        download_error: row.get::<_, Option<String>>(32)?.unwrap_or_default(),
        is_retracted: row.get::<_, i64>(33).unwrap_or(0) != 0,
        retraction_note: row.get::<_, Option<String>>(34)?.unwrap_or_default(),
        published_doi: row.get::<_, Option<String>>(35)?.unwrap_or_default(),
        published_journal: row.get::<_, Option<String>>(36)?.unwrap_or_default(),
        published_year: row.get(37)?,
    })
}

fn read_annotation_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<AnnotationItem> {
    let rects_json: String = row
        .get::<_, Option<String>>(5)?
        .unwrap_or_else(|| "[]".to_string());
    let rects: Vec<[f32; 4]> = serde_json::from_str(&rects_json).unwrap_or_default();
    Ok(AnnotationItem {
        id: row.get(0)?,
        paper_id: row.get(1)?,
        ann_type: row.get(2)?,
        page: row.get::<_, i64>(3).unwrap_or(1).max(1) as usize,
        color: row
            .get::<_, Option<String>>(4)?
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "yellow".to_string()),
        rects,
        selected_text: row.get::<_, Option<String>>(6)?.unwrap_or_default(),
        comment: row.get::<_, Option<String>>(7)?.unwrap_or_default(),
        figure_id: row.get(8)?,
        panel_label: row.get(9)?,
        created_at: row.get::<_, Option<String>>(10)?.unwrap_or_default(),
        updated_at: row.get::<_, Option<String>>(11)?.unwrap_or_default(),
    })
}

/// Thread-safe handle to LitReader's SQLite database (WAL mode + 5s busy timeout).
#[derive(Debug, Clone)]
pub struct Database {
    db_path: PathBuf,
}

impl Database {
    /// Open (or create) the LitReader SQLite database and apply all idempotent schema migrations.
    pub fn open(db_path: impl AsRef<Path>) -> Result<Self> {
        let path = db_path.as_ref().to_path_buf();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let db = Self { db_path: path };
        db.init_schema()?;
        Ok(db)
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    /// Open a configured `rusqlite::Connection` (WAL + 5000ms busy timeout) for direct access
    /// such as `openalex_works_cache`.
    pub fn open_connection(&self) -> rusqlite::Result<Connection> {
        let conn = Connection::open(&self.db_path)?;
        conn.busy_timeout(Duration::from_millis(5000))?;
        let _ = conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;");
        Ok(conn)
    }

    /// Compute the deterministic 12-hex-char paper ID for a PDF file.
    pub fn compute_paper_id(pdf_path: &Path) -> Result<String> {
        compute_paper_id(pdf_path)
    }

    /// Evaluate smart collection rules against a paper summary.
    pub fn matches_smart_rules(paper: &PaperSummary, rules: &SmartCollectionRules) -> bool {
        matches_smart_rules(paper, rules)
    }

    fn init_schema(&self) -> Result<()> {
        let conn = self.open_connection()?;
        conn.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS papers (
                paper_id TEXT PRIMARY KEY,
                filename TEXT NOT NULL,
                filepath TEXT NOT NULL,
                title TEXT NOT NULL DEFAULT '',
                authors TEXT NOT NULL DEFAULT '',
                doi TEXT,
                page_count INTEGER NOT NULL DEFAULT 0,
                is_supplement INTEGER NOT NULL DEFAULT 0,
                parent_paper_id TEXT,
                analysis_version TEXT,
                analysis_json TEXT,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS manual_panel_overrides (
                paper_id TEXT NOT NULL,
                figure_id TEXT NOT NULL,
                panels_json TEXT NOT NULL,
                figure_bbox_json TEXT,
                updated_at TEXT NOT NULL,
                PRIMARY KEY (paper_id, figure_id)
            );

            CREATE TABLE IF NOT EXISTS collections (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                color TEXT NOT NULL DEFAULT '#4f46e5',
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS paper_collections (
                paper_id TEXT NOT NULL,
                collection_id TEXT NOT NULL,
                PRIMARY KEY (paper_id, collection_id)
            );

            CREATE TABLE IF NOT EXISTS paper_tags (
                paper_id TEXT NOT NULL,
                tag TEXT NOT NULL,
                PRIMARY KEY (paper_id, tag)
            );

            CREATE TABLE IF NOT EXISTS annotations (
                id TEXT PRIMARY KEY,
                paper_id TEXT NOT NULL,
                type TEXT NOT NULL,
                page INTEGER NOT NULL,
                color TEXT NOT NULL DEFAULT 'yellow',
                rects_json TEXT NOT NULL DEFAULT '[]',
                selected_text TEXT NOT NULL DEFAULT '',
                comment TEXT NOT NULL DEFAULT '',
                figure_id TEXT,
                panel_label TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_annotations_paper ON annotations(paper_id);

            CREATE TABLE IF NOT EXISTS paper_notes (
                paper_id TEXT PRIMARY KEY,
                content TEXT NOT NULL DEFAULT '',
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS paper_fulltext (
                paper_id TEXT PRIMARY KEY,
                filepath TEXT NOT NULL DEFAULT '',
                mtime REAL NOT NULL DEFAULT 0,
                body_text TEXT NOT NULL DEFAULT '',
                pages_json TEXT NOT NULL DEFAULT '[]',
                indexed_at TEXT NOT NULL
            );

            CREATE VIRTUAL TABLE IF NOT EXISTS paper_fulltext_fts USING fts5(
                paper_id UNINDEXED,
                body_text,
                tokenize='unicode61 remove_diacritics 2'
            );

            CREATE TABLE IF NOT EXISTS app_settings (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS openalex_works_cache (
                openalex_id TEXT PRIMARY KEY,
                doi TEXT,
                title TEXT NOT NULL DEFAULT '',
                authors TEXT NOT NULL DEFAULT '',
                journal TEXT NOT NULL DEFAULT '',
                year INTEGER,
                cited_by_count INTEGER NOT NULL DEFAULT 0,
                is_retracted INTEGER NOT NULL DEFAULT 0,
                abstract TEXT NOT NULL DEFAULT '',
                referenced_works_json TEXT NOT NULL DEFAULT '[]',
                citing_works_json TEXT NOT NULL DEFAULT '[]',
                updated_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_oa_cache_doi ON openalex_works_cache(doi);

            CREATE TABLE IF NOT EXISTS smart_collections (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                color TEXT NOT NULL DEFAULT '#0ea5e9',
                rules_json TEXT NOT NULL DEFAULT '{}',
                created_at TEXT NOT NULL
            );
            ",
        )?;

        // Sync existing paper_fulltext rows into FTS5 index (one-time migration)
        let ft_cnt: i64 =
            conn.query_row("SELECT COUNT(*) FROM paper_fulltext", [], |r| r.get(0))?;
        let fts_cnt: i64 =
            conn.query_row("SELECT COUNT(*) FROM paper_fulltext_fts", [], |r| r.get(0))?;
        if ft_cnt > 0 && fts_cnt == 0 {
            conn.execute(
                "INSERT INTO paper_fulltext_fts (paper_id, body_text) SELECT paper_id, body_text FROM paper_fulltext",
                [],
            )?;
        }

        // Idempotent migration for all 27 extra columns on `papers`
        let existing_cols = Self::table_columns(&conn, "papers")?;
        for (col_name, col_def) in PAPER_EXTRA_COLS {
            if !existing_cols.contains(*col_name) {
                conn.execute(
                    &format!("ALTER TABLE papers ADD COLUMN {col_name} {col_def}"),
                    [],
                )?;
            }
        }

        // Backfill `added_at` for legacy rows
        conn.execute(
            "UPDATE papers SET added_at = updated_at WHERE added_at = '' OR added_at IS NULL",
            [],
        )?;

        // Idempotent migration for `pages_json` on `paper_fulltext`
        let ft_cols = Self::table_columns(&conn, "paper_fulltext")?;
        if !ft_cols.contains("pages_json") {
            conn.execute(
                "ALTER TABLE paper_fulltext ADD COLUMN pages_json TEXT NOT NULL DEFAULT '[]'",
                [],
            )?;
        }

        // Idempotent migration for `figure_bbox_json` on `manual_panel_overrides`
        let mpo_cols = Self::table_columns(&conn, "manual_panel_overrides")?;
        if !mpo_cols.contains("figure_bbox_json") {
            conn.execute(
                "ALTER TABLE manual_panel_overrides ADD COLUMN figure_bbox_json TEXT",
                [],
            )?;
        }

        Ok(())
    }

    fn table_columns(conn: &Connection, table: &str) -> rusqlite::Result<HashSet<String>> {
        let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
        let mut set = HashSet::new();
        for col in rows {
            set.insert(col?);
        }
        Ok(set)
    }

    fn build_summaries(
        &self,
        conn: &Connection,
        rows: Vec<PaperRowRaw>,
    ) -> Result<Vec<PaperSummary>> {
        let valid_rows: Vec<PaperRowRaw> = rows
            .into_iter()
            .filter(|r| r.filepath.is_empty() || Path::new(&r.filepath).is_file())
            .collect();

        let mut supps_by_parent: HashMap<String, Vec<String>> = HashMap::new();
        for r in &valid_rows {
            if let Some(ref parent_id) = r.parent_paper_id
                && !r.filepath.is_empty()
                && Path::new(&r.filepath).is_file()
            {
                supps_by_parent
                    .entry(parent_id.clone())
                    .or_default()
                    .push(r.paper_id.clone());
            }
        }

        let mut tags_map: HashMap<String, Vec<String>> = HashMap::new();
        {
            let mut stmt =
                conn.prepare("SELECT paper_id, tag FROM paper_tags ORDER BY LOWER(tag)")?;
            let iter = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            for item in iter {
                let (pid, tag) = item?;
                tags_map.entry(pid).or_default().push(tag);
            }
        }

        let mut col_map: HashMap<String, Vec<String>> = HashMap::new();
        {
            let mut stmt = conn.prepare("SELECT paper_id, collection_id FROM paper_collections")?;
            let iter = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            for item in iter {
                let (pid, cid) = item?;
                col_map.entry(pid).or_default().push(cid);
            }
        }

        let mut ann_counts: HashMap<String, usize> = HashMap::new();
        {
            let mut stmt =
                conn.prepare("SELECT paper_id, COUNT(*) FROM annotations GROUP BY paper_id")?;
            let iter = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
            for item in iter {
                let (pid, cnt) = item?;
                ann_counts.insert(pid, cnt.max(0) as usize);
            }
        }

        let mut notes_set: HashSet<String> = HashSet::new();
        {
            let mut stmt =
                conn.prepare("SELECT paper_id FROM paper_notes WHERE TRIM(content) != ''")?;
            let iter = stmt.query_map([], |r| r.get::<_, String>(0))?;
            for item in iter {
                notes_set.insert(item?);
            }
        }

        let mut summaries = Vec::with_capacity(valid_rows.len());
        for r in valid_rows {
            let mut analyzed = r.analysis_json.as_deref().is_some_and(|s| !s.is_empty())
                && r.analysis_version.as_deref() == Some(ANALYSIS_VERSION);
            let (mut fig_count, mut panel_count, mut mention_count, mut acronym_count) =
                (0usize, 0usize, 0usize, 0usize);

            if analyzed
                && let Some(ref aj) = r.analysis_json
            {
                if let Ok(val) = serde_json::from_str::<serde_json::Value>(aj) {
                    if let Some(figs) = val.get("figures").and_then(|v| v.as_array()) {
                        fig_count = figs.len();
                        panel_count = figs
                            .iter()
                            .map(|f| {
                                f.get("panels")
                                    .and_then(|p| p.as_array())
                                    .map(|a| a.len())
                                    .unwrap_or(0)
                            })
                            .sum();
                    }
                    mention_count = val
                        .get("mentions")
                        .and_then(|v| v.as_array())
                        .map(|a| a.len())
                        .unwrap_or(0);
                    acronym_count = val
                        .get("acronyms")
                        .and_then(|v| v.as_array())
                        .map(|a| a.len())
                        .unwrap_or(0);
                } else {
                    analyzed = false;
                }
            }

            let authors_list: Vec<String> =
                serde_json::from_str(&r.authors_json).unwrap_or_default();

            let has_pdf = !r.filepath.is_empty() && Path::new(&r.filepath).is_file();
            let downloaded_at = if has_pdf {
                if !r.downloaded_at.is_empty() {
                    r.downloaded_at.clone()
                } else {
                    mtime_to_iso(Path::new(&r.filepath))
                }
            } else {
                String::new()
            };

            let title = if !r.title.is_empty() {
                r.title
            } else if !r.filename.is_empty() {
                r.filename.clone()
            } else {
                "Untitled Reference".to_string()
            };

            let added_at = if !r.added_at.is_empty() {
                r.added_at
            } else {
                r.updated_at
            };

            let pid = r.paper_id;
            summaries.push(PaperSummary {
                paper_id: pid.clone(),
                filename: r.filename,
                title,
                authors: r.authors,
                authors_list,
                journal: r.journal,
                year: r.year,
                volume: r.volume,
                issue: r.issue,
                pages: r.pages,
                doi: r.doi,
                pmid: r.pmid,
                pmcid: r.pmcid,
                arxiv_id: r.arxiv_id,
                abstract_text: r.abstract_text,
                publisher: r.publisher,
                url: r.url,
                citation_count: r.citation_count,
                metadata_status: if r.metadata_status.is_empty() {
                    "extracted".to_string()
                } else {
                    r.metadata_status
                },
                metadata_source: if r.metadata_source.is_empty() {
                    "pdf".to_string()
                } else {
                    r.metadata_source
                },
                is_read: r.is_read,
                is_starred: r.is_starred,
                added_at,
                downloaded_at,
                has_pdf,
                page_count: r.page_count,
                is_supplement: r.is_supplement,
                parent_paper_id: r.parent_paper_id,
                analyzed,
                figure_count: fig_count,
                panel_count,
                mention_count,
                acronym_count,
                annotation_count: ann_counts.get(&pid).copied().unwrap_or(0),
                has_notes: notes_set.contains(&pid),
                download_status: if has_pdf {
                    String::new()
                } else {
                    r.download_status
                },
                download_error: if has_pdf {
                    String::new()
                } else {
                    r.download_error
                },
                is_retracted: r.is_retracted,
                retraction_note: r.retraction_note,
                published_doi: r.published_doi,
                published_journal: r.published_journal,
                published_year: r.published_year,
                search_score: None,
                search_match_source: String::new(),
                search_match_snippet: String::new(),
                search_match_count: 0,
                tags: tags_map.remove(&pid).unwrap_or_default(),
                collection_ids: col_map.remove(&pid).unwrap_or_default(),
                supplement_ids: supps_by_parent.remove(&pid).unwrap_or_default(),
            });
        }

        Ok(summaries)
    }

    pub fn list_papers(&self) -> Result<Vec<PaperSummary>> {
        let conn = self.open_connection()?;
        let sql = format!(
            "SELECT {SELECT_PAPER_COLS} FROM papers ORDER BY is_supplement ASC, added_at DESC, filename ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows: Vec<PaperRowRaw> = stmt
            .query_map([], read_paper_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        self.build_summaries(&conn, rows)
    }

    /// List papers with optional priority-ranked search filtering and score population.
    pub fn list_papers_with_search(&self, search_query: Option<&str>) -> Result<Vec<PaperSummary>> {
        let summaries = self.list_papers()?;
        let Some(q) = search_query.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(summaries);
        };
        let ranked = self.search_papers_ranked(q)?;
        let mut filtered: Vec<PaperSummary> = summaries
            .into_iter()
            .filter_map(|mut s| {
                let hit = ranked.get(&s.paper_id)?;
                s.search_score = Some(hit.score);
                s.search_match_source = hit.match_source.clone();
                s.search_match_snippet = hit.match_snippet.clone();
                s.search_match_count = hit.match_count;
                Some(s)
            })
            .collect();
        filtered.sort_by(|a, b| {
            b.search_score
                .unwrap_or(0.0)
                .partial_cmp(&a.search_score.unwrap_or(0.0))
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.year.unwrap_or(0).cmp(&a.year.unwrap_or(0)))
                .then_with(|| a.title.to_ascii_lowercase().cmp(&b.title.to_ascii_lowercase()))
        });
        Ok(filtered)
    }

    pub fn get_paper(&self, paper_id: &str) -> Result<Option<PaperSummary>> {
        let conn = self.open_connection()?;
        let sql = format!("SELECT {SELECT_PAPER_COLS} FROM papers WHERE paper_id = ?1");
        let row = conn
            .query_row(&sql, params![paper_id], read_paper_row)
            .optional()?;
        let Some(r) = row else {
            return Ok(None);
        };
        let mut items = self.build_summaries(&conn, vec![r])?;
        if let Some(mut first) = items.pop() {
            let mut stmt = conn.prepare(
                "SELECT paper_id, filepath FROM papers WHERE parent_paper_id = ?1 ORDER BY filename",
            )?;
            let supp_ids: Vec<String> = stmt
                .query_map(params![paper_id], |sr| {
                    Ok((
                        sr.get::<_, String>(0)?,
                        sr.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    ))
                })?
                .filter_map(|res| res.ok())
                .filter(|(_, fp)| fp.is_empty() || Path::new(fp).is_file())
                .map(|(pid, _)| pid)
                .collect();
            first.supplement_ids = supp_ids;
            return Ok(Some(first));
        }
        Ok(None)
    }

    pub fn get_paper_filepath(&self, paper_id: &str) -> Result<Option<PathBuf>> {
        let conn = self.open_connection()?;
        let fp: Option<String> = conn
            .query_row(
                "SELECT filepath FROM papers WHERE paper_id = ?1",
                params![paper_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(fp.filter(|s| !s.trim().is_empty()).map(PathBuf::from))
    }

    pub fn get_paper_by_filepath(&self, filepath: &Path) -> Result<Option<PaperSummary>> {
        let target_str = filepath.to_string_lossy().into_owned();
        let target_resolved = fs::canonicalize(filepath)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| target_str.clone());
        let conn = self.open_connection()?;
        let found_id: Option<String> = conn
            .query_row(
                "SELECT paper_id FROM papers WHERE filepath = ?1 OR filepath = ?2 LIMIT 1",
                params![&target_str, &target_resolved],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(pid) = found_id {
            return self.get_paper(&pid);
        }
        // Case-insensitive check for Windows paths
        let t1_low = target_str.to_ascii_lowercase();
        let t2_low = target_resolved.to_ascii_lowercase();
        let mut stmt = conn.prepare("SELECT paper_id, filepath FROM papers WHERE filepath != ''")?;
        let iter = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        for item in iter {
            let (pid, fp) = item?;
            let fpl = fp.to_ascii_lowercase();
            if fpl == t1_low || fpl == t2_low {
                return self.get_paper(&pid);
            }
        }
        Ok(None)
    }

    pub fn list_supplements(&self, parent_paper_id: &str) -> Result<Vec<PaperSummary>> {
        let conn = self.open_connection()?;
        let sql = format!(
            "SELECT {SELECT_PAPER_COLS} FROM papers WHERE parent_paper_id = ?1 ORDER BY filename"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows: Vec<PaperRowRaw> = stmt
            .query_map(params![parent_paper_id], read_paper_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        self.build_summaries(&conn, rows)
    }

    /// Deduplicate references by DOI (case-insensitive) or normalized title.
    pub fn find_existing_paper(
        &self,
        doi: Option<&str>,
        title: &str,
    ) -> Result<Option<PaperSummary>> {
        let cleaned_doi = doi
            .and_then(|d| clean_doi(d).or_else(|| {
                let t = d.trim();
                (!t.is_empty()).then(|| t.to_string())
            }))
            .map(|d| d.to_ascii_lowercase())
            .unwrap_or_default();
        let norm_t = norm_title_simple(title);

        let conn = self.open_connection()?;
        if !cleaned_doi.is_empty() {
            let pid: Option<String> = conn
                .query_row(
                    "SELECT paper_id FROM papers WHERE LOWER(COALESCE(doi, '')) = ?1 LIMIT 1",
                    params![cleaned_doi],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(pid) = pid {
                return self.get_paper(&pid);
            }
        }

        if norm_t.len() >= 10 {
            let mut stmt =
                conn.prepare("SELECT paper_id, title FROM papers WHERE is_supplement = 0")?;
            let iter = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                ))
            })?;
            for item in iter {
                let (pid, rt) = item?;
                let r_norm = norm_title_simple(&rt);
                if !r_norm.is_empty() && r_norm == norm_t {
                    return self.get_paper(&pid);
                }
            }
        }
        Ok(None)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn upsert_paper_record(
        &self,
        paper_id: &str,
        filename: &str,
        filepath: &Path,
        page_count: usize,
        is_supplement: bool,
        parent_paper_id: Option<&str>,
        meta: Option<&MetadataUpdate>,
    ) -> Result<PaperSummary> {
        let now = now_utc_iso();
        let fp_str = filepath.to_string_lossy().into_owned();
        let em = meta.cloned().unwrap_or_default();
        let title = em.title.clone().unwrap_or_default();
        let authors_list = em.authors_list.clone().unwrap_or_default();
        let authors = em
            .authors
            .clone()
            .filter(|a| !a.is_empty())
            .unwrap_or_else(|| format_authors_display(&authors_list));
        let doi = em.doi.clone();

        {
            let conn = self.open_connection()?;
            let existing: Option<String> = conn
                .query_row(
                    "SELECT metadata_status FROM papers WHERE paper_id = ?1",
                    params![paper_id],
                    |r| r.get(0),
                )
                .optional()?;

            if let Some(status) = existing {
                let protected = matches!(status.as_str(), "verified" | "manual");
                if protected {
                    conn.execute(
                        "
                        UPDATE papers
                        SET filename = ?1, filepath = ?2,
                            page_count = CASE WHEN ?3 > 0 THEN ?3 ELSE page_count END,
                            updated_at = ?4
                        WHERE paper_id = ?5
                        ",
                        params![filename, fp_str, page_count as i64, now, paper_id],
                    )?;
                } else {
                    let authors_json = if !authors_list.is_empty() {
                        serde_json::to_string(&authors_list)?
                    } else {
                        String::new()
                    };
                    let journal = em.journal.unwrap_or_default();
                    let url = em.url.unwrap_or_default();
                    conn.execute(
                        "
                        UPDATE papers
                        SET filename = ?1, filepath = ?2,
                            title = CASE WHEN ?3 != '' THEN ?3 ELSE title END,
                            authors = CASE WHEN ?4 != '' THEN ?4 ELSE authors END,
                            authors_json = CASE WHEN ?5 != '' AND (authors_json = '[]' OR authors_json = '') THEN ?5 ELSE authors_json END,
                            doi = COALESCE(doi, ?6),
                            journal = CASE WHEN journal = '' AND ?7 != '' THEN ?7 ELSE journal END,
                            year = COALESCE(year, ?8),
                            pmid = COALESCE(pmid, ?9),
                            pmcid = COALESCE(pmcid, ?10),
                            arxiv_id = COALESCE(arxiv_id, ?11),
                            url = CASE WHEN url = '' AND ?12 != '' THEN ?12 ELSE url END,
                            page_count = CASE WHEN ?13 > 0 THEN ?13 ELSE page_count END,
                            updated_at = ?14
                        WHERE paper_id = ?15
                        ",
                        params![
                            filename,
                            fp_str,
                            title,
                            authors,
                            authors_json,
                            doi,
                            journal,
                            em.year,
                            em.pmid,
                            em.pmcid,
                            em.arxiv_id,
                            url,
                            page_count as i64,
                            now,
                            paper_id,
                        ],
                    )?;
                }
            } else {
                let dl_ts = if filepath.is_file() {
                    mtime_to_iso(filepath)
                } else {
                    now.clone()
                };
                let eff_title = if !title.is_empty() {
                    title
                } else {
                    filename.to_string()
                };
                let authors_json = serde_json::to_string(&authors_list)?;
                conn.execute(
                    "
                    INSERT INTO papers (
                        paper_id, filename, filepath, title, authors, authors_json,
                        journal, year, volume, issue, pages, doi, pmid, pmcid, arxiv_id,
                        abstract, publisher, url, citation_count, metadata_status, metadata_source,
                        page_count, is_supplement, parent_paper_id, downloaded_at, added_at, updated_at
                    ) VALUES (
                        ?1, ?2, ?3, ?4, ?5, ?6,
                        ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15,
                        ?16, ?17, ?18, ?19, ?20, ?21,
                        ?22, ?23, ?24, ?25, ?26, ?27
                    )
                    ",
                    params![
                        paper_id,
                        filename,
                        fp_str,
                        eff_title,
                        authors,
                        authors_json,
                        em.journal.unwrap_or_default(),
                        em.year,
                        em.volume.unwrap_or_default(),
                        em.issue.unwrap_or_default(),
                        em.pages.unwrap_or_default(),
                        doi,
                        em.pmid,
                        em.pmcid,
                        em.arxiv_id,
                        em.abstract_text.unwrap_or_default(),
                        em.publisher.unwrap_or_default(),
                        em.url.unwrap_or_default(),
                        em.citation_count,
                        em.metadata_status.unwrap_or_else(|| "extracted".to_string()),
                        em.metadata_source.unwrap_or_else(|| "pdf".to_string()),
                        page_count as i64,
                        if is_supplement { 1i64 } else { 0i64 },
                        parent_paper_id,
                        dl_ts,
                        now,
                        now,
                    ],
                )?;
            }
        }

        // Return summary (if filepath was synthetic/nonexistent in tests, still fetch directly)
        if let Some(s) = self.get_paper(paper_id)? {
            return Ok(s);
        }
        Ok(PaperSummary {
            paper_id: paper_id.to_string(),
            filename: filename.to_string(),
            title: meta
                .and_then(|m| m.title.clone())
                .unwrap_or_else(|| filename.to_string()),
            ..Default::default()
        })
    }

    /// Insert a metadata-only library reference (no PDF attached yet).
    pub fn create_reference_record(&self, meta: &MetadataUpdate) -> Result<PaperSummary> {
        let hex8 = &Uuid::new_v4().simple().to_string()[..8];
        let pid = format!("ref_{hex8}");
        let now = now_utc_iso();
        let authors_list = meta.authors_list.clone().unwrap_or_default();
        let authors = meta
            .authors
            .clone()
            .filter(|a| !a.is_empty())
            .unwrap_or_else(|| format_authors_display(&authors_list));
        let title_raw = meta
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Untitled Reference");
        let title = truncate_chars(title_raw, 300);

        {
            let conn = self.open_connection()?;
            conn.execute(
                "
                INSERT INTO papers (
                    paper_id, filename, filepath, title, authors, authors_json,
                    journal, year, volume, issue, pages, doi, pmid, pmcid, arxiv_id,
                    abstract, publisher, url, citation_count, metadata_status, metadata_source,
                    page_count, is_supplement, parent_paper_id, added_at, updated_at
                ) VALUES (
                    ?1, '', '', ?2, ?3, ?4,
                    ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13,
                    ?14, ?15, ?16, ?17, ?18, ?19,
                    0, 0, NULL, ?20, ?21
                )
                ",
                params![
                    pid,
                    title,
                    authors,
                    serde_json::to_string(&authors_list)?,
                    meta.journal.as_deref().unwrap_or(""),
                    meta.year,
                    meta.volume.as_deref().unwrap_or(""),
                    meta.issue.as_deref().unwrap_or(""),
                    meta.pages.as_deref().unwrap_or(""),
                    meta.doi,
                    meta.pmid,
                    meta.pmcid,
                    meta.arxiv_id,
                    meta.abstract_text.as_deref().unwrap_or(""),
                    meta.publisher.as_deref().unwrap_or(""),
                    meta.url.as_deref().unwrap_or(""),
                    meta.citation_count,
                    meta.metadata_status.as_deref().unwrap_or("needs_review"),
                    meta.metadata_source.as_deref().unwrap_or("citation"),
                    now,
                    now,
                ],
            )?;
        }

        self.get_paper(&pid)?
            .with_context(|| format!("Failed to fetch newly created reference {pid}"))
    }

    pub fn set_download_status(
        &self,
        paper_id: &str,
        status: &str,
        error: &str,
    ) -> Result<Option<PaperSummary>> {
        let now = now_utc_iso();
        let err_trunc = truncate_chars(error, 600);
        {
            let conn = self.open_connection()?;
            conn.execute(
                "UPDATE papers SET download_status = ?1, download_error = ?2, updated_at = ?3 WHERE paper_id = ?4",
                params![status, err_trunc, now, paper_id],
            )?;
        }
        self.get_paper(paper_id)
    }

    pub fn attach_pdf_to_paper(
        &self,
        paper_id: &str,
        pdf_path: &Path,
        page_count: usize,
    ) -> Result<Option<PaperSummary>> {
        let now = now_utc_iso();
        let fname = pdf_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("paper.pdf");
        let fp_str = pdf_path.to_string_lossy().into_owned();
        {
            let conn = self.open_connection()?;
            conn.execute(
                "
                UPDATE papers
                SET filename = ?1, filepath = ?2, page_count = ?3,
                    download_status = 'downloaded', download_error = '',
                    downloaded_at = ?4,
                    analysis_version = NULL, analysis_json = NULL, updated_at = ?5
                WHERE paper_id = ?6
                ",
                params![fname, fp_str, page_count as i64, now, now, paper_id],
            )?;
        }
        self.get_paper(paper_id)
    }

    pub fn update_paper_metadata(
        &self,
        paper_id: &str,
        update: &MetadataUpdate,
    ) -> Result<Option<PaperSummary>> {
        let now = now_utc_iso();
        let mut clauses: Vec<String> = Vec::new();
        let mut vals: Vec<SqlValue> = Vec::new();

        macro_rules! push_text {
            ($col:expr, $val:expr) => {
                clauses.push(format!("{} = ?", $col));
                vals.push(SqlValue::Text($val.to_string()));
            };
        }

        let mut eff_authors = update.authors.clone();
        if let Some(ref alist) = update.authors_list {
            let cleaned: Vec<String> = alist
                .iter()
                .map(|a| a.trim())
                .filter(|a| !a.is_empty())
                .map(String::from)
                .collect();
            push_text!("authors_json", &serde_json::to_string(&cleaned)?);
            if eff_authors.as_deref().is_none_or(|a| a.trim().is_empty()) {
                eff_authors = Some(format_authors_display(&cleaned));
            }
        } else if let Some(ref raw_auth) = update.authors {
            let parts = split_authors_string(raw_auth);
            push_text!("authors_json", &serde_json::to_string(&parts)?);
        }

        if let Some(ref v) = update.title {
            push_text!("title", v);
        }
        if let Some(ref v) = eff_authors {
            push_text!("authors", v);
        }
        if let Some(ref v) = update.journal {
            push_text!("journal", v);
        }
        if let Some(y) = update.year {
            clauses.push("year = ?".to_string());
            vals.push(SqlValue::Integer(y as i64));
        }
        if let Some(ref v) = update.volume {
            push_text!("volume", v);
        }
        if let Some(ref v) = update.issue {
            push_text!("issue", v);
        }
        if let Some(ref v) = update.pages {
            push_text!("pages", v);
        }
        if let Some(ref v) = update.doi {
            push_text!("doi", v);
            clauses.push("download_status = ''".to_string());
            clauses.push("download_error = ''".to_string());
        }
        if let Some(ref v) = update.pmid {
            push_text!("pmid", v);
        }
        if let Some(ref v) = update.pmcid {
            push_text!("pmcid", v);
        }
        if let Some(ref v) = update.arxiv_id {
            push_text!("arxiv_id", v);
        }
        if let Some(ref v) = update.abstract_text {
            push_text!("abstract", v);
        }
        if let Some(ref v) = update.publisher {
            push_text!("publisher", v);
        }
        if let Some(ref v) = update.url {
            push_text!("url", v);
        }
        if let Some(c) = update.citation_count {
            clauses.push("citation_count = ?".to_string());
            vals.push(SqlValue::Integer(c as i64));
        }
        if let Some(ref v) = update.metadata_status {
            push_text!("metadata_status", v);
        }
        if let Some(ref v) = update.metadata_source {
            push_text!("metadata_source", v);
        }

        if clauses.is_empty() {
            return self.get_paper(paper_id);
        }

        clauses.push("updated_at = ?".to_string());
        vals.push(SqlValue::Text(now));
        vals.push(SqlValue::Text(paper_id.to_string()));

        let sql = format!("UPDATE papers SET {} WHERE paper_id = ?", clauses.join(", "));
        {
            let conn = self.open_connection()?;
            conn.execute(&sql, rusqlite::params_from_iter(vals))?;
        }
        self.get_paper(paper_id)
    }

    pub fn update_paper_status(
        &self,
        paper_id: &str,
        is_read: Option<bool>,
        is_starred: Option<bool>,
    ) -> Result<Option<PaperSummary>> {
        let mut clauses: Vec<&str> = Vec::new();
        let mut vals: Vec<SqlValue> = Vec::new();
        if let Some(r) = is_read {
            clauses.push("is_read = ?");
            vals.push(SqlValue::Integer(if r { 1 } else { 0 }));
        }
        if let Some(s) = is_starred {
            clauses.push("is_starred = ?");
            vals.push(SqlValue::Integer(if s { 1 } else { 0 }));
        }
        if !clauses.is_empty() {
            vals.push(SqlValue::Text(paper_id.to_string()));
            let sql = format!("UPDATE papers SET {} WHERE paper_id = ?", clauses.join(", "));
            let conn = self.open_connection()?;
            conn.execute(&sql, rusqlite::params_from_iter(vals))?;
        }
        self.get_paper(paper_id)
    }

    pub fn update_paper_filepath(
        &self,
        paper_id: &str,
        new_path: &Path,
    ) -> Result<Option<PaperSummary>> {
        let now = now_utc_iso();
        let fname = new_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("paper.pdf");
        let fp_str = new_path.to_string_lossy().into_owned();
        {
            let conn = self.open_connection()?;
            conn.execute(
                "UPDATE papers SET filename = ?1, filepath = ?2, updated_at = ?3 WHERE paper_id = ?4",
                params![fname, fp_str, now, paper_id],
            )?;
            conn.execute(
                "UPDATE paper_fulltext SET filepath = ?1 WHERE paper_id = ?2",
                params![fp_str, paper_id],
            )?;
        }
        self.get_paper(paper_id)
    }

    fn safe_unlink_pdf(&self, filepath_str: &str, exclude_ids: &HashSet<String>) {
        if filepath_str.is_empty() {
            return;
        }
        let target = Path::new(filepath_str);
        if !target.is_file() {
            return;
        }
        let target_canon = fs::canonicalize(target).unwrap_or_else(|_| target.to_path_buf());
        let target_low = target_canon.to_string_lossy().to_ascii_lowercase();

        if let Ok(conn) = self.open_connection()
            && let Ok(mut stmt) =
                conn.prepare("SELECT paper_id, filepath FROM papers WHERE filepath != ''")
            && let Ok(iter) =
                stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        {
            for item in iter.flatten() {
                let (pid, fp) = item;
                if exclude_ids.contains(&pid) {
                    continue;
                }
                let fp_canon = fs::canonicalize(&fp).unwrap_or_else(|_| PathBuf::from(&fp));
                if fp_canon.to_string_lossy().to_ascii_lowercase() == target_low {
                    return; // Still referenced by another record
                }
            }
        }
        let _ = fs::remove_file(target);
    }

    pub fn remove_paper_pdf(
        &self,
        paper_id: &str,
        pdfs_dir: Option<&Path>,
    ) -> Result<Option<PaperSummary>> {
        let old_path = self.get_paper_filepath(paper_id)?;
        let now = now_utc_iso();
        {
            let conn = self.open_connection()?;
            let exists: Option<String> = conn
                .query_row(
                    "SELECT paper_id FROM papers WHERE paper_id = ?1",
                    params![paper_id],
                    |r| r.get(0),
                )
                .optional()?;
            if exists.is_none() {
                return Ok(None);
            }
            conn.execute(
                "
                UPDATE papers
                SET filename = '', filepath = '', page_count = 0,
                    downloaded_at = '', download_status = '', download_error = '',
                    analysis_version = NULL, analysis_json = NULL, updated_at = ?1
                WHERE paper_id = ?2
                ",
                params![now, paper_id],
            )?;
            conn.execute(
                "DELETE FROM manual_panel_overrides WHERE paper_id = ?1",
                params![paper_id],
            )?;
            conn.execute(
                "DELETE FROM paper_fulltext WHERE paper_id = ?1",
                params![paper_id],
            )?;
            conn.execute(
                "DELETE FROM paper_fulltext_fts WHERE paper_id = ?1",
                params![paper_id],
            )?;
        }

        if let Some(p) = old_path {
            let allow = match pdfs_dir {
                Some(dir) => match (fs::canonicalize(&p), fs::canonicalize(dir)) {
                    (Ok(cp), Ok(cd)) => cp.starts_with(cd),
                    _ => false,
                },
                None => true,
            };
            if allow {
                let mut ex = HashSet::new();
                ex.insert(paper_id.to_string());
                self.safe_unlink_pdf(&p.to_string_lossy(), &ex);
            }
        }
        self.get_paper(paper_id)
    }

    pub fn delete_paper(&self, paper_id: &str, delete_files: bool) -> Result<Vec<String>> {
        let (ids_to_delete, paths_to_unlink) = {
            let conn = self.open_connection()?;
            let row: Option<(String, i64)> = conn
                .query_row(
                    "SELECT filepath, is_supplement FROM papers WHERE paper_id = ?1",
                    params![paper_id],
                    |r| Ok((r.get::<_, Option<String>>(0)?.unwrap_or_default(), r.get(1)?)),
                )
                .optional()?;
            let Some((fp, is_supp)) = row else {
                return Ok(Vec::new());
            };

            let mut ids = vec![paper_id.to_string()];
            let mut paths = Vec::new();
            if !fp.is_empty() {
                paths.push(fp);
            }
            if is_supp == 0 {
                let mut stmt =
                    conn.prepare("SELECT paper_id, filepath FROM papers WHERE parent_paper_id = ?1")?;
                let supps = stmt.query_map(params![paper_id], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    ))
                })?;
                for s in supps {
                    let (spid, sfp) = s?;
                    ids.push(spid);
                    if !sfp.is_empty() {
                        paths.push(sfp);
                    }
                }
            }

            for pid in &ids {
                conn.execute("DELETE FROM paper_tags WHERE paper_id = ?1", params![pid])?;
                conn.execute("DELETE FROM paper_collections WHERE paper_id = ?1", params![pid])?;
                conn.execute("DELETE FROM annotations WHERE paper_id = ?1", params![pid])?;
                conn.execute("DELETE FROM paper_notes WHERE paper_id = ?1", params![pid])?;
                conn.execute(
                    "DELETE FROM manual_panel_overrides WHERE paper_id = ?1",
                    params![pid],
                )?;
                conn.execute("DELETE FROM paper_fulltext WHERE paper_id = ?1", params![pid])?;
                conn.execute(
                    "DELETE FROM paper_fulltext_fts WHERE paper_id = ?1",
                    params![pid],
                )?;
                conn.execute("DELETE FROM papers WHERE paper_id = ?1", params![pid])?;
            }
            (ids, paths)
        };

        if delete_files {
            let id_set: HashSet<String> = ids_to_delete.iter().cloned().collect();
            for pstr in &paths_to_unlink {
                self.safe_unlink_pdf(pstr, &id_set);
            }
        }

        Ok(ids_to_delete)
    }

    pub fn link_supplement(&self, supplement_paper_id: &str, parent_paper_id: &str) -> Result<()> {
        let now = now_utc_iso();
        let conn = self.open_connection()?;
        conn.execute(
            "UPDATE papers SET is_supplement = 1, parent_paper_id = ?1, updated_at = ?2 WHERE paper_id = ?3",
            params![parent_paper_id, now, supplement_paper_id],
        )?;
        Ok(())
    }

    pub fn unlink_supplement(&self, supplement_paper_id: &str) -> Result<()> {
        let now = now_utc_iso();
        let conn = self.open_connection()?;
        conn.execute(
            "UPDATE papers SET is_supplement = 0, parent_paper_id = NULL, updated_at = ?1 WHERE paper_id = ?2",
            params![now, supplement_paper_id],
        )?;
        Ok(())
    }

    fn resolve_paper_pdf_path(
        &self,
        paper_id: &str,
        filename: &str,
        pdfs_dir: &Path,
    ) -> Result<Option<PathBuf>> {
        if let Some(fp) = self.get_paper_filepath(paper_id)?
            && fp.is_file()
        {
            return Ok(Some(fp));
        }
        if !filename.trim().is_empty() {
            let fallback = pdfs_dir.join(filename);
            if fallback.is_file() {
                return Ok(Some(fallback));
            }
        }
        Ok(None)
    }

    /// Check whether `pdf_bytes` matches the exact SHA-256 content of either `parent_paper_id`'s
    /// own main PDF or any of its already-linked supplements on disk.
    pub fn find_duplicate_supplement_by_hash(
        &self,
        parent_paper_id: &str,
        pdf_bytes: &[u8],
        pdfs_dir: &Path,
    ) -> Result<Option<String>> {
        let target_hash = sha256_bytes(pdf_bytes);
        let Some(parent) = self.get_paper(parent_paper_id)? else {
            return Ok(None);
        };

        if let Some(main_path) =
            self.resolve_paper_pdf_path(&parent.paper_id, &parent.filename, pdfs_dir)?
            && sha256_file_bytes(&main_path) == Some(target_hash)
        {
            return Ok(Some(parent_paper_id.to_string()));
        }

        for sid in &parent.supplement_ids {
            if let Some(supp) = self.get_paper(sid)?
                && let Some(supp_path) =
                    self.resolve_paper_pdf_path(&supp.paper_id, &supp.filename, pdfs_dir)?
                && sha256_file_bytes(&supp_path) == Some(target_hash)
            {
                return Ok(Some(sid.clone()));
            }
        }

        Ok(None)
    }

    pub fn set_paper_tags(&self, paper_id: &str, tags: &[String]) -> Result<Option<PaperSummary>> {
        let mut cleaned = Vec::new();
        let mut seen = HashSet::new();
        for t in tags {
            let s = t.trim();
            if !s.is_empty() && seen.insert(s.to_ascii_lowercase()) {
                cleaned.push(s.to_string());
            }
        }
        {
            let conn = self.open_connection()?;
            conn.execute("DELETE FROM paper_tags WHERE paper_id = ?1", params![paper_id])?;
            for tag in &cleaned {
                conn.execute(
                    "INSERT OR IGNORE INTO paper_tags (paper_id, tag) VALUES (?1, ?2)",
                    params![paper_id, tag],
                )?;
            }
        }
        self.get_paper(paper_id)
    }

    pub fn set_paper_collections(
        &self,
        paper_id: &str,
        collection_ids: &[String],
    ) -> Result<Option<PaperSummary>> {
        {
            let conn = self.open_connection()?;
            conn.execute(
                "DELETE FROM paper_collections WHERE paper_id = ?1",
                params![paper_id],
            )?;
            for cid in collection_ids {
                if !cid.trim().is_empty() {
                    conn.execute(
                        "INSERT OR IGNORE INTO paper_collections (paper_id, collection_id) VALUES (?1, ?2)",
                        params![paper_id, cid],
                    )?;
                }
            }
        }
        self.get_paper(paper_id)
    }

    // ---------- Collections ----------

    pub fn list_collections(&self) -> Result<Vec<CollectionItem>> {
        let conn = self.open_connection()?;
        let mut stmt = conn.prepare(
            "
            SELECT c.id, c.name, c.color, c.created_at, COUNT(pc.paper_id) AS cnt
            FROM collections c
            LEFT JOIN paper_collections pc ON pc.collection_id = c.id
            GROUP BY c.id
            ORDER BY LOWER(c.name) ASC
            ",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(CollectionItem {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    color: r.get(2)?,
                    created_at: r.get(3)?,
                    paper_count: r.get::<_, i64>(4).unwrap_or(0).max(0) as usize,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn create_collection(&self, name: &str, color: &str) -> Result<CollectionItem> {
        let cid = Uuid::new_v4().simple().to_string()[..10].to_string();
        let now = now_utc_iso();
        let trimmed = name.trim();
        let clean_name = if trimmed.is_empty() {
            "Untitled Collection".to_string()
        } else {
            truncate_chars(trimmed, 80)
        };
        let clean_color = if color.trim().is_empty() {
            "#4f46e5".to_string()
        } else {
            color.trim().to_string()
        };
        let conn = self.open_connection()?;
        conn.execute(
            "INSERT INTO collections (id, name, color, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![cid, clean_name, clean_color, now],
        )?;
        Ok(CollectionItem {
            id: cid,
            name: clean_name,
            color: clean_color,
            paper_count: 0,
            created_at: now,
        })
    }

    pub fn update_collection(
        &self,
        id: &str,
        name: Option<&str>,
        color: Option<&str>,
    ) -> Result<Option<CollectionItem>> {
        let mut clauses: Vec<&str> = Vec::new();
        let mut vals: Vec<SqlValue> = Vec::new();
        if let Some(n) = name.map(str::trim).filter(|s| !s.is_empty()) {
            clauses.push("name = ?");
            vals.push(SqlValue::Text(truncate_chars(n, 80)));
        }
        if let Some(c) = color.map(str::trim).filter(|s| !s.is_empty()) {
            clauses.push("color = ?");
            vals.push(SqlValue::Text(c.to_string()));
        }
        if !clauses.is_empty() {
            vals.push(SqlValue::Text(id.to_string()));
            let sql = format!("UPDATE collections SET {} WHERE id = ?", clauses.join(", "));
            let conn = self.open_connection()?;
            conn.execute(&sql, rusqlite::params_from_iter(vals))?;
        }
        Ok(self.list_collections()?.into_iter().find(|c| c.id == id))
    }

    pub fn delete_collection(&self, id: &str) -> Result<()> {
        let conn = self.open_connection()?;
        conn.execute(
            "DELETE FROM paper_collections WHERE collection_id = ?1",
            params![id],
        )?;
        conn.execute("DELETE FROM collections WHERE id = ?1", params![id])?;
        Ok(())
    }

    // ---------- Smart Collections ----------

    pub fn list_smart_collections(&self) -> Result<Vec<SmartCollectionItem>> {
        let all_papers = self.list_papers()?;
        let conn = self.open_connection()?;
        let mut stmt = conn.prepare(
            "SELECT id, name, color, rules_json, created_at FROM smart_collections ORDER BY LOWER(name) ASC",
        )?;
        let raw_rows: Vec<(String, String, String, String, String)> = stmt
            .query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get::<_, Option<String>>(2)?
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "#0ea5e9".to_string()),
                    r.get::<_, Option<String>>(3)?
                        .unwrap_or_else(|| "{}".to_string()),
                    r.get(4)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let mut out = Vec::with_capacity(raw_rows.len());
        for (id, name, color, rules_json, created_at) in raw_rows {
            let rules: SmartCollectionRules =
                serde_json::from_str(&rules_json).unwrap_or_default();
            let match_count = all_papers
                .iter()
                .filter(|p| matches_smart_rules(p, &rules))
                .count();
            out.push(SmartCollectionItem {
                id,
                name,
                color,
                rules,
                match_count,
                created_at,
            });
        }
        Ok(out)
    }

    pub fn create_smart_collection(
        &self,
        name: &str,
        color: &str,
        rules: &SmartCollectionRules,
    ) -> Result<SmartCollectionItem> {
        let sid = format!("smart_{}", &Uuid::new_v4().simple().to_string()[..8]);
        let now = now_utc_iso();
        let trimmed = name.trim();
        let clean_name = if trimmed.is_empty() {
            "Smart Collection".to_string()
        } else {
            truncate_chars(trimmed, 80)
        };
        let clean_color = if color.trim().is_empty() {
            "#0ea5e9".to_string()
        } else {
            color.trim().to_string()
        };
        {
            let conn = self.open_connection()?;
            conn.execute(
                "INSERT INTO smart_collections (id, name, color, rules_json, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![sid, clean_name, clean_color, serde_json::to_string(rules)?, now],
            )?;
        }
        self.list_smart_collections()?
            .into_iter()
            .find(|s| s.id == sid)
            .with_context(|| format!("Failed to read newly created smart collection {sid}"))
    }

    pub fn update_smart_collection(
        &self,
        id: &str,
        name: Option<&str>,
        color: Option<&str>,
        rules: Option<&SmartCollectionRules>,
    ) -> Result<Option<SmartCollectionItem>> {
        let mut clauses: Vec<&str> = Vec::new();
        let mut vals: Vec<SqlValue> = Vec::new();
        if let Some(n) = name.map(str::trim).filter(|s| !s.is_empty()) {
            clauses.push("name = ?");
            vals.push(SqlValue::Text(truncate_chars(n, 80)));
        }
        if let Some(c) = color.map(str::trim).filter(|s| !s.is_empty()) {
            clauses.push("color = ?");
            vals.push(SqlValue::Text(c.to_string()));
        }
        if let Some(r) = rules {
            clauses.push("rules_json = ?");
            vals.push(SqlValue::Text(serde_json::to_string(r)?));
        }
        if !clauses.is_empty() {
            vals.push(SqlValue::Text(id.to_string()));
            let sql = format!(
                "UPDATE smart_collections SET {} WHERE id = ?",
                clauses.join(", ")
            );
            let conn = self.open_connection()?;
            conn.execute(&sql, rusqlite::params_from_iter(vals))?;
        }
        Ok(self
            .list_smart_collections()?
            .into_iter()
            .find(|s| s.id == id))
    }

    pub fn delete_smart_collection(&self, id: &str) -> Result<()> {
        let conn = self.open_connection()?;
        conn.execute("DELETE FROM smart_collections WHERE id = ?1", params![id])?;
        Ok(())
    }

    // ---------- Annotations & Notes ----------

    pub fn list_annotations(&self, paper_id: &str) -> Result<Vec<AnnotationItem>> {
        let conn = self.open_connection()?;
        let mut stmt = conn.prepare(
            "
            SELECT id, paper_id, type, page, color, rects_json,
                   selected_text, comment, figure_id, panel_label, created_at, updated_at
            FROM annotations
            WHERE paper_id = ?1
            ORDER BY page ASC, created_at ASC
            ",
        )?;
        let rows = stmt
            .query_map(params![paper_id], read_annotation_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn create_annotation(
        &self,
        paper_id: &str,
        req: &AnnotationCreate,
    ) -> Result<AnnotationItem> {
        let aid = format!("ann_{}", &Uuid::new_v4().simple().to_string()[..10]);
        self.create_annotation_with_id(paper_id, &aid, req, None, None)
    }

    pub fn create_annotation_with_id(
        &self,
        paper_id: &str,
        ann_id: &str,
        req: &AnnotationCreate,
        created_at: Option<&str>,
        updated_at: Option<&str>,
    ) -> Result<AnnotationItem> {
        let now = now_utc_iso();
        let created = created_at
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or_else(|| now.clone());
        let updated = updated_at
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or(now);
        let norm_panel = req
            .panel_label
            .as_deref()
            .map(|p| p.trim().to_ascii_lowercase())
            .filter(|p| !p.is_empty());
        let color = if req.color.trim().is_empty() {
            "yellow"
        } else {
            req.color.trim()
        };
        let ann_type = if req.ann_type.trim().is_empty() {
            "highlight"
        } else {
            req.ann_type.trim()
        };
        let conn = self.open_connection()?;
        conn.execute(
            "
            INSERT INTO annotations (
                id, paper_id, type, page, color, rects_json,
                selected_text, comment, figure_id, panel_label, created_at, updated_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
            ",
            params![
                ann_id,
                paper_id,
                ann_type,
                req.page.max(1) as i64,
                color,
                serde_json::to_string(&req.rects)?,
                req.selected_text,
                req.comment,
                req.figure_id,
                norm_panel,
                created,
                updated,
            ],
        )?;
        let item = conn.query_row(
            "
            SELECT id, paper_id, type, page, color, rects_json,
                   selected_text, comment, figure_id, panel_label, created_at, updated_at
            FROM annotations WHERE id = ?1
            ",
            params![ann_id],
            read_annotation_row,
        )?;
        Ok(item)
    }

    pub fn update_annotation(
        &self,
        ann_id: &str,
        req: &AnnotationUpdate,
    ) -> Result<Option<AnnotationItem>> {
        let now = now_utc_iso();
        let mut clauses: Vec<&str> = Vec::new();
        let mut vals: Vec<SqlValue> = Vec::new();
        if let Some(ref c) = req.color {
            clauses.push("color = ?");
            vals.push(SqlValue::Text(c.clone()));
        }
        if let Some(ref cm) = req.comment {
            clauses.push("comment = ?");
            vals.push(SqlValue::Text(cm.clone()));
        }
        if let Some(ref r) = req.rects {
            clauses.push("rects_json = ?");
            vals.push(SqlValue::Text(serde_json::to_string(r)?));
        }
        let conn = self.open_connection()?;
        if !clauses.is_empty() {
            clauses.push("updated_at = ?");
            vals.push(SqlValue::Text(now));
            vals.push(SqlValue::Text(ann_id.to_string()));
            let sql = format!("UPDATE annotations SET {} WHERE id = ?", clauses.join(", "));
            conn.execute(&sql, rusqlite::params_from_iter(vals))?;
        }
        let item = conn
            .query_row(
                "
                SELECT id, paper_id, type, page, color, rects_json,
                       selected_text, comment, figure_id, panel_label, created_at, updated_at
                FROM annotations WHERE id = ?1
                ",
                params![ann_id],
                read_annotation_row,
            )
            .optional()?;
        Ok(item)
    }

    pub fn delete_annotation(&self, ann_id: &str) -> Result<()> {
        let conn = self.open_connection()?;
        conn.execute("DELETE FROM annotations WHERE id = ?1", params![ann_id])?;
        Ok(())
    }

    pub fn get_paper_note(&self, paper_id: &str) -> Result<PaperNoteData> {
        let conn = self.open_connection()?;
        let row: Option<(String, String, String)> = conn
            .query_row(
                "SELECT paper_id, content, updated_at FROM paper_notes WHERE paper_id = ?1",
                params![paper_id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                        r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                    ))
                },
            )
            .optional()?;
        Ok(match row {
            Some((pid, content, updated_at)) => PaperNoteData {
                paper_id: pid,
                content,
                updated_at,
            },
            None => PaperNoteData {
                paper_id: paper_id.to_string(),
                content: String::new(),
                updated_at: String::new(),
            },
        })
    }

    pub fn save_paper_note(&self, paper_id: &str, content: &str) -> Result<PaperNoteData> {
        let now = now_utc_iso();
        let conn = self.open_connection()?;
        conn.execute(
            "
            INSERT INTO paper_notes (paper_id, content, updated_at)
            VALUES (?1, ?2, ?3)
            ON CONFLICT(paper_id) DO UPDATE SET
                content = excluded.content,
                updated_at = excluded.updated_at
            ",
            params![paper_id, content, now],
        )?;
        Ok(PaperNoteData {
            paper_id: paper_id.to_string(),
            content: content.to_string(),
            updated_at: now,
        })
    }

    pub fn list_highlights_hub(
        &self,
        query: &str,
        color: &str,
        item_type: &str,
        collection_id: &str,
    ) -> Result<Vec<HighlightsHubItem>> {
        let papers: HashMap<String, PaperSummary> = self
            .list_papers()?
            .into_iter()
            .filter(|p| !p.is_supplement)
            .map(|p| (p.paper_id.clone(), p))
            .collect();

        let ql = query.trim().to_ascii_lowercase();
        let conn = self.open_connection()?;

        let mut ann_stmt = conn.prepare(
            "
            SELECT id, paper_id, type, page, color, rects_json,
                   selected_text, comment, figure_id, panel_label, created_at, updated_at
            FROM annotations
            ORDER BY updated_at DESC, created_at DESC
            ",
        )?;
        let anns: Vec<AnnotationItem> = ann_stmt
            .query_map([], read_annotation_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let mut entries = Vec::new();
        for ann in anns {
            let Some(p) = papers.get(&ann.paper_id) else {
                continue;
            };
            if !collection_id.is_empty()
                && !p.collection_ids.iter().any(|c| c == collection_id)
            {
                continue;
            }
            if !color.is_empty() && ann.color != color {
                continue;
            }
            if !item_type.is_empty() && item_type != "all" {
                if item_type == "notebook" || ann.ann_type != item_type {
                    continue;
                }
            }
            if !ql.is_empty() {
                let hay = format!(
                    "{} {} {} {} {} {}",
                    ann.selected_text,
                    ann.comment,
                    p.title,
                    p.authors,
                    ann.figure_id.as_deref().unwrap_or(""),
                    ann.panel_label.as_deref().unwrap_or(""),
                )
                .to_ascii_lowercase();
                if !hay.contains(&ql) {
                    continue;
                }
            }
            entries.push(HighlightsHubItem {
                kind: "annotation".to_string(),
                id: ann.id,
                paper_id: ann.paper_id,
                paper_title: p.title.clone(),
                paper_authors: p.authors.clone(),
                paper_year: p.year,
                paper_journal: p.journal.clone(),
                paper_has_pdf: p.has_pdf,
                paper_tags: p.tags.clone(),
                paper_collection_ids: p.collection_ids.clone(),
                item_type: ann.ann_type,
                page: ann.page,
                color: ann.color,
                selected_text: ann.selected_text,
                comment: ann.comment,
                figure_id: ann.figure_id,
                panel_label: ann.panel_label,
                updated_at: if !ann.updated_at.is_empty() {
                    ann.updated_at
                } else {
                    ann.created_at
                },
            });
        }

        if color.is_empty()
            && (item_type.is_empty() || item_type == "all" || item_type == "notebook")
        {
            let mut note_stmt = conn.prepare(
                "SELECT paper_id, content, updated_at FROM paper_notes WHERE TRIM(content) != '' ORDER BY updated_at DESC",
            )?;
            let notes = note_stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                ))
            })?;
            for item in notes {
                let (pid, content_raw, updated_at) = item?;
                let Some(p) = papers.get(&pid) else {
                    continue;
                };
                if !collection_id.is_empty()
                    && !p.collection_ids.iter().any(|c| c == collection_id)
                {
                    continue;
                }
                let content = content_raw.trim();
                if content.is_empty() {
                    continue;
                }
                if !ql.is_empty() {
                    let hay = format!("{content} {} {}", p.title, p.authors).to_ascii_lowercase();
                    if !hay.contains(&ql) {
                        continue;
                    }
                }
                entries.push(HighlightsHubItem {
                    kind: "notebook".to_string(),
                    id: format!("note_{pid}"),
                    paper_id: pid,
                    paper_title: p.title.clone(),
                    paper_authors: p.authors.clone(),
                    paper_year: p.year,
                    paper_journal: p.journal.clone(),
                    paper_has_pdf: p.has_pdf,
                    paper_tags: p.tags.clone(),
                    paper_collection_ids: p.collection_ids.clone(),
                    item_type: "notebook".to_string(),
                    page: 1,
                    color: String::new(),
                    selected_text: String::new(),
                    comment: content.to_string(),
                    figure_id: None,
                    panel_label: None,
                    updated_at,
                });
            }
        }

        entries.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        Ok(entries)
    }

    // ---------- Fulltext Indexing & Ranked Search ----------

    /// Cache per-page extracted text in `paper_fulltext` and index full body text in `paper_fulltext_fts`.
    pub fn index_paper_fulltext_pages(
        &self,
        paper_id: &str,
        filepath: &Path,
        page_texts: &[String],
    ) -> Result<()> {
        let fp_str = filepath.to_string_lossy().into_owned();
        let mtime = mtime_secs(filepath);
        let page_flats: Vec<String> = page_texts
            .iter()
            .map(|raw| {
                let dehyph = DEHYPH_RE.replace_all(raw, "");
                MULTI_WS_RE.replace_all(&dehyph, " ").trim().to_string()
            })
            .collect();
        let joined = page_texts.join("\n");
        let body = HORIZ_WS_RE.replace_all(&joined, " ");
        let body = MULTI_NL_RE.replace_all(&body, "\n\n").trim().to_string();
        let pages_json = serde_json::to_string(&page_flats)?;
        let now = now_utc_iso();

        let conn = self.open_connection()?;
        conn.execute(
            "
            INSERT INTO paper_fulltext (paper_id, filepath, mtime, body_text, pages_json, indexed_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6)
            ON CONFLICT(paper_id) DO UPDATE SET
                filepath = excluded.filepath,
                mtime = excluded.mtime,
                body_text = excluded.body_text,
                pages_json = excluded.pages_json,
                indexed_at = excluded.indexed_at
            ",
            params![paper_id, fp_str, mtime, body, pages_json, now],
        )?;
        conn.execute(
            "DELETE FROM paper_fulltext_fts WHERE paper_id = ?1",
            params![paper_id],
        )?;
        conn.execute(
            "INSERT INTO paper_fulltext_fts (paper_id, body_text) VALUES (?1, ?2)",
            params![paper_id, body],
        )?;
        Ok(())
    }

    pub fn get_cached_page_texts(
        &self,
        paper_id: &str,
        filepath: &Path,
        mtime: f64,
    ) -> Result<Option<Vec<String>>> {
        let fp_str = filepath.to_string_lossy().into_owned();
        let conn = self.open_connection()?;
        let row: Option<(String, f64, String)> = conn
            .query_row(
                "SELECT filepath, mtime, pages_json FROM paper_fulltext WHERE paper_id = ?1",
                params![paper_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        if let Some((stored_fp, stored_mt, pages_json)) = row
            && stored_fp == fp_str
            && (stored_mt - mtime).abs() < 0.5
            && !pages_json.is_empty()
            && pages_json != "[]"
            && let Ok(parsed) = serde_json::from_str::<Vec<String>>(&pages_json)
            && !parsed.is_empty()
        {
            return Ok(Some(parsed));
        }
        Ok(None)
    }

    /// Priority-ranked search combining metadata fields, abstracts, notes/annotations,
    /// and SQLite FTS5 (`bm25()`) fulltext matches with context snippets and match counts.
    pub fn search_papers_ranked(&self, query: &str) -> Result<HashMap<String, SearchHit>> {
        let q = MULTI_WS_RE.replace_all(query.trim(), " ").into_owned();
        if q.is_empty() {
            return Ok(HashMap::new());
        }
        let q_low = q.to_lowercase();
        let mut terms: Vec<String> = SEARCH_TERM_RE
            .find_iter(&q_low)
            .map(|m| m.as_str().to_string())
            .filter(|t| t.len() >= 2)
            .collect();
        if terms.is_empty() {
            terms.push(q_low.clone());
        }

        let fts_tokens: Vec<String> = FTS_TOKEN_RE
            .find_iter(&q_low)
            .map(|m| m.as_str().to_string())
            .filter(|t| t.len() >= 2)
            .take(8)
            .collect();
        let fts_query = if fts_tokens.is_empty() {
            String::new()
        } else {
            fts_tokens
                .iter()
                .map(|t| format!("\"{t}\"*"))
                .collect::<Vec<_>>()
                .join(" AND ")
        };

        let field_match = |text: &str| -> (bool, bool) {
            if text.is_empty() {
                return (false, false);
            }
            let low = text.to_lowercase();
            if low.contains(&q_low) {
                return (true, true);
            }
            if terms.len() > 1 && terms.iter().all(|t| low.contains(t.as_str())) {
                return (true, false);
            }
            (false, false)
        };

        let conn = self.open_connection()?;

        #[allow(clippy::type_complexity)]
        let paper_rows: Vec<(
            String,
            String,
            String,
            String,
            String,
            Option<i32>,
            String,
            String,
            String,
        )> = {
            let mut stmt = conn.prepare(
                "
                SELECT paper_id, title, authors, authors_json, journal, year, doi, abstract, filename
                FROM papers
                WHERE is_supplement = 0
                ",
            )?;
            stmt.query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                    r.get::<_, Option<String>>(3)?.unwrap_or_default(),
                    r.get::<_, Option<String>>(4)?.unwrap_or_default(),
                    r.get(5)?,
                    r.get::<_, Option<String>>(6)?.unwrap_or_default(),
                    r.get::<_, Option<String>>(7)?.unwrap_or_default(),
                    r.get::<_, Option<String>>(8)?.unwrap_or_default(),
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
        };

        let mut tags_by_pid: HashMap<String, Vec<String>> = HashMap::new();
        {
            let mut stmt = conn.prepare("SELECT paper_id, tag FROM paper_tags")?;
            for item in stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
                .flatten()
            {
                tags_by_pid.entry(item.0).or_default().push(item.1);
            }
        }

        let mut notes_by_pid: HashMap<String, String> = HashMap::new();
        {
            let mut stmt = conn.prepare("SELECT paper_id, content FROM paper_notes")?;
            for item in stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    ))
                })?
                .flatten()
            {
                notes_by_pid.insert(item.0, item.1);
            }
        }

        let mut anns_by_pid: HashMap<String, Vec<String>> = HashMap::new();
        {
            let mut stmt =
                conn.prepare("SELECT paper_id, selected_text, comment FROM annotations")?;
            for item in stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                        r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                    ))
                })?
                .flatten()
            {
                let (pid, sel, cm) = item;
                let joined = match (sel.is_empty(), cm.is_empty()) {
                    (false, false) => format!("{sel} — {cm}"),
                    (false, true) => sel,
                    (true, false) => cm,
                    (true, true) => continue,
                };
                anns_by_pid.entry(pid).or_default().push(joined);
            }
        }

        // Fast SQLite FTS5 lookup with bm25() relevance score
        let mut ft_by_pid: HashMap<String, (String, f64)> = HashMap::new();
        if !fts_query.is_empty()
            && let Ok(mut stmt) = conn.prepare(
                "
                SELECT f.paper_id, f.body_text, bm25(paper_fulltext_fts) AS rank
                FROM paper_fulltext_fts
                JOIN paper_fulltext f ON f.paper_id = paper_fulltext_fts.paper_id
                WHERE paper_fulltext_fts MATCH ?1
                ORDER BY rank
                ",
            )
            && let Ok(iter) = stmt.query_map(params![&fts_query], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    r.get::<_, f64>(2).unwrap_or(0.0),
                ))
            })
        {
            for item in iter.flatten() {
                ft_by_pid.insert(item.0, (item.1, item.2));
            }
        }

        // Substring fallback for special/short queries when FTS5 had 0 hits
        if ft_by_pid.is_empty() && q_low.len() >= 2 {
            let like_pat = format!("%{q_low}%");
            let mut stmt = conn.prepare(
                "SELECT paper_id, body_text FROM paper_fulltext WHERE LOWER(body_text) LIKE ?1 LIMIT 60",
            )?;
            for item in stmt
                .query_map(params![like_pat], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    ))
                })?
                .flatten()
            {
                ft_by_pid.insert(item.0, (item.1, 0.0));
            }
        }

        let mut hits: HashMap<String, SearchHit> = HashMap::new();
        for (pid, title, authors, authors_json, journal, year, doi, abstract_text, filename) in
            paper_rows
        {
            let mut best_score = 0.0_f64;
            let mut best_source = String::new();
            let mut best_snippet = String::new();
            let mut best_count = 0usize;

            // Tier 1: Title > DOI > Authors > Tags > Journal/Year/Filename
            let (m_title, ph_title) = field_match(&title);
            if m_title {
                let sc = 480.0 + if ph_title { 30.0 } else { 0.0 };
                if sc > best_score {
                    best_score = sc;
                    best_source = "title".to_string();
                }
            }

            let authors_blob = format!("{authors} {authors_json}");
            let (m_auth, ph_auth) = field_match(&authors_blob);
            if m_auth {
                let sc = 440.0 + if ph_auth { 25.0 } else { 0.0 };
                if sc > best_score {
                    best_score = sc;
                    best_source = "authors".to_string();
                }
            }

            let (m_doi, _) = field_match(&doi);
            if m_doi && 460.0 > best_score {
                best_score = 460.0;
                best_source = "title".to_string();
            }

            if let Some(tags) = tags_by_pid.get(&pid) {
                let tags_str = tags.join(" ");
                let (m_tag, ph_tag) = field_match(&tags_str);
                if m_tag {
                    let sc = 420.0 + if ph_tag { 20.0 } else { 0.0 };
                    if sc > best_score {
                        best_score = sc;
                        best_source = "tag".to_string();
                    }
                }
            }

            let yr_s = year.map(|y| y.to_string()).unwrap_or_default();
            let meta_blob = format!("{journal} {yr_s} {filename}");
            let (m_j, ph_j) = field_match(&meta_blob);
            if m_j {
                let sc = 410.0 + if ph_j { 15.0 } else { 0.0 };
                if sc > best_score {
                    best_score = sc;
                    best_source = "journal".to_string();
                }
            }

            // Tier 2: Abstract
            let (m_abs, ph_abs) = field_match(&abstract_text);
            if m_abs {
                let sc = 320.0 + if ph_abs { 25.0 } else { 0.0 };
                if sc > best_score {
                    let (snip, cnt) = extract_snippet(&abstract_text, &q_low, &terms, 62);
                    best_score = sc;
                    best_source = "abstract".to_string();
                    best_snippet = snip;
                    best_count = cnt;
                }
            }

            // Tier 3: Paper Notebook & Highlights/Comments
            let mut note_parts = Vec::new();
            if let Some(n) = notes_by_pid.get(&pid)
                && !n.is_empty()
            {
                note_parts.push(n.as_str());
            }
            if let Some(anns) = anns_by_pid.get(&pid) {
                for a in anns {
                    note_parts.push(a.as_str());
                }
            }
            if !note_parts.is_empty() {
                let notes_blob = note_parts.join("\n");
                let (m_notes, ph_notes) = field_match(&notes_blob);
                if m_notes {
                    let sc = 220.0 + if ph_notes { 20.0 } else { 0.0 };
                    if sc > best_score {
                        let (snip, cnt) = extract_snippet(&notes_blob, &q_low, &terms, 62);
                        best_score = sc;
                        best_source = "notes".to_string();
                        best_snippet = snip;
                        best_count = cnt;
                    }
                }
            }

            // Tier 4: PDF Full Body Text (with FTS5 bm25 bonus!)
            if let Some((body, bm25_rank)) = ft_by_pid.get(&pid) {
                let (m_ft, ph_ft) = field_match(body);
                if m_ft {
                    let (snip, cnt) = extract_snippet(body, &q_low, &terms, 62);
                    // FTS5 bm25() is negative where more negative = higher relevance
                    let bm25_bonus = (-bm25_rank).clamp(0.0, 25.0);
                    let sc = 100.0
                        + if ph_ft { 25.0 } else { 0.0 }
                        + (cnt as f64 * 2.0).min(40.0)
                        + bm25_bonus;
                    if sc > best_score {
                        best_score = sc;
                        best_source = "fulltext".to_string();
                        best_snippet = snip;
                        best_count = cnt;
                    } else if best_score > 0.0 && best_count == 0 {
                        best_count = cnt;
                    }
                }
            }

            if best_score > 0.0 {
                hits.insert(
                    pid.clone(),
                    SearchHit {
                        paper_id: pid,
                        score: (best_score * 100.0).round() / 100.0,
                        match_source: best_source,
                        match_snippet: best_snippet,
                        match_count: best_count,
                    },
                );
            }
        }

        Ok(hits)
    }

    // ---------- Analysis Cache & Manual Panel Overrides ----------

    pub fn save_analysis(&self, analysis: &PaperAnalysis) -> Result<()> {
        let now = now_utc_iso();
        let payload = serde_json::to_string(analysis)?;
        let conn = self.open_connection()?;
        let status: Option<String> = conn
            .query_row(
                "SELECT metadata_status FROM papers WHERE paper_id = ?1",
                params![analysis.paper_id],
                |r| r.get(0),
            )
            .optional()?;
        let protected = matches!(status.as_deref(), Some("verified" | "manual"));
        if protected {
            conn.execute(
                "
                UPDATE papers
                SET page_count = ?1, analysis_version = ?2, analysis_json = ?3, updated_at = ?4
                WHERE paper_id = ?5
                ",
                params![
                    analysis.page_count as i64,
                    ANALYSIS_VERSION,
                    payload,
                    now,
                    analysis.paper_id
                ],
            )?;
        } else {
            conn.execute(
                "
                UPDATE papers
                SET title = ?1,
                    authors = CASE WHEN ?2 != '' THEN ?2 ELSE authors END,
                    doi = COALESCE(doi, ?3),
                    page_count = ?4,
                    analysis_version = ?5,
                    analysis_json = ?6,
                    updated_at = ?7
                WHERE paper_id = ?8
                ",
                params![
                    analysis.title,
                    analysis.authors,
                    analysis.doi,
                    analysis.page_count as i64,
                    ANALYSIS_VERSION,
                    payload,
                    now,
                    analysis.paper_id,
                ],
            )?;
        }
        Ok(())
    }

    pub fn get_analysis(&self, paper_id: &str) -> Result<Option<PaperAnalysis>> {
        let conn = self.open_connection()?;
        #[allow(clippy::type_complexity)]
        let row: Option<(
            Option<String>,
            Option<String>,
            i64,
            Option<String>,
            String,
            String,
            Option<String>,
        )> = conn
            .query_row(
                "
                SELECT analysis_version, analysis_json, is_supplement, parent_paper_id,
                       title, authors, doi
                FROM papers WHERE paper_id = ?1
                ",
                params![paper_id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get::<_, Option<String>>(4)?.unwrap_or_default(),
                        r.get::<_, Option<String>>(5)?.unwrap_or_default(),
                        r.get(6)?,
                    ))
                },
            )
            .optional()?;

        let Some((ver, json_opt, is_supp, parent_id, title, authors, doi)) = row else {
            return Ok(None);
        };
        let Some(json_str) = json_opt.filter(|s| !s.is_empty()) else {
            return Ok(None);
        };
        if ver.as_deref() != Some(ANALYSIS_VERSION) {
            return Ok(None);
        }

        let mut analysis: PaperAnalysis = serde_json::from_str(&json_str)
            .with_context(|| format!("Failed to deserialize analysis_json for {paper_id}"))?;
        analysis.is_supplement = is_supp != 0;
        analysis.parent_paper_id = parent_id;
        if !title.is_empty() {
            analysis.title = title;
        }
        if !authors.is_empty() {
            analysis.authors = authors;
        }
        if doi.is_some() {
            analysis.doi = doi;
        }

        self.apply_panel_overrides(&conn, &mut analysis)?;
        Ok(Some(analysis))
    }

    fn apply_panel_overrides(
        &self,
        conn: &Connection,
        analysis: &mut PaperAnalysis,
    ) -> Result<()> {
        let mut stmt = conn.prepare(
            "SELECT figure_id, panels_json, figure_bbox_json FROM manual_panel_overrides WHERE paper_id = ?1",
        )?;
        let rows: Vec<(String, String, Option<String>)> = stmt
            .query_map(params![&analysis.paper_id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        if rows.is_empty() {
            return Ok(());
        }

        let mut overrides: HashMap<String, (Vec<PanelData>, Option<[f32; 4]>)> = HashMap::new();
        for (fid, pjson, bjson) in rows {
            let panels: Vec<PanelData> = serde_json::from_str(&pjson).unwrap_or_default();
            let fig_bbox = bjson.and_then(|raw| {
                let bb: [f32; 4] = serde_json::from_str(&raw).ok()?;
                if bb[2] > bb[0] && bb[3] > bb[1] {
                    Some(bb)
                } else {
                    None
                }
            });
            overrides.insert(fid, (panels, fig_bbox));
        }

        let mut changed = false;
        for fig in &mut analysis.figures {
            if let Some((mut new_panels, new_bbox)) = overrides.remove(&fig.id) {
                if let Some(bb) = new_bbox {
                    fig.bbox = bb;
                }
                let old_mentions: HashMap<String, Vec<String>> = fig
                    .panels
                    .iter()
                    .map(|p| (p.norm_label.clone(), p.mention_ids.clone()))
                    .collect();
                for p in &mut new_panels {
                    if p.mention_ids.is_empty()
                        && let Some(mids) = old_mentions.get(&p.norm_label)
                    {
                        p.mention_ids = mids.clone();
                    }
                }
                fig.panels = new_panels;
                fig.needs_ai_refine = false;
                fig.refine_issues.clear();
                fig.suspect_panels.clear();
                changed = true;
            }
        }

        if changed {
            relink_mentions_and_figures(&mut analysis.figures, &mut analysis.mentions);
        }
        Ok(())
    }

    pub fn save_manual_panel_override(
        &self,
        paper_id: &str,
        figure_id: &str,
        panels: &[PanelData],
        figure_bbox: Option<[f32; 4]>,
    ) -> Result<()> {
        let now = now_utc_iso();
        let payload = serde_json::to_string(panels)?;
        let bbox_json: Option<String> = figure_bbox.and_then(|bb| {
            let vals = [
                (bb[0].clamp(0.0, 1.0) * 100000.0).round() / 100000.0,
                (bb[1].clamp(0.0, 1.0) * 100000.0).round() / 100000.0,
                (bb[2].clamp(0.0, 1.0) * 100000.0).round() / 100000.0,
                (bb[3].clamp(0.0, 1.0) * 100000.0).round() / 100000.0,
            ];
            if vals[2] > vals[0] && vals[3] > vals[1] {
                serde_json::to_string(&vals).ok()
            } else {
                None
            }
        });
        let conn = self.open_connection()?;
        conn.execute(
            "
            INSERT INTO manual_panel_overrides (paper_id, figure_id, panels_json, figure_bbox_json, updated_at)
            VALUES (?1, ?2, ?3, ?4, ?5)
            ON CONFLICT(paper_id, figure_id) DO UPDATE SET
                panels_json = excluded.panels_json,
                figure_bbox_json = COALESCE(excluded.figure_bbox_json, manual_panel_overrides.figure_bbox_json),
                updated_at = excluded.updated_at
            ",
            params![paper_id, figure_id, payload, bbox_json, now],
        )?;
        Ok(())
    }

    pub fn delete_manual_panel_override(&self, paper_id: &str, figure_id: &str) -> Result<()> {
        let conn = self.open_connection()?;
        conn.execute(
            "DELETE FROM manual_panel_overrides WHERE paper_id = ?1 AND figure_id = ?2",
            params![paper_id, figure_id],
        )?;
        Ok(())
    }

    // ---------- App Settings & OpenAI API Key ----------

    pub fn get_setting_raw(&self, key: &str) -> Result<Option<String>> {
        let conn = self.open_connection()?;
        let val: Option<String> = conn
            .query_row(
                "SELECT value FROM app_settings WHERE key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()?;
        Ok(val)
    }

    pub fn set_setting_raw(&self, key: &str, value: &str) -> Result<()> {
        let conn = self.open_connection()?;
        conn.execute(
            "
            INSERT INTO app_settings (key, value) VALUES (?1, ?2)
            ON CONFLICT(key) DO UPDATE SET value = excluded.value
            ",
            params![key, value],
        )?;
        Ok(())
    }

    /// Resolve the active OpenAI API key and its source (`"settings"`, `"env"`, or `""`).
    pub fn get_openai_api_key(&self) -> (String, String) {
        if let Ok(Some(saved)) = self.get_setting_raw("openai_api_key") {
            let trimmed = saved.trim();
            if !trimmed.is_empty() {
                return (trimmed.to_string(), "settings".to_string());
            }
        }
        if let Ok(env_key) = std::env::var("OPENAI_API_KEY") {
            let trimmed = env_key.trim();
            if !trimmed.is_empty() {
                return (trimmed.to_string(), "env".to_string());
            }
        }
        (String::new(), String::new())
    }

    pub fn get_settings(&self) -> Result<AppSettingsData> {
        let mut s = AppSettingsData::default();
        let conn = self.open_connection()?;
        let mut stmt = conn.prepare("SELECT key, value FROM app_settings")?;
        let rows: Vec<(String, String)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let parse_bool = |v: &str| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes");

        for (k, v) in rows {
            match k.as_str() {
                "watched_folder_enabled" => s.watched_folder_enabled = parse_bool(&v),
                "watched_folder_path" => s.watched_folder_path = v,
                "clipper_enabled" => s.clipper_enabled = parse_bool(&v),
                "auto_download_on_add" => s.auto_download_on_add = parse_bool(&v),
                "auto_rename_pdfs" => s.auto_rename_pdfs = parse_bool(&v),
                "auto_check_duplicates" => s.auto_check_duplicates = parse_bool(&v),
                "auto_check_retractions" => s.auto_check_retractions = parse_bool(&v),
                "default_citation_style" => {
                    let trimmed = v.trim();
                    if !trimmed.is_empty() {
                        s.default_citation_style = trimmed.to_string();
                    }
                }
                "auto_backup_enabled" => s.auto_backup_enabled = parse_bool(&v),
                "sync_folder_enabled" => s.sync_folder_enabled = parse_bool(&v),
                "sync_folder_path" => s.sync_folder_path = v,
                "auto_ai_refine_flagged" => s.auto_ai_refine_flagged = parse_bool(&v),
                "hide_preprint_banners" => s.hide_preprint_banners = parse_bool(&v),
                "mouse_scroll_speed" => {
                    if let Ok(parsed) = v.trim().parse::<f32>() {
                        s.mouse_scroll_speed = crate::models::sanitize_mouse_scroll_speed(parsed);
                    }
                }
                "smooth_mouse_scroll" => s.smooth_mouse_scroll = parse_bool(&v),
                "close_to_tray" => s.close_to_tray = parse_bool(&v),
                "start_at_login" => s.start_at_login = parse_bool(&v),
                "highlight_labels" => {
                    if let Ok(parsed) = serde_json::from_str::<BTreeMap<String, String>>(&v) {
                        let mut merged = default_highlight_labels();
                        for (ck, cv) in parsed {
                            let trimmed = cv.trim();
                            if merged.contains_key(&ck) && !trimmed.is_empty() {
                                merged.insert(ck, truncate_chars(trimmed, 40));
                            }
                        }
                        s.highlight_labels = merged;
                    }
                }
                _ => {}
            }
        }

        let (eff_key, source) = self.get_openai_api_key();
        s.openai_api_key_set = !eff_key.is_empty();
        s.openai_api_key_masked = mask_api_key(&eff_key);
        s.openai_api_key_source = source;
        Ok(s)
    }

    pub fn save_settings(
        &self,
        settings: &AppSettingsData,
        new_openai_key: Option<&str>,
    ) -> Result<AppSettingsData> {
        let bool_str = |b: bool| if b { "true" } else { "false" };
        let labels_json = serde_json::to_string(&settings.highlight_labels)?;
        let scroll_speed_str = format!(
            "{:.2}",
            crate::models::sanitize_mouse_scroll_speed(settings.mouse_scroll_speed)
        );

        let default_style = if settings.default_citation_style.trim().is_empty() {
            "nature"
        } else {
            settings.default_citation_style.trim()
        };

        let pairs: [(&str, &str); 18] = [
            ("watched_folder_enabled", bool_str(settings.watched_folder_enabled)),
            ("watched_folder_path", settings.watched_folder_path.trim()),
            ("clipper_enabled", bool_str(settings.clipper_enabled)),
            ("auto_download_on_add", bool_str(settings.auto_download_on_add)),
            ("auto_rename_pdfs", bool_str(settings.auto_rename_pdfs)),
            ("auto_check_duplicates", bool_str(settings.auto_check_duplicates)),
            ("auto_check_retractions", bool_str(settings.auto_check_retractions)),
            ("default_citation_style", default_style),
            ("auto_backup_enabled", bool_str(settings.auto_backup_enabled)),
            ("sync_folder_enabled", bool_str(settings.sync_folder_enabled)),
            ("sync_folder_path", settings.sync_folder_path.trim()),
            ("highlight_labels", &labels_json),
            ("auto_ai_refine_flagged", bool_str(settings.auto_ai_refine_flagged)),
            ("hide_preprint_banners", bool_str(settings.hide_preprint_banners)),
            ("mouse_scroll_speed", &scroll_speed_str),
            ("smooth_mouse_scroll", bool_str(settings.smooth_mouse_scroll)),
            ("close_to_tray", bool_str(settings.close_to_tray)),
            ("start_at_login", bool_str(settings.start_at_login)),
        ];

        {
            let conn = self.open_connection()?;
            for (k, v) in pairs {
                conn.execute(
                    "
                    INSERT INTO app_settings (key, value) VALUES (?1, ?2)
                    ON CONFLICT(key) DO UPDATE SET value = excluded.value
                    ",
                    params![k, v],
                )?;
            }
            if let Some(raw_key) = new_openai_key {
                let trimmed = raw_key.trim();
                if trimmed.is_empty() {
                    conn.execute(
                        "DELETE FROM app_settings WHERE key = 'openai_api_key'",
                        [],
                    )?;
                } else {
                    conn.execute(
                        "
                        INSERT INTO app_settings (key, value) VALUES ('openai_api_key', ?1)
                        ON CONFLICT(key) DO UPDATE SET value = excluded.value
                        ",
                        params![trimmed],
                    )?;
                }
            }
        }

        self.get_settings()
    }

    // ---------- Retraction & Preprint Alerts ----------

    pub fn update_paper_alerts(
        &self,
        paper_id: &str,
        alert: &PaperAlertUpdate,
    ) -> Result<Option<PaperSummary>> {
        let now = now_utc_iso();
        let mut pub_doi = alert.published_doi.clone();
        let mut pub_journal = alert.published_journal.clone();
        let mut pub_year = alert.published_year;

        {
            let conn = self.open_connection()?;
            let dismissed: String = conn
                .query_row(
                    "SELECT dismissed_published_doi FROM papers WHERE paper_id = ?1",
                    params![paper_id],
                    |r| r.get::<_, Option<String>>(0),
                )
                .optional()?
                .flatten()
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase();

            if !pub_doi.is_empty()
                && !dismissed.is_empty()
                && pub_doi.trim().to_ascii_lowercase() == dismissed
            {
                pub_doi.clear();
                pub_journal.clear();
                pub_year = None;
            }

            conn.execute(
                "
                UPDATE papers
                SET is_retracted = ?1, retraction_note = ?2,
                    published_doi = ?3, published_journal = ?4, published_year = ?5,
                    updated_at = ?6
                WHERE paper_id = ?7
                ",
                params![
                    if alert.is_retracted { 1i64 } else { 0i64 },
                    truncate_chars(&alert.retraction_note, 400),
                    truncate_chars(&pub_doi, 200),
                    truncate_chars(&pub_journal, 200),
                    pub_year,
                    now,
                    paper_id,
                ],
            )?;
        }

        self.get_paper(paper_id)
    }

    pub fn dismiss_published_alert(&self, paper_id: &str) -> Result<Option<PaperSummary>> {
        let now = now_utc_iso();
        {
            let conn = self.open_connection()?;
            let row: Option<(String, String)> = conn
                .query_row(
                    "SELECT published_doi, dismissed_published_doi FROM papers WHERE paper_id = ?1",
                    params![paper_id],
                    |r| {
                        Ok((
                            r.get::<_, Option<String>>(0)?.unwrap_or_default(),
                            r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                        ))
                    },
                )
                .optional()?;
            let Some((cur_doi, prev_dismissed)) = row else {
                return Ok(None);
            };
            let cur_low = cur_doi.trim().to_ascii_lowercase();
            let prev_low = prev_dismissed.trim().to_ascii_lowercase();
            let next_dismissed = if !cur_low.is_empty() {
                cur_low
            } else {
                prev_low
            };
            conn.execute(
                "
                UPDATE papers
                SET published_doi = '', published_journal = '', published_year = NULL,
                    dismissed_published_doi = ?1, updated_at = ?2
                WHERE paper_id = ?3
                ",
                params![truncate_chars(&next_dismissed, 200), now, paper_id],
            )?;
        }
        self.get_paper(paper_id)
    }

    pub fn clear_invalid_published_alerts(
        &self,
        is_invalid: impl Fn(&str, &str) -> bool,
    ) -> Result<usize> {
        let now = now_utc_iso();
        let conn = self.open_connection()?;
        let mut stmt = conn.prepare(
            "SELECT paper_id, published_doi, published_journal FROM papers WHERE length(published_doi) > 0",
        )?;
        let rows: Vec<(String, String, String)> = stmt
            .query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let mut cleared = 0usize;
        for (pid, pdoi, pjour) in rows {
            if is_invalid(&pdoi, &pjour) {
                conn.execute(
                    "
                    UPDATE papers
                    SET published_doi = '', published_journal = '', published_year = NULL,
                        updated_at = ?1
                    WHERE paper_id = ?2
                    ",
                    params![now, pid],
                )?;
                cleared += 1;
            }
        }
        Ok(cleared)
    }

    // ---------- Duplicate Detection & Merging ----------

    pub fn find_duplicates(&self) -> Result<Vec<DuplicateGroupItem>> {
        let summaries: Vec<PaperSummary> = self
            .list_papers()?
            .into_iter()
            .filter(|p| !p.is_supplement)
            .collect();
        let n = summaries.len();
        if n < 2 {
            return Ok(Vec::new());
        }

        let norm_titles: Vec<String> = summaries.iter().map(|p| norm_title_simple(&p.title)).collect();
        let surnames: Vec<String> = summaries
            .iter()
            .map(|p| {
                let first = p
                    .authors_list
                    .first()
                    .map(String::as_str)
                    .unwrap_or_else(|| p.authors.split(',').next().unwrap_or(""));
                let low = first.to_ascii_lowercase();
                SURNAME_TOK_RE
                    .find_iter(&low)
                    .last()
                    .map(|m| m.as_str().to_string())
                    .unwrap_or_default()
            })
            .collect();

        let mut parent: Vec<usize> = (0..n).collect();
        let mut group_meta: HashMap<usize, (String, f64)> = HashMap::new();

        fn find(parent: &mut [usize], mut x: usize) -> usize {
            while parent[x] != x {
                parent[x] = parent[parent[x]];
                x = parent[x];
            }
            x
        }

        let mut union = |a: usize, b: usize, reason: &str, sim: f64| {
            let ra = find(&mut parent, a);
            let rb = find(&mut parent, b);
            if ra != rb {
                parent[rb] = ra;
                let update = group_meta
                    .get(&ra)
                    .is_none_or(|(_, prev_sim)| sim > *prev_sim);
                if update {
                    group_meta.insert(ra, (reason.to_string(), sim));
                }
            }
        };

        for i in 0..n {
            let pi = &summaries[i];
            let doi_i = pi
                .doi
                .as_deref()
                .map(|d| d.trim().to_ascii_lowercase())
                .unwrap_or_default();
            let ti = &norm_titles[i];

            for j in (i + 1)..n {
                let pj = &summaries[j];
                let doi_j = pj
                    .doi
                    .as_deref()
                    .map(|d| d.trim().to_ascii_lowercase())
                    .unwrap_or_default();
                if !doi_i.is_empty() && !doi_j.is_empty() && doi_i == doi_j {
                    union(i, j, "Matching DOI", 1.0);
                    continue;
                }
                let tj = &norm_titles[j];
                if ti.len() >= 12 && tj.len() >= 12 {
                    if ti == tj {
                        union(i, j, "Identical title", 1.0);
                        continue;
                    }
                    let sim = sequence_similarity(ti, tj);
                    let sim_r = (sim * 1000.0).round() / 1000.0;
                    if sim >= 0.88 {
                        union(i, j, "Very similar title", sim_r);
                    } else if sim >= 0.78
                        && pi.year.is_some()
                        && pi.year == pj.year
                        && !surnames[i].is_empty()
                        && surnames[i] == surnames[j]
                    {
                        union(i, j, "Same author, year & similar title", sim_r);
                    }
                }
            }
        }

        let mut clusters: HashMap<usize, Vec<PaperSummary>> = HashMap::new();
        for (i, p) in summaries.into_iter().enumerate() {
            let root = find(&mut parent, i);
            clusters.entry(root).or_default().push(p);
        }

        let mut groups = Vec::new();
        for (root, mut members) in clusters {
            if members.len() < 2 {
                continue;
            }
            members.sort_by(|a, b| {
                let key = |m: &PaperSummary| {
                    (
                        usize::from(m.has_pdf),
                        usize::from(!is_preprint_summary(m)),
                        usize::from(m.metadata_status == "verified"),
                        m.annotation_count + if m.has_notes { 2 } else { 0 },
                        m.year.unwrap_or(0),
                        m.citation_count.unwrap_or(0),
                        m.abstract_text.len() + if m.doi.is_some() { 50 } else { 0 },
                    )
                };
                key(b).cmp(&key(a))
            });
            let (reason, similarity) = group_meta
                .get(&root)
                .cloned()
                .unwrap_or_else(|| ("Possible duplicate".to_string(), 0.9));
            groups.push(DuplicateGroupItem {
                reason,
                similarity,
                papers: members,
            });
        }
        Ok(groups)
    }

    pub fn merge_duplicates(
        &self,
        keep_paper_id: &str,
        merge_paper_ids: &[String],
    ) -> Result<Option<PaperSummary>> {
        let clean_merge_ids: Vec<String> = merge_paper_ids
            .iter()
            .filter(|pid| !pid.is_empty() && pid.as_str() != keep_paper_id)
            .cloned()
            .collect();
        if clean_merge_ids.is_empty() {
            return self.get_paper(keep_paper_id);
        }

        let now = now_utc_iso();
        let mut transferred_pdf_from: Option<String> = None;
        let mut dup_supp_files_to_remove: Vec<PathBuf> = Vec::new();

        {
            let conn = self.open_connection()?;
            let sql_one = format!("SELECT {SELECT_PAPER_COLS} FROM papers WHERE paper_id = ?1");
            let Some(keep_row) = conn
                .query_row(&sql_one, params![keep_paper_id], read_paper_row)
                .optional()?
            else {
                return Ok(None);
            };

            let mut merge_rows = Vec::new();
            for mpid in &clean_merge_ids {
                if let Some(mr) = conn
                    .query_row(&sql_one, params![mpid], read_paper_row)
                    .optional()?
                {
                    merge_rows.push(mr);
                }
            }
            if merge_rows.is_empty() {
                return self.get_paper(keep_paper_id);
            }

            let mut clauses: Vec<String> = Vec::new();
            let mut vals: Vec<SqlValue> = Vec::new();

            macro_rules! fill_str {
                ($field:ident, $col:expr) => {
                    if keep_row.$field.is_empty() || keep_row.$field == "[]" {
                        for mr in &merge_rows {
                            if !mr.$field.is_empty() && mr.$field != "[]" {
                                clauses.push(format!("{} = ?", $col));
                                vals.push(SqlValue::Text(mr.$field.clone()));
                                break;
                            }
                        }
                    }
                };
            }
            macro_rules! fill_opt_str {
                ($field:ident, $col:expr) => {
                    if keep_row.$field.as_deref().is_none_or(|s| s.is_empty()) {
                        for mr in &merge_rows {
                            if let Some(ref v) = mr.$field
                                && !v.is_empty()
                            {
                                clauses.push(format!("{} = ?", $col));
                                vals.push(SqlValue::Text(v.clone()));
                                break;
                            }
                        }
                    }
                };
            }
            macro_rules! fill_opt_i32 {
                ($field:ident, $col:expr) => {
                    if keep_row.$field.is_none() {
                        for mr in &merge_rows {
                            if let Some(v) = mr.$field {
                                clauses.push(format!("{} = ?", $col));
                                vals.push(SqlValue::Integer(v as i64));
                                break;
                            }
                        }
                    }
                };
            }

            fill_str!(authors, "authors");
            fill_str!(authors_json, "authors_json");
            fill_str!(journal, "journal");
            fill_opt_i32!(year, "year");
            fill_str!(volume, "volume");
            fill_str!(issue, "issue");
            fill_str!(pages, "pages");
            fill_opt_str!(doi, "doi");
            fill_opt_str!(pmid, "pmid");
            fill_opt_str!(pmcid, "pmcid");
            fill_opt_str!(arxiv_id, "arxiv_id");
            fill_str!(abstract_text, "abstract");
            fill_str!(publisher, "publisher");
            fill_str!(url, "url");
            fill_opt_i32!(citation_count, "citation_count");

            // Transfer PDF if kept paper has none and a merged row has an existing PDF
            let keep_has_pdf =
                !keep_row.filepath.is_empty() && Path::new(&keep_row.filepath).is_file();
            if !keep_has_pdf {
                for mr in &merge_rows {
                    if !mr.filepath.is_empty() && Path::new(&mr.filepath).is_file() {
                        clauses.push("filename = ?".into());
                        vals.push(SqlValue::Text(mr.filename.clone()));
                        clauses.push("filepath = ?".into());
                        vals.push(SqlValue::Text(mr.filepath.clone()));
                        clauses.push("page_count = ?".into());
                        vals.push(SqlValue::Integer(mr.page_count as i64));
                        clauses.push("downloaded_at = ?".into());
                        vals.push(SqlValue::Text(if !mr.downloaded_at.is_empty() {
                            mr.downloaded_at.clone()
                        } else {
                            now.clone()
                        }));
                        clauses.push("download_status = 'downloaded'".into());
                        clauses.push("download_error = ''".into());
                        if let Some(ref av) = mr.analysis_version {
                            clauses.push("analysis_version = ?".into());
                            vals.push(SqlValue::Text(av.clone()));
                        }
                        if let Some(ref aj) = mr.analysis_json {
                            clauses.push("analysis_json = ?".into());
                            vals.push(SqlValue::Text(aj.clone()));
                        }
                        transferred_pdf_from = Some(mr.paper_id.clone());
                        break;
                    }
                }
            }

            if !clauses.is_empty() {
                clauses.push("updated_at = ?".into());
                vals.push(SqlValue::Text(now.clone()));
                vals.push(SqlValue::Text(keep_paper_id.to_string()));
                let sql = format!("UPDATE papers SET {} WHERE paper_id = ?", clauses.join(", "));
                conn.execute(&sql, rusqlite::params_from_iter(vals))?;
            }

            // Merge notes, tags, collections, annotations, and reparent supplements
            let mut note_chunks: Vec<String> = Vec::new();
            if let Some(existing_note) = conn
                .query_row(
                    "SELECT content FROM paper_notes WHERE paper_id = ?1",
                    params![keep_paper_id],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
            {
                let trimmed = existing_note.trim();
                if !trimmed.is_empty() {
                    note_chunks.push(trimmed.to_string());
                }
            }

            for mr in &merge_rows {
                let mpid = &mr.paper_id;
                conn.execute(
                    "INSERT OR IGNORE INTO paper_tags (paper_id, tag) SELECT ?1, tag FROM paper_tags WHERE paper_id = ?2",
                    params![keep_paper_id, mpid],
                )?;
                conn.execute(
                    "INSERT OR IGNORE INTO paper_collections (paper_id, collection_id) SELECT ?1, collection_id FROM paper_collections WHERE paper_id = ?2",
                    params![keep_paper_id, mpid],
                )?;
                conn.execute(
                    "UPDATE annotations SET paper_id = ?1 WHERE paper_id = ?2",
                    params![keep_paper_id, mpid],
                )?;
                conn.execute(
                    "UPDATE papers SET parent_paper_id = ?1 WHERE parent_paper_id = ?2",
                    params![keep_paper_id, mpid],
                )?;
                if let Some(mn) = conn
                    .query_row(
                        "SELECT content FROM paper_notes WHERE paper_id = ?1",
                        params![mpid],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()?
                {
                    let trimmed = mn.trim();
                    if !trimmed.is_empty() && !note_chunks.iter().any(|c| c == trimmed) {
                        note_chunks.push(trimmed.to_string());
                    }
                }
            }

            // Deduplicate identical-content supplements now attached to keep_paper_id
            {
                let mut stmt = conn.prepare(
                    "SELECT paper_id, filepath, filename, analysis_json, added_at, updated_at \
                     FROM papers WHERE parent_paper_id = ?1",
                )?;
                let mut supps: Vec<(String, String, String, bool, String)> = stmt
                    .query_map(params![keep_paper_id], |r| {
                        let pid: String = r.get(0)?;
                        let fp: String = r.get::<_, Option<String>>(1)?.unwrap_or_default();
                        let fname: String = r.get::<_, Option<String>>(2)?.unwrap_or_default();
                        let analysis: Option<String> = r.get(3)?;
                        let has_analysis =
                            analysis.as_deref().is_some_and(|s| !s.trim().is_empty());
                        let added_at: String = r.get::<_, Option<String>>(4)?.unwrap_or_default();
                        let updated_at: String =
                            r.get::<_, Option<String>>(5)?.unwrap_or_default();
                        let sort_ts = if !added_at.trim().is_empty() {
                            added_at
                        } else {
                            updated_at
                        };
                        Ok((pid, fp, fname, has_analysis, sort_ts))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;

                supps.sort_by(|a, b| {
                    (!a.3)
                        .cmp(&(!b.3))
                        .then_with(|| a.4.cmp(&b.4))
                        .then_with(|| a.0.cmp(&b.0))
                });

                let mut kept_by_hash: HashMap<[u8; 32], PathBuf> = HashMap::new();
                let mut dup_supp_ids: Vec<String> = Vec::new();

                for (spid, sfp, _sfname, _has_analysis, _ts) in supps {
                    if sfp.trim().is_empty() {
                        continue;
                    }
                    let spath = PathBuf::from(&sfp);
                    let Some(hash) = sha256_file_bytes(&spath) else {
                        continue;
                    };
                    if let Some(kept_path) = kept_by_hash.get(&hash) {
                        dup_supp_ids.push(spid);
                        let kept_canon =
                            fs::canonicalize(kept_path).unwrap_or_else(|_| kept_path.clone());
                        let dup_canon =
                            fs::canonicalize(&spath).unwrap_or_else(|_| spath.clone());
                        if kept_canon.to_string_lossy().to_ascii_lowercase()
                            != dup_canon.to_string_lossy().to_ascii_lowercase()
                        {
                            dup_supp_files_to_remove.push(spath);
                        }
                    } else {
                        kept_by_hash.insert(hash, spath);
                    }
                }

                for dup_id in &dup_supp_ids {
                    for tbl in [
                        "paper_tags",
                        "paper_collections",
                        "annotations",
                        "paper_notes",
                        "manual_panel_overrides",
                        "paper_fulltext",
                        "paper_fulltext_fts",
                        "papers",
                    ] {
                        conn.execute(
                            &format!("DELETE FROM {tbl} WHERE paper_id = ?1"),
                            params![dup_id],
                        )?;
                    }
                }
            }

            if !note_chunks.is_empty() {
                let merged_note = note_chunks.join("\n\n---\n\n");
                conn.execute(
                    "
                    INSERT INTO paper_notes (paper_id, content, updated_at) VALUES (?1, ?2, ?3)
                    ON CONFLICT(paper_id) DO UPDATE SET content = excluded.content, updated_at = excluded.updated_at
                    ",
                    params![keep_paper_id, merged_note, now],
                )?;
            }

            // Clear filepath on transferred row before deleting so its PDF stays on disk!
            if let Some(ref src_pid) = transferred_pdf_from {
                conn.execute(
                    "UPDATE papers SET filepath = '', filename = '' WHERE paper_id = ?1",
                    params![src_pid],
                )?;
            }
        }

        // Delete redundant merged rows (supplements were already reparented to keep_paper_id!)
        for mpid in &clean_merge_ids {
            self.delete_paper(mpid, true)?;
        }

        if !dup_supp_files_to_remove.is_empty() {
            let empty_exclude = HashSet::new();
            for dup_path in &dup_supp_files_to_remove {
                self.safe_unlink_pdf(&dup_path.to_string_lossy(), &empty_exclude);
            }
        }

        self.get_paper(keep_paper_id)
    }

    pub fn promote_supplement_to_main(
        &self,
        parent_paper_id: &str,
        supp_paper_id: &str,
    ) -> Result<Option<PaperSummary>> {
        let now = now_utc_iso();
        {
            let conn = self.open_connection()?;
            let sql_one = format!("SELECT {SELECT_PAPER_COLS} FROM papers WHERE paper_id = ?1");
            let Some(parent) = conn
                .query_row(&sql_one, params![parent_paper_id], read_paper_row)
                .optional()?
            else {
                return Ok(None);
            };
            let Some(supp) = conn
                .query_row(&sql_one, params![supp_paper_id], read_paper_row)
                .optional()?
            else {
                return Ok(None);
            };
            if supp.parent_paper_id.as_deref() != Some(parent_paper_id)
                || supp.filepath.is_empty()
                || !Path::new(&supp.filepath).is_file()
            {
                return Ok(None);
            }

            let old_main_exists =
                !parent.filepath.is_empty() && Path::new(&parent.filepath).is_file();
            let dl_ts = if !supp.downloaded_at.is_empty() {
                supp.downloaded_at.clone()
            } else {
                now.clone()
            };

            conn.execute(
                "
                UPDATE papers
                SET filename = ?1, filepath = ?2, page_count = ?3,
                    download_status = 'downloaded', download_error = '',
                    downloaded_at = ?4,
                    analysis_version = NULL, analysis_json = NULL, updated_at = ?5
                WHERE paper_id = ?6
                ",
                params![
                    supp.filename,
                    supp.filepath,
                    supp.page_count as i64,
                    dl_ts,
                    now,
                    parent_paper_id
                ],
            )?;
            for tbl in ["manual_panel_overrides", "paper_fulltext", "paper_fulltext_fts"] {
                conn.execute(
                    &format!("DELETE FROM {tbl} WHERE paper_id = ?1"),
                    params![parent_paper_id],
                )?;
            }

            if old_main_exists {
                let supp_title = format!(
                    "Supplementary — {}",
                    if !parent.title.is_empty() {
                        &parent.title
                    } else {
                        &parent.filename
                    }
                );
                conn.execute(
                    "
                    UPDATE papers
                    SET filename = ?1, filepath = ?2, page_count = ?3,
                        title = ?4, is_supplement = 1, parent_paper_id = ?5,
                        analysis_version = NULL, analysis_json = NULL, updated_at = ?6
                    WHERE paper_id = ?7
                    ",
                    params![
                        parent.filename,
                        parent.filepath,
                        parent.page_count as i64,
                        supp_title,
                        parent_paper_id,
                        now,
                        supp_paper_id
                    ],
                )?;
                for tbl in ["manual_panel_overrides", "paper_fulltext", "paper_fulltext_fts"] {
                    conn.execute(
                        &format!("DELETE FROM {tbl} WHERE paper_id = ?1"),
                        params![supp_paper_id],
                    )?;
                }
            } else {
                for tbl in [
                    "paper_tags",
                    "paper_collections",
                    "annotations",
                    "paper_notes",
                    "manual_panel_overrides",
                    "paper_fulltext",
                    "paper_fulltext_fts",
                    "papers",
                ] {
                    conn.execute(
                        &format!("DELETE FROM {tbl} WHERE paper_id = ?1"),
                        params![supp_paper_id],
                    )?;
                }
            }
        }
        self.get_paper(parent_paper_id)
    }

    // ---------- Bulk Actions ----------

    pub fn bulk_action(
        &self,
        paper_ids: &[String],
        action: &str,
        value: Option<&str>,
    ) -> Result<BulkActionResult> {
        let mut affected = 0usize;
        let mut deleted_paper_ids = Vec::new();

        for pid in paper_ids {
            if pid.trim().is_empty() {
                continue;
            }
            let Some(summary) = self.get_paper(pid)? else {
                continue;
            };
            match action {
                "delete" => {
                    let deleted = self.delete_paper(pid, true)?;
                    deleted_paper_ids.extend(deleted);
                    affected += 1;
                }
                "mark_read" => {
                    self.update_paper_status(pid, Some(true), None)?;
                    affected += 1;
                }
                "mark_unread" => {
                    self.update_paper_status(pid, Some(false), None)?;
                    affected += 1;
                }
                "star" => {
                    self.update_paper_status(pid, None, Some(true))?;
                    affected += 1;
                }
                "unstar" => {
                    self.update_paper_status(pid, None, Some(false))?;
                    affected += 1;
                }
                "add_tag" => {
                    if let Some(tag) = value.map(str::trim).filter(|s| !s.is_empty()) {
                        let mut tags = summary.tags.clone();
                        if !tags.iter().any(|t| t.eq_ignore_ascii_case(tag)) {
                            tags.push(tag.to_string());
                            self.set_paper_tags(pid, &tags)?;
                        }
                        affected += 1;
                    }
                }
                "remove_tag" => {
                    if let Some(tag) = value.map(str::trim).filter(|s| !s.is_empty()) {
                        let tags: Vec<String> = summary
                            .tags
                            .into_iter()
                            .filter(|t| !t.eq_ignore_ascii_case(tag))
                            .collect();
                        self.set_paper_tags(pid, &tags)?;
                        affected += 1;
                    }
                }
                "add_collection" => {
                    if let Some(cid) = value.map(str::trim).filter(|s| !s.is_empty()) {
                        let mut cols = summary.collection_ids.clone();
                        if !cols.iter().any(|c| c == cid) {
                            cols.push(cid.to_string());
                            self.set_paper_collections(pid, &cols)?;
                        }
                        affected += 1;
                    }
                }
                "remove_collection" => {
                    if let Some(cid) = value.map(str::trim).filter(|s| !s.is_empty()) {
                        let cols: Vec<String> = summary
                            .collection_ids
                            .into_iter()
                            .filter(|c| c != cid)
                            .collect();
                        self.set_paper_collections(pid, &cols)?;
                        affected += 1;
                    }
                }
                _ => {}
            }
        }

        Ok(BulkActionResult {
            affected,
            deleted_paper_ids,
        })
    }
}

/// UTF-8 safe snippet extractor (handles arbitrary Unicode case-folding without panics).
fn extract_snippet(text: &str, q_low: &str, terms: &[String], radius: usize) -> (String, usize) {
    if text.is_empty() {
        return (String::new(), 0);
    }
    let low = text.to_lowercase();
    let (pos_low, needle) = if let Some(p) = low.find(q_low) {
        (Some(p), q_low)
    } else {
        let mut best: Option<(usize, &str)> = None;
        for t in terms {
            if let Some(p) = low.find(t.as_str())
                && best.is_none_or(|(bp, _)| p < bp)
            {
                best = Some((p, t.as_str()));
            }
        }
        match best {
            Some((p, n)) => (Some(p), n),
            None => (None, q_low),
        }
    };

    let Some(pos_in_low) = pos_low else {
        return (String::new(), 0);
    };

    let cnt = if low.contains(q_low) {
        low.matches(q_low).count()
    } else {
        terms.iter().map(|t| low.matches(t.as_str()).count()).sum()
    };

    // Map position safely into char indices of `text`
    let text_chars: Vec<char> = text.chars().collect();
    let char_pos = low[..pos_in_low].chars().count().min(text_chars.len());
    let needle_chars = needle.chars().count();

    let mut start = char_pos.saturating_sub(radius);
    let mut end = (char_pos + needle_chars + radius).min(text_chars.len());

    if start > 0
        && let Some(rel_sp) = text_chars[start..char_pos].iter().position(|&c| c == ' ')
    {
        start += rel_sp + 1;
    }
    let after_needle = (char_pos + needle_chars).min(end);
    if end < text_chars.len()
        && let Some(rel_sp) = text_chars[after_needle..end].iter().rposition(|&c| c == ' ')
    {
        end = after_needle + rel_sp;
    }

    let raw_slice: String = text_chars[start..end].iter().collect();
    let mut snip = MULTI_WS_RE.replace_all(&raw_slice, " ").trim().to_string();
    if start > 0 {
        snip = format!("…{snip}");
    }
    if end < text_chars.len() {
        snip.push('…');
    }
    (snip, cnt.max(1))
}

fn is_preprint_summary(m: &PaperSummary) -> bool {
    let doi_raw = m.doi.as_deref().unwrap_or("").trim();
    let doi = clean_doi(doi_raw)
        .unwrap_or_else(|| doi_raw.to_string())
        .to_ascii_lowercase();
    if doi.starts_with("10.1101/")
        || doi.starts_with("10.64898/")
        || doi.starts_with("10.21203/")
        || doi.starts_with("10.48550/arxiv")
        || doi.starts_with("10.20944/preprints")
        || doi.starts_with("10.31219/")
    {
        return true;
    }
    let journal = m.journal.trim().to_ascii_lowercase();
    journal.contains("biorxiv")
        || journal.contains("medrxiv")
        || journal.contains("arxiv")
        || journal.contains("research square")
        || journal.contains("preprints")
        || journal.contains("ssrn")
}

#[cfg(test)]
mod supplement_dedup_tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_auto_check_duplicates_default_and_persistence() {
        assert!(AppSettingsData::default().auto_check_duplicates);
        let parsed: AppSettingsData = serde_json::from_str("{}").expect("deserialize empty json");
        assert!(parsed.auto_check_duplicates);

        let tmp = tempdir().expect("tempdir");
        let db = Database::open(tmp.path().join("litreader.db")).expect("open db");

        let initial = db.get_settings().expect("get initial settings");
        assert!(initial.auto_check_duplicates);

        let mut updated = initial.clone();
        updated.auto_check_duplicates = false;
        let saved_off = db.save_settings(&updated, None).expect("save false");
        assert!(!saved_off.auto_check_duplicates);
        assert!(!db.get_settings().expect("reload false").auto_check_duplicates);

        updated.auto_check_duplicates = true;
        let saved_on = db.save_settings(&updated, None).expect("save true");
        assert!(saved_on.auto_check_duplicates);
        assert!(db.get_settings().expect("reload true").auto_check_duplicates);
    }

    #[test]
    fn test_find_duplicates_ranks_peer_reviewed_above_preprint() {
        let tmp = tempdir().expect("tempdir");
        let pdfs_dir = tmp.path().join("pdfs");
        fs::create_dir_all(&pdfs_dir).expect("mkdir pdfs");
        let db = Database::open(tmp.path().join("litreader.db")).expect("open db");

        let pre_path = pdfs_dir.join("preprint.pdf");
        let pub_path = pdfs_dir.join("published.pdf");
        fs::write(&pre_path, b"%PDF-1.4\n% preprint\n%%EOF\n").expect("write preprint");
        fs::write(&pub_path, b"%PDF-1.4\n% published\n%%EOF\n").expect("write published");

        let pre_id = compute_paper_id(&pre_path).expect("pre_id");
        let pub_id = compute_paper_id(&pub_path).expect("pub_id");

        let pre_meta = MetadataUpdate {
            title: Some("Spatial transcriptomics of human cortical organoids".to_string()),
            authors: Some("Jane Doe, John Smith".to_string()),
            journal: Some("bioRxiv".to_string()),
            year: Some(2025),
            doi: Some("10.1101/2025.02.14.638001".to_string()),
            abstract_text: Some(
                "Very long detailed preprint abstract with lots of text to ensure peer-reviewed ranking wins over abstract length."
                    .to_string(),
            ),
            metadata_status: Some("verified".to_string()),
            ..Default::default()
        };
        let pub_meta = MetadataUpdate {
            title: Some("Spatial transcriptomics of human cortical organoids".to_string()),
            authors: Some("Jane Doe, John Smith".to_string()),
            journal: Some("Nature Genetics".to_string()),
            year: Some(2026),
            doi: Some("10.1038/s41588-026-01999-1".to_string()),
            abstract_text: Some("Short abstract.".to_string()),
            metadata_status: Some("verified".to_string()),
            ..Default::default()
        };

        db.upsert_paper_record(&pre_id, "preprint.pdf", &pre_path, 12, false, None, Some(&pre_meta))
            .expect("insert preprint");
        db.upsert_paper_record(&pub_id, "published.pdf", &pub_path, 14, false, None, Some(&pub_meta))
            .expect("insert published");

        let groups = db.find_duplicates().expect("find duplicates");
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].papers.len(), 2);
        assert_eq!(groups[0].papers[0].paper_id, pub_id);
        assert_eq!(groups[0].papers[1].paper_id, pre_id);
    }

    #[test]
    fn test_find_duplicate_supplement_by_hash_across_filenames() {
        let tmp = tempdir().expect("tempdir");
        let pdfs_dir = tmp.path().join("pdfs");
        fs::create_dir_all(&pdfs_dir).expect("mkdir pdfs");
        let db = Database::open(tmp.path().join("litreader.db")).expect("open db");

        let main_bytes = b"%PDF-1.4\n1 0 obj << /Type /Page /Contents (Main) >> endobj\n%%EOF\n";
        let supp_bytes = b"%PDF-1.4\n1 0 obj << /Type /Page /Contents (Supp1) >> endobj\n%%EOF\n";
        let other_bytes = b"%PDF-1.4\n1 0 obj << /Type /Page /Contents (Supp2) >> endobj\n%%EOF\n";

        let main_path = pdfs_dir.join("Author_2026_Main.pdf");
        let renamed_supp_path = pdfs_dir.join("Author_2026_supp1.pdf");
        let media_copy_path = tmp.path().join("media-1.pdf");
        fs::write(&main_path, main_bytes).expect("write main");
        fs::write(&renamed_supp_path, supp_bytes).expect("write renamed supp");
        fs::write(&media_copy_path, supp_bytes).expect("write media copy");

        let main_id = compute_paper_id(&main_path).expect("main_id");
        let supp_id = compute_paper_id(&renamed_supp_path).expect("supp_id");

        db.upsert_paper_record(&main_id, "Author_2026_Main.pdf", &main_path, 8, false, None, None)
            .expect("insert main");
        db.upsert_paper_record(
            &supp_id,
            "Author_2026_supp1.pdf",
            &renamed_supp_path,
            4,
            true,
            Some(&main_id),
            None,
        )
        .expect("insert supp");

        assert_eq!(
            sha256_file_bytes(&media_copy_path),
            Some(sha256_bytes(supp_bytes))
        );
        let media_bytes = fs::read(&media_copy_path).expect("read media copy");
        assert_eq!(
            db.find_duplicate_supplement_by_hash(&main_id, &media_bytes, &pdfs_dir)
                .expect("check renamed duplicate"),
            Some(supp_id)
        );
        assert_eq!(
            db.find_duplicate_supplement_by_hash(&main_id, main_bytes, &pdfs_dir)
                .expect("check main pdf collision"),
            Some(main_id.clone())
        );
        assert_eq!(
            db.find_duplicate_supplement_by_hash(&main_id, other_bytes, &pdfs_dir)
                .expect("check distinct supp"),
            None
        );
    }

    #[test]
    fn test_merge_duplicates_collapses_identical_supplements() {
        let tmp = tempdir().expect("tempdir");
        let pdfs_dir = tmp.path().join("pdfs");
        fs::create_dir_all(&pdfs_dir).expect("mkdir pdfs");
        let db = Database::open(tmp.path().join("litreader.db")).expect("open db");

        let pub_path = pdfs_dir.join("Author_2026_Published.pdf");
        let pre_path = pdfs_dir.join("Author_2025_Preprint.pdf");
        let supp_keep_path = pdfs_dir.join("Author_2026_supp1.pdf");
        let supp_dup_path = pdfs_dir.join("media-1.pdf");
        let supp_unique_path = pdfs_dir.join("media-2.pdf");

        let identical_supp_bytes =
            b"%PDF-1.4\n1 0 obj << /Type /Page /Contents (IdenticalSupp) >> endobj\n%%EOF\n";
        let unique_supp_bytes =
            b"%PDF-1.4\n1 0 obj << /Type /Page /Contents (UniqueSupp) >> endobj\n%%EOF\n";

        fs::write(&pub_path, b"%PDF-1.4\n% published main\n%%EOF\n").expect("write pub");
        fs::write(&pre_path, b"%PDF-1.4\n% preprint main\n%%EOF\n").expect("write pre");
        fs::write(&supp_keep_path, identical_supp_bytes).expect("write supp keep");
        fs::write(&supp_dup_path, identical_supp_bytes).expect("write supp dup");
        fs::write(&supp_unique_path, unique_supp_bytes).expect("write supp unique");

        let pub_id = compute_paper_id(&pub_path).expect("pub_id");
        let pre_id = compute_paper_id(&pre_path).expect("pre_id");
        let supp_keep_id = compute_paper_id(&supp_keep_path).expect("supp_keep_id");
        let supp_dup_id = compute_paper_id(&supp_dup_path).expect("supp_dup_id");
        let supp_unique_id = compute_paper_id(&supp_unique_path).expect("supp_unique_id");
        assert_ne!(supp_keep_id, supp_dup_id);

        db.upsert_paper_record(&pub_id, "Author_2026_Published.pdf", &pub_path, 10, false, None, None)
            .expect("insert pub");
        db.upsert_paper_record(&pre_id, "Author_2025_Preprint.pdf", &pre_path, 10, false, None, None)
            .expect("insert pre");
        db.upsert_paper_record(
            &supp_keep_id,
            "Author_2026_supp1.pdf",
            &supp_keep_path,
            3,
            true,
            Some(&pub_id),
            None,
        )
        .expect("insert supp_keep");
        db.upsert_paper_record(
            &supp_dup_id,
            "media-1.pdf",
            &supp_dup_path,
            3,
            true,
            Some(&pre_id),
            None,
        )
        .expect("insert supp_dup");
        db.upsert_paper_record(
            &supp_unique_id,
            "media-2.pdf",
            &supp_unique_path,
            5,
            true,
            Some(&pre_id),
            None,
        )
        .expect("insert supp_unique");

        // Mark supp_keep_id as analyzed so it is deterministically preferred over supp_dup_id
        let analysis = PaperAnalysis {
            paper_id: supp_keep_id.clone(),
            filename: "Author_2026_supp1.pdf".to_string(),
            page_count: 3,
            is_supplement: true,
            parent_paper_id: Some(pub_id.clone()),
            analysis_version: ANALYSIS_VERSION.to_string(),
            ..Default::default()
        };
        db.save_analysis(&analysis).expect("save supp analysis");

        let merged = db
            .merge_duplicates(&pub_id, std::slice::from_ref(&pre_id))
            .expect("merge_duplicates")
            .expect("kept paper exists");

        assert_eq!(merged.supplement_ids.len(), 2);
        assert!(merged.supplement_ids.contains(&supp_keep_id));
        assert!(merged.supplement_ids.contains(&supp_unique_id));
        assert!(!merged.supplement_ids.contains(&supp_dup_id));
        assert!(supp_keep_path.is_file());
        assert!(!supp_dup_path.is_file());
        assert!(supp_unique_path.is_file());
    }

    #[test]
    fn test_mouse_scroll_settings_default_persistence_and_clamping() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db = Database::open(&tmp.path().join("litreader.db")).expect("open db");

        let defaults = db.get_settings().expect("get default settings");
        assert!((defaults.mouse_scroll_speed - 1.0).abs() < 1e-5);
        assert!(defaults.smooth_mouse_scroll);

        // Deserializing legacy JSON without the new keys preserves defaults
        let legacy: AppSettingsData = serde_json::from_str("{}").expect("legacy serde");
        assert!((legacy.mouse_scroll_speed - 1.0).abs() < 1e-5);
        assert!(legacy.smooth_mouse_scroll);

        // Save custom values and verify round-trip
        let mut custom = defaults;
        custom.mouse_scroll_speed = 2.35;
        custom.smooth_mouse_scroll = false;
        let saved = db.save_settings(&custom, None).expect("save custom");
        assert!((saved.mouse_scroll_speed - 2.35).abs() < 1e-5);
        assert!(!saved.smooth_mouse_scroll);

        // Out-of-bounds values clamp cleanly on save/load
        custom.mouse_scroll_speed = 99.0;
        let clamped_hi = db.save_settings(&custom, None).expect("save hi");
        assert!(
            (clamped_hi.mouse_scroll_speed - crate::models::MAX_MOUSE_SCROLL_SPEED).abs() < 1e-5
        );

        custom.mouse_scroll_speed = 0.01;
        let clamped_lo = db.save_settings(&custom, None).expect("save lo");
        assert!(
            (clamped_lo.mouse_scroll_speed - crate::models::MIN_MOUSE_SCROLL_SPEED).abs() < 1e-5
        );
    }
}
