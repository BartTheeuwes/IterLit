use crate::figures::{DetectedFigure, make_canonical_figure_id};
use crate::text_layout::{TextBlock, extract_sentence_excerpt, rects_for_char_span};
use lit_core::models::{FigureData, FigureMention};
use once_cell::sync::Lazy;
use regex::{Captures, Regex};
use std::collections::{BTreeMap, HashMap, HashSet};

const PRIME: &str = r#"[\u{2018}\u{2019}\u{201c}\u{201d}\u{2032}\u{2033}'"]{0,3}"#;
const DASH: &str = r"[-\u{2012}\u{2013}\u{2014}]";

fn range_sep() -> String {
    format!(r"(?:\s*{DASH}\s*|\s+to\s+)")
}

fn pl_pat() -> String {
    format!(r"[a-zA-Z]\b{PRIME}")
}

static PREFIX_KW_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)(?:(?P<prefix>(?:Extended\s+Data|Supplementary|Supplemental|Suppl\.?)\s+)?(?P<figword>Figs?\.?|Figures?)\b\.?|(?P<short_suppl>\bSuppl(?:\.|\b)))",
    )
    .unwrap()
});

static SHORT_SUPPL_EXCLUDE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)^\s*(?:Figs?\.?|Figures?|Tables?\.?|Data|Movies?|Videos?|Note|Info)\b")
        .unwrap()
});

static PLOS_TRAILING_FIG_RE: Lazy<Regex> = Lazy::new(|| {
    let pl = pl_pat();
    Regex::new(&format!(
        r"(?i)(?P<chain>S\d{{1,2}}(?:{pl}(?:\s*{DASH}\s*(?:S\d{{1,2}})?{pl})?)?(?:\s*(?:,\s*(?:and\s+|&\s*)?|\s+and\s+|\s*&\s*)S?\d{{0,2}}{pl}(?:\s*{DASH}\s*(?:S\d{{1,2}})?{pl})?)*)\s+Figs?\.?\b"
    ))
    .unwrap()
});

static STANDALONE_S_RE: Lazy<Regex> = Lazy::new(|| {
    let pl = pl_pat();
    Regex::new(&format!(
        r"(?P<chain>S(?P<snum>\d{{1,2}})(?P<spanels>{pl}(?:\s*{DASH}\s*(?:S\d{{1,2}})?{pl}|\s*(?:,\s*(?:and\s+|&\s*)?|\s+and\s+|\s*&\s*)(?:S\d{{1,2}})?{pl})+))"
    ))
    .unwrap()
});

static S_NUM_EXTRACT_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"S(\d{1,2})").unwrap());

static IMPLICIT_PANEL_RE: Lazy<Regex> = Lazy::new(|| {
    let pl = pl_pat();
    let rsep = range_sep();
    let prp = format!(r"{pl}(?:{rsep}{pl})?");
    Regex::new(&format!(
        r"(?i)\bpanels?\s+(?P<panels>{prp}(?:\s*(?:,\s*(?:and\s+)?|\s+and\s+){prp})*)"
    ))
    .unwrap()
});

static SOURCE_DATA_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)^\s*S?\d+\s*[\u{2014}\u{2013}\-]\s*source\s+data\b").unwrap());

static SEP_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)^\s*(?P<sep>,\s*(?:and\s+|&\s*)?|;\s*(?:and\s+|&\s*)?|\s+and\s+|\s*&\s*)")
        .unwrap()
});

static NESTED_KW_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)^(?P<prefix>(?:Extended\s+Data|Supplementary|Supplemental|Suppl\.?)\s+)?(?P<figword>Figs?\.?|Figures?)\b\.?\s*",
    )
    .unwrap()
});

static FIG_ITEM_RE: Lazy<Regex> = Lazy::new(|| {
    let pl = pl_pat();
    let rsep = range_sep();
    Regex::new(&format!(
        r"(?i)^(?P<s1>S)?(?P<n1>\d{{1,2}})(?:\s*[\u{{2014}}\u{{2013}}\-]\s*figure\s+supplements?\s+(?P<elife1>\d{{1,2}})(?:\s*{DASH}\s*(?P<elife2>\d{{1,2}}))?)?(?P<fig_range>\s*{DASH}\s*(?P<s_end>S)?(?P<n_end>\d{{1,2}})\b)?(?P<panel_head>\s*\(\s*(?P<p1_par>{pl})(?:{rsep}(?:(?P<s2_par>S)?(?P<n2_par>\d{{1,2}}))?(?P<p2_par>{pl}))?\s*\)|(?P<p1>{pl})(?:{rsep}(?:(?P<s2>S)?(?P<n2>\d{{1,2}}))?(?P<p2>{pl}))?)?"
    ))
    .unwrap()
});

static CONT_PANEL_RE: Lazy<Regex> = Lazy::new(|| {
    let pl = pl_pat();
    let rsep = range_sep();
    Regex::new(&format!(r"^(?P<p1>{pl})(?:{rsep}(?P<p2>{pl}))?")).unwrap()
});

static MATH_FOLLOW_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^\s*(?:[=<>≤≥±~:]|\u{2264}|\u{2265}|\u{00b1})").unwrap());

static BARE_NUM_PROSE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)^(?:\s*[%°±×x]\b|\s*-?fold\b|\s+(?:days?|weeks?|hours?|months?|years?|min(?:utes?)?|sec(?:onds?)?|mice|mouse|rats?|zebrafish|cells?|clones?|livers?|embryos?|larvae|samples?|replicates?|patients?|subjects?|donors?|animals?|independent|other|additional|different|distinct|genes?|clusters?|types?|lineages?|populations?|timepoints?|times?|conditions?|groups?|experiments?|trials?|batches?|µm|um|mm|cm|mL|µL|uL|mg|µg|ug|ng|nM|µM|uM|mM|bp|kb|Mb|dpf|hpf|h|d|m|s)\b)",
    )
    .unwrap()
});

static PLOS_TOKEN_RE: Lazy<Regex> = Lazy::new(|| {
    let pl = pl_pat();
    Regex::new(&format!(
        r"(?i)^(?P<s1>S)?(?P<n1>\d{{1,2}})?(?P<p1>{pl})?(?:\s*{DASH}\s*(?P<s2>S)?(?P<n2>\d{{1,2}})?(?P<p2>{pl}))?"
    ))
    .unwrap()
});

static PLOS_SPLIT_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)\s*(?:,\s*(?:and\s+|&\s*)?|\s+and\s+|\s*&\s*)\s*").unwrap()
});

static CLOSED_PUNCT_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^\s*[);,.]").unwrap());
static CLOSED_LIST_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^\s*[),;]").unwrap());
static TRAIL_FIG_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)^\s+Figs?\.?\b").unwrap());
static CONJ_PANEL_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^\s+(?:and|&|or)\s+[A-Za-z]\b").unwrap());
static LOWER_PROSE_FOLLOW_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^\s+[a-z]{2,}\b").unwrap());
static VALID_SCI_FOLLOW_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^(?:\s*[),;.]|\s+(?:and|&)\s+[A-Za-z]\b)").unwrap());

static EXPAND_STOP_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)^(?:and|or|in|of|to|is|as|at|by|for|on|we|an|the|see|from|with|was|were|are|not)\b",
    )
    .unwrap()
});
static EXPAND_TRAIL_CONJ_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)\s+(?:and|or)$").unwrap());
static EXPAND_SPLIT_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)\s*(?:,|and|&)\s*").unwrap());
static EXPAND_RANGE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(&format!(
        r"(?i)^([a-zA-Z])(?:\s*{DASH}\s*|\s+to\s+)([a-zA-Z])$"
    ))
    .unwrap()
});

fn strip_primes(tok: &str) -> String {
    tok.chars()
        .filter(|&c| {
            !matches!(
                c,
                '\u{2018}' | '\u{2019}' | '\u{201c}' | '\u{201d}' | '\u{2032}' | '\u{2033}' | '\'' | '"'
            )
        })
        .collect::<String>()
        .trim()
        .to_string()
}

fn expand_letter_range(p1: &str, p2: Option<&str>) -> Vec<String> {
    let c1_s = strip_primes(p1).to_ascii_lowercase();
    if c1_s.len() != 1 || !c1_s.as_bytes()[0].is_ascii_alphabetic() {
        return Vec::new();
    }
    let c1 = c1_s.as_bytes()[0];
    let Some(p2_raw) = p2 else {
        return vec![c1_s];
    };
    let c2_s = strip_primes(p2_raw).to_ascii_lowercase();
    if c2_s.len() != 1 || !c2_s.as_bytes()[0].is_ascii_alphabetic() {
        return vec![c1_s];
    }
    let c2 = c2_s.as_bytes()[0];
    if c1 <= c2 && (c2 - c1) <= 18 {
        (c1..=c2).map(|b| (b as char).to_string()).collect()
    } else if c1 == c2 {
        vec![c1_s]
    } else {
        vec![c1_s, c2_s]
    }
}

fn merge_unique(dst: &mut Vec<String>, src: &[String]) {
    for ch in src {
        if !dst.contains(ch) {
            dst.push(ch.clone());
        }
    }
}

fn determine_kind(prefix: &str, has_s_prefix: bool, has_elife_supp: bool) -> &'static str {
    let low = prefix.to_ascii_lowercase();
    if low.contains("extended") {
        "extended"
    } else if low.contains("supp") || has_s_prefix || has_elife_supp {
        "supplementary"
    } else {
        "main"
    }
}

struct ParsedRef {
    kind: &'static str,
    full_num: String,
    panels: Vec<String>,
    start: usize,
    end: usize,
    had_explicit_kw: bool,
    panel_is_upper: Option<bool>,
}

fn scan_prefix_chain(txt: &str, kw: &Captures) -> (Vec<ParsedRef>, usize) {
    let kw_m = kw.get(0).unwrap();
    let is_short_suppl = kw.name("short_suppl").is_some();
    if is_short_suppl && SHORT_SUPPL_EXCLUDE_RE.is_match(&txt[kw_m.end()..]) {
        return (Vec::new(), kw_m.end());
    }

    let figword = kw
        .name("figword")
        .map(|m| m.as_str().trim().trim_end_matches('.'))
        .unwrap_or("");
    let mut cur_plural = is_short_suppl || figword.to_ascii_lowercase().ends_with('s');
    let mut cur_prefix = if is_short_suppl {
        "Supplementary".to_string()
    } else {
        kw.name("prefix")
            .map(|m| m.as_str().trim().to_string())
            .unwrap_or_default()
    };

    let mut pos = kw_m.end();
    while let Some(ch) = txt[pos..].chars().next() {
        if matches!(ch, ' ' | '\t' | '\u{00a0}') {
            pos += ch.len_utf8();
        } else {
            break;
        }
    }

    if SOURCE_DATA_RE.is_match(&txt[pos..]) {
        return (Vec::new(), kw_m.end());
    }

    let mut raw_items: Vec<ParsedRef> = Vec::new();
    let mut first_item = true;

    while pos < txt.len() {
        let mut sep_is_semicolon = false;
        let mut sep_is_conj = false;
        let mut sep_txt = "";
        let mut next_pos = pos;

        if !first_item {
            let Some(sep_caps) = SEP_RE.captures(&txt[pos..]) else {
                break;
            };
            let sep_m = sep_caps.get(0).unwrap();
            sep_txt = sep_caps.name("sep").unwrap().as_str().trim();
            sep_is_semicolon = sep_txt.starts_with(';');
            let sep_low = sep_txt.to_ascii_lowercase();
            sep_is_conj = sep_low.starts_with("and") || sep_txt.starts_with('&');
            next_pos = pos + sep_m.end();
        }

        let mut has_nkw = false;
        let item_start: usize;
        if !first_item {
            if let Some(nkw) = NESTED_KW_RE.captures(&txt[next_pos..]) {
                let nkw_m = nkw.get(0).unwrap();
                if SOURCE_DATA_RE.is_match(&txt[next_pos + nkw_m.end()..]) {
                    break;
                }
                cur_prefix = nkw
                    .name("prefix")
                    .map(|m| m.as_str().trim().to_string())
                    .unwrap_or_default();
                let nkw_word = nkw
                    .name("figword")
                    .map(|m| m.as_str().trim().trim_end_matches('.'))
                    .unwrap_or("");
                cur_plural = nkw_word.to_ascii_lowercase().ends_with('s');
                item_start = next_pos;
                next_pos += nkw_m.end();
                has_nkw = true;
            } else {
                item_start = next_pos;
            }
        } else {
            item_start = kw_m.start();
        }

        // Try parsing an explicit figure number item
        if let Some(fm) = FIG_ITEM_RE.captures(&txt[next_pos..]) {
            let fm_m = fm.get(0).unwrap();
            let n1_m = fm.name("n1").unwrap();
            let n1 = n1_m.as_str();
            // Equivalent of `(?!\d)` after `n1`
            let after_n1_digit = txt[next_pos + n1_m.end()..]
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_digit());
            if after_n1_digit {
                break;
            }
            let n1_val: u32 = n1.parse().unwrap_or(0);
            if n1_val == 0 || n1_val > 60 {
                break;
            }
            let s1 = fm.name("s1").is_some();
            let elife1 = fm.name("elife1").map(|m| m.as_str());
            let elife2 = fm.name("elife2").map(|m| m.as_str());
            let n_end = fm.name("n_end").map(|m| m.as_str());
            let s_end = fm.name("s_end").is_some();

            let (p1, p2, n2, s2, p1_end_rel) = if let Some(p1m) = fm.name("p1_par") {
                (
                    Some(p1m.as_str()),
                    fm.name("p2_par").map(|m| m.as_str()),
                    fm.name("n2_par").map(|m| m.as_str()),
                    fm.name("s2_par").is_some(),
                    p1m.end(),
                )
            } else if let Some(p1m) = fm.name("p1") {
                (
                    Some(p1m.as_str()),
                    fm.name("p2").map(|m| m.as_str()),
                    fm.name("n2").map(|m| m.as_str()),
                    fm.name("s2").is_some(),
                    p1m.end(),
                )
            } else {
                (None, None, None, false, 0)
            };

            let mut consumed_end = next_pos + fm_m.end();
            let after_fm = &txt[consumed_end..];

            if !first_item
                && !has_nkw
                && !s1
                && elife1.is_none()
                && p1.is_none()
                && n_end.is_none()
            {
                if BARE_NUM_PROSE_RE.is_match(after_fm) {
                    break;
                }
                if raw_items.last().is_some_and(|r| !r.panels.is_empty())
                    && !(cur_plural && CLOSED_PUNCT_RE.is_match(after_fm))
                {
                    break;
                }
                if !cur_plural && !sep_is_conj && !CLOSED_LIST_RE.is_match(after_fm) {
                    break;
                }
            }

            let mut panels: Vec<String> = Vec::new();
            let mut panel_is_upper: Option<bool> = None;
            if let Some(p1_s) = p1 {
                if !first_item && !has_nkw && MATH_FOLLOW_RE.is_match(after_fm) {
                    break;
                }
                if n2.is_some_and(|n2s| n2s != n1 || s2 != s1) {
                    panels = expand_letter_range(p1_s, None);
                    consumed_end = next_pos + p1_end_rel;
                } else {
                    panels = expand_letter_range(p1_s, p2);
                }
                let c1 = strip_primes(p1_s);
                if c1.len() == 1 && c1.as_bytes()[0].is_ascii_alphabetic() {
                    panel_is_upper = Some(c1.as_bytes()[0].is_ascii_uppercase());
                }
            }

            if s1 && !first_item && !has_nkw {
                if let Some(tf) = TRAIL_FIG_RE.find(&txt[consumed_end..]) {
                    consumed_end += tf.end();
                }
            }

            let kind = determine_kind(&cur_prefix, s1, elife1.is_some());

            if let (Some(e1), Some(e2)) = (elife1, elife2) {
                let e1v: u32 = e1.parse().unwrap_or(0);
                let e2v: u32 = e2.parse().unwrap_or(0);
                if e1v < e2v && e2v <= e1v + 12 {
                    raw_items.push(ParsedRef {
                        kind,
                        full_num: format!("{n1}-S{e1}"),
                        panels,
                        start: item_start,
                        end: consumed_end,
                        had_explicit_kw: has_nkw,
                        panel_is_upper,
                    });
                } else {
                    raw_items.push(ParsedRef {
                        kind,
                        full_num: format!("{n1}-S{e1}"),
                        panels,
                        start: item_start,
                        end: consumed_end,
                        had_explicit_kw: has_nkw,
                        panel_is_upper,
                    });
                }
            } else if let Some(ne) = n_end {
                let nev: u32 = ne.parse().unwrap_or(0);
                if p1.is_none() && s_end == s1 && n1_val < nev && nev <= n1_val + 10 {
                    raw_items.push(ParsedRef {
                        kind,
                        full_num: n1.to_string(),
                        panels: Vec::new(),
                        start: item_start,
                        end: consumed_end,
                        had_explicit_kw: has_nkw,
                        panel_is_upper: None,
                    });
                } else {
                    let full_num = match elife1 {
                        Some(e1) => format!("{n1}-S{e1}"),
                        None => n1.to_string(),
                    };
                    raw_items.push(ParsedRef {
                        kind,
                        full_num,
                        panels,
                        start: item_start,
                        end: consumed_end,
                        had_explicit_kw: has_nkw,
                        panel_is_upper,
                    });
                }
            } else {
                let full_num = match elife1 {
                    Some(e1) => format!("{n1}-S{e1}"),
                    None => n1.to_string(),
                };
                raw_items.push(ParsedRef {
                    kind,
                    full_num,
                    panels,
                    start: item_start,
                    end: consumed_end,
                    had_explicit_kw: has_nkw,
                    panel_is_upper,
                });
            }

            pos = consumed_end;
            first_item = false;
            continue;
        }

        // Continuation panel letters (after "," / "and" / "&", NEVER across ";")
        let is_science_initial = !first_item
            && !has_nkw
            && !sep_is_semicolon
            && sep_txt == ","
            && raw_items.last().is_some_and(|r| r.panels.is_empty());

        if !first_item
            && !has_nkw
            && !sep_is_semicolon
            && raw_items
                .last()
                .is_some_and(|r| !r.panels.is_empty() || is_science_initial)
        {
            if let Some(cm) = CONT_PANEL_RE.captures(&txt[next_pos..]) {
                let cm_m = cm.get(0).unwrap();
                let cp1 = cm.name("p1").unwrap().as_str();
                let cp2 = cm.name("p2").map(|m| m.as_str());
                let after_cp = &txt[next_pos + cm_m.end()..];
                if MATH_FOLLOW_RE.is_match(after_cp) {
                    break;
                }
                let c1_clean = strip_primes(cp1);
                let is_conj_panel = CONJ_PANEL_RE.is_match(after_cp);
                let last_ref = raw_items.last().unwrap();
                let is_prose_word = cp2.is_none()
                    && !is_conj_panel
                    && LOWER_PROSE_FOLLOW_RE.is_match(after_cp)
                    && (c1_clean.eq_ignore_ascii_case("a")
                        || (c1_clean == "I" && !last_ref.panels.iter().any(|p| p == "h")));

                if is_science_initial {
                    let valid_sci_follow = cp2.is_some() || VALID_SCI_FOLLOW_RE.is_match(after_cp);
                    if !valid_sci_follow
                        || (c1_clean == "a" && cp2.is_none())
                    {
                        break;
                    }
                }

                let prev_upper = last_ref.panel_is_upper;
                let case_mismatch = prev_upper.is_some_and(|pu| {
                    c1_clean.len() == 1
                        && c1_clean.as_bytes()[0].is_ascii_alphabetic()
                        && (c1_clean.as_bytes()[0].is_ascii_uppercase() != pu)
                });

                if !is_prose_word && !case_mismatch {
                    let extra_p = expand_letter_range(cp1, cp2);
                    if !extra_p.is_empty() {
                        let last_mut = raw_items.last_mut().unwrap();
                        merge_unique(&mut last_mut.panels, &extra_p);
                        if last_mut.panel_is_upper.is_none()
                            && c1_clean.len() == 1
                            && c1_clean.as_bytes()[0].is_ascii_alphabetic()
                        {
                            last_mut.panel_is_upper =
                                Some(c1_clean.as_bytes()[0].is_ascii_uppercase());
                        }
                        last_mut.end = next_pos + cm_m.end();
                        pos = next_pos + cm_m.end();
                        continue;
                    }
                }
            }
        }
        break;
    }

    if raw_items.is_empty() {
        return (Vec::new(), kw_m.end());
    }

    // Merge consecutive items targeting exact same (kind, full_num) when both specify panels
    // and second item did NOT introduce its own explicit keyword
    let mut merged: Vec<ParsedRef> = Vec::with_capacity(raw_items.len());
    for item in raw_items {
        if let Some(prev) = merged.last_mut() {
            if !item.had_explicit_kw
                && prev.kind == item.kind
                && prev.full_num == item.full_num
                && !prev.panels.is_empty()
                && !item.panels.is_empty()
            {
                merge_unique(&mut prev.panels, &item.panels);
                prev.end = item.end;
                continue;
            }
        }
        merged.push(item);
    }

    (merged, pos)
}

fn parse_plos_s_chain(chain_txt: &str, abs_offset: usize, full_end: usize) -> Vec<ParsedRef> {
    let mut items: Vec<ParsedRef> = Vec::new();
    let mut cur_num: Option<String> = None;
    let mut cursor = 0usize;

    for raw_part in PLOS_SPLIT_RE.split(chain_txt) {
        let part = raw_part.trim();
        if part.is_empty() {
            continue;
        }
        let p_idx = chain_txt[cursor..]
            .find(part)
            .map(|r| cursor + r)
            .unwrap_or(cursor);
        cursor = p_idx + part.len();

        let Some(tm) = PLOS_TOKEN_RE.captures(part) else {
            continue;
        };
        if tm.get(0).unwrap().end() == 0 {
            continue;
        }
        let n1 = tm
            .name("n1")
            .map(|m| m.as_str().to_string())
            .or_else(|| cur_num.clone());
        let Some(n1_s) = n1 else {
            continue;
        };
        let n1_v: u32 = n1_s.parse().unwrap_or(0);
        if n1_v == 0 || n1_v > 60 {
            continue;
        }
        cur_num = Some(n1_s.clone());
        let p1 = tm.name("p1").map(|m| m.as_str());
        let p2 = tm.name("p2").map(|m| m.as_str());
        let panels = match p1 {
            Some(p1_s) => expand_letter_range(p1_s, p2),
            None => Vec::new(),
        };
        items.push(ParsedRef {
            kind: "supplementary",
            full_num: n1_s,
            panels,
            start: abs_offset + p_idx,
            end: abs_offset + p_idx + part.len(),
            had_explicit_kw: false,
            panel_is_upper: None,
        });
    }

    if items.is_empty() {
        return Vec::new();
    }

    let mut merged: Vec<ParsedRef> = Vec::with_capacity(items.len());
    for item in items {
        if let Some(prev) = merged.last_mut() {
            if prev.full_num == item.full_num {
                merge_unique(&mut prev.panels, &item.panels);
                prev.end = item.end;
                continue;
            }
        }
        merged.push(item);
    }
    if let Some(last) = merged.last_mut() {
        last.end = full_end;
    }
    merged
}

fn expand_panel_spec(panel_str: &str) -> Vec<String> {
    if panel_str.trim().is_empty() {
        return Vec::new();
    }
    let s = strip_primes(panel_str);
    if EXPAND_STOP_RE.is_match(&s) {
        return Vec::new();
    }
    let s = EXPAND_TRAIL_CONJ_RE
        .replace(&s, "")
        .trim_matches([' ', ',', ';', '&'])
        .to_string();
    let mut out = Vec::new();
    for raw_tok in EXPAND_SPLIT_RE.split(&s) {
        let tok = raw_tok.trim();
        if tok.is_empty() {
            continue;
        }
        if let Some(rm) = EXPAND_RANGE_RE.captures(tok) {
            merge_unique(&mut out, &expand_letter_range(&rm[1], Some(&rm[2])));
        } else if tok.len() == 1 && tok.as_bytes()[0].is_ascii_alphabetic() {
            merge_unique(&mut out, &[tok.to_ascii_lowercase()]);
        } else {
            break;
        }
    }
    out
}

/// Extract all in-text figure and panel mentions with exact highlight rects, sentence excerpts,
/// and `excerpt_rects`.
pub fn extract_figure_mentions(
    blocks_by_page: &BTreeMap<usize, Vec<TextBlock>>,
) -> Vec<FigureMention> {
    let mut mentions: Vec<FigureMention> = Vec::new();
    let mut m_counter = 0usize;

    for (&page_num, blocks) in blocks_by_page {
        for block in blocks {
            if matches!(
                block.role.as_str(),
                "header_footer" | "reference" | "figure_text" | "caption" | "heading"
            ) {
                continue;
            }

            let txt = &block.text;
            let mut last_fig_in_block: Option<(String, &'static str, String)> = None;
            let mut matched_spans: Vec<(usize, usize)> = Vec::new();

            let overlaps_existing = |spans: &[(usize, usize)], s: usize, e: usize| -> bool {
                spans.iter().any(|&(ms, me)| !(e <= ms || s >= me))
            };

            let emit_ref = |r: ParsedRef,
                            m_counter: &mut usize,
                            matched_spans: &mut Vec<(usize, usize)>,
                            last_fig_in_block: &mut Option<(String, &'static str, String)>,
                            mentions: &mut Vec<FigureMention>| {
                let raw_slice = &txt[r.start..r.end];
                let raw_span_text = raw_slice.trim_matches([' ', ',', ';', ':']);
                if raw_span_text.is_empty() {
                    return;
                }
                let s_idx = txt[r.start..]
                    .find(raw_span_text)
                    .map(|rel| r.start + rel)
                    .unwrap_or(r.start);
                let e_idx = s_idx + raw_span_text.len();
                if overlaps_existing(matched_spans, s_idx, e_idx) {
                    return;
                }
                let rects = rects_for_char_span(block, s_idx, e_idx);
                if rects.is_empty() {
                    return;
                }
                let fig_id = make_canonical_figure_id(r.kind, &r.full_num);
                let (excerpt, hl_s, hl_e, ex_s, ex_e) =
                    extract_sentence_excerpt(txt, s_idx, e_idx, 460);
                *m_counter += 1;
                matched_spans.push((s_idx, e_idx));
                *last_fig_in_block = Some((fig_id.clone(), r.kind, r.full_num.clone()));
                mentions.push(FigureMention {
                    id: format!("m_{}", *m_counter),
                    page: page_num,
                    raw_text: raw_span_text.to_string(),
                    rects,
                    figure_id: fig_id,
                    figure_kind: r.kind.to_string(),
                    figure_number: r.full_num,
                    panel_labels: r.panels,
                    excerpt,
                    highlight_start: hl_s,
                    highlight_end: hl_e,
                    excerpt_rects: rects_for_char_span(block, ex_s, ex_e),
                    section: block.section.clone(),
                    resolved_paper_id: None,
                    resolved_figure_id: None,
                });
            };

            // Pass 1: Prefix-keyword chains
            let mut taken_until = 0usize;
            for kw in PREFIX_KW_RE.captures_iter(txt) {
                let kw_m = kw.get(0).unwrap();
                if kw_m.start() < taken_until {
                    continue;
                }
                let (refs, end_pos) = scan_prefix_chain(txt, &kw);
                if !refs.is_empty() {
                    taken_until = end_pos;
                    for r in refs {
                        emit_ref(
                            r,
                            &mut m_counter,
                            &mut matched_spans,
                            &mut last_fig_in_block,
                            &mut mentions,
                        );
                    }
                }
            }

            // Pass 2: PLOS-style trailing-"Fig" supplementary references
            for pm in PLOS_TRAILING_FIG_RE.captures_iter(txt) {
                let m0 = pm.get(0).unwrap();
                if m0.start() > 0
                    && txt[..m0.start()]
                        .chars()
                        .next_back()
                        .is_some_and(|c| c.is_ascii_alphanumeric())
                {
                    continue;
                }
                if overlaps_existing(&matched_spans, m0.start(), m0.end()) {
                    continue;
                }
                let chain_m = pm.name("chain").unwrap();
                let refs = parse_plos_s_chain(chain_m.as_str(), chain_m.start(), m0.end());
                for r in refs {
                    emit_ref(
                        r,
                        &mut m_counter,
                        &mut matched_spans,
                        &mut last_fig_in_block,
                        &mut mentions,
                    );
                }
            }

            // Pass 3: Standalone parenthesized S-figure ranges/lists
            for sm in STANDALONE_S_RE.captures_iter(txt) {
                let m0 = sm.get(0).unwrap();
                let prev_ok = txt[..m0.start()]
                    .chars()
                    .next_back()
                    .is_some_and(|c| matches!(c, '(' | ';' | ',') || c.is_whitespace());
                let next_ok = txt[m0.end()..]
                    .chars()
                    .next()
                    .is_none_or(|c| matches!(c, ')' | ';' | ',' | '.') || c.is_whitespace());
                if !prev_ok || !next_ok {
                    continue;
                }
                if overlaps_existing(&matched_spans, m0.start(), m0.end()) {
                    continue;
                }
                let snum_str = sm.name("snum").unwrap().as_str();
                let snum: u32 = snum_str.parse().unwrap_or(0);
                if snum == 0 || snum > 30 {
                    continue;
                }
                let chain_m = sm.name("chain").unwrap();
                let all_same_num = S_NUM_EXTRACT_RE
                    .captures_iter(chain_m.as_str())
                    .all(|c| &c[1] == snum_str);
                if !all_same_num {
                    continue;
                }
                let refs = parse_plos_s_chain(chain_m.as_str(), chain_m.start(), m0.end());
                for r in refs {
                    emit_ref(
                        r,
                        &mut m_counter,
                        &mut matched_spans,
                        &mut last_fig_in_block,
                        &mut mentions,
                    );
                }
            }

            // Pass 4: Implicit "panel b" / "panels A to F" mentions within the same paragraph
            if let Some((fig_id, kind, full_num)) = last_fig_in_block {
                for im in IMPLICIT_PANEL_RE.captures_iter(txt) {
                    let m0 = im.get(0).unwrap();
                    if overlaps_existing(&matched_spans, m0.start(), m0.end()) {
                        continue;
                    }
                    let panels = expand_panel_spec(im.name("panels").unwrap().as_str());
                    if panels.is_empty() {
                        continue;
                    }
                    let rects = rects_for_char_span(block, m0.start(), m0.end());
                    if rects.is_empty() {
                        continue;
                    }
                    let (excerpt, hl_s, hl_e, ex_s, ex_e) =
                        extract_sentence_excerpt(txt, m0.start(), m0.end(), 460);
                    m_counter += 1;
                    matched_spans.push((m0.start(), m0.end()));
                    mentions.push(FigureMention {
                        id: format!("m_{m_counter}"),
                        page: page_num,
                        raw_text: m0.as_str().to_string(),
                        rects,
                        figure_id: fig_id.clone(),
                        figure_kind: kind.to_string(),
                        figure_number: full_num.clone(),
                        panel_labels: panels,
                        excerpt,
                        highlight_start: hl_s,
                        highlight_end: hl_e,
                        excerpt_rects: rects_for_char_span(block, ex_s, ex_e),
                        section: block.section.clone(),
                        resolved_paper_id: None,
                        resolved_figure_id: None,
                    });
                }
            }
        }
    }

    mentions
}

/// Bidirectionally connect `mentions` <-> `figures` & `panels` across BOTH the main paper
/// (`figures`) and any linked Supplementary PDFs (`supp_figures`).
pub fn link_mentions_and_figures(
    figures: &mut [FigureData],
    supp_figures: &[FigureData],
    mentions: &mut [FigureMention],
) {
    // Reset existing links on mutable `figures`
    for f in figures.iter_mut() {
        f.mention_ids.clear();
        for p in &mut f.panels {
            p.mention_ids.clear();
        }
    }

    // Index `figures` by canonical id (prefer non-supplement if duplicate)
    let mut main_idx_by_id: HashMap<String, usize> = HashMap::new();
    let mut main_supp_by_num: HashMap<String, usize> = HashMap::new();
    for (idx, f) in figures.iter().enumerate() {
        if !main_idx_by_id.contains_key(&f.id) || !f.source_is_supplement {
            main_idx_by_id.insert(f.id.clone(), idx);
        }
        if f.source_is_supplement || f.kind == "supplementary" {
            let clean_num = f.number.to_ascii_uppercase().trim_start_matches('S').to_string();
            main_supp_by_num.entry(clean_num).or_insert(idx);
        }
    }

    // Index read-only `supp_figures` by canonical id and clean number
    let mut ext_supp_by_id: HashMap<String, usize> = HashMap::new();
    let mut ext_supp_by_num: HashMap<String, usize> = HashMap::new();
    for (idx, sf) in supp_figures.iter().enumerate() {
        ext_supp_by_id.entry(sf.id.clone()).or_insert(idx);
        let clean_num = sf
            .number
            .to_ascii_uppercase()
            .trim_start_matches('S')
            .to_string();
        ext_supp_by_num.entry(clean_num).or_insert(idx);
    }

    for m in mentions.iter_mut() {
        let clean_num = m
            .figure_number
            .to_ascii_uppercase()
            .trim_start_matches('S')
            .to_string();

        // Try resolving into mutable `figures` first
        let target_main_idx = main_idx_by_id.get(&m.figure_id).copied().or_else(|| {
            if m.figure_kind == "supplementary" {
                main_supp_by_num.get(&clean_num).copied()
            } else {
                None
            }
        });

        if let Some(idx) = target_main_idx {
            let target = &mut figures[idx];
            m.resolved_paper_id = Some(target.source_paper_id.clone());
            m.resolved_figure_id = Some(target.id.clone());

            if !target.mention_ids.contains(&m.id) {
                target.mention_ids.push(m.id.clone());
            }

            if !m.panel_labels.is_empty() {
                for pl in &m.panel_labels {
                    for p in &mut target.panels {
                        if p.norm_label == *pl && !p.mention_ids.contains(&m.id) {
                            p.mention_ids.push(m.id.clone());
                        }
                    }
                }
            } else if target.panels.len() == 1 {
                let p = &mut target.panels[0];
                if !p.mention_ids.contains(&m.id) {
                    p.mention_ids.push(m.id.clone());
                }
            }
            continue;
        }

        // Otherwise try resolving into linked `supp_figures`
        let target_supp_idx = ext_supp_by_id.get(&m.figure_id).copied().or_else(|| {
            if m.figure_kind == "supplementary" {
                ext_supp_by_num.get(&clean_num).copied()
            } else {
                None
            }
        });

        if let Some(sidx) = target_supp_idx {
            let sf = &supp_figures[sidx];
            m.resolved_paper_id = Some(sf.source_paper_id.clone());
            m.resolved_figure_id = Some(sf.id.clone());
        } else {
            m.resolved_paper_id = None;
            m.resolved_figure_id = None;
        }
    }
}

/// Union in-text cited panel letters into each `DetectedFigure`'s `expected_panels` BEFORE
/// panel segmentation so panels omitted from a figure caption are still detected and verified.
pub fn merge_body_panels_into_figures(
    detected_figs: &mut [DetectedFigure],
    mentions: &[FigureMention],
) {
    let mut counts_by_fig: HashMap<&str, HashMap<char, usize>> = HashMap::new();
    let mut upper_votes: HashMap<&str, usize> = HashMap::new();
    let mut lower_votes: HashMap<&str, usize> = HashMap::new();

    for m in mentions {
        if m.panel_labels.is_empty() {
            continue;
        }
        let cnt = counts_by_fig.entry(m.figure_id.as_str()).or_default();
        for pl in &m.panel_labels {
            if let Some(ch) = pl.chars().next() {
                let low = ch.to_ascii_lowercase();
                if low.is_ascii_alphabetic() {
                    *cnt.entry(low).or_insert(0) += 1;
                }
            }
        }
        // Sample original letter casing right after a digit in `m.raw_text` (e.g. "1D", "2a")
        let bytes = m.raw_text.as_bytes();
        for i in 1..bytes.len() {
            if bytes[i - 1].is_ascii_digit()
                && bytes[i].is_ascii_alphabetic()
                && !bytes.get(i + 1).is_some_and(|b| b.is_ascii_alphabetic())
            {
                if bytes[i].is_ascii_uppercase() {
                    *upper_votes.entry(m.figure_id.as_str()).or_insert(0) += 1;
                } else {
                    *lower_votes.entry(m.figure_id.as_str()).or_insert(0) += 1;
                }
            }
        }
    }

    for df in detected_figs.iter_mut() {
        let Some(cnt) = counts_by_fig.get(df.id.as_str()) else {
            continue;
        };

        let mut orig_display: HashMap<char, String> = HashMap::new();
        for p in &df.expected_panels {
            if let Some(c) = p.chars().next() {
                orig_display.insert(c.to_ascii_lowercase(), p.clone());
            }
        }

        let use_upper = if !df.expected_panels.is_empty() {
            let uppers = df
                .expected_panels
                .iter()
                .filter(|p| p.chars().next().is_some_and(|c| c.is_uppercase()))
                .count();
            uppers * 2 >= df.expected_panels.len()
        } else {
            upper_votes.get(df.id.as_str()).copied().unwrap_or(0)
                > lower_votes.get(df.id.as_str()).copied().unwrap_or(0)
        };

        let mut combined: HashSet<char> = orig_display.keys().copied().collect();
        let mut sorted_keys: Vec<char> = cnt.keys().copied().collect();
        sorted_keys.sort();

        for ch in sorted_keys {
            if combined.contains(&ch) || !ch.is_ascii_alphabetic() {
                continue;
            }
            let c_cnt = cnt[&ch];
            if !combined.is_empty() {
                let max_ord = combined.iter().map(|&c| c as u8).max().unwrap_or(b'a');
                if (ch as u8) <= max_ord.saturating_add(3) || c_cnt >= 2 {
                    combined.insert(ch);
                }
            } else if (ch as u8) <= b'd' || c_cnt >= 2 {
                combined.insert(ch);
            }
        }

        // Fill obvious internal alphabetical gaps (2..=12 consecutive missing letters)
        if combined.len() >= 2 {
            let mut ords: Vec<u8> = combined.iter().map(|&c| c as u8).collect();
            ords.sort();
            for win in ords.windows(2) {
                let gap = win[1].saturating_sub(win[0]).saturating_sub(1);
                if (2..=12).contains(&gap) {
                    for code in (win[0] + 1)..win[1] {
                        combined.insert(code as char);
                    }
                }
            }
        }

        let mut final_chars: Vec<char> = combined.into_iter().collect();
        final_chars.sort();
        df.expected_panels = final_chars
            .into_iter()
            .map(|ch| {
                orig_display.get(&ch).cloned().unwrap_or_else(|| {
                    if use_upper {
                        ch.to_ascii_uppercase().to_string()
                    } else {
                        ch.to_string()
                    }
                })
            })
            .collect();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text_layout::WordToken;
    use lit_core::models::PanelData;

    fn mk_body_block(text: &str) -> BTreeMap<usize, Vec<TextBlock>> {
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
                bbox: [x, 0.25, x + w, 0.265],
                line_idx: 0,
                font_size: 9.5,
                is_bold: false,
                is_italic: false,
                is_superscript: false,
                char_x: Vec::new(),
            });
            spans.push((start, end));
            x += w + 0.004;
            cur = end + 1;
        }
        let mut map = BTreeMap::new();
        map.insert(
            1,
            vec![TextBlock {
                page: 1,
                bbox: [0.08, 0.25, x.min(0.92), 0.265],
                text: text.to_string(),
                words,
                word_char_spans: spans,
                font_size: 9.5,
                first_span_bold: false,
                first_span_font: "Helvetica".to_string(),
                role: "body".to_string(),
                section: Some("Results".to_string()),
                column: 0,
            }],
        );
        map
    }

    #[test]
    fn test_extract_complex_figure_mentions() {
        let blocks = mk_body_block(
            "Lineage tracing revealed expansion (Figs 1D–1F and S1A–S1C; Extended Data Fig. 2a–d; Figure 4—figure supplement 5D). Additional controls are shown in (S2H, S2I and S2K Fig) and (S3A–S3C) as well as panels A to C.",
        );
        let mentions = extract_figure_mentions(&blocks);
        assert!(mentions.iter().any(|m| m.figure_id == "fig_1" && m.panel_labels == vec!["d", "e", "f"]));
        assert!(mentions.iter().any(|m| m.figure_id == "supp_fig_1" && m.panel_labels == vec!["a", "b", "c"]));
        assert!(mentions.iter().any(|m| m.figure_id == "ext_fig_2" && m.panel_labels == vec!["a", "b", "c", "d"]));
        assert!(mentions.iter().any(|m| m.figure_id == "supp_fig_4-S5" && m.panel_labels == vec!["d"]));
        assert!(mentions.iter().any(|m| m.figure_id == "supp_fig_2" && m.panel_labels == vec!["h", "i", "k"]));
        assert!(mentions.iter().any(|m| m.figure_id == "supp_fig_3" && m.panel_labels == vec!["a", "b", "c"]));
        assert!(mentions.iter().any(|m| m.raw_text.eq_ignore_ascii_case("panels A to C") && m.panel_labels == vec!["a", "b", "c"]));
    }

    #[test]
    fn test_science_style_source_data_and_prose_guards() {
        let blocks = mk_body_block(
            "Quantitative dynamics (Fig. 4, A to F) were measured in Fig. 1a, 5 mice per cohort, and raw values are in Figure 4—source data 1. See also Figs 5F–5G’, S5B and S5C.",
        );
        let mentions = extract_figure_mentions(&blocks);
        assert!(mentions.iter().any(|m| m.figure_id == "fig_4" && m.panel_labels == vec!["a", "b", "c", "d", "e", "f"]));
        assert!(mentions.iter().any(|m| m.figure_id == "fig_1" && m.panel_labels == vec!["a"]));
        // "5 mice" must NOT be captured as fig_5
        assert!(!mentions.iter().any(|m| m.figure_id == "fig_5" && m.panel_labels.is_empty()));
        assert!(mentions.iter().any(|m| m.figure_id == "fig_5" && m.panel_labels == vec!["f", "g"]));
        assert!(mentions.iter().any(|m| m.figure_id == "supp_fig_5" && m.panel_labels == vec!["b", "c"]));
    }

    #[test]
    fn test_link_and_merge_body_panels() {
        let blocks = mk_body_block("As shown in Fig. 1A, 1B and 1E, signal increases sharply (Fig. S1A).");
        let mut mentions = extract_figure_mentions(&blocks);

        let mut detected = vec![DetectedFigure {
            id: "fig_1".to_string(),
            kind: "main".to_string(),
            number: "1".to_string(),
            label: "Fig. 1".to_string(),
            page: 1,
            caption_page: 1,
            bbox: [0.1, 0.1, 0.9, 0.4],
            caption_bbox: [0.1, 0.42, 0.9, 0.5],
            title: "Test".to_string(),
            caption: "Fig. 1 | Test.".to_string(),
            expected_panels: vec!["A".to_string(), "B".to_string()],
            subcaptions: BTreeMap::new(),
        }];
        merge_body_panels_into_figures(&mut detected, &mentions);
        // Gap C, D between B and E filled cleanly!
        assert_eq!(detected[0].expected_panels, vec!["A", "B", "C", "D", "E"]);

        let mut main_figs = vec![FigureData {
            id: "fig_1".to_string(),
            kind: "main".to_string(),
            number: "1".to_string(),
            source_paper_id: "p_main".to_string(),
            panels: vec![
                PanelData {
                    id: "p_a".to_string(),
                    label: "A".to_string(),
                    norm_label: "a".to_string(),
                    ..Default::default()
                },
                PanelData {
                    id: "p_e".to_string(),
                    label: "E".to_string(),
                    norm_label: "e".to_string(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }];
        let supp_figs = vec![FigureData {
            id: "supp_fig_1".to_string(),
            kind: "supplementary".to_string(),
            number: "1".to_string(),
            source_paper_id: "p_supp".to_string(),
            source_is_supplement: true,
            ..Default::default()
        }];

        link_mentions_and_figures(&mut main_figs, &supp_figs, &mut mentions);
        assert_eq!(main_figs[0].mention_ids.len(), 1);
        assert_eq!(main_figs[0].panels[0].mention_ids.len(), 1);
        assert_eq!(main_figs[0].panels[1].mention_ids.len(), 1);
        assert_eq!(mentions[1].resolved_paper_id.as_deref(), Some("p_supp"));
        assert_eq!(mentions[1].resolved_figure_id.as_deref(), Some("supp_fig_1"));
    }
}
