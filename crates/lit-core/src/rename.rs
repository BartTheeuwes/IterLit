use crate::db::Database;
use crate::models::PaperSummary;
use anyhow::Result;
use once_cell::sync::Lazy;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use unicode_normalization::UnicodeNormalization;

static NON_ALNUM_ASCII_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"[^A-Za-z0-9]+").unwrap());
static WORD_ASCII_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"[A-Za-z0-9]+").unwrap());
static SINGLE_INITIAL_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^[A-Z]\.?$").unwrap());

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenamePdfResult {
    pub renamed: bool,
    pub old_name: String,
    pub new_name: String,
    pub new_path: Option<PathBuf>,
    pub supplements_renamed: usize,
}

fn nfkd_ascii(text: &str) -> String {
    text.nfkd().filter(|c| c.is_ascii()).collect()
}

fn ascii_slug(text: &str, max_len: usize) -> String {
    let ascii = nfkd_ascii(text);
    let mut norm = NON_ALNUM_ASCII_RE
        .replace_all(&ascii, "_")
        .trim_matches('_')
        .to_string();
    if norm.len() > max_len {
        let mut cut = &norm[..max_len];
        if let Some(pos) = cut.rfind('_')
            && pos > 0
        {
            cut = &cut[..pos];
        }
        norm = cut.trim_matches('_').to_string();
    }
    norm
}

/// Split first author from comma/semicolon-separated author string without lookaround regex.
fn first_author_chunk(authors: &str) -> &str {
    let semi_first = authors.split(';').next().unwrap_or(authors);
    let bytes = semi_first.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b',' {
            let after = semi_first[idx + 1..].trim_start();
            let mut chars = after.chars();
            if let (Some(c1), Some(c2)) = (chars.next(), chars.next())
                && c1.is_ascii_uppercase()
                && c2.is_ascii_lowercase()
            {
                return semi_first[..idx].trim();
            }
        }
    }
    semi_first.trim()
}

fn extract_first_surname(paper: &PaperSummary) -> String {
    let first = if let Some(a0) = paper.authors_list.first() {
        a0.trim()
    } else if !paper.authors.is_empty() {
        first_author_chunk(&paper.authors)
    } else {
        ""
    };

    if first.is_empty() {
        return "Paper".to_string();
    }

    let surname = if let Some((left, _)) = first.split_once(',') {
        left.trim()
    } else {
        let parts: Vec<&str> = first
            .split_whitespace()
            .filter(|t| !t.is_empty() && !SINGLE_INITIAL_RE.is_match(t))
            .collect();
        if let Some(last) = parts.last() {
            *last
        } else {
            first.split_whitespace().next().unwrap_or("Paper")
        }
    };

    let slug = ascii_slug(surname, 24);
    if slug.is_empty() {
        "Paper".to_string()
    } else {
        slug
    }
}

/// Build `FirstAuthor_Year_Short_Title[_suffix].pdf` (Windows/macOS/Linux safe),
/// matching `library_extras.py::build_clean_pdf_filename`.
pub fn build_clean_pdf_filename(paper: &PaperSummary, suffix: &str) -> String {
    let surname = extract_first_surname(paper);
    let year_part = paper
        .year
        .map(|y| y.to_string())
        .unwrap_or_else(|| "nd".to_string());

    let ascii_title = nfkd_ascii(&paper.title);
    let mut short_words: Vec<&str> = Vec::new();
    let mut cur_len = 0usize;
    for m in WORD_ASCII_RE.find_iter(&ascii_title) {
        let w = m.as_str();
        if short_words.len() >= 7 || cur_len + w.len() + 1 > 48 {
            break;
        }
        short_words.push(w);
        cur_len += w.len() + 1;
    }
    let title_slug = if short_words.is_empty() {
        "Document".to_string()
    } else {
        short_words.join("_")
    };

    let mut base = [surname.as_str(), year_part.as_str(), title_slug.as_str()]
        .into_iter()
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("_");

    if !suffix.is_empty() {
        let clean_suf = ascii_slug(suffix, 24);
        if !clean_suf.is_empty() {
            base = format!("{base}_{clean_suf}");
        }
    }

    let final_base: String = base.chars().take(96).collect();
    format!("{final_base}.pdf")
}

fn paths_refer_to_same_file(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => a == b,
    }
}

fn is_contained_in(path: &Path, root: &Path) -> bool {
    match (fs::canonicalize(path), fs::canonicalize(root)) {
        (Ok(cp), Ok(cr)) => cp.starts_with(cr),
        _ => false,
    }
}

/// Safely rename a paper's PDF inside `pdfs_dir` to `FirstAuthor_Year_Short_Title.pdf`
/// (and linked supplements to `..._supp1.pdf`, etc.), avoiding collisions and updating SQLite.
/// Returns `Ok(Some(final_main_path))` when the main PDF or any supplement was renamed,
/// or `Ok(None)` when no files were renamed.
pub fn rename_paper_pdf_clean(
    db: &Database,
    pdfs_dir: &Path,
    paper_id: &str,
) -> Result<Option<PathBuf>> {
    let res = rename_paper_pdf_detailed(db, pdfs_dir, paper_id)?;
    if res.renamed {
        Ok(res.new_path)
    } else {
        Ok(None)
    }
}

/// Detailed version of [`rename_paper_pdf_clean`] returning old/new names and supplement counts.
pub fn rename_paper_pdf_detailed(
    db: &Database,
    pdfs_dir: &Path,
    paper_id: &str,
) -> Result<RenamePdfResult> {
    let Some(summary) = db.get_paper(paper_id)? else {
        return Ok(RenamePdfResult {
            renamed: false,
            old_name: String::new(),
            new_name: String::new(),
            new_path: None,
            supplements_renamed: 0,
        });
    };
    let Some(src) = db.get_paper_filepath(paper_id)? else {
        return Ok(RenamePdfResult {
            renamed: false,
            old_name: String::new(),
            new_name: String::new(),
            new_path: None,
            supplements_renamed: 0,
        });
    };

    let old_name = src
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_string();

    if !src.is_file() || !is_contained_in(&src, pdfs_dir) {
        return Ok(RenamePdfResult {
            renamed: false,
            old_name: old_name.clone(),
            new_name: old_name,
            new_path: None,
            supplements_renamed: 0,
        });
    }

    let root_dir = fs::canonicalize(pdfs_dir).unwrap_or_else(|_| pdfs_dir.to_path_buf());
    let desired_name = build_clean_pdf_filename(&summary, "");
    let mut renamed_main = false;
    let mut new_path = src.clone();

    if old_name != desired_name {
        let mut cand = pdfs_dir.join(&desired_name);
        if cand.exists() && !paths_refer_to_same_file(&cand, &src) {
            let stem = cand
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("paper")
                .to_string();
            let mut idx = 2usize;
            loop {
                let next = pdfs_dir.join(format!("{stem}_{idx}.pdf"));
                if !next.exists() || paths_refer_to_same_file(&next, &src) {
                    cand = next;
                    break;
                }
                idx += 1;
            }
        }
        if fs::rename(&src, &cand).is_ok() {
            new_path = cand;
            renamed_main = true;
            db.update_paper_filepath(paper_id, &new_path)?;
        }
    }

    let mut renamed_supps = 0usize;
    if !summary.is_supplement {
        let supps = db.list_supplements(paper_id)?;
        for (idx0, supp) in supps.iter().enumerate() {
            let s_idx = idx0 + 1;
            let Some(ssrc) = db.get_paper_filepath(&supp.paper_id)? else {
                continue;
            };
            if !ssrc.is_file() || !is_contained_in(&ssrc, &root_dir) {
                continue;
            }
            let s_old_name = ssrc.file_name().and_then(|n| n.to_str()).unwrap_or("");
            let s_desired = build_clean_pdf_filename(&summary, &format!("supp{s_idx}"));
            if s_old_name == s_desired {
                continue;
            }
            let mut scand = pdfs_dir.join(&s_desired);
            if scand.exists() && !paths_refer_to_same_file(&scand, &ssrc) {
                let s_stem = scand
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("paper_supp")
                    .to_string();
                let mut k = 2usize;
                while pdfs_dir.join(format!("{s_stem}_{k}.pdf")).exists() {
                    k += 1;
                }
                scand = pdfs_dir.join(format!("{s_stem}_{k}.pdf"));
            }
            if fs::rename(&ssrc, &scand).is_ok() {
                db.update_paper_filepath(&supp.paper_id, &scand)?;
                renamed_supps += 1;
            }
        }
    }

    let new_name = new_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_string();
    Ok(RenamePdfResult {
        renamed: renamed_main || renamed_supps > 0,
        old_name,
        new_name,
        new_path: Some(new_path),
        supplements_renamed: renamed_supps,
    })
}
