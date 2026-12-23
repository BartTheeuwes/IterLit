use crate::{
    BridgeEvent, BridgeState, WordDocClusterMeta, WordDocMeta, WordDocSnapshot, WordPickerMode,
    WordPickerRequest, WordPickerResolution, WordSidebarCommand, WordVbaSession, tls,
};
use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Multipart, Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use base64::Engine as _;
use lit_core::citation_styles::{
    format_document_citations, get_paper_authors, install_csl_style, list_styles_with_dir,
    match_legacy_csl_items, paper_to_csl_json, remove_installed_csl_style, search_csl_catalog,
    short_authors_display,
};
use lit_core::models::{PaperSummary, WordCitationCluster, WordFormatRequest};
use lit_core::word_docx::{
    create_litreader_starter_docx, enable_litreader_in_docx, get_normal_template_status,
    install_litreader_in_normal_template, remove_litreader_from_normal_template,
};
use lit_core::word_setup::{
    get_global_word_plugin_status, install_global_word_plugin, remove_global_word_plugin,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use tokio::sync::Notify;
use uuid::Uuid;

pub fn router() -> Router<Arc<BridgeState>> {
    Router::new()
        .route("/api/word/styles", get(word_styles))
        .route("/api/word/styles/catalog", get(word_styles_catalog))
        .route("/api/word/styles/install", post(word_styles_install))
        .route("/api/word/styles/remove", post(word_styles_remove))
        .route("/api/word/papers", get(word_papers))
        .route("/api/word/format", post(word_format))
        .route("/api/word/match-legacy", post(word_match_legacy))
        .route("/api/word/https-status", get(word_https_status))
        .route("/api/word/start-https", post(word_start_https))
        .route(
            "/api/word/global-plugin-status",
            get(word_global_plugin_status),
        )
        .route(
            "/api/word/install-global-plugin",
            post(word_install_global_plugin),
        )
        .route(
            "/api/word/remove-global-plugin",
            post(word_remove_global_plugin),
        )
        .route("/api/word/vba/start", post(word_vba_start))
        .route("/api/word/vba/poll", get(word_vba_poll))
        .route("/api/word/vba/sidebar", post(word_vba_sidebar))
        .route("/api/word/vba/execute-op", post(word_vba_execute_op))
        .route(
            "/api/word/install-normal-template",
            post(word_install_normal_template),
        )
        .route(
            "/api/word/remove-normal-template",
            post(word_remove_normal_template),
        )
        .route("/api/word/open-in-iterlit", post(word_open_in_litreader))
        .route("/api/word/open-in-litreader", post(word_open_in_litreader))
        .route("/api/word/focus-document", post(word_focus_document))
        .route("/api/word/open-starter-doc", post(word_open_starter_doc))
        .route("/api/word/enable-docx-path", post(word_enable_docx_path))
        .route(
            "/api/word/enable-docx-upload",
            post(word_enable_docx_upload),
        )
}

#[derive(Debug)]
struct ApiError {
    status: StatusCode,
    detail: String,
}

impl ApiError {
    fn bad_request(msg: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            detail: msg.into(),
        }
    }

    fn not_found(msg: impl Into<String>) -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            detail: msg.into(),
        }
    }

    fn conflict(msg: impl Into<String>) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            detail: msg.into(),
        }
    }

    fn internal(msg: impl Into<String>) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            detail: msg.into(),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(json!({ "detail": self.detail }))).into_response()
    }
}

#[derive(Debug, Deserialize, Default)]
struct WordStylesQuery {
    #[serde(default)]
    q: String,
}

#[derive(Debug, Deserialize, Default)]
struct WordCatalogQuery {
    #[serde(default)]
    q: String,
    #[serde(default = "default_catalog_limit")]
    limit: usize,
    #[serde(default)]
    refresh: bool,
}

fn default_catalog_limit() -> usize {
    40
}

#[derive(Debug, Deserialize, Default)]
struct WordStyleIdPayload {
    #[serde(default)]
    style_id: String,
}

#[derive(Debug, Deserialize, Default)]
struct WordPapersQuery {
    #[serde(default)]
    q: String,
    collection_id: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
struct WordMatchLegacyPayload {
    #[serde(default)]
    items: Vec<Value>,
    #[serde(default)]
    import_missing: bool,
}

#[derive(Debug, Deserialize, Default)]
struct InstallNormalTemplatePayload {
    #[serde(default)]
    auto_open: bool,
}

#[derive(Debug, Deserialize, Default)]
struct OpenInLitReaderPayload {
    #[serde(default)]
    paper_id: String,
}

#[derive(Debug, Deserialize)]
struct EnableDocxPathPayload {
    #[serde(default)]
    path: String,
    #[serde(default = "default_true")]
    open_in_word: bool,
}

fn default_true() -> bool {
    true
}

fn word_paper_card(p: &PaperSummary) -> Value {
    let short_authors = short_authors_display(p);
    let first_family = get_paper_authors(p)
        .into_iter()
        .next()
        .map(|a| a.family)
        .unwrap_or_default();
    let title = if !p.title.is_empty() {
        p.title.as_str()
    } else if !p.filename.is_empty() {
        p.filename.as_str()
    } else {
        "Untitled"
    };
    json!({
        "paper_id": p.paper_id,
        "title": title,
        "authors": p.authors,
        "authors_list": p.authors_list,
        "short_authors": short_authors,
        "first_author_family": first_family,
        "journal": p.journal,
        "year": p.year,
        "volume": p.volume,
        "issue": p.issue,
        "pages": p.pages,
        "doi": p.doi.clone().unwrap_or_default(),
        "has_pdf": p.has_pdf,
        "is_retracted": p.is_retracted,
        "retraction_note": p.retraction_note,
        "collections": p.collection_ids,
        "tags": p.tags,
        "csl_json": paper_to_csl_json(p),
    })
}

async fn word_styles(
    State(state): State<Arc<BridgeState>>,
    Query(query): Query<WordStylesQuery>,
) -> Json<Value> {
    let styles_dir = state.paths.styles_dir.clone();
    let q = query.q.trim().to_ascii_lowercase();
    let styles = tokio::task::spawn_blocking(move || {
        let mut all = list_styles_with_dir(Some(&styles_dir));
        if !q.is_empty() {
            let tokens: Vec<&str> = q.split_whitespace().collect();
            all.retain(|s| {
                let hay = format!("{} {} {}", s.name, s.id, s.category).to_ascii_lowercase();
                tokens.iter().all(|t| hay.contains(t))
            });
        }
        all
    })
    .await
    .unwrap_or_default();
    let total = styles.len();
    Json(json!({ "styles": styles, "total": total }))
}

async fn word_styles_catalog(
    State(state): State<Arc<BridgeState>>,
    Query(query): Query<WordCatalogQuery>,
) -> Result<Json<Value>, ApiError> {
    let styles_dir = state.paths.styles_dir.clone();
    let q = query.q;
    let limit = query.limit.clamp(1, 100);
    let refresh = query.refresh;
    let entries = tokio::task::spawn_blocking(move || {
        search_csl_catalog(&styles_dir, &q, limit, refresh)
    })
    .await
    .map_err(|e| ApiError::internal(format!("Task join error: {e}")))?
    .map_err(|e| ApiError::internal(format!("Could not search CSL repository: {e}")))?;
    let total = entries.len();
    Ok(Json(json!({ "entries": entries, "total": total })))
}

async fn word_styles_install(
    State(state): State<Arc<BridgeState>>,
    Json(payload): Json<WordStyleIdPayload>,
) -> Result<Json<Value>, ApiError> {
    let style_id = payload.style_id.trim().to_string();
    if style_id.is_empty() {
        return Err(ApiError::bad_request("Missing style_id"));
    }
    let styles_dir = state.paths.styles_dir.clone();
    let (installed, all_styles) = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
        let info = install_csl_style(&styles_dir, &style_id)?;
        let all = list_styles_with_dir(Some(&styles_dir));
        Ok((info, all))
    })
    .await
    .map_err(|e| ApiError::internal(format!("Task join error: {e}")))?
    .map_err(|e| ApiError::bad_request(format!("{e}")))?;

    Ok(Json(json!({
        "status": "ok",
        "style": installed,
        "styles": all_styles,
    })))
}

async fn word_styles_remove(
    State(state): State<Arc<BridgeState>>,
    Json(payload): Json<WordStyleIdPayload>,
) -> Result<Json<Value>, ApiError> {
    let style_id = payload.style_id.trim().to_string();
    if style_id.is_empty() {
        return Err(ApiError::bad_request("Missing style_id"));
    }
    let styles_dir = state.paths.styles_dir.clone();
    let (removed, all_styles) = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
        let ok = remove_installed_csl_style(&styles_dir, &style_id)?;
        let all = list_styles_with_dir(Some(&styles_dir));
        Ok((ok, all))
    })
    .await
    .map_err(|e| ApiError::internal(format!("Task join error: {e}")))?
    .map_err(|e| ApiError::internal(format!("{e}")))?;

    Ok(Json(json!({
        "status": "ok",
        "removed": removed,
        "styles": all_styles,
    })))
}

async fn word_papers(
    State(state): State<Arc<BridgeState>>,
    Query(query): Query<WordPapersQuery>,
) -> Result<Json<Value>, ApiError> {
    let all_papers = state
        .db
        .list_papers()
        .map_err(|e| ApiError::internal(format!("Failed to list papers: {e}")))?;

    let col_filter = query
        .collection_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let mut papers: Vec<PaperSummary> = all_papers
        .into_iter()
        .filter(|p| !p.is_supplement)
        .filter(|p| match col_filter {
            Some(cid) => p.collection_ids.iter().any(|c| c == cid),
            None => true,
        })
        .collect();

    let q_clean = query.q.trim();
    if !q_clean.is_empty() {
        let hits = state
            .db
            .search_papers_ranked(q_clean)
            .unwrap_or_default();
        let ql = q_clean.to_lowercase();
        let mut matched: Vec<(f64, i32, String, PaperSummary)> = Vec::new();

        for p in papers {
            if let Some(hit) = hits.get(&p.paper_id) {
                matched.push((
                    -hit.score,
                    -p.year.unwrap_or(0),
                    p.title.to_lowercase(),
                    p,
                ));
            } else {
                let hay = format!(
                    "{} {} {} {} {} {} {}",
                    p.title,
                    p.authors,
                    p.authors_list.join(" "),
                    p.journal,
                    p.year.map(|y| y.to_string()).unwrap_or_default(),
                    p.doi.as_deref().unwrap_or(""),
                    p.tags.join(" "),
                )
                .to_lowercase();
                if hay.contains(&ql) {
                    matched.push((-50.0, -p.year.unwrap_or(0), p.title.to_lowercase(), p));
                }
            }
        }

        matched.sort_by(|a, b| {
            a.0.total_cmp(&b.0)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.2.cmp(&b.2))
        });
        papers = matched.into_iter().map(|(_, _, _, p)| p).collect();
    } else {
        papers.sort_by(|a, b| {
            b.year
                .unwrap_or(0)
                .cmp(&a.year.unwrap_or(0))
                .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
        });
    }

    let collections = state
        .db
        .list_collections()
        .map_err(|e| ApiError::internal(format!("Failed to list collections: {e}")))?;

    let cards: Vec<Value> = papers.iter().map(word_paper_card).collect();
    let total = cards.len();

    Ok(Json(json!({
        "papers": cards,
        "collections": collections,
        "total": total,
    })))
}

async fn word_format(
    State(state): State<Arc<BridgeState>>,
    Json(req): Json<WordFormatRequest>,
) -> Result<Json<Value>, ApiError> {
    let all_papers = state
        .db
        .list_papers()
        .map_err(|e| ApiError::internal(format!("Failed to list papers: {e}")))?;

    let papers_by_id: HashMap<String, PaperSummary> = all_papers
        .into_iter()
        .filter(|p| !p.is_supplement)
        .map(|p| (p.paper_id.clone(), p))
        .collect();

    let formatted = format_document_citations(&papers_by_id, &req.style_id, &req.clusters);
    Ok(Json(
        serde_json::to_value(formatted).map_err(|e| ApiError::internal(e.to_string()))?,
    ))
}

async fn word_match_legacy(
    State(state): State<Arc<BridgeState>>,
    Json(req): Json<WordMatchLegacyPayload>,
) -> Result<Json<Value>, ApiError> {
    let matches = match_legacy_csl_items(&state.db, &req.items, req.import_missing)
        .map_err(|e| ApiError::internal(format!("Legacy citation matching failed: {e}")))?;

    let matches_val =
        serde_json::to_value(&matches).map_err(|e| ApiError::internal(e.to_string()))?;

    let mut matched_count = 0usize;
    let mut imported_count = 0usize;
    let mut total = 0usize;

    if let Some(arr) = matches_val.as_array() {
        total = arr.len();
        for item in arr {
            if item
                .get("matched_paper_id")
                .and_then(|v| v.as_str())
                .is_some_and(|s| !s.is_empty())
            {
                matched_count += 1;
            }
            if item
                .get("imported")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
            {
                imported_count += 1;
            }
        }
    }

    if imported_count > 0 {
        let _ = state.events_tx.send(BridgeEvent::LibraryChanged {
            reason: "word_import".to_string(),
        });
    }

    Ok(Json(json!({
        "matches": matches_val,
        "matched_count": matched_count,
        "imported_count": imported_count,
        "unmatched_count": total.saturating_sub(matched_count),
        "auto_download_queued": 0,
    })))
}

fn build_https_status_json(state: &BridgeState) -> Value {
    let (cert_file, _key_file) = tls::cert_paths(&state.paths.certs_dir);
    let cert_exists = tls::certs_exist(&state.paths.certs_dir);
    let https_running = state.https_running.load(Ordering::SeqCst);
    let https_port = state.https_port;
    let manifest_file = state.paths.word_addin_dir.join("manifest.xml");
    let normal_template = get_normal_template_status();

    json!({
        "https_running": https_running,
        "https_port": https_port,
        "cert_exists": cert_exists,
        "certs_exist": cert_exists,
        "https_url": format!("https://localhost:{https_port}"),
        "taskpane_https_url": format!("https://localhost:{https_port}/word-addin/taskpane.html"),
        "preview_http_url": "/word-addin/taskpane.html",
        "cert_path": cert_file.to_string_lossy(),
        "manifest_path": manifest_file.to_string_lossy(),
        "manifest_exists": manifest_file.is_file(),
        "word_addin_dir": state.paths.word_addin_dir.to_string_lossy(),
        "last_error": tls::last_https_error(),
        "normal_template": &normal_template,
        "normal_template_path": normal_template.normal_template_path,
        "normal_template_exists": normal_template.normal_template_exists,
        "normal_template_installed": normal_template.normal_template_installed,
        "normal_template_has_backup": normal_template.normal_template_has_backup,
        "word_running": normal_template.word_running,
    })
}

async fn word_https_status(State(state): State<Arc<BridgeState>>) -> Json<Value> {
    let st = tokio::task::spawn_blocking(move || build_https_status_json(&state))
        .await
        .unwrap_or_else(|_| json!({ "https_running": false }));
    Json(st)
}

async fn word_start_https(State(state): State<Arc<BridgeState>>) -> Json<Value> {
    let router = crate::build_router(state.clone());
    let started = match tls::start_https_server(state.clone(), router).await {
        Ok(ok) => ok,
        Err(err) => {
            tracing::warn!("POST /api/word/start-https failed: {err}");
            false
        }
    };

    let state_clone = state.clone();
    let mut status = tokio::task::spawn_blocking(move || build_https_status_json(&state_clone))
        .await
        .unwrap_or_else(|_| json!({}));

    if let Some(obj) = status.as_object_mut() {
        obj.insert("started".to_string(), Value::Bool(started));
    }
    Json(status)
}

async fn word_install_normal_template(
    State(state): State<Arc<BridgeState>>,
    body: Bytes,
) -> Result<Json<Value>, ApiError> {
    let payload: InstallNormalTemplatePayload = if body.is_empty() {
        InstallNormalTemplatePayload::default()
    } else {
        serde_json::from_slice(&body).unwrap_or_default()
    };

    let res = tokio::task::spawn_blocking(move || {
        install_litreader_in_normal_template(payload.auto_open)
    })
    .await
    .map_err(|e| ApiError::internal(format!("Task join error: {e}")))?
    .map_err(map_normal_template_error)?;

    let state_clone = state.clone();
    let mut status = tokio::task::spawn_blocking(move || build_https_status_json(&state_clone))
        .await
        .map_err(|e| ApiError::internal(e.to_string()))?;

    if let Some(obj) = status.as_object_mut() {
        obj.insert(
            "message".to_string(),
            Value::String(res.message.unwrap_or_default()),
        );
    }
    Ok(Json(status))
}

async fn word_remove_normal_template(
    State(state): State<Arc<BridgeState>>,
) -> Result<Json<Value>, ApiError> {
    let res = tokio::task::spawn_blocking(remove_litreader_from_normal_template)
        .await
        .map_err(|e| ApiError::internal(format!("Task join error: {e}")))?
        .map_err(map_normal_template_error)?;

    let state_clone = state.clone();
    let mut status = tokio::task::spawn_blocking(move || build_https_status_json(&state_clone))
        .await
        .map_err(|e| ApiError::internal(e.to_string()))?;

    if let Some(obj) = status.as_object_mut() {
        obj.insert(
            "message".to_string(),
            Value::String(res.message.unwrap_or_default()),
        );
    }
    Ok(Json(status))
}

async fn word_global_plugin_status() -> Json<Value> {
    let st = tokio::task::spawn_blocking(get_global_word_plugin_status)
        .await
        .unwrap_or_default();
    Json(serde_json::to_value(st).unwrap_or_else(|_| json!({ "installed": false })))
}

async fn word_install_global_plugin(
    State(state): State<Arc<BridgeState>>,
) -> Result<Json<Value>, ApiError> {
    let dir = state.paths.word_addin_dir.clone();
    let st = tokio::task::spawn_blocking(move || install_global_word_plugin(&dir))
        .await
        .map_err(|e| ApiError::internal(format!("Task join error: {e}")))?
        .map_err(map_normal_template_error)?;
    Ok(Json(
        serde_json::to_value(st).map_err(|e| ApiError::internal(e.to_string()))?,
    ))
}

async fn word_remove_global_plugin() -> Result<Json<Value>, ApiError> {
    let st = tokio::task::spawn_blocking(remove_global_word_plugin)
        .await
        .map_err(|e| ApiError::internal(format!("Task join error: {e}")))?
        .map_err(map_normal_template_error)?;
    Ok(Json(
        serde_json::to_value(st).map_err(|e| ApiError::internal(e.to_string()))?,
    ))
}

/* ==================== Global Word Plugin (IterLit.dotm) VBA Protocol ==================== */

#[derive(Debug, Deserialize, Default)]
struct WordVbaPollQuery {
    #[serde(default)]
    id: String,
    #[serde(default = "default_poll_wait_ms")]
    wait_ms: u64,
}

fn default_poll_wait_ms() -> u64 {
    250
}

fn plain_ascii_response(body: String) -> Response {
    (
        StatusCode::OK,
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/plain; charset=utf-8"),
        )],
        body,
    )
        .into_response()
}

/// Escape any string to pure 7-bit ASCII using `\\`, `\n`, `\t`, and UTF-16 `\uXXXX`
/// escapes so Windows and macOS Word VBA receive 100% lossless Unicode regardless of OS codepage.
pub(crate) fn escape_vba_ascii(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str(r"\\"),
            '\n' => out.push_str(r"\n"),
            '\r' => {}
            '\t' => out.push_str(r"\t"),
            c if (c as u32) >= 0x20 && (c as u32) <= 0x7E => out.push(c),
            c => {
                let mut utf16 = [0u16; 2];
                for unit in c.encode_utf16(&mut utf16) {
                    out.push_str(&format!(r"\u{unit:04X}"));
                }
            }
        }
    }
    out
}

fn unescape_vba_field(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('\\') => out.push('\\'),
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some(other) => out.push(other),
                None => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn decode_html_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'&'
            && let Some(rel_semi) = s[i..].find(';')
        {
            let entity = &s[i + 1..i + rel_semi];
            let replaced = match entity {
                "amp" => Some("&".to_string()),
                "lt" => Some("<".to_string()),
                "gt" => Some(">".to_string()),
                "quot" => Some("\"".to_string()),
                "apos" | "#39" | "#x27" | "#X27" => Some("'".to_string()),
                "nbsp" => Some("\u{00A0}".to_string()),
                "ndash" => Some("\u{2013}".to_string()),
                "mdash" => Some("\u{2014}".to_string()),
                e if e.starts_with("#x") || e.starts_with("#X") => u32::from_str_radix(&e[2..], 16)
                    .ok()
                    .and_then(char::from_u32)
                    .map(|c| c.to_string()),
                e if e.starts_with('#') => e[1..]
                    .parse::<u32>()
                    .ok()
                    .and_then(char::from_u32)
                    .map(|c| c.to_string()),
                _ => None,
            };
            if let Some(rep) = replaced {
                out.push_str(&rep);
                i += rel_semi + 1;
                continue;
            }
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Convert lightweight citation HTML (`<b>`, `<i>`, `<sup>`, entities) into `(flags, text)` runs
/// where `flags` is 3 chars: `[B|0][I|0][S|0]`.
pub(crate) fn html_to_vba_runs(html: &str) -> Vec<(String, String)> {
    let mut runs: Vec<(String, String)> = Vec::new();
    let mut bold_depth = 0usize;
    let mut italic_depth = 0usize;
    let mut sup_depth = 0usize;

    let mut push_run = |b: bool, it: bool, sup: bool, raw_text: &str| {
        if raw_text.is_empty() {
            return;
        }
        let text = decode_html_entities(raw_text);
        if text.is_empty() {
            return;
        }
        let flags = format!(
            "{}{}{}",
            if b { 'B' } else { '0' },
            if it { 'I' } else { '0' },
            if sup { 'S' } else { '0' }
        );
        if let Some((last_flags, last_text)) = runs.last_mut()
            && *last_flags == flags
        {
            last_text.push_str(&text);
            return;
        }
        runs.push((flags, text));
    };

    let mut rest = html;
    while !rest.is_empty() {
        if let Some(lt) = rest.find('<') {
            if lt > 0 {
                push_run(bold_depth > 0, italic_depth > 0, sup_depth > 0, &rest[..lt]);
            }
            let after_lt = &rest[lt + 1..];
            if let Some(gt) = after_lt.find('>') {
                let tag_raw = after_lt[..gt].trim();
                let closing = tag_raw.starts_with('/');
                let tag_name = tag_raw
                    .trim_start_matches('/')
                    .split(|c: char| c.is_whitespace() || c == '/')
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                match tag_name.as_str() {
                    "b" | "strong" => {
                        if closing {
                            bold_depth = bold_depth.saturating_sub(1);
                        } else {
                            bold_depth += 1;
                        }
                    }
                    "i" | "em" => {
                        if closing {
                            italic_depth = italic_depth.saturating_sub(1);
                        } else {
                            italic_depth += 1;
                        }
                    }
                    "sup" => {
                        if closing {
                            sup_depth = sup_depth.saturating_sub(1);
                        } else {
                            sup_depth += 1;
                        }
                    }
                    _ => {}
                }
                rest = &after_lt[gt + 1..];
            } else {
                push_run(bold_depth > 0, italic_depth > 0, sup_depth > 0, rest);
                break;
            }
        } else {
            push_run(bold_depth > 0, italic_depth > 0, sup_depth > 0, rest);
            break;
        }
    }

    if runs.is_empty() {
        runs.push(("000".to_string(), decode_html_entities(html)));
    }
    runs
}

fn decode_word_doc_meta(meta_b64: &str, meta_json: &str) -> WordDocMeta {
    if !meta_b64.trim().is_empty()
        && let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(meta_b64.trim())
        && let Ok(parsed) = serde_json::from_slice::<WordDocMeta>(&bytes)
    {
        return parsed;
    }
    if !meta_json.trim().is_empty()
        && let Ok(parsed) = serde_json::from_str::<WordDocMeta>(meta_json.trim())
    {
        return parsed;
    }
    WordDocMeta::default()
}

fn encode_word_doc_meta_b64(meta: &WordDocMeta) -> String {
    let json_bytes = serde_json::to_vec(meta).unwrap_or_else(|_| b"{}".to_vec());
    base64::engine::general_purpose::STANDARD.encode(json_bytes)
}

fn compute_cited_paper_ids(order: &[String], meta: &WordDocMeta) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for cid in order {
        if let Some(cl) = meta.clusters.get(cid) {
            for item in &cl.items {
                if !item.paper_id.is_empty() && seen.insert(item.paper_id.clone()) {
                    out.push(item.paper_id.clone());
                }
            }
        }
    }
    out
}

fn build_vba_ok_payload(
    state: &BridgeState,
    doc_meta: &WordDocMeta,
    order: &[String],
    insert_cluster: Option<&str>,
    delete_cluster: Option<&str>,
    ensure_bib: bool,
    renumber: bool,
    msg: &str,
) -> Result<String, String> {
    let all_papers = state
        .db
        .list_papers()
        .map_err(|e| format!("Failed to read IterLit library: {e}"))?;
    let papers_by_id: HashMap<String, PaperSummary> = all_papers
        .into_iter()
        .filter(|p| !p.is_supplement)
        .map(|p| (p.paper_id.clone(), p))
        .collect();

    let mut clusters: Vec<WordCitationCluster> = Vec::new();
    let mut seen = HashSet::new();
    for cid in order {
        if seen.insert(cid.clone())
            && let Some(cl) = doc_meta.clusters.get(cid)
        {
            clusters.push(WordCitationCluster {
                cluster_id: cid.clone(),
                items: cl.items.clone(),
            });
        }
    }
    if let Some(ins_cid) = insert_cluster
        && seen.insert(ins_cid.to_string())
        && let Some(cl) = doc_meta.clusters.get(ins_cid)
    {
        clusters.push(WordCitationCluster {
            cluster_id: ins_cid.to_string(),
            items: cl.items.clone(),
        });
    }

    let formatted = format_document_citations(&papers_by_id, &doc_meta.style_id, &clusters);
    let meta_b64 = encode_word_doc_meta_b64(doc_meta);

    let mut out = String::with_capacity(2048);
    out.push_str("STATUS=OK\n");
    out.push_str(&format!("MSG={}\n", escape_vba_ascii(msg)));
    out.push_str(&format!("STYLE_ID={}\n", escape_vba_ascii(&formatted.style.id)));
    out.push_str(&format!("META_B64={meta_b64}\n"));
    out.push_str(&format!(
        "INSERT_CLUSTER={}\n",
        insert_cluster.unwrap_or("")
    ));
    out.push_str(&format!(
        "DELETE_CLUSTER={}\n",
        delete_cluster.unwrap_or("")
    ));
    out.push_str(&format!("ENSURE_BIB={}\n", if ensure_bib { 1 } else { 0 }));
    out.push_str(&format!("RENUMBER={}\n", if renumber { 1 } else { 0 }));

    for cl in &formatted.clusters {
        out.push_str(&format!("CL={}\n", cl.cluster_id));
        for (flags, txt) in html_to_vba_runs(&cl.html) {
            out.push_str(&format!("R={flags}\t{}\n", escape_vba_ascii(&txt)));
        }
    }

    out.push_str(&format!("BIB_COUNT={}\n", formatted.bibliography.entries.len()));
    for entry in &formatted.bibliography.entries {
        out.push_str(&format!("B={}\n", entry.index));
        for (flags, txt) in html_to_vba_runs(&entry.html) {
            out.push_str(&format!("R={flags}\t{}\n", escape_vba_ascii(&txt)));
        }
    }

    out.push_str("END\n");
    Ok(out)
}

struct ParsedVbaDocPayload {
    action: String,
    doc_name: String,
    active_cluster: String,
    order: Vec<String>,
    has_bib: bool,
    doc_meta: WordDocMeta,
}

fn parse_vba_doc_payload(body: &Bytes) -> ParsedVbaDocPayload {
    let text = String::from_utf8_lossy(body);
    let mut action = String::new();
    let mut doc_name = String::new();
    let mut active_cluster = String::new();
    let mut order_raw = String::new();
    let mut has_bib = false;
    let mut meta_b64 = String::new();
    let mut meta_json = String::new();

    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        if let Some((k, v)) = line.split_once('=') {
            match k.trim() {
                "ACTION" => action = v.trim().to_ascii_lowercase(),
                "DOC_NAME" => doc_name = unescape_vba_field(v.trim()),
                "ACTIVE_CLUSTER" => active_cluster = v.trim().to_string(),
                "ORDER" => order_raw = v.trim().to_string(),
                "HAS_BIB" => has_bib = v.trim() == "1" || v.trim().eq_ignore_ascii_case("true"),
                "META_B64" => meta_b64 = v.trim().to_string(),
                "META_JSON" => meta_json = unescape_vba_field(v),
                _ => {}
            }
        }
    }

    let mut doc_meta = decode_word_doc_meta(&meta_b64, &meta_json);
    let mut order: Vec<String> = order_raw
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect();

    // Prune orphaned metadata clusters that were manually deleted in Word
    let active_set: HashSet<String> = order
        .iter()
        .cloned()
        .chain(if active_cluster.is_empty() {
            None
        } else {
            Some(active_cluster.clone())
        })
        .collect();
    doc_meta.clusters.retain(|cid, _| active_set.contains(cid));
    order.retain(|cid| doc_meta.clusters.contains_key(cid));

    ParsedVbaDocPayload {
        action,
        doc_name,
        active_cluster,
        order,
        has_bib,
        doc_meta,
    }
}

fn build_word_doc_snapshot(
    doc_name: &str,
    active_cluster: Option<&str>,
    order: &[String],
    has_bib: bool,
    doc_meta: &WordDocMeta,
) -> WordDocSnapshot {
    let active_opt = active_cluster
        .filter(|cid| !cid.is_empty() && doc_meta.clusters.contains_key(*cid))
        .map(String::from);
    let active_cluster_items = active_opt
        .as_deref()
        .and_then(|cid| doc_meta.clusters.get(cid))
        .map(|c| c.items.clone())
        .unwrap_or_default();
    WordDocSnapshot {
        doc_name: doc_name.to_string(),
        style_id: doc_meta.style_id.clone(),
        active_cluster_id: active_opt,
        active_cluster_items,
        cited_paper_ids: compute_cited_paper_ids(order, doc_meta),
        has_bib,
    }
}

async fn word_vba_sidebar(State(state): State<Arc<BridgeState>>, body: Bytes) -> Response {
    let parsed = parse_vba_doc_payload(&body);
    let snapshot = build_word_doc_snapshot(
        &parsed.doc_name,
        Some(&parsed.active_cluster),
        &parsed.order,
        parsed.has_bib,
        &parsed.doc_meta,
    );
    let _ = state
        .events_tx
        .send(BridgeEvent::WordSidebarToggle { snapshot });
    plain_ascii_response("STATUS=OK\nEND\n".to_string())
}

async fn word_vba_execute_op(State(state): State<Arc<BridgeState>>, body: Bytes) -> Response {
    let mut parsed = parse_vba_doc_payload(&body);
    let Some(cmd) = state.word_vba_sessions.take_sidebar_command() else {
        let snapshot = build_word_doc_snapshot(
            &parsed.doc_name,
            Some(&parsed.active_cluster),
            &parsed.order,
            parsed.has_bib,
            &parsed.doc_meta,
        );
        let _ = state.events_tx.send(BridgeEvent::WordDocStateUpdated {
            snapshot,
            status_msg: None,
        });
        return plain_ascii_response("STATUS=NOOP\nEND\n".to_string());
    };

    match cmd {
        WordSidebarCommand::SyncState => {
            let snapshot = build_word_doc_snapshot(
                &parsed.doc_name,
                Some(&parsed.active_cluster),
                &parsed.order,
                parsed.has_bib,
                &parsed.doc_meta,
            );
            let _ = state.events_tx.send(BridgeEvent::WordDocStateUpdated {
                snapshot,
                status_msg: Some("Synced with active Word document.".to_string()),
            });
            plain_ascii_response("STATUS=NOOP\nEND\n".to_string())
        }
        WordSidebarCommand::Refresh { style_id } => {
            if let Some(s) = style_id.filter(|s| !s.trim().is_empty()) {
                parsed.doc_meta.style_id = s;
            }
            let msg = format!("Refreshed citations ({})", parsed.doc_meta.style_id);
            let snapshot = build_word_doc_snapshot(
                &parsed.doc_name,
                Some(&parsed.active_cluster),
                &parsed.order,
                parsed.has_bib,
                &parsed.doc_meta,
            );
            let _ = state.events_tx.send(BridgeEvent::WordDocStateUpdated {
                snapshot,
                status_msg: Some(msg.clone()),
            });
            match build_vba_ok_payload(
                &state,
                &parsed.doc_meta,
                &parsed.order,
                None,
                None,
                false,
                false,
                &msg,
            ) {
                Ok(payload) => plain_ascii_response(payload),
                Err(err) => plain_ascii_response(format!(
                    "STATUS=ERROR\nMSG={}\nEND\n",
                    escape_vba_ascii(&err)
                )),
            }
        }
        WordSidebarCommand::InsertBibliography { style_id } => {
            if !style_id.trim().is_empty() {
                parsed.doc_meta.style_id = style_id.trim().to_string();
            }
            let msg = format!("Updated bibliography ({})", parsed.doc_meta.style_id);
            let snapshot = build_word_doc_snapshot(
                &parsed.doc_name,
                Some(&parsed.active_cluster),
                &parsed.order,
                true,
                &parsed.doc_meta,
            );
            let _ = state.events_tx.send(BridgeEvent::WordDocStateUpdated {
                snapshot,
                status_msg: Some(msg.clone()),
            });
            match build_vba_ok_payload(
                &state,
                &parsed.doc_meta,
                &parsed.order,
                None,
                None,
                true,
                false,
                &msg,
            ) {
                Ok(payload) => plain_ascii_response(payload),
                Err(err) => plain_ascii_response(format!(
                    "STATUS=ERROR\nMSG={}\nEND\n",
                    escape_vba_ascii(&err)
                )),
            }
        }
        WordSidebarCommand::ChangeStyle { style_id } => {
            if !style_id.trim().is_empty() {
                parsed.doc_meta.style_id = style_id.trim().to_string();
            }
            let msg = format!("Switched citation style to {}", parsed.doc_meta.style_id);
            let snapshot = build_word_doc_snapshot(
                &parsed.doc_name,
                Some(&parsed.active_cluster),
                &parsed.order,
                parsed.has_bib,
                &parsed.doc_meta,
            );
            let _ = state.events_tx.send(BridgeEvent::WordDocStateUpdated {
                snapshot,
                status_msg: Some(msg.clone()),
            });
            match build_vba_ok_payload(
                &state,
                &parsed.doc_meta,
                &parsed.order,
                None,
                None,
                false,
                false,
                &msg,
            ) {
                Ok(payload) => plain_ascii_response(payload),
                Err(err) => plain_ascii_response(format!(
                    "STATUS=ERROR\nMSG={}\nEND\n",
                    escape_vba_ascii(&err)
                )),
            }
        }
        WordSidebarCommand::InsertOrUpdate {
            style_id,
            items,
            edit_cluster_id,
        } => {
            if !style_id.trim().is_empty() {
                parsed.doc_meta.style_id = style_id.trim().to_string();
            }
            let target_edit = edit_cluster_id
                .filter(|cid| !cid.is_empty() && parsed.doc_meta.clusters.contains_key(cid))
                .or_else(|| {
                    if !parsed.active_cluster.is_empty()
                        && parsed.doc_meta.clusters.contains_key(&parsed.active_cluster)
                    {
                        Some(parsed.active_cluster.clone())
                    } else {
                        None
                    }
                });

            let mut insert_cid: Option<String> = None;
            let mut delete_cid: Option<String> = None;
            let mut renumber = false;
            let msg: String;

            if let Some(existing_cid) = target_edit {
                if items.is_empty() {
                    parsed.doc_meta.clusters.remove(&existing_cid);
                    parsed.order.retain(|c| c != &existing_cid);
                    delete_cid = Some(existing_cid);
                    msg = "Removed citation".to_string();
                } else {
                    parsed
                        .doc_meta
                        .clusters
                        .insert(existing_cid, WordDocClusterMeta { items });
                    msg = format!("Updated citation ({})", parsed.doc_meta.style_id);
                }
            } else {
                if items.is_empty() {
                    return plain_ascii_response("STATUS=NOOP\nEND\n".to_string());
                }
                let had_existing = !parsed.order.is_empty();
                let new_cid = Uuid::new_v4().simple().to_string()[..8].to_string();
                parsed
                    .doc_meta
                    .clusters
                    .insert(new_cid.clone(), WordDocClusterMeta { items });
                parsed.order.push(new_cid.clone());
                insert_cid = Some(new_cid);
                renumber = had_existing;
                msg = format!("Inserted citation ({})", parsed.doc_meta.style_id);
            }

            let snapshot = build_word_doc_snapshot(
                &parsed.doc_name,
                None,
                &parsed.order,
                parsed.has_bib,
                &parsed.doc_meta,
            );
            let _ = state.events_tx.send(BridgeEvent::WordDocStateUpdated {
                snapshot,
                status_msg: Some(msg.clone()),
            });

            match build_vba_ok_payload(
                &state,
                &parsed.doc_meta,
                &parsed.order,
                insert_cid.as_deref(),
                delete_cid.as_deref(),
                false,
                renumber,
                &msg,
            ) {
                Ok(payload) => plain_ascii_response(payload),
                Err(err) => plain_ascii_response(format!(
                    "STATUS=ERROR\nMSG={}\nEND\n",
                    escape_vba_ascii(&err)
                )),
            }
        }
    }
}

async fn word_vba_start(State(state): State<Arc<BridgeState>>, body: Bytes) -> Response {
    let parsed = parse_vba_doc_payload(&body);
    let action = parsed.action;
    let doc_name = parsed.doc_name;
    let active_cluster = parsed.active_cluster;
    let order = parsed.order;
    let has_bib = parsed.has_bib;
    let doc_meta = parsed.doc_meta;

    match action.as_str() {
        "refresh" | "bib" => {
            let ensure_bib = action == "bib";
            let msg = if ensure_bib {
                format!("Updated bibliography ({})", doc_meta.style_id)
            } else {
                format!("Refreshed citations ({})", doc_meta.style_id)
            };
            let snapshot = build_word_doc_snapshot(
                &doc_name,
                Some(&active_cluster),
                &order,
                has_bib || ensure_bib,
                &doc_meta,
            );
            let _ = state.events_tx.send(BridgeEvent::WordDocStateUpdated {
                snapshot,
                status_msg: Some(msg.clone()),
            });
            match build_vba_ok_payload(
                &state, &doc_meta, &order, None, None, ensure_bib, false, &msg,
            ) {
                Ok(payload) => plain_ascii_response(payload),
                Err(err) => plain_ascii_response(format!(
                    "STATUS=ERROR\nMSG={}\nEND\n",
                    escape_vba_ascii(&err)
                )),
            }
        }
        "cite" | "style" => {
            let mode = if action == "style" {
                WordPickerMode::Style
            } else {
                WordPickerMode::Cite
            };
            let active_opt = if !active_cluster.is_empty()
                && doc_meta.clusters.contains_key(&active_cluster)
            {
                Some(active_cluster)
            } else {
                None
            };
            let initial_items = active_opt
                .as_deref()
                .and_then(|cid| doc_meta.clusters.get(cid))
                .map(|c| c.items.clone())
                .unwrap_or_default();
            let cited_paper_ids = compute_cited_paper_ids(&order, &doc_meta);
            let session_id = Uuid::new_v4().simple().to_string();
            let notify = Arc::new(Notify::new());

            let req = WordPickerRequest {
                session_id: session_id.clone(),
                mode,
                doc_name: doc_name.clone(),
                style_id: doc_meta.style_id.clone(),
                active_cluster_id: active_opt.clone(),
                initial_items,
                cited_paper_ids,
                has_bib,
            };

            state.word_vba_sessions.insert_session(
                session_id.clone(),
                WordVbaSession {
                    mode,
                    doc_name,
                    active_cluster_id: active_opt,
                    order,
                    has_bib,
                    doc_meta,
                    resolution: None,
                    notify,
                    created_at: Instant::now(),
                },
            );

            // Open ONLY the sleek Word-docked sidebar (do NOT focus/raise the main IterLit window!)
            let _ = state.events_tx.send(BridgeEvent::WordPickerRequested(req));

            plain_ascii_response(format!("STATUS=PENDING\nSESSION={session_id}\nEND\n"))
        }
        _ => plain_ascii_response(format!(
            "STATUS=ERROR\nMSG={}\nEND\n",
            escape_vba_ascii(&format!("Unknown Word action: {action}"))
        )),
    }
}

async fn word_vba_poll(
    State(state): State<Arc<BridgeState>>,
    Query(query): Query<WordVbaPollQuery>,
) -> Response {
    let session_id = query.id.trim();
    if session_id.is_empty() {
        return plain_ascii_response("STATUS=ERROR\nMSG=Missing session id\nEND\n".to_string());
    }

    let notify_opt = {
        let map = state.word_vba_sessions.sessions.lock();
        let Some(sess) = map.get(session_id) else {
            return plain_ascii_response("STATUS=CANCEL\nEND\n".to_string());
        };
        if sess.resolution.is_some() {
            None
        } else {
            Some(sess.notify.clone())
        }
    };

    if let Some(notify) = notify_opt {
        let wait = Duration::from_millis(query.wait_ms.clamp(20, 3000));
        let _ = tokio::time::timeout(wait, notify.notified()).await;
    }

    let finished = {
        let mut map = state.word_vba_sessions.sessions.lock();
        let is_done = map
            .get(session_id)
            .is_some_and(|s| s.resolution.is_some());
        if is_done {
            map.remove(session_id)
        } else if !map.contains_key(session_id) {
            return plain_ascii_response("STATUS=CANCEL\nEND\n".to_string());
        } else {
            return plain_ascii_response(format!("STATUS=PENDING\nSESSION={session_id}\nEND\n"));
        }
    };

    let Some(mut sess) = finished else {
        return plain_ascii_response("STATUS=CANCEL\nEND\n".to_string());
    };
    let resolution = sess.resolution.take().unwrap_or(WordPickerResolution::Cancel);

    match resolution {
        WordPickerResolution::Cancel => plain_ascii_response("STATUS=CANCEL\nEND\n".to_string()),
        WordPickerResolution::ChangeStyle { style_id } => {
            if !style_id.trim().is_empty() {
                sess.doc_meta.style_id = style_id.trim().to_string();
            }
            let msg = format!("Switched citation style to {}", sess.doc_meta.style_id);
            let snapshot = build_word_doc_snapshot(
                &sess.doc_name,
                sess.active_cluster_id.as_deref(),
                &sess.order,
                sess.has_bib,
                &sess.doc_meta,
            );
            let _ = state.events_tx.send(BridgeEvent::WordDocStateUpdated {
                snapshot,
                status_msg: Some(msg.clone()),
            });
            match build_vba_ok_payload(
                &state,
                &sess.doc_meta,
                &sess.order,
                None,
                None,
                false,
                false,
                &msg,
            ) {
                Ok(payload) => plain_ascii_response(payload),
                Err(err) => plain_ascii_response(format!(
                    "STATUS=ERROR\nMSG={}\nEND\n",
                    escape_vba_ascii(&err)
                )),
            }
        }
        WordPickerResolution::InsertOrUpdate { style_id, items } => {
            if !style_id.trim().is_empty() {
                sess.doc_meta.style_id = style_id.trim().to_string();
            }

            let mut insert_cid: Option<String> = None;
            let mut delete_cid: Option<String> = None;
            let mut renumber = false;
            let msg: String;

            if let Some(existing_cid) = sess.active_cluster_id.clone() {
                if items.is_empty() {
                    sess.doc_meta.clusters.remove(&existing_cid);
                    sess.order.retain(|c| c != &existing_cid);
                    delete_cid = Some(existing_cid);
                    msg = "Removed citation".to_string();
                } else {
                    sess.doc_meta
                        .clusters
                        .insert(existing_cid, WordDocClusterMeta { items });
                    msg = format!("Updated citation ({})", sess.doc_meta.style_id);
                }
            } else {
                if items.is_empty() {
                    return plain_ascii_response("STATUS=CANCEL\nEND\n".to_string());
                }
                let had_existing = !sess.order.is_empty();
                let new_cid = Uuid::new_v4().simple().to_string()[..8].to_string();
                sess.doc_meta
                    .clusters
                    .insert(new_cid.clone(), WordDocClusterMeta { items });
                sess.order.push(new_cid.clone());
                insert_cid = Some(new_cid);
                renumber = had_existing;
                msg = format!("Inserted citation ({})", sess.doc_meta.style_id);
            }

            let snapshot = build_word_doc_snapshot(
                &sess.doc_name,
                None,
                &sess.order,
                sess.has_bib,
                &sess.doc_meta,
            );
            let _ = state.events_tx.send(BridgeEvent::WordDocStateUpdated {
                snapshot,
                status_msg: Some(msg.clone()),
            });

            match build_vba_ok_payload(
                &state,
                &sess.doc_meta,
                &sess.order,
                insert_cid.as_deref(),
                delete_cid.as_deref(),
                false,
                renumber,
                &msg,
            ) {
                Ok(payload) => plain_ascii_response(payload),
                Err(err) => plain_ascii_response(format!(
                    "STATUS=ERROR\nMSG={}\nEND\n",
                    escape_vba_ascii(&err)
                )),
            }
        }
    }
}

fn map_normal_template_error(err: anyhow::Error) -> ApiError {
    let msg = err.to_string();
    let low = msg.to_lowercase();
    if low.contains("not found") {
        ApiError::not_found(msg)
    } else if low.contains("currently open") || low.contains("close all word") {
        ApiError::conflict(msg)
    } else {
        ApiError::internal(msg)
    }
}

async fn word_open_in_litreader(
    State(state): State<Arc<BridgeState>>,
    Json(payload): Json<OpenInLitReaderPayload>,
) -> Result<Json<Value>, ApiError> {
    let paper_id = payload.paper_id.trim();
    if paper_id.is_empty() {
        return Err(ApiError::bad_request("Missing paper_id"));
    }

    let summary = state
        .db
        .get_paper(paper_id)
        .map_err(|e| ApiError::internal(format!("Database lookup failed: {e}")))?
        .ok_or_else(|| ApiError::not_found("Paper not found in IterLit library"))?;

    let _ = state.events_tx.send(BridgeEvent::OpenPaperInApp {
        paper_id: summary.paper_id.clone(),
    });
    let _ = state.events_tx.send(BridgeEvent::FocusAppWindow);

    let title = if !summary.title.is_empty() {
        summary.title.clone()
    } else {
        summary.filename.clone()
    };

    Ok(Json(json!({
        "status": "ok",
        "paper_id": summary.paper_id,
        "title": title,
        "has_pdf": summary.has_pdf,
        "opened_via": "live_app",
        "brought_to_front": true,
    })))
}

async fn word_open_starter_doc(
    State(state): State<Arc<BridgeState>>,
) -> Result<Json<Value>, ApiError> {
    let router = crate::build_router(state.clone());
    let _ = tls::start_https_server(state.clone(), router).await;

    let base_dir = state.paths.word_addin_dir.clone();
    let starter = tokio::task::spawn_blocking(move || -> anyhow::Result<PathBuf> {
        let default_path = base_dir.join("New IterLit Document.docx");
        match create_litreader_starter_docx(&default_path) {
            Ok(p) => Ok(p),
            Err(_) => {
                let stamp = chrono::Local::now().format("%H%M%S");
                let alt_path = base_dir.join(format!("New IterLit Document {stamp}.docx"));
                create_litreader_starter_docx(&alt_path)
            }
        }
    })
    .await
    .map_err(|e| ApiError::internal(format!("Task join error: {e}")))?
    .map_err(|e| ApiError::internal(format!("Could not create starter .docx: {e}")))?;

    if std::env::var("ITERLIT_SKIP_OS_OPEN").ok().as_deref() != Some("1")
        && std::env::var("LITREADER_SKIP_OS_OPEN").ok().as_deref() != Some("1")
    {
        let open_path = starter.clone();
        if let Err(err) = open::that(&open_path) {
            return Err(ApiError::internal(format!(
                "Created {}, but could not open Word: {err}",
                starter
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("starter.docx")
            )));
        }
    }

    let name = starter
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("New IterLit Document.docx");

    Ok(Json(json!({
        "status": "ok",
        "path": starter.to_string_lossy(),
        "message": format!(
            "Opened {name} in Microsoft Word — IterLit Cite will load automatically on the References tab!"
        ),
    })))
}

async fn word_enable_docx_path(
    State(state): State<Arc<BridgeState>>,
    Json(payload): Json<EnableDocxPathPayload>,
) -> Result<Json<Value>, ApiError> {
    let raw_path = payload.path.trim();
    if raw_path.is_empty() {
        return Err(ApiError::bad_request("No .docx file path provided."));
    }

    let src = PathBuf::from(raw_path);
    let is_docx = src
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("docx"));
    if !src.is_file() || !is_docx {
        return Err(ApiError::bad_request(
            "Please choose an existing .docx Word file.",
        ));
    }

    let router = crate::build_router(state.clone());
    let _ = tls::start_https_server(state.clone(), router).await;

    let src_for_job = src.clone();
    let (out_path, already) = tokio::task::spawn_blocking(move || {
        enable_litreader_in_docx(&src_for_job, Some(&src_for_job), true)
    })
    .await
    .map_err(|e| ApiError::internal(format!("Task join error: {e}")))?
    .map_err(|err| {
        let is_perm = err
            .chain()
            .any(|cause| {
                cause
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|io_err| io_err.kind() == std::io::ErrorKind::PermissionDenied)
            });
        if is_perm {
            let fname = src
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("document.docx");
            ApiError::conflict(format!(
                "Please close '{fname}' in Microsoft Word first, then click again."
            ))
        } else {
            ApiError::internal(format!("Could not update .docx: {err}"))
        }
    })?;

    if payload.open_in_word
        && std::env::var("ITERLIT_SKIP_OS_OPEN").ok().as_deref() != Some("1")
        && std::env::var("LITREADER_SKIP_OS_OPEN").ok().as_deref() != Some("1")
    {
        let _ = open::that(&out_path);
    }

    let out_name = out_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("document.docx");

    let message = if already {
        format!("IterLit Cite was already enabled in {out_name} — opened in Word!")
    } else {
        format!("Enabled IterLit Cite in {out_name} and opened it in Microsoft Word!")
    };

    Ok(Json(json!({
        "status": "ok",
        "path": out_path.to_string_lossy(),
        "already_enabled": already,
        "message": message,
    })))
}

async fn word_enable_docx_upload(mut multipart: Multipart) -> Result<Response, ApiError> {
    let mut uploaded: Option<(String, Vec<u8>)> = None;

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| ApiError::bad_request(format!("Invalid multipart upload: {e}")))?
    {
        let field_name = field.name().unwrap_or_default().to_string();
        let file_name = field.file_name().map(str::to_string);
        if field_name == "file" || (uploaded.is_none() && file_name.is_some()) {
            let raw_name = file_name
                .as_deref()
                .and_then(|s| Path::new(s).file_name())
                .and_then(|s| s.to_str())
                .unwrap_or("manuscript.docx")
                .to_string();
            let bytes = field
                .bytes()
                .await
                .map_err(|e| ApiError::bad_request(format!("Could not read uploaded file: {e}")))?;
            uploaded = Some((raw_name, bytes.to_vec()));
            if field_name == "file" {
                break;
            }
        }
    }

    let Some((raw_name, data)) = uploaded else {
        return Err(ApiError::bad_request("Missing .docx file upload."));
    };

    if !raw_name.to_ascii_lowercase().ends_with(".docx") {
        return Err(ApiError::bad_request("Please upload a .docx file."));
    }

    let stem = Path::new(&raw_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("manuscript")
        .to_string();
    let safe_stem: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | ' ') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let out_filename = format!("{safe_stem}_iterlit.docx");

    let out_bytes = tokio::task::spawn_blocking(move || -> anyhow::Result<Vec<u8>> {
        let tmp_dir = tempfile::tempdir()?;
        let src = tmp_dir.path().join("input.docx");
        let dst = tmp_dir.path().join("output_iterlit.docx");
        std::fs::write(&src, &data)?;
        enable_litreader_in_docx(&src, Some(&dst), true)?;
        let result = std::fs::read(&dst)?;
        Ok(result)
    })
    .await
    .map_err(|e| ApiError::internal(format!("Task join error: {e}")))?
    .map_err(|e| ApiError::internal(format!("Failed to inject IterLit into .docx: {e}")))?;

    let mut resp = Response::new(axum::body::Body::from(out_bytes));
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        ),
    );
    if let Ok(cd) = HeaderValue::from_str(&format!("attachment; filename=\"{out_filename}\"")) {
        resp.headers_mut().insert(header::CONTENT_DISPOSITION, cd);
    }
    Ok(resp)
}

async fn word_focus_document() -> Json<Value> {
    let (focused, method) = tokio::task::spawn_blocking(focus_word_document_native)
        .await
        .unwrap_or((false, "spawn_blocking_failed"));
    Json(json!({
        "focused": focused,
        "method": method,
    }))
}

fn focus_word_document_native() -> (bool, &'static str) {
    #[cfg(target_os = "windows")]
    {
        win32_focus::focus_word_document()
    }
    #[cfg(not(target_os = "windows"))]
    {
        (false, "non_windows")
    }
}

#[cfg(target_os = "windows")]
mod win32_focus {
    use std::ptr::null_mut;

    const GA_ROOT: u32 = 2;

    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    pub(super) struct WinRect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    #[allow(dead_code)]
    pub(super) struct GuiThreadInfo {
        cb_size: u32,
        flags: u32,
        hwnd_active: isize,
        hwnd_focus: isize,
        hwnd_capture: isize,
        hwnd_menu_owner: isize,
        hwnd_move_size: isize,
        hwnd_caret: isize,
        rc_caret: WinRect,
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetForegroundWindow() -> isize;
        fn GetAncestor(hwnd: isize, ga_flags: u32) -> isize;
        fn GetClassNameW(hwnd: isize, buf: *mut u16, max_count: i32) -> i32;
        fn EnumChildWindows(
            parent: isize,
            cb: unsafe extern "system" fn(isize, isize) -> i32,
            lparam: isize,
        ) -> i32;
        fn IsWindowVisible(hwnd: isize) -> i32;
        fn GetWindowRect(hwnd: isize, rect: *mut WinRect) -> i32;
        fn GetWindowThreadProcessId(hwnd: isize, process_id: *mut u32) -> u32;
        fn AttachThreadInput(id_attach: u32, id_attach_to: u32, attach: i32) -> i32;
        fn SetForegroundWindow(hwnd: isize) -> i32;
        fn SetActiveWindow(hwnd: isize) -> isize;
        fn SetFocus(hwnd: isize) -> isize;
        fn GetGUIThreadInfo(id_thread: u32, lpgui: *mut GuiThreadInfo) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThreadId() -> u32;
    }

    struct WwgSearch {
        best_hwnd: isize,
        best_area: i64,
    }

    fn window_class_name(hwnd: isize) -> String {
        let mut buf = [0u16; 256];
        let len = unsafe { GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
        if len <= 0 {
            return String::new();
        }
        let n = (len as usize).min(buf.len());
        String::from_utf16_lossy(&buf[..n])
    }

    unsafe extern "system" fn enum_child_wwg_proc(hwnd: isize, lparam: isize) -> i32 {
        if lparam == 0 {
            return 0;
        }
        if unsafe { IsWindowVisible(hwnd) } == 0 {
            return 1;
        }
        if window_class_name(hwnd) == "_WwG" {
            let mut rect = WinRect::default();
            if unsafe { GetWindowRect(hwnd, &mut rect) } != 0 {
                let width = i64::from(rect.right)
                    .saturating_sub(i64::from(rect.left))
                    .max(0);
                let height = i64::from(rect.bottom)
                    .saturating_sub(i64::from(rect.top))
                    .max(0);
                let area = width.saturating_mul(height);
                if area > 0 {
                    let state = unsafe { &mut *(lparam as *mut WwgSearch) };
                    if area > state.best_area {
                        state.best_area = area;
                        state.best_hwnd = hwnd;
                    }
                }
            }
        }
        1
    }

    fn attach_pair(attached: &mut Vec<(u32, u32)>, from_tid: u32, to_tid: u32) {
        if from_tid == 0 || to_tid == 0 || from_tid == to_tid {
            return;
        }
        if attached
            .iter()
            .any(|&(a, b)| (a == from_tid && b == to_tid) || (a == to_tid && b == from_tid))
        {
            return;
        }
        if unsafe { AttachThreadInput(from_tid, to_tid, 1) } != 0 {
            attached.push((from_tid, to_tid));
        }
    }

    pub(super) fn focus_word_document() -> (bool, &'static str) {
        let fg = unsafe { GetForegroundWindow() };
        if fg == 0 {
            return (false, "no_foreground");
        }

        let root = {
            let r = unsafe { GetAncestor(fg, GA_ROOT) };
            if r != 0 { r } else { fg }
        };

        if window_class_name(root) != "OpusApp" {
            return (false, "word_not_foreground");
        }

        let mut search = WwgSearch {
            best_hwnd: 0,
            best_area: 0,
        };
        let search_ptr = &mut search as *mut WwgSearch as isize;
        let _ = unsafe { EnumChildWindows(root, enum_child_wwg_proc, search_ptr) };

        let wwg_hwnd = search.best_hwnd;
        if wwg_hwnd == 0 {
            return (false, "no_word_canvas");
        }

        let word_tid = unsafe { GetWindowThreadProcessId(wwg_hwnd, null_mut()) };
        let root_tid = unsafe { GetWindowThreadProcessId(root, null_mut()) };
        let cur_tid = unsafe { GetCurrentThreadId() };

        let mut gti = GuiThreadInfo {
            cb_size: std::mem::size_of::<GuiThreadInfo>() as u32,
            ..Default::default()
        };
        let mut focus_hwnd = if unsafe { GetGUIThreadInfo(0, &mut gti) } != 0 {
            gti.hwnd_focus
        } else {
            0
        };
        if focus_hwnd == 0 && root_tid != 0 {
            let mut root_gti = GuiThreadInfo {
                cb_size: std::mem::size_of::<GuiThreadInfo>() as u32,
                ..Default::default()
            };
            if unsafe { GetGUIThreadInfo(root_tid, &mut root_gti) } != 0 {
                focus_hwnd = root_gti.hwnd_focus;
            }
        }
        let focus_tid = if focus_hwnd != 0 {
            unsafe { GetWindowThreadProcessId(focus_hwnd, null_mut()) }
        } else {
            0
        };

        let mut attached: Vec<(u32, u32)> = Vec::with_capacity(4);
        attach_pair(&mut attached, cur_tid, word_tid);
        attach_pair(&mut attached, cur_tid, focus_tid);
        attach_pair(&mut attached, focus_tid, word_tid);
        attach_pair(&mut attached, cur_tid, root_tid);

        let _ = unsafe { SetForegroundWindow(root) };
        let _ = unsafe { SetActiveWindow(root) };
        let prev_focus = unsafe { SetFocus(wwg_hwnd) };

        for &(from_tid, to_tid) in attached.iter().rev() {
            let _ = unsafe { AttachThreadInput(from_tid, to_tid, 0) };
        }

        let mut verified = prev_focus != 0;
        if !verified && word_tid != 0 {
            let mut post_gti = GuiThreadInfo {
                cb_size: std::mem::size_of::<GuiThreadInfo>() as u32,
                ..Default::default()
            };
            if unsafe { GetGUIThreadInfo(word_tid, &mut post_gti) } != 0
                && post_gti.hwnd_focus == wwg_hwnd
            {
                verified = true;
            }
        }

        if verified {
            (true, "win32_wwg_setfocus")
        } else {
            (false, "setfocus_failed")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_focus_word_document_native_safe_result() {
        #[cfg(target_os = "windows")]
        {
            assert_eq!(std::mem::size_of::<win32_focus::WinRect>(), 16);
            assert_eq!(
                std::mem::size_of::<win32_focus::GuiThreadInfo>(),
                8 + 6 * std::mem::size_of::<isize>() + 16
            );
        }

        let (focused, method) = focus_word_document_native();
        assert!(!method.is_empty());

        #[cfg(not(target_os = "windows"))]
        {
            assert!(!focused);
            assert_eq!(method, "non_windows");
        }

        #[cfg(target_os = "windows")]
        {
            let valid_methods = [
                "no_foreground",
                "word_not_foreground",
                "no_word_canvas",
                "win32_wwg_setfocus",
                "setfocus_failed",
            ];
            assert!(
                valid_methods.contains(&method),
                "unexpected focus method: {method}"
            );
            if focused {
                assert_eq!(method, "win32_wwg_setfocus");
            } else {
                assert_ne!(method, "win32_wwg_setfocus");
            }
        }
    }

    #[tokio::test]
    async fn test_word_focus_document_handler_returns_json() {
        let Json(val) = word_focus_document().await;
        assert!(val.get("focused").and_then(Value::as_bool).is_some());
        assert!(
            val.get("method")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty())
        );
    }

    #[tokio::test]
    async fn test_word_focus_document_route_returns_200_json() {
        use lit_core::db::Database;
        use lit_core::paths::RuntimePaths;
        use std::sync::atomic::AtomicBool;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::{TcpListener, TcpStream};
        use tokio::sync::broadcast;

        let tmp = tempfile::tempdir().expect("tempdir");
        let paths = RuntimePaths::from_root(tmp.path().to_path_buf());
        paths.ensure_dirs().expect("ensure_dirs");
        let db = Database::open(&paths.db_path).expect("open test db");
        let (events_tx, _) = broadcast::channel(8);
        let state = Arc::new(BridgeState {
            db,
            paths,
            pdf_engine: None,
            events_tx,
            https_running: Arc::new(AtomicBool::new(false)),
            http_port: 8000,
            https_port: 8443,
            word_vba_sessions: Arc::new(crate::WordVbaSessionStore::new()),
        });

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind ephemeral port");
        let addr = listener.local_addr().expect("local_addr");
        let app = crate::build_router(state);
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let mut stream = TcpStream::connect(addr).await.expect("connect");
        let req = "POST /api/word/focus-document HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
        stream.write_all(req.as_bytes()).await.expect("write");
        stream.flush().await.expect("flush");

        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await.expect("read");
        let text = String::from_utf8_lossy(&raw);
        assert!(
            text.starts_with("HTTP/1.1 200 OK"),
            "expected 200 OK, got: {text}"
        );
        let (_, body) = text
            .split_once("\r\n\r\n")
            .expect("HTTP header/body separator");
        let parsed: Value = serde_json::from_str(body).expect("valid JSON body");
        assert!(parsed.get("focused").and_then(Value::as_bool).is_some());
        assert!(
            parsed
                .get("method")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty())
        );
    }

    #[test]
    fn test_html_to_vba_runs_and_ascii_escaping() {
        let runs = html_to_vba_runs(
            "1. G&ouml;ttgens, B. <i>et al.</i> <i>Nature</i> <b>626</b>, 1084&#x2013;1093 (2024).",
        );
        assert!(runs.iter().any(|(f, t)| f == "0I0" && t == "et al."));
        assert!(runs.iter().any(|(f, t)| f == "B00" && t == "626"));

        let sup_runs = html_to_vba_runs("<sup>1\u{2013}3</sup>");
        assert_eq!(sup_runs, vec![("00S".to_string(), "1\u{2013}3".to_string())]);

        let esc = escape_vba_ascii("Qiu \u{2013} P\u{00E9}rez\t\\");
        assert_eq!(esc, r"Qiu \u2013 P\u00E9rez\t\\");
        assert!(esc.is_ascii());
    }

    #[tokio::test]
    async fn test_word_vba_cite_session_roundtrip() {
        use lit_core::db::Database;
        use lit_core::models::{MetadataUpdate, WordCitationItem};
        use lit_core::paths::RuntimePaths;
        use std::sync::atomic::AtomicBool;
        use tokio::sync::broadcast;

        let tmp = tempfile::tempdir().expect("tempdir");
        let paths = RuntimePaths::from_root(tmp.path().to_path_buf());
        paths.ensure_dirs().expect("ensure_dirs");
        let db = Database::open(&paths.db_path).expect("open test db");
        let paper_id = "paper_vba_test_1";
        let dummy_pdf = paths.pdfs_dir.join("qiu2024.pdf");
        std::fs::write(&dummy_pdf, b"%PDF-1.4\n").expect("write dummy pdf");
        let meta = MetadataUpdate {
            title: Some("Single-cell atlas of mouse development".into()),
            authors: Some("Chengxiang Qiu; Jay Shendure".into()),
            authors_list: Some(vec!["Chengxiang Qiu".into(), "Jay Shendure".into()]),
            journal: Some("Nature".into()),
            year: Some(2024),
            volume: Some("626".into()),
            pages: Some("1084-1093".into()),
            ..Default::default()
        };
        db.upsert_paper_record(paper_id, "qiu2024.pdf", &dummy_pdf, 10, false, None, Some(&meta))
            .expect("add paper");

        let (events_tx, mut events_rx) = broadcast::channel(8);
        let state = Arc::new(BridgeState {
            db,
            paths,
            pdf_engine: None,
            events_tx,
            https_running: Arc::new(AtomicBool::new(false)),
            http_port: 8000,
            https_port: 8443,
            word_vba_sessions: Arc::new(crate::WordVbaSessionStore::new()),
        });

        // 1. Start cite session
        let start_resp = word_vba_start(
            State(state.clone()),
            Bytes::from_static(b"ACTION=cite\nACTIVE_CLUSTER=\nORDER=\nHAS_BIB=0\n"),
        )
        .await;
        let start_body = axum::body::to_bytes(start_resp.into_body(), 1024 * 64)
            .await
            .unwrap();
        let start_txt = String::from_utf8_lossy(&start_body);
        assert!(start_txt.contains("STATUS=PENDING\n"));
        let session_id = start_txt
            .lines()
            .find_map(|l| l.strip_prefix("SESSION="))
            .expect("session id")
            .to_string();

        // 2. Verify desktop app received WordPickerRequested event
        let evt = events_rx.recv().await.expect("picker event");
        match evt {
            BridgeEvent::WordPickerRequested(req) => {
                assert_eq!(req.session_id, session_id);
                assert_eq!(req.mode, WordPickerMode::Cite);
            }
            other => panic!("unexpected event: {other:?}"),
        }

        // 3. Resolve session from desktop Quick Cite Picker
        assert!(state.word_vba_sessions.resolve(
            &session_id,
            WordPickerResolution::InsertOrUpdate {
                style_id: "nature".into(),
                items: vec![WordCitationItem {
                    paper_id: paper_id.into(),
                    ..Default::default()
                }],
            },
        ));

        // 4. Poll returns formatted runs + META_B64
        let poll_resp = word_vba_poll(
            State(state.clone()),
            Query(WordVbaPollQuery {
                id: session_id,
                wait_ms: 50,
            }),
        )
        .await;
        let poll_body = axum::body::to_bytes(poll_resp.into_body(), 1024 * 64)
            .await
            .unwrap();
        let poll_txt = String::from_utf8_lossy(&poll_body);
        assert!(poll_txt.contains("STATUS=OK\n"), "got: {poll_txt}");
        assert!(poll_txt.contains("STYLE_ID=nature\n"));
        assert!(poll_txt.contains("R=00S\t1\n"), "expected Nature superscript 1, got: {poll_txt}");
        assert!(poll_txt.contains("BIB_COUNT=1\n"));
        assert!(poll_txt.contains("R=0I0\tNature\n"), "expected italic Nature journal, got: {poll_txt}");
        assert!(poll_txt.contains("R=B00\t626"), "expected bold volume 626, got: {poll_txt}");
        assert!(poll_txt.is_ascii(), "wire payload must be pure 7-bit ASCII");
    }
}
