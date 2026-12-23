use crate::text_layout::{TextBlock, extract_sentence_excerpt, round5, token_sub_bbox};
use lit_core::models::{AcronymEntry, AcronymOccurrence};
use once_cell::sync::Lazy;
use regex::Regex;
use std::collections::{BTreeMap, HashMap, HashSet};

/// Common short uppercase tokens that should not be treated as domain acronyms.
pub static STOP_ACRONYMS: Lazy<HashSet<&'static str>> = Lazy::new(|| {
    let mut s: HashSet<&'static str> = [
        "A", "I", "P", "N", "T", "S", "R", "X", "Y", "Z",
        "AM", "AN", "AS", "AT", "BE", "BY", "DO", "IF", "IN", "IS", "IT",
        "NO", "OF", "ON", "OR", "SO", "TO", "UP", "US", "WE",
        "II", "III", "IV", "VI", "VII", "VIII", "IX", "XI", "XII",
        "FIG", "FIGS", "REF", "REFS", "EXT", "SUPP", "SD", "SE", "NS",
        "USA", "UK", "EU", "NIH", "NSF", "ERC", "DOI", "URL", "PDF",
        "MIN", "MAX", "AVG", "STD", "LOG", "DAY", "DAYS", "HR", "HRS", "SEC",
        "ML", "UL", "MG", "UG", "NG", "MM", "UM", "NM", "CM", "KM", "KB", "MB", "GB",
    ]
    .into_iter()
    .collect();
    // Explicitly preserve WT, KO, GO (Gene Ontology) when defined in text
    s.remove("WT");
    s.remove("KO");
    s.remove("GO");
    s
});

static PAREN_DEF_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?P<before>(?:[A-Za-z0-9α-ωΑ-Ω'/\-]+\s+){1,12}?)\(\s*(?P<short>[A-Za-z0-9][A-Za-z0-9\-/]{1,13})\s*(?:[,;][^)]*)?\)",
    )
    .unwrap()
});

static REV_PAREN_DEF_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"\b(?P<short>[A-Z][A-Za-z0-9\-]{1,11})\s*\(\s*(?P<long>[A-Za-z][A-Za-z0-9\s\-/']{6,95})\s*\)",
    )
    .unwrap()
});

static CLAUSE_SPLIT_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"[.;:!?]\s+|\(\s*").unwrap());

static LEAD_STOPWORD_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)^(?:the|a|an|of|in|for|and|or|to|with|by)\s+").unwrap()
});

fn is_valid_short_form(short: &str) -> bool {
    let char_len = short.chars().count();
    if !(2..=13).contains(&char_len) {
        return false;
    }
    if STOP_ACRONYMS.contains(short.to_ascii_uppercase().as_str()) {
        return false;
    }
    if short.chars().all(|c| c.is_ascii_digit()) {
        return false;
    }
    let alpha_cnt = short.chars().filter(|c| c.is_alphabetic()).count();
    let upper_cnt = short.chars().filter(|c| c.is_uppercase()).count();
    if alpha_cnt < 2 {
        return false;
    }
    if upper_cnt >= 2 {
        return true;
    }
    if upper_cnt == 1 && (short.contains('-') || short.chars().any(|c| c.is_ascii_digit())) {
        return true;
    }
    false
}

/// Schwartz-Hearst style backward character alignment from `short_form` into `before_text`.
/// Handles plurals (`hESCs -> human embryonic stem cells`) and hyphenated bio terms (`scRNA-seq`).
fn find_best_long_form(short_form: &str, before_text: &str) -> Option<String> {
    let mut core_short = short_form;
    let s_chars: Vec<char> = short_form.chars().collect();
    if s_chars.len() >= 3 && *s_chars.last()? == 's' && s_chars[s_chars.len() - 2].is_uppercase() {
        core_short = &short_form[..short_form.len() - 1];
    }

    let short_alnum: Vec<char> = core_short
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    if short_alnum.len() < 2 {
        return None;
    }

    // Trim leading punctuation/clauses in before_text
    let cleaned = CLAUSE_SPLIT_RE
        .split(before_text)
        .last()
        .unwrap_or("")
        .trim();
    let words: Vec<&str> = cleaned.split_whitespace().collect();
    if words.is_empty() {
        return None;
    }

    let max_words = words
        .len()
        .min((short_alnum.len() + 4).max(short_alnum.len() * 2));
    let cand_words = &words[words.len() - max_words..];
    let long_cand = cand_words.join(" ");
    let l_chars: Vec<char> = long_cand.chars().collect();
    if l_chars.is_empty() {
        return None;
    }

    let mut s_idx = short_alnum.len() - 1;
    let mut l_idx_opt: Option<usize> = Some(l_chars.len() - 1);

    loop {
        let curr_char = short_alnum[s_idx];
        let mut found: Option<usize> = None;
        let mut cur_l = l_idx_opt?;
        loop {
            if l_chars[cur_l].to_lowercase().next() == Some(curr_char) {
                if s_idx == 0 {
                    if cur_l == 0 || matches!(l_chars[cur_l - 1], ' ' | '-' | '/') {
                        found = Some(cur_l);
                        break;
                    }
                } else {
                    found = Some(cur_l);
                    break;
                }
            }
            if cur_l == 0 {
                break;
            }
            cur_l -= 1;
        }
        let matched_l = found?;
        if s_idx == 0 {
            l_idx_opt = Some(matched_l);
            break;
        }
        if matched_l == 0 {
            return None;
        }
        s_idx -= 1;
        l_idx_opt = Some(matched_l - 1);
    }

    let start_char = l_idx_opt?;
    let raw_extracted: String = l_chars[start_char..].iter().collect();
    let mut extracted = raw_extracted
        .trim_matches(|c: char| matches!(c, ' ' | ',' | ';' | ':' | '-' | '(' | ')'))
        .to_string();

    let short_char_len = short_form.chars().count();
    if extracted.chars().count() <= short_char_len + 2 {
        return None;
    }
    if extracted.split_whitespace().count() > (short_alnum.len() + 5).max(10) {
        return None;
    }
    if extracted.eq_ignore_ascii_case(short_form) {
        return None;
    }

    extracted = LEAD_STOPWORD_RE.replace(&extracted, "").into_owned();
    if extracted.chars().count() <= short_char_len + 2 {
        return None;
    }
    let first_ch = extracted.chars().next()?.to_lowercase().next()?;
    if first_ch != short_alnum[0] {
        return None;
    }
    Some(extracted)
}

/// Discover acronym definitions across the paper and locate all occurrences with tight hover bboxes.
pub fn extract_acronyms(blocks_by_page: &BTreeMap<usize, Vec<TextBlock>>) -> Vec<AcronymEntry> {
    // short -> (long, def_page, def_excerpt)
    let mut definitions: HashMap<String, (String, usize, String)> = HashMap::new();

    // Pass 1: Discover definitions in reading order (body + captions; skip header_footer/reference/figure_text)
    for (&page_num, blocks) in blocks_by_page {
        for block in blocks {
            if matches!(
                block.role.as_str(),
                "header_footer" | "reference" | "figure_text"
            ) {
                continue;
            }
            let txt = &block.text;

            // Standard `long form (SHORT)`
            for caps in PAREN_DEF_RE.captures_iter(txt) {
                let m_all = caps.get(0).unwrap();
                let short = caps.name("short").unwrap().as_str().trim();
                if definitions.contains_key(short) || !is_valid_short_form(short) {
                    continue;
                }
                let before = caps.name("before").unwrap().as_str();
                if let Some(long_form) = find_best_long_form(short, before) {
                    let (excerpt, _, _, _, _) =
                        extract_sentence_excerpt(txt, m_all.start(), m_all.end(), 240);
                    definitions.insert(short.to_string(), (long_form, page_num, excerpt));
                }
            }

            // Reverse `SHORT (long form)`
            for caps in REV_PAREN_DEF_RE.captures_iter(txt) {
                let m_all = caps.get(0).unwrap();
                let short = caps.name("short").unwrap().as_str().trim();
                if definitions.contains_key(short) || !is_valid_short_form(short) {
                    continue;
                }
                let cand_long = caps.name("long").unwrap().as_str().trim();
                if cand_long.split_whitespace().count() >= 2 {
                    if let Some(long_form) = find_best_long_form(short, cand_long) {
                        if (long_form.chars().count() as f32)
                            >= (cand_long.chars().count() as f32) * 0.7
                        {
                            let (excerpt, _, _, _, _) =
                                extract_sentence_excerpt(txt, m_all.start(), m_all.end(), 240);
                            definitions
                                .insert(short.to_string(), (long_form, page_num, excerpt));
                        }
                    }
                }
            }
        }
    }

    if definitions.is_empty() {
        return Vec::new();
    }

    // Build lookup map including singular/plural variants (e.g. hESC <-> hESCs, DEG <-> DEGs)
    let mut variant_to_canonical: HashMap<String, String> = HashMap::new();
    for short in definitions.keys() {
        variant_to_canonical.insert(short.clone(), short.clone());
        let chars: Vec<char> = short.chars().collect();
        if chars.len() >= 3
            && *chars.last().unwrap() == 's'
            && chars[chars.len() - 2].is_uppercase()
        {
            let singular = &short[..short.len() - 1];
            if !definitions.contains_key(singular) {
                variant_to_canonical.insert(singular.to_string(), short.clone());
            }
        } else if chars.len() >= 2 && chars.last().unwrap().is_uppercase() {
            let plural = format!("{short}s");
            if !definitions.contains_key(&plural) {
                variant_to_canonical.insert(plural, short.clone());
            }
        }
    }

    // Pass 2: Find every occurrence across body and caption words
    let mut occ_map: HashMap<String, Vec<AcronymOccurrence>> = definitions
        .keys()
        .map(|s| (s.clone(), Vec::new()))
        .collect();

    const STRIP_PUNCT: &[char] = &[
        '.', ',', ';', ':', '!', '?', '(', ')', '[', ']', '{', '}', '"', '\'', '`', '\u{201c}',
        '\u{201d}', '\u{2018}', '\u{2019}',
    ];

    for (&page_num, blocks) in blocks_by_page {
        for block in blocks {
            if matches!(
                block.role.as_str(),
                "header_footer" | "reference" | "figure_text"
            ) {
                continue;
            }
            for tok in &block.words {
                let clean_tok = tok.text.trim_matches(STRIP_PUNCT);
                if clean_tok.is_empty() {
                    continue;
                }
                let mut canonical = variant_to_canonical.get(clean_tok).cloned();
                let mut matched_substr = clean_tok;
                if canonical.is_none() && clean_tok.contains('/') {
                    for sub in clean_tok.split('/') {
                        if let Some(c) = variant_to_canonical.get(sub) {
                            canonical = Some(c.clone());
                            matched_substr = sub;
                            break;
                        }
                    }
                }
                if let Some(canon) = canonical {
                    let sub = if let Some(rel_s) = tok.text.find(matched_substr) {
                        token_sub_bbox(tok, rel_s, rel_s + matched_substr.len())
                    } else {
                        tok.bbox
                    };
                    if let Some(list) = occ_map.get_mut(&canon) {
                        list.push(AcronymOccurrence {
                            page: page_num,
                            bbox: [
                                round5(sub[0]),
                                round5(sub[1]),
                                round5(sub[2]),
                                round5(sub[3]),
                            ],
                        });
                    }
                }
            }
        }
    }

    let mut ordered: Vec<(String, (String, usize, String))> = definitions.into_iter().collect();
    ordered.sort_by(|a, b| {
        let ca = occ_map.get(&a.0).map(|v| v.len()).unwrap_or(0);
        let cb = occ_map.get(&b.0).map(|v| v.len()).unwrap_or(0);
        cb.cmp(&ca).then_with(|| a.0.cmp(&b.0))
    });

    let mut entries = Vec::new();
    for (idx, (short, (long_form, def_page, def_excerpt))) in ordered.into_iter().enumerate() {
        let occs = occ_map.remove(&short).unwrap_or_default();
        if occs.is_empty() {
            continue;
        }
        entries.push(AcronymEntry {
            id: format!("acr_{}", idx + 1),
            short,
            long: long_form,
            definition_page: def_page,
            definition_excerpt: def_excerpt,
            occurrences: occs,
        });
    }
    entries
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text_layout::{InputPage, InputWord, extract_page_blocks};

    fn make_page_from_sentence(sentence: &str) -> BTreeMap<usize, Vec<TextBlock>> {
        let mut words = Vec::new();
        let mut x = 0.08f32;
        for tok in sentence.split_whitespace() {
            let w = (tok.len() as f32 * 0.008).min(0.2);
            words.push(InputWord {
                text: tok.to_string(),
                bbox: [x, 0.20, x + w, 0.215],
                char_x: Vec::new(),
                font_size: 9.5,
                font_name: "Helvetica".to_string(),
                is_bold: false,
                is_italic: false,
                line_idx: 0,
            });
            x += w + 0.005;
        }
        let page = InputPage {
            page: 1,
            width: 612.0,
            height: 792.0,
            words,
            objects: vec![],
            links: vec![],
        };
        let (blocks, _) = extract_page_blocks(&[page]);
        blocks
    }

    #[test]
    fn test_standard_plural_and_reverse_acronyms() {
        let blocks = make_page_from_sentence(
            "Human embryonic stem cells (hESCs) were profiled using single-cell RNA sequencing (scRNA-seq). Next, hESC clusters and scRNA-seq libraries revealed DEGs (differentially expressed genes) across all DEGs.",
        );
        let acrs = extract_acronyms(&blocks);
        let by_short: HashMap<&str, &AcronymEntry> =
            acrs.iter().map(|a| (a.short.as_str(), a)).collect();

        assert_eq!(
            by_short.get("hESCs").map(|a| a.long.as_str()),
            Some("Human embryonic stem cells")
        );
        assert_eq!(by_short["hESCs"].occurrences.len(), 2); // (hESCs) + singular hESC

        assert_eq!(
            by_short.get("scRNA-seq").map(|a| a.long.as_str()),
            Some("single-cell RNA sequencing")
        );
        assert_eq!(by_short["scRNA-seq"].occurrences.len(), 2);

        assert_eq!(
            by_short.get("DEGs").map(|a| a.long.as_str()),
            Some("differentially expressed genes")
        );
        assert_eq!(by_short["DEGs"].occurrences.len(), 2);
    }

    #[test]
    fn test_stop_acronyms_filtered() {
        let blocks = make_page_from_sentence(
            "All samples were compared in the United States of America (USA) with wild type (WT) controls.",
        );
        let acrs = extract_acronyms(&blocks);
        assert!(!acrs.iter().any(|a| a.short == "USA"));
        assert!(acrs.iter().any(|a| a.short == "WT" && a.long == "wild type"));
    }
}
