use crate::db::Database;
use crate::metadata::{clean_doi, format_authors_display};
use crate::models::{ImportReferencesResult, MetadataUpdate, PaperSummary};
use anyhow::Result;
use once_cell::sync::Lazy;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

static BRACE_ACCENT_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r#"\{\\(["'`~^])\{?([A-Za-z])\}?\}"#).unwrap());
static MULTI_WS_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\s+").unwrap());
static BIB_HEAD_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^@([A-Za-z]+)\s*([{(])").unwrap());
static BIB_KEY_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^[\s,]*([A-Za-z0-9_\-]+)\s*=\s*").unwrap());
static AUTHOR_AND_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)\s+and\s+").unwrap());
static YEAR_4_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\b((?:19|20)\d{2})\b").unwrap());
static RIS_LINE_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^([A-Z0-9]{2})\s{1,2}-\s?(.*)$").unwrap());
static RIS_START_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^TY\s{1,2}-").unwrap());
static FILE_URL_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)^file://+").unwrap());
static WIN_LEADING_SLASH_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^/[A-Za-z]:/").unwrap());
static WIN_PDF_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)([A-Za-z]:[\\/][^:;|\r\n]+?\.pdf)\b").unwrap());
static UNIX_PDF_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)(?:^|:)(/[^:;|\r\n]+?\.pdf)(?:$|[:|])").unwrap());
static REL_PDF_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)(?:^|:)([^:;|\r\n]+?\.pdf)(?:$|[:|])").unwrap());
static WORD_4_ALPHA_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"[A-Za-z]{4,}").unwrap());
static NON_ALPHA_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"[^A-Za-z]").unwrap());
static PAGES_SPLIT_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"[\-\u2013]").unwrap());

static LATEX_ACCENT_REGEXES: Lazy<Vec<(Regex, &'static str)>> = Lazy::new(|| {
    let pairs: &[(&str, &str)] = &[
        (r#"\\"a"#, "ä"),
        (r#"\\"o"#, "ö"),
        (r#"\\"u"#, "ü"),
        (r#"\\"e"#, "ë"),
        (r#"\\"i"#, "ï"),
        (r#"\\"A"#, "Ä"),
        (r#"\\"O"#, "Ö"),
        (r#"\\"U"#, "Ü"),
        (r"\\'a", "á"),
        (r"\\'e", "é"),
        (r"\\'i", "í"),
        (r"\\'o", "ó"),
        (r"\\'u", "ú"),
        (r"\\'A", "Á"),
        (r"\\'E", "É"),
        (r"\\'O", "Ó"),
        (r"\\'c", "ć"),
        (r"\\'n", "ń"),
        (r"\\`a", "à"),
        (r"\\`e", "è"),
        (r"\\`o", "ò"),
        (r"\\`u", "ù"),
        (r"\\~n", "ñ"),
        (r"\\~a", "ã"),
        (r"\\~o", "õ"),
        (r"\\\^a", "â"),
        (r"\\\^e", "ê"),
        (r"\\\^i", "î"),
        (r"\\\^o", "ô"),
        (r"\\\^u", "û"),
        (r"\\c\{c\}", "ç"),
        (r"\\c\{C\}", "Ç"),
        (r"\\o\b", "ø"),
        (r"\\O\b", "Ø"),
        (r"\\aa\b", "å"),
        (r"\\AA\b", "Å"),
        (r"\\ss\b", "ß"),
        (r"\\&", "&"),
        (r"\\%", "%"),
        (r"\\_", "_"),
    ];
    pairs
        .iter()
        .map(|(pat, repl)| (Regex::new(pat).unwrap(), *repl))
        .collect()
});

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ParsedReference {
    pub title: String,
    pub authors: String,
    pub authors_list: Vec<String>,
    pub journal: String,
    pub year: Option<i32>,
    pub volume: String,
    pub issue: String,
    pub pages: String,
    pub doi: Option<String>,
    pub pmid: Option<String>,
    pub pmcid: Option<String>,
    pub arxiv_id: Option<String>,
    #[serde(rename = "abstract")]
    pub abstract_text: String,
    pub publisher: String,
    pub url: String,
    pub metadata_status: String,
    pub metadata_source: String,
    pub tags: Vec<String>,
    pub local_pdfs: Vec<String>,
}

impl ParsedReference {
    pub fn to_metadata_update(&self) -> MetadataUpdate {
        MetadataUpdate {
            title: (!self.title.is_empty()).then(|| self.title.clone()),
            authors: (!self.authors.is_empty()).then(|| self.authors.clone()),
            authors_list: (!self.authors_list.is_empty()).then(|| self.authors_list.clone()),
            journal: (!self.journal.is_empty()).then(|| self.journal.clone()),
            year: self.year,
            volume: (!self.volume.is_empty()).then(|| self.volume.clone()),
            issue: (!self.issue.is_empty()).then(|| self.issue.clone()),
            pages: (!self.pages.is_empty()).then(|| self.pages.clone()),
            doi: self.doi.clone(),
            pmid: self.pmid.clone(),
            pmcid: self.pmcid.clone(),
            arxiv_id: self.arxiv_id.clone(),
            abstract_text: (!self.abstract_text.is_empty()).then(|| self.abstract_text.clone()),
            publisher: (!self.publisher.is_empty()).then(|| self.publisher.clone()),
            url: (!self.url.is_empty()).then(|| self.url.clone()),
            citation_count: None,
            metadata_status: (!self.metadata_status.is_empty())
                .then(|| self.metadata_status.clone()),
            metadata_source: (!self.metadata_source.is_empty())
                .then(|| self.metadata_source.clone()),
        }
    }
}

fn clean_latex(s: &str) -> String {
    if s.is_empty() {
        return String::new();
    }
    let mut out = BRACE_ACCENT_RE
        .replace_all(s.trim(), r"\$1$2")
        .into_owned();
    for (re, repl) in LATEX_ACCENT_REGEXES.iter() {
        out = re.replace_all(&out, *repl).into_owned();
    }
    out = out.replace(['{', '}'], "");
    MULTI_WS_RE.replace_all(&out, " ").trim().to_string()
}

fn normalize_author(name: &str) -> String {
    let n = clean_latex(name);
    if n.is_empty() {
        return String::new();
    }
    if let Some((last, first)) = n.split_once(',') {
        let last = last.trim();
        let first = first.trim();
        if !last.is_empty() && !first.is_empty() {
            return format!("{first} {last}");
        }
    }
    n
}

fn truncate_chars(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

fn split_file_field_chunks(raw: &str) -> Vec<String> {
    let mut chunks = Vec::new();
    for line in raw.lines() {
        let mut cur = String::new();
        let bytes = line.as_bytes();
        let mut idx = 0usize;
        while idx < bytes.len() {
            let ch = line[idx..].chars().next().unwrap();
            let ch_len = ch.len_utf8();
            if ch == ';' {
                let rest = &line[idx + ch_len..];
                let colon_cnt = rest.matches(':').count();
                let looks_like_pdf = rest.to_ascii_lowercase().contains(".pdf");
                if colon_cnt >= 2 || looks_like_pdf {
                    chunks.push(cur);
                    cur = String::new();
                    idx += ch_len;
                    continue;
                }
            }
            cur.push(ch);
            idx += ch_len;
        }
        if !cur.is_empty() {
            chunks.push(cur);
        }
    }
    chunks
}

fn extract_local_pdf_paths(raw_file_field: &str) -> Vec<String> {
    if raw_file_field.is_empty() {
        return Vec::new();
    }
    let mut paths = Vec::new();
    for chunk in split_file_field_chunks(raw_file_field) {
        // Normalize Mendeley Desktop LaTeX escapes (`$\backslash$`, `\:`, `\\`, `\{`, `\}`)
        let c = chunk
            .trim()
            .replace(r"$\backslash$", r"\")
            .replace(r"\:", ":")
            .replace(r"\\", r"\")
            .replace(r"\{", "{")
            .replace(r"\}", "}");
        if c.is_empty() {
            continue;
        }
        if c.to_ascii_lowercase().starts_with("file://") {
            let stripped = FILE_URL_RE.replace(&c, "");
            let decoded = urlencoding::decode(&stripped)
                .map(|cow| cow.into_owned())
                .unwrap_or_else(|_| stripped.into_owned());
            let mut p = decoded;
            if WIN_LEADING_SLASH_RE.is_match(&p) {
                p = p[1..].to_string();
            }
            if p.to_ascii_lowercase().ends_with(".pdf") {
                paths.push(p);
            }
            continue;
        }
        if let Some(cap) = WIN_PDF_RE.captures(&c)
            && let Some(m) = cap.get(1)
        {
            paths.push(m.as_str().trim().to_string());
            continue;
        }
        if let Some(cap) = UNIX_PDF_RE.captures(&c)
            && let Some(m) = cap.get(1)
        {
            paths.push(m.as_str().trim().to_string());
            continue;
        }
        // Zotero "Export Files" & portable relative paths (e.g. `Full Text PDF:files/1234/Paper.pdf:application/pdf`)
        if let Some(cap) = REL_PDF_RE.captures(&c)
            && let Some(m) = cap.get(1)
        {
            let rel = m.as_str().trim();
            if !rel.is_empty() {
                paths.push(rel.to_string());
            }
        }
    }
    paths
}

/// Parse a BibTeX (`.bib`) string into structured `ParsedReference` items.
pub fn parse_bibtex(text: &str) -> Vec<ParsedReference> {
    let mut entries = Vec::new();
    let bytes = text.as_bytes();
    let n = bytes.len();
    let mut i = 0usize;

    while i < n {
        let Some(rel_at) = text[i..].find('@') else {
            break;
        };
        let at = i + rel_at;
        let Some(m_head) = BIB_HEAD_RE.captures(&text[at..]) else {
            i = at + 1;
            continue;
        };
        let etype = m_head[1].to_ascii_lowercase();
        let open_ch = m_head[2].as_bytes()[0];
        let close_ch = if open_ch == b'{' { b'}' } else { b')' };
        let start_body = at + m_head.get(0).unwrap().end();

        // Find balanced closing delimiter (byte-safe because ASCII delimiters cannot appear inside UTF-8 continuation bytes)
        let mut depth = 1usize;
        let mut j = start_body;
        let mut in_quotes = false;
        while j < n && depth > 0 {
            let b = bytes[j];
            if b == b'"' && (j == 0 || bytes[j - 1] != b'\\') {
                in_quotes = !in_quotes;
            } else if !in_quotes {
                if b == open_ch {
                    depth += 1;
                } else if b == close_ch {
                    depth -= 1;
                }
            }
            j += 1;
        }
        let body_end = if depth == 0 { j - 1 } else { j };
        let body = &text[start_body..body_end];
        i = j;

        if matches!(etype.as_str(), "comment" | "preamble" | "string") {
            continue;
        }

        let Some(first_comma) = body.find(',') else {
            continue;
        };
        let fields_str = &body[first_comma + 1..];
        let fbytes = fields_str.as_bytes();
        let flen = fbytes.len();
        let mut fields: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();

        let mut k = 0usize;
        while k < flen {
            let Some(m_k) = BIB_KEY_RE.captures(&fields_str[k..]) else {
                break;
            };
            let fname = m_k[1].to_ascii_lowercase();
            k += m_k.get(0).unwrap().end();
            if k >= flen {
                break;
            }
            let val = if fbytes[k] == b'{' {
                let mut d = 1usize;
                let v_start = k + 1;
                k += 1;
                while k < flen && d > 0 {
                    if fbytes[k] == b'{' {
                        d += 1;
                    } else if fbytes[k] == b'}' {
                        d -= 1;
                    }
                    k += 1;
                }
                let v_end = if d == 0 { k - 1 } else { k };
                fields_str[v_start..v_end].trim().to_string()
            } else if fbytes[k] == b'"' {
                let v_start = k + 1;
                k += 1;
                while k < flen {
                    if fbytes[k] == b'"' && fbytes[k - 1] != b'\\' {
                        break;
                    }
                    k += 1;
                }
                let v = fields_str[v_start..k].trim().to_string();
                if k < flen {
                    k += 1;
                }
                v
            } else {
                let v_start = k;
                while k < flen && !matches!(fbytes[k], b',' | b'\r' | b'\n') {
                    k += 1;
                }
                fields_str[v_start..k].trim().to_string()
            };
            fields.insert(fname, val);
        }

        let title = clean_latex(fields.get("title").map(String::as_str).unwrap_or(""));
        if title.is_empty() {
            continue;
        }

        let raw_authors = fields.get("author").map(String::as_str).unwrap_or("");
        let authors_list: Vec<String> = AUTHOR_AND_RE
            .split(raw_authors)
            .map(normalize_author)
            .filter(|a| !a.is_empty())
            .collect();

        let year = fields
            .get("year")
            .and_then(|y| YEAR_4_RE.captures(y))
            .and_then(|c| c.get(1))
            .and_then(|m| m.as_str().parse::<i32>().ok());

        let kw_raw = clean_latex(
            fields
                .get("keywords")
                .or_else(|| fields.get("mendeley-tags"))
                .map(String::as_str)
                .unwrap_or(""),
        );
        let tags: Vec<String> = kw_raw
            .split([',', ';'])
            .map(str::trim)
            .filter(|t| !t.is_empty() && t.chars().count() <= 50)
            .take(12)
            .map(String::from)
            .collect();

        let local_pdfs =
            extract_local_pdf_paths(fields.get("file").map(String::as_str).unwrap_or(""));
        let doi = fields.get("doi").and_then(|d| clean_doi(d));
        let pmid = fields
            .get("pmid")
            .map(|p| p.chars().filter(|c| c.is_ascii_digit()).collect::<String>())
            .filter(|p| !p.is_empty());
        let pmcid = fields
            .get("pmcid")
            .map(|p| p.trim().to_ascii_uppercase())
            .filter(|p| !p.is_empty());
        let arxiv_id = fields
            .get("eprint")
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty());

        let journal_raw = fields
            .get("journal")
            .or_else(|| fields.get("journaltitle"))
            .or_else(|| fields.get("booktitle"))
            .map(String::as_str)
            .unwrap_or("");
        let issue_raw = fields
            .get("number")
            .or_else(|| fields.get("issue"))
            .map(String::as_str)
            .unwrap_or("");

        entries.push(ParsedReference {
            title: truncate_chars(&title, 300),
            authors: format_authors_display(&authors_list),
            authors_list,
            journal: truncate_chars(&clean_latex(journal_raw), 180),
            year,
            volume: truncate_chars(
                &clean_latex(fields.get("volume").map(String::as_str).unwrap_or("")),
                40,
            ),
            issue: truncate_chars(&clean_latex(issue_raw), 40),
            pages: truncate_chars(
                &clean_latex(fields.get("pages").map(String::as_str).unwrap_or(""))
                    .replace("--", "–"),
                50,
            ),
            metadata_status: if doi.is_some() {
                "verified".to_string()
            } else {
                "extracted".to_string()
            },
            doi,
            pmid,
            pmcid,
            arxiv_id,
            abstract_text: truncate_chars(
                &clean_latex(fields.get("abstract").map(String::as_str).unwrap_or("")),
                4000,
            ),
            publisher: truncate_chars(
                &clean_latex(fields.get("publisher").map(String::as_str).unwrap_or("")),
                140,
            ),
            url: truncate_chars(
                fields.get("url").map(String::as_str).unwrap_or("").trim(),
                400,
            ),
            metadata_source: "bibtex".to_string(),
            tags,
            local_pdfs,
        });
    }

    entries
}

/// Parse a RIS (`.ris`) string into structured `ParsedReference` items.
pub fn parse_ris(text: &str) -> Vec<ParsedReference> {
    let mut entries = Vec::new();
    let mut cur: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    let mut last_tag: Option<String> = None;

    let flush = |cur: &mut std::collections::HashMap<String, Vec<String>>,
                 entries: &mut Vec<ParsedReference>| {
        if cur.is_empty() {
            return;
        }
        let first_of = |keys: &[&str]| -> String {
            for k in keys {
                if let Some(v) = cur.get(*k).and_then(|arr| arr.first())
                    && !v.trim().is_empty()
                {
                    return v.trim().to_string();
                }
            }
            String::new()
        };

        let title = first_of(&["TI", "T1", "CT"]);
        if title.is_empty() {
            cur.clear();
            return;
        }

        let mut raw_authors = Vec::new();
        if let Some(a) = cur.get("AU") {
            raw_authors.extend(a.iter().cloned());
        }
        if let Some(a) = cur.get("A1") {
            raw_authors.extend(a.iter().cloned());
        }
        let authors_list: Vec<String> = raw_authors
            .into_iter()
            .map(|a| normalize_author(&a))
            .filter(|a| !a.is_empty())
            .collect();

        let journal = first_of(&["JO", "JF", "T2", "JA"]);
        let yr_str = first_of(&["PY", "Y1", "DA"]);
        let year = YEAR_4_RE
            .captures(&yr_str)
            .and_then(|c| c.get(1))
            .and_then(|m| m.as_str().parse::<i32>().ok());

        let sp = first_of(&["SP"]);
        let ep = first_of(&["EP"]);
        let pages = if !sp.is_empty() && !ep.is_empty() {
            format!("{sp}–{ep}")
        } else if !sp.is_empty() {
            sp
        } else {
            ep
        };

        let doi_raw = first_of(&["DO", "DI"]);
        let doi = clean_doi(&doi_raw);

        let abstract_text = cur
            .get("AB")
            .or_else(|| cur.get("N2"))
            .map(|v| v.join(" "))
            .unwrap_or_default()
            .trim()
            .to_string();

        let url = first_of(&["UR"]);
        let tags: Vec<String> = cur
            .get("KW")
            .map(|kws| {
                kws.iter()
                    .map(|t| t.trim())
                    .filter(|t| !t.is_empty() && t.chars().count() <= 50)
                    .take(12)
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default();

        let mut local_pdfs = Vec::new();
        for key in ["L1", "L2"] {
            if let Some(vals) = cur.get(key) {
                for l in vals {
                    local_pdfs.extend(extract_local_pdf_paths(l));
                }
            }
        }

        entries.push(ParsedReference {
            title: truncate_chars(&title, 300),
            authors: format_authors_display(&authors_list),
            authors_list,
            journal: truncate_chars(&journal, 180),
            year,
            volume: truncate_chars(&first_of(&["VL"]), 40),
            issue: truncate_chars(&first_of(&["IS"]), 40),
            pages: truncate_chars(&pages, 50),
            metadata_status: if doi.is_some() {
                "verified".to_string()
            } else {
                "extracted".to_string()
            },
            doi,
            pmid: None,
            pmcid: None,
            arxiv_id: None,
            abstract_text: truncate_chars(&abstract_text, 4000),
            publisher: truncate_chars(&first_of(&["PB"]), 140),
            url: truncate_chars(&url, 400),
            metadata_source: "ris".to_string(),
            tags,
            local_pdfs,
        });
        cur.clear();
    };

    for line in text.lines() {
        let line = line.trim_start_matches('\u{feff}');
        if let Some(cap) = RIS_LINE_RE.captures(line) {
            let tag = cap[1].to_string();
            let val = cap[2].trim().to_string();
            if tag == "ER" {
                flush(&mut cur, &mut entries);
                last_tag = None;
            } else if tag == "TY" {
                if !cur.is_empty() {
                    flush(&mut cur, &mut entries);
                }
                cur.insert("TY".to_string(), vec![val]);
                last_tag = Some("TY".to_string());
            } else {
                cur.entry(tag.clone()).or_default().push(val);
                last_tag = Some(tag);
            }
        } else if let Some(ref lt) = last_tag {
            let trimmed = line.trim();
            if !trimmed.is_empty()
                && let Some(vals) = cur.get_mut(lt)
                && let Some(last) = vals.last_mut()
            {
                if !last.is_empty() {
                    last.push(' ');
                }
                last.push_str(trimmed);
            }
        }
    }

    if !cur.is_empty() {
        flush(&mut cur, &mut entries);
    }
    entries
}

/// Auto-detect BibTeX vs RIS by filename/content and parse all references.
pub fn parse_references_file(filename: &str, content: &str) -> Vec<ParsedReference> {
    let fn_low = filename.to_ascii_lowercase();
    let stripped = content.trim_start_matches(['\u{feff}', ' ', '\t', '\r', '\n']);
    if fn_low.ends_with(".ris") || RIS_START_RE.is_match(stripped) {
        return parse_ris(content);
    }
    let head: String = stripped.chars().take(400).collect();
    if fn_low.ends_with(".bib") || head.contains('@') {
        return parse_bibtex(content);
    }
    let res = parse_ris(content);
    if !res.is_empty() {
        res
    } else {
        parse_bibtex(content)
    }
}

fn bibtex_key(paper: &PaperSummary) -> String {
    let first = if let Some(f) = paper.authors_list.first() {
        f.as_str()
    } else if !paper.authors.is_empty() {
        paper.authors.split(',').next().unwrap_or("Unknown")
    } else {
        "Unknown"
    };
    let last_tok = first.split_whitespace().last().unwrap_or("Paper");
    let last = NON_ALPHA_RE.replace_all(last_tok, "").into_owned();
    let last = if last.is_empty() {
        "Paper".to_string()
    } else {
        last
    };
    let yr = paper
        .year
        .map(|y| y.to_string())
        .unwrap_or_else(|| "nd".to_string());
    let stop = [
        "with", "from", "that", "this", "into", "using", "based", "analysis", "study",
    ];
    let mut t_word = String::new();
    for m in WORD_4_ALPHA_RE.find_iter(&paper.title) {
        let low = m.as_str().to_ascii_lowercase();
        if !stop.contains(&low.as_str()) {
            t_word = low;
            break;
        }
    }
    format!("{last}{yr}{t_word}")
}

/// Render a clean BibTeX `@article` entry for a `PaperSummary`.
pub fn format_bibtex(paper: &PaperSummary) -> String {
    let key = bibtex_key(paper);
    let author_field = if !paper.authors_list.is_empty() {
        paper.authors_list.join(" and ")
    } else {
        paper.authors.clone()
    };

    let mut fields: Vec<(&str, String)> = Vec::new();
    if !paper.title.is_empty() {
        fields.push(("title", format!("{{{}}}", paper.title)));
    }
    if !author_field.is_empty() {
        fields.push(("author", author_field));
    }
    if !paper.journal.is_empty() {
        fields.push(("journal", paper.journal.clone()));
    }
    if let Some(y) = paper.year {
        fields.push(("year", y.to_string()));
    }
    if !paper.volume.is_empty() {
        fields.push(("volume", paper.volume.clone()));
    }
    if !paper.issue.is_empty() {
        fields.push(("number", paper.issue.clone()));
    }
    if !paper.pages.is_empty() {
        fields.push(("pages", paper.pages.clone()));
    }
    if let Some(ref d) = paper.doi
        && !d.is_empty()
    {
        fields.push(("doi", d.clone()));
    }
    if !paper.url.is_empty() {
        fields.push(("url", paper.url.clone()));
    }

    let mut lines = vec![format!("@article{{{key},")];
    let last_idx = fields.len().saturating_sub(1);
    for (idx, (k, v)) in fields.into_iter().enumerate() {
        let comma = if idx < last_idx { "," } else { "" };
        lines.push(format!("  {k} = {{{v}}}{comma}"));
    }
    lines.push("}".to_string());
    lines.join("\n")
}

/// Render a clean RIS entry compatible with Mendeley, Zotero, and EndNote.
pub fn format_ris(paper: &PaperSummary) -> String {
    let mut lines = vec!["TY  - JOUR".to_string()];
    if !paper.title.is_empty() {
        lines.push(format!("TI  - {}", paper.title));
    }
    if !paper.authors_list.is_empty() {
        for a in &paper.authors_list {
            lines.push(format!("AU  - {a}"));
        }
    } else if !paper.authors.is_empty() {
        lines.push(format!("AU  - {}", paper.authors));
    }
    if !paper.journal.is_empty() {
        lines.push(format!("JO  - {}", paper.journal));
    }
    if let Some(y) = paper.year {
        lines.push(format!("PY  - {y}"));
    }
    if !paper.volume.is_empty() {
        lines.push(format!("VL  - {}", paper.volume));
    }
    if !paper.issue.is_empty() {
        lines.push(format!("IS  - {}", paper.issue));
    }
    if !paper.pages.is_empty() {
        let mut parts = PAGES_SPLIT_RE.splitn(&paper.pages, 2);
        if let Some(sp) = parts.next() {
            let sp = sp.trim();
            if !sp.is_empty() {
                lines.push(format!("SP  - {sp}"));
            }
        }
        if let Some(ep) = parts.next() {
            let ep = ep.trim();
            if !ep.is_empty() {
                lines.push(format!("EP  - {ep}"));
            }
        }
    }
    if let Some(ref d) = paper.doi
        && !d.is_empty()
    {
        lines.push(format!("DO  - {d}"));
    }
    if !paper.url.is_empty() {
        lines.push(format!("UR  - {}", paper.url));
    }
    if !paper.abstract_text.is_empty() {
        lines.push(format!("AB  - {}", paper.abstract_text));
    }
    lines.push("ER  -".to_string());
    lines.join("\n")
}

/// Format an entire library slice as a BibTeX document (skipping supplements).
pub fn format_library_bibtex(papers: &[PaperSummary]) -> String {
    papers
        .iter()
        .filter(|p| !p.is_supplement)
        .map(format_bibtex)
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Format an entire library slice as a RIS document (skipping supplements).
pub fn format_library_ris(papers: &[PaperSummary]) -> String {
    papers
        .iter()
        .filter(|p| !p.is_supplement)
        .map(format_ris)
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Options for BibTeX / RIS reference import with automatic PDF matching.
#[derive(Debug, Clone, Copy, Default)]
pub struct ImportReferencesOptions<'a> {
    pub collection_id: Option<&'a str>,
    /// Target managed IterLit `pdfs/` folder where matched PDFs are copied.
    pub pdfs_dir: Option<&'a Path>,
    /// Parent directory of the imported `.bib` / `.ris` file (resolves Zotero relative `files/...` paths).
    pub bib_source_dir: Option<&'a Path>,
    /// Optional external PDF folder (e.g. Mendeley exported PDFs or Zotero `storage/`) to match PDFs against.
    pub pdf_search_dir: Option<&'a Path>,
}

struct IndexedPdf {
    path: PathBuf,
    stem_lower: String,
    tokens: HashSet<String>,
}

struct PdfFolderIndex {
    by_filename: HashMap<String, Vec<PathBuf>>,
    all_pdfs: Vec<IndexedPdf>,
}

fn ascii_words(text: &str) -> HashSet<String> {
    const STOP: &[&str] = &[
        "the", "and", "for", "with", "from", "that", "this", "into", "using", "based", "over",
        "under", "between", "through", "about", "after", "before", "during", "study", "analysis",
        "paper", "article", "review", "supplement", "supplementary", "final", "version", "copy",
    ];
    let mut out = HashSet::new();
    let mut cur = String::new();
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            cur.push(ch.to_ascii_lowercase());
        } else if !cur.is_empty() {
            if cur.len() >= 3 && !STOP.contains(&cur.as_str()) {
                out.insert(std::mem::take(&mut cur));
            } else {
                cur.clear();
            }
        }
    }
    if cur.len() >= 3 && !STOP.contains(&cur.as_str()) {
        out.insert(cur);
    }
    out
}

fn first_author_surname(item: &ParsedReference) -> Option<String> {
    let raw = item
        .authors_list
        .first()
        .map(String::as_str)
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            (!item.authors.trim().is_empty())
                .then(|| item.authors.split(',').next().unwrap_or(""))
        })?;
    let tok = raw.split_whitespace().last().unwrap_or("");
    let clean: String = tok
        .chars()
        .filter(|c| c.is_ascii_alphabetic())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    (clean.len() >= 3).then_some(clean)
}

impl PdfFolderIndex {
    fn build(dirs: &[&Path]) -> Self {
        let mut by_filename: HashMap<String, Vec<PathBuf>> = HashMap::new();
        let mut all_pdfs = Vec::new();
        let mut seen = HashSet::new();

        for &dir in dirs {
            if !dir.is_dir() {
                continue;
            }
            for entry in WalkDir::new(dir)
                .follow_links(false)
                .max_depth(8)
                .into_iter()
                .filter_map(std::result::Result::ok)
            {
                let p = entry.path();
                if !p.is_file() {
                    continue;
                }
                if !p
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
                {
                    continue;
                }
                let pb = p.to_path_buf();
                if !seen.insert(pb.clone()) {
                    continue;
                }
                if let Some(fname) = pb.file_name().and_then(|n| n.to_str()) {
                    by_filename
                        .entry(fname.to_ascii_lowercase())
                        .or_default()
                        .push(pb.clone());
                }
                let stem = pb
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let tokens = ascii_words(&stem);
                all_pdfs.push(IndexedPdf {
                    path: pb,
                    stem_lower: stem,
                    tokens,
                });
            }
        }

        Self {
            by_filename,
            all_pdfs,
        }
    }

    fn resolve_explicit_path(
        &self,
        raw_path: &str,
        bib_source_dir: Option<&Path>,
        pdf_search_dir: Option<&Path>,
    ) -> Option<PathBuf> {
        let direct = PathBuf::from(raw_path);
        if direct.is_file() {
            return Some(direct);
        }
        // Normalize forward/backslash separators for cross-OS exports
        let normalized_rel = raw_path.replace('\\', "/");
        if let Some(bdir) = bib_source_dir {
            let cand = bdir.join(&normalized_rel);
            if cand.is_file() {
                return Some(cand);
            }
        }
        if let Some(sdir) = pdf_search_dir {
            let cand = sdir.join(&normalized_rel);
            if cand.is_file() {
                return Some(cand);
            }
        }
        // Fallback: match exact basename inside the indexed PDF folder(s)
        let basename = Path::new(&normalized_rel)
            .file_name()
            .and_then(|n| n.to_str())
            .map(|s| s.to_ascii_lowercase())?;
        self.by_filename
            .get(&basename)
            .and_then(|hits| hits.first())
            .cloned()
    }

    fn match_by_metadata(
        &self,
        item: &ParsedReference,
        used: &HashSet<PathBuf>,
    ) -> Option<PathBuf> {
        if self.all_pdfs.is_empty() {
            return None;
        }
        let title_tokens = ascii_words(&item.title);
        let surname = first_author_surname(item);
        let year_str = item.year.map(|y| y.to_string());

        let mut best: Option<(f64, &PathBuf)> = None;
        for cand in &self.all_pdfs {
            if used.contains(&cand.path) {
                continue;
            }
            let title_hits = title_tokens
                .iter()
                .filter(|t| cand.tokens.contains(*t))
                .count();
            let surname_hit = surname
                .as_ref()
                .is_some_and(|sn| cand.stem_lower.contains(sn.as_str()));
            let year_hit = year_str
                .as_ref()
                .is_some_and(|yr| cand.stem_lower.contains(yr.as_str()));

            let denom = title_tokens.len().min(cand.tokens.len()).max(1) as f64;
            let title_cov = (title_hits as f64) / denom;

            let confident = (surname_hit && year_hit && title_hits >= 1)
                || (title_hits >= 2 && (surname_hit || year_hit))
                || (title_hits >= 3 && title_cov >= 0.50)
                || (title_tokens.len() <= 3 && title_hits == title_tokens.len() && title_hits >= 2);

            if !confident {
                continue;
            }

            let score = (title_hits as f64) * 2.0
                + title_cov * 3.0
                + if surname_hit { 2.5 } else { 0.0 }
                + if year_hit { 1.5 } else { 0.0 };

            if best.is_none_or(|(bs, _)| score > bs) {
                best = Some((score, &cand.path));
            }
        }
        best.map(|(_, p)| p.clone())
    }
}

fn copy_pdf_into_managed_dir(src: &Path, pdir: &Path) -> Result<PathBuf> {
    std::fs::create_dir_all(pdir)?;
    let raw_name = src
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("paper.pdf");
    let safe_name: String = raw_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let mut dest = pdir.join(&safe_name);
    if dest.exists() {
        let stem = dest
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("paper")
            .to_string();
        let mut idx = 2usize;
        while pdir.join(format!("{stem}_{idx}.pdf")).exists() {
            idx += 1;
        }
        dest = pdir.join(format!("{stem}_{idx}.pdf"));
    }
    std::fs::copy(src, &dest)?;
    Ok(dest)
}

/// Import BibTeX or RIS references into `db`, deduplicating by DOI and normalized title.
pub fn import_references_into_db(
    db: &Database,
    filename: &str,
    content: &str,
) -> Result<ImportReferencesResult> {
    import_references_into_db_with_options(db, filename, content, None, None)
}

/// Extended importer supporting optional collection assignment and local PDF copy/attachment.
pub fn import_references_into_db_with_options(
    db: &Database,
    filename: &str,
    content: &str,
    collection_id: Option<&str>,
    pdfs_dir: Option<&Path>,
) -> Result<ImportReferencesResult> {
    import_references_with_options(
        db,
        filename,
        content,
        ImportReferencesOptions {
            collection_id,
            pdfs_dir,
            bib_source_dir: None,
            pdf_search_dir: None,
        },
    )
}

/// Full-featured importer supporting Zotero relative `files/` paths, Mendeley escaped paths,
/// optional external PDF folder matching, and attaching PDFs to already-imported references.
pub fn import_references_with_options(
    db: &Database,
    filename: &str,
    content: &str,
    opts: ImportReferencesOptions<'_>,
) -> Result<ImportReferencesResult> {
    let parsed = parse_references_file(filename, content);
    let mut imported_papers = Vec::new();
    let mut attached_paper_ids = Vec::new();
    let mut skipped_duplicates = 0usize;
    let mut pdfs_attached = 0usize;

    let mut index_dirs: Vec<&Path> = Vec::new();
    if let Some(sdir) = opts.pdf_search_dir {
        index_dirs.push(sdir);
    }
    // Also index Zotero's sibling `files/` directory next to the `.bib` if present
    let sibling_files = opts.bib_source_dir.map(|d| d.join("files"));
    if let Some(ref sf) = sibling_files
        && sf.is_dir()
    {
        index_dirs.push(sf.as_path());
    }
    let pdf_index = if opts.pdfs_dir.is_some() && !index_dirs.is_empty() {
        Some(PdfFolderIndex::build(&index_dirs))
    } else {
        None
    };
    let mut used_folder_pdfs: HashSet<PathBuf> = HashSet::new();

    for item in parsed {
        // Resolve matching source PDFs (explicit `file` / `L1` first, then optional folder fallback)
        let mut matched_srcs: Vec<PathBuf> = Vec::new();
        if opts.pdfs_dir.is_some() {
            for lp in &item.local_pdfs {
                let resolved = if let Some(ref idx) = pdf_index {
                    idx.resolve_explicit_path(lp, opts.bib_source_dir, opts.pdf_search_dir)
                } else {
                    let direct = PathBuf::from(lp);
                    if direct.is_file() {
                        Some(direct)
                    } else if let Some(bdir) = opts.bib_source_dir {
                        let c = bdir.join(lp.replace('\\', "/"));
                        c.is_file().then_some(c)
                    } else {
                        None
                    }
                };
                if let Some(p) = resolved
                    && p.extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
                {
                    used_folder_pdfs.insert(p.clone());
                    matched_srcs.push(p);
                }
            }
            if matched_srcs.is_empty()
                && opts.pdf_search_dir.is_some()
                && let Some(ref idx) = pdf_index
                && let Some(found) = idx.match_by_metadata(&item, &used_folder_pdfs)
            {
                used_folder_pdfs.insert(found.clone());
                matched_srcs.push(found);
            }
        }

        if let Some(existing) = db.find_existing_paper(item.doi.as_deref(), &item.title)? {
            skipped_duplicates += 1;
            if let Some(cid) = opts.collection_id
                && !cid.is_empty()
                && !existing.collection_ids.iter().any(|c| c == cid)
            {
                let mut cols = existing.collection_ids.clone();
                cols.push(cid.to_string());
                db.set_paper_collections(&existing.paper_id, &cols)?;
            }
            // If this previously-imported reference still lacks a local PDF, attach the newly matched PDF!
            let existing_has_pdf = existing.has_pdf;
            if !existing_has_pdf
                && let Some(pdir) = opts.pdfs_dir
                && let Some(first_src) = matched_srcs.first()
                && let Ok(dest) = copy_pdf_into_managed_dir(first_src, pdir)
            {
                db.attach_pdf_to_paper(&existing.paper_id, &dest, 0)?;
                pdfs_attached += 1;
                attached_paper_ids.push(existing.paper_id.clone());
            }
            continue;
        }

        let meta = item.to_metadata_update();
        let created = db.create_reference_record(&meta)?;
        if !item.tags.is_empty() {
            db.set_paper_tags(&created.paper_id, &item.tags)?;
        }
        if let Some(cid) = opts.collection_id
            && !cid.is_empty()
        {
            db.set_paper_collections(&created.paper_id, &[cid.to_string()])?;
        }

        if let Some(pdir) = opts.pdfs_dir
            && !matched_srcs.is_empty()
        {
            for (p_idx, src) in matched_srcs.iter().enumerate() {
                let Ok(dest) = copy_pdf_into_managed_dir(src, pdir) else {
                    continue;
                };
                if p_idx == 0 {
                    db.attach_pdf_to_paper(&created.paper_id, &dest, 0)?;
                    pdfs_attached += 1;
                    attached_paper_ids.push(created.paper_id.clone());
                } else if let Ok(spid) = crate::db::compute_paper_id(&dest) {
                    let s_meta = MetadataUpdate {
                        title: Some(format!("Supplementary — {}", created.title)),
                        ..Default::default()
                    };
                    db.upsert_paper_record(
                        &spid,
                        dest.file_name().and_then(|n| n.to_str()).unwrap_or("supp.pdf"),
                        &dest,
                        0,
                        true,
                        Some(&created.paper_id),
                        Some(&s_meta),
                    )?;
                    db.link_supplement(&spid, &created.paper_id)?;
                    pdfs_attached += 1;
                }
            }
        }

        let refreshed = db.get_paper(&created.paper_id)?.unwrap_or(created);
        imported_papers.push(refreshed);
    }

    Ok(ImportReferencesResult {
        imported: imported_papers.len(),
        skipped_duplicates,
        pdfs_attached,
        papers: imported_papers,
        attached_paper_ids,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_mendeley_escaped_and_zotero_relative_pdf_paths() {
        let bib = r#"
@article{mendeley2023,
  title = {Single Cell Atlases of Embryonic Tissues},
  author = {Smith, Jane and Doe, John},
  year = {2023},
  file = {:C$\backslash$:/Users/Alice/Mendeley/Smith_2023_Atlas.pdf:pdf}
}
@article{zotero2024,
  title = {Iterative Literature Review Methods},
  author = {Chen, Wei},
  year = {2024},
  file = {Full Text PDF:files/42/Chen_2024_IterLit.pdf:application/pdf}
}
"#;
        let refs = parse_bibtex(bib);
        assert_eq!(refs.len(), 2);
        assert_eq!(
            refs[0].local_pdfs,
            vec![r"C:/Users/Alice/Mendeley/Smith_2023_Atlas.pdf"]
        );
        assert_eq!(refs[1].local_pdfs, vec!["files/42/Chen_2024_IterLit.pdf"]);
    }

    #[test]
    fn imports_zotero_relative_and_mendeley_folder_matched_pdfs() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Database::open(tmp.path().join("test.db")).unwrap();
        let managed_pdfs = tmp.path().join("managed_pdfs");

        // Zotero export directory: MyLib.bib + files/99/Chen_2024.pdf
        let zotero_dir = tmp.path().join("zotero_export");
        std::fs::create_dir_all(zotero_dir.join("files/99")).unwrap();
        std::fs::write(zotero_dir.join("files/99/Chen_2024.pdf"), b"%PDF-1.4 zotero").unwrap();

        // Separate Mendeley PDF folder (no `file` field in bib!)
        let mendeley_pdfs = tmp.path().join("mendeley_pdfs");
        std::fs::create_dir_all(&mendeley_pdfs).unwrap();
        std::fs::write(
            mendeley_pdfs.join("Smith - 2023 - Single Cell Atlases of Embryonic Tissues.pdf"),
            b"%PDF-1.4 mendeley",
        )
        .unwrap();

        let bib = r#"
@article{chen2024,
  title = {Iterative Literature Review Methods},
  author = {Chen, Wei},
  year = {2024},
  file = {PDF:files/99/Chen_2024.pdf:application/pdf}
}
@article{smith2023,
  title = {Single Cell Atlases of Embryonic Tissues},
  author = {Smith, Jane},
  year = {2023}
}
"#;
        let res = import_references_with_options(
            &db,
            "library.bib",
            bib,
            ImportReferencesOptions {
                collection_id: None,
                pdfs_dir: Some(&managed_pdfs),
                bib_source_dir: Some(&zotero_dir),
                pdf_search_dir: Some(&mendeley_pdfs),
            },
        )
        .unwrap();

        assert_eq!(res.imported, 2);
        assert_eq!(res.pdfs_attached, 2);
        assert_eq!(res.attached_paper_ids.len(), 2);
        assert!(res.papers.iter().all(|p| p.has_pdf));
    }
}
