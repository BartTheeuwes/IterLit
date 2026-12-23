use once_cell::sync::Lazy;
use regex::Regex;
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Debug, Clone, Default)]
pub struct InputWord {
    pub text: String,
    pub bbox: [f32; 4],
    pub char_x: Vec<f32>,
    pub font_size: f32,
    pub font_name: String,
    pub is_bold: bool,
    pub is_italic: bool,
    pub line_idx: usize,
}

#[derive(Debug, Clone, Default)]
pub struct InputObject {
    pub is_image: bool,
    pub bbox: [f32; 4],
}

#[derive(Debug, Clone, Default)]
pub struct InputPage {
    pub page: usize, // 1-indexed
    pub width: f32,
    pub height: f32,
    pub words: Vec<InputWord>,
    pub objects: Vec<InputObject>,
    pub links: Vec<(String, [f32; 4])>,
}

#[derive(Debug, Clone, Default)]
pub struct WordToken {
    pub text: String,
    pub bbox: [f32; 4], // Normalized [x0, y0, x1, y1]
    pub line_idx: usize,
    pub font_size: f32,
    pub is_bold: bool,
    pub is_italic: bool,
    pub is_superscript: bool,
    /// Exact normalized x boundaries for each Unicode scalar value: len == text.chars().count() + 1
    pub char_x: Vec<f32>,
}

#[derive(Debug, Clone, Default)]
pub struct TextBlock {
    pub page: usize, // 1-indexed
    pub bbox: [f32; 4],
    pub text: String,
    pub words: Vec<WordToken>,
    /// UTF-8 byte spans `(start, end)` of each word within `self.text`
    pub word_char_spans: Vec<(usize, usize)>,
    pub font_size: f32,
    pub first_span_bold: bool,
    pub first_span_font: String,
    pub role: String, // body | header_footer | heading | caption | figure_text | reference
    pub section: Option<String>,
    pub column: usize, // 0 = full/left, 1 = right, 2 = third
}

#[inline]
pub(crate) fn round5(v: f32) -> f32 {
    (v * 100_000.0).round() / 100_000.0
}

#[inline]
pub(crate) fn floor_char_boundary(s: &str, mut idx: usize) -> usize {
    if idx >= s.len() {
        return s.len();
    }
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

#[inline]
pub(crate) fn ceil_char_boundary(s: &str, mut idx: usize) -> usize {
    if idx >= s.len() {
        return s.len();
    }
    while idx < s.len() && !s.is_char_boundary(idx) {
        idx += 1;
    }
    idx
}

pub(crate) fn page_needs_normalization(page: &InputPage) -> bool {
    if page.width <= 10.0 || page.height <= 10.0 {
        return false;
    }
    page.words
        .iter()
        .any(|w| w.bbox[0] > 1.05 || w.bbox[1] > 1.05 || w.bbox[2] > 1.05 || w.bbox[3] > 1.05)
        || page
            .objects
            .iter()
            .any(|o| o.bbox[0] > 1.05 || o.bbox[1] > 1.05 || o.bbox[2] > 1.05 || o.bbox[3] > 1.05)
}

pub(crate) fn norm_rect(bbox: [f32; 4], page: &InputPage, needs_norm: bool) -> [f32; 4] {
    if !needs_norm {
        return [
            bbox[0].clamp(0.0, 1.0),
            bbox[1].clamp(0.0, 1.0),
            bbox[2].clamp(0.0, 1.0),
            bbox[3].clamp(0.0, 1.0),
        ];
    }
    let w = page.width.max(1.0);
    let h = page.height.max(1.0);
    [
        (bbox[0] / w).clamp(0.0, 1.0),
        (bbox[1] / h).clamp(0.0, 1.0),
        (bbox[2] / w).clamp(0.0, 1.0),
        (bbox[3] / h).clamp(0.0, 1.0),
    ]
}

/// Clean soft hyphens, control characters, ligatures, non-breaking spaces, and zero-width spaces.
pub fn normalize_chars(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\u{0002}' => out.push('-'),
            '\u{0000}' | '\u{00ad}' | '\u{200b}' | '\u{feff}' | '\u{007f}' => {}
            c if c < '\u{0020}' && !matches!(c, '\t' | '\r' | '\n') => {}
            '\u{00a0}' => out.push(' '),
            '\u{fb00}' => out.push_str("ff"),
            '\u{fb01}' => out.push_str("fi"),
            '\u{fb02}' => out.push_str("fl"),
            '\u{fb03}' => out.push_str("ffi"),
            '\u{fb04}' => out.push_str("ffl"),
            _ => out.push(ch),
        }
    }
    out
}

fn normalize_word_and_char_x(
    raw_text: &str,
    bbox: [f32; 4],
    raw_char_x: &[f32],
    x_scale: f32,
) -> (String, Vec<f32>) {
    let orig_chars: Vec<char> = raw_text.chars().collect();
    if orig_chars.is_empty() {
        return (String::new(), Vec::new());
    }
    let has_exact = raw_char_x.len() == orig_chars.len() + 1;
    let w_width = (bbox[2] - bbox[0]).max(0.0);
    let n_orig = orig_chars.len().max(1) as f32;

    let mut out_text = String::with_capacity(raw_text.len());
    let mut out_xs: Vec<f32> = Vec::with_capacity(orig_chars.len() + 2);

    for (i, ch) in orig_chars.iter().copied().enumerate() {
        let (cx0, cx1) = if has_exact {
            (
                (raw_char_x[i] / x_scale).clamp(0.0, 1.0),
                (raw_char_x[i + 1] / x_scale).clamp(0.0, 1.0),
            )
        } else {
            (
                bbox[0] + (i as f32 / n_orig) * w_width,
                bbox[0] + ((i + 1) as f32 / n_orig) * w_width,
            )
        };
        let replacement: Option<&str> = match ch {
            '\u{0002}' => Some("-"),
            '\u{0000}' | '\u{00ad}' | '\u{200b}' | '\u{feff}' | '\u{007f}' => None,
            c if c < '\u{0020}' && !matches!(c, '\t' | '\r' | '\n') => None,
            '\u{00a0}' => Some(" "),
            '\u{fb00}' => Some("ff"),
            '\u{fb01}' => Some("fi"),
            '\u{fb02}' => Some("fl"),
            '\u{fb03}' => Some("ffi"),
            '\u{fb04}' => Some("ffl"),
            _ => Some(""),
        };
        match replacement {
            None => continue,
            Some("") => {
                if out_xs.is_empty() {
                    out_xs.push(cx0);
                }
                out_text.push(ch);
                out_xs.push(cx1);
            }
            Some(rep) => {
                if out_xs.is_empty() {
                    out_xs.push(cx0);
                }
                let n_sub = rep.chars().count().max(1);
                for (k, rch) in rep.chars().enumerate() {
                    out_text.push(rch);
                    out_xs.push(cx0 + ((k + 1) as f32 / n_sub as f32) * (cx1 - cx0));
                }
            }
        }
    }

    // Trim leading/trailing whitespace if NBSP sat on edge
    let trimmed = out_text.trim();
    if trimmed.len() == out_text.len() {
        return (out_text, out_xs);
    }
    if trimmed.is_empty() {
        return (String::new(), Vec::new());
    }
    let lead_bytes = out_text.len() - out_text.trim_start().len();
    let lead_chars = out_text[..lead_bytes].chars().count();
    let kept_chars = trimmed.chars().count();
    let sliced_xs = if out_xs.len() >= lead_chars + kept_chars + 1 {
        out_xs[lead_chars..=lead_chars + kept_chars].to_vec()
    } else {
        Vec::new()
    };
    (trimmed.to_string(), sliced_xs)
}

fn is_bold_font_name(font_name: &str) -> bool {
    let font = font_name.to_ascii_lowercase();
    font.contains("bold")
        || font.contains("black")
        || font.contains("blk")
        || font.contains("heavy")
        || font.ends_with(".b")
        || font.contains("-b")
        || font.contains("demi")
        || font.contains("semibold")
        || (font.contains("medium") && font.contains("advot"))
}

fn is_italic_font_name(font_name: &str) -> bool {
    let font = font_name.to_ascii_lowercase();
    font.contains("italic") || font.contains("oblique")
}

/// Merge adjacent word bboxes on the same visual line into clean normalized rects.
pub fn merge_line_rects(words: &[WordToken]) -> Vec<[f32; 4]> {
    if words.is_empty() {
        return Vec::new();
    }
    let mut groups: Vec<Vec<&WordToken>> = Vec::new();
    for w in words {
        if groups.is_empty() {
            groups.push(vec![w]);
            continue;
        }
        let prev = *groups.last().unwrap().last().unwrap();
        let prev_h = (prev.bbox[3] - prev.bbox[1]).max(1e-4);
        let cur_h = (w.bbox[3] - w.bbox[1]).max(1e-4);
        let y_overlap = prev.bbox[3].min(w.bbox[3]) - prev.bbox[1].max(w.bbox[1]);
        let same_line =
            y_overlap > 0.35 * prev_h.min(cur_h) && w.bbox[0] >= prev.bbox[0] - 0.01;
        if same_line {
            groups.last_mut().unwrap().push(w);
        } else {
            groups.push(vec![w]);
        }
    }

    let mut rects = Vec::with_capacity(groups.len());
    for grp in groups {
        let mut x0 = f32::INFINITY;
        let mut y0 = f32::INFINITY;
        let mut x1 = f32::NEG_INFINITY;
        let mut y1 = f32::NEG_INFINITY;
        for w in grp {
            x0 = x0.min(w.bbox[0]);
            y0 = y0.min(w.bbox[1]);
            x1 = x1.max(w.bbox[2]);
            y1 = y1.max(w.bbox[3]);
        }
        rects.push([round5(x0), round5(y0), round5(x1), round5(y1)]);
    }
    rects
}

/// Exact normalized bbox of UTF-8 byte slice `[rel_s, rel_e)` within `tok.text`
/// (falls back to proportional width if `char_x` is absent or mismatched).
pub fn token_sub_bbox(tok: &WordToken, rel_s: usize, rel_e: usize) -> [f32; 4] {
    let byte_s = floor_char_boundary(&tok.text, rel_s.min(tok.text.len()));
    let byte_e = ceil_char_boundary(&tok.text, rel_e.max(byte_s).min(tok.text.len()));
    let char_s = tok.text[..byte_s].chars().count();
    let char_e = tok.text[..byte_e].chars().count();
    let char_len = tok.text.chars().count();

    if !tok.char_x.is_empty() && tok.char_x.len() == char_len + 1 {
        let cs = char_s.min(char_len);
        let ce = char_e.max(cs).min(char_len);
        return [tok.char_x[cs], tok.bbox[1], tok.char_x[ce], tok.bbox[3]];
    }
    let denom = char_len.max(1) as f32;
    let w_width = tok.bbox[2] - tok.bbox[0];
    [
        tok.bbox[0] + (char_s as f32 / denom) * w_width,
        tok.bbox[1],
        tok.bbox[0] + (char_e as f32 / denom) * w_width,
        tok.bbox[3],
    ]
}

/// Return tight normalized rectangles covering UTF-8 byte range `[start, end)` in `block.text`.
pub fn rects_for_char_span(block: &TextBlock, start: usize, end: usize) -> Vec<[f32; 4]> {
    let mut matched: Vec<WordToken> = Vec::new();
    for (tok, &(ws, we)) in block.words.iter().zip(block.word_char_spans.iter()) {
        if we <= start || ws >= end {
            continue;
        }
        let ov_s = start.max(ws);
        let ov_e = end.min(we);
        if ov_s > ws || ov_e < we {
            let trimmed = WordToken {
                text: tok.text.clone(),
                bbox: token_sub_bbox(tok, ov_s - ws, ov_e - ws),
                line_idx: tok.line_idx,
                font_size: tok.font_size,
                is_bold: tok.is_bold,
                is_italic: tok.is_italic,
                is_superscript: tok.is_superscript,
                char_x: Vec::new(),
            };
            matched.push(trimmed);
        } else {
            matched.push(tok.clone());
        }
    }
    merge_line_rects(&matched)
}

static ABBREV_BEFORE_PERIOD_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)(?:\b(?:Fig|Figs|Eq|Eqs|Ref|Refs|Suppl|Supp|Ext|vs|al|e\.g|i\.e|cf|Dr|Mr|Ms|Prof|No|Nos|Vol|approx|ca|resp|incl|Inc|Ltd|Co|Corp|St|Sect|Sec|Tab|Chr|chr|sp|spp|var|min|max|hr|hrs|wk|wks|yr|yrs)\.$)|(?-i:\b[A-Z]\.$)",
    )
    .unwrap()
});

static SENT_END_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r#"[.!?](?:["'\u{201d}\u{2019})\]]*)(?:\s+|$)"#).unwrap());

fn sentence_boundaries(text: &str) -> Vec<usize> {
    let mut boundaries = vec![0usize];
    for m in SENT_END_RE.find_iter(text) {
        let end_punct = m.start();
        let pref_start = floor_char_boundary(text, end_punct.saturating_sub(14));
        let pref_end = ceil_char_boundary(text, (end_punct + 1).min(text.len()));
        let prefix = &text[pref_start..pref_end];
        if ABBREV_BEFORE_PERIOD_RE.is_match(prefix) {
            continue;
        }
        // Don't split decimals (1.5) or numbered lists inside sentences
        let prev_is_digit = text[..end_punct]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_ascii_digit());
        let next_char = text[m.end()..].chars().next();
        if prev_is_digit && next_char.is_some_and(|c| c.is_ascii_digit()) {
            continue;
        }
        // Real sentence start is followed by an uppercase letter, digit, quote, or bracket
        if let Some(nxt) = next_char {
            if !(nxt.is_uppercase()
                || nxt.is_ascii_digit()
                || matches!(nxt, '"' | '\'' | '(' | '\u{201c}' | '[' | '\u{2018}'))
            {
                continue;
            }
        }
        boundaries.push(m.end());
    }
    if *boundaries.last().unwrap() != text.len() {
        boundaries.push(text.len());
    }
    boundaries
}

/// Return the COMPLETE sentence(s) containing UTF-8 byte range `[match_start, match_end)`
/// with updated UTF-8 byte highlight offsets and absolute bounds in `text`:
/// `(excerpt, hl_start, hl_end, abs_start, abs_end)`.
pub fn extract_sentence_excerpt(
    text: &str,
    match_start: usize,
    match_end: usize,
    max_chars: usize,
) -> (String, usize, usize, usize, usize) {
    let m_start = floor_char_boundary(text, match_start.min(text.len()));
    let m_end = ceil_char_boundary(text, match_end.max(m_start).min(text.len()));
    let boundaries = sentence_boundaries(text);

    let mut sent_idx = 0usize;
    for i in 0..boundaries.len().saturating_sub(1) {
        if boundaries[i] <= m_start && m_start < boundaries[i + 1] {
            sent_idx = i;
            break;
        }
    }

    let mut s_start = boundaries[sent_idx];
    let mut end_idx = (sent_idx + 1).min(boundaries.len() - 1);
    while end_idx < boundaries.len() - 1 && boundaries[end_idx] < m_end {
        end_idx += 1;
    }
    let mut s_end = boundaries[end_idx];

    // Very short sentence -> prepend previous complete sentence for context
    let cur_chars = text[s_start..s_end].chars().count();
    if cur_chars < 90 && sent_idx > 0 {
        let prev_start = boundaries[sent_idx - 1];
        if text[prev_start..s_end].chars().count() <= max_chars {
            s_start = prev_start;
        }
    }

    let mut prefix_ellipsis = false;
    let mut suffix_ellipsis = false;

    if text[s_start..s_end].chars().count() > max_chars {
        let match_char_len = text[m_start..m_end].chars().count();
        let before_chars = 60usize.max((max_chars.saturating_sub(match_char_len)) * 2 / 3);
        // Step back `before_chars` chars from `m_start` (clamped at `s_start`)
        let mut new_start = m_start;
        let mut stepped = 0usize;
        for (b_off, _) in text[s_start..m_start].char_indices().rev() {
            new_start = s_start + b_off;
            stepped += 1;
            if stepped >= before_chars {
                break;
            }
        }
        if stepped < before_chars {
            new_start = s_start;
        }

        // Step forward `max_chars` chars from `new_start` (clamped at `s_end`)
        let mut new_end = s_end;
        for (cnt, (b_off, _)) in text[new_start..s_end].char_indices().enumerate() {
            if cnt == max_chars {
                new_end = new_start + b_off;
                break;
            }
        }
        if new_end < m_end {
            // Ensure at least 40 chars after m_end if possible
            let mut after_end = s_end;
            for (cnt, (b_off, _)) in text[m_end..s_end].char_indices().enumerate() {
                if cnt == 40 {
                    after_end = m_end + b_off;
                    break;
                }
            }
            new_end = after_end.min(s_end);
        }

        if new_start > s_start {
            if let Some(rel_sp) = text[new_start..m_start].find(' ') {
                new_start = new_start + rel_sp + 1;
            }
            prefix_ellipsis = true;
        }
        if new_end < s_end {
            if let Some(rel_sp) = text[m_end..new_end].rfind(' ') {
                new_end = m_end + rel_sp;
            }
            suffix_ellipsis = true;
        }
        s_start = new_start;
        s_end = new_end;
    }

    let raw_excerpt = &text[s_start..s_end];
    let lead_trim = raw_excerpt.len() - raw_excerpt.trim_start().len();
    let trimmed = raw_excerpt.trim();
    let abs_s = s_start + lead_trim;
    let abs_e = abs_s + trimmed.len();

    let mut hl_start = m_start.saturating_sub(abs_s).min(trimmed.len());
    let mut hl_end = m_end.saturating_sub(abs_s).max(hl_start).min(trimmed.len());

    let mut excerpt = String::with_capacity(trimmed.len() + 6);
    if prefix_ellipsis {
        let ell = '\u{2026}';
        excerpt.push(ell);
        let ell_len = ell.len_utf8();
        hl_start += ell_len;
        hl_end += ell_len;
    }
    excerpt.push_str(trimmed);
    if suffix_ellipsis {
        excerpt.push('\u{2026}');
    }

    (excerpt, hl_start, hl_end, abs_s, abs_e)
}

fn should_join_hyphen(a_text: &str, b_text: &str) -> bool {
    if !a_text.ends_with('-') {
        return false;
    }
    let mut rev_chars = a_text.chars().rev();
    let _dash = rev_chars.next();
    let prev_ch = match rev_chars.next() {
        Some(c) if c.is_alphabetic() => c,
        _ => return false,
    };
    let _ = prev_ch;
    let next_ch = match b_text.chars().next() {
        Some(c) if c.is_lowercase() => c,
        _ => return false,
    };
    let _ = next_ch;
    let low = a_text.to_ascii_lowercase();
    let last_tok = low
        .split_whitespace()
        .last()
        .unwrap_or("")
        .trim_start_matches(['(', '[', '{', '"', '\'', '\u{201c}', '\u{2018}']);
    if matches!(last_tok, "t-" | "b-" | "a-" | "c-") {
        return false;
    }
    !["rna-", "dna-", "hox-", "cell-"]
        .iter()
        .any(|suf| last_tok.ends_with(suf))
}

fn concat_blocks(a: &TextBlock, b: &TextBlock) -> TextBlock {
    let join_hyphen = should_join_hyphen(&a.text, &b.text);
    let mut a_spans = a.word_char_spans.clone();
    let (new_text, offset) = if join_hyphen {
        let trimmed_a = &a.text[..a.text.len() - 1];
        if let Some(last) = a_spans.last_mut() {
            last.1 = last.1.saturating_sub(1).max(last.0);
        }
        (format!("{trimmed_a}{}", b.text), trimmed_a.len())
    } else {
        (format!("{} {}", a.text, b.text), a.text.len() + 1)
    };

    let line_off = a
        .words
        .iter()
        .map(|w| w.line_idx)
        .max()
        .map(|m| m + 1)
        .unwrap_or(0);

    let mut words = Vec::with_capacity(a.words.len() + b.words.len());
    words.extend(a.words.iter().cloned());
    for w in &b.words {
        let mut nw = w.clone();
        nw.line_idx += line_off;
        words.push(nw);
    }

    let mut spans = Vec::with_capacity(a_spans.len() + b.word_char_spans.len());
    spans.extend(a_spans);
    for &(s, e) in &b.word_char_spans {
        spans.push((s + offset, e + offset));
    }

    TextBlock {
        page: a.page,
        bbox: [
            a.bbox[0].min(b.bbox[0]),
            a.bbox[1].min(b.bbox[1]),
            a.bbox[2].max(b.bbox[2]),
            a.bbox[3].max(b.bbox[3]),
        ],
        text: new_text,
        words,
        word_char_spans: spans,
        font_size: a.font_size,
        first_span_bold: a.first_span_bold,
        first_span_font: a.first_span_font.clone(),
        role: a.role.clone(),
        section: a.section.clone(),
        column: a.column,
    }
}

fn ends_paragraph(a: &TextBlock, col_right: f32) -> bool {
    if a.words.is_empty() {
        return false;
    }
    let last_line = a.words.iter().map(|w| w.line_idx).max().unwrap_or(0);
    let last_x1 = a
        .words
        .iter()
        .filter(|w| w.line_idx == last_line)
        .map(|w| w.bbox[2])
        .fold(0.0f32, f32::max);
    let txt = a.text.trim_end();
    let terminal = txt.ends_with('.')
        || txt.ends_with('!')
        || txt.ends_with('?')
        || txt.ends_with(':')
        || txt.ends_with(".)")
        || txt.ends_with(".\u{201d}");
    let width = (col_right - a.bbox[0]).max(0.05);
    terminal && (col_right - last_x1) > 0.07 * width
}

/// Merge consecutive same-column body blocks into full paragraphs (in place).
pub fn merge_body_paragraphs(blocks_by_page: &mut BTreeMap<usize, Vec<TextBlock>>) {
    for blocks in blocks_by_page.values_mut() {
        let mut merged: Vec<TextBlock> = Vec::with_capacity(blocks.len());
        for b in blocks.drain(..) {
            if let Some(a) = merged.last() {
                if a.role == "body"
                    && b.role == "body"
                    && a.section == b.section
                    && a.text.len() < 4500
                    && !a.words.is_empty()
                    && !b.words.is_empty()
                {
                    let mut heights: Vec<f32> = a
                        .words
                        .iter()
                        .map(|w| (w.bbox[3] - w.bbox[1]).max(1e-4))
                        .collect();
                    heights.sort_by(|x, y| x.total_cmp(y));
                    let line_h = heights[heights.len() / 2];
                    let gap = b.bbox[1] - a.bbox[3];
                    let ov = a.bbox[2].min(b.bbox[2]) - a.bbox[0].max(b.bbox[0]);
                    let narrow = (a.bbox[2] - a.bbox[0]).min(b.bbox[2] - b.bbox[0]).max(1e-4);
                    let same_col = ov > 0.6 * narrow && (a.bbox[0] - b.bbox[0]).abs() <= 0.045;
                    let col_right = a.bbox[2].max(b.bbox[2]);
                    if same_col
                        && gap >= -0.25 * line_h
                        && gap <= 0.85 * line_h
                        && (a.font_size - b.font_size).abs() <= 0.8
                        && !ends_paragraph(a, col_right)
                    {
                        let combined = concat_blocks(a, &b);
                        *merged.last_mut().unwrap() = combined;
                        continue;
                    }
                }
            }
            merged.push(b);
        }
        *blocks = merged;
    }
}

struct LineSegment {
    tokens: Vec<WordToken>,
    bbox: [f32; 4],
    font_size: f32,
    first_span_bold: bool,
    first_span_font: String,
}

struct RawLine {
    block: TextBlock,
    word_fonts: Vec<String>,
}

#[inline]
fn is_margin_line_num_text(s: &str) -> bool {
    let t = s.trim();
    !t.is_empty() && t.len() <= 4 && t.bytes().all(|b| b.is_ascii_digit())
}

fn recompute_raw_line(rl: &mut RawLine) {
    let mut full_text = String::new();
    let mut word_char_spans = Vec::with_capacity(rl.block.words.len());
    let mut x0 = f32::INFINITY;
    let mut y0 = f32::INFINITY;
    let mut x1 = f32::NEG_INFINITY;
    let mut y1 = f32::NEG_INFINITY;
    let mut alpha_samples: Vec<(f32, usize)> = Vec::new();
    let mut all_samples: Vec<(f32, usize)> = Vec::new();

    for w in &rl.block.words {
        if !full_text.is_empty() {
            full_text.push(' ');
        }
        let start_b = full_text.len();
        full_text.push_str(&w.text);
        let end_b = full_text.len();
        word_char_spans.push((start_b, end_b));

        x0 = x0.min(w.bbox[0]);
        y0 = y0.min(w.bbox[1]);
        x1 = x1.max(w.bbox[2]);
        y1 = y1.max(w.bbox[3]);

        let wt = w.text.chars().count().max(1);
        all_samples.push((w.font_size, wt));
        if w.text.chars().any(|c| c.is_ascii_alphabetic()) {
            alpha_samples.push((w.font_size, wt));
        }
    }

    rl.block.text = full_text;
    rl.block.word_char_spans = word_char_spans;
    rl.block.bbox = [x0, y0, x1, y1];
    if let Some(first_w) = rl.block.words.first() {
        rl.block.first_span_bold = first_w.is_bold;
    }
    if let Some(first_f) = rl.word_fonts.first() {
        rl.block.first_span_font = first_f.clone();
    }
    let mut samples = if !alpha_samples.is_empty() {
        alpha_samples
    } else {
        all_samples
    };
    if !samples.is_empty() {
        samples.sort_by(|a, b| a.0.total_cmp(&b.0));
        let tot_w: usize = samples.iter().map(|s| s.1).sum();
        let mut acc_w = 0usize;
        let mut med = samples[samples.len() / 2].0;
        for &(s_sz, s_w) in &samples {
            acc_w += s_w;
            if (acc_w as f32) >= (tot_w as f32) * 0.5 {
                med = s_sz;
                break;
            }
        }
        rl.block.font_size = med;
    }
}

/// Detect and strip document-level left/right margin manuscript line numbers (e.g. bioRxiv
/// every-line 1,2,3... or sparse every-5/10-lines 750,760..., or per-page resetting line numbers)
/// BEFORE reading-order sorting and block grouping so margin numbers never interleave with
/// captions, headings, or body paragraphs.
fn strip_document_margin_line_numbers(raw_lines_by_page: &mut BTreeMap<usize, Vec<RawLine>>) {
    #[derive(Clone, Copy)]
    enum MarginSide {
        Left,
        Right,
    }

    struct MarginCand {
        page: usize,
        y_center: f32,
        x0: f32,
        x1: f32,
        val: u32,
    }

    let total_pages = raw_lines_by_page.len();

    for side in [MarginSide::Left, MarginSide::Right] {
        let mut cands: Vec<MarginCand> = Vec::new();
        for (&pnum, lines) in raw_lines_by_page.iter() {
            for rl in lines {
                let words = &rl.block.words;
                if words.is_empty() {
                    continue;
                }
                let cand_w = match side {
                    MarginSide::Left => {
                        let w0 = &words[0];
                        if w0.bbox[0] < 0.085
                            && w0.bbox[2] <= 0.105
                            && w0.bbox[3] >= 0.050
                            && w0.bbox[1] <= 0.950
                            && is_margin_line_num_text(&w0.text)
                            && (words.len() == 1 || (words[1].bbox[0] - w0.bbox[2]) >= 0.012)
                        {
                            Some(w0)
                        } else {
                            None
                        }
                    }
                    MarginSide::Right => {
                        let wn = words.last().unwrap();
                        if wn.bbox[0] >= 0.895
                            && wn.bbox[2] > 0.915
                            && wn.bbox[3] >= 0.050
                            && wn.bbox[1] <= 0.950
                            && is_margin_line_num_text(&wn.text)
                            && (words.len() == 1
                                || (wn.bbox[0] - words[words.len() - 2].bbox[2]) >= 0.012)
                        {
                            Some(wn)
                        } else {
                            None
                        }
                    }
                };
                if let Some(w) = cand_w {
                    if let Ok(val) = w.text.trim().parse::<u32>() {
                        if val >= 1 {
                            cands.push(MarginCand {
                                page: pnum,
                                y_center: 0.5 * (w.bbox[1] + w.bbox[3]),
                                x0: w.bbox[0],
                                x1: w.bbox[2],
                                val,
                            });
                        }
                    }
                }
            }
        }

        if cands.len() < 10 {
            continue;
        }
        let mut per_page: HashMap<usize, usize> = HashMap::new();
        for c in &cands {
            *per_page.entry(c.page).or_insert(0) += 1;
        }
        let distinct_pages = per_page.len();
        let max_per_page = per_page.values().copied().max().unwrap_or(0);
        if max_per_page < 2 || !((cands.len() >= 10 && distinct_pages >= 2) || cands.len() >= 15) {
            continue;
        }

        // Check tight alignment on either x0 (left-aligned) or x1 (right-aligned)
        let mut xs0: Vec<f32> = cands.iter().map(|c| c.x0).collect();
        let mut xs1: Vec<f32> = cands.iter().map(|c| c.x1).collect();
        xs0.sort_by(|a, b| a.total_cmp(b));
        xs1.sort_by(|a, b| a.total_cmp(b));
        let med_x0 = xs0[xs0.len() / 2];
        let med_x1 = xs1[xs1.len() / 2];

        let cnt_x0 = cands
            .iter()
            .filter(|c| (c.x0 - med_x0).abs() <= 0.015)
            .count();
        let cnt_x1 = cands
            .iter()
            .filter(|c| (c.x1 - med_x1).abs() <= 0.015)
            .count();
        let use_x1 = cnt_x1 > cnt_x0;
        let best_cnt = cnt_x0.max(cnt_x1);
        if (best_cnt as f32) < 0.75 * (cands.len() as f32) {
            continue;
        }

        let mut aligned: Vec<MarginCand> = cands
            .into_iter()
            .filter(|c| {
                if use_x1 {
                    (c.x1 - med_x1).abs() <= 0.015
                } else {
                    (c.x0 - med_x0).abs() <= 0.015
                }
            })
            .collect();
        let aligned_pages: HashSet<usize> = aligned.iter().map(|c| c.page).collect();
        if !((aligned.len() >= 10 && aligned_pages.len() >= 2) || aligned.len() >= 15) {
            continue;
        }

        // Verify monotonic sequentiality (diffs in 1..=15 or page-reset <= 15 on new page)
        aligned.sort_by(|a, b| {
            a.page
                .cmp(&b.page)
                .then_with(|| a.y_center.total_cmp(&b.y_center))
        });
        let total_steps = aligned.len().saturating_sub(1);
        if total_steps == 0 {
            continue;
        }
        let good_steps = aligned
            .windows(2)
            .filter(|w| {
                let (prev, cur) = (&w[0], &w[1]);
                if cur.val > prev.val && (cur.val - prev.val) <= 15 {
                    true
                } else {
                    cur.page > prev.page && cur.val <= 15 && cur.val < prev.val
                }
            })
            .count();
        if (good_steps as f32) < 0.70 * (total_steps as f32) {
            continue;
        }

        // Guard against dotless numbered references (e.g. PNAS) sitting inside the main text column
        // on the trailing References pages of a multi-page article
        if matches!(side, MarginSide::Left) && total_pages >= 4 {
            let first_cand_page = aligned.iter().map(|c| c.page).min().unwrap_or(1);
            if first_cand_page >= 3 {
                let mut earlier_body = 0usize;
                let mut earlier_overlap_col = 0usize;
                for (&pnum, lines) in raw_lines_by_page.iter() {
                    if pnum >= first_cand_page {
                        continue;
                    }
                    for rl in lines {
                        if rl.block.words.len() >= 3
                            && rl.block.text.len() >= 18
                            && rl.block.bbox[1] >= 0.08
                            && rl.block.bbox[3] <= 0.92
                            && rl.block.bbox[0] < 0.45
                        {
                            earlier_body += 1;
                            if rl.block.bbox[0] <= med_x0 + 0.006 {
                                earlier_overlap_col += 1;
                            }
                        }
                    }
                }
                if earlier_body >= 15
                    && (earlier_overlap_col as f32) >= 0.35 * (earlier_body as f32)
                {
                    continue;
                }
            }
        }

        let matches_band = |w: &WordToken| -> bool {
            if !is_margin_line_num_text(&w.text) {
                return false;
            }
            if !w.text.trim().parse::<u32>().is_ok_and(|v| v >= 1) {
                return false;
            }
            let side_ok = match side {
                MarginSide::Left => w.bbox[0] < 0.085 && w.bbox[2] <= 0.105,
                MarginSide::Right => w.bbox[0] >= 0.895 && w.bbox[2] > 0.915,
            };
            if !side_ok {
                return false;
            }
            if use_x1 {
                (w.bbox[2] - med_x1).abs() <= 0.018
            } else {
                (w.bbox[0] - med_x0).abs() <= 0.018
            }
        };

        for lines in raw_lines_by_page.values_mut() {
            let mut kept: Vec<RawLine> = Vec::with_capacity(lines.len());
            for mut rl in lines.drain(..) {
                if rl.block.words.is_empty() {
                    continue;
                }
                if rl.block.words.len() == 1 && matches_band(&rl.block.words[0]) {
                    // Drop standalone margin line number completely
                    continue;
                }
                match side {
                    MarginSide::Left => {
                        if rl.block.words.len() >= 2
                            && matches_band(&rl.block.words[0])
                            && (rl.block.words[1].bbox[0] - rl.block.words[0].bbox[2]) >= 0.012
                        {
                            rl.block.words.remove(0);
                            if !rl.word_fonts.is_empty() {
                                rl.word_fonts.remove(0);
                            }
                            recompute_raw_line(&mut rl);
                        }
                    }
                    MarginSide::Right => {
                        let last_i = rl.block.words.len() - 1;
                        if rl.block.words.len() >= 2
                            && matches_band(&rl.block.words[last_i])
                            && (rl.block.words[last_i].bbox[0]
                                - rl.block.words[last_i - 1].bbox[2])
                                >= 0.012
                        {
                            rl.block.words.pop();
                            rl.word_fonts.pop();
                            recompute_raw_line(&mut rl);
                        }
                    }
                }
                kept.push(rl);
            }
            *lines = kept;
        }
    }
}

fn build_line_segments(page: &InputPage) -> Vec<TextBlock> {
    build_raw_line_segments(page)
        .into_iter()
        .map(|r| r.block)
        .collect()
}

fn build_raw_line_segments(page: &InputPage) -> Vec<RawLine> {
    if page.words.is_empty() {
        return Vec::new();
    }
    let needs_norm = page_needs_normalization(page);
    let x_scale = if needs_norm { page.width.max(1.0) } else { 1.0 };

    // Group words by input `line_idx` in ascending order
    let mut by_line: BTreeMap<usize, Vec<&InputWord>> = BTreeMap::new();
    for w in &page.words {
        by_line.entry(w.line_idx).or_default().push(w);
    }

    let mut line_blocks: Vec<RawLine> = Vec::new();

    for (raw_line_idx, mut raw_words) in by_line {
        // Normalize coordinates and sort left-to-right within the line
        struct PreWord<'a> {
            w: &'a InputWord,
            bbox: [f32; 4],
            text: String,
            char_x: Vec<f32>,
        }
        let mut pre: Vec<PreWord<'_>> = Vec::with_capacity(raw_words.len());
        for w in raw_words.drain(..) {
            let bbox = norm_rect(w.bbox, page, needs_norm);
            let (text, char_x) = normalize_word_and_char_x(&w.text, bbox, &w.char_x, x_scale);
            if text.is_empty() {
                continue;
            }
            pre.push(PreWord {
                w,
                bbox,
                text,
                char_x,
            });
        }
        if pre.is_empty() {
            continue;
        }
        pre.sort_by(|a, b| a.bbox[0].total_cmp(&b.bbox[0]));

        // Split horizontal column jumps and margin line numbers into separate line segments
        let mut segments: Vec<Vec<PreWord<'_>>> = Vec::new();
        for pw in pre {
            if let Some(last_seg) = segments.last_mut() {
                let prev = last_seg.last().unwrap();
                let gap = pw.bbox[0] - prev.bbox[2];
                let crosses_two_col = prev.bbox[2] <= 0.53 && pw.bbox[0] >= 0.47 && gap > 0.022;
                let crosses_three_col_1 =
                    prev.bbox[2] <= 0.36 && pw.bbox[0] >= 0.34 && gap > 0.020;
                let crosses_three_col_2 =
                    prev.bbox[2] <= 0.67 && pw.bbox[0] >= 0.64 && gap > 0.020;
                let splits_left_margin_num = last_seg.len() == 1
                    && prev.bbox[2] <= 0.095
                    && gap >= 0.018
                    && is_margin_line_num_text(&prev.text);
                let splits_right_margin_num = pw.bbox[0] >= 0.905
                    && gap >= 0.018
                    && is_margin_line_num_text(&pw.text);
                if crosses_two_col
                    || crosses_three_col_1
                    || crosses_three_col_2
                    || splits_left_margin_num
                    || splits_right_margin_num
                    || gap > 0.065
                    || pw.bbox[0] < prev.bbox[0] - 0.01
                {
                    segments.push(vec![pw]);
                } else {
                    last_seg.push(pw);
                }
            } else {
                segments.push(vec![pw]);
            }
        }

        for seg in segments {
            let mut alpha_samples: Vec<(f32, usize)> = Vec::new();
            let mut all_samples: Vec<(f32, usize)> = Vec::new();
            let mut line_y0 = f32::INFINITY;
            let mut line_y1 = f32::NEG_INFINITY;
            let mut line_x0 = f32::INFINITY;
            let mut line_x1 = f32::NEG_INFINITY;

            for pw in &seg {
                let sz = if pw.w.font_size > 0.0 {
                    pw.w.font_size
                } else {
                    9.0
                };
                let wt = pw.text.chars().count().max(1);
                all_samples.push((sz, wt));
                if pw.text.chars().any(|c| c.is_ascii_alphabetic()) {
                    alpha_samples.push((sz, wt));
                }
                line_x0 = line_x0.min(pw.bbox[0]);
                line_y0 = line_y0.min(pw.bbox[1]);
                line_x1 = line_x1.max(pw.bbox[2]);
                line_y1 = line_y1.max(pw.bbox[3]);
            }

            let mut samples = if !alpha_samples.is_empty() {
                alpha_samples
            } else {
                all_samples
            };
            samples.sort_by(|a, b| a.0.total_cmp(&b.0));
            let tot_w: usize = samples.iter().map(|s| s.1).sum();
            let mut acc_w = 0usize;
            let mut line_med_size = samples[samples.len() / 2].0;
            for &(s_sz, s_w) in &samples {
                acc_w += s_w;
                if (acc_w as f32) >= (tot_w as f32) * 0.5 {
                    line_med_size = s_sz;
                    break;
                }
            }

            // Compute normal-sized body vertical bounds for superscript detection so a drop cap
            // or tall symbol on the same line never distorts the baseline comparison.
            let mut ref_y0 = f32::INFINITY;
            let mut ref_y1 = f32::NEG_INFINITY;
            for pw in &seg {
                let sz = if pw.w.font_size > 0.0 {
                    pw.w.font_size
                } else {
                    9.0
                };
                if sz >= line_med_size * 0.84 && sz <= line_med_size * 1.5 {
                    ref_y0 = ref_y0.min(pw.bbox[1]);
                    ref_y1 = ref_y1.max(pw.bbox[3]);
                }
            }
            if !ref_y0.is_finite() || !ref_y1.is_finite() || ref_y1 <= ref_y0 {
                ref_y0 = line_y0;
                ref_y1 = line_y1;
            }
            let ref_mid_y = 0.5 * (ref_y0 + ref_y1);
            let ref_h = (ref_y1 - ref_y0).max(1e-4);

            let first_span_font = seg[0].w.font_name.clone();
            let first_span_bold = seg[0].w.is_bold || is_bold_font_name(&first_span_font);

            let mut tokens: Vec<WordToken> = Vec::with_capacity(seg.len());
            let mut word_fonts: Vec<String> = Vec::with_capacity(seg.len());
            let mut full_text = String::new();
            let mut word_char_spans: Vec<(usize, usize)> = Vec::with_capacity(seg.len());

            for pw in seg {
                let sz = if pw.w.font_size > 0.0 {
                    pw.w.font_size
                } else {
                    9.0
                };
                let s_mid_y = 0.5 * (pw.bbox[1] + pw.bbox[3]);
                let is_sup = sz < line_med_size * 0.84
                    && pw.bbox[3] < ref_y1 - 0.14 * ref_h
                    && (s_mid_y < ref_mid_y - 0.045 * ref_h
                        || pw.bbox[3] < ref_y1 - 0.25 * ref_h);
                let is_bold = pw.w.is_bold || is_bold_font_name(&pw.w.font_name);
                let is_italic = pw.w.is_italic || is_italic_font_name(&pw.w.font_name);

                if !full_text.is_empty() {
                    full_text.push(' ');
                }
                let start_b = full_text.len();
                full_text.push_str(&pw.text);
                let end_b = full_text.len();

                word_fonts.push(pw.w.font_name.clone());
                tokens.push(WordToken {
                    text: pw.text,
                    bbox: pw.bbox,
                    line_idx: raw_line_idx,
                    font_size: sz,
                    is_bold,
                    is_italic,
                    is_superscript: is_sup,
                    char_x: pw.char_x,
                });
                word_char_spans.push((start_b, end_b));
            }

            let seg_obj = LineSegment {
                tokens,
                bbox: [line_x0, line_y0, line_x1, line_y1],
                font_size: line_med_size,
                first_span_bold,
                first_span_font,
            };

            line_blocks.push(RawLine {
                block: TextBlock {
                    page: page.page,
                    bbox: seg_obj.bbox,
                    text: full_text,
                    words: seg_obj.tokens,
                    word_char_spans,
                    font_size: seg_obj.font_size,
                    first_span_bold: seg_obj.first_span_bold,
                    first_span_font: seg_obj.first_span_font,
                    role: "body".to_string(),
                    section: None,
                    column: 0,
                },
                word_fonts,
            });
        }
    }

    line_blocks
}

const REF_AUTHOR_START: &str = r"(?:[A-Z\u{00C0}-\u{024F}]|(?:de|del|della|van|von|la|le|da|di|du|ten|ter)\s+[A-Za-z\u{00C0}-\u{024F}]|(?:d['\u{2019}]|l['\u{2019}]|al-|el-)[A-Za-z\u{00C0}-\u{024F}])";

static PRE_MERGE_FIG_START_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)^(?:\d{1,4}\s+)?(?:Extended\s+Data\s+|Supplementary\s+|Supplemental\s+)?(?:Fig\.?|Figure)\s*S?\d+\b",
    )
    .unwrap()
});

static PRE_MERGE_HEAD_BREAK_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)^(?:\d{1,4}\s+)?(?:References(?:\s+and\s+Notes)?|Reference\s+list|Bibliography|Literature\s+Cited|Works\s+Cited|Abstract|Introduction|Results|Discussion|Methods|Materials\s+and\s+Methods|Online\s+Methods|(?:(?:Resource|Article)\s+)?STAR\s*[★\*+\u{2726}•·]?\s*Methods|Key\s+Resources\s+Table|Acknowledgements?|Figure\s+Legends?)\b",
    )
    .unwrap()
});

static PRE_MERGE_NUM_REF_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(&format!(r"^(?:\[|\()?\d{{1,3}}(?:\.|\]|\))\s+{REF_AUTHOR_START}")).unwrap()
});

/// Group tightly spaced consecutive visual lines within the same column into PyMuPDF-like
/// paragraph `TextBlock`s before header/heading/reference/caption classification.
fn group_lines_into_blocks(sorted_lines: Vec<TextBlock>) -> Vec<TextBlock> {
    let mut blocks: Vec<TextBlock> = Vec::with_capacity(sorted_lines.len());

    for line in sorted_lines {
        let b_trim = line.text.trim();
        let b_in_edge = line.bbox[3] < 0.062 || line.bbox[1] > 0.945;

        let should_merge = if let Some(prev) = blocks.last() {
            let a_in_edge = prev.bbox[3] < 0.062 || prev.bbox[1] > 0.945;
            if a_in_edge || b_in_edge || prev.text.len() > 2600 {
                false
            } else if PRE_MERGE_HEAD_BREAK_RE.is_match(b_trim)
                || PRE_MERGE_NUM_REF_RE.is_match(b_trim)
            {
                false
            } else if PRE_MERGE_FIG_START_RE.is_match(b_trim) && {
                let prev_trim = prev.text.trim();
                let prev_mid_sentence = prev_trim.chars().count() >= 25
                    && (prev.bbox[2] - prev.bbox[0]) >= 0.25
                    && !HEADING_EXACT_RE.is_match(prev_trim)
                    && !matches!(
                        prev_trim.chars().next_back(),
                        Some('.' | '!' | '?' | ':' | ')' | ']' | '"' | '\u{201d}')
                    );
                !prev_mid_sentence
            } {
                false
            } else if prev.first_span_bold
                && !line.first_span_bold
                && prev.text.trim().len() < 70
                && !prev.text.trim().ends_with('.')
                && prev.words.iter().map(|w| w.line_idx).collect::<HashSet<_>>().len() == 1
            {
                // Standalone bold heading line followed by non-bold body line
                false
            } else {
                let line_h = (line.bbox[3] - line.bbox[1]).max(1e-4);
                let gap = line.bbox[1] - prev.bbox[3];
                let ov = prev.bbox[2].min(line.bbox[2]) - prev.bbox[0].max(line.bbox[0]);
                let narrow = (prev.bbox[2] - prev.bbox[0])
                    .min(line.bbox[2] - line.bbox[0])
                    .max(1e-4);
                let dx_left = line.bbox[0] - prev.bbox[0];
                // Keep flush-left lines together; allow first-line paragraph indent (prev right-indented
                // relative to line) ONLY on the very first line, while preserving hanging indents (dx_left >= 0.008)
                let prev_single_line = prev
                    .words
                    .first()
                    .zip(prev.words.last())
                    .is_some_and(|(f, l)| f.line_idx == l.line_idx);
                let left_aligned = dx_left.abs() <= 0.008
                    || (prev_single_line && dx_left < -0.006 && dx_left >= -0.035);
                let same_col = ov > 0.55 * narrow && left_aligned;
                let col_right = prev.bbox[2].max(line.bbox[2]);
                let font_ok = (prev.font_size - line.font_size).abs() <= 0.8
                    || line
                        .words
                        .iter()
                        .any(|w| (w.font_size - prev.font_size).abs() <= 0.8);
                same_col
                    && gap >= -0.25 * line_h
                    && gap <= 0.65 * line_h
                    && font_ok
                    && !ends_paragraph(prev, col_right)
            }
        } else {
            false
        };

        if should_merge {
            let combined = concat_blocks(blocks.last().unwrap(), &line);
            *blocks.last_mut().unwrap() = combined;
        } else {
            blocks.push(line);
        }
    }

    blocks
}

static REF_SPLIT_HEAD_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)^(?:References(?:\s+and\s+Notes)?|Reference\s+list|Bibliography|Literature\s+Cited|Works\s+Cited)\b",
    )
    .unwrap()
});

static NUM_REF_START_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(&format!(r"^\d{{1,3}}\.\s+{REF_AUTHOR_START}")).unwrap());

/// Sort blocks on a page in multi-column (2-col and 3-col) aware reading order.
pub(crate) fn sort_reading_order(mut blocks: Vec<TextBlock>) -> Vec<TextBlock> {
    if blocks.is_empty() {
        return blocks;
    }

    let non_hf_idxs: Vec<usize> = blocks
        .iter()
        .enumerate()
        .filter(|(_, b)| b.role != "header_footer" && !(b.bbox[3] < 0.062 || b.bbox[1] > 0.945))
        .map(|(i, _)| i)
        .collect();

    // Detect genuine 3-column layout (e.g. JCI 3-column References pages).
    // Require distinct left-edge (`bbox[0]`) columns and genuine text-like blocks so short
    // trailing lines or tiny figure labels/ticks never falsely trigger 3-column mode.
    let mut c3_0 = Vec::new();
    let mut c3_1 = Vec::new();
    let mut c3_2 = Vec::new();
    for &i in &non_hf_idxs {
        let b = &blocks[i];
        let bw = b.bbox[2] - b.bbox[0];
        if bw >= 0.10 && bw < 0.34 && b.text.trim().chars().count() >= 15 {
            if b.bbox[0] < 0.25 && b.bbox[2] <= 0.38 {
                c3_0.push(i);
            } else if b.bbox[0] >= 0.31 && b.bbox[0] <= 0.46 && b.bbox[2] <= 0.69 {
                c3_1.push(i);
            } else if b.bbox[0] >= 0.61 {
                c3_2.push(i);
            }
        }
    }
    let is_three_col = c3_0.len() >= 2
        && c3_1.len() >= 2
        && c3_2.len() >= 2
        && (c3_0.len() + c3_1.len() + c3_2.len()) >= 6;

    // Detect genuine two-column layout (including mega-block pages with 1 tall block per column like NAR)
    let left_col: Vec<usize> = non_hf_idxs
        .iter()
        .copied()
        .filter(|&i| {
            let b = &blocks[i];
            b.bbox[2] <= 0.53 && (b.bbox[2] - b.bbox[0]) < 0.48
        })
        .collect();
    let right_col: Vec<usize> = non_hf_idxs
        .iter()
        .copied()
        .filter(|&i| {
            let b = &blocks[i];
            b.bbox[0] >= 0.47 && (b.bbox[2] - b.bbox[0]) < 0.48
        })
        .collect();

    let mut has_tall_pair = false;
    'outer: for &li in &left_col {
        for &ri in &right_col {
            let lb = &blocks[li];
            let rb = &blocks[ri];
            let ov_y = lb.bbox[3].min(rb.bbox[3]) - lb.bbox[1].max(rb.bbox[1]);
            if ov_y >= 0.25 {
                has_tall_pair = true;
                break 'outer;
            }
        }
    }
    let is_two_col = (left_col.len() >= 2 && right_col.len() >= 2) || has_tall_pair;

    if !is_two_col && !is_three_col {
        blocks.sort_by(|a, b| {
            let ay = (a.bbox[1] * 1000.0).round() as i32;
            let by = (b.bbox[1] * 1000.0).round() as i32;
            ay.cmp(&by).then_with(|| {
                let ax = (a.bbox[0] * 1000.0).round() as i32;
                let bx = (b.bbox[0] * 1000.0).round() as i32;
                ax.cmp(&bx)
            })
        });
        return blocks;
    }

    if is_three_col {
        let mut c3_set: HashSet<usize> = HashSet::new();
        let mut three_y_start = f32::INFINITY;
        for &i in c3_0.iter().chain(c3_1.iter()).chain(c3_2.iter()) {
            c3_set.insert(i);
            three_y_start = three_y_start.min(blocks[i].bbox[1]);
        }
        let mut above: Vec<TextBlock> = Vec::new();
        let mut below: Vec<TextBlock> = Vec::new();
        for (i, b) in blocks.into_iter().enumerate() {
            if b.bbox[3] <= three_y_start + 0.02 && !c3_set.contains(&i) {
                above.push(b);
            } else {
                below.push(b);
            }
        }
        let ordered_above = if !above.is_empty() && !below.is_empty() {
            sort_reading_order(above)
        } else {
            above.sort_by(|a, b| a.bbox[1].total_cmp(&b.bbox[1]));
            above
        };

        // Partition `below` into horizontal bands around wide blocks (`width >= 0.48`) so
        // full-width caption lines are never shredded away from short trailing wrapped lines,
        // while middle-column 3-col lines (`x ~ 0.34..0.63`) and 2-column lines (`width ~ 0.38..0.44`)
        // stay grouped in their own columns rather than interleaving row-by-row.
        let mut wide: Vec<TextBlock> = Vec::new();
        let mut narrow3: Vec<TextBlock> = Vec::new();
        let mut hf_below: Vec<TextBlock> = Vec::new();
        for b in below {
            if b.role == "header_footer" {
                hf_below.push(b);
            } else if (b.bbox[2] - b.bbox[0]) >= 0.48 {
                wide.push(b);
            } else {
                narrow3.push(b);
            }
        }
        wide.sort_by(|a, b| {
            a.bbox[1]
                .total_cmp(&b.bbox[1])
                .then_with(|| a.bbox[0].total_cmp(&b.bbox[0]))
        });

        enum Band3 {
            Narrow(f32, f32),
            Wide(usize),
        }
        let mut bands3: Vec<Band3> = Vec::new();
        let mut prev_y = -0.1f32;
        for (wi, wb) in wide.iter().enumerate() {
            let wy0 = wb.bbox[1];
            if wy0 > prev_y {
                bands3.push(Band3::Narrow(prev_y, wy0));
            }
            bands3.push(Band3::Wide(wi));
            prev_y = prev_y.max(wy0);
        }
        bands3.push(Band3::Narrow(prev_y, 1.2));

        let mut wide_slots: Vec<Option<TextBlock>> = wide.into_iter().map(Some).collect();
        let mut narrow_slots: Vec<Option<TextBlock>> = narrow3.into_iter().map(Some).collect();
        let mut out = ordered_above;

        for band in bands3 {
            match band {
                Band3::Wide(wi) => {
                    if let Some(mut wb) = wide_slots[wi].take() {
                        wb.column = 0;
                        out.push(wb);
                    }
                }
                Band3::Narrow(y_lo, y_hi) => {
                    let mut cols3: [Vec<TextBlock>; 3] = [Vec::new(), Vec::new(), Vec::new()];
                    for slot in &mut narrow_slots {
                        let in_band = slot.as_ref().is_some_and(|b| {
                            let mid_y = 0.5 * (b.bbox[1] + b.bbox[3]);
                            mid_y >= y_lo && mid_y < y_hi
                        });
                        if in_band {
                            let mut b = slot.take().unwrap();
                            let ci = if b.bbox[0] < 0.31 {
                                0
                            } else if b.bbox[0] < 0.61 {
                                1
                            } else {
                                2
                            };
                            b.column = ci;
                            cols3[ci].push(b);
                        }
                    }
                    for col in &mut cols3 {
                        col.sort_by(|a, b| a.bbox[1].total_cmp(&b.bbox[1]));
                    }
                    for col in cols3 {
                        out.extend(col);
                    }
                }
            }
        }

        for slot in narrow_slots {
            if let Some(b) = slot {
                out.push(b);
            }
        }
        hf_below.sort_by(|a, b| a.bbox[1].total_cmp(&b.bbox[1]));
        out.extend(hf_below);
        return out;
    }

    // Two-column layout: partition into horizontal bands separated by full-width blocks
    let mut full_width: Vec<TextBlock> = Vec::new();
    let mut narrow: Vec<TextBlock> = Vec::new();
    for b in blocks {
        let is_fw = (b.bbox[2] - b.bbox[0]) >= 0.55 || (b.bbox[0] < 0.44 && b.bbox[2] > 0.56);
        if is_fw {
            full_width.push(b);
        } else {
            narrow.push(b);
        }
    }
    full_width.sort_by(|a, b| a.bbox[1].total_cmp(&b.bbox[1]));

    // Virtual horizontal band divider for left-column References heading below balanced 2-col body
    let mut ref_split_ys: Vec<f32> = Vec::new();
    for b in &narrow {
        let st = b.text.trim();
        if b.role != "header_footer"
            && b.bbox[2] <= 0.53
            && b.bbox[1] > 0.25
            && st.len() < 36
            && REF_SPLIT_HEAD_RE.is_match(st)
        {
            let right_above: Vec<&TextBlock> = narrow
                .iter()
                .filter(|ob| {
                    ob.role != "header_footer" && ob.bbox[0] >= 0.47 && ob.bbox[3] < b.bbox[1] - 0.01
                })
                .collect();
            let right_looks_like_refs = right_above
                .iter()
                .any(|ob| NUM_REF_START_RE.is_match(ob.text.trim()));
            if !right_above.is_empty() && !right_looks_like_refs {
                ref_split_ys.push(b.bbox[1] - 0.005);
            }
        }
    }

    enum SplitEvent {
        FullWidth(usize),
        VirtualY(f32),
    }
    let mut split_events: Vec<(f32, SplitEvent)> = full_width
        .iter()
        .enumerate()
        .map(|(i, fw)| (fw.bbox[1], SplitEvent::FullWidth(i)))
        .collect();
    for sy in ref_split_ys {
        split_events.push((sy, SplitEvent::VirtualY(sy)));
    }
    split_events.sort_by(|a, b| a.0.total_cmp(&b.0));

    enum BandKind {
        Narrow(f32, f32),
        FullWidth(usize),
    }
    let mut bands: Vec<BandKind> = Vec::new();
    let mut prev_y = -0.1f32;
    for (ev_y, ev) in split_events {
        if ev_y > prev_y {
            bands.push(BandKind::Narrow(prev_y, ev_y));
        }
        match ev {
            SplitEvent::FullWidth(fw_idx) => {
                let fw_y1 = full_width[fw_idx].bbox[3];
                bands.push(BandKind::FullWidth(fw_idx));
                prev_y = prev_y.max(fw_y1);
            }
            SplitEvent::VirtualY(vy) => {
                prev_y = prev_y.max(vy);
            }
        }
    }
    bands.push(BandKind::Narrow(prev_y, 1.2));

    let mut fw_slots: Vec<Option<TextBlock>> = full_width.into_iter().map(Some).collect();
    let mut narrow_slots: Vec<Option<TextBlock>> = narrow.into_iter().map(Some).collect();
    let mut ordered: Vec<TextBlock> = Vec::with_capacity(fw_slots.len() + narrow_slots.len());

    for band in bands {
        match band {
            BandKind::FullWidth(fw_idx) => {
                if let Some(mut fw) = fw_slots[fw_idx].take() {
                    fw.column = 0;
                    ordered.push(fw);
                }
            }
            BandKind::Narrow(y_lo, y_hi) => {
                let mut left: Vec<TextBlock> = Vec::new();
                let mut right: Vec<TextBlock> = Vec::new();
                for slot in &mut narrow_slots {
                    let in_band = slot.as_ref().is_some_and(|b| {
                        let mid_y = 0.5 * (b.bbox[1] + b.bbox[3]);
                        mid_y >= y_lo && mid_y < y_hi
                    });
                    if in_band {
                        let mut b = slot.take().unwrap();
                        let mid_x = 0.5 * (b.bbox[0] + b.bbox[2]);
                        if mid_x < 0.50 {
                            b.column = 0;
                            left.push(b);
                        } else {
                            b.column = 1;
                            right.push(b);
                        }
                    }
                }
                left.sort_by(|a, b| a.bbox[1].total_cmp(&b.bbox[1]));
                right.sort_by(|a, b| a.bbox[1].total_cmp(&b.bbox[1]));
                ordered.extend(left);
                ordered.extend(right);
            }
        }
    }

    for slot in narrow_slots {
        if let Some(b) = slot {
            ordered.push(b);
        }
    }

    ordered
}

static HDR_PATTERN_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)^(?:\d{1,4}(?:\s*/\s*\d{1,4})?|(?:Article|Letter|Review|Resource|Report|Short\s+article|Research\s+article|Original\s+Article|Brief\s+Communication|Perspective|Analysis|Correspondence|OPEN\s+ACCESS|RESEARCH\s+ARTICLE|LETTER\s+RESEARCH))$|(?:https?://|doi\s*:|10\.\d{4,9}/|bioRxiv|medRxiv|preprint|CC-BY|All\s+rights\s+reserved|copyright|©|Publishers?\s+Limited|Author\s+manuscript|downloaded\s+from|\bVol\.?\s*\d+\b|\bISSN\b|\b(?:January|February|March|April|May|June|July|August|September|October|November|December)\s+\d{1,2},?\s+(?:19|20)\d{2}\b|\b(?:19|20)\d{2}\s*\|\s*Vol|(?:^|[^-])(?-i:\b(?:Nature|NATURE|Science|SCIENCE|Cell|CELL|Development|DEVELOPMENT|Developmental\s+Cell|Cell\s+Reports|eLife|PLOS|PNAS|EMBO|Nature\s+Communications)\b).*\b(?:19|20)\d{2}\b)",
    )
    .unwrap()
});

static HDR_ET_AL_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)\bet\s+al\.?\b").unwrap());

static HDR_HARD_BANNER_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)(?:bioRxiv|medRxiv|CC-BY|copyright|all\s+rights\s+reserved|doi\s*:\s*10\.|https?://doi\.org|10\.\d{4,9}/)",
    )
    .unwrap()
});

static DIGITS_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\d+").unwrap());
static WS_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\s+").unwrap());

static REF_FONT_TRIGGER_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)^(?:\d{1,4}\.?\s+)?(?:References(?:\s+and\s+Notes)?|Reference\s+List|Bibliography|Literature\s+Cited|Works\s+Cited)\s*:?(?:\s+\d{1,4})?$").unwrap()
});

static REF_FONT_BODY_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(&format!(
        r"^(?:\d{{1,4}}\.?\s+)?(?i:References(?:\s+and\s+Notes)?|Reference\s+List|Bibliography|Literature\s+Cited|Works\s+Cited)\s*:?\s+(?:\d{{1,3}}\.?\s+{REF_AUTHOR_START}|[A-Z][a-z]+[\s,])",
    ))
    .unwrap()
});

static CAP_FONT_SKIP_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)^(?:Fig\.?|Figure|Extended\s+Data|Supplementary)\s").unwrap()
});

static HEADING_EXACT_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)^(?:\d{1,4}\s+)?(?:Abstract|Introduction|Results|Discussion|Methods|Materials and Methods|Experimental Procedures|Online Methods|(?:(?:Resource|Article)\s+)?STAR\s*[★\*+\u{2726}•·]?\s*Methods|Key\s+Resources\s+Table|References|Acknowledgements|Acknowledgments|Data availability|Reporting summary|Supplementary Information|Supplemental Information|Supporting Information|Extended Data|Supplementary Figures?|Supplemental Figures?|Figure\s+Legends?|Figure\s+Captions?|Main\s+Figures?|Figures?|Supplementary\s+Figure\s+Legends?|Supplemental\s+Figure\s+Legends?|Appendix)$",
    )
    .unwrap()
});

static REF_HEAD_EXACT_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)^(?:\d{1,4}\.?\s+)?(?:References(?:\s+and\s+Notes)?|Reference\s+List|Bibliography|Literature\s+Cited|Works\s+Cited)\s*:?(?:\s+\d{1,4})?$",
    )
    .unwrap()
});

static REF_BODY_AFTER_HEAD_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(&format!(
        r"^(?:\d{{1,4}}\.?\s+)?(?i:References(?:\s+and\s+Notes)?|Reference\s+List|Bibliography|Literature\s+Cited|Works\s+Cited)\s*:?\s+(?:\d{{1,3}}\.?\s+{REF_AUTHOR_START}|[A-Z][A-Za-z\u{{00C0}}-\u{{024F}}'\-]+(?:,|\s+[A-Z]))",
    ))
    .unwrap()
});

static PANEL_ROW_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^[A-Za-z](?:\s+[A-Za-z]){0,8}$").unwrap());

static FIG_OR_TABLE_START_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)^(?:Fig|Figure|Extended Data\s+Fig|Supplementary\s+Fig|Supplemental\s+Fig|Table)\b",
    )
    .unwrap()
});

static EXIT_REF_HEADING_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)^(?:\d{1,4}\s+)?(?:Methods|Online Methods|(?:(?:Resource|Article)\s+)?STAR\s*[★\*+\u{2726}•·]?\s*Methods|Key\s+Resources\s+Table|Materials and Methods|Extended Data|Supplementary|Supplemental|Supporting Information|Figure\s+Legends?|Figure\s+Captions?|Main\s+Figures?|Figures?|Acknowledgements|Acknowledgments|Appendix)",
    )
    .unwrap()
});

static EXIT_REF_STAR_METHODS_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)^(?:(?:(?:Resource|Article)\s+)?STAR\s*[★\*+\u{2726}•·]?\s*Methods|Key\s+Resources\s+Table)\b")
        .unwrap()
});

static EXIT_REF_NATURE_ENDMATTER_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)^(?:Acknowledgements?|Author\s+contributions?|Competing\s+interests?|Reviewer\s+information|Peer\s+review\s+information|Additional\s+information|Publisher['\u{2019}]s\s+note)\b")
        .unwrap()
});

static EXIT_REF_EXT_CAP_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)^(?:Extended\s+Data|Supplementary|Supplemental)\s+(?:Fig\.?|Figure)\s*S?\d+[\s:\.\|\u{2014}\u{2013}]",
    )
    .unwrap()
});

static EXIT_REF_FIG_CAP_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)^(?:Fig\.?|Figure)\s*S?\d+(?:\s*[:\.\|\u{2014}\u{2013}]|\s*$)").unwrap()
});

static UNHEADED_EXIT_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)^(?:Methods|Online\s+Methods|(?:(?:Resource|Article)\s+)?STAR\s*[★\*+\u{2726}•·]?\s*Methods|Key\s+Resources\s+Table|Extended\s+Data|Supplementary|Supplemental|Figure\s+Legends?|Acknowledgements?|Author\s+Contributions?)\b",
    )
    .unwrap()
});

static UNHEADED_EXIT_UPPER_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"^(?:METHODS|ONLINE\s+METHODS|STAR\s*[★\*+\u{2726}•·]?\s*METHODS|KEY\s+RESOURCES\s+TABLE|Extended\s+Data\s+Figure\s+\d)\b").unwrap()
});

static UNHEADED_EXIT_SUPP_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)^(?:Extended\s+Data|Supplementary|Supplemental)\s+(?:Fig\.?|Figure)\s*S?\d+")
        .unwrap()
});

static REF_YEAR_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\b(?:19|20)\d{2}\b").unwrap());

static LEAD_NUM_DOT_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(&format!(
        r"^(?:\d{{1,4}}\s+)?(\d{{1,3}})\.(?:\s*$|\s+{REF_AUTHOR_START})"
    ))
    .unwrap()
});

static ANY_NUM_DOT_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(&format!(r"(?:^|\s)(\d{{1,3}})\.\s+{REF_AUTHOR_START}")).unwrap()
});

/// Extract reading-order sorted `TextBlock`s per 1-indexed page, plus median body font size.
pub fn extract_page_blocks(pages: &[InputPage]) -> (BTreeMap<usize, Vec<TextBlock>>, f32) {
    let mut blocks_by_page: BTreeMap<usize, Vec<TextBlock>> = BTreeMap::new();
    let total_pages = pages.len();

    let mut raw_lines_by_page: BTreeMap<usize, Vec<RawLine>> = BTreeMap::new();
    for page in pages {
        raw_lines_by_page.insert(page.page, build_raw_line_segments(page));
    }
    strip_document_margin_line_numbers(&mut raw_lines_by_page);

    for (pnum, raw_lines) in raw_lines_by_page {
        let line_blocks: Vec<TextBlock> = raw_lines.into_iter().map(|r| r.block).collect();
        let sorted_lines = sort_reading_order(line_blocks);
        let grouped = group_lines_into_blocks(sorted_lines);
        let final_sorted = sort_reading_order(grouped);
        blocks_by_page.insert(pnum, final_sorted);
    }

    // Identify genuine running headers & footers across pages
    let mut edge_sig_pages: HashMap<(u8, i32, String), HashSet<usize>> = HashMap::new();
    for (&pnum, pblocks) in &blocks_by_page {
        for tb in pblocks {
            let band = if tb.bbox[3] < 0.062 {
                1u8
            } else if tb.bbox[1] > 0.945 {
                2u8
            } else {
                0u8
            };
            if band == 0 {
                continue;
            }
            let low = tb.text.trim().to_lowercase();
            let ws_norm = WS_RE.replace_all(&low, " ");
            let sig = DIGITS_RE.replace_all(&ws_norm, "#").into_owned();
            let y_bin = (tb.bbox[1] * 35.0).round() as i32;
            edge_sig_pages
                .entry((band, y_bin, sig))
                .or_default()
                .insert(pnum);
        }
    }

    let mut body_font_samples: Vec<(f32, usize)> = Vec::new();
    let mut seen_refs_for_font = false;

    let page_keys: Vec<usize> = blocks_by_page.keys().copied().collect();
    for &pnum in &page_keys {
        if let Some(pblocks) = blocks_by_page.get_mut(&pnum) {
            for tb in pblocks.iter_mut() {
                let band = if tb.bbox[3] < 0.062 {
                    1u8
                } else if tb.bbox[1] > 0.945 {
                    2u8
                } else {
                    0u8
                };
                if band != 0 {
                    let txt_s = tb.text.trim();
                    let low = txt_s.to_lowercase();
                    let ws_norm = WS_RE.replace_all(&low, " ");
                    let sig = DIGITS_RE.replace_all(&ws_norm, "#").into_owned();
                    let y_bin = (tb.bbox[1] * 35.0).round() as i32;
                    let repeats_across_pages = [-1, 0, 1].iter().any(|&dy| {
                        edge_sig_pages
                            .get(&(band, y_bin + dy, sig.clone()))
                            .is_some_and(|s| s.len() >= 2)
                    });
                    let bbox_w = tb.bbox[2] - tb.bbox[0];
                    let is_num_ref_line = LEAD_NUM_DOT_RE.is_match(txt_s);
                    let is_wide_nonrepeat_top =
                        band == 1 && !repeats_across_pages && bbox_w > 0.65 && txt_s.len() > 60;
                    let is_et_al_hdr = txt_s.len() <= 55
                        && !is_num_ref_line
                        && HDR_ET_AL_RE.is_match(txt_s);
                    let matches_hdr = if !repeats_across_pages && is_num_ref_line {
                        false
                    } else if is_wide_nonrepeat_top {
                        HDR_HARD_BANNER_RE.is_match(txt_s)
                    } else {
                        repeats_across_pages
                            || HDR_PATTERN_RE.is_match(txt_s)
                            || is_et_al_hdr
                            || (band == 2 && total_pages <= 2)
                    };
                    if matches_hdr {
                        tb.role = "header_footer".to_string();
                    }
                }
            }

            for tb in pblocks.iter() {
                if tb.role == "header_footer" {
                    continue;
                }
                let st = tb.text.trim();
                if pnum > 1
                    && ((st.chars().count() < 42 && REF_FONT_TRIGGER_RE.is_match(st))
                        || REF_FONT_BODY_RE.is_match(st))
                {
                    seen_refs_for_font = true;
                }
                if !seen_refs_for_font
                    && st.chars().count() > 100
                    && !CAP_FONT_SKIP_RE.is_match(st)
                {
                    body_font_samples.push((tb.font_size, st.chars().count()));
                }
            }
        }
    }

    if body_font_samples.is_empty() {
        for pblocks in blocks_by_page.values() {
            for tb in pblocks {
                let len = tb.text.chars().count();
                if tb.role != "header_footer" && len > 80 {
                    body_font_samples.push((tb.font_size, len));
                }
            }
        }
    }

    let median_body_size = if !body_font_samples.is_empty() {
        body_font_samples.sort_by(|a, b| a.0.total_cmp(&b.0));
        let total_w: usize = body_font_samples.iter().map(|s| s.1).sum();
        let mut acc_w = 0usize;
        let mut med = body_font_samples[body_font_samples.len() / 2].0;
        for &(sz, w) in &body_font_samples {
            acc_w += w;
            if (acc_w as f32) >= (total_w as f32) * 0.5 {
                med = sz;
                break;
            }
        }
        med
    } else {
        9.0
    };

    // Tag headings, sections, and References section across pages
    let mut current_section = Some("Abstract / Introduction".to_string());
    let mut in_references = false;

    for &pnum in &page_keys {
        if let Some(pblocks) = blocks_by_page.get_mut(&pnum) {
            for tb in pblocks.iter_mut() {
                if tb.role == "header_footer" {
                    continue;
                }
                let stripped = tb.text.trim();
                let slen = stripped.chars().count();

                let is_ref_head_exact = slen < 36 && REF_HEAD_EXACT_RE.is_match(stripped);
                let is_ref_body_after_head = REF_BODY_AFTER_HEAD_RE.is_match(stripped);
                if is_ref_head_exact || is_ref_body_after_head {
                    in_references = true;
                    current_section = Some("References".to_string());
                    if is_ref_head_exact {
                        tb.role = "heading".to_string();
                        tb.section = current_section.clone();
                        continue;
                    }
                    tb.role = "reference".to_string();
                    tb.section = current_section.clone();
                    continue;
                }

                if slen < 90
                    && (HEADING_EXACT_RE.is_match(stripped)
                        || (tb.first_span_bold
                            && tb.font_size >= median_body_size * 1.05
                            && slen < 75
                            && !stripped.ends_with('.')
                            && !PANEL_ROW_RE.is_match(stripped)
                            && !FIG_OR_TABLE_START_RE.is_match(stripped)))
                {
                    if EXIT_REF_HEADING_RE.is_match(stripped) {
                        in_references = false;
                    }
                    tb.role = "heading".to_string();
                    current_section = Some(stripped.to_string());
                    tb.section = current_section.clone();
                    continue;
                }

                // Defensive fallback: Cell Press STAR+METHODS / KEY RESOURCES TABLE, Nature end-matter, or figure captions after References exit reference mode
                if in_references
                    && (EXIT_REF_STAR_METHODS_RE.is_match(stripped)
                        || (tb.first_span_bold && EXIT_REF_NATURE_ENDMATTER_RE.is_match(stripped))
                        || EXIT_REF_EXT_CAP_RE.is_match(stripped)
                        || (EXIT_REF_FIG_CAP_RE.is_match(stripped)
                            && (tb.first_span_bold
                                || tb.font_size >= median_body_size * 1.15
                                || slen <= 14)))
                {
                    in_references = false;
                }

                if in_references {
                    tb.role = "reference".to_string();
                }
                tb.section = current_section.clone();
            }
        }
    }

    // Unheaded numbered bibliography fallback
    let has_tagged_refs = blocks_by_page
        .values()
        .any(|pb| pb.iter().any(|b| b.role == "reference"));
    if !has_tagged_refs && total_pages >= 2 {
        tag_unheaded_numbered_references(&mut blocks_by_page);
    }

    (blocks_by_page, median_body_size)
}

fn tag_unheaded_numbered_references(blocks_by_page: &mut BTreeMap<usize, Vec<TextBlock>>) {
    // Collect `(page_num, block_idx)` for all non-header/footer blocks in reading order
    let mut flat_refs: Vec<(usize, usize)> = Vec::new();
    for (&p, pblocks) in blocks_by_page.iter() {
        for (bi, b) in pblocks.iter().enumerate() {
            if b.role != "header_footer" {
                flat_refs.push((p, bi));
            }
        }
    }
    if flat_refs.is_empty() {
        return;
    }

    let window_has_bib_sequence =
        |blocks_map: &BTreeMap<usize, Vec<TextBlock>>, start_idx: usize, first_n: usize| -> bool {
            let end_idx = (start_idx + 18).min(flat_refs.len());
            let mut window = String::new();
            for &(p, bi) in &flat_refs[start_idx..end_idx] {
                if !window.is_empty() {
                    window.push(' ');
                }
                window.push_str(blocks_map[&p][bi].text.trim());
            }
            let mut hits = 0usize;
            for k in first_n..(first_n + 5) {
                let mut found_k = false;
                for caps in ANY_NUM_DOT_RE.captures_iter(&window) {
                    if caps
                        .get(1)
                        .and_then(|m| m.as_str().parse::<usize>().ok())
                        == Some(k)
                    {
                        found_k = true;
                        break;
                    }
                }
                if found_k {
                    hits += 1;
                }
            }
            let yrs = REF_YEAR_RE.find_iter(&window).count();
            hits >= 3 && yrs >= 3
        };

    let mut in_ref = false;
    let mut expected_next_start = 1usize;
    let mut max_num_seen = 0usize;

    for idx in 0..flat_refs.len() {
        let (p, bi) = flat_refs[idx];
        if p < 2 {
            continue;
        }
        let st = blocks_by_page[&p][bi].text.trim().to_string();
        let cur_role = blocks_by_page[&p][bi].role.clone();

        if !in_ref {
            let mut cand_n: Option<usize> = None;
            if let Some(caps) = LEAD_NUM_DOT_RE.captures(&st) {
                if let Ok(cn) = caps[1].parse::<usize>() {
                    if expected_next_start == 1 && cn == 1 {
                        cand_n = Some(1);
                    } else if max_num_seen >= 10 && cn > max_num_seen && cn <= max_num_seen + 5 {
                        cand_n = Some(cn);
                    }
                }
            }
            if let Some(cn) = cand_n {
                if window_has_bib_sequence(blocks_by_page, idx, cn) {
                    in_ref = true;
                    let tb = &mut blocks_by_page.get_mut(&p).unwrap()[bi];
                    tb.role = "reference".to_string();
                    tb.section = Some("References".to_string());
                    for caps in ANY_NUM_DOT_RE.captures_iter(&st) {
                        if let Ok(nv) = caps[1].parse::<usize>() {
                            if nv > max_num_seen && nv <= max_num_seen + 15 {
                                max_num_seen = nv;
                            }
                        }
                    }
                }
            }
        } else {
            if (cur_role == "heading" && UNHEADED_EXIT_RE.is_match(&st))
                || UNHEADED_EXIT_UPPER_RE.is_match(&st)
                || UNHEADED_EXIT_SUPP_RE.is_match(&st)
            {
                in_ref = false;
                expected_next_start = max_num_seen + 1;
                continue;
            }
            let tb = &mut blocks_by_page.get_mut(&p).unwrap()[bi];
            tb.role = "reference".to_string();
            tb.section = Some("References".to_string());
            for caps in ANY_NUM_DOT_RE.captures_iter(&st) {
                if let Ok(nv) = caps[1].parse::<usize>() {
                    if nv > max_num_seen && nv <= max_num_seen + 15 {
                        max_num_seen = nv;
                    }
                }
            }
        }
    }
}

static DOI_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r#"(?i)\b(10\.\d{4,9}/[^\s,;)\]>"'<]+)"#).unwrap());

static TITLE_BANNER_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)^(?:Article|Letter|Research(?:\s+Article)?|Brief\s+Communication|Perspective|Review|Nature|bioRxiv|doi:|https?://)",
    )
    .unwrap()
});

static XMP_DOI_TAG_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?is)<(?:prism:doi|pdfx:doi|dc:identifier)[^>]*>\s*(?:doi:)?\s*(10\.\d{4,9}/[^<\s]+)\s*</").unwrap()
});

static XMP_TITLE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?is)<dc:title[^>]*>.*?<rdf:li[^>]*>([^<]{10,400})</rdf:li>").unwrap()
});

static XMP_CREATOR_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?is)<dc:creator[^>]*>(.*?)</dc:creator>").unwrap()
});

static XMP_LI_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?is)<rdf:li[^>]*>([^<]+)</rdf:li>").unwrap());

fn clean_doi(raw: &str) -> String {
    raw.trim()
        .trim_end_matches(|c: char| matches!(c, '.' | ',' | ';' | ')'))
        .to_string()
}

/// Extract clean `(title, authors, doi)` locally from page 1–2 words/links, PDF info metadata,
/// XMP XML metadata, and filename fallback.
pub fn extract_local_metadata(
    pages: &[InputPage],
    pdf_title: &str,
    pdf_author: &str,
    xmp_xml: &str,
    filename: &str,
) -> (String, String, Option<String>) {
    let meta_title = pdf_title.trim();
    let meta_author = pdf_author.trim();

    // 1. DOI search: first 2 pages text -> links -> XMP XML
    let mut doi: Option<String> = None;
    for page in pages.iter().take(2) {
        let joined: String = page
            .words
            .iter()
            .map(|w| w.text.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        if let Some(caps) = DOI_RE.captures(&joined) {
            doi = Some(clean_doi(&caps[1]));
            break;
        }
        for (url, _) in &page.links {
            if let Some(caps) = DOI_RE.captures(url) {
                doi = Some(clean_doi(&caps[1]));
                break;
            }
        }
        if doi.is_some() {
            break;
        }
    }
    if doi.is_none() && !xmp_xml.is_empty() {
        if let Some(caps) = XMP_DOI_TAG_RE.captures(xmp_xml) {
            doi = Some(clean_doi(&caps[1]));
        } else if let Some(caps) = DOI_RE.captures(xmp_xml) {
            doi = Some(clean_doi(&caps[1]));
        }
    }

    // 2. Title heuristic from page 1 largest-font lines in top 45% of page
    let mut title = String::new();
    if let Some(p1) = pages.first() {
        let needs_norm = page_needs_normalization(p1);
        let mut by_line: BTreeMap<usize, Vec<(f32, f32, &str, f32)>> = BTreeMap::new();
        for w in &p1.words {
            let bb = norm_rect(w.bbox, p1, needs_norm);
            if bb[1] > 0.45 {
                continue;
            }
            by_line
                .entry(w.line_idx)
                .or_default()
                .push((bb[0], bb[1], w.text.as_str(), w.font_size));
        }

        let mut cand_lines: Vec<(f32, f32, String)> = Vec::new();
        for (_, mut items) in by_line {
            items.sort_by(|a, b| a.0.total_cmp(&b.0));
            let y_norm = items
                .iter()
                .map(|x| x.1)
                .fold(f32::INFINITY, f32::min);
            let max_sz = items
                .iter()
                .filter(|x| !x.2.trim().is_empty())
                .map(|x| x.3)
                .fold(0.0f32, f32::max);
            let raw_line: String = items
                .iter()
                .map(|x| x.2)
                .collect::<Vec<_>>()
                .join(" ");
            let norm_line = normalize_chars(&raw_line);
            let ltxt = WS_RE.replace_all(norm_line.trim(), " ").into_owned();
            if ltxt.chars().count() < 8 || TITLE_BANNER_RE.is_match(&ltxt) {
                continue;
            }
            if max_sz >= 11.5 {
                cand_lines.push((y_norm, max_sz, ltxt));
            }
        }
        if !cand_lines.is_empty() {
            let top_sz = cand_lines
                .iter()
                .map(|c| c.1)
                .fold(0.0f32, f32::max);
            let mut title_lines: Vec<(f32, f32, String)> = cand_lines
                .into_iter()
                .filter(|c| c.1 >= top_sz * 0.88)
                .collect();
            title_lines.sort_by(|a, b| a.0.total_cmp(&b.0));
            title = title_lines
                .into_iter()
                .take(4)
                .map(|c| c.2)
                .collect::<Vec<_>>()
                .join(" ");
        }
    }

    if title.chars().count() < 12 && !xmp_xml.is_empty() {
        if let Some(caps) = XMP_TITLE_RE.captures(xmp_xml) {
            let xt = caps[1].trim();
            if xt.chars().count() > 10 && !xt.to_ascii_lowercase().ends_with(".pdf") {
                title = xt.to_string();
            }
        }
    }
    if title.chars().count() < 12
        && meta_title.chars().count() > 10
        && !meta_title.to_ascii_lowercase().ends_with(".pdf")
    {
        title = meta_title.to_string();
    }
    if title.is_empty() {
        let stem = filename
            .rsplit_once('.')
            .map(|(s, _)| s)
            .unwrap_or(filename);
        title = stem.replace('_', " ");
    }

    title = WS_RE.replace_all(title.trim(), " ").into_owned();
    if title.chars().count() > 260 {
        let mut clipped: String = title.chars().take(257).collect();
        clipped.push_str("...");
        title = clipped;
    }

    // 3. Authors extraction
    let mut authors = meta_author.to_string();
    if authors.is_empty() && !xmp_xml.is_empty() {
        if let Some(caps) = XMP_CREATOR_RE.captures(xmp_xml) {
            let inner = &caps[1];
            let names: Vec<String> = XMP_LI_RE
                .captures_iter(inner)
                .map(|c| c[1].trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            if !names.is_empty() {
                authors = names.join(", ");
            }
        }
    }
    if authors.is_empty() {
        if let Some(p1) = pages.first() {
            let line_blocks = build_line_segments(p1);
            let grouped = group_lines_into_blocks(sort_reading_order(line_blocks));
            for b in grouped {
                let st = b.text.trim();
                if b.bbox[1] >= 0.14
                    && b.bbox[1] <= 0.42
                    && st.contains(',')
                    && st.chars().count() < 500
                    && st != title
                {
                    let cleaned = WS_RE.replace_all(st, " ");
                    authors = cleaned.chars().take(220).collect();
                    break;
                }
            }
        }
    }

    (title, authors, doi)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_word(text: &str, bbox: [f32; 4], font_size: f32, line_idx: usize) -> InputWord {
        InputWord {
            text: text.to_string(),
            bbox,
            char_x: Vec::new(),
            font_size,
            font_name: "Helvetica".to_string(),
            is_bold: false,
            is_italic: false,
            line_idx,
        }
    }

    #[test]
    fn test_normalize_chars_and_sub_bbox() {
        assert_eq!(normalize_chars("pro\u{fb01}le\u{00ad}s"), "profiles");
        let tok = WordToken {
            text: "(Fig.2a).".to_string(),
            bbox: [0.1, 0.2, 0.28, 0.22],
            line_idx: 0,
            font_size: 9.0,
            is_bold: false,
            is_italic: false,
            is_superscript: false,
            char_x: (0..=9).map(|i| 0.1 + i as f32 * 0.02).collect(),
        };
        let sub = token_sub_bbox(&tok, 1, 7); // "Fig.2a"
        assert!((sub[0] - 0.12).abs() < 1e-4);
        assert!((sub[2] - 0.24).abs() < 1e-4);
    }

    #[test]
    fn test_extract_sentence_excerpt_scientific_abbrevs() {
        // Sentence >= 90 chars with scientific abbreviations (Fig., decimal 3.5): should keep exact sentence
        let txt = "We performed analysis as described previously (Smith et al., 2020). As shown in Fig. 2a, relative transcript expression increased by 3.5 fold in mutant embryos compared to sibling controls. Control levels remained unchanged.";
        let m_s = txt.find("Fig. 2a").unwrap();
        let m_e = m_s + "Fig. 2a".len();
        let (excerpt, hl_s, hl_e, abs_s, abs_e) = extract_sentence_excerpt(txt, m_s, m_e, 460);
        assert!(excerpt.starts_with("As shown in Fig. 2a"));
        assert!(excerpt.ends_with("sibling controls."));
        assert_eq!(&excerpt[hl_s..hl_e], "Fig. 2a");
        assert_eq!(&txt[abs_s..abs_e], excerpt);

        // Short sentence (< 90 chars) should prepend previous complete sentence without splitting on `et al.`
        let short_txt = "We performed analysis as described previously (Smith et al., 2020). Expression rose in Fig. 2a.";
        let ms2 = short_txt.find("Fig. 2a").unwrap();
        let me2 = ms2 + "Fig. 2a".len();
        let (ex2, hs2, he2, _, _) = extract_sentence_excerpt(short_txt, ms2, me2, 460);
        assert!(ex2.starts_with("We performed analysis"));
        assert_eq!(&ex2[hs2..he2], "Fig. 2a");
    }

    #[test]
    fn test_two_column_reading_order_and_hyphen_merge() {
        let p = InputPage {
            page: 1,
            width: 612.0,
            height: 792.0,
            words: vec![
                mk_word("differen-", [0.08, 0.20, 0.44, 0.215], 9.5, 0),
                mk_word("Right", [0.54, 0.20, 0.70, 0.215], 9.5, 0),
                mk_word("tiation", [0.08, 0.22, 0.25, 0.235], 9.5, 1),
                mk_word("column", [0.54, 0.22, 0.72, 0.235], 9.5, 1),
                mk_word("proceeds", [0.08, 0.30, 0.30, 0.315], 9.5, 2),
                mk_word("continues", [0.54, 0.30, 0.78, 0.315], 9.5, 2),
            ],
            objects: vec![],
            links: vec![],
        };
        let (mut map, _med) = extract_page_blocks(&[p]);
        merge_body_paragraphs(&mut map);
        let blocks = &map[&1];
        assert!(blocks[0].text.contains("differentiation"));
        // Left column blocks should precede right column blocks
        let diff_idx = blocks
            .iter()
            .position(|b| b.text.contains("differentiation"))
            .unwrap();
        let right_idx = blocks.iter().position(|b| b.text.contains("Right")).unwrap();
        assert!(diff_idx < right_idx);
    }

    #[test]
    fn test_extract_local_metadata() {
        let p1 = InputPage {
            page: 1,
            width: 612.0,
            height: 792.0,
            words: vec![
                mk_word("Single-cell", [0.1, 0.10, 0.35, 0.13], 18.0, 0),
                mk_word("transcriptomics", [0.36, 0.10, 0.75, 0.13], 18.0, 0),
                mk_word("of", [0.76, 0.10, 0.82, 0.13], 18.0, 0),
                mk_word("zebrafish", [0.1, 0.14, 0.35, 0.17], 18.0, 1),
                mk_word("development", [0.36, 0.14, 0.65, 0.17], 18.0, 1),
                mk_word("Alice Smith,", [0.1, 0.22, 0.30, 0.235], 10.0, 2),
                mk_word("Bob Jones", [0.31, 0.22, 0.50, 0.235], 10.0, 2),
                mk_word("doi:10.1038/s41586-024-00001-x", [0.1, 0.05, 0.45, 0.065], 8.0, 3),
            ],
            objects: vec![],
            links: vec![],
        };
        let (title, authors, doi) = extract_local_metadata(&[p1], "", "", "", "fallback.pdf");
        assert_eq!(title, "Single-cell transcriptomics of zebrafish development");
        assert_eq!(authors, "Alice Smith, Bob Jones");
        assert_eq!(doi.as_deref(), Some("10.1038/s41586-024-00001-x"));
    }

    #[test]
    fn test_superscript_and_running_headers_and_giant_excerpt() {
        let mut pages = Vec::new();
        for pnum in 1..=3 {
            pages.push(InputPage {
                page: pnum,
                width: 612.0,
                height: 792.0,
                words: vec![
                    mk_word("Smith", [0.08, 0.02, 0.14, 0.035], 8.0, 0),
                    mk_word("et", [0.15, 0.02, 0.18, 0.035], 8.0, 0),
                    mk_word("al.", [0.19, 0.02, 0.23, 0.035], 8.0, 0),
                    mk_word("cells", [0.08, 0.20, 0.16, 0.22], 9.5, 1),
                    mk_word("1,2", [0.165, 0.196, 0.185, 0.208], 6.0, 1),
                    mk_word("H2O", [0.22, 0.20, 0.28, 0.22], 9.5, 1),
                    mk_word("2", [0.285, 0.212, 0.295, 0.224], 6.0, 1),
                ],
                objects: vec![],
                links: vec![],
            });
        }
        let (blocks, _) = extract_page_blocks(&pages);
        assert!(blocks[&1].iter().any(|b| b.role == "header_footer" && b.text.contains("Smith")));
        let body = blocks[&1].iter().find(|b| b.role == "body").unwrap();
        let sup_tok = body.words.iter().find(|w| w.text == "1,2").unwrap();
        let sub_tok = body.words.iter().find(|w| w.text == "2").unwrap();
        assert!(sup_tok.is_superscript);
        assert!(!sub_tok.is_superscript);

        // Giant sentence clamping with UTF-8 ellipsis
        let long_prefix = "word ".repeat(60);
        let long_suffix = " tail".repeat(60);
        let giant = format!("{long_prefix}Fig. 3a{long_suffix}.");
        let ms = giant.find("Fig. 3a").unwrap();
        let me = ms + "Fig. 3a".len();
        let (ex, hs, he, _, _) = extract_sentence_excerpt(&giant, ms, me, 160);
        assert!(ex.starts_with('\u{2026}'));
        assert!(ex.ends_with('\u{2026}'));
        assert_eq!(&ex[hs..he], "Fig. 3a");
    }

    #[test]
    fn test_star_methods_and_key_resources_exit_references_and_ref_headings() {
        assert_eq!(normalize_chars("sci\u{0002}ence\u{0003}"), "sci-ence");

        let p1 = InputPage {
            page: 1,
            width: 612.0,
            height: 792.0,
            words: vec![
                mk_word("references", [0.08, 0.20, 0.18, 0.215], 9.5, 0),
                mk_word("were", [0.19, 0.20, 0.24, 0.215], 9.5, 0),
                mk_word("curated", [0.25, 0.20, 0.34, 0.215], 9.5, 0),
                mk_word("from", [0.35, 0.20, 0.40, 0.215], 9.5, 0),
                mk_word("databases.", [0.41, 0.20, 0.52, 0.215], 9.5, 0),
            ],
            objects: vec![],
            links: vec![],
        };
        let p2 = InputPage {
            page: 2,
            width: 612.0,
            height: 792.0,
            words: vec![
                mk_word("Reference", [0.08, 0.10, 0.20, 0.12], 11.0, 0),
                mk_word("List", [0.21, 0.10, 0.26, 0.12], 11.0, 0),
                mk_word("1.", [0.08, 0.16, 0.10, 0.175], 8.5, 1),
                mk_word("Smith,", [0.11, 0.16, 0.18, 0.175], 8.5, 1),
                mk_word("A.", [0.19, 0.16, 0.22, 0.175], 8.5, 1),
                mk_word("(2020).", [0.23, 0.16, 0.30, 0.175], 8.5, 1),
                mk_word("STAR+METHODS", [0.08, 0.30, 0.28, 0.32], 11.0, 2),
                mk_word("Mouse", [0.08, 0.36, 0.16, 0.375], 9.5, 3),
                mk_word("embryos", [0.17, 0.36, 0.28, 0.375], 9.5, 3),
                mk_word("were", [0.29, 0.36, 0.35, 0.375], 9.5, 3),
                mk_word("dissected.", [0.36, 0.36, 0.48, 0.375], 9.5, 3),
                mk_word("References", [0.08, 0.50, 0.20, 0.52], 11.0, 4),
                mk_word("2.", [0.08, 0.56, 0.10, 0.575], 8.5, 5),
                mk_word("Jones,", [0.11, 0.56, 0.18, 0.575], 8.5, 5),
                mk_word("B.", [0.19, 0.56, 0.22, 0.575], 8.5, 5),
                mk_word("(2021).", [0.23, 0.56, 0.30, 0.575], 8.5, 5),
                mk_word("KEY", [0.08, 0.68, 0.13, 0.70], 10.5, 6),
                mk_word("RESOURCES", [0.14, 0.68, 0.26, 0.70], 10.5, 6),
                mk_word("TABLE", [0.27, 0.68, 0.34, 0.70], 10.5, 6),
                mk_word("Reagent", [0.08, 0.75, 0.18, 0.765], 9.5, 7),
                mk_word("list", [0.19, 0.75, 0.24, 0.765], 9.5, 7),
                mk_word("follows.", [0.25, 0.75, 0.34, 0.765], 9.5, 7),
            ],
            objects: vec![],
            links: vec![],
        };

        let (blocks, _) = extract_page_blocks(&[p1, p2]);
        assert!(
            blocks[&1].iter().all(|b| b.role == "body"),
            "prose 'references were...' must stay body"
        );
        let p2b = &blocks[&2];
        assert!(p2b.iter().any(|b| b.text.contains("Smith") && b.role == "reference"));
        assert!(p2b.iter().any(|b| b.text.contains("STAR+METHODS") && b.role == "heading"));
        assert!(
            p2b.iter().any(|b| b.text.contains("Mouse embryos") && b.role == "body"),
            "STAR+METHODS must exit in_references"
        );
        assert!(
            p2b.iter().any(|b| b.text.contains("Reagent list") && b.role == "body"),
            "KEY RESOURCES TABLE must exit in_references"
        );
    }

    #[test]
    fn test_unheaded_references_accept_lowercase_surname_particles() {
        let p1 = InputPage {
            page: 1,
            width: 612.0,
            height: 792.0,
            words: vec![mk_word("Introduction", [0.08, 0.15, 0.24, 0.17], 12.0, 0)],
            objects: vec![],
            links: vec![],
        };
        let p2 = InputPage {
            page: 2,
            width: 612.0,
            height: 792.0,
            words: vec![
                mk_word("1.", [0.08, 0.15, 0.10, 0.165], 8.5, 0),
                mk_word("de", [0.11, 0.15, 0.13, 0.165], 8.5, 0),
                mk_word("Vries,", [0.14, 0.15, 0.20, 0.165], 8.5, 0),
                mk_word("A.", [0.21, 0.15, 0.23, 0.165], 8.5, 0),
                mk_word("Nature", [0.24, 0.15, 0.30, 0.165], 8.5, 0),
                mk_word("(2018).", [0.31, 0.15, 0.37, 0.165], 8.5, 0),
                mk_word("2.", [0.08, 0.20, 0.10, 0.215], 8.5, 1),
                mk_word("van", [0.11, 0.20, 0.14, 0.215], 8.5, 1),
                mk_word("Oudenaarden,", [0.15, 0.20, 0.26, 0.215], 8.5, 1),
                mk_word("A.", [0.27, 0.20, 0.29, 0.215], 8.5, 1),
                mk_word("Cell", [0.30, 0.20, 0.34, 0.215], 8.5, 1),
                mk_word("(2019).", [0.35, 0.20, 0.41, 0.215], 8.5, 1),
                mk_word("3.", [0.08, 0.25, 0.10, 0.265], 8.5, 2),
                mk_word("d'Andrea,", [0.11, 0.25, 0.20, 0.265], 8.5, 2),
                mk_word("R.", [0.21, 0.25, 0.23, 0.265], 8.5, 2),
                mk_word("Science", [0.24, 0.25, 0.31, 0.265], 8.5, 2),
                mk_word("(2020).", [0.32, 0.25, 0.38, 0.265], 8.5, 2),
                mk_word("4.", [0.08, 0.30, 0.10, 0.315], 8.5, 3),
                mk_word("al-Mansoor,", [0.11, 0.30, 0.22, 0.315], 8.5, 3),
                mk_word("K.", [0.23, 0.30, 0.25, 0.315], 8.5, 3),
                mk_word("eLife", [0.26, 0.30, 0.31, 0.315], 8.5, 3),
                mk_word("(2021).", [0.32, 0.30, 0.38, 0.315], 8.5, 3),
            ],
            objects: vec![],
            links: vec![],
        };
        let (blocks, _) = extract_page_blocks(&[p1, p2]);
        let ref_count = blocks[&2].iter().filter(|b| b.role == "reference").count();
        assert_eq!(ref_count, 4, "all 4 particle-author unheaded references should be tagged");
    }

    #[test]
    fn test_two_column_nature_refs_not_misclassified_as_three_col_and_dehyphen() {
        // De-hyphenation must rejoin words ending in c-/a-/t-/b- while preserving single-letter prefixes like T-cells
        assert!(should_join_hyphen("developmental trajec-", "tories"));
        assert!(should_join_hyphen("produced by ES-tetra-", "ploid"));
        assert!(!should_join_hyphen("mouse T-", "cells"));
        assert!(!should_join_hyphen("scRNA-", "seq"));

        // 2-column Nature page with short trailing right-column lines (x=0.538..0.675, mid_x=0.606)
        // must remain 2-column in reading order, keeping each reference's continuation line directly after line 1.
        let p = InputPage {
            page: 2,
            width: 612.0,
            height: 792.0,
            words: vec![
                // Left column
                mk_word("Discussion", [0.07, 0.20, 0.20, 0.215], 9.0, 0),
                mk_word("short1", [0.07, 0.24, 0.22, 0.252], 8.0, 1),
                mk_word("short2", [0.07, 0.28, 0.24, 0.292], 8.0, 2),
                // Right column: ref 1 (long line 1 + short line 2), ref 2 (long line 1 + short line 2)
                mk_word("1. Sheth, R. U. Memory devices. Nat.", [0.514, 0.637, 0.939, 0.647], 6.5, 3),
                mk_word("Biotechnol. 36, 945 (2018).", [0.538, 0.647, 0.675, 0.658], 6.5, 4),
                mk_word("2. Anzalone, A. V. Prime editing.", [0.514, 0.660, 0.932, 0.670], 6.5, 5),
                mk_word("Nature 576, 149 (2019).", [0.538, 0.670, 0.728, 0.680], 6.5, 6),
                mk_word("3. Church, G. Nucleic acid device.", [0.514, 0.683, 0.928, 0.693], 6.5, 7),
                mk_word("Science 353, 100 (2016).", [0.538, 0.693, 0.820, 0.703], 6.5, 8),
            ],
            objects: vec![],
            links: vec![],
        };
        let (blocks, _) = extract_page_blocks(&[p]);
        let right_texts: Vec<&str> = blocks[&2]
            .iter()
            .filter(|b| b.bbox[0] >= 0.50)
            .map(|b| b.text.as_str())
            .collect();
        let idx_ref1 = right_texts.iter().position(|t| t.starts_with("1.")).unwrap();
        let idx_biotech = right_texts.iter().position(|t| t.contains("Biotechnol.")).unwrap();
        let idx_ref2 = right_texts.iter().position(|t| t.starts_with("2.")).unwrap();
        assert!(
            idx_ref1 < idx_biotech && idx_biotech < idx_ref2,
            "ref 1 continuation must stay between ref 1 and ref 2, got: {right_texts:?}"
        );
    }

    #[test]
    fn test_mid_sentence_fig_start_and_subscript_line_merge() {
        // 1. Mid-sentence caption line followed by wrapped "Fig. 1. b, ..." must stay merged,
        //    whereas a heading ("Figure legends") or terminal period before "Fig. 2 |" must break.
        let p = InputPage {
            page: 1,
            width: 612.0,
            height: 792.0,
            words: vec![
                mk_word("Figure", [0.08, 0.08, 0.14, 0.095], 10.0, 0),
                mk_word("legends", [0.15, 0.08, 0.23, 0.095], 10.0, 0),
                mk_word(
                    "Fig. 4 | Clonal dynamics across populations. Abbreviations as",
                    [0.08, 0.10, 0.88, 0.112],
                    8.0,
                    1,
                ),
                mk_word(
                    "Fig. 1. b, Distribution of clones across progenitors.",
                    [0.08, 0.114, 0.85, 0.126],
                    8.0,
                    2,
                ),
                // Subscript-heavy line: median line font size is 5.2 due to subscripts,
                // but normal 8.0pt tokens are present -> should still merge with prev 8.0pt block
                mk_word("P", [0.08, 0.128, 0.10, 0.140], 8.0, 3),
                mk_word("MkP", [0.101, 0.132, 0.14, 0.141], 5.2, 3),
                mk_word("and", [0.15, 0.128, 0.19, 0.140], 8.0, 3),
                mk_word("P", [0.20, 0.128, 0.22, 0.140], 8.0, 3),
                mk_word("Er", [0.221, 0.132, 0.25, 0.141], 5.2, 3),
                mk_word("Sub1", [0.26, 0.132, 0.31, 0.141], 5.2, 3),
                mk_word("Sub2", [0.32, 0.132, 0.37, 0.141], 5.2, 3),
                mk_word("Sub3.", [0.38, 0.132, 0.43, 0.141], 5.2, 3),
                // Real next caption after terminal period must break into its own block
                mk_word(
                    "Fig. 5 | Independent next figure caption starts here.",
                    [0.08, 0.144, 0.82, 0.156],
                    8.0,
                    4,
                ),
            ],
            objects: vec![],
            links: vec![],
        };

        let (blocks, _) = extract_page_blocks(&[p]);
        let texts: Vec<&str> = blocks[&1].iter().map(|b| b.text.as_str()).collect();
        assert!(
            texts.iter().any(|t| *t == "Figure legends"),
            "heading before Fig. 4 must stay separate: {texts:?}"
        );
        let fig4_blk = texts
            .iter()
            .find(|t| t.starts_with("Fig. 4 |"))
            .expect("Fig. 4 block missing");
        assert!(
            fig4_blk.contains("Fig. 1. b, Distribution"),
            "mid-sentence Fig. 1 mention should stay inside Fig. 4 block: {fig4_blk}"
        );
        assert!(
            fig4_blk.contains("MkP") && fig4_blk.contains("Sub3"),
            "subscript-heavy continuation line should merge into Fig. 4 block: {fig4_blk}"
        );
        assert!(
            texts.iter().any(|t| t.starts_with("Fig. 5 |")),
            "Fig. 5 after terminal period must start its own block: {texts:?}"
        );
    }

    #[test]
    fn test_three_col_band_partitioning_left_edge_and_margin_exclusion() {
        // Part A: Top/bottom bioRxiv margin headers + tiny figure ticks must NOT trigger 3-col mode.
        let mut fake_3col: Vec<TextBlock> = vec![
            // Top bioRxiv header fragments (y1 < 0.062)
            TextBlock {
                page: 1,
                bbox: [0.05, 0.02, 0.30, 0.04],
                text: "bioRxiv preprint doi:10.1101/2026".to_string(),
                font_size: 7.0,
                role: "body".to_string(),
                ..Default::default()
            },
            TextBlock {
                page: 1,
                bbox: [0.35, 0.02, 0.60, 0.04],
                text: "this version posted March 2026".to_string(),
                font_size: 7.0,
                role: "body".to_string(),
                ..Default::default()
            },
            TextBlock {
                page: 1,
                bbox: [0.65, 0.02, 0.92, 0.04],
                text: "The copyright holder for this".to_string(),
                font_size: 7.0,
                role: "body".to_string(),
                ..Default::default()
            },
            // Bottom footer fragments (y0 > 0.945)
            TextBlock {
                page: 1,
                bbox: [0.05, 0.955, 0.30, 0.975],
                text: "Author manuscript page footer left".to_string(),
                font_size: 7.0,
                role: "body".to_string(),
                ..Default::default()
            },
            TextBlock {
                page: 1,
                bbox: [0.35, 0.955, 0.60, 0.975],
                text: "Author manuscript page footer mid".to_string(),
                font_size: 7.0,
                role: "body".to_string(),
                ..Default::default()
            },
            TextBlock {
                page: 1,
                bbox: [0.65, 0.955, 0.92, 0.975],
                text: "Author manuscript page footer right".to_string(),
                font_size: 7.0,
                role: "body".to_string(),
                ..Default::default()
            },
            // Tiny 5pt figure labels across 3 x-bands (too short/narrow to trigger 3-col)
            TextBlock {
                page: 1,
                bbox: [0.10, 0.20, 0.16, 0.21],
                text: "0.5".to_string(),
                font_size: 5.0,
                role: "body".to_string(),
                ..Default::default()
            },
            TextBlock {
                page: 1,
                bbox: [0.10, 0.25, 0.16, 0.26],
                text: "1.0".to_string(),
                font_size: 5.0,
                role: "body".to_string(),
                ..Default::default()
            },
            TextBlock {
                page: 1,
                bbox: [0.38, 0.20, 0.44, 0.21],
                text: "MkP".to_string(),
                font_size: 5.0,
                role: "body".to_string(),
                ..Default::default()
            },
            TextBlock {
                page: 1,
                bbox: [0.38, 0.25, 0.44, 0.26],
                text: "ErP".to_string(),
                font_size: 5.0,
                role: "body".to_string(),
                ..Default::default()
            },
            TextBlock {
                page: 1,
                bbox: [0.70, 0.20, 0.76, 0.21],
                text: "HSC".to_string(),
                font_size: 5.0,
                role: "body".to_string(),
                ..Default::default()
            },
            TextBlock {
                page: 1,
                bbox: [0.70, 0.25, 0.76, 0.26],
                text: "MPP".to_string(),
                font_size: 5.0,
                role: "body".to_string(),
                ..Default::default()
            },
            // Full-width caption + short trailing line at bottom
            TextBlock {
                page: 1,
                bbox: [0.06, 0.75, 0.94, 0.77],
                text: "Figure 1 | Wide caption first line spanning full page width.".to_string(),
                font_size: 8.0,
                role: "body".to_string(),
                ..Default::default()
            },
            TextBlock {
                page: 1,
                bbox: [0.06, 0.775, 0.26, 0.795],
                text: "trailing words.".to_string(),
                font_size: 8.0,
                role: "body".to_string(),
                ..Default::default()
            },
        ];
        fake_3col = sort_reading_order(fake_3col);
        assert!(
            fake_3col.iter().all(|b| b.column < 2),
            "margin headers and tiny labels must not trigger 3-col mode"
        );
        let fake_texts: Vec<&str> = fake_3col.iter().map(|b| b.text.as_str()).collect();
        let cap_pos = fake_texts
            .iter()
            .position(|t| t.starts_with("Figure 1 |"))
            .unwrap();
        let tail_pos = fake_texts
            .iter()
            .position(|t| t.starts_with("trailing words."))
            .unwrap();
        assert_eq!(
            cap_pos + 1,
            tail_pos,
            "trailing caption line must stay right after wide caption line: {fake_texts:?}"
        );

        // Part B: Genuine 3-column page with full-width caption + short trailing wrapped line,
        // plus narrow col1/col2 lines whose mid_x would have mis-bucketed under old mid_x logic.
        let genuine_3col = vec![
            // Col 0 (>= 2 text-like blocks)
            TextBlock {
                page: 1,
                bbox: [0.06, 0.15, 0.31, 0.17],
                text: "Col0 line one with enough text".to_string(),
                font_size: 8.0,
                role: "body".to_string(),
                ..Default::default()
            },
            TextBlock {
                page: 1,
                bbox: [0.06, 0.18, 0.30, 0.20],
                text: "Col0 line two with enough text".to_string(),
                font_size: 8.0,
                role: "body".to_string(),
                ..Default::default()
            },
            // Col 1 (>= 2 text-like blocks + a short wrapped line with x=0.32..0.38, mid_x=0.35 < 0.36)
            TextBlock {
                page: 1,
                bbox: [0.34, 0.15, 0.59, 0.17],
                text: "Col1 line one with enough text".to_string(),
                font_size: 8.0,
                role: "body".to_string(),
                ..Default::default()
            },
            TextBlock {
                page: 1,
                bbox: [0.34, 0.18, 0.59, 0.20],
                text: "Col1 line two with enough text".to_string(),
                font_size: 8.0,
                role: "body".to_string(),
                ..Default::default()
            },
            TextBlock {
                page: 1,
                bbox: [0.32, 0.21, 0.38, 0.23],
                text: "Col1 tail.".to_string(),
                font_size: 8.0,
                role: "body".to_string(),
                ..Default::default()
            },
            // Col 2 (>= 2 text-like blocks + a short wrapped line with x=0.62..0.67, mid_x=0.645 < 0.65)
            TextBlock {
                page: 1,
                bbox: [0.64, 0.15, 0.92, 0.17],
                text: "Col2 line one with enough text".to_string(),
                font_size: 8.0,
                role: "body".to_string(),
                ..Default::default()
            },
            TextBlock {
                page: 1,
                bbox: [0.64, 0.18, 0.92, 0.20],
                text: "Col2 line two with enough text".to_string(),
                font_size: 8.0,
                role: "body".to_string(),
                ..Default::default()
            },
            TextBlock {
                page: 1,
                bbox: [0.62, 0.21, 0.67, 0.23],
                text: "Col2 tail.".to_string(),
                font_size: 8.0,
                role: "body".to_string(),
                ..Default::default()
            },
            // Wide caption lines below 3-col band + short trailing caption line
            TextBlock {
                page: 1,
                bbox: [0.06, 0.70, 0.94, 0.72],
                text: "Fig. 4 | Full-width caption line one spanning all three columns.".to_string(),
                font_size: 8.0,
                role: "body".to_string(),
                ..Default::default()
            },
            TextBlock {
                page: 1,
                bbox: [0.06, 0.725, 0.94, 0.745],
                text: "Full-width caption line two spanning all three columns.".to_string(),
                font_size: 8.0,
                role: "body".to_string(),
                ..Default::default()
            },
            TextBlock {
                page: 1,
                bbox: [0.06, 0.75, 0.24, 0.77],
                text: "Short caption end.".to_string(),
                font_size: 8.0,
                role: "body".to_string(),
                ..Default::default()
            },
        ];

        let sorted = sort_reading_order(genuine_3col);
        let texts: Vec<&str> = sorted.iter().map(|b| b.text.as_str()).collect();
        let pos = |needle: &str| texts.iter().position(|t| t.contains(needle)).unwrap();

        // Left-edge bucketing keeps Col1 tail in col 1 and Col2 tail in col 2
        assert_eq!(sorted[pos("Col1 tail.")].column, 1);
        assert_eq!(sorted[pos("Col2 tail.")].column, 2);
        assert!(pos("Col0 line two") < pos("Col1 line one"));
        assert!(pos("Col1 line two") < pos("Col1 tail."));
        assert!(pos("Col1 tail.") < pos("Col2 line one"));
        assert!(pos("Col2 line two") < pos("Col2 tail."));

        // Band partitioning keeps full-width caption lines followed immediately by short end
        assert!(pos("Col2 tail.") < pos("Fig. 4 |"));
        assert_eq!(pos("Fig. 4 |") + 1, pos("line two spanning"));
        assert_eq!(pos("line two spanning") + 1, pos("Short caption end."));
    }

    #[test]
    fn test_left_margin_line_numbers_every_line_and_every_10_lines() {
        // Part A: Every-line left-margin numbers (1..12 across 2 pages), including an attached
        // line number (`gap = 0.015`) before a bold caption start so `first_span_bold` and
        // `first_span_font` must be recomputed after stripping.
        let mut p1_words = vec![
            mk_word("1", [0.04, 0.10, 0.06, 0.115], 8.0, 0),
            InputWord {
                text: "Introduction".to_string(),
                bbox: [0.10, 0.10, 0.26, 0.115],
                char_x: Vec::new(),
                font_size: 11.0,
                font_name: "Helvetica-Bold".to_string(),
                is_bold: true,
                is_italic: false,
                line_idx: 0,
            },
        ];
        for i in 1..6usize {
            let y = 0.15 + (i as f32) * 0.04;
            p1_words.push(mk_word(&(i + 1).to_string(), [0.04, y, 0.06, y + 0.015], 8.0, i));
            p1_words.push(mk_word(
                &format!("Body sentence line number {i} in manuscript."),
                [0.10, y, 0.80, y + 0.015],
                9.5,
                i,
            ));
        }

        let mut p2_words = vec![
            // Gap = 0.075 - 0.060 = 0.015 (< 0.018 split threshold, >= 0.012 strip threshold)
            mk_word("7", [0.04, 0.10, 0.06, 0.115], 8.0, 0),
            InputWord {
                text: "Fig.".to_string(),
                bbox: [0.075, 0.10, 0.115, 0.115],
                char_x: Vec::new(),
                font_size: 9.0,
                font_name: "Helvetica-Bold".to_string(),
                is_bold: true,
                is_italic: false,
                line_idx: 0,
            },
            mk_word("1 | Clonal dynamics.", [0.12, 0.10, 0.42, 0.115], 9.0, 0),
        ];
        for i in 1..6usize {
            let y = 0.16 + (i as f32) * 0.04;
            p2_words.push(mk_word(&(i + 7).to_string(), [0.04, y, 0.06, y + 0.015], 8.0, i));
            p2_words.push(mk_word(
                &format!("Continuation paragraph line {i} on page two."),
                [0.10, y, 0.80, y + 0.015],
                9.5,
                i,
            ));
        }

        let p1 = InputPage {
            page: 1,
            width: 612.0,
            height: 792.0,
            words: p1_words,
            objects: vec![],
            links: vec![],
        };
        let p2 = InputPage {
            page: 2,
            width: 612.0,
            height: 792.0,
            words: p2_words,
            objects: vec![],
            links: vec![],
        };

        let (blocks, _) = extract_page_blocks(&[p1, p2]);
        for pnum in [1usize, 2usize] {
            for b in &blocks[&pnum] {
                let t = b.text.trim();
                assert!(
                    !(t.len() <= 2 && t.bytes().all(|c| c.is_ascii_digit())),
                    "standalone margin line number leaked on page {pnum}: {t:?}"
                );
            }
        }
        let fig_blk = blocks[&2]
            .iter()
            .find(|b| b.text.contains("Clonal dynamics"))
            .expect("Fig. 1 block missing");
        assert!(
            fig_blk.text.starts_with("Fig. 1 |"),
            "leading '7' must be stripped from Fig. 1 block, got: {:?}",
            fig_blk.text
        );
        assert!(
            fig_blk.first_span_bold,
            "first_span_bold must be recomputed to true after stripping non-bold '7'"
        );
        assert_eq!(fig_blk.first_span_font, "Helvetica-Bold");
        assert!(fig_blk.bbox[0] >= 0.07);

        // Part B: Sparse every-10-lines right-aligned bioRxiv numbers (710, 720, ..., 800)
        let mut s1_words = Vec::new();
        let mut s2_words = Vec::new();
        for i in 0..5usize {
            let y = 0.12 + (i as f32) * 0.12;
            let n1 = 710 + i * 10;
            let n2 = 760 + i * 10;
            s1_words.push(mk_word(&n1.to_string(), [0.035, y, 0.065, y + 0.015], 8.0, i));
            s1_words.push(mk_word(
                &format!("BioRxiv sparse line block {n1} body text."),
                [0.12, y, 0.85, y + 0.015],
                9.5,
                i,
            ));
            s2_words.push(mk_word(&n2.to_string(), [0.035, y, 0.065, y + 0.015], 8.0, i));
            s2_words.push(mk_word(
                &format!("BioRxiv sparse line block {n2} body text."),
                [0.12, y, 0.85, y + 0.015],
                9.5,
                i,
            ));
        }
        let sp1 = InputPage {
            page: 1,
            width: 612.0,
            height: 792.0,
            words: s1_words,
            objects: vec![],
            links: vec![],
        };
        let sp2 = InputPage {
            page: 2,
            width: 612.0,
            height: 792.0,
            words: s2_words,
            objects: vec![],
            links: vec![],
        };
        let (sblocks, _) = extract_page_blocks(&[sp1, sp2]);
        for pnum in [1usize, 2usize] {
            assert_eq!(sblocks[&pnum].len(), 5, "only 5 body blocks should remain on page {pnum}");
            for b in &sblocks[&pnum] {
                assert!(
                    b.text.starts_with("BioRxiv sparse"),
                    "margin number leaked into block: {:?}",
                    b.text
                );
            }
        }
    }

    #[test]
    fn test_ref_heading_colon_methods_continuation_and_tight_margin_headers() {
        let p1 = InputPage {
            page: 1,
            width: 612.0,
            height: 792.0,
            words: vec![
                mk_word(
                    "Recent single-cell lineage tracing analyses (Smith et al., 2025) revealed clonal expansion across tissues.",
                    [0.08, 0.02, 0.88, 0.045],
                    9.5,
                    0,
                ),
                mk_word(
                    "Main body paragraph on page one describing embryonic development in detail.",
                    [0.08, 0.20, 0.88, 0.22],
                    9.5,
                    1,
                ),
            ],
            objects: vec![],
            links: vec![],
        };
        let p2 = InputPage {
            page: 2,
            width: 612.0,
            height: 792.0,
            words: vec![
                mk_word(
                    "High-resolution single-cell profiling (2025).",
                    [0.08, 0.02, 0.50, 0.045],
                    9.5,
                    0,
                ),
                mk_word(
                    "References (87-108)",
                    [0.08, 0.20, 0.30, 0.22],
                    9.5,
                    1,
                ),
            ],
            objects: vec![],
            links: vec![],
        };
        let p3 = InputPage {
            page: 3,
            width: 612.0,
            height: 792.0,
            words: vec![
                mk_word(
                    "bioRxiv preprint doi: https://doi.org/10.1101/2025.01.01.123456; this version posted May 2025.",
                    [0.06, 0.02, 0.92, 0.045],
                    7.5,
                    0,
                ),
                mk_word("References and Notes:", [0.08, 0.15, 0.34, 0.17], 11.0, 1),
                mk_word(
                    "1. Yu, X. et al. Single-cell atlas. Science 380, 12-18 (2026).",
                    [0.08, 0.20, 0.85, 0.22],
                    8.5,
                    2,
                ),
                mk_word("Methods", [0.08, 0.35, 0.20, 0.37], 11.0, 3),
                mk_word(
                    "Embryos were dissociated as previously described.",
                    [0.08, 0.40, 0.72, 0.42],
                    9.5,
                    4,
                ),
                mk_word(
                    "References 74. Jindal, K. et al. Clonal fate mapping. Nature 625, 100-110 (2024).",
                    [0.08, 0.55, 0.88, 0.57],
                    8.5,
                    5,
                ),
                mk_word(
                    "75. Jones, M. G. et al. Phylogeny reconstruction. Cell 189, 50-65 (2026).",
                    [0.08, 0.60, 0.88, 0.62],
                    8.5,
                    6,
                ),
            ],
            objects: vec![],
            links: vec![],
        };

        let (blocks, _) = extract_page_blocks(&[p1, p2, p3]);
        assert!(
            blocks[&1]
                .iter()
                .any(|b| b.text.contains("single-cell lineage tracing") && b.role == "body"),
            "wide non-repeating top-band single-cell body line must stay body"
        );
        assert!(
            blocks[&2]
                .iter()
                .any(|b| b.text.contains("single-cell profiling (2025)") && b.role == "body"),
            "lowercase hyphenated single-cell (2025) must not match Cell journal header"
        );
        assert!(
            blocks[&2]
                .iter()
                .any(|b| b.text.contains("References (87-108)") && b.role == "body"),
            "TOC-like 'References (87-108)' must not trigger reference mode"
        );
        assert!(
            blocks[&3]
                .iter()
                .any(|b| b.text.contains("bioRxiv preprint") && b.role == "header_footer"),
            "hard bioRxiv banner must still be header_footer"
        );
        assert!(
            blocks[&3]
                .iter()
                .any(|b| b.text == "References and Notes:" && b.role == "heading"),
            "'References and Notes:' must be recognized as reference heading"
        );
        assert!(
            blocks[&3]
                .iter()
                .any(|b| b.text.contains("Yu, X.") && b.role == "reference"),
            "ref after 'References and Notes:' must be tagged reference"
        );
        assert!(
            blocks[&3]
                .iter()
                .any(|b| b.text.contains("Embryos were dissociated") && b.role == "body"),
            "Methods must exit reference mode"
        );
        assert!(
            blocks[&3]
                .iter()
                .any(|b| b.text.contains("Jindal, K.") && b.role == "reference"),
            "'References 74. Jindal...' must re-enter reference mode"
        );
        assert!(
            blocks[&3]
                .iter()
                .any(|b| b.text.contains("Jones, M. G.") && b.role == "reference"),
            "ref 75 following 'References 74.' must be tagged reference"
        );
    }
}
