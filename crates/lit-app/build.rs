//! Embed `assets/icon.ico` and Windows version metadata into `iterlit.exe`
//! using the Windows SDK Resource Compiler (`rc.exe`) with zero extra crate dependencies.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=../../assets/icon.ico");
    println!("cargo:rerun-if-changed=build.rs");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap_or_default());
    let icon_path = manifest_dir.join("..").join("..").join("assets").join("icon.ico");
    if !icon_path.is_file() {
        return;
    }
    let Some(rc_exe) = find_rc_exe() else {
        println!("cargo:warning=Windows rc.exe not found; skipping embedded icon resource.");
        return;
    };

    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap_or_else(|_| ".".into()));
    let rc_file = out_dir.join("iterlit.rc");
    let res_file = out_dir.join("iterlit.res");

    let abs_icon = fs::canonicalize(&icon_path).unwrap_or(icon_path);
    let icon_str = abs_icon
        .to_string_lossy()
        .trim_start_matches(r"\\?\")
        .replace('\\', "\\\\");

    let rc_content = format!(
        r#"1 ICON "{icon_str}"

1 VERSIONINFO
FILEVERSION 0,1,0,0
PRODUCTVERSION 0,1,0,0
FILEOS 0x40004
FILETYPE 0x1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "ProductName", "IterLit"
      VALUE "FileDescription", "IterLit Academic PDF Reader & Reference Manager"
      VALUE "LegalCopyright", "Copyright (C) 2026 Bart Theeuwes (GNU AGPLv3)"
      VALUE "FileVersion", "0.1.0"
      VALUE "ProductVersion", "0.1.0"
      VALUE "OriginalFilename", "iterlit.exe"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x0409, 1200
  END
END
"#
    );

    if fs::write(&rc_file, rc_content).is_err() {
        return;
    }

    let status = Command::new(&rc_exe)
        .args(["/nologo", "/fo"])
        .arg(&res_file)
        .arg(&rc_file)
        .status();

    if status.is_ok_and(|s| s.success()) && res_file.is_file() {
        println!("cargo:rustc-link-arg-bin=iterlit={}", res_file.display());
    }
}

fn find_rc_exe() -> Option<PathBuf> {
    // 1. Check PATH directly
    if Command::new("rc.exe")
        .arg("/?")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok()
    {
        return Some(PathBuf::from("rc.exe"));
    }

    // 2. Search standard Windows 10/11 SDK locations (newest version first)
    let kits_bin = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    if let Ok(entries) = fs::read_dir(kits_bin) {
        let mut versions: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        versions.sort();
        versions.reverse();
        for vdir in versions {
            for arch in ["x64", "arm64", "x86"] {
                let cand = vdir.join(arch).join("rc.exe");
                if cand.is_file() {
                    return Some(cand);
                }
            }
        }
    }
    None
}
