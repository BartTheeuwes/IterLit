use crate::db::{Database, compute_paper_id};
use crate::models::{AnnotationCreate, AnnotationItem, MetadataUpdate, PaperSummary, SyncRunReport};
use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WatchedFolderFile {
    pub name: String,
    pub path: String,
    pub size_kb: u64,
    pub mtime: f64,
}

fn system_time_to_iso(st: SystemTime) -> String {
    let dt: DateTime<Utc> = st.into();
    dt.to_rfc3339()
}

fn system_time_to_secs(st: SystemTime) -> f64 {
    st.duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn has_pdf_header(path: &Path) -> bool {
    let Ok(mut f) = File::open(path) else {
        return false;
    };
    let mut buf = [0u8; 1024];
    let Ok(n) = f.read(&mut buf) else {
        return false;
    };
    buf[..n].windows(5).any(|w| w == b"%PDF-")
}

/// Two-way conflict-free sync with a plain folder (OneDrive / Google Drive / Syncthing):
/// ```text
/// sync_dir/
///   litreader_sync_manifest.json
///   papers/<paper_id>/meta.json
///   papers/<paper_id>/annotations.json
///   papers/<paper_id>/note.md
///   pdfs/<filename>.pdf
/// ```
/// Never places the live SQLite DB inside the cloud folder, preventing DB corruption.
pub fn sync_library_with_folder(
    db: &Database,
    sync_dir: &Path,
    pdfs_dir: &Path,
) -> Result<SyncRunReport> {
    fs::create_dir_all(sync_dir)?;
    let papers_root = sync_dir.join("papers");
    let sync_pdfs_dir = sync_dir.join("pdfs");
    fs::create_dir_all(&papers_root)?;
    fs::create_dir_all(&sync_pdfs_dir)?;
    fs::create_dir_all(pdfs_dir)?;

    let mut exported_papers = 0usize;
    let mut exported_pdfs = 0usize;
    let mut imported_notes = 0usize;
    let mut imported_annotations = 0usize;
    let mut imported_papers = 0usize;

    let local_papers: HashMap<String, PaperSummary> = db
        .list_papers()?
        .into_iter()
        .filter(|p| !p.is_supplement)
        .map(|p| (p.paper_id.clone(), p))
        .collect();

    let mut manifest_entries: Vec<Value> = Vec::new();

    // 1. Export local library & merge newer remote notes/annotations per paper
    for (pid, p) in &local_papers {
        let pdir = papers_root.join(pid);
        fs::create_dir_all(&pdir)?;

        // Merge note.md (newest timestamp wins)
        let mut local_note = db.get_paper_note(pid)?;
        let remote_note_path = pdir.join("note.md");
        if remote_note_path.is_file()
            && let Ok(remote_text) = fs::read_to_string(&remote_note_path)
            && let Ok(meta) = fs::metadata(&remote_note_path)
            && let Ok(mtime) = meta.modified()
        {
            let remote_mtime = system_time_to_iso(mtime);
            if remote_text.trim() != local_note.content.trim()
                && remote_mtime > local_note.updated_at
            {
                local_note = db.save_paper_note(pid, &remote_text)?;
                imported_notes += 1;
            }
        }
        if !local_note.content.trim().is_empty() || remote_note_path.is_file() {
            fs::write(&remote_note_path, &local_note.content)?;
        }

        // Merge annotations.json by annotation id (union)
        let local_anns = db.list_annotations(pid)?;
        let mut local_ids: HashSet<String> = local_anns.iter().map(|a| a.id.clone()).collect();
        let remote_anns_path = pdir.join("annotations.json");
        if remote_anns_path.is_file()
            && let Ok(raw) = fs::read_to_string(&remote_anns_path)
            && let Ok(remote_list) = serde_json::from_str::<Vec<AnnotationItem>>(&raw)
        {
            for ra in remote_list {
                if ra.id.is_empty() || local_ids.contains(&ra.id) {
                    continue;
                }
                let req = AnnotationCreate {
                    ann_type: if ra.ann_type.is_empty() {
                        "highlight".to_string()
                    } else {
                        ra.ann_type.clone()
                    },
                    page: ra.page.max(1),
                    color: if ra.color.is_empty() {
                        "yellow".to_string()
                    } else {
                        ra.color.clone()
                    },
                    rects: ra.rects.clone(),
                    selected_text: ra.selected_text.clone(),
                    comment: ra.comment.clone(),
                    figure_id: ra.figure_id.clone(),
                    panel_label: ra.panel_label.clone(),
                };
                if let Ok(created) = db.create_annotation_with_id(
                    pid,
                    &ra.id,
                    &req,
                    Some(&ra.created_at),
                    Some(&ra.updated_at),
                ) {
                    local_ids.insert(created.id);
                    imported_annotations += 1;
                }
            }
        }
        let merged_anns = db.list_annotations(pid)?;
        fs::write(&remote_anns_path, serde_json::to_string_pretty(&merged_anns)?)?;

        // Export meta.json
        fs::write(pdir.join("meta.json"), serde_json::to_string_pretty(p)?)?;
        exported_papers += 1;

        // Sync main PDF file
        if let Some(src_pdf) = db.get_paper_filepath(pid)?
            && src_pdf.is_file()
        {
            if let Some(fname) = src_pdf.file_name() {
                let dst_pdf = sync_pdfs_dir.join(fname);
                let src_len = fs::metadata(&src_pdf).map(|m| m.len()).unwrap_or(0);
                let dst_len = fs::metadata(&dst_pdf).map(|m| m.len()).ok();
                if dst_len != Some(src_len) {
                    fs::copy(&src_pdf, &dst_pdf)?;
                    exported_pdfs += 1;
                }
            }
        } else if !p.filename.is_empty() {
            let remote_pdf = sync_pdfs_dir.join(&p.filename);
            if remote_pdf.is_file() {
                let local_dst = pdfs_dir.join(&p.filename);
                if !local_dst.is_file() {
                    fs::copy(&remote_pdf, &local_dst)?;
                }
                let _ = db.attach_pdf_to_paper(pid, &local_dst, p.page_count);
            }
        }

        manifest_entries.push(json!({
            "paper_id": pid,
            "title": p.title,
            "authors": p.authors,
            "year": p.year,
            "doi": p.doi,
            "filename": p.filename,
            "has_pdf": p.has_pdf,
            "annotation_count": merged_anns.len(),
        }));
    }

    // 2. Import any brand-new papers found in remote sync folder
    if let Ok(entries) = fs::read_dir(&papers_root) {
        for entry in entries.flatten() {
            let remote_dir = entry.path();
            if !remote_dir.is_dir() {
                continue;
            }
            let Some(rpid) = remote_dir.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if local_papers.contains_key(rpid) {
                continue;
            }
            let meta_file = remote_dir.join("meta.json");
            if !meta_file.is_file() {
                continue;
            }
            let Ok(raw_meta) = fs::read_to_string(&meta_file) else {
                continue;
            };
            let Ok(rmeta) = serde_json::from_str::<PaperSummary>(&raw_meta) else {
                continue;
            };
            if db
                .find_existing_paper(rmeta.doi.as_deref(), &rmeta.title)?
                .is_some()
            {
                continue;
            }

            let upd = MetadataUpdate {
                title: (!rmeta.title.is_empty()).then_some(rmeta.title.clone()),
                authors: (!rmeta.authors.is_empty()).then_some(rmeta.authors.clone()),
                authors_list: (!rmeta.authors_list.is_empty())
                    .then_some(rmeta.authors_list.clone()),
                journal: (!rmeta.journal.is_empty()).then_some(rmeta.journal.clone()),
                year: rmeta.year,
                volume: (!rmeta.volume.is_empty()).then_some(rmeta.volume.clone()),
                issue: (!rmeta.issue.is_empty()).then_some(rmeta.issue.clone()),
                pages: (!rmeta.pages.is_empty()).then_some(rmeta.pages.clone()),
                doi: rmeta.doi.clone(),
                pmid: rmeta.pmid.clone(),
                pmcid: rmeta.pmcid.clone(),
                arxiv_id: rmeta.arxiv_id.clone(),
                abstract_text: (!rmeta.abstract_text.is_empty())
                    .then_some(rmeta.abstract_text.clone()),
                publisher: (!rmeta.publisher.is_empty()).then_some(rmeta.publisher.clone()),
                url: (!rmeta.url.is_empty()).then_some(rmeta.url.clone()),
                citation_count: rmeta.citation_count,
                metadata_status: (!rmeta.metadata_status.is_empty())
                    .then_some(rmeta.metadata_status.clone()),
                metadata_source: (!rmeta.metadata_source.is_empty())
                    .then_some(rmeta.metadata_source.clone()),
            };
            let created = db.create_reference_record(&upd)?;
            if !rmeta.tags.is_empty() {
                db.set_paper_tags(&created.paper_id, &rmeta.tags)?;
            }

            // Import remote note & annotations for the new paper too
            let remote_note_path = remote_dir.join("note.md");
            if remote_note_path.is_file()
                && let Ok(txt) = fs::read_to_string(&remote_note_path)
                && !txt.trim().is_empty()
            {
                db.save_paper_note(&created.paper_id, &txt)?;
                imported_notes += 1;
            }
            let remote_anns_path = remote_dir.join("annotations.json");
            if remote_anns_path.is_file()
                && let Ok(raw) = fs::read_to_string(&remote_anns_path)
                && let Ok(remote_list) = serde_json::from_str::<Vec<AnnotationItem>>(&raw)
            {
                for ra in remote_list {
                    let req = AnnotationCreate {
                        ann_type: if ra.ann_type.is_empty() {
                            "highlight".into()
                        } else {
                            ra.ann_type
                        },
                        page: ra.page.max(1),
                        color: if ra.color.is_empty() {
                            "yellow".into()
                        } else {
                            ra.color
                        },
                        rects: ra.rects,
                        selected_text: ra.selected_text,
                        comment: ra.comment,
                        figure_id: ra.figure_id,
                        panel_label: ra.panel_label,
                    };
                    if db.create_annotation(&created.paper_id, &req).is_ok() {
                        imported_annotations += 1;
                    }
                }
            }

            if !rmeta.filename.is_empty() {
                let remote_pdf = sync_pdfs_dir.join(&rmeta.filename);
                if remote_pdf.is_file() {
                    let local_dst = pdfs_dir.join(&rmeta.filename);
                    if !local_dst.is_file() {
                        fs::copy(&remote_pdf, &local_dst)?;
                    }
                    db.attach_pdf_to_paper(&created.paper_id, &local_dst, rmeta.page_count)?;
                }
            }

            imported_papers += 1;
        }
    }

    // 3. Write top-level manifest
    let settings = db.get_settings()?;
    let collections = db.list_collections()?;
    let synced_at = Utc::now().to_rfc3339();
    let manifest = json!({
        "schema_version": 1,
        "synced_at": synced_at,
        "highlight_labels": settings.highlight_labels,
        "collections": collections,
        "papers_count": manifest_entries.len(),
        "papers": manifest_entries,
    });
    fs::write(
        sync_dir.join("litreader_sync_manifest.json"),
        serde_json::to_string_pretty(&manifest)?,
    )?;

    Ok(SyncRunReport {
        sync_dir: sync_dir.to_string_lossy().into_owned(),
        exported_papers,
        exported_pdfs,
        imported_papers,
        imported_notes,
        imported_annotations,
        synced_at,
    })
}

/// List up to `limit` most recently modified `.pdf` files in `dir`.
pub fn list_watched_folder_latest(dir: &Path, limit: usize) -> Vec<WatchedFolderFile> {
    if !dir.is_dir() || limit == 0 {
        return Vec::new();
    }
    let mut items: Vec<(PathBuf, u64, f64)> = Vec::new();
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let is_pdf = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("pdf"));
            if !is_pdf {
                continue;
            }
            if let Ok(meta) = entry.metadata() {
                let mtime = meta
                    .modified()
                    .map(system_time_to_secs)
                    .unwrap_or(0.0);
                items.push((path, meta.len(), mtime));
            }
        }
    }
    items.sort_by(|a, b| {
        b.2.partial_cmp(&a.2)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.0.cmp(&b.0))
    });
    items
        .into_iter()
        .take(limit)
        .map(|(path, size, mtime)| WatchedFolderFile {
            name: path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_string(),
            path: path.to_string_lossy().into_owned(),
            size_kb: (size / 1024).max(1),
            mtime,
        })
        .collect()
}

/// Scan `watched_dir` for new `.pdf` files not yet in `db` or `pdfs_dir`, safely copy them
/// into `pdfs_dir`, and return the paths of the newly copied PDFs.
pub fn scan_watched_folder_new_pdfs(
    db: &Database,
    watched_dir: &Path,
    pdfs_dir: &Path,
) -> Result<Vec<PathBuf>> {
    if !watched_dir.is_dir() {
        return Ok(Vec::new());
    }
    fs::create_dir_all(pdfs_dir)?;

    let existing_papers = db.list_papers()?;
    let mut existing_ids: HashSet<String> = existing_papers
        .iter()
        .map(|p| p.paper_id.clone())
        .collect();
    let mut existing_names: HashSet<String> = existing_papers
        .iter()
        .filter(|p| !p.filename.is_empty())
        .map(|p| p.filename.to_ascii_lowercase())
        .collect();

    // Also avoid re-copying files already present in pdfs_dir with identical paper_id
    if let Ok(entries) = fs::read_dir(pdfs_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_file()
                && let Ok(pid) = compute_paper_id(&p)
            {
                existing_ids.insert(pid);
            }
        }
    }

    let latest = list_watched_folder_latest(watched_dir, 25);
    let mut copied_paths = Vec::new();

    for wf in latest {
        let src = PathBuf::from(&wf.path);
        if !has_pdf_header(&src) {
            continue;
        }
        let Ok(cand_id) = compute_paper_id(&src) else {
            continue;
        };
        if existing_ids.contains(&cand_id) || existing_names.contains(&wf.name.to_ascii_lowercase())
        {
            continue;
        }

        let safe_name: String = wf
            .name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let mut dest = pdfs_dir.join(&safe_name);
        if dest.exists() {
            let stem = dest
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("paper")
                .to_string();
            let mut idx = 2usize;
            while pdfs_dir.join(format!("{stem}_{idx}.pdf")).exists() {
                idx += 1;
            }
            dest = pdfs_dir.join(format!("{stem}_{idx}.pdf"));
        }

        fs::copy(&src, &dest)?;
        existing_ids.insert(cand_id);
        if let Ok(new_pid) = compute_paper_id(&dest) {
            existing_ids.insert(new_pid);
        }
        existing_names.insert(wf.name.to_ascii_lowercase());
        if let Some(dn) = dest.file_name().and_then(|n| n.to_str()) {
            existing_names.insert(dn.to_ascii_lowercase());
        }
        copied_paths.push(dest);
    }

    Ok(copied_paths)
}
