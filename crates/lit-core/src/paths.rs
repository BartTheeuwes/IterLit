use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

/// Resolved runtime filesystem locations for IterLit desktop & bridge services.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimePaths {
    pub root_dir: PathBuf,
    pub data_dir: PathBuf,
    pub pdfs_dir: PathBuf,
    pub models_dir: PathBuf,
    pub styles_dir: PathBuf,
    pub bin_dir: PathBuf,
    pub certs_dir: PathBuf,
    pub word_addin_dir: PathBuf,
    pub extension_dir: PathBuf,
    pub assets_dir: PathBuf,
    pub db_path: PathBuf,
}

fn env_nonempty(primary: &str, legacy: &str) -> Option<PathBuf> {
    env::var_os(primary)
        .filter(|v| !v.is_empty())
        .or_else(|| env::var_os(legacy).filter(|v| !v.is_empty()))
        .map(PathBuf::from)
}

fn looks_like_app_root(dir: &Path) -> bool {
    let has_data = dir.join("data").is_dir();
    let has_pdfs = dir.join("pdfs").is_dir();
    let has_word = dir.join("word_addin").is_dir();
    let has_bin = dir.join("bin").is_dir();
    let has_assets = dir.join("assets").is_dir();
    let has_cargo = dir.join("Cargo.toml").is_file() && dir.join("crates").is_dir();
    has_cargo
        || (has_data && (has_pdfs || has_word || has_bin || has_assets))
        || (has_word && (has_bin || has_assets))
}

fn find_root_upwards(start: &Path) -> Option<PathBuf> {
    let mut cur = Some(start);
    for _ in 0..6 {
        let dir = cur?;
        if looks_like_app_root(dir) {
            return Some(dir.to_path_buf());
        }
        cur = dir.parent();
    }
    None
}

/// Resolve the SQLite database path inside `data_dir`:
/// uses `iterlit.db` when present, seamlessly falls back to an existing legacy
/// `litreader.db` so upgraded libraries are never orphaned, and defaults to
/// `iterlit.db` on fresh installs.
fn resolve_db_path(data_dir: &Path) -> PathBuf {
    let iterlit_db = data_dir.join("iterlit.db");
    if iterlit_db.is_file() {
        return iterlit_db;
    }
    let legacy_db = data_dir.join("litreader.db");
    if legacy_db.is_file() {
        return legacy_db;
    }
    iterlit_db
}

fn is_dir_writable(dir: &Path) -> bool {
    let probe = dir.join(".iterlit_write_probe");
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
}

impl RuntimePaths {
    /// Construct runtime paths rooted at a specific workspace/install directory,
    /// without inspecting environment overrides.
    pub fn from_root(root_dir: PathBuf) -> Self {
        let data_dir = root_dir.join("data");
        let pdfs_dir = root_dir.join("pdfs");
        let models_dir = data_dir.join("models");
        let styles_dir = data_dir.join("styles");
        let bin_dir = root_dir.join("bin");
        let certs_dir = data_dir.join("certs");
        let word_addin_dir = root_dir.join("word_addin");
        let extension_dir = root_dir.join("browser_extension");
        let assets_dir = root_dir.join("assets");
        let db_path = resolve_db_path(&data_dir);
        Self {
            root_dir,
            data_dir,
            pdfs_dir,
            models_dir,
            styles_dir,
            bin_dir,
            certs_dir,
            word_addin_dir,
            extension_dir,
            assets_dir,
            db_path,
        }
    }

    /// Detect runtime paths honoring `ITERLIT_*` (and legacy `LITREADER_*`) overrides,
    /// resolving relative to the executable or working directory for portable/dev builds,
    /// and automatically using the OS user data directory when installed into a read-only
    /// location (such as `Program Files` or `/Applications`).
    pub fn detect() -> Self {
        let root_dir = Self::detect_root_dir();

        let default_writable_base = if is_dir_writable(&root_dir) {
            root_dir.clone()
        } else if let Some(proj) = directories::ProjectDirs::from("app", "IterLit", "IterLit") {
            proj.data_local_dir().to_path_buf()
        } else {
            root_dir.clone()
        };

        let data_dir = env_nonempty("ITERLIT_DATA_DIR", "LITREADER_DATA_DIR")
            .unwrap_or_else(|| default_writable_base.join("data"));
        let pdfs_dir = env_nonempty("ITERLIT_PDFS_DIR", "LITREADER_PDFS_DIR")
            .unwrap_or_else(|| default_writable_base.join("pdfs"));
        let bundled_models = root_dir.join("data").join("models");
        let models_dir = env_nonempty("ITERLIT_MODELS_DIR", "LITREADER_MODELS_DIR").unwrap_or_else(
            || {
                let has_primary =
                    |dir: &Path| dir.join("figpanel_yolov12").join("v4.onnx").is_file();
                let user_models = data_dir.join("models");
                if has_primary(&user_models) || !has_primary(&bundled_models) {
                    user_models
                } else {
                    bundled_models
                }
            },
        );
        let styles_dir = env_nonempty("ITERLIT_STYLES_DIR", "LITREADER_STYLES_DIR")
            .unwrap_or_else(|| data_dir.join("styles"));
        let bin_dir = root_dir.join("bin");
        let certs_dir = data_dir.join("certs");
        let word_addin_dir = env_nonempty("ITERLIT_WORD_ADDIN_DIR", "LITREADER_WORD_ADDIN_DIR")
            .unwrap_or_else(|| root_dir.join("word_addin"));
        let extension_dir = root_dir.join("browser_extension");
        let assets_dir = root_dir.join("assets");
        let db_path = resolve_db_path(&data_dir);

        Self {
            root_dir,
            data_dir,
            pdfs_dir,
            models_dir,
            styles_dir,
            bin_dir,
            certs_dir,
            word_addin_dir,
            extension_dir,
            assets_dir,
            db_path,
        }
    }

    fn detect_root_dir() -> PathBuf {
        if let Some(root) = env_nonempty("ITERLIT_ROOT_DIR", "LITREADER_ROOT_DIR") {
            return root;
        }

        if let Ok(exe) = env::current_exe()
            && let Some(exe_dir) = exe.parent()
            && let Some(found) = find_root_upwards(exe_dir)
        {
            return found;
        }

        if let Ok(cwd) = env::current_dir()
            && let Some(found) = find_root_upwards(&cwd)
        {
            return found;
        }

        if let Ok(exe) = env::current_exe()
            && let Some(exe_dir) = exe.parent()
        {
            return exe_dir.to_path_buf();
        }

        env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
    }

    /// Ensure writable runtime directories (`data`, `pdfs`, `models`, `styles`, `certs`) exist.
    pub fn ensure_dirs(&self) -> Result<()> {
        fs::create_dir_all(&self.data_dir)?;
        fs::create_dir_all(&self.pdfs_dir)?;
        if !self.models_dir.is_dir() {
            fs::create_dir_all(&self.models_dir)?;
        }
        fs::create_dir_all(&self.styles_dir)?;
        fs::create_dir_all(&self.certs_dir)?;
        Ok(())
    }
}
