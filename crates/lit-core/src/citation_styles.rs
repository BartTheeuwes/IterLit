use crate::db::Database;
use crate::metadata::clean_doi;
use crate::models::{
    MetadataUpdate, PaperSummary, WordBibliographyBlock, WordBibliographyEntry,
    WordCitationCluster, WordFormatResponse, WordFormattedCluster, WordStyleInfo,
};
use anyhow::Result;
use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

const PARTICLES: &[&str] = &[
    "de", "del", "della", "der", "den", "van", "von", "la", "le", "da", "di", "du", "ten", "ter",
    "al", "el", "st", "st.",
];

static MULTI_WS_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\s+").unwrap());
static MULTI_SPACE_2_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\s{2,}").unwrap());
static TRAILING_INITIALS_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^[A-Z]{1,3}\.?$").unwrap());
static AND_AMP_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)\s+and\s+|\s*&\s*").unwrap());
static ELLIPSIS_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"…|\.\.\.").unwrap());
static NON_ALNUM_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"[^a-z0-9]+").unwrap());

#[derive(Debug, Clone)]
pub struct ParsedAuthor {
    pub family: String,
    pub given: String,
    pub initials_dot: String,
    pub initials_tight: String,
    pub initials_bare: String,
}

fn html_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Return all 11 built-in academic citation styles in exact UI display order.
pub fn list_styles() -> Vec<WordStyleInfo> {
    vec![
        WordStyleInfo {
            id: "nature".into(),
            name: "Nature".into(),
            category: "numeric".into(),
            example_intext: "…lineage tracing¹⁻³.".into(),
            example_bib: "1. Minoux, M. & Rijli, F. M. Title. Nature 610, 123–130 (2022).".into(),
        },
        WordStyleInfo {
            id: "cell".into(),
            name: "Cell / Cell Reports / Dev. Cell".into(),
            category: "author-year".into(),
            example_intext: "(Minoux and Rijli, 2009; Lohoff et al., 2025)".into(),
            example_bib: "Minoux, M., and Rijli, F.M. (2009). Title. Dev. Cell 136, 637–651.".into(),
        },
        WordStyleInfo {
            id: "science".into(),
            name: "Science".into(),
            category: "numeric".into(),
            example_intext: "…early organogenesis (1–3).".into(),
            example_bib: "1. M. Minoux, F. M. Rijli, Title. Science 378, 123–130 (2022).".into(),
        },
        WordStyleInfo {
            id: "pnas".into(),
            name: "PNAS".into(),
            category: "numeric".into(),
            example_intext: "…neural crest patterning (1–3).".into(),
            example_bib: "1. M. Minoux, F. M. Rijli, Title. Proc. Natl. Acad. Sci. U.S.A. 119, 123–130 (2022).".into(),
        },
        WordStyleInfo {
            id: "development".into(),
            name: "Development".into(),
            category: "author-year".into(),
            example_intext: "(Minoux and Rijli, 2009)".into(),
            example_bib: "Minoux, M. and Rijli, F. M. (2009). Title. Development 136, 637–651.".into(),
        },
        WordStyleInfo {
            id: "elife".into(),
            name: "eLife".into(),
            category: "author-year".into(),
            example_intext: "(Minoux and Rijli, 2009; Lohoff et al., 2025)".into(),
            example_bib: "Minoux M, Rijli FM. 2009. Title. eLife 136:637–651.".into(),
        },
        WordStyleInfo {
            id: "plos".into(),
            name: "PLOS Biology / PLOS ONE".into(),
            category: "numeric".into(),
            example_intext: "…mouse gastrulation [1–3].".into(),
            example_bib: "1. Minoux M, Rijli FM. Title. PLOS Biol. 2022;20(4):e3001234.".into(),
        },
        WordStyleInfo {
            id: "apa".into(),
            name: "APA 7th Edition".into(),
            category: "author-year".into(),
            example_intext: "(Minoux & Rijli, 2009; Lohoff et al., 2025)".into(),
            example_bib: "Minoux, M., & Rijli, F. M. (2009). Title. Development, 136(4), 637–651.".into(),
        },
        WordStyleInfo {
            id: "vancouver".into(),
            name: "Vancouver (ICMJE)".into(),
            category: "numeric".into(),
            example_intext: "…lineage tracing (1–3).".into(),
            example_bib: "1. Minoux M, Rijli FM. Title. Development. 2009;136(4):637–651.".into(),
        },
        WordStyleInfo {
            id: "harvard".into(),
            name: "Harvard".into(),
            category: "author-year".into(),
            example_intext: "(Minoux and Rijli, 2009)".into(),
            example_bib: "Minoux, M. and Rijli, F.M. (2009) 'Title', Development, 136(4), pp. 637–651.".into(),
        },
        WordStyleInfo {
            id: "ieee".into(),
            name: "IEEE".into(),
            category: "numeric".into(),
            example_intext: "…lineage tracing [1]–[3].".into(),
            example_bib: r#"[1] M. Minoux and F. M. Rijli, "Title," Development, vol. 136, no. 4, pp. 637–651, 2009."#.into(),
        },
    ]
}

/// Parse an author name into family, given, and dotted/tight/bare initials.
pub fn parse_author_name(raw: &str) -> ParsedAuthor {
    let collapsed = MULTI_WS_RE.replace_all(raw.trim(), " ");
    let s = collapsed.trim().trim_matches([',', ';']);
    if s.is_empty() {
        return ParsedAuthor {
            family: "Unknown".into(),
            given: String::new(),
            initials_dot: String::new(),
            initials_tight: String::new(),
            initials_bare: String::new(),
        };
    }

    let (family, given) = if let Some((f, g)) = s.split_once(',') {
        (f.trim().to_string(), g.trim().to_string())
    } else {
        let toks: Vec<&str> = s.split_whitespace().collect();
        if toks.len() == 1 {
            (toks[0].to_string(), String::new())
        } else if TRAILING_INITIALS_RE.is_match(toks[toks.len() - 1]) && toks[0].chars().count() > 2
        {
            (toks[0].to_string(), toks[1..].join(" "))
        } else {
            let mut idx = toks.len() - 1;
            while idx > 1 && PARTICLES.contains(&toks[idx - 1].to_ascii_lowercase().as_str()) {
                idx -= 1;
            }
            (toks[idx..].join(" "), toks[..idx].join(" "))
        }
    };

    let mut init_letters: Vec<char> = Vec::new();
    let given_clean = given.replace('.', " ");
    for tok in given_clean.split(|c: char| c.is_whitespace() || c == '-') {
        let tok = tok.trim();
        if tok.is_empty() {
            continue;
        }
        let char_cnt = tok.chars().count();
        if char_cnt <= 3 && tok.chars().all(|c| c.is_uppercase()) {
            init_letters.extend(tok.chars());
        } else if let Some(first) = tok.chars().next()
            && first.is_alphabetic()
        {
            for up in first.to_uppercase() {
                init_letters.push(up);
            }
        }
    }

    let initials_dot = init_letters
        .iter()
        .map(|ch| format!("{ch}."))
        .collect::<Vec<_>>()
        .join(" ");
    let initials_tight = init_letters
        .iter()
        .map(|ch| format!("{ch}."))
        .collect::<Vec<_>>()
        .join("");
    let initials_bare: String = init_letters.into_iter().collect();

    ParsedAuthor {
        family: if family.is_empty() {
            "Unknown".into()
        } else {
            family
        },
        given,
        initials_dot,
        initials_tight,
        initials_bare,
    }
}

pub fn get_paper_authors(paper: &PaperSummary) -> Vec<ParsedAuthor> {
    let raw_list: Vec<String> = if !paper.authors_list.is_empty() {
        paper
            .authors_list
            .iter()
            .map(|a| a.trim())
            .filter(|a| !a.is_empty() && !a.eq_ignore_ascii_case("et al."))
            .map(String::from)
            .collect()
    } else if !paper.authors.is_empty() {
        if paper.authors.contains(';') {
            paper
                .authors
                .split(';')
                .map(str::trim)
                .filter(|a| !a.is_empty())
                .map(String::from)
                .collect()
        } else {
            let cleaned = AND_AMP_RE.replace_all(&paper.authors, ", ");
            let cleaned = ELLIPSIS_RE.replace_all(&cleaned, ",");
            cleaned
                .split(',')
                .map(str::trim)
                .filter(|a| !a.is_empty() && !a.eq_ignore_ascii_case("et al."))
                .map(String::from)
                .collect()
        }
    } else {
        Vec::new()
    };

    raw_list.iter().map(|a| parse_author_name(a)).collect()
}

/// Compact author display for Word Add-in & library cards (`"Minoux"`, `"Minoux & Rijli"`, `"Minoux et al."`).
pub fn short_authors_display(paper: &PaperSummary) -> String {
    let auths = get_paper_authors(paper);
    match auths.len() {
        0 => "Unknown".to_string(),
        1 => auths[0].family.clone(),
        2 => format!("{} & {}", auths[0].family, auths[1].family),
        _ => format!("{} et al.", auths[0].family),
    }
}

/// Convert a `PaperSummary` to standard CSL-JSON interoperable with Zotero/Mendeley/Pandoc.
pub fn paper_to_csl_json(paper: &PaperSummary) -> Value {
    let authors = get_paper_authors(paper);
    let mut obj = serde_json::Map::new();
    obj.insert("id".into(), json!(paper.paper_id));
    obj.insert("type".into(), json!("article-journal"));
    obj.insert("title".into(), json!(paper.title));
    obj.insert(
        "author".into(),
        Value::Array(
            authors
                .into_iter()
                .map(|a| json!({ "family": a.family, "given": a.given }))
                .collect(),
        ),
    );
    if !paper.journal.is_empty() {
        obj.insert("container-title".into(), json!(paper.journal));
    }
    if let Some(y) = paper.year {
        obj.insert("issued".into(), json!({ "date-parts": [[y]] }));
    }
    if !paper.volume.is_empty() {
        obj.insert("volume".into(), json!(paper.volume));
    }
    if !paper.issue.is_empty() {
        obj.insert("issue".into(), json!(paper.issue));
    }
    if !paper.pages.is_empty() {
        obj.insert("page".into(), json!(paper.pages));
    }
    if let Some(ref d) = paper.doi
        && !d.is_empty()
    {
        obj.insert("DOI".into(), json!(d));
    }
    if let Some(ref pmid) = paper.pmid
        && !pmid.is_empty()
    {
        obj.insert("PMID".into(), json!(pmid));
    }
    if let Some(ref pmcid) = paper.pmcid
        && !pmcid.is_empty()
    {
        obj.insert("PMCID".into(), json!(pmcid));
    }
    if !paper.url.is_empty() {
        obj.insert("URL".into(), json!(paper.url));
    }
    if !paper.publisher.is_empty() {
        obj.insert("publisher".into(), json!(paper.publisher));
    }
    Value::Object(obj)
}

fn compress_number_ranges(nums: &[usize], style_id: &str) -> String {
    let mut uniq: Vec<usize> = nums.to_vec();
    uniq.sort_unstable();
    uniq.dedup();
    if uniq.is_empty() {
        return String::new();
    }

    let mut ranges: Vec<(usize, usize)> = Vec::new();
    let mut start = uniq[0];
    let mut end = uniq[0];
    for &n in &uniq[1..] {
        if n == end + 1 {
            end = n;
        } else {
            ranges.push((start, end));
            start = n;
            end = n;
        }
    }
    ranges.push((start, end));

    if style_id == "ieee" {
        let parts: Vec<String> = ranges
            .into_iter()
            .map(|(a, b)| {
                if b >= a + 2 {
                    format!("[{a}]–[{b}]")
                } else {
                    (a..=b)
                        .map(|x| format!("[{x}]"))
                        .collect::<Vec<_>>()
                        .join(", ")
                }
            })
            .collect();
        return parts.join(", ");
    }

    let sep = if matches!(style_id, "nature" | "plos" | "vancouver") {
        ","
    } else {
        ", "
    };
    let parts: Vec<String> = ranges
        .into_iter()
        .map(|(a, b)| {
            if b >= a + 2 {
                format!("{a}–{b}")
            } else if b == a + 1 {
                format!("{a}{sep}{b}")
            } else {
                a.to_string()
            }
        })
        .collect();
    parts.join(sep)
}

fn format_intext_author_year(
    paper: &PaperSummary,
    style_id: &str,
    disambig_letter: &str,
    suppress_author: bool,
    prefix: &str,
    suffix: &str,
    locator: &str,
) -> (String, String) {
    let authors = get_paper_authors(paper);
    let yr = match paper.year {
        Some(y) => format!("{y}{disambig_letter}"),
        None => format!("n.d.{disambig_letter}"),
    };
    let conj = if style_id == "apa" { " & " } else { " and " };

    let (auth_html, auth_txt) = match authors.len() {
        0 => {
            let t = paper
                .title
                .split_whitespace()
                .next()
                .unwrap_or("Anonymous")
                .to_string();
            (html_escape(&t), t)
        }
        1 => {
            let t = authors[0].family.clone();
            (html_escape(&t), t)
        }
        2 => {
            let t = format!("{}{}{}", authors[0].family, conj, authors[1].family);
            (html_escape(&t), t)
        }
        _ => {
            let t = format!("{} et al.", authors[0].family);
            if style_id == "development" {
                (format!("{} <i>et al.</i>", html_escape(&authors[0].family)), t)
            } else {
                (html_escape(&t), t)
            }
        }
    };

    let loc_part = if !locator.trim().is_empty() {
        format!(", {}", locator.trim())
    } else {
        String::new()
    };
    let pref = if !prefix.trim().is_empty() {
        format!("{} ", prefix.trim())
    } else {
        String::new()
    };
    let suf = if !suffix.trim().is_empty() {
        format!(" {}", suffix.trim())
    } else {
        String::new()
    };

    let (core_html, core_txt) = if suppress_author {
        let ct = format!("{yr}{loc_part}");
        (html_escape(&ct), ct)
    } else {
        let sep = ", ";
        let ct = format!("{auth_txt}{sep}{yr}{loc_part}");
        let ch = format!("{auth_html}{}", html_escape(&format!("{sep}{yr}{loc_part}")));
        (ch, ct)
    };

    let full_txt = format!("{pref}{core_txt}{suf}").trim().to_string();
    let full_html = format!("{}{core_html}{}", html_escape(&pref), html_escape(&suf))
        .trim()
        .to_string();
    (full_html, full_txt)
}

fn format_bib_authors(authors: &[ParsedAuthor], style_id: &str) -> (String, String) {
    if authors.is_empty() {
        return ("Anonymous".into(), "Anonymous".into());
    }

    let fmt_one = |a: &ParsedAuthor| -> String {
        let fam = &a.family;
        match style_id {
            "nature" => format!("{fam}, {}", a.initials_dot)
                .trim_end_matches([',', ' '])
                .to_string(),
            "cell" | "harvard" => format!("{fam}, {}", a.initials_tight)
                .trim_end_matches([',', ' '])
                .to_string(),
            "science" | "pnas" | "ieee" => format!("{} {fam}", a.initials_dot).trim().to_string(),
            "vancouver" | "plos" | "elife" => {
                format!("{fam} {}", a.initials_bare).trim().to_string()
            }
            _ => format!("{fam}, {}", a.initials_dot)
                .trim_end_matches([',', ' '])
                .to_string(),
        }
    };

    let max_before_etal = match style_id {
        "nature" | "science" | "pnas" => 5,
        "vancouver" | "plos" | "harvard" | "ieee" => 6,
        "cell" | "elife" | "development" => 10,
        "apa" => 20,
        _ => 6,
    };

    if authors.len() > max_before_etal {
        if style_id == "nature" {
            let first = fmt_one(&authors[0]);
            return (format!("{} <i>et al.</i>", html_escape(&first)), format!("{first} et al."));
        }
        if style_id == "apa" {
            let head: Vec<String> = authors.iter().take(19).map(fmt_one).collect();
            let last = fmt_one(&authors[authors.len() - 1]);
            let txt = format!("{}, … {last}", head.join(", "));
            return (html_escape(&txt), txt);
        }
        let shown: Vec<String> = authors.iter().take(max_before_etal).map(fmt_one).collect();
        if matches!(style_id, "science" | "pnas" | "development" | "cell") {
            let slice = if style_id == "science" {
                &shown[..1]
            } else {
                &shown[..]
            };
            let joined = slice.join(", ");
            let txt = format!("{joined}, et al.");
            let html = format!("{}, <i>et al.</i>", html_escape(&joined));
            return (html, txt);
        }
        let txt = format!("{}, et al.", shown.join(", "));
        return (html_escape(&txt), txt);
    }

    let formatted: Vec<String> = authors.iter().map(fmt_one).collect();
    if formatted.len() == 1 {
        return (html_escape(&formatted[0]), formatted[0].clone());
    }

    let head = formatted[..formatted.len() - 1].join(", ");
    let last = &formatted[formatted.len() - 1];
    let txt = match style_id {
        "vancouver" | "plos" | "elife" => formatted.join(", "),
        "nature" => format!("{head} & {last}"),
        "apa" => format!("{head}, & {last}"),
        "cell" => format!("{head}, and {last}"),
        "development" | "harvard" | "ieee" => format!("{head} and {last}"),
        _ => format!("{head}, {last}"),
    };
    (html_escape(&txt), txt)
}

fn clean_spaces(s: &str) -> String {
    MULTI_SPACE_2_RE.replace_all(s, " ").trim().to_string()
}

/// Format ONE bibliography entry as `(html, plain_text)`.
pub fn format_bibliography_entry(
    paper: &PaperSummary,
    style_id: &str,
    number: Option<usize>,
    disambig_letter: &str,
) -> (String, String) {
    let authors = get_paper_authors(paper);
    let (auth_html, auth_txt) = format_bib_authors(&authors, style_id);
    let title_raw = if paper.title.trim().is_empty() {
        "Untitled"
    } else {
        paper.title.trim()
    };
    let title = title_raw.trim_end_matches('.');
    let journal = paper.journal.trim();
    let yr = match paper.year {
        Some(y) => format!("{y}{disambig_letter}"),
        None => format!("n.d.{disambig_letter}"),
    };
    let vol = paper.volume.trim();
    let iss = paper.issue.trim();
    let pages = paper.pages.trim().replace('-', "–");
    let doi_url = paper
        .doi
        .as_deref()
        .filter(|d| !d.trim().is_empty())
        .map(|d| format!("https://doi.org/{d}"))
        .unwrap_or_default();

    let vol_t = if !vol.is_empty() {
        format!(" {vol}")
    } else {
        String::new()
    };
    let pages_t = if !pages.is_empty() {
        format!(", {pages}")
    } else {
        String::new()
    };

    match style_id {
        "nature" => {
            let num_p = number.map(|n| format!("{n}. ")).unwrap_or_default();
            let j_html = if !journal.is_empty() {
                format!("<i>{}</i>", html_escape(journal))
            } else {
                String::new()
            };
            let v_html = if !vol.is_empty() {
                format!(" <b>{}</b>", html_escape(vol))
            } else {
                String::new()
            };
            let p_html = if !pages.is_empty() {
                format!(", {}", html_escape(&pages))
            } else {
                String::new()
            };
            let mut h = format!(
                "{num_p}{auth_html} {}. {j_html}{v_html}{p_html} ({}).",
                html_escape(title),
                html_escape(&yr)
            );
            let mut t = format!("{num_p}{auth_txt} {title}. {journal}{vol_t}{pages_t} ({yr}).");
            if !doi_url.is_empty() {
                h.push_str(&format!(" {}", html_escape(&doi_url)));
                t.push_str(&format!(" {doi_url}"));
            }
            (clean_spaces(&h), clean_spaces(&t))
        }
        "cell" => {
            let j_html = if !journal.is_empty() {
                format!("<i>{}</i>", html_escape(journal))
            } else {
                String::new()
            };
            let v_str = if !vol.is_empty() {
                format!(" <i>{}</i>", html_escape(vol))
            } else {
                String::new()
            };
            let p_str = if !pages.is_empty() {
                format!(", {}", html_escape(&pages))
            } else {
                String::new()
            };
            let mut h = format!(
                "{auth_html} ({}). {}. {j_html}{v_str}{p_str}.",
                html_escape(&yr),
                html_escape(title)
            );
            let mut t = format!("{auth_txt} ({yr}). {title}. {journal}{vol_t}{pages_t}.");
            if !doi_url.is_empty() {
                h.push_str(&format!(" {}", html_escape(&doi_url)));
                t.push_str(&format!(" {doi_url}"));
            }
            (clean_spaces(&h), clean_spaces(&t))
        }
        "science" | "pnas" => {
            let num_p = number.map(|n| format!("{n}. ")).unwrap_or_default();
            let j_html = if !journal.is_empty() {
                format!("<i>{}</i>", html_escape(journal))
            } else {
                String::new()
            };
            let v_html = if !vol.is_empty() {
                format!(" <b>{}</b>", html_escape(vol))
            } else {
                String::new()
            };
            let p_html = if !pages.is_empty() {
                format!(", {}", html_escape(&pages))
            } else {
                String::new()
            };
            let h = format!(
                "{num_p}{auth_html}, {}. {j_html}{v_html}{p_html} ({}).",
                html_escape(title),
                html_escape(&yr)
            );
            let t = format!("{num_p}{auth_txt}, {title}. {journal}{vol_t}{pages_t} ({yr}).");
            (clean_spaces(&h), clean_spaces(&t))
        }
        "development" => {
            let j_html = if !journal.is_empty() {
                format!("<i>{}</i>", html_escape(journal))
            } else {
                String::new()
            };
            let v_html = if !vol.is_empty() {
                format!(" <b>{}</b>", html_escape(vol))
            } else {
                String::new()
            };
            let p_html = if !pages.is_empty() {
                format!(", {}", html_escape(&pages))
            } else {
                String::new()
            };
            let h = format!(
                "{auth_html} ({}). {}. {j_html}{v_html}{p_html}.",
                html_escape(&yr),
                html_escape(title)
            );
            let t = format!("{auth_txt} ({yr}). {title}. {journal}{vol_t}{pages_t}.");
            (clean_spaces(&h), clean_spaces(&t))
        }
        "elife" => {
            let j_html = if !journal.is_empty() {
                format!("<i>{}</i>", html_escape(journal))
            } else {
                String::new()
            };
            let (vp, vp_t) = if !vol.is_empty() && !pages.is_empty() {
                (
                    format!(" <b>{}</b>:{}", html_escape(vol), html_escape(&pages)),
                    format!(" {vol}:{pages}"),
                )
            } else if !vol.is_empty() {
                (format!(" <b>{}</b>", html_escape(vol)), format!(" {vol}"))
            } else {
                (String::new(), String::new())
            };
            let mut h = format!(
                "{auth_html}. {}. {}. {j_html}{vp}.",
                html_escape(&yr),
                html_escape(title)
            );
            let mut t = format!("{auth_txt}. {yr}. {title}. {journal}{vp_t}.");
            if !doi_url.is_empty() {
                h.push_str(&format!(" {}", html_escape(&doi_url)));
                t.push_str(&format!(" {doi_url}"));
            }
            (clean_spaces(&h), clean_spaces(&t))
        }
        "vancouver" | "plos" => {
            let num_p = number.map(|n| format!("{n}. ")).unwrap_or_default();
            let vi = if !vol.is_empty() && !iss.is_empty() {
                format!("{vol}({iss})")
            } else {
                vol.to_string()
            };
            let vip = if !vi.is_empty() && !pages.is_empty() {
                format!("{vi}:{pages}")
            } else if !vi.is_empty() {
                vi
            } else {
                pages.clone()
            };
            let mid = if !journal.is_empty() && !vip.is_empty() {
                format!("{journal}. {yr};{vip}.")
            } else if !journal.is_empty() {
                format!("{journal}. {yr}.")
            } else {
                format!("{yr}.")
            };
            let mut h = format!(
                "{num_p}{auth_html}. {}. {}",
                html_escape(title),
                html_escape(&mid)
            );
            let mut t = format!("{num_p}{auth_txt}. {title}. {mid}");
            if !doi_url.is_empty() && style_id == "plos" {
                h.push_str(&format!(" {}", html_escape(&doi_url)));
                t.push_str(&format!(" {doi_url}"));
            }
            (clean_spaces(&h), clean_spaces(&t))
        }
        "harvard" => {
            let j_html = if !journal.is_empty() {
                format!("<i>{}</i>", html_escape(journal))
            } else {
                String::new()
            };
            let vi = if !vol.is_empty() && !iss.is_empty() {
                format!(", {vol}({iss})")
            } else if !vol.is_empty() {
                format!(", {vol}")
            } else {
                String::new()
            };
            let pp = if !pages.is_empty() {
                format!(", pp. {pages}")
            } else {
                String::new()
            };
            let h = format!(
                "{auth_html} ({}) '{}', {j_html}{}.",
                html_escape(&yr),
                html_escape(title),
                html_escape(&format!("{vi}{pp}"))
            );
            let t = format!("{auth_txt} ({yr}) '{title}', {journal}{vi}{pp}.");
            (clean_spaces(&h), clean_spaces(&t))
        }
        "ieee" => {
            let num_p = number.map(|n| format!("[{n}] ")).unwrap_or_default();
            let j_html = if !journal.is_empty() {
                format!("<i>{}</i>", html_escape(journal))
            } else {
                String::new()
            };
            let mut bits = Vec::new();
            if !vol.is_empty() {
                bits.push(format!("vol. {vol}"));
            }
            if !iss.is_empty() {
                bits.push(format!("no. {iss}"));
            }
            if !pages.is_empty() {
                bits.push(format!("pp. {pages}"));
            }
            bits.push(yr.clone());
            let tail = bits.join(", ");
            let h = format!(
                r#"{num_p}{auth_html}, "{}," {j_html}, {}."#,
                html_escape(title),
                html_escape(&tail)
            );
            let t = format!(r#"{num_p}{auth_txt}, "{title}," {journal}, {tail}."#);
            (clean_spaces(&h), clean_spaces(&t))
        }
        _ => {
            // Default: APA 7th Edition
            let j_html = if !journal.is_empty() {
                format!("<i>{}</i>", html_escape(journal))
            } else {
                String::new()
            };
            let v_html = if !vol.is_empty() {
                format!(", <i>{}</i>", html_escape(vol))
            } else {
                String::new()
            };
            let i_html = if !vol.is_empty() && !iss.is_empty() {
                format!("({})", html_escape(iss))
            } else {
                String::new()
            };
            let p_html = if !pages.is_empty() {
                format!(", {}", html_escape(&pages))
            } else {
                String::new()
            };
            let v_t = if !vol.is_empty() {
                format!(", {vol}")
            } else {
                String::new()
            };
            let i_t = if !vol.is_empty() && !iss.is_empty() {
                format!("({iss})")
            } else {
                String::new()
            };
            let mut h = format!(
                "{auth_html} ({}). {}. {j_html}{v_html}{i_html}{p_html}.",
                html_escape(&yr),
                html_escape(title)
            );
            let mut t = format!("{auth_txt} ({yr}). {title}. {journal}{v_t}{i_t}{pages_t}.");
            if !doi_url.is_empty() {
                h.push_str(&format!(" {}", html_escape(&doi_url)));
                t.push_str(&format!(" {doi_url}"));
            }
            (clean_spaces(&h), clean_spaces(&t))
        }
    }
}

/// Format every in-text citation cluster in a Word document AND produce the matching
/// sorted/numbered Bibliography.
pub fn format_document_citations(
    papers_by_id: &HashMap<String, PaperSummary>,
    style_id: &str,
    clusters: &[WordCitationCluster],
) -> WordFormatResponse {
    let all_styles = list_styles();
    let style_info = all_styles
        .into_iter()
        .find(|s| s.id == style_id)
        .unwrap_or_else(|| list_styles().into_iter().next().unwrap());
    let sid = style_info.id.as_str();
    let is_numeric = style_info.category == "numeric";

    // 1. Collect cited papers in order of first appearance
    let mut order_ids: Vec<String> = Vec::new();
    let mut seen_ids: HashSet<String> = HashSet::new();
    for cl in clusters {
        for item in &cl.items {
            if !item.paper_id.is_empty()
                && papers_by_id.contains_key(&item.paper_id)
                && seen_ids.insert(item.paper_id.clone())
            {
                order_ids.push(item.paper_id.clone());
            }
        }
    }

    // 2. Sort bibliography order
    let mut bib_order = order_ids;
    if !is_numeric {
        bib_order.sort_by(|a_id, b_id| {
            let key = |pid: &str| -> (String, i32, String) {
                let p = &papers_by_id[pid];
                let auths = get_paper_authors(p);
                let fam = auths
                    .first()
                    .map(|a| a.family.to_ascii_lowercase())
                    .unwrap_or_else(|| "zzz".into());
                let second = auths
                    .get(1)
                    .map(|a| a.family.to_ascii_lowercase())
                    .unwrap_or_default();
                (
                    fam,
                    p.year.unwrap_or(9999),
                    format!("{second} {}", p.title.to_ascii_lowercase()),
                )
            };
            key(a_id).cmp(&key(b_id))
        });
    }

    let num_by_pid: HashMap<String, usize> = bib_order
        .iter()
        .enumerate()
        .map(|(i, pid)| (pid.clone(), i + 1))
        .collect();

    // 3. Author-year disambiguation letters (e.g. 2022a, 2022b)
    let mut disambig_by_pid: HashMap<String, String> = HashMap::new();
    if !is_numeric {
        let mut groups: HashMap<(String, Option<i32>), Vec<String>> = HashMap::new();
        for pid in &bib_order {
            let p = &papers_by_id[pid];
            let (_, sample_txt) = format_intext_author_year(p, sid, "", false, "", "", "");
            groups.entry((sample_txt, p.year)).or_default().push(pid.clone());
        }
        for pids in groups.values() {
            if pids.len() > 1 {
                for (i, pid) in pids.iter().enumerate() {
                    let ch = (b'a' + (i % 26) as u8) as char;
                    disambig_by_pid.insert(pid.clone(), ch.to_string());
                }
            }
        }
    }

    // 4. Format each citation cluster
    let mut formatted_clusters = Vec::with_capacity(clusters.len());
    for cl in clusters {
        let valid_items: Vec<_> = cl
            .items
            .iter()
            .filter(|it| papers_by_id.contains_key(&it.paper_id))
            .collect();
        if valid_items.is_empty() {
            formatted_clusters.push(WordFormattedCluster {
                cluster_id: cl.cluster_id.clone(),
                html: "[Missing reference]".into(),
                text: "[Missing reference]".into(),
            });
            continue;
        }

        if is_numeric {
            let nums: Vec<usize> = valid_items
                .iter()
                .map(|it| num_by_pid[&it.paper_id])
                .collect();
            let comp = compress_number_ranges(&nums, sid);
            let pref = valid_items[0].prefix.trim();
            let suf = valid_items[valid_items.len() - 1].suffix.trim();
            let inner = format!(
                "{}{comp}{}",
                if !pref.is_empty() {
                    format!("{pref} ")
                } else {
                    String::new()
                },
                if !suf.is_empty() {
                    format!(" {suf}")
                } else {
                    String::new()
                }
            );
            let (html, text) = match sid {
                "nature" => (format!("<sup>{}</sup>", html_escape(&inner)), inner),
                "ieee" => (html_escape(&inner), inner),
                "plos" => {
                    let t = format!("[{inner}]");
                    (html_escape(&t), t)
                }
                _ => {
                    let t = format!("({inner})");
                    (html_escape(&t), t)
                }
            };
            formatted_clusters.push(WordFormattedCluster {
                cluster_id: cl.cluster_id.clone(),
                html,
                text,
            });
        } else {
            let mut html_parts = Vec::with_capacity(valid_items.len());
            let mut txt_parts = Vec::with_capacity(valid_items.len());
            for it in valid_items {
                let disambig = disambig_by_pid
                    .get(&it.paper_id)
                    .map(String::as_str)
                    .unwrap_or("");
                let (hp, tp) = format_intext_author_year(
                    &papers_by_id[&it.paper_id],
                    sid,
                    disambig,
                    it.suppress_author,
                    &it.prefix,
                    &it.suffix,
                    &it.locator,
                );
                html_parts.push(hp);
                txt_parts.push(tp);
            }
            formatted_clusters.push(WordFormattedCluster {
                cluster_id: cl.cluster_id.clone(),
                html: format!("({})", html_parts.join("; ")),
                text: format!("({})", txt_parts.join("; ")),
            });
        }
    }

    // 5. Format bibliography entries + Word HTML block
    let mut bib_entries = Vec::with_capacity(bib_order.len());
    let mut bib_p_tags = Vec::with_capacity(bib_order.len());
    let indent_style = if !is_numeric {
        "margin:0 0 6pt 24pt;text-indent:-24pt;font-size:10.5pt;line-height:1.35;"
    } else {
        "margin:0 0 5pt 22pt;text-indent:-22pt;font-size:10.5pt;line-height:1.35;"
    };

    for (idx0, pid) in bib_order.iter().enumerate() {
        let idx = idx0 + 1;
        let p = &papers_by_id[pid];
        let disambig = disambig_by_pid.get(pid).map(String::as_str).unwrap_or("");
        let (h, t) = format_bibliography_entry(p, sid, is_numeric.then_some(idx), disambig);
        bib_p_tags.push(format!(r#"<p style="{indent_style}">{h}</p>"#));
        bib_entries.push(WordBibliographyEntry {
            paper_id: pid.clone(),
            index: idx,
            html: h,
            text: t,
        });
    }

    let bibliography_html = bib_p_tags.join("\n");
    let bibliography_text = bib_entries
        .iter()
        .map(|e| e.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");

    WordFormatResponse {
        style: style_info,
        clusters: formatted_clusters,
        bibliography: WordBibliographyBlock {
            count: bib_entries.len(),
            entries: bib_entries,
            html: bibliography_html,
            text: bibliography_text,
        },
    }
}

fn norm_match_title(t: &str) -> String {
    let low = t.to_ascii_lowercase();
    NON_ALNUM_RE.replace_all(&low, " ").trim().to_string()
}

/// Match citations extracted from Mendeley Desktop / Mendeley Cite / Zotero Word fields
/// (CSL-JSON objects) against the LitReader library, optionally importing missing papers.
pub fn match_legacy_csl_items(
    db: &Database,
    items: &[Value],
    import_missing: bool,
) -> Result<Vec<Value>> {
    let all_main: Vec<PaperSummary> = db
        .list_papers()?
        .into_iter()
        .filter(|p| !p.is_supplement)
        .collect();
    let mut by_doi: HashMap<String, PaperSummary> = HashMap::new();
    let mut by_title: HashMap<String, PaperSummary> = HashMap::new();
    for p in all_main {
        if let Some(ref d) = p.doi {
            let dl = d.trim().to_ascii_lowercase();
            if !dl.is_empty() {
                by_doi.insert(dl, p.clone());
            }
        }
        if !p.title.is_empty() {
            by_title.insert(norm_match_title(&p.title), p);
        }
    }

    let mut results = Vec::with_capacity(items.len());

    for raw in items {
        let doi_raw = raw
            .get("DOI")
            .or_else(|| raw.get("doi"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let doi = clean_doi(doi_raw).map(|d| d.to_ascii_lowercase());
        let title = raw
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();

        let year: Option<i32> = raw
            .get("issued")
            .and_then(|iss| iss.get("date-parts"))
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(|v| {
                v.as_i64()
                    .or_else(|| v.as_str().and_then(|s| s.parse::<i64>().ok()))
            })
            .map(|y| y as i32)
            .or_else(|| {
                raw.get("year").and_then(|v| {
                    v.as_i64()
                        .or_else(|| v.as_str().and_then(|s| s.parse::<i64>().ok()))
                        .map(|y| y as i32)
                })
            });

        let mut matched: Option<PaperSummary> = None;
        if let Some(ref d) = doi
            && let Some(p) = by_doi.get(d)
        {
            matched = Some(p.clone());
        } else if !title.is_empty() {
            let nt = norm_match_title(&title);
            if let Some(p) = by_title.get(&nt) {
                matched = Some(p.clone());
            } else if nt.len() >= 18 {
                for (k, p) in &by_title {
                    if k.contains(&nt) || nt.contains(k.as_str()) {
                        matched = Some(p.clone());
                        break;
                    }
                }
            }
        }

        let mut imported = false;
        if matched.is_none() && import_missing && (!title.is_empty() || doi.is_some()) {
            let mut auth_list = Vec::new();
            if let Some(arr) = raw.get("author").and_then(Value::as_array) {
                for a in arr {
                    if let Some(obj) = a.as_object() {
                        let given = obj.get("given").and_then(Value::as_str).unwrap_or("").trim();
                        let family = obj.get("family").and_then(Value::as_str).unwrap_or("").trim();
                        let nm = format!("{given} {family}").trim().to_string();
                        if !nm.is_empty() {
                            auth_list.push(nm);
                        }
                    } else if let Some(s) = a.as_str() {
                        let s = s.trim();
                        if !s.is_empty() {
                            auth_list.push(s.to_string());
                        }
                    }
                }
            }
            let authors_short = auth_list.iter().take(4).cloned().collect::<Vec<_>>().join(", ");
            let meta = MetadataUpdate {
                title: Some(if !title.is_empty() {
                    title.clone()
                } else {
                    doi.clone().unwrap_or_default()
                }),
                authors: (!authors_short.is_empty()).then_some(authors_short),
                authors_list: (!auth_list.is_empty()).then_some(auth_list),
                journal: raw
                    .get("container-title")
                    .or_else(|| raw.get("journal"))
                    .and_then(Value::as_str)
                    .map(String::from),
                year,
                volume: raw.get("volume").and_then(Value::as_str).map(String::from),
                issue: raw.get("issue").and_then(Value::as_str).map(String::from),
                pages: raw
                    .get("page")
                    .or_else(|| raw.get("pages"))
                    .and_then(Value::as_str)
                    .map(String::from),
                doi: doi.clone(),
                metadata_status: Some("extracted".to_string()),
                metadata_source: Some("mendeley_word".to_string()),
                ..Default::default()
            };
            let created = db.create_reference_record(&meta)?;
            if let Some(ref d) = created.doi {
                by_doi.insert(d.to_ascii_lowercase(), created.clone());
            }
            if !created.title.is_empty() {
                by_title.insert(norm_match_title(&created.title), created.clone());
            }
            matched = Some(created);
            imported = true;
        }

        results.push(json!({
            "source_id": raw.get("id").cloned().unwrap_or(Value::Null),
            "title": title,
            "doi": doi,
            "year": year,
            "matched_paper_id": matched.as_ref().map(|p| p.paper_id.clone()),
            "matched_title": matched.as_ref().map(|p| p.title.clone()),
            "imported": imported,
        }));
    }

    Ok(results)
}
