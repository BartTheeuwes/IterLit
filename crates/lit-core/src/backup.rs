use crate::models::BackupEntry;
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use rusqlite::{Connection, backup::Backup};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Return (and create if needed) the `<db_dir>/backups/` directory.
pub fn get_backups_dir(db_path: &Path) -> Result<PathBuf> {
    let bdir = db_path.parent().unwrap_or_else(|| Path::new(".")).join("backups");
    fs::create_dir_all(&bdir)?;
    Ok(bdir)
}

fn system_time_to_iso(st: SystemTime) -> String {
    let dt: DateTime<Utc> = st.into();
    dt.to_rfc3339()
}

fn collect_backup_files(bdir: &Path) -> Result<Vec<(PathBuf, SystemTime, u64)>> {
    let mut items = Vec::new();
    if !bdir.is_dir() {
        return Ok(items);
    }
    for entry in fs::read_dir(bdir)? {
        let entry = match entry {
            Ok(e) => e,
            Err(_) => continue,
        };
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !(name.starts_with("iterlit_") || name.starts_with("litreader_"))
            || !name.ends_with(".db")
        {
            continue;
        }
        if let Ok(meta) = entry.metadata() {
            let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            items.push((path, mtime, meta.len()));
        }
    }
    // Newest first; tie-break by filename descending so rapid backups in same second stay deterministic
    items.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.0.cmp(&a.0)));
    Ok(items)
}

/// List existing rolling SQLite backup snapshots newest-first.
pub fn list_backups(db_path: &Path) -> Result<Vec<BackupEntry>> {
    let bdir = get_backups_dir(db_path)?;
    let files = collect_backup_files(&bdir)?;
    Ok(files
        .into_iter()
        .map(|(path, mtime, size_bytes)| BackupEntry {
            filename: path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_string(),
            path: path.to_string_lossy().into_owned(),
            size_bytes,
            created_at: system_time_to_iso(mtime),
        })
        .collect())
}

/// Perform an atomic online SQLite backup using `rusqlite::backup::Backup`
/// and prune snapshots older than the newest `keep`.
pub fn create_rolling_backup(db_path: &Path, keep: usize) -> Result<BackupEntry> {
    let bdir = get_backups_dir(db_path)?;
    let now = Utc::now();
    let ts = now.format("%Y-%m-%d_%H%M%S").to_string();
    let mut dest = bdir.join(format!("iterlit_{ts}.db"));
    if dest.exists() {
        let ms = now.timestamp_subsec_millis();
        dest = bdir.join(format!("iterlit_{ts}_{ms:03}.db"));
        let mut ctr = 1u32;
        while dest.exists() {
            dest = bdir.join(format!("iterlit_{ts}_{ms:03}_{ctr}.db"));
            ctr += 1;
        }
    }

    {
        let src_conn = Connection::open(db_path)
            .with_context(|| format!("Failed to open source SQLite DB at {}", db_path.display()))?;
        let _ = src_conn.busy_timeout(Duration::from_millis(5000));
        let mut dst_conn = Connection::open(&dest)
            .with_context(|| format!("Failed to create backup DB at {}", dest.display()))?;
        let backup = Backup::new(&src_conn, &mut dst_conn)?;
        backup.run_to_completion(100, Duration::from_millis(10), None)?;
    }

    // Prune oldest snapshots beyond `keep`
    let keep_n = keep.max(1);
    let all_snaps = collect_backup_files(&bdir)?;
    for (old_path, _, _) in all_snaps.into_iter().skip(keep_n) {
        let _ = fs::remove_file(old_path);
    }

    let meta = fs::metadata(&dest)?;
    let mtime = meta.modified().unwrap_or_else(|_| SystemTime::now());
    Ok(BackupEntry {
        filename: dest
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string(),
        path: dest.to_string_lossy().into_owned(),
        size_bytes: meta.len(),
        created_at: system_time_to_iso(mtime),
    })
}

/// Create a rolling backup once per UTC calendar day (fast no-op if today's backup already exists).
pub fn ensure_daily_backup(db_path: &Path, keep: usize) -> Result<Option<BackupEntry>> {
    if !db_path.is_file() {
        return Ok(None);
    }
    let bdir = get_backups_dir(db_path)?;
    let today = Utc::now().format("%Y-%m-%d");
    let today_prefix = format!("iterlit_{today}_");
    let legacy_prefix = format!("litreader_{today}_");
    if let Ok(entries) = fs::read_dir(&bdir) {
        for entry in entries.flatten() {
            if let Some(name) = entry.file_name().to_str()
                && (name.starts_with(&today_prefix) || name.starts_with(&legacy_prefix))
                && name.ends_with(".db")
            {
                return Ok(None);
            }
        }
    }
    create_rolling_backup(db_path, keep).map(Some)
}
