use anyhow::{Context, Result};
use chrono::{Datelike, Utc};
use lit_core::models::{
    CitationGraphEdge, CitationGraphNode, CitationGraphResponse, CitationGraphStats, PaperSummary,
};
use once_cell::sync::Lazy;
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::f32::consts::PI;
use std::path::Path;
use std::time::Duration;

const OA_USER_AGENT: &str =
    "IterLit/0.1 (Academic Reference Manager; mailto:iterlit-research@example.org)";
const OA_SELECT_FIELDS: &str = "id,doi,display_name,publication_year,cited_by_count,is_retracted,authorships,primary_location,referenced_works,abstract_inverted_index";

#[derive(Debug, Clone)]
pub struct GraphQuery {
    pub mode: String, // "library" | "discovery" | "ego"
    pub collection_id: Option<String>,
    pub seed_paper_id: Option<String>,
    pub seed_openalex_id: Option<String>,
    pub min_shared: usize,
    pub max_discovered: usize,
    pub ego_max_prior: usize,
    pub ego_max_citing: usize,
    pub citing_sort: String,         // "cited" | "recent"
    pub discovery_direction: String, // "both" | "cited" | "citing"
    pub offline_only: bool,
}

impl Default for GraphQuery {
    fn default() -> Self {
        Self {
            mode: "discovery".to_string(),
            collection_id: None,
            seed_paper_id: None,
            seed_openalex_id: None,
            min_shared: 2,
            max_discovered: 30,
            ego_max_prior: 0,
            ego_max_citing: 40,
            citing_sort: "cited".to_string(),
            discovery_direction: "both".to_string(),
            offline_only: false,
        }
    }
}

fn normalize_discovery_direction(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "cited" => "cited",
        "citing" => "citing",
        _ => "both",
    }
}

pub fn compute_discovery_relevance(
    in_lib_citations: usize,
    cites_lib_count: usize,
    global_cited_by: i64,
    pub_year: Option<i32>,
) -> f64 {
    compute_discovery_relevance_at_year(
        in_lib_citations,
        cites_lib_count,
        global_cited_by,
        pub_year,
        Utc::now().year(),
    )
}

pub fn compute_discovery_relevance_at_year(
    in_lib_citations: usize,
    cites_lib_count: usize,
    global_cited_by: i64,
    pub_year: Option<i32>,
    current_year: i32,
) -> f64 {
    let total_links = (in_lib_citations + cites_lib_count) as f64;
    if total_links <= 0.0 {
        return 0.0;
    }
    // Bridge bonus (+15%) if a work BOTH cites library papers and is cited by library papers
    let bridge_bonus = if in_lib_citations > 0 && cites_lib_count > 0 {
        1.15
    } else {
        1.0
    };
    let gc = global_cited_by.max(0) as f64;
    let total_impact = (gc + 1.0).ln();
    // Citations per year since publication (smoothed with +1.0 yr floor so brand-new papers
    // don't divide by zero or explode, while recent rapidly-cited papers rank above stale ones).
    let velocity_impact = if let Some(yr) = pub_year.filter(|&y| y > 1900 && y <= current_year + 1) {
        let age_years = ((current_year - yr).max(0) as f64) + 1.0;
        let cites_per_year = gc / age_years;
        (cites_per_year + 1.0).ln()
    } else {
        // Fallback if publication year is unknown: assume moderate 5-year age
        (gc / 5.0 + 1.0).ln()
    };
    // Blend total impact (0.55) + citation velocity (0.75) so both classic landmarks and
    // fast-rising recent papers score intuitively, weighted superlinearly by library overlap.
    let impact = 1.0 + 0.55 * total_impact + 0.75 * velocity_impact;
    ((total_links.powf(1.6) * impact * bridge_bonus) * 100.0).round() / 100.0
}

#[derive(Debug, Clone, Default)]
struct CachedWork {
    openalex_id: String,
    doi: Option<String>,
    title: String,
    authors: String,
    journal: String,
    year: Option<i32>,
    cited_by_count: i64,
    is_retracted: bool,
    abstract_text: String,
    referenced_works: Vec<String>,
}

static OA_ID_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(W\d+)$").unwrap());
static DOI_PREFIX_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)^https?://(?:dx\.)?doi\.org/").unwrap());
static HTML_TAG_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"<[^>]+>").unwrap());
static WS_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\s+").unwrap());
static SURNAME_CLEAN_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"[^A-Za-zÀ-ÖØ-öø-ÿ\-']").unwrap());

fn short_oa_id(raw: &str) -> String {
    OA_ID_RE
        .captures(raw.trim())
        .map(|c| c[1].to_string())
        .unwrap_or_default()
}

fn clean_doi_lower(raw: &str) -> String {
    DOI_PREFIX_RE
        .replace(raw.trim(), "")
        .trim()
        .to_ascii_lowercase()
}

fn reconstruct_abstract(inv_idx: Option<&Value>) -> String {
    let Some(obj) = inv_idx.and_then(|v| v.as_object()) else {
        return String::new();
    };
    let mut pos_map: BTreeMap<usize, &str> = BTreeMap::new();
    for (word, positions) in obj {
        if let Some(arr) = positions.as_array() {
            for p in arr {
                if let Some(idx) = p.as_u64() {
                    pos_map.insert(idx as usize, word.as_str());
                }
            }
        }
    }
    if pos_map.is_empty() {
        return String::new();
    }
    let joined: String = pos_map.values().copied().collect::<Vec<_>>().join(" ");
    WS_RE.replace_all(joined.trim(), " ").into_owned()
}

fn parse_oa_work(w: &Value) -> CachedWork {
    let oa_id = w
        .get("id")
        .and_then(|v| v.as_str())
        .map(short_oa_id)
        .unwrap_or_default();
    let doi = w
        .get("doi")
        .and_then(|v| v.as_str())
        .map(|s| DOI_PREFIX_RE.replace(s.trim(), "").trim().to_string())
        .filter(|s| !s.is_empty());

    let raw_title = w
        .get("display_name")
        .and_then(|v| v.as_str())
        .or_else(|| w.get("title").and_then(|v| v.as_str()))
        .unwrap_or("");
    let title = HTML_TAG_RE.replace_all(raw_title, "").trim().to_string();

    let mut auths: Vec<String> = Vec::new();
    if let Some(arr) = w.get("authorships").and_then(|v| v.as_array()) {
        for a in arr {
            let nm = a
                .get("author")
                .and_then(|au| au.get("display_name"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    a.get("raw_author_name")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                });
            if let Some(t) = nm {
                auths.push(t.to_string());
            }
        }
    }
    if auths.len() > 200 {
        let tail = auths.split_off(auths.len() - 50);
        auths.truncate(100);
        auths.extend(tail);
    }
    let authors = auths.join("; ");

    let journal = w
        .get("primary_location")
        .and_then(|pl| pl.get("source"))
        .and_then(|src| src.get("display_name"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();

    let year = w
        .get("publication_year")
        .and_then(|v| v.as_i64())
        .map(|y| y as i32);
    let cited_by_count = w
        .get("cited_by_count")
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    let is_retracted = w
        .get("is_retracted")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let abstract_text: String = reconstruct_abstract(w.get("abstract_inverted_index"))
        .chars()
        .take(1800)
        .collect();

    let mut referenced_works = Vec::new();
    if let Some(arr) = w.get("referenced_works").and_then(|v| v.as_array()) {
        for r in arr {
            if let Some(rs) = r.as_str() {
                let sid = short_oa_id(rs);
                if !sid.is_empty() {
                    referenced_works.push(sid);
                }
            }
        }
    }

    CachedWork {
        openalex_id: oa_id,
        doi,
        title,
        authors,
        journal,
        year,
        cited_by_count,
        is_retracted,
        abstract_text,
        referenced_works,
    }
}

fn ensure_cache_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS openalex_works_cache (
            openalex_id TEXT PRIMARY KEY,
            doi TEXT,
            title TEXT NOT NULL DEFAULT '',
            authors TEXT NOT NULL DEFAULT '',
            journal TEXT NOT NULL DEFAULT '',
            year INTEGER,
            cited_by_count INTEGER NOT NULL DEFAULT 0,
            is_retracted INTEGER NOT NULL DEFAULT 0,
            abstract TEXT NOT NULL DEFAULT '',
            referenced_works_json TEXT NOT NULL DEFAULT '[]',
            citing_works_json TEXT NOT NULL DEFAULT '[]',
            updated_at TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_oa_cache_doi ON openalex_works_cache(doi);
        CREATE TABLE IF NOT EXISTS openalex_forward_cache (
            cache_key TEXT PRIMARY KEY,
            work_ids_json TEXT NOT NULL,
            fetched_at INTEGER NOT NULL
        );",
    )
    .context("ensuring openalex_works_cache schema")?;
    Ok(())
}

fn save_work_cache(conn: &Connection, work: &CachedWork) {
    if work.openalex_id.is_empty() {
        return;
    }
    let now = Utc::now().to_rfc3339();
    let doi_low = work
        .doi
        .as_deref()
        .map(clean_doi_lower)
        .filter(|s| !s.is_empty());
    let refs_json =
        serde_json::to_string(&work.referenced_works).unwrap_or_else(|_| "[]".to_string());
    let _ = conn.execute(
        "INSERT INTO openalex_works_cache (
            openalex_id, doi, title, authors, journal, year, cited_by_count,
            is_retracted, abstract, referenced_works_json, citing_works_json, updated_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, COALESCE(
            (SELECT citing_works_json FROM openalex_works_cache WHERE openalex_id = ?1), '[]'
        ), ?11)
        ON CONFLICT(openalex_id) DO UPDATE SET
            doi = COALESCE(excluded.doi, openalex_works_cache.doi),
            title = CASE WHEN excluded.title != '' THEN excluded.title ELSE openalex_works_cache.title END,
            authors = CASE WHEN excluded.authors != '' THEN excluded.authors ELSE openalex_works_cache.authors END,
            journal = CASE WHEN excluded.journal != '' THEN excluded.journal ELSE openalex_works_cache.journal END,
            year = COALESCE(excluded.year, openalex_works_cache.year),
            cited_by_count = excluded.cited_by_count,
            is_retracted = excluded.is_retracted,
            abstract = CASE WHEN excluded.abstract != '' THEN excluded.abstract ELSE openalex_works_cache.abstract END,
            referenced_works_json = CASE WHEN excluded.referenced_works_json != '[]' THEN excluded.referenced_works_json ELSE openalex_works_cache.referenced_works_json END,
            updated_at = excluded.updated_at",
        params![
            work.openalex_id,
            doi_low,
            work.title,
            work.authors,
            work.journal,
            work.year,
            work.cited_by_count,
            if work.is_retracted { 1i32 } else { 0i32 },
            work.abstract_text,
            refs_json,
            now,
        ],
    );
}

fn row_to_work(row: &rusqlite::Row<'_>) -> rusqlite::Result<CachedWork> {
    let refs_raw: String = row.get::<_, Option<String>>(9)?.unwrap_or_else(|| "[]".to_string());
    let referenced_works: Vec<String> = serde_json::from_str(&refs_raw).unwrap_or_default();
    Ok(CachedWork {
        openalex_id: row.get(0)?,
        doi: row.get(1)?,
        title: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
        authors: row.get::<_, Option<String>>(3)?.unwrap_or_default(),
        journal: row.get::<_, Option<String>>(4)?.unwrap_or_default(),
        year: row.get(5)?,
        cited_by_count: row.get::<_, Option<i64>>(6)?.unwrap_or(0),
        is_retracted: row.get::<_, Option<i32>>(7)?.unwrap_or(0) != 0,
        abstract_text: row.get::<_, Option<String>>(8)?.unwrap_or_default(),
        referenced_works,
    })
}

fn build_http_client(timeout_secs: u64) -> Option<reqwest::blocking::Client> {
    reqwest::blocking::Client::builder()
        .user_agent(OA_USER_AGENT)
        .timeout(Duration::from_secs(timeout_secs))
        .build()
        .ok()
}

fn has_truncated_cached_authors(authors: &str) -> bool {
    authors.contains('\u{2026}') || authors.contains("...")
}

fn batch_fetch_openalex_by_dois(
    conn: &Connection,
    dois: &[String],
    offline_only: bool,
) -> HashMap<String, CachedWork> {
    let mut clean_dois: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for d in dois {
        let cd = clean_doi_lower(d);
        if !cd.is_empty() && seen.insert(cd.clone()) {
            clean_dois.push(cd);
        }
    }
    if clean_dois.is_empty() {
        return HashMap::new();
    }

    let mut found: HashMap<String, CachedWork> = HashMap::new();
    for chunk in clean_dois.chunks(450) {
        let placeholders = vec!["?"; chunk.len()].join(",");
        let sql = format!(
            "SELECT openalex_id, doi, title, authors, journal, year, cited_by_count, is_retracted, abstract, referenced_works_json \
             FROM openalex_works_cache WHERE LOWER(COALESCE(doi, '')) IN ({placeholders})"
        );
        if let Ok(mut stmt) = conn.prepare(&sql) {
            if let Ok(rows) = stmt.query_map(params_from_iter(chunk.iter()), row_to_work) {
                for r in rows.flatten() {
                    if let Some(ref d) = r.doi {
                        found.insert(d.to_ascii_lowercase(), r);
                    }
                }
            }
        }
    }

    if offline_only {
        return found;
    }

    let missing: Vec<String> = clean_dois
        .into_iter()
        .filter(|d| {
            found
                .get(d)
                .is_none_or(|w| has_truncated_cached_authors(&w.authors))
        })
        .collect();
    if missing.is_empty() {
        return found;
    }

    let Some(client) = build_http_client(12) else {
        return found;
    };

    for chunk in missing.chunks(35) {
        let flt = chunk
            .iter()
            .map(|d| format!("https://doi.org/{d}"))
            .collect::<Vec<_>>()
            .join("|");
        let resp = client
            .get("https://api.openalex.org/works")
            .query(&[
                ("filter", format!("doi:{flt}")),
                ("per-page", chunk.len().to_string()),
                ("select", OA_SELECT_FIELDS.to_string()),
            ])
            .send();
        if let Ok(r) = resp {
            if r.status().is_success() {
                if let Ok(val) = r.json::<Value>() {
                    if let Some(results) = val.get("results").and_then(|v| v.as_array()) {
                        for raw in results {
                            let w = parse_oa_work(raw);
                            save_work_cache(conn, &w);
                            if let Some(ref d) = w.doi {
                                found.insert(clean_doi_lower(d), w);
                            }
                        }
                    }
                }
            }
        }
    }

    found
}

fn batch_fetch_openalex_by_ids(
    conn: &Connection,
    oa_ids: &[String],
    offline_only: bool,
) -> HashMap<String, CachedWork> {
    let mut clean_ids: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for raw in oa_ids {
        let sid = short_oa_id(raw);
        if !sid.is_empty() && seen.insert(sid.clone()) {
            clean_ids.push(sid);
        }
    }
    if clean_ids.is_empty() {
        return HashMap::new();
    }

    let mut found: HashMap<String, CachedWork> = HashMap::new();
    for chunk in clean_ids.chunks(450) {
        let placeholders = vec!["?"; chunk.len()].join(",");
        let sql = format!(
            "SELECT openalex_id, doi, title, authors, journal, year, cited_by_count, is_retracted, abstract, referenced_works_json \
             FROM openalex_works_cache WHERE openalex_id IN ({placeholders})"
        );
        if let Ok(mut stmt) = conn.prepare(&sql) {
            if let Ok(rows) = stmt.query_map(params_from_iter(chunk.iter()), row_to_work) {
                for r in rows.flatten() {
                    found.insert(r.openalex_id.clone(), r);
                }
            }
        }
    }

    if offline_only {
        return found;
    }

    let missing: Vec<String> = clean_ids
        .into_iter()
        .filter(|wid| {
            found
                .get(wid)
                .is_none_or(|w| has_truncated_cached_authors(&w.authors))
        })
        .collect();
    if missing.is_empty() {
        return found;
    }

    let Some(client) = build_http_client(12) else {
        return found;
    };

    let chunks: Vec<&[String]> = missing.chunks(50).collect();

    let fetch_chunk = |chunk: &[String]| -> Vec<CachedWork> {
        let flt = chunk.join("|");
        let mut out = Vec::new();
        let resp = client
            .get("https://api.openalex.org/works")
            .query(&[
                ("filter", format!("openalex:{flt}")),
                ("per-page", chunk.len().to_string()),
                ("select", OA_SELECT_FIELDS.to_string()),
            ])
            .send();
        if let Ok(r) = resp {
            if r.status().is_success() {
                if let Ok(val) = r.json::<Value>() {
                    if let Some(results) = val.get("results").and_then(|v| v.as_array()) {
                        for raw in results {
                            out.push(parse_oa_work(raw));
                        }
                    }
                }
            }
        }
        out
    };

    let mut all_fetched: Vec<CachedWork> = Vec::new();
    if chunks.len() == 1 {
        all_fetched.extend(fetch_chunk(chunks[0]));
    } else {
        // Polite concurrency (<= 4 simultaneous HTTP requests); SQLite writes stay strictly single-threaded
        for group in chunks.chunks(4) {
            std::thread::scope(|s| {
                let handles: Vec<_> = group
                    .iter()
                    .map(|&ch| s.spawn(|| fetch_chunk(ch)))
                    .collect();
                for h in handles {
                    if let Ok(batch) = h.join() {
                        all_fetched.extend(batch);
                    }
                }
            });
        }
    }

    for w in all_fetched {
        save_work_cache(conn, &w);
        found.insert(w.openalex_id.clone(), w);
    }

    found
}

fn parse_citing_cache(raw_json: Option<&str>) -> serde_json::Map<String, Value> {
    let Some(raw) = raw_json else {
        return serde_json::Map::new();
    };
    let Ok(val) = serde_json::from_str::<Value>(raw) else {
        return serde_json::Map::new();
    };
    match val {
        Value::Array(arr) => {
            let ids: Vec<Value> = arr
                .iter()
                .filter_map(|v| v.as_str())
                .map(short_oa_id)
                .filter(|s| !s.is_empty())
                .map(Value::String)
                .collect();
            let mut m = serde_json::Map::new();
            if !ids.is_empty() {
                m.insert("cited".to_string(), Value::Array(ids));
            }
            m
        }
        Value::Object(m) => m,
        _ => serde_json::Map::new(),
    }
}

fn fetch_top_citing_works(
    conn: &Connection,
    oa_id: &str,
    limit: usize,
    sort_by: &str,
    offline_only: bool,
) -> Vec<CachedWork> {
    let wid = short_oa_id(oa_id);
    if wid.is_empty() {
        return Vec::new();
    }
    let sort_key = if sort_by == "recent" { "recent" } else { "cited" };
    let oa_sort = if sort_key == "recent" {
        "publication_date:desc"
    } else {
        "cited_by_count:desc"
    };
    let eff_limit = limit.clamp(1, 300);

    let raw_cache: Option<String> = conn
        .query_row(
            "SELECT citing_works_json FROM openalex_works_cache WHERE openalex_id = ?1",
            params![wid],
            |r| r.get(0),
        )
        .optional()
        .ok()
        .flatten();
    let mut cache_obj = parse_citing_cache(raw_cache.as_deref());
    let cached_ids: Vec<String> = cache_obj
        .get(sort_key)
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str())
                .map(short_oa_id)
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let done_key = format!("{sort_key}_done");
    let is_done = cache_obj
        .get(&done_key)
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    if offline_only
        || (!cached_ids.is_empty()
            && (cached_ids.len() >= eff_limit
                || is_done
                || (sort_key == "cited"
                    && !cache_obj.contains_key(&done_key)
                    && cached_ids.len() < 18)))
    {
        let slice: Vec<String> = cached_ids.into_iter().take(eff_limit).collect();
        let by_id = batch_fetch_openalex_by_ids(conn, &slice, offline_only);
        return slice
            .into_iter()
            .filter_map(|cid| by_id.get(&cid).cloned())
            .collect();
    }

    let Some(client) = build_http_client(14) else {
        let slice: Vec<String> = cached_ids.into_iter().take(eff_limit).collect();
        let by_id = batch_fetch_openalex_by_ids(conn, &slice, true);
        return slice
            .into_iter()
            .filter_map(|cid| by_id.get(&cid).cloned())
            .collect();
    };

    let mut citers: Vec<CachedWork> = Vec::new();
    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut exhausted = false;
    let per_page = eff_limit.min(200);
    let mut page = 1usize;

    while citers.len() < eff_limit && page <= 3 {
        let resp = client
            .get("https://api.openalex.org/works")
            .query(&[
                ("filter", format!("cites:{wid}")),
                ("sort", oa_sort.to_string()),
                ("per-page", per_page.to_string()),
                ("page", page.to_string()),
                ("select", OA_SELECT_FIELDS.to_string()),
            ])
            .send();
        let Ok(r) = resp else {
            break;
        };
        if !r.status().is_success() {
            break;
        }
        let Ok(val) = r.json::<Value>() else {
            break;
        };
        let results = val
            .get("results")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        for raw in &results {
            let w = parse_oa_work(raw);
            if w.openalex_id.is_empty() || !seen_ids.insert(w.openalex_id.clone()) {
                continue;
            }
            save_work_cache(conn, &w);
            citers.push(w);
        }
        if results.len() < per_page {
            exhausted = true;
            break;
        }
        page += 1;
    }

    if !citers.is_empty() || exhausted {
        let ids_json: Vec<Value> = citers
            .iter()
            .map(|c| Value::String(c.openalex_id.clone()))
            .collect();
        cache_obj.insert(sort_key.to_string(), Value::Array(ids_json));
        cache_obj.insert(done_key, Value::Bool(exhausted));
        if let Ok(serialized) = serde_json::to_string(&Value::Object(cache_obj)) {
            let _ = conn.execute(
                "UPDATE openalex_works_cache SET citing_works_json = ?1 WHERE openalex_id = ?2",
                params![serialized, wid],
            );
        }
    } else if !cached_ids.is_empty() {
        let slice: Vec<String> = cached_ids.into_iter().take(eff_limit).collect();
        let by_id = batch_fetch_openalex_by_ids(conn, &slice, offline_only);
        return slice
            .into_iter()
            .filter_map(|cid| by_id.get(&cid).cloned())
            .collect();
    }

    citers.truncate(eff_limit);
    citers
}

const FORWARD_CACHE_TTL_SECS: i64 = 7 * 24 * 3600;

fn forward_cache_key(sort_tag: &str, sorted_chunk: &[String]) -> String {
    format!("v1:{sort_tag}:{}", sorted_chunk.join("|"))
}

/// Fast, cached batched discovery of newer papers that CITE papers in the user's library.
/// Queries OpenAlex in 40-ID chunks (`filter=cites:W1|...|W40`) with a 7-day SQLite TTL
/// in `openalex_forward_cache`, and always merges local `openalex_works_cache` hits so
/// offline mode, unit tests, and cached reopenings are instantaneous and deterministic.
fn batch_fetch_forward_citing_library(
    conn: &Connection,
    scope_oa_ids: &[String],
    offline_only: bool,
) -> HashMap<String, CachedWork> {
    let mut clean_ids: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for raw in scope_oa_ids {
        let sid = short_oa_id(raw);
        if !sid.is_empty() && seen.insert(sid.clone()) {
            clean_ids.push(sid);
        }
    }
    if clean_ids.is_empty() {
        return HashMap::new();
    }
    clean_ids.sort();

    let scope_set: HashSet<&str> = clean_ids.iter().map(String::as_str).collect();
    let mut found: HashMap<String, CachedWork> = HashMap::new();
    let mut cached_hit_ids: Vec<String> = Vec::new();

    struct ForwardTask {
        cache_key: String,
        chunk_ids: Vec<String>,
        oa_sort: &'static str,
        max_pages: usize,
        fallback_ids: Vec<String>,
    }

    let passes: [(&'static str, &'static str, usize); 2] = [
        ("cited_p2", "cited_by_count:desc", 2),
        ("recent_p1", "publication_year:desc,cited_by_count:desc", 1),
    ];

    let now_ts = Utc::now().timestamp();
    let mut pending_tasks: Vec<ForwardTask> = Vec::new();

    for chunk in clean_ids.chunks(40) {
        for &(sort_tag, oa_sort, max_pages) in &passes {
            let cache_key = forward_cache_key(sort_tag, chunk);
            let cached_row: Option<(String, i64)> = conn
                .query_row(
                    "SELECT work_ids_json, fetched_at FROM openalex_forward_cache WHERE cache_key = ?1",
                    params![&cache_key],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
                )
                .optional()
                .ok()
                .flatten();

            if let Some((ids_json, fetched_at)) = cached_row {
                let ids: Vec<String> = serde_json::from_str::<Vec<String>>(&ids_json)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|s| short_oa_id(&s))
                    .filter(|s| !s.is_empty())
                    .collect();
                let is_fresh = now_ts.saturating_sub(fetched_at) < FORWARD_CACHE_TTL_SECS;
                if offline_only || is_fresh {
                    cached_hit_ids.extend(ids);
                } else {
                    pending_tasks.push(ForwardTask {
                        cache_key,
                        chunk_ids: chunk.to_vec(),
                        oa_sort,
                        max_pages,
                        fallback_ids: ids,
                    });
                }
            } else if !offline_only {
                pending_tasks.push(ForwardTask {
                    cache_key,
                    chunk_ids: chunk.to_vec(),
                    oa_sort,
                    max_pages,
                    fallback_ids: Vec::new(),
                });
            }
        }
    }

    if !offline_only && !pending_tasks.is_empty() {
        if let Some(client) = build_http_client(15) {
            let fetch_task = |task: &ForwardTask| -> (String, bool, Vec<CachedWork>, Vec<String>) {
                let joined = task.chunk_ids.join("|");
                let mut works: Vec<CachedWork> = Vec::new();
                let mut seen_local: HashSet<String> = HashSet::new();
                let mut http_ok = false;

                for page in 1..=task.max_pages {
                    let resp = client
                        .get("https://api.openalex.org/works")
                        .query(&[
                            ("filter", format!("cites:{joined}")),
                            ("sort", task.oa_sort.to_string()),
                            ("per-page", "200".to_string()),
                            ("page", page.to_string()),
                            ("select", OA_SELECT_FIELDS.to_string()),
                        ])
                        .send();
                    let Ok(r) = resp else {
                        break;
                    };
                    if !r.status().is_success() {
                        break;
                    }
                    let Ok(val) = r.json::<Value>() else {
                        break;
                    };
                    http_ok = true;
                    let results = val
                        .get("results")
                        .and_then(|v| v.as_array())
                        .cloned()
                        .unwrap_or_default();
                    for raw in &results {
                        let w = parse_oa_work(raw);
                        if !w.openalex_id.is_empty() && seen_local.insert(w.openalex_id.clone()) {
                            works.push(w);
                        }
                    }
                    if results.len() < 200 {
                        break;
                    }
                }
                (
                    task.cache_key.clone(),
                    http_ok,
                    works,
                    task.fallback_ids.clone(),
                )
            };

            let fetch_task_ref = &fetch_task;
            let mut results_all: Vec<(String, bool, Vec<CachedWork>, Vec<String>)> = Vec::new();
            if pending_tasks.len() == 1 {
                results_all.push(fetch_task_ref(&pending_tasks[0]));
            } else {
                // Polite concurrency (<= 4 simultaneous HTTP requests); SQLite writes stay strictly single-threaded
                for group in pending_tasks.chunks(4) {
                    std::thread::scope(|s| {
                        let mut handles = Vec::with_capacity(group.len());
                        for task in group {
                            handles.push(s.spawn(move || fetch_task_ref(task)));
                        }
                        for h in handles {
                            if let Ok(res) = h.join() {
                                results_all.push(res);
                            }
                        }
                    });
                }
            }

            let save_ts = Utc::now().timestamp();
            for (cache_key, http_ok, works, fallback_ids) in results_all {
                if http_ok {
                    let ids: Vec<String> = works.iter().map(|w| w.openalex_id.clone()).collect();
                    for w in works {
                        save_work_cache(conn, &w);
                        found.insert(w.openalex_id.clone(), w);
                    }
                    if let Ok(ids_json) = serde_json::to_string(&ids) {
                        let _ = conn.execute(
                            "INSERT INTO openalex_forward_cache (cache_key, work_ids_json, fetched_at) \
                             VALUES (?1, ?2, ?3) \
                             ON CONFLICT(cache_key) DO UPDATE SET \
                                 work_ids_json = excluded.work_ids_json, \
                                 fetched_at = excluded.fetched_at",
                            params![cache_key, ids_json, save_ts],
                        );
                    }
                } else {
                    cached_hit_ids.extend(fallback_ids);
                }
            }
        } else {
            for task in pending_tasks {
                cached_hit_ids.extend(task.fallback_ids);
            }
        }
    }

    if !cached_hit_ids.is_empty() {
        let mut dedup_missing: Vec<String> = Vec::new();
        let mut seen_m: HashSet<String> = HashSet::new();
        for id in cached_hit_ids {
            if !found.contains_key(&id) && seen_m.insert(id.clone()) {
                dedup_missing.push(id);
            }
        }
        if !dedup_missing.is_empty() {
            let loaded = batch_fetch_openalex_by_ids(conn, &dedup_missing, offline_only);
            for (k, v) in loaded {
                found.entry(k).or_insert(v);
            }
        }
    }

    // Always merge any cached works in openalex_works_cache whose referenced_works_json intersects scope_oa_ids
    let mut local_match_ids: Vec<String> = Vec::new();
    if let Ok(mut stmt) = conn.prepare(
        "SELECT openalex_id, referenced_works_json FROM openalex_works_cache \
         WHERE referenced_works_json != '[]' AND referenced_works_json != ''",
    ) {
        if let Ok(rows) = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?.unwrap_or_default(),
            ))
        }) {
            for (oa_id, refs_raw) in rows.flatten() {
                if oa_id.is_empty()
                    || found.contains_key(&oa_id)
                    || scope_set.contains(oa_id.as_str())
                {
                    continue;
                }
                let Ok(refs) = serde_json::from_str::<Vec<String>>(&refs_raw) else {
                    continue;
                };
                let hits_scope = refs.iter().any(|r| {
                    if scope_set.contains(r.as_str()) {
                        true
                    } else {
                        let sid = short_oa_id(r);
                        !sid.is_empty() && scope_set.contains(sid.as_str())
                    }
                });
                if hits_scope {
                    local_match_ids.push(oa_id);
                }
            }
        }
    }
    if !local_match_ids.is_empty() {
        let local_loaded = batch_fetch_openalex_by_ids(conn, &local_match_ids, true);
        for (k, v) in local_loaded {
            found.entry(k).or_insert(v);
        }
    }

    found
}

fn short_label(authors: &str, year: Option<i32>, title: &str) -> String {
    let first_author = if authors.contains(';') {
        authors
            .split(';')
            .map(str::trim)
            .find(|s| !s.is_empty())
            .unwrap_or("")
    } else {
        authors
            .split(',')
            .map(str::trim)
            .find(|s| !s.is_empty())
            .unwrap_or("")
    };
    let first = first_author.split(',').next().unwrap_or("").trim();
    let surname_raw = first
        .split_whitespace()
        .last()
        .or_else(|| title.split_whitespace().next())
        .unwrap_or("Paper");
    let cleaned = SURNAME_CLEAN_RE.replace_all(surname_raw, "");
    let surname: String = if cleaned.is_empty() {
        "Paper".to_string()
    } else {
        cleaned.chars().take(18).collect()
    };
    match year {
        Some(y) => format!("{surname} {y}"),
        None => surname,
    }
}

fn dedup_preserve(items: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for s in items {
        if seen.insert(s.as_str()) {
            out.push(s.clone());
        }
    }
    out
}

/// Build an interactive citation network graph (`library`, `discovery`, or `ego` mode)
/// backed by OpenAlex + persistent SQLite `openalex_works_cache`.
pub fn build_citation_graph(
    db_path: &Path,
    papers: &[PaperSummary],
    query: &GraphQuery,
) -> Result<CitationGraphResponse> {
    let conn = Connection::open(db_path).context("opening SQLite DB for citation graph")?;
    ensure_cache_schema(&conn)?;

    let all_main: Vec<&PaperSummary> = papers.iter().filter(|p| !p.is_supplement).collect();
    let coll_filter = query
        .collection_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let scope_papers: Vec<&PaperSummary> = if let Some(cid) = coll_filter {
        all_main
            .iter()
            .copied()
            .filter(|p| p.collection_ids.iter().any(|c| c == cid))
            .collect()
    } else {
        all_main.clone()
    };

    let mut lib_by_doi: HashMap<String, &PaperSummary> = HashMap::new();
    for &p in &all_main {
        if let Some(ref d) = p.doi {
            let dl = clean_doi_lower(d);
            if !dl.is_empty() {
                lib_by_doi.insert(dl, p);
            }
        }
    }

    let dois_to_fetch: Vec<String> = all_main
        .iter()
        .filter_map(|p| p.doi.clone())
        .filter(|d| !d.trim().is_empty())
        .collect();
    let oa_by_doi = batch_fetch_openalex_by_dois(&conn, &dois_to_fetch, query.offline_only);

    // Count how many papers in the user's whole library cite each OpenAlex work ID
    let mut lib_citers_by_oa: HashMap<String, Vec<String>> = HashMap::new();
    let mut lib_citer_papers_by_oa: HashMap<String, Vec<(&PaperSummary, CachedWork)>> =
        HashMap::new();
    for &p in &all_main {
        let Some(ref d) = p.doi else {
            continue;
        };
        let Some(pw) = oa_by_doi.get(&clean_doi_lower(d)) else {
            continue;
        };
        for ref_oa in &pw.referenced_works {
            lib_citers_by_oa
                .entry(ref_oa.clone())
                .or_default()
                .push(p.title.clone());
            lib_citer_papers_by_oa
                .entry(ref_oa.clone())
                .or_default()
                .push((p, pw.clone()));
        }
    }

    let mut all_oa_to_lib: HashMap<String, &PaperSummary> = HashMap::new();
    for &p in &all_main {
        if let Some(ref d) = p.doi {
            if let Some(w) = oa_by_doi.get(&clean_doi_lower(d)) {
                all_oa_to_lib.insert(w.openalex_id.clone(), p);
            }
        }
    }

    let mut oa_to_lib: HashMap<String, &PaperSummary> = HashMap::new();
    let mut lib_to_oa: HashMap<String, CachedWork> = HashMap::new();
    for &p in &scope_papers {
        if let Some(ref d) = p.doi {
            if let Some(w) = oa_by_doi.get(&clean_doi_lower(d)) {
                oa_to_lib.insert(w.openalex_id.clone(), p);
                lib_to_oa.insert(p.paper_id.clone(), w.clone());
            }
        }
    }

    let mut nodes_map: HashMap<String, CitationGraphNode> = HashMap::new();
    let mut node_order: Vec<String> = Vec::new();
    let mut edges: Vec<CitationGraphEdge> = Vec::new();
    let mut seen_edges: HashSet<(String, String)> = HashSet::new();

    let mut add_edge = |src: &str, tgt: &str, kind: &str| -> bool {
        if src == tgt {
            return false;
        }
        let key = (src.to_string(), tgt.to_string());
        if seen_edges.insert(key) {
            edges.push(CitationGraphEdge {
                source: src.to_string(),
                target: tgt.to_string(),
                kind: kind.to_string(),
            });
            true
        } else {
            false
        }
    };

    let make_lib_node = |p: &PaperSummary,
                         role: &str,
                         lib_to_oa_ref: &HashMap<String, CachedWork>|
     -> CitationGraphNode {
        let w = lib_to_oa_ref.get(&p.paper_id).or_else(|| {
            p.doi
                .as_deref()
                .and_then(|d| oa_by_doi.get(&clean_doi_lower(d)))
        });
        let oa_id = w.map(|x| x.openalex_id.clone()).unwrap_or_default();
        let citer_titles = if !oa_id.is_empty() {
            lib_citers_by_oa
                .get(&oa_id)
                .map(|v| dedup_preserve(v))
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let cites_titles = if let Some(work) = w {
            let mut raw_titles: Vec<String> = Vec::new();
            let mut seen_pids: HashSet<&str> = HashSet::new();
            for ref_oa in &work.referenced_works {
                if let Some(&tgt_p) = all_oa_to_lib.get(ref_oa) {
                    if tgt_p.paper_id != p.paper_id && seen_pids.insert(tgt_p.paper_id.as_str()) {
                        raw_titles.push(tgt_p.title.clone());
                    }
                }
            }
            dedup_preserve(&raw_titles)
        } else {
            Vec::new()
        };
        let abs_src = if !p.abstract_text.is_empty() {
            p.abstract_text.as_str()
        } else {
            w.map(|x| x.abstract_text.as_str()).unwrap_or("")
        };
        let cited_by_count = p
            .citation_count
            .map(|c| c as i64)
            .unwrap_or_else(|| w.map(|x| x.cited_by_count).unwrap_or(0));
        let year = p.year.or_else(|| w.and_then(|x| x.year));
        let in_lib_cit = citer_titles.len();
        let cites_lib_cnt = cites_titles.len();
        let relevance_score =
            compute_discovery_relevance(in_lib_cit, cites_lib_cnt, cited_by_count, year);
        let full_authors = if !p.authors_list.is_empty() {
            p.authors_list.join("; ")
        } else {
            p.authors.clone()
        };
        CitationGraphNode {
            id: p.paper_id.clone(),
            paper_id: Some(p.paper_id.clone()),
            openalex_id: oa_id,
            in_library: true,
            has_pdf: p.has_pdf,
            role: role.to_string(),
            label: short_label(&full_authors, p.year, &p.title),
            title: p.title.clone(),
            authors: full_authors,
            journal: p.journal.clone(),
            year,
            doi: p.doi.clone(),
            abstract_text: abs_src.chars().take(900).collect(),
            cited_by_count,
            in_library_citations: in_lib_cit,
            cited_by_library_titles: citer_titles,
            cites_library_count: cites_lib_cnt,
            cites_library_titles: cites_titles,
            relevance_score,
            is_retracted: p.is_retracted || w.is_some_and(|x| x.is_retracted),
            collection_ids: p.collection_ids.clone(),
        }
    };

    let make_ext_node = |w: &CachedWork,
                         role: &str,
                         cited_by_titles: Option<&[String]>,
                         cites_lib_titles: Option<&[String]>,
                         lib_to_oa_ref: &HashMap<String, CachedWork>|
     -> CitationGraphNode {
        let doi_low = w.doi.as_deref().map(clean_doi_lower).unwrap_or_default();
        let matched_lib = if !doi_low.is_empty() {
            lib_by_doi.get(&doi_low).copied()
        } else {
            None
        }
        .or_else(|| all_oa_to_lib.get(&w.openalex_id).copied());
        let lib_titles = match cited_by_titles {
            Some(t) => dedup_preserve(t),
            None => lib_citers_by_oa
                .get(&w.openalex_id)
                .map(|v| dedup_preserve(v))
                .unwrap_or_default(),
        };
        let cites_titles = match cites_lib_titles {
            Some(t) => dedup_preserve(t),
            None => {
                let mut raw_titles: Vec<String> = Vec::new();
                let mut seen_pids: HashSet<&str> = HashSet::new();
                for ref_oa in &w.referenced_works {
                    if let Some(&tgt_p) = all_oa_to_lib.get(ref_oa) {
                        if matched_lib.is_none_or(|mp| mp.paper_id != tgt_p.paper_id)
                            && seen_pids.insert(tgt_p.paper_id.as_str())
                        {
                            raw_titles.push(tgt_p.title.clone());
                        }
                    }
                }
                dedup_preserve(&raw_titles)
            }
        };
        if let Some(mp) = matched_lib {
            let mut node = make_lib_node(mp, role, lib_to_oa_ref);
            if lib_titles.len() > node.in_library_citations {
                node.in_library_citations = lib_titles.len();
                node.cited_by_library_titles = lib_titles;
            }
            if cites_titles.len() > node.cites_library_count {
                node.cites_library_count = cites_titles.len();
                node.cites_library_titles = cites_titles;
            }
            if node.year.is_none() {
                node.year = w.year;
            }
            node.relevance_score = compute_discovery_relevance(
                node.in_library_citations,
                node.cites_library_count,
                node.cited_by_count,
                node.year,
            );
            return node;
        }
        let in_lib_cit = lib_titles.len();
        let cites_lib_cnt = cites_titles.len();
        let relevance_score =
            compute_discovery_relevance(in_lib_cit, cites_lib_cnt, w.cited_by_count, w.year);
        CitationGraphNode {
            id: format!("oa_{}", w.openalex_id),
            paper_id: None,
            openalex_id: w.openalex_id.clone(),
            in_library: false,
            has_pdf: false,
            role: role.to_string(),
            label: short_label(&w.authors, w.year, &w.title),
            title: if w.title.is_empty() {
                "Untitled Work".to_string()
            } else {
                w.title.clone()
            },
            authors: w.authors.clone(),
            journal: w.journal.clone(),
            year: w.year,
            doi: w.doi.clone(),
            abstract_text: w.abstract_text.chars().take(900).collect(),
            cited_by_count: w.cited_by_count,
            in_library_citations: in_lib_cit,
            cited_by_library_titles: lib_titles,
            cites_library_count: cites_lib_cnt,
            cites_library_titles: cites_titles,
            relevance_score,
            is_retracted: w.is_retracted,
            collection_ids: Vec::new(),
        }
    };

    let insert_node = |nodes_map: &mut HashMap<String, CitationGraphNode>,
                       node_order: &mut Vec<String>,
                       node: CitationGraphNode| {
        if !nodes_map.contains_key(&node.id) {
            node_order.push(node.id.clone());
            nodes_map.insert(node.id.clone(), node);
        }
    };

    let mut stats = CitationGraphStats::default();
    let eff_citing_sort = if query.citing_sort == "recent" {
        "recent"
    } else {
        "cited"
    };

    let mut clean_seed_oa = query
        .seed_openalex_id
        .as_deref()
        .map(short_oa_id)
        .unwrap_or_default();
    if clean_seed_oa.is_empty() {
        if let Some(ref spid) = query.seed_paper_id {
            if let Some(stripped) = spid.strip_prefix("oa_") {
                clean_seed_oa = short_oa_id(stripped);
            }
        }
    }

    if query.mode == "ego" && (query.seed_paper_id.is_some() || !clean_seed_oa.is_empty()) {
        let seed_p = query
            .seed_paper_id
            .as_deref()
            .filter(|s| !s.starts_with("oa_"))
            .and_then(|spid| all_main.iter().copied().find(|p| p.paper_id == spid));

        let mut seed_w: Option<CachedWork> = None;
        let mut seed_node: Option<CitationGraphNode> = None;

        if let Some(sp) = seed_p {
            if let Some(ref d) = sp.doi {
                if let Some(w) = oa_by_doi.get(&clean_doi_lower(d)) {
                    seed_w = Some(w.clone());
                    lib_to_oa.insert(sp.paper_id.clone(), w.clone());
                    oa_to_lib.insert(w.openalex_id.clone(), sp);
                }
            }
            seed_node = Some(make_lib_node(sp, "seed", &lib_to_oa));
        } else if !clean_seed_oa.is_empty() {
            let fetched =
                batch_fetch_openalex_by_ids(&conn, &[clean_seed_oa.clone()], query.offline_only);
            if let Some(sw) = fetched.get(&clean_seed_oa) {
                seed_w = Some(sw.clone());
                let sn = make_ext_node(sw, "seed", None, None, &lib_to_oa);
                if sn.in_library {
                    if let Some(ref pid) = sn.paper_id {
                        if let Some(&mp) = all_main.iter().find(|p| p.paper_id == *pid) {
                            lib_to_oa.insert(mp.paper_id.clone(), sw.clone());
                            oa_to_lib.insert(sw.openalex_id.clone(), mp);
                        }
                    }
                }
                seed_node = Some(sn);
            }
        }

        let Some(seed_nd) = seed_node else {
            return Ok(CitationGraphResponse {
                mode: query.mode.clone(),
                nodes: Vec::new(),
                edges: Vec::new(),
                stats: CitationGraphStats::default(),
            });
        };

        let seed_nid = seed_nd.id.clone();
        let seed_in_lib = seed_nd.in_library;
        insert_node(&mut nodes_map, &mut node_order, seed_nd);

        stats.seed_node_id = Some(seed_nid.clone());
        stats.seed_in_library = Some(seed_in_lib);
        stats.citing_sort = Some(eff_citing_sort.to_string());

        if let Some(sw) = seed_w {
            let total_refs_avail = sw.referenced_works.len();
            let ref_slice: Vec<String> = sw.referenced_works.iter().take(250).cloned().collect();
            let ref_works = batch_fetch_openalex_by_ids(&conn, &ref_slice, query.offline_only);

            let mut ranked_refs: Vec<CachedWork> = ref_works
                .into_values()
                .filter(|rw| !rw.title.is_empty())
                .collect();
            ranked_refs.sort_by(|a, b| {
                let a_in = a
                    .doi
                    .as_deref()
                    .is_some_and(|d| lib_by_doi.contains_key(&clean_doi_lower(d)));
                let b_in = b
                    .doi
                    .as_deref()
                    .is_some_and(|d| lib_by_doi.contains_key(&clean_doi_lower(d)));
                let a_lib = lib_citers_by_oa
                    .get(&a.openalex_id)
                    .map(|v| v.len())
                    .unwrap_or(0);
                let b_lib = lib_citers_by_oa
                    .get(&b.openalex_id)
                    .map(|v| v.len())
                    .unwrap_or(0);
                b_in.cmp(&a_in)
                    .then_with(|| b_lib.cmp(&a_lib))
                    .then_with(|| b.cited_by_count.cmp(&a.cited_by_count))
                    .then_with(|| a.openalex_id.cmp(&b.openalex_id))
            });

            let prior_cap = if query.ego_max_prior == 0 {
                ranked_refs.len()
            } else {
                ranked_refs.len().min(query.ego_max_prior.min(100))
            };
            let selected_refs = &ranked_refs[..prior_cap];

            let mut oa_id_to_node_id: HashMap<String, String> =
                HashMap::from([(sw.openalex_id.clone(), seed_nid.clone())]);
            let mut shown_works_by_nid: Vec<(String, CachedWork)> = Vec::new();

            for rw in selected_refs {
                let n = make_ext_node(rw, "prior", None, None, &lib_to_oa);
                let nid = n.id.clone();
                insert_node(&mut nodes_map, &mut node_order, n);
                oa_id_to_node_id.insert(rw.openalex_id.clone(), nid.clone());
                shown_works_by_nid.push((nid.clone(), rw.clone()));
                add_edge(&seed_nid, &nid, "prior");
            }

            let citing_cap = if query.ego_max_citing == 0 {
                200
            } else {
                query.ego_max_citing.clamp(1, 300)
            };
            let citing_works = fetch_top_citing_works(
                &conn,
                &sw.openalex_id,
                citing_cap,
                eff_citing_sort,
                query.offline_only,
            );

            let mut shown_citing_ids: HashSet<String> = HashSet::new();
            if let Some(lib_citers) = lib_citer_papers_by_oa.get(&sw.openalex_id) {
                for (lp, lpw) in lib_citers {
                    if lp.paper_id == seed_nid {
                        continue;
                    }
                    let node = make_lib_node(lp, "citing", &lib_to_oa);
                    insert_node(&mut nodes_map, &mut node_order, node);
                    oa_id_to_node_id.insert(lpw.openalex_id.clone(), lp.paper_id.clone());
                    shown_works_by_nid.push((lp.paper_id.clone(), lpw.clone()));
                    add_edge(&lp.paper_id, &seed_nid, "citing");
                    shown_citing_ids.insert(lp.paper_id.clone());
                }
            }

            for cw in &citing_works {
                if shown_citing_ids.len() >= citing_cap {
                    break;
                }
                if cw.title.is_empty() {
                    continue;
                }
                let n = make_ext_node(cw, "citing", None, None, &lib_to_oa);
                let nid = n.id.clone();
                if nid == seed_nid || shown_citing_ids.contains(&nid) {
                    continue;
                }
                insert_node(&mut nodes_map, &mut node_order, n);
                oa_id_to_node_id.insert(cw.openalex_id.clone(), nid.clone());
                shown_works_by_nid.push((nid.clone(), cw.clone()));
                add_edge(&nid, &seed_nid, "citing");
                shown_citing_ids.insert(nid);
            }

            // Inter-paper cross-citation links (`cites`)
            for (nid, work) in &shown_works_by_nid {
                for r_oa in &work.referenced_works {
                    if let Some(tgt_nid) = oa_id_to_node_id.get(r_oa) {
                        if tgt_nid != nid && tgt_nid != &seed_nid {
                            add_edge(nid, tgt_nid, "cites");
                        }
                    }
                }
            }

            stats.total_prior_available = total_refs_avail;
            stats.shown_prior = selected_refs.len();
            stats.total_citing_available =
                (sw.cited_by_count.max(0) as usize).max(shown_citing_ids.len());
            stats.shown_citing = shown_citing_ids.len();
        }
    } else {
        // Library & Discovery modes
        for &p in &scope_papers {
            let mut node = make_lib_node(p, "library", &lib_to_oa);
            if coll_filter.is_some() {
                node.in_library_citations = 0;
                node.cited_by_library_titles.clear();
                node.cites_library_count = 0;
                node.cites_library_titles.clear();
                node.relevance_score = 0.0;
            }
            insert_node(&mut nodes_map, &mut node_order, node);
        }

        let mut ext_citers: HashMap<String, Vec<(String, String)>> = HashMap::new();
        let mut ext_citer_seen: HashMap<String, HashSet<String>> = HashMap::new();
        for &p in &scope_papers {
            let Some(w) = lib_to_oa.get(&p.paper_id) else {
                continue;
            };
            for ref_oa in &w.referenced_works {
                if let Some(&tgt_p) = oa_to_lib.get(ref_oa) {
                    if tgt_p.paper_id != p.paper_id {
                        let added = add_edge(&p.paper_id, &tgt_p.paper_id, "internal");
                        if added && coll_filter.is_some() {
                            if let Some(tn) = nodes_map.get_mut(&tgt_p.paper_id) {
                                tn.in_library_citations += 1;
                                tn.cited_by_library_titles.push(p.title.clone());
                                tn.relevance_score = compute_discovery_relevance(
                                    tn.in_library_citations,
                                    tn.cites_library_count,
                                    tn.cited_by_count,
                                    tn.year,
                                );
                            }
                            if let Some(sn) = nodes_map.get_mut(&p.paper_id) {
                                sn.cites_library_count += 1;
                                sn.cites_library_titles.push(tgt_p.title.clone());
                                sn.relevance_score = compute_discovery_relevance(
                                    sn.in_library_citations,
                                    sn.cites_library_count,
                                    sn.cited_by_count,
                                    sn.year,
                                );
                            }
                        }
                    }
                } else if query.mode == "discovery" {
                    let seen_set = ext_citer_seen.entry(ref_oa.clone()).or_default();
                    if seen_set.insert(p.paper_id.clone()) {
                        ext_citers
                            .entry(ref_oa.clone())
                            .or_default()
                            .push((p.paper_id.clone(), p.title.clone()));
                    }
                }
            }
        }

        if query.mode == "discovery" && (!ext_citers.is_empty() || !oa_to_lib.is_empty()) {
            let eff_dir = normalize_discovery_direction(&query.discovery_direction);
            let want_backward = eff_dir != "citing";
            let want_forward = eff_dir != "cited";
            let eff_min = query.min_shared.max(1);
            let max_disc = if query.max_discovered == 0 {
                30
            } else {
                query.max_discovered.min(1000)
            };

            let compute_cites_lib = |ew: &CachedWork| -> Vec<(String, String)> {
                let mut out: Vec<(String, String)> = Vec::new();
                let mut seen_pids: HashSet<&str> = HashSet::new();
                for ref_oa in &ew.referenced_works {
                    if let Some(&tgt_p) = oa_to_lib.get(ref_oa) {
                        if seen_pids.insert(tgt_p.paper_id.as_str()) {
                            out.push((tgt_p.paper_id.clone(), tgt_p.title.clone()));
                        }
                    }
                }
                out
            };

            // 1. Forward-citing discovery (newer works citing papers in scope_papers)
            let forward_works: HashMap<String, CachedWork> =
                if want_forward && !oa_to_lib.is_empty() {
                    let scope_oa_ids: Vec<String> = oa_to_lib.keys().cloned().collect();
                    batch_fetch_forward_citing_library(&conn, &scope_oa_ids, query.offline_only)
                } else {
                    HashMap::new()
                };

            let forward_has_min = if want_forward {
                forward_works.values().any(|ew| {
                    if ew.title.is_empty() || all_oa_to_lib.contains_key(&ew.openalex_id) {
                        return false;
                    }
                    let doi_low = ew.doi.as_deref().map(clean_doi_lower).unwrap_or_default();
                    if !doi_low.is_empty() && lib_by_doi.contains_key(&doi_low) {
                        return false;
                    }
                    let in_lib = ext_citers
                        .get(&ew.openalex_id)
                        .map(|v| v.len())
                        .unwrap_or(0);
                    let cites_lib = compute_cites_lib(ew).len();
                    let dir_links = match eff_dir {
                        "citing" => cites_lib,
                        "cited" => in_lib,
                        _ => in_lib + cites_lib,
                    };
                    dir_links >= eff_min
                })
            } else {
                false
            };

            // 2. Backward-cited discovery (foundational works cited by scope_papers)
            let mut candidate_works: HashMap<String, CachedWork> = forward_works;
            let mut attempted_back_ids: HashSet<String> = HashSet::new();
            let mut back_all_pool: Vec<(String, usize)> = Vec::new();
            let mut unfetched_back_ge_min = 0usize;
            let mut unfetched_back_ge_1 = 0usize;

            if want_backward && !ext_citers.is_empty() {
                let mut back_primary: Vec<(String, usize)> = Vec::new();
                for (oa_id, citers) in &ext_citers {
                    if all_oa_to_lib.contains_key(oa_id) || candidate_works.contains_key(oa_id) {
                        continue;
                    }
                    let cnt = citers.len();
                    if cnt >= eff_min {
                        back_primary.push((oa_id.clone(), cnt));
                    }
                    if cnt >= 1 {
                        back_all_pool.push((oa_id.clone(), cnt));
                    }
                }
                back_primary.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
                back_all_pool.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

                let use_fallback_pool = back_primary.is_empty()
                    && eff_min > 1
                    && (!forward_has_min || eff_dir == "cited");
                let selected_pool = if use_fallback_pool {
                    &back_all_pool
                } else {
                    &back_primary
                };

                let fetch_buffer = selected_pool
                    .len()
                    .min((max_disc + max_disc.min(50)).max(50));
                let top_back_ids: Vec<String> = selected_pool
                    .iter()
                    .take(fetch_buffer)
                    .map(|(id, _)| id.clone())
                    .collect();
                for id in &top_back_ids {
                    attempted_back_ids.insert(id.clone());
                }
                for (_, cnt) in selected_pool.iter().skip(fetch_buffer) {
                    if *cnt >= eff_min {
                        unfetched_back_ge_min += 1;
                    }
                    if *cnt >= 1 {
                        unfetched_back_ge_1 += 1;
                    }
                }
                if !top_back_ids.is_empty() {
                    let back_works =
                        batch_fetch_openalex_by_ids(&conn, &top_back_ids, query.offline_only);
                    for (id, w) in back_works {
                        candidate_works.entry(id).or_insert(w);
                    }
                }
            }

            struct DiscoveryCandidate {
                work: CachedWork,
                cited_by_lib: Vec<(String, String)>,
                cites_lib: Vec<(String, String)>,
                in_lib_citations: usize,
                cites_lib_count: usize,
                total_links: usize,
                dir_links: usize,
                relevance_score: f64,
            }

            let build_candidates = |works_map: HashMap<String, CachedWork>| -> Vec<DiscoveryCandidate> {
                let mut out: Vec<DiscoveryCandidate> = Vec::new();
                for ew in works_map.into_values() {
                    if ew.openalex_id.is_empty() || ew.title.is_empty() {
                        continue;
                    }
                    if all_oa_to_lib.contains_key(&ew.openalex_id) {
                        continue;
                    }
                    let doi_low = ew.doi.as_deref().map(clean_doi_lower).unwrap_or_default();
                    if !doi_low.is_empty() && lib_by_doi.contains_key(&doi_low) {
                        continue;
                    }

                    let cited_by_lib = ext_citers
                        .get(&ew.openalex_id)
                        .cloned()
                        .unwrap_or_default();
                    let cites_lib = compute_cites_lib(&ew);
                    let in_lib_citations = cited_by_lib.len();
                    let cites_lib_count = cites_lib.len();
                    let total_links = in_lib_citations + cites_lib_count;
                    let dir_links = match eff_dir {
                        "cited" => in_lib_citations,
                        "citing" => cites_lib_count,
                        _ => total_links,
                    };
                    if dir_links == 0 {
                        continue;
                    }
                    let relevance_score = compute_discovery_relevance(
                        in_lib_citations,
                        cites_lib_count,
                        ew.cited_by_count,
                        ew.year,
                    );
                    out.push(DiscoveryCandidate {
                        work: ew,
                        cited_by_lib,
                        cites_lib,
                        in_lib_citations,
                        cites_lib_count,
                        total_links,
                        dir_links,
                        relevance_score,
                    });
                }
                out
            };

            let mut candidates = build_candidates(candidate_works);
            let mut has_meeting_min = candidates.iter().any(|c| c.dir_links >= eff_min);

            // If primary backward candidates weren't present in cache/OpenAlex and nothing met eff_min,
            // fall back to >= 1 backward pool before finalizing.
            if !has_meeting_min && eff_min > 1 && want_backward && !back_all_pool.is_empty() {
                let remaining_fallback: Vec<String> = back_all_pool
                    .iter()
                    .filter(|(id, _)| !attempted_back_ids.contains(id))
                    .take((max_disc + max_disc.min(50)).max(50))
                    .map(|(id, _)| id.clone())
                    .collect();
                if !remaining_fallback.is_empty() {
                    let extra_works = batch_fetch_openalex_by_ids(
                        &conn,
                        &remaining_fallback,
                        query.offline_only,
                    );
                    let extra_cands = build_candidates(extra_works);
                    candidates.extend(extra_cands);
                    has_meeting_min = candidates.iter().any(|c| c.dir_links >= eff_min);
                }
            }

            if has_meeting_min {
                candidates.retain(|c| c.dir_links >= eff_min);
                stats.total_discovered_available = candidates.len() + unfetched_back_ge_min;
            } else {
                stats.total_discovered_available = candidates.len() + unfetched_back_ge_1;
            }

            candidates.sort_by(|a, b| {
                b.relevance_score
                    .total_cmp(&a.relevance_score)
                    .then_with(|| b.total_links.cmp(&a.total_links))
                    .then_with(|| b.work.cited_by_count.cmp(&a.work.cited_by_count))
                    .then_with(|| a.work.openalex_id.cmp(&b.work.openalex_id))
            });

            let mut added_disc = 0usize;
            for cand in candidates {
                if added_disc >= max_disc {
                    break;
                }
                let cited_by_titles: Vec<String> = cand
                    .cited_by_lib
                    .iter()
                    .map(|(_, t)| t.clone())
                    .collect();
                let cites_titles: Vec<String> = cand
                    .cites_lib
                    .iter()
                    .map(|(_, t)| t.clone())
                    .collect();
                let role = if cand.in_lib_citations == 0 && cand.cites_lib_count > 0 {
                    "citing"
                } else {
                    "discovered"
                };
                let mut node = make_ext_node(
                    &cand.work,
                    role,
                    Some(&cited_by_titles),
                    Some(&cites_titles),
                    &lib_to_oa,
                );
                node.in_library_citations = cand.in_lib_citations;
                node.cited_by_library_titles = dedup_preserve(&cited_by_titles);
                node.cites_library_count = cand.cites_lib_count;
                node.cites_library_titles = dedup_preserve(&cites_titles);
                node.relevance_score = cand.relevance_score;

                let nid = node.id.clone();
                insert_node(&mut nodes_map, &mut node_order, node);
                for (lib_pid, _) in &cand.cited_by_lib {
                    add_edge(lib_pid, &nid, "discovery");
                }
                for (lib_pid, _) in &cand.cites_lib {
                    add_edge(&nid, lib_pid, "citing");
                }
                added_disc += 1;
            }
        }
    }

    let nodes: Vec<CitationGraphNode> = node_order
        .into_iter()
        .filter_map(|id| nodes_map.remove(&id))
        .collect();
    stats.library_nodes = nodes.iter().filter(|n| n.in_library).count();
    stats.discovered_nodes = nodes.iter().filter(|n| !n.in_library).count();
    stats.edges = edges.len();
    stats.unverified_without_doi = scope_papers
        .iter()
        .filter(|p| p.doi.as_deref().is_none_or(|d| d.trim().is_empty()))
        .count();

    Ok(CitationGraphResponse {
        mode: query.mode.clone(),
        nodes,
        edges,
        stats,
    })
}

// ---------------------------------------------------------------------------
// Native deterministic graph layout algorithms (CitationGraphView.tsx parity)
// ---------------------------------------------------------------------------

const WORLD_W: f32 = 1280.0;
const WORLD_H: f32 = 740.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NodePos {
    pub x: f32,
    pub y: f32,
    pub r: f32,
}

pub fn compute_node_radius(node: &CitationGraphNode, size_by: &str) -> f32 {
    let base = match size_by {
        "library" => {
            let c = (node.in_library_citations + node.cites_library_count) as f32;
            (4.2 + c.sqrt() * 8.5).clamp(4.2, 40.0)
        }
        "relevance" => {
            let rel = if node.relevance_score.is_finite() {
                node.relevance_score.max(0.0) as f32
            } else {
                0.0
            };
            (4.2 + (rel + 1.0).ln() * 5.2).clamp(4.2, 40.0)
        }
        _ => {
            let gc = node.cited_by_count.max(0) as f32;
            let t = ((gc + 1.0).log10() / 4.5).clamp(0.0, 1.0);
            (4.2 + t.powf(1.25) * 35.8).clamp(4.2, 40.0)
        }
    };
    if node.role == "seed" {
        (base + 3.0).clamp(24.0, 42.0)
    } else {
        base
    }
}

/// Chronological Timeline Layout with compressed monotone year spacing, compact deterministic
/// beeswarm/multi-column horizontal packing within `±0.44 * col_spacing`, Ego seed anchoring,
/// and 2D circle collision relaxation.
/// Returns `(positions, year_ticks, (world_w, world_h))`.
pub fn compute_timeline_layout(
    nodes: &[CitationGraphNode],
    size_by: &str,
) -> (HashMap<String, NodePos>, Vec<(i32, f32)>, (f32, f32)) {
    if nodes.is_empty() {
        return (HashMap::new(), Vec::new(), (WORLD_W, WORLD_H));
    }

    let seed_node = nodes.iter().find(|n| n.role == "seed");
    let is_ego = seed_node.is_some();

    let fallback_year = nodes
        .iter()
        .filter_map(|n| n.year)
        .filter(|&y| y > 1950)
        .max()
        .unwrap_or_else(|| Utc::now().year());

    let node_year = |nd: &CitationGraphNode| -> i32 {
        nd.year.filter(|&y| y > 1950).unwrap_or(fallback_year)
    };

    let mut count_by_year: BTreeMap<i32, usize> = BTreeMap::new();
    for nd in nodes {
        *count_by_year.entry(node_year(nd)).or_insert(0) += 1;
    }
    let unique_years: Vec<i32> = count_by_year.keys().copied().collect();

    let target_w = WORLD_W.max(
        unique_years.len() as f32 * 105.0 + (nodes.len() as f32 * 4.5).min(2600.0),
    );
    let pad_l = 90.0f32;
    let pad_r = 110.0f32;
    let usable_w = target_w - pad_l - pad_r;

    let mut year_to_x: HashMap<i32, f32> = HashMap::with_capacity(unique_years.len());
    if unique_years.len() == 1 {
        year_to_x.insert(unique_years[0], pad_l + usable_w * 0.5);
    } else {
        let mut cum_w: Vec<f32> = Vec::with_capacity(unique_years.len());
        cum_w.push(0.0);
        for i in 1..unique_years.len() {
            let dy = (unique_years[i] - unique_years[i - 1]).max(1) as f32;
            let c_prev = count_by_year[&unique_years[i - 1]] as f32;
            let c_cur = count_by_year[&unique_years[i]] as f32;
            let density = c_prev.sqrt() + c_cur.sqrt();
            let seg_weight = dy.powf(0.48) + 0.55 * density;
            cum_w.push(*cum_w.last().unwrap() + seg_weight);
        }
        let total_w = cum_w.last().copied().unwrap_or(1.0).max(1e-4);
        for (idx, &yr) in unique_years.iter().enumerate() {
            year_to_x.insert(yr, pad_l + (cum_w[idx] / total_w) * usable_w);
        }
    }

    // Per-year horizontal column spacing (nearest neighboring year distance)
    let mut year_col_spacing: HashMap<i32, f32> = HashMap::with_capacity(unique_years.len());
    if unique_years.len() == 1 {
        year_col_spacing.insert(unique_years[0], (usable_w * 0.72).clamp(160.0, 420.0));
    } else {
        for (idx, &yr) in unique_years.iter().enumerate() {
            let x = year_to_x[&yr];
            let left_gap = if idx > 0 {
                (x - year_to_x[&unique_years[idx - 1]]).abs()
            } else {
                f32::INFINITY
            };
            let right_gap = if idx + 1 < unique_years.len() {
                (year_to_x[&unique_years[idx + 1]] - x).abs()
            } else {
                f32::INFINITY
            };
            let spacing = left_gap.min(right_gap);
            year_col_spacing.insert(
                yr,
                if spacing.is_finite() { spacing } else { 140.0 },
            );
        }
    }

    struct Group<'a> {
        base_x: f32,
        col_spacing: f32,
        items: Vec<&'a CitationGraphNode>,
    }

    let seed_yr = seed_node.map(node_year);
    let mut groups: BTreeMap<String, Group<'_>> = BTreeMap::new();

    for nd in nodes {
        let yr = node_year(nd);
        let mut x = year_to_x
            .get(&yr)
            .copied()
            .unwrap_or(pad_l + usable_w * 0.5);
        let mut key = yr.to_string();

        if is_ego {
            if let Some(syr) = seed_yr {
                if nd.role == "seed" {
                    key = format!("{yr}_seed");
                } else if nd.role == "citing" && yr <= syr {
                    x += 92.0;
                    key = format!("{yr}_citing");
                } else if nd.role == "prior" && yr >= syr {
                    x -= 92.0;
                    key = format!("{yr}_prior");
                } else if nd.role == "citing" {
                    let seed_x = year_to_x.get(&syr).copied().unwrap_or(x);
                    if x - seed_x < 92.0 {
                        x = seed_x + 92.0;
                    }
                    key = format!("{yr}_citing");
                }
            }
        }

        let sp = year_col_spacing.get(&yr).copied().unwrap_or(140.0);
        groups
            .entry(key)
            .or_insert_with(|| Group {
                base_x: x,
                col_spacing: sp,
                items: Vec::new(),
            })
            .items
            .push(nd);
    }

    if is_ego && groups.len() > 1 {
        let all_xs: Vec<f32> = groups.values().map(|g| g.base_x).collect();
        for g in groups.values_mut() {
            let mut min_gap = g.col_spacing;
            for &ox in &all_xs {
                let d = (g.base_x - ox).abs();
                if d >= 24.0 && d < min_gap {
                    min_gap = d;
                }
            }
            g.col_spacing = min_gap;
        }
    }

    // Choose compact deterministic multi-column count staying strictly within ±0.44 * col_spacing
    let choose_sub_cols = |g: &Group<'_>| -> (usize, f32, f32) {
        let m = g.items.len();
        let max_dx = (0.44 * g.col_spacing).max(0.0);
        if m <= 2 || max_dx < 16.0 {
            return (1, 0.0, max_dx);
        }
        let avg_r = g
            .items
            .iter()
            .map(|nd| compute_node_radius(nd, size_by))
            .sum::<f32>()
            / (m as f32);
        let pitch_x = (avg_r * 2.0 + 12.0).clamp(22.0, 78.0);
        let max_fit_cols = ((2.0 * max_dx / pitch_x).floor() as usize + 1).clamp(1, 7);
        let desired_cols = if m <= 4 {
            2
        } else {
            ((m as f32 / 3.0).sqrt().ceil() as usize).clamp(2, 7)
        };
        let sub_cols = desired_cols.min(max_fit_cols).max(1);
        let span = (((sub_cols - 1) as f32) * pitch_x).min(2.0 * max_dx);
        let step_x = if sub_cols > 1 {
            span / ((sub_cols - 1) as f32)
        } else {
            0.0
        };
        (sub_cols, step_x, max_dx)
    };

    let max_rows = groups
        .values()
        .map(|g| {
            let (cols, _, _) = choose_sub_cols(g);
            g.items.len().div_ceil(cols.max(1))
        })
        .max()
        .unwrap_or(1);
    let world_h = WORLD_H.max(((max_rows as f32) * 58.0 + 200.0).min(3600.0));
    let mid_y = world_h * 0.5;

    struct Pt {
        id: String,
        x: f32,
        y: f32,
        min_x: f32,
        max_x: f32,
        r: f32,
        locked: bool,
    }

    let mut pts: Vec<Pt> = Vec::with_capacity(nodes.len());

    for mut g in groups.into_values() {
        g.items.sort_by(|a, b| {
            let a_seed = a.role == "seed";
            let b_seed = b.role == "seed";
            if a_seed != b_seed {
                return b_seed.cmp(&a_seed);
            }
            let prominence = |n: &CitationGraphNode| -> f32 {
                (if n.in_library { 500.0 } else { 0.0 })
                    + ((n.in_library_citations + n.cites_library_count) as f32) * 80.0
                    + (n.relevance_score as f32) * 5.0
                    + ((n.cited_by_count.max(0) as f32) + 1.0).log10() * 20.0
            };
            prominence(b)
                .total_cmp(&prominence(a))
                .then_with(|| a.id.cmp(&b.id))
        });

        let (sub_cols, step_x, max_dx) = choose_sub_cols(&g);
        let min_x = g.base_x - max_dx;
        let max_x = g.base_x + max_dx;

        let mut col_offsets: Vec<f32> = if sub_cols <= 1 {
            vec![0.0]
        } else {
            let half = 0.5 * step_x * ((sub_cols - 1) as f32);
            (0..sub_cols)
                .map(|c| (-half + (c as f32) * step_x).clamp(-max_dx, max_dx))
                .collect()
        };
        col_offsets.sort_by(|a, b| a.abs().total_cmp(&b.abs()).then_with(|| a.total_cmp(b)));

        let m = g.items.len();
        let rows_total = m.div_ceil(sub_cols.max(1));
        let avg_r = g
            .items
            .iter()
            .map(|nd| compute_node_radius(nd, size_by))
            .sum::<f32>()
            / (m.max(1) as f32);
        let min_step_y = (avg_r * 2.0 + 18.0).clamp(30.0, 96.0);
        let step_y = ((world_h - 140.0) / (rows_total.max(2) as f32)).clamp(min_step_y, 116.0);

        for (idx, nd) in g.items.into_iter().enumerate() {
            let r = compute_node_radius(nd, size_by);
            if nd.role == "seed" {
                pts.push(Pt {
                    id: nd.id.clone(),
                    x: g.base_x,
                    y: mid_y,
                    min_x: g.base_x,
                    max_x: g.base_x,
                    r,
                    locked: true,
                });
                continue;
            }

            let row = idx / sub_cols;
            let col_rank = idx % sub_cols;
            let dx = col_offsets[col_rank];

            let slot: f32 = if rows_total % 2 == 1 && !(is_ego && nd.role == "citing") {
                if row == 0 {
                    0.0
                } else {
                    let rank = row.div_ceil(2) as f32;
                    if row % 2 == 1 { -rank } else { rank }
                }
            } else {
                let rank = (row / 2) as f32 + 0.5;
                if row % 2 == 0 { -rank } else { rank }
            };

            let hex_dy = if sub_cols > 1 && col_rank % 2 == 1 {
                if slot >= 0.0 {
                    step_y * 0.24
                } else {
                    -step_y * 0.24
                }
            } else {
                0.0
            };

            pts.push(Pt {
                id: nd.id.clone(),
                x: (g.base_x + dx).clamp(min_x, max_x),
                y: mid_y + slot * step_y + hex_dy,
                min_x,
                max_x,
                r,
                locked: false,
            });
        }
    }

    // Sweep-sorted 2D circle collision relaxation (keeping each node within ±0.44 * col_spacing)
    let n_pts = pts.len();
    let relax_steps = if n_pts > 180 { 24 } else { 40 };
    let pad = if n_pts > 180 { 12.0 } else { 18.0 };

    for _ in 0..relax_steps {
        pts.sort_by(|a, b| a.x.total_cmp(&b.x).then_with(|| a.id.cmp(&b.id)));
        for i in 0..n_pts {
            for j in (i + 1)..n_pts {
                if pts[j].x - pts[i].x >= 105.0 {
                    break;
                }
                let dx = pts[i].x - pts[j].x;
                let dy = pts[i].y - pts[j].y;
                let min_dist = pts[i].r + pts[j].r + pad;
                let dist_sq = dx * dx + dy * dy;
                if dist_sq < min_dist * min_dist {
                    let dist = dist_sq.sqrt();
                    let overlap = min_dist - dist;
                    let (ux, uy) = if dist > 1e-4 {
                        (dx / dist, dy / dist)
                    } else {
                        (0.0, if i % 2 == 0 { 1.0 } else { -1.0 })
                    };
                    let push_x = overlap * 0.22 * ux;
                    let push_y = overlap * 0.36 * uy;
                    if !pts[i].locked {
                        pts[i].x = (pts[i].x + push_x).clamp(pts[i].min_x, pts[i].max_x);
                        pts[i].y += push_y;
                    }
                    if !pts[j].locked {
                        pts[j].x = (pts[j].x - push_x).clamp(pts[j].min_x, pts[j].max_x);
                        pts[j].y -= push_y;
                    }
                }
            }
        }
    }

    let mut positions = HashMap::with_capacity(n_pts);
    for p in pts {
        positions.insert(
            p.id,
            NodePos {
                x: p.x,
                y: p.y,
                r: p.r,
            },
        );
    }

    let ticks: Vec<(i32, f32)> = unique_years
        .into_iter()
        .map(|yr| (yr, year_to_x.get(&yr).copied().unwrap_or(pad_l)))
        .collect();

    (positions, ticks, (target_w, world_h))
}

/// Deterministic Force-Directed Cluster layout with community-seeded initialization (Ego mode)
/// and Spatial-Grid Multipole repulsion for large graphs (> 260 nodes, 1,000+ nodes in <30ms).
/// Returns `(positions, (world_w, world_h))`.
pub fn compute_force_layout(
    nodes: &[CitationGraphNode],
    edges: &[CitationGraphEdge],
    size_by: &str,
    mode: &str,
) -> (HashMap<String, NodePos>, (f32, f32)) {
    let n = nodes.len();
    if n == 0 {
        return (HashMap::new(), (WORLD_W, WORLD_H));
    }

    let mut sorted: Vec<&CitationGraphNode> = nodes.iter().collect();
    sorted.sort_by(|a, b| {
        a.year
            .unwrap_or(2020)
            .cmp(&b.year.unwrap_or(2020))
            .then_with(|| a.id.cmp(&b.id))
    });

    let id_to_idx: HashMap<&str, usize> = sorted
        .iter()
        .enumerate()
        .map(|(i, nd)| (nd.id.as_str(), i))
        .collect();

    let scale = if n > 90 {
        (1.0 + (n - 90) as f32 / 185.0).min(3.4)
    } else {
        1.0
    };
    let world_w = WORLD_W * scale;
    let world_h = WORLD_H * scale;
    let cx = world_w * 0.5;
    let cy = world_h * 0.5;
    let init_r = world_w.min(world_h) * if n > 45 { 0.42 } else { 0.34 };

    let is_seed: Vec<bool> = sorted.iter().map(|nd| nd.role == "seed").collect();
    let radii: Vec<f32> = sorted
        .iter()
        .map(|nd| compute_node_radius(nd, size_by))
        .collect();

    // Build inter-paper cross-citation graph and co-citation virtual links for Ego mode
    let mut cross_adj: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); n];
    let mut cross_deg: Vec<usize> = vec![0; n];
    let mut direct_pairs: HashSet<(usize, usize)> = HashSet::new();
    let mut virtual_links: Vec<(usize, usize, f32)> = Vec::new();

    if mode == "ego" {
        for e in edges {
            if e.kind != "cites" {
                continue;
            }
            let (Some(&si), Some(&ti)) = (
                id_to_idx.get(e.source.as_str()),
                id_to_idx.get(e.target.as_str()),
            ) else {
                continue;
            };
            if si == ti || is_seed[si] || is_seed[ti] {
                continue;
            }
            cross_adj[si].insert(ti);
            cross_adj[ti].insert(si);
            let pk = if si < ti { (si, ti) } else { (ti, si) };
            direct_pairs.insert(pk);
        }
        for i in 0..n {
            cross_deg[i] = cross_adj[i].len();
        }

        let mut shared_counts: HashMap<(usize, usize), usize> = HashMap::new();
        for i in 0..n {
            if is_seed[i] {
                continue;
            }
            let nbrs: Vec<usize> = cross_adj[i].iter().copied().collect();
            if nbrs.len() < 2 || nbrs.len() > 42 {
                continue;
            }
            for a_i in 0..nbrs.len() {
                for b_i in (a_i + 1)..nbrs.len() {
                    let a = nbrs[a_i];
                    let b = nbrs[b_i];
                    let pk = if a < b { (a, b) } else { (b, a) };
                    if direct_pairs.contains(&pk) {
                        continue;
                    }
                    *shared_counts.entry(pk).or_insert(0) += 1;
                }
            }
        }

        let mut per_node_cands: Vec<Vec<(usize, f32)>> = vec![Vec::new(); n];
        for ((a, b), cnt) in shared_counts {
            if cnt < 2 {
                continue;
            }
            let da = cross_deg[a].max(1) as f32;
            let db = cross_deg[b].max(1) as f32;
            let w = (cnt as f32) / (da * db).sqrt();
            if w < 0.2 {
                continue;
            }
            per_node_cands[a].push((b, w));
            per_node_cands[b].push((a, w));
        }

        let mut added_virtual: HashSet<(usize, usize)> = HashSet::new();
        for (a, list) in per_node_cands.iter_mut().enumerate() {
            list.sort_by(|x, y| {
                y.1.total_cmp(&x.1)
                    .then_with(|| sorted[x.0].id.cmp(&sorted[y.0].id))
            });
            for &(other, w) in list.iter().take(4) {
                let pk = if a < other { (a, other) } else { (other, a) };
                if added_virtual.insert(pk) {
                    virtual_links.push((a, other, w.min(1.0)));
                }
            }
        }
    }

    #[derive(Clone, Copy)]
    struct SimNode {
        x: f32,
        y: f32,
        vx: f32,
        vy: f32,
        r: f32,
    }

    let mut pos_arr: Vec<SimNode> = (0..n)
        .map(|i| SimNode {
            x: cx,
            y: cy,
            vx: 0.0,
            vy: 0.0,
            r: radii[i],
        })
        .collect();

    if mode == "ego" {
        let mut label_of: Vec<usize> = (0..n).collect();
        let mut non_seed_connected: Vec<usize> = Vec::new();
        let mut non_seed_isolated: Vec<usize> = Vec::new();
        for i in 0..n {
            if is_seed[i] {
                continue;
            }
            if cross_deg[i] > 0 {
                non_seed_connected.push(i);
            } else {
                non_seed_isolated.push(i);
            }
        }

        // 8 deterministic passes of degree-weighted label propagation
        for _ in 0..8 {
            let mut changed = false;
            for &i in &non_seed_connected {
                if cross_adj[i].is_empty() {
                    continue;
                }
                let mut scores: HashMap<usize, f32> = HashMap::new();
                for &nb in &cross_adj[i] {
                    let lb = label_of[nb];
                    let w = 1.0 / (cross_deg[nb].max(1) as f32).powf(0.35);
                    *scores.entry(lb).or_insert(0.0) += w;
                }
                let mut best_lbl = label_of[i];
                let mut best_score = -1.0f32;
                for (lb, sc) in scores {
                    if sc > best_score + 1e-6
                        || ((sc - best_score).abs() <= 1e-6
                            && sorted[lb].id < sorted[best_lbl].id)
                    {
                        best_score = sc;
                        best_lbl = lb;
                    }
                }
                if best_lbl != label_of[i] {
                    label_of[i] = best_lbl;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }

        let mut comm_groups: HashMap<usize, Vec<usize>> = HashMap::new();
        for &i in &non_seed_connected {
            comm_groups.entry(label_of[i]).or_default().push(i);
        }
        let mut ordered_comms: Vec<Vec<usize>> = comm_groups.into_values().collect();
        ordered_comms.sort_by(|a, b| {
            b.len()
                .cmp(&a.len())
                .then_with(|| sorted[a[0]].id.cmp(&sorted[b[0]].id))
        });

        let total_conn = non_seed_connected.len().max(1) as f32;
        let mut ang_cursor = -PI * 0.75;
        for mut grp in ordered_comms {
            let wedge = (grp.len() as f32 / total_conn) * PI * 2.0;
            let center_ang = ang_cursor + wedge * 0.5;
            grp.sort_by(|&a, &b| {
                cross_deg[b]
                    .cmp(&cross_deg[a])
                    .then_with(|| sorted[a].id.cmp(&sorted[b].id))
            });
            let comm_dist = init_r * if grp.len() >= 6 { 0.58 } else { 0.72 };
            let comm_cx = cx + center_ang.cos() * comm_dist;
            let comm_cy = cy + center_ang.sin() * comm_dist;
            let local_spread = (32.0 + (grp.len() as f32).sqrt() * 26.0).min(130.0);
            let gl = grp.len();
            for (idx, &ni) in grp.iter().enumerate() {
                let a = (idx as f32 / (gl.max(1) as f32)) * PI * 2.0 + center_ang;
                let rad = if gl == 1 {
                    0.0
                } else {
                    local_spread * (0.35 + 0.65 * (((idx as f32) + 0.5) / (gl as f32)).sqrt())
                };
                pos_arr[ni].x = comm_cx + a.cos() * rad;
                pos_arr[ni].y = comm_cy + a.sin() * rad;
            }
            ang_cursor += wedge;
        }

        let iso_len = non_seed_isolated.len().max(1) as f32;
        for (idx, &ni) in non_seed_isolated.iter().enumerate() {
            let ang = (idx as f32 / iso_len) * PI * 2.0 - PI * 0.5;
            let ring = init_r * (1.06 + (idx % 2) as f32 * 0.12);
            pos_arr[ni].x = cx + ang.cos() * ring;
            pos_arr[ni].y = cy + ang.sin() * ring;
        }
    } else {
        for (i, nd) in sorted.iter().enumerate() {
            let ang = (i as f32 / (n.max(1) as f32)) * PI * 2.0;
            let rad = if nd.in_library {
                init_r * 0.72
            } else {
                init_r * 1.05
            };
            pos_arr[i].x = cx + ang.cos() * rad;
            pos_arr[i].y = cy + ang.sin() * rad;
        }
    }

    let k = ((world_w * world_h) / (n.max(4) as f32)).sqrt()
        * if mode == "ego" { 0.58 } else { 0.68 };
    let use_grid_repulsion = n > 260;
    let iters: usize = if n <= 100 {
        (n * 2).clamp(95, 150)
    } else if n <= 180 {
        110
    } else if use_grid_repulsion {
        68
    } else {
        ((17500.0 / n as f32).round() as usize).max(60)
    };

    let rep_scale = if mode == "ego" { 0.085 } else { 0.13 };
    let k2_rep = k * k * rep_scale;
    let pad_sep = if n > 160 { 28.0 } else { 38.0 };

    #[derive(Clone, Copy)]
    enum EdgeKindTag {
        Internal,
        Cites,
        Other,
    }
    struct EdgePair {
        s: usize,
        t: usize,
        kind: EdgeKindTag,
        cites_stiff: f32,
        other_isolated: bool,
    }

    let edge_pairs: Vec<EdgePair> = edges
        .iter()
        .filter_map(|e| {
            let &s = id_to_idx.get(e.source.as_str())?;
            let &t = id_to_idx.get(e.target.as_str())?;
            let deg_min = cross_deg[s].min(cross_deg[t]).max(1) as f32;
            let other_idx = if is_seed[s] { t } else { s };
            let kind = match e.kind.as_str() {
                "internal" => EdgeKindTag::Internal,
                "cites" => EdgeKindTag::Cites,
                _ => EdgeKindTag::Other,
            };
            Some(EdgePair {
                s,
                t,
                kind,
                cites_stiff: 20.0 / deg_min.powf(0.3),
                other_isolated: cross_deg[other_idx] == 0,
            })
        })
        .collect();

    struct GridCell {
        gx: i32,
        gy: i32,
        sx: f32,
        sy: f32,
        items: Vec<usize>,
    }

    for step in 0..iters {
        let temp = (1.0 - (step as f32 / iters as f32)) * 28.0 + 1.4;

        // 1. Pairwise or Spatial-Grid Multipole repulsion
        if !use_grid_repulsion {
            for i in 0..n {
                let ax = pos_arr[i].x;
                let ay = pos_arr[i].y;
                let ar = pos_arr[i].r;
                for j in (i + 1)..n {
                    let mut dx = ax - pos_arr[j].x;
                    let mut dy = ay - pos_arr[j].y;
                    let mut dist = (dx * dx + dy * dy).sqrt();
                    if dist < 0.01 {
                        dx = if i % 2 == 0 { 0.6 } else { -0.6 };
                        dy = if j % 2 == 0 { 0.6 } else { -0.6 };
                        dist = 0.85;
                    }
                    let min_sep = ar + pos_arr[j].r + pad_sep;
                    let mut rep = k2_rep / dist.max(24.0);
                    if dist < min_sep {
                        rep += (min_sep - dist) * 0.42;
                    }
                    let inv = rep / dist;
                    let fx = dx * inv;
                    let fy = dy * inv;
                    pos_arr[i].vx += fx;
                    pos_arr[i].vy += fy;
                    pos_arr[j].vx -= fx;
                    pos_arr[j].vy -= fy;
                }
            }
        } else {
            let cell_size = (k * 1.55).max(130.0);
            let mut grid: BTreeMap<(i32, i32), GridCell> = BTreeMap::new();
            for (i, p) in pos_arr.iter().enumerate() {
                let gx = (p.x / cell_size).floor() as i32;
                let gy = (p.y / cell_size).floor() as i32;
                let cell = grid.entry((gx, gy)).or_insert_with(|| GridCell {
                    gx,
                    gy,
                    sx: 0.0,
                    sy: 0.0,
                    items: Vec::new(),
                });
                cell.sx += p.x;
                cell.sy += p.y;
                cell.items.push(i);
            }
            let cells: Vec<GridCell> = grid.into_values().collect();
            for ci in 0..cells.len() {
                let cell_a = &cells[ci];
                let items_a = &cell_a.items;
                // Exact within same cell
                for ii in 0..items_a.len() {
                    let i = items_a[ii];
                    let ax = pos_arr[i].x;
                    let ay = pos_arr[i].y;
                    let ar = pos_arr[i].r;
                    for &j in &items_a[(ii + 1)..] {
                        let mut dx = ax - pos_arr[j].x;
                        let mut dy = ay - pos_arr[j].y;
                        let mut dist = (dx * dx + dy * dy).sqrt();
                        if dist < 0.01 {
                            dx = if i % 2 == 0 { 0.6 } else { -0.6 };
                            dy = if j % 2 == 0 { 0.6 } else { -0.6 };
                            dist = 0.85;
                        }
                        let min_sep = ar + pos_arr[j].r + pad_sep;
                        let mut rep = k2_rep / dist.max(24.0);
                        if dist < min_sep {
                            rep += (min_sep - dist) * 0.42;
                        }
                        let inv = rep / dist;
                        pos_arr[i].vx += dx * inv;
                        pos_arr[i].vy += dy * inv;
                        pos_arr[j].vx -= dx * inv;
                        pos_arr[j].vy -= dy * inv;
                    }
                }
                let cnt_a = items_a.len() as f32;
                let ax_avg = cell_a.sx / cnt_a;
                let ay_avg = cell_a.sy / cnt_a;

                for cell_b in &cells[(ci + 1)..] {
                    let near =
                        (cell_a.gx - cell_b.gx).abs() <= 1 && (cell_a.gy - cell_b.gy).abs() <= 1;
                    let items_b = &cell_b.items;
                    if near {
                        for &i in items_a {
                            let ax = pos_arr[i].x;
                            let ay = pos_arr[i].y;
                            let ar = pos_arr[i].r;
                            for &j in items_b {
                                let mut dx = ax - pos_arr[j].x;
                                let mut dy = ay - pos_arr[j].y;
                                let mut dist = (dx * dx + dy * dy).sqrt();
                                if dist < 0.01 {
                                    dx = 0.6;
                                    dy = -0.6;
                                    dist = 0.85;
                                }
                                let min_sep = ar + pos_arr[j].r + pad_sep;
                                let mut rep = k2_rep / dist.max(24.0);
                                if dist < min_sep {
                                    rep += (min_sep - dist) * 0.42;
                                }
                                let inv = rep / dist;
                                pos_arr[i].vx += dx * inv;
                                pos_arr[i].vy += dy * inv;
                                pos_arr[j].vx -= dx * inv;
                                pos_arr[j].vy -= dy * inv;
                            }
                        }
                    } else {
                        let cnt_b = items_b.len() as f32;
                        let bx_avg = cell_b.sx / cnt_b;
                        let by_avg = cell_b.sy / cnt_b;
                        let dx = ax_avg - bx_avg;
                        let dy = ay_avg - by_avg;
                        let dist = (dx * dx + dy * dy).sqrt().max(1.0);
                        let base = k2_rep / dist;
                        let inv_a = (base * cnt_b) / dist;
                        let inv_b = (base * cnt_a) / dist;
                        let fx_a = dx * inv_a;
                        let fy_a = dy * inv_a;
                        let fx_b = -dx * inv_b;
                        let fy_b = -dy * inv_b;
                        for &i in items_a {
                            pos_arr[i].vx += fx_a;
                            pos_arr[i].vy += fy_a;
                        }
                        for &j in items_b {
                            pos_arr[j].vx += fx_b;
                            pos_arr[j].vy += fy_b;
                        }
                    }
                }
            }
        }

        // 2. Citation spring forces
        for ep in &edge_pairs {
            let dx = pos_arr[ep.t].x - pos_arr[ep.s].x;
            let dy = pos_arr[ep.t].y - pos_arr[ep.s].y;
            let dist = (dx * dx + dy * dy).sqrt().max(1.0);
            let mag = if mode == "ego" {
                match ep.kind {
                    EdgeKindTag::Cites => {
                        let ideal = 78.0f32;
                        let diff = dist - ideal;
                        if diff > 0.0 {
                            ((diff / ideal) * ep.cites_stiff).min(28.0)
                        } else {
                            (diff / ideal) * (ep.cites_stiff * 0.2)
                        }
                    }
                    _ if ep.other_isolated => {
                        let ideal = init_r * 1.02;
                        ((dist - ideal) / ideal) * 4.2
                    }
                    _ => {
                        let ideal = init_r * 0.62;
                        ((dist - ideal) / ideal) * 1.1
                    }
                }
            } else {
                let (ideal, stiff) = match ep.kind {
                    EdgeKindTag::Internal => (120.0f32, 13.0f32),
                    _ => (165.0f32, 9.5f32),
                };
                ((dist - ideal) / ideal) * stiff
            };
            let inv = mag / dist;
            let fx = dx * inv;
            let fy = dy * inv;
            pos_arr[ep.s].vx += fx;
            pos_arr[ep.s].vy += fy;
            pos_arr[ep.t].vx -= fx;
            pos_arr[ep.t].vy -= fy;
        }

        // 3. Shared-neighbor co-citation soft attraction (Ego mode)
        for &(s, t, weight) in &virtual_links {
            let dx = pos_arr[t].x - pos_arr[s].x;
            let dy = pos_arr[t].y - pos_arr[s].y;
            let dist = (dx * dx + dy * dy).sqrt().max(1.0);
            let ideal = 92.0f32;
            if dist > ideal {
                let mag = (((dist - ideal) / ideal) * 7.5 * weight).min(10.0);
                let inv = mag / dist;
                let fx = dx * inv;
                let fy = dy * inv;
                pos_arr[s].vx += fx;
                pos_arr[s].vy += fy;
                pos_arr[t].vx -= fx;
                pos_arr[t].vy -= fy;
            }
        }

        // 4. Integrate velocities with gentle centering gravity
        let gravity = if mode == "ego" { 0.012 } else { 0.02 };
        for i in 0..n {
            if is_seed[i] {
                pos_arr[i].x = cx;
                pos_arr[i].y = cy;
                pos_arr[i].vx = 0.0;
                pos_arr[i].vy = 0.0;
                continue;
            }
            pos_arr[i].vx += (cx - pos_arr[i].x) * gravity;
            pos_arr[i].vy += (cy - pos_arr[i].y) * gravity;
            let vlen = (pos_arr[i].vx * pos_arr[i].vx + pos_arr[i].vy * pos_arr[i].vy).sqrt();
            if vlen > temp {
                let s = temp / vlen;
                pos_arr[i].vx *= s;
                pos_arr[i].vy *= s;
            }
            pos_arr[i].x += pos_arr[i].vx;
            pos_arr[i].y += pos_arr[i].vy;
            pos_arr[i].vx *= 0.68;
            pos_arr[i].vy *= 0.68;
        }
    }

    let mut positions = HashMap::with_capacity(n);
    for (i, nd) in sorted.iter().enumerate() {
        positions.insert(
            nd.id.clone(),
            NodePos {
                x: pos_arr[i].x,
                y: pos_arr[i].y,
                r: pos_arr[i].r,
            },
        );
    }

    (positions, (world_w, world_h))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_paper(id: &str, title: &str, doi: &str, year: i32) -> PaperSummary {
        PaperSummary {
            paper_id: id.to_string(),
            title: title.to_string(),
            authors: "Alice Smith, Bob Jones".to_string(),
            doi: Some(doi.to_string()),
            year: Some(year),
            has_pdf: true,
            ..Default::default()
        }
    }

    fn seed_test_cache(db_path: &Path) {
        let conn = Connection::open(db_path).unwrap();
        ensure_cache_schema(&conn).unwrap();
        save_work_cache(
            &conn,
            &CachedWork {
                openalex_id: "W100".to_string(),
                doi: Some("10.1000/p1".to_string()),
                title: "Paper One".to_string(),
                authors: "Alice Smith".to_string(),
                journal: "Nature".to_string(),
                year: Some(2020),
                cited_by_count: 150,
                is_retracted: false,
                abstract_text: "Abstract one.".to_string(),
                referenced_works: vec!["W200".to_string(), "W300".to_string()],
            },
        );
        save_work_cache(
            &conn,
            &CachedWork {
                openalex_id: "W200".to_string(),
                doi: Some("10.1000/p2".to_string()),
                title: "Paper Two".to_string(),
                authors: "Bob Jones".to_string(),
                journal: "Cell".to_string(),
                year: Some(2019),
                cited_by_count: 80,
                is_retracted: false,
                abstract_text: "Abstract two.".to_string(),
                referenced_works: vec!["W300".to_string()],
            },
        );
        save_work_cache(
            &conn,
            &CachedWork {
                openalex_id: "W300".to_string(),
                doi: Some("10.1000/unread".to_string()),
                title: "Key Unread Landmark".to_string(),
                authors: "Carol Lee".to_string(),
                journal: "Science".to_string(),
                year: Some(2015),
                cited_by_count: 500,
                is_retracted: false,
                abstract_text: "Landmark work.".to_string(),
                referenced_works: vec![],
            },
        );
    }

    #[test]
    fn test_build_graph_offline_discovery_library_ego() {
        let dir = std::env::temp_dir().join(format!("lit_cg_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let db_path = dir.join("cache.db");
        let _ = std::fs::remove_file(&db_path);
        seed_test_cache(&db_path);

        let papers = vec![
            mk_paper("p1", "Paper One", "10.1000/p1", 2020),
            mk_paper("p2", "Paper Two", "10.1000/p2", 2019),
        ];

        // Discovery mode should find W300 cited by both p1 and p2
        let disc = build_citation_graph(
            &db_path,
            &papers,
            &GraphQuery {
                mode: "discovery".to_string(),
                min_shared: 2,
                max_discovered: 50,
                offline_only: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(disc.stats.library_nodes, 2);
        assert_eq!(disc.stats.discovered_nodes, 1);
        assert!(disc.edges.iter().any(|e| e.kind == "internal" && e.source == "p1" && e.target == "p2"));
        assert!(disc.edges.iter().any(|e| e.kind == "discovery" && e.target == "oa_W300"));

        // Ego mode on p1 should show p2 and W300 as prior + cross-citation p2 -> W300
        let ego = build_citation_graph(
            &db_path,
            &papers,
            &GraphQuery {
                mode: "ego".to_string(),
                seed_paper_id: Some("p1".to_string()),
                offline_only: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(ego.stats.seed_node_id.as_deref(), Some("p1"));
        assert_eq!(ego.stats.shown_prior, 2);
        assert!(ego.edges.iter().any(|e| e.kind == "cites" && e.source == "p2" && e.target == "oa_W300"));

        let _ = std::fs::remove_file(&db_path);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn test_timeline_and_force_layouts_large_graph() {
        // Test 350 nodes (> 260 threshold) to exercise spatial-grid multipole repulsion!
        let mut nodes = Vec::with_capacity(350);
        let mut edges = Vec::new();
        nodes.push(CitationGraphNode {
            id: "seed".to_string(),
            role: "seed".to_string(),
            year: Some(2020),
            cited_by_count: 1000,
            in_library: true,
            ..Default::default()
        });
        for i in 1..350 {
            let role = if i < 120 { "prior" } else { "citing" };
            let year = if i < 120 {
                2010 + (i % 10) as i32
            } else {
                2020 + (i % 6) as i32
            };
            nodes.push(CitationGraphNode {
                id: format!("n_{i}"),
                role: role.to_string(),
                year: Some(year),
                cited_by_count: (i * 7) as i64,
                ..Default::default()
            });
            edges.push(CitationGraphEdge {
                source: if role == "prior" {
                    "seed".to_string()
                } else {
                    format!("n_{i}")
                },
                target: if role == "prior" {
                    format!("n_{i}")
                } else {
                    "seed".to_string()
                },
                kind: role.to_string(),
            });
            if i > 2 {
                edges.push(CitationGraphEdge {
                    source: format!("n_{i}"),
                    target: format!("n_{}", i - 2),
                    kind: "cites".to_string(),
                });
            }
        }

        let (t_pos, ticks, (tw, th)) = compute_timeline_layout(&nodes, "global");
        assert_eq!(t_pos.len(), 350);
        assert!(!ticks.is_empty());
        assert!(tw >= WORLD_W && th >= WORLD_H);
        assert!((t_pos["seed"].y - th * 0.5).abs() < 1e-3);

        let (f_pos, (fw, fh)) = compute_force_layout(&nodes, &edges, "global", "ego");
        assert_eq!(f_pos.len(), 350);
        assert!((f_pos["seed"].x - fw * 0.5).abs() < 1e-3);
        assert!((f_pos["seed"].y - fh * 0.5).abs() < 1e-3);
        assert!(f_pos.values().all(|p| p.x.is_finite() && p.y.is_finite()));

        // Determinism check
        let (t_pos2, ticks2, _) = compute_timeline_layout(&nodes, "global");
        assert_eq!(t_pos, t_pos2);
        assert_eq!(ticks, ticks2);
        let (f_pos2, _) = compute_force_layout(&nodes, &edges, "global", "ego");
        assert_eq!(f_pos, f_pos2);
    }

    #[test]
    fn test_compute_discovery_relevance_ranking() {
        // (a) Citation velocity boost: a recent 2025 paper with 40 citations and 2 library
        // links scores significantly higher than a 1998 paper with the exact same 40 citations
        // and 2 library links.
        let score_recent_2025 = compute_discovery_relevance_at_year(0, 2, 40, Some(2025), 2026);
        let score_old_1998 = compute_discovery_relevance_at_year(0, 2, 40, Some(1998), 2026);
        let score_unknown_yr = compute_discovery_relevance_at_year(0, 2, 40, None, 2026);
        assert!(
            score_recent_2025 > score_old_1998 * 1.35,
            "expected 2025 velocity-boosted ({score_recent_2025}) >> 1998 ({score_old_1998})"
        );
        assert!(
            score_recent_2025 > score_unknown_yr && score_unknown_yr > score_old_1998,
            "expected 2025 ({score_recent_2025}) > unknown-year ({score_unknown_yr}) > 1998 ({score_old_1998})"
        );

        // (b) Multi-library overlap still dominates: citing 3 library papers with 80 global
        // citations ranks higher than citing 1 library paper with 500 global citations at the same year.
        let score_3_lib_80 = compute_discovery_relevance_at_year(0, 3, 80, Some(2022), 2026);
        let score_1_lib_500 = compute_discovery_relevance_at_year(0, 1, 500, Some(2022), 2026);
        assert!(
            score_3_lib_80 > score_1_lib_500,
            "expected 3-lib/80-cited ({score_3_lib_80}) > 1-lib/500-cited ({score_1_lib_500})"
        );

        // (c) Among papers with the same year & overlap, higher total citations wins.
        let score_2_lib_250 = compute_discovery_relevance_at_year(0, 2, 250, Some(2021), 2026);
        let score_2_lib_25 = compute_discovery_relevance_at_year(0, 2, 25, Some(2021), 2026);
        assert!(
            score_2_lib_250 > score_2_lib_25,
            "expected higher global citations ({score_2_lib_250}) > lower ({score_2_lib_25})"
        );

        // (d) Bridge papers (both citing and cited by library) get the +15% bridge boost.
        let score_bridge = compute_discovery_relevance_at_year(1, 1, 100, Some(2021), 2026);
        let score_back_2 = compute_discovery_relevance_at_year(2, 0, 100, Some(2021), 2026);
        let score_fwd_2 = compute_discovery_relevance_at_year(0, 2, 100, Some(2021), 2026);
        assert_eq!(score_back_2, score_fwd_2);
        assert!(
            score_bridge > score_back_2,
            "expected bridge ({score_bridge}) > one-way ({score_back_2})"
        );
        assert!((score_bridge / score_back_2 - 1.15).abs() < 0.01);

        // (e) Zero library overlap yields 0.0 regardless of global citations or publication year.
        assert_eq!(
            compute_discovery_relevance_at_year(0, 0, 5000, Some(2025), 2026),
            0.0
        );
        assert_eq!(compute_discovery_relevance(0, 0, 5000, Some(2025)), 0.0);
    }

    #[test]
    fn test_compute_node_radius_relevance() {
        let zero_node = CitationGraphNode {
            id: "zero".to_string(),
            role: "library".to_string(),
            relevance_score: 0.0,
            ..Default::default()
        };
        let low_node = CitationGraphNode {
            id: "low".to_string(),
            role: "discovered".to_string(),
            relevance_score: 11.2,
            ..Default::default()
        };
        let high_node = CitationGraphNode {
            id: "high".to_string(),
            role: "discovered".to_string(),
            relevance_score: 35.0,
            ..Default::default()
        };
        let huge_node = CitationGraphNode {
            id: "huge".to_string(),
            role: "discovered".to_string(),
            relevance_score: 5000.0,
            ..Default::default()
        };
        let seed_node = CitationGraphNode {
            id: "seed".to_string(),
            role: "seed".to_string(),
            relevance_score: 0.0,
            ..Default::default()
        };

        let seed_high = CitationGraphNode {
            id: "seed_high".to_string(),
            role: "seed".to_string(),
            relevance_score: 5000.0,
            ..Default::default()
        };

        let r_zero = compute_node_radius(&zero_node, "relevance");
        let r_low = compute_node_radius(&low_node, "relevance");
        let r_high = compute_node_radius(&high_node, "relevance");
        let r_huge = compute_node_radius(&huge_node, "relevance");
        let r_seed = compute_node_radius(&seed_node, "relevance");
        let r_seed_high = compute_node_radius(&seed_high, "relevance");

        assert!((r_zero - 4.2).abs() < 1e-4);
        assert!(r_low > r_zero && r_high > r_low && r_huge > r_high);
        assert!((r_huge - 40.0).abs() < 1e-4);
        assert!((r_seed - 24.0).abs() < 1e-4);
        assert!((r_seed_high - 42.0).abs() < 1e-4);

        // Verify global & library modes also span 4.2..=40.0
        assert!((compute_node_radius(&zero_node, "global") - 4.2).abs() < 1e-4);
        assert!((compute_node_radius(&zero_node, "library") - 4.2).abs() < 1e-4);
        let landmark = CitationGraphNode {
            id: "landmark".to_string(),
            role: "discovered".to_string(),
            cited_by_count: 50_000,
            in_library_citations: 25,
            ..Default::default()
        };
        assert!((compute_node_radius(&landmark, "global") - 40.0).abs() < 1e-4);
        assert!((compute_node_radius(&landmark, "library") - 40.0).abs() < 1e-4);
    }

    #[test]
    fn test_parse_oa_work_preserves_all_authors_and_caps_mega_consortium() {
        let authorships: Vec<Value> = (1..=20)
            .map(|i| {
                if i == 19 {
                    serde_json::json!({
                        "author": { "display_name": null },
                        "raw_author_name": format!("Author {i} Last")
                    })
                } else {
                    serde_json::json!({
                        "author": { "display_name": format!("Author {i} Last") }
                    })
                }
            })
            .collect();
        let raw = serde_json::json!({
            "id": "https://openalex.org/W99999",
            "doi": "https://doi.org/10.1038/example",
            "display_name": "Twenty Author Study",
            "publication_year": 2024,
            "cited_by_count": 42,
            "authorships": authorships
        });
        let w = parse_oa_work(&raw);
        let parts: Vec<&str> = w.authors.split("; ").collect();
        assert_eq!(parts.len(), 20);
        assert_eq!(parts[0], "Author 1 Last");
        assert_eq!(parts[11], "Author 12 Last");
        assert_eq!(parts[18], "Author 19 Last");
        assert_eq!(parts[19], "Author 20 Last");
        assert!(!has_truncated_cached_authors(&w.authors));

        // Mega-consortium (> 200 authors) keeps first 100 and last 50 (never drops first 3 or last 2)
        let mega_authorships: Vec<Value> = (1..=260)
            .map(|i| serde_json::json!({ "author": { "display_name": format!("Consortium {i}") } }))
            .collect();
        let mega_raw = serde_json::json!({
            "id": "https://openalex.org/W88888",
            "display_name": "Mega Consortium Paper",
            "authorships": mega_authorships
        });
        let mega = parse_oa_work(&mega_raw);
        let mega_parts: Vec<&str> = mega.authors.split("; ").collect();
        assert_eq!(mega_parts.len(), 150);
        assert_eq!(mega_parts[0], "Consortium 1");
        assert_eq!(mega_parts[99], "Consortium 100");
        assert_eq!(mega_parts[100], "Consortium 211");
        assert_eq!(mega_parts[148], "Consortium 259");
        assert_eq!(mega_parts[149], "Consortium 260");
        assert!(!has_truncated_cached_authors(&mega.authors));
    }

    #[test]
    fn test_has_truncated_cached_authors_and_cache_overwrite() {
        assert!(has_truncated_cached_authors(
            "Alice One, Bob Two, Carol Three, \u{2026} Author Twelve"
        ));
        assert!(has_truncated_cached_authors(
            "Alice One, Bob Two, Carol Three, ... Author Twelve"
        ));
        assert!(!has_truncated_cached_authors(
            "Alice One; Bob Two; Carol Three; Dave Four; Eve Five; Frank Six"
        ));
        assert!(!has_truncated_cached_authors(""));

        // Verify save_work_cache overwrites legacy truncated cached authors with full list
        let conn = Connection::open_in_memory().unwrap();
        ensure_cache_schema(&conn).unwrap();
        save_work_cache(
            &conn,
            &CachedWork {
                openalex_id: "W777".to_string(),
                doi: Some("10.1000/heal".to_string()),
                title: "Truncated Paper".to_string(),
                authors: "A1, A2, A3, \u{2026} A12".to_string(),
                journal: "Nature".to_string(),
                year: Some(2023),
                cited_by_count: 10,
                is_retracted: false,
                abstract_text: String::new(),
                referenced_works: vec![],
            },
        );
        save_work_cache(
            &conn,
            &CachedWork {
                openalex_id: "W777".to_string(),
                doi: Some("10.1000/heal".to_string()),
                title: "Truncated Paper".to_string(),
                authors: "A1; A2; A3; A19; A20".to_string(),
                journal: "Nature".to_string(),
                year: Some(2023),
                cited_by_count: 12,
                is_retracted: false,
                abstract_text: String::new(),
                referenced_works: vec![],
            },
        );
        let healed: String = conn
            .query_row(
                "SELECT authors FROM openalex_works_cache WHERE openalex_id = 'W777'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(healed, "A1; A2; A3; A19; A20");
        assert!(!has_truncated_cached_authors(&healed));
    }

    #[test]
    fn test_short_label_semicolon_and_comma_authors() {
        assert_eq!(
            short_label("Alice Smith; Bob Jones; Carol Lee", Some(2024), "Title"),
            "Smith 2024"
        );
        assert_eq!(
            short_label("Minoux, M.; Rijli, F. M.", Some(2009), "Title"),
            "Minoux 2009"
        );
        assert_eq!(
            short_label("Lukas Müller; Jane Doe", None, "Title"),
            "Müller"
        );
        assert_eq!(
            short_label("Alice Smith, Bob Jones", Some(2021), "Title"),
            "Smith 2021"
        );
        assert_eq!(
            short_label("", Some(2020), "Morphogen gradients"),
            "Morphogen 2020"
        );
    }

    #[test]
    fn test_discovery_forward_backward_and_directions_offline() {
        let dir = std::env::temp_dir().join(format!("lit_cg_fwd_dir_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let db_path = dir.join("cache_fwd.db");
        let _ = std::fs::remove_file(&db_path);

        {
            let conn = Connection::open(&db_path).unwrap();
            ensure_cache_schema(&conn).unwrap();

            // Library papers: p1 (W100), p2 (W200), p3 (W250)
            save_work_cache(
                &conn,
                &CachedWork {
                    openalex_id: "W100".to_string(),
                    doi: Some("10.1000/p1".to_string()),
                    title: "Paper One".to_string(),
                    authors: "Alice Smith".to_string(),
                    journal: "Nature".to_string(),
                    year: Some(2020),
                    cited_by_count: 150,
                    is_retracted: false,
                    abstract_text: "Lib 1.".to_string(),
                    referenced_works: vec![
                        "W200".to_string(),
                        "W300".to_string(),
                        "W350".to_string(),
                    ],
                },
            );
            save_work_cache(
                &conn,
                &CachedWork {
                    openalex_id: "W200".to_string(),
                    doi: Some("10.1000/p2".to_string()),
                    title: "Paper Two".to_string(),
                    authors: "Bob Jones".to_string(),
                    journal: "Cell".to_string(),
                    year: Some(2019),
                    cited_by_count: 90,
                    is_retracted: false,
                    abstract_text: "Lib 2.".to_string(),
                    referenced_works: vec!["W300".to_string()],
                },
            );
            save_work_cache(
                &conn,
                &CachedWork {
                    openalex_id: "W250".to_string(),
                    doi: Some("10.1000/p3".to_string()),
                    title: "Paper Three".to_string(),
                    authors: "Dana Cruz".to_string(),
                    journal: "Science".to_string(),
                    year: Some(2021),
                    cited_by_count: 60,
                    is_retracted: false,
                    abstract_text: "Lib 3.".to_string(),
                    referenced_works: vec!["W100".to_string(), "W300".to_string()],
                },
            );

            // External backward-cited landmark (cited by all 3 library papers)
            save_work_cache(
                &conn,
                &CachedWork {
                    openalex_id: "W300".to_string(),
                    doi: Some("10.1000/back".to_string()),
                    title: "Foundational Landmark".to_string(),
                    authors: "Carol Lee".to_string(),
                    journal: "Science".to_string(),
                    year: Some(2015),
                    cited_by_count: 400,
                    is_retracted: false,
                    abstract_text: "Backward landmark.".to_string(),
                    referenced_works: vec![],
                },
            );
            // External bridge work (cited by p1 AND cites p2 -> 2 total links + bridge bonus)
            save_work_cache(
                &conn,
                &CachedWork {
                    openalex_id: "W350".to_string(),
                    doi: Some("10.1000/bridge".to_string()),
                    title: "Bridge Study".to_string(),
                    authors: "Eva Park".to_string(),
                    journal: "PNAS".to_string(),
                    year: Some(2020),
                    cited_by_count: 120,
                    is_retracted: false,
                    abstract_text: "Bridge work.".to_string(),
                    referenced_works: vec!["W200".to_string()],
                },
            );
            // External forward-citing follow-up citing all 3 library papers (80 global citations)
            save_work_cache(
                &conn,
                &CachedWork {
                    openalex_id: "W400".to_string(),
                    doi: Some("10.1000/fwd_multi".to_string()),
                    title: "Major Follow-Up Synthesis".to_string(),
                    authors: "Frank Wu".to_string(),
                    journal: "Nature Reviews".to_string(),
                    year: Some(2024),
                    cited_by_count: 80,
                    is_retracted: false,
                    abstract_text: "Follow-up citing all three.".to_string(),
                    referenced_works: vec![
                        "W100".to_string(),
                        "W200".to_string(),
                        "W250".to_string(),
                    ],
                },
            );
            // External forward-citing paper citing only 1 library paper (500 global citations)
            save_work_cache(
                &conn,
                &CachedWork {
                    openalex_id: "W401".to_string(),
                    doi: Some("10.1000/fwd_single".to_string()),
                    title: "Single Link Follow-Up".to_string(),
                    authors: "Grace Lin".to_string(),
                    journal: "Nature".to_string(),
                    year: Some(2025),
                    cited_by_count: 500,
                    is_retracted: false,
                    abstract_text: "Cites only Paper One.".to_string(),
                    referenced_works: vec!["W100".to_string()],
                },
            );
        }

        let papers = vec![
            mk_paper("p1", "Paper One", "10.1000/p1", 2020),
            mk_paper("p2", "Paper Two", "10.1000/p2", 2019),
            mk_paper("p3", "Paper Three", "10.1000/p3", 2021),
        ];

        // 1. direction = "both", min_shared = 2 -> discovers W300, W400, W350 (excludes 1-link W401)
        let both = build_citation_graph(
            &db_path,
            &papers,
            &GraphQuery {
                mode: "discovery".to_string(),
                min_shared: 2,
                max_discovered: 50,
                discovery_direction: "both".to_string(),
                offline_only: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(both.stats.library_nodes, 3);
        assert_eq!(both.stats.discovered_nodes, 3);

        let w400 = both.nodes.iter().find(|n| n.id == "oa_W400").unwrap();
        assert_eq!(w400.role, "citing");
        assert_eq!(w400.in_library_citations, 0);
        assert_eq!(w400.cites_library_count, 3);
        assert_eq!(w400.cites_library_titles.len(), 3);
        assert!(w400.relevance_score > 0.0);
        assert!(both.edges.iter().any(|e| e.kind == "citing" && e.source == "oa_W400" && e.target == "p1"));
        assert!(both.edges.iter().any(|e| e.kind == "citing" && e.source == "oa_W400" && e.target == "p2"));
        assert!(both.edges.iter().any(|e| e.kind == "citing" && e.source == "oa_W400" && e.target == "p3"));

        let w350 = both.nodes.iter().find(|n| n.id == "oa_W350").unwrap();
        assert_eq!(w350.role, "discovered");
        assert_eq!(w350.in_library_citations, 1);
        assert_eq!(w350.cites_library_count, 1);
        assert_eq!(w350.cited_by_library_titles, vec!["Paper One".to_string()]);
        assert_eq!(w350.cites_library_titles, vec!["Paper Two".to_string()]);
        assert!(both.edges.iter().any(|e| e.kind == "discovery" && e.source == "p1" && e.target == "oa_W350"));
        assert!(both.edges.iter().any(|e| e.kind == "citing" && e.source == "oa_W350" && e.target == "p2"));

        assert!(both.nodes.iter().all(|n| n.id != "oa_W401"));

        // 2. direction = "cited", min_shared = 2 -> only W300
        let cited_only = build_citation_graph(
            &db_path,
            &papers,
            &GraphQuery {
                mode: "discovery".to_string(),
                min_shared: 2,
                max_discovered: 50,
                discovery_direction: "cited".to_string(),
                offline_only: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(cited_only.stats.discovered_nodes, 1);
        assert!(cited_only.nodes.iter().any(|n| n.id == "oa_W300"));
        assert!(cited_only.nodes.iter().all(|n| n.id != "oa_W400"));

        // 3. direction = "citing", min_shared = 2 -> only W400
        let citing_only = build_citation_graph(
            &db_path,
            &papers,
            &GraphQuery {
                mode: "discovery".to_string(),
                min_shared: 2,
                max_discovered: 50,
                discovery_direction: "citing".to_string(),
                offline_only: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(citing_only.stats.discovered_nodes, 1);
        assert!(citing_only.nodes.iter().any(|n| n.id == "oa_W400"));
        assert!(citing_only.nodes.iter().all(|n| n.id != "oa_W300"));

        // 4. direction = "citing", min_shared = 1 -> W400 ranks ahead of W401 despite fewer global citations
        let citing_all = build_citation_graph(
            &db_path,
            &papers,
            &GraphQuery {
                mode: "discovery".to_string(),
                min_shared: 1,
                max_discovered: 50,
                discovery_direction: "citing".to_string(),
                offline_only: true,
                ..Default::default()
            },
        )
        .unwrap();
        let ext_order: Vec<&str> = citing_all
            .nodes
            .iter()
            .filter(|n| !n.in_library)
            .map(|n| n.id.as_str())
            .collect();
        assert_eq!(ext_order, vec!["oa_W400", "oa_W350", "oa_W401"]);

        let _ = std::fs::remove_file(&db_path);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn test_timeline_beeswarm_stays_within_column_bounds() {
        let mut nodes = Vec::new();
        nodes.push(CitationGraphNode {
            id: "y2020".to_string(),
            role: "library".to_string(),
            in_library: true,
            year: Some(2020),
            cited_by_count: 50,
            ..Default::default()
        });
        for i in 0..24 {
            nodes.push(CitationGraphNode {
                id: format!("y2021_{i:02}"),
                role: if i % 2 == 0 { "discovered" } else { "citing" }.to_string(),
                in_library: false,
                year: Some(2021),
                cited_by_count: (i * 15) as i64,
                in_library_citations: if i % 2 == 0 { 2 } else { 0 },
                cites_library_count: if i % 2 == 1 { 2 } else { 0 },
                ..Default::default()
            });
        }
        nodes.push(CitationGraphNode {
            id: "y2022".to_string(),
            role: "library".to_string(),
            in_library: true,
            year: Some(2022),
            cited_by_count: 50,
            ..Default::default()
        });

        let (positions, ticks, _) = compute_timeline_layout(&nodes, "global");
        let tick_map: HashMap<i32, f32> = ticks.into_iter().collect();
        let x20 = tick_map[&2020];
        let x21 = tick_map[&2021];
        let x22 = tick_map[&2022];
        let col_spacing = (x21 - x20).abs().min((x22 - x21).abs());
        let max_dx = 0.44 * col_spacing;

        let mut distinct_x_buckets: HashSet<i32> = HashSet::new();
        for i in 0..24 {
            let p = positions[&format!("y2021_{i:02}")];
            assert!(
                (p.x - x21).abs() <= max_dx + 1e-3,
                "node y2021_{i:02} exceeded ±0.44*col_spacing: |{} - {}| > {}",
                p.x,
                x21,
                max_dx
            );
            distinct_x_buckets.insert((p.x * 0.25).round() as i32);
        }
        assert!(
            distinct_x_buckets.len() >= 2,
            "expected multi-column beeswarm packing for 24 same-year nodes"
        );
    }
}
