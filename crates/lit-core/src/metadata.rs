use crate::db::Database;
use crate::models::{MetadataCandidate, MetadataUpdate, PaperSummary};
use anyhow::{Result, bail};
use once_cell::sync::Lazy;
use regex::Regex;
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::time::Duration;

pub const USER_AGENT: &str =
    "IterLit/0.1 (Academic Reference Manager; mailto:iterlit-research@example.org)";

static DOI_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)\b(10\.\d{4,9}/[-._;()/:A-Za-z0-9]+)").unwrap());
static DOI_PREFIX_URL_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)^https?://(?:dx\.)?doi\.org/").unwrap());
static DOI_PREFIX_SCHEME_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)^doi\s*:\s*").unwrap());
static DOI_VALID_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^10\.\d{4,9}/\S+$").unwrap());
static DOI_WRAP_NL_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(10\.\d{4,9}/[^\s]{1,40}[./-])\s*\n\s*([A-Za-z0-9._-]+)").unwrap()
});
static DOI_WRAP_SP_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)(doi\.org/10\.\d{4,9}/[^\s]{1,40}[./-])\s+([A-Za-z0-9._-]+)").unwrap()
});
static DOI_EXPLICIT_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?i)(?:https?://(?:dx\.)?doi\.org/|doi\s*:\s*)(10\.\d{4,9}/[^\s,;)\]>"]+)"#)
        .unwrap()
});
static PMCID_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)\b(PMC\d{5,9})\b").unwrap());
static PMID_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)\bPMID\s*[:#]?\s*(\d{6,9})\b").unwrap());
static ARXIV_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)\barXiv\s*[:\s]\s*(\d{4}\.\d{4,5}(?:v\d+)?)\b").unwrap());
static HTML_TAG_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"<[^>]+>").unwrap());
static MULTI_WS_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\s+").unwrap());
static ABSTRACT_PREFIX_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)^(?:Abstract|Summary)\s*[:.\-]?\s*").unwrap());
static NON_ALNUM_SPACE_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"[^a-z0-9\s]").unwrap());
static NUM_ENTITY_DEC_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"&#(\d+);").unwrap());
static NUM_ENTITY_HEX_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)&#x([0-9a-f]+);").unwrap());
static LEADING_CIT_NUM_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^\s*(?:\[\d+\]|\d+[.)])\s*").unwrap());
static YEAR_4_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\b((?:19|20)\d{2})\b").unwrap());
static URL_INLINE_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r#"https?://[^\s<>"')]+"#).unwrap());
static CIT_AY_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"^(?P<authors>.+?)\s*\((?:19|20)\d{2}[a-z]?\)[.:]?\s+(?P<rest>.+)$").unwrap()
});
static CIT_SPLIT_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"^(?P<authors>.+?(?:\bet\s+al\.|[A-Z]\.))\s+(?P<rest>[A-Z][a-z].+)$").unwrap()
});
static SENTENCE_SPLIT_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"[.?!]\s+").unwrap());
static TRAILING_VOL_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\s*\d+.*$").unwrap());
static ARXIV_VER_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)v\d+$").unwrap());
static ARXIV_PREFIX_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)^arXiv:").unwrap());

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifyMetadataResult {
    pub verified: bool,
    pub paper: PaperSummary,
    pub candidates: Vec<MetadataCandidate>,
}

/// Build a blocking HTTP client configured with the LitReader User-Agent and timeout.
pub fn http_client(timeout_secs: u64) -> Result<Client> {
    Ok(Client::builder()
        .user_agent(USER_AGENT)
        .timeout(Duration::from_secs(timeout_secs))
        .build()?)
}

/// Unescape common named and numeric HTML/XML entities.
pub fn html_unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = s
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&nbsp;", " ")
        .replace("&ndash;", "–")
        .replace("&mdash;", "—")
        .replace("&hellip;", "…")
        .replace("&lsquo;", "‘")
        .replace("&rsquo;", "’")
        .replace("&ldquo;", "“")
        .replace("&rdquo;", "”");

    out = NUM_ENTITY_DEC_RE
        .replace_all(&out, |caps: &regex::Captures| {
            caps.get(1)
                .and_then(|m| m.as_str().parse::<u32>().ok())
                .and_then(char::from_u32)
                .map(|c| c.to_string())
                .unwrap_or_else(|| caps[0].to_string())
        })
        .into_owned();

    out = NUM_ENTITY_HEX_RE
        .replace_all(&out, |caps: &regex::Captures| {
            caps.get(1)
                .and_then(|m| u32::from_str_radix(m.as_str(), 16).ok())
                .and_then(char::from_u32)
                .map(|c| c.to_string())
                .unwrap_or_else(|| caps[0].to_string())
        })
        .into_owned();

    out
}

pub fn strip_xml_tags(raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }
    let no_tags = HTML_TAG_RE.replace_all(raw, " ");
    let unesc = html_unescape(&no_tags);
    let collapsed = MULTI_WS_RE.replace_all(&unesc, " ");
    ABSTRACT_PREFIX_RE
        .replace(collapsed.trim(), "")
        .trim()
        .to_string()
}

/// Normalize and validate a DOI string (stripping URL prefixes, `doi:`, wrapped whitespace, and trailing punctuation).
pub fn clean_doi(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let s = DOI_PREFIX_URL_RE.replace(trimmed, "");
    let s = DOI_PREFIX_SCHEME_RE.replace(&s, "");
    let mut s = MULTI_WS_RE.replace_all(&s, "").into_owned();
    while s.ends_with(['.', ',', ';', ')', ']', '}', '"', '\'']) {
        if s.ends_with(')') {
            let opens = s.matches('(').count();
            let closes = s.matches(')').count();
            if closes <= opens {
                break;
            }
        }
        s.pop();
    }
    while s.ends_with(')') && s.matches(')').count() > s.matches('(').count() {
        s.pop();
    }
    if s.len() >= 8 && DOI_VALID_RE.is_match(&s) {
        Some(s)
    } else {
        None
    }
}

/// Extract the primary DOI from raw text (repairing PDF line-wrapped DOIs and preferring explicit `doi:`/`doi.org/`).
pub fn extract_doi_from_text(text: &str) -> Option<String> {
    if text.is_empty() {
        return None;
    }
    let repaired = DOI_WRAP_NL_RE.replace_all(text, "$1$2");
    let repaired = DOI_WRAP_SP_RE.replace_all(&repaired, "$1$2");
    if let Some(cap) = DOI_EXPLICIT_RE.captures(&repaired)
        && let Some(m) = cap.get(1)
        && let Some(d) = clean_doi(m.as_str())
    {
        return Some(d);
    }
    if let Some(cap) = DOI_RE.captures(&repaired)
        && let Some(m) = cap.get(1)
    {
        return clean_doi(m.as_str());
    }
    None
}

pub fn extract_pmid_from_text(text: &str) -> Option<String> {
    PMID_RE
        .captures(text)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
}

pub fn extract_pmcid_from_text(text: &str) -> Option<String> {
    PMCID_RE
        .captures(text)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_ascii_uppercase())
}

pub fn extract_arxiv_from_text(text: &str) -> Option<String> {
    ARXIV_RE
        .captures(text)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
}

/// Format an author list for compact UI display (up to 5 shown in full; >5 shows first 3 … last 2).
pub fn format_authors_display(authors_list: &[String]) -> String {
    let cleaned: Vec<&str> = authors_list
        .iter()
        .map(|a| a.trim())
        .filter(|a| !a.is_empty())
        .collect();
    if cleaned.is_empty() {
        return String::new();
    }
    let n = cleaned.len();
    if n <= 5 {
        cleaned.join(", ")
    } else {
        format!(
            "{}, {}, {}, \u{2026}, {}, {}",
            cleaned[0],
            cleaned[1],
            cleaned[2],
            cleaned[n - 2],
            cleaned[n - 1]
        )
    }
}

fn is_ellipsis_token(s: &str) -> bool {
    matches!(s.trim(), "\u{2026}" | "...")
}

fn looks_like_dotted_initials(part: &str) -> bool {
    let t = part.trim();
    if t.is_empty() || t.len() > 16 || !t.contains('.') {
        return false;
    }
    let mut has_letter = false;
    for ch in t.chars() {
        if ch.is_alphabetic() {
            has_letter = true;
            if !ch.is_uppercase() {
                return false;
            }
        } else if !matches!(ch, '.' | ' ' | '-' | '\u{2013}') {
            return false;
        }
    }
    if !has_letter {
        return false;
    }
    let segs: Vec<&str> = t
        .split(|c: char| c.is_whitespace() || matches!(c, '.' | '-' | '\u{2013}'))
        .filter(|s| !s.is_empty())
        .collect();
    !segs.is_empty() && segs.len() <= 4 && segs.iter().all(|s| s.chars().count() <= 2)
}

fn looks_like_initials(part: &str) -> bool {
    if looks_like_dotted_initials(part) {
        return true;
    }
    let t = part.trim();
    if t.is_empty() || t.len() > 8 || t.contains('.') {
        return false;
    }
    let mut has_letter = false;
    for ch in t.chars() {
        if ch.is_alphabetic() {
            has_letter = true;
            if !ch.is_uppercase() {
                return false;
            }
        } else if !matches!(ch, ' ' | '-' | '\u{2013}') {
            return false;
        }
    }
    if !has_letter {
        return false;
    }
    let segs: Vec<&str> = t
        .split(|c: char| c.is_whitespace() || matches!(c, '-' | '\u{2013}'))
        .filter(|s| !s.is_empty())
        .collect();
    (segs.len() == 1 && segs[0].chars().count() <= 2)
        || ((2..=3).contains(&segs.len()) && segs.iter().all(|s| s.chars().count() == 1))
}

/// Format a raw author string (semicolon- or comma-separated, or legacy pre-truncated)
/// into the compact UI display form (up to 5 authors in full; >5 shows first 3 … last 2).
pub fn format_authors_compact_str(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    if trimmed.contains(';') {
        let raw_parts: Vec<&str> = trimmed
            .split(';')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        let has_ellipsis = raw_parts
            .iter()
            .any(|p| is_ellipsis_token(p) || p.contains('\u{2026}') || p.contains("..."));
        let non_ellipsis: Vec<String> = raw_parts
            .iter()
            .copied()
            .filter(|p| !is_ellipsis_token(p))
            .map(String::from)
            .collect();
        if has_ellipsis && non_ellipsis.len() <= 5 {
            return raw_parts.join("; ");
        }
        let entries: Vec<String> = if has_ellipsis {
            non_ellipsis
                .into_iter()
                .map(|s| {
                    let stripped = s
                        .strip_prefix('\u{2026}')
                        .or_else(|| s.strip_prefix("..."))
                        .unwrap_or(&s);
                    stripped.trim_start_matches([',', ' ']).trim().to_string()
                })
                .filter(|s| !s.is_empty())
                .collect()
        } else {
            non_ellipsis
        };
        return format_authors_display(&entries);
    }

    if trimmed.contains('\u{2026}') || trimmed.contains("...") {
        return trimmed.to_string();
    }

    let parts: Vec<&str> = trimmed
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        return String::new();
    }

    // Detect alternating "Surname, F. M., Surname2, G." style vs "First Last, First2 Last2" style.
    let use_dotted_only = parts.iter().any(|p| looks_like_dotted_initials(p));
    let is_init = |p: &str| -> bool {
        if use_dotted_only {
            looks_like_dotted_initials(p)
        } else {
            looks_like_initials(p)
        }
    };

    let is_surname_initials = if parts.len() >= 2 {
        let pair_count = parts.len() / 2;
        let adjacent_matches = parts
            .windows(2)
            .filter(|w| !is_init(w[0]) && is_init(w[1]))
            .count();
        (pair_count <= 2 && adjacent_matches == pair_count)
            || (pair_count > 2 && adjacent_matches * 5 >= pair_count * 3)
    } else {
        false
    };

    let entries: Vec<String> = if is_surname_initials {
        let mut paired = Vec::with_capacity(parts.len().div_ceil(2));
        let mut i = 0;
        while i < parts.len() {
            if i + 1 < parts.len() && !is_init(parts[i]) && is_init(parts[i + 1]) {
                paired.push(format!("{}, {}", parts[i], parts[i + 1]));
                i += 2;
            } else {
                paired.push(parts[i].to_string());
                i += 1;
            }
        }
        paired
    } else {
        parts.into_iter().map(String::from).collect()
    };

    format_authors_display(&entries)
}

/// Ratcliff-Obershelp sequence similarity ratio matching Python's `difflib.SequenceMatcher(None, a, b).ratio()`.
pub fn sequence_similarity(a: &str, b: &str) -> f64 {
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();
    let total = a_chars.len() + b_chars.len();
    if total == 0 {
        return 1.0;
    }
    if a_chars.is_empty() || b_chars.is_empty() {
        return 0.0;
    }

    let mut b2j: HashMap<char, Vec<usize>> = HashMap::new();
    for (j, &ch) in b_chars.iter().enumerate() {
        b2j.entry(ch).or_default().push(j);
    }

    let mut matches = 0usize;
    let mut stack = vec![(0usize, a_chars.len(), 0usize, b_chars.len())];

    while let Some((alo, ahi, blo, bhi)) = stack.pop() {
        let mut best_i = alo;
        let mut best_j = blo;
        let mut best_size = 0usize;
        let mut j2len: HashMap<usize, usize> = HashMap::new();

        for (i, &ch) in a_chars.iter().enumerate().take(ahi).skip(alo) {
            let mut new_j2len: HashMap<usize, usize> = HashMap::new();
            if let Some(positions) = b2j.get(&ch) {
                for &j in positions {
                    if j < blo {
                        continue;
                    }
                    if j >= bhi {
                        break;
                    }
                    let k = if j > 0 {
                        j2len.get(&(j - 1)).copied().unwrap_or(0) + 1
                    } else {
                        1
                    };
                    new_j2len.insert(j, k);
                    if k > best_size {
                        best_i = i + 1 - k;
                        best_j = j + 1 - k;
                        best_size = k;
                    }
                }
            }
            j2len = new_j2len;
        }

        if best_size > 0 {
            matches += best_size;
            if alo < best_i && blo < best_j {
                stack.push((alo, best_i, blo, best_j));
            }
            if best_i + best_size < ahi && best_j + best_size < bhi {
                stack.push((best_i + best_size, ahi, best_j + best_size, bhi));
            }
        }
    }

    (2.0 * matches as f64) / (total as f64)
}

pub fn normalize_title_for_match(t: &str) -> String {
    let low = html_unescape(t).to_ascii_lowercase();
    let stripped = NON_ALNUM_SPACE_RE.replace_all(&low, " ");
    MULTI_WS_RE.replace_all(&stripped, " ").trim().to_string()
}

/// Hybrid sequence + Jaccard title similarity (0.0..=1.0) matching `metadata.py`.
pub fn title_similarity(a: &str, b: &str) -> f64 {
    let na = normalize_title_for_match(a);
    let nb = normalize_title_for_match(b);
    if na.is_empty() || nb.is_empty() {
        return 0.0;
    }
    let seq = sequence_similarity(&na, &nb);
    let sa: HashSet<&str> = na.split_whitespace().collect();
    let sb: HashSet<&str> = nb.split_whitespace().collect();
    let inter = sa.intersection(&sb).count();
    let union = sa.union(&sb).count().max(1);
    let jac = inter as f64 / union as f64;
    ((0.6 * seq + 0.4 * jac) * 10000.0).round() / 10000.0
}

fn reconstruct_openalex_abstract(inv_idx: Option<&Value>) -> String {
    let Some(map) = inv_idx.and_then(Value::as_object) else {
        return String::new();
    };
    let mut pos_map: HashMap<usize, String> = HashMap::new();
    for (word, positions) in map {
        let Some(arr) = positions.as_array() else {
            continue;
        };
        for p in arr {
            if let Some(idx) = p.as_u64() {
                pos_map.insert(idx as usize, word.clone());
            }
        }
    }
    if pos_map.is_empty() {
        return String::new();
    }
    let mut keys: Vec<usize> = pos_map.keys().copied().collect();
    keys.sort_unstable();
    let joined = keys
        .into_iter()
        .filter_map(|k| pos_map.remove(&k))
        .collect::<Vec<_>>()
        .join(" ");
    MULTI_WS_RE.replace_all(&joined, " ").trim().to_string()
}

fn parse_crossref_work(work: &Value) -> MetadataCandidate {
    let title = work
        .get("title")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(Value::as_str)
        .map(strip_xml_tags)
        .unwrap_or_default();

    let mut authors_list = Vec::new();
    if let Some(arr) = work.get("author").and_then(Value::as_array) {
        for a in arr {
            let given = a.get("given").and_then(Value::as_str).unwrap_or("").trim();
            let family = a.get("family").and_then(Value::as_str).unwrap_or("").trim();
            if !given.is_empty() && !family.is_empty() {
                authors_list.push(format!("{given} {family}"));
            } else if !family.is_empty() {
                authors_list.push(family.to_string());
            } else if let Some(nm) = a.get("name").and_then(Value::as_str) {
                let nm = nm.trim();
                if !nm.is_empty() {
                    authors_list.push(nm.to_string());
                }
            }
        }
    }

    let mut journal = work
        .get("container-title")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(Value::as_str)
        .map(|s| html_unescape(s).trim().to_string())
        .unwrap_or_default();
    if journal.is_empty()
        && let Some(inst) = work
            .get("institution")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(|o| o.get("name"))
            .and_then(Value::as_str)
    {
        journal = inst.trim().to_string();
    }
    if journal.is_empty()
        && let Some(gt) = work.get("group-title").and_then(Value::as_str)
    {
        journal = gt.trim().to_string();
    }

    let mut year = None;
    for date_key in [
        "published-print",
        "published-online",
        "published",
        "issued",
        "created",
    ] {
        if let Some(y) = work
            .get(date_key)
            .and_then(|d| d.get("date-parts"))
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(Value::as_i64)
        {
            year = Some(y as i32);
            break;
        }
    }

    let doi = work.get("DOI").and_then(Value::as_str).and_then(clean_doi);
    let pages = work
        .get("page")
        .or_else(|| work.get("article-number"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let abstract_text = work
        .get("abstract")
        .and_then(Value::as_str)
        .map(strip_xml_tags)
        .unwrap_or_default();
    let citation_count = work
        .get("is-referenced-by-count")
        .and_then(Value::as_i64)
        .map(|n| n as i32);
    let url = work
        .get("URL")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            doi.as_ref()
                .map(|d| format!("https://doi.org/{d}"))
                .unwrap_or_default()
        });

    MetadataCandidate {
        title,
        authors: format_authors_display(&authors_list),
        authors_list,
        journal,
        year,
        volume: work
            .get("volume")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string(),
        issue: work
            .get("issue")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string(),
        pages,
        doi,
        pmid: None,
        pmcid: None,
        arxiv_id: None,
        abstract_text,
        publisher: html_unescape(work.get("publisher").and_then(Value::as_str).unwrap_or(""))
            .trim()
            .to_string(),
        url,
        citation_count,
        metadata_source: "crossref".to_string(),
        match_score: 0.0,
    }
}

fn parse_openalex_work(work: &Value) -> MetadataCandidate {
    let title = work
        .get("display_name")
        .or_else(|| work.get("title"))
        .and_then(Value::as_str)
        .map(strip_xml_tags)
        .unwrap_or_default();

    let mut authors_list = Vec::new();
    if let Some(arr) = work.get("authorships").and_then(Value::as_array) {
        for auth in arr {
            let name = auth
                .get("author")
                .and_then(|a| a.get("display_name"))
                .or_else(|| auth.get("raw_author_name"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if !name.is_empty() {
                authors_list.push(name.to_string());
            }
        }
    }

    let primary_loc = work.get("primary_location");
    let source = primary_loc.and_then(|pl| pl.get("source"));
    let journal = source
        .and_then(|s| s.get("display_name"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let publisher = source
        .and_then(|s| s.get("host_organization_name"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let bib = work.get("biblio");
    let fp = bib
        .and_then(|b| b.get("first_page"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let lp = bib
        .and_then(|b| b.get("last_page"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let pages = if !fp.is_empty() && !lp.is_empty() && fp != lp {
        format!("{fp}-{lp}")
    } else if !fp.is_empty() {
        fp.to_string()
    } else {
        lp.to_string()
    };

    let ids = work.get("ids");
    let doi = work
        .get("doi")
        .or_else(|| ids.and_then(|i| i.get("doi")))
        .and_then(Value::as_str)
        .and_then(clean_doi);
    let pmid = ids
        .and_then(|i| i.get("pmid"))
        .and_then(Value::as_str)
        .map(|s| s.chars().filter(|c| c.is_ascii_digit()).collect::<String>())
        .filter(|s| !s.is_empty());
    let pmcid = ids
        .and_then(|i| i.get("pmcid"))
        .and_then(Value::as_str)
        .and_then(extract_pmcid_from_text);

    let abstract_text = reconstruct_openalex_abstract(work.get("abstract_inverted_index"));
    let year = work
        .get("publication_year")
        .and_then(Value::as_i64)
        .map(|y| y as i32);
    let citation_count = work
        .get("cited_by_count")
        .and_then(Value::as_i64)
        .map(|c| c as i32);
    let url = if let Some(ref d) = doi {
        format!("https://doi.org/{d}")
    } else {
        primary_loc
            .and_then(|pl| pl.get("landing_page_url"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string()
    };

    MetadataCandidate {
        title,
        authors: format_authors_display(&authors_list),
        authors_list,
        journal,
        year,
        volume: bib
            .and_then(|b| b.get("volume"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string(),
        issue: bib
            .and_then(|b| b.get("issue"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string(),
        pages,
        doi,
        pmid,
        pmcid,
        arxiv_id: None,
        abstract_text,
        publisher,
        url,
        citation_count,
        metadata_source: "openalex".to_string(),
        match_score: 0.0,
    }
}

fn parse_pubmed_summary(pmid: &str, rec: &Value) -> Option<MetadataCandidate> {
    let title = rec
        .get("title")
        .and_then(Value::as_str)
        .map(strip_xml_tags)
        .unwrap_or_default()
        .trim_end_matches('.')
        .trim()
        .to_string();
    if title.is_empty() {
        return None;
    }

    let mut authors_list = Vec::new();
    if let Some(arr) = rec.get("authors").and_then(Value::as_array) {
        for a in arr {
            if let Some(nm) = a.get("name").and_then(Value::as_str) {
                let nm = nm.trim();
                if !nm.is_empty() {
                    authors_list.push(nm.to_string());
                }
            }
        }
    }

    let journal = rec
        .get("fulljournalname")
        .or_else(|| rec.get("source"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let pubdate = rec.get("pubdate").and_then(Value::as_str).unwrap_or("");
    let year = YEAR_4_RE
        .captures(pubdate)
        .and_then(|c| c.get(1))
        .and_then(|m| m.as_str().parse::<i32>().ok());

    let mut doi = None;
    let mut pmcid = None;
    if let Some(aids) = rec.get("articleids").and_then(Value::as_array) {
        for aid in aids {
            let idtype = aid.get("idtype").and_then(Value::as_str).unwrap_or("");
            let val = aid.get("value").and_then(Value::as_str).unwrap_or("");
            if idtype.eq_ignore_ascii_case("doi") && doi.is_none() {
                doi = clean_doi(val);
            } else if idtype.eq_ignore_ascii_case("pmc") && pmcid.is_none() {
                pmcid = extract_pmcid_from_text(val);
            }
        }
    }

    let url = doi
        .as_ref()
        .map(|d| format!("https://doi.org/{d}"))
        .unwrap_or_else(|| format!("https://pubmed.ncbi.nlm.nih.gov/{pmid}/"));

    Some(MetadataCandidate {
        title,
        authors: format_authors_display(&authors_list),
        authors_list,
        journal,
        year,
        volume: rec
            .get("volume")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string(),
        issue: rec
            .get("issue")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string(),
        pages: rec
            .get("pages")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string(),
        doi,
        pmid: Some(pmid.to_string()),
        pmcid,
        arxiv_id: None,
        abstract_text: String::new(),
        publisher: String::new(),
        url,
        citation_count: None,
        metadata_source: "pubmed".to_string(),
        match_score: 0.0,
    })
}

fn search_pubmed(client: &Client, query: &str, limit: usize) -> Vec<MetadataCandidate> {
    let mut out = Vec::new();
    let Ok(resp) = client
        .get("https://eutils.ncbi.nlm.nih.gov/entrez/eutils/esearch.fcgi")
        .query(&[
            ("db", "pubmed"),
            ("retmode", "json"),
            ("retmax", &limit.to_string()),
            ("term", query),
        ])
        .send()
    else {
        return out;
    };
    if !resp.status().is_success() {
        return out;
    }
    let Ok(json) = resp.json::<Value>() else {
        return out;
    };
    let Some(idlist) = json
        .get("esearchresult")
        .and_then(|r| r.get("idlist"))
        .and_then(Value::as_array)
    else {
        return out;
    };
    let ids: Vec<&str> = idlist.iter().filter_map(Value::as_str).collect();
    if ids.is_empty() {
        return out;
    }

    let joined = ids.join(",");
    let Ok(sum_resp) = client
        .get("https://eutils.ncbi.nlm.nih.gov/entrez/eutils/esummary.fcgi")
        .query(&[("db", "pubmed"), ("retmode", "json"), ("id", &joined)])
        .send()
    else {
        return out;
    };
    if !sum_resp.status().is_success() {
        return out;
    }
    let Ok(sum_json) = sum_resp.json::<Value>() else {
        return out;
    };
    let Some(result_obj) = sum_json.get("result") else {
        return out;
    };
    for id in ids {
        if let Some(rec) = result_obj.get(id)
            && let Some(cand) = parse_pubmed_summary(id, rec)
        {
            out.push(cand);
        }
    }
    out
}

fn merge_verified(primary: &MetadataCandidate, secondary: &MetadataCandidate) -> MetadataCandidate {
    let mut out = primary.clone();
    if out.abstract_text.is_empty() && !secondary.abstract_text.is_empty() {
        out.abstract_text = secondary.abstract_text.clone();
    }
    if out.journal.is_empty() && !secondary.journal.is_empty() {
        out.journal = secondary.journal.clone();
    }
    if out.publisher.is_empty() && !secondary.publisher.is_empty() {
        out.publisher = secondary.publisher.clone();
    }
    if out.pmid.is_none() && secondary.pmid.is_some() {
        out.pmid = secondary.pmid.clone();
    }
    if out.pmcid.is_none() && secondary.pmcid.is_some() {
        out.pmcid = secondary.pmcid.clone();
    }
    if out.arxiv_id.is_none() && secondary.arxiv_id.is_some() {
        out.arxiv_id = secondary.arxiv_id.clone();
    }
    if out.volume.is_empty() && !secondary.volume.is_empty() {
        out.volume = secondary.volume.clone();
    }
    if out.issue.is_empty() && !secondary.issue.is_empty() {
        out.issue = secondary.issue.clone();
    }
    if out.pages.is_empty() && !secondary.pages.is_empty() {
        out.pages = secondary.pages.clone();
    }
    if out.url.is_empty() && !secondary.url.is_empty() {
        out.url = secondary.url.clone();
    }
    if out.authors_list.is_empty() && !secondary.authors_list.is_empty() {
        out.authors_list = secondary.authors_list.clone();
        out.authors = secondary.authors.clone();
    }
    match (out.citation_count, secondary.citation_count) {
        (None, Some(sc)) => out.citation_count = Some(sc),
        (Some(oc), Some(sc)) if sc > oc => out.citation_count = Some(sc),
        _ => {}
    }
    if out.year.is_none() && secondary.year.is_some() {
        out.year = secondary.year;
    }
    out
}

pub fn candidate_to_metadata_update(
    cand: &MetadataCandidate,
    status: &str,
) -> MetadataUpdate {
    MetadataUpdate {
        title: (!cand.title.is_empty()).then(|| cand.title.clone()),
        authors: (!cand.authors.is_empty()).then(|| cand.authors.clone()),
        authors_list: (!cand.authors_list.is_empty()).then(|| cand.authors_list.clone()),
        journal: (!cand.journal.is_empty()).then(|| cand.journal.clone()),
        year: cand.year,
        volume: (!cand.volume.is_empty()).then(|| cand.volume.clone()),
        issue: (!cand.issue.is_empty()).then(|| cand.issue.clone()),
        pages: (!cand.pages.is_empty()).then(|| cand.pages.clone()),
        doi: cand.doi.clone(),
        pmid: cand.pmid.clone(),
        pmcid: cand.pmcid.clone(),
        arxiv_id: cand.arxiv_id.clone(),
        abstract_text: (!cand.abstract_text.is_empty()).then(|| cand.abstract_text.clone()),
        publisher: (!cand.publisher.is_empty()).then(|| cand.publisher.clone()),
        url: (!cand.url.is_empty()).then(|| cand.url.clone()),
        citation_count: cand.citation_count,
        metadata_status: Some(status.to_string()),
        metadata_source: Some(cand.metadata_source.clone()),
    }
}

/// Lookup authoritative metadata for a DOI via CrossRef + OpenAlex enrichment.
pub fn fetch_by_doi(doi: &str) -> Option<MetadataCandidate> {
    let clean = clean_doi(doi)?;
    let client = http_client(12).ok()?;

    let mut cr_meta: Option<MetadataCandidate> = None;
    let mut oa_meta: Option<MetadataCandidate> = None;

    let cr_url = format!(
        "https://api.crossref.org/works/{}",
        urlencoding::encode(&clean)
    );
    if let Ok(r) = client.get(&cr_url).send()
        && r.status().is_success()
        && let Ok(json) = r.json::<Value>()
        && let Some(msg) = json.get("message")
        && msg.is_object()
    {
        cr_meta = Some(parse_crossref_work(msg));
    }

    let need_oa = cr_meta.as_ref().is_none_or(|c| {
        c.abstract_text.is_empty() || c.journal.is_empty() || c.pmid.is_none()
    });
    if need_oa {
        let oa_url = format!(
            "https://api.openalex.org/works/https://doi.org/{}",
            urlencoding::encode(&clean)
        );
        if let Ok(r2) = client.get(&oa_url).send()
            && r2.status().is_success()
            && let Ok(json) = r2.json::<Value>()
            && json.get("id").is_some()
        {
            oa_meta = Some(parse_openalex_work(&json));
        }
    }

    match (cr_meta, oa_meta) {
        (Some(cr), Some(oa)) => {
            let mut merged = merge_verified(&cr, &oa);
            merged.metadata_source = "crossref+openalex".to_string();
            Some(merged)
        }
        (Some(cr), None) => Some(cr),
        (None, Some(oa)) => Some(oa),
        (None, None) => None,
    }
}

/// Search CrossRef, OpenAlex, and PubMed by DOI or bibliographic title/author query.
/// Returns ranked metadata candidates with `match_score` in `0.0..=1.0`.
pub fn search_metadata_online(query: &str, doi: Option<&str>) -> Vec<MetadataCandidate> {
    let limit = 6usize;

    let maybe_doi = doi
        .and_then(clean_doi)
        .or_else(|| if query.contains("10.") { clean_doi(query) } else { None });
    if let Some(d) = maybe_doi
        && let Some(mut hit) = fetch_by_doi(&d)
    {
        hit.match_score = 1.0;
        return vec![hit];
    }

    let q = query.trim();
    if q.len() < 4 {
        return Vec::new();
    }
    let Ok(client) = http_client(12) else {
        return Vec::new();
    };
    let q_trunc: String = q.chars().take(240).collect();

    let mut raw_cands: Vec<MetadataCandidate> = Vec::new();

    // 1. CrossRef bibliographic search
    if let Ok(r) = client
        .get("https://api.crossref.org/works")
        .query(&[
            ("query.bibliographic", q_trunc.as_str()),
            ("rows", &limit.to_string()),
        ])
        .send()
        && r.status().is_success()
        && let Ok(json) = r.json::<Value>()
        && let Some(items) = json
            .get("message")
            .and_then(|m| m.get("items"))
            .and_then(Value::as_array)
    {
        for it in items {
            if it.is_object() {
                raw_cands.push(parse_crossref_work(it));
            }
        }
    }

    // 2. OpenAlex search
    if let Ok(r2) = client
        .get("https://api.openalex.org/works")
        .query(&[("search", q_trunc.as_str()), ("per-page", &limit.to_string())])
        .send()
        && r2.status().is_success()
        && let Ok(json) = r2.json::<Value>()
        && let Some(items) = json.get("results").and_then(Value::as_array)
    {
        for it in items {
            if it.is_object() {
                raw_cands.push(parse_openalex_work(it));
            }
        }
    }

    // 3. PubMed E-utilities search
    let pm_cands = search_pubmed(&client, &q_trunc, 4);
    raw_cands.extend(pm_cands);

    // Deduplicate by DOI or normalized title (merging CrossRef + OpenAlex + PubMed!)
    let mut by_key: HashMap<String, MetadataCandidate> = HashMap::new();
    for c in raw_cands {
        let key = c
            .doi
            .as_deref()
            .map(|d| d.to_ascii_lowercase())
            .filter(|d| !d.is_empty())
            .unwrap_or_else(|| normalize_title_for_match(&c.title));
        if key.is_empty() {
            continue;
        }
        if let Some(existing) = by_key.get(&key) {
            let merged = if existing.metadata_source == "crossref" {
                merge_verified(existing, &c)
            } else {
                merge_verified(&c, existing)
            };
            by_key.insert(key, merged);
        } else {
            by_key.insert(key, c);
        }
    }

    let mut ranked: Vec<MetadataCandidate> = by_key.into_values().collect();
    for c in &mut ranked {
        c.match_score = title_similarity(q, &c.title);
    }
    ranked.sort_by(|a, b| {
        b.match_score
            .partial_cmp(&a.match_score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.citation_count.unwrap_or(0).cmp(&a.citation_count.unwrap_or(0)))
    });
    ranked.truncate(limit);
    ranked
}

fn verify_metadata_lookup(
    title: &str,
    doi: Option<&str>,
    pmid: Option<&str>,
    arxiv_id: Option<&str>,
) -> (Option<MetadataCandidate>, Vec<MetadataCandidate>) {
    if let Some(d) = doi.filter(|s| !s.trim().is_empty())
        && let Some(mut hit) = fetch_by_doi(d)
    {
        hit.match_score = 1.0;
        return (Some(hit.clone()), vec![hit]);
    }

    if let Some(ax) = arxiv_id.filter(|s| !s.trim().is_empty()) {
        let clean_ax = ARXIV_VER_RE.replace(ax.trim(), "");
        if let Some(mut hit) = fetch_by_doi(&format!("10.48550/arXiv.{clean_ax}")) {
            hit.arxiv_id = Some(ax.to_string());
            hit.match_score = 1.0;
            return (Some(hit.clone()), vec![hit]);
        }
    }

    if let Some(pm) = pmid.filter(|s| !s.trim().is_empty()) {
        let digits: String = pm.chars().filter(|c| c.is_ascii_digit()).collect();
        if !digits.is_empty()
            && let Ok(client) = http_client(12)
            && let Ok(r) = client
                .get(format!("https://api.openalex.org/works/pmid:{digits}"))
                .send()
            && r.status().is_success()
            && let Ok(json) = r.json::<Value>()
        {
            let mut oa = parse_openalex_work(&json);
            if let Some(ref oa_doi) = oa.doi
                && let Some(mut cr) = fetch_by_doi(oa_doi)
            {
                if cr.pmid.is_none() {
                    cr.pmid = Some(digits);
                }
                cr.match_score = 1.0;
                return (Some(cr.clone()), vec![cr]);
            }
            oa.match_score = 1.0;
            return (Some(oa.clone()), vec![oa]);
        }
    }

    let cands = search_metadata_online(title, None);
    if let Some(best) = cands.first()
        && best.match_score >= 0.78
    {
        if let Some(ref b_doi) = best.doi
            && let Some(mut full) = fetch_by_doi(b_doi)
        {
            full.match_score = best.match_score;
            return (Some(full), cands);
        }
        return (Some(best.clone()), cands);
    }

    (None, cands)
}

/// Verify metadata for a paper in `db` against CrossRef / OpenAlex / PubMed and optionally apply the best match.
pub fn verify_paper_metadata(
    db: &Database,
    paper_id: &str,
    doi_override: Option<&str>,
    query_override: Option<&str>,
    apply_best: bool,
) -> Result<VerifyMetadataResult> {
    let Some(summary) = db.get_paper(paper_id)? else {
        bail!("Paper not found: {paper_id}");
    };

    let q_ov = query_override.map(str::trim).filter(|s| !s.is_empty());
    let d_ov = doi_override.map(str::trim).filter(|s| !s.is_empty());

    let (best, candidates) = if let (Some(q), None) = (q_ov, d_ov) {
        let cands = search_metadata_online(q, None);
        let best = if apply_best {
            cands.first().filter(|c| c.match_score >= 0.78).cloned()
        } else {
            None
        };
        (best, cands)
    } else {
        verify_metadata_lookup(
            &summary.title,
            d_ov.or(summary.doi.as_deref()),
            summary.pmid.as_deref(),
            summary.arxiv_id.as_deref(),
        )
    };

    if let Some(b) = best
        && apply_best
    {
        let upd = candidate_to_metadata_update(&b, "verified");
        let updated = db.update_paper_metadata(paper_id, &upd)?.unwrap_or(summary);
        return Ok(VerifyMetadataResult {
            verified: true,
            paper: updated,
            candidates,
        });
    }

    let updated = if q_ov.is_none() {
        let upd = MetadataUpdate {
            metadata_status: Some("needs_review".to_string()),
            ..Default::default()
        };
        db.update_paper_metadata(paper_id, &upd)?.unwrap_or(summary)
    } else {
        summary
    };

    Ok(VerifyMetadataResult {
        verified: false,
        paper: updated,
        candidates,
    })
}

fn parse_citation_parts(cleaned: &str, first_author: &str) -> (String, String, String) {
    // Pattern A: Author-year format: "Authors (2020). Title sentence. Journal..."
    if let Some(cap) = CIT_AY_RE.captures(cleaned) {
        let authors = cap
            .name("authors")
            .map(|m| m.as_str().trim())
            .unwrap_or("")
            .to_string();
        let rest = cap.name("rest").map(|m| m.as_str().trim()).unwrap_or("");
        let mut parts = SENTENCE_SPLIT_RE.splitn(rest, 2);
        let title = parts.next().unwrap_or(rest).trim().to_string();
        let journal = parts.next().unwrap_or("").trim().to_string();
        if title.len() >= 12 {
            return (authors, title, journal);
        }
    }

    // Pattern B: Nature/Cell/Science format: "Authors, A. & Author, B. Title sentence. Journal 12, 34-56 (2020)."
    if let Some(cap) = CIT_SPLIT_RE.captures(cleaned) {
        let authors = cap
            .name("authors")
            .map(|m| m.as_str().trim())
            .unwrap_or("")
            .to_string();
        let rest = cap.name("rest").map(|m| m.as_str().trim()).unwrap_or("");
        let mut parts = SENTENCE_SPLIT_RE.splitn(rest, 2);
        let title = parts.next().unwrap_or(rest).trim().to_string();
        let journal = parts.next().unwrap_or("").trim().to_string();
        return (authors, title, journal);
    }

    let parts: Vec<&str> = SENTENCE_SPLIT_RE
        .split(cleaned)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let authors = if !first_author.is_empty() {
        first_author.to_string()
    } else if parts.len() >= 2 {
        parts[0].to_string()
    } else {
        String::new()
    };
    let title = if parts.len() >= 2 {
        parts[1].to_string()
    } else {
        cleaned.chars().take(220).collect()
    };
    let journal = if parts.len() >= 3 {
        parts[2].to_string()
    } else {
        String::new()
    };
    (authors, title, journal)
}

fn resolve_citation_reference_inner(
    raw_text: &str,
    first_author: &str,
    year: Option<&str>,
    timeout_secs: u64,
    enrich_doi: bool,
) -> (MetadataUpdate, bool) {
    let cleaned = LEADING_CIT_NUM_RE.replace(raw_text.trim(), "");
    let cleaned = MULTI_WS_RE.replace_all(&cleaned, " ").trim().to_string();

    let yr_int: Option<i32> = year
        .and_then(|y| {
            let t = y.trim();
            if t.len() == 4 && t.chars().all(|c| c.is_ascii_digit()) {
                t.parse::<i32>().ok()
            } else {
                None
            }
        })
        .or_else(|| {
            YEAR_4_RE
                .captures(&cleaned)
                .and_then(|c| c.get(1))
                .and_then(|m| m.as_str().parse::<i32>().ok())
        });

    // 1. Direct DOI embedded in citation string
    if let Some(m) = DOI_RE.find(&cleaned)
        && let Some(clean_embedded) = clean_doi(m.as_str())
    {
        if !enrich_doi {
            return (
                MetadataUpdate {
                    doi: Some(clean_embedded.clone()),
                    url: Some(format!("https://doi.org/{clean_embedded}")),
                    metadata_status: Some("verified".to_string()),
                    ..Default::default()
                },
                true,
            );
        }
        if let Some(hit) = fetch_by_doi(&clean_embedded) {
            return (candidate_to_metadata_update(&hit, "verified"), true);
        }
    }

    let ref_norm = normalize_title_for_match(&cleaned);
    let ref_tokens: HashSet<&str> = ref_norm.split_whitespace().collect();

    let score_cand = |cand: &MetadataCandidate| -> f64 {
        let norm_t = normalize_title_for_match(&cand.title);
        let t_tokens: Vec<&str> = norm_t.split_whitespace().filter(|w| w.len() >= 3).collect();
        if t_tokens.is_empty() {
            return 0.0;
        }
        let hits = t_tokens.iter().filter(|w| ref_tokens.contains(**w)).count();
        let mut score = (hits as f64 / t_tokens.len() as f64) * 0.78;

        if let (Some(y_ref), Some(y_cand)) = (yr_int, cand.year) {
            let diff = (y_cand - y_ref).abs();
            if diff == 0 {
                score += 0.14;
            } else if diff == 1 {
                score += 0.05;
            } else {
                score -= 0.25;
            }
        }

        let cand_surname = cand
            .authors_list
            .first()
            .map(|a| normalize_title_for_match(a))
            .and_then(|n| n.split_whitespace().last().map(String::from))
            .unwrap_or_default();
        if cand_surname.len() >= 3 && ref_tokens.contains(cand_surname.as_str()) {
            score += 0.14;
        } else if !first_author.is_empty() {
            let fa_norm = normalize_title_for_match(first_author);
            if !fa_norm.is_empty() && normalize_title_for_match(&cand.authors).contains(&fa_norm) {
                score += 0.10;
            }
        }

        (score.clamp(0.0, 1.0) * 10000.0).round() / 10000.0
    };

    let mut cands: Vec<MetadataCandidate> = Vec::new();
    let client_opt = http_client(timeout_secs).ok();

    // 2. CrossRef bibliographic search
    if let Some(ref client) = client_opt {
        let q320: String = cleaned.chars().take(320).collect();
        if let Ok(r) = client
            .get("https://api.crossref.org/works")
            .query(&[("query.bibliographic", q320.as_str()), ("rows", "5")])
            .send()
            && r.status().is_success()
            && let Ok(json) = r.json::<Value>()
            && let Some(items) = json
                .get("message")
                .and_then(|m| m.get("items"))
                .and_then(Value::as_array)
        {
            for it in items {
                if it.is_object() {
                    cands.push(parse_crossref_work(it));
                }
            }
        }
    }

    let mut best: Option<MetadataCandidate> = None;
    let mut best_score = 0.0_f64;
    for c in cands {
        let sc = score_cand(&c);
        if sc > best_score {
            best_score = sc;
            best = Some(c);
        }
    }

    // 3. OpenAlex fallback if CrossRef missed or scored low
    let (fallback_authors, fallback_title, fallback_journal) =
        parse_citation_parts(&cleaned, first_author);
    if best_score < 0.72
        && let Some(ref client) = client_opt
    {
        let oa_query: String = if fallback_title.len() >= 18 {
            fallback_title.chars().take(240).collect()
        } else {
            cleaned.chars().take(260).collect()
        };
        if let Ok(r2) = client
            .get("https://api.openalex.org/works")
            .query(&[("search", oa_query.as_str()), ("per-page", "5")])
            .send()
            && r2.status().is_success()
            && let Ok(json) = r2.json::<Value>()
            && let Some(items) = json.get("results").and_then(Value::as_array)
        {
            for it in items {
                if it.is_object() {
                    let c = parse_openalex_work(it);
                    let sc = score_cand(&c);
                    if sc > best_score {
                        best_score = sc;
                        best = Some(c);
                    }
                }
            }
        }
    }

    if let Some(b) = best
        && best_score >= 0.72
    {
        if enrich_doi
            && let Some(ref b_doi) = b.doi
            && let Some(full) = fetch_by_doi(b_doi)
        {
            return (candidate_to_metadata_update(&full, "verified"), true);
        }
        return (candidate_to_metadata_update(&b, "verified"), true);
    }

    // 4. Offline / unmatched fallback
    let fallback_t: String = if !fallback_title.is_empty() {
        fallback_title.chars().take(280).collect()
    } else {
        cleaned.chars().take(220).collect()
    };
    let fallback_a: String = fallback_authors.chars().take(180).collect();
    let fallback_j: String = TRAILING_VOL_RE
        .replace(&fallback_journal, "")
        .trim()
        .chars()
        .take(120)
        .collect();

    let fallback = MetadataUpdate {
        title: Some(fallback_t),
        authors: Some(fallback_a.clone()),
        authors_list: if fallback_a.is_empty() {
            Some(Vec::new())
        } else {
            Some(vec![fallback_a])
        },
        journal: Some(fallback_j),
        year: yr_int,
        metadata_status: Some("needs_review".to_string()),
        metadata_source: Some("citation".to_string()),
        ..Default::default()
    };
    (fallback, false)
}

/// Resolve a raw bibliography citation string into structured metadata via CrossRef + OpenAlex.
/// Returns `(MetadataUpdate, is_verified)`.
pub fn resolve_citation_reference(
    raw_text: &str,
    first_author: &str,
    year: Option<&str>,
) -> (MetadataUpdate, bool) {
    resolve_citation_reference_inner(raw_text, first_author, year, 12, true)
}

/// Resolve a raw bibliography citation string directly to the best online URL
/// (inline DOI/arXiv/PMID/URL -> CrossRef/OpenAlex -> Google Scholar search fallback).
pub fn resolve_citation_online_url(
    raw_text: &str,
    first_author: &str,
    year: Option<&str>,
) -> String {
    let cleaned = LEADING_CIT_NUM_RE.replace(raw_text.trim(), "");
    let cleaned = MULTI_WS_RE.replace_all(&cleaned, " ").trim().to_string();

    // Fast inline identifier checks (zero network calls!)
    if let Some(m) = DOI_RE.find(&cleaned)
        && let Some(cd) = clean_doi(m.as_str())
    {
        return format!("https://doi.org/{cd}");
    }
    if let Some(ax) = extract_arxiv_from_text(&cleaned) {
        return format!("https://arxiv.org/abs/{ax}");
    }
    if let Some(pm) = extract_pmid_from_text(&cleaned) {
        return format!("https://pubmed.ncbi.nlm.nih.gov/{pm}/");
    }
    if let Some(m) = URL_INLINE_RE.find(&cleaned) {
        return m.as_str().trim_end_matches(['.', ',', ';', ']']).to_string();
    }

    let (meta, _) = resolve_citation_reference_inner(&cleaned, first_author, year, 8, false);
    if let Some(d) = meta.doi.as_deref().and_then(clean_doi) {
        return format!("https://doi.org/{d}");
    }
    if let Some(url) = meta.url.as_deref().map(str::trim)
        && (url.starts_with("http://") || url.starts_with("https://"))
    {
        return url.to_string();
    }
    if let Some(pm) = meta.pmid.as_deref() {
        let digits: String = pm.chars().filter(|c| c.is_ascii_digit()).collect();
        if !digits.is_empty() {
            return format!("https://pubmed.ncbi.nlm.nih.gov/{digits}/");
        }
    }
    if let Some(ax) = meta.arxiv_id.as_deref().map(str::trim)
        && !ax.is_empty()
    {
        let stripped = ARXIV_PREFIX_RE.replace(ax, "");
        return format!("https://arxiv.org/abs/{stripped}");
    }

    // Fallback: Google Scholar query
    let title = meta.title.as_deref().unwrap_or("").trim();
    let yr_str = year.unwrap_or("").trim();
    let fa = first_author.trim();
    let mut parts: Vec<String> = Vec::new();
    if !title.is_empty() {
        parts.push(title.to_string());
    } else {
        parts.push(cleaned.chars().take(200).collect());
    }
    if !fa.is_empty()
        && (title.is_empty()
            || !title.to_ascii_lowercase().contains(&fa.to_ascii_lowercase()))
    {
        parts.push(fa.to_string());
    }
    if !yr_str.is_empty() {
        parts.push(yr_str.to_string());
    }
    let joined: String = parts.join(" ").chars().take(240).collect();
    let q = if joined.is_empty() {
        cleaned.chars().take(200).collect::<String>()
    } else {
        joined
    };
    format!(
        "https://scholar.google.com/scholar?q={}",
        urlencoding::encode(&q)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_authors(n: usize) -> Vec<String> {
        (1..=n).map(|i| format!("Author {i}")).collect()
    }

    #[test]
    fn test_format_authors_display_counts() {
        // 0 authors (and whitespace-only entries)
        assert_eq!(format_authors_display(&[]), "");
        assert_eq!(format_authors_display(&["  ".into(), "".into()]), "");

        // 1 author
        assert_eq!(
            format_authors_display(&["  Alice Smith  ".into()]),
            "Alice Smith"
        );

        // 3 authors
        assert_eq!(
            format_authors_display(&mk_authors(3)),
            "Author 1, Author 2, Author 3"
        );

        // 5 authors (full list, no ellipsis)
        assert_eq!(
            format_authors_display(&mk_authors(5)),
            "Author 1, Author 2, Author 3, Author 4, Author 5"
        );

        // 6 authors (first 3 …, last 2)
        assert_eq!(
            format_authors_display(&mk_authors(6)),
            "Author 1, Author 2, Author 3, \u{2026}, Author 5, Author 6"
        );

        // 15 authors (first 3 …, last 2)
        assert_eq!(
            format_authors_display(&mk_authors(15)),
            "Author 1, Author 2, Author 3, \u{2026}, Author 14, Author 15"
        );
    }

    #[test]
    fn test_format_authors_compact_str_formats() {
        assert_eq!(format_authors_compact_str("   "), "");

        // Semicolon-separated 10 authors
        let semi_10 = mk_authors(10).join("; ");
        assert_eq!(
            format_authors_compact_str(&semi_10),
            "Author 1, Author 2, Author 3, \u{2026}, Author 9, Author 10"
        );

        // Comma-separated 10 full names
        let comma_10 = mk_authors(10).join(", ");
        assert_eq!(
            format_authors_compact_str(&comma_10),
            "Author 1, Author 2, Author 3, \u{2026}, Author 9, Author 10"
        );

        // 4 authors (both comma and semicolon)
        assert_eq!(
            format_authors_compact_str("Alice One, Bob Two, Carol Three, Dave Four"),
            "Alice One, Bob Two, Carol Three, Dave Four"
        );
        assert_eq!(
            format_authors_compact_str("Alice One; Bob Two; Carol Three; Dave Four"),
            "Alice One, Bob Two, Carol Three, Dave Four"
        );

        // Legacy pre-truncated ellipsis strings preserved unchanged
        assert_eq!(
            format_authors_compact_str("  A One, B Two, C Three, \u{2026} Z Ten  "),
            "A One, B Two, C Three, \u{2026} Z Ten"
        );
        assert_eq!(
            format_authors_compact_str("A One, B Two, C Three, ..., Z Ten"),
            "A One, B Two, C Three, ..., Z Ten"
        );

        // Semicolon string that already contains ellipsis and <= 5 non-ellipsis parts
        assert_eq!(
            format_authors_compact_str("A One; B Two; C Three; \u{2026}; Z Ten"),
            "A One; B Two; C Three; \u{2026}; Z Ten"
        );

        // Semicolon string with standalone ellipsis and > 5 non-ellipsis parts
        assert_eq!(
            format_authors_compact_str("A1; A2; A3; \u{2026}; A4; A5; A6"),
            "A1, A2, A3, \u{2026}, A5, A6"
        );

        // Alternating "Surname, Initials" style: 4 authors should NOT truncate
        assert_eq!(
            format_authors_compact_str("Smith, A. B., Jones, C., Lee, D. E., Kim, F."),
            "Smith, A. B., Jones, C., Lee, D. E., Kim, F."
        );

        // Alternating "Surname, Initials" style: 6 authors (including 2-letter uppercase surname)
        assert_eq!(
            format_authors_compact_str(
                "SMITH, A. B., JONES, C., LEE, D., KIM, E. F., WU, G., LIN, H."
            ),
            "SMITH, A. B., JONES, C., LEE, D., \u{2026}, WU, G., LIN, H."
        );
    }
}
