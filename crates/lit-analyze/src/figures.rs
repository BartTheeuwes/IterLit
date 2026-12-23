use crate::text_layout::{
    InputPage, TextBlock, floor_char_boundary, merge_line_rects, norm_rect,
    page_needs_normalization, round5,
};
use once_cell::sync::Lazy;
use regex::Regex;
use std::collections::{BTreeMap, HashMap, HashSet};

/// Callback that renders a normalized page crop `[x0, y0, x1, y1]` at `dpi`
/// into `(width, height, rgb_bytes)` where `rgb_bytes.len() == (width * height * 3) as usize`.
pub type RenderCropFn<'a> = &'a dyn Fn(usize, [f32; 4], f32) -> Option<(u32, u32, Vec<u8>)>;

#[derive(Debug, Clone)]
pub struct DetectedFigure {
    pub id: String,
    pub kind: String, // "main" | "extended" | "supplementary"
    pub number: String,
    pub label: String,
    pub page: usize,         // 1-indexed graphic page
    pub caption_page: usize, // 1-indexed caption page
    pub bbox: [f32; 4],
    pub caption_bbox: [f32; 4],
    pub title: String,
    pub caption: String,
    pub expected_panels: Vec<String>,
    pub subcaptions: BTreeMap<String, String>,
}

pub fn make_canonical_figure_id(kind: &str, number: &str) -> String {
    let clean_num = if kind == "supplementary" {
        number.to_ascii_uppercase().trim_start_matches('S').to_string()
    } else {
        number.to_string()
    };
    match kind {
        "extended" => format!("ext_fig_{clean_num}"),
        "supplementary" => format!("supp_fig_{clean_num}"),
        _ => format!("fig_{clean_num}"),
    }
}

pub fn make_display_label(kind: &str, number: &str) -> String {
    let clean_num = if kind == "supplementary" {
        number.to_ascii_uppercase().trim_start_matches('S').to_string()
    } else {
        number.to_string()
    };
    match kind {
        "extended" => format!("Extended Data Fig. {clean_num}"),
        "supplementary" => format!("Supplementary Fig. {clean_num}"),
        _ => format!("Fig. {clean_num}"),
    }
}

static CAPTION_START_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)^(?P<prefix>Extended\s+Data\s+|Supplementary\s+|Supplemental\s+)?(?P<figword>Fig\.?|Figure)\s*(?P<s_prefix>S)?(?P<num>\d+)(?:\s*[\u{2014}\u{2013}\-]\s*figure\s+supplement\s+(?P<elife_supp>\d+))?(?P<delim>\s*[\|\.\:\u{2014}\u{2013}]|\s+|$)",
    )
    .unwrap()
});

static CONTINUED_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)^\(?\s*(?:(?:Extended\s+Data\s+|Supplementary\s+|Supplemental\s+)?(?:Fig\.?|Figure)\s*S?\d+\s*(?:legend\s*)?(?:\(\s*continued\s*\)|continued)|(?:figure\s+)?legend\s+continued(?:\s+from\s+previous\s+page)?)\s*\)?\.?$",
    )
    .unwrap()
});

static LEGEND_CONTINUED_CUE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)^\(?\s*(?:(?:figure\s*S?\d+\s*)?(?:legend|caption)\s+)?continued\s+on\s+(?:the\s+)?(?:next|following)\s+page\s*\)?\.?$",
    )
    .unwrap()
});

static INLINE_MENTION_TAIL_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"^(?:[a-zA-Z]\b|[a-zA-Z][\u{2013}\u{2014}\-,;)]|\)|,)").unwrap()
});

static CAP_TITLE_START_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^[A-Z][A-Za-z0-9\-]{2,}").unwrap());

static CAP_PROSE_VERB_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)^(?:shows?|illustrates?|demonstrates?|summarizes?|depicts?|presents?|compares?|uses?|contains?|provides?|reports?|displays?|depicting|and|or|in|of|to|with|for|was|were|is|are)\b",
    )
    .unwrap()
});

static START_PANEL_PAR_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"^\(\s*(?P<p>[A-Za-z])\b[\u{2019}\u{2032}']*(?:\s*(?:[-\u{2013}\u{2014},]|and)\s*[A-Za-z]\b[\u{2019}\u{2032}']*)?\s*\)",
    )
    .unwrap()
});
static START_PANEL_CP_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"^(?P<p>[A-Za-z])\b[\u{2019}\u{2032}']*(?:\s*(?:[-\u{2013}\u{2014},]|and)\s*[A-Za-z]\b[\u{2019}\u{2032}']*)?\)",
    )
    .unwrap()
});
static START_PANEL_PUNCT_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"^(?P<p>[A-Za-z])\b[\u{2019}\u{2032}']*(?:\s*[-\u{2013}\u{2014},]\s*[A-Za-z]\b[\u{2019}\u{2032}']*)?[,.:]",
    )
    .unwrap()
});
static START_PANEL_AFTER_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^\s+[A-Za-z0-9\(]").unwrap());
static START_PANEL_BARE_AFTER_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^\s+(?:[A-Z][a-z]|[A-Z]{2,}|\()").unwrap());

static PANEL_ROW_SHORT_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^[A-Za-z](?:\s+[A-Za-z]){0,4}$").unwrap());
static PANEL_ROW_WIDE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^[A-Za-z](?:\s+[A-Za-z]){0,8}$").unwrap());
static BIO_STOP_SECTION_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)^(?:Introduction|Results|Discussion|Methods|References|Supplementary\s+movies?)\b")
        .unwrap()
});
static WS_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\s+").unwrap());

fn is_true_caption_block(
    block: &TextBlock,
    median_body_size: f32,
    is_supplement_doc: bool,
) -> Option<(String, String, bool)> {
    let txt = block.text.trim();
    if txt.is_empty() || matches!(block.role.as_str(), "header_footer" | "reference") {
        return None;
    }
    if CONTINUED_RE.is_match(txt) {
        return None;
    }
    let caps = CAPTION_START_RE.captures(txt)?;
    let m0 = caps.get(0)?;
    let rest = txt[m0.end()..].trim_start();
    let delim = caps.name("delim").map(|m| m.as_str().trim()).unwrap_or("");

    let after_num_idx = caps
        .name("elife_supp")
        .map(|m| m.end())
        .unwrap_or_else(|| caps.name("num").unwrap().end());
    let tail_raw = &txt[after_num_idx..];
    if INLINE_MENTION_TAIL_RE.is_match(tail_raw) {
        return None;
    }

    if let Some(pl) = leading_panel_letter(rest) {
        if !matches!(pl, 'a' | 'A') {
            return None;
        }
    }

    let has_strong_delim = matches!(delim, "|" | "." | ":" | "\u{2014}" | "\u{2013}");
    let is_smaller_font = block.font_size <= median_body_size - 0.45;
    let is_standalone_header = rest.is_empty()
        && (block.first_span_bold
            || block.font_size >= median_body_size * 1.15
            || has_strong_delim);
    let starts_with_cap_title = CAP_TITLE_START_RE.is_match(rest) && txt.chars().count() >= 35;

    if !(block.first_span_bold
        || has_strong_delim
        || is_smaller_font
        || starts_with_cap_title
        || is_standalone_header)
    {
        return None;
    }

    if !is_standalone_header && (!has_strong_delim || (!block.first_span_bold && delim == ".")) {
        if !block.first_span_bold && rest.chars().next().is_some_and(|c| c.is_lowercase()) {
            return None;
        }
        if CAP_PROSE_VERB_RE.is_match(rest) {
            return None;
        }
    }

    let prefix = caps
        .name("prefix")
        .map(|m| m.as_str().to_ascii_lowercase())
        .unwrap_or_default();
    let s_prefix = caps.name("s_prefix").is_some();
    let mut num = caps.name("num").unwrap().as_str().to_string();
    let elife_supp = caps.name("elife_supp").map(|m| m.as_str());

    let kind = if prefix.contains("extended") {
        "extended".to_string()
    } else if prefix.contains("supp") || s_prefix || elife_supp.is_some() || is_supplement_doc {
        if let Some(es) = elife_supp {
            num = format!("{num}-S{es}");
        }
        "supplementary".to_string()
    } else {
        "main".to_string()
    };

    Some((kind, num, is_standalone_header))
}

fn leading_panel_letter(text: &str) -> Option<char> {
    let s = text.trim_start();
    for re in [&*START_PANEL_PAR_RE, &*START_PANEL_CP_RE, &*START_PANEL_PUNCT_RE] {
        if let Some(caps) = re.captures(s) {
            let m0 = caps.get(0).unwrap();
            let after = &s[m0.end()..];
            if after.is_empty() || START_PANEL_AFTER_RE.is_match(after) {
                return caps.name("p").and_then(|m| m.as_str().chars().next());
            }
        }
    }
    let mut chars = s.chars();
    if let Some(first) = chars.next() {
        if first.is_ascii_alphabetic() {
            let after = &s[first.len_utf8()..];
            if START_PANEL_BARE_AFTER_RE.is_match(after) {
                return Some(first);
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Caption panel parsing (`parse_caption_panels`)
// ---------------------------------------------------------------------------

static CAP_STRIP_PREFIX_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)^(?:Extended\s+Data\s+|Supplementary\s+|Supplemental\s+)?(?:Fig\.?|Figure)\s*S?\d+(?:\s*[\u{2014}\u{2013}\-]\s*figure\s+supplement\s+\d+)?\s*[\|\.\:\u{2014}\u{2013}]?\s*",
    )
    .unwrap()
});

static PAREN_PANEL_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"\(\s*(?P<p1>[A-Za-z])\b[\u{2018}\u{2019}\u{2032}\u{2033}']*(?P<rest>(?:\s*(?:[-\u{2013}\u{2014},]|and|&|to|through)\s*[A-Za-z]\b[\u{2018}\u{2019}\u{2032}\u{2033}']*)+)?\s*\)",
    )
    .unwrap()
});

static CLOSE_PAREN_ANCHORED_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"^(?P<p1>[A-Za-z])\b[\u{2018}\u{2019}\u{2032}\u{2033}']*(?P<rest>(?:\s*(?:[-\u{2013}\u{2014},]|and|&|to|through)\s*[A-Za-z]\b[\u{2018}\u{2019}\u{2032}\u{2033}']*)+)?\)",
    )
    .unwrap()
});

static BARE_HEAD_ANCHORED_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"^(?P<lparen>\()?(?P<p1>[A-Za-z])\b[\u{2018}\u{2019}\u{2032}\u{2033}']*").unwrap()
});

static REST_PAIR_ANCHORED_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"^\s*(?P<sep>[-\u{2013}\u{2014},]|and|&|to|through)\s*(?P<let>[A-Za-z])\b[\u{2018}\u{2019}\u{2032}\u{2033}']*",
    )
    .unwrap()
});

static REST_PAIR_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"\s*(?P<sep>[-\u{2013}\u{2014},]|and|&|to|through)\s*(?P<let>[A-Za-z])\b[\u{2018}\u{2019}\u{2032}\u{2033}']*",
    )
    .unwrap()
});

static CLOSE_PAREN_AFTER_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^\s+[A-Z0-9\(]").unwrap());
static BARE_BEFORE_PUNCT_WS_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"[.;!?):]\s+$").unwrap());
static BARE_BEFORE_LOWER_DOT_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"[a-z]\.$").unwrap());
static BARE_BEFORE_AND_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"and\s$").unwrap());
static BARE_BEFORE_COMMA_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r",\s$").unwrap());
static BARE_AFTER_OK_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^(?:\s+[A-Za-z0-9\(]|[.,;:!?](?:\s|$)|$)").unwrap());
static BARE_NONPAREN_BEFORE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"[.;!?):]\s*$").unwrap());
static SEMI_BEFORE_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r";\s*$").unwrap());
static GLOSSARY_AFTER_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^[a-z]+[;.]").unwrap());
static FIRST_SENT_SPLIT_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\.\s+").unwrap());

#[derive(Clone)]
struct PanelMatch {
    start: usize,
    end: usize,
    raw: String,
    p1: char,
    rest: Option<String>,
    has_lparen_field: bool,
    lparen: bool,
    rparen: bool,
    punct: String,
}

fn expand_panel_tokens(p1: char, rest: Option<&str>, allow_word_range: bool) -> Vec<String> {
    let mut out = vec![p1.to_string()];
    let Some(rest_s) = rest else {
        return out;
    };
    let mut cur = p1;
    for caps in REST_PAIR_RE.captures_iter(rest_s) {
        let sep = caps.name("sep").unwrap().as_str().trim().to_ascii_lowercase();
        let nxt = caps.name("let").unwrap().as_str().chars().next().unwrap();
        if cur.is_lowercase() != nxt.is_lowercase() {
            break;
        }
        let o1 = cur.to_ascii_lowercase() as u8;
        let o2 = nxt.to_ascii_lowercase() as u8;
        if o2 <= o1 {
            break;
        }
        if matches!(sep.as_str(), "-" | "\u{2013}" | "\u{2014}" | "to" | "through") {
            if matches!(sep.as_str(), "to" | "through") && !allow_word_range {
                break;
            }
            if (o2 - o1) <= 18 {
                let base = if cur.is_lowercase() { b'a' } else { b'A' };
                for k in (o1 - b'a' + 1)..=(o2 - b'a') {
                    out.push(((base + k) as char).to_string());
                }
                cur = nxt;
            } else {
                break;
            }
        } else if (o2 - o1) <= 10 {
            out.push(nxt.to_string());
            cur = nxt;
        } else {
            break;
        }
    }
    out
}

/// Extract `(title, expected_panels, subcaptions)` from a figure caption.
pub fn parse_caption_panels(caption: &str) -> (String, Vec<String>, BTreeMap<String, String>) {
    let body = CAP_STRIP_PREFIX_RE.replace(caption, "").trim().to_string();

    // Collect paren matches
    let mut paren_matches: Vec<PanelMatch> = Vec::new();
    for caps in PAREN_PANEL_RE.captures_iter(&body) {
        let m0 = caps.get(0).unwrap();
        let before_ok = m0.start() == 0
            || body[..m0.start()]
                .chars()
                .next_back()
                .is_some_and(|c| matches!(c, '.' | ';' | ':' | '!' | '?') || c.is_whitespace());
        let after_ok = m0.end() == body.len()
            || body[m0.end()..]
                .chars()
                .next()
                .is_some_and(|c| c.is_whitespace() || matches!(c, '.' | ',' | ';' | ':' | '!' | '?'));
        if before_ok && after_ok {
            paren_matches.push(PanelMatch {
                start: m0.start(),
                end: m0.end(),
                raw: m0.as_str().to_string(),
                p1: caps.name("p1").unwrap().as_str().chars().next().unwrap(),
                rest: caps.name("rest").map(|m| m.as_str().to_string()),
                has_lparen_field: false,
                lparen: true,
                rparen: true,
                punct: String::new(),
            });
        }
    }

    // Collect close-paren matches via anchored scan at valid `before_ok` positions
    let mut close_paren_matches: Vec<PanelMatch> = Vec::new();
    let mut pos = 0usize;
    while pos < body.len() {
        let rest_slice = &body[pos..];
        let first_ch = rest_slice.chars().next().unwrap();
        let before_ok = pos == 0
            || body[..pos]
                .chars()
                .next_back()
                .is_some_and(|c| matches!(c, '.' | ';' | ':' | '!' | '?') || c.is_whitespace());
        if before_ok && first_ch.is_ascii_alphabetic() {
            if let Some(caps) = CLOSE_PAREN_ANCHORED_RE.captures(rest_slice) {
                let m0 = caps.get(0).unwrap();
                let end_pos = pos + m0.end();
                if CLOSE_PAREN_AFTER_RE.is_match(&body[end_pos..]) {
                    close_paren_matches.push(PanelMatch {
                        start: pos,
                        end: end_pos,
                        raw: m0.as_str().to_string(),
                        p1: caps.name("p1").unwrap().as_str().chars().next().unwrap(),
                        rest: caps.name("rest").map(|m| m.as_str().to_string()),
                        has_lparen_field: false,
                        lparen: true,
                        rparen: true,
                        punct: String::new(),
                    });
                    pos = end_pos;
                    continue;
                }
            }
        }
        pos += first_ch.len_utf8();
    }

    // Collect unified bare/paren matches via anchored backtracking scan at valid `before_ok` positions
    let mut bare_matches: Vec<PanelMatch> = Vec::new();
    let mut pos = 0usize;
    while pos < body.len() {
        let rest_slice = &body[pos..];
        let first_ch = rest_slice.chars().next().unwrap();
        if first_ch == '(' || first_ch.is_ascii_alphabetic() {
            let before = &body[..pos];
            let before_ok = pos == 0
                || BARE_BEFORE_PUNCT_WS_RE.is_match(before)
                || BARE_BEFORE_LOWER_DOT_RE.is_match(before)
                || before.ends_with(").")
                || BARE_BEFORE_AND_RE.is_match(before)
                || BARE_BEFORE_COMMA_RE.is_match(before);
            if before_ok {
                if let Some(head_caps) = BARE_HEAD_ANCHORED_RE.captures(rest_slice) {
                    let head_m = head_caps.get(0).unwrap();
                    let lparen = head_caps.name("lparen").is_some();
                    let p1 = head_caps.name("p1").unwrap().as_str().chars().next().unwrap();
                    let head_end = pos + head_m.end();

                    let mut endpoints: Vec<usize> = vec![head_end];
                    let mut cur = head_end;
                    while cur < body.len() {
                        if let Some(rm) = REST_PAIR_ANCHORED_RE.find(&body[cur..]) {
                            cur += rm.end();
                            endpoints.push(cur);
                        } else {
                            break;
                        }
                    }

                    let mut accepted: Option<PanelMatch> = None;
                    'bt: for &ep in endpoints.iter().rev() {
                        let has_rp = body[ep..].starts_with(')');
                        let rp_opts: &[bool] = if has_rp { &[true, false] } else { &[false] };
                        for &rp in rp_opts {
                            let after_rp = ep + usize::from(rp);
                            let next_punct = body[after_rp..]
                                .chars()
                                .next()
                                .filter(|&c| matches!(c, ',' | '.' | ':'));
                            let punct_opts: [Option<char>; 2] = match next_punct {
                                Some(p) => [Some(p), None],
                                None => [None, None],
                            };
                            let n_punct = if next_punct.is_some() { 2 } else { 1 };
                            for &p_opt in &punct_opts[..n_punct] {
                                let end_pos = after_rp + p_opt.map_or(0, char::len_utf8);
                                if BARE_AFTER_OK_RE.is_match(&body[end_pos..]) {
                                    let rest_str = if ep > head_end {
                                        Some(body[head_end..ep].to_string())
                                    } else {
                                        None
                                    };
                                    accepted = Some(PanelMatch {
                                        start: pos,
                                        end: end_pos,
                                        raw: body[pos..end_pos].to_string(),
                                        p1,
                                        rest: rest_str,
                                        has_lparen_field: true,
                                        lparen,
                                        rparen: rp,
                                        punct: p_opt.map(|c| c.to_string()).unwrap_or_default(),
                                    });
                                    break 'bt;
                                }
                            }
                        }
                    }

                    if let Some(pm) = accepted {
                        let next_pos = pm.end.max(pos + first_ch.len_utf8());
                        bare_matches.push(pm);
                        pos = next_pos;
                        continue;
                    }
                }
            }
        }
        pos += first_ch.len_utf8();
    }

    let extract_sequence = |matches: &[PanelMatch],
                            require_case: Option<bool>,
                            is_close_paren: bool,
                            require_start_a: bool|
     -> Vec<(usize, usize, Vec<String>)> {
        let mut chosen: Vec<(usize, usize, Vec<String>)> = Vec::new();
        let mut expected_ord: u8 = b'a';
        let mut case_is_lower: Option<bool> = require_case;
        let mut paren_count = 0usize;

        for m in matches {
            let p1 = m.p1;
            if is_close_paren {
                let c_start = floor_char_boundary(&body, m.start.saturating_sub(40));
                let ctx_prev = &body[c_start..m.start];
                let last_open = ctx_prev.rfind('(');
                let last_close = ctx_prev.rfind(')');
                if let Some(lo) = last_open {
                    if last_close.is_none_or(|lc| lo > lc) {
                        continue;
                    }
                }
            }

            let lp: bool;
            let mut punct = "";
            if m.has_lparen_field {
                if m.lparen != m.rparen {
                    continue;
                }
                lp = m.lparen;
                punct = m.punct.as_str();
                let after_txt = body[m.end..].trim_start();
                let next_ch = after_txt.chars().next();
                if !lp {
                    let b3 = floor_char_boundary(&body, m.start.saturating_sub(3));
                    let ctx_before = body[b3..m.start].to_ascii_lowercase();
                    let a_start = floor_char_boundary(&body, m.start.saturating_sub(2));
                    let a_end = floor_char_boundary(&body, (m.end + 3).min(body.len()));
                    let ctx_around = body[a_start..a_end].to_ascii_lowercase();
                    if ctx_before.ends_with("i.") && p1.eq_ignore_ascii_case(&'e') {
                        continue;
                    }
                    if ctx_around.starts_with("e.g.") || ctx_around.starts_with("i.e.") {
                        continue;
                    }
                    let b4 = floor_char_boundary(&body, m.start.saturating_sub(4));
                    if m.start > 0 && !BARE_NONPAREN_BEFORE_RE.is_match(&body[b4..m.start]) {
                        continue;
                    }
                    if !body[m.end..]
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_whitespace())
                    {
                        continue;
                    }
                    if punct.is_empty() && next_ch.is_some_and(|c| c.is_lowercase()) {
                        continue;
                    }
                    if SEMI_BEFORE_RE.is_match(&body[b4..m.start])
                        && (paren_count >= 2
                            || (punct == "," && GLOSSARY_AFTER_RE.is_match(after_txt)))
                    {
                        continue;
                    }
                }
            } else {
                lp = true;
            }

            if p1.eq_ignore_ascii_case(&'p')
                && (m.raw.trim().starts_with("p ") || m.raw.trim().starts_with("P "))
                && chosen.is_empty()
            {
                continue;
            }
            let p1_ord = p1.to_ascii_lowercase() as u8;

            if chosen.is_empty() {
                if require_start_a {
                    if p1_ord != b'a' {
                        continue;
                    }
                } else if !(b'a'..=b'g').contains(&p1_ord) {
                    continue;
                }
                if let Some(req) = case_is_lower {
                    if p1.is_lowercase() != req {
                        continue;
                    }
                }
                case_is_lower = Some(p1.is_lowercase());
            } else {
                if Some(p1.is_lowercase()) != case_is_lower {
                    continue;
                }
                let max_jump: u8 = if paren_count >= 2 && !lp { 0 } else { 2 };
                if p1_ord < expected_ord || p1_ord > expected_ord.saturating_add(max_jump) {
                    continue;
                }
            }

            let allow_word_range = lp || !punct.is_empty();
            let labels = expand_panel_tokens(p1, m.rest.as_deref(), allow_word_range);
            let last_ord = labels
                .last()
                .and_then(|s| s.chars().next())
                .map(|c| c.to_ascii_lowercase() as u8)
                .unwrap_or(p1_ord);
            chosen.push((m.start, m.end, labels));
            if lp {
                paren_count += 1;
            }
            expected_ord = last_ord.saturating_add(1);
        }

        chosen
    };

    let cand_paren = extract_sequence(&paren_matches, None, false, true);
    let cand_close_paren = extract_sequence(&close_paren_matches, None, true, true);
    let cand_bare_lower = extract_sequence(&bare_matches, Some(true), false, true);
    let cand_bare_upper = extract_sequence(&bare_matches, Some(false), false, true);

    // Build scored candidates: (seq, pref_weight, is_explicit_paren)
    let mut candidates: Vec<(Vec<(usize, usize, Vec<String>)>, i32, bool)> = vec![
        (cand_paren, 2, true),
        (cand_close_paren, 1, true),
        (cand_bare_lower, 0, false),
        (cand_bare_upper, 0, false),
    ];

    if candidates.iter().all(|c| c.0.is_empty()) {
        let fb1 = extract_sequence(&paren_matches, None, false, false);
        if fb1.iter().map(|x| x.2.len()).sum::<usize>() >= 2 {
            candidates.push((fb1, 0, false));
        }
        let fb2 = extract_sequence(&close_paren_matches, None, true, false);
        if fb2.iter().map(|x| x.2.len()).sum::<usize>() >= 2 {
            candidates.push((fb2, 0, false));
        }
    }

    let seq_score = |seq: &[(usize, usize, Vec<String>)], pref: i32| -> (i32, i32, i32) {
        if seq.is_empty() {
            return (0, 0, 0);
        }
        let lbls: Vec<u8> = seq
            .iter()
            .flat_map(|x| x.2.iter())
            .filter_map(|l| l.chars().next().map(|c| c.to_ascii_lowercase() as u8))
            .collect();
        if lbls.is_empty() {
            return (0, 0, 0);
        }
        let n = lbls.len() as i32;
        let uniq: HashSet<u8> = lbls.iter().copied().collect();
        let span = (*lbls.last().unwrap() as i32) - (lbls[0] as i32) + 1;
        let gaps = (span - uniq.len() as i32).max(0);
        (n - gaps, n, pref)
    };

    let mut best_iter = candidates.into_iter();
    let (mut best_seq, mut best_score, mut best_is_paren) = match best_iter.next() {
        Some((seq, pref, is_paren)) => {
            let sc = seq_score(&seq, pref);
            (seq, sc, is_paren)
        }
        None => (Vec::new(), (0, 0, 0), false),
    };
    for (seq, pref, is_paren) in best_iter {
        let sc = seq_score(&seq, pref);
        if sc > best_score {
            best_seq = seq;
            best_score = sc;
            best_is_paren = is_paren;
        }
    }

    let total_panels: usize = best_seq.iter().map(|x| x.2.len()).sum();
    if total_panels < 2 && !best_is_paren {
        best_seq.clear();
    }

    let mut title = if let Some(first) = best_seq.first() {
        body[..first.0]
            .trim_matches(|c: char| matches!(c, ' ' | '.' | '|' | ':' | '-'))
            .to_string()
    } else {
        FIRST_SENT_SPLIT_RE
            .splitn(&body, 2)
            .next()
            .unwrap_or("")
            .trim_matches(|c: char| matches!(c, ' ' | '.' | '|' | ':' | '-'))
            .to_string()
    };
    if title.chars().count() > 220 {
        let mut t: String = title.chars().take(217).collect();
        t.push_str("...");
        title = t;
    }

    let mut ordered_labels: Vec<String> = Vec::new();
    let mut subcaptions: BTreeMap<String, String> = BTreeMap::new();

    for (idx, (s_pos, e_pos, labels)) in best_seq.iter().enumerate() {
        let next_pos = if idx + 1 < best_seq.len() {
            best_seq[idx + 1].0
        } else {
            body.len()
        };
        let mut desc = body[*s_pos..next_pos].trim().to_string();
        if desc.chars().count() < 15 && idx > 0 {
            let prev_s = best_seq[idx - 1].0;
            let lead_end = floor_char_boundary(&body, (*e_pos + 1).min(body.len()));
            let lead = body[prev_s..lead_end].trim();
            // Split sentences after `. `
            let last_sent = lead
                .rsplit(". ")
                .next()
                .unwrap_or(lead)
                .trim();
            desc = last_sent.to_string();
        }
        for lbl in labels {
            let nl = lbl.to_ascii_lowercase();
            if !subcaptions.contains_key(&nl) {
                ordered_labels.push(lbl.clone());
                subcaptions.insert(nl, desc.clone());
            }
        }
    }

    (title, ordered_labels, subcaptions)
}

// ---------------------------------------------------------------------------
// Caption block gathering (same-column, 2-column, multi-page up to 3 pages)
// ---------------------------------------------------------------------------

fn check_continued_cue_on_page(page_blocks: &[TextBlock], after_y: f32) -> Option<usize> {
    for (idx, b) in page_blocks.iter().enumerate() {
        if b.bbox[1] >= after_y - 0.015
            && b.bbox[1] <= after_y + 0.065
            && LEGEND_CONTINUED_CUE_RE.is_match(b.text.trim())
        {
            return Some(idx);
        }
    }
    None
}

fn collect_full_caption(
    start_page: usize,
    start_idx: usize,
    blocks_by_page: &mut BTreeMap<usize, Vec<TextBlock>>,
    median_body_size: f32,
    is_supplement_doc: bool,
) -> (String, [f32; 4]) {
    let mut used: Vec<(usize, usize)> = vec![(start_page, start_idx)];
    let mut cues: Vec<(usize, usize)> = Vec::new();
    let mut used_set: HashSet<(usize, usize)> = HashSet::from([(start_page, start_idx)]);
    let mut cue_set: HashSet<(usize, usize)> = HashSet::new();

    let start_blk = blocks_by_page[&start_page][start_idx].clone();
    let cap_font = start_blk.font_size;
    let [start_x0, start_y0, start_x1, start_y1] = start_blk.bbox;
    let mut start_width = start_x1 - start_x0;

    let collect_same_col_below = |pnum: usize,
                                  from_idx: usize,
                                  anchor_x0: f32,
                                  mut anchor_width: f32,
                                  mut cur_bot: f32,
                                  base_font: f32,
                                  blocks_map: &BTreeMap<usize, Vec<TextBlock>>,
                                  used_vec: &mut Vec<(usize, usize)>,
                                  used_s: &mut HashSet<(usize, usize)>,
                                  cue_vec: &mut Vec<(usize, usize)>,
                                  cue_s: &mut HashSet<(usize, usize)>|
     -> f32 {
        let Some(pblocks) = blocks_map.get(&pnum) else {
            return cur_bot;
        };
        for j in (from_idx + 1)..pblocks.len() {
            if used_s.contains(&(pnum, j)) || cue_s.contains(&(pnum, j)) {
                continue;
            }
            let b = &pblocks[j];
            let b_stripped = b.text.trim();
            if LEGEND_CONTINUED_CUE_RE.is_match(b_stripped) {
                let d = b.bbox[1] - cur_bot;
                if (-0.015..=0.065).contains(&d) {
                    cue_vec.push((pnum, j));
                    cue_s.insert((pnum, j));
                }
                continue;
            }
            if matches!(b.role.as_str(), "header_footer" | "heading" | "reference") {
                continue;
            }
            if b_stripped.len() <= 4
                && b_stripped.chars().all(|c| c.is_ascii_digit())
                && (b.bbox[2] - b.bbox[0]) < 0.08
            {
                continue;
            }
            let v_gap = b.bbox[1] - cur_bot;
            let same_x_col = (b.bbox[0] - anchor_x0).abs() < 0.06;

            if PANEL_ROW_SHORT_RE.is_match(b_stripped) && b_stripped.chars().count() <= 9 {
                let h_overlap = b.bbox[2] >= anchor_x0 - 0.01
                    && b.bbox[0] <= anchor_x0 + anchor_width + 0.02;
                if v_gap >= -0.01 && h_overlap {
                    break;
                }
                continue;
            }
            if CONTINUED_RE.is_match(b_stripped) {
                cue_vec.push((pnum, j));
                cue_s.insert((pnum, j));
                continue;
            }

            if is_true_caption_block(b, median_body_size, is_supplement_doc).is_some() {
                let acc_len: usize = used_vec
                    .iter()
                    .map(|&(pp, bi)| blocks_map[&pp][bi].text.chars().count())
                    .sum();
                let prev_ends_mid = used_vec.last().is_some_and(|&(pp, bi)| {
                    let t = blocks_map[&pp][bi].text.trim();
                    !t.is_empty()
                        && !matches!(
                            t.chars().next_back(),
                            Some('.' | '!' | '?' | ':' | ')' | ']' | '"' | '\u{201d}')
                        )
                });
                let is_wrapped_mention = acc_len >= 35
                    && prev_ends_mid
                    && same_x_col
                    && (-0.01..=0.018).contains(&v_gap)
                    && (b.font_size - base_font).abs() <= 0.8;
                if !is_wrapped_mention {
                    break;
                }
            }
            let same_cap_font = (b.font_size - base_font).abs() <= 1.25;
            let starts_panel = leading_panel_letter(&b.text).is_some();
            let b_width = b.bbox[2] - b.bbox[0];
            let eff_anchor_width = if anchor_width < 0.25 {
                anchor_width.max(b_width)
            } else {
                anchor_width
            };

            let is_bio_caption_body = eff_anchor_width > 0.55
                && v_gap < 0.038
                && same_x_col
                && ((b.font_size - base_font).abs() <= 1.5 || starts_panel)
                && !BIO_STOP_SECTION_RE.is_match(b_stripped);

            let acc_cap_len: usize = used_vec
                .iter()
                .map(|&(pp, bi)| blocks_map[&pp][bi].text.chars().count())
                .sum();
            let font_jumped_to_body = !starts_panel
                && ((base_font <= median_body_size - 0.35
                    && b.font_size >= base_font + 0.65
                    && b.font_size >= median_body_size - 0.3)
                    || (acc_cap_len >= 80
                        && b.font_size >= base_font + 0.75
                        && b_stripped.chars().count() >= 40));

            if !font_jumped_to_body
                && same_x_col
                && (-0.01..=0.032).contains(&v_gap)
                && (same_cap_font || is_bio_caption_body)
            {
                if acc_cap_len > 5200 {
                    break;
                }
                used_vec.push((pnum, j));
                used_s.insert((pnum, j));
                if anchor_width < 0.25 && b_width > 0.35 {
                    anchor_width = b_width;
                }
                cur_bot = cur_bot.max(b.bbox[3]);
            } else if same_x_col && v_gap > 0.032 {
                break;
            }
        }
        cur_bot
    };

    // 1. Same-column continuation below start_block
    let mut cur_bottom = collect_same_col_below(
        start_page,
        start_idx,
        start_x0,
        start_width,
        start_y1,
        cap_font,
        blocks_by_page,
        &mut used,
        &mut used_set,
        &mut cues,
        &mut cue_set,
    );

    let same_page_x0 = used
        .iter()
        .filter(|&&(pp, _)| pp == start_page)
        .map(|&(pp, bi)| blocks_by_page[&pp][bi].bbox[0])
        .fold(f32::INFINITY, f32::min);
    let same_page_x1 = used
        .iter()
        .filter(|&&(pp, _)| pp == start_page)
        .map(|&(pp, bi)| blocks_by_page[&pp][bi].bbox[2])
        .fold(f32::NEG_INFINITY, f32::max);
    start_width = start_width.max(same_page_x1 - same_page_x0);
    let is_left_col = same_page_x1 <= 0.54 && start_width < 0.48;

    // 2. Two-column caption continuation on same page
    if is_left_col {
        let (last_p, last_i) = *used.last().unwrap();
        let last_left_txt = blocks_by_page[&last_p][last_i].text.trim();
        let left_ends_mid = !last_left_txt.is_empty()
            && !matches!(last_left_txt.chars().next_back(), Some('.' | '!' | '?'));
        let pblocks = &blocks_by_page[&start_page];
        let mut right_cands: Vec<(usize, f32)> = pblocks
            .iter()
            .enumerate()
            .filter(|&(j, b)| {
                !used_set.contains(&(start_page, j))
                    && !matches!(
                        b.role.as_str(),
                        "header_footer" | "heading" | "reference" | "caption"
                    )
                    && b.bbox[0] >= 0.48
                    && (b.bbox[1] - start_y0).abs() <= 0.035
                    && ((b.font_size - cap_font).abs() <= 0.6
                        || b.words
                            .iter()
                            .any(|w| (w.font_size - cap_font).abs() <= 0.6))
                    && is_true_caption_block(b, median_body_size, is_supplement_doc).is_none()
                    && !pblocks.iter().enumerate().any(|(k, ob)| {
                        k != j
                            && !used_set.contains(&(start_page, k))
                            && ob.bbox[0] >= 0.48
                            && ob.bbox[1] < b.bbox[1] - 0.002
                            && (ob.role == "caption"
                                || is_true_caption_block(ob, median_body_size, is_supplement_doc)
                                    .is_some())
                            && !pblocks.iter().any(|mid| {
                                mid.bbox[0] >= 0.48
                                    && mid.bbox[1] >= ob.bbox[3] - 0.005
                                    && mid.bbox[3] <= b.bbox[1] + 0.005
                                    && mid.role == "body"
                                    && (mid.font_size - cap_font).abs() > 0.8
                                    && mid.text.trim().chars().count() >= 40
                            })
                    })
            })
            .map(|(j, b)| (j, b.bbox[1]))
            .collect();
        right_cands.sort_by(|a, b| a.1.total_cmp(&b.1));
        if let Some(&(rb_idx, _)) = right_cands.first() {
            let rb = &pblocks[rb_idx];
            let rb_txt = rb.text.trim();
            let rb_starts_cont = rb_txt.chars().next().is_some_and(|c| c.is_lowercase())
                || leading_panel_letter(rb_txt).is_some();
            if cap_font <= median_body_size - 0.35 || left_ends_mid || rb_starts_cont {
                used.push((start_page, rb_idx));
                used_set.insert((start_page, rb_idx));
                let mut r_bottom = rb.bbox[3];
                cur_bottom = cur_bottom.max(r_bottom);
                let mut right_below: Vec<(usize, f32)> = pblocks
                    .iter()
                    .enumerate()
                    .filter(|&(j, b)| {
                        !used_set.contains(&(start_page, j))
                            && !matches!(
                                b.role.as_str(),
                                "header_footer" | "heading" | "reference" | "caption"
                            )
                            && b.bbox[0] >= 0.48
                    })
                    .map(|(j, b)| (j, b.bbox[1]))
                    .collect();
                right_below.sort_by(|a, b| a.1.total_cmp(&b.1));
                for (j, _) in right_below {
                    let b = &pblocks[j];
                    if b.bbox[1] >= r_bottom - 0.005
                        && is_true_caption_block(b, median_body_size, is_supplement_doc).is_some()
                    {
                        break;
                    }
                    let d = b.bbox[1] - r_bottom;
                    let font_ok = (b.font_size - cap_font).abs() <= 0.6
                        || b.words
                            .iter()
                            .any(|w| (w.font_size - cap_font).abs() <= 0.6);
                    if (-0.005..=0.02).contains(&d)
                        && font_ok
                        && is_true_caption_block(b, median_body_size, is_supplement_doc).is_none()
                    {
                        used.push((start_page, j));
                        used_set.insert((start_page, j));
                        r_bottom = r_bottom.max(b.bbox[3]);
                        cur_bottom = cur_bottom.max(r_bottom);
                    }
                }
            }
        }
    }

    // 3. Multi-page split caption gathering up to 3 pages forward
    let mut cur_p = start_page;
    let max_page = blocks_by_page.keys().copied().max().unwrap_or(cur_p);

    for _ in 0..3 {
        let cue_opt = blocks_by_page
            .get(&cur_p)
            .and_then(|pb| check_continued_cue_on_page(pb, cur_bottom));
        if let Some(ci) = cue_opt {
            if cue_set.insert((cur_p, ci)) {
                cues.push((cur_p, ci));
            }
        }
        let has_continued_cue = cue_opt.is_some();

        let acc_raw: String = used
            .iter()
            .map(|&(pp, bi)| blocks_by_page[&pp][bi].text.trim())
            .collect::<Vec<_>>()
            .join(" ");
        let acc_text = WS_RE.replace_all(acc_raw.trim(), " ").into_owned();
        let (lp, li) = *used.last().unwrap();
        let last_txt = blocks_by_page[&lp][li].text.trim();
        let ends_mid_sentence = !last_txt.is_empty()
            && !matches!(last_txt.chars().next_back(), Some('.' | '!' | '?'));
        let (_, parsed_so_far, _) = parse_caption_panels(&acc_text);
        let last_panel_ord = parsed_so_far
            .last()
            .and_then(|s| s.chars().next())
            .map(|c| c.to_ascii_lowercase() as u8);
        let cap_is_upper: Option<bool> = if parsed_so_far.is_empty() {
            None
        } else {
            let up = parsed_so_far
                .iter()
                .filter(|p| p.chars().next().is_some_and(|c| c.is_uppercase()))
                .count();
            Some(up * 2 >= parsed_so_far.len())
        };

        let mut candidate_pages: Vec<usize> = Vec::new();
        if cur_p + 1 <= max_page {
            candidate_pages.push(cur_p + 1);
            if has_continued_cue || ends_mid_sentence {
                let next_prose_chars: usize = blocks_by_page
                    .get(&(cur_p + 1))
                    .map(|pb| {
                        pb.iter()
                            .filter(|b| b.role == "body" && b.text.trim().chars().count() > 90)
                            .map(|b| b.text.chars().count())
                            .sum()
                    })
                    .unwrap_or(0);
                if next_prose_chars < 150 && cur_p + 2 <= max_page {
                    candidate_pages.push(cur_p + 2);
                }
            }
        }
        if candidate_pages.is_empty() {
            break;
        }

        let mut found_next_page: Option<usize> = None;

        for scan_p in candidate_pages {
            let Some(scan_blocks) = blocks_by_page.get(&scan_p) else {
                continue;
            };
            if scan_blocks.is_empty() {
                continue;
            }
            let first_new_cap_y = scan_blocks
                .iter()
                .filter(|b| {
                    b.role != "caption"
                        && is_true_caption_block(b, median_body_size, is_supplement_doc).is_some()
                })
                .map(|b| b.bbox[1])
                .fold(2.0f32, f32::min);

            // 3a. Explicit continuation header
            let mut explicit_pick: Option<(usize, usize)> = None;
            for (idx_n, nb) in scan_blocks.iter().enumerate() {
                if used_set.contains(&(scan_p, idx_n))
                    || cue_set.contains(&(scan_p, idx_n))
                    || nb.role == "caption"
                {
                    continue;
                }
                if CONTINUED_RE.is_match(nb.text.trim()) {
                    let hdr_bot = nb.bbox[3];
                    for idx_c in (idx_n + 1)..scan_blocks.len() {
                        let nb2 = &scan_blocks[idx_c];
                        if matches!(
                            nb2.role.as_str(),
                            "header_footer" | "heading" | "reference" | "caption"
                        ) {
                            continue;
                        }
                        if is_true_caption_block(nb2, median_body_size, is_supplement_doc).is_some()
                        {
                            break;
                        }
                        if nb2.bbox[1] - hdr_bot <= 0.055 && (nb2.font_size - cap_font).abs() <= 1.4
                        {
                            explicit_pick = Some((idx_n, idx_c));
                            break;
                        }
                    }
                    if explicit_pick.is_some() {
                        break;
                    }
                }
            }
            if let Some((hdr_idx, body_idx)) = explicit_pick {
                if cue_set.insert((scan_p, hdr_idx)) {
                    cues.push((scan_p, hdr_idx));
                }
                used.push((scan_p, body_idx));
                used_set.insert((scan_p, body_idx));
                let nb2 = blocks_by_page[&scan_p][body_idx].clone();
                cur_bottom = collect_same_col_below(
                    scan_p,
                    body_idx,
                    nb2.bbox[0],
                    nb2.bbox[2] - nb2.bbox[0],
                    nb2.bbox[3],
                    cap_font,
                    blocks_by_page,
                    &mut used,
                    &mut used_set,
                    &mut cues,
                    &mut cue_set,
                );
                found_next_page = Some(scan_p);
                break;
            }

            // 3b. General split-caption search
            let should_search =
                has_continued_cue || cur_bottom > 0.72 || ends_mid_sentence || is_supplement_doc;
            if !should_search {
                continue;
            }

            let cap_smaller_than_body = cap_font < median_body_size - 0.5;
            let next_lbl_char = last_panel_ord
                .filter(|&o| o < b'z')
                .map(|o| (o + 1) as char);
            let mut best_cand: Option<(f32, usize)> = None;

            for (idx_n, nb) in scan_blocks.iter().enumerate() {
                if used_set.contains(&(scan_p, idx_n)) || cue_set.contains(&(scan_p, idx_n)) {
                    continue;
                }
                if matches!(
                    nb.role.as_str(),
                    "header_footer" | "heading" | "reference" | "caption"
                ) {
                    continue;
                }
                if nb.bbox[1] >= first_new_cap_y - 0.04 {
                    continue;
                }
                if is_true_caption_block(nb, median_body_size, is_supplement_doc).is_some() {
                    continue;
                }
                let nb_txt = nb.text.trim();
                if nb_txt.chars().count() < 25
                    || nb_txt.to_ascii_lowercase().starts_with("http://")
                    || nb_txt.to_ascii_lowercase().starts_with("https://")
                {
                    continue;
                }
                if (nb.font_size - cap_font).abs() > 1.3 {
                    continue;
                }
                if cap_smaller_than_body && nb.font_size >= median_body_size - 0.35 {
                    continue;
                }
                let lead_pl = leading_panel_letter(nb_txt);
                let starts_panel = lead_pl.is_some();
                if !starts_panel
                    && acc_text.chars().count() >= 80
                    && nb.font_size >= cap_font + 0.75
                    && nb_txt.chars().count() >= 40
                {
                    continue;
                }
                let nb_width = nb.bbox[2] - nb.bbox[0];
                if nb_width < 0.25 {
                    continue;
                }
                let is_next_seq_panel = lead_pl.is_some_and(|lch| {
                    let pl_ord = lch.to_ascii_lowercase() as u8;
                    let case_ok = cap_is_upper.is_none_or(|u| lch.is_uppercase() == u);
                    last_panel_ord
                        .is_some_and(|last_o| case_ok && pl_ord >= last_o + 1 && pl_ord <= last_o + 2)
                });
                let width_ok = if start_width >= 0.60 && nb_width < 0.50 {
                    is_next_seq_panel
                        || (nb.bbox[1] < 0.22 && (ends_mid_sentence || is_supplement_doc))
                } else {
                    true
                };
                if !width_ok {
                    continue;
                }

                let mut score = 0.0f32;
                if let Some(lch) = lead_pl {
                    let pl_ord = lch.to_ascii_lowercase() as u8;
                    let case_ok = cap_is_upper.is_none_or(|u| lch.is_uppercase() == u);
                    if let Some(last_o) = last_panel_ord {
                        if case_ok && pl_ord >= last_o + 1 && pl_ord <= last_o + 2 {
                            score = 10.0 - 0.5 * ((pl_ord - (last_o + 1)) as f32);
                        }
                    } else if has_continued_cue && pl_ord == b'a' {
                        score = 9.0;
                    }
                }
                if score == 0.0
                    && ends_mid_sentence
                    && nb.bbox[1] < 0.22
                    && (cap_smaller_than_body
                        || is_supplement_doc
                        || nb_txt.chars().next().is_some_and(|c| c.is_lowercase()))
                {
                    score = 8.5 - nb.bbox[1];
                }
                if score == 0.0
                    && has_continued_cue
                    && (cap_smaller_than_body || nb.bbox[1] > 0.62 || nb.bbox[1] < 0.22)
                {
                    score = 7.5 + if nb.bbox[1] > 0.60 { 0.5 } else { 0.0 };
                }
                if score == 0.0
                    && ends_mid_sentence
                    && nb_txt.chars().next().is_some_and(|c| c.is_lowercase())
                    && cap_smaller_than_body
                {
                    score = 6.5;
                }
                if score == 0.0
                    && cap_smaller_than_body
                    && (has_continued_cue || ends_mid_sentence)
                {
                    if let Some(nch) = next_lbl_char {
                        let target_ch = if cap_is_upper.unwrap_or(false) {
                            nch.to_ascii_uppercase()
                        } else {
                            nch
                        };
                        let pat = format!(
                            r"(?:^|[.\s])\(\s*{}(?:\s*[-\u{{2013}}\u{{2014}},]\s*[A-Za-z])?\s*\)",
                            regex::escape(&target_ch.to_string())
                        );
                        if let Ok(rx) = Regex::new(&pat) {
                            if rx.is_match(nb_txt) {
                                score = 8.0;
                            }
                        }
                    }
                }
                if score == 0.0 && is_supplement_doc && nb.bbox[1] < 0.22 && cur_bottom > 0.78 {
                    score = 5.0;
                }

                if score > 0.0 {
                    if start_width >= 0.60 && nb_width >= 0.60 {
                        score += 1.0;
                    }
                    if best_cand.is_none_or(|(bs, _)| score > bs) {
                        best_cand = Some((score, idx_n));
                    }
                }
            }

            if let Some((_, idx_n)) = best_cand {
                used.push((scan_p, idx_n));
                used_set.insert((scan_p, idx_n));
                let nb = blocks_by_page[&scan_p][idx_n].clone();
                cur_bottom = collect_same_col_below(
                    scan_p,
                    idx_n,
                    nb.bbox[0],
                    nb.bbox[2] - nb.bbox[0],
                    nb.bbox[3],
                    cap_font,
                    blocks_by_page,
                    &mut used,
                    &mut used_set,
                    &mut cues,
                    &mut cue_set,
                );
                let nb_is_left = nb.bbox[2] <= 0.54 && (nb.bbox[2] - nb.bbox[0]) < 0.48;
                let (lp2, li2) = *used.last().unwrap();
                let tail_mid = !matches!(
                    blocks_by_page[&lp2][li2].text.trim().chars().next_back(),
                    Some('.' | '!' | '?')
                );
                if nb_is_left && (cap_smaller_than_body || tail_mid) {
                    let scan_pblocks = &blocks_by_page[&scan_p];
                    let mut rc2: Vec<(usize, f32)> = scan_pblocks
                        .iter()
                        .enumerate()
                        .filter(|&(j, b)| {
                            !used_set.contains(&(scan_p, j))
                                && !matches!(
                                    b.role.as_str(),
                                    "header_footer" | "heading" | "reference" | "caption"
                                )
                                && b.bbox[0] >= 0.48
                                && (b.bbox[1] - nb.bbox[1]).abs() <= 0.035
                                && (b.font_size - cap_font).abs() <= 0.6
                                && is_true_caption_block(b, median_body_size, is_supplement_doc)
                                    .is_none()
                                && !scan_pblocks.iter().enumerate().any(|(k, ob)| {
                                    k != j
                                        && !used_set.contains(&(scan_p, k))
                                        && ob.bbox[0] >= 0.48
                                        && ob.bbox[1] < b.bbox[1] - 0.002
                                        && (ob.role == "caption"
                                            || is_true_caption_block(
                                                ob,
                                                median_body_size,
                                                is_supplement_doc,
                                            )
                                            .is_some())
                                        && !scan_pblocks.iter().any(|mid| {
                                            mid.bbox[0] >= 0.48
                                                && mid.bbox[1] >= ob.bbox[3] - 0.005
                                                && mid.bbox[3] <= b.bbox[1] + 0.005
                                                && mid.role == "body"
                                                && (mid.font_size - cap_font).abs() > 0.8
                                                && mid.text.trim().chars().count() >= 40
                                        })
                                })
                        })
                        .map(|(j, b)| (j, b.bbox[1]))
                        .collect();
                    rc2.sort_by(|a, b| a.1.total_cmp(&b.1));
                    if let Some(&(r_idx, _)) = rc2.first() {
                        used.push((scan_p, r_idx));
                        used_set.insert((scan_p, r_idx));
                        cur_bottom = cur_bottom.max(blocks_by_page[&scan_p][r_idx].bbox[3]);
                    }
                }
                found_next_page = Some(scan_p);
                break;
            }
        }

        match found_next_page {
            Some(np) => cur_p = np,
            None => break,
        }
    }

    for &(pp, bi) in &used {
        if let Some(pb) = blocks_by_page.get_mut(&pp) {
            pb[bi].role = "caption".to_string();
        }
    }
    for &(pp, bi) in &cues {
        if let Some(pb) = blocks_by_page.get_mut(&pp) {
            pb[bi].role = "caption".to_string();
        }
    }

    let full_raw: String = used
        .iter()
        .map(|&(pp, bi)| blocks_by_page[&pp][bi].text.trim())
        .collect::<Vec<_>>()
        .join(" ");
    let full_caption = WS_RE.replace_all(full_raw.trim(), " ").into_owned();

    let mut cx0 = f32::INFINITY;
    let mut cy0 = f32::INFINITY;
    let mut cx1 = f32::NEG_INFINITY;
    let mut cy1 = f32::NEG_INFINITY;
    for &(pp, bi) in &used {
        if pp == start_page {
            let bb = blocks_by_page[&pp][bi].bbox;
            cx0 = cx0.min(bb[0]);
            cy0 = cy0.min(bb[1]);
            cx1 = cx1.max(bb[2]);
            cy1 = cy1.max(bb[3]);
        }
    }

    (full_caption, [cx0, cy0, cx1, cy1])
}

// ---------------------------------------------------------------------------
// Geometry-based graphic detection using InputPage.objects + TextBlocks
// ---------------------------------------------------------------------------

static PROSE_WORD_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)\b(?:the|and|that|with|from|for|were|was|are|this|these|those|which|into|have|has|been|between|during|using|shown|cells|embryos|fig|figure)\b",
    )
    .unwrap()
});

static SUPP_BANNER_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)^(?:SUPP\.?\s+FIGURES?\s*\d*\s*$|SUPPLEMENTARY\s+FIGURES?|EXTENDED\s+DATA)\b")
        .unwrap()
});

static PROSE_SENTENCE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"[a-z]{3,}\.\s+[A-Z][a-z]{2,}\s+[a-z]{2,}").unwrap());

fn rect_iou_cover(inner: [f32; 4], outer: [f32; 4]) -> f32 {
    let ix0 = inner[0].max(outer[0]);
    let iy0 = inner[1].max(outer[1]);
    let ix1 = inner[2].min(outer[2]);
    let iy1 = inner[3].min(outer[3]);
    if ix1 <= ix0 || iy1 <= iy0 {
        return 0.0;
    }
    let area = ((inner[2] - inner[0]) * (inner[3] - inner[1])).max(1e-7);
    ((ix1 - ix0) * (iy1 - iy0)) / area
}

fn page_normalized_objects(page: &InputPage) -> Vec<(bool, [f32; 4])> {
    let needs_norm = page_needs_normalization(page);
    let mut out = Vec::with_capacity(page.objects.len());
    for obj in &page.objects {
        let bb = norm_rect(obj.bbox, page, needs_norm);
        let w = bb[2] - bb[0];
        let h = bb[3] - bb[1];
        if w < 1e-4 && h < 1e-4 {
            continue;
        }
        // Ignore full-page white background fill rectangles
        if !obj.is_image && w > 0.94 && h > 0.94 {
            continue;
        }
        out.push((obj.is_image, bb));
    }
    out
}

fn page_image_rects(objs: &[(bool, [f32; 4])]) -> Vec<[f32; 4]> {
    objs.iter()
        .filter(|&&(is_img, bb)| is_img && (bb[2] - bb[0]) >= 0.015 && (bb[3] - bb[1]) >= 0.015)
        .map(|&(_, bb)| bb)
        .collect()
}

/// Detect repeating page-template chrome objects (journal margin banners, publisher logos,
/// repeating top/bottom rules) across pages.
fn detect_template_chrome_by_page(
    objs_by_page: &BTreeMap<usize, Vec<(bool, [f32; 4])>>,
) -> BTreeMap<usize, Vec<[f32; 4]>> {
    let mut chrome_by_page: BTreeMap<usize, Vec<[f32; 4]>> = objs_by_page
        .keys()
        .map(|&p| (p, Vec::new()))
        .collect();
    if objs_by_page.len() < 3 {
        return chrome_by_page;
    }

    // Quantize edge/rule object rects to 0.008 grid cells and count across pages
    let mut sig_pages: HashMap<(i32, i32, i32, i32), HashSet<usize>> = HashMap::new();
    for (&pnum, objs) in objs_by_page {
        for &(_, bb) in objs {
            let w = bb[2] - bb[0];
            let h = bb[3] - bb[1];
            let in_outer_margin =
                bb[3] <= 0.105 || bb[1] >= 0.925 || bb[2] <= 0.095 || bb[0] >= 0.905;
            let is_thin_rule = (h <= 0.014 && w >= 0.12) || (w <= 0.014 && h >= 0.18);
            if !(in_outer_margin || is_thin_rule) {
                continue;
            }
            let key = (
                (bb[0] * 125.0).round() as i32,
                (bb[1] * 125.0).round() as i32,
                (bb[2] * 125.0).round() as i32,
                (bb[3] * 125.0).round() as i32,
            );
            sig_pages.entry(key).or_default().insert(pnum);
        }
    }

    let min_repeat = 3usize.min(objs_by_page.len());
    for (&pnum, objs) in objs_by_page {
        let entry = chrome_by_page.entry(pnum).or_default();
        for &(_, bb) in objs {
            let key = (
                (bb[0] * 125.0).round() as i32,
                (bb[1] * 125.0).round() as i32,
                (bb[2] * 125.0).round() as i32,
                (bb[3] * 125.0).round() as i32,
            );
            if sig_pages
                .get(&key)
                .is_some_and(|pages| pages.len() >= min_repeat)
            {
                entry.push(bb);
            }
        }
    }

    chrome_by_page
}

fn is_prose_block(b: &TextBlock, median_body_size: f32, page_imgs: &[[f32; 4]]) -> bool {
    let txt = b.text.trim();
    if txt.is_empty() {
        return false;
    }
    if PANEL_ROW_WIDE_RE.is_match(txt) {
        return false;
    }
    if matches!(
        b.role.as_str(),
        "header_footer" | "caption" | "heading" | "reference"
    ) {
        return true;
    }
    if txt.len() <= 4
        && txt.chars().all(|c| c.is_ascii_digit())
        && (b.bbox[2] <= 0.095 || b.bbox[0] >= 0.905)
    {
        return true;
    }
    let bw = b.bbox[2] - b.bbox[0];
    let bh = b.bbox[3] - b.bbox[1];
    if bw <= 0.035 && bh >= 0.14 && (b.bbox[0] >= 0.91 || b.bbox[2] <= 0.09) {
        let compact: String = txt
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect::<String>()
            .to_ascii_lowercase();
        if compact.contains("downloadedfrom")
            || compact.contains("http")
            || compact.contains("science.org")
            || compact.contains("copyright")
        {
            return true;
        }
    }
    if SUPP_BANNER_RE.is_match(txt) {
        return true;
    }
    if txt.chars().count() > 130 {
        let is_tiny_fig_legend = b.role == "body"
            && b.font_size <= median_body_size - 2.0
            && !PROSE_SENTENCE_RE.is_match(txt);
        if !is_tiny_fig_legend {
            return true;
        }
    }
    if b.role == "body"
        && txt.chars().count() >= 48
        && b.words.len() >= 7
        && bw >= 0.20
        && (b.font_size - median_body_size).abs() <= 1.25
        && PROSE_WORD_RE.is_match(txt)
        && !page_imgs
            .iter()
            .any(|&ir| rect_iou_cover(b.bbox, ir) > 0.30)
    {
        return true;
    }
    false
}

fn is_prose_wall_block(b: &TextBlock, median_body_size: f32, page_imgs: &[[f32; 4]]) -> bool {
    let txt = b.text.trim();
    let bw = b.bbox[2] - b.bbox[0];
    let clen = txt.chars().count();
    if b.role == "reference" {
        return bw >= 0.20
            && clen >= 40
            && !page_imgs
                .iter()
                .any(|&ir| rect_iou_cover(b.bbox, ir) > 0.30);
    }
    if b.role != "body" {
        return false;
    }
    if bw < 0.20 || clen < 65 || b.words.len() < 9 {
        return false;
    }
    if !PROSE_WORD_RE.is_match(txt) {
        return false;
    }
    if clen < 140 && (b.font_size - median_body_size).abs() > 1.35 {
        return false;
    }
    if b.font_size < median_body_size - 1.8 {
        return false;
    }
    if page_imgs
        .iter()
        .any(|&ir| rect_iou_cover(b.bbox, ir) > 0.30)
    {
        return false;
    }
    true
}

/// Detect L-shaped wrapped captions (e.g. Science / PNAS) using line bboxes inside `cap_bbox`.
fn decompose_l_shaped_caption_rects(
    page: &InputPage,
    cap_bbox: [f32; 4],
) -> Option<([f32; 4], Vec<[f32; 4]>)> {
    let cw = cap_bbox[2] - cap_bbox[0];
    let ch = cap_bbox[3] - cap_bbox[1];
    if cw < 0.55 || ch < 0.12 {
        return None;
    }
    let needs_norm = page_needs_normalization(page);
    let mut by_line: BTreeMap<usize, [f32; 4]> = BTreeMap::new();
    for w in &page.words {
        let bb = norm_rect(w.bbox, page, needs_norm);
        by_line
            .entry(w.line_idx)
            .and_modify(|r| {
                r[0] = r[0].min(bb[0]);
                r[1] = r[1].min(bb[1]);
                r[2] = r[2].max(bb[2]);
                r[3] = r[3].max(bb[3]);
            })
            .or_insert(bb);
    }

    let mut side_right: Vec<[f32; 4]> = Vec::new();
    let mut side_left: Vec<[f32; 4]> = Vec::new();
    let mut wide_lines: Vec<[f32; 4]> = Vec::new();

    for lb in by_line.values().copied() {
        let cx = 0.5 * (lb[0] + lb[2]);
        let cy = 0.5 * (lb[1] + lb[3]);
        if !(cap_bbox[0] - 0.01 <= cx
            && cx <= cap_bbox[2] + 0.01
            && cap_bbox[1] - 0.005 <= cy
            && cy <= cap_bbox[3] + 0.005)
        {
            continue;
        }
        let lw = lb[2] - lb[0];
        if lw >= 0.52 {
            wide_lines.push(lb);
        } else if lw <= 0.42 && lb[0] >= cap_bbox[0] + 0.30 {
            side_right.push(lb);
        } else if lw <= 0.42 && lb[2] <= cap_bbox[2] - 0.30 {
            side_left.push(lb);
        }
    }

    if wide_lines.is_empty() {
        return None;
    }
    let wide_rect = [
        round5(wide_lines.iter().map(|r| r[0]).fold(f32::INFINITY, f32::min)),
        round5(wide_lines.iter().map(|r| r[1]).fold(f32::INFINITY, f32::min)),
        round5(
            wide_lines
                .iter()
                .map(|r| r[2])
                .fold(f32::NEG_INFINITY, f32::max),
        ),
        round5(
            wide_lines
                .iter()
                .map(|r| r[3])
                .fold(f32::NEG_INFINITY, f32::max),
        ),
    ];

    for side_lines in [&side_right, &side_left] {
        if side_lines.len() < 4 {
            continue;
        }
        let above_side: Vec<[f32; 4]> = side_lines
            .iter()
            .copied()
            .filter(|r| r[3] <= wide_rect[1] + 0.008)
            .collect();
        if above_side.len() < 4 {
            continue;
        }
        let side_rect = [
            round5(above_side.iter().map(|r| r[0]).fold(f32::INFINITY, f32::min)),
            round5(above_side.iter().map(|r| r[1]).fold(f32::INFINITY, f32::min)),
            round5(
                above_side
                    .iter()
                    .map(|r| r[2])
                    .fold(f32::NEG_INFINITY, f32::max),
            ),
            round5(
                above_side
                    .iter()
                    .map(|r| r[3])
                    .fold(f32::NEG_INFINITY, f32::max),
            ),
        ];
        let side_h = side_rect[3] - side_rect[1];
        let side_w = side_rect[2] - side_rect[0];
        if side_h >= 0.08 && side_w <= 0.45 && wide_rect[1] >= side_rect[1] + 0.07 {
            return Some((wide_rect, vec![side_rect, wide_rect]));
        }
    }

    None
}

fn region_has_artwork(
    bbox: [f32; 4],
    objs: &[(bool, [f32; 4])],
    chrome_rects: &[[f32; 4]],
    claimed_rects: &[[f32; 4]],
    exclude_rects: &[[f32; 4]],
) -> bool {
    let bw = bbox[2] - bbox[0];
    let bh = bbox[3] - bbox[1];
    if bw < 0.08 || bh < 0.05 {
        return false;
    }

    let mut vec_x0 = f32::INFINITY;
    let mut vec_y0 = f32::INFINITY;
    let mut vec_x1 = f32::NEG_INFINITY;
    let mut vec_y1 = f32::NEG_INFINITY;
    let mut vec_cnt = 0usize;

    for &(is_img, bb) in objs {
        if chrome_rects.iter().any(|&ch| rect_iou_cover(bb, ch) > 0.55) {
            continue;
        }
        if claimed_rects
            .iter()
            .any(|&cl| rect_iou_cover(bb, cl) > 0.55)
        {
            continue;
        }
        if exclude_rects
            .iter()
            .any(|&ex| rect_iou_cover(bb, ex) > 0.70)
        {
            continue;
        }
        if is_img {
            let iw = bb[2] - bb[0];
            let ih = bb[3] - bb[1];
            if iw * ih >= 0.010 && iw >= 0.05 && ih >= 0.04 && rect_iou_cover(bb, bbox) >= 0.25 {
                return true;
            }
        }
        // Check intersection with bbox
        let ix0 = bb[0].max(bbox[0]);
        let iy0 = bb[1].max(bbox[1]);
        let ix1 = bb[2].min(bbox[2]);
        let iy1 = bb[3].min(bbox[3]);
        if ix1 > ix0 && iy1 > iy0 {
            vec_x0 = vec_x0.min(ix0);
            vec_y0 = vec_y0.min(iy0);
            vec_x1 = vec_x1.max(ix1);
            vec_y1 = vec_y1.max(iy1);
            vec_cnt += 1;
        }
    }

    if vec_cnt == 0 {
        return false;
    }
    let span_w = vec_x1 - vec_x0;
    let span_h = vec_y1 - vec_y0;
    (span_w >= 0.06 && span_h >= 0.035) || (vec_cnt >= 3 && (span_w >= 0.05 || span_h >= 0.04))
}

#[derive(Clone, Copy)]
enum BandAnchor {
    Bottom,
    Top,
    Band(f32, f32),
}

/// Render `bbox` at 96 DPI via `render_crop`, mask out `exclude_rects` (+2px pad), optionally
/// split vertical bands on `prose_walls` and gaps `> max_gap_frac`, and return the tight
/// normalized bbox around non-white ink (`r.min(g).min(b) < 245`) with 4px breathing padding.
/// Returns `None` if rendering failed / invalid buffer; `Some(None)` if empty/too small.
fn trim_whitespace_bbox_inner(
    page_num: usize,
    bbox: [f32; 4],
    exclude_rects: &[[f32; 4]],
    prose_walls: &[[f32; 4]],
    anchor: Option<BandAnchor>,
    max_gap_frac: f32,
    render_crop: RenderCropFn<'_>,
) -> Option<Option<[f32; 4]>> {
    let x0 = bbox[0].clamp(0.0, 1.0);
    let y0 = bbox[1].clamp(0.0, 1.0);
    let x1 = bbox[2].clamp(x0 + 0.01, 1.0);
    let y1 = bbox[3].clamp(y0 + 0.01, 1.0);
    let rw = (x1 - x0).max(1e-5);
    let rh = (y1 - y0).max(1e-5);

    let (w, h, rgb) = render_crop(page_num, [x0, y0, x1, y1], 96.0)?;
    let iw = w as usize;
    let ih = h as usize;
    if iw < 8 || ih < 8 || rgb.len() < iw * ih * 3 {
        return None;
    }

    let mut mask = vec![false; iw * ih];
    for i in 0..(iw * ih) {
        let base = i * 3;
        if rgb[base].min(rgb[base + 1]).min(rgb[base + 2]) < 245 {
            mask[i] = true;
        }
    }

    // Mask out excluded regions (+2px pad, painted white)
    for ex in exclude_rects {
        let ix0 = ((((ex[0] - x0) / rw) * iw as f32).floor() as isize - 2)
            .clamp(0, iw as isize) as usize;
        let iy0 = ((((ex[1] - y0) / rh) * ih as f32).floor() as isize - 2)
            .clamp(0, ih as isize) as usize;
        let ix1 = ((((ex[2] - x0) / rw) * iw as f32).ceil() as isize + 2)
            .clamp(0, iw as isize) as usize;
        let iy1 = ((((ex[3] - y0) / rh) * ih as f32).ceil() as isize + 2)
            .clamp(0, ih as isize) as usize;
        if ix1 > ix0 && iy1 > iy0 {
            for y in iy0..iy1 {
                let row = y * iw;
                for x in ix0..ix1 {
                    mask[row + x] = false;
                }
            }
        }
    }

    let mut ink_cnt = 0usize;
    let mut min_x = iw;
    let mut max_x = 0usize;
    let mut min_y = ih;
    let mut max_y = 0usize;
    for y in 0..ih {
        let row = y * iw;
        for x in 0..iw {
            if mask[row + x] {
                ink_cnt += 1;
                if x < min_x {
                    min_x = x;
                }
                if x > max_x {
                    max_x = x;
                }
                if y < min_y {
                    min_y = y;
                }
                if y > max_y {
                    max_y = y;
                }
            }
        }
    }
    if ink_cnt < 40 || min_x > max_x || min_y > max_y {
        return Some(None);
    }

    let (sel_y0, sel_y1) = if let Some(anc) = anchor {
        let sub_x0 = min_x;
        let sub_x1 = max_x + 1;
        let sub_w = (sub_x1 - sub_x0).max(1);
        let sub_y0_px = min_y;
        let sub_y1_px = max_y + 1;

        let mut wall_rows = vec![false; ih];
        if !prose_walls.is_empty() {
            let mut row_cov = vec![false; sub_w];
            for y in sub_y0_px..sub_y1_px {
                let by0 = y0 + (y as f32 / ih as f32) * rh;
                let by1 = y0 + ((y + 1) as f32 / ih as f32) * rh;
                row_cov.fill(false);
                let mut any_pw = false;
                for pw in prose_walls {
                    if pw[3] <= by0 || pw[1] >= by1 {
                        continue;
                    }
                    let wx0 = ((((pw[0] - x0) / rw) * iw as f32).floor() as isize)
                        .clamp(sub_x0 as isize, sub_x1 as isize) as usize;
                    let wx1 = ((((pw[2] - x0) / rw) * iw as f32).ceil() as isize)
                        .clamp(sub_x0 as isize, sub_x1 as isize) as usize;
                    if wx1 > wx0 {
                        any_pw = true;
                        for c in &mut row_cov[(wx0 - sub_x0)..(wx1 - sub_x0)] {
                            *c = true;
                        }
                    }
                }
                if any_pw {
                    let cov = row_cov.iter().filter(|&&v| v).count();
                    if (cov as f32 / sub_w as f32) >= 0.42 {
                        wall_rows[y] = true;
                    }
                }
            }
        }

        let mut row_ink = vec![false; ih];
        for y in sub_y0_px..sub_y1_px {
            if wall_rows[y] {
                continue;
            }
            let row = y * iw;
            let mut cnt = 0usize;
            for x in sub_x0..sub_x1 {
                if mask[row + x] {
                    cnt += 1;
                    if cnt > 3 {
                        row_ink[y] = true;
                        break;
                    }
                }
            }
        }

        let mut runs: Vec<(usize, usize)> = Vec::new();
        let mut in_run = false;
        let mut r_start = 0usize;
        for y in sub_y0_px..sub_y1_px {
            if row_ink[y] && !in_run {
                r_start = y;
                in_run = true;
            } else if !row_ink[y] && in_run {
                runs.push((r_start, y));
                in_run = false;
            }
        }
        if in_run {
            runs.push((r_start, sub_y1_px));
        }

        if runs.is_empty() {
            (min_y, max_y + 1)
        } else {
            let max_gap_px = ((max_gap_frac / rh) * ih as f32) as usize;
            let mut merged: Vec<(usize, usize)> = vec![runs[0]];
            for &(rs, re) in &runs[1..] {
                let (ps, pe) = *merged.last().unwrap();
                let has_wall_between = (pe..rs).any(|y| wall_rows[y]);
                if rs.saturating_sub(pe) <= max_gap_px && !has_wall_between {
                    *merged.last_mut().unwrap() = (ps, re);
                } else {
                    merged.push((rs, re));
                }
            }
            if merged.len() == 1 {
                merged[0]
            } else {
                let substantial: Vec<(usize, usize)> = merged
                    .iter()
                    .copied()
                    .filter(|&(rs, re)| ((re - rs) as f32 / ih as f32) * rh >= 0.04)
                    .collect();
                let pool = if substantial.is_empty() {
                    &merged
                } else {
                    &substantial
                };
                match anc {
                    BandAnchor::Bottom => *pool.last().unwrap(),
                    BandAnchor::Top => pool[0],
                    BandAnchor::Band(ab0, ab1) => *pool
                        .iter()
                        .max_by(|&&(rs_a, re_a), &&(rs_b, re_b)| {
                            let score = |rs: usize, re: usize| -> (f32, f32) {
                                let ry0 = y0 + (rs as f32 / ih as f32) * rh;
                                let ry1 = y0 + (re as f32 / ih as f32) * rh;
                                let ov = (ry1.min(ab1 + 0.04) - ry0.max(ab0 - 0.10)).max(0.0);
                                let dist = if ov > 0.0 {
                                    0.0
                                } else {
                                    -(ry1 - ab0).abs().min((ry0 - ab1).abs())
                                };
                                (ov, dist + 0.25 * (ry1 - ry0))
                            };
                            let sa = score(rs_a, re_a);
                            let sb = score(rs_b, re_b);
                            sa.0.total_cmp(&sb.0).then_with(|| sa.1.total_cmp(&sb.1))
                        })
                        .unwrap(),
                }
            }
        }
    } else {
        (min_y, max_y + 1)
    };

    let mut fx_min = iw;
    let mut fx_max = 0usize;
    let mut fy_min = ih;
    let mut fy_max = 0usize;
    let mut sel_ink = 0usize;
    for y in sel_y0..sel_y1 {
        let row = y * iw;
        for x in 0..iw {
            if mask[row + x] {
                sel_ink += 1;
                if x < fx_min {
                    fx_min = x;
                }
                if x > fx_max {
                    fx_max = x;
                }
                if y < fy_min {
                    fy_min = y;
                }
                if y > fy_max {
                    fy_max = y;
                }
            }
        }
    }
    if sel_ink < 40 || fx_min > fx_max || fy_min > fy_max {
        return Some(None);
    }

    let px0 = fx_min.saturating_sub(4);
    let py0 = fy_min.saturating_sub(4);
    let px1 = (fx_max + 5).min(iw);
    let py1 = (fy_max + 5).min(ih);

    let nx0 = x0 + (px0 as f32 / iw as f32) * rw;
    let ny0 = y0 + (py0 as f32 / ih as f32) * rh;
    let nx1 = x0 + (px1 as f32 / iw as f32) * rw;
    let ny1 = y0 + (py1 as f32 / ih as f32) * rh;

    if (nx1 - nx0) < 0.08 || (ny1 - ny0) < 0.05 {
        return Some(None);
    }
    Some(Some([round5(nx0), round5(ny0), round5(nx1), round5(ny1)]))
}

/// Render `bbox` at 96 DPI, mask out `exclude_rects` (+2px pad), and tighten to non-white ink
/// pixels (`r.min(g).min(b) < 245`) with a 4px breathing margin. Falls back to `bbox` if
/// rendering fails or no ink pixels are present.
pub fn trim_whitespace_bbox(
    page_num: usize,
    bbox: [f32; 4],
    exclude_rects: &[[f32; 4]],
    render_crop: RenderCropFn<'_>,
) -> [f32; 4] {
    trim_whitespace_bbox_inner(page_num, bbox, exclude_rects, &[], None, 0.075, render_crop)
        .flatten()
        .unwrap_or(bbox)
}

fn has_real_artwork_ink_inner(
    page_num: usize,
    bbox: [f32; 4],
    exclude_rects: &[[f32; 4]],
    render_crop: RenderCropFn<'_>,
) -> Option<bool> {
    let x0 = bbox[0].clamp(0.0, 1.0);
    let y0 = bbox[1].clamp(0.0, 1.0);
    let x1 = bbox[2].clamp(x0 + 0.01, 1.0);
    let y1 = bbox[3].clamp(y0 + 0.01, 1.0);
    let rw = (x1 - x0).max(1e-5);
    let rh = (y1 - y0).max(1e-5);
    if rw < 0.08 || rh < 0.05 {
        return Some(false);
    }

    let (w, h, rgb) = render_crop(page_num, [x0, y0, x1, y1], 96.0)?;
    let iw = w as usize;
    let ih = h as usize;
    if iw < 8 || ih < 8 || rgb.len() < iw * ih * 3 {
        return None;
    }

    let mut mask = vec![false; iw * ih];
    for i in 0..(iw * ih) {
        let base = i * 3;
        if rgb[base].min(rgb[base + 1]).min(rgb[base + 2]) < 245 {
            mask[i] = true;
        }
    }

    for ex in exclude_rects {
        let ix0 = ((((ex[0] - x0) / rw) * iw as f32).floor() as isize - 2)
            .clamp(0, iw as isize) as usize;
        let iy0 = ((((ex[1] - y0) / rh) * ih as f32).floor() as isize - 2)
            .clamp(0, ih as isize) as usize;
        let ix1 = ((((ex[2] - x0) / rw) * iw as f32).ceil() as isize + 2)
            .clamp(0, iw as isize) as usize;
        let iy1 = ((((ex[3] - y0) / rh) * ih as f32).ceil() as isize + 2)
            .clamp(0, ih as isize) as usize;
        if ix1 > ix0 && iy1 > iy0 {
            for y in iy0..iy1 {
                let row = y * iw;
                for x in ix0..ix1 {
                    mask[row + x] = false;
                }
            }
        }
    }

    let mut ink_px = 0usize;
    let mut min_x = iw;
    let mut max_x = 0usize;
    let mut min_y = ih;
    let mut max_y = 0usize;
    for y in 0..ih {
        let row = y * iw;
        for x in 0..iw {
            if mask[row + x] {
                ink_px += 1;
                if x < min_x {
                    min_x = x;
                }
                if x > max_x {
                    max_x = x;
                }
                if y < min_y {
                    min_y = y;
                }
                if y > max_y {
                    max_y = y;
                }
            }
        }
    }
    if ink_px < 120 || min_x > max_x || min_y > max_y {
        return Some(false);
    }
    let span_w = ((max_x - min_x) as f32 / iw as f32) * rw;
    let span_h = ((max_y - min_y) as f32 / ih as f32) * rh;
    Some((span_w >= 0.06 && span_h >= 0.035) || (ink_px >= 400 && span_w >= 0.04 && span_h >= 0.025))
}

/// Verify that `bbox` contains real visual artwork ink (>= 120 non-white pixels spanning a
/// non-degenerate 2D region at 96 DPI) after masking `exclude_rects` (+2px pad).
pub fn has_real_artwork_ink(
    page_num: usize,
    bbox: [f32; 4],
    exclude_rects: &[[f32; 4]],
    render_crop: RenderCropFn<'_>,
) -> bool {
    has_real_artwork_ink_inner(page_num, bbox, exclude_rects, render_crop).unwrap_or(false)
}

/// Geometry-based trim + adjacent-to-caption region selector using `InputPage.objects` +
/// non-prose figure-text `TextBlock`s + prose-wall barriers.
fn trim_and_select_artwork_bbox(
    search_bbox: [f32; 4],
    objs: &[(bool, [f32; 4])],
    page_blocks: &[TextBlock],
    exclude_rects: &[[f32; 4]],
    chrome_rects: &[[f32; 4]],
    claimed_rects: &[[f32; 4]],
    prose_walls: &[[f32; 4]],
    median_body_size: f32,
    page_imgs: &[[f32; 4]],
    anchor: Option<BandAnchor>,
    max_gap_frac: f32,
) -> Option<[f32; 4]> {
    let x0 = search_bbox[0].clamp(0.0, 1.0);
    let y0 = search_bbox[1].clamp(0.0, 1.0);
    let x1 = search_bbox[2].clamp(x0 + 0.01, 1.0);
    let y1 = search_bbox[3].clamp(y0 + 0.01, 1.0);
    let rw = (x1 - x0).max(1e-5);
    let rh = (y1 - y0).max(1e-5);

    // Collect clipped artwork elements (vector/image objects) + figure text blocks inside search_bbox
    let mut art_rects: Vec<[f32; 4]> = Vec::new();
    for &(_is_img, bb) in objs {
        if chrome_rects.iter().any(|&ch| rect_iou_cover(bb, ch) > 0.55) {
            continue;
        }
        if claimed_rects
            .iter()
            .any(|&cl| rect_iou_cover(bb, cl) > 0.55)
        {
            continue;
        }
        if exclude_rects
            .iter()
            .any(|&ex| rect_iou_cover(bb, ex) > 0.65)
        {
            continue;
        }
        let ix0 = bb[0].max(x0);
        let iy0 = bb[1].max(y0);
        let ix1 = bb[2].min(x1);
        let iy1 = bb[3].min(y1);
        if ix1 > ix0 && iy1 > iy0 {
            art_rects.push([ix0, iy0, ix1, iy1]);
        }
    }

    if art_rects.is_empty() {
        return None;
    }

    let mut fig_text_rects: Vec<[f32; 4]> = Vec::new();
    for b in page_blocks {
        if is_prose_block(b, median_body_size, page_imgs) {
            continue;
        }
        if exclude_rects
            .iter()
            .any(|&ex| rect_iou_cover(b.bbox, ex) > 0.55)
        {
            continue;
        }
        let cx = 0.5 * (b.bbox[0] + b.bbox[2]);
        let cy = 0.5 * (b.bbox[1] + b.bbox[3]);
        if cx >= x0 && cx <= x1 && cy >= y0 && cy <= y1 {
            fig_text_rects.push([
                b.bbox[0].max(x0),
                b.bbox[1].max(y0),
                b.bbox[2].min(x1),
                b.bbox[3].min(y1),
            ]);
        }
    }

    // Build 1D vertical occupancy grid (256 bins over [y0, y1]) + prose wall barrier detection
    const BINS: usize = 256;
    let mut row_ink = [false; BINS];
    let mut wall_rows = [false; BINS];

    if !prose_walls.is_empty() {
        const XBINS: usize = 64;
        let (art_x0, art_w) = {
            let mut ax0 = f32::INFINITY;
            let mut ax1 = f32::NEG_INFINITY;
            for r in &art_rects {
                ax0 = ax0.min(r[0]);
                ax1 = ax1.max(r[2]);
            }
            if ax1 > ax0 + 1e-4 {
                (ax0, (ax1 - ax0).max(1e-5))
            } else {
                (x0, rw)
            }
        };
        for bin in 0..BINS {
            let by0 = y0 + (bin as f32 / BINS as f32) * rh;
            let by1 = y0 + ((bin + 1) as f32 / BINS as f32) * rh;
            let mut covered = [false; XBINS];
            for pw in prose_walls {
                if pw[3] <= by0 || pw[1] >= by1 {
                    continue;
                }
                let ix0 = (((pw[0] - art_x0) / art_w) * XBINS as f32)
                    .floor()
                    .clamp(0.0, XBINS as f32) as usize;
                let ix1 = (((pw[2] - art_x0) / art_w) * XBINS as f32)
                    .ceil()
                    .clamp(0.0, XBINS as f32) as usize;
                for c in covered.iter_mut().take(ix1).skip(ix0) {
                    *c = true;
                }
            }
            let frac = covered.iter().filter(|&&v| v).count() as f32 / XBINS as f32;
            if frac >= 0.42 {
                wall_rows[bin] = true;
            }
        }
    }

    let mark_rects = |rects: &[[f32; 4]], row_ink: &mut [bool; BINS], wall_rows: &[bool; BINS]| {
        for r in rects {
            let b0 = (((r[1] - y0) / rh) * BINS as f32).floor().max(0.0) as usize;
            let b1 = (((r[3] - y0) / rh) * BINS as f32)
                .ceil()
                .clamp(0.0, BINS as f32) as usize;
            for bin in b0..b1.min(BINS) {
                if !wall_rows[bin] {
                    row_ink[bin] = true;
                }
            }
        }
    };
    mark_rects(&art_rects, &mut row_ink, &wall_rows);
    mark_rects(&fig_text_rects, &mut row_ink, &wall_rows);

    let (band_y0, band_y1) = if let Some(anc) = anchor {
        let mut runs: Vec<(usize, usize)> = Vec::new();
        let mut in_run = false;
        let mut r_start = 0usize;
        for (bin, &has) in row_ink.iter().enumerate() {
            if has && !in_run {
                r_start = bin;
                in_run = true;
            } else if !has && in_run {
                runs.push((r_start, bin));
                in_run = false;
            }
        }
        if in_run {
            runs.push((r_start, BINS));
        }
        if runs.is_empty() {
            return None;
        }
        let max_gap_bins = ((max_gap_frac / rh) * BINS as f32) as usize;
        let mut merged: Vec<(usize, usize)> = vec![runs[0]];
        for &(rs, re) in &runs[1..] {
            let (ps, pe) = *merged.last().unwrap();
            let has_wall_between = (pe..rs).any(|b| wall_rows[b]);
            if rs.saturating_sub(pe) <= max_gap_bins && !has_wall_between {
                *merged.last_mut().unwrap() = (ps, re);
            } else {
                merged.push((rs, re));
            }
        }

        let chosen = if merged.len() == 1 {
            merged[0]
        } else {
            let substantial: Vec<(usize, usize)> = merged
                .iter()
                .copied()
                .filter(|&(rs, re)| ((re - rs) as f32 / BINS as f32) * rh >= 0.04)
                .collect();
            let pool = if substantial.is_empty() {
                &merged
            } else {
                &substantial
            };
            match anc {
                BandAnchor::Bottom => *pool.last().unwrap(),
                BandAnchor::Top => pool[0],
                BandAnchor::Band(ab0, ab1) => *pool
                    .iter()
                    .max_by(|&&(rs_a, re_a), &&(rs_b, re_b)| {
                        let score = |rs: usize, re: usize| -> (f32, f32) {
                            let ry0 = y0 + (rs as f32 / BINS as f32) * rh;
                            let ry1 = y0 + (re as f32 / BINS as f32) * rh;
                            let ov = (ry1.min(ab1 + 0.04) - ry0.max(ab0 - 0.10)).max(0.0);
                            let dist = if ov > 0.0 {
                                0.0
                            } else {
                                -(ry1 - ab0).abs().min((ry0 - ab1).abs())
                            };
                            (ov, dist + 0.25 * (ry1 - ry0))
                        };
                        let sa = score(rs_a, re_a);
                        let sb = score(rs_b, re_b);
                        sa.0.total_cmp(&sb.0).then_with(|| sa.1.total_cmp(&sb.1))
                    })
                    .unwrap(),
            }
        };

        (
            y0 + (chosen.0 as f32 / BINS as f32) * rh,
            y0 + (chosen.1 as f32 / BINS as f32) * rh,
        )
    } else {
        (y0, y1)
    };

    let mut nx0 = f32::INFINITY;
    let mut ny0 = f32::INFINITY;
    let mut nx1 = f32::NEG_INFINITY;
    let mut ny1 = f32::NEG_INFINITY;
    let mut has_art_in_band = false;

    for r in &art_rects {
        let cy = 0.5 * (r[1] + r[3]);
        if r[3] >= band_y0 - 0.004 && r[1] <= band_y1 + 0.004 && cy >= band_y0 - 0.02 && cy <= band_y1 + 0.02 {
            nx0 = nx0.min(r[0]);
            ny0 = ny0.min(r[1].max(band_y0));
            nx1 = nx1.max(r[2]);
            ny1 = ny1.max(r[3].min(band_y1));
            has_art_in_band = true;
        }
    }
    if !has_art_in_band {
        return None;
    }

    // Expand tightly to include figure labels/axes inside the chosen vertical band
    for r in &fig_text_rects {
        if r[1] >= band_y0 - 0.008 && r[3] <= band_y1 + 0.008 {
            // Only absorb figure labels horizontally near the artwork (within 0.12)
            if r[2] >= nx0 - 0.12 && r[0] <= nx1 + 0.12 {
                nx0 = nx0.min(r[0]);
                ny0 = ny0.min(r[1]);
                nx1 = nx1.max(r[2]);
                ny1 = ny1.max(r[3]);
            }
        }
    }

    // Breathing padding (~4px equivalent) clamped to search_bbox
    nx0 = (nx0 - 0.005).max(x0);
    ny0 = (ny0 - 0.005).max(y0);
    nx1 = (nx1 + 0.005).min(x1);
    ny1 = (ny1 + 0.005).min(y1);

    if (nx1 - nx0) < 0.08 || (ny1 - ny0) < 0.05 {
        return None;
    }
    Some([round5(nx0), round5(ny0), round5(nx1), round5(ny1)])
}

fn header_has_caption_body_below(
    blk: &TextBlock,
    idx: usize,
    pblocks: &[TextBlock],
    median_body_size: f32,
    is_supplement_doc: bool,
) -> bool {
    let end = (idx + 4).min(pblocks.len());
    for nb in &pblocks[(idx + 1)..end] {
        if matches!(
            nb.role.as_str(),
            "header_footer" | "heading" | "reference" | "caption"
        ) {
            continue;
        }
        let nb_txt = nb.text.trim();
        if nb_txt.len() <= 4
            && nb_txt.chars().all(|c| c.is_ascii_digit())
            && (nb.bbox[2] - nb.bbox[0]) < 0.08
        {
            continue;
        }
        if is_true_caption_block(nb, median_body_size, is_supplement_doc).is_some() {
            return false;
        }
        let v_gap = nb.bbox[1] - blk.bbox[3];
        let same_left = (nb.bbox[0] - blk.bbox[0]).abs() < 0.06;
        let wide_enough = (nb.bbox[2] - nb.bbox[0]) >= 0.38;
        let font_ok = nb.font_size <= blk.font_size + 0.5;
        let starts_upper = nb_txt
            .chars()
            .next()
            .is_some_and(|c| c.is_uppercase() || c == '(');
        if (-0.005..=0.025).contains(&v_gap)
            && same_left
            && wide_enough
            && font_ok
            && starts_upper
            && nb_txt.chars().count() >= 35
            && (PROSE_WORD_RE.is_match(nb_txt) || nb.words.len() >= 6)
        {
            return true;
        }
        break;
    }
    false
}

struct LocateCtx<'a> {
    pages_by_num: &'a BTreeMap<usize, &'a InputPage>,
    objs_by_page: &'a BTreeMap<usize, Vec<(bool, [f32; 4])>>,
    imgs_by_page: &'a BTreeMap<usize, Vec<[f32; 4]>>,
    chrome_by_page: &'a BTreeMap<usize, Vec<[f32; 4]>>,
    blocks_by_page: &'a BTreeMap<usize, Vec<TextBlock>>,
    caps_by_page_all: &'a BTreeMap<usize, Vec<[f32; 4]>>,
    claimed_by_page: &'a BTreeMap<usize, Vec<[f32; 4]>>,
    median_body_size: f32,
    max_page: usize,
    render_crop: Option<RenderCropFn<'a>>,
}

impl<'a> LocateCtx<'a> {
    fn exclude_rects(
        &self,
        pnum: usize,
        extra_excl: &[[f32; 4]],
        skip_bboxes: &[[f32; 4]],
    ) -> Vec<[f32; 4]> {
        let imgs = self.imgs_by_page.get(&pnum).map(Vec::as_slice).unwrap_or(&[]);
        let mut rects = Vec::new();
        if let Some(pblocks) = self.blocks_by_page.get(&pnum) {
            for b in pblocks {
                if skip_bboxes.iter().any(|&sb| {
                    rect_iou_cover(b.bbox, sb) >= 0.85 && rect_iou_cover(sb, b.bbox) >= 0.85
                }) {
                    continue;
                }
                if is_prose_block(b, self.median_body_size, imgs) {
                    rects.push(b.bbox);
                }
            }
        }
        if let Some(ch) = self.chrome_by_page.get(&pnum) {
            rects.extend_from_slice(ch);
        }
        if let Some(cl) = self.claimed_by_page.get(&pnum) {
            rects.extend_from_slice(cl);
        }
        rects.extend_from_slice(extra_excl);
        rects
    }

    fn non_chrome_image_area(&self, pnum: usize) -> f32 {
        let imgs = self.imgs_by_page.get(&pnum).map(Vec::as_slice).unwrap_or(&[]);
        let chrome = self
            .chrome_by_page
            .get(&pnum)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        imgs.iter()
            .filter(|&&ir| !chrome.iter().any(|&ch| rect_iou_cover(ir, ch) > 0.55))
            .map(|ir| (ir[2] - ir[0]).max(0.0) * (ir[3] - ir[1]).max(0.0))
            .sum()
    }

    fn prose_walls(&self, pnum: usize) -> Vec<[f32; 4]> {
        let imgs = self.imgs_by_page.get(&pnum).map(Vec::as_slice).unwrap_or(&[]);
        let is_img_heavy_fig_page = self.non_chrome_image_area(pnum) >= 0.15;
        self.blocks_by_page
            .get(&pnum)
            .map(|pb| {
                pb.iter()
                    .filter(|b| {
                        !(is_img_heavy_fig_page && b.role == "reference")
                            && is_prose_wall_block(b, self.median_body_size, imgs)
                    })
                    .map(|b| b.bbox)
                    .collect()
            })
            .unwrap_or_default()
    }

    fn prose_chars(&self, pnum: usize) -> usize {
        let imgs = self.imgs_by_page.get(&pnum).map(Vec::as_slice).unwrap_or(&[]);
        self.blocks_by_page
            .get(&pnum)
            .map(|pb| {
                pb.iter()
                    .filter(|b| b.role == "body" && is_prose_wall_block(b, self.median_body_size, imgs))
                    .map(|b| b.text.chars().count())
                    .sum()
            })
            .unwrap_or(0)
    }

    fn ref_chars(&self, pnum: usize) -> usize {
        // End-of-manuscript figure stack pages appearing after a References section
        // without an intervening "Figures" heading (e.g., bioRxiv preprints) carry
        // substantial non-chrome images; their plot/axis labels inherit `role == "reference"`
        // only because `in_references` stayed active, so never treat them as bibliography pages.
        if self.non_chrome_image_area(pnum) >= 0.08 {
            return 0;
        }
        let imgs = self.imgs_by_page.get(&pnum).map(Vec::as_slice).unwrap_or(&[]);
        self.blocks_by_page
            .get(&pnum)
            .map(|pb| {
                pb.iter()
                    .filter(|b| {
                        b.role == "reference"
                            && is_prose_wall_block(b, self.median_body_size, imgs)
                    })
                    .map(|b| b.text.chars().count())
                    .sum()
            })
            .unwrap_or(0)
    }

    fn has_non_chrome_image(&self, pnum: usize) -> bool {
        let imgs = self.imgs_by_page.get(&pnum).map(Vec::as_slice).unwrap_or(&[]);
        let chrome = self
            .chrome_by_page
            .get(&pnum)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        imgs.iter().any(|&ir| {
            let iw = ir[2] - ir[0];
            let ih = ir[3] - ir[1];
            iw * ih >= 0.015
                && iw >= 0.05
                && ih >= 0.04
                && !chrome.iter().any(|&ch| rect_iou_cover(ir, ch) > 0.55)
        })
    }

    fn has_reporting_summary(&self, pnum: usize) -> bool {
        if self.has_non_chrome_image(pnum) {
            return false;
        }
        self.blocks_by_page.get(&pnum).is_some_and(|pb| {
            pb.iter()
                .any(|b| b.text.to_ascii_lowercase().contains("reporting summary"))
        })
    }

    fn page_has_strong_artwork(&self, pnum: usize) -> bool {
        let chrome = self
            .chrome_by_page
            .get(&pnum)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let claimed = self
            .claimed_by_page
            .get(&pnum)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        if let Some(imgs) = self.imgs_by_page.get(&pnum) {
            let has_big_img = imgs.iter().any(|&ir| {
                let iw = ir[2] - ir[0];
                let ih = ir[3] - ir[1];
                iw * ih >= 0.04
                    && iw >= 0.12
                    && ih >= 0.10
                    && !chrome.iter().any(|&ch| rect_iou_cover(ir, ch) > 0.55)
                    && !claimed.iter().any(|&cl| rect_iou_cover(ir, cl) > 0.55)
            });
            if has_big_img {
                return true;
            }
        }
        if let Some(objs) = self.objs_by_page.get(&pnum) {
            let mut vx0 = f32::INFINITY;
            let mut vy0 = f32::INFINITY;
            let mut vx1 = f32::NEG_INFINITY;
            let mut vy1 = f32::NEG_INFINITY;
            let mut cnt = 0usize;
            for &(_is_img, bb) in objs {
                if chrome.iter().any(|&ch| rect_iou_cover(bb, ch) > 0.55)
                    || claimed.iter().any(|&cl| rect_iou_cover(bb, cl) > 0.55)
                {
                    continue;
                }
                vx0 = vx0.min(bb[0]);
                vy0 = vy0.min(bb[1]);
                vx1 = vx1.max(bb[2]);
                vy1 = vy1.max(bb[3]);
                cnt += 1;
            }
            if cnt >= 15 && (vx1 - vx0) >= 0.25 && (vy1 - vy0) >= 0.20 {
                return true;
            }
        }
        false
    }

    fn is_valid_artwork(
        &self,
        pnum: usize,
        cand: Option<[f32; 4]>,
        min_h: f32,
        min_area: f32,
        excl: &[[f32; 4]],
    ) -> bool {
        let Some(bb) = cand else {
            return false;
        };
        let cw = bb[2] - bb[0];
        let ch = bb[3] - bb[1];
        if ch < min_h || cw * ch < min_area {
            return false;
        }
        let objs = self.objs_by_page.get(&pnum).map(Vec::as_slice).unwrap_or(&[]);
        let chrome = self
            .chrome_by_page
            .get(&pnum)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let claimed = self
            .claimed_by_page
            .get(&pnum)
            .map(Vec::as_slice)
            .unwrap_or(&[]);

        // Fast path: non-trivial unclaimed raster image inside `bb`
        if let Some(imgs) = self.imgs_by_page.get(&pnum) {
            for &ir in imgs {
                let iw = ir[2] - ir[0];
                let ih = ir[3] - ir[1];
                if iw * ih < 0.010 || iw < 0.05 || ih < 0.04 {
                    continue;
                }
                if chrome.iter().any(|&ch| rect_iou_cover(ir, ch) > 0.55) {
                    continue;
                }
                if claimed.iter().any(|&cl| rect_iou_cover(ir, cl) > 0.55) {
                    continue;
                }
                if rect_iou_cover(ir, bb) >= 0.25 {
                    return true;
                }
            }
        }

        // Pure vector candidate: verify real non-text artwork ink via 96-DPI render when available
        if let Some(rc) = self.render_crop {
            let mut full_excl: Vec<[f32; 4]> = Vec::new();
            if let Some(pblocks) = self.blocks_by_page.get(&pnum) {
                for b in pblocks {
                    if !b.words.is_empty() {
                        full_excl.extend(merge_line_rects(&b.words));
                    } else {
                        full_excl.push(b.bbox);
                    }
                }
            }
            full_excl.extend_from_slice(chrome);
            full_excl.extend_from_slice(claimed);
            full_excl.extend_from_slice(excl);
            if let Some(has_ink) = has_real_artwork_ink_inner(pnum, bb, &full_excl, rc) {
                return has_ink;
            }
        }

        region_has_artwork(bb, objs, chrome, claimed, excl)
    }

    fn trim_on_page(
        &self,
        pnum: usize,
        search_bbox: [f32; 4],
        excl: &[[f32; 4]],
        walls: &[[f32; 4]],
        anchor: Option<BandAnchor>,
        max_gap_frac: f32,
    ) -> Option<[f32; 4]> {
        if let Some(rc) = self.render_crop {
            if let Some(pixel_res) = trim_whitespace_bbox_inner(
                pnum,
                search_bbox,
                excl,
                walls,
                anchor,
                max_gap_frac,
                rc,
            ) {
                return pixel_res;
            }
        }
        let objs = self.objs_by_page.get(&pnum).map(Vec::as_slice).unwrap_or(&[]);
        let pblocks = self
            .blocks_by_page
            .get(&pnum)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let chrome = self
            .chrome_by_page
            .get(&pnum)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let claimed = self
            .claimed_by_page
            .get(&pnum)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let imgs = self.imgs_by_page.get(&pnum).map(Vec::as_slice).unwrap_or(&[]);
        trim_and_select_artwork_bbox(
            search_bbox,
            objs,
            pblocks,
            excl,
            chrome,
            claimed,
            walls,
            self.median_body_size,
            imgs,
            anchor,
            max_gap_frac,
        )
    }

    fn search_same_page(
        &self,
        pnum: usize,
        anchor_cap: [f32; 4],
        page_caps: &[[f32; 4]],
        allow_below: bool,
    ) -> Option<[f32; 4]> {
        let page = self.pages_by_num.get(&pnum)?;
        let (eff_anchor, excl) = if let Some((wide_rect, arms)) =
            decompose_l_shaped_caption_rects(page, anchor_cap)
        {
            (wide_rect, self.exclude_rects(pnum, &arms, &[anchor_cap]))
        } else {
            (anchor_cap, self.exclude_rects(pnum, &[anchor_cap], &[]))
        };

        let walls = self.prose_walls(pnum);
        let [cx0, cy0, cx1, cy1] = eff_anchor;
        let cap_w = cx1 - cx0;
        let cap_mid_x = 0.5 * (cx0 + cx1);
        let is_centered_short_header = cap_w < 0.22 && (0.30..=0.70).contains(&cap_mid_x);
        let cap_is_right = !is_centered_short_header && cx0 >= 0.44 && cx1 >= 0.68;
        let cap_is_left = !is_centered_short_header && cx1 <= 0.56 && cx0 <= 0.32;

        let cap_top_limit = |sx0: f32, sx1: f32| -> f32 {
            let mut tl = 0.048f32;
            for &oc in page_caps {
                if oc == anchor_cap {
                    continue;
                }
                if oc[3] < cy0 {
                    let h_ov = oc[2].min(sx1) - oc[0].max(sx0);
                    if h_ov > 0.12 || (oc[2] - oc[0]) > 0.55 {
                        tl = tl.max(oc[3] + 0.005);
                    }
                }
            }
            tl
        };

        let cap_bot_limit = |sx0: f32, sx1: f32| -> f32 {
            let mut bl = 0.955f32;
            for &oc in page_caps {
                if oc == anchor_cap {
                    continue;
                }
                if oc[1] > cy1 {
                    let h_ov = oc[2].min(sx1) - oc[0].max(sx0);
                    if h_ov > 0.12 || (oc[2] - oc[0]) > 0.55 {
                        bl = bl.min(oc[1] - 0.005);
                    }
                }
            }
            bl
        };

        let side_vertical_bounds = |sx0: f32, sx1: f32| -> (f32, f32) {
            let mut y_top = 0.048f32;
            let mut y_bot = 0.958f32;
            for &oc in page_caps {
                if oc == anchor_cap {
                    continue;
                }
                let h_ov = oc[2].min(sx1) - oc[0].max(sx0);
                if h_ov > 0.10 || (oc[2] - oc[0]) > 0.55 {
                    if oc[3] <= cy0 + 0.02 {
                        y_top = y_top.max(oc[3] + 0.005);
                    } else if oc[1] >= cy0 + 0.05 {
                        y_bot = y_bot.min(oc[1] - 0.005);
                    }
                }
            }
            for &pw in &walls {
                let pw_w = (pw[2] - pw[0]).max(1e-4);
                let h_ov = pw[2].min(sx1) - pw[0].max(sx0);
                if h_ov / pw_w < 0.35 {
                    continue;
                }
                if pw[3] <= cy0 + 0.025 {
                    y_top = y_top.max(pw[3] + 0.004);
                } else if pw[1] >= cy0 + 0.04 {
                    y_bot = y_bot.min(pw[1] - 0.004);
                }
            }
            (y_top, y_bot)
        };

        // 1a. Right-side caption (above-right + left-of-caption + L-shaped inset union!)
        if cap_is_right {
            let mut cand_r_valid: Option<[f32; 4]> = None;
            let mut rx0 = 0.45f32.max(cx0 - 0.04);
            let rtl = cap_top_limit(rx0, 0.97);
            let max_left_pw = walls
                .iter()
                .filter(|pw| pw[2] <= cx0 + 0.015 && pw[1] < cy0 && pw[3] > rtl)
                .map(|pw| pw[2])
                .fold(None::<f32>, |acc, v| Some(acc.map_or(v, |a| a.max(v))));
            if let Some(ml) = max_left_pw {
                rx0 = rx0.max(ml + 0.005);
            }
            if cy0 - rtl >= 0.08 {
                let cand_r = self.trim_on_page(
                    pnum,
                    [rx0, rtl, 0.97, cy0 - 0.004],
                    &excl,
                    &walls,
                    Some(BandAnchor::Bottom),
                    0.075,
                );
                if self.is_valid_artwork(pnum, cand_r, 0.10, 0.045, &excl) {
                    cand_r_valid = cand_r;
                }
            }

            let mut cand_l_valid: Option<[f32; 4]> = None;
            let lx1 = 0.20f32.max(cx0 - 0.004);
            let (ly0, ly1) = side_vertical_bounds(0.03, lx1);
            if ly1 - ly0 >= 0.10 {
                let has_competing_cap_below = page_caps
                    .iter()
                    .any(|&oc| oc != anchor_cap && oc[1] > cy1 + 0.15);
                let band_max_gap = if has_competing_cap_below { 0.032 } else { 0.075 };
                let cand_l = self.trim_on_page(
                    pnum,
                    [0.03, ly0, lx1, ly1],
                    &excl,
                    &walls,
                    Some(BandAnchor::Band(cy0, cy1)),
                    band_max_gap,
                );
                if let Some(cl) = cand_l {
                    let v_near = cl[3].min(cy1 + 0.08) > cl[1].max(cy0 - 0.18);
                    if v_near && self.is_valid_artwork(pnum, Some(cl), 0.10, 0.05, &excl) {
                        cand_l_valid = Some(cl);
                    }
                }
            }

            if let (Some(cr), Some(cl)) = (cand_r_valid, cand_l_valid) {
                let has_competing_left_cap = page_caps.iter().any(|&oc| {
                    oc != anchor_cap
                        && oc[0] < cx0 - 0.05
                        && oc[3] >= cr[1].min(cl[1]) - 0.04
                        && oc[1] <= cr[3].max(cl[3]) + 0.08
                });
                let has_left_prose_beside = walls.iter().any(|&pw| {
                    pw[2] <= cx0 + 0.015
                        && (pw[3].min(cr[3].max(cy1)) - pw[1].max(cr[1])) > 0.04
                });
                let v_overlap_lr = cr[3].min(cl[3]) - cr[1].max(cl[1]);
                if !has_competing_left_cap && !has_left_prose_beside && v_overlap_lr > 0.05 {
                    return Some([
                        round5(cr[0].min(cl[0])),
                        round5(cr[1].min(cl[1])),
                        round5(cr[2].max(cl[2])),
                        round5(cr[3].max(cl[3])),
                    ]);
                }
            }
            if cand_r_valid.is_some() {
                return cand_r_valid;
            }
            if cand_l_valid.is_some() {
                return cand_l_valid;
            }
        }

        // 1b. Standard ABOVE caption
        let mut sx0 = 0.03f32;
        let mut sx1 = 0.97f32;
        let mut tl_full = cap_top_limit(sx0, sx1);
        if !is_centered_short_header && cx1 <= 0.72 && cx0 <= 0.35 {
            let avail_h = (cy0 - tl_full).max(0.05);
            let right_edge_thresh = 0.46f32.max(cx1 - 0.015);
            let right_prose_walls: Vec<[f32; 4]> = walls
                .iter()
                .copied()
                .filter(|pw| pw[0] >= right_edge_thresh && pw[1] < cy0 && pw[3] > tl_full)
                .collect();
            let right_prose_h: f32 = right_prose_walls
                .iter()
                .map(|pw| (pw[3].min(cy0) - pw[1].max(tl_full)).max(0.0))
                .sum();
            if right_prose_h > 0.35 * avail_h {
                let min_right_x0 = right_prose_walls
                    .iter()
                    .map(|pw| pw[0])
                    .fold(f32::INFINITY, f32::min);
                let sx1_cand = 0.75f32.min((cx1 + 0.03).max(0.51));
                sx1 = sx1_cand.min((cx1 + 0.004).max(min_right_x0 - 0.005));
                tl_full = cap_top_limit(sx0, sx1);
            }
        } else if !is_centered_short_header && cx0 >= 0.28 && cx1 >= 0.65 {
            let avail_h = (cy0 - tl_full).max(0.05);
            let left_edge_thresh = 0.54f32.min(cx0 + 0.015);
            let left_prose_walls: Vec<[f32; 4]> = walls
                .iter()
                .copied()
                .filter(|pw| pw[2] <= left_edge_thresh && pw[1] < cy0 && pw[3] > tl_full)
                .collect();
            let left_prose_h: f32 = left_prose_walls
                .iter()
                .map(|pw| (pw[3].min(cy0) - pw[1].max(tl_full)).max(0.0))
                .sum();
            if left_prose_h > 0.35 * avail_h {
                let max_left_x1 = left_prose_walls
                    .iter()
                    .map(|pw| pw[2])
                    .fold(f32::NEG_INFINITY, f32::max);
                sx0 = 0.03f32.max((cx0 - 0.004).min(max_left_x1 + 0.005));
                tl_full = cap_top_limit(sx0, sx1);
            }
        }

        if cap_is_left && cx1 <= 0.54 {
            if let Some(min_right_cap_x0) = page_caps
                .iter()
                .filter(|&&oc| oc != anchor_cap && oc[0] >= 0.48 && (oc[1] - cy0).abs() <= 0.15)
                .map(|oc| oc[0])
                .fold(None::<f32>, |acc, v| Some(acc.map_or(v, |a| a.min(v))))
            {
                sx1 = sx1.min(min_right_cap_x0 - 0.005);
                tl_full = cap_top_limit(sx0, sx1);
            }
        } else if cap_is_right && cx0 >= 0.48 {
            if let Some(max_left_cap_x1) = page_caps
                .iter()
                .filter(|&&oc| oc != anchor_cap && oc[2] <= 0.54 && (oc[1] - cy0).abs() <= 0.15)
                .map(|oc| oc[2])
                .fold(None::<f32>, |acc, v| Some(acc.map_or(v, |a| a.max(v))))
            {
                sx0 = sx0.max(max_left_cap_x1 + 0.005);
                tl_full = cap_top_limit(sx0, sx1);
            }
        }

        if cy0 - tl_full >= 0.06 {
            let cand_m = self.trim_on_page(
                pnum,
                [sx0, tl_full, sx1, cy0 - 0.004],
                &excl,
                &walls,
                Some(BandAnchor::Bottom),
                0.075,
            );
            let is_single_col = (sx1 - sx0) <= 0.56;
            let min_h_ab = if is_single_col { 0.065 } else { 0.08 };
            let min_a_ab = if is_single_col { 0.020 } else { 0.04 };
            if self.is_valid_artwork(pnum, cand_m, min_h_ab, min_a_ab, &excl) {
                return cand_m;
            }
        }

        // 1c. Left-side caption -> side graphic to its RIGHT
        if cap_is_left {
            let rx0 = 0.80f32.min(cx1 + 0.004);
            let (ry0, ry1) = side_vertical_bounds(rx0, 0.97);
            if ry1 - ry0 >= 0.10 {
                let has_competing_cap_below = page_caps
                    .iter()
                    .any(|&oc| oc != anchor_cap && oc[1] > cy1 + 0.15);
                let band_max_gap = if has_competing_cap_below { 0.032 } else { 0.075 };
                let cand_br = self.trim_on_page(
                    pnum,
                    [rx0, ry0, 0.97, ry1],
                    &excl,
                    &walls,
                    Some(BandAnchor::Band(cy0, cy1)),
                    band_max_gap,
                );
                if let Some(cbr) = cand_br {
                    let v_near = cbr[3].min(cy1 + 0.08) > cbr[1].max(cy0 - 0.18);
                    if v_near && self.is_valid_artwork(pnum, Some(cbr), 0.10, 0.05, &excl) {
                        return Some(cbr);
                    }
                }
            }
        }

        // 1d. Optional: graphic directly BELOW caption
        if allow_below {
            let bl = cap_bot_limit(0.03, 0.97);
            if bl - cy1 >= 0.10 {
                let bx0 = if cap_is_right {
                    0.45f32.max(cx0 - 0.04)
                } else {
                    0.03
                };
                let bx1 = if cap_is_left && walls.iter().any(|pw| pw[0] >= 0.46 && pw[1] >= cy1) {
                    0.55f32.min(cx1 + 0.04)
                } else {
                    0.97
                };
                let cand_b = self.trim_on_page(
                    pnum,
                    [bx0, cy1 + 0.005, bx1, bl],
                    &excl,
                    &walls,
                    Some(BandAnchor::Top),
                    0.075,
                );
                if let Some(cb) = cand_b {
                    let stolen = page_caps.iter().any(|&oc| {
                        oc != anchor_cap
                            && oc[1] > cy1
                            && (oc[1] - cb[3]).abs() < 0.05
                            && (cb[1] - cy1) > 0.06
                    });
                    if !stolen && self.is_valid_artwork(pnum, Some(cb), 0.10, 0.05, &excl) {
                        return Some(cb);
                    }
                }
            }
        }

        None
    }

    fn locate_figure_graphic_bbox(
        &self,
        caption_page_num: usize,
        cap_bbox: [f32; 4],
        graphic_hint: Option<(usize, [f32; 4])>,
        allow_next_page_jump: bool,
    ) -> Option<(usize, [f32; 4])> {
        let all_page_captions = self
            .caps_by_page_all
            .get(&caption_page_num)
            .map(Vec::as_slice)
            .unwrap_or(&[]);

        // Priority 1: Explicit header-only graphic-page hint
        if let Some((hp, hbox)) = graphic_hint {
            if hp >= 1 && hp <= self.max_page {
                let mut h_caps = self
                    .caps_by_page_all
                    .get(&hp)
                    .cloned()
                    .unwrap_or_default();
                h_caps.push(hbox);
                if let Some(res_hint) = self.search_same_page(hp, hbox, &h_caps, true) {
                    return Some((hp, res_hint));
                }
                let h_excl = self.exclude_rects(hp, &[hbox], &[]);
                let h_walls = self.prose_walls(hp);
                let h_trim = self.trim_on_page(
                    hp,
                    [0.02, 0.04, 0.98, 0.96],
                    &h_excl,
                    &h_walls,
                    None,
                    0.075,
                );
                if self.is_valid_artwork(hp, h_trim, 0.10, 0.08, &h_excl) {
                    return Some((hp, h_trim.unwrap()));
                }
            }
        }

        // Priority 2: Same-page standard + side-caption layouts
        if let Some(same_res) =
            self.search_same_page(caption_page_num, cap_bbox, all_page_captions, false)
        {
            return Some((caption_page_num, same_res));
        }

        // Priority 3: Adjacent low-prose graphic page (P-1 first, P+1 if allowed)
        let mut adj_candidates = Vec::new();
        if caption_page_num > 1 {
            adj_candidates.push(caption_page_num - 1);
        }
        if allow_next_page_jump && caption_page_num < self.max_page {
            adj_candidates.push(caption_page_num + 1);
        }

        for adj_pnum in adj_candidates {
            if !self.pages_by_num.contains_key(&adj_pnum) {
                continue;
            }
            let adj_ref = self.ref_chars(adj_pnum);
            if adj_ref >= 200 {
                continue;
            }
            let adj_has_own_caps = self
                .caps_by_page_all
                .get(&adj_pnum)
                .is_some_and(|v| !v.is_empty());
            if adj_has_own_caps {
                continue;
            }
            if self.has_reporting_summary(adj_pnum) {
                continue;
            }
            let adj_prose = self.prose_chars(adj_pnum);
            let adj_total_text = adj_prose + adj_ref;
            let is_prev_top_overflow = adj_pnum + 1 == caption_page_num
                && cap_bbox[1] <= 0.35
                && adj_prose < 1300;
            let is_next_facing_overflow = adj_pnum == caption_page_num + 1
                && adj_prose < 1300
                && self.page_has_strong_artwork(adj_pnum);
            if adj_total_text >= 300 && !is_prev_top_overflow && !is_next_facing_overflow {
                continue;
            }
            let adj_excl = self.exclude_rects(adj_pnum, &[], &[]);
            let adj_walls = self.prose_walls(adj_pnum);
            let adj_top_y = if adj_total_text < 300 { 0.015 } else { 0.035 };
            let anchor = if adj_walls.is_empty() {
                None
            } else {
                Some(BandAnchor::Top)
            };
            let adj_trim = self.trim_on_page(
                adj_pnum,
                [0.015, adj_top_y, 0.985, 0.96],
                &adj_excl,
                &adj_walls,
                anchor,
                0.075,
            );
            let min_h_adj = if adj_total_text >= 300 { 0.32 } else { 0.15 };
            let min_a_adj = if adj_total_text >= 300 { 0.25 } else { 0.14 };
            if self.is_valid_artwork(adj_pnum, adj_trim, min_h_adj, min_a_adj, &adj_excl) {
                return Some((adj_pnum, adj_trim.unwrap()));
            }
        }

        // Priority 4: Same-page graphic BELOW caption
        if let Some(below_res) =
            self.search_same_page(caption_page_num, cap_bbox, all_page_captions, true)
        {
            return Some((caption_page_num, below_res));
        }

        None
    }
}

struct RawCaption {
    id: String,
    kind: String,
    number: String,
    page: usize,
    header_only: bool,
    caption: String,
    caption_bbox: [f32; 4],
    graphic_hint: Option<(usize, [f32; 4])>,
}

/// Detect all main, Extended Data, and Supplementary figures with clean captions,
/// artwork bboxes, and `caption`/`figure_text` roles marked in `blocks_by_page`.
pub fn detect_figures(
    pages: &[InputPage],
    blocks_by_page: &mut BTreeMap<usize, Vec<TextBlock>>,
    median_body_size: f32,
    is_supplement_doc: bool,
) -> Vec<DetectedFigure> {
    detect_figures_with_renderer(
        pages,
        blocks_by_page,
        median_body_size,
        is_supplement_doc,
        None,
    )
}

/// Detect all main, Extended Data, and Supplementary figures with optional 96-DPI pixel
/// whitespace trimming and real-ink artwork verification.
pub fn detect_figures_with_renderer(
    pages: &[InputPage],
    blocks_by_page: &mut BTreeMap<usize, Vec<TextBlock>>,
    median_body_size: f32,
    is_supplement_doc: bool,
    render_crop: Option<RenderCropFn<'_>>,
) -> Vec<DetectedFigure> {
    let pages_by_num: BTreeMap<usize, &InputPage> = pages.iter().map(|p| (p.page, p)).collect();
    let max_page = pages_by_num
        .keys()
        .copied()
        .chain(blocks_by_page.keys().copied())
        .max()
        .unwrap_or(0);

    // Step 1: Discover genuine captions & standalone graphic-page headers
    let mut raw_captions: Vec<RawCaption> = Vec::new();
    let page_nums: Vec<usize> = blocks_by_page.keys().copied().collect();

    for pnum in page_nums {
        let n_blks = blocks_by_page[&pnum].len();
        for idx in 0..n_blks {
            if blocks_by_page[&pnum][idx].role == "caption" {
                continue;
            }
            let parsed =
                is_true_caption_block(&blocks_by_page[&pnum][idx], median_body_size, is_supplement_doc);
            let Some((kind, num, is_header_only)) = parsed else {
                continue;
            };
            let cid = make_canonical_figure_id(&kind, &num);

            if is_header_only
                && !header_has_caption_body_below(
                    &blocks_by_page[&pnum][idx],
                    idx,
                    &blocks_by_page[&pnum],
                    median_body_size,
                    is_supplement_doc,
                )
            {
                let blk = &mut blocks_by_page.get_mut(&pnum).unwrap()[idx];
                blk.role = "caption".to_string();
                raw_captions.push(RawCaption {
                    id: cid,
                    kind,
                    number: num,
                    page: pnum,
                    header_only: true,
                    caption: blk.text.trim().to_string(),
                    caption_bbox: blk.bbox,
                    graphic_hint: None,
                });
                continue;
            }

            let (full_cap, cap_bbox) = collect_full_caption(
                pnum,
                idx,
                blocks_by_page,
                median_body_size,
                is_supplement_doc,
            );
            raw_captions.push(RawCaption {
                id: cid,
                kind,
                number: num,
                page: pnum,
                header_only: false,
                caption: full_cap,
                caption_bbox: cap_bbox,
                graphic_hint: None,
            });
        }
    }

    // Step 2: Deduplicate same figure ID while preserving cross-page `header_only` graphic hints
    let mut by_id: HashMap<String, RawCaption> = HashMap::new();
    let mut header_hints: HashMap<String, (usize, [f32; 4])> = HashMap::new();
    let mut order: Vec<String> = Vec::new();

    for rc in raw_captions {
        let cid = rc.id.clone();
        if rc.header_only {
            header_hints
                .entry(cid.clone())
                .or_insert((rc.page, rc.caption_bbox));
        }
        if let Some(prev) = by_id.get(&cid) {
            let replace = (prev.header_only && !rc.header_only)
                || (!rc.header_only && rc.caption.len() > prev.caption.len());
            if replace {
                by_id.insert(cid, rc);
            }
        } else {
            order.push(cid.clone());
            by_id.insert(cid, rc);
        }
    }

    for cid in &order {
        if let Some(&(hp, hbox)) = header_hints.get(cid) {
            if let Some(rc) = by_id.get_mut(cid) {
                if hp != rc.page {
                    rc.graphic_hint = Some((hp, hbox));
                }
            }
        }
    }

    let mut caps_by_page: BTreeMap<usize, Vec<[f32; 4]>> = BTreeMap::new();
    for cid in &order {
        let rc = &by_id[cid];
        caps_by_page
            .entry(rc.page)
            .or_default()
            .push(rc.caption_bbox);
    }

    // Precompute normalized objects, image rects, and template chrome
    let mut objs_by_page: BTreeMap<usize, Vec<(bool, [f32; 4])>> = BTreeMap::new();
    let mut imgs_by_page: BTreeMap<usize, Vec<[f32; 4]>> = BTreeMap::new();
    for (&pnum, page) in &pages_by_num {
        let objs = page_normalized_objects(page);
        let imgs = page_image_rects(&objs);
        objs_by_page.insert(pnum, objs);
        imgs_by_page.insert(pnum, imgs);
    }
    let chrome_by_page = detect_template_chrome_by_page(&objs_by_page);

    // Step 3 (Pass 1): Locate figure graphic bboxes
    let mut claimed_by_page: BTreeMap<usize, Vec<[f32; 4]>> = BTreeMap::new();
    let mut located: HashMap<String, Option<(usize, [f32; 4])>> = HashMap::new();

    for cid in &order {
        let rc = &by_id[cid];
        let has_earlier_unmatched = located.values().any(|v| v.is_none());
        let ctx = LocateCtx {
            pages_by_num: &pages_by_num,
            objs_by_page: &objs_by_page,
            imgs_by_page: &imgs_by_page,
            chrome_by_page: &chrome_by_page,
            blocks_by_page,
            caps_by_page_all: &caps_by_page,
            claimed_by_page: &claimed_by_page,
            median_body_size,
            max_page,
            render_crop,
        };
        let res = ctx.locate_figure_graphic_bbox(
            rc.page,
            rc.caption_bbox,
            rc.graphic_hint,
            !has_earlier_unmatched,
        );
        if let Some((fp, fb)) = res {
            claimed_by_page.entry(fp).or_default().push(fb);
        }
        located.insert(cid.clone(), res);
    }

    // Step 3b (Pass 2): Manuscript-end figure-stack matching for unmatched captions
    let unmatched_cids: Vec<String> = order
        .iter()
        .filter(|cid| located.get(*cid).and_then(|v| *v).is_none())
        .cloned()
        .collect();
    if !unmatched_cids.is_empty() {
        let earliest_cap_page = unmatched_cids
            .iter()
            .map(|cid| by_id[cid].page)
            .min()
            .unwrap_or(1);
        let mut candidate_stack_pages: Vec<(usize, [f32; 4])> = Vec::new();
        {
            let ctx = LocateCtx {
                pages_by_num: &pages_by_num,
                objs_by_page: &objs_by_page,
                imgs_by_page: &imgs_by_page,
                chrome_by_page: &chrome_by_page,
                blocks_by_page,
                caps_by_page_all: &caps_by_page,
                claimed_by_page: &claimed_by_page,
                median_body_size,
                max_page,
                render_crop,
            };
            for (&pnum, _) in &pages_by_num {
                if claimed_by_page.get(&pnum).is_some_and(|v| !v.is_empty()) {
                    continue;
                }
                if caps_by_page.get(&pnum).is_some_and(|v| !v.is_empty()) {
                    continue;
                }
                let p_ref = ctx.ref_chars(pnum);
                if p_ref >= 200 || ctx.prose_chars(pnum) + p_ref >= 300 {
                    continue;
                }
                if ctx.has_reporting_summary(pnum) {
                    continue;
                }
                let excl = ctx.exclude_rects(pnum, &[], &[]);
                let walls = ctx.prose_walls(pnum);
                if let Some(trim) = ctx.trim_on_page(
                    pnum,
                    [0.015, 0.015, 0.985, 0.965],
                    &excl,
                    &walls,
                    None,
                    0.075,
                ) {
                    if (trim[2] - trim[0]) * (trim[3] - trim[1]) >= 0.10
                        && ctx.is_valid_artwork(pnum, Some(trim), 0.06, 0.10, &excl)
                    {
                        candidate_stack_pages.push((pnum, trim));
                    }
                }
            }
        }

        let after_stack: Vec<(usize, [f32; 4])> = candidate_stack_pages
            .iter()
            .copied()
            .filter(|&(p, _)| p >= earliest_cap_page)
            .collect();
        let pool = if after_stack.len() >= unmatched_cids.len() {
            after_stack
        } else {
            candidate_stack_pages
        };
        let mut used_stack_pages: HashSet<usize> = HashSet::new();

        // Bracketed assignment
        for (idx_ord, cid) in order.iter().enumerate() {
            if located.get(cid).and_then(|v| *v).is_some() {
                continue;
            }
            let prev_p = (0..idx_ord)
                .rev()
                .find_map(|k| located.get(&order[k]).and_then(|v| *v).map(|(p, _)| p));
            let next_p = ((idx_ord + 1)..order.len())
                .find_map(|k| located.get(&order[k]).and_then(|v| *v).map(|(p, _)| p));
            if let (Some(pp), Some(np)) = (prev_p, next_p) {
                if pp < np {
                    for &(sp, sbox) in &pool {
                        if !used_stack_pages.contains(&sp) && sp > pp && sp < np {
                            located.insert(cid.clone(), Some((sp, sbox)));
                            used_stack_pages.insert(sp);
                            claimed_by_page.entry(sp).or_default().push(sbox);
                            break;
                        }
                    }
                }
            }
        }

        // Sequential assignment for remaining unmatched figures
        let rem_pool: Vec<(usize, [f32; 4])> = pool
            .into_iter()
            .filter(|(p, _)| !used_stack_pages.contains(p))
            .collect();
        let mut rem_iter = rem_pool.into_iter();
        for cid in &order {
            if located.get(cid).and_then(|v| *v).is_some() {
                continue;
            }
            if let Some((sp, sbox)) = rem_iter.next() {
                located.insert(cid.clone(), Some((sp, sbox)));
                used_stack_pages.insert(sp);
                claimed_by_page.entry(sp).or_default().push(sbox);
            }
        }
    }

    // Step 4: Finalize DetectedFigure list & mark text inside figure boxes as `figure_text`
    let mut detected = Vec::with_capacity(order.len());
    for cid in &order {
        let rc = &by_id[cid];
        let cap_page = rc.page;
        let cap_bbox = rc.caption_bbox;
        let (fig_page, fig_bbox) = located.get(cid).and_then(|v| *v).unwrap_or_else(|| {
            let cy0 = cap_bbox[1];
            (
                cap_page,
                [
                    0.06,
                    (cy0 - 0.45).max(0.05),
                    0.94,
                    (cy0 - 0.01).max(0.12),
                ],
            )
        });

        if let Some(pblocks) = blocks_by_page.get_mut(&fig_page) {
            for tb in pblocks.iter_mut() {
                if matches!(tb.role.as_str(), "caption" | "header_footer" | "reference") {
                    continue;
                }
                let cx = 0.5 * (tb.bbox[0] + tb.bbox[2]);
                let cy = 0.5 * (tb.bbox[1] + tb.bbox[3]);
                if cx >= fig_bbox[0] - 0.01
                    && cx <= fig_bbox[2] + 0.01
                    && cy >= fig_bbox[1] - 0.01
                    && cy <= fig_bbox[3] + 0.01
                {
                    tb.role = "figure_text".to_string();
                }
            }
        }

        let (title, expected_panels, subcaptions) = parse_caption_panels(&rc.caption);
        detected.push(DetectedFigure {
            id: cid.clone(),
            kind: rc.kind.clone(),
            number: rc.number.clone(),
            label: make_display_label(&rc.kind, &rc.number),
            page: fig_page,
            caption_page: cap_page,
            bbox: fig_bbox,
            caption_bbox: [
                round5(cap_bbox[0]),
                round5(cap_bbox[1]),
                round5(cap_bbox[2]),
                round5(cap_bbox[3]),
            ],
            title,
            caption: rc.caption.clone(),
            expected_panels,
            subcaptions,
        });
    }

    detected
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text_layout::{InputObject, InputWord, extract_page_blocks};

    #[test]
    fn test_canonical_ids_and_labels() {
        assert_eq!(make_canonical_figure_id("main", "2"), "fig_2");
        assert_eq!(make_canonical_figure_id("extended", "3"), "ext_fig_3");
        assert_eq!(make_canonical_figure_id("supplementary", "S4"), "supp_fig_4");
        assert_eq!(make_display_label("supplementary", "S4"), "Supplementary Fig. 4");
    }

    #[test]
    fn test_parse_caption_panels_styles() {
        // Nature lowercase with range
        let (title, panels, subs) = parse_caption_panels(
            "Fig. 1 | Lineage dynamics in embryogenesis. a, Schematic overview of lineage tracing. b–d, Representative confocal images across stages. e, Quantification of clone size.",
        );
        assert_eq!(title, "Lineage dynamics in embryogenesis");
        assert_eq!(panels, vec!["a", "b", "c", "d", "e"]);
        assert!(subs["a"].contains("Schematic overview"));
        assert!(subs["c"].contains("confocal images"));

        // Science / eLife parenthesized with word range and prime
        let (_, panels2, _) = parse_caption_panels(
            "Figure 2. Cardiac morphogenesis. (A to C′) Whole-mount imaging. (D) Bar plot of cell counts.",
        );
        assert_eq!(panels2, vec!["A", "B", "C", "D"]);

        // Single closing paren style
        let (_, panels3, _) = parse_caption_panels(
            "Figure 3. Knockout validation. A) Schematic of CRISPR targeting. B) Western blot quantification.",
        );
        assert_eq!(panels3, vec!["A", "B"]);
    }

    #[test]
    fn test_detect_figures_same_page_and_prev_page() {
        let p1 = InputPage {
            page: 1,
            width: 612.0,
            height: 792.0,
            words: vec![
                InputWord {
                    text: "A".to_string(),
                    bbox: [0.10, 0.12, 0.12, 0.14],
                    char_x: vec![],
                    font_size: 11.0,
                    font_name: "Helvetica-Bold".to_string(),
                    is_bold: true,
                    is_italic: false,
                    line_idx: 0,
                },
                InputWord {
                    text: "Fig.".to_string(),
                    bbox: [0.08, 0.52, 0.12, 0.535],
                    char_x: vec![],
                    font_size: 8.0,
                    font_name: "Helvetica-Bold".to_string(),
                    is_bold: true,
                    is_italic: false,
                    line_idx: 1,
                },
                InputWord {
                    text: "1 |".to_string(),
                    bbox: [0.13, 0.52, 0.16, 0.535],
                    char_x: vec![],
                    font_size: 8.0,
                    font_name: "Helvetica-Bold".to_string(),
                    is_bold: true,
                    is_italic: false,
                    line_idx: 1,
                },
                InputWord {
                    text: "Expression atlas. (A) Overview plot. (B) Quantification.".to_string(),
                    bbox: [0.17, 0.52, 0.85, 0.535],
                    char_x: vec![],
                    font_size: 8.0,
                    font_name: "Helvetica".to_string(),
                    is_bold: false,
                    is_italic: false,
                    line_idx: 1,
                },
            ],
            objects: vec![InputObject {
                is_image: true,
                bbox: [0.08, 0.10, 0.90, 0.48],
            }],
            links: vec![],
        };

        let pages = vec![p1];
        let (mut blocks, med) = extract_page_blocks(&pages);
        let figs = detect_figures(&pages, &mut blocks, med, false);
        assert_eq!(figs.len(), 1);
        assert_eq!(figs[0].id, "fig_1");
        assert_eq!(figs[0].page, 1);
        assert_eq!(figs[0].expected_panels, vec!["A", "B"]);
        assert!(figs[0].bbox[1] <= 0.11 && figs[0].bbox[3] >= 0.47);
        // Panel label "A" inside figure bbox should be tagged figure_text
        assert!(
            blocks[&1]
                .iter()
                .any(|b| b.text.trim() == "A" && b.role == "figure_text")
        );
    }

    #[test]
    fn test_multipage_split_caption_and_prev_page_figure() {
        let p1 = InputPage {
            page: 1,
            width: 612.0,
            height: 792.0,
            words: vec![InputWord {
                text: "A".to_string(),
                bbox: [0.10, 0.12, 0.12, 0.14],
                char_x: vec![],
                font_size: 11.0,
                font_name: "Helvetica-Bold".to_string(),
                is_bold: true,
                is_italic: false,
                line_idx: 0,
            }],
            objects: vec![InputObject {
                is_image: true,
                bbox: [0.06, 0.08, 0.94, 0.88],
            }],
            links: vec![],
        };
        let p2 = InputPage {
            page: 2,
            width: 612.0,
            height: 792.0,
            words: vec![
                InputWord {
                    text: "Figure 1. Full page analysis. (A) Initial developmental stage overview across embryos.".to_string(),
                    bbox: [0.08, 0.10, 0.88, 0.12],
                    char_x: vec![],
                    font_size: 8.0,
                    font_name: "Helvetica-Bold".to_string(),
                    is_bold: true,
                    is_italic: false,
                    line_idx: 0,
                },
                InputWord {
                    text: "(legend continued on next page)".to_string(),
                    bbox: [0.08, 0.135, 0.35, 0.15],
                    char_x: vec![],
                    font_size: 8.0,
                    font_name: "Helvetica".to_string(),
                    is_bold: false,
                    is_italic: true,
                    line_idx: 1,
                },
            ],
            objects: vec![],
            links: vec![],
        };
        let p3 = InputPage {
            page: 3,
            width: 612.0,
            height: 792.0,
            words: vec![InputWord {
                text: "(B) Quantitative comparison of wild-type and mutant clones across replicate cohorts.".to_string(),
                bbox: [0.08, 0.80, 0.88, 0.82],
                char_x: vec![],
                font_size: 8.0,
                font_name: "Helvetica".to_string(),
                is_bold: false,
                is_italic: false,
                line_idx: 0,
            }],
            objects: vec![],
            links: vec![],
        };

        let pages = vec![p1, p2, p3];
        let (mut blocks, _) = extract_page_blocks(&pages);
        let figs = detect_figures(&pages, &mut blocks, 9.5, false);
        assert_eq!(figs.len(), 1);
        assert_eq!(figs[0].page, 1); // Graphic found on previous low-prose page 1
        assert_eq!(figs[0].caption_page, 2);
        assert_eq!(figs[0].expected_panels, vec!["A", "B"]);
        assert!(figs[0].caption.contains("Quantitative comparison"));
    }

    #[test]
    fn test_wrapped_fig_mention_stays_inside_caption_no_fake_fig() {
        let p = InputPage {
            page: 1,
            width: 612.0,
            height: 792.0,
            words: vec![
                InputWord {
                    text: "Figure 4 | Clonal architecture across hematopoietic lineages. Abbreviations as".to_string(),
                    bbox: [0.08, 0.65, 0.90, 0.665],
                    char_x: vec![],
                    font_size: 8.0,
                    font_name: "Helvetica-Bold".to_string(),
                    is_bold: true,
                    is_italic: false,
                    line_idx: 0,
                },
                InputWord {
                    text: "Fig. 1. b, Distribution of barcoded clones across niches. See also".to_string(),
                    bbox: [0.08, 0.668, 0.88, 0.683],
                    char_x: vec![],
                    font_size: 8.0,
                    font_name: "Helvetica".to_string(),
                    is_bold: false,
                    is_italic: false,
                    line_idx: 1,
                },
                InputWord {
                    text: "Supplementary Figure 12. (d) Quantification of lineage bias across replicates.".to_string(),
                    bbox: [0.08, 0.686, 0.89, 0.701],
                    char_x: vec![],
                    font_size: 8.0,
                    font_name: "Helvetica".to_string(),
                    is_bold: false,
                    is_italic: false,
                    line_idx: 2,
                },
            ],
            objects: vec![InputObject {
                is_image: true,
                bbox: [0.08, 0.10, 0.90, 0.60],
            }],
            links: vec![],
        };

        let pages = vec![p];
        let (mut blocks, _) = extract_page_blocks(&pages);
        let figs = detect_figures(&pages, &mut blocks, 9.5, false);
        assert_eq!(
            figs.len(),
            1,
            "wrapped Fig. 1 / Supplementary Figure 12 mentions must not spawn fake figures: {:?}",
            figs.iter().map(|f| &f.id).collect::<Vec<_>>()
        );
        assert_eq!(figs[0].id, "fig_4");
        assert!(figs[0].caption.contains("Fig. 1. b, Distribution"));
        assert!(figs[0].caption.contains("Supplementary Figure 12. (d)"));

        // Direct checks on is_true_caption_block guards
        let fake_panel_b = TextBlock {
            text: "Fig. 1. b, Distribution of clones across progenitors.".to_string(),
            font_size: 8.0,
            first_span_bold: false,
            role: "body".to_string(),
            ..Default::default()
        };
        assert!(is_true_caption_block(&fake_panel_b, 9.5, false).is_none());

        let fake_panel_d = TextBlock {
            text: "Supplementary Figure 12. (d) Validation of clonal clusters.".to_string(),
            font_size: 8.0,
            first_span_bold: false,
            role: "body".to_string(),
            ..Default::default()
        };
        assert!(is_true_caption_block(&fake_panel_d, 9.5, false).is_none());

        let fake_nonbold_verb = TextBlock {
            text: "Fig. 1. shows differential gene expression across all samples.".to_string(),
            font_size: 8.0,
            first_span_bold: false,
            role: "body".to_string(),
            ..Default::default()
        };
        assert!(is_true_caption_block(&fake_nonbold_verb, 9.5, false).is_none());

        let real_bold_panel_a = TextBlock {
            text: "Fig. 1. a, UMAP projection of single-cell transcriptomes.".to_string(),
            font_size: 8.0,
            first_span_bold: true,
            role: "body".to_string(),
            ..Default::default()
        };
        assert!(is_true_caption_block(&real_bold_panel_a, 9.5, false).is_some());
    }

    #[test]
    fn test_parse_caption_panels_backtracking_and_ties() {
        // Backtracking off hyphenated words like "t-SNE" after "b,"
        let (_, panels1, _) = parse_caption_panels(
            "Fig. 3 | Developmental trajectories. a, Overview of workflow. b, t-SNE visualization of embryonic cells. c, Lineage frequencies.",
        );
        assert_eq!(panels1, vec!["a", "b", "c"]);

        // Backtracking off hyphenated words after range "a–e,"
        let (_, panels2, _) = parse_caption_panels(
            "Fig. 2 | Global atlas. a–e, t-SNE projections across five stages. f, Summary bar plot.",
        );
        assert_eq!(panels2, vec!["a", "b", "c", "d", "e", "f"]);

        // Non-before_ok word ending before ", b," or ", (b)" must not swallow panel markers
        let (_, panels3, _) = parse_caption_panels(
            "Fig. 3 | Germ layer fates. (a) Differentiation toward endoderm, (b) Mesoderm specification, (c) Ectoderm trajectories.",
        );
        assert_eq!(panels3, vec!["a", "b", "c"]);
        let (_, panels3b, _) = parse_caption_panels(
            "Fig. 3 | Germ layer fates. a, Differentiation toward endoderm, b, Mesoderm specification. b, Detailed mesoderm quantification. c, Ectoderm trajectories.",
        );
        assert_eq!(panels3b, vec!["a", "b", "c"]);

        // Close-paren anchored scan after "enhancers and A)"
        let (_, panels4, _) = parse_caption_panels(
            "Figure 4. Enhancer accessibility. Chromatin state at enhancers and A) Pie charts of peak annotations. B) Bar plots of fold enrichment.",
        );
        assert_eq!(panels4, vec!["A", "B"]);

        // Strict-`>` tie-breaking: first candidate (bare lowercase) wins over equal-score bare uppercase
        let (_, panels5, _) = parse_caption_panels(
            "Fig. 1 | Comparison. a, Lowercase panel one. b, Lowercase panel two. A, Uppercase one. B, Uppercase two.",
        );
        assert_eq!(panels5, vec!["a", "b"]);
    }

    #[test]
    fn test_trim_whitespace_bbox_and_exclude_rects() {
        let w = 200u32;
        let h = 200u32;
        let mut rgb = vec![255u8; (w * h * 3) as usize];

        // Paint dark artwork rectangle at pixel coords x=50..150, y=40..120
        // Inside search bbox [0.10, 0.10, 0.90, 0.90] (rw=0.80, rh=0.80):
        // normalized artwork = [0.30, 0.26, 0.70, 0.58]
        for y in 40..120usize {
            for x in 50..150usize {
                let idx = (y * w as usize + x) * 3;
                rgb[idx] = 20;
                rgb[idx + 1] = 30;
                rgb[idx + 2] = 40;
            }
        }
        // Paint dark excluded caption bar at pixel coords x=10..190, y=160..190
        // normalized = [0.14, 0.74, 0.86, 0.86]
        for y in 160..190usize {
            for x in 10..190usize {
                let idx = (y * w as usize + x) * 3;
                rgb[idx] = 10;
                rgb[idx + 1] = 10;
                rgb[idx + 2] = 10;
            }
        }

        let render_fn = move |_page: usize, _bbox: [f32; 4], _dpi: f32| -> Option<(u32, u32, Vec<u8>)> {
            Some((w, h, rgb.clone()))
        };

        let search_bbox = [0.10, 0.10, 0.90, 0.90];
        let excl_caption = [[0.14, 0.74, 0.86, 0.86]];
        let trimmed = trim_whitespace_bbox(1, search_bbox, &excl_caption, &render_fn);

        // Expected with 4px pad: px0=46 -> 0.284, py0=36 -> 0.244, px1=154 -> 0.716, py1=124 -> 0.596
        assert!((trimmed[0] - 0.284).abs() < 0.01, "x0={}", trimmed[0]);
        assert!((trimmed[1] - 0.244).abs() < 0.01, "y0={}", trimmed[1]);
        assert!((trimmed[2] - 0.716).abs() < 0.01, "x1={}", trimmed[2]);
        assert!((trimmed[3] - 0.596).abs() < 0.01, "y1={}", trimmed[3]);
        assert!(
            trimmed[3] < 0.65,
            "excluded caption bar at y=0.74..0.86 must not expand trimmed bbox: {:?}",
            trimmed
        );

        assert!(
            has_real_artwork_ink(1, search_bbox, &excl_caption, &render_fn),
            "unmasked artwork block should pass real-ink verification"
        );
        let excl_both = [[0.14, 0.74, 0.86, 0.86], [0.30, 0.26, 0.70, 0.58]];
        assert!(
            !has_real_artwork_ink(1, search_bbox, &excl_both, &render_fn),
            "fully masked region must fail real-ink verification"
        );
    }

    #[test]
    #[ignore = "real-PDF figure/caption/panel verification (set ITERLIT_TEST_PDFS_DIR or populate local pdfs/)"]
    fn verify_real_pdfs_figures_and_panels() {
        use crate::pipeline::raw_page_to_input_page;
        use lit_pdf::PdfEngine;
        use std::path::{Path, PathBuf};

        let ws_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
        let bin_dir = ws_root.join("bin");
        let pdfs_dir = std::env::var_os("ITERLIT_TEST_PDFS_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| ws_root.join("pdfs"));
        assert!(pdfs_dir.is_dir(), "pdfs dir missing: {}", pdfs_dir.display());
        let pdf_engine = PdfEngine::new(Some(&bin_dir)).expect("init PdfEngine");

        let analyze_pdf = |fname: &str| -> Vec<DetectedFigure> {
            let path = pdfs_dir.join(fname);
            assert!(path.is_file(), "missing PDF: {}", path.display());
            let (_meta, raw_pages) = pdf_engine
                .extract_all_pages_data(&path, true)
                .unwrap_or_else(|e| panic!("extract_all_pages_data failed for {fname}: {e}"));
            let pages: Vec<InputPage> = raw_pages.iter().map(raw_page_to_input_page).collect();
            let (mut blocks, med) = extract_page_blocks(&pages);
            detect_figures(&pages, &mut blocks, med, false)
        };

        let targets = [
            "Rodriguez_Fraticelli_2018_Clonal_analysis_of_lineage_fate_in_native.pdf",
            "Pijuan_Sala_2019_A_single_cell_molecular_map_of_mouse.pdf",
            "Chan_2019_Molecular_recording_of_mammalian_embryogenesis.pdf",
            "Alemany_2018_Whole_organism_clone_tracing_using_single_cell.pdf",
            "Cao_2019_The_single_cell_transcriptional_landscape_of.pdf",
            "Colgan_2026_Comprehensive_lineage_tracing_maps_the.pdf",
            "Spanjaard_2018_Simultaneous_lineage_tracing_and_cell_type.pdf",
            "Schule_2023_Eomes_restricts_Brachyury_functions_at_the.pdf",
        ];

        println!(
            "\n{:<36} | {:<10} | {:>3} | {:>3} | {:>4} | {}",
            "Paper", "FigID", "Pg", "CPg", "CLen", "ExpectedPanels"
        );
        println!("{}", "-".repeat(100));

        let mut results: HashMap<&str, Vec<DetectedFigure>> = HashMap::new();
        for fname in targets {
            let figs = analyze_pdf(fname);
            let short = fname.split('_').take(2).collect::<Vec<_>>().join("_");
            for f in &figs {
                println!(
                    "{:<36} | {:<10} | {:>3} | {:>3} | {:>4} | {:?}",
                    short,
                    f.id,
                    f.page,
                    f.caption_page,
                    f.caption.chars().count(),
                    f.expected_panels
                );
            }
            results.insert(fname, figs);
        }

        let find_fig = |fname: &str, id: &str| -> &DetectedFigure {
            results[fname]
                .iter()
                .find(|f| f.id == id)
                .unwrap_or_else(|| panic!("missing {id} in {fname}"))
        };

        // 1. Rodriguez_Fraticelli_2018
        let rf = "Rodriguez_Fraticelli_2018_Clonal_analysis_of_lineage_fate_in_native.pdf";
        let rf1 = find_fig(rf, "fig_1");
        assert_eq!(rf1.page, 2, "Rodriguez Fig. 1 page");
        assert_eq!(rf1.expected_panels, vec!["a", "b", "c", "d", "e", "f", "g"]);
        let rf2 = find_fig(rf, "fig_2");
        assert_eq!(rf2.page, 3, "Rodriguez Fig. 2 page");
        assert_eq!(rf2.expected_panels, vec!["a", "b", "c", "d", "e"]);
        let rf3 = find_fig(rf, "fig_3");
        assert_eq!(rf3.page, 3, "Rodriguez Fig. 3 page");
        // Note: published caption omits period after "P = 0.033 g,", matching Python parity
        assert_eq!(
            rf3.expected_panels,
            vec!["a", "b", "c", "d", "e", "f", "h", "i"]
        );
        let rf4 = find_fig(rf, "fig_4");
        assert_eq!(rf4.page, 4, "Rodriguez Fig. 4 page");
        assert_eq!(
            rf4.expected_panels,
            vec!["a", "b", "c", "d", "e", "f", "g", "h", "i", "j"]
        );

        // 2. Pijuan_Sala_2019
        let ps = "Pijuan_Sala_2019_A_single_cell_molecular_map_of_mouse.pdf";
        let ps1 = find_fig(ps, "fig_1");
        assert_eq!(ps1.page, 2, "Pijuan_Sala Fig. 1 page");
        assert_eq!(ps1.expected_panels, vec!["a", "b", "c", "d"]);
        let ps4 = find_fig(ps, "fig_4");
        assert!(
            ps4.caption.chars().count() >= 1600,
            "Pijuan_Sala Fig. 4 full caption expected, got len={}",
            ps4.caption.chars().count()
        );
        assert_eq!(ps4.expected_panels, vec!["a", "b", "c", "d", "e", "f"]);

        // 3. Chan_2019
        let chan = "Chan_2019_Molecular_recording_of_mammalian_embryogenesis.pdf";
        let ch2 = find_fig(chan, "fig_2");
        assert_eq!(ch2.expected_panels, vec!["a", "b", "c", "d", "e", "f"]);
        let ch3 = find_fig(chan, "fig_3");
        assert_eq!(ch3.expected_panels, vec!["a", "b", "c"]);

        // 4. Alemany_2018
        let alem = "Alemany_2018_Whole_organism_clone_tracing_using_single_cell.pdf";
        let al3 = find_fig(alem, "fig_3");
        assert_eq!(al3.expected_panels, vec!["a", "b", "c"]);
        assert!(al3.caption.chars().count() >= 750);

        // 5. Cao_2019
        let cao = "Cao_2019_The_single_cell_transcriptional_landscape_of.pdf";
        let cao2 = find_fig(cao, "fig_2");
        assert_eq!(cao2.expected_panels, vec!["a", "b"]);
        let cao3 = find_fig(cao, "fig_3");
        assert_eq!(
            cao3.expected_panels,
            vec!["a", "b", "c", "d", "e", "f", "g", "h"]
        );

        // 6. Colgan_2026
        let colgan = "Colgan_2026_Comprehensive_lineage_tracing_maps_the.pdf";
        let col6 = find_fig(colgan, "fig_6");
        assert!(
            col6.caption.chars().count() >= 1700,
            "Colgan Fig. 6 full caption expected, got len={}",
            col6.caption.chars().count()
        );
        assert_eq!(
            col6.expected_panels,
            vec![
                "A", "B", "C", "D", "E", "F", "G", "H", "I", "J", "K", "L", "M", "N", "O", "P"
            ]
        );

        // 7. Spanjaard_2018: no fake supp_fig_12 on p.3
        let span = "Spanjaard_2018_Simultaneous_lineage_tracing_and_cell_type.pdf";
        assert!(
            !results[span]
                .iter()
                .any(|f| f.id == "supp_fig_12" && f.caption_page == 3),
            "Spanjaard_2018 must not have fake supp_fig_12 on p.3"
        );

        // 8. Schule_2023 Fig. 4
        let sch = "Schule_2023_Eomes_restricts_Brachyury_functions_at_the.pdf";
        let sch4 = find_fig(sch, "fig_4");
        assert_eq!(sch4.expected_panels, vec!["A", "B", "C", "D", "E", "F"]);
    }

    #[test]
    fn test_post_references_figure_stack_page_not_blocked_by_ref_role() {
        // Page 1 has a standalone Figure 1 caption (like end-of-manuscript legends).
        // Page 2 is a pure References page (no images, long reference blocks).
        // Page 3 is an end-of-manuscript Figure 1 stack page after References whose axis labels
        // inherited `role == "reference"`, plus a large embedded figure image.
        let p1 = InputPage {
            page: 1,
            width: 612.0,
            height: 792.0,
            words: Vec::new(),
            objects: Vec::new(),
            links: Vec::new(),
        };
        let p2 = InputPage {
            page: 2,
            width: 612.0,
            height: 792.0,
            words: Vec::new(),
            objects: Vec::new(),
            links: Vec::new(),
        };
        let p3 = InputPage {
            page: 3,
            width: 612.0,
            height: 792.0,
            words: Vec::new(),
            objects: vec![InputObject {
                is_image: true,
                bbox: [0.10, 0.10, 0.90, 0.80],
            }],
            links: Vec::new(),
        };
        let mut blocks_by_page: BTreeMap<usize, Vec<TextBlock>> = BTreeMap::new();
        let make_blk = |page: usize, text: &str, bbox: [f32; 4], role: &str, bold: bool| {
            TextBlock {
                page,
                text: text.to_string(),
                bbox,
                font_size: 9.5,
                first_span_bold: bold,
                first_span_font: if bold { "Arial-Bold" } else { "Arial" }.to_string(),
                role: role.to_string(),
                ..Default::default()
            }
        };
        blocks_by_page.insert(
            1,
            vec![make_blk(
                1,
                "Figure 1. Lineage trajectories across embryonic germ layers. (A) UMAP embedding of all cells. (B) Marker gene expression across clusters.",
                [0.10, 0.12, 0.90, 0.25],
                "body",
                true,
            )],
        );
        blocks_by_page.insert(
            2,
            vec![make_blk(
                2,
                "1. Smith, J. et al. Lineage tracing in early mammalian embryos reveals early fate commitment across germ layers. Nature 550, 123-130 (2020). 2. Doe, A. et al. Single-cell multi-omics of gastrulation. Cell 180, 45-58 (2021).",
                [0.10, 0.10, 0.90, 0.85],
                "reference",
                false,
            )],
        );
        blocks_by_page.insert(
            3,
            vec![
                make_blk(
                    3,
                    "A B Eomes cluster identity E7.5 WT Normalized scaled counts Brachyury",
                    [0.12, 0.12, 0.85, 0.22],
                    "reference",
                    false,
                ),
                make_blk(
                    3,
                    "Embryonic digestive tract morphogenesis mesoderm vasculature gut tube expression score across all replicates",
                    [0.12, 0.82, 0.85, 0.88],
                    "reference",
                    false,
                ),
            ],
        );

        let figs = detect_figures(&[p1, p2, p3], &mut blocks_by_page, 9.5, false);
        assert_eq!(figs.len(), 1, "expected Figure 1 detected");
        assert_eq!(
            figs[0].page, 3,
            "Figure 1 must match post-references figure stack page 3, NOT references page 2 or caption page 1"
        );
    }
}
