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

/// Batch-check papers for:
///   1. Retractions / Errata (via OpenAlex `is_retracted`, plus CrossRef fallback)
///   2. Published peer-reviewed versions of preprints (bioRxiv / medRxiv / arXiv / Research Square)
pub fn check_library_alerts(papers: &[PaperSummary]) -> HashMap<String, PaperAlertUpdate> {
    let main_papers: Vec<&PaperSummary> = papers.iter().filter(|p| !p.is_supplement).collect();
    if main_papers.is_empty() {
        return HashMap::new();
    }

    let Ok(client) = http_client(12) else {
        return HashMap::new();
    };
    let cr_client = http_client(4).unwrap_or_else(|_| client.clone());

    // 1. Batch fetch DOI records from OpenAlex (up to 35 DOIs per call)
    let mut oa_by_doi: HashMap<String, Value> = HashMap::new();
    let mut seen = HashSet::new();
    let mut unique_dois = Vec::new();
    for p in &main_papers {
        let d = norm_doi(p.doi.as_deref());
        if !d.is_empty() && seen.insert(d.clone()) {
            unique_dois.push(d);
        }
    }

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

    let mut results = HashMap::new();
    for p in main_papers {
        let d = norm_doi(p.doi.as_deref());
        let w = if d.is_empty() {
            None
        } else {
            oa_by_doi.get(&d)
        };
        let mut is_retracted = w
            .and_then(|v| v.get("is_retracted"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mut retraction_note = if is_retracted {
            "Flagged as retracted in OpenAlex. Verify before citing.".to_string()
        } else {
            String::new()
        };

        // CrossRef check for retraction update-to notice if OpenAlex didn't already flag it
        if !is_retracted && !d.is_empty() {
            let url = format!("https://api.crossref.org/works/{}", urlencoding::encode(&d));
            if let Ok(cr) = cr_client.get(&url).send()
                && cr.status().is_success()
                && let Ok(json) = cr.json::<Value>()
                && let Some(msg) = json.get("message")
            {
                if let Some(updates) = msg.get("update-to").and_then(Value::as_array) {
                    for rel in updates {
                        let rtype = rel
                            .get("type")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_ascii_lowercase();
                        if rtype.contains("retract") {
                            is_retracted = true;
                            retraction_note = "Retraction notice recorded in CrossRef.".to_string();
                            break;
                        }
                    }
                }
                if !is_retracted
                    && msg
                        .get("relation")
                        .and_then(|r| r.get("is-retracted-by"))
                        .is_some()
                {
                    is_retracted = true;
                    retraction_note = "Marked as retracted by publisher (CrossRef).".to_string();
                }
            }
        }

        let mut pub_doi = String::new();
        let mut pub_journal = String::new();
        let mut pub_year: Option<i32> = None;

        let w_type = w
            .and_then(|v| v.get("type"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_ascii_lowercase();
        let is_preprint = w_type == "preprint"
            || is_preprint_doi_or_journal(p.doi.as_deref(), &p.journal, p.arxiv_id.as_deref());
        if is_preprint && !p.title.trim().is_empty()
            && let Some(pub_hit) = find_published_version_openalex(&client, &p.title, &d)
        {
            pub_doi = pub_hit.published_doi;
            pub_journal = pub_hit.published_journal;
            pub_year = pub_hit.published_year;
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
