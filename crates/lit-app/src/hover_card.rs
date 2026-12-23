//! Smart Non-Overlapping Floating HoverCards for Figure Mentions, Figure Panels, Acronyms, and Citations.
//!
//! Ported with full placement and content parity from `HoverCard.tsx`.

use std::collections::HashSet;

use egui::text::{LayoutJob, TextFormat};
use egui::{
    Align, Area, Color32, CornerRadius, CursorIcon, FontFamily, FontId, Frame, Id, Key, Layout,
    Margin, Order, Pos2, Rect, RichText, ScrollArea, Sense, Shadow, Stroke, StrokeKind, TextEdit,
    Ui, Vec2, pos2, vec2,
};
use lit_core::models::{
    AcronymEntry, AnnotationCreate, AnnotationItem, AnnotationUpdate, CitationEntry,
    CitationMention, FigureData, FigureMention, PanelData, PaperSummary,
};
use once_cell::sync::Lazy;
use regex::Regex;

use crate::icons::{self, Icon};
use crate::inspector_panel::{
    CropFetcher, FigureCropView, ZoomableFigureState, compute_figure_view, show_zoomable_figure,
    size_to_physical,
};
use crate::reader_view::ReaderAction;
use crate::theme::{LitPalette, palette, pill_badge};

const TOPBAR_H: f32 = 82.0;
const EDGE_PAD: f32 = 10.0;

/// Interactive hover target triggered from the PDF reader canvas.
#[derive(Debug, Clone)]
pub enum HoverTarget {
    Mention {
        mention: FigureMention,
        figure: Option<FigureData>,
        panels: Vec<PanelData>,
        anchor_pos: Pos2,
        anchor_rect: Rect,
        excerpt_rects: Vec<Rect>,
        page_rect: Rect,
    },
    Panel {
        figure: FigureData,
        panel: PanelData,
        mentions: Vec<FigureMention>,
        anchor_pos: Pos2,
        anchor_rect: Rect,
        page_rect: Rect,
    },
    Acronym {
        acronym: AcronymEntry,
        anchor_pos: Pos2,
        anchor_rect: Rect,
        #[allow(dead_code)]
        page_rect: Rect,
    },
    Citation {
        citation_mention: CitationMention,
        entries: Vec<CitationEntry>,
        anchor_pos: Pos2,
        anchor_rect: Rect,
        #[allow(dead_code)]
        page_rect: Rect,
    },
}

impl HoverTarget {
    pub fn key(&self) -> String {
        match self {
            Self::Mention { mention, .. } => format!("mention:{}", mention.id),
            Self::Panel { panel, .. } => format!("panel:{}", panel.id),
            Self::Acronym {
                acronym,
                anchor_rect,
                ..
            } => format!(
                "acronym:{}:{:.0}:{:.0}",
                acronym.id,
                anchor_rect.left(),
                anchor_rect.top()
            ),
            Self::Citation {
                citation_mention, ..
            } => format!("cite:{}", citation_mention.id),
        }
    }

    pub fn is_acronym(&self) -> bool {
        matches!(self, Self::Acronym { .. })
    }

    #[allow(dead_code)]
    pub fn is_figure_or_panel(&self) -> bool {
        matches!(self, Self::Mention { .. } | Self::Panel { .. })
    }
}

/// Split representation of a bibliography reference string with its paper title isolated for bolding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CitationTitleSplit {
    pub before: String,
    pub title: String,
    pub after: String,
}

static RE_DOI_INLINE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)\b(10\.\d{4,9}/[-._;()/:A-Za-z0-9]+)").unwrap());
static RE_ARXIV_INLINE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)\barXiv\s*[:\s]\s*(\d{4}\.\d{4,5}(?:v\d+)?)\b").unwrap());
static RE_URL_INLINE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r#"https?://[^\s<>"')]+"#).unwrap());
static RE_TITLE_ABBREV_END: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)(?:^|[\s(])(?:vs|e\.g|i\.e|fig|figs|dr|st|no|vol|approx|spp|sp|et\s+al)$")
        .unwrap()
});
static RE_SPECIES_INITIAL: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?:^|[\s(\-])([A-Z])$").unwrap());
static RE_TAIL_LINK: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)\s+(?:https?://|doi:|10\.\d{4,9}/)").unwrap());
static RE_BAD_TITLE_PREFIX: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)^(?:https?://|doi:|10\.\d{4}|pp\.|\d+[,:\-\s])").unwrap());
static RE_PAREN_YEAR: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\(\s*(?:19|20)\d{2}[a-z]?\s*\)\s*[.:,]\s+").unwrap());
static RE_ET_AL: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)\bet\s+al\.?\s*[,.:]\s+").unwrap());
static RE_PAREN_YEAR_START: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^\(\s*(?:19|20)\d{2}").unwrap());
static RE_DOT_SPACE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\.\s+").unwrap());
static RE_LEADING_REF_NUM: Lazy<Regex> = Lazy::new(|| Regex::new(r"^\s*\d{1,4}$").unwrap());
static RE_AUTH_CONT_1: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"^(?:&|and\b|[A-Z]\.(?:\s|$|-)|[A-Z][a-zA-Z\u00C0-\u024F'-]+,\s+[A-Z]\.)").unwrap()
});
static RE_AUTH_CONT_VANCOUVER: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^[A-Z][a-zA-Z\u00C0-\u024F'-]+\s+[A-Z]{1,4}[,.]").unwrap());
static RE_AUTH_CONT_SCIENCE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^[A-Z]\.\s+[A-Z][a-z]+").unwrap());
static RE_SCIENCE_AUTHORS: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"^(?:\d+\.\s+)?(?:[A-Z]\.\s+)+[A-Z][a-zA-Z\u00C0-\u024F'-]+(?:,\s+(?:and\s+)?(?:[A-Z]\.\s+)+[A-Z][a-zA-Z\u00C0-\u024F'-]+)*,\s+",
    )
    .unwrap()
});

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else if b == b' ' {
            out.push('+');
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Resolve the best online URL for a bibliography citation (DOI -> URL -> PMID -> arXiv -> Google Scholar).
pub fn citation_direct_online_url(entry: &CitationEntry, matched: Option<&PaperSummary>) -> String {
    if let Some(m) = matched {
        if let Some(doi) = m.doi.as_deref() {
            let clean = doi.trim();
            if !clean.is_empty() {
                let stripped = clean
                    .trim_start_matches("https://doi.org/")
                    .trim_start_matches("http://doi.org/")
                    .trim_start_matches("https://dx.doi.org/")
                    .trim_start_matches("http://dx.doi.org/");
                return format!("https://doi.org/{stripped}");
            }
        }
        let url = m.url.trim();
        if url.starts_with("http://") || url.starts_with("https://") {
            return url.to_string();
        }
        if let Some(pmid) = m.pmid.as_deref() {
            let p = pmid.trim();
            if !p.is_empty() {
                return format!("https://pubmed.ncbi.nlm.nih.gov/{p}/");
            }
        }
        if let Some(arxiv) = m.arxiv_id.as_deref() {
            let a = arxiv.trim().trim_start_matches("arXiv:").trim_start_matches("arxiv:");
            if !a.is_empty() {
                return format!("https://arxiv.org/abs/{a}");
            }
        }
    }

    if let Some(cap) = RE_DOI_INLINE.captures(&entry.raw_text) {
        let mut doi = cap[1]
            .trim_end_matches(|c: char| matches!(c, '.' | ',' | ';' | ')' | ']' | '}' | '"' | '\''))
            .to_string();
        while doi.ends_with(')') && doi.matches(')').count() > doi.matches('(').count() {
            doi.pop();
        }
        if doi.len() >= 8 {
            return format!("https://doi.org/{doi}");
        }
    }

    if let Some(cap) = RE_ARXIV_INLINE.captures(&entry.raw_text) {
        return format!("https://arxiv.org/abs/{}", &cap[1]);
    }

    if let Some(m) = RE_URL_INLINE.find(&entry.raw_text) {
        let clean = m
            .as_str()
            .trim_end_matches(|c: char| matches!(c, '.' | ',' | ';' | ']'));
        return clean.to_string();
    }

    // Fallback: Google Scholar query using parsed title or cleaned raw text
    let query = split_citation_title(&entry.raw_text, None)
        .map(|s| s.title)
        .unwrap_or_else(|| entry.raw_text.chars().take(160).collect());
    format!(
        "https://scholar.google.com/scholar?q={}",
        percent_encode(query.trim())
    )
}

/// Resolve the best online URL for the currently open paper (falling back to its parent paper if
/// viewing a linked supplement directly), preferring DOI -> URL -> PMID -> arXiv -> Google Scholar.
fn current_paper_online_url(
    active_paper_id: &str,
    library_papers: &[PaperSummary],
) -> Option<String> {
    let paper = library_papers
        .iter()
        .find(|p| p.paper_id == active_paper_id)
        .map(|p| {
            if p.is_supplement {
                p.parent_paper_id
                    .as_deref()
                    .and_then(|parent_id| {
                        library_papers.iter().find(|lp| lp.paper_id == parent_id)
                    })
                    .unwrap_or(p)
            } else {
                p
            }
        })?;
    let url = crate::library_view::paper_online_url(paper);
    (!url.trim().is_empty()).then_some(url)
}

/// Match a bibliography `CitationEntry` against the user's library (DOI match or >=80% title overlap within ±1 yr).
pub fn find_library_match_for_citation<'a>(
    entry: &CitationEntry,
    library_papers: &'a [PaperSummary],
) -> Option<&'a PaperSummary> {
    if library_papers.is_empty() {
        return None;
    }
    let ref_lower = entry.raw_text.to_lowercase();
    let ref_words: HashSet<String> = ref_lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| w.len() >= 4)
        .map(str::to_string)
        .collect();
    let entry_yr: Option<i32> = entry.year.as_deref().and_then(|s| s.trim().parse().ok());

    for p in library_papers {
        if p.is_supplement {
            continue;
        }
        if let Some(doi) = p.doi.as_deref() {
            let d = doi.trim().to_lowercase();
            if !d.is_empty() && ref_lower.contains(&d) {
                return Some(p);
            }
        }
        let title_words: Vec<String> = p
            .title
            .to_lowercase()
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|w| w.len() >= 4)
            .map(str::to_string)
            .collect();
        if title_words.len() < 3 {
            continue;
        }
        if let (Some(ey), Some(py)) = (entry_yr, p.year) {
            if (ey - py).abs() > 1 {
                continue;
            }
        }
        let hits = title_words.iter().filter(|w| ref_words.contains(*w)).count();
        if hits as f32 / title_words.len() as f32 >= 0.8 {
            return Some(p);
        }
    }
    None
}

fn find_citation_title_end(text: &str, start: usize) -> Option<usize> {
    if start >= text.len() || !text.is_char_boundary(start) {
        return None;
    }
    for (rel_idx, ch) in text[start..].char_indices() {
        if ch != '.' && ch != '?' && ch != '!' {
            continue;
        }
        let i = start + rel_idx;
        let next_idx = i + ch.len_utf8();
        let after = &text[next_idx..];
        if !after.is_empty() && !after.starts_with(char::is_whitespace) {
            continue;
        }
        if ch == '.' {
            let before = &text[start..i];
            if before.chars().last().is_some_and(|c| c.is_ascii_digit())
                && after.chars().next().is_some_and(|c| c.is_ascii_digit())
            {
                continue;
            }
            if RE_SPECIES_INITIAL.is_match(before)
                && after
                    .trim_start()
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_lowercase())
            {
                continue;
            }
            if RE_TITLE_ABBREV_END.is_match(before) {
                continue;
            }
            if before.chars().count() < 10 {
                continue;
            }
        }
        return Some(next_idx);
    }

    if let Some(m) = RE_TAIL_LINK.find(&text[start..]) {
        if m.start() >= 12 {
            return Some(start + m.start());
        }
    }
    None
}

/// Split a raw bibliography citation string into `{ before, title, after }` so the title can be
/// rendered in bold while preserving the exact original reference string.
pub fn split_citation_title(
    raw_text: &str,
    known_title: Option<&str>,
) -> Option<CitationTitleSplit> {
    if raw_text.chars().count() < 20 {
        return None;
    }

    let make_result = |s: usize, e: usize| -> Option<CitationTitleSplit> {
        if s >= e || e > raw_text.len() || !raw_text.is_char_boundary(s) || !raw_text.is_char_boundary(e) {
            return None;
        }
        let slice = &raw_text[s..e];
        let trimmed = slice.trim();
        let core = trimmed.trim_end_matches(['.', '?', '!']).trim();
        let core_len = core.chars().count();
        if !(10..=320).contains(&core_len) {
            return None;
        }
        if core.split_whitespace().count() < 2 {
            return None;
        }
        if RE_BAD_TITLE_PREFIX.is_match(core) {
            return None;
        }
        let lead_trim = slice.len() - slice.trim_start().len();
        let start = s + lead_trim;
        let end = start + trimmed.len();
        Some(CitationTitleSplit {
            before: raw_text[..start].to_string(),
            title: raw_text[start..end].to_string(),
            after: raw_text[end..].to_string(),
        })
    };

    // 0. Known library paper title match
    if let Some(kt) = known_title {
        let kt = kt.trim();
        if kt.chars().count() >= 12 {
            let words: Vec<String> = kt
                .trim_end_matches(['.', '?', '!'])
                .split(|c: char| !c.is_ascii_alphanumeric())
                .filter(|w| w.len() >= 2)
                .map(regex::escape)
                .collect();
            if words.len() >= 3 {
                let pat = format!("(?i){}", words.join("[^A-Za-z0-9]{1,6}"));
                if let Ok(re) = Regex::new(&pat) {
                    if let Some(m) = re.find(raw_text) {
                        let mut end = m.end();
                        if end < raw_text.len()
                            && raw_text[end..]
                                .chars()
                                .next()
                                .is_some_and(|c| matches!(c, '.' | '?' | '!'))
                        {
                            end += 1;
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
    if let Some(m) = RE_PAREN_YEAR.find(raw_text) {
        if (m.start() as f32) < (raw_text.len() as f32) * 0.75 {
            if let Some(end) = find_citation_title_end(raw_text, m.end()) {
                if let Some(res) = make_result(m.end(), end) {
                    return Some(res);
                }
            }
        }
    }

    // 2. Science / Nature / Vancouver with `et al., ` or `et al. `
    if let Some(m) = RE_ET_AL.find(raw_text) {
        if (m.start() as f32) < (raw_text.len() as f32) * 0.75
            && !RE_PAREN_YEAR_START.is_match(&raw_text[m.end()..])
        {
            if let Some(end) = find_citation_title_end(raw_text, m.end()) {
                if let Some(res) = make_result(m.end(), end) {
                    return Some(res);
                }
            }
        }
    }

    // 3. Nature / Vancouver author-list boundary detection
    for m in RE_DOT_SPACE.find_iter(raw_text) {
        let pos = m.start();
        let start = m.end();
        if (start as f32) > (raw_text.len() as f32) * 0.65 {
            break;
        }
        if RE_LEADING_REF_NUM.is_match(&raw_text[..pos]) {
            continue;
        }
        let rest = &raw_text[start..];
        if RE_AUTH_CONT_1.is_match(rest)
            || RE_AUTH_CONT_VANCOUVER.is_match(rest)
            || RE_AUTH_CONT_SCIENCE.is_match(rest)
        {
            continue;
        }
        if let Some(end) = find_citation_title_end(raw_text, start) {
            if let Some(res) = make_result(start, end) {
                return Some(res);
            }
        }
    }

    // 4. Science style without `et al.`
    if let Some(m) = RE_SCIENCE_AUTHORS.find(raw_text) {
        if let Some(end) = find_citation_title_end(raw_text, m.end()) {
            if let Some(res) = make_result(m.end(), end) {
                return Some(res);
            }
        }
    }

    None
}

/// Safely resolve a byte range from `[hl_start, hl_end)` whether indices were produced as UTF-8
/// byte offsets or Unicode scalar character indices.
fn safe_highlight_byte_range(excerpt: &str, hl_start: usize, hl_end: usize) -> Option<(usize, usize)> {
    if hl_end <= hl_start {
        return None;
    }
    if hl_end <= excerpt.len() && excerpt.is_char_boundary(hl_start) && excerpt.is_char_boundary(hl_end) {
        return Some((hl_start, hl_end));
    }
    let chars: Vec<(usize, char)> = excerpt.char_indices().collect();
    if hl_end <= chars.len() {
        let b0 = chars[hl_start].0;
        let b1 = if hl_end == chars.len() {
            excerpt.len()
        } else {
            chars[hl_end].0
        };
        if b1 > b0 {
            return Some((b0, b1));
        }
    }
    None
}

/// Build an `egui::text::LayoutJob` highlighting the mention span inside an in-text excerpt.
pub fn render_highlighted_excerpt_job(
    excerpt: &str,
    hl_start: usize,
    hl_end: usize,
    font_id: FontId,
    text_color: Color32,
    hl_bg: Color32,
    hl_fg: Color32,
) -> LayoutJob {
    let mut job = LayoutJob::default();
    let base_fmt = TextFormat {
        font_id: font_id.clone(),
        color: text_color,
        ..Default::default()
    };
    if let Some((b0, b1)) = safe_highlight_byte_range(excerpt, hl_start, hl_end) {
        if b0 > 0 {
            job.append(&excerpt[..b0], 0.0, base_fmt.clone());
        }
        job.append(
            &excerpt[b0..b1],
            0.0,
            TextFormat {
                font_id,
                color: hl_fg,
                background: hl_bg,
                ..Default::default()
            },
        );
        if b1 < excerpt.len() {
            job.append(&excerpt[b1..], 0.0, base_fmt);
        }
    } else {
        job.append(excerpt, 0.0, base_fmt);
    }
    job
}

/// Exact port of `HoverCard.tsx::useMouseAnchoredPosition`:
/// computes a clean non-overlapping screen coordinate for a floating HoverCard of size `card_size`
/// inside `viewport` (accounting for right-side inspector/drawer width `inspector_right_offset`).
pub fn compute_hover_card_pos(
    target: &HoverTarget,
    card_size: Vec2,
    viewport: Rect,
    inspector_right_offset: f32,
) -> Pos2 {
    let min_left = viewport.left() + EDGE_PAD;
    let right_bound = (viewport.right() - inspector_right_offset - EDGE_PAD).max(min_left + 120.0);
    let min_top = viewport.top() + TOPBAR_H + 6.0;
    let max_bottom = (viewport.bottom() - EDGE_PAD).max(min_top + 100.0);

    let w = card_size.x.min((right_bound - min_left).max(120.0));
    let h = card_size.y.min((max_bottom - min_top).max(80.0));

    let clamp_x = |x: f32| x.clamp(min_left, (right_bound - w).max(min_left));
    let clamp_y = |y: f32| y.clamp(min_top, (max_bottom - h).max(min_top));

    match target {
        HoverTarget::Mention {
            anchor_pos,
            anchor_rect,
            page_rect,
            ..
        }
        | HoverTarget::Panel {
            anchor_pos,
            anchor_rect,
            page_rect,
            ..
        } => {
            let is_mention = matches!(target, HoverTarget::Mention { .. });
            let avoid_rects: Vec<Rect> = match target {
                HoverTarget::Mention { excerpt_rects, .. } if !excerpt_rects.is_empty() => {
                    let mut v = excerpt_rects.clone();
                    v.push(*anchor_rect);
                    v
                }
                _ => vec![*anchor_rect],
            };

            // For 2-column wrapped mention sentences, build the local avoid box from the lines in
            // the same column band while still scoring exact overlap against ALL excerpt rects.
            let local_avoid: Vec<Rect> = if is_mention {
                let filtered: Vec<Rect> = avoid_rects
                    .iter()
                    .copied()
                    .filter(|er| {
                        let horiz_near = er.right() >= anchor_rect.left() - page_rect.width() * 0.35
                            && er.left() <= anchor_rect.right() + page_rect.width() * 0.35;
                        let vert_near =
                            (er.top() - anchor_rect.top()).abs() <= page_rect.height() * 0.25;
                        horiz_near && vert_near
                    })
                    .collect();
                if filtered.is_empty() {
                    avoid_rects.clone()
                } else {
                    filtered
                }
            } else {
                avoid_rects.clone()
            };

            let mut union_l = f32::INFINITY;
            let mut union_t = f32::INFINITY;
            let mut union_r = f32::NEG_INFINITY;
            let mut union_b = f32::NEG_INFINITY;
            for b in &local_avoid {
                union_l = union_l.min(b.left());
                union_t = union_t.min(b.top());
                union_r = union_r.max(b.right());
                union_b = union_b.max(b.bottom());
            }

            let gap = if is_mention { 24.0 } else { 16.0 };
            let pad_x = if is_mention { 14.0 } else { 0.0 };
            let pad_y = if is_mention { 16.0 } else { 0.0 };

            let overlap_area = |lx: f32, ty: f32, padded: bool| -> f32 {
                let px = if padded { pad_x } else { 0.0 };
                let py = if padded { pad_y } else { 0.0 };
                let mut total = 0.0_f32;
                for ar in &avoid_rects {
                    let ix = ((lx + w).min(ar.right() + px) - lx.max(ar.left() - px)).max(0.0);
                    let iy = ((ty + h).min(ar.bottom() + py) - ty.max(ar.top() - py)).max(0.0);
                    total += ix * iy;
                }
                total
            };

            let cursor_dist = |lx: f32, ty: f32| -> f32 {
                let cx = anchor_pos.x.clamp(lx, lx + w);
                let cy = anchor_pos.y.clamp(ty, ty + h);
                (anchor_pos.x - cx).hypot(anchor_pos.y - cy)
            };

            let side_y = clamp_y(anchor_pos.y - (h * 0.25).min(60.0));
            let stack_x = clamp_x(anchor_pos.x - w * 0.35);

            struct Candidate {
                left: f32,
                top: f32,
                fits: bool,
                clamped_left: f32,
                clamped_top: f32,
            }

            let mut candidates = vec![
                // Right of avoid box
                Candidate {
                    left: union_r + gap,
                    top: side_y,
                    fits: union_r + gap + w <= right_bound,
                    clamped_left: clamp_x(union_r + gap),
                    clamped_top: side_y,
                },
                // Left of avoid box
                Candidate {
                    left: union_l - gap - w,
                    top: side_y,
                    fits: union_l - gap - w >= min_left,
                    clamped_left: clamp_x(union_l - gap - w),
                    clamped_top: side_y,
                },
                // Strictly below avoid box
                Candidate {
                    left: stack_x,
                    top: union_b + gap,
                    fits: union_b + gap + h <= max_bottom,
                    clamped_left: stack_x,
                    clamped_top: clamp_y(union_b + gap),
                },
                // Strictly above avoid box
                Candidate {
                    left: stack_x,
                    top: union_t - gap - h,
                    fits: union_t - gap - h >= min_top,
                    clamped_left: stack_x,
                    clamped_top: clamp_y(union_t - gap - h),
                },
            ];

            if is_mention {
                candidates.push(Candidate {
                    left: page_rect.right() + gap,
                    top: side_y,
                    fits: page_rect.right() + gap + w <= right_bound,
                    clamped_left: clamp_x(page_rect.right() + gap),
                    clamped_top: side_y,
                });
                candidates.push(Candidate {
                    left: page_rect.left() - gap - w,
                    top: side_y,
                    fits: page_rect.left() - gap - w >= min_left,
                    clamped_left: clamp_x(page_rect.left() - gap - w),
                    clamped_top: side_y,
                });
            }

            let mut clean: Vec<&Candidate> = candidates
                .iter()
                .filter(|c| c.fits && overlap_area(c.left, c.top, true) <= 0.001)
                .collect();

            if !clean.is_empty() {
                clean.sort_by(|a, b| {
                    cursor_dist(a.left, a.top)
                        .partial_cmp(&cursor_dist(b.left, b.top))
                        .unwrap_or(std::cmp::Ordering::Equal)
                });
                Pos2::new(clean[0].left, clean[0].top)
            } else {
                candidates.sort_by(|a, b| {
                    let oa0 = overlap_area(a.clamped_left, a.clamped_top, false);
                    let ob0 = overlap_area(b.clamped_left, b.clamped_top, false);
                    oa0.partial_cmp(&ob0)
                        .unwrap_or(std::cmp::Ordering::Equal)
                        .then_with(|| {
                            let oa1 = overlap_area(a.clamped_left, a.clamped_top, true);
                            let ob1 = overlap_area(b.clamped_left, b.clamped_top, true);
                            oa1.partial_cmp(&ob1).unwrap_or(std::cmp::Ordering::Equal)
                        })
                        .then_with(|| {
                            cursor_dist(a.clamped_left, a.clamped_top)
                                .partial_cmp(&cursor_dist(b.clamped_left, b.clamped_top))
                                .unwrap_or(std::cmp::Ordering::Equal)
                        })
                });
                Pos2::new(candidates[0].clamped_left, candidates[0].clamped_top)
            }
        }
        HoverTarget::Acronym {
            anchor_pos,
            anchor_rect,
            ..
        } => {
            let gap_y = 6.0;
            let below_top = anchor_rect.bottom() + gap_y;
            let above_top = anchor_rect.top() - h - gap_y;
            let top = if below_top + h <= max_bottom {
                below_top
            } else if above_top >= min_top {
                above_top
            } else {
                clamp_y(max_bottom - h)
            };
            let left = clamp_x(anchor_pos.x + 8.0);
            Pos2::new(left, top)
        }
        HoverTarget::Citation {
            anchor_pos,
            anchor_rect,
            ..
        } => {
            let gap_y = 8.0;
            let below_top = anchor_rect.bottom() + gap_y;
            let above_top = anchor_rect.top() - h - gap_y;
            let top = if below_top + h <= max_bottom {
                below_top
            } else if above_top >= min_top {
                above_top
            } else {
                clamp_y(max_bottom - h)
            };
            let left = clamp_x(anchor_pos.x - 28.0);
            Pos2::new(left, top)
        }
    }
}

/// Softly clamp a user-positioned HoverCard inside the viewport so its header always stays
/// reachable without snapping away from hovered text.
pub fn clamp_pinned_pos(pos: Pos2, viewport: Rect) -> Pos2 {
    let min_x = viewport.left() + 8.0;
    let max_x = (viewport.right() - 120.0).max(min_x);
    let min_y = viewport.top() + 8.0;
    let max_y = (viewport.bottom() - 40.0).max(min_y);
    Pos2::new(pos.x.clamp(min_x, max_x), pos.y.clamp(min_y, max_y))
}

/// Anchor a resized Mention card (e.g., toggling `Full` <-> `Panels`) right where the live mouse
/// pointer is so the pointer stays comfortably inside the card's top-right header instead of
/// jumping across the screen and triggering hover-leave auto-close.
pub fn compute_mouse_anchored_toggle_pos(
    ptr: Pos2,
    prev_card_rect: Rect,
    new_size: Vec2,
    viewport: Rect,
) -> Pos2 {
    let new_w = new_size.x.max(120.0);
    let new_h = new_size.y.max(80.0);
    let pad_lo_x = 24.0_f32.min(new_w * 0.5);
    let pad_hi_x = (new_w - 24.0).max(pad_lo_x);
    let dist_from_right = (prev_card_rect.right() - ptr.x).clamp(pad_lo_x, pad_hi_x);
    let dist_from_top = (ptr.y - prev_card_rect.top()).clamp(10.0, 40.0);

    let min_x = viewport.left() + EDGE_PAD;
    let max_x = (viewport.right() - new_w - EDGE_PAD).max(min_x);
    let base_min_y = viewport.top() + TOPBAR_H.min(44.0);
    let min_y = base_min_y.min((ptr.y - 10.0).max(viewport.top() + EDGE_PAD));
    let max_y = (viewport.bottom() - new_h - EDGE_PAD).max(min_y);

    let target_x = (ptr.x + dist_from_right - new_w).clamp(min_x, max_x);
    let target_y = (ptr.y - dist_from_top).clamp(min_y, max_y);
    Pos2::new(target_x, target_y)
}

const CARD_FRAME_PAD_X: f32 = 20.0;
const CARD_FRAME_PAD_Y: f32 = 20.0;

/// Which edge or corner handle is actively resizing the HoverCard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ResizeAxis {
    #[default]
    Corner,     // bottom-right corner: both X and Y
    RightEdge,  // right edge strip: width only
    BottomEdge, // bottom edge strip: height only
}

fn resize_cursor_icon(axis: ResizeAxis) -> CursorIcon {
    match axis {
        ResizeAxis::Corner => CursorIcon::ResizeNwSe,
        ResizeAxis::RightEdge => CursorIcon::ResizeHorizontal,
        ResizeAxis::BottomEdge => CursorIcon::ResizeVertical,
    }
}

/// Compute a smooth scale multiplier for corner or right-edge drag resizing.
fn compute_resize_factor(delta: Vec2, start_w: f32, start_h: f32, horizontal_only: bool) -> f32 {
    let sw = start_w.max(200.0);
    let rx = (sw + delta.x).max(140.0) / sw;
    if horizontal_only {
        return rx;
    }
    let sh = start_h.max(140.0);
    let ry = (sh + delta.y).max(100.0) / sh;
    if rx >= 1.0 && ry >= 1.0 {
        rx.max(ry)
    } else if rx <= 1.0 && ry <= 1.0 {
        rx.min(ry)
    } else {
        (rx + ry - 1.0).max(0.1)
    }
}

/// Compute a proportional image scale multiplier for any edge/corner resize axis.
fn compute_resize_factor_for_axis(
    delta: Vec2,
    start_w: f32,
    start_h: f32,
    axis: ResizeAxis,
) -> f32 {
    match axis {
        ResizeAxis::Corner => compute_resize_factor(delta, start_w, start_h, false),
        ResizeAxis::RightEdge => compute_resize_factor(delta, start_w, start_h, true),
        ResizeAxis::BottomEdge => {
            let sh = start_h.max(140.0);
            (sh + delta.y).max(100.0) / sh
        }
    }
}

/// Apply an independent 2D width/height resize delta to a text/list HoverCard (`Citation` or
/// `Panel`), updating only the axis (or axes) owned by `axis`.
fn apply_text_card_resize(
    axis: ResizeAxis,
    delta: Vec2,
    start_w: f32,
    start_h: f32,
    viewport: Rect,
    custom_w: &mut Option<f32>,
    custom_h: &mut Option<f32>,
) {
    let max_w = (viewport.width() - 40.0).max(320.0);
    let max_h = (viewport.height() - 40.0).max(200.0);
    match axis {
        ResizeAxis::Corner => {
            *custom_w = Some((start_w + delta.x).clamp(300.0, max_w));
            *custom_h = Some((start_h + delta.y).clamp(160.0, max_h));
        }
        ResizeAxis::RightEdge => {
            *custom_w = Some((start_w + delta.x).clamp(300.0, max_w));
        }
        ResizeAxis::BottomEdge => {
            *custom_h = Some((start_h + delta.y).clamp(160.0, max_h));
        }
    }
}

/// Target default scroll-area height for a Citation HoverCard so multi-reference popups
/// immediately display at least 3 full citations (~132px each) without forcing a scroll,
/// while single-reference popups stay crisp and compact.
fn citation_default_list_height(entry_count: usize, viewport: Rect, text_scale: f32) -> f32 {
    let max_vp_h = (viewport.height() - 130.0).max(220.0);
    let scale = (1.0 + (text_scale - 1.0) * 0.35).clamp(0.85, 1.35);
    let base = match entry_count {
        0 | 1 => 155.0,
        2 => 280.0,
        _ => 3.0 * 132.0 + 18.0, // 414px fits >= 3 full citation cards comfortably
    };
    (base * scale).clamp(120.0, max_vp_h)
}

/// Target default scroll-area height for a Figure Panel excerpts HoverCard based on estimated
/// wrapped text height so even a single long excerpt or 3+ excerpts are readable without clipping.
fn panel_default_list_height(
    mentions: &[FigureMention],
    viewport: Rect,
    text_scale: f32,
) -> f32 {
    let max_vp_h = (viewport.height() - 140.0).max(220.0);
    if mentions.is_empty() {
        return 120.0_f32.min(max_vp_h);
    }
    let scale = (1.0 + (text_scale - 1.0) * 0.35).clamp(0.85, 1.35);
    let mut est_total = 0.0_f32;
    for m in mentions.iter().take(4) {
        let chars = m.excerpt.chars().count().max(40) as f32;
        let est_lines = (chars / 62.0).ceil().clamp(2.0, 12.0);
        let card_h = (est_lines * 18.0 + 30.0).clamp(110.0, 240.0);
        est_total += card_h;
    }
    let (min_floor, soft_cap) = match mentions.len() {
        1 => (170.0, 260.0),
        2 => (280.0, 360.0),
        _ => (400.0, (420.0 * text_scale.clamp(0.85, 1.5)).max(400.0)),
    };
    let lo = (min_floor * scale.min(1.0)).min(max_vp_h);
    let hi = (soft_cap * scale.max(1.0)).min(max_vp_h).max(lo);
    (est_total * scale).clamp(lo, hi)
}

/// Minimum outer width required for a Figure Mention HoverCard header so the title (e.g.
/// `Fig. 2 · K`) and right-aligned toolbar buttons (`Note | Full | Pin | Refine | p. 5`) never
/// clip or collide with each other.
fn mention_min_header_width(
    fig: &FigureData,
    has_real_panels: bool,
    view_full_figure: bool,
    show_close: bool,
    viewport: Rect,
) -> f32 {
    // Matches `compact_pill_btn` (pad_x = 5.5, icon = 11.5, gap = 3.5) with 3.5px item spacing.
    let mut btns_w = 50.0 + 42.0 + 3.5; // Note + Pin
    if has_real_panels {
        btns_w += if view_full_figure { 62.0 } else { 48.0 } + 3.5; // Panels / Full
    }
    if !fig.source_is_supplement {
        btns_w += 58.0 + 3.5 + 52.0 + 3.5; // Refine + p. N
    }
    if show_close {
        btns_w += 20.0 + 3.5; // Close X
    }
    // Outer frame margin (20) + grip (10) + gap (4) + comfortable title space (86) + spacer (6)
    let needed = CARD_FRAME_PAD_X + btns_w + 106.0;
    let max_vp_w = (viewport.width() - 24.0).max(240.0);
    needed.max(330.0).min(max_vp_w)
}

/// Shared layout sizing for Figure Mention hover cards (`Panels` and `Full` modes).
///
/// Sizes image width & height strictly proportionally to `image_scale` while preserving exact
/// `view.aspect`, hugging `disp_w + CARD_FRAME_PAD_X` (never narrower than the header minimum) so
/// there is zero wasted empty margin on the right.
fn mention_card_metrics(
    fig: &FigureData,
    real_panels: &[PanelData],
    view_full_figure: bool,
    show_close: bool,
    viewport: Rect,
    pdf_scale: f32,
    image_scale: f32,
) -> (FigureCropView, Vec2, f32, f32) {
    let view = compute_figure_view(fig, real_panels, view_full_figure);
    let aspect = view.aspect.max(0.1);
    let vp_max_card_w = (viewport.width() - 24.0).max(240.0);
    let vp_max_img_w = (vp_max_card_w - CARD_FRAME_PAD_X).max(160.0);
    let vp_max_img_h = (viewport.height() - 140.0).max(140.0);

    let min_card_w = mention_min_header_width(
        fig,
        !real_panels.is_empty(),
        view_full_figure,
        show_close,
        viewport,
    );
    let min_inner_w = (min_card_w - CARD_FRAME_PAD_X).max(160.0);

    let base_max_w = (viewport.width() * 0.52)
        .min(720.0)
        .clamp(180.0_f32.min(vp_max_img_w), vp_max_img_w);
    let base_max_h = (viewport.height() * 0.58)
        .min(540.0)
        .clamp(140.0, vp_max_img_h);

    // At default 1.0 scale, start from physical PDF size and gently fill `min_inner_w` (within
    // `base_max_h`) for smaller panels so the card never opens with an empty void on the right.
    let phys_1x = size_to_physical(&view, pdf_scale, 1.0, base_max_w, base_max_h);
    let base_w = phys_1x
        .x
        .max(min_inner_w.min(base_max_h * aspect))
        .clamp(120.0, vp_max_img_w);

    // Scale both width and height budgets proportionally with user resize factor `image_scale`.
    let scaled_w_budget = (base_w * image_scale).clamp(120.0, vp_max_img_w);
    let max_img_h = (base_max_h * image_scale).clamp(110.0, vp_max_img_h);

    let disp_w = (max_img_h * aspect).min(scaled_w_budget).round().max(80.0);
    let disp_h = (disp_w / aspect).round().max(60.0);
    let img_size = Vec2::new(disp_w, disp_h);

    let card_w = (disp_w + CARD_FRAME_PAD_X).clamp(min_card_w, vp_max_card_w);
    let card_h = (disp_h + 76.0).min((viewport.height() - 40.0).max(150.0));
    (view, img_size, card_w, card_h)
}

/// Interactive state for the currently displayed floating HoverCard.
#[derive(Debug, Clone)]
pub struct HoverCardState {
    pub active_target_key: String,
    pub view_full_figure: bool,
    pub show_caption: bool,
    pub show_my_comments: bool,
    pub composing_comment: bool,
    pub comment_draft: String,
    pub comment_target_panel_norm: String,
    pub editing_note_id: Option<String>,
    pub editing_note_draft: String,
    pub zoom_state: ZoomableFigureState,
    pub last_card_size: Option<(String, Vec2)>,
    pub last_card_rect: Option<(String, Rect)>,
    #[cfg(test)]
    pub last_open_paper_btn_rect: Option<Rect>,
    pub adding_citation_ids: HashSet<String>,
    pub was_pointer_inside: bool,
    pub pinned_pos: Option<Pos2>,
    pub user_moved: bool,
    pub dragging_header: bool,
    pub resizing: bool,
    pub resize_start_ptr: Option<Pos2>,
    pub resize_start_scale: f32,
    pub resize_start_w: f32,
    pub resize_start_h: f32,
    pub resize_horizontal_only: bool,
    pub resize_axis: ResizeAxis,
    pub custom_text_w: Option<f32>,
    pub custom_text_h: Option<f32>,
}

impl Default for HoverCardState {
    fn default() -> Self {
        Self {
            active_target_key: String::new(),
            view_full_figure: false,
            show_caption: false,
            show_my_comments: true,
            composing_comment: false,
            comment_draft: String::new(),
            comment_target_panel_norm: String::new(),
            editing_note_id: None,
            editing_note_draft: String::new(),
            zoom_state: ZoomableFigureState::default(),
            last_card_size: None,
            last_card_rect: None,
            #[cfg(test)]
            last_open_paper_btn_rect: None,
            adding_citation_ids: HashSet::new(),
            was_pointer_inside: false,
            pinned_pos: None,
            user_moved: false,
            dragging_header: false,
            resizing: false,
            resize_start_ptr: None,
            resize_start_scale: 1.0,
            resize_start_w: 0.0,
            resize_start_h: 0.0,
            resize_horizontal_only: false,
            resize_axis: ResizeAxis::Corner,
            custom_text_w: None,
            custom_text_h: None,
        }
    }
}

impl HoverCardState {
    pub fn clear_active(&mut self) {
        if self.active_target_key.is_empty()
            && self.pinned_pos.is_none()
            && !self.user_moved
            && !self.dragging_header
            && !self.resizing
            && self.custom_text_w.is_none()
            && self.custom_text_h.is_none()
            && self.last_card_rect.is_none()
        {
            return;
        }
        self.active_target_key.clear();
        self.was_pointer_inside = false;
        self.pinned_pos = None;
        self.user_moved = false;
        self.dragging_header = false;
        self.resizing = false;
        self.resize_start_ptr = None;
        self.resize_horizontal_only = false;
        self.resize_axis = ResizeAxis::Corner;
        self.custom_text_w = None;
        self.custom_text_h = None;
        self.last_card_rect = None;
        #[cfg(test)]
        {
            self.last_open_paper_btn_rect = None;
        }
    }

    pub fn active_card_rect(&self, target_key: &str) -> Option<Rect> {
        self.last_card_rect
            .as_ref()
            .filter(|(k, _)| k == target_key)
            .map(|(_, r)| *r)
    }

    fn sync_target(&mut self, target: &HoverTarget) {
        let key = target.key();
        if self.active_target_key == key {
            return;
        }
        self.active_target_key = key;
        self.view_full_figure = false;
        self.show_caption = false;
        self.show_my_comments = true;
        self.composing_comment = false;
        self.comment_draft.clear();
        self.editing_note_id = None;
        self.editing_note_draft.clear();
        self.zoom_state.reset();
        self.was_pointer_inside = false;
        self.pinned_pos = None;
        self.user_moved = false;
        self.dragging_header = false;
        self.resizing = false;
        self.resize_start_ptr = None;
        self.resize_start_scale = 1.0;
        self.resize_start_w = 0.0;
        self.resize_start_h = 0.0;
        self.resize_horizontal_only = false;
        self.resize_axis = ResizeAxis::Corner;
        self.custom_text_w = None;
        self.custom_text_h = None;
        self.last_card_rect = None;
        #[cfg(test)]
        {
            self.last_open_paper_btn_rect = None;
        }

        match target {
            HoverTarget::Mention { panels, .. } => {
                let real: Vec<&PanelData> =
                    panels.iter().filter(|p| p.norm_label != "full").collect();
                self.view_full_figure = real.is_empty();
                self.comment_target_panel_norm = real
                    .first()
                    .map(|p| p.norm_label.clone())
                    .unwrap_or_else(|| "full".to_string());
            }
            HoverTarget::Panel { panel, .. } => {
                self.comment_target_panel_norm = panel.norm_label.clone();
            }
            _ => {
                self.comment_target_panel_norm.clear();
            }
        }
    }

    pub fn is_locked(&self) -> bool {
        self.composing_comment
            || self.editing_note_id.is_some()
            || !self.adding_citation_ids.is_empty()
            || self.dragging_header
            || self.resizing
    }
}

/// Local UI events emitted from the HoverCard to the owning reader view.
#[derive(Debug, Clone)]
pub enum HoverCardEvent {
    PointerInside(bool),
    SetLocked(bool),
    SetImageScale(f32),
    SetTextScale(f32),
    Close,
    PinFigure {
        figure: FigureData,
        selected_panel: Option<String>,
    },
    PinPanelExcerpts {
        figure: FigureData,
        panel: PanelData,
        mentions: Vec<FigureMention>,
    },
    JumpToPage {
        page: usize,
        label: String,
        highlight_mention_id: Option<String>,
    },
    EditFigurePanels(FigureData),
}

/// Paint a crisp 2×3 6-dot drag-grip icon centered inside `rect`.
fn paint_drag_grip_dots(painter: &egui::Painter, rect: Rect, color: Color32) {
    let cx = rect.center().x;
    let cy = rect.center().y;
    let dx = 1.8;
    let dy = 3.6;
    let r = 1.1;
    for &ox in &[-dx, dx] {
        for &oy in &[-dy, 0.0, dy] {
            painter.circle_filled(pos2(cx + ox, cy + oy), r, color);
        }
    }
}

/// Render a HoverCard top banner with a far-left 6-dot drag grip, title/left badges,
/// right-aligned action buttons, and a smooth drag handle over the grip + title + spacer
/// without blocking any header buttons.
#[allow(clippy::too_many_arguments)]
fn draggable_card_header(
    ui: &mut Ui,
    pal: &LitPalette,
    state: &mut HoverCardState,
    pos: Pos2,
    viewport: Rect,
    applied_drag_this_frame: bool,
    interacting_inside: &mut bool,
    add_left: impl FnOnce(&mut Ui),
    add_right_buttons: impl FnOnce(&mut Ui, &mut f32),
) {
    let row_w = ui.available_width().max(120.0);
    let mut grip_rect = Rect::NOTHING;
    let mut buttons_min_x = f32::INFINITY;
    let row_resp = ui.allocate_ui_with_layout(
        vec2(row_w, 24.0),
        Layout::right_to_left(Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing.x = 3.5;
            add_right_buttons(ui, &mut buttons_min_x);
            let left_w = ui.available_width().max(24.0);
            ui.allocate_ui_with_layout(
                vec2(left_w, 24.0),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.set_clip_rect(ui.max_rect().intersect(ui.clip_rect()));
                    ui.spacing_mut().item_spacing.x = 4.0;
                    let (gr, _) = ui.allocate_exact_size(vec2(10.0, 22.0), Sense::hover());
                    grip_rect = gr;
                    add_left(ui);
                },
            );
        },
    );

    let row_rect = row_resp.response.rect;
    let drag_right = if buttons_min_x.is_finite() {
        (buttons_min_x - 3.0).max(grip_rect.right())
    } else {
        row_rect.right()
    };
    let drag_rect = Rect::from_min_max(
        pos2(grip_rect.left(), row_rect.top()),
        pos2(drag_right.min(row_rect.right()), row_rect.bottom()),
    );

    let drag_resp = if drag_rect.width() >= 6.0 {
        Some(ui.interact(
            drag_rect,
            ui.id().with("hover_card_header_drag"),
            Sense::drag(),
        ))
    } else {
        None
    };

    let grip_col = if state.dragging_header {
        pal.accent
    } else if drag_resp.as_ref().is_some_and(|r| r.hovered()) {
        pal.text_primary
    } else {
        pal.text_muted.gamma_multiply(0.75)
    };
    paint_drag_grip_dots(ui.painter(), grip_rect, grip_col);

    if let Some(ref resp) = drag_resp {
        if resp.hovered() && !state.dragging_header && !state.resizing {
            ui.ctx().set_cursor_icon(CursorIcon::Grab);
        }
        if resp.drag_started_by(egui::PointerButton::Primary) {
            state.dragging_header = true;
            state.user_moved = true;
            if state.pinned_pos.is_none() {
                state.pinned_pos = Some(pos);
            }
            if !applied_drag_this_frame {
                let delta = ui.ctx().input(|i| i.pointer.delta());
                if let Some(p) = state.pinned_pos.as_mut() {
                    *p = clamp_pinned_pos(*p + delta, viewport);
                }
            }
            ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
            *interacting_inside = true;
            ui.ctx().request_repaint();
        }
    }
}

/// Compact `22px`-tall button with crisp leading vector icon for HoverCard toolbars & pills.
fn compact_pill_btn(
    ui: &mut Ui,
    icon: Icon,
    label: &str,
    fill: Color32,
    fg: Color32,
    stroke: Stroke,
    radius: u8,
) -> egui::Response {
    let icon_sz = 11.5;
    let pad_x = 5.5;
    let gap = if label.is_empty() { 0.0 } else { 3.5 };
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), FontId::proportional(11.2), fg);
    let w = (pad_x * 2.0 + icon_sz + gap + galley.size().x).ceil();
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 22.0), Sense::click());
    if ui.is_rect_visible(rect) {
        let enabled = ui.is_enabled();
        let hovered = resp.hovered() && enabled;
        let draw_fill = if !enabled {
            fill.gamma_multiply(0.55)
        } else if hovered {
            if fill == Color32::TRANSPARENT || fill == ui.visuals().widgets.noninteractive.bg_fill {
                ui.visuals().widgets.hovered.bg_fill
            } else {
                fill.gamma_multiply(0.92)
            }
        } else {
            fill
        };
        let draw_fg = if !enabled {
            fg.gamma_multiply(0.55)
        } else {
            fg
        };
        ui.painter().rect(
            rect,
            CornerRadius::same(radius),
            draw_fill,
            stroke,
            StrokeKind::Inside,
        );
        let icon_rect = Rect::from_center_size(
            pos2(rect.left() + pad_x + icon_sz * 0.5, rect.center().y),
            vec2(icon_sz, icon_sz),
        );
        icons::paint_icon(ui.painter(), icon_rect, icon, draw_fg);
        if !label.is_empty() {
            let g = if draw_fg == fg {
                galley
            } else {
                ui.painter()
                    .layout_no_wrap(label.to_string(), FontId::proportional(11.2), draw_fg)
            };
            ui.painter().galley(
                pos2(icon_rect.right() + gap, rect.center().y - g.size().y * 0.5),
                g,
                draw_fg,
            );
        }
    }
    resp
}

/// Flat chevron disclosure toggle for HoverCard captions & comments (zero tofu glyphs).
fn hover_disclosure_btn(
    ui: &mut Ui,
    expanded: bool,
    label: &str,
    color: Color32,
) -> egui::Response {
    let icon_sz = 11.5;
    let gap = 3.5;
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), FontId::proportional(11.5), color);
    let (rect, resp) = ui.allocate_exact_size(
        vec2((icon_sz + gap + galley.size().x + 4.0).ceil(), 19.0),
        Sense::click(),
    );
    if ui.is_rect_visible(rect) {
        let fg = if resp.hovered() {
            ui.visuals().widgets.hovered.fg_stroke.color
        } else {
            color
        };
        let icon = if expanded {
            Icon::ChevronDown
        } else {
            Icon::ChevronRight
        };
        let icon_rect = Rect::from_center_size(
            pos2(rect.left() + icon_sz * 0.5, rect.center().y),
            vec2(icon_sz, icon_sz),
        );
        icons::paint_icon(ui.painter(), icon_rect, icon, fg);
        let g = if fg == color {
            galley
        } else {
            ui.painter()
                .layout_no_wrap(label.to_string(), FontId::proportional(11.5), fg)
        };
        ui.painter().galley(
            pos2(icon_rect.right() + gap, rect.center().y - g.size().y * 0.5),
            g,
            fg,
        );
    }
    resp
}

fn make_full_pseudo_panel(fig: &FigureData) -> PanelData {
    PanelData {
        id: format!("{}_full", fig.id),
        label: "Full".to_string(),
        norm_label: "full".to_string(),
        bbox: fig.bbox,
        label_bbox: None,
        subcaption: fig.caption.clone(),
        detection_method: "full".to_string(),
        confidence: 1.0,
        mention_ids: fig.mention_ids.clone(),
    }
}

fn render_panel_comments_section(
    ui: &mut Ui,
    active_paper_id: &str,
    fig: &FigureData,
    available_panels: &[PanelData],
    matching_notes: &[&AnnotationItem],
    show_panel_tag: bool,
    state: &mut HoverCardState,
    actions: &mut Vec<ReaderAction>,
) {
    let dark = ui.visuals().dark_mode;
    let pal = palette(dark);

    let chosen_panel = available_panels
        .iter()
        .find(|p| p.norm_label == state.comment_target_panel_norm)
        .or_else(|| available_panels.first())
        .cloned()
        .unwrap_or_else(|| make_full_pseudo_panel(fig));

    if state.composing_comment {
        Frame::new()
            .fill(pal.bg_subtle)
            .stroke(Stroke::new(1.0, pal.accent))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(Margin::same(8))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    let hdr = if chosen_panel.norm_label != "full" {
                        format!("Comment on {} · Panel {}", fig.label, chosen_panel.label)
                    } else {
                        format!("Comment on {}", fig.label)
                    };
                    ui.label(RichText::new(hdr).strong().size(11.5).color(pal.text_primary));
                    if available_panels.len() > 1 {
                        for p in available_panels {
                            let sel = chosen_panel.norm_label == p.norm_label;
                            if ui.selectable_label(sel, &p.label).clicked() {
                                state.comment_target_panel_norm = p.norm_label.clone();
                            }
                        }
                    }
                });
                ui.add_space(4.0);
                let te = ui.add(
                    TextEdit::multiline(&mut state.comment_draft)
                        .desired_rows(2)
                        .desired_width(f32::INFINITY)
                        .hint_text("Add your comment on this panel... (Ctrl+Enter to save)"),
                );
                let submit_key = te.has_focus()
                    && ui.input(|i| i.modifiers.command && i.key_pressed(Key::Enter));
                if te.has_focus() && ui.input(|i| i.key_pressed(Key::Escape)) {
                    state.composing_comment = false;
                    state.comment_draft.clear();
                }
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Ctrl+Enter to submit").size(10.5).color(pal.text_muted));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let can_save = !state.comment_draft.trim().is_empty();
                        let save_click = ui
                            .add_enabled(
                                can_save,
                                egui::Button::new(RichText::new("Save").color(Color32::WHITE).size(11.5))
                                    .fill(pal.accent),
                            )
                            .clicked();
                        if (save_click || submit_key) && can_save {
                            actions.push(ReaderAction::CreateAnnotation {
                                paper_id: active_paper_id.to_string(),
                                req: AnnotationCreate {
                                    ann_type: "panel_note".to_string(),
                                    page: fig.page,
                                    color: "purple".to_string(),
                                    rects: vec![chosen_panel.bbox],
                                    selected_text: String::new(),
                                    comment: state.comment_draft.trim().to_string(),
                                    figure_id: Some(fig.id.clone()),
                                    panel_label: Some(chosen_panel.norm_label.clone()),
                                },
                            });
                            state.comment_draft.clear();
                            state.composing_comment = false;
                            state.show_my_comments = true;
                        }
                        if ui.small_button("Cancel").clicked() {
                            state.composing_comment = false;
                            state.comment_draft.clear();
                        }
                    });
                });
            });
        ui.add_space(5.0);
    }

    if state.show_my_comments && !matching_notes.is_empty() {
        Frame::new()
            .fill(Color32::from_rgba_unmultiplied(196, 181, 253, if dark { 24 } else { 38 }))
            .stroke(Stroke::new(1.0, Color32::from_rgba_unmultiplied(139, 92, 246, 84)))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(Margin::same(7))
            .show(ui, |ui| {
                ui.label(
                    RichText::new(format!("My Comments ({})", matching_notes.len()))
                        .size(11.0)
                        .strong()
                        .color(pal.accent),
                );
                ui.add_space(3.0);
                for note in matching_notes {
                    let is_editing = state.editing_note_id.as_deref() == Some(note.id.as_str());
                    if is_editing {
                        let te = ui.add(
                            TextEdit::multiline(&mut state.editing_note_draft)
                                .desired_rows(2)
                                .desired_width(f32::INFINITY),
                        );
                        let submit_key = te.has_focus()
                            && ui.input(|i| i.modifiers.command && i.key_pressed(Key::Enter));
                        ui.horizontal(|ui| {
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui.small_button("Save").clicked() || submit_key {
                                    actions.push(ReaderAction::UpdateAnnotation {
                                        paper_id: active_paper_id.to_string(),
                                        id: note.id.clone(),
                                        req: AnnotationUpdate {
                                            color: None,
                                            comment: Some(state.editing_note_draft.trim().to_string()),
                                            rects: None,
                                        },
                                    });
                                    state.editing_note_id = None;
                                }
                                if ui.small_button("Cancel").clicked() {
                                    state.editing_note_id = None;
                                }
                            });
                        });
                    } else {
                        let rem_w = (ui.available_width() - 26.0).max(80.0);
                        ui.horizontal_top(|ui| {
                            ui.allocate_ui_with_layout(
                                vec2(rem_w, 0.0),
                                Layout::top_down(Align::Min),
                                |ui| {
                                    ui.horizontal_wrapped(|ui| {
                                        if show_panel_tag {
                                            if let Some(pl) = note.panel_label.as_deref() {
                                                if pl != "full" && !pl.is_empty() {
                                                    pill_badge(
                                                        ui,
                                                        &pl.to_uppercase(),
                                                        pal.accent,
                                                        pal.accent_soft(dark),
                                                    );
                                                }
                                            }
                                        }
                                        let lbl = ui
                                            .add(
                                                egui::Label::new(
                                                    RichText::new(&note.comment)
                                                        .size(12.0)
                                                        .color(pal.text_primary),
                                                )
                                                .sense(Sense::click()),
                                            )
                                            .on_hover_text("Click to edit comment");
                                        if lbl.clicked() {
                                            state.editing_note_id = Some(note.id.clone());
                                            state.editing_note_draft = note.comment.clone();
                                        }
                                    });
                                },
                            );
                            ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                                if icons::icon_only_colored(
                                    ui,
                                    Icon::Trash,
                                    vec2(20.0, 20.0),
                                    pal.text_secondary,
                                    Color32::TRANSPARENT,
                                    Stroke::NONE,
                                    "Delete comment",
                                )
                                .clicked()
                                {
                                    actions.push(ReaderAction::DeleteAnnotation {
                                        paper_id: active_paper_id.to_string(),
                                        id: note.id.clone(),
                                    });
                                }
                            });
                        });
                    }
                }
            });
        ui.add_space(5.0);
    }
}

/// Render the floating smart non-overlapping HoverCard in `Order::Foreground`.
#[allow(clippy::too_many_arguments)]
pub fn show_hover_card(
    ctx: &egui::Context,
    active_paper_id: &str,
    target: &HoverTarget,
    inspector_right_offset: f32,
    pdf_scale: f32,
    image_scale: f32,
    text_scale: f32,
    dark_pdf: bool,
    annotations: &[AnnotationItem],
    library_papers: &[PaperSummary],
    state: &mut HoverCardState,
    crop_fetcher: CropFetcher<'_>,
    actions: &mut Vec<ReaderAction>,
) -> Vec<HoverCardEvent> {
    state.sync_target(target);
    let mut events = Vec::new();
    let dark = ctx.global_style().visuals.dark_mode;
    let pal = palette(dark);
    let viewport = ctx.content_rect();

    // Reconcile active header-drag and corner/edge-resize gestures BEFORE layout so movement and
    // scaling respond on the exact same frame with zero lag and never trigger hover-leave close.
    let primary_down = ctx.input(|i| i.pointer.primary_down());
    if !primary_down {
        state.dragging_header = false;
        state.resizing = false;
        state.resize_start_ptr = None;
        state.resize_horizontal_only = false;
        state.resize_axis = ResizeAxis::Corner;
    }

    let mut interacting_inside = false;
    let mut applied_drag_this_frame = false;

    if state.dragging_header && primary_down {
        let delta = ctx.input(|i| i.pointer.delta());
        if let Some(p) = state.pinned_pos.as_mut() {
            *p = clamp_pinned_pos(*p + delta, viewport);
        }
        ctx.set_cursor_icon(CursorIcon::Grabbing);
        interacting_inside = true;
        applied_drag_this_frame = true;
        ctx.request_repaint();
    }

    let is_figure_mention = matches!(target, HoverTarget::Mention { .. });
    let mut eff_image_scale = image_scale;
    let mut eff_text_scale = text_scale;

    if state.resizing && primary_down {
        ctx.set_cursor_icon(resize_cursor_icon(state.resize_axis));
        if let (Some(start_ptr), Some(cur_ptr)) = (
            state.resize_start_ptr,
            ctx.input(|i| i.pointer.latest_pos()),
        ) {
            let delta = cur_ptr - start_ptr;
            if is_figure_mention {
                let factor = compute_resize_factor_for_axis(
                    delta,
                    state.resize_start_w,
                    state.resize_start_h,
                    state.resize_axis,
                );
                let next = (state.resize_start_scale * factor).clamp(0.45, 2.4);
                eff_image_scale = next;
                events.push(HoverCardEvent::SetImageScale(next));
            } else {
                apply_text_card_resize(
                    state.resize_axis,
                    delta,
                    state.resize_start_w,
                    state.resize_start_h,
                    viewport,
                    &mut state.custom_text_w,
                    &mut state.custom_text_h,
                );
                if matches!(state.resize_axis, ResizeAxis::Corner | ResizeAxis::RightEdge) {
                    if let Some(cw) = state.custom_text_w {
                        let base_w = if matches!(target, HoverTarget::Panel { .. }) {
                            520.0
                        } else {
                            460.0
                        };
                        let next = (cw / base_w).clamp(0.65, 1.8);
                        eff_text_scale = next;
                        events.push(HoverCardEvent::SetTextScale(next));
                    }
                }
            }
        }
        interacting_inside = true;
        ctx.request_repaint();
    }

    // Estimate desired card width & fallback height before measuring actual rendered Area rect
    let (desired_w, est_h) = match target {
        HoverTarget::Acronym { acronym, .. } => {
            let chars = (acronym.short.len() + acronym.long.len() + 14) as f32;
            ((chars * 7.2).clamp(180.0, 420.0), 42.0)
        }
        HoverTarget::Citation { entries, .. } => {
            let max_w = (viewport.width() - 40.0).max(320.0);
            let max_h = (viewport.height() - 40.0).max(200.0);
            let default_w = (460.0 * eff_text_scale).clamp(300.0, max_w);
            let w = state
                .custom_text_w
                .map(|cw| cw.clamp(300.0, max_w))
                .unwrap_or(default_w);
            let default_h = (68.0
                + citation_default_list_height(entries.len(), viewport, eff_text_scale))
            .min(max_h);
            let h = state
                .custom_text_h
                .map(|ch| ch.clamp(160.0, max_h))
                .unwrap_or(default_h);
            (w, h)
        }
        HoverTarget::Mention {
            figure, panels, ..
        } => {
            if let Some(fig) = figure {
                let real: Vec<PanelData> = panels
                    .iter()
                    .filter(|p| p.norm_label != "full")
                    .cloned()
                    .collect();
                let show_close = state.user_moved || state.view_full_figure;
                let (_, _, card_w, card_h) = mention_card_metrics(
                    fig,
                    &real,
                    state.view_full_figure,
                    show_close,
                    viewport,
                    pdf_scale,
                    eff_image_scale,
                );
                (card_w, card_h)
            } else {
                let w = (380.0 * eff_image_scale).clamp(260.0, (viewport.width() - 40.0).max(260.0));
                (w, 136.0)
            }
        }
        HoverTarget::Panel { mentions, .. } => {
            let max_w = (viewport.width() - 40.0).max(320.0);
            let max_h = (viewport.height() - 40.0).max(200.0);
            let default_w = (520.0 * eff_text_scale).clamp(320.0, max_w);
            let w = state
                .custom_text_w
                .map(|cw| cw.clamp(320.0, max_w))
                .unwrap_or(default_w);
            let default_h =
                (82.0 + panel_default_list_height(mentions, viewport, eff_text_scale)).min(max_h);
            let h = state
                .custom_text_h
                .map(|ch| ch.clamp(160.0, max_h))
                .unwrap_or(default_h);
            (w, h)
        }
    };

    let target_key = target.key();
    let card_size = if state.custom_text_w.is_some() || state.custom_text_h.is_some() {
        Vec2::new(desired_w, est_h)
    } else {
        state
            .last_card_size
            .as_ref()
            .filter(|(k, _)| k == &target_key)
            .map(|(_, sz)| *sz)
            .unwrap_or(Vec2::new(desired_w, est_h))
    };

    let pos = if let Some(pinned) = state.pinned_pos {
        let mut clamped = clamp_pinned_pos(pinned, viewport);
        if state.resizing {
            let min_x = viewport.left() + EDGE_PAD;
            let max_x = (viewport.right() - EDGE_PAD - desired_w).max(min_x);
            let min_y = viewport.top() + EDGE_PAD;
            let max_y = (viewport.bottom() - EDGE_PAD - est_h).max(min_y);
            clamped.x = clamped.x.clamp(min_x, max_x);
            clamped.y = clamped.y.clamp(min_y, max_y);
        }
        state.pinned_pos = Some(clamped);
        clamped
    } else {
        compute_hover_card_pos(target, card_size, viewport, inspector_right_offset)
    };

    let card_frame = Frame::new()
        .fill(pal.bg_surface)
        .stroke(Stroke::new(1.0, pal.border_strong))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(if target.is_acronym() {
            Margin::symmetric(10, 6)
        } else {
            Margin::same(10)
        })
        .shadow(Shadow {
            offset: [0, 6],
            blur: 18,
            spread: 0,
            color: Color32::from_black_alpha(if dark { 110 } else { 36 }),
        });

    let mut toggle_full_clicked = false;
    let mut close_clicked = false;
    #[cfg(test)]
    {
        state.last_open_paper_btn_rect = None;
    }

    let area_resp = Area::new(Id::new("litreader_hover_card"))
        .order(Order::Foreground)
        .fixed_pos(pos)
        .default_size(Vec2::new(desired_w, est_h))
        .movable(false)
        .constrain(state.pinned_pos.is_none())
        .show(ctx, |ui| {
            let frame_resp = card_frame.show(ui, |ui| {
                let content_top_y = ui.cursor().top();
                let inner_card_w = if target.is_acronym() {
                    desired_w
                } else {
                    (desired_w - CARD_FRAME_PAD_X).max(160.0)
                };
                ui.set_max_width(inner_card_w);

                match target {
                    // ==================== 1. ACRONYM ====================
                    HoverTarget::Acronym { acronym, .. } => {
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            pill_badge(
                                ui,
                                &acronym.short,
                                pal.acronym,
                                Color32::from_rgba_unmultiplied(
                                    pal.acronym.r(),
                                    pal.acronym.g(),
                                    pal.acronym.b(),
                                    if dark { 42 } else { 28 },
                                ),
                            );
                            ui.label(
                                RichText::new("—")
                                    .size(12.0)
                                    .color(pal.text_muted),
                            );
                            ui.label(
                                RichText::new(&acronym.long)
                                    .size(12.5)
                                    .strong()
                                    .color(pal.text_primary),
                            );
                            if acronym.definition_page > 0 {
                                if compact_pill_btn(
                                    ui,
                                    Icon::ArrowUpRight,
                                    &format!("p. {}", acronym.definition_page),
                                    pal.bg_subtle,
                                    pal.text_secondary,
                                    Stroke::new(1.0, pal.border),
                                    6,
                                )
                                .on_hover_text(format!(
                                    "Jump to definition of {} on page {}",
                                    acronym.short, acronym.definition_page
                                ))
                                .clicked()
                                {
                                    events.push(HoverCardEvent::JumpToPage {
                                        page: acronym.definition_page,
                                        label: acronym.short.clone(),
                                        highlight_mention_id: None,
                                    });
                                }
                            }
                        });
                    }

                    // ==================== 2. CITATION ====================
                    HoverTarget::Citation {
                        citation_mention,
                        entries,
                        ..
                    } => {
                        ui.set_width(inner_card_w.clamp(280.0, (viewport.width() - 60.0).max(280.0)));
                        let show_close = state.user_moved || state.view_full_figure;
                        draggable_card_header(
                            ui,
                            &pal,
                            state,
                            pos,
                            viewport,
                            applied_drag_this_frame,
                            &mut interacting_inside,
                            |ui| {
                                let hdr_txt = format!("Reference {}", citation_mention.raw_text);
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&hdr_txt)
                                            .strong()
                                            .size(13.0)
                                            .color(pal.citation),
                                    )
                                    .truncate(),
                                )
                                .on_hover_text(&hdr_txt);
                            },
                            |ui, buttons_min_x| {
                                if show_close {
                                    let r = icons::close_x_button(ui, 20.0, "Close popup");
                                    *buttons_min_x = buttons_min_x.min(r.rect.left());
                                    if r.clicked() {
                                        close_clicked = true;
                                        events.push(HoverCardEvent::Close);
                                    }
                                }
                                if let Some(first) = entries.first() {
                                    if first.page > 0 {
                                        let r = compact_pill_btn(
                                            ui,
                                            Icon::ArrowUpRight,
                                            &format!("Refs p. {}", first.page),
                                            pal.bg_subtle,
                                            pal.text_secondary,
                                            Stroke::new(1.0, pal.border),
                                            6,
                                        );
                                        *buttons_min_x = buttons_min_x.min(r.rect.left());
                                        if r.clicked() {
                                            events.push(HoverCardEvent::JumpToPage {
                                                page: first.page,
                                                label: format!("Ref {}", citation_mention.raw_text),
                                                highlight_mention_id: None,
                                            });
                                        }
                                    }
                                }
                            },
                        );
                        ui.separator();

                        let chrome_above_scroll = (ui.cursor().top() - content_top_y).max(0.0);
                        let list_target_h = if let Some(ch) = state.custom_text_h {
                            (ch - chrome_above_scroll - CARD_FRAME_PAD_Y)
                                .clamp(110.0, (viewport.height() - 100.0).max(160.0))
                        } else {
                            citation_default_list_height(entries.len(), viewport, eff_text_scale)
                        };
                        ScrollArea::vertical()
                            .id_salt(("hover_cite_scroll", &citation_mention.id))
                            .min_scrolled_height(list_target_h)
                            .max_height(list_target_h)
                            .auto_shrink([false, state.custom_text_h.is_none()])
                            .show(ui, |ui| {
                                for entry in entries {
                                    let matched = find_library_match_for_citation(entry, library_papers);
                                    let accent_bar = match matched {
                                        Some(p) if p.has_pdf => pal.panel,
                                        Some(_) => Color32::from_rgb(0x02, 0x84, 0xc7),
                                        None => pal.citation,
                                    };

                                    let entry_resp = Frame::new()
                                        .fill(pal.bg_subtle)
                                        .stroke(Stroke::new(1.0, pal.border))
                                        .corner_radius(CornerRadius::same(6))
                                        .inner_margin(Margin {
                                            left: 11,
                                            right: 8,
                                            top: 7,
                                            bottom: 7,
                                        })
                                        .show(ui, |ui| {
                                            ui.set_width(ui.available_width());
                                            // Rich bibliography text with bold/prominent paper title
                                            let mut job = LayoutJob::default();
                                            let body_font = FontId::new(11.8, FontFamily::Proportional);
                                            let base_fmt = TextFormat {
                                                font_id: body_font.clone(),
                                                color: pal.text_secondary,
                                                ..Default::default()
                                            };
                                            if let Some(parts) = split_citation_title(
                                                &entry.raw_text,
                                                matched.map(|p| p.title.as_str()),
                                            ) {
                                                if !parts.before.is_empty() {
                                                    job.append(&parts.before, 0.0, base_fmt.clone());
                                                }
                                                job.append(
                                                    &parts.title,
                                                    0.0,
                                                    TextFormat {
                                                        font_id: FontId::new(
                                                            12.6,
                                                            FontFamily::Proportional,
                                                        ),
                                                        color: pal.text_primary,
                                                        underline: Stroke::NONE,
                                                        ..Default::default()
                                                    },
                                                );
                                                if !parts.after.is_empty() {
                                                    job.append(&parts.after, 0.0, base_fmt);
                                                }
                                            } else {
                                                job.append(&entry.raw_text, 0.0, base_fmt);
                                            }
                                            ui.label(job);

                                            ui.add_space(5.0);
                                            ui.horizontal_wrapped(|ui| {
                                                ui.spacing_mut().item_spacing.x = 6.0;
                                                if let Some(mp) = matched {
                                                    let pill_txt = if mp.has_pdf {
                                                        "In Library · Open in Reader"
                                                    } else {
                                                        "In Library · View"
                                                    };
                                                    if compact_pill_btn(
                                                        ui,
                                                        Icon::BookOpen,
                                                        pill_txt,
                                                        accent_bar,
                                                        Color32::WHITE,
                                                        Stroke::NONE,
                                                        10,
                                                    )
                                                    .clicked()
                                                    {
                                                        actions.push(ReaderAction::OpenPaper(
                                                            mp.paper_id.clone(),
                                                        ));
                                                    }
                                                } else {
                                                    let adding =
                                                        state.adding_citation_ids.contains(&entry.id);
                                                    let clicked = ui
                                                        .add_enabled_ui(!adding, |ui| {
                                                            compact_pill_btn(
                                                                ui,
                                                                if adding {
                                                                    Icon::Loader
                                                                } else {
                                                                    Icon::Plus
                                                                },
                                                                if adding {
                                                                    "Adding..."
                                                                } else {
                                                                    "Add to Library"
                                                                },
                                                                pal.accent_soft(dark),
                                                                pal.accent,
                                                                Stroke::new(
                                                                    1.0,
                                                                    pal.accent.gamma_multiply(0.45),
                                                                ),
                                                                10,
                                                            )
                                                            .clicked()
                                                        })
                                                        .inner;
                                                    if clicked {
                                                        state
                                                            .adding_citation_ids
                                                            .insert(entry.id.clone());
                                                        actions.push(
                                                            ReaderAction::AddCitationToLibrary {
                                                                source_paper_id: active_paper_id
                                                                    .to_string(),
                                                                entry: entry.clone(),
                                                            },
                                                        );
                                                    }
                                                }

                                                let online_url =
                                                    citation_direct_online_url(entry, matched);
                                                if compact_pill_btn(
                                                    ui,
                                                    Icon::ExternalLink,
                                                    "Open Online",
                                                    pal.bg_surface,
                                                    pal.text_secondary,
                                                    Stroke::new(1.0, pal.border),
                                                    6,
                                                )
                                                .on_hover_text(&online_url)
                                                .clicked()
                                                {
                                                    actions.push(ReaderAction::OpenUrl(online_url));
                                                }
                                            });
                                        })
                                        .response;

                                    // Left color bar matching Library Match status
                                    let bar_rect = Rect::from_min_max(
                                        entry_resp.rect.min,
                                        Pos2::new(entry_resp.rect.left() + 3.5, entry_resp.rect.bottom()),
                                    );
                                    ui.painter().rect_filled(
                                        bar_rect,
                                        CornerRadius {
                                            nw: 6,
                                            sw: 6,
                                            ne: 0,
                                            se: 0,
                                        },
                                        accent_bar,
                                    );
                                    ui.add_space(6.0);
                                }
                            });
                    }

                    // ==================== 3. FIGURE MENTION ====================
                    HoverTarget::Mention {
                        mention,
                        figure,
                        panels,
                        ..
                    } => {
                        let Some(fig) = figure else {
                            let prefix = match mention.figure_kind.as_str() {
                                "supplementary" => "Supplementary Fig.",
                                "extended" => "Extended Data Fig.",
                                _ => "Fig.",
                            };
                            let clean_num = if mention.figure_kind == "supplementary" {
                                mention.figure_number.trim_start_matches(['S', 's'])
                            } else {
                                mention.figure_number.as_str()
                            };
                            let show_close = state.user_moved;
                            ui.set_width(inner_card_w.clamp(240.0, (viewport.width() - 60.0).max(240.0)));
                            draggable_card_header(
                                ui,
                                &pal,
                                state,
                                pos,
                                viewport,
                                applied_drag_this_frame,
                                &mut interacting_inside,
                                |ui| {
                                    let hdr_txt = format!("{prefix} {clean_num}");
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(&hdr_txt)
                                                .strong()
                                                .size(13.0)
                                                .color(pal.supp),
                                        )
                                        .truncate(),
                                    )
                                    .on_hover_text(&hdr_txt);
                                    if mention.figure_kind == "supplementary"
                                        && ui.available_width() >= 76.0
                                    {
                                        pill_badge(
                                            ui,
                                            "Supplement",
                                            pal.supp,
                                            Color32::from_rgba_unmultiplied(
                                                pal.supp.r(),
                                                pal.supp.g(),
                                                pal.supp.b(),
                                                28,
                                            ),
                                        );
                                    }
                                },
                                |ui, buttons_min_x| {
                                    if show_close {
                                        let r = icons::close_x_button(ui, 20.0, "Close popup");
                                        *buttons_min_x = buttons_min_x.min(r.rect.left());
                                        if r.clicked() {
                                            close_clicked = true;
                                            events.push(HoverCardEvent::Close);
                                        }
                                    }
                                },
                            );
                            ui.add_space(4.0);
                            let msg = if mention.figure_kind == "supplementary" {
                                "Supplementary PDF not downloaded yet. Open the paper online to download or clip it, or attach it in Metadata.".to_string()
                            } else {
                                format!(
                                    "{} is not included in this PDF — open the paper online to view or download it.",
                                    mention.raw_text
                                )
                            };
                            ui.label(RichText::new(msg).size(12.5).color(pal.text_secondary));
                            if let Some(url) =
                                current_paper_online_url(active_paper_id, library_papers)
                            {
                                ui.add_space(8.0);
                                let tooltip = if mention.figure_kind == "supplementary" {
                                    "Open paper webpage in browser to download supplementary PDF"
                                } else {
                                    "Open paper webpage in browser to view or download this figure"
                                };
                                let open_btn = icons::icon_button_styled(
                                    ui,
                                    Icon::ExternalLink,
                                    "Open Paper",
                                    26.0,
                                    12.0,
                                    pal.accent,
                                    Color32::WHITE,
                                    Stroke::NONE,
                                    false,
                                )
                                .on_hover_cursor(CursorIcon::PointingHand)
                                .on_hover_text(tooltip);
                                #[cfg(test)]
                                {
                                    state.last_open_paper_btn_rect = Some(open_btn.rect);
                                }
                                if open_btn.hovered()
                                    || open_btn.clicked()
                                    || open_btn.is_pointer_button_down_on()
                                {
                                    interacting_inside = true;
                                }
                                if open_btn.clicked() {
                                    actions.push(ReaderAction::OpenUrl(url));
                                }
                            }
                            return;
                        };

                        let real_panels: Vec<PanelData> = panels
                            .iter()
                            .filter(|p| p.norm_label != "full")
                            .cloned()
                            .collect();
                        let panel_label: String = real_panels
                            .iter()
                            .map(|p| p.label.as_str())
                            .collect::<Vec<_>>()
                            .join(", ");

                        // Lock inner width so header buttons and centered/fitted figure align cleanly
                        ui.set_width(inner_card_w);

                        // Draggable Header bar
                        let show_close = state.user_moved || state.view_full_figure;
                        let view_full_now = state.view_full_figure;
                        let composing_now = state.composing_comment;
                        let mut toggle_compose = false;
                        draggable_card_header(
                            ui,
                            &pal,
                            state,
                            pos,
                            viewport,
                            applied_drag_this_frame,
                            &mut interacting_inside,
                            |ui| {
                                let title_txt = if panel_label.is_empty() {
                                    fig.label.clone()
                                } else {
                                    format!("{} · {}", fig.label, panel_label)
                                };
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&title_txt)
                                            .strong()
                                            .size(13.0)
                                            .color(if fig.source_is_supplement {
                                                pal.supp
                                            } else {
                                                pal.accent
                                            }),
                                    )
                                    .truncate(),
                                )
                                .on_hover_text(&title_txt);
                                if fig.source_is_supplement && ui.available_width() >= 44.0 {
                                    pill_badge(
                                        ui,
                                        "Supp",
                                        pal.supp,
                                        Color32::from_rgba_unmultiplied(
                                            pal.supp.r(),
                                            pal.supp.g(),
                                            pal.supp.b(),
                                            28,
                                        ),
                                    );
                                }
                            },
                            |ui, buttons_min_x| {
                                if show_close {
                                    let r = icons::close_x_button(ui, 20.0, "Close popup");
                                    *buttons_min_x = buttons_min_x.min(r.rect.left());
                                    if r.clicked() {
                                        close_clicked = true;
                                        events.push(HoverCardEvent::Close);
                                    }
                                }
                                if !fig.source_is_supplement {
                                    let r = compact_pill_btn(
                                        ui,
                                        Icon::ArrowUpRight,
                                        &format!("p. {}", fig.page),
                                        pal.bg_subtle,
                                        pal.text_secondary,
                                        Stroke::new(1.0, pal.border),
                                        6,
                                    )
                                    .on_hover_text(format!(
                                        "Jump to {} on page {}",
                                        fig.label, fig.page
                                    ));
                                    *buttons_min_x = buttons_min_x.min(r.rect.left());
                                    if r.clicked() {
                                        events.push(HoverCardEvent::JumpToPage {
                                            page: fig.page,
                                            label: mention.raw_text.clone(),
                                            highlight_mention_id: None,
                                        });
                                    }
                                    let r = compact_pill_btn(
                                        ui,
                                        Icon::Edit,
                                        "Refine",
                                        pal.bg_subtle,
                                        pal.text_secondary,
                                        Stroke::new(1.0, pal.border),
                                        6,
                                    )
                                    .on_hover_text("Refine panel boxes for this figure");
                                    *buttons_min_x = buttons_min_x.min(r.rect.left());
                                    if r.clicked() {
                                        events.push(HoverCardEvent::EditFigurePanels(fig.clone()));
                                    }
                                }
                                let r = compact_pill_btn(
                                    ui,
                                    Icon::Pin,
                                    "Pin",
                                    pal.bg_subtle,
                                    pal.text_secondary,
                                    Stroke::new(1.0, pal.border),
                                    6,
                                )
                                .on_hover_text("Pin to right Inspector panel");
                                *buttons_min_x = buttons_min_x.min(r.rect.left());
                                if r.clicked() {
                                    events.push(HoverCardEvent::PinFigure {
                                        figure: fig.clone(),
                                        selected_panel: real_panels
                                            .first()
                                            .map(|p| p.norm_label.clone()),
                                    });
                                }
                                if !real_panels.is_empty() {
                                    let (toggle_icon, toggle_txt) = if view_full_now {
                                        (Icon::LayoutGrid, "Panels")
                                    } else {
                                        (Icon::Maximize, "Full")
                                    };
                                    let r = compact_pill_btn(
                                        ui,
                                        toggle_icon,
                                        toggle_txt,
                                        if view_full_now {
                                            pal.accent_soft(dark)
                                        } else {
                                            pal.bg_subtle
                                        },
                                        if view_full_now {
                                            pal.accent
                                        } else {
                                            pal.text_secondary
                                        },
                                        Stroke::new(
                                            1.0,
                                            if view_full_now {
                                                pal.accent
                                            } else {
                                                pal.border
                                            },
                                        ),
                                        6,
                                    )
                                    .on_hover_text(if view_full_now {
                                        "Show cropped panel view"
                                    } else {
                                        "Show full figure"
                                    });
                                    *buttons_min_x = buttons_min_x.min(r.rect.left());
                                    if r.clicked() {
                                        toggle_full_clicked = true;
                                    }
                                }
                                let r = compact_pill_btn(
                                    ui,
                                    Icon::MessageSquare,
                                    "Note",
                                    if composing_now {
                                        pal.accent_soft(dark)
                                    } else {
                                        pal.bg_subtle
                                    },
                                    if composing_now {
                                        pal.accent
                                    } else {
                                        pal.text_secondary
                                    },
                                    Stroke::new(
                                        1.0,
                                        if composing_now {
                                            pal.accent
                                        } else {
                                            pal.border
                                        },
                                    ),
                                    6,
                                )
                                .on_hover_text("Add a comment to this panel");
                                *buttons_min_x = buttons_min_x.min(r.rect.left());
                                if r.clicked() {
                                    toggle_compose = true;
                                }
                            },
                        );
                        if toggle_compose {
                            state.composing_comment = !state.composing_comment;
                        }

                        ui.add_space(4.0);

                        // Missing panels soft note
                        let found_norms: HashSet<&str> =
                            real_panels.iter().map(|p| p.norm_label.as_str()).collect();
                        let missing: Vec<String> = mention
                            .panel_labels
                            .iter()
                            .filter(|l| !found_norms.contains(l.as_str()))
                            .map(|l| l.to_uppercase())
                            .collect();
                        if !missing.is_empty() {
                            let note = if real_panels.is_empty() {
                                format!(
                                    "Panel {} wasn't located automatically — showing the full figure.",
                                    missing.join(", ")
                                )
                            } else {
                                format!(
                                    "Panel {} wasn't located automatically.",
                                    missing.join(", ")
                                )
                            };
                            ui.label(RichText::new(note).size(11.0).color(pal.warning));
                            ui.add_space(3.0);
                        }

                        // GPU Figure/Panel Crop Stage (horizontally centered if narrower than header min width)
                        let (view, img_size, _, _) = mention_card_metrics(
                            fig,
                            &real_panels,
                            state.view_full_figure,
                            show_close,
                            viewport,
                            pdf_scale,
                            eff_image_scale,
                        );
                        let stage_w = img_size.x.min(inner_card_w);
                        let stage_h = (stage_w / view.aspect.max(0.1)).round().max(60.0);
                        let stage_size = Vec2::new(stage_w, stage_h);
                        let dpi = view.target_dpi(stage_w);
                        let tex = crop_fetcher(&fig.source_paper_id, fig.page, view.bbox, dpi);
                        let src_key = format!(
                            "hover::{}::{}::{}::{:.4},{:.4},{:.4},{:.4}",
                            fig.source_paper_id,
                            fig.id,
                            state.view_full_figure,
                            view.bbox[0],
                            view.bbox[1],
                            view.bbox[2],
                            view.bbox[3]
                        );
                        let pad_left = ((inner_card_w - stage_w) * 0.5).max(0.0);
                        if pad_left > 0.5 {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 0.0;
                                ui.add_space(pad_left);
                                interacting_inside |= show_zoomable_figure(
                                    ui,
                                    Id::new("hover_card_zoom_fig"),
                                    stage_size,
                                    tex.as_ref(),
                                    view.bbox,
                                    view.highlights.as_deref(),
                                    &mut state.zoom_state,
                                    &src_key,
                                    dark_pdf,
                                );
                            });
                        } else {
                            interacting_inside |= show_zoomable_figure(
                                ui,
                                Id::new("hover_card_zoom_fig"),
                                stage_size,
                                tex.as_ref(),
                                view.bbox,
                                view.highlights.as_deref(),
                                &mut state.zoom_state,
                                &src_key,
                                dark_pdf,
                            );
                        }

                        // Caption & Panel Comments
                        let caption_text = if !state.view_full_figure && !real_panels.is_empty() {
                            let mut uniq = Vec::new();
                            for p in &real_panels {
                                let s = p.subcaption.trim();
                                if !s.is_empty() && !uniq.contains(&s) {
                                    uniq.push(s);
                                }
                            }
                            if !uniq.is_empty() {
                                uniq.join("\n\n")
                            } else {
                                fig.caption.clone()
                            }
                        } else if !fig.caption.trim().is_empty() {
                            fig.caption.clone()
                        } else {
                            fig.title.clone()
                        };

                        let matching_notes: Vec<&AnnotationItem> = annotations
                            .iter()
                            .filter(|a| {
                                a.ann_type == "panel_note"
                                    && a.figure_id.as_deref() == Some(fig.id.as_str())
                                    && (state.view_full_figure
                                        || real_panels.is_empty()
                                        || a.panel_label.as_deref() == Some("full")
                                        || a.panel_label
                                            .as_deref()
                                            .is_some_and(|pl| found_norms.contains(pl)))
                            })
                            .collect();

                        if !caption_text.trim().is_empty() || !matching_notes.is_empty() {
                            ui.add_space(4.0);
                            ui.horizontal(|ui| {
                                if !caption_text.trim().is_empty() {
                                    let lbl = if state.show_caption {
                                        "Hide caption"
                                    } else {
                                        "Show caption"
                                    };
                                    if hover_disclosure_btn(
                                        ui,
                                        state.show_caption,
                                        lbl,
                                        pal.text_secondary,
                                    )
                                    .clicked()
                                    {
                                        state.show_caption = !state.show_caption;
                                    }
                                }
                                if !matching_notes.is_empty() {
                                    let lbl = if state.show_my_comments {
                                        "Hide comments".to_string()
                                    } else {
                                        format!("Comments ({})", matching_notes.len())
                                    };
                                    if hover_disclosure_btn(
                                        ui,
                                        state.show_my_comments,
                                        &lbl,
                                        pal.accent,
                                    )
                                    .clicked()
                                    {
                                        state.show_my_comments = !state.show_my_comments;
                                    }
                                }
                            });
                        }

                        if state.show_caption && !caption_text.trim().is_empty() {
                            ScrollArea::vertical()
                                .id_salt("hover_mention_caption_scroll")
                                .min_scrolled_height(130.0)
                                .max_height(160.0)
                                .auto_shrink([false, true])
                                .show(ui, |ui| {
                                    Frame::new()
                                        .fill(pal.bg_subtle)
                                        .stroke(Stroke::new(1.0, pal.border))
                                        .corner_radius(CornerRadius::same(6))
                                        .inner_margin(Margin::same(7))
                                        .show(ui, |ui| {
                                            ui.label(
                                                RichText::new(&caption_text)
                                                    .size(11.8)
                                                    .color(pal.text_secondary),
                                            );
                                        });
                                });
                        }

                        let avail_for_comment = if real_panels.is_empty() {
                            vec![make_full_pseudo_panel(fig)]
                        } else {
                            real_panels.clone()
                        };
                        render_panel_comments_section(
                            ui,
                            active_paper_id,
                            fig,
                            &avail_for_comment,
                            &matching_notes,
                            real_panels.len() > 1 || state.view_full_figure,
                            state,
                            actions,
                        );
                    }

                    // ==================== 4. FIGURE PANEL -> TEXT EXCERPTS ====================
                    HoverTarget::Panel {
                        figure,
                        panel,
                        mentions,
                        ..
                    } => {
                        ui.set_width(inner_card_w.clamp(300.0, (viewport.width() - 60.0).max(300.0)));
                        let show_close = state.user_moved || state.view_full_figure;
                        let composing_now = state.composing_comment;
                        let mut toggle_compose = false;
                        draggable_card_header(
                            ui,
                            &pal,
                            state,
                            pos,
                            viewport,
                            applied_drag_this_frame,
                            &mut interacting_inside,
                            |ui| {
                                let hdr = if panel.norm_label != "full" {
                                    format!("{} · Panel {}", figure.label, panel.label)
                                } else {
                                    figure.label.clone()
                                };
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&hdr).strong().size(13.0).color(pal.panel),
                                    )
                                    .truncate(),
                                )
                                .on_hover_text(&hdr);
                                if mentions.len() > 1 && ui.available_width() >= 66.0 {
                                    pill_badge(
                                        ui,
                                        &format!("{} mentions", mentions.len()),
                                        pal.panel,
                                        Color32::from_rgba_unmultiplied(
                                            pal.panel.r(),
                                            pal.panel.g(),
                                            pal.panel.b(),
                                            if dark { 38 } else { 26 },
                                        ),
                                    );
                                }
                            },
                            |ui, buttons_min_x| {
                                if show_close {
                                    let r = icons::close_x_button(ui, 20.0, "Close popup");
                                    *buttons_min_x = buttons_min_x.min(r.rect.left());
                                    if r.clicked() {
                                        close_clicked = true;
                                        events.push(HoverCardEvent::Close);
                                    }
                                }
                                let r = compact_pill_btn(
                                    ui,
                                    Icon::Pin,
                                    "Pin",
                                    pal.bg_subtle,
                                    pal.text_secondary,
                                    Stroke::new(1.0, pal.border),
                                    6,
                                )
                                .on_hover_text("Pin excerpts to Inspector");
                                *buttons_min_x = buttons_min_x.min(r.rect.left());
                                if r.clicked() {
                                    events.push(HoverCardEvent::PinPanelExcerpts {
                                        figure: figure.clone(),
                                        panel: panel.clone(),
                                        mentions: mentions.clone(),
                                    });
                                }
                                if !figure.source_is_supplement {
                                    let r = compact_pill_btn(
                                        ui,
                                        Icon::Edit,
                                        "Edit",
                                        pal.bg_subtle,
                                        pal.text_secondary,
                                        Stroke::new(1.0, pal.border),
                                        6,
                                    )
                                    .on_hover_text("Adjust panel boxes");
                                    *buttons_min_x = buttons_min_x.min(r.rect.left());
                                    if r.clicked() {
                                        events.push(HoverCardEvent::EditFigurePanels(figure.clone()));
                                    }
                                }
                                let r = compact_pill_btn(
                                    ui,
                                    Icon::MessageSquare,
                                    "Note",
                                    if composing_now {
                                        pal.accent_soft(dark)
                                    } else {
                                        pal.bg_subtle
                                    },
                                    if composing_now {
                                        pal.accent
                                    } else {
                                        pal.text_secondary
                                    },
                                    Stroke::new(
                                        1.0,
                                        if composing_now {
                                            pal.accent
                                        } else {
                                            pal.border
                                        },
                                    ),
                                    6,
                                )
                                .on_hover_text("Add a comment directly to this panel");
                                *buttons_min_x = buttons_min_x.min(r.rect.left());
                                if r.clicked() {
                                    toggle_compose = true;
                                }
                            },
                        );
                        if toggle_compose {
                            state.composing_comment = !state.composing_comment;
                        }

                        let caption_text = if !panel.subcaption.trim().is_empty() {
                            panel.subcaption.as_str()
                        } else {
                            figure.caption.as_str()
                        };
                        let panel_notes: Vec<&AnnotationItem> = annotations
                            .iter()
                            .filter(|a| {
                                a.ann_type == "panel_note"
                                    && a.figure_id.as_deref() == Some(figure.id.as_str())
                                    && a.panel_label.as_deref() == Some(panel.norm_label.as_str())
                            })
                            .collect();

                        if !caption_text.trim().is_empty() || !panel_notes.is_empty() {
                            ui.add_space(4.0);
                            ui.horizontal(|ui| {
                                if !caption_text.trim().is_empty() {
                                    let lbl = if state.show_caption {
                                        "Hide caption"
                                    } else {
                                        "Show caption"
                                    };
                                    if hover_disclosure_btn(
                                        ui,
                                        state.show_caption,
                                        lbl,
                                        pal.text_secondary,
                                    )
                                    .clicked()
                                    {
                                        state.show_caption = !state.show_caption;
                                    }
                                }
                                if !panel_notes.is_empty() {
                                    let lbl = if state.show_my_comments {
                                        "Hide comments".to_string()
                                    } else {
                                        format!("Comments ({})", panel_notes.len())
                                    };
                                    if hover_disclosure_btn(
                                        ui,
                                        state.show_my_comments,
                                        &lbl,
                                        pal.accent,
                                    )
                                    .clicked()
                                    {
                                        state.show_my_comments = !state.show_my_comments;
                                    }
                                }
                            });
                        }

                        if state.show_caption && !caption_text.trim().is_empty() {
                            ScrollArea::vertical()
                                .id_salt("hover_panel_caption_scroll")
                                .min_scrolled_height(130.0)
                                .max_height(160.0)
                                .auto_shrink([false, true])
                                .show(ui, |ui| {
                                    Frame::new()
                                        .fill(pal.bg_subtle)
                                        .stroke(Stroke::new(1.0, pal.panel))
                                        .corner_radius(CornerRadius::same(6))
                                        .inner_margin(Margin::same(7))
                                        .show(ui, |ui| {
                                            ui.label(
                                                RichText::new(caption_text)
                                                    .size(11.8)
                                                    .color(pal.text_secondary),
                                            );
                                        });
                                });
                            ui.add_space(4.0);
                        }

                        render_panel_comments_section(
                            ui,
                            active_paper_id,
                            figure,
                            std::slice::from_ref(panel),
                            &panel_notes,
                            false,
                            state,
                            actions,
                        );

                        ui.add_space(4.0);
                        if mentions.is_empty() {
                            let pl = if panel.norm_label != "full" {
                                panel.label.as_str()
                            } else {
                                ""
                            };
                            if let Some(ch) = state.custom_text_h {
                                ui.set_min_height((ch - CARD_FRAME_PAD_Y).max(80.0));
                            }
                            ui.label(
                                RichText::new(format!(
                                    "No in-text references to {}{} were found.",
                                    figure.label, pl
                                ))
                                .size(12.0)
                                .color(pal.text_muted),
                            );
                        } else {
                            let chrome_above_scroll = (ui.cursor().top() - content_top_y).max(0.0);
                            let panel_list_h = if let Some(ch) = state.custom_text_h {
                                (ch - chrome_above_scroll - CARD_FRAME_PAD_Y)
                                    .clamp(110.0, (viewport.height() - 100.0).max(160.0))
                            } else {
                                panel_default_list_height(mentions, viewport, eff_text_scale)
                            };
                            let hl_bg = Color32::from_rgba_unmultiplied(
                                pal.panel.r(),
                                pal.panel.g(),
                                pal.panel.b(),
                                if dark { 68 } else { 42 },
                            );
                            ScrollArea::vertical()
                                .id_salt(("hover_panel_excerpts", &panel.id))
                                .min_scrolled_height(panel_list_h)
                                .max_height(panel_list_h)
                                .auto_shrink([false, state.custom_text_h.is_none()])
                                .show(ui, |ui| {
                                    for m in mentions {
                                        let card_resp = Frame::new()
                                            .fill(pal.bg_subtle)
                                            .stroke(Stroke::new(1.0, pal.border))
                                            .corner_radius(CornerRadius::same(6))
                                            .inner_margin(Margin::same(8))
                                            .show(ui, |ui| {
                                                ui.set_width(ui.available_width());
                                                let job = render_highlighted_excerpt_job(
                                                    &m.excerpt,
                                                    m.highlight_start,
                                                    m.highlight_end,
                                                    FontId::new(12.2, FontFamily::Proportional),
                                                    pal.text_primary,
                                                    hl_bg,
                                                    pal.panel,
                                                );
                                                ui.label(job);
                                            })
                                            .response
                                            .interact(Sense::click());

                                        if card_resp.hovered() {
                                            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                                            ui.painter().rect_stroke(
                                                card_resp.rect,
                                                CornerRadius::same(6),
                                                Stroke::new(1.2, pal.accent),
                                                StrokeKind::Inside,
                                            );
                                        }
                                        if card_resp.clicked() {
                                            let lbl = if panel.norm_label != "full" {
                                                format!("{}{}", figure.label, panel.label)
                                            } else {
                                                figure.label.clone()
                                            };
                                            events.push(HoverCardEvent::JumpToPage {
                                                page: m.page,
                                                label: lbl,
                                                highlight_mention_id: Some(m.id.clone()),
                                            });
                                        }
                                        ui.add_space(5.0);
                                    }
                                });
                        }
                    }
                }
            });

            // Bottom-right corner resize grip (18×18px) + 6px right-edge & bottom-edge resize
            // strips on Figure Mention, Figure Panel, and Citation cards
            if !target.is_acronym() {
                let outer_rect = frame_resp.response.rect;
                let corner_rect = Rect::from_min_max(
                    pos2(outer_rect.right() - 18.0, outer_rect.bottom() - 18.0),
                    outer_rect.max,
                );
                let corner_resp = ui.interact(
                    corner_rect,
                    ui.id().with("hover_card_resize_corner"),
                    Sense::drag(),
                );

                let strip_top = outer_rect.top() + 34.0;
                let strip_bot = (outer_rect.bottom() - 18.0).max(strip_top);
                let right_edge_rect = Rect::from_min_max(
                    pos2(outer_rect.right() - 6.0, strip_top),
                    pos2(outer_rect.right(), strip_bot),
                );
                let right_edge_resp = if right_edge_rect.height() >= 12.0 {
                    Some(ui.interact(
                        right_edge_rect,
                        ui.id().with("hover_card_resize_right_edge"),
                        Sense::drag(),
                    ))
                } else {
                    None
                };

                let strip_left = outer_rect.left() + 12.0;
                let strip_right = (outer_rect.right() - 18.0).max(strip_left);
                let bottom_edge_rect = Rect::from_min_max(
                    pos2(strip_left, outer_rect.bottom() - 6.0),
                    pos2(strip_right, outer_rect.bottom()),
                );
                let bottom_edge_resp = if bottom_edge_rect.width() >= 24.0 {
                    Some(ui.interact(
                        bottom_edge_rect,
                        ui.id().with("hover_card_resize_bottom_edge"),
                        Sense::drag(),
                    ))
                } else {
                    None
                };

                let corner_hot = corner_resp.hovered()
                    || (state.resizing && state.resize_axis == ResizeAxis::Corner);
                let right_edge_hot = right_edge_resp.as_ref().is_some_and(|r| r.hovered())
                    || (state.resizing && state.resize_axis == ResizeAxis::RightEdge);
                let bottom_edge_hot = bottom_edge_resp.as_ref().is_some_and(|r| r.hovered())
                    || (state.resizing && state.resize_axis == ResizeAxis::BottomEdge);

                let grip_col = if corner_hot {
                    pal.accent
                } else {
                    pal.text_muted.gamma_multiply(0.75)
                };
                let grip_stroke = Stroke::new(1.35, grip_col);
                let br = outer_rect.max;
                ui.painter().line_segment(
                    [pos2(br.x - 4.5, br.y - 9.0), pos2(br.x - 9.0, br.y - 4.5)],
                    grip_stroke,
                );
                ui.painter().line_segment(
                    [pos2(br.x - 4.5, br.y - 14.0), pos2(br.x - 14.0, br.y - 4.5)],
                    grip_stroke,
                );

                if right_edge_hot && right_edge_rect.height() >= 12.0 {
                    ui.painter().line_segment(
                        [
                            pos2(outer_rect.right() - 2.0, strip_top + 4.0),
                            pos2(outer_rect.right() - 2.0, strip_bot - 4.0),
                        ],
                        Stroke::new(1.8, pal.accent.gamma_multiply(0.7)),
                    );
                }

                if bottom_edge_hot && bottom_edge_rect.width() >= 24.0 {
                    ui.painter().line_segment(
                        [
                            pos2(strip_left + 4.0, outer_rect.bottom() - 2.0),
                            pos2(strip_right - 4.0, outer_rect.bottom() - 2.0),
                        ],
                        Stroke::new(1.8, pal.accent.gamma_multiply(0.7)),
                    );
                }

                if !state.dragging_header && !state.resizing {
                    if corner_resp.hovered() {
                        ctx.set_cursor_icon(CursorIcon::ResizeNwSe);
                    } else if right_edge_resp.as_ref().is_some_and(|r| r.hovered()) {
                        ctx.set_cursor_icon(CursorIcon::ResizeHorizontal);
                    } else if bottom_edge_resp.as_ref().is_some_and(|r| r.hovered()) {
                        ctx.set_cursor_icon(CursorIcon::ResizeVertical);
                    }
                }

                let started_corner = corner_resp.drag_started_by(egui::PointerButton::Primary);
                let started_right = right_edge_resp
                    .as_ref()
                    .is_some_and(|r| r.drag_started_by(egui::PointerButton::Primary));
                let started_bottom = bottom_edge_resp
                    .as_ref()
                    .is_some_and(|r| r.drag_started_by(egui::PointerButton::Primary));
                if started_corner || started_right || started_bottom {
                    let axis = if started_corner {
                        ResizeAxis::Corner
                    } else if started_right {
                        ResizeAxis::RightEdge
                    } else {
                        ResizeAxis::BottomEdge
                    };
                    state.resizing = true;
                    state.resize_axis = axis;
                    state.resize_horizontal_only = axis == ResizeAxis::RightEdge;
                    state.resize_start_ptr = ctx.input(|i| {
                        i.pointer
                            .press_origin()
                            .or_else(|| i.pointer.latest_pos())
                    });
                    state.resize_start_scale = if is_figure_mention {
                        eff_image_scale
                    } else {
                        eff_text_scale
                    };
                    state.resize_start_w = outer_rect.width().max(240.0);
                    state.resize_start_h = outer_rect.height().max(160.0);
                    if state.pinned_pos.is_none() {
                        state.pinned_pos = Some(outer_rect.min);
                    }
                    ctx.set_cursor_icon(resize_cursor_icon(axis));
                    interacting_inside = true;
                    ctx.request_repaint();
                }
            }
        });

    let card_rect = area_resp.response.rect;
    let mut pointer_inside_transition: Option<bool> = None;

    // Mouse-anchored Full <-> Panels toggle: anchor the newly sized card right under the live
    // pointer so it never jumps across the screen or triggers hover-leave auto-close!
    if toggle_full_clicked && !close_clicked {
        state.view_full_figure = !state.view_full_figure;
        state.zoom_state.reset();
        if let HoverTarget::Mention {
            figure: Some(fig),
            panels,
            ..
        } = target
        {
            let real: Vec<PanelData> = panels
                .iter()
                .filter(|p| p.norm_label != "full")
                .cloned()
                .collect();
            let (_, _, new_w, new_h) = mention_card_metrics(
                fig,
                &real,
                state.view_full_figure,
                true,
                viewport,
                pdf_scale,
                eff_image_scale,
            );
            let ptr = ctx.input(|i| i.pointer.latest_pos()).unwrap_or(pos);
            let anchored = compute_mouse_anchored_toggle_pos(
                ptr,
                card_rect,
                vec2(new_w, new_h),
                viewport,
            );
            state.pinned_pos = Some(anchored);
            state.user_moved = true;
            state.last_card_size = Some((target_key.clone(), vec2(new_w, new_h)));
            state.last_card_rect = Some((
                target_key.clone(),
                Rect::from_min_size(anchored, vec2(new_w, new_h)),
            ));
            state.was_pointer_inside = true;
            pointer_inside_transition = Some(true);
            ctx.request_repaint();
        }
    } else if !close_clicked {
        state.last_card_size = Some((target_key.clone(), card_rect.size()));
        state.last_card_rect = Some((target_key, card_rect));

        // Track pointer inside HoverCard (expanded slightly by 4px bridge tolerance so gliding across border feels silky)
        let pointer_inside = ctx.input(|i| {
            i.pointer
                .hover_pos()
                .is_some_and(|p| card_rect.expand(4.0).contains(p))
        });

        if pointer_inside != state.was_pointer_inside {
            state.was_pointer_inside = pointer_inside;
            pointer_inside_transition = Some(pointer_inside);
        }
    }

    if !close_clicked {
        let pointer_down_any = ctx.input(|i| i.pointer.any_down());
        let pointer_inside = state.was_pointer_inside;
        let locked =
            state.is_locked() || interacting_inside || (pointer_inside && pointer_down_any);
        // Emit SetLocked before PointerInside so moving off an interactive button straight outside
        // the card unlocks first and lets PointerInside(false) schedule hover-close cleanly.
        events.push(HoverCardEvent::SetLocked(locked));
        if let Some(inside) = pointer_inside_transition {
            events.push(HoverCardEvent::PointerInside(inside));
        }
    }

    // Prune `adding_citation_ids` once the citation matches a paper in library
    if let HoverTarget::Citation { entries, .. } = target {
        for e in entries {
            if state.adding_citation_ids.contains(&e.id)
                && find_library_match_for_citation(e, library_papers).is_some()
            {
                state.adding_citation_ids.remove(&e.id);
            }
        }
    }

    events
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_citation_title_handles_common_journal_styles() {
        // Author (Year). Title. Journal
        let s1 = split_citation_title(
            "Smith, J., & Doe, A. (2023). Single-cell transcriptomics of C. elegans embryogenesis at 3.5 hours. Nature 614, 100-110.",
            None,
        )
        .expect("should parse APA/Cell style");
        assert_eq!(
            s1.title,
            "Single-cell transcriptomics of C. elegans embryogenesis at 3.5 hours."
        );

        // Science/Nature et al.
        let s2 = split_citation_title(
            "12. K. McDole et al., In toto imaging and reconstruction of post-implantation mouse development. Cell 175, 859-876 (2018).",
            None,
        )
        .expect("should parse et al. style");
        assert_eq!(
            s2.title,
            "In toto imaging and reconstruction of post-implantation mouse development."
        );

        // Known title fast-path
        let s3 = split_citation_title(
            "1. Arnold SJ, Robertson EJ. Making a commitment: cell lineage allocation and axis patterning. Nat Rev Mol Cell Biol. 2009.",
            Some("Making a commitment: cell lineage allocation and axis patterning"),
        )
        .expect("should match known title");
        assert!(s3.title.contains("Making a commitment"));
    }

    #[test]
    fn find_library_match_matches_doi_and_title() {
        let papers = vec![PaperSummary {
            paper_id: "p1".to_string(),
            title: "In toto imaging and reconstruction of post-implantation mouse development"
                .to_string(),
            year: Some(2018),
            doi: Some("10.1016/j.cell.2018.09.031".to_string()),
            has_pdf: true,
            ..Default::default()
        }];
        let entry = CitationEntry {
            id: "c1".to_string(),
            year: Some("2018".to_string()),
            raw_text: "McDole et al. (2018). In toto imaging and reconstruction of post-implantation mouse development. Cell.".to_string(),
            ..Default::default()
        };
        let hit = find_library_match_for_citation(&entry, &papers).expect("should match title");
        assert_eq!(hit.paper_id, "p1");

        let doi_entry = CitationEntry {
            id: "c2".to_string(),
            raw_text: "See doi: 10.1016/j.cell.2018.09.031 for details.".to_string(),
            ..Default::default()
        };
        let hit2 = find_library_match_for_citation(&doi_entry, &papers).expect("should match DOI");
        assert_eq!(hit2.paper_id, "p1");
    }

    #[test]
    fn non_overlapping_placement_avoids_excerpt_rects() {
        let viewport = Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(1440.0, 900.0));
        let page_rect = Rect::from_min_max(Pos2::new(260.0, 100.0), Pos2::new(1100.0, 880.0));
        // Left column sentence in a 2-column paper
        let excerpt_rect = Rect::from_min_max(Pos2::new(300.0, 320.0), Pos2::new(660.0, 380.0));
        let anchor_rect = Rect::from_min_max(Pos2::new(420.0, 340.0), Pos2::new(470.0, 356.0));

        let target = HoverTarget::Mention {
            mention: FigureMention::default(),
            figure: None,
            panels: vec![],
            anchor_pos: Pos2::new(445.0, 348.0),
            anchor_rect,
            excerpt_rects: vec![excerpt_rect],
            page_rect,
        };
        let card_size = Vec2::new(420.0, 320.0);
        let pos = compute_hover_card_pos(&target, card_size, viewport, 0.0);
        let card_rect = Rect::from_min_size(pos, card_size);
        // Must have zero overlap with the full sentence excerpt (closest clean slot: below!)
        assert!(
            !card_rect.intersects(excerpt_rect),
            "card_rect={card_rect:?} overlapped excerpt_rect={excerpt_rect:?}"
        );
        assert!(card_rect.top() >= excerpt_rect.bottom() + 20.0);

        // When vertical slots don't fit (tall card near middle), must place cleanly to the RIGHT of left column!
        let tall_size = Vec2::new(420.0, 520.0);
        let pos_side = compute_hover_card_pos(&target, tall_size, viewport, 0.0);
        let side_rect = Rect::from_min_size(pos_side, tall_size);
        assert!(
            !side_rect.intersects(excerpt_rect),
            "side_rect={side_rect:?} overlapped excerpt_rect={excerpt_rect:?}"
        );
        assert!(side_rect.left() >= excerpt_rect.right() + 20.0);
    }

    #[test]
    fn sync_target_resets_drag_pin_and_resize_state() {
        let make_target = |id: &str| HoverTarget::Mention {
            mention: FigureMention {
                id: id.to_string(),
                ..Default::default()
            },
            figure: None,
            panels: vec![],
            anchor_pos: Pos2::new(300.0, 300.0),
            anchor_rect: Rect::from_min_size(Pos2::new(280.0, 290.0), Vec2::new(40.0, 16.0)),
            excerpt_rects: vec![],
            page_rect: Rect::from_min_size(Pos2::new(100.0, 80.0), Vec2::new(700.0, 800.0)),
        };

        let mut state = HoverCardState::default();
        let t1 = make_target("m1");
        state.sync_target(&t1);
        state.pinned_pos = Some(Pos2::new(420.0, 180.0));
        state.user_moved = true;
        state.dragging_header = true;
        state.resizing = true;
        state.resize_start_ptr = Some(Pos2::new(700.0, 500.0));

        // Same target key must preserve live drag/pin/resize state
        state.sync_target(&t1);
        assert_eq!(state.pinned_pos, Some(Pos2::new(420.0, 180.0)));
        assert!(state.user_moved);
        assert!(state.dragging_header);
        assert!(state.resizing);

        // Switching to a brand-new hover target must reset all position/drag/resize state
        let t2 = make_target("m2");
        state.sync_target(&t2);
        assert_eq!(state.active_target_key, "mention:m2");
        assert!(state.pinned_pos.is_none());
        assert!(!state.user_moved);
        assert!(!state.dragging_header);
        assert!(!state.resizing);
        assert!(state.resize_start_ptr.is_none());
    }

    #[test]
    fn is_locked_stays_true_during_header_drag_and_resize() {
        let mut state = HoverCardState::default();
        assert!(!state.is_locked());

        state.dragging_header = true;
        assert!(state.is_locked());

        state.dragging_header = false;
        state.resizing = true;
        assert!(state.is_locked());

        state.resizing = false;
        state.user_moved = true;
        assert!(!state.is_locked());
    }

    #[test]
    fn mouse_anchored_full_toggle_keeps_card_in_viewport_with_pointer_inside() {
        let viewport = Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(1440.0, 900.0));
        let full_size = Vec2::new(680.0, 540.0);

        // Test clicking `Full` from center, far-left, far-right, near-bottom, and near-top cards
        let cases = [
            // (prev_card_min, pointer_offset_inside_header)
            (Pos2::new(500.0, 260.0), Vec2::new(220.0, 18.0)),
            (Pos2::new(20.0, 220.0), Vec2::new(210.0, 20.0)),
            (Pos2::new(1050.0, 200.0), Vec2::new(230.0, 18.0)),
            (Pos2::new(480.0, 620.0), Vec2::new(220.0, 20.0)),
            (Pos2::new(480.0, 20.0), Vec2::new(220.0, 18.0)),
        ];

        for (prev_min, ptr_off) in cases {
            let prev_rect = Rect::from_min_size(prev_min, Vec2::new(360.0, 240.0));
            let ptr = prev_rect.min + ptr_off;
            let new_pos = compute_mouse_anchored_toggle_pos(ptr, prev_rect, full_size, viewport);
            let new_rect = Rect::from_min_size(new_pos, full_size);

            assert!(
                new_rect.left() >= viewport.left() + EDGE_PAD - 0.1
                    && new_rect.right() <= viewport.right() - EDGE_PAD + 0.1
                    && new_rect.top() >= viewport.top() + EDGE_PAD - 0.1
                    && new_rect.bottom() <= viewport.bottom() - EDGE_PAD + 0.1,
                "Full card escaped viewport: ptr={ptr:?}, new_rect={new_rect:?}"
            );
            assert!(
                new_rect.contains(ptr),
                "Pointer left Full card after toggle: ptr={ptr:?}, new_rect={new_rect:?}"
            );
        }
    }

    #[test]
    fn clamp_pinned_pos_and_resize_factor_behave_smoothly() {
        let viewport = Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(1280.0, 800.0));
        assert_eq!(
            clamp_pinned_pos(Pos2::new(-50.0, -20.0), viewport),
            Pos2::new(8.0, 8.0)
        );
        assert_eq!(
            clamp_pinned_pos(Pos2::new(2000.0, 1500.0), viewport),
            Pos2::new(1160.0, 760.0)
        );

        let f_right = compute_resize_factor(Vec2::new(100.0, 0.0), 400.0, 300.0, false);
        assert!((f_right - 1.25).abs() < 1e-4);

        let f_down = compute_resize_factor(Vec2::new(0.0, 90.0), 400.0, 300.0, false);
        assert!((f_down - 1.30).abs() < 1e-4);

        let f_shrink = compute_resize_factor(Vec2::new(-100.0, -75.0), 400.0, 300.0, false);
        assert!((f_shrink - 0.75).abs() < 1e-4);

        let f_horiz = compute_resize_factor(Vec2::new(80.0, 300.0), 400.0, 300.0, true);
        assert!((f_horiz - 1.20).abs() < 1e-4);
    }

    #[test]
    fn mention_card_metrics_enforces_header_min_width_and_proportional_scaling() {
        let viewport = Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(1440.0, 900.0));
        let fig = FigureData {
            id: "fig_2".to_string(),
            kind: "main".to_string(),
            number: "2".to_string(),
            label: "Fig. 2".to_string(),
            source_paper_id: "p1".to_string(),
            page: 5,
            caption_page: 5,
            bbox: [0.08, 0.10, 0.92, 0.65],
            page_width: 612.0,
            page_height: 792.0,
            ..Default::default()
        };
        let panel_k = PanelData {
            id: "fig_2_k".to_string(),
            label: "K".to_string(),
            norm_label: "k".to_string(),
            bbox: [0.55, 0.40, 0.85, 0.60], // ~184pt x 158pt (aspect ~1.16)
            ..Default::default()
        };
        let panels = vec![panel_k];
        let min_hdr_w = mention_min_header_width(&fig, true, false, false, viewport);
        assert!(min_hdr_w >= 330.0);

        // Even when shrunk aggressively, card_w never drops below header min width
        let (v_sm, img_sm, card_w_sm, _) =
            mention_card_metrics(&fig, &panels, false, false, viewport, 1.35, 0.55);
        assert!(
            card_w_sm >= min_hdr_w - 0.1,
            "shrunk card_w={card_w_sm} dropped below min_hdr_w={min_hdr_w}"
        );
        assert!((img_sm.x / img_sm.y - v_sm.aspect).abs() < 0.05);

        // At 1.0x default, medium panel expands to hug card inner width with zero empty right margin
        let (v_1x, img_1x, card_w_1x, _) =
            mention_card_metrics(&fig, &panels, false, false, viewport, 1.35, 1.0);
        assert!(card_w_1x >= min_hdr_w - 0.1);
        assert!((img_1x.x - (card_w_1x - CARD_FRAME_PAD_X)).abs() <= 1.5);
        assert!((img_1x.x / img_1x.y - v_1x.aspect).abs() < 0.05);

        // Enlarging scales image width & height proportionally and card width hugs the enlarged image
        let (v_lg, img_lg, card_w_lg, _) =
            mention_card_metrics(&fig, &panels, false, false, viewport, 1.35, 1.6);
        assert!(img_lg.x > img_1x.x * 1.45);
        assert!(img_lg.y > img_1x.y * 1.45);
        assert!(img_sm.x < img_1x.x && img_sm.y < img_1x.y);
        assert!((img_lg.x / img_lg.y - v_lg.aspect).abs() < 0.05);
        assert!((card_w_lg - (img_lg.x + CARD_FRAME_PAD_X)).abs() <= 1.5);
    }

    fn run_hover_card_frames(
        ctx: &egui::Context,
        viewport: Rect,
        target: &HoverTarget,
        state: &mut HoverCardState,
        frames: usize,
    ) -> Vec2 {
        let mut raw_input = egui::RawInput::default();
        raw_input.screen_rect = Some(viewport);
        for _ in 0..frames {
            let mut out = ctx.run_ui(raw_input.clone(), |ui| {
                let mut noop_crop =
                    |_: &str, _: usize, _: [f32; 4], _: f32| -> Option<egui::TextureHandle> {
                        None
                    };
                let mut actions = Vec::new();
                let _ = show_hover_card(
                    ui.ctx(),
                    "p_test",
                    target,
                    0.0,
                    1.0,
                    1.0,
                    1.0,
                    false,
                    &[],
                    &[],
                    state,
                    &mut noop_crop,
                    &mut actions,
                );
            });
            out.textures_delta.clear();
        }
        state
            .last_card_size
            .as_ref()
            .map(|(_, sz)| *sz)
            .expect("show_hover_card must record last_card_size")
    }

    #[test]
    fn citation_card_defaults_tall_enough_for_three_citations_and_resizes_2d() {
        let ctx = egui::Context::default();
        crate::theme::apply_theme(&ctx, false);
        let viewport = Rect::from_min_size(Pos2::ZERO, Vec2::new(1400.0, 900.0));
        let page_rect = Rect::from_min_size(Pos2::new(260.0, 90.0), Vec2::new(720.0, 780.0));
        let anchor_rect = Rect::from_min_size(Pos2::new(420.0, 200.0), Vec2::new(36.0, 16.0));
        let mut state = HoverCardState::default();

        // Seed the shared Area with a compact Acronym card first to verify ScrollArea still
        // grows cleanly when switching to a multi-citation Reference card.
        let acronym_target = HoverTarget::Acronym {
            acronym: AcronymEntry {
                id: "ac1".to_string(),
                short: "RNA".to_string(),
                long: "Ribonucleic acid".to_string(),
                definition_page: 1,
                ..Default::default()
            },
            anchor_pos: anchor_rect.center(),
            anchor_rect,
            page_rect,
        };
        let _ = run_hover_card_frames(&ctx, viewport, &acronym_target, &mut state, 2);

        let make_entry = |n: i32| CitationEntry {
            id: format!("c{n}"),
            number: Some(n),
            first_author: format!("Author{n}"),
            year: Some(format!("{}", 2018 + n)),
            raw_text: format!(
                "{n}. Smith, J. A., Doe, B. C., & Patel, R. K. ({yr}). Comprehensive single-cell spatial transcriptomic mapping of mammalian tissue morphogenesis across early embryonic stages. Nature Biotechnology 42, {p1}-{p2}. https://doi.org/10.1038/s41587-023-0000{n}-x",
                yr = 2018 + n,
                p1 = 100 + n * 10,
                p2 = 112 + n * 10,
            ),
            page: 14,
        };

        let target_4 = HoverTarget::Citation {
            citation_mention: CitationMention {
                id: "cm_5_8".to_string(),
                page: 2,
                raw_text: "5–8".to_string(),
                citation_ids: vec![
                    "c5".to_string(),
                    "c6".to_string(),
                    "c7".to_string(),
                    "c8".to_string(),
                ],
                ..Default::default()
            },
            entries: vec![make_entry(5), make_entry(6), make_entry(7), make_entry(8)],
            anchor_pos: anchor_rect.center(),
            anchor_rect,
            page_rect,
        };
        let size_4 = run_hover_card_frames(&ctx, viewport, &target_4, &mut state, 2);
        assert!(
            size_4.y >= 360.0,
            "4-entry citation card should default tall enough for >= 3 citations, got {size_4:?}"
        );

        // Simulate independent 2D resize (wider AND taller) on the active 4-entry card
        state.custom_text_w = Some(640.0);
        state.custom_text_h = Some(580.0);
        let size_resized = run_hover_card_frames(&ctx, viewport, &target_4, &mut state, 2);
        assert!(
            size_resized.x >= 600.0 && size_resized.y >= 540.0,
            "2D resized citation card must expand in both width and height, got {size_resized:?}"
        );

        // Switching to a 1-entry citation card must reset custom size and stay crisp & compact
        let target_1 = HoverTarget::Citation {
            citation_mention: CitationMention {
                id: "cm_5".to_string(),
                page: 2,
                raw_text: "5".to_string(),
                citation_ids: vec!["c5".to_string()],
                ..Default::default()
            },
            entries: vec![make_entry(5)],
            anchor_pos: anchor_rect.center(),
            anchor_rect,
            page_rect,
        };
        let size_1 = run_hover_card_frames(&ctx, viewport, &target_1, &mut state, 2);
        assert!(
            size_1.y < 260.0,
            "1-entry citation card should stay compact without empty void, got {size_1:?}"
        );
    }

    #[test]
    fn panel_card_defaults_tall_enough_for_excerpts_and_resizes_2d() {
        let ctx = egui::Context::default();
        crate::theme::apply_theme(&ctx, false);
        let viewport = Rect::from_min_size(Pos2::ZERO, Vec2::new(1400.0, 900.0));
        let page_rect = Rect::from_min_size(Pos2::new(260.0, 90.0), Vec2::new(720.0, 780.0));
        let anchor_rect = Rect::from_min_size(Pos2::new(320.0, 220.0), Vec2::new(120.0, 90.0));
        let mut state = HoverCardState::default();

        // Seed shared Area with a tiny Acronym card first
        let acronym_target = HoverTarget::Acronym {
            acronym: AcronymEntry {
                id: "ac_panel".to_string(),
                short: "DNA".to_string(),
                long: "Deoxyribonucleic acid".to_string(),
                definition_page: 1,
                ..Default::default()
            },
            anchor_pos: anchor_rect.center(),
            anchor_rect,
            page_rect,
        };
        let _ = run_hover_card_frames(&ctx, viewport, &acronym_target, &mut state, 2);

        let figure = FigureData {
            id: "fig_1".to_string(),
            kind: "main".to_string(),
            number: "1".to_string(),
            label: "Fig. 1".to_string(),
            source_paper_id: "p_test".to_string(),
            page: 3,
            caption_page: 3,
            ..Default::default()
        };
        let panel_e = PanelData {
            id: "fig_1_e".to_string(),
            label: "E".to_string(),
            norm_label: "e".to_string(),
            ..Default::default()
        };
        let make_mention = |idx: usize, page: usize| FigureMention {
            id: format!("fm_{idx}"),
            page,
            raw_text: "Fig. 1E".to_string(),
            figure_id: "fig_1".to_string(),
            figure_kind: "main".to_string(),
            figure_number: "1".to_string(),
            panel_labels: vec!["e".to_string()],
            excerpt: format!(
                "As shown in Fig. 1E, quantitative single-molecule imaging across biological replicate cohort {idx} demonstrates that perturbation of the core cytoskeletal scaffolding complex dramatically alters spatial chromatin compaction, delays mitotic spindle alignment, and reshapes downstream transcriptional bursting kinetics throughout early lineage specification. Furthermore, longitudinal live-cell tracking confirms that this architectural remodeling persists across three consecutive cell divisions and correlates strongly with elevated mechanical tension along adherens junctions in both apical and basal epithelial domains."
            ),
            highlight_start: 12,
            highlight_end: 19,
            section: Some("Results".to_string()),
            ..Default::default()
        };

        let target_1 = HoverTarget::Panel {
            figure: figure.clone(),
            panel: panel_e,
            mentions: vec![make_mention(1, 2)],
            anchor_pos: anchor_rect.center(),
            anchor_rect,
            page_rect,
        };
        let size_1 = run_hover_card_frames(&ctx, viewport, &target_1, &mut state, 2);
        assert!(
            size_1.y >= 170.0,
            "1-mention Panel card must expand tall enough to show the full excerpt without 2-line clipping, got {size_1:?}"
        );

        let panel_f = PanelData {
            id: "fig_1_f".to_string(),
            label: "F".to_string(),
            norm_label: "f".to_string(),
            ..Default::default()
        };
        let target_3 = HoverTarget::Panel {
            figure,
            panel: panel_f,
            mentions: vec![
                make_mention(1, 2),
                make_mention(2, 4),
                make_mention(3, 6),
            ],
            anchor_pos: anchor_rect.center(),
            anchor_rect,
            page_rect,
        };
        let size_3 = run_hover_card_frames(&ctx, viewport, &target_3, &mut state, 2);
        assert!(
            size_3.y >= 340.0,
            "3-mention Panel card must default tall enough for multiple excerpts, got {size_3:?}"
        );

        // Simulate 2D resize (both width and height) on the Panel card
        state.custom_text_w = Some(680.0);
        state.custom_text_h = Some(560.0);
        let size_resized = run_hover_card_frames(&ctx, viewport, &target_3, &mut state, 2);
        assert!(
            size_resized.x >= 640.0 && size_resized.y >= 520.0,
            "2D resized Panel card must expand in both width and height, got {size_resized:?}"
        );
    }

    #[test]
    fn resize_axis_updates_width_and_height_independently() {
        let viewport = Rect::from_min_size(Pos2::ZERO, Vec2::new(1400.0, 900.0));

        // Corner drag updates BOTH width and height independently
        let (mut cw, mut ch) = (None, None);
        apply_text_card_resize(
            ResizeAxis::Corner,
            Vec2::new(120.0, 140.0),
            460.0,
            380.0,
            viewport,
            &mut cw,
            &mut ch,
        );
        assert_eq!(cw, Some(580.0));
        assert_eq!(ch, Some(520.0));

        // Right-edge drag updates ONLY width, preserving existing custom height
        apply_text_card_resize(
            ResizeAxis::RightEdge,
            Vec2::new(70.0, 260.0),
            580.0,
            520.0,
            viewport,
            &mut cw,
            &mut ch,
        );
        assert_eq!(cw, Some(650.0));
        assert_eq!(ch, Some(520.0));

        // Bottom-edge drag updates ONLY height, preserving existing custom width
        apply_text_card_resize(
            ResizeAxis::BottomEdge,
            Vec2::new(300.0, 90.0),
            650.0,
            520.0,
            viewport,
            &mut cw,
            &mut ch,
        );
        assert_eq!(cw, Some(650.0));
        assert_eq!(ch, Some(610.0));

        // Clamps safely to min/max viewport bounds without panicking
        apply_text_card_resize(
            ResizeAxis::Corner,
            Vec2::new(-900.0, -900.0),
            460.0,
            380.0,
            viewport,
            &mut cw,
            &mut ch,
        );
        assert_eq!(cw, Some(300.0));
        assert_eq!(ch, Some(160.0));

        apply_text_card_resize(
            ResizeAxis::Corner,
            Vec2::new(3000.0, 3000.0),
            460.0,
            380.0,
            viewport,
            &mut cw,
            &mut ch,
        );
        assert_eq!(cw, Some(1360.0));
        assert_eq!(ch, Some(860.0));

        // Bottom-edge proportional resize factor for Mention image cards ignores X delta
        let f_vert = compute_resize_factor_for_axis(
            Vec2::new(300.0, 75.0),
            400.0,
            300.0,
            ResizeAxis::BottomEdge,
        );
        assert!((f_vert - 1.25).abs() < 1e-4);
    }

    #[test]
    fn missing_supplementary_mention_renders_open_paper_button_and_emits_open_url() {
        let ctx = egui::Context::default();
        crate::theme::apply_theme(&ctx, false);
        let viewport = Rect::from_min_size(Pos2::ZERO, Vec2::new(1400.0, 900.0));
        let page_rect = Rect::from_min_size(Pos2::new(260.0, 90.0), Vec2::new(720.0, 780.0));
        let excerpt_rect = Rect::from_min_size(Pos2::new(300.0, 220.0), Vec2::new(360.0, 44.0));
        let anchor_rect = Rect::from_min_size(Pos2::new(410.0, 224.0), Vec2::new(48.0, 16.0));

        let papers = vec![
            PaperSummary {
                paper_id: "p_main".to_string(),
                title: "Spatial transcriptomics of mammalian embryogenesis".to_string(),
                doi: Some("10.1038/s41586-024-00001-x".to_string()),
                url: "https://www.nature.com/articles/s41586-024-00001-x".to_string(),
                has_pdf: true,
                ..Default::default()
            },
            PaperSummary {
                paper_id: "p_url_only".to_string(),
                title: "URL only paper".to_string(),
                url: "https://www.cell.com/cell/fulltext/S0092-8674(24)00001-1".to_string(),
                has_pdf: true,
                ..Default::default()
            },
            PaperSummary {
                paper_id: "p_supp".to_string(),
                title: "Supplement PDF".to_string(),
                is_supplement: true,
                parent_paper_id: Some("p_main".to_string()),
                has_pdf: true,
                ..Default::default()
            },
        ];

        assert_eq!(
            current_paper_online_url("p_main", &papers).as_deref(),
            Some("https://doi.org/10.1038/s41586-024-00001-x")
        );
        assert_eq!(
            current_paper_online_url("p_url_only", &papers).as_deref(),
            Some("https://www.cell.com/cell/fulltext/S0092-8674(24)00001-1")
        );
        assert_eq!(
            current_paper_online_url("p_supp", &papers).as_deref(),
            Some("https://doi.org/10.1038/s41586-024-00001-x")
        );
        assert_eq!(current_paper_online_url("missing_id", &papers), None);

        let target = HoverTarget::Mention {
            mention: FigureMention {
                id: "fm_s1".to_string(),
                page: 3,
                raw_text: "Fig. S1".to_string(),
                figure_id: "supp_fig_1".to_string(),
                figure_kind: "supplementary".to_string(),
                figure_number: "S1".to_string(),
                panel_labels: vec![],
                excerpt: "See Fig. S1 for full quality control distributions.".to_string(),
                ..Default::default()
            },
            figure: None,
            panels: vec![],
            anchor_pos: anchor_rect.center(),
            anchor_rect,
            excerpt_rects: vec![excerpt_rect],
            page_rect,
        };

        let mut state = HoverCardState::default();
        let run_frame = |state: &mut HoverCardState,
                         events: Vec<egui::Event>|
         -> (Vec<HoverCardEvent>, Vec<ReaderAction>, bool) {
            let mut raw = egui::RawInput::default();
            raw.screen_rect = Some(viewport);
            raw.events = events;
            let mut hc_events = Vec::new();
            let mut actions = Vec::new();
            let mut out = ctx.run_ui(raw, |ui| {
                let mut noop_crop =
                    |_: &str, _: usize, _: [f32; 4], _: f32| -> Option<egui::TextureHandle> {
                        None
                    };
                hc_events = show_hover_card(
                    ui.ctx(),
                    "p_main",
                    &target,
                    0.0,
                    1.0,
                    1.0,
                    1.0,
                    false,
                    &[],
                    &papers,
                    state,
                    &mut noop_crop,
                    &mut actions,
                );
            });
            out.textures_delta.clear();
            let has_shapes = !out.shapes.is_empty();
            (hc_events, actions, has_shapes)
        };

        // 2 settle passes so measured card size & placement stabilize
        let (_, actions0, has_shapes0) = run_frame(&mut state, vec![]);
        assert!(has_shapes0);
        assert!(actions0.is_empty());
        let (_, actions1, has_shapes1) = run_frame(&mut state, vec![]);
        assert!(has_shapes1);
        assert!(actions1.is_empty());

        let card_rect = state
            .active_card_rect(&target.key())
            .expect("missing-supplement card must record its screen rect");
        let btn_rect = state
            .last_open_paper_btn_rect
            .expect("Open Paper button must render for missing supplementary figure");
        assert!(
            btn_rect.width() >= 70.0 && btn_rect.height() >= 24.0,
            "Open Paper button rect unexpectedly small: {btn_rect:?}"
        );
        assert!(
            card_rect.contains_rect(btn_rect),
            "Open Paper button {btn_rect:?} should lie inside card_rect {card_rect:?}"
        );

        let click_pos = btn_rect.center();

        // Hover onto the Open Paper button -> card locks open and reports pointer inside
        let (hover_events, hover_actions, _) =
            run_frame(&mut state, vec![egui::Event::PointerMoved(click_pos)]);
        assert!(hover_actions.is_empty());
        assert!(
            hover_events
                .iter()
                .any(|e| matches!(e, HoverCardEvent::PointerInside(true))),
            "moving cursor onto Open Paper must emit PointerInside(true): {hover_events:?}"
        );
        assert!(
            hover_events
                .iter()
                .any(|e| matches!(e, HoverCardEvent::SetLocked(true))),
            "hovering Open Paper must keep card locked open: {hover_events:?}"
        );

        // Press and release primary button on Open Paper -> emits ReaderAction::OpenUrl with paper DOI URL
        let (press_events, press_actions, _) = run_frame(
            &mut state,
            vec![egui::Event::PointerButton {
                pos: click_pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert!(press_actions.is_empty());
        assert!(
            press_events
                .iter()
                .any(|e| matches!(e, HoverCardEvent::SetLocked(true)))
        );

        let (_, click_actions, _) = run_frame(
            &mut state,
            vec![egui::Event::PointerButton {
                pos: click_pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert!(
            click_actions.iter().any(|a| matches!(
                a,
                ReaderAction::OpenUrl(u) if u == "https://doi.org/10.1038/s41586-024-00001-x"
            )),
            "clicking Open Paper must emit ReaderAction::OpenUrl for paper DOI, got {click_actions:?}"
        );

        // Moving directly off the Open Paper button outside the card must emit SetLocked(false)
        // BEFORE PointerInside(false) so the reader schedules hover-close cleanly.
        let outside_pos = pos2(12.0, 12.0);
        assert!(!card_rect.expand(4.0).contains(outside_pos));
        let (leave_events, _, _) =
            run_frame(&mut state, vec![egui::Event::PointerMoved(outside_pos)]);
        let unlock_idx = leave_events
            .iter()
            .position(|e| matches!(e, HoverCardEvent::SetLocked(false)))
            .expect("leaving card must emit SetLocked(false)");
        let leave_idx = leave_events
            .iter()
            .position(|e| matches!(e, HoverCardEvent::PointerInside(false)))
            .expect("leaving card must emit PointerInside(false)");
        assert!(
            unlock_idx < leave_idx,
            "SetLocked(false) must precede PointerInside(false), got {leave_events:?}"
        );
    }
}
