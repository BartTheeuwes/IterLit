use crate::{BridgeEvent, BridgeState};
use axum::Json;
use axum::Router;
use axum::extract::{Multipart, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use lit_core::metadata::verify_paper_metadata;
use lit_core::models::{MetadataUpdate, PaperSummary};
use lit_core::rename::rename_paper_pdf_clean;
use lit_pdf::PdfEngine;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub fn router() -> Router<Arc<BridgeState>> {
    Router::new()
        .route("/api/clipper/status", get(clipper_status))
        .route("/api/clipper/check-batch", post(clipper_check_batch))
        .route("/api/clipper/import", post(clipper_import))
}

#[derive(Debug)]
struct ClipperError {
    status: StatusCode,
    detail: String,
}

impl ClipperError {
    fn forbidden(msg: impl Into<String>) -> Self {
        Self {
            status: StatusCode::FORBIDDEN,
            detail: msg.into(),
        }
    }

    fn bad_request(msg: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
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

impl IntoResponse for ClipperError {
    fn into_response(self) -> Response {
        (self.status, Json(json!({ "detail": self.detail }))).into_response()
    }
}

#[derive(Debug, Deserialize, Default)]
struct ClipperStatusQuery {
    doi: Option<String>,
    title: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
struct BatchCheckItem {
    #[serde(default)]
    key: String,
    doi: Option<String>,
    #[serde(default)]
    title: String,
}

#[derive(Debug, Deserialize, Default)]
struct BatchCheckPayload {
    #[serde(default)]
    items: Vec<BatchCheckItem>,
}

async fn clipper_status(
    State(state): State<Arc<BridgeState>>,
    Query(query): Query<ClipperStatusQuery>,
) -> Result<Json<Value>, ClipperError> {
    let settings = state
        .db
        .get_settings()
        .map_err(|e| ClipperError::internal(format!("Failed to load settings: {e}")))?;
    let enabled = settings.clipper_enabled;

    let doi = query
        .doi
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let title = query.title.as_deref().map(str::trim).unwrap_or("");

    let existing = if enabled && (doi.is_some() || !title.is_empty()) {
        state
            .db
            .find_existing_paper(doi, title)
            .map_err(|e| ClipperError::internal(format!("Failed to search existing papers: {e}")))?
    } else {
        None
    };

    let collections = if enabled {
        state
            .db
            .list_collections()
            .map_err(|e| ClipperError::internal(format!("Failed to list collections: {e}")))?
    } else {
        Vec::new()
    };

    let mut existing_supplements: Vec<Value> = Vec::new();
    if let Some(ref p) = existing {
        for sid in &p.supplement_ids {
            if let Ok(Some(sp)) = state.db.get_paper(sid) {
                let resolved_path = state
                    .db
                    .get_paper_filepath(&sp.paper_id)
                    .ok()
                    .flatten()
                    .filter(|fp| fp.is_file())
                    .or_else(|| {
                        if !sp.filename.is_empty() {
                            let cand = state.paths.pdfs_dir.join(&sp.filename);
                            cand.is_file().then_some(cand)
                        } else {
                            None
                        }
                    });
                let size_bytes: Option<u64> = resolved_path
                    .as_deref()
                    .and_then(|fp| std::fs::metadata(fp).ok())
                    .map(|m| m.len());
                existing_supplements.push(json!({
                    "paper_id": sp.paper_id,
                    "filename": sp.filename,
                    "title": sp.title,
                    "size_bytes": size_bytes,
                }));
            }
        }
    }

    Ok(Json(json!({
        "status": "ok",
        "enabled": enabled,
        "collections": collections,
        "existing_paper": existing,
        "supplement_count": existing_supplements.len(),
        "existing_supplements": existing_supplements,
    })))
}

async fn clipper_check_batch(
    State(state): State<Arc<BridgeState>>,
    body: axum::body::Bytes,
) -> Result<Json<Value>, ClipperError> {
    let payload: BatchCheckPayload = if body.is_empty() {
        BatchCheckPayload::default()
    } else {
        serde_json::from_slice(&body).unwrap_or_default()
    };

    let settings = state
        .db
        .get_settings()
        .map_err(|e| ClipperError::internal(format!("Failed to load settings: {e}")))?;
    let enabled = settings.clipper_enabled;

    let mut matches: Map<String, Value> = Map::new();

    if enabled {
        for item in payload.items.iter().take(80) {
            let key = item.key.trim();
            if key.is_empty() {
                continue;
            }
            let doi = item
                .doi
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let title = item.title.trim();
            let existing = if doi.is_some() || !title.is_empty() {
                state
                    .db
                    .find_existing_paper(doi, title)
                    .unwrap_or(None)
            } else {
                None
            };
            let entry = match existing {
                Some(p) => json!({
                    "paper_id": p.paper_id,
                    "title": p.title,
                    "has_pdf": p.has_pdf,
                    "supplement_count": p.supplement_ids.len(),
                }),
                None => Value::Null,
            };
            matches.insert(key.to_string(), entry);
        }
    }

    Ok(Json(json!({
        "status": "ok",
        "enabled": enabled,
        "matches": matches,
    })))
}

struct UploadedPdf {
    filename: Option<String>,
    bytes: Vec<u8>,
}

/// Sanitize an uploaded filename so it is safe on Windows/macOS/Linux and ends with `.pdf`.
pub(crate) fn sanitize_pdf_filename(raw: Option<&str>, fallback: &str) -> String {
    let base = raw
        .and_then(|s| Path::new(s).file_name())
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback);

    let with_ext = if base.to_ascii_lowercase().ends_with(".pdf") {
        base.to_string()
    } else {
        format!("{base}.pdf")
    };

    let mut clean: String = with_ext
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();

    while clean.starts_with('.') {
        clean.remove(0);
    }
    if clean.is_empty() || clean.eq_ignore_ascii_case(".pdf") {
        clean = fallback.to_string();
    }
    clean
}

fn unique_dest_path(dir: &Path, filename: &str) -> PathBuf {
    let candidate = dir.join(filename);
    if !candidate.exists() {
        return candidate;
    }
    let stem = candidate
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("paper");
    let ext = candidate
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("pdf");
    for idx in 2..10_000 {
        let next = dir.join(format!("{stem}_{idx}.{ext}"));
        if !next.exists() {
            return next;
        }
    }
    dir.join(format!("{stem}_{}.{ext}", chrono::Utc::now().timestamp_millis()))
}

/// Verify `%PDF-` signature within the first 1024 bytes.
pub(crate) fn has_pdf_header(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(1024)];
    head.windows(5).any(|w| w == b"%PDF-")
}

/// Lightweight byte-level fallback page count when `PdfEngine` is unavailable.
fn heuristic_pdf_page_count(bytes: &[u8]) -> usize {
    // Look for `/Type /Page` (not `/Pages`). Fallback to 1 if `%PDF-` header is present.
    let needle = b"/Type";
    let mut count = 0usize;
    let mut i = 0usize;
    while i + needle.len() < bytes.len() {
        if &bytes[i..i + needle.len()] == needle {
            let mut j = i + needle.len();
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j + 5 <= bytes.len() && &bytes[j..j + 5] == b"/Page" {
                let next = bytes.get(j + 5).copied().unwrap_or(b' ');
                if next != b's' && !next.is_ascii_alphanumeric() {
                    count += 1;
                }
            }
            i = j;
        } else {
            i += 1;
        }
    }
    count.max(1)
}

fn save_and_validate_pdf(
    pdfs_dir: &Path,
    pdf_engine: Option<&PdfEngine>,
    upload: &UploadedPdf,
    fallback_name: &str,
) -> Option<(PathBuf, usize, Option<lit_pdf::DocumentMeta>)> {
    if upload.bytes.len() < 32 || !has_pdf_header(&upload.bytes) {
        return None;
    }

    if std::fs::create_dir_all(pdfs_dir).is_err() {
        return None;
    }

    let safe_name = sanitize_pdf_filename(upload.filename.as_deref(), fallback_name);
    let dest = unique_dest_path(pdfs_dir, &safe_name);
    if std::fs::write(&dest, &upload.bytes).is_err() {
        return None;
    }

    if let Some(engine) = pdf_engine {
        match engine.inspect_document(&dest, false) {
            Ok(info) if info.page_count >= 1 => {
                let pages = info.page_count;
                Some((dest, pages, Some(info)))
            }
            Ok(_) | Err(_) => {
                let _ = std::fs::remove_file(&dest);
                None
            }
        }
    } else {
        let pages = heuristic_pdf_page_count(&upload.bytes);
        if pages < 1 {
            let _ = std::fs::remove_file(&dest);
            return None;
        }
        Some((dest, pages, None))
    }
}

fn looks_like_supplement_filename(path: &Path) -> bool {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let tokens: Vec<&str> = stem
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect();

    for tok in &tokens {
        if matches!(
            *tok,
            "supp"
                | "supplement"
                | "supplemental"
                | "supplementary"
                | "sm"
                | "checklist"
                | "appendix"
                | "esm"
        ) || tok.starts_with("moesm")
            || tok.starts_with("mmc")
        {
            return true;
        }
    }
    stem.contains("extended_data")
        || stem.contains("extended-data")
        || stem.contains("reporting_summary")
        || stem.contains("reporting-summary")
        || stem.contains("peer_review")
        || stem.contains("peer-review")
        || stem.contains("si_appendix")
        || stem.contains("document_s")
        || stem.contains("table_s")
        || stem.contains("figure_s")
        || stem.contains("fig_s")
}

/// Compute a deterministic 12-hex paper ID from filename + file size + first 64 KiB.
fn compute_paper_id_from_path(pdf_path: &Path) -> anyhow::Result<String> {
    lit_core::db::compute_paper_id(pdf_path)
}

fn parse_meta_json(raw: &str) -> MetadataUpdate {
    let val: Value = serde_json::from_str(raw).unwrap_or_else(|_| Value::Object(Map::new()));
    let Some(obj) = val.as_object() else {
        return MetadataUpdate::default();
    };

    let get_str = |k: &str| -> Option<String> {
        obj.get(k)
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    };

    let year = obj.get("year").and_then(|v| {
        v.as_i64()
            .map(|n| n as i32)
            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i32>().ok()))
    });

    let citation_count = obj.get("citation_count").and_then(|v| {
        v.as_i64()
            .map(|n| n as i32)
            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i32>().ok()))
    });

    let authors_list = obj.get("authors_list").and_then(|v| v.as_array()).map(|arr| {
        arr.iter()
            .filter_map(|x| x.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
    });

    MetadataUpdate {
        title: get_str("title"),
        authors: get_str("authors"),
        authors_list,
        journal: get_str("journal"),
        year,
        volume: get_str("volume"),
        issue: get_str("issue"),
        pages: get_str("pages"),
        doi: get_str("doi"),
        pmid: get_str("pmid"),
        pmcid: get_str("pmcid"),
        arxiv_id: get_str("arxiv_id"),
        abstract_text: get_str("abstract"),
        publisher: get_str("publisher"),
        url: get_str("url"),
        citation_count,
        metadata_status: get_str("metadata_status"),
        metadata_source: get_str("metadata_source").or_else(|| Some("clipper".to_string())),
    }
}

async fn clipper_import(
    State(state): State<Arc<BridgeState>>,
    mut multipart: Multipart,
) -> Result<Json<Value>, ClipperError> {
    let settings = state
        .db
        .get_settings()
        .map_err(|e| ClipperError::internal(format!("Failed to load settings: {e}")))?;
    if !settings.clipper_enabled {
        return Err(ClipperError::forbidden(
            "Browser Extension integration is disabled in IterLit Settings.",
        ));
    }

    let mut metadata_json = String::from("{}");
    let mut collection_id: Option<String> = None;
    let mut tags_json = String::from("[]");
    let mut main_upload: Option<UploadedPdf> = None;
    let mut supp_uploads: Vec<UploadedPdf> = Vec::new();

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| ClipperError::bad_request(format!("Invalid multipart payload: {e}")))?
    {
        let name = field.name().unwrap_or_default().to_string();
        match name.as_str() {
            "metadata_json" => {
                if let Ok(text) = field.text().await {
                    metadata_json = text;
                }
            }
            "collection_id" => {
                if let Ok(text) = field.text().await {
                    let trimmed = text.trim();
                    if !trimmed.is_empty() {
                        collection_id = Some(trimmed.to_string());
                    }
                }
            }
            "tags_json" => {
                if let Ok(text) = field.text().await {
                    tags_json = text;
                }
            }
            "main_pdf" => {
                let filename = field.file_name().map(str::to_string);
                if let Ok(bytes) = field.bytes().await
                    && !bytes.is_empty()
                {
                    main_upload = Some(UploadedPdf {
                        filename,
                        bytes: bytes.to_vec(),
                    });
                }
            }
            "supplement_pdfs" => {
                let filename = field.file_name().map(str::to_string);
                if let Ok(bytes) = field.bytes().await
                    && !bytes.is_empty()
                {
                    supp_uploads.push(UploadedPdf {
                        filename,
                        bytes: bytes.to_vec(),
                    });
                }
            }
            _ => {}
        }
    }

    let mut meta = parse_meta_json(&metadata_json);
    let extra_tags: Vec<String> = serde_json::from_str::<Vec<Value>>(&tags_json)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|v| match v {
            Value::String(s) => {
                let t = s.trim().to_string();
                if t.is_empty() { None } else { Some(t) }
            }
            _ => None,
        })
        .collect();

    let state_bg = state.clone();
    let result = tokio::task::spawn_blocking(move || -> anyhow::Result<Value> {
        let mut saved_main = main_upload.as_ref().and_then(|up| {
            save_and_validate_pdf(
                &state_bg.paths.pdfs_dir,
                state_bg.pdf_engine.as_ref(),
                up,
                "clipped_paper.pdf",
            )
        });

        // Fill in missing title/authors from inspected PDF metadata if available
        if let Some((_, _, Some(ref doc_meta))) = saved_main {
            if meta.title.as_deref().unwrap_or("").is_empty() && !doc_meta.title.trim().is_empty() {
                meta.title = Some(doc_meta.title.trim().to_string());
            }
            if meta.authors.as_deref().unwrap_or("").is_empty()
                && !doc_meta.author.trim().is_empty()
            {
                meta.authors = Some(doc_meta.author.trim().to_string());
            }
        }

        let doi_opt = meta.doi.as_deref();
        let title_str = meta.title.as_deref().unwrap_or("");

        let existing = state_bg.db.find_existing_paper(doi_opt, title_str)?;
        let already_existed = existing.is_some();

        let target_id: String;
        if let Some(ex) = existing {
            target_id = ex.paper_id.clone();
            if let Some((ref main_path, main_pages, _)) = saved_main {
                if !ex.has_pdf {
                    state_bg
                        .db
                        .attach_pdf_to_paper(&target_id, main_path, main_pages)?;
                } else {
                    // Already has a main PDF — clean up redundant upload
                    let _ = std::fs::remove_file(main_path);
                    saved_main = None;
                }
            }
        } else if let Some((ref main_path, main_pages, _)) = saved_main {
            let pid = compute_paper_id_from_path(main_path)?;
            let filename = main_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("clipped_paper.pdf");
            if meta.title.as_deref().unwrap_or("").is_empty() {
                let fallback_title = main_path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("Clipped Paper");
                meta.title = Some(fallback_title.to_string());
            }

            state_bg.db.upsert_paper_record(
                &pid,
                filename,
                main_path,
                main_pages,
                false,
                None,
                Some(&meta),
            )?;
            target_id = pid;
        } else {
            if meta.title.as_deref().unwrap_or("").is_empty() {
                meta.title = Some("Clipped Reference".to_string());
            }
            let created = state_bg.db.create_reference_record(&meta)?;
            target_id = created.paper_id;
        }

        // Apply collection & tags
        if let Some(cur) = state_bg.db.get_paper(&target_id)? {
            if let Some(ref cid) = collection_id
                && !cur.collection_ids.iter().any(|c| c == cid)
            {
                let mut cols = cur.collection_ids.clone();
                cols.push(cid.clone());
                state_bg.db.set_paper_collections(&target_id, &cols)?;
            }
            if !extra_tags.is_empty() {
                let mut merged = cur.tags.clone();
                let mut seen: HashSet<String> =
                    merged.iter().map(|t| t.to_ascii_lowercase()).collect();
                for t in &extra_tags {
                    let low = t.to_ascii_lowercase();
                    if seen.insert(low) {
                        merged.push(t.clone());
                    }
                }
                state_bg.db.set_paper_tags(&target_id, &merged)?;
            }
        }

        // Build content-hash deduplication set seeded with main PDF + all existing supplements
        // linked to target_id so identical PDFs (even after auto-rename or under different
        // filenames) are never written twice or linked redundantly.
        let mut seen_hashes: HashSet<[u8; 32]> = HashSet::new();
        if let Some((ref main_path, _, _)) = saved_main {
            if let Some(h) = lit_core::db::sha256_file_bytes(main_path) {
                seen_hashes.insert(h);
            }
        } else if let Some(main_fp) = state_bg.db.get_paper_filepath(&target_id)?
            && main_fp.is_file()
            && let Some(h) = lit_core::db::sha256_file_bytes(&main_fp)
        {
            seen_hashes.insert(h);
        }

        if let Some(existing_target) = state_bg.db.get_paper(&target_id)? {
            if seen_hashes.is_empty() && !existing_target.filename.is_empty() {
                let fallback_main = state_bg.paths.pdfs_dir.join(&existing_target.filename);
                if let Some(h) = lit_core::db::sha256_file_bytes(&fallback_main) {
                    seen_hashes.insert(h);
                }
            }
            for sid in &existing_target.supplement_ids {
                let supp_path = state_bg
                    .db
                    .get_paper_filepath(sid)?
                    .filter(|fp| fp.is_file())
                    .or_else(|| {
                        state_bg
                            .db
                            .get_paper(sid)
                            .ok()
                            .flatten()
                            .filter(|sp| !sp.filename.is_empty())
                            .map(|sp| state_bg.paths.pdfs_dir.join(&sp.filename))
                            .filter(|fp| fp.is_file())
                    });
                if let Some(sp_path) = supp_path
                    && let Some(h) = lit_core::db::sha256_file_bytes(&sp_path)
                {
                    seen_hashes.insert(h);
                }
            }
        }

        // Save & validate supplementary PDFs (skipping content-hash duplicates)
        let mut supplements_skipped_duplicates = 0usize;
        let mut saved_supps: Vec<(PathBuf, usize)> = Vec::new();
        for (idx, sup_up) in supp_uploads.iter().enumerate() {
            let h = lit_core::db::sha256_bytes(&sup_up.bytes);
            if !seen_hashes.insert(h) {
                supplements_skipped_duplicates += 1;
                continue;
            }
            let fallback = format!("supplement_{}.pdf", idx + 1);
            if let Some((path, pages, _)) = save_and_validate_pdf(
                &state_bg.paths.pdfs_dir,
                state_bg.pdf_engine.as_ref(),
                sup_up,
                &fallback,
            ) {
                saved_supps.push((path, pages));
            }
        }

        // Smart safeguard: if paper still has no main PDF and an uploaded supplement looks
        // like the main article PDF, promote it to main PDF automatically.
        let mut cur_summary = state_bg.db.get_paper(&target_id)?;
        if !saved_supps.is_empty()
            && cur_summary.as_ref().is_some_and(|p| !p.has_pdf)
            && let Some(promote_idx) = saved_supps
                .iter()
                .position(|(path, _)| !looks_like_supplement_filename(path))
        {
            let (main_path, main_pages) = saved_supps.remove(promote_idx);
            state_bg
                .db
                .attach_pdf_to_paper(&target_id, &main_path, main_pages)?;
            saved_main = Some((main_path, main_pages, None));
            cur_summary = state_bg.db.get_paper(&target_id)?;
        }

        // Link remaining supplementary PDFs
        let parent_title = cur_summary
            .as_ref()
            .map(|p| p.title.as_str())
            .filter(|s| !s.is_empty())
            .or(meta.title.as_deref())
            .unwrap_or("Paper");

        let mut supplements_attached = 0usize;
        for (sp_path, sp_pages) in saved_supps {
            let sp_id = compute_paper_id_from_path(&sp_path)?;
            let sp_filename = sp_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("supplement.pdf");
            let sp_meta = MetadataUpdate {
                title: Some(format!("Supplementary — {parent_title}")),
                ..Default::default()
            };
            state_bg.db.upsert_paper_record(
                &sp_id,
                sp_filename,
                &sp_path,
                sp_pages,
                true,
                Some(&target_id),
                Some(&sp_meta),
            )?;
            state_bg.db.link_supplement(&sp_id, &target_id)?;
            supplements_attached += 1;
        }

        // Auto-rename main PDF (+ supplements) if enabled in Settings
        if settings.auto_rename_pdfs
            && let Err(err) =
                rename_paper_pdf_clean(&state_bg.db, &state_bg.paths.pdfs_dir, &target_id)
        {
            tracing::warn!("Auto-rename after clipper import failed for {target_id}: {err}");
        }

        let final_paper = state_bg.db.get_paper(&target_id)?;

        let _ = state_bg.events_tx.send(BridgeEvent::LibraryChanged {
            reason: "clipper_import".to_string(),
        });

        // Trigger online metadata verification in a detached background thread so the
        // Chrome Web Clipper HTTP response stays instantaneous while full metadata
        // (all authors, abstract, vol/issue/pages, PMID, PMCID, citation count) and clean
        // PDF renaming populate right afterward.
        if should_auto_verify_clipped(already_existed, final_paper.as_ref()) {
            spawn_clipper_background_verify(
                state_bg.clone(),
                target_id.clone(),
                settings.auto_rename_pdfs,
            );
        }

        Ok(json!({
            "status": "ok",
            "paper": final_paper,
            "already_existed": already_existed,
            "attached_to_existing": already_existed,
            "main_pdf_saved": saved_main.is_some(),
            "supplements_attached": supplements_attached,
            "supplements_saved": supplements_attached,
            "supplements_skipped_duplicates": supplements_skipped_duplicates,
        }))
    })
    .await
    .map_err(|e| ClipperError::internal(format!("Clipper import task failed: {e}")))?
    .map_err(|e| ClipperError::internal(format!("Clipper import failed: {e}")))?;

    Ok(Json(result))
}

fn should_auto_verify_clipped(already_existed: bool, paper: Option<&PaperSummary>) -> bool {
    !already_existed
        || paper.is_some_and(|p| !matches!(p.metadata_status.as_str(), "verified" | "manual"))
}

fn spawn_clipper_background_verify(
    state: Arc<BridgeState>,
    paper_id: String,
    auto_rename: bool,
) {
    if cfg!(test) {
        return;
    }
    let _ = std::thread::Builder::new()
        .name(format!("litreader-clipper-verify-{paper_id}"))
        .spawn(move || {
            match verify_paper_metadata(&state.db, &paper_id, None, None, true) {
                Ok(res) => {
                    if res.verified && auto_rename && res.paper.has_pdf {
                        if let Err(err) =
                            rename_paper_pdf_clean(&state.db, &state.paths.pdfs_dir, &paper_id)
                        {
                            tracing::warn!(
                                "Auto-rename after clipper background verify failed for {paper_id}: {err}"
                            );
                        }
                    }
                    let _ = state.events_tx.send(BridgeEvent::LibraryChanged {
                        reason: "clipper_verified".to_string(),
                    });
                }
                Err(err) => {
                    tracing::warn!(
                        "Background metadata verification after clipper import failed for {paper_id}: {err}"
                    );
                }
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_should_auto_verify_clipped() {
        let mut paper = PaperSummary::default();
        paper.metadata_status = "verified".to_string();
        assert!(should_auto_verify_clipped(false, Some(&paper)));
        assert!(!should_auto_verify_clipped(true, Some(&paper)));

        paper.metadata_status = "manual".to_string();
        assert!(!should_auto_verify_clipped(true, Some(&paper)));

        for status in ["extracted", "pending", "needs_review", ""] {
            paper.metadata_status = status.to_string();
            assert!(should_auto_verify_clipped(true, Some(&paper)));
        }
    }

    fn decode_chunked(raw: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut pos = 0usize;
        while pos < raw.len() {
            let Some(rel_crlf) = raw[pos..].windows(2).position(|w| w == b"\r\n") else {
                break;
            };
            let size_str = String::from_utf8_lossy(&raw[pos..pos + rel_crlf]);
            let size_hex = size_str.split(';').next().unwrap_or("").trim();
            let Ok(chunk_len) = usize::from_str_radix(size_hex, 16) else {
                break;
            };
            pos += rel_crlf + 2;
            if chunk_len == 0 || pos + chunk_len > raw.len() {
                break;
            }
            out.extend_from_slice(&raw[pos..pos + chunk_len]);
            pos += chunk_len + 2;
        }
        out
    }

    async fn send_http_json(addr: std::net::SocketAddr, raw_req: &[u8]) -> (u16, Value) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut stream = tokio::net::TcpStream::connect(addr)
            .await
            .expect("connect test server");
        stream.write_all(raw_req).await.expect("write request");
        stream.flush().await.expect("flush request");

        let mut buf = Vec::new();
        stream.read_to_end(&mut buf).await.expect("read response");

        let split_pos = buf
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .unwrap_or(buf.len());
        let head = String::from_utf8_lossy(&buf[..split_pos]).into_owned();
        let raw_body = if split_pos + 4 <= buf.len() {
            &buf[split_pos + 4..]
        } else {
            &[]
        };

        let mut lines = head.lines();
        let status = lines
            .next()
            .unwrap_or("")
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(0);
        let is_chunked = lines.any(|line| {
            line.split_once(':').is_some_and(|(k, v)| {
                k.trim().eq_ignore_ascii_case("transfer-encoding")
                    && v.to_ascii_lowercase().contains("chunked")
            })
        });
        let body_bytes = if is_chunked {
            decode_chunked(raw_body)
        } else {
            raw_body.to_vec()
        };
        let parsed: Value = serde_json::from_slice(&body_bytes)
            .unwrap_or_else(|e| panic!("invalid json ({e}): {}", String::from_utf8_lossy(&body_bytes)));
        (status, parsed)
    }

    async fn post_clipper_import(
        addr: std::net::SocketAddr,
        meta_json: &str,
        main_pdf: Option<(&str, &[u8])>,
        supplements: &[(&str, &[u8])],
    ) -> (u16, Value) {
        let boundary = "----ClipperDedupTestBoundary";
        let mut body = Vec::new();
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"metadata_json\"\r\n\r\n{meta_json}\r\n"
            )
            .as_bytes(),
        );
        if let Some((fname, bytes)) = main_pdf {
            body.extend_from_slice(
                format!(
                    "--{boundary}\r\nContent-Disposition: form-data; name=\"main_pdf\"; filename=\"{fname}\"\r\nContent-Type: application/pdf\r\n\r\n"
                )
                .as_bytes(),
            );
            body.extend_from_slice(bytes);
            body.extend_from_slice(b"\r\n");
        }
        for (fname, bytes) in supplements {
            body.extend_from_slice(
                format!(
                    "--{boundary}\r\nContent-Disposition: form-data; name=\"supplement_pdfs\"; filename=\"{fname}\"\r\nContent-Type: application/pdf\r\n\r\n"
                )
                .as_bytes(),
            );
            body.extend_from_slice(bytes);
            body.extend_from_slice(b"\r\n");
        }
        body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());

        let mut req = format!(
            "POST /api/clipper/import HTTP/1.1\r\nHost: localhost\r\nContent-Type: multipart/form-data; boundary={boundary}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        req.extend_from_slice(&body);
        send_http_json(addr, &req).await
    }

    #[tokio::test]
    async fn test_clipper_import_deduplicates_identical_supplements() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let paths = lit_core::paths::RuntimePaths::from_root(tmp.path().to_path_buf());
        paths.ensure_dirs().expect("ensure_dirs");
        std::fs::create_dir_all(&paths.word_addin_dir).expect("word_addin_dir");
        let db = lit_core::db::Database::open(&paths.db_path).expect("open db");
        let (events_tx, _) = tokio::sync::broadcast::channel(16);
        let state = Arc::new(BridgeState {
            db,
            paths,
            pdf_engine: None,
            events_tx,
            https_running: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            http_port: 8000,
            https_port: 8443,
            word_vba_sessions: Arc::new(crate::WordVbaSessionStore::new()),
        });

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind ephemeral port");
        let addr = listener.local_addr().expect("local_addr");
        let router = crate::build_router(state.clone());
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let meta_json = json!({
            "title": "Single-cell chromatin accessibility across human tissues",
            "authors": "Jane Doe, John Smith",
            "authors_list": ["Jane Doe", "John Smith"],
            "journal": "Nature Genetics",
            "year": 2026,
            "doi": "10.1038/s41588-026-09999-z"
        })
        .to_string();

        let main_pdf =
            b"%PDF-1.4\n1 0 obj << /Type /Page /Contents (MainArticleBody) >> endobj\n%%EOF\n";
        let supp_pdf =
            b"%PDF-1.4\n1 0 obj << /Type /Page /Contents (SupplementaryInfo1) >> endobj\n%%EOF\n";

        // 1. First import saves main PDF + 1 supplement (which gets auto-renamed on disk)
        let (st1, body1) = post_clipper_import(
            addr,
            &meta_json,
            Some(("main_article.pdf", main_pdf)),
            &[("media-1.pdf", supp_pdf)],
        )
        .await;
        assert_eq!(st1, 200, "body1: {body1}");
        assert_eq!(body1["supplements_saved"], 1);
        assert_eq!(body1["supplements_attached"], 1);
        assert_eq!(body1["supplements_skipped_duplicates"], 0);
        let paper_id = body1["paper"]["paper_id"]
            .as_str()
            .expect("paper_id")
            .to_string();
        assert_eq!(
            body1["paper"]["supplement_ids"]
                .as_array()
                .expect("supplement_ids")
                .len(),
            1
        );

        // Verify /api/clipper/status exposes existing_supplements + supplement_count
        let (st_status, status_body) = send_http_json(
            addr,
            b"GET /api/clipper/status?doi=10.1038/s41588-026-09999-z HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert_eq!(st_status, 200, "status: {status_body}");
        assert_eq!(status_body["supplement_count"], 1);
        let ex_supps = status_body["existing_supplements"]
            .as_array()
            .expect("existing_supplements array");
        assert_eq!(ex_supps.len(), 1);
        assert_eq!(ex_supps[0]["size_bytes"], supp_pdf.len());

        // 2. Second import with the exact same supplement bytes under a different filename
        let (st2, body2) = post_clipper_import(
            addr,
            &meta_json,
            None,
            &[("DifferentName_SuppS1.pdf", supp_pdf)],
        )
        .await;
        assert_eq!(st2, 200, "body2: {body2}");
        assert_eq!(body2["already_existed"], true);
        assert_eq!(body2["supplements_saved"], 0);
        assert_eq!(body2["supplements_attached"], 0);
        assert_eq!(body2["supplements_skipped_duplicates"], 1);
        assert_eq!(
            body2["paper"]["supplement_ids"]
                .as_array()
                .expect("supplement_ids")
                .len(),
            1
        );

        let stored = state
            .db
            .get_paper(&paper_id)
            .expect("get_paper")
            .expect("paper exists");
        assert_eq!(stored.supplement_ids.len(), 1);
    }
}
