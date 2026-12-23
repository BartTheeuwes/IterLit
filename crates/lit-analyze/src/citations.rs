use crate::text_layout::{
    TextBlock, WordToken, floor_char_boundary, merge_line_rects, rects_for_char_span,
};
use lit_core::models::{CitationEntry, CitationMention};
use once_cell::sync::Lazy;
use regex::{Captures, Regex};
use std::collections::{BTreeMap, HashMap, HashSet};
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

// ---------------------------------------------------------------------------
// Helpers: accent folding, surname normalization, number range expansion
// ---------------------------------------------------------------------------

static ACCENT_ACUTE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"([A-Za-z])\s*[\u{00b4}\u{02ca}]\s*").unwrap());
static ACCENT_UMLAUT_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"([A-Za-z])\s*[\u{00a8}\u{02ba}]\s*").unwrap());
static ACCENT_GRAVE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"([A-Za-z])\s*[\u{0060}\u{02cb}]\s*").unwrap());
static ACCENT_TILDE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"([A-Za-z])\s*\u{02dc}\s*").unwrap());

static DOI_SPACE_1_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)https?://\s+doi\.org/\s*").unwrap());
static DOI_SPACE_2_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\b(10\.\d{4,9})/\s+").unwrap());
static DOI_SPACE_3_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\b10\.\s+(\d{4,9}/)").unwrap());
static WS_COLLAPSE_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\s+").unwrap());

const PARTICLE_PAT: &str = r"(?:(?:(?:de\s+la|de\s+los|van\s+der|van\s+den|von\s+der|de|del|della|van|von|la|le|di|da|du|ter|ten)\s+)|(?:d['\u{2019}]|l['\u{2019}]|al-|el-))";
const SURNAME_CORE: &str = r"[A-Z\u{00C0}-\u{024F}][A-Za-z\u{00C0}-\u{024F}'\u{2019}\-]{1,28}";

fn surname_pat() -> String {
    format!(r"(?:{PARTICLE_PAT})?{SURNAME_CORE}")
}

static PARTICLE_STRIP_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"^(?:(?:de\s+la|van\s+der|van\s+den|von\s+der|de|del|van|von|la|le|di|da|du|ter|ten)\s+|d'|l'|al-|el-)",
    )
    .unwrap()
});

fn clean_ref_text(text: &str) -> String {
    let mut t: String = text
        .trim()
        .chars()
        .filter(|&c| !matches!(c, '\u{200b}' | '\u{200c}' | '\u{200d}' | '\u{feff}'))
        .collect();
    t = ACCENT_ACUTE_RE
        .replace_all(&t, |caps: &Captures| {
            format!("{}\u{0301}", &caps[1]).nfc().collect::<String>()
        })
        .into_owned();
    t = ACCENT_UMLAUT_RE
        .replace_all(&t, |caps: &Captures| {
            format!("{}\u{0308}", &caps[1]).nfc().collect::<String>()
        })
        .into_owned();
    t = ACCENT_GRAVE_RE
        .replace_all(&t, |caps: &Captures| {
            format!("{}\u{0300}", &caps[1]).nfc().collect::<String>()
        })
        .into_owned();
    t = ACCENT_TILDE_RE
        .replace_all(&t, |caps: &Captures| {
            format!("{}\u{0303}", &caps[1]).nfc().collect::<String>()
        })
        .into_owned();

    t = DOI_SPACE_1_RE.replace_all(&t, "https://doi.org/").into_owned();
    t = DOI_SPACE_2_RE.replace_all(&t, "$1/").into_owned();
    t = DOI_SPACE_3_RE.replace_all(&t, "10.$1").into_owned();
    WS_COLLAPSE_RE.replace_all(t.trim(), " ").into_owned()
}

fn norm_author(name: &str) -> String {
    let folded: String = name
        .nfkd()
        .filter(|&ch| !is_combining_mark(ch))
        .map(|ch| match ch {
            '\u{2019}' | '\u{2018}' => '\'',
            '\u{2013}' | '\u{2014}' => '-',
            _ => ch,
        })
        .collect();
    WS_COLLAPSE_RE
        .replace_all(folded.trim(), " ")
        .to_lowercase()
}

static NUM_SPLIT_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\s*[,;]\s*").unwrap());
static NUM_RANGE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^(\d{1,3})\s*[-\u{2013}\u{2014}\u{2212}]\s*(\d{1,3})$").unwrap());

fn expand_num_list(spec: &str, max_num: i32) -> Vec<i32> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for part in NUM_SPLIT_RE.split(spec) {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        if let Some(caps) = NUM_RANGE_RE.captures(p) {
            if let (Ok(a), Ok(b)) = (caps[1].parse::<i32>(), caps[2].parse::<i32>()) {
                if a > 0 && a <= b && b <= max_num && (b - a) <= 25 {
                    for v in a..=b {
                        if seen.insert(v) {
                            out.push(v);
                        }
                    }
                }
            }
        } else if p.chars().all(|c| c.is_ascii_digit()) {
            if let Ok(v) = p.parse::<i32>() {
                if v > 0 && v <= max_num && seen.insert(v) {
                    out.push(v);
                }
            }
        }
    }
    out
}

/// Strict citation number list expansion used for bracketed and parenthesized candidates.
/// Rejects the entire match if ANY comma/semicolon-separated token is `0`, non-numeric,
/// a reversed/oversized range, or `> max_num` (killing math intervals like `[0,1]`).
/// Preserves raw order and duplicates so callers can detect non-citation tuples like `(25, 25, 33)`.
fn expand_num_list_strict_raw(spec: &str, max_num: i32) -> Option<Vec<i32>> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut out = Vec::new();
    for part in NUM_SPLIT_RE.split(trimmed) {
        let p = part.trim();
        if p.is_empty() {
            return None;
        }
        if let Some(caps) = NUM_RANGE_RE.captures(p) {
            let (Ok(a), Ok(b)) = (caps[1].parse::<i32>(), caps[2].parse::<i32>()) else {
                return None;
            };
            if a <= 0 || a > b || b > max_num || (b - a) > 25 {
                return None;
            }
            for v in a..=b {
                out.push(v);
            }
        } else if p.chars().all(|c| c.is_ascii_digit()) {
            let Ok(v) = p.parse::<i32>() else {
                return None;
            };
            if v <= 0 || v > max_num {
                return None;
            }
            out.push(v);
        } else {
            return None;
        }
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

fn dedup_preserve_order(nums: &[i32]) -> Vec<i32> {
    let mut seen = HashSet::with_capacity(nums.len());
    let mut out = Vec::with_capacity(nums.len());
    for &n in nums {
        if seen.insert(n) {
            out.push(n);
        }
    }
    out
}

static MASK_DOI_URL_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)(?:https?://\S+|doi[:\s]*10\.\S+|10\.\d{4,9}/\S+|PMID:\s*\d+|PMCID:\s*\S+)")
        .unwrap()
});
static YEAR_PAREN_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\(\s*((?:18|19|20)\d{2}[a-z]?)\s*\)").unwrap());
static YEAR_DELIM_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?:^|[\s\.,;])((?:18|19|20)\d{2}[a-z]?)").unwrap());
static YEAR_FALLBACK_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\b((?:18|19|20)\d{2}[a-z]?)\b").unwrap());

fn extract_year(chunk: &str) -> Option<String> {
    let no_doi = MASK_DOI_URL_RE.replace_all(chunk, " ");
    if let Some(caps) = YEAR_PAREN_RE.captures(&no_doi) {
        return Some(caps[1].to_string());
    }
    for caps in YEAR_DELIM_RE.captures_iter(&no_doi) {
        let m = caps.get(1).unwrap();
        let next_ok = match no_doi[m.end()..].chars().next() {
            None => true,
            Some(c) => matches!(c, '.' | ';' | ':' | ',' | ')') || c.is_whitespace(),
        };
        if next_ok {
            return Some(m.as_str().to_string());
        }
    }
    YEAR_FALLBACK_RE
        .captures(chunk)
        .map(|c| c[1].to_string())
}

static INIT_FIRST_CHECK_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^[A-Z]\.\s+").unwrap());
static INIT_FIRST_AUTH_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(&format!(
        r"^(?:[A-Z]\.?\s*(?:-\s*[A-Z]\.?\s*)?){{1,3}}(?P<sn>{})",
        surname_pat()
    ))
    .unwrap()
});
static INIT_FIRST_AUTH2_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(&format!(r"^(?:[A-Z]\.?\s*){{1,3}}(?P<sn>{})", surname_pat())).unwrap()
});
static LEAD_AND_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)^and\s+").unwrap());
static SURNAME_FIRST_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(&format!(r"^(?P<sn>{})", surname_pat())).unwrap());
static AUTH_YR_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\b(?:19|20)\d{2}[a-z]?\b").unwrap());
static SECOND_AUTH_SF_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(&format!(
        r"(?:,\s*(?:[A-Z]\.?\s*(?:-\s*[A-Z]\.?\s*)?){{1,4}}|\s+[A-Z]{{1,3}}\.?)\s*(?:,\s*(?:and|&)\s*|\s+(?:and|&)\s+|,\s*)(?P<sn2>{})",
        surname_pat()
    ))
    .unwrap()
});

fn extract_authors_from_entry(rest: &str) -> (String, Option<String>) {
    let s = rest.trim();
    if s.is_empty() {
        return (String::new(), None);
    }

    // 1. Initial-first style ("M. Adler, A. R. Chavan, ...")
    if INIT_FIRST_CHECK_RE.is_match(s) {
        if let Some(caps) = INIT_FIRST_AUTH_RE.captures(s) {
            let m_all = caps.get(0).unwrap();
            let after_ok = s[m_all.end()..]
                .trim_start()
                .chars()
                .next()
                .is_none_or(|c| matches!(c, ',' | ';' | '.') || s[m_all.end()..].starts_with(char::is_whitespace));
            if after_ok {
                let first = caps.name("sn").unwrap().as_str().trim().to_string();
                let tail_raw = s[m_all.end()..].trim_start_matches([' ', ',', ';', '&']);
                let tail = LEAD_AND_RE.replace(tail_raw, "");
                let second = INIT_FIRST_AUTH2_RE
                    .captures(&tail)
                    .map(|c| c.name("sn").unwrap().as_str().trim().to_string());
                return (first, second);
            }
        }
    }

    // 2. Surname-first style
    let Some(caps_sf) = SURNAME_FIRST_RE.captures(s) else {
        return (String::new(), None);
    };
    let m_sf = caps_sf.get(0).unwrap();
    let first = caps_sf.name("sn").unwrap().as_str().trim().to_string();

    let cap_220 = floor_char_boundary(s, 220.min(s.len()));
    let cap_140 = floor_char_boundary(s, 140.min(s.len()));
    let zone_end = AUTH_YR_RE
        .find(&s[..cap_220])
        .map(|m| m.start())
        .unwrap_or(cap_140)
        .max(m_sf.end());
    let auth_zone = &s[m_sf.end()..zone_end];

    let mut second: Option<String> = None;
    for caps2 in SECOND_AUTH_SF_RE.captures_iter(auth_zone) {
        let m2 = caps2.get(0).unwrap();
        let next_ok = auth_zone[m2.end()..]
            .chars()
            .next()
            .is_none_or(|c| matches!(c, ',' | '.') || c.is_whitespace());
        if !next_ok {
            continue;
        }
        let cand2 = caps2.name("sn2").unwrap().as_str().trim();
        if !matches!(
            cand2.to_ascii_lowercase().as_str(),
            "et" | "al" | "in" | "of" | "the" | "and" | "eds" | "ed"
        ) {
            second = Some(cand2.to_string());
            break;
        }
    }

    (first, second)
}

// ---------------------------------------------------------------------------
// Step 1: Clean reference stream & bibliography parsing
// ---------------------------------------------------------------------------

static NOISE_BLOCK_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)^(?:Publisher[\u{2019}']s\s+Note\b|Open\s+Access\s+This\s+article\b|Received\s+\d|Published\s+online\b|Online\s+Content\b|©\s*\d{4}\b|Conflict\s+of\s+interest\b|Competing\s+interests?\b|Funding\b)",
    )
    .unwrap()
});

static LEAD_REF_HEADING_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)^(?:References(?:\s+and\s+Notes)?|Reference\s+list|Bibliography|Literature\s+Cited|Works\s+Cited)\s*:?\s+",
    )
    .unwrap()
});

static TRAIL_LINE_NUM_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\s(\d{3,4})$").unwrap());
static STRIP_TRAIL_LINE_NUM_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\s+\d{3,4}$").unwrap());
static STRIP_LEAD_LINE_NUM_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^\d{3,4}\s+").unwrap());
static DEFENSIVE_LEAD_MARGIN_NUM_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^(\d{2,4})\s+(\d{1,3}\.\s+[A-Z\u{00C0}-\u{024F}])").unwrap());

fn is_noise_ref_block(b: &TextBlock) -> bool {
    let txt = b.text.trim();
    if txt.is_empty() {
        return true;
    }
    let bw = b.bbox[2] - b.bbox[0];
    let bh = b.bbox[3] - b.bbox[1];
    if txt.len() <= 3
        && txt.chars().all(|c| c.is_ascii_digit())
        && bw < 0.08
        && (b.bbox[1] < 0.09 || b.bbox[1] > 0.89)
    {
        return true;
    }
    if bw < 0.045 && bh > 0.10 {
        return true;
    }
    let toks: Vec<&str> = txt.split_whitespace().collect();
    if toks.len() >= 6 {
        let single_cnt = toks.iter().filter(|t| t.chars().count() == 1).count();
        if (single_cnt as f32) / (toks.len() as f32) >= 0.68 {
            return true;
        }
    }
    NOISE_BLOCK_RE.is_match(txt)
}

fn prepare_clean_ref_blocks<'a>(ref_blocks: &[&'a TextBlock]) -> Vec<(&'a TextBlock, String)> {
    let mut kept: Vec<(&'a TextBlock, String)> = Vec::new();
    for &b in ref_blocks {
        if is_noise_ref_block(b) {
            continue;
        }
        let t = clean_ref_text(&b.text);
        let t = LEAD_REF_HEADING_RE.replace(&t, "").trim().to_string();
        if !t.is_empty() {
            kept.push((b, t));
        }
    }
    if kept.is_empty() {
        return Vec::new();
    }

    let mut trailing_nums: Vec<i32> = Vec::new();
    for (_, t) in kept.iter().take(40) {
        if let Some(caps) = TRAIL_LINE_NUM_RE.captures(t) {
            if let Ok(v) = caps[1].parse::<i32>() {
                if !(1900..=2035).contains(&v) {
                    trailing_nums.push(v);
                }
            }
        }
    }
    let inc_pairs = trailing_nums
        .windows(2)
        .filter(|w| w[1] - w[0] >= 1 && w[1] - w[0] <= 5)
        .count();
    let has_margin_line_nums =
        trailing_nums.len() >= 5 && inc_pairs >= 4usize.max((0.55 * trailing_nums.len() as f32) as usize);

    let mut cleaned = Vec::with_capacity(kept.len());
    for (b, mut t) in kept {
        if has_margin_line_nums {
            t = STRIP_TRAIL_LINE_NUM_RE.replace(&t, "").trim().to_string();
            t = STRIP_LEAD_LINE_NUM_RE.replace(&t, "").trim().to_string();
        }
        if let Some(caps) = DEFENSIVE_LEAD_MARGIN_NUM_RE.captures(&t) {
            if let Ok(v) = caps[1].parse::<i32>() {
                if !(1900..=2035).contains(&v) {
                    let m0 = caps.get(0).unwrap();
                    let m2 = caps.get(2).unwrap();
                    t = format!("{}{}", m2.as_str(), &t[m0.end()..]);
                }
            }
        }
        if !t.is_empty() {
            cleaned.push((b, t));
        }
    }
    cleaned
}

fn build_ref_stream(
    clean_blocks: &[(&TextBlock, String)],
) -> (String, Vec<(usize, usize)>, HashSet<usize>) {
    let mut full = String::new();
    let mut char_pages: Vec<(usize, usize)> = Vec::new();
    let mut block_starts: HashSet<usize> = HashSet::new();

    for (b, txt) in clean_blocks {
        if !full.is_empty() {
            let join_hyphen = full.ends_with('-')
                && full
                    .chars()
                    .rev()
                    .nth(1)
                    .is_some_and(|c| c.is_alphabetic())
                && txt.chars().next().is_some_and(|c| c.is_lowercase())
                && ![
                    "rna-", "dna-", "hox-", "cell-", "extra-", "anti-", "co-", "non-", "pre-",
                    "sub-",
                ]
                .iter()
                .any(|suf| full.to_ascii_lowercase().ends_with(suf));
            if join_hyphen {
                full.pop();
            } else {
                full.push(' ');
            }
        }
        let cursor = full.len();
        block_starts.insert(cursor);
        char_pages.push((cursor, b.page));
        full.push_str(txt);
    }

    (full, char_pages, block_starts)
}

fn page_at_offset(char_pages: &[(usize, usize)], pos: usize) -> usize {
    if char_pages.is_empty() {
        return 1;
    }
    let idx = char_pages.partition_point(|&(off, _)| off <= pos);
    if idx == 0 {
        char_pages[0].1
    } else {
        char_pages[idx - 1].1
    }
}

static HAS_YEAR_OR_PUB_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)\b(?:18|19|20)\d{2}[a-z]?\b|doi[:\s]|https?://|bioRxiv|arXiv|in\s+press|ahead\s+of\s+print",
    )
    .unwrap()
});

static EMBEDDED_NUM_LEFT_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)(?:/|doi[:\s]*10\.|https?://\S*|\d[-\u{2013}\u{2014}])$").unwrap()
});

static AFTER_URL_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)(?:10\.\d{4,9}/\S+|doi[:\.\s]\S+|https?://\S+)\s+$").unwrap()
});

static AFTER_END_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?:\(\d{4}[a-z]?\)\.?|\.\s*|\d+[-\u{2013}]\d+\.?)\s+$").unwrap()
});

static NODOT_AUTHOR_FOLLOW_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(&format!(
        r"^(?:{}(?:,|\s+[A-Z])|[A-Z]\.\s*[A-Z])",
        surname_pat()
    ))
    .unwrap()
});

fn is_upper_latin(ch: char) -> bool {
    ch.is_ascii_uppercase() || ('\u{00C0}'..='\u{024F}').contains(&ch)
}

fn find_numbered_anchors(
    full_text: &str,
    block_starts: &HashSet<usize>,
    require_delim: bool,
) -> Vec<(i32, usize, usize)> {
    let mut anchors: Vec<(i32, usize, usize)> = Vec::new();
    let n_len = full_text.len();
    let mut cursor = 0usize;
    let mut expected = 1i32;

    let find_num = |target_n: i32,
                    search_from: usize,
                    search_limit: usize,
                    prev_anchor: Option<usize>,
                    is_consecutive: bool|
     -> Option<(usize, usize)> {
        let sf = floor_char_boundary(full_text, search_from.min(n_len));
        let sl = floor_char_boundary(full_text, search_limit.min(n_len));
        if sf >= sl {
            return None;
        }
        let window = &full_text[sf..sl];
        let tok = target_n.to_string();

        for (rel_idx, _) in window.match_indices(&tok) {
            let num_start = sf + rel_idx;
            let num_end = num_start + tok.len();

            // Ensure not inside a larger number
            if full_text[..num_start]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_digit())
            {
                continue;
            }
            if full_text[num_end..]
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_digit())
            {
                continue;
            }

            let (abs_s, abs_body) = if require_delim {
                // Optional opening `[` or `(` right before number
                let open_ch = full_text[..num_start].chars().next_back();
                let abs_s = if matches!(open_ch, Some('[') | Some('(')) {
                    num_start - 1
                } else {
                    num_start
                };
                // Check preceding boundary before abs_s
                if let Some(prev_c) = full_text[..abs_s].chars().next_back() {
                    if !(prev_c.is_whitespace()
                        || matches!(prev_c, '.' | ')' | ']' | ';' | ':' | ','))
                    {
                        continue;
                    }
                }
                // Check closing delimiter `.` / `]` / `)` immediately after num_end
                let after_num = &full_text[num_end..];
                let Some(delim_c) = after_num.chars().next() else {
                    continue;
                };
                if !matches!(delim_c, '.' | ']' | ')') {
                    continue;
                }
                let after_delim = &after_num[delim_c.len_utf8()..];
                let ws_len = after_delim.len() - after_delim.trim_start().len();
                if ws_len == 0 {
                    continue;
                }
                let abs_body = num_end + delim_c.len_utf8() + ws_len;
                let body_rest = &full_text[abs_body..];
                let starts_valid_author = body_rest
                    .chars()
                    .next()
                    .is_some_and(is_upper_latin)
                    || [
                        "de ", "del ", "della ", "van ", "von ", "la ", "le ", "di ", "da ", "du ",
                        "ter ", "ten ", "d'", "d\u{2019}", "l'", "l\u{2019}", "al-", "el-",
                    ]
                    .iter()
                    .any(|p| body_rest.starts_with(p));
                if !starts_valid_author {
                    continue;
                }
                (abs_s, abs_body)
            } else {
                let abs_s = num_start;
                if let Some(prev_c) = full_text[..abs_s].chars().next_back() {
                    if !(prev_c.is_whitespace() || matches!(prev_c, '.' | ')' | ']' | ';' | ':')) {
                        continue;
                    }
                }
                let after_num = &full_text[num_end..];
                let ws_len = after_num.len() - after_num.trim_start().len();
                if ws_len == 0 {
                    continue;
                }
                let abs_body = num_end + ws_len;
                if !NODOT_AUTHOR_FOLLOW_RE.is_match(&full_text[abs_body..]) {
                    continue;
                }
                (abs_s, abs_body)
            };

            // Reject numbers inside DOIs, URLs, decimals, or page ranges
            let left_start = floor_char_boundary(full_text, abs_s.saturating_sub(85));
            let left_ctx = &full_text[left_start..abs_s];
            if EMBEDDED_NUM_LEFT_RE.is_match(left_ctx) {
                continue;
            }

            let at_blk = abs_s == 0
                || block_starts.contains(&abs_s)
                || block_starts.contains(&(abs_s + 1));
            let after_url = AFTER_URL_RE.is_match(left_ctx);
            let after_end = AFTER_END_RE.is_match(left_ctx);

            if !require_delim && !(at_blk || after_url || after_end) {
                continue;
            }

            if let Some(prev_start) = prev_anchor {
                let prev_span = &full_text[prev_start..abs_s];
                if prev_span.chars().count() < 32 {
                    continue;
                }
                if !HAS_YEAR_OR_PUB_RE.is_match(prev_span) {
                    // Allow a consecutive reference `N == prev_num + 1` even if ref `N-1`
                    // lacked a parseable year/DOI, provided `abs_s` sits at a clean boundary
                    // and ref `N` itself has a valid author and year/DOI/journal marker.
                    let clean_boundary =
                        at_blk || after_url || after_end || prev_span.trim_end().ends_with('.');
                    let next_end = floor_char_boundary(full_text, (abs_body + 360).min(n_len));
                    let next_chunk = &full_text[abs_body..next_end];
                    let next_has_author = !extract_authors_from_entry(next_chunk).0.is_empty()
                        || NODOT_AUTHOR_FOLLOW_RE.is_match(next_chunk);
                    let next_has_pub = HAS_YEAR_OR_PUB_RE.is_match(next_chunk);
                    if !(is_consecutive && clean_boundary && next_has_author && next_has_pub) {
                        continue;
                    }
                }
            }

            return Some((abs_s, abs_body));
        }
        None
    };

    while cursor < n_len && expected <= 350 {
        let mut found: Option<(i32, usize, usize)> = None;
        let max_skip = if anchors.is_empty() { 0 } else { 3 };
        let prev_anchor = anchors.last().map(|a| a.1);

        for delta in 0..=max_skip {
            let cand_n = expected + delta;
            let win_len = if delta == 0 && !anchors.is_empty() {
                3200
            } else if anchors.is_empty() {
                6000
            } else {
                1800
            };
            if let Some((s_off, b_off)) = find_num(
                cand_n,
                cursor,
                (cursor + win_len).min(n_len),
                prev_anchor,
                delta == 0,
            ) {
                found = Some((cand_n, s_off, b_off));
                break;
            }
        }
        if found.is_none() && !anchors.is_empty() {
            if let Some((s_off, b_off)) = find_num(
                expected,
                cursor,
                (cursor + 12000).min(n_len),
                prev_anchor,
                true,
            ) {
                found = Some((expected, s_off, b_off));
            }
        }
        let Some((n_val, s_off, b_off)) = found else {
            break;
        };
        anchors.push((n_val, s_off, b_off));
        expected = n_val + 1;
        cursor = (b_off + 20).min(n_len);
    }

    anchors
}

type AuthorYearMap = HashMap<(String, String), Vec<CitationEntry>>;

fn parse_numbered_bibliography(
    full_text: &str,
    char_pages: &[(usize, usize)],
    block_starts: &HashSet<usize>,
) -> (Vec<CitationEntry>, HashMap<i32, CitationEntry>, AuthorYearMap) {
    let anchors_delim = find_numbered_anchors(full_text, block_starts, true);
    let anchors_nodot = if anchors_delim.len() < 6 {
        find_numbered_anchors(full_text, block_starts, false)
    } else {
        Vec::new()
    };

    let anchors = if anchors_delim.len() >= anchors_nodot.len() {
        anchors_delim
    } else {
        anchors_nodot
    };
    if anchors.len() < 4 {
        return (Vec::new(), HashMap::new(), HashMap::new());
    }

    let mut entries = Vec::new();
    let mut by_number = HashMap::new();
    let mut by_author_year: AuthorYearMap = HashMap::new();

    for (i, &(num, s_off, b_off)) in anchors.iter().enumerate() {
        let end_off = if i + 1 < anchors.len() {
            anchors[i + 1].1
        } else {
            full_text.len()
        };
        let raw_chunk = full_text[s_off..end_off].trim();
        let body_chunk = full_text[b_off..end_off].trim();
        if raw_chunk.chars().count() < 18 {
            continue;
        }
        let (first_author, _) = extract_authors_from_entry(body_chunk);
        let year = extract_year(body_chunk);
        let pnum = page_at_offset(char_pages, s_off);
        let entry = CitationEntry {
            id: format!("ref_{num}"),
            number: Some(num),
            first_author: first_author.clone(),
            year: year.clone(),
            raw_text: raw_chunk.chars().take(480).collect(),
            page: pnum,
        };
        entries.push(entry.clone());
        by_number.insert(num, entry.clone());
        if !first_author.is_empty() {
            if let Some(yr) = year {
                let na = norm_author(&first_author);
                by_author_year
                    .entry((na.clone(), yr.clone()))
                    .or_default()
                    .push(entry.clone());
                if yr.len() > 4 {
                    by_author_year
                        .entry((na, yr[..4].to_string()))
                        .or_default()
                        .push(entry);
                }
            }
        }
    }

    (entries, by_number, by_author_year)
}

static AY_TERMINATOR_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)(?:doi[:\s]*10\.\d{4,9}/\S+|https?://\S+|10\.\d{4,9}/\S+|PMID:\s*\d+\.?|PMCID:\s*PMC\d+\.?|\[Epub\s+ahead\s+of\s+print\]\.?|\bin\s+press\.?|[A-Za-z]?\d+\s*[-\u{2013}\u{2014}]\s*[A-Za-z]?\d+(?:\.e\d+)?\.|[A-Za-z]?\d{2,6}(?:\.e\d+)?\.|\(\s*(?:18|19|20)\d{2}[a-z]?\s*\)\.?|(?:Press|University|Publishers?|Inc|Ltd|Edition|ed)\.)(?:\s*\.)?\s*$",
    )
    .unwrap()
});

static AY_INITIAL_END_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?:^|[\s\-\(])[A-Z]\.$").unwrap());
static AY_ET_AL_END_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)\bet\s+al\.$").unwrap());
static AY_NEXT_YEAR_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\b(?:19|20)\d{2}[a-z]?\b").unwrap());
static AY_NEXT_PAREN_YEAR_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\(\s*(?:19|20)\d{2}[a-z]?\s*\)").unwrap());
static AY_BLOCK_AUTHOR_START_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(&format!(
        r"^(?P<sn>{})(?:,|\s+(?:et\s+al\.?|[A-Z]|and\b|&)|\s*\()",
        surname_pat()
    ))
    .unwrap()
});

static AY_ENTRY_START_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(&format!(
        r"(?P<sn>{})(?:,\s+(?:[A-Z]\.(?:\s*[-\u{{2013}}]?\s*[A-Z]\.)*|(?P<init_bare>[A-Z]{{1,3}}))|\s+[A-Z]{{1,3}}(?:,|\.\s+(?:(?:19|20)\d{{2}}|[A-Z])|\s+(?:and|&)\s+[A-Z])|\s+et\s+al\.?\s*\(?(?:19|20)\d{{2}})",
        surname_pat()
    ))
    .unwrap()
});

static AY_COMMA_AND_END_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?:,|\band|&)\s*$").unwrap());

static AY_LONG_TERM_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)(?:doi[:\s]*10\.|https?://|PMID:\s*\d+)\S*\s*$").unwrap());

fn alpha_bucket(surname: &str) -> i32 {
    let ns = norm_author(surname);
    let core = PARTICLE_STRIP_RE.replace(&ns, "");
    let src = if core.is_empty() { ns.as_str() } else { core.as_ref() };
    match src.chars().next() {
        Some(ch) if ch.is_ascii_lowercase() => (ch as i32) - ('a' as i32),
        _ => -1,
    }
}

fn is_ay_stop_surname(sn: &str) -> bool {
    matches!(
        sn.to_ascii_lowercase().as_str(),
        "et" | "al"
            | "in"
            | "of"
            | "the"
            | "and"
            | "eds"
            | "ed"
            | "vol"
            | "no"
            | "pp"
            | "fig"
            | "table"
            | "doi"
            | "pmid"
            | "pmcid"
            | "nat"
            | "proc"
            | "acad"
            | "sci"
            | "dev"
            | "biol"
            | "cell"
            | "mol"
            | "genet"
            | "med"
            | "chem"
            | "phys"
            | "rev"
            | "annu"
            | "curr"
            | "trends"
            | "cold"
            | "spring"
            | "harb"
            | "new"
            | "york"
    )
}

fn matches_ay_entry_start_at_0(txt: &str) -> bool {
    let Some(caps) = AY_ENTRY_START_RE.captures(txt) else {
        return false;
    };
    let m0 = caps.get(0).unwrap();
    if m0.start() != 0 {
        return false;
    }
    if caps.name("init_bare").is_some() {
        let next_ok = txt[m0.end()..]
            .chars()
            .next()
            .is_none_or(|c| c.is_whitespace() || matches!(c, ',' | '.'));
        if !next_ok {
            return false;
        }
    }
    true
}

fn split_ay_stream(
    full_text: &str,
    char_pages: &[(usize, usize)],
    block_starts: &HashSet<usize>,
) -> Vec<(usize, String)> {
    let mut cands: Vec<(usize, String)> = Vec::new();
    let mut cand_positions: HashSet<usize> = HashSet::new();

    for caps in AY_ENTRY_START_RE.captures_iter(full_text) {
        let m0 = caps.get(0).unwrap();
        let pos = m0.start();
        if caps.name("init_bare").is_some() {
            let next_ok = full_text[m0.end()..]
                .chars()
                .next()
                .is_none_or(|c| c.is_whitespace() || matches!(c, ',' | '.'));
            if !next_ok {
                continue;
            }
        }
        if pos > 0
            && full_text[..pos]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphabetic())
        {
            continue;
        }
        let sn = caps.name("sn").unwrap().as_str().trim();
        if is_ay_stop_surname(sn) {
            continue;
        }
        if pos == 0 {
            cand_positions.insert(0);
            cands.push((0, sn.to_string()));
            continue;
        }
        let left_start = floor_char_boundary(full_text, pos.saturating_sub(75));
        let left_ctx = &full_text[left_start..pos];
        let left_trim = left_ctx.trim_end();
        if AY_COMMA_AND_END_RE.is_match(left_trim) {
            continue;
        }
        let has_ay_term = AY_TERMINATOR_RE.is_match(left_ctx);
        let has_block_period_split = !has_ay_term
            && block_starts.contains(&pos)
            && left_trim.ends_with('.')
            && !left_trim.ends_with(';')
            && !AY_INITIAL_END_RE.is_match(left_trim)
            && !AY_ET_AL_END_RE.is_match(left_trim)
            && {
                let next_end = floor_char_boundary(full_text, (pos + 150).min(full_text.len()));
                AY_NEXT_YEAR_RE.is_match(&full_text[pos..next_end])
            };
        if !has_ay_term && !has_block_period_split {
            continue;
        }
        cand_positions.insert(pos);
        cands.push((pos, sn.to_string()));
    }

    // Also allow splitting at fresh PDF paragraph block boundaries preceded by a sentence-ending `.`
    // when the new block starts with an uppercase surname and contains a `(YYYY)` year within ~140 chars
    // (recovers page-less bioRxiv / preprint author-year entries and consortium entries).
    let mut sorted_starts: Vec<usize> = block_starts.iter().copied().collect();
    sorted_starts.sort_unstable();
    for pos in sorted_starts {
        if pos >= full_text.len() || cand_positions.contains(&pos) || !full_text.is_char_boundary(pos)
        {
            continue;
        }
        if pos > 0 {
            let left_start = floor_char_boundary(full_text, pos.saturating_sub(75));
            let left_ctx = &full_text[left_start..pos];
            let left_trim = left_ctx.trim_end();
            if !left_trim.ends_with('.')
                || left_trim.ends_with(';')
                || AY_COMMA_AND_END_RE.is_match(left_trim)
                || AY_INITIAL_END_RE.is_match(left_trim)
                || AY_ET_AL_END_RE.is_match(left_trim)
            {
                continue;
            }
        }
        let next_end = floor_char_boundary(full_text, (pos + 150).min(full_text.len()));
        let next_slice = &full_text[pos..next_end];
        let Some(caps) = AY_BLOCK_AUTHOR_START_RE.captures(next_slice) else {
            continue;
        };
        let sn = caps.name("sn").unwrap().as_str().trim();
        if is_ay_stop_surname(sn) {
            continue;
        }
        if !AY_NEXT_PAREN_YEAR_RE.is_match(next_slice) {
            continue;
        }
        cand_positions.insert(pos);
        cands.push((pos, sn.to_string()));
    }
    cands.sort_by_key(|&(pos, _)| pos);

    if cands.is_empty() {
        return Vec::new();
    }

    let mut accepted: Vec<(usize, String)> = vec![cands[0].clone()];
    for (pos, sn) in cands.into_iter().skip(1) {
        let (prev_pos, prev_sn) = accepted.last().unwrap();
        let prev_seg = full_text[*prev_pos..pos].trim();
        if prev_seg.chars().count() < 42 {
            continue;
        }
        if !HAS_YEAR_OR_PUB_RE.is_match(prev_seg) {
            continue;
        }
        let k_prev = alpha_bucket(prev_sn);
        let k_cur = alpha_bucket(&sn);
        let first_word = norm_author(&sn);
        let k_cur_raw = alpha_bucket(first_word.split_whitespace().next().unwrap_or(&sn));
        if k_prev >= 0 && k_cur >= 0 {
            let best_k = k_cur.max(k_cur_raw);
            if best_k < k_prev - 1
                && !(prev_seg.chars().count() > 500 && AY_LONG_TERM_RE.is_match(prev_seg))
            {
                continue;
            }
        }
        accepted.push((pos, sn));
    }

    let mut out = Vec::new();
    for (i, (pos, _)) in accepted.iter().enumerate() {
        let end = if i + 1 < accepted.len() {
            accepted[i + 1].0
        } else {
            full_text.len()
        };
        let chunk = full_text[*pos..end].trim();
        if chunk.chars().count() >= 35 && HAS_YEAR_OR_PUB_RE.is_match(chunk) {
            out.push((page_at_offset(char_pages, *pos), chunk.to_string()));
        }
    }
    out
}

fn group_hanging_indent_refs(
    clean_blocks: &[(&TextBlock, String)],
) -> Option<Vec<(usize, String)>> {
    if clean_blocks.len() < 12 {
        return None;
    }

    let mut xs_by_col: HashMap<usize, Vec<f32>> = HashMap::new();
    for (b, _) in clean_blocks {
        let col = if b.bbox[0] < 0.46 { 0 } else { 1 };
        xs_by_col.entry(col).or_default().push(b.bbox[0]);
    }
    let mut base_x: HashMap<usize, f32> = HashMap::new();
    for (col, mut xs) in xs_by_col {
        xs.sort_by(|a, b| a.total_cmp(b));
        let idx = ((0.18 * xs.len() as f32) as usize).min(xs.len() - 1);
        base_x.insert(col, xs[idx]);
    }

    let mut flush_cnt = 0usize;
    let mut flush_author_cnt = 0usize;
    let mut indent_cnt = 0usize;
    for (b, txt) in clean_blocks {
        let col = if b.bbox[0] < 0.46 { 0 } else { 1 };
        let dx = b.bbox[0] - base_x[&col];
        if dx <= 0.007 {
            flush_cnt += 1;
            if matches_ay_entry_start_at_0(txt) {
                flush_author_cnt += 1;
            }
        } else if (0.010..=0.08).contains(&dx) {
            indent_cnt += 1;
        }
    }

    if flush_cnt < 8 || indent_cnt < 8 || (flush_author_cnt as f32) < 0.75 * (flush_cnt as f32) {
        return None;
    }

    let mut grouped: Vec<(usize, Vec<String>)> = Vec::new();
    for (b, txt) in clean_blocks {
        let col = if b.bbox[0] < 0.46 { 0 } else { 1 };
        let dx = b.bbox[0] - base_x[&col];
        let is_indented = dx >= 0.009;
        if is_indented && !grouped.is_empty() {
            let (_, parts) = grouped.last_mut().unwrap();
            if parts.last().is_some_and(|p| p.ends_with('-'))
                && txt.chars().next().is_some_and(|c| c.is_lowercase())
            {
                let last = parts.last_mut().unwrap();
                last.pop();
                last.push_str(txt);
            } else {
                parts.push(txt.clone());
            }
        } else {
            grouped.push((b.page, vec![txt.clone()]));
        }
    }

    let mut merged_entries: Vec<(usize, String)> = Vec::new();
    for (p, parts) in grouped {
        let joined = parts.join(" ");
        let entry_txt = WS_COLLAPSE_RE.replace_all(joined.trim(), " ").into_owned();
        if entry_txt.chars().count() >= 35 {
            merged_entries.push((p, entry_txt));
        }
    }

    let with_yr = merged_entries
        .iter()
        .filter(|(_, t)| HAS_YEAR_OR_PUB_RE.is_match(t))
        .count();
    if merged_entries.len() >= 8 && (with_yr as f32) >= 0.70 * (merged_entries.len() as f32) {
        Some(merged_entries)
    } else {
        None
    }
}

fn parse_author_year_bibliography(
    clean_blocks: &[(&TextBlock, String)],
    full_text: &str,
    char_pages: &[(usize, usize)],
    block_starts: &HashSet<usize>,
) -> (
    Vec<CitationEntry>,
    AuthorYearMap,
    HashMap<String, Option<String>>,
) {
    let raw_items = if let Some(items) = group_hanging_indent_refs(clean_blocks) {
        let empty_starts: HashSet<usize> = HashSet::new();
        let mut refined = Vec::with_capacity(items.len());
        for (p, t) in items {
            if t.chars().count() > 520 {
                let sub = split_ay_stream(&t, &[(0, p)], &empty_starts);
                if sub.len() >= 2 {
                    refined.extend(sub);
                    continue;
                }
            }
            refined.push((p, t));
        }
        refined
    } else {
        split_ay_stream(full_text, char_pages, block_starts)
    };

    let mut entries = Vec::new();
    let mut by_author_year: AuthorYearMap = HashMap::new();
    let mut second_author_by_id: HashMap<String, Option<String>> = HashMap::new();

    for (pnum, chunk) in raw_items {
        let (first_author, second_author) = extract_authors_from_entry(&chunk);
        let Some(year) = extract_year(&chunk) else {
            continue;
        };
        if first_author.is_empty() {
            continue;
        }
        let cid = format!("ref_ay_{}", entries.len() + 1);
        let entry = CitationEntry {
            id: cid.clone(),
            number: None,
            first_author: first_author.clone(),
            year: Some(year.clone()),
            raw_text: chunk.chars().take(480).collect(),
            page: pnum,
        };
        entries.push(entry.clone());
        second_author_by_id.insert(cid, second_author.as_deref().map(norm_author));

        let na = norm_author(&first_author);
        by_author_year
            .entry((na.clone(), year.clone()))
            .or_default()
            .push(entry.clone());
        if year.len() > 4 {
            by_author_year
                .entry((na.clone(), year[..4].to_string()))
                .or_default()
                .push(entry.clone());
        }
        let core = PARTICLE_STRIP_RE.replace(&na, "").into_owned();
        if !core.is_empty() && core != na {
            by_author_year
                .entry((core.clone(), year.clone()))
                .or_default()
                .push(entry.clone());
            if year.len() > 4 {
                by_author_year
                    .entry((core, year[..4].to_string()))
                    .or_default()
                    .push(entry);
            }
        }
    }

    (entries, by_author_year, second_author_by_id)
}

// ---------------------------------------------------------------------------
// Step 2: In-text citation detection across all 4 major journal styles
// ---------------------------------------------------------------------------

static BRACKET_CITE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"\[\s*(?P<nums>\d{1,3}(?:\s*[-\u{2013}\u{2014}\u{2212},;]\s*\d{1,3})*)\s*\]")
        .unwrap()
});

static PAREN_CITE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"\(\s*(?P<nums>\d{1,3}(?:\s*[-\u{2013}\u{2014}\u{2212},]\s*\d{1,3})*)\s*\)")
        .unwrap()
});

static PAREN_BEFORE_BLOCK_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)(?:\b(?:Fig(?:ure)?s?\.?|Table|Eq(?:uation)?s?\.?|Panel|Step|Cluster|Group|Model|Scheme|Movie|Dataset|Note|Item|Stage|Day|Week|Month|Year|Hour|Experiment|Exp|Sample|Patient|Case|Clone|Line|No\.?|Vol\.?|KD|KO|OE|WT|NC|n|p|P|E|t|r|R|F|df|SD|SE|SEM)\s*=?|[=<>±×]\s*)$",
    )
    .unwrap()
});

static PAREN_AFTER_UNIT_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"^\s*(?:%|°|μ|µ|mm|cm|nm|mL|ml|μL|µl|mg|kg|g\b|h\b|hr|min|sec|bp|kb|Mb|Hz|kDa|mM|μM|nM|fold|×)",
    )
    .unwrap()
});

static PAREN_LIST_BEFORE_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?:^|[.:;])\s*$").unwrap());
static PAREN_LIST_AFTER_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^\s+[A-Za-z]").unwrap());

static SUP_MATH_PREV_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?:^(?:[×x\*]?10|mm|cm|μm|µm|nm|km|m|s|kg|mg|L|mL|μL|µL|M|mM|μM|nM|R|r|χ|CD\d+|Hox[a-d]\d+|Cre\w*|Eed|Fl|Tg)$|(?:×|x|\*)10$|[\+\-\u{2212}]$)",
    )
    .unwrap()
});

static AFFIL_STRONG_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)(?:\b(?:Present\s+address|Current\s+address|These\s+authors\s+contributed\s+equally|Equal\s+contribution|Correspondence|Lead\s+contact|Senior\s+author|e-?mail\s*:)\b|@\w[\w.\-]*\.[a-z]{2,})",
    )
    .unwrap()
});

static AFFIL_BLOCK_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)(?:\b(?:Department\s+of|University(?:\s+of)?|Institute(?:\s+of)?|School\s+of(?:\s+Medicine)?|Hospital|Center\s+for|Centre\s+for|Laboratory\s+of|Medical\s+Center|Howard\s+Hughes|Broad\s+Institute|Max\s+Planck|Division\s+of|Faculty\s+of|College\s+of|Wellcome|Whitehead|Salk\s+Institute|Memorial\s+Sloan|Dana-Farber|Correspondence|e-?mail\s*:|Present\s+address|Current\s+address|These\s+authors\s+contributed\s+equally)\b|@\w[\w.\-]*\.[a-z]{2,})",
    )
    .unwrap()
});

static SUP_NUM_TOK_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"^\d{1,3}(?:[-\u{2013}\u{2014}\u{2212},]\d{1,3})*$").unwrap()
});

static SUP_JOINER_TOK_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^[-,;\u{2013}\u{2014}\u{2212}]$").unwrap());

static AUTHOR_YEAR_CITE_RE: Lazy<Regex> = Lazy::new(|| {
    let sn = surname_pat();
    let yr_list = r"(?:18|19|20)\d{2}[a-z]?(?:\s*,\s*(?:(?:18|19|20)\d{2}[a-z]?|[a-z]\b))*";
    Regex::new(&format!(
        r"(?P<author>{sn})(?:\s+et\s+al\.?|\s+(?:&|and)\s+(?P<author2>{sn}))?,?\s*(?P<lparen>\()?(?P<years>{yr_list})(?P<rparen>\))?"
    ))
    .unwrap()
});

static YEAR_SINGLE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^(?:18|19|20)\d{2}[a-z]?$").unwrap());
static YEAR_SUFFIX_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^[a-z]$").unwrap());
static COMMA_SPLIT_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\s*,\s*").unwrap());

fn expand_year_list(spec: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut last_base: Option<String> = None;
    for part in COMMA_SPLIT_RE.split(spec) {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        if YEAR_SINGLE_RE.is_match(p) {
            last_base = Some(p[..4].to_string());
            out.push(p.to_string());
        } else if YEAR_SUFFIX_RE.is_match(p) {
            if let Some(ref base) = last_base {
                out.push(format!("{base}{p}"));
            }
        }
    }
    out
}

fn is_sup_num_tok(w: &WordToken) -> bool {
    if !w.is_superscript {
        return false;
    }
    let cl = w.text.trim_matches(['.', ',', ';', ':', '(', ')', '[', ']']);
    !cl.is_empty() && SUP_NUM_TOK_RE.is_match(cl)
}

fn is_joiner_tok(w: &WordToken) -> bool {
    SUP_JOINER_TOK_RE.is_match(w.text.trim())
}

fn estimate_body_font_size(blocks_by_page: &BTreeMap<usize, Vec<TextBlock>>) -> f32 {
    let mut samples: Vec<(f32, usize)> = Vec::new();
    for blocks in blocks_by_page.values() {
        for b in blocks {
            if b.role == "body" && b.font_size > 1.0 {
                let n = b.text.chars().count();
                if n > 100 {
                    samples.push((b.font_size, n));
                }
            }
        }
    }
    if samples.is_empty() {
        for blocks in blocks_by_page.values() {
            for b in blocks {
                if b.role == "body" && b.font_size > 1.0 {
                    let n = b.text.chars().count();
                    if n > 20 {
                        samples.push((b.font_size, n));
                    }
                }
            }
        }
    }
    if samples.is_empty() {
        return 9.0;
    }
    samples.sort_by(|a, b| a.0.total_cmp(&b.0));
    let total_w: usize = samples.iter().map(|s| s.1).sum();
    let mut acc_w = 0usize;
    let mut med = samples[samples.len() / 2].0;
    for &(sz, w) in &samples {
        acc_w += w;
        if (acc_w as f32) >= (total_w as f32) * 0.5 {
            med = sz;
            break;
        }
    }
    med
}

/// Returns true when a block uses leading/prefix affiliation numbering (e.g. `^1Department ... ^2Broad ...`)
/// rather than inline body citations following prose words.
fn block_has_affil_sup_pattern(block: &TextBlock) -> bool {
    let words = &block.words;
    if words.is_empty() {
        return false;
    }
    let starts_upper = |idx: usize| -> bool {
        words
            .get(idx)
            .and_then(|w| w.text.chars().next())
            .is_some_and(|c| c.is_uppercase())
    };
    if is_sup_num_tok(&words[0]) && starts_upper(1) {
        return true;
    }
    let mut prefix_sup_hits = 0usize;
    for i in 0..words.len() {
        if !is_sup_num_tok(&words[i]) {
            continue;
        }
        let after_delim = i == 0
            || words[i - 1]
                .text
                .trim_end()
                .ends_with(['.', ';', ',']);
        if after_delim && starts_upper(i + 1) {
            prefix_sup_hits += 1;
        }
    }
    prefix_sup_hits >= 2
}

fn is_affiliation_block(block: &TextBlock, pnum: usize, body_size: f32) -> bool {
    if pnum > 2 || block.role == "caption" {
        return false;
    }
    let y0 = block.bbox[1];
    let is_footnote_font = block.font_size > 0.5 && block.font_size < body_size * 0.90;
    let is_slightly_smaller = block.font_size > 0.5 && block.font_size < body_size * 0.94;

    if AFFIL_STRONG_RE.is_match(&block.text)
        && (y0 < 0.48 || y0 > 0.72 || is_footnote_font)
    {
        return true;
    }
    if AFFIL_BLOCK_RE.is_match(&block.text) {
        if y0 < 0.48 || is_footnote_font {
            return true;
        }
        if y0 > 0.76 && (is_slightly_smaller || block_has_affil_sup_pattern(block)) {
            return true;
        }
    }
    if y0 > 0.76 && is_footnote_font && block_has_affil_sup_pattern(block) {
        return true;
    }
    false
}

fn detect_superscript_mentions(
    block: &TextBlock,
    pnum: usize,
    by_number: &HashMap<i32, CitationEntry>,
    max_num: i32,
    body_size: f32,
) -> Vec<(String, Vec<[f32; 4]>, Vec<String>)> {
    if block.words.is_empty() {
        return Vec::new();
    }
    if is_affiliation_block(block, pnum, body_size) {
        return Vec::new();
    }

    let words = &block.words;
    let n = words.len();
    let mut results = Vec::new();
    let mut i = 0usize;

    while i < n {
        let w = &words[i];
        if !is_sup_num_tok(w) {
            i += 1;
            continue;
        }
        if pnum == 1 && w.bbox[1] < 0.36 {
            i += 1;
            continue;
        }
        if pnum == 2 && w.bbox[1] < 0.25 && (block.text.contains('*') || block.text.contains('†')) {
            i += 1;
            continue;
        }
        if i > 0 && words[i - 1].line_idx == w.line_idx {
            let prev_t = words[i - 1]
                .text
                .trim()
                .trim_start_matches(['(', '[', '{']);
            if SUP_MATH_PREV_RE.is_match(prev_t) {
                i += 1;
                continue;
            }
        }

        let mut grp: Vec<WordToken> = vec![w.clone()];
        let mut j = i + 1;
        while j < n && words[j].line_idx == w.line_idx {
            let gap = words[j].bbox[0] - grp.last().unwrap().bbox[2];
            if gap > 0.016 || gap < -0.01 {
                break;
            }
            if is_sup_num_tok(&words[j]) {
                grp.push(words[j].clone());
                j += 1;
            } else if is_joiner_tok(&words[j])
                && (j + 1 < n)
                && words[j + 1].line_idx == w.line_idx
                && is_sup_num_tok(&words[j + 1])
            {
                let gap2 = words[j + 1].bbox[0] - words[j].bbox[2];
                if gap2 <= 0.016 {
                    grp.push(words[j].clone());
                    grp.push(words[j + 1].clone());
                    j += 2;
                } else {
                    break;
                }
            } else {
                break;
            }
        }

        let mut combined = String::new();
        for (idx_g, gw) in grp.iter().enumerate() {
            let s = gw.text.trim_matches(['.', ';', ':', '(', ')', '[', ']']);
            if idx_g > 0
                && combined.chars().next_back().is_some_and(|c| c.is_ascii_digit())
                && s.chars().next().is_some_and(|c| c.is_ascii_digit())
            {
                combined.push(',');
            }
            combined.push_str(s);
        }
        let combined = combined.trim_matches(['.', ',', ';', ':']).to_string();

        let nums = expand_num_list(&combined, max_num);
        let cids: Vec<String> = nums
            .into_iter()
            .filter_map(|num| by_number.get(&num).map(|e| e.id.clone()))
            .take(12)
            .collect();
        if !cids.is_empty() {
            let rects = merge_line_rects(&grp);
            if !rects.is_empty() {
                results.push((combined, rects, cids));
            }
        }
        i = j;
    }

    results
}

/// Parse bibliography entries across major journal styles and link all in-text citations.
pub fn extract_citations(
    blocks_by_page: &BTreeMap<usize, Vec<TextBlock>>,
) -> (Vec<CitationEntry>, Vec<CitationMention>) {
    let ref_blocks: Vec<&TextBlock> = blocks_by_page
        .values()
        .flat_map(|pb| pb.iter())
        .filter(|b| b.role == "reference")
        .collect();
    if ref_blocks.is_empty() {
        return (Vec::new(), Vec::new());
    }

    let clean_blocks = prepare_clean_ref_blocks(&ref_blocks);
    if clean_blocks.is_empty() {
        return (Vec::new(), Vec::new());
    }

    let (full_text, char_pages, block_starts) = build_ref_stream(&clean_blocks);

    // Step 1: Parse bibliography (numbered first; fallback to author-year)
    let (mut entries, by_number, mut by_author_year) =
        parse_numbered_bibliography(&full_text, &char_pages, &block_starts);
    let mut second_author_by_id: HashMap<String, Option<String>> = HashMap::new();
    let is_numbered_style = by_number.len() >= 4;

    if !is_numbered_style {
        let (ay_entries, ay_map, ay_sec) =
            parse_author_year_bibliography(&clean_blocks, &full_text, &char_pages, &block_starts);
        entries = ay_entries;
        by_author_year = ay_map;
        second_author_by_id = ay_sec;
    }

    if entries.is_empty() {
        return (Vec::new(), Vec::new());
    }

    let max_num = by_number.keys().copied().max().unwrap_or(0);
    let body_size = estimate_body_font_size(blocks_by_page);
    let mut mentions: Vec<CitationMention> = Vec::new();
    let mut cm_counter = 0usize;

    if is_numbered_style {
        let mut bracket_raw: Vec<(usize, String, Vec<[f32; 4]>, Vec<String>)> = Vec::new();
        let mut sup_raw: Vec<(usize, String, Vec<[f32; 4]>, Vec<String>)> = Vec::new();
        let mut paren_raw: Vec<(usize, String, Vec<[f32; 4]>, Vec<String>, Vec<i32>)> = Vec::new();

        for (&pnum, blocks) in blocks_by_page {
            for block in blocks {
                if matches!(
                    block.role.as_str(),
                    "header_footer" | "reference" | "figure_text" | "heading"
                ) {
                    continue;
                }
                let txt = &block.text;

                // 2a. Bracketed citations (strict: reject entire match if any item is 0, invalid, or > max_num)
                for caps in BRACKET_CITE_RE.captures_iter(txt) {
                    let m0 = caps.get(0).unwrap();
                    let Some(raw_nums) =
                        expand_num_list_strict_raw(caps.name("nums").unwrap().as_str(), max_num)
                    else {
                        continue;
                    };
                    let nums = dedup_preserve_order(&raw_nums);
                    let cids: Vec<String> = nums
                        .into_iter()
                        .filter_map(|n| by_number.get(&n).map(|e| e.id.clone()))
                        .take(12)
                        .collect();
                    if cids.is_empty() {
                        continue;
                    }
                    let rects = rects_for_char_span(block, m0.start(), m0.end());
                    if !rects.is_empty() {
                        bracket_raw.push((pnum, m0.as_str().to_string(), rects, cids));
                    }
                }

                // 2b. Grouped superscript citations
                for (raw_s, rects, cids) in
                    detect_superscript_mentions(block, pnum, &by_number, max_num, body_size)
                {
                    sup_raw.push((pnum, raw_s, rects, cids));
                }

                // 2c. Parenthesized numeric citations
                for caps in PAREN_CITE_RE.captures_iter(txt) {
                    let m0 = caps.get(0).unwrap();
                    let Some(raw_nums) =
                        expand_num_list_strict_raw(caps.name("nums").unwrap().as_str(), max_num)
                    else {
                        continue;
                    };
                    // Reject sample-size / count tuples with duplicate numbers like `(25, 25, 33)`
                    // or non-ascending 3+ tuples like `(37, 40, 24)`.
                    let nums = dedup_preserve_order(&raw_nums);
                    if raw_nums.len() >= 2 && nums.len() != raw_nums.len() {
                        continue;
                    }
                    if raw_nums.len() >= 3 && !raw_nums.windows(2).all(|w| w[0] < w[1]) {
                        continue;
                    }
                    if nums.is_empty() || !nums.iter().all(|n| by_number.contains_key(n)) {
                        continue;
                    }
                    let cids: Vec<String> = nums
                        .iter()
                        .filter_map(|n| by_number.get(n).map(|e| e.id.clone()))
                        .take(12)
                        .collect();
                    if cids.is_empty() {
                        continue;
                    }
                    let b_start = floor_char_boundary(txt, m0.start().saturating_sub(28));
                    let a_end = floor_char_boundary(txt, (m0.end() + 20).min(txt.len()));
                    let before = &txt[b_start..m0.start()];
                    let after = &txt[m0.end()..a_end];
                    if PAREN_BEFORE_BLOCK_RE.is_match(before) {
                        continue;
                    }
                    if PAREN_AFTER_UNIT_RE.is_match(after) {
                        continue;
                    }
                    if nums.len() == 1
                        && nums[0] <= 9
                        && (m0.start() == 0 || PAREN_LIST_BEFORE_RE.is_match(before))
                        && PAREN_LIST_AFTER_RE.is_match(after)
                    {
                        continue;
                    }
                    let rects = rects_for_char_span(block, m0.start(), m0.end());
                    if !rects.is_empty() {
                        paren_raw.push((pnum, m0.as_str().to_string(), rects, cids, nums));
                    }
                }
            }
        }

        let mut chosen = Vec::new();
        let max_bs = bracket_raw.len().max(sup_raw.len()) as f32;
        let has_paren_num_ge_5 = paren_raw
            .iter()
            .any(|(_, _, _, _, nums)| nums.iter().any(|&n| n >= 5));
        let use_paren = (paren_raw.len() >= 5 && (paren_raw.len() as f32) >= 0.35 * max_bs)
            || (bracket_raw.is_empty()
                && sup_raw.is_empty()
                && by_number.len() >= 10
                && (paren_raw.len() >= 2 || (paren_raw.len() == 1 && has_paren_num_ge_5)));
        chosen.extend(bracket_raw);
        if use_paren {
            let p_len = paren_raw.len() as f32;
            chosen.extend(
                paren_raw
                    .into_iter()
                    .map(|(p, r, rects, cids, _)| (p, r, rects, cids)),
            );
            if (sup_raw.len() as f32) >= 0.4 * p_len {
                chosen.extend(sup_raw);
            }
        } else {
            chosen.extend(sup_raw);
        }

        for (pnum, raw_t, rects, cids) in chosen {
            cm_counter += 1;
            mentions.push(CitationMention {
                id: format!("cm_{cm_counter}"),
                page: pnum,
                raw_text: raw_t,
                rects,
                citation_ids: cids,
            });
        }
    } else if !by_author_year.is_empty() {
        for (&pnum, blocks) in blocks_by_page {
            for block in blocks {
                if matches!(
                    block.role.as_str(),
                    "header_footer" | "reference" | "figure_text" | "heading"
                ) {
                    continue;
                }
                let txt = &block.text;
                for caps in AUTHOR_YEAR_CITE_RE.captures_iter(txt) {
                    let m0 = caps.get(0).unwrap();
                    // Guard against matching mid-word
                    if m0.start() > 0
                        && txt[..m0.start()]
                            .chars()
                            .next_back()
                            .is_some_and(|c| c.is_alphabetic())
                    {
                        continue;
                    }
                    let author_raw = caps.name("author").unwrap().as_str();
                    let author2_raw = caps.name("author2").map(|m| m.as_str());
                    let years = expand_year_list(caps.name("years").unwrap().as_str());
                    if years.is_empty() {
                        continue;
                    }

                    let na = norm_author(author_raw);
                    let na_core = PARTICLE_STRIP_RE.replace(&na, "").into_owned();
                    let na2 = author2_raw.map(norm_author);

                    let mut matched_ids: Vec<String> = Vec::new();
                    for yr in years {
                        let yr4 = &yr[..4.min(yr.len())];
                        let cands = by_author_year
                            .get(&(na.clone(), yr.clone()))
                            .or_else(|| by_author_year.get(&(na_core.clone(), yr.clone())))
                            .or_else(|| by_author_year.get(&(na.clone(), yr4.to_string())))
                            .or_else(|| by_author_year.get(&(na_core.clone(), yr4.to_string())));
                        let Some(cands) = cands else {
                            continue;
                        };
                        let picked: Vec<&CitationEntry> = if cands.len() > 1 {
                            if let Some(ref target2) = na2 {
                                let sec: Vec<&CitationEntry> = cands
                                    .iter()
                                    .filter(|e| {
                                        second_author_by_id
                                            .get(&e.id)
                                            .and_then(|o| o.as_deref())
                                            == Some(target2.as_str())
                                    })
                                    .collect();
                                if !sec.is_empty() {
                                    sec
                                } else {
                                    cands.iter().collect()
                                }
                            } else {
                                cands.iter().collect()
                            }
                        } else {
                            cands.iter().collect()
                        };

                        for e in picked {
                            if !matched_ids.contains(&e.id) {
                                matched_ids.push(e.id.clone());
                            }
                        }
                    }

                    if matched_ids.is_empty() {
                        continue;
                    }

                    let span_s = m0.start();
                    let mut span_e = m0.end();
                    if caps.name("rparen").is_some() && caps.name("lparen").is_none() {
                        span_e -= 1;
                    }
                    let raw_clean = txt[span_s..span_e].trim().to_string();
                    let rects = rects_for_char_span(block, span_s, span_e);
                    if rects.is_empty() {
                        continue;
                    }
                    cm_counter += 1;
                    matched_ids.truncate(10);
                    mentions.push(CitationMention {
                        id: format!("cm_{cm_counter}"),
                        page: pnum,
                        raw_text: raw_clean,
                        rects,
                        citation_ids: matched_ids,
                    });
                }
            }
        }
    }

    (entries, mentions)
}

// ---------------------------------------------------------------------------
// Reference title splitter (exact port of HoverCard.tsx `splitCitationTitle`)
// ---------------------------------------------------------------------------

static TITLE_ABBREV_END_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)(?:^|[\s(])(?:vs|e\.g|i\.e|fig|figs|dr|st|no|vol|approx|spp|sp|et\s+al)$")
        .unwrap()
});
static TITLE_SPECIES_INIT_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?:^|[\s(\-])([A-Z])$").unwrap());
static TITLE_LOWER_AFTER_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^\s+[a-z]").unwrap());
static TITLE_DOI_TAIL_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)\s+(?:https?://|doi:|10\.\d{4,9}/)").unwrap());
static TITLE_BAD_CORE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)^(?:https?://|doi:|10\.\d{4}|pp\.|\d+[,:\-\s])").unwrap());
static TITLE_PAREN_YR_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\(\s*(?:19|20)\d{2}[a-z]?\s*\)\s*[.:,]\s+").unwrap());
static TITLE_ET_AL_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)\bet\s+al\.?\s*[,.:]\s+").unwrap());
static TITLE_STARTS_PAREN_YR_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^\(\s*(?:19|20)\d{2}").unwrap());
static TITLE_DOT_SP_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\.\s+").unwrap());
static TITLE_LEAD_NUM_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^\s*\d{1,4}$").unwrap());
static TITLE_AUTH_CONT_1_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"^(?:&|and\b|[A-Z]\.(?:\s|$|-)|[A-Z][a-zA-Z\u{00C0}-\u{024F}'\-]+,\s+[A-Z]\.)")
        .unwrap()
});
static TITLE_AUTH_CONT_2_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^[A-Z][a-zA-Z\u{00C0}-\u{024F}'\-]+\s+[A-Z]{1,4}[,.]").unwrap());
static TITLE_AUTH_CONT_3_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^[A-Z]\.\s+[A-Z][a-z]+").unwrap());
static TITLE_SCI_AUTH_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"^(?:\d+\.\s+)?(?:[A-Z]\.\s+)+[A-Z][a-zA-Z\u{00C0}-\u{024F}'\-]+(?:,\s+(?:and\s+)?(?:[A-Z]\.\s+)+[A-Z][a-zA-Z\u{00C0}-\u{024F}'\-]+)*,\s+",
    )
    .unwrap()
});

fn find_citation_title_end(text: &str, start: usize) -> Option<usize> {
    for (rel_i, ch) in text[start..].char_indices() {
        let i = start + rel_i;
        if !matches!(ch, '.' | '?' | '!') {
            continue;
        }
        let next_off = i + ch.len_utf8();
        let after = &text[next_off..];
        if !after.is_empty() && !after.starts_with(char::is_whitespace) {
            continue;
        }
        if ch == '.' {
            let before = &text[start..i];
            let prev_digit = before.chars().next_back().is_some_and(|c| c.is_ascii_digit());
            let next_digit = after.chars().next().is_some_and(|c| c.is_ascii_digit());
            if prev_digit && next_digit {
                continue;
            }
            if TITLE_SPECIES_INIT_RE.is_match(before) && TITLE_LOWER_AFTER_RE.is_match(after) {
                continue;
            }
            if TITLE_ABBREV_END_RE.is_match(before) {
                continue;
            }
            if before.chars().count() < 10 {
                continue;
            }
        }
        return Some(next_off);
    }
    if let Some(m) = TITLE_DOI_TAIL_RE.find(&text[start..]) {
        if text[start..start + m.start()].chars().count() >= 12 {
            return Some(start + m.start());
        }
    }
    None
}

/// Split a raw bibliography citation string into `(before, title, after)` so the paper's title
/// can be rendered in bold while preserving the full reference text.
pub fn split_citation_title(
    raw_text: &str,
    known_title: Option<&str>,
) -> Option<(String, String, String)> {
    let text = raw_text;
    if text.chars().count() < 20 {
        return None;
    }

    let make_result = |s: usize, e: usize| -> Option<(String, String, String)> {
        if e <= s || e > text.len() || !text.is_char_boundary(s) || !text.is_char_boundary(e) {
            return None;
        }
        let slice = &text[s..e];
        let title = slice.trim();
        let core = title.trim_end_matches(['.', '?', '!']).trim();
        let core_len = core.chars().count();
        if !(10..=320).contains(&core_len) {
            return None;
        }
        if core.split_whitespace().count() < 2 {
            return None;
        }
        if TITLE_BAD_CORE_RE.is_match(core) {
            return None;
        }
        let lead_trim = slice.len() - slice.trim_start().len();
        let start = s + lead_trim;
        let end = start + title.len();
        Some((
            text[..start].to_string(),
            text[start..end].to_string(),
            text[end..].to_string(),
        ))
    };

    // 0. Known library title match
    if let Some(kt) = known_title {
        let kt_trim = kt.trim();
        if kt_trim.chars().count() >= 12 {
            let kt_core = kt_trim.trim_end_matches(['.', '?', '!']);
            let words: Vec<&str> = kt_core
                .split(|c: char| !c.is_ascii_alphanumeric())
                .filter(|w| w.len() >= 2)
                .collect();
            if words.len() >= 3 {
                let pat = format!(
                    "(?i){}",
                    words
                        .iter()
                        .map(|w| regex::escape(w))
                        .collect::<Vec<_>>()
                        .join("[^A-Za-z0-9]{1,6}")
                );
                if let Ok(re) = Regex::new(&pat) {
                    if let Some(m) = re.find(text) {
                        let mut end = m.end();
                        if let Some(ch) = text[end..].chars().next() {
                            if matches!(ch, '.' | '?' | '!') {
                                end += ch.len_utf8();
                            }
                        }
                        if let Some(res) = make_result(m.start(), end) {
                            return Some(res);
                        }
                    }
                }
            }
        }
    }

    // 1. Author (Year). Title. Journal...
    if let Some(m) = TITLE_PAREN_YR_RE.find(text) {
        if (m.start() as f32) < (text.len() as f32) * 0.75 {
            let start = m.end();
            if let Some(end) = find_citation_title_end(text, start) {
                if let Some(res) = make_result(start, end) {
                    return Some(res);
                }
            }
        }
    }

    // 2. Science / Nature / Vancouver with `et al., ` or `et al. `
    if let Some(m) = TITLE_ET_AL_RE.find(text) {
        if (m.start() as f32) < (text.len() as f32) * 0.75 {
            let start = m.end();
            if !TITLE_STARTS_PAREN_YR_RE.is_match(&text[start..]) {
                if let Some(end) = find_citation_title_end(text, start) {
                    if let Some(res) = make_result(start, end) {
                        return Some(res);
                    }
                }
            }
        }
    }

    // 3. Nature & Vancouver boundary scanning
    for m in TITLE_DOT_SP_RE.find_iter(text) {
        let pos = m.start();
        let start = m.end();
        if (start as f32) > (text.len() as f32) * 0.65 {
            break;
        }
        if TITLE_LEAD_NUM_RE.is_match(&text[..pos]) {
            continue;
        }
        let rest = &text[start..];
        if TITLE_AUTH_CONT_1_RE.is_match(rest)
            || TITLE_AUTH_CONT_2_RE.is_match(rest)
            || TITLE_AUTH_CONT_3_RE.is_match(rest)
        {
            continue;
        }
        if let Some(end) = find_citation_title_end(text, start) {
            if let Some(res) = make_result(start, end) {
                return Some(res);
            }
        }
    }

    // 4. Science style without `et al.`
    if let Some(m) = TITLE_SCI_AUTH_RE.find(text) {
        let start = m.end();
        if let Some(end) = find_citation_title_end(text, start) {
            if let Some(res) = make_result(start, end) {
                return Some(res);
            }
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text_layout::WordToken;

    fn mk_block(page: usize, text: &str, role: &str, y0: f32) -> TextBlock {
        let mut words = Vec::new();
        let mut spans = Vec::new();
        let mut cur = 0usize;
        let mut x = 0.08f32;
        for part in text.split(' ') {
            if part.is_empty() {
                cur += 1;
                continue;
            }
            let start = cur;
            let end = start + part.len();
            let w = (part.len() as f32 * 0.008).min(0.25);
            words.push(WordToken {
                text: part.to_string(),
                bbox: [x, y0, x + w, y0 + 0.015],
                line_idx: 0,
                font_size: 9.0,
                is_bold: false,
                is_italic: false,
                is_superscript: false,
                char_x: Vec::new(),
            });
            spans.push((start, end));
            x += w + 0.004;
            cur = end + 1;
        }
        TextBlock {
            page,
            bbox: [0.08, y0, x.min(0.92), y0 + 0.015],
            text: text.to_string(),
            words,
            word_char_spans: spans,
            font_size: 9.0,
            first_span_bold: false,
            first_span_font: "Helvetica".to_string(),
            role: role.to_string(),
            section: None,
            column: 0,
        }
    }

    #[test]
    fn test_numbered_citations_and_brackets() {
        let mut pages: BTreeMap<usize, Vec<TextBlock>> = BTreeMap::new();
        pages.insert(
            1,
            vec![mk_block(
                1,
                "Previous studies established this mechanism [1-3] and confirmed specificity [4].",
                "body",
                0.20,
            )],
        );
        pages.insert(
            2,
            vec![
                mk_block(2, "1. Smith, A. B. Lineage tracing in mice. Nature 500, 12-18 (2018).", "reference", 0.15),
                mk_block(2, "2. Jones, C. D. Single-cell genomics of embryos. Cell 175, 100-112 (2019).", "reference", 0.20),
                mk_block(2, "3. Müller, E. F. Notch signaling dynamics. Science 368, 44-49 (2020).", "reference", 0.25),
                mk_block(2, "4. Lee, G. H. Spatial transcriptomics atlas. Dev. Cell 56, 200-210 (2021).", "reference", 0.30),
            ],
        );
        let (entries, mentions) = extract_citations(&pages);
        assert_eq!(entries.len(), 4);
        assert_eq!(entries[0].number, Some(1));
        assert_eq!(entries[2].first_author, "Müller");
        assert_eq!(mentions.len(), 2);
        assert_eq!(mentions[0].citation_ids, vec!["ref_1", "ref_2", "ref_3"]);
        assert_eq!(mentions[1].citation_ids, vec!["ref_4"]);
    }

    #[test]
    fn test_author_year_citations_accent_folding() {
        let mut pages: BTreeMap<usize, Vec<TextBlock>> = BTreeMap::new();
        pages.insert(
            1,
            vec![mk_block(
                1,
                "This agrees with earlier observations (Sande-Melon et al., 2019; Kontges and Lumsden, 1996).",
                "body",
                0.20,
            )],
        );
        pages.insert(
            2,
            vec![
                mk_block(
                    2,
                    "Kontges, G., and Lumsden, A. (1996). Rhombencephalic neural crest segmentation. Development 122, 3229-3242.",
                    "reference",
                    0.15,
                ),
                mk_block(
                    2,
                    "Sande-Melón, M., Marques, I. J., and Mercader, N. (2019). Adult sox10+ cardiomyocytes contribute to myocardial regeneration. Cell Rep. 29, 1041-1054.",
                    "reference",
                    0.22,
                ),
            ],
        );
        let (entries, mentions) = extract_citations(&pages);
        assert_eq!(entries.len(), 2);
        assert_eq!(mentions.len(), 2);
    }

    #[test]
    fn test_split_citation_title() {
        let raw = "1. Tam, P. P. L. & Behringer, R. R. Mouse gastrulation: the formation of a mammalian body plan. Mech. Dev. 68, 3–25 (1997).";
        let (before, title, after) = split_citation_title(raw, None).unwrap();
        assert_eq!(before, "1. Tam, P. P. L. & Behringer, R. R. ");
        assert_eq!(
            title,
            "Mouse gastrulation: the formation of a mammalian body plan."
        );
        assert_eq!(after, " Mech. Dev. 68, 3–25 (1997).");

        let raw2 = "Smith, J. A., and Doe, R. (2021). Role of C. elegans Notch signaling in fate choice. Development 148, dev199001.";
        let (_, title2, _) = split_citation_title(raw2, None).unwrap();
        assert_eq!(
            title2,
            "Role of C. elegans Notch signaling in fate choice."
        );
    }

    #[test]
    fn test_superscript_citation_runs_and_math_exponent_guard() {
        let mut pages: BTreeMap<usize, Vec<TextBlock>> = BTreeMap::new();
        let words = vec![
            WordToken {
                text: "cells".to_string(),
                bbox: [0.08, 0.45, 0.14, 0.465],
                line_idx: 0,
                font_size: 9.5,
                is_superscript: false,
                ..Default::default()
            },
            WordToken {
                text: "1".to_string(),
                bbox: [0.142, 0.446, 0.148, 0.456],
                line_idx: 0,
                font_size: 6.0,
                is_superscript: true,
                ..Default::default()
            },
            WordToken {
                text: "–".to_string(),
                bbox: [0.149, 0.446, 0.154, 0.456],
                line_idx: 0,
                font_size: 6.0,
                is_superscript: true,
                ..Default::default()
            },
            WordToken {
                text: "3".to_string(),
                bbox: [0.155, 0.446, 0.161, 0.456],
                line_idx: 0,
                font_size: 6.0,
                is_superscript: true,
                ..Default::default()
            },
            WordToken {
                text: "at".to_string(),
                bbox: [0.17, 0.45, 0.19, 0.465],
                line_idx: 0,
                font_size: 9.5,
                is_superscript: false,
                ..Default::default()
            },
            WordToken {
                text: "10".to_string(),
                bbox: [0.20, 0.45, 0.22, 0.465],
                line_idx: 0,
                font_size: 9.5,
                is_superscript: false,
                ..Default::default()
            },
            WordToken {
                text: "4".to_string(),
                bbox: [0.221, 0.446, 0.228, 0.456],
                line_idx: 0,
                font_size: 6.0,
                is_superscript: true,
                ..Default::default()
            },
        ];
        pages.insert(
            1,
            vec![TextBlock {
                page: 1,
                bbox: [0.08, 0.446, 0.23, 0.465],
                text: "cells 1 – 3 at 10 4".to_string(),
                words,
                word_char_spans: vec![
                    (0, 5),
                    (6, 7),
                    (8, 11),
                    (12, 13),
                    (14, 16),
                    (17, 19),
                    (20, 21),
                ],
                font_size: 9.5,
                role: "body".to_string(),
                ..Default::default()
            }],
        );
        pages.insert(
            2,
            vec![
                mk_block(2, "1. Alpha A. Study one. Nature 2018.", "reference", 0.15),
                mk_block(2, "2. Beta B. Study two. Cell 2019.", "reference", 0.20),
                mk_block(2, "3. Gamma C. Study three. Science 2020.", "reference", 0.25),
                mk_block(2, "4. Delta D. Study four. eLife 2021.", "reference", 0.30),
            ],
        );
        let (entries, mentions) = extract_citations(&pages);
        assert_eq!(entries.len(), 4);
        // Should detect "1–3" and REJECT "10^4"
        assert_eq!(mentions.len(), 1);
        assert_eq!(mentions[0].citation_ids, vec!["ref_1", "ref_2", "ref_3"]);
    }

    #[test]
    fn test_sup_joiner_tok_re_only_matches_joiners() {
        for ok in [",", ";", "-", "–", "—", "−"] {
            assert!(SUP_JOINER_TOK_RE.is_match(ok), "expected {ok:?} to match");
        }
        for bad in ["a", "A", "z", "=", "?", "1", "e", "x"] {
            assert!(!SUP_JOINER_TOK_RE.is_match(bad), "expected {bad:?} NOT to match");
        }
    }

    #[test]
    fn test_nature_bottom_of_page1_affiliation_vs_body_paragraph() {
        let mut pages: BTreeMap<usize, Vec<TextBlock>> = BTreeMap::new();
        // Normal body block on page 1 at y=0.50 (establishes body_size = 9.5)
        let mut body_long = mk_block(
            1,
            "We performed single-cell lineage tracing across mouse embryogenesis to reconstruct developmental trajectories and clonal relationships across tissues.",
            "body",
            0.50,
        );
        body_long.font_size = 9.5;

        // Real body paragraph near bottom of page 1 (y=0.78, normal font size 9.5) mentioning Broad Institute + citation 1–2
        let body_bottom = TextBlock {
            page: 1,
            bbox: [0.08, 0.78, 0.48, 0.80],
            text: "In collaboration with the Broad Institute, we profiled embryos 1–2 .".to_string(),
            words: vec![
                WordToken { text: "In".into(), bbox: [0.08, 0.78, 0.10, 0.795], line_idx: 0, font_size: 9.5, ..Default::default() },
                WordToken { text: "collaboration".into(), bbox: [0.11, 0.78, 0.20, 0.795], line_idx: 0, font_size: 9.5, ..Default::default() },
                WordToken { text: "Broad".into(), bbox: [0.21, 0.78, 0.26, 0.795], line_idx: 0, font_size: 9.5, ..Default::default() },
                WordToken { text: "Institute,".into(), bbox: [0.27, 0.78, 0.34, 0.795], line_idx: 0, font_size: 9.5, ..Default::default() },
                WordToken { text: "embryos".into(), bbox: [0.35, 0.78, 0.42, 0.795], line_idx: 0, font_size: 9.5, ..Default::default() },
                WordToken { text: "1–2".into(), bbox: [0.422, 0.776, 0.440, 0.786], line_idx: 0, font_size: 6.0, is_superscript: true, ..Default::default() },
            ],
            word_char_spans: vec![(0, 2), (3, 16), (26, 31), (32, 42), (55, 62), (63, 68)],
            font_size: 9.5,
            role: "body".to_string(),
            ..Default::default()
        };

        // Nature bottom-of-page-1 affiliation footnote (y=0.86, smaller font 7.0)
        let affil_bottom = TextBlock {
            page: 1,
            bbox: [0.08, 0.86, 0.90, 0.94],
            text: "1 Department of Genetics, Harvard Medical School, Boston, MA, USA. 2 Broad Institute, Cambridge, MA, USA. e-mail: lead@harvard.edu".to_string(),
            words: vec![
                WordToken { text: "1".into(), bbox: [0.08, 0.858, 0.086, 0.866], line_idx: 0, font_size: 5.0, is_superscript: true, ..Default::default() },
                WordToken { text: "Department".into(), bbox: [0.087, 0.86, 0.16, 0.872], line_idx: 0, font_size: 7.0, ..Default::default() },
                WordToken { text: "USA.".into(), bbox: [0.40, 0.86, 0.43, 0.872], line_idx: 0, font_size: 7.0, ..Default::default() },
                WordToken { text: "2".into(), bbox: [0.44, 0.858, 0.446, 0.866], line_idx: 0, font_size: 5.0, is_superscript: true, ..Default::default() },
                WordToken { text: "Broad".into(), bbox: [0.447, 0.86, 0.49, 0.872], line_idx: 0, font_size: 7.0, ..Default::default() },
                WordToken { text: "e-mail:".into(), bbox: [0.60, 0.86, 0.65, 0.872], line_idx: 0, font_size: 7.0, ..Default::default() },
            ],
            word_char_spans: vec![(0, 1), (2, 12), (62, 66), (67, 68), (69, 74), (106, 113)],
            font_size: 7.0,
            role: "body".to_string(),
            ..Default::default()
        };

        pages.insert(1, vec![body_long, body_bottom, affil_bottom]);
        pages.insert(
            2,
            vec![
                mk_block(2, "1. Alpha A. Study one. Nature 500, 1-10 (2018).", "reference", 0.15),
                mk_block(2, "2. Beta B. Study two. Cell 175, 11-20 (2019).", "reference", 0.20),
                mk_block(2, "3. Gamma C. Study three. Science 368, 21-30 (2020).", "reference", 0.25),
                mk_block(2, "4. Delta D. Study four. eLife 10, 31-40 (2021).", "reference", 0.30),
            ],
        );

        let (_entries, mentions) = extract_citations(&pages);
        assert_eq!(mentions.len(), 1, "only body citation should be detected, not affiliation footer");
        assert_eq!(mentions[0].raw_text, "1–2");
        assert_eq!(mentions[0].citation_ids, vec!["ref_1", "ref_2"]);
    }

    #[test]
    fn test_bracket_zero_interval_paren_tuples_math_parens_and_supplement_paren() {
        // 1. Bracket [0,1] rejected while [1-3] accepted; paren (25, 25, 33) and (37, 40, 24) rejected;
        //    math (R^2), (10^4), (mm^2) rejected.
        let mut refs = Vec::new();
        for n in 1..=50 {
            refs.push(mk_block(
                2,
                &format!("{n}. Author{n}, A. Paper title number {n}. Nature 500, {n}-99 (2020)."),
                "reference",
                0.10 + (n as f32) * 0.015,
            ));
        }
        let math_block = TextBlock {
            page: 1,
            bbox: [0.08, 0.50, 0.80, 0.52],
            text: "Values lie in [0,1] and [0, 100] and [5-2], with (25, 25, 33) and (37, 40, 24), plus (R 2 ) (10 4 ) (mm 2 ) and [1-3].".to_string(),
            words: vec![
                WordToken { text: "Values".into(), bbox: [0.08, 0.50, 0.13, 0.515], line_idx: 0, font_size: 9.5, ..Default::default() },
                WordToken { text: "[0,1]".into(), bbox: [0.14, 0.50, 0.18, 0.515], line_idx: 0, font_size: 9.5, ..Default::default() },
                WordToken { text: "(R".into(), bbox: [0.20, 0.50, 0.22, 0.515], line_idx: 0, font_size: 9.5, ..Default::default() },
                WordToken { text: "2".into(), bbox: [0.221, 0.496, 0.228, 0.506], line_idx: 0, font_size: 6.0, is_superscript: true, ..Default::default() },
                WordToken { text: ")".into(), bbox: [0.229, 0.50, 0.234, 0.515], line_idx: 0, font_size: 9.5, ..Default::default() },
                WordToken { text: "(10".into(), bbox: [0.24, 0.50, 0.265, 0.515], line_idx: 0, font_size: 9.5, ..Default::default() },
                WordToken { text: "4".into(), bbox: [0.266, 0.496, 0.273, 0.506], line_idx: 0, font_size: 6.0, is_superscript: true, ..Default::default() },
                WordToken { text: ")".into(), bbox: [0.274, 0.50, 0.279, 0.515], line_idx: 0, font_size: 9.5, ..Default::default() },
                WordToken { text: "(mm".into(), bbox: [0.285, 0.50, 0.315, 0.515], line_idx: 0, font_size: 9.5, ..Default::default() },
                WordToken { text: "2".into(), bbox: [0.316, 0.496, 0.323, 0.506], line_idx: 0, font_size: 6.0, is_superscript: true, ..Default::default() },
                WordToken { text: ")".into(), bbox: [0.324, 0.50, 0.329, 0.515], line_idx: 0, font_size: 9.5, ..Default::default() },
                WordToken { text: "[1-3].".into(), bbox: [0.34, 0.50, 0.39, 0.515], line_idx: 0, font_size: 9.5, ..Default::default() },
            ],
            word_char_spans: vec![
                (0, 6), (14, 19), (85, 87), (88, 89), (90, 91), (92, 95), (96, 97), (98, 99), (100, 103), (104, 105), (106, 107), (112, 118),
            ],
            font_size: 9.5,
            role: "body".to_string(),
            ..Default::default()
        };
        let mut pages: BTreeMap<usize, Vec<TextBlock>> = BTreeMap::new();
        pages.insert(1, vec![math_block]);
        pages.insert(2, refs.clone());
        let (_entries, mentions) = extract_citations(&pages);
        assert_eq!(mentions.len(), 1, "only [1-3] should match, got: {:?}", mentions);
        assert_eq!(mentions[0].raw_text, "[1-3]");

        // 2. Supplement with >= 10 refs, 0 bracket/sup, and 1 genuine paren citation (42)
        let mut supp_pages: BTreeMap<usize, Vec<TextBlock>> = BTreeMap::new();
        supp_pages.insert(
            1,
            vec![mk_block(
                1,
                "As described in the primary manuscript (42), embryos with counts (37, 40, 24) and (25, 25, 33) were excluded.",
                "body",
                0.45,
            )],
        );
        supp_pages.insert(2, refs);
        let (_se, sm) = extract_citations(&supp_pages);
        assert_eq!(sm.len(), 1, "expected only (42) in supplement, got: {:?}", sm);
        assert_eq!(sm[0].raw_text, "(42)");
        assert_eq!(sm[0].citation_ids, vec!["ref_42"]);
    }

    #[test]
    fn test_bibliography_particles_and_missing_year_neighbor() {
        let mut pages: BTreeMap<usize, Vec<TextBlock>> = BTreeMap::new();
        pages.insert(
            1,
            vec![mk_block(1, "See prior methods [1-5].", "body", 0.45)],
        );
        pages.insert(
            2,
            vec![
                mk_block(2, "1. Smith, A. First reference with year. Nature 500, 1-10 (2018).", "reference", 0.15),
                mk_block(2, "2. d'Andrea, R. Particle surname apostrophe. Cell 175, 11-20 (2019).", "reference", 0.20),
                mk_block(2, "3. al-Mansoor, K. Particle surname hyphen. Science 368, 21-30 (2020).", "reference", 0.25),
                mk_block(2, "4. Software Consortium. Custom analysis package hosted on internal repository.", "reference", 0.30),
                mk_block(2, "5. Jones, B. Following reference after yearless entry. Nature 600, 40-50 (2022).", "reference", 0.35),
            ],
        );
        let (entries, mentions) = extract_citations(&pages);
        let nums: Vec<Option<i32>> = entries.iter().map(|e| e.number).collect();
        assert_eq!(nums, vec![Some(1), Some(2), Some(3), Some(4), Some(5)]);
        assert_eq!(mentions.len(), 1);
        assert_eq!(mentions[0].citation_ids.len(), 5);
    }

    #[test]
    fn test_ay_terminators_and_block_boundary_preprint_split() {
        // 1. AY_TERMINATOR_RE accepts Cell Press .eN, double periods, and alphanumeric page ranges
        for sample in [
            "Cell 175, 172-186.e14. ",
            "Nature 500, 123-130.. ",
            "PLOS Comput. Biol. 18, e10023-e10035. ",
            "Development 148, S12-S20. ",
            "Curr. Biol. 31, R45-R52. ",
        ] {
            assert!(
                AY_TERMINATOR_RE.is_match(sample),
                "expected AY_TERMINATOR_RE to match {sample:?}"
            );
        }

        // 2. split_ay_stream splits page-less bioRxiv preprint on fresh block boundary + strips ZWSP
        let mut pages: BTreeMap<usize, Vec<TextBlock>> = BTreeMap::new();
        pages.insert(
            1,
            vec![mk_block(
                1,
                "See earlier analyses (Argelaguet et al., 2020; Barrow and Capecchi, 2021; Chen and Liu, 2022).",
                "body",
                0.20,
            )],
        );
        pages.insert(
            2,
            vec![
                mk_block(
                    2,
                    "Argelaguet, R., Velten, B., & Stegle, O. (2020). Multi-omics factor analysis of single-cell datasets. Cell\u{200b} 175, 172-186.e14.",
                    "reference",
                    0.15,
                ),
                mk_block(
                    2,
                    "Barrow, J. R., & Capecchi, M. R. (2021). Preprint study of lineage dynamics in mouse embryos. bioRxiv.",
                    "reference",
                    0.22,
                ),
                mk_block(
                    2,
                    "Chen, S., & Liu, Y. (2022). Spatial transcriptomics across germ layers. PLOS Comput. Biol. 18, e10023-e10035..",
                    "reference",
                    0.29,
                ),
                mk_block(
                    2,
                    "Davis, K. M., & Park, J. (2023). Lineage barcoding in zebrafish development. Development 150, S12-S20.",
                    "reference",
                    0.36,
                ),
            ],
        );

        let (entries, mentions) = extract_citations(&pages);
        let authors: Vec<&str> = entries.iter().map(|e| e.first_author.as_str()).collect();
        assert_eq!(
            authors,
            vec!["Argelaguet", "Barrow", "Chen", "Davis"],
            "expected 4 split author-year entries, got: {:?}",
            entries
        );
        assert!(
            entries.iter().all(|e| !e.raw_text.contains('\u{200b}')),
            "zero-width space must be stripped from reference text"
        );
        assert_eq!(mentions.len(), 3);

        // 3. Defensive isolated margin line-number stripping in prepare_clean_ref_blocks
        let dirty = mk_block(
            2,
            "752 38. Smith, A. Lineage tracing in embryos. Nature 500, 1-10 (2020).",
            "reference",
            0.15,
        );
        let cleaned = prepare_clean_ref_blocks(&[&dirty]);
        assert_eq!(cleaned.len(), 1);
        assert!(
            cleaned[0].1.starts_with("38. Smith,"),
            "defensive leading margin number strip failed: {:?}",
            cleaned[0].1
        );
    }

    #[test]
    #[ignore = "multi-paper real PDF citation benchmark (set ITERLIT_TEST_PDFS_DIR or populate local pdfs/)"]
    fn benchmark_real_papers_citations() {
        use crate::pipeline::raw_page_to_input_page;
        use crate::text_layout::{extract_page_blocks, merge_body_paragraphs};
        use lit_pdf::PdfEngine;
        use std::path::{Path, PathBuf};

        let ws_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..");
        let bin_dir = ws_root.join("bin");
        let pdfs_dir = std::env::var_os("ITERLIT_TEST_PDFS_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| ws_root.join("pdfs"));
        assert!(pdfs_dir.is_dir(), "pdfs dir missing: {}", pdfs_dir.display());
        let pdf_engine = PdfEngine::new(Some(&bin_dir)).expect("init PdfEngine");

        let target_pdfs = [
            "Colgan_2026_Comprehensive_lineage_tracing_maps_the.pdf",
            "Chan_2019_Molecular_recording_of_mammalian_embryogenesis.pdf",
            "Bowling_2020_An_Engineered_CRISPR_Cas9_Mouse_Line_for.pdf",
            "Li_2023_A_mouse_model_with_high_clonal_barcode.pdf",
            "Liu_2025_modifications_for_embryo_lineage_tracing.pdf",
            "Wang_2022_CoSpar_identifies_early_cell_fate_biases_from.pdf",
            "Alemany_2018_Whole_organism_clone_tracing_using_single_cell.pdf",
            "Weinreb_2020_Lineage_tracing_on_transcriptional_landscapes.pdf",
            "Biddy_2018_Single_cell_mapping_of_lineage_and_identity.pdf",
            "Jones_2024_Spatiotemporal_lineage_tracing_reveals_the.pdf",
            "Spanjaard_2018_Simultaneous_lineage_tracing_and_cell_type.pdf",
            "Cao_2019_The_single_cell_transcriptional_landscape_of.pdf",
            "Choi_2022_A_time_resolved_multi_symbol_molecular_recorder.pdf",
            "Qiu_2024_A_single_cell_time_lapse_of_mouse.pdf",
            "Ratz_2022_Clonal_relations_in_the_mouse_brain_revealed.pdf",
            "Pijuan_Sala_2019_A_single_cell_molecular_map_of_mouse.pdf",
            "Colgan_2026_Pycea_a_scverse_toolkit_for_single_cell.pdf",
            "Ernst_2017_Chromatin_state_discovery_and_genome_annotation.pdf",
            "Weinreb_2020_Lineage_tracing_on_transcriptional_landscapes_supp1.pdf",
        ];

        println!(
            "\n{:<62} | {:<11} | {:>4} | {:>5} | {:>4} | {:>5} | {:>4}",
            "Paper", "Style", "Refs", "Ment", "Uniq", "P1Aff", "Ctrl"
        );
        println!("{}", "-".repeat(114));

        for fname in target_pdfs {
            let path = pdfs_dir.join(fname);
            if !path.is_file() {
                println!("MISSING: {fname}");
                continue;
            }
            let (_meta, raw_pages) = pdf_engine
                .extract_all_pages_data(&path, true)
                .expect("extract_all_pages_data");
            let input_pages: Vec<_> = raw_pages.iter().map(raw_page_to_input_page).collect();
            let (mut blocks_by_page, _med) = extract_page_blocks(&input_pages);
            merge_body_paragraphs(&mut blocks_by_page);
            let (entries, mentions) = extract_citations(&blocks_by_page);

            let is_numbered = entries.iter().any(|e| e.number.is_some());
            let style = if !is_numbered {
                "author-year"
            } else {
                let n_br = mentions.iter().filter(|m| m.raw_text.starts_with('[')).count();
                let n_pa = mentions.iter().filter(|m| m.raw_text.starts_with('(')).count();
                let n_su = mentions.len().saturating_sub(n_br + n_pa);
                if n_br >= n_pa && n_br >= n_su && n_br > 0 {
                    "bracket"
                } else if n_pa >= n_su && n_pa > 0 {
                    "paren"
                } else if n_su > 0 {
                    "superscript"
                } else {
                    "numbered-0"
                }
            };

            let uniq_refs: HashSet<&str> = mentions
                .iter()
                .flat_map(|m| m.citation_ids.iter().map(|s| s.as_str()))
                .collect();

            // Check page-1 affiliation region mentions (top < 0.36 or bottom > 0.76 in small/affil block)
            let p1_aff_mentions: Vec<&CitationMention> = mentions
                .iter()
                .filter(|m| {
                    m.page == 1
                        && m.rects.iter().any(|r| {
                            r[1] < 0.36
                                || (r[1] > 0.76 && blocks_by_page.get(&1).is_some_and(|bs| {
                                    bs.iter().any(|b| {
                                        b.bbox[1] <= r[1] + 0.01
                                            && b.bbox[3] >= r[3] - 0.01
                                            && AFFIL_BLOCK_RE.is_match(&b.text)
                                    })
                                }))
                        })
                })
                .collect();

            let ctrl_count = entries
                .iter()
                .filter(|e| e.raw_text.chars().any(|c| c == '\u{0002}' || c == '\u{0003}'))
                .count();

            let short_name = if fname.len() > 62 { &fname[..62] } else { fname };
            println!(
                "{:<62} | {:<11} | {:>4} | {:>5} | {:>4} | {:>5} | {:>4}",
                short_name,
                style,
                entries.len(),
                mentions.len(),
                uniq_refs.len(),
                p1_aff_mentions.len(),
                ctrl_count
            );

            assert_eq!(p1_aff_mentions.len(), 0, "unexpected page-1 affil mention in {fname}");
            assert_eq!(ctrl_count, 0, "unexpected control char in {fname}");

            if fname == "Colgan_2026_Comprehensive_lineage_tracing_maps_the.pdf" {
                let br_01 = mentions.iter().filter(|m| m.raw_text.contains("[0")).count();
                let star_ref_blocks = blocks_by_page
                    .values()
                    .flat_map(|v| v.iter())
                    .filter(|b| b.role == "reference" && b.text.contains("STAR"))
                    .count();
                let split_hyphens = entries
                    .iter()
                    .filter(|e| {
                        e.raw_text.contains("trajec- tories")
                            || e.raw_text.contains("tetra- ploid")
                            || e.raw_text.contains("sci- ence")
                            || e.raw_text.contains("trans- genic")
                    })
                    .count();
                println!(
                    "   [Colgan detail] refs={} ctrl=0 br_01={} star_still_ref={} bad_split_hyphens={}",
                    entries.len(),
                    br_01,
                    star_ref_blocks,
                    split_hyphens
                );
                assert_eq!(entries.len(), 174);
                assert_eq!(br_01, 0);
                assert_eq!(star_ref_blocks, 0);
                assert_eq!(split_hyphens, 0);
            }
            if fname.starts_with("Chan_2019") {
                let nums: Vec<i32> = entries.iter().filter_map(|e| e.number).collect();
                let max_n = nums.iter().copied().max().unwrap_or(0);
                let missing: Vec<i32> = (1..=max_n).filter(|n| !nums.contains(n)).collect();
                println!(
                    "   [Chan_2019 detail] refs={} max_n={} missing={:?} has_20={}",
                    entries.len(),
                    max_n,
                    missing,
                    nums.contains(&20)
                );
                assert_eq!(entries.len(), 43);
                assert!(nums.contains(&20));
                assert!(missing.is_empty());
            }
            if fname.starts_with("Liu_2025") {
                let paren_m = mentions.iter().filter(|m| m.raw_text.starts_with('(')).count();
                println!("   [Liu_2025 detail] paren_mentions={paren_m}");
                assert_eq!(paren_m, 0);
            }
        }
    }
}
