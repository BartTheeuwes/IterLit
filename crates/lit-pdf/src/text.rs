//! Rich PDF text/object extraction models, multi-line selection rect merging,
//! coordinate-based text selection, and full-document case-insensitive search.
//!
//! Shared between the native desktop viewer (`lit-app`) and the paper analysis pipeline (`lit-analyze`).

use lit_core::models::{PageSize, PdfSearchMatch};
use serde::{Deserialize, Serialize};

/// A single extracted character with normalized top-left bounding box `[x0, y0, x1, y1]` in `0..=1`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PageChar {
    pub ch: char,
    pub bbox: [f32; 4],
    pub font_size: f32,
    pub font_name: String,
    pub is_bold: bool,
    pub is_italic: bool,
}

/// A grouped word token with exact normalized per-character X boundaries (`char_x.len() == text.chars().count() + 1`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PageWord {
    pub text: String,
    pub bbox: [f32; 4],
    pub char_x: Vec<f32>,
    pub font_size: f32,
    pub font_name: String,
    pub is_bold: bool,
    pub is_italic: bool,
    pub line_idx: usize,
}

/// Kind of non-text graphical PDF page object.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PdfObjectKind {
    Image,
    Path,
    Form,
}

/// Bounding box of a graphical PDF object in normalized top-left coordinates `[x0, y0, x1, y1]`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PdfObjectBox {
    pub kind: PdfObjectKind,
    pub bbox: [f32; 4],
}

/// Complete extracted representation of a single PDF page.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RawPageData {
    pub page: usize, // 1-indexed
    pub width: f32,
    pub height: f32,
    pub chars: Vec<PageChar>,
    pub words: Vec<PageWord>,
    pub objects: Vec<PdfObjectBox>,
    pub full_text: String,
    pub links: Vec<(String, [f32; 4])>,
}

/// Document-level metadata and page geometry extracted without loading full page graphics.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DocumentMeta {
    pub page_count: usize,
    pub page_sizes: Vec<PageSize>,
    pub title: String,
    pub author: String,
    pub subject: String,
    pub keywords: String,
    pub xmp_xml: String,
}

/// Expand standard typographic ligatures into ASCII letters so search & selection match cleanly.
#[inline]
pub(crate) fn expand_ligature(ch: char) -> Option<&'static str> {
    match ch {
        '\u{FB00}' => Some("ff"),
        '\u{FB01}' => Some("fi"),
        '\u{FB02}' => Some("fl"),
        '\u{FB03}' => Some("ffi"),
        '\u{FB04}' => Some("ffl"),
        '\u{FB05}' => Some("ft"),
        '\u{FB06}' => Some("st"),
        _ => None,
    }
}

/// Font-name heuristic for bold detection (matches `backend/analyzer/text_layout.py`).
pub(crate) fn is_bold_font_name(font_name: &str) -> bool {
    let low = font_name.to_ascii_lowercase();
    low.contains("bold")
        || low.contains("black")
        || low.contains("blk")
        || low.contains("heavy")
        || low.ends_with(".b")
        || low.contains("-b")
        || low.contains("demi")
        || low.contains("semibold")
        || (low.contains("medium") && low.contains("advot"))
}

/// Font-name heuristic for italic/oblique detection.
pub(crate) fn is_italic_font_name(font_name: &str) -> bool {
    let low = font_name.to_ascii_lowercase();
    low.contains("italic")
        || low.contains("oblique")
        || low.contains("slant")
        || low.contains("ital")
        || low.ends_with(".i")
        || low.contains("-it")
        || low.ends_with("it")
}

#[inline]
fn has_valid_bbox(b: [f32; 4]) -> bool {
    (b[2] - b[0]) > 1e-6 && (b[3] - b[1]) > 1e-6
}

/// Check if two normalized bboxes lie on the same visual line with left-to-right progression.
#[inline]
fn boxes_on_same_line(prev: [f32; 4], cur: [f32; 4]) -> bool {
    let prev_h = (prev[3] - prev[1]).max(1e-4);
    let cur_h = (cur[3] - cur[1]).max(1e-4);
    let y_overlap = prev[3].min(cur[3]) - prev[1].max(cur[1]);
    let cur_cy = 0.5 * (cur[1] + cur[3]);
    let prev_cy = 0.5 * (prev[1] + prev[3]);
    let vertical_ok = y_overlap > 0.25 * prev_h.min(cur_h)
        || (cur_cy >= prev[1] - 0.15 * prev_h && cur_cy <= prev[3] + 0.15 * prev_h)
        || (prev_cy >= cur[1] - 0.15 * cur_h && prev_cy <= cur[3] + 0.15 * cur_h);
    vertical_ok && cur[0] >= prev[0] - 0.012
}

/// Detect a transition between normal body text and a superscript run (in either direction)
/// so superscript citation numbers (`"plan.1"`, `"embryogenesis.5–8"`, `"tissue29,30—that"`)
/// are split into standalone word tokens without splitting subscripts (`log2`, `F1`, `P0`, `H2O`)
/// or small-caps (`REFERENCES`).
#[inline]
pub(crate) fn is_superscript_transition(prev: &PageChar, cur: &PageChar) -> bool {
    if prev.font_size <= 0.1 || cur.font_size <= 0.1 {
        return false;
    }
    let prev_h = prev.bbox[3] - prev.bbox[1];
    let cur_h = cur.bbox[3] - cur.bbox[1];
    if prev_h <= 0.0005 || cur_h <= 0.0005 {
        return false;
    }
    // Don't split a large drop cap (e.g. 28pt 'T') from its immediately following body letters ('he').
    if prev.font_size > cur.font_size * 1.9
        && prev.ch.is_uppercase()
        && cur.ch.is_alphabetic()
        && (cur.bbox[1] - prev.bbox[1]).abs() <= 0.45 * cur_h
    {
        return false;
    }
    let (smaller, larger, larger_h) = if prev.font_size <= cur.font_size {
        (prev, cur, cur_h)
    } else {
        (cur, prev, prev_h)
    };
    smaller.font_size < larger.font_size * 0.86
        && smaller.bbox[3] < larger.bbox[3] - 0.12 * larger_h
}

/// Group `PageChar`s into `PageWord`s (with exact `char_x` boundaries and `line_idx`) and build
/// a clean readable `full_text` string.
pub(crate) fn build_words_and_full_text(
    chars: &[PageChar],
    page_w: f32,
) -> (Vec<PageWord>, String) {
    let page_w = page_w.max(1.0);
    let mut words: Vec<PageWord> = Vec::new();
    let mut cur_chars: Vec<&PageChar> = Vec::new();
    let mut cur_line_idx: usize = 0;
    let mut cur_line_y: Option<[f32; 2]> = None;
    let mut cur_line_fs: f32 = 0.0;
    let mut prev_word_x0: f32 = f32::NEG_INFINITY;
    let mut prev_word_x1: f32 = f32::NEG_INFINITY;

    let flush_word = |buf: &mut Vec<&PageChar>,
                      words: &mut Vec<PageWord>,
                      line_idx: &mut usize,
                      line_y: &mut Option<[f32; 2]>,
                      line_fs: &mut f32,
                      prev_x0: &mut f32,
                      prev_x1: &mut f32| {
        if buf.is_empty() {
            return;
        }
        let mut x0 = f32::INFINITY;
        let mut y0 = f32::INFINITY;
        let mut x1 = f32::NEG_INFINITY;
        let mut y1 = f32::NEG_INFINITY;
        let mut text = String::with_capacity(buf.len());
        let mut char_x = Vec::with_capacity(buf.len() + 1);
        let mut bold_votes = 0usize;
        let mut italic_votes = 0usize;
        let mut fs_sum = 0.0f32;

        for c in buf.iter() {
            text.push(c.ch);
            x0 = x0.min(c.bbox[0]);
            y0 = y0.min(c.bbox[1]);
            x1 = x1.max(c.bbox[2]);
            y1 = y1.max(c.bbox[3]);
            if c.is_bold {
                bold_votes += 1;
            }
            if c.is_italic {
                italic_votes += 1;
            }
            fs_sum += c.font_size;
        }

        // Build monotonic non-decreasing per-character X boundaries of length `chars + 1`.
        let mut running_x = x0;
        for c in buf.iter() {
            let cx0 = c.bbox[0].max(running_x);
            char_x.push(cx0);
            running_x = cx0;
        }
        char_x.push(x1.max(running_x));

        let n = buf.len();
        let word_fs = fs_sum / (n as f32);
        let wbbox = [x0, y0, x1, y1];
        if let Some([ly0, ly1]) = *line_y {
            let lb_h = (ly1 - ly0).max(1e-4);
            let wb_h = (wbbox[3] - wbbox[1]).max(1e-4);
            let y_ov = ly1.min(wbbox[3]) - ly0.max(wbbox[1]);
            // Require progression from the immediately preceding word (not line left margin)
            // so wrapped lines next to multi-line drop caps always start a new visual line_idx.
            let left_to_right = wbbox[0] >= *prev_x0 - 0.01;
            let vert_overlap = y_ov > 0.30 * lb_h.min(wb_h);
            // Keep immediately adjacent superscript tokens on the same visual line even when raised.
            let adjacent_script = left_to_right
                && wbbox[0] <= *prev_x1 + 0.025
                && wbbox[3] >= ly0 - 0.08 * lb_h
                && wbbox[1] <= ly1 + 0.08 * lb_h
                && (word_fs < *line_fs * 0.86 || *line_fs < word_fs * 0.86);
            let same_line = left_to_right && (vert_overlap || adjacent_script);
            if same_line {
                if lb_h > 1.8 * wb_h && wb_h > 0.004 {
                    // Previous token was a multi-line drop cap; anchor line_y to body text height.
                    *line_y = Some([wbbox[1], wbbox[3]]);
                    *line_fs = word_fs;
                } else if word_fs > *line_fs * 1.15 && wb_h > lb_h {
                    // Line started with a leading superscript (e.g. affiliation marker); promote to body height.
                    *line_y = Some([wbbox[1], wbbox[3]]);
                    *line_fs = word_fs;
                } else if word_fs >= *line_fs * 0.86 {
                    *line_y = Some([ly0.min(wbbox[1]), ly1.max(wbbox[3])]);
                    *line_fs = 0.5 * (*line_fs + word_fs);
                }
                *prev_x0 = wbbox[0];
                *prev_x1 = wbbox[2];
            } else {
                *line_idx += 1;
                *line_y = Some([wbbox[1], wbbox[3]]);
                *line_fs = word_fs;
                *prev_x0 = wbbox[0];
                *prev_x1 = wbbox[2];
            }
        } else {
            *line_y = Some([wbbox[1], wbbox[3]]);
            *line_fs = word_fs;
            *prev_x0 = wbbox[0];
            *prev_x1 = wbbox[2];
        }

        let first = buf[0];
        words.push(PageWord {
            text,
            bbox: wbbox,
            char_x,
            font_size: word_fs,
            font_name: first.font_name.clone(),
            is_bold: bold_votes * 2 >= n,
            is_italic: italic_votes * 2 >= n,
            line_idx: *line_idx,
        });
        buf.clear();
    };

    for c in chars {
        if c.ch.is_whitespace() || !has_valid_bbox(c.bbox) {
            flush_word(
                &mut cur_chars,
                &mut words,
                &mut cur_line_idx,
                &mut cur_line_y,
                &mut cur_line_fs,
                &mut prev_word_x0,
                &mut prev_word_x1,
            );
            continue;
        }
        if let Some(prev) = cur_chars.last() {
            let em_norm = (prev.font_size.max(c.font_size).max(4.0)) / page_w;
            let gap = c.bbox[0] - prev.bbox[2];
            let space_gap = (em_norm * 0.22).max(0.0022);
            let same_line = boxes_on_same_line(prev.bbox, c.bbox);
            if !same_line
                || gap > space_gap
                || c.bbox[0] < prev.bbox[0] - 0.008
                || is_superscript_transition(prev, c)
            {
                flush_word(
                    &mut cur_chars,
                    &mut words,
                    &mut cur_line_idx,
                    &mut cur_line_y,
                    &mut cur_line_fs,
                    &mut prev_word_x0,
                    &mut prev_word_x1,
                );
            }
        }
        cur_chars.push(c);
    }
    flush_word(
        &mut cur_chars,
        &mut words,
        &mut cur_line_idx,
        &mut cur_line_y,
        &mut cur_line_fs,
        &mut prev_word_x0,
        &mut prev_word_x1,
    );

    // Reconstruct clean `full_text` from grouped words preserving line breaks.
    let mut full_text = String::with_capacity(chars.len());
    let mut prev_line: Option<usize> = None;
    for w in &words {
        if let Some(pl) = prev_line {
            if w.line_idx != pl {
                full_text.push('\n');
            } else {
                full_text.push(' ');
            }
        }
        full_text.push_str(&w.text);
        prev_line = Some(w.line_idx);
    }

    (words, full_text)
}

/// Merge character bounding boxes into crisp multi-line normalized `[x0, y0, x1, y1]` rectangles.
///
/// Parity with `PdfViewer.tsx` `normalizeSelectionRects`, preserving reading order across
/// multi-column layouts so adjacent lines in different columns are never merged across the gutter.
pub fn merge_selection_rects(chars: &[PageChar]) -> Vec<[f32; 4]> {
    let mut merged: Vec<[f32; 4]> = Vec::new();

    for c in chars {
        if c.ch.is_whitespace() || !has_valid_bbox(c.bbox) {
            continue;
        }
        let cur = [
            c.bbox[0].min(c.bbox[2]).clamp(0.0, 1.0),
            c.bbox[1].min(c.bbox[3]).clamp(0.0, 1.0),
            c.bbox[0].max(c.bbox[2]).clamp(0.0, 1.0),
            c.bbox[1].max(c.bbox[3]).clamp(0.0, 1.0),
        ];
        if (cur[2] - cur[0]) <= 1e-6 || (cur[3] - cur[1]) <= 1e-6 {
            continue;
        }

        if let Some(prev) = merged.last_mut() {
            let prev_h = (prev[3] - prev[1]).max(0.004);
            let cur_h = (cur[3] - cur[1]).max(0.004);
            let y_tol = prev_h.max(cur_h) * 0.55;
            let same_y = (cur[1] - prev[1]).abs() <= y_tol && (cur[3] - prev[3]).abs() <= y_tol;
            let cur_cy = 0.5 * (cur[1] + cur[3]);
            let y_ov = prev[3].min(cur[3]) - prev[1].max(cur[1]);
            let vertical_match = same_y
                || y_ov > 0.25 * prev_h.min(cur_h)
                || (cur_cy >= prev[1] - 0.15 * prev_h && cur_cy <= prev[3] + 0.15 * prev_h);

            // Allow bridging normal word spaces while preventing merging across a column gutter.
            let x_gap_tol = (prev_h * 2.2).max(0.022);
            let horiz_match = cur[0] >= prev[0] - 0.008 && cur[0] <= prev[2] + x_gap_tol;

            if vertical_match && horiz_match {
                prev[0] = prev[0].min(cur[0]);
                prev[1] = prev[1].min(cur[1]);
                prev[2] = prev[2].max(cur[2]);
                prev[3] = prev[3].max(cur[3]);
                continue;
            }
        }
        merged.push(cur);
    }

    // Round to 5 decimal places for clean storage and deterministic comparison.
    for r in &mut merged {
        for v in r.iter_mut() {
            *v = (*v * 100_000.0).round() / 100_000.0;
        }
    }
    merged
}

/// Find the reading-order character index in `page.chars` closest to normalized point `pt = [nx, ny]`.
fn nearest_char_index(page: &RawPageData, pt: [f32; 2]) -> Option<usize> {
    let mut best_idx: Option<usize> = None;
    let mut best_score = f32::INFINITY;
    let mut best_center_dist = f32::INFINITY;

    for (idx, c) in page.chars.iter().enumerate() {
        if c.ch.is_whitespace() || !has_valid_bbox(c.bbox) {
            continue;
        }
        let [x0, y0, x1, y1] = c.bbox;
        let dx = if pt[0] < x0 {
            x0 - pt[0]
        } else if pt[0] > x1 {
            pt[0] - x1
        } else {
            0.0
        };
        let dy = if pt[1] < y0 {
            y0 - pt[1]
        } else if pt[1] > y1 {
            pt[1] - y1
        } else {
            0.0
        };

        // Heavily weight vertical distance so horizontal dragging stays locked to the current line.
        let score = dx * dx + (dy * 5.0) * (dy * 5.0);
        let cx = 0.5 * (x0 + x1);
        let cy = 0.5 * (y0 + y1);
        let center_dist = (cx - pt[0]).abs() + (cy - pt[1]).abs();

        if score < best_score - 1e-10
            || ((score - best_score).abs() <= 1e-10 && center_dist < best_center_dist)
        {
            best_score = score;
            best_center_dist = center_dist;
            best_idx = Some(idx);
        }
    }

    best_idx
}

/// Reconstruct clean readable text from a slice of `PageChar`s, inserting spaces across implicit
/// word gaps and line wraps while avoiding double whitespace.
fn reconstruct_text_slice(chars: &[PageChar], page_w: f32) -> String {
    let page_w = page_w.max(1.0);
    let mut out = String::with_capacity(chars.len());
    let mut prev_vis: Option<&PageChar> = None;
    let mut pending_space = false;

    for c in chars {
        if c.ch.is_whitespace() {
            if !out.is_empty() {
                pending_space = true;
            }
            continue;
        }
        if !has_valid_bbox(c.bbox) {
            if pending_space && !out.ends_with(' ') {
                out.push(' ');
            }
            pending_space = false;
            out.push(c.ch);
            continue;
        }

        if let Some(prev) = prev_vis {
            let em_norm = (prev.font_size.max(c.font_size).max(4.0)) / page_w;
            let gap = c.bbox[0] - prev.bbox[2];
            let space_gap = (em_norm * 0.22).max(0.0022);
            let same_line = boxes_on_same_line(prev.bbox, c.bbox);
            if !same_line || gap > space_gap || c.bbox[0] < prev.bbox[0] - 0.008 {
                pending_space = true;
            }
        }

        if pending_space && !out.is_empty() && !out.ends_with(' ') {
            out.push(' ');
        }
        pending_space = false;
        out.push(c.ch);
        prev_vis = Some(c);
    }

    out.trim().to_string()
}

/// Map drag start and end normalized points `[x, y]` onto reading-order character indices,
/// returning the selected text and merged per-line normalized highlight rectangles.
pub fn select_text_between(
    page: &RawPageData,
    start_norm: [f32; 2],
    end_norm: [f32; 2],
) -> Option<(String, Vec<[f32; 4]>)> {
    if page.chars.is_empty() {
        return None;
    }

    let i0 = nearest_char_index(page, start_norm)?;
    let i1 = nearest_char_index(page, end_norm)?;
    let (lo, hi) = if i0 <= i1 { (i0, i1) } else { (i1, i0) };

    let slice = &page.chars[lo..=hi];
    let text = reconstruct_text_slice(slice, page.width);
    if text.is_empty() {
        return None;
    }

    let rects = merge_selection_rects(slice);
    if rects.is_empty() {
        return None;
    }

    Some((text, rects))
}

/// Build a lowercase whitespace-collapsed searchable string for a page alongside a mapping
/// from every byte offset in that string back to the originating `page.chars` index.
fn build_page_search_index(page: &RawPageData) -> (String, Vec<usize>) {
    let page_w = page.width.max(1.0);
    let mut norm = String::with_capacity(page.chars.len());
    let mut byte_to_char: Vec<usize> = Vec::with_capacity(page.chars.len());

    let mut prev_vis: Option<(usize, &PageChar)> = None;
    let mut pending_space_idx: Option<usize> = None;

    for (idx, c) in page.chars.iter().enumerate() {
        if c.ch.is_whitespace() {
            if !norm.is_empty() && pending_space_idx.is_none() {
                pending_space_idx = Some(idx);
            }
            continue;
        }

        if has_valid_bbox(c.bbox) {
            if let Some((_, prev)) = prev_vis {
                let em_norm = (prev.font_size.max(c.font_size).max(4.0)) / page_w;
                let gap = c.bbox[0] - prev.bbox[2];
                let space_gap = (em_norm * 0.22).max(0.0022);
                let same_line = boxes_on_same_line(prev.bbox, c.bbox);
                if (!same_line || gap > space_gap || c.bbox[0] < prev.bbox[0] - 0.008)
                    && pending_space_idx.is_none()
                {
                    pending_space_idx = Some(idx);
                }
            }
        }

        if let Some(sp_idx) = pending_space_idx.take() {
            if !norm.is_empty() && !norm.ends_with(' ') {
                norm.push(' ');
                byte_to_char.push(sp_idx);
            }
        }

        for lc in c.ch.to_lowercase() {
            let before = norm.len();
            norm.push(lc);
            let added = norm.len() - before;
            for _ in 0..added {
                byte_to_char.push(idx);
            }
        }

        if has_valid_bbox(c.bbox) {
            prev_vis = Some((idx, c));
        }
    }

    (norm, byte_to_char)
}

/// Case-insensitive full-document text search returning exact normalized highlight rectangles
/// and surrounding context snippets.
pub fn search_in_pages(pages: &[RawPageData], query: &str) -> Vec<PdfSearchMatch> {
    // Collapse whitespace runs in query and lowercase so multi-word queries match across line wraps.
    let norm_query: String = query
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    if norm_query.is_empty() {
        return Vec::new();
    }

    let mut matches: Vec<PdfSearchMatch> = Vec::new();
    let q_len = norm_query.len();

    for page in pages {
        if page.chars.is_empty() {
            continue;
        }
        let (norm_text, byte_to_char) = build_page_search_index(page);
        if norm_text.len() < q_len {
            continue;
        }

        let mut search_from = 0usize;
        while search_from + q_len <= norm_text.len() {
            let Some(rel_pos) = norm_text[search_from..].find(&norm_query) else {
                break;
            };
            let b_start = search_from + rel_pos;
            let b_end = b_start + q_len;

            let c_start = byte_to_char[b_start];
            let c_end = byte_to_char[b_end - 1].max(c_start);

            let matched_slice = &page.chars[c_start..=c_end.min(page.chars.len() - 1)];
            let rects = merge_selection_rects(matched_slice);
            if let Some(&rect) = rects.first() {
                // Build a clean context snippet around the match (~50 chars each side).
                let ctx_start = c_start.saturating_sub(50);
                let ctx_end = (c_end + 51).min(page.chars.len());
                let raw_snip = reconstruct_text_slice(&page.chars[ctx_start..ctx_end], page.width);
                let snippet = format!(
                    "{}{}{}",
                    if ctx_start > 0 { "..." } else { "" },
                    raw_snip,
                    if ctx_end < page.chars.len() { "..." } else { "" }
                );

                let index = matches.len();
                matches.push(PdfSearchMatch {
                    index,
                    page: page.page,
                    rect,
                    snippet,
                });
            }

            search_from = b_end;
        }
    }

    matches
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_synthetic_page() -> RawPageData {
        let line1 = "Single cell atlas";
        let line2 = "of mouse gastrulation";
        let mut chars = Vec::new();

        for (i, ch) in line1.chars().enumerate() {
            let x0 = 0.10 + (i as f32) * 0.015;
            chars.push(PageChar {
                ch,
                bbox: [x0, 0.10, x0 + 0.013, 0.12],
                font_size: 10.0,
                font_name: "Helvetica-Bold".to_string(),
                is_bold: true,
                is_italic: false,
            });
        }
        chars.push(PageChar {
            ch: '\n',
            bbox: [0.0, 0.0, 0.0, 0.0],
            font_size: 10.0,
            font_name: "Helvetica".to_string(),
            is_bold: false,
            is_italic: false,
        });
        for (i, ch) in line2.chars().enumerate() {
            let x0 = 0.10 + (i as f32) * 0.015;
            chars.push(PageChar {
                ch,
                bbox: [x0, 0.135, x0 + 0.013, 0.155],
                font_size: 10.0,
                font_name: "Helvetica".to_string(),
                is_bold: false,
                is_italic: false,
            });
        }

        let (words, full_text) = build_words_and_full_text(&chars, 612.0);
        RawPageData {
            page: 1,
            width: 612.0,
            height: 792.0,
            chars,
            words,
            objects: Vec::new(),
            full_text,
            links: Vec::new(),
        }
    }

    #[test]
    fn test_merge_select_and_search_synthetic() {
        let page = make_synthetic_page();
        assert_eq!(page.words.len(), 6);
        assert_eq!(page.words[0].char_x.len(), page.words[0].text.chars().count() + 1);

        let all_rects = merge_selection_rects(&page.chars);
        assert_eq!(all_rects.len(), 2, "expected 2 crisp line rects");

        // Select across lines from "cell" on line 1 to "mouse" on line 2.
        let (sel_text, sel_rects) =
            select_text_between(&page, [0.205, 0.11], [0.215, 0.145]).expect("selection");
        assert!(sel_text.contains("cell atlas"));
        assert!(sel_text.contains("mouse"));
        assert_eq!(sel_rects.len(), 2);

        // Case-insensitive search across line wrap!
        let hits = search_in_pages(&[page], "ATLAS   OF MOUSE");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].page, 1);
        assert!(hits[0].rect[2] > hits[0].rect[0]);
        assert!(hits[0].snippet.contains("atlas"));
    }

    fn push_run(
        chars: &mut Vec<PageChar>,
        s: &str,
        start_x: f32,
        y0: f32,
        y1: f32,
        step_x: f32,
        font_size: f32,
    ) -> f32 {
        let mut x = start_x;
        for ch in s.chars() {
            chars.push(PageChar {
                ch,
                bbox: [x, y0, x + step_x * 0.92, y1],
                font_size,
                font_name: "Helvetica".to_string(),
                is_bold: false,
                is_italic: false,
            });
            x += step_x;
        }
        x
    }

    #[test]
    fn test_superscript_splitting_preserves_subscripts_and_smallcaps() {
        let mut chars = Vec::new();
        // Line 1: "plan.1 embryogenesis.5–8 recorder18. tissue29,30—that"
        let mut x = 0.08;
        x = push_run(&mut chars, "plan.", x, 0.200, 0.215, 0.008, 9.0);
        x = push_run(&mut chars, "1", x, 0.195, 0.205, 0.006, 5.8);
        x += 0.012;
        x = push_run(&mut chars, "embryogenesis.", x, 0.200, 0.215, 0.008, 9.0);
        x = push_run(&mut chars, "5–8", x, 0.195, 0.205, 0.006, 5.8);
        x += 0.012;
        x = push_run(&mut chars, "recorder", x, 0.200, 0.215, 0.008, 9.0);
        x = push_run(&mut chars, "18", x, 0.195, 0.205, 0.006, 5.8);
        x = push_run(&mut chars, ".", x, 0.200, 0.215, 0.005, 9.0);
        x += 0.012;
        x = push_run(&mut chars, "tissue", x, 0.200, 0.215, 0.008, 9.0);
        x = push_run(&mut chars, "29,30", x, 0.195, 0.205, 0.006, 5.8);
        let _ = push_run(&mut chars, "—that", x, 0.200, 0.215, 0.008, 9.0);

        // Line 2: Subscripts log2, F1, P0, H2O + Small-caps REFERENCES (must NOT split!)
        let mut x2 = 0.08;
        x2 = push_run(&mut chars, "log", x2, 0.240, 0.255, 0.008, 9.0);
        x2 = push_run(&mut chars, "2", x2, 0.247, 0.258, 0.006, 5.8);
        x2 += 0.012;
        x2 = push_run(&mut chars, "F", x2, 0.240, 0.255, 0.008, 9.0);
        x2 = push_run(&mut chars, "1", x2, 0.247, 0.258, 0.006, 5.8);
        x2 += 0.012;
        x2 = push_run(&mut chars, "P", x2, 0.240, 0.255, 0.008, 9.0);
        x2 = push_run(&mut chars, "0", x2, 0.247, 0.258, 0.006, 5.8);
        x2 += 0.012;
        x2 = push_run(&mut chars, "H", x2, 0.240, 0.255, 0.008, 9.0);
        x2 = push_run(&mut chars, "2", x2, 0.247, 0.258, 0.006, 5.8);
        x2 = push_run(&mut chars, "O", x2, 0.240, 0.255, 0.008, 9.0);
        x2 += 0.012;
        x2 = push_run(&mut chars, "R", x2, 0.240, 0.255, 0.009, 10.0);
        let _ = push_run(&mut chars, "EFERENCES", x2, 0.243, 0.255, 0.007, 7.5);

        let (words, _) = build_words_and_full_text(&chars, 612.0);
        let line0: Vec<&str> = words
            .iter()
            .filter(|w| w.line_idx == 0)
            .map(|w| w.text.as_str())
            .collect();
        let line1: Vec<&str> = words
            .iter()
            .filter(|w| w.line_idx == 1)
            .map(|w| w.text.as_str())
            .collect();

        assert_eq!(
            line0,
            vec!["plan.", "1", "embryogenesis.", "5–8", "recorder", "18", ".", "tissue", "29,30", "—that"]
        );
        assert_eq!(line1, vec!["log2", "F1", "P0", "H2O", "REFERENCES"]);
    }

    #[test]
    fn test_drop_cap_wrapped_lines_start_distinct_line_indices() {
        let mut chars = Vec::new();
        // Multi-line drop cap 'D' spanning y=0.200..0.248 at x=0.07..0.102
        chars.push(PageChar {
            ch: 'D',
            bbox: [0.070, 0.200, 0.102, 0.248],
            font_size: 28.0,
            font_name: "Times-Bold".to_string(),
            is_bold: true,
            is_italic: false,
        });
        // Line 1 beside drop cap: x=0.105..0.48
        let x1 = push_run(&mut chars, "ifferentiation", 0.105, 0.200, 0.214, 0.008, 9.5);
        let _ = push_run(&mut chars, "1–3", x1, 0.195, 0.205, 0.006, 6.0);
        let _ = push_run(&mut chars, "proceeds", 0.400, 0.200, 0.214, 0.009, 9.5);
        // Line 2 beside drop cap: x=0.105..0.48
        let _ = push_run(&mut chars, "rapidly", 0.105, 0.217, 0.231, 0.008, 9.5);
        let _ = push_run(&mut chars, "during", 0.400, 0.217, 0.231, 0.009, 9.5);
        // Line 3 beside drop cap: x=0.105..0.48
        let _ = push_run(&mut chars, "early", 0.105, 0.234, 0.248, 0.008, 9.5);
        let _ = push_run(&mut chars, "gastrulation.", 0.360, 0.234, 0.248, 0.009, 9.5);

        let (words, _) = build_words_and_full_text(&chars, 612.0);
        let l_diff = words.iter().find(|w| w.text.contains("ifferentiation")).unwrap().line_idx;
        let l_sup = words.iter().find(|w| w.text == "1–3").unwrap().line_idx;
        let l_rapid = words.iter().find(|w| w.text == "rapidly").unwrap().line_idx;
        let l_early = words.iter().find(|w| w.text == "early").unwrap().line_idx;

        assert_eq!(l_diff, l_sup, "superscript must stay on line 1");
        assert_ne!(l_diff, l_rapid, "line 2 must not fuse with line 1");
        assert_ne!(l_rapid, l_early, "line 3 must not fuse with line 2");
    }
}
