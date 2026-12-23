//! Lightweight Retraction Watch & preprint-to-published publication alerts.
//!
//! Zero bulk CSV downloads: queries Crossref's official Retraction Watch integration
//! (`updated-by` with `source: "retraction-watch"` / `"publisher"`) in compact batched
//! HTTP requests (20 DOIs/call), supplemented by batched OpenAlex `is_retracted` checks
//! and batched Europe PMC PMID checks for papers without DOIs.

use crate::metadata::{http_client, sequence_similarity};
use crate::models::{PaperAlertUpdate, PaperSummary};
use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;
use std::collections::{HashMap, HashSet};

pub const PREPRINT_DOI_PREFIXES: &[&str] = &[
    "10.1101/",  // bioRxiv / medRxiv / CSHL
    "10.64898/", // bioRxiv (2026+ prefix)
    "10.48550/", // arXiv
    "10.21203/", // Research Square
    "10.2139/",  // SSRN
    "10.20944/", // Preprints.org
    "10.31219/", // OSF Preprints
    "10.26434/", // ChemRxiv
    "10.22541/", // Authorea
    "10.31234/", // PsyArXiv
    "10.31235/", // SocArXiv
    "10.31222/", // MetaArXiv
    "10.31223/", // EarthArXiv
];

pub const PREPRINT_JOURNAL_WORDS: &[&str] = &[
    "biorxiv",
    "medrxiv",
    "arxiv",
    "research square",
    "preprint",
    "ssrn",
    "chemrxiv",
    "authorea",
    "psyarxiv",
    "socarxiv",
    "eartharxiv",
    "techrxiv",
    "osf preprints",
];

/// Data, code, protocol, and institutional repositories that are NOT peer-reviewed journal publishers.
pub const NON_PUBLISHER_DOI_PREFIXES: &[&str] = &[
    "10.5281/",  // Zenodo
    "10.6084/",  // Figshare
    "10.5061/",  // Dryad
    "10.17605/", // OSF
    "10.17632/", // Mendeley Data
    "10.7910/",  // Harvard Dataverse
    "10.24433/", // Code Ocean
    "10.17504/", // protocols.io
    "10.4121/",  // 4TU.ResearchData
    "10.18129/", // Bioconductor
    "10.32614/", // CRAN
    "10.13140/", // ResearchGate
    "10.1594/",  // PANGAEA
    "10.5066/",  // USGS Data
    "10.17863/", // Apollo (Cambridge Repository)
    "10.25384/", // GSA Figshare Data
    "10.25386/", // Genetics Figshare Data
    "10.25387/", // G3 Figshare Data
    "10.5284/",  // Archaeology Data Service
];

pub const NON_PUBLISHER_SOURCE_WORDS: &[&str] = &[
    "zenodo",
    "figshare",
    "dryad",
    "open science framework",
    "osf.io",
    "mendeley data",
    "dataverse",
    "github",
    "gitlab",
    "code ocean",
    "protocols.io",
    "researchgate",
    "europe pmc",
    "pubmed central",
    "hal (",
    "hal-",
    "hal archives",
    "institutional repository",
    "data repository",
    "pangaea",
    "bioconductor",
    "4tu.researchdata",
    "f1000posters",
    "cern european organization for nuclear research",
    "openaire",
];

pub const PUBLISHED_WORK_TYPES: &[&str] = &[
    "article",
    "review",
    "journal-article",
    "book-chapter",
    "proceedings-article",
];

pub const PUBLISHED_SOURCE_TYPES: &[&str] = &["journal", "conference", "book series"];

static DOI_URL_PREFIX_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)^https?://(?:dx\.)?doi\.org/").unwrap());
static NON_ALNUM_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"[^a-z0-9]+").unwrap());
static HTML_TAG_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"<[^>]+>").unwrap());
static OA_FILTER_STRIP_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r#"[,:|"']"#).unwrap());

fn norm_doi(doi: Option<&str>) -> String {
    let Some(raw) = doi else {
        return String::new();
    };
    let stripped = DOI_URL_PREFIX_RE.replace(raw.trim(), "");
    stripped.trim().to_ascii_lowercase()
}

fn norm_title(title: &str) -> String {
    let low = title.to_ascii_lowercase();
    NON_ALNUM_RE.replace_all(&low, " ").trim().to_string()
}

/// Return true if a DOI, journal name, or arXiv ID identifies a preprint.
pub fn is_preprint_doi_or_journal(
    doi: Option<&str>,
    journal: &str,
    arxiv_id: Option<&str>,
) -> bool {
    let d = norm_doi(doi);
    if !d.is_empty() && PREPRINT_DOI_PREFIXES.iter().any(|pref| d.starts_with(pref)) {
        return true;
    }
    if arxiv_id.is_some_and(|a| !a.trim().is_empty()) && d.is_empty() {
        return true;
    }
    let j = journal.trim().to_ascii_lowercase();
    if !j.is_empty() && PREPRINT_JOURNAL_WORDS.iter().any(|w| j.contains(w)) {
        return true;
    }
    false
}

/// Return true when a candidate work is NOT a peer-reviewed published article
/// (e.g. preprint server, Zenodo/Figshare/Dryad/OSF repository, dataset, or software deposit).
pub fn is_non_journal_published_candidate(
    doi: Option<&str>,
    journal: &str,
    work_type: &str,
    source_type: &str,
) -> bool {
    if is_preprint_doi_or_journal(doi, journal, None) {
        return true;
    }
    let d = norm_doi(doi);
    if !d.is_empty() && NON_PUBLISHER_DOI_PREFIXES.iter().any(|pref| d.starts_with(pref)) {
        return true;
    }
    let j = journal.trim().to_ascii_lowercase();
    if !j.is_empty() && NON_PUBLISHER_SOURCE_WORDS.iter().any(|w| j.contains(w)) {
        return true;
    }
    let wt = work_type.trim().to_ascii_lowercase();
    if !wt.is_empty() && !PUBLISHED_WORK_TYPES.contains(&wt.as_str()) {
        return true;
    }
    let st = source_type.trim().to_ascii_lowercase();
    if !st.is_empty() && !PUBLISHED_SOURCE_TYPES.contains(&st.as_str()) {
        return true;
    }
    false
}

/* ==================== Lightweight Retraction Watch Parsing & Batched Lookups ==================== */

/// Structured retraction / expression-of-concern notice extracted from Crossref (Retraction Watch
/// or Publisher) or Europe PMC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetractionMatch {
    /// `"Retracted"`, `"Withdrawn"`, or `"Expression of Concern"`.
    pub kind: String,
    /// `"Retraction Watch"`, `"Publisher (CrossRef)"`, or `"PubMed / Europe PMC"`.
    pub source: String,
    /// ISO date string if known (e.g. `"2021-05-15"`).
    pub date: String,
    /// Notice DOI if reported.
    pub notice_doi: String,
    /// Optional human-readable notice title or extra details.
    pub detail: String,
}

impl RetractionMatch {
    pub fn format_note(&self) -> String {
        let mut head = self.kind.clone();
        let mut meta = Vec::new();
        if !self.source.is_empty() {
            meta.push(self.source.clone());
        }
        if !self.date.is_empty() {
            meta.push(self.date.clone());
        }
        if !meta.is_empty() {
            head.push_str(&format!(" ({})", meta.join(" · ")));
        }
        if !self.detail.is_empty() {
            head.push_str(&format!(" — {}", self.detail));
        }
        if !self.notice_doi.is_empty() {
            head.push_str(&format!(" [Notice: https://doi.org/{}]", self.notice_doi));
        }
        if self.detail.is_empty() && self.notice_doi.is_empty() {
            head.push_str(". Verify before citing.");
        }
        head
    }
}

fn format_crossref_date_parts(val: Option<&Value>) -> String {
    let Some(parts) = val
        .and_then(|u| u.get("date-parts"))
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(Value::as_array)
    else {
        return String::new();
    };
    let nums: Vec<i64> = parts.iter().filter_map(Value::as_i64).collect();
    match nums.as_slice() {
        [y, m, d, ..] => format!("{y:04}-{m:02}-{d:02}"),
        [y, m] => format!("{y:04}-{m:02}"),
        [y] => format!("{y:04}"),
        _ => String::new(),
    }
}

fn classify_update_kind(raw_type: &str, raw_label: &str) -> Option<(u8, &'static str)> {
    let hay = format!(
        "{} {}",
        raw_type.to_ascii_lowercase(),
        raw_label.to_ascii_lowercase()
    );
    if hay.contains("retract") {
        Some((3, "Retracted"))
    } else if hay.contains("withdraw") || hay.contains("remov") {
        Some((2, "Withdrawn"))
    } else if hay.contains("expression-of-concern") || hay.contains("expression of concern") {
        Some((1, "Expression of Concern"))
    } else {
        None
    }
}

/// Inspect a single Crossref work JSON object (`message` or an element of `message.items`)
/// for Retraction Watch (`updated-by` with `source: "retraction-watch"`) as well as
/// publisher-registered `updated-by`, `update-to`, and `relation.is-retracted-by` notices.
pub fn parse_crossref_retraction_info(work: &Value) -> Option<RetractionMatch> {
    let mut best: Option<(u8, RetractionMatch)> = None;

    // 1. `updated-by` — primary home of Crossref's integrated Retraction Watch database!
    if let Some(updated_by) = work.get("updated-by").and_then(Value::as_array) {
        for upd in updated_by {
            let rtype = upd.get("type").and_then(Value::as_str).unwrap_or("");
            let label = upd.get("label").and_then(Value::as_str).unwrap_or("");
            let Some((sev, kind)) = classify_update_kind(rtype, label) else {
                continue;
            };
            let src_raw = upd.get("source").and_then(Value::as_str).unwrap_or("");
            let is_rw = src_raw.to_ascii_lowercase().contains("retraction-watch");
            let source = if is_rw {
                "Retraction Watch"
            } else {
                "Publisher (CrossRef)"
            };
            // Prefer Retraction Watch over generic publisher record when severity ties
            let rank = sev * 2 + u8::from(is_rw);
            let date = format_crossref_date_parts(upd.get("updated"));
            let notice_doi = norm_doi(upd.get("DOI").and_then(Value::as_str));
            let cand = RetractionMatch {
                kind: kind.to_string(),
                source: source.to_string(),
                date,
                notice_doi,
                detail: String::new(),
            };
            if best.as_ref().is_none_or(|(r, _)| rank > *r) {
                best = Some((rank, cand));
            }
        }
    }

    // 2. `relation.is-retracted-by`
    if best.is_none()
        && let Some(rels) = work
            .get("relation")
            .and_then(|r| r.get("is-retracted-by"))
            .and_then(Value::as_array)
        && !rels.is_empty()
    {
        let notice_doi = rels
            .first()
            .and_then(|r| r.get("id"))
            .and_then(Value::as_str)
            .map(|s| norm_doi(Some(s)))
            .unwrap_or_default();
        best = Some((
            6,
            RetractionMatch {
                kind: "Retracted".to_string(),
                source: "Publisher (CrossRef)".to_string(),
                date: String::new(),
                notice_doi,
                detail: String::new(),
            },
        ));
    }

    // 3. `update-to` (legacy publisher-side update pointers)
    if best.is_none()
        && let Some(updates) = work.get("update-to").and_then(Value::as_array)
    {
        for rel in updates {
            let rtype = rel.get("type").and_then(Value::as_str).unwrap_or("");
            let label = rel.get("label").and_then(Value::as_str).unwrap_or("");
            if let Some((_, kind)) = classify_update_kind(rtype, label) {
                let date = format_crossref_date_parts(rel.get("updated"));
                let notice_doi = norm_doi(rel.get("DOI").and_then(Value::as_str));
                best = Some((
                    5,
                    RetractionMatch {
                        kind: kind.to_string(),
                        source: "Publisher (CrossRef)".to_string(),
                        date,
                        notice_doi,
                        detail: String::new(),
                    },
                ));
                break;
            }
        }
    }

    best.map(|(_, m)| m)
}

/// Inspect a single Europe PMC search result JSON entry for PubMed retraction / expression-of-concern flags.
pub fn parse_europepmc_retraction_info(item: &Value) -> Option<RetractionMatch> {
    if let Some(pub_types) = item
        .get("pubTypeList")
        .and_then(|v| v.get("pubType"))
        .and_then(Value::as_array)
    {
        for pt in pub_types.iter().filter_map(Value::as_str) {
            let low = pt.to_ascii_lowercase();
            if low.contains("retracted publication") {
                return Some(RetractionMatch {
                    kind: "Retracted".to_string(),
                    source: "PubMed / Europe PMC".to_string(),
                    date: String::new(),
                    notice_doi: String::new(),
                    detail: String::new(),
                });
            }
            if low.contains("expression of concern") {
                return Some(RetractionMatch {
                    kind: "Expression of Concern".to_string(),
                    source: "PubMed / Europe PMC".to_string(),
                    date: String::new(),
                    notice_doi: String::new(),
                    detail: String::new(),
                });
            }
        }
    }
    if let Some(cc_list) = item
        .get("commentCorrectionList")
        .and_then(|v| v.get("commentCorrection"))
        .and_then(Value::as_array)
    {
        for cc in cc_list {
            let ctype = cc
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_ascii_lowercase();
            if ctype.contains("retraction in") {
                return Some(RetractionMatch {
                    kind: "Retracted".to_string(),
                    source: "PubMed / Europe PMC".to_string(),
                    date: String::new(),
                    notice_doi: String::new(),
                    detail: String::new(),
                });
            }
            if ctype.contains("expression of concern in") {
                return Some(RetractionMatch {
                    kind: "Expression of Concern".to_string(),
                    source: "PubMed / Europe PMC".to_string(),
                    date: String::new(),
                    notice_doi: String::new(),
                    detail: String::new(),
                });
            }
        }
    }
    None
}

fn fetch_notice_title_crossref(
    client: &reqwest::blocking::Client,
    notice_doi: &str,
) -> Option<String> {
    if notice_doi.trim().is_empty() {
        return None;
    }
    let url = format!(
        "https://api.crossref.org/works/{}",
        urlencoding::encode(notice_doi.trim())
    );
    let resp = client
        .get(&url)
        .query(&[("select", "title")])
        .send()
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let json: Value = resp.json().ok()?;
    let title = json
        .get("message")
        .and_then(|m| m.get("title"))
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(Value::as_str)?;
    let cleaned = HTML_TAG_RE.replace_all(title, " ");
    let compact: String = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if compact.is_empty() {
        None
    } else if compact.chars().count() > 140 {
        let mut short: String = compact.chars().take(139).collect();
        short.push('…');
        Some(short)
    } else {
        Some(compact)
    }
}

/// Batched Crossref Retraction Watch lookup (20 DOIs per single HTTP call, ~0 MB local storage).
fn batch_fetch_crossref_retractions(
    client: &reqwest::blocking::Client,
    unique_dois: &[String],
) -> HashMap<String, RetractionMatch> {
    let mut hits: HashMap<String, RetractionMatch> = HashMap::new();
    for chunk in unique_dois.chunks(20) {
        if chunk.is_empty() {
            continue;
        }
        let filter = chunk
            .iter()
            .map(|d| format!("doi:{d}"))
            .collect::<Vec<_>>()
            .join(",");
        let Ok(resp) = client
            .get("https://api.crossref.org/works")
            .query(&[
                ("filter", filter),
                ("select", "DOI,updated-by,update-to,relation".to_string()),
                ("rows", chunk.len().max(25).to_string()),
            ])
            .send()
        else {
            continue;
        };
        if !resp.status().is_success() {
            continue;
        }
        let Ok(json) = resp.json::<Value>() else {
            continue;
        };
        let Some(items) = json
            .get("message")
            .and_then(|m| m.get("items"))
            .and_then(Value::as_array)
        else {
            continue;
        };
        for work in items {
            let d = norm_doi(work.get("DOI").and_then(Value::as_str));
            if d.is_empty() {
                continue;
            }
            if let Some(mut rm) = parse_crossref_retraction_info(work) {
                if !rm.notice_doi.is_empty()
                    && let Some(title) = fetch_notice_title_crossref(client, &rm.notice_doi)
                {
                    rm.detail = title;
                }
                hits.insert(d, rm);
            }
        }
    }
    hits
}

/// Lightweight batched Europe PMC lookup for papers with PMIDs (catches retractions on
/// biomedical papers that lack DOIs or whose publisher didn't register a Crossref notice).
fn batch_fetch_europepmc_retractions(
    client: &reqwest::blocking::Client,
    unique_pmids: &[String],
) -> HashMap<String, RetractionMatch> {
    let mut hits: HashMap<String, RetractionMatch> = HashMap::new();
    for chunk in unique_pmids.chunks(20) {
        if chunk.is_empty() {
            continue;
        }
        let q = chunk
            .iter()
            .map(|id| format!("EXT_ID:{id}"))
            .collect::<Vec<_>>()
            .join(" OR ");
        let Ok(resp) = client
            .get("https://www.ebi.ac.uk/europepmc/webservices/rest/search")
            .query(&[
                ("query", format!("({q}) AND SRC:MED")),
                ("resultType", "core".to_string()),
                ("format", "json".to_string()),
                ("pageSize", chunk.len().max(25).to_string()),
            ])
            .send()
        else {
            continue;
        };
        if !resp.status().is_success() {
            continue;
        }
        let Ok(json) = resp.json::<Value>() else {
            continue;
        };
        let Some(results) = json
            .get("resultList")
            .and_then(|rl| rl.get("result"))
            .and_then(Value::as_array)
        else {
            continue;
        };
        for item in results {
            let pmid = item
                .get("pmid")
                .or_else(|| item.get("id"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            if pmid.is_empty() {
                continue;
            }
            if let Some(rm) = parse_europepmc_retraction_info(item) {
                hits.insert(pmid, rm);
            }
        }
    }
    hits
}

struct PublishedMatch {
    published_doi: String,
    published_journal: String,
    published_year: Option<i32>,
}

fn find_published_version_openalex(
    client: &reqwest::blocking::Client,
    title: &str,
    preprint_doi: &str,
) -> Option<PublishedMatch> {
    let nt = norm_title(title);
    if nt.len() < 18 {
        return None;
    }
    let clean_q: String = OA_FILTER_STRIP_RE
        .replace_all(title, " ")
        .trim()
        .chars()
        .take(180)
        .collect();

    let resp = client
        .get("https://api.openalex.org/works")
        .query(&[
            ("filter", format!("title.search:{clean_q}")),
            ("per-page", "10".to_string()),
            (
                "select",
                "id,doi,display_name,publication_year,type,is_retracted,primary_location"
                    .to_string(),
            ),
        ])
        .send()
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let json: Value = resp.json().ok()?;
    let results = json.get("results")?.as_array()?;

    let mut best: Option<PublishedMatch> = None;
    let mut best_sim = 0.0_f64;

    for w in results {
        let w_doi = norm_doi(w.get("doi").and_then(Value::as_str));
        if w_doi.is_empty() || (!preprint_doi.is_empty() && w_doi == preprint_doi) {
            continue;
        }
        let w_type = w
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let src = w.get("primary_location").and_then(|pl| pl.get("source"));
        let w_journal = src
            .and_then(|s| s.get("display_name"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let src_type = src
            .and_then(|s| s.get("type"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();

        // Require an actual peer-reviewed publication venue (never Zenodo, Figshare, Dryad, OSF, datasets, or preprints)
        if w_journal.is_empty() || !PUBLISHED_SOURCE_TYPES.contains(&src_type.as_str()) {
            continue;
        }
        let effective_wt = if w_type.is_empty() { "other" } else { w_type.as_str() };
        if is_non_journal_published_candidate(Some(&w_doi), &w_journal, effective_wt, &src_type) {
            continue;
        }

        let raw_title = w.get("display_name").and_then(Value::as_str).unwrap_or("");
        let w_title = HTML_TAG_RE.replace_all(raw_title, "").trim().to_string();
        let sim = sequence_similarity(&nt, &norm_title(&w_title));
        if sim >= 0.87 && sim > best_sim {
            best_sim = sim;
            let yr = w
                .get("publication_year")
                .and_then(Value::as_i64)
                .map(|y| y as i32);
            best = Some(PublishedMatch {
                published_doi: w_doi,
                published_journal: w_journal,
                published_year: yr,
            });
        }
    }

    best
}

fn check_alerts_inner(
    papers: &[PaperSummary],
    include_preprint_updates: bool,
) -> HashMap<String, PaperAlertUpdate> {
    let main_papers: Vec<&PaperSummary> = papers.iter().filter(|p| !p.is_supplement).collect();
    if main_papers.is_empty() {
        return HashMap::new();
    }

    let Ok(client) = http_client(12) else {
        return HashMap::new();
    };

    // Collect unique DOIs and PMIDs
    let mut seen_dois = HashSet::new();
    let mut unique_dois = Vec::new();
    let mut seen_pmids = HashSet::new();
    let mut unique_pmids = Vec::new();
    for p in &main_papers {
        let d = norm_doi(p.doi.as_deref());
        if !d.is_empty() && seen_dois.insert(d.clone()) {
            unique_dois.push(d);
        }
        if let Some(ref pmid) = p.pmid {
            let clean = pmid.trim();
            if !clean.is_empty()
                && clean.chars().all(|c| c.is_ascii_digit())
                && seen_pmids.insert(clean.to_string())
            {
                unique_pmids.push(clean.to_string());
            }
        }
    }

    // 1. Batched Crossref Retraction Watch lookup (20 DOIs/request; reads `updated-by` `retraction-watch`)
    let cr_retractions = batch_fetch_crossref_retractions(&client, &unique_dois);

    // 2. Batched OpenAlex DOI lookup (35 DOIs/request; `is_retracted` + preprint type)
    let mut oa_by_doi: HashMap<String, Value> = HashMap::new();
    for chunk in unique_dois.chunks(35) {
        let flt: String = chunk
            .iter()
            .map(|d| format!("https://doi.org/{d}"))
            .collect::<Vec<_>>()
            .join("|");
        if let Ok(resp) = client
            .get("https://api.openalex.org/works")
            .query(&[
                ("filter", format!("doi:{flt}")),
                ("per-page", chunk.len().to_string()),
                (
                    "select",
                    "id,doi,display_name,publication_year,type,is_retracted,primary_location"
                        .to_string(),
                ),
            ])
            .send()
            && resp.status().is_success()
            && let Ok(json) = resp.json::<Value>()
            && let Some(arr) = json.get("results").and_then(Value::as_array)
        {
            for w in arr {
                let d = norm_doi(w.get("doi").and_then(Value::as_str));
                if !d.is_empty() {
                    oa_by_doi.insert(d, w.clone());
                }
            }
        }
    }

    // 3. Lightweight batched Europe PMC PMID check ONLY for papers not already flagged via DOI
    let unchecked_pmids: Vec<String> = main_papers
        .iter()
        .filter_map(|p| {
            let d = norm_doi(p.doi.as_deref());
            let already = !d.is_empty()
                && (cr_retractions.contains_key(&d)
                    || oa_by_doi
                        .get(&d)
                        .and_then(|v| v.get("is_retracted"))
                        .and_then(Value::as_bool)
                        .unwrap_or(false));
            if already {
                return None;
            }
            p.pmid
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()))
                .map(String::from)
        })
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let epmc_retractions = if !unchecked_pmids.is_empty() && !unique_pmids.is_empty() {
        batch_fetch_europepmc_retractions(&client, &unchecked_pmids)
    } else {
        HashMap::new()
    };

    let mut results = HashMap::new();
    for p in main_papers {
        let d = norm_doi(p.doi.as_deref());
        let w = if d.is_empty() {
            None
        } else {
            oa_by_doi.get(&d)
        };

        let mut is_retracted = false;
        let mut retraction_note = String::new();

        // Priority 1: Crossref Retraction Watch / Publisher `updated-by` notice (richest metadata!)
        if !d.is_empty()
            && let Some(rm) = cr_retractions.get(&d)
        {
            is_retracted = true;
            retraction_note = rm.format_note();
        }
        // Priority 2: OpenAlex `is_retracted`
        else if w
            .and_then(|v| v.get("is_retracted"))
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            is_retracted = true;
            retraction_note =
                "Retracted (OpenAlex / Retraction Watch). Verify before citing.".to_string();
        }
        // Priority 3: Europe PMC / PubMed PMID check
        else if let Some(pmid) = p.pmid.as_deref().map(str::trim)
            && let Some(rm) = epmc_retractions.get(pmid)
        {
            is_retracted = true;
            retraction_note = rm.format_note();
        }

        let mut pub_doi = p.published_doi.clone();
        let mut pub_journal = p.published_journal.clone();
        let mut pub_year = p.published_year;

        if include_preprint_updates {
            pub_doi.clear();
            pub_journal.clear();
            pub_year = None;

            let w_type = w
                .and_then(|v| v.get("type"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_ascii_lowercase();
            let is_preprint = w_type == "preprint"
                || is_preprint_doi_or_journal(p.doi.as_deref(), &p.journal, p.arxiv_id.as_deref());
            if is_preprint
                && !p.title.trim().is_empty()
                && let Some(pub_hit) = find_published_version_openalex(&client, &p.title, &d)
            {
                pub_doi = pub_hit.published_doi;
                pub_journal = pub_hit.published_journal;
                pub_year = pub_hit.published_year;
            }
        }

        results.insert(
            p.paper_id.clone(),
            PaperAlertUpdate {
                is_retracted,
                retraction_note,
                published_doi: pub_doi,
                published_journal: pub_journal,
                published_year: pub_year,
            },
        );
    }

    results
}

/// Batch-check papers for:
///   1. Retractions / Expressions of Concern (via Crossref Retraction Watch `updated-by`,
///      OpenAlex `is_retracted`, and Europe PMC PMID fallback)
///   2. Published peer-reviewed versions of preprints (bioRxiv / medRxiv / arXiv / Research Square)
pub fn check_library_alerts(papers: &[PaperSummary]) -> HashMap<String, PaperAlertUpdate> {
    check_alerts_inner(papers, true)
}

/// Ultra-lightweight Retraction Watch check ONLY (skips preprint title search).
/// Ideal for automatic silent background checks right after importing or verifying new papers.
pub fn check_papers_retractions_only(papers: &[PaperSummary]) -> HashMap<String, PaperAlertUpdate> {
    check_alerts_inner(papers, false)
}
