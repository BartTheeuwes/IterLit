use anyhow::{Context, Result, bail};
use once_cell::sync::Lazy;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::NamedTempFile;
use uuid::Uuid;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

pub const MANIFEST_ID: &str = "e7b4c2d1-9a68-4f13-b52e-84c9a1f73d06";
pub const MANIFEST_VERSION: &str = "1.0.0.0";

pub const REL_TYPE_TASKPANES: &str =
    "http://schemas.microsoft.com/office/2011/relationships/webextensiontaskpanes";
pub const REL_TYPE_WEBEXT: &str =
    "http://schemas.microsoft.com/office/2011/relationships/webextension";
pub const CT_WEBEXT: &str = "application/vnd.ms-office.webextension+xml";
pub const CT_TASKPANES: &str = "application/vnd.ms-office.webextensiontaskpanes+xml";

static RID_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r#"\bId="rId(\d+)""#).unwrap());
static CLOSE_TASKPANES_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"</([a-zA-Z0-9_]+:)?taskpanes>").unwrap());

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct NormalTemplateStatus {
    pub normal_template_path: String,
    pub normal_template_exists: bool,
    pub normal_template_installed: bool,
    pub normal_template_has_backup: bool,
    pub word_running: bool,
    pub message: Option<String>,
}

fn webextension_xml(instance_guid: &str, auto_open: bool) -> String {
    let props = if auto_open {
        r#"<we:properties><we:property name="Office.AutoShowTaskpaneWithDocument" value="true"/></we:properties>"#
    } else {
        "<we:properties/>"
    };
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><we:webextension xmlns:we="http://schemas.microsoft.com/office/webextensions/webextension/2010/11" id="{{{instance_guid}}}"><we:reference id="{MANIFEST_ID}" version="{MANIFEST_VERSION}" store="developer" storeType="Registry"/><we:alternateReferences/>{props}<we:bindings/><we:snapshot xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"/></we:webextension>"#
    )
}

fn taskpanes_xml(rel_id: &str, visibility: u8) -> String {
    let vis = if visibility != 0 { "1" } else { "0" };
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><wetp:taskpanes xmlns:wetp="http://schemas.microsoft.com/office/webextensions/taskpanes/2010/11"><wetp:taskpane dockstate="right" visibility="{vis}" width="360" row="1"><wetp:webextensionref xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" r:id="{rel_id}"/></wetp:taskpane></wetp:taskpanes>"#
    )
}

fn taskpanes_rels_xml(target_file: &str, rel_id: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="{rel_id}" Type="{REL_TYPE_WEBEXT}" Target="{target_file}"/></Relationships>"#
    )
}

fn next_rid(rels_xml: &str) -> String {
    let max_num = RID_RE
        .captures_iter(rels_xml)
        .filter_map(|c| c.get(1)?.as_str().parse::<u32>().ok())
        .max()
        .unwrap_or(0);
    format!("rId{}", max_num + 1)
}

fn read_zip_string(zin: &mut ZipArchive<File>, name: &str) -> Result<String> {
    let mut f = zin
        .by_name(name)
        .with_context(|| format!("Missing OOXML part: {name}"))?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf)?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// Create a valid minimal blank `.docx` with LitReader Cite pre-enabled & auto-opening.
pub fn create_litreader_starter_docx(out_path: &Path) -> Result<PathBuf> {
    if let Some(parent) = out_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }

    let inst_guid = Uuid::new_v4().to_string();
    let content_types = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/><Override PartName="/word/webextensions/webextension1.xml" ContentType="{CT_WEBEXT}"/><Override PartName="/word/webextensions/taskpanes.xml" ContentType="{CT_TASKPANES}"/></Types>"#
    );
    let root_rels = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/><Relationship Id="rId2" Type="{REL_TYPE_TASKPANES}" Target="word/webextensions/taskpanes.xml"/></Relationships>"#
    );
    let document_xml = concat!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
        "<w:body><w:p><w:r><w:t></w:t></w:r></w:p><w:sectPr/></w:body></w:document>"
    );

    let file = File::create(out_path)
        .with_context(|| format!("Failed to create starter docx: {}", out_path.display()))?;
    let mut zf = ZipWriter::new(file);
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

    zf.start_file("[Content_Types].xml", opts)?;
    zf.write_all(content_types.as_bytes())?;

    zf.start_file("_rels/.rels", opts)?;
    zf.write_all(root_rels.as_bytes())?;

    zf.start_file("word/document.xml", opts)?;
    zf.write_all(document_xml.as_bytes())?;

    zf.start_file("word/webextensions/webextension1.xml", opts)?;
    zf.write_all(webextension_xml(&inst_guid, true).as_bytes())?;

    zf.start_file("word/webextensions/taskpanes.xml", opts)?;
    zf.write_all(taskpanes_xml("rId1", 1).as_bytes())?;

    zf.start_file("word/webextensions/_rels/taskpanes.xml.rels", opts)?;
    zf.write_all(taskpanes_rels_xml("webextension1.xml", "rId1").as_bytes())?;

    zf.finish()?;
    Ok(out_path.to_path_buf())
}

/// Inject the LitReader Cite WebExtension into an existing `.docx` or `.dotm` file safely.
/// Preserves all existing document content, styles, macros, images, comments, and other add-ins.
/// Returns `(output_path, already_enabled)`.
pub fn enable_litreader_in_docx(
    src_path: &Path,
    dst_path: Option<&Path>,
    auto_open: bool,
) -> Result<(PathBuf, bool)> {
    if !src_path.is_file() {
        bail!("Word file not found: {}", src_path.display());
    }
    let target_path = dst_path.unwrap_or(src_path).to_path_buf();
    if let Some(parent) = target_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }

    let manifest_low = MANIFEST_ID.to_ascii_lowercase();
    let in_file = File::open(src_path)?;
    let mut zin = ZipArchive::new(in_file)?;

    let mut names = Vec::with_capacity(zin.len());
    for i in 0..zin.len() {
        if let Ok(entry) = zin.by_index(i) {
            names.push(entry.name().to_string());
        }
    }

    // Check if LitReader Cite is already embedded
    for n in &names {
        if n.starts_with("word/webextensions/webextension") && n.ends_with(".xml")
            && let Ok(txt) = read_zip_string(&mut zin, n)
            && txt.to_ascii_lowercase().contains(&manifest_low)
        {
            drop(zin);
            if target_path != src_path {
                fs::copy(src_path, &target_path)?;
            }
            return Ok((target_path, true));
        }
    }

    let name_set: HashSet<&str> = names.iter().map(String::as_str).collect();
    let mut idx = 1usize;
    while name_set.contains(format!("word/webextensions/webextension{idx}.xml").as_str()) {
        idx += 1;
    }
    let ext_filename = format!("webextension{idx}.xml");
    let ext_part = format!("word/webextensions/{ext_filename}");
    let inst_guid = Uuid::new_v4().to_string();

    // Update [Content_Types].xml
    let mut ct_xml = read_zip_string(&mut zin, "[Content_Types].xml")?;
    if !ct_xml.contains(&format!(r#"PartName="/{ext_part}""#)) {
        ct_xml = ct_xml.replace(
            "</Types>",
            &format!(r#"<Override PartName="/{ext_part}" ContentType="{CT_WEBEXT}"/></Types>"#),
        );
    }
    if !ct_xml.contains(r#"PartName="/word/webextensions/taskpanes.xml""#) {
        ct_xml = ct_xml.replace(
            "</Types>",
            &format!(
                r#"<Override PartName="/word/webextensions/taskpanes.xml" ContentType="{CT_TASKPANES}"/></Types>"#
            ),
        );
    }

    // Update _rels/.rels
    let mut root_rels = read_zip_string(&mut zin, "_rels/.rels")?;
    if !root_rels.contains(REL_TYPE_TASKPANES) {
        let rid = next_rid(&root_rels);
        root_rels = root_rels.replace(
            "</Relationships>",
            &format!(
                r#"<Relationship Id="{rid}" Type="{REL_TYPE_TASKPANES}" Target="word/webextensions/taskpanes.xml"/></Relationships>"#
            ),
        );
    }

    let tp_rels_part = "word/webextensions/_rels/taskpanes.xml.rels";
    let tp_part = "word/webextensions/taskpanes.xml";
    let vis_attr = if auto_open { "1" } else { "0" };

    let (tp_xml, tp_rels) = if name_set.contains(tp_rels_part) && name_set.contains(tp_part) {
        let mut tp_rels = read_zip_string(&mut zin, tp_rels_part)?;
        let new_rid = next_rid(&tp_rels);
        tp_rels = tp_rels.replace(
            "</Relationships>",
            &format!(
                r#"<Relationship Id="{new_rid}" Type="{REL_TYPE_WEBEXT}" Target="{ext_filename}"/></Relationships>"#
            ),
        );
        let mut tp_xml = read_zip_string(&mut zin, tp_part)?;
        let pane_tag = format!(
            r#"<wetp:taskpane dockstate="right" visibility="{vis_attr}" width="360" row="1"><wetp:webextensionref xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" r:id="{new_rid}"/></wetp:taskpane>"#
        );
        if tp_xml.contains("</wetp:taskpanes>") {
            tp_xml = tp_xml.replace("</wetp:taskpanes>", &format!("{pane_tag}</wetp:taskpanes>"));
        } else {
            tp_xml = CLOSE_TASKPANES_RE
                .replace(&tp_xml, format!("{pane_tag}</${{1}}taskpanes>"))
                .into_owned();
        }
        (tp_xml, tp_rels)
    } else {
        (
            taskpanes_xml("rId1", if auto_open { 1 } else { 0 }),
            taskpanes_rels_xml(&ext_filename, "rId1"),
        )
    };

    let skip_parts: HashSet<&str> = HashSet::from([
        "[Content_Types].xml",
        "_rels/.rels",
        tp_part,
        tp_rels_part,
    ]);

    let parent_dir = target_path.parent().unwrap_or_else(|| Path::new("."));
    let tmp = NamedTempFile::new_in(parent_dir)?;
    {
        let mut zout = ZipWriter::new(tmp.as_file());
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

        for i in 0..zin.len() {
            let mut item = zin.by_index(i)?;
            let fname = item.name().to_string();
            if skip_parts.contains(fname.as_str()) {
                continue;
            }
            if item.is_dir() {
                zout.add_directory(fname, opts)?;
            } else {
                let mut data = Vec::new();
                item.read_to_end(&mut data)?;
                zout.start_file(fname, opts)?;
                zout.write_all(&data)?;
            }
        }

        zout.start_file("[Content_Types].xml", opts)?;
        zout.write_all(ct_xml.as_bytes())?;

        zout.start_file("_rels/.rels", opts)?;
        zout.write_all(root_rels.as_bytes())?;

        zout.start_file(&ext_part, opts)?;
        zout.write_all(webextension_xml(&inst_guid, auto_open).as_bytes())?;

        zout.start_file(tp_part, opts)?;
        zout.write_all(tp_xml.as_bytes())?;

        zout.start_file(tp_rels_part, opts)?;
        zout.write_all(tp_rels.as_bytes())?;

        zout.finish()?;
    }

    // Release input file handle before replacing target_path (required on Windows!)
    drop(zin);

    tmp.persist(&target_path)
        .map_err(|e| anyhow::anyhow!("Failed to replace {}: {}", target_path.display(), e.error))?;
    Ok((target_path, false))
}

/// Cleanly remove ONLY the LitReader Cite WebExtension from a `.docx` or `.dotm` file,
/// preserving all user styles, macros, content, and any other Word add-ins.
/// Returns `Ok(true)` if LitReader Cite was present and removed.
pub fn remove_litreader_from_ooxml(target_path: &Path) -> Result<bool> {
    if !target_path.is_file() {
        return Ok(false);
    }

    let manifest_low = MANIFEST_ID.to_ascii_lowercase();
    let in_file = File::open(target_path)?;
    let mut zin = ZipArchive::new(in_file)?;

    let mut names = Vec::with_capacity(zin.len());
    for i in 0..zin.len() {
        if let Ok(entry) = zin.by_index(i) {
            names.push(entry.name().to_string());
        }
    }

    let mut matching_parts = Vec::new();
    for n in &names {
        if n.starts_with("word/webextensions/webextension") && n.ends_with(".xml")
            && let Ok(txt) = read_zip_string(&mut zin, n)
            && txt.to_ascii_lowercase().contains(&manifest_low)
        {
            matching_parts.push(n.clone());
        }
    }
    if matching_parts.is_empty() {
        return Ok(false);
    }

    let matching_set: HashSet<&str> = matching_parts.iter().map(String::as_str).collect();
    let matching_files: HashSet<String> = matching_parts
        .iter()
        .filter_map(|p| Path::new(p).file_name().and_then(|f| f.to_str()).map(String::from))
        .collect();
    let remaining_webexts: Vec<&String> = names
        .iter()
        .filter(|n| {
            n.starts_with("word/webextensions/webextension")
                && n.ends_with(".xml")
                && !matching_set.contains(n.as_str())
        })
        .collect();

    let mut ct_xml = read_zip_string(&mut zin, "[Content_Types].xml")?;
    let mut root_rels = read_zip_string(&mut zin, "_rels/.rels")?;
    let tp_part = "word/webextensions/taskpanes.xml";
    let tp_rels_part = "word/webextensions/_rels/taskpanes.xml.rels";

    let mut skip_parts: HashSet<String> = matching_parts.iter().cloned().collect();
    skip_parts.insert("[Content_Types].xml".to_string());
    skip_parts.insert("_rels/.rels".to_string());
    skip_parts.insert(tp_part.to_string());
    skip_parts.insert(tp_rels_part.to_string());

    for mp in &matching_parts {
        let re = Regex::new(&format!(
            r#"<Override[^>]*PartName="/{}"[^>]*/>\s*"#,
            regex::escape(mp)
        ))?;
        ct_xml = re.replace_all(&ct_xml, "").into_owned();
    }

    let (new_tp_xml, new_tp_rels) = if remaining_webexts.is_empty() {
        let re_ct = Regex::new(
            r#"<Override[^>]*PartName="/word/webextensions/taskpanes\.xml"[^>]*/>\s*"#,
        )?;
        ct_xml = re_ct.replace_all(&ct_xml, "").into_owned();
        let re_rel = Regex::new(&format!(
            r#"<Relationship[^>]*Type="{}"[^>]*/>\s*"#,
            regex::escape(REL_TYPE_TASKPANES)
        ))?;
        root_rels = re_rel.replace_all(&root_rels, "").into_owned();
        (None, None)
    } else {
        let name_set: HashSet<&str> = names.iter().map(String::as_str).collect();
        let mut tp_rels = if name_set.contains(tp_rels_part) {
            read_zip_string(&mut zin, tp_rels_part)?
        } else {
            String::new()
        };
        let mut tp_xml = if name_set.contains(tp_part) {
            read_zip_string(&mut zin, tp_part)?
        } else {
            String::new()
        };

        let mut removed_rids = Vec::new();
        for mf in &matching_files {
            let re_find = Regex::new(&format!(
                r#"<Relationship[^>]*Id="([^"]+)"[^>]*Target="(?:[^"]*/)?{}"[^>]*/>"#,
                regex::escape(mf)
            ))?;
            for cap in re_find.captures_iter(&tp_rels) {
                if let Some(m) = cap.get(1) {
                    removed_rids.push(m.as_str().to_string());
                }
            }
            let re_strip = Regex::new(&format!(
                r#"<Relationship[^>]*Target="(?:[^"]*/)?{}"[^>]*/>\s*"#,
                regex::escape(mf)
            ))?;
            tp_rels = re_strip.replace_all(&tp_rels, "").into_owned();
        }
        for rid in &removed_rids {
            let re_tp = Regex::new(&format!(
                r#"(?s)<[a-zA-Z0-9_]+:taskpane\b[^>]*>.*?r:id="{}".*?</[a-zA-Z0-9_]+:taskpane>\s*"#,
                regex::escape(rid)
            ))?;
            tp_xml = re_tp.replace_all(&tp_xml, "").into_owned();
        }
        (Some(tp_xml), Some(tp_rels))
    };

    let parent_dir = target_path.parent().unwrap_or_else(|| Path::new("."));
    let tmp = NamedTempFile::new_in(parent_dir)?;
    {
        let mut zout = ZipWriter::new(tmp.as_file());
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

        for i in 0..zin.len() {
            let mut item = zin.by_index(i)?;
            let fname = item.name().to_string();
            if skip_parts.contains(&fname) {
                continue;
            }
            if item.is_dir() {
                zout.add_directory(fname, opts)?;
            } else {
                let mut data = Vec::new();
                item.read_to_end(&mut data)?;
                zout.start_file(fname, opts)?;
                zout.write_all(&data)?;
            }
        }

        zout.start_file("[Content_Types].xml", opts)?;
        zout.write_all(ct_xml.as_bytes())?;

        zout.start_file("_rels/.rels", opts)?;
        zout.write_all(root_rels.as_bytes())?;

        if let Some(tp_xml) = new_tp_xml {
            zout.start_file(tp_part, opts)?;
            zout.write_all(tp_xml.as_bytes())?;
        }
        if let Some(tp_rels) = new_tp_rels {
            zout.start_file(tp_rels_part, opts)?;
            zout.write_all(tp_rels.as_bytes())?;
        }

        zout.finish()?;
    }

    drop(zin);
    tmp.persist(target_path)
        .map_err(|e| anyhow::anyhow!("Failed to replace {}: {}", target_path.display(), e.error))?;
    Ok(true)
}

/// Locate Microsoft Word's global default template (`Normal.dotm`) on Windows or macOS.
pub fn find_normal_template_path() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("APPDATA").map(|appdata| {
            PathBuf::from(appdata)
                .join("Microsoft")
                .join("Templates")
                .join("Normal.dotm")
        })
    }
    #[cfg(target_os = "macos")]
    {
        directories::BaseDirs::new().map(|b| {
            b.home_dir()
                .join("Library")
                .join("Group Containers")
                .join("UBF8T346G9.Office")
                .join("User Content.localized")
                .join("Templates.localized")
                .join("Normal.dotm")
        })
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        None
    }
}

fn is_file_exclusively_locked(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    OpenOptions::new().read(true).write(true).open(path).is_err()
}

/// Best-effort check for whether Microsoft Word is currently running or actively locking `Normal.dotm`.
pub fn is_word_running() -> bool {
    let mut process_checked = false;

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        if let Ok(output) = Command::new("tasklist")
            .args(["/FI", "IMAGENAME eq WINWORD.EXE", "/NH"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        {
            process_checked = output.status.success();
            let stdout = String::from_utf8_lossy(&output.stdout).to_ascii_lowercase();
            if stdout.contains("winword.exe") {
                return true;
            }
        }
    }

    #[cfg(target_os = "macos")]
    {
        if let Ok(output) = Command::new("pgrep")
            .args(["-x", "Microsoft Word"])
            .output()
        {
            process_checked = true;
            if output.status.success() {
                return true;
            }
        }
    }

    if let Some(norm) = find_normal_template_path()
        && let Some(parent) = norm.parent()
        && parent.join("~$Normal.dotm").exists()
        && (!process_checked || is_file_exclusively_locked(&norm))
    {
        return true;
    }

    false
}

/// Return true if LitReader Cite's WebExtension manifest ID is already present inside `path`.
pub fn is_litreader_installed_in_ooxml(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    let Ok(file) = File::open(path) else {
        return false;
    };
    let Ok(mut zin) = ZipArchive::new(file) else {
        return false;
    };
    let manifest_low = MANIFEST_ID.to_ascii_lowercase();
    for i in 0..zin.len() {
        let Ok(mut entry) = zin.by_index(i) else {
            continue;
        };
        let name = entry.name().to_string();
        if name.starts_with("word/webextensions/webextension") && name.ends_with(".xml") {
            let mut buf = Vec::new();
            if entry.read_to_end(&mut buf).is_ok()
                && String::from_utf8_lossy(&buf)
                    .to_ascii_lowercase()
                    .contains(&manifest_low)
            {
                return true;
            }
        }
    }
    false
}

pub fn get_normal_template_status() -> NormalTemplateStatus {
    let norm = find_normal_template_path();
    let mut exists = false;
    let mut installed = false;
    let mut has_backup = false;
    if let Some(ref p) = norm {
        exists = p.is_file();
        if exists {
            installed = is_litreader_installed_in_ooxml(p);
        }
        if let Some(parent) = p.parent() {
            has_backup = parent.join("Normal.dotm.litreader-backup").is_file();
        }
    }
    NormalTemplateStatus {
        normal_template_path: norm
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default(),
        normal_template_exists: exists,
        normal_template_installed: installed,
        normal_template_has_backup: has_backup,
        word_running: is_word_running(),
        message: None,
    }
}

/// Safely embed LitReader Cite into Word's global `Normal.dotm` template so every new
/// blank Word document (`Ctrl+N`) automatically includes LitReader Cite.
pub fn install_litreader_in_normal_template(auto_open: bool) -> Result<NormalTemplateStatus> {
    let Some(norm) = find_normal_template_path() else {
        bail!("Automatic Normal.dotm installation is supported on Windows and macOS.");
    };
    if !norm.is_file() {
        bail!(
            "Word's default template was not found at {}. Open Microsoft Word once, close it so Word creates Normal.dotm, and try again.",
            norm.display()
        );
    }
    if is_word_running() {
        bail!(
            "Microsoft Word is currently open. Please close all Word windows first so Word does not overwrite Normal.dotm on exit, then click again."
        );
    }

    if let Some(parent) = norm.parent() {
        let backup = parent.join("Normal.dotm.litreader-backup");
        if !backup.exists() {
            fs::copy(&norm, &backup)?;
        }
    }

    if is_litreader_installed_in_ooxml(&norm) {
        remove_litreader_from_ooxml(&norm)?;
    }
    enable_litreader_in_docx(&norm, Some(&norm), auto_open)?;

    let mut st = get_normal_template_status();
    st.message = Some(
        "Installed LitReader Cite in Word's default template (Normal.dotm)! Every new blank Word document will now automatically include LitReader Cite on the References & Home tabs."
            .to_string(),
    );
    Ok(st)
}

/// Cleanly remove LitReader Cite from Word's global `Normal.dotm` template.
pub fn remove_litreader_from_normal_template() -> Result<NormalTemplateStatus> {
    let Some(norm) = find_normal_template_path() else {
        let mut st = get_normal_template_status();
        st.message = Some("Normal.dotm was not found; nothing to remove.".to_string());
        return Ok(st);
    };
    if !norm.is_file() {
        let mut st = get_normal_template_status();
        st.message = Some("Normal.dotm was not found; nothing to remove.".to_string());
        return Ok(st);
    }
    if is_word_running() {
        bail!(
            "Microsoft Word is currently open. Please close all Word windows first, then try removing again."
        );
    }
    let removed = remove_litreader_from_ooxml(&norm)?;
    let mut st = get_normal_template_status();
    st.message = Some(if removed {
        "Removed LitReader Cite from Normal.dotm cleanly (your styles & macros were preserved)."
            .to_string()
    } else {
        "LitReader Cite was not present in Normal.dotm.".to_string()
    });
    Ok(st)
}
