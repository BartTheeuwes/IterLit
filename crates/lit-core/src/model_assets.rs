//! Offline neural figure-panel detection & OCR ONNX model manager.
//!
//! Manages the 4 local ONNX models that power IterLit's automatic multi-panel figure
//! segmentation and panel-letter OCR (`figpanel_yolov12`, `medpmc_yolov10`, and
//! `PP-OCRv4` det/rec):
//! - Fast presence inspection (`inspect_panel_models`)
//! - Streaming HTTPS download from the `models-v1` GitHub Release asset with live progress
//! - Safe zip-slip-proof extraction, SHA-256 verification, and atomic file replacement
//! - Offline ZIP import (`install_panel_models_from_zip`) for air-gapped machines

use crate::metadata::USER_AGENT;
use crate::paths::RuntimePaths;
use anyhow::{Context, Result, bail};
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tempfile::NamedTempFile;
use zip::ZipArchive;

/// Default GitHub Release asset hosting the bundled offline panel-detection & OCR ONNX models.
pub const DEFAULT_MODELS_BUNDLE_URL: &str =
    "https://github.com/BartTheeuwes/IterLit/releases/download/models-v1/IterLit-AI-Models.zip";

/// Specification for one required offline ONNX model file inside `models_dir`.
#[derive(Debug, Clone, Copy)]
pub struct ModelFileSpec {
    pub id: &'static str,
    pub display_name: &'static str,
    pub rel_path: &'static str,
    pub sha256: &'static str,
    pub min_bytes: u64,
}

/// All 4 ONNX models required for full offline figure panel detection & OCR.
pub const REQUIRED_PANEL_MODELS: &[ModelFileSpec] = &[
    ModelFileSpec {
        id: "figpanel_yolov12",
        display_name: "FigPanel YOLOv12",
        rel_path: "figpanel_yolov12/v4.onnx",
        sha256: "c1dc224651eb1bbe00c91837e68f1d64cd56b2d36a7f14a7acc795fd7f477c49",
        min_bytes: 1_000_000,
    },
    ModelFileSpec {
        id: "medpmc_yolov10",
        display_name: "MedPMC YOLOv10",
        rel_path: "medpmc_yolov10/model.onnx",
        sha256: "ec669f7b3f2e3d538a33bcd08ad43a875c6f50e3e8587afdecd482cd4d359618",
        min_bytes: 1_000_000,
    },
    ModelFileSpec {
        id: "ppocr_det",
        display_name: "PP-OCRv4 Det",
        rel_path: "ocr/ch_PP-OCRv4_det_infer.onnx",
        sha256: "d2a7720d45a54257208b1e13e36a8479894cb74155a5efe29462512d42f49da9",
        min_bytes: 500_000,
    },
    ModelFileSpec {
        id: "ppocr_rec",
        display_name: "PP-OCRv4 Rec",
        rel_path: "ocr/ch_PP-OCRv4_rec_infer.onnx",
        sha256: "48fc40f24f6d2a207a2b1091d3437eb3cc3eb6b676dc3ef9c37384005483683b",
        min_bytes: 500_000,
    },
];

/// On-disk status of an individual required model file.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ModelFileStatus {
    pub id: String,
    pub display_name: String,
    pub rel_path: String,
    pub installed: bool,
    pub size_bytes: u64,
}

/// Summary status of all offline panel-detection & OCR ONNX models.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PanelModelsStatus {
    pub models_dir: PathBuf,
    pub installed_count: usize,
    pub total_count: usize,
    pub all_installed: bool,
    pub total_size_bytes: u64,
    pub files: Vec<ModelFileStatus>,
}

/// Progress snapshot emitted during model download & extraction.
#[derive(Debug, Clone)]
pub struct ModelDownloadProgress {
    pub stage: String, // "downloading" | "extracting"
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub fraction: Option<f32>,
}

/// Resolve the model bundle URL, honoring an explicit override or `ITERLIT_MODELS_URL`.
pub fn resolve_models_bundle_url(url_override: Option<&str>) -> String {
    if let Some(u) = url_override.map(str::trim).filter(|s| !s.is_empty()) {
        return u.to_string();
    }
    if let Ok(env_url) = std::env::var("ITERLIT_MODELS_URL") {
        let trimmed = env_url.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    DEFAULT_MODELS_BUNDLE_URL.to_string()
}

/// Fast on-disk presence inspection of all 4 offline panel-detection & OCR models.
pub fn inspect_panel_models(models_dir: &Path) -> PanelModelsStatus {
    let mut files = Vec::with_capacity(REQUIRED_PANEL_MODELS.len());
    let mut installed_count = 0usize;
    let mut total_size_bytes = 0u64;

    for spec in REQUIRED_PANEL_MODELS {
        let path = models_dir.join(spec.rel_path);
        let size_bytes = fs::metadata(&path)
            .ok()
            .filter(|m| m.is_file())
            .map(|m| m.len())
            .unwrap_or(0);
        let installed = size_bytes >= spec.min_bytes;
        if installed {
            installed_count += 1;
            total_size_bytes = total_size_bytes.saturating_add(size_bytes);
        }
        files.push(ModelFileStatus {
            id: spec.id.to_string(),
            display_name: spec.display_name.to_string(),
            rel_path: spec.rel_path.to_string(),
            installed,
            size_bytes,
        });
    }

    let total_count = REQUIRED_PANEL_MODELS.len();
    PanelModelsStatus {
        models_dir: models_dir.to_path_buf(),
        installed_count,
        total_count,
        all_installed: installed_count == total_count,
        total_size_bytes,
        files,
    }
}

/// Return a guaranteed-writable models directory (prefers `paths.models_dir`, falling back to
/// `paths.data_dir/models` if `paths.models_dir` points to a read-only install directory).
pub fn resolve_writable_models_dir(paths: &RuntimePaths) -> PathBuf {
    let probe_writable = |dir: &Path| -> bool {
        if fs::create_dir_all(dir).is_err() {
            return false;
        }
        let probe = dir.join(".iterlit_models_write_probe");
        if fs::OpenOptions::new()
            .create(true)
            .write(true)
            .open(&probe)
            .is_ok()
        {
            let _ = fs::remove_file(&probe);
            true
        } else {
            false
        }
    };

    if probe_writable(&paths.models_dir) {
        return paths.models_dir.clone();
    }
    let fallback = paths.data_dir.join("models");
    let _ = fs::create_dir_all(&fallback);
    fallback
}

/// Normalize a ZIP archive entry path to a canonical relative model path (e.g.
/// `data/models/figpanel_yolov12/v4.onnx` -> `figpanel_yolov12/v4.onnx`), rejecting any
/// unsafe or traversal entry names.
fn normalize_model_zip_entry(raw_name: &str) -> Option<String> {
    let cleaned = raw_name.replace('\\', "/");
    let trimmed = cleaned.trim_start_matches('/');
    if trimmed.is_empty() || trimmed.contains("..") {
        return None;
    }
    for prefix in ["IterLit/data/models/", "data/models/", "models/"] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            return Some(rest.to_string());
        }
    }
    Some(trimmed.to_string())
}

/// Extract and verify the 4 required ONNX models from a local `IterLit-AI-Models.zip` archive
/// into `models_dir` using atomic per-file replacement.
pub fn install_panel_models_from_zip(
    zip_path: &Path,
    models_dir: &Path,
    verify_hashes: bool,
) -> Result<PanelModelsStatus> {
    fs::create_dir_all(models_dir).with_context(|| {
        format!(
            "Could not create AI models directory {}",
            models_dir.display()
        )
    })?;

    let spec_by_rel: HashMap<&str, &ModelFileSpec> = REQUIRED_PANEL_MODELS
        .iter()
        .map(|s| (s.rel_path, s))
        .collect();

    let file = File::open(zip_path)
        .with_context(|| format!("Failed to open models archive {}", zip_path.display()))?;
    let mut archive = ZipArchive::new(file)
        .with_context(|| format!("Invalid ZIP archive {}", zip_path.display()))?;

    let mut extracted_count = 0usize;
    let mut buf = [0u8; 64 * 1024];

    for idx in 0..archive.len() {
        let mut entry = archive
            .by_index(idx)
            .with_context(|| format!("Failed reading ZIP entry #{idx}"))?;
        if entry.is_dir() {
            continue;
        }
        let Some(norm_rel) = normalize_model_zip_entry(entry.name()) else {
            continue;
        };
        let Some(spec) = spec_by_rel.get(norm_rel.as_str()).copied() else {
            continue;
        };

        let dest_path = models_dir.join(spec.rel_path);
        if let Some(parent) = dest_path.parent() {
            fs::create_dir_all(parent).with_context(|| {
                format!("Could not create model subdirectory {}", parent.display())
            })?;
        }

        let parent_dir = dest_path.parent().unwrap_or(models_dir);
        let mut tmp_out = NamedTempFile::new_in(parent_dir).with_context(|| {
            format!(
                "Could not create temp model file in {}",
                parent_dir.display()
            )
        })?;
        let mut hasher = Sha256::new();
        let mut written = 0u64;

        loop {
            let n = entry
                .read(&mut buf)
                .with_context(|| format!("Failed reading {} from models archive", spec.rel_path))?;
            if n == 0 {
                break;
            }
            tmp_out
                .write_all(&buf[..n])
                .with_context(|| format!("Failed writing {}", dest_path.display()))?;
            if verify_hashes {
                hasher.update(&buf[..n]);
            }
            written += n as u64;
        }
        tmp_out.flush()?;

        if written == 0 {
            bail!("Model file {} in archive is empty", spec.rel_path);
        }
        if verify_hashes {
            let got_hash = hex::encode(hasher.finalize());
            if !got_hash.eq_ignore_ascii_case(spec.sha256) {
                bail!(
                    "Checksum mismatch for {} (expected {}, got {})",
                    spec.rel_path,
                    spec.sha256,
                    got_hash
                );
            }
        }

        tmp_out
            .persist(&dest_path)
            .map_err(|e| anyhow::anyhow!("Failed replacing {}: {}", dest_path.display(), e.error))?;
        extracted_count += 1;
    }

    if extracted_count < REQUIRED_PANEL_MODELS.len() {
        bail!(
            "Models archive is incomplete: found {} of {} required ONNX files.",
            extracted_count,
            REQUIRED_PANEL_MODELS.len()
        );
    }

    Ok(inspect_panel_models(models_dir))
}

/// Stream-download `IterLit-AI-Models.zip` from GitHub Releases (or `url_override` /
/// `ITERLIT_MODELS_URL`), verify SHA-256 checksums for the official bundle, and atomically
/// extract all 4 ONNX models into `models_dir`.
pub fn download_and_install_panel_models<F>(
    models_dir: &Path,
    url_override: Option<&str>,
    mut on_progress: F,
) -> Result<PanelModelsStatus>
where
    F: FnMut(ModelDownloadProgress),
{
    fs::create_dir_all(models_dir).with_context(|| {
        format!(
            "Could not create AI models directory {}",
            models_dir.display()
        )
    })?;

    let url = resolve_models_bundle_url(url_override);
    let verify_hashes = url == DEFAULT_MODELS_BUNDLE_URL;

    let client = Client::builder()
        .user_agent(USER_AGENT)
        .connect_timeout(Duration::from_secs(30))
        .timeout(Duration::from_secs(600))
        .build()
        .context("Failed to create HTTP client for model download")?;

    let mut resp = client
        .get(&url)
        .send()
        .with_context(|| format!("Failed to connect to model download URL ({url})"))?;

    if !resp.status().is_success() {
        bail!(
            "Model bundle download returned HTTP {} ({url})",
            resp.status().as_u16()
        );
    }

    let total_bytes = resp.content_length().filter(|&n| n > 0);
    let mut tmp_zip = NamedTempFile::new_in(models_dir).with_context(|| {
        format!(
            "Could not create temporary download file in {}",
            models_dir.display()
        )
    })?;

    on_progress(ModelDownloadProgress {
        stage: "downloading".to_string(),
        downloaded_bytes: 0,
        total_bytes,
        fraction: Some(0.0),
    });

    let mut downloaded = 0u64;
    let mut buf = [0u8; 64 * 1024];
    let mut last_emit = Instant::now();

    loop {
        let n = resp
            .read(&mut buf)
            .context("Network error while downloading AI panel models")?;
        if n == 0 {
            break;
        }
        tmp_zip
            .write_all(&buf[..n])
            .context("Disk write error while saving AI models archive")?;
        downloaded += n as u64;

        if last_emit.elapsed() >= Duration::from_millis(120) {
            last_emit = Instant::now();
            let fraction = total_bytes.map(|tot| (downloaded as f32 / tot as f32).clamp(0.0, 1.0));
            on_progress(ModelDownloadProgress {
                stage: "downloading".to_string(),
                downloaded_bytes: downloaded,
                total_bytes,
                fraction,
            });
        }
    }
    tmp_zip.flush()?;

    on_progress(ModelDownloadProgress {
        stage: "extracting".to_string(),
        downloaded_bytes: downloaded,
        total_bytes,
        fraction: Some(1.0),
    });

    install_panel_models_from_zip(tmp_zip.path(), models_dir, verify_hashes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    #[test]
    fn inspect_panel_models_reports_missing_and_installed() {
        let tmp = tempfile::tempdir().unwrap();
        let st0 = inspect_panel_models(tmp.path());
        assert_eq!(st0.total_count, 4);
        assert_eq!(st0.installed_count, 0);
        assert!(!st0.all_installed);

        // Write files meeting min_bytes for all 4 specs
        for spec in REQUIRED_PANEL_MODELS {
            let p = tmp.path().join(spec.rel_path);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            let dummy = vec![0xABu8; spec.min_bytes as usize];
            fs::write(&p, dummy).unwrap();
        }
        let st1 = inspect_panel_models(tmp.path());
        assert_eq!(st1.installed_count, 4);
        assert!(st1.all_installed);
        assert!(st1.total_size_bytes >= 3_000_000);
    }

    #[test]
    fn install_panel_models_from_zip_extracts_and_guards_traversal_and_hash() {
        let tmp = tempfile::tempdir().unwrap();
        let zip_path = tmp.path().join("models.zip");
        let models_dir = tmp.path().join("out_models");

        // Build a synthetic ZIP with all 4 models + an unsafe path-traversal entry
        {
            let mut zw = ZipWriter::new(File::create(&zip_path).unwrap());
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
            zw.start_file("../evil.onnx", opts).unwrap();
            zw.write_all(b"should_not_be_extracted").unwrap();
            for spec in REQUIRED_PANEL_MODELS {
                zw.start_file(format!("data/models/{}", spec.rel_path), opts)
                    .unwrap();
                zw.write_all(&vec![0x55u8; spec.min_bytes as usize]).unwrap();
            }
            zw.finish().unwrap();
        }

        // Strict hash check must reject mismatched dummy content
        let err = install_panel_models_from_zip(&zip_path, &models_dir, true)
            .expect_err("expected checksum mismatch error");
        assert!(err.to_string().contains("Checksum mismatch"));

        // Non-strict extraction succeeds and skips traversal entry
        let status = install_panel_models_from_zip(&zip_path, &models_dir, false).unwrap();
        assert!(status.all_installed);
        assert_eq!(status.installed_count, 4);
        assert!(!tmp.path().join("evil.onnx").exists());
    }

    #[test]
    fn resolve_models_bundle_url_prefers_override_then_default() {
        assert_eq!(
            resolve_models_bundle_url(Some("https://example.org/custom.zip")),
            "https://example.org/custom.zip"
        );
        if std::env::var_os("ITERLIT_MODELS_URL").is_none() {
            assert_eq!(resolve_models_bundle_url(None), DEFAULT_MODELS_BUNDLE_URL);
        }
    }
}
