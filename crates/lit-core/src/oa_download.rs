use crate::db::{Database, compute_paper_id};
use crate::metadata::{extract_pmcid_from_text, verify_paper_metadata};
use crate::models::{DownloadPaperResult, MetadataUpdate, PaperSummary};
use crate::rename::rename_paper_pdf_clean;
use anyhow::{Result, bail};
use once_cell::sync::Lazy;
use regex::Regex;
use reqwest::blocking::Client;
use serde_json::Value;
use std::collections::HashSet;
use std::fs;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;
use zip::ZipArchive;

const OA_USER_AGENT: &str =
    "IterLit/0.1 (Academic Reference Manager; mailto:iterlit@example.org)";
const MAX_MAIN_BYTES: usize = 80 * 1024 * 1024;
const MAX_SUPP_BYTES: usize = 50 * 1024 * 1024;
const MAX_SUPP_FILES: usize = 5;

const PREPRINT_DOI_PREFIXES: &[&str] = &[
    "10.1101/",  // bioRxiv / medRxiv
    "10.64898/", // bioRxiv 2026+
    "10.21203/", // Research Square
    "10.2139/",  // SSRN
    "10.48550/", // arXiv
    "10.20944/", // Preprints.org
    "10.31219/", // OSF Preprints
    "10.26434/", // ChemRxiv
];

const PREPRINT_HOST_LABELS: &[(&str, &str)] = &[
    ("biorxiv.org", "bioRxiv"),
    ("medrxiv.org", "medRxiv"),
    ("arxiv.org", "arXiv"),
    ("researchsquare.com", "Research Square"),
    ("ssrn.com", "SSRN"),
    ("preprints.org", "Preprints.org"),
    ("osf.io", "OSF Preprints"),
    ("chemrxiv.org", "ChemRxiv"),
    ("authorea.com", "Authorea"),
    ("europepmc.org/article/ppr", "Europe PMC Preprint"),
    ("europepmc.org/articles/ppr", "Europe PMC Preprint"),
];

static PREPRINT_JOURNAL_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)\b(?:biorxiv|medrxiv|arxiv|research\s*square|ssrn|preprints?\.org|chemrxiv|osf\s+preprints)\b",
    )
    .unwrap()
});
static ARXIV_PREFIX_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)^arXiv:").unwrap());
static ANCHOR_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r#"(?is)<a\b[^>]*\bhref=["']([^"']+)["'][^>]*>(.*?)</a>"#).unwrap());
static HTML_TAG_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"<[^>]+>").unwrap());
static MULTI_WS_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\s+").unwrap());
static COMBINED_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)(combined|merged|article\s*(?:and|\+|&)\s*(?:supp|supporting)|full\s*text\s*(?:and|\+|&)\s*supp)",
    )
    .unwrap()
});
static NON_PDF_EXT_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)\.(?:xlsx?|csv|tsv|zip|docx?|mp4|mov|avi|tif|tiff|png|jpg)(?:\?|$)").unwrap()
});
static SUPP_PDF_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)(moesm\d*.*pdf|supplement(?:al|ary)?|supporting\s+info|additional\s+file|extended\s+data.*pdf|s\d+\s*(?:fig|file|text|appendix))",
    )
    .unwrap()
});
static WORD_3_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"[A-Za-z0-9]{3,}").unwrap());
static NON_ALNUM_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"[^a-zA-Z0-9]+").unwrap());
static NON_SLUG_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"[^a-z0-9_-]+").unwrap());
static PDF_TYPE_PAGE_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"/Type\s*/Page\b").unwrap());
static PDF_COUNT_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"/Count\s+(\d+)").unwrap());

fn oa_client(timeout_secs: u64) -> Result<Client> {
    Ok(Client::builder()
        .user_agent(OA_USER_AGENT)
        .timeout(Duration::from_secs(timeout_secs))
        .build()?)
}

fn preprint_host_label(url: Option<&str>) -> Option<&'static str> {
    let u = url?;
    let low = u.to_ascii_lowercase();
    for (pat, label) in PREPRINT_HOST_LABELS {
        if low.contains(pat) {
            return Some(label);
        }
    }
    None
}

fn is_preprint_paper(doi: Option<&str>, journal: &str, arxiv_id: Option<&str>) -> bool {
    if let Some(d) = doi.map(|s| s.trim().to_ascii_lowercase())
        && !d.is_empty()
    {
        if PREPRINT_DOI_PREFIXES.iter().any(|p| d.starts_with(p)) {
            return true;
        }
        return PREPRINT_JOURNAL_RE.is_match(journal);
    }
    if arxiv_id.is_some_and(|a| !a.trim().is_empty()) {
        return true;
    }
    PREPRINT_JOURNAL_RE.is_match(journal)
}

/// Lightweight validation of downloaded PDF bytes: checks length, `%PDF-` magic header,
/// and estimates page count from PDF structure without requiring PDFium.
pub fn validate_pdf_bytes(data: &[u8]) -> Option<usize> {
    if data.len() < 6_000 {
        return None;
    }
    let head = &data[..data.len().min(1024)];
    if !head.windows(5).any(|w| w == b"%PDF-") {
        return None;
    }
    // Quick heuristic page count from raw PDF tokens
    let lossy = String::from_utf8_lossy(data);
    let page_objs = PDF_TYPE_PAGE_RE.find_iter(&lossy).count();
    if page_objs > 0 {
        return Some(page_objs);
    }
    let max_count = PDF_COUNT_RE
        .captures_iter(&lossy)
        .filter_map(|c| c.get(1)?.as_str().parse::<usize>().ok())
        .max();
    Some(max_count.unwrap_or(1).max(1))
}

fn pdf_preprint_watermark(data: &[u8]) -> Option<&'static str> {
    let head = String::from_utf8_lossy(&data[..data.len().min(65536)]).to_ascii_lowercase();
    if head.contains("biorxiv preprint")
        || (head.contains("doi.org/10.1101/") && head.contains("not certified by peer review"))
    {
        return Some("bioRxiv");
    }
    if head.contains("medrxiv preprint") {
        return Some("medRxiv");
    }
    if head.contains("research square") && head.contains("preprint") {
        return Some("Research Square");
    }
    if head.contains("not certified by peer review") && head.contains("preprint") {
        return Some("preprint server");
    }
    None
}

fn slugify_filename(paper: &PaperSummary, suffix: &str) -> String {
    let first = paper
        .authors_list
        .first()
        .map(String::as_str)
        .unwrap_or_else(|| paper.authors.split(',').next().unwrap_or(""));
    let last_tok = first.trim().split_whitespace().last().unwrap_or("paper");
    let surname_raw = NON_ALNUM_RE.replace_all(last_tok, "").to_ascii_lowercase();
    let surname: String = if surname_raw.is_empty() {
        "paper".to_string()
    } else {
        surname_raw.chars().take(24).collect()
    };
    let yr = paper
        .year
        .map(|y| y.to_string())
        .unwrap_or_else(|| "nd".to_string());
    let stop = [
        "the", "and", "for", "with", "from", "that", "this", "into", "using",
    ];
    let mut parts = vec![surname, yr];
    let mut word_cnt = 0usize;
    for m in WORD_3_RE.find_iter(&paper.title) {
        let w = m.as_str().to_ascii_lowercase();
        if !stop.contains(&w.as_str()) {
            parts.push(w);
            word_cnt += 1;
            if word_cnt >= 4 {
                break;
            }
        }
    }
    let joined: String = parts.join("_").chars().take(72).collect();
    let slug = NON_SLUG_RE
        .replace_all(&joined, "_")
        .trim_matches('_')
        .to_string();
    let slug = if slug.is_empty() {
        "paper".to_string()
    } else {
        slug
    };
    format!("{slug}{suffix}.pdf")
}

fn unique_pdf_path(pdfs_dir: &Path, filename: &str) -> PathBuf {
    let cand = pdfs_dir.join(filename);
    if !cand.exists() {
        return cand;
    }
    let stem = cand
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("paper")
        .to_string();
    for i in 2..100 {
        let c = pdfs_dir.join(format!("{stem}_{i}.pdf"));
        if !c.exists() {
            return c;
        }
    }
    pdfs_dir.join(format!("{stem}_dl.pdf"))
}

fn resolve_relative_url(base: &str, href: &str) -> Option<String> {
    if href.starts_with("http://") || href.starts_with("https://") {
        return Some(href.to_string());
    }
    if href.starts_with("//") {
        let scheme = if base.starts_with("http://") {
            "http:"
        } else {
            "https:"
        };
        return Some(format!("{scheme}{href}"));
    }
    let scheme_end = base.find("://")? + 3;
    let after_scheme = &base[scheme_end..];
    let origin_end = after_scheme
        .find('/')
        .map(|i| scheme_end + i)
        .unwrap_or(base.len());
    let origin = &base[..origin_end];
    if href.starts_with('/') {
        return Some(format!("{origin}{href}"));
    }
    let dir_end = base[..base.find('?').unwrap_or(base.len())]
        .rfind('/')
        .map(|i| i + 1)
        .unwrap_or(origin_end);
    if dir_end <= scheme_end {
        Some(format!("{origin}/{href}"))
    } else {
        Some(format!("{}{href}", &base[..dir_end]))
    }
}

fn fetch_pdf_bytes(
    client: &Client,
    url: &str,
    max_bytes: usize,
) -> (Option<Vec<u8>>, Option<usize>, &'static str) {
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return (None, None, "invalid_url");
    }
    let Ok(mut resp) = client
        .get(url)
        .header("Accept", "application/pdf,*/*;q=0.8")
        .send()
    else {
        return (None, None, "network_error");
    };
    let code = resp.status().as_u16();
    if code == 401 || code == 403 {
        return (None, None, "paywalled");
    }
    if code != 200 {
        return (None, None, "http_error");
    }
    if let Some(cl) = resp.content_length()
        && cl as usize > max_bytes
    {
        return (None, None, "too_large");
    }

    let mut data = Vec::new();
    let mut chunk = [0u8; 65536];
    loop {
        match resp.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if data.len() + n > max_bytes {
                    return (None, None, "too_large");
                }
                data.extend_from_slice(&chunk[..n]);
            }
            Err(_) => return (None, None, "network_error"),
        }
    }

    match validate_pdf_bytes(&data) {
        Some(pages) => (Some(data), Some(pages), "ok"),
        None => (None, None, "not_pdf"),
    }
}

struct OaDiscovery {
    pdf_candidates: Vec<(i32, String, String)>,
    landing_pages: Vec<String>,
    pmcid: Option<String>,
    is_oa: bool,
    saw_published_oa_landing: bool,
    skipped_preprints: Vec<String>,
}

struct DiscoveryState {
    allow_preprint: bool,
    pdf_candidates: Vec<(i32, String, String)>,
    landing_pages: Vec<String>,
    seen_pdf: HashSet<String>,
    seen_lp: HashSet<String>,
    skipped_preprints: Vec<String>,
}

impl DiscoveryState {
    fn new(allow_preprint: bool) -> Self {
        Self {
            allow_preprint,
            pdf_candidates: Vec::new(),
            landing_pages: Vec::new(),
            seen_pdf: HashSet::new(),
            seen_lp: HashSet::new(),
            skipped_preprints: Vec::new(),
        }
    }

    fn note_skipped(&mut self, label: &str) {
        if !self.skipped_preprints.iter().any(|s| s == label) {
            self.skipped_preprints.push(label.to_string());
        }
    }

    fn blocked_preprint(&self, url: Option<&str>, version: &str) -> Option<&'static str> {
        if self.allow_preprint {
            return None;
        }
        if let Some(lbl) = preprint_host_label(url) {
            return Some(lbl);
        }
        if version.eq_ignore_ascii_case("submittedversion") {
            return Some("preprint repository");
        }
        None
    }

    fn add_pdf(&mut self, prio: i32, u: Option<&str>, src: &str, version: &str) {
        let Some(u) = u else {
            return;
        };
        if !u.starts_with("http://") && !u.starts_with("https://") {
            return;
        }
        if let Some(lbl) = self.blocked_preprint(Some(u), version) {
            self.note_skipped(lbl);
            return;
        }
        if self.seen_pdf.insert(u.to_string()) {
            self.pdf_candidates.push((prio, u.to_string(), src.to_string()));
        }
    }

    fn add_lp(&mut self, u: Option<&str>, version: &str) {
        let Some(u) = u else {
            return;
        };
        if !u.starts_with("http://") && !u.starts_with("https://") {
            return;
        }
        if let Some(lbl) = self.blocked_preprint(Some(u), version) {
            self.note_skipped(lbl);
            return;
        }
        if self.seen_lp.insert(u.to_string()) {
            self.landing_pages.push(u.to_string());
        }
    }
}

fn discover_oa_sources(
    client: &Client,
    doi: Option<&str>,
    pmcid: Option<&str>,
    arxiv_id: Option<&str>,
    existing_url: &str,
    allow_preprint: bool,
) -> OaDiscovery {
    let mut state = DiscoveryState::new(allow_preprint);
    let mut found_pmcid = pmcid
        .map(|s| s.trim().to_ascii_uppercase())
        .filter(|s| !s.is_empty());
    let mut is_oa_published = false;
    let mut saw_published_oa_landing = false;

    if let Some(ax) = arxiv_id.filter(|s| !s.trim().is_empty())
        && allow_preprint
    {
        let clean_ax = ARXIV_PREFIX_RE.replace(ax.trim(), "");
        let url = format!("https://arxiv.org/pdf/{clean_ax}.pdf");
        state.add_pdf(15, Some(&url), "arxiv", "");
        is_oa_published = true;
    }

    if let Some(raw_doi) = doi.map(str::trim).filter(|s| !s.is_empty()) {
        if (raw_doi.starts_with("10.1101/") || raw_doi.starts_with("10.64898/")) && allow_preprint {
            let pdf_u = format!("https://www.biorxiv.org/content/{raw_doi}.full.pdf");
            let lp_u = format!("https://www.biorxiv.org/content/{raw_doi}");
            state.add_pdf(16, Some(&pdf_u), "biorxiv", "");
            state.add_lp(Some(&lp_u), "");
            is_oa_published = true;
        }

        // 1. Unpaywall
        let uw_url = format!(
            "https://api.unpaywall.org/v2/{}",
            urlencoding::encode(raw_doi)
        );
        if let Ok(r) = client
            .get(&uw_url)
            .query(&[("email", "iterlit@example.org")])
            .send()
            && r.status().is_success()
            && let Ok(uw) = r.json::<Value>()
        {
            let mut locs: Vec<&Value> = Vec::new();
            if let Some(best) = uw.get("best_oa_location")
                && best.is_object()
            {
                locs.push(best);
            }
            if let Some(arr) = uw.get("oa_locations").and_then(Value::as_array) {
                for loc in arr {
                    if loc.is_object() {
                        locs.push(loc);
                    }
                }
            }
            for loc in locs {
                let ver = loc.get("version").and_then(Value::as_str).unwrap_or("");
                let ht = loc.get("host_type").and_then(Value::as_str).unwrap_or("");
                let pdf_u = loc.get("url_for_pdf").and_then(Value::as_str);
                let lp_u = loc.get("url_for_landing_page").and_then(Value::as_str);
                if let Some(lbl) = state.blocked_preprint(pdf_u.or(lp_u), ver) {
                    state.note_skipped(lbl);
                    continue;
                }
                is_oa_published = true;
                if ht == "publisher" && lp_u.is_some() {
                    saw_published_oa_landing = true;
                }
                let prio = if ver.eq_ignore_ascii_case("publishedversion") {
                    if ht == "publisher" { 10 } else { 16 }
                } else if ht == "publisher" {
                    18
                } else {
                    24
                };
                state.add_pdf(prio, pdf_u, "unpaywall", ver);
                state.add_lp(lp_u, ver);
            }
        }

        // 2. OpenAlex
        let oa_url = format!(
            "https://api.openalex.org/works/https://doi.org/{}",
            urlencoding::encode(raw_doi)
        );
        if let Ok(r) = client.get(&oa_url).send()
            && r.status().is_success()
            && let Ok(oa) = r.json::<Value>()
        {
            if found_pmcid.is_none()
                && let Some(pmc_raw) = oa
                    .get("ids")
                    .and_then(|i| i.get("pmcid"))
                    .and_then(Value::as_str)
            {
                found_pmcid = extract_pmcid_from_text(pmc_raw);
            }
            let mut locs: Vec<&Value> = Vec::new();
            if let Some(best) = oa.get("best_oa_location")
                && best.is_object()
            {
                locs.push(best);
            }
            if let Some(arr) = oa.get("locations").and_then(Value::as_array) {
                for loc in arr {
                    if loc.is_object() && loc.get("is_oa").and_then(Value::as_bool) == Some(true) {
                        locs.push(loc);
                    }
                }
            }
            for loc in locs {
                let ver = loc.get("version").and_then(Value::as_str).unwrap_or("");
                let pdf_u = loc.get("pdf_url").and_then(Value::as_str);
                let lp_u = loc.get("landing_page_url").and_then(Value::as_str);
                if let Some(lbl) = state.blocked_preprint(pdf_u.or(lp_u), ver) {
                    state.note_skipped(lbl);
                    continue;
                }
                is_oa_published = true;
                if ver.eq_ignore_ascii_case("publishedversion") && lp_u.is_some() {
                    saw_published_oa_landing = true;
                }
                let prio = if ver.eq_ignore_ascii_case("publishedversion") {
                    12
                } else {
                    22
                };
                state.add_pdf(prio, pdf_u, "openalex", ver);
                state.add_lp(lp_u, ver);
            }
        }

        // 3. Europe PMC
        if let Ok(r) = client
            .get("https://www.ebi.ac.uk/europepmc/webservices/rest/search")
            .query(&[
                ("query", format!(r#"DOI:"{raw_doi}""#)),
                ("format", "json".to_string()),
                ("resultType", "core".to_string()),
            ])
            .send()
            && r.status().is_success()
            && let Ok(json) = r.json::<Value>()
            && let Some(rec) = json
                .get("resultList")
                .and_then(|rl| rl.get("result"))
                .and_then(Value::as_array)
                .and_then(|a| a.first())
        {
            let src_code = rec
                .get("source")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_ascii_uppercase();
            if src_code == "PPR" && !allow_preprint {
                state.note_skipped("Europe PMC Preprint");
            } else {
                if let Some(pmc) = rec.get("pmcid").and_then(Value::as_str) {
                    found_pmcid = Some(pmc.to_ascii_uppercase());
                }
                if rec
                    .get("isOpenAccess")
                    .and_then(Value::as_str)
                    .is_some_and(|v| v.eq_ignore_ascii_case("Y"))
                {
                    is_oa_published = true;
                }
                if let Some(fts) = rec
                    .get("fullTextUrlList")
                    .and_then(|l| l.get("fullTextUrl"))
                    .and_then(Value::as_array)
                {
                    for ft in fts {
                        let avail = ft
                            .get("availabilityCode")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_ascii_uppercase();
                        let style = ft
                            .get("documentStyle")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_ascii_lowercase();
                        let site = ft
                            .get("site")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_ascii_uppercase();
                        let u = ft.get("url").and_then(Value::as_str);
                        if site == "PPR" && !allow_preprint {
                            state.note_skipped("preprint");
                            continue;
                        }
                        if matches!(avail.as_str(), "OA" | "F") && style == "pdf" {
                            state.add_pdf(17, u, "europepmc", "");
                            is_oa_published = true;
                        } else if matches!(avail.as_str(), "OA" | "F") && style == "html" {
                            state.add_lp(u, "");
                        }
                    }
                }
            }
        }
    }

    if let Some(ref pmc) = found_pmcid {
        let u1 = format!("https://europepmc.org/backend/ptpmcrender.fcgi?accid={pmc}&blobtype=pdf");
        let u2 = format!("https://pmc.ncbi.nlm.nih.gov/articles/{pmc}/pdf/");
        let lp = format!("https://europepmc.org/article/PMC/{pmc}");
        state.add_pdf(18, Some(&u1), "europepmc", "");
        state.add_pdf(19, Some(&u2), "pmc", "");
        state.add_lp(Some(&lp), "");
    }

    if !existing_url.is_empty() {
        state.add_lp(Some(existing_url), "");
    }

    state.pdf_candidates.sort_by_key(|c| c.0);
    state.landing_pages.truncate(4);

    OaDiscovery {
        pdf_candidates: state.pdf_candidates,
        landing_pages: state.landing_pages,
        pmcid: found_pmcid,
        is_oa: is_oa_published,
        saw_published_oa_landing,
        skipped_preprints: state.skipped_preprints,
    }
}

fn scan_landing_page_links(client: &Client, url: &str) -> (Vec<String>, Vec<String>) {
    let mut combined = Vec::new();
    let mut supps = Vec::new();

    let Ok(resp) = client.get(url).send() else {
        return (combined, supps);
    };
    if !resp.status().is_success() {
        return (combined, supps);
    }
    let ct = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !ct.contains("html") {
        return (combined, supps);
    }
    let base = resp.url().to_string();
    let Ok(full_html) = resp.text() else {
        return (combined, supps);
    };
    let html: String = full_html.chars().take(450_000).collect();

    for cap in ANCHOR_RE.captures_iter(&html) {
        let href_raw = cap[1].trim();
        let inner = &cap[2];
        if href_raw.is_empty()
            || href_raw.starts_with('#')
            || href_raw.starts_with("javascript:")
            || href_raw.starts_with("mailto:")
        {
            continue;
        }
        let Some(abs_url) = resolve_relative_url(&base, href_raw) else {
            continue;
        };
        let stripped = HTML_TAG_RE.replace_all(inner, " ");
        let text = MULTI_WS_RE
            .replace_all(&stripped, " ")
            .trim()
            .to_ascii_lowercase();
        let url_low = abs_url.to_ascii_lowercase();

        let is_pdf_like = url_low.ends_with(".pdf")
            || url_low.contains(".pdf?")
            || url_low.contains("blobtype=pdf")
            || url_low.contains("type=printable")
            || url_low.contains("moesm")
            || (text.contains("pdf")
                && (text.contains("supplement")
                    || text.contains("supporting")
                    || text.contains("combined")
                    || text.contains("merged")));
        if !is_pdf_like {
            continue;
        }

        let hay = format!("{text} {url_low}");
        if COMBINED_RE.is_match(&hay) {
            if !combined.contains(&abs_url) {
                combined.push(abs_url);
            }
            continue;
        }
        if NON_PDF_EXT_RE.is_match(&url_low) {
            continue;
        }
        if SUPP_PDF_RE.is_match(&hay) && !supps.contains(&abs_url) {
            supps.push(abs_url);
        }
    }

    combined.truncate(3);
    supps.truncate(8);
    (combined, supps)
}

fn download_europepmc_supplements(
    client: &Client,
    pmcid: &str,
    pdfs_dir: &Path,
    base_stem: &str,
) -> Vec<(PathBuf, usize)> {
    let mut saved = Vec::new();
    let url = format!("https://www.ebi.ac.uk/europepmc/webservices/rest/{pmcid}/supplementaryFiles");
    let Ok(mut resp) = client.get(&url).send() else {
        return saved;
    };
    if !resp.status().is_success() {
        return saved;
    }

    let mut raw = Vec::new();
    let mut chunk = [0u8; 65536];
    loop {
        match resp.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if raw.len() + n > MAX_SUPP_BYTES {
                    return saved;
                }
                raw.extend_from_slice(&chunk[..n]);
            }
            Err(_) => return saved,
        }
    }
    if raw.len() < 100 || &raw[..2] != b"PK" {
        return saved;
    }

    let Ok(mut archive) = ZipArchive::new(Cursor::new(raw)) else {
        return saved;
    };

    let mut candidates: Vec<(usize, String, u64)> = Vec::new();
    for i in 0..archive.len() {
        let Ok(entry) = archive.by_index(i) else {
            continue;
        };
        if entry.is_dir() {
            continue;
        }
        let name = entry.name().to_string();
        let sz = entry.size();
        if name.to_ascii_lowercase().ends_with(".pdf")
            && sz >= 6_000
            && sz <= MAX_SUPP_BYTES as u64
        {
            candidates.push((i, name, sz));
        }
    }

    candidates.sort_by(|a, b| {
        let a_good = a.1.to_ascii_lowercase().contains("supp")
            || a.1.to_ascii_lowercase().contains("moesm");
        let b_good = b.1.to_ascii_lowercase().contains("supp")
            || b.1.to_ascii_lowercase().contains("moesm");
        b_good.cmp(&a_good).then_with(|| b.2.cmp(&a.2))
    });

    for (idx0, (zi, _, _)) in candidates.into_iter().take(MAX_SUPP_FILES).enumerate() {
        let Ok(mut entry) = archive.by_index(zi) else {
            continue;
        };
        let mut data = Vec::new();
        if entry.read_to_end(&mut data).is_err() {
            continue;
        }
        let Some(pages) = validate_pdf_bytes(&data) else {
            continue;
        };
        let out_path = unique_pdf_path(pdfs_dir, &format!("{base_stem}_supp{}.pdf", idx0 + 1));
        if fs::write(&out_path, &data).is_ok() {
            saved.push((out_path, pages));
        }
    }

    saved
}

/// Download an Open-Access PDF (and optional supplements) for `paper_id`, validate `%PDF-`,
/// attach in SQLite, and auto-rename if `auto_rename_pdfs` is enabled.
pub fn download_open_access_paper(
    db: &Database,
    pdfs_dir: &Path,
    paper_id: &str,
) -> Result<DownloadPaperResult> {
    let Some(mut summary) = db.get_paper(paper_id)? else {
        bail!("Paper not found: {paper_id}");
    };
    if summary.has_pdf {
        return Ok(DownloadPaperResult {
            status: "already_has_pdf".to_string(),
            message: "This paper already has a PDF attached.".to_string(),
            paper: summary,
            supplements_downloaded: 0,
            source: String::new(),
            combined_pdf: false,
        });
    }

    // If DOI is missing, quickly try verifying metadata first so OA discovery has a DOI
    if summary.doi.as_deref().is_none_or(|d| d.trim().is_empty())
        && !summary.title.trim().is_empty()
        && let Ok(vr) = verify_paper_metadata(db, paper_id, None, None, true)
    {
        summary = vr.paper;
    }

    if summary.doi.is_none()
        && summary.pmcid.is_none()
        && summary.arxiv_id.is_none()
        && summary.url.is_empty()
    {
        let msg = "No DOI, PMCID, or online URL found for this reference. Verify metadata first or attach a PDF manually.".to_string();
        let updated = db
            .set_download_status(paper_id, "unavailable", &msg)?
            .unwrap_or(summary);
        return Ok(DownloadPaperResult {
            status: "not_found".to_string(),
            message: msg,
            paper: updated,
            supplements_downloaded: 0,
            source: String::new(),
            combined_pdf: false,
        });
    }

    let api_client = oa_client(12)?;
    let dl_client = oa_client(25)?;

    let allow_preprint = is_preprint_paper(
        summary.doi.as_deref(),
        &summary.journal,
        summary.arxiv_id.as_deref(),
    );
    let mut disc = discover_oa_sources(
        &api_client,
        summary.doi.as_deref(),
        summary.pmcid.as_deref(),
        summary.arxiv_id.as_deref(),
        &summary.url,
        allow_preprint,
    );

    let mut combined_urls = Vec::new();
    let mut supp_urls = Vec::new();
    for lp in &disc.landing_pages {
        let (c_urls, s_urls) = scan_landing_page_links(&api_client, lp);
        for u in c_urls {
            if !allow_preprint && preprint_host_label(Some(&u)).is_some() {
                continue;
            }
            if !combined_urls.contains(&u) {
                combined_urls.push(u);
            }
        }
        for u in s_urls {
            if !allow_preprint && preprint_host_label(Some(&u)).is_some() {
                continue;
            }
            if !supp_urls.contains(&u) {
                supp_urls.push(u);
            }
        }
    }

    let mut ordered_main: Vec<(bool, String, String)> = Vec::new();
    for cu in combined_urls {
        ordered_main.push((true, cu, "publisher_combined".to_string()));
    }
    for (_, u, src) in disc.pdf_candidates {
        ordered_main.push((false, u, src));
    }

    let mut main_bytes: Option<Vec<u8>> = None;
    let mut main_pages = 0usize;
    let mut used_source = String::new();
    let mut combined_pdf = false;
    let mut saw_paywall = false;
    let mut saw_not_pdf = false;

    for (is_comb, url, src) in ordered_main {
        let (data_opt, pages_opt, note) = fetch_pdf_bytes(&dl_client, &url, MAX_MAIN_BYTES);
        if let (Some(data), Some(pages)) = (data_opt, pages_opt) {
            if !allow_preprint
                && let Some(wm) = pdf_preprint_watermark(&data)
            {
                if !disc.skipped_preprints.iter().any(|s| s == wm) {
                    disc.skipped_preprints.push(wm.to_string());
                }
                continue;
            }
            main_bytes = Some(data);
            main_pages = pages;
            used_source = src;
            combined_pdf = is_comb;
            break;
        }
        if note == "paywalled" {
            saw_paywall = true;
        } else if note == "not_pdf" {
            saw_not_pdf = true;
        }
    }

    let Some(main_bytes) = main_bytes else {
        let pre_str = disc
            .skipped_preprints
            .iter()
            .take(2)
            .cloned()
            .collect::<Vec<_>>()
            .join("/");
        let (st, msg) = if !disc.skipped_preprints.is_empty()
            && (saw_paywall || saw_not_pdf || disc.saw_published_oa_landing)
        {
            (
                "paywalled",
                format!(
                    "Published PDF blocked by publisher (requires browser verification or institutional login; skipped {pre_str} preprint). Click 'Open online' to download in your browser, then attach the PDF."
                ),
            )
        } else if !disc.skipped_preprints.is_empty() {
            (
                "paywalled",
                format!(
                    "Published journal PDF is not open access (only a {pre_str} preprint was found and skipped). Click 'Open online' with your institutional login, then attach the PDF."
                ),
            )
        } else if saw_paywall || saw_not_pdf || disc.saw_published_oa_landing {
            (
                "paywalled",
                "Publisher blocked automated download (paywalled or requires browser verification / institutional login). Click 'Open online' to download in your browser, then attach the PDF.".to_string(),
            )
        } else if !disc.is_oa {
            (
                "paywalled",
                "Not open access — requires institutional subscription or browser login. Click 'Open online' to download in your browser, then attach the PDF.".to_string(),
            )
        } else {
            (
                "not_found",
                "No directly downloadable published PDF found via Unpaywall, OpenAlex, or Europe PMC. Click 'Open online' to download in your browser, then attach the PDF.".to_string(),
            )
        };

        if let Some(ref pmc) = disc.pmcid
            && summary.pmcid.is_none()
        {
            let upd = MetadataUpdate {
                pmcid: Some(pmc.clone()),
                ..Default::default()
            };
            summary = db.update_paper_metadata(paper_id, &upd)?.unwrap_or(summary);
        }
        let updated = db
            .set_download_status(paper_id, "unavailable", &msg)?
            .unwrap_or(summary);
        return Ok(DownloadPaperResult {
            status: st.to_string(),
            message: msg,
            paper: updated,
            supplements_downloaded: 0,
            source: String::new(),
            combined_pdf: false,
        });
    };

    fs::create_dir_all(pdfs_dir)?;
    let main_fname = slugify_filename(&summary, "");
    let main_path = unique_pdf_path(pdfs_dir, &main_fname);
    fs::write(&main_path, &main_bytes)?;
    let base_stem = main_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("paper")
        .to_string();

    if let Some(ref pmc) = disc.pmcid
        && summary.pmcid.is_none()
    {
        let upd = MetadataUpdate {
            pmcid: Some(pmc.clone()),
            ..Default::default()
        };
        let _ = db.update_paper_metadata(paper_id, &upd);
    }
    db.attach_pdf_to_paper(paper_id, &main_path, main_pages)?;

    // Download supplementary PDFs unless we already got a combined PDF
    let mut supp_files: Vec<(PathBuf, usize)> = Vec::new();
    if !combined_pdf {
        if let Some(ref pmc) = disc.pmcid {
            supp_files = download_europepmc_supplements(&dl_client, pmc, pdfs_dir, &base_stem);
            if !supp_files.is_empty() && !used_source.contains("europepmc") {
                used_source = if used_source.is_empty() {
                    "europepmc".to_string()
                } else {
                    format!("{used_source}+europepmc")
                };
            }
        }
        if supp_files.is_empty() && !supp_urls.is_empty() {
            let mut idx = 1usize;
            for su in supp_urls {
                if supp_files.len() >= MAX_SUPP_FILES {
                    break;
                }
                let (sb_opt, sp_opt, _) = fetch_pdf_bytes(&dl_client, &su, MAX_SUPP_BYTES);
                if let (Some(sb), Some(sp)) = (sb_opt, sp_opt) {
                    let head_len = sb.len().min(main_bytes.len()).min(2048);
                    if sb.len() == main_bytes.len() && sb[..head_len] == main_bytes[..head_len] {
                        continue;
                    }
                    let out_p = unique_pdf_path(pdfs_dir, &format!("{base_stem}_supp{idx}.pdf"));
                    if fs::write(&out_p, &sb).is_ok() {
                        supp_files.push((out_p, sp));
                        idx += 1;
                    }
                }
            }
        }
    }

    let mut supp_count = 0usize;
    for (sp_path, sp_pages) in &supp_files {
        if let Ok(sp_id) = compute_paper_id(sp_path) {
            let s_meta = MetadataUpdate {
                title: Some(format!("Supplementary — {}", summary.title)),
                ..Default::default()
            };
            let s_fname = sp_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("supp.pdf");
            db.upsert_paper_record(
                &sp_id,
                s_fname,
                sp_path,
                *sp_pages,
                true,
                Some(paper_id),
                Some(&s_meta),
            )?;
            db.link_supplement(&sp_id, paper_id)?;
            supp_count += 1;
        }
    }

    if db.get_settings().map(|s| s.auto_rename_pdfs).unwrap_or(true) {
        let _ = rename_paper_pdf_clean(db, pdfs_dir, paper_id);
    }

    let message = if combined_pdf {
        format!("Downloaded combined main + supplementary PDF ({main_pages} pages).")
    } else if supp_count > 0 {
        format!(
            "Downloaded main PDF ({main_pages}p) + {supp_count} supplementary PDF{} ({used_source}).",
            if supp_count > 1 { "s" } else { "" }
        )
    } else {
        format!("Downloaded open-access main PDF ({main_pages} pages via {used_source}).")
    };

    let updated = db.get_paper(paper_id)?.unwrap_or(summary);
    Ok(DownloadPaperResult {
        status: "downloaded".to_string(),
        message,
        paper: updated,
        supplements_downloaded: supp_count,
        source: used_source,
        combined_pdf,
    })
}
