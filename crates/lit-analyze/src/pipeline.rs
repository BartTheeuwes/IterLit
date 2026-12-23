use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};

use anyhow::{Context, Result, anyhow};
use image::{Rgb, RgbImage};
use lit_core::models::{
    ANALYSIS_VERSION, AcronymEntry, AnalysisProgressEvent, CitationEntry, CitationMention,
    FigureData, FigureMention, PageSize, PanelData, PaperAnalysis, SupplementSummary,
};
use lit_pdf::{PdfEngine, PdfObjectKind, RawPageData};
use once_cell::sync::Lazy;
use regex::Regex;
use tracing::{info, warn};

use crate::acronyms::extract_acronyms;
use crate::citations::extract_citations;
use crate::figures::{
    DetectedFigure, detect_figures_with_renderer, parse_caption_panels,
};
use crate::neural_panels::{
    LabelCandidate, detect_vector_labels, get_neural_models, segment_figure_offline,
    select_best_label_set,
};
use crate::ocr::load_default_ocr;
use crate::panel_verifier::{VerificationReport, rgb_to_gray_luma};
use crate::references::{
    extract_figure_mentions, link_mentions_and_figures, merge_body_panels_into_figures,
};
use crate::text_layout::{
    InputObject, InputPage, InputWord, extract_local_metadata, extract_page_blocks,
    merge_body_paragraphs, norm_rect, page_needs_normalization,
};
use crate::vlm_optional::{DEFAULT_OPENAI_VISION_MODEL, refine_panels_closed_loop};

/// Configuration options for the progressive PDF analysis pipeline.
#[derive(Debug, Clone)]
pub struct AnalyzeOptions {
    pub models_dir: PathBuf,
    pub is_supplement: bool,
    pub parent_paper_id: Option<String>,
    pub hide_preprint_banners: bool,
    pub auto_ai_refine: bool,
    pub openai_api_key: String,
}

impl Default for AnalyzeOptions {
    fn default() -> Self {
        Self {
            models_dir: PathBuf::from("data").join("models"),
            is_supplement: false,
            parent_paper_id: None,
            hide_preprint_banners: true,
            auto_ai_refine: false,
            openai_api_key: String::new(),
        }
    }
}

/// Convert `lit_pdf::RawPageData` into the layout analyzer's `InputPage`.
pub fn raw_page_to_input_page(raw: &RawPageData) -> InputPage {
    InputPage {
        page: raw.page,
        width: raw.width,
        height: raw.height,
        words: raw
            .words
            .iter()
            .map(|w| InputWord {
                text: w.text.clone(),
                bbox: w.bbox,
                char_x: w.char_x.clone(),
                font_size: w.font_size,
                font_name: w.font_name.clone(),
                is_bold: w.is_bold,
                is_italic: w.is_italic,
                line_idx: w.line_idx,
            })
            .collect(),
        objects: raw
            .objects
            .iter()
            .map(|o| InputObject {
                is_image: matches!(o.kind, PdfObjectKind::Image),
                bbox: o.bbox,
            })
            .collect(),
        links: raw.links.clone(),
    }
}

static SUPP_FILENAME_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)(?P<ext>extended[_\-\s]*data[_\-\s]*)?(?:supp(?:lement(?:al|ary)?)?[_\-\s]*)?(?:fig(?:ure)?[_\-\s]*s?|s[_\-\s]*fig(?:ure)?[_\-\s]*)(?P<num>\d+)",
    )
    .unwrap()
});

#[inline]
fn round5(v: f32) -> f32 {
    (v * 100_000.0).round() / 100_000.0
}

fn choose_figure_workers(total_figs: usize) -> usize {
    if total_figs <= 1 {
        return 1;
    }
    if let Ok(raw) = std::env::var("LITREADER_FIG_WORKERS") {
        if let Ok(n) = raw.trim().parse::<usize>() {
            return n.clamp(1, total_figs.min(6));
        }
    }
    let cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    let base = if cpus <= 3 {
        1
    } else if cpus <= 7 {
        2
    } else {
        3
    };
    total_figs.min(base)
}

/// Detect L-shaped wrapped caption arms inside `cap_bbox` so inset caption columns can be
/// masked pure white on the figure crop before neural YOLO / OCR / verification.
fn decompose_l_shaped_caption_arms(page: &InputPage, cap_bbox: [f32; 4]) -> Vec<[f32; 4]> {
    let cw = cap_bbox[2] - cap_bbox[0];
    let ch = cap_bbox[3] - cap_bbox[1];
    if cw < 0.55 || ch < 0.12 {
        return vec![cap_bbox];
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
        return vec![cap_bbox];
    }
    let wide_rect = [
        wide_lines.iter().map(|r| r[0]).fold(f32::INFINITY, f32::min),
        wide_lines.iter().map(|r| r[1]).fold(f32::INFINITY, f32::min),
        wide_lines
            .iter()
            .map(|r| r[2])
            .fold(f32::NEG_INFINITY, f32::max),
        wide_lines
            .iter()
            .map(|r| r[3])
            .fold(f32::NEG_INFINITY, f32::max),
    ];

    for side_lines in [&side_right, &side_left] {
        let above_side: Vec<[f32; 4]> = side_lines
            .iter()
            .copied()
            .filter(|r| r[3] <= wide_rect[1] + 0.008)
            .collect();
        if above_side.len() < 4 {
            continue;
        }
        let side_rect = [
            above_side.iter().map(|r| r[0]).fold(f32::INFINITY, f32::min),
            above_side.iter().map(|r| r[1]).fold(f32::INFINITY, f32::min),
            above_side
                .iter()
                .map(|r| r[2])
                .fold(f32::NEG_INFINITY, f32::max),
            above_side
                .iter()
                .map(|r| r[3])
                .fold(f32::NEG_INFINITY, f32::max),
        ];
        if (side_rect[3] - side_rect[1]) >= 0.06 {
            return vec![wide_rect, side_rect];
        }
    }

    vec![cap_bbox]
}

/// Mask inset L-shaped caption arms pure white on `fig_rgb` and return their figure-relative rects.
fn mask_inset_caption_arms(
    fig_rgb: &mut RgbImage,
    page: &InputPage,
    fig_bbox: [f32; 4],
    fig_page: usize,
    caption_page: usize,
    caption_bbox: Option<[f32; 4]>,
) -> Vec<[f32; 4]> {
    let mut inset_cap_rels = Vec::new();
    if caption_page != fig_page {
        return inset_cap_rels;
    }
    let Some(cap_bb) = caption_bbox else {
        return inset_cap_rels;
    };
    if (cap_bb[2] - cap_bb[0]) <= 1e-4 || (cap_bb[3] - cap_bb[1]) <= 1e-4 {
        return inset_cap_rels;
    }

    let [fx0, fy0, fx1, fy1] = fig_bbox;
    let fw_fig = (fx1 - fx0).max(1e-5);
    let fh_fig = (fy1 - fy0).max(1e-5);
    let fig_a = (fw_fig * fh_fig).max(1e-7);
    let iw_f = fig_rgb.width() as i32;
    let ih_f = fig_rgb.height() as i32;

    let cap_arms = decompose_l_shaped_caption_arms(page, cap_bb);
    for cb in cap_arms {
        let ix0 = cb[0].max(fx0);
        let iy0 = cb[1].max(fy0);
        let ix1 = cb[2].min(fx1);
        let iy1 = cb[3].min(fy1);
        let inter_a = (ix1 - ix0).max(0.0) * (iy1 - iy0).max(0.0);
        let cap_a = ((cb[2] - cb[0]) * (cb[3] - cb[1])).max(1e-7);
        if cap_a > 1e-4 && (inter_a / cap_a) >= 0.55 && (inter_a / fig_a) <= 0.40 {
            let rc0 = ((ix0 - fx0) / fw_fig).max(0.0);
            let rt0 = ((iy0 - fy0) / fh_fig).max(0.0);
            let rc1 = ((ix1 - fx0) / fw_fig).min(1.0);
            let rt1 = ((iy1 - fy0) / fh_fig).min(1.0);
            inset_cap_rels.push([rc0, rt0, rc1, rt1]);

            let px0 = ((rc0 * iw_f as f32) as i32 - 2).max(0) as u32;
            let py0 = ((rt0 * ih_f as f32) as i32 - 2).max(0) as u32;
            let px1 = ((rc1 * iw_f as f32) as i32 + 2).min(iw_f) as u32;
            let py1 = ((rt1 * ih_f as f32) as i32 + 2).min(ih_f) as u32;
            for y in py0..py1 {
                for x in px0..px1 {
                    fig_rgb.put_pixel(x, y, Rgb([255, 255, 255]));
                }
            }
        }
    }

    inset_cap_rels
}

struct PreparedFigureJob {
    idx: usize,
    fig: DetectedFigure,
    fig_rgb: RgbImage,
    vec_cands: Vec<LabelCandidate>,
    vec_selected: HashMap<String, LabelCandidate>,
    inset_cap_rels: Vec<[f32; 4]>,
}

fn prepare_figure_job(
    idx: usize,
    mut df: DetectedFigure,
    pdf_engine: &PdfEngine,
    pdf_path: &Path,
    page: &InputPage,
    hide_banners: bool,
    render_dpi: f32,
) -> Option<PreparedFigureJob> {
    let [fx0, fy0, fx1, fy1] = df.bbox;
    if (fx1 - fx0) * page.width < 15.0 || (fy1 - fy0) * page.height < 15.0 {
        return None;
    }

    let (cw, ch, rgb_bytes) = pdf_engine
        .render_crop_rgb_sync(pdf_path, df.page, df.bbox, render_dpi, hide_banners)
        .ok()?;
    let mut fig_rgb = RgbImage::from_raw(cw, ch, rgb_bytes)?;

    let cap_bb = if (df.caption_bbox[2] - df.caption_bbox[0]) > 1e-4 {
        Some(df.caption_bbox)
    } else {
        None
    };
    let inset_cap_rels = mask_inset_caption_arms(
        &mut fig_rgb,
        page,
        df.bbox,
        df.page,
        df.caption_page,
        cap_bb,
    );

    let mut expected_set: HashSet<String> = df
        .expected_panels
        .iter()
        .map(|p| p.to_ascii_lowercase())
        .collect();
    let expected_is_upper: Option<bool> = if !df.expected_panels.is_empty() {
        let up = df
            .expected_panels
            .iter()
            .filter(|p| p.chars().next().map_or(false, |c| c.is_ascii_uppercase()))
            .count();
        Some(up * 2 >= df.expected_panels.len())
    } else {
        None
    };

    let mut vec_cands = detect_vector_labels(
        page,
        df.bbox,
        df.page,
        df.caption_page,
        cap_bb,
        &expected_set,
        expected_is_upper,
    );

    if !inset_cap_rels.is_empty() {
        vec_cands.retain(|vc| {
            let vcx = 0.5 * (vc.x0 + vc.x1);
            let vcy = 0.5 * (vc.y0 + vc.y1);
            !inset_cap_rels.iter().any(|&[rc0, rt0, rc1, rt1]| {
                rc0 - 0.005 <= vcx && vcx <= rc1 + 0.005 && rt0 - 0.005 <= vcy && vcy <= rt1 + 0.005
            })
        });
    }

    // Guard against 1 stray vector glyph inside a raster figure
    let distinct_vec: HashSet<&str> = vec_cands.iter().map(|c| c.norm_label.as_str()).collect();
    if expected_set.len() >= 3 && distinct_vec.len() < 2 {
        vec_cands.clear();
    }

    let vec_selected = select_best_label_set(&vec_cands, &df.expected_panels);

    // Preserve high-confidence sibling-font vector extras
    if !vec_selected.is_empty() && !df.expected_panels.is_empty() {
        let mut keys: Vec<&String> = vec_selected.keys().collect();
        keys.sort();
        for nl in keys {
            let vc = &vec_selected[nl];
            if !expected_set.contains(nl) && vc.method == "vector" && vc.score >= 6.0 {
                df.expected_panels.push(vc.label.clone());
                expected_set.insert(nl.clone());
            }
        }
    }

    Some(PreparedFigureJob {
        idx,
        fig: df,
        fig_rgb,
        vec_cands,
        vec_selected,
        inset_cap_rels,
    })
}

/// Run the full progressive local CPU PDF analysis pipeline with immediate Stage 1 references/acronyms,
/// Stage 2 figure discovery, and Stage 3 bounded-RAM parallel panel segmentation streaming 1 figure at a time.
pub fn analyze_pdf_progressive<F>(
    pdf_engine: &PdfEngine,
    pdf_path: &Path,
    paper_id: &str,
    opts: &AnalyzeOptions,
    mut on_progress: F,
) -> Result<PaperAnalysis>
where
    F: FnMut(&PaperAnalysis, &AnalysisProgressEvent),
{
    let filename = pdf_path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "paper.pdf".to_string());

    let (doc_meta, raw_pages) = pdf_engine
        .extract_all_pages_data(pdf_path, opts.hide_preprint_banners)
        .with_context(|| format!("extract_all_pages_data failed for {}", pdf_path.display()))?;

    let input_pages: Vec<InputPage> = raw_pages.iter().map(raw_page_to_input_page).collect();
    let page_count = doc_meta.page_count.max(input_pages.len());
    let page_sizes: Vec<PageSize> = if doc_meta.page_sizes.len() == page_count {
        doc_meta.page_sizes.clone()
    } else {
        input_pages
            .iter()
            .map(|p| PageSize {
                page: p.page,
                width: (p.width * 100.0).round() / 100.0,
                height: (p.height * 100.0).round() / 100.0,
            })
            .collect()
    };

    let (mut blocks_by_page, median_body_size) = extract_page_blocks(&input_pages);
    let (title, authors, doi) = extract_local_metadata(
        &input_pages,
        &doc_meta.title,
        &doc_meta.author,
        &doc_meta.xmp_xml,
        &filename,
    );

    let make_snapshot = |figs: &[FigureData],
                         mentions: &[FigureMention],
                         acronyms: &[AcronymEntry],
                         citations: &[CitationEntry],
                         citation_mentions: &[CitationMention]|
     -> PaperAnalysis {
        PaperAnalysis {
            paper_id: paper_id.to_string(),
            filename: filename.clone(),
            title: title.clone(),
            authors: authors.clone(),
            doi: doi.clone(),
            page_count,
            page_sizes: page_sizes.clone(),
            is_supplement: opts.is_supplement,
            parent_paper_id: opts.parent_paper_id.clone(),
            analysis_version: ANALYSIS_VERSION.to_string(),
            figures: figs.to_vec(),
            mentions: mentions.to_vec(),
            acronyms: acronyms.to_vec(),
            citations: citations.to_vec(),
            citation_mentions: citation_mentions.to_vec(),
            supplements: Vec::new(),
        }
    };

    // =========================================================================
    // Stage 1 (`text_annotations`): Emit references & abbreviations IMMEDIATELY
    // =========================================================================
    {
        let early_acronyms = extract_acronyms(&blocks_by_page);
        let (early_citations, early_citation_mentions) = extract_citations(&blocks_by_page);
        let mut parts: Vec<String> = Vec::new();
        if !early_citations.is_empty() {
            parts.push(format!("{} references", early_citations.len()));
        }
        if !early_acronyms.is_empty() {
            parts.push(format!("{} abbreviations", early_acronyms.len()));
        }
        let msg = if !parts.is_empty() {
            format!("Loaded {} — locating figures…", parts.join(" & "))
        } else {
            "Extracted document text — locating figures…".to_string()
        };
        let snap = make_snapshot(
            &[],
            &[],
            &early_acronyms,
            &early_citations,
            &early_citation_mentions,
        );
        let ev = AnalysisProgressEvent {
            stage: "text_annotations".to_string(),
            completed_figures: 0,
            total_figures: 0,
            figure_id: None,
            figure_label: None,
            message: msg,
        };
        on_progress(&snap, &ev);
    }

    // =========================================================================
    // Stage 2 (`figures_detected`): Detect figures, merge paragraphs, refresh refs/acronyms
    // =========================================================================
    let render_crop = |pnum: usize, bbox: [f32; 4], dpi: f32| -> Option<(u32, u32, Vec<u8>)> {
        pdf_engine
            .render_crop_rgb_sync(pdf_path, pnum, bbox, dpi, opts.hide_preprint_banners)
            .ok()
    };
    let mut detected_figs = detect_figures_with_renderer(
        &input_pages,
        &mut blocks_by_page,
        median_body_size,
        opts.is_supplement,
        Some(&render_crop),
    );

    // Fallback for standalone 1-3 page supplementary figure PDFs without an embedded caption
    if opts.is_supplement && detected_figs.is_empty() && (1..=3).contains(&page_count) {
        let stem = pdf_path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        if let Some(caps) = SUPP_FILENAME_RE.captures(&stem) {
            let num = caps.name("num").map(|m| m.as_str()).unwrap_or("1").to_string();
            let is_ext = caps.name("ext").is_some();
            let f_kind = if is_ext { "extended" } else { "supplementary" }.to_string();
            let f_id = if is_ext {
                format!("ext_fig_{num}")
            } else {
                format!("supp_fig_{num}")
            };
            let f_label = if is_ext {
                format!("Extended Data Fig. {num}")
            } else {
                format!("Supplementary Fig. {num}")
            };

            let bbox = match pdf_engine.render_crop_rgb_sync(
                pdf_path,
                1,
                [0.0, 0.0, 1.0, 1.0],
                96.0,
                opts.hide_preprint_banners,
            ) {
                Ok((w, h, rgb_bytes)) if w > 0 && h > 0 => {
                    let mut x_min = w;
                    let mut y_min = h;
                    let mut x_max = 0u32;
                    let mut y_max = 0u32;
                    let mut cnt = 0usize;
                    for y in 0..h {
                        for x in 0..w {
                            let idx = ((y * w + x) as usize) * 3;
                            if idx + 2 < rgb_bytes.len() {
                                let g = rgb_to_gray_luma(
                                    rgb_bytes[idx],
                                    rgb_bytes[idx + 1],
                                    rgb_bytes[idx + 2],
                                );
                                if g < 245 {
                                    x_min = x_min.min(x);
                                    y_min = y_min.min(y);
                                    x_max = x_max.max(x);
                                    y_max = y_max.max(y);
                                    cnt += 1;
                                }
                            }
                        }
                    }
                    if cnt > 100 && x_max > x_min && y_max > y_min {
                        [
                            round5((x_min as f32 / w as f32 - 0.01).max(0.0)),
                            round5((y_min as f32 / h as f32 - 0.01).max(0.0)),
                            round5((x_max as f32 / w as f32 + 0.01).min(1.0)),
                            round5((y_max as f32 / h as f32 + 0.01).min(1.0)),
                        ]
                    } else {
                        [0.03, 0.03, 0.97, 0.97]
                    }
                }
                _ => [0.03, 0.03, 0.97, 0.97],
            };

            detected_figs.push(DetectedFigure {
                id: f_id,
                kind: f_kind,
                number: num,
                label: f_label.clone(),
                page: 1,
                caption_page: 1,
                bbox,
                caption_bbox: [0.0, 0.0, 0.0, 0.0],
                title: f_label,
                caption: String::new(),
                expected_panels: Vec::new(),
                subcaptions: BTreeMap::new(),
            });
        }
    }

    merge_body_paragraphs(&mut blocks_by_page);
    let mut mentions = extract_figure_mentions(&blocks_by_page);
    merge_body_panels_into_figures(&mut detected_figs, &mentions);
    let acronyms = extract_acronyms(&blocks_by_page);
    let (citations, citation_mentions) = extract_citations(&blocks_by_page);

    let total_figs = detected_figs.len();
    {
        let snap = make_snapshot(&[], &[], &acronyms, &citations, &citation_mentions);
        let msg = if total_figs > 0 {
            format!("Found {total_figs} figure(s) — analyzing panels…")
        } else {
            "Loaded references & abbreviations…".to_string()
        };
        let ev = AnalysisProgressEvent {
            stage: "figures_detected".to_string(),
            completed_figures: 0,
            total_figures: total_figs,
            figure_id: None,
            figure_label: None,
            message: msg,
        };
        on_progress(&snap, &ev);
    }

    // =========================================================================
    // Stage 3 (`panel`, bounded concurrency, streaming 1 figure at a time)
    // =========================================================================
    let models = get_neural_models(&opts.models_dir);
    let ocr = load_default_ocr(&opts.models_dir);
    let fig_workers = choose_figure_workers(total_figs);
    if fig_workers > 1 {
        models.warmup();
    }

    let can_auto_ai =
        opts.auto_ai_refine && !opts.is_supplement && !opts.openai_api_key.trim().is_empty();
    let openai_key = opts.openai_api_key.trim().to_string();

    let mut completed_by_idx: BTreeMap<usize, FigureData> = BTreeMap::new();
    let mut pending_ai: Vec<(usize, DetectedFigure, RgbImage, Vec<LabelCandidate>)> = Vec::new();

    let build_figure_data = |df: &DetectedFigure,
                             panels: Vec<PanelData>,
                             report: Option<&VerificationReport>|
     -> (FigureData, bool) {
        let needs_refine = report
            .map(|r| !r.passed && df.expected_panels.len() >= 2)
            .unwrap_or(false);
        let refine_issues = if needs_refine {
            report.map(|r| r.issues.clone()).unwrap_or_default()
        } else {
            Vec::new()
        };
        let suspect_panels = if needs_refine {
            report.map(|r| r.suspect_panels.clone()).unwrap_or_default()
        } else {
            Vec::new()
        };
        let ps = page_sizes
            .get(df.page.saturating_sub(1))
            .cloned()
            .unwrap_or(PageSize {
                page: df.page,
                width: 612.0,
                height: 792.0,
            });
        let cap_bbox_opt = if (df.caption_bbox[2] - df.caption_bbox[0]) > 1e-4 {
            Some(df.caption_bbox)
        } else {
            None
        };
        (
            FigureData {
                id: df.id.clone(),
                kind: df.kind.clone(),
                number: df.number.clone(),
                label: df.label.clone(),
                source_paper_id: paper_id.to_string(),
                source_is_supplement: opts.is_supplement,
                page: df.page,
                caption_page: df.caption_page,
                bbox: df.bbox,
                caption_bbox: cap_bbox_opt,
                page_width: ps.width,
                page_height: ps.height,
                title: df.title.clone(),
                caption: df.caption.clone(),
                expected_panels: df.expected_panels.clone(),
                needs_ai_refine: needs_refine,
                refine_issues,
                suspect_panels,
                panels,
                mention_ids: Vec::new(),
            },
            needs_refine,
        )
    };

    struct SegResult {
        idx: usize,
        fig: DetectedFigure,
        panels: Vec<PanelData>,
        report: Option<VerificationReport>,
        ai_payload: Option<(RgbImage, Vec<LabelCandidate>)>,
    }

    if total_figs > 0 {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(fig_workers)
            .thread_name(|i| format!("lit-fig-{i}"))
            .build()
            .context("Failed to build rayon figure segmentation pool")?;

        let (tx, rx) = mpsc::channel::<SegResult>();
        let mut next_idx = 0usize;
        let mut in_flight = 0usize;

        while next_idx < total_figs || in_flight > 0 {
            // Keep at most `fig_workers` crops prepared & actively segmenting (bounded RAM!)
            while next_idx < total_figs && in_flight < fig_workers {
                let idx = next_idx;
                next_idx += 1;
                let df = detected_figs[idx].clone();
                let page_opt = input_pages.get(df.page.saturating_sub(1));
                let prepared = page_opt.and_then(|page| {
                    prepare_figure_job(
                        idx,
                        df.clone(),
                        pdf_engine,
                        pdf_path,
                        page,
                        opts.hide_preprint_banners,
                        150.0,
                    )
                });

                match prepared {
                    None => {
                        let (fig_obj, _) = build_figure_data(&df, Vec::new(), None);
                        completed_by_idx.insert(idx, fig_obj);
                        let mut ordered: Vec<FigureData> =
                            completed_by_idx.values().cloned().collect();
                        link_mentions_and_figures(&mut ordered, &[], &mut mentions);
                        let resolved: Vec<FigureMention> = mentions
                            .iter()
                            .filter(|m| m.resolved_figure_id.is_some())
                            .cloned()
                            .collect();
                        let snap = make_snapshot(
                            &ordered,
                            &resolved,
                            &acronyms,
                            &citations,
                            &citation_mentions,
                        );
                        let ev = AnalysisProgressEvent {
                            stage: "panel".to_string(),
                            completed_figures: completed_by_idx.len(),
                            total_figures: total_figs,
                            figure_id: Some(df.id.clone()),
                            figure_label: Some(df.label.clone()),
                            message: format!(
                                "Finished {} ({}/{})…",
                                df.label,
                                completed_by_idx.len(),
                                total_figs
                            ),
                        };
                        on_progress(&snap, &ev);
                    }
                    Some(job) => {
                        in_flight += 1;
                        let models_c = Arc::clone(&models);
                        let ocr_c = Arc::clone(&ocr);
                        let tx_c = tx.clone();
                        let keep_for_ai = can_auto_ai;
                        pool.spawn(move || {
                            let subcaps: HashMap<String, String> = job
                                .fig
                                .subcaptions
                                .iter()
                                .map(|(k, v)| (k.clone(), v.clone()))
                                .collect();
                            let (panels, report) = segment_figure_offline(
                                &models_c,
                                ocr_c.as_ref(),
                                &job.fig_rgb,
                                &job.fig.id,
                                job.fig.bbox,
                                &job.fig.caption,
                                &job.fig.expected_panels,
                                &subcaps,
                                &job.vec_cands,
                                &job.vec_selected,
                                &job.inset_cap_rels,
                            );
                            let needs_ai = keep_for_ai
                                && !report.passed
                                && job.fig.expected_panels.len() >= 2;
                            let ai_payload = if needs_ai {
                                Some((job.fig_rgb, job.vec_cands))
                            } else {
                                None
                            };
                            let _ = tx_c.send(SegResult {
                                idx: job.idx,
                                fig: job.fig,
                                panels,
                                report: Some(report),
                                ai_payload,
                            });
                        });
                    }
                }
            }

            if in_flight == 0 {
                break;
            }

            if let Ok(res) = rx.recv() {
                in_flight -= 1;
                let (fig_obj, needs_refine) =
                    build_figure_data(&res.fig, res.panels, res.report.as_ref());
                completed_by_idx.insert(res.idx, fig_obj);

                if needs_refine {
                    if let Some((rgb, vec_cands)) = res.ai_payload {
                        pending_ai.push((res.idx, res.fig.clone(), rgb, vec_cands));
                    }
                }

                let mut ordered: Vec<FigureData> = completed_by_idx.values().cloned().collect();
                link_mentions_and_figures(&mut ordered, &[], &mut mentions);
                let resolved: Vec<FigureMention> = mentions
                    .iter()
                    .filter(|m| m.resolved_figure_id.is_some())
                    .cloned()
                    .collect();
                let snap = make_snapshot(
                    &ordered,
                    &resolved,
                    &acronyms,
                    &citations,
                    &citation_mentions,
                );
                let ev = AnalysisProgressEvent {
                    stage: "panel".to_string(),
                    completed_figures: completed_by_idx.len(),
                    total_figures: total_figs,
                    figure_id: Some(res.fig.id.clone()),
                    figure_label: Some(res.fig.label.clone()),
                    message: format!(
                        "Finished {} ({}/{})…",
                        res.fig.label,
                        completed_by_idx.len(),
                        total_figs
                    ),
                };
                on_progress(&snap, &ev);
            } else {
                break;
            }
        }
    }

    // Optional automatic closed-loop OpenAI Vision refinement for verifier-flagged figures
    if can_auto_ai && !pending_ai.is_empty() {
        for (idx_ai, df_ai, rgb, vec_cands) in pending_ai {
            let Some(existing) = completed_by_idx.get(&idx_ai).cloned() else {
                continue;
            };
            let subcap_map: HashMap<String, String> = df_ai
                .subcaptions
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            let mention_map: HashMap<String, Vec<String>> = existing
                .panels
                .iter()
                .map(|p| (p.norm_label.clone(), p.mention_ids.clone()))
                .collect();

            let (refined_opt, meta) = refine_panels_closed_loop(
                &openai_key,
                &models,
                ocr.as_ref(),
                &rgb,
                &df_ai.id,
                df_ai.bbox,
                &df_ai.caption,
                &df_ai.expected_panels,
                &existing.panels,
                &vec_cands,
                &subcap_map,
                &mention_map,
                DEFAULT_OPENAI_VISION_MODEL,
                true,
            );

            if let Some(refined_panels) = refined_opt {
                if let Some(entry) = completed_by_idx.get_mut(&idx_ai) {
                    entry.panels = refined_panels;
                    entry.needs_ai_refine = false;
                    entry.refine_issues.clear();
                    entry.suspect_panels.clear();
                }
                let mut ordered: Vec<FigureData> = completed_by_idx.values().cloned().collect();
                link_mentions_and_figures(&mut ordered, &[], &mut mentions);
                let resolved: Vec<FigureMention> = mentions
                    .iter()
                    .filter(|m| m.resolved_figure_id.is_some())
                    .cloned()
                    .collect();
                let snap = make_snapshot(
                    &ordered,
                    &resolved,
                    &acronyms,
                    &citations,
                    &citation_mentions,
                );
                let ev = AnalysisProgressEvent {
                    stage: "ai_refined".to_string(),
                    completed_figures: completed_by_idx.len(),
                    total_figures: total_figs,
                    figure_id: Some(df_ai.id.clone()),
                    figure_label: Some(df_ai.label.clone()),
                    message: format!(
                        "AI refined {} ({}/{})",
                        df_ai.label,
                        completed_by_idx.len(),
                        total_figs
                    ),
                };
                on_progress(&snap, &ev);
            } else if let Some(err) = meta.error {
                warn!(figure_id = %df_ai.id, "Auto AI refine skipped/failed: {err}");
            }
        }
    }

    let mut figures: Vec<FigureData> = completed_by_idx.into_values().collect();
    link_mentions_and_figures(&mut figures, &[], &mut mentions);

    let final_analysis = make_snapshot(
        &figures,
        &mentions,
        &acronyms,
        &citations,
        &citation_mentions,
    );
    let done_ev = AnalysisProgressEvent {
        stage: "done".to_string(),
        completed_figures: figures.len(),
        total_figures: total_figs,
        figure_id: None,
        figure_label: None,
        message: format!(
            "Analysis complete: {} figure(s), {} mention(s), {} citation(s)",
            figures.len(),
            mentions.len(),
            citations.len()
        ),
    };
    on_progress(&final_analysis, &done_ev);
    info!(
        paper_id,
        figures = figures.len(),
        mentions = mentions.len(),
        acronyms = acronyms.len(),
        citations = citations.len(),
        "Completed progressive PDF analysis"
    );

    Ok(final_analysis)
}

/// Re-segment a single figure after a user redraws or adjusts its bounding box.
pub fn resegment_single_figure(
    pdf_engine: &PdfEngine,
    pdf_path: &Path,
    fig: &FigureData,
    new_bbox: [f32; 4],
    models_dir: &Path,
    hide_banners: bool,
) -> Result<(Vec<PanelData>, VerificationReport)> {
    let raw_page = pdf_engine
        .extract_page_data(pdf_path, fig.page, hide_banners)
        .with_context(|| format!("extract_page_data page {} failed", fig.page))?;
    let input_page = raw_page_to_input_page(&raw_page);

    let (cw, ch, rgb_bytes) = pdf_engine
        .render_crop_rgb_sync(pdf_path, fig.page, new_bbox, 150.0, hide_banners)
        .with_context(|| format!("render_crop_rgb_sync page {} failed", fig.page))?;
    let mut fig_rgb = RgbImage::from_raw(cw, ch, rgb_bytes)
        .ok_or_else(|| anyhow!("Invalid RGB crop buffer dimensions {cw}x{ch}"))?;

    let (_, cap_expected, parsed_subcaps) = parse_caption_panels(&fig.caption);
    let mut expected_panels = fig.expected_panels.clone();
    let mut seen: HashSet<String> = expected_panels
        .iter()
        .map(|e| e.to_ascii_lowercase())
        .collect();
    for ce in cap_expected {
        if seen.insert(ce.to_ascii_lowercase()) {
            expected_panels.push(ce);
        }
    }

    let mut subcaptions: HashMap<String, String> = parsed_subcaps.into_iter().collect();
    let mut old_mentions: HashMap<String, Vec<String>> = HashMap::new();
    for p in &fig.panels {
        if !p.subcaption.is_empty() {
            subcaptions.insert(p.norm_label.clone(), p.subcaption.clone());
        }
        if !p.mention_ids.is_empty() {
            old_mentions.insert(p.norm_label.clone(), p.mention_ids.clone());
        }
    }

    let inset_cap_rels = mask_inset_caption_arms(
        &mut fig_rgb,
        &input_page,
        new_bbox,
        fig.page,
        fig.caption_page,
        fig.caption_bbox,
    );

    let expected_set: HashSet<String> = expected_panels
        .iter()
        .map(|p| p.to_ascii_lowercase())
        .collect();
    let expected_is_upper: Option<bool> = if !expected_panels.is_empty() {
        let up = expected_panels
            .iter()
            .filter(|p| p.chars().next().map_or(false, |c| c.is_ascii_uppercase()))
            .count();
        Some(up * 2 >= expected_panels.len())
    } else {
        None
    };

    let mut vec_cands = detect_vector_labels(
        &input_page,
        new_bbox,
        fig.page,
        fig.caption_page,
        fig.caption_bbox,
        &expected_set,
        expected_is_upper,
    );
    if !inset_cap_rels.is_empty() {
        vec_cands.retain(|vc| {
            let vcx = 0.5 * (vc.x0 + vc.x1);
            let vcy = 0.5 * (vc.y0 + vc.y1);
            !inset_cap_rels.iter().any(|&[rc0, rt0, rc1, rt1]| {
                rc0 - 0.005 <= vcx && vcx <= rc1 + 0.005 && rt0 - 0.005 <= vcy && vcy <= rt1 + 0.005
            })
        });
    }
    let distinct_vec: HashSet<&str> = vec_cands.iter().map(|c| c.norm_label.as_str()).collect();
    if expected_set.len() >= 3 && distinct_vec.len() < 2 {
        vec_cands.clear();
    }
    let vec_selected = select_best_label_set(&vec_cands, &expected_panels);

    let models = get_neural_models(models_dir);
    let ocr = load_default_ocr(models_dir);

    let (mut panels, report) = segment_figure_offline(
        &models,
        ocr.as_ref(),
        &fig_rgb,
        &fig.id,
        new_bbox,
        &fig.caption,
        &expected_panels,
        &subcaptions,
        &vec_cands,
        &vec_selected,
        &inset_cap_rels,
    );

    for p in &mut panels {
        if let Some(mids) = old_mentions.get(&p.norm_label) {
            p.mention_ids = mids.clone();
        }
    }

    Ok((panels, report))
}

/// Merge linked supplementary PDFs' figures into `main` and re-run bidirectional mention linking
/// so in-text mentions like "Supplementary Fig. 2a" resolve directly to attached supplements.
pub fn attach_supplements_to_analysis(
    main: &PaperAnalysis,
    supps: &[PaperAnalysis],
) -> PaperAnalysis {
    let mut supp_summaries: Vec<SupplementSummary> = Vec::with_capacity(supps.len());
    let mut all_supp_figs: Vec<FigureData> = Vec::new();

    for sa in supps {
        let mut cloned_figs: Vec<FigureData> = sa.figures.clone();
        for cf in &mut cloned_figs {
            cf.source_paper_id = sa.paper_id.clone();
            cf.source_is_supplement = true;
        }
        all_supp_figs.extend(cloned_figs.iter().cloned());
        supp_summaries.push(SupplementSummary {
            paper_id: sa.paper_id.clone(),
            filename: sa.filename.clone(),
            title: sa.title.clone(),
            page_count: sa.page_count,
            figure_count: cloned_figs.len(),
            figures: cloned_figs,
        });
    }

    let mut merged = main.clone();
    merged.supplements = supp_summaries;
    link_mentions_and_figures(&mut merged.figures, &all_supp_figs, &mut merged.mentions);
    merged
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::figures::detect_figures;

    #[test]
    fn attach_supplements_links_supp_figure_mentions() {
        let mut main = PaperAnalysis {
            paper_id: "main_1".into(),
            filename: "main.pdf".into(),
            mentions: vec![FigureMention {
                id: "m1".into(),
                page: 2,
                raw_text: "Supplementary Fig. 1a".into(),
                figure_id: "supp_fig_1".into(),
                figure_kind: "supplementary".into(),
                figure_number: "1".into(),
                panel_labels: vec!["a".into()],
                ..Default::default()
            }],
            ..Default::default()
        };
        main.figures = Vec::new();

        let supp = PaperAnalysis {
            paper_id: "supp_1".into(),
            filename: "supp.pdf".into(),
            title: "Supplemental Material".into(),
            page_count: 5,
            figures: vec![FigureData {
                id: "supp_fig_1".into(),
                kind: "supplementary".into(),
                number: "1".into(),
                label: "Supplementary Fig. 1".into(),
                page: 1,
                caption_page: 1,
                panels: vec![PanelData {
                    id: "supp_fig_1_a".into(),
                    label: "a".into(),
                    norm_label: "a".into(),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };

        let merged = attach_supplements_to_analysis(&main, &[supp]);
        assert_eq!(merged.supplements.len(), 1);
        assert_eq!(merged.supplements[0].figure_count, 1);
        assert_eq!(merged.mentions[0].resolved_paper_id.as_deref(), Some("supp_1"));
        assert_eq!(merged.mentions[0].resolved_figure_id.as_deref(), Some("supp_fig_1"));
    }

    #[test]
    fn live_resegment_cao_fig1_end_to_end() {
        let ws_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..");
        let pdf_path = ws_root
            .join("pdfs")
            .join("Cao_2019_The_single_cell_transcriptional_landscape_of.pdf");
        let models_dir = ws_root.join("data").join("models");
        let bin_dir = ws_root.join("bin");
        if !pdf_path.is_file() || !bin_dir.join("pdfium.dll").is_file() {
            return;
        }
        let pdf_engine = PdfEngine::new(Some(&bin_dir)).expect("init PdfEngine");
        let raw_p2 = pdf_engine
            .extract_page_data(&pdf_path, 2, true)
            .expect("extract page 2");
        let inp_pages = vec![raw_page_to_input_page(&raw_p2)];
        let (mut blocks, med_sz) = extract_page_blocks(&inp_pages);
        let det_figs = detect_figures(&inp_pages, &mut blocks, med_sz, false);
        let df1 = det_figs
            .into_iter()
            .find(|f| f.id == "fig_1")
            .expect("detect fig_1 on page 2");

        let fig1 = FigureData {
            id: df1.id,
            kind: df1.kind,
            number: df1.number,
            label: df1.label,
            page: df1.page,
            caption_page: df1.caption_page,
            bbox: df1.bbox,
            caption_bbox: Some(df1.caption_bbox),
            caption: df1.caption,
            expected_panels: df1.expected_panels,
            ..Default::default()
        };
        let (panels, report) =
            resegment_single_figure(&pdf_engine, &pdf_path, &fig1, fig1.bbox, &models_dir, true)
                .expect("resegment Fig. 1");
        assert_eq!(panels.len(), 3);
        assert!(report.passed, "unexpected issues: {:?}", report.issues);
    }

    #[test]
    #[ignore = "full 31-page Cao_2019 benchmark (slow in debug profile); run with -- --ignored"]
    fn live_progressive_analysis_on_real_pdf() {
        let ws_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..");
        let pdf_path = ws_root
            .join("pdfs")
            .join("Cao_2019_The_single_cell_transcriptional_landscape_of.pdf");
        let models_dir = ws_root.join("data").join("models");
        let bin_dir = ws_root.join("bin");
        if !pdf_path.is_file() || !bin_dir.join("pdfium.dll").is_file() {
            return;
        }

        let pdf_engine = PdfEngine::new(Some(&bin_dir)).expect("init PdfEngine");
        let opts = AnalyzeOptions {
            models_dir: models_dir.clone(),
            is_supplement: false,
            parent_paper_id: None,
            hide_preprint_banners: true,
            auto_ai_refine: false,
            openai_api_key: String::new(),
        };

        let mut stages: Vec<String> = Vec::new();
        let analysis = analyze_pdf_progressive(
            &pdf_engine,
            &pdf_path,
            "cao_2019_test",
            &opts,
            |_snap, ev| {
                stages.push(ev.stage.clone());
            },
        )
        .expect("progressive analysis must succeed on Cao_2019");

        println!(
            "Cao_2019 analyzed: {} figs, {} panels, {} mentions, {} acronyms, {} citations",
            analysis.figures.len(),
            analysis.figures.iter().map(|f| f.panels.len()).sum::<usize>(),
            analysis.mentions.len(),
            analysis.acronyms.len(),
            analysis.citations.len()
        );
        for f in &analysis.figures {
            let lbls: Vec<&str> = f.panels.iter().map(|p| p.label.as_str()).collect();
            println!(
                "  {} (p.{}) expected={:?} -> panels={:?} needs_ai={}",
                f.label, f.page, f.expected_panels, lbls, f.needs_ai_refine
            );
        }

        assert!(stages.first().map(|s| s.as_str()) == Some("text_annotations"));
        assert!(stages.iter().any(|s| s == "figures_detected"));
        assert!(stages.iter().any(|s| s == "panel"));
        assert!(stages.last().map(|s| s.as_str()) == Some("done"));
        assert!(analysis.figures.len() >= 4, "expected >=4 figures in Cao_2019");
        assert!(!analysis.mentions.is_empty());
        assert!(!analysis.citations.is_empty());

        // Also test resegment_single_figure on the first figure
        let f0 = &analysis.figures[0];
        let (re_panels, re_report) =
            resegment_single_figure(&pdf_engine, &pdf_path, f0, f0.bbox, &models_dir, true)
                .expect("resegment_single_figure must succeed");
        assert!(!re_panels.is_empty());
        println!(
            "  resegment {}: {} panels, passed={}, severity={}",
            f0.label,
            re_panels.len(),
            re_report.passed,
            re_report.severity_score
        );
    }
}
