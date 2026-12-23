use crate::{BridgeEvent, BridgeState, tls};
use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Multipart, Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use lit_core::citation_styles::{
    format_document_citations, get_paper_authors, list_styles, match_legacy_csl_items,
    paper_to_csl_json, short_authors_display,
};
use lit_core::models::{PaperSummary, WordFormatRequest};
use lit_core::word_docx::{
    create_litreader_starter_docx, enable_litreader_in_docx, get_normal_template_status,
    install_litreader_in_normal_template, remove_litreader_from_normal_template,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

pub fn router() -> Router<Arc<BridgeState>> {
    Router::new()
        .route("/api/word/styles", get(word_styles))
        .route("/api/word/papers", get(word_papers))
        .route("/api/word/format", post(word_format))
        .route("/api/word/match-legacy", post(word_match_legacy))
        .route("/api/word/https-status", get(word_https_status))
        .route("/api/word/start-https", post(word_start_https))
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
        "collections": p.collection_ids,
        "tags": p.tags,
        "csl_json": paper_to_csl_json(p),
    })
}

async fn word_styles() -> Json<Value> {
    Json(json!({ "styles": list_styles() }))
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
}
