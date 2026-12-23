use std::collections::{HashMap, HashSet};

use image::imageops::FilterType;
use image::{GrayImage, Luma, RgbImage};
use imageproc::region_labelling::{Connectivity, connected_components};
use lit_core::models::PanelData;
use serde::{Deserialize, Serialize};

use crate::neural_panels::{LabelCandidate, parse_single_panel_token};
use crate::ocr::PanelOcrEngine;

/// High-confidence physically printed panel letter detected inside a figure.
#[derive(Debug, Clone)]
pub struct PhysicalLetter {
    pub label: String,      // Original case, e.g. "A" or "e"
    pub norm_label: String, // Lowercase base letter
    pub cx: f32,            // Figure-relative center x (0..1)
    pub cy: f32,            // Figure-relative center y (0..1)
    pub bbox: [f32; 4],     // Figure-relative [x0, y0, x1, y1]
    pub score: f32,
    pub source: String, // "vector" | "caption_ocr"
    pub is_prime: bool,
}

/// Model-independent physical & semantic verification report for a figure's panel boxes.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct VerificationReport {
    pub passed: bool,
    pub severity_score: f32,
    pub issues: Vec<String>,
    pub missing_expected: Vec<String>,
    pub suspect_panels: Vec<String>,
    pub letter_violations: Vec<String>,
    pub swallowed_letters: Vec<String>,
    pub deep_nestings: Vec<String>,
    pub ink_coverage: f32,
    pub order_guess_count: usize,
}

#[inline]
fn area(b: [f32; 4]) -> f32 {
    (b[2] - b[0]).max(0.0) * (b[3] - b[1]).max(0.0)
}

#[inline]
fn containment(inner: [f32; 4], outer: [f32; 4]) -> f32 {
    let ix0 = inner[0].max(outer[0]);
    let iy0 = inner[1].max(outer[1]);
    let ix1 = inner[2].min(outer[2]);
    let iy1 = inner[3].min(outer[3]);
    let inter = (ix1 - ix0).max(0.0) * (iy1 - iy0).max(0.0);
    inter / area(inner).max(1e-6)
}

#[inline]
fn iou(a: [f32; 4], b: [f32; 4]) -> f32 {
    let ix0 = a[0].max(b[0]);
    let iy0 = a[1].max(b[1]);
    let ix1 = a[2].min(b[2]);
    let iy1 = a[3].min(b[3]);
    let inter = (ix1 - ix0).max(0.0) * (iy1 - iy0).max(0.0);
    inter / (area(a) + area(b) - inter).max(1e-6)
}

#[inline]
fn round5(v: f32) -> f32 {
    (v * 100_000.0).round() / 100_000.0
}

#[inline]
fn round2(v: f32) -> f32 {
    (v * 100.0).round() / 100.0
}

#[inline]
fn round3(v: f32) -> f32 {
    (v * 1000.0).round() / 1000.0
}

#[inline]
pub(crate) fn rgb_to_gray_luma(r: u8, g: u8, b: u8) -> u8 {
    // OpenCV BT.601 integer approximation: 0.299*R + 0.587*G + 0.114*B
    ((77u32 * r as u32 + 150u32 * g as u32 + 29u32 * b as u32) >> 8) as u8
}

pub(crate) fn rgb_image_to_gray_vec(rgb: &RgbImage) -> Vec<u8> {
    let raw = rgb.as_raw();
    let n = (rgb.width() as usize) * (rgb.height() as usize);
    let mut out = Vec::with_capacity(n);
    for px in raw.chunks_exact(3) {
        out.push(rgb_to_gray_luma(px[0], px[1], px[2]));
    }
    out
}

pub(crate) fn page_to_rel(bbox: [f32; 4], fig_bbox: [f32; 4]) -> [f32; 4] {
    let [fx0, fy0, fx1, fy1] = fig_bbox;
    let fw = (fx1 - fx0).max(1e-5);
    let fh = (fy1 - fy0).max(1e-5);
    [
        ((bbox[0] - fx0) / fw).clamp(0.0, 1.0),
        ((bbox[1] - fy0) / fh).clamp(0.0, 1.0),
        ((bbox[2] - fx0) / fw).clamp(0.0, 1.0),
        ((bbox[3] - fy0) / fh).clamp(0.0, 1.0),
    ]
}

pub(crate) fn rel_to_page(rel: [f32; 4], fig_bbox: [f32; 4]) -> [f32; 4] {
    let [fx0, fy0, fx1, fy1] = fig_bbox;
    let fw = fx1 - fx0;
    let fh = fy1 - fy0;
    [
        round5(fx0 + rel[0] * fw),
        round5(fy0 + rel[1] * fh),
        round5(fx0 + rel[2] * fw),
        round5(fy0 + rel[3] * fh),
    ]
}

/// Prepare a padded height-48 grayscale crop for PP-OCRv4 recognition.
pub(crate) fn prep_padded_caption_crop(
    gray: &[u8],
    iw: usize,
    px0: usize,
    py0: usize,
    px1: usize,
    py1: usize,
    invert_white_on_dark: bool,
) -> GrayImage {
    let cw = px1.saturating_sub(px0);
    let ch = py1.saturating_sub(py0);
    let pad = 10usize.max((ch as f32 * 0.55) as usize);
    let full_w = (cw + 2 * pad) as u32;
    let full_h = (ch + 2 * pad) as u32;
    let mut canvas = GrayImage::from_pixel(full_w, full_h, Luma([255u8]));
    for y in 0..ch {
        let row_off = (py0 + y) * iw;
        for x in 0..cw {
            let v = gray[row_off + px0 + x];
            let pv = if invert_white_on_dark {
                if v > 175 { 255 - v } else { 255 }
            } else {
                v
            };
            canvas.put_pixel((x + pad) as u32, (y + pad) as u32, Luma([pv]));
        }
    }
    let sc = 48.0_f32 / (full_h.max(1) as f32);
    let out_w = ((full_w as f32 * sc) as u32).max(28);
    image::imageops::resize(&canvas, out_w, 48, FilterType::CatmullRom)
}

/// Collect high-confidence physical printed panel letters inside the figure from:
///   1. PDF vector single-letter spans (`vec_cands`)
///   2. `figpanel_yolov12` dedicated `caption` boxes OCR'd in normal + inverted polarity.
pub fn extract_physical_letters(
    rgb: &RgbImage,
    vec_cands: &[LabelCandidate],
    cap_boxes: &[[f32; 5]],
    expected_set: &HashSet<String>,
    expected_is_upper: Option<bool>,
    ocr_engine: &dyn PanelOcrEngine,
) -> Vec<PhysicalLetter> {
    let mut raw_letters: Vec<PhysicalLetter> = Vec::new();

    for vc in vec_cands {
        if vc.score < 5.0 {
            continue;
        }
        if !expected_set.is_empty() && !expected_set.contains(&vc.norm_label) {
            continue;
        }
        raw_letters.push(PhysicalLetter {
            label: vc.label.clone(),
            norm_label: vc.norm_label.clone(),
            cx: 0.5 * (vc.x0 + vc.x1),
            cy: 0.5 * (vc.y0 + vc.y1),
            bbox: [vc.x0, vc.y0, vc.x1, vc.y1],
            score: (vc.score + 2.0).min(10.0),
            source: "vector".to_string(),
            is_prime: false,
        });
    }

    let iw = rgb.width() as usize;
    let ih = rgb.height() as usize;
    if !cap_boxes.is_empty() && iw > 0 && ih > 0 {
        let gray = rgb_image_to_gray_vec(rgb);
        let mut sorted_caps: Vec<[f32; 5]> = cap_boxes.to_vec();
        sorted_caps.sort_by(|a, b| b[4].partial_cmp(&a[4]).unwrap_or(std::cmp::Ordering::Equal));

        let mut crops_norm: Vec<GrayImage> = Vec::new();
        let mut crops_inv: Vec<GrayImage> = Vec::new();
        let mut cb_meta: Vec<([f32; 5], f32)> = Vec::new();

        for cb in sorted_caps {
            let [cx0, cy0, cx1, cy1, cconf] = cb;
            if cconf < 0.35 {
                continue;
            }
            let px0 = ((cx0 * iw as f32) as isize - 3).max(0) as usize;
            let py0 = ((cy0 * ih as f32) as isize - 3).max(0) as usize;
            let px1 = (((cx1 * iw as f32) as usize) + 3).min(iw);
            let py1 = (((cy1 * ih as f32) as usize) + 3).min(ih);
            if px1 <= px0 || py1 <= py0 {
                continue;
            }
            let aspect = (px1 - px0) as f32 / (py1 - py0).max(1) as f32;
            crops_norm.push(prep_padded_caption_crop(&gray, iw, px0, py0, px1, py1, false));
            crops_inv.push(prep_padded_caption_crop(&gray, iw, px0, py0, px1, py1, true));
            cb_meta.push((cb, aspect));
        }

        if !crops_norm.is_empty() {
            let n_m = cb_meta.len();
            let mut all_crops = crops_norm;
            all_crops.extend(crops_inv);
            let rec_all = ocr_engine.recognize_single_crops(&all_crops);

            for (idx, &(cb, aspect)) in cb_meta.iter().enumerate() {
                let mut best_tok: Option<(char, bool, f32)> = None;
                for off in [0usize, n_m] {
                    let Some(Some((raw_txt, raw_conf))) = rec_all.get(idx + off) else {
                        continue;
                    };
                    let mut txt = raw_txt.trim().to_string();
                    let mut conf = *raw_conf;
                    if aspect < 0.55
                        && matches!(txt.as_str(), "1" | "|" | "l" | "I" | "i" | "!" | "]" | "[")
                    {
                        if expected_set.contains("i")
                            && (expected_is_upper == Some(true) || expected_is_upper.is_none())
                        {
                            txt = "I".to_string();
                            conf = conf.max(0.78);
                        } else if expected_set.contains("l") {
                            txt = "l".to_string();
                            conf = conf.max(0.78);
                        }
                    }
                    let Some((ch, is_prime)) = parse_single_panel_token(&txt) else {
                        continue;
                    };
                    let nl = ch.to_ascii_lowercase().to_string();
                    if !expected_set.is_empty() && !expected_set.contains(&nl) {
                        continue;
                    }
                    if conf < 0.60 {
                        continue;
                    }
                    let mut sc = conf * 6.5 + cb[4] * 2.0;
                    if let Some(exp_up) = expected_is_upper {
                        if ch.is_ascii_uppercase() == exp_up {
                            sc += 1.0;
                        }
                    }
                    if best_tok.map_or(true, |b| sc > b.2) {
                        best_tok = Some((ch, is_prime, sc));
                    }
                }
                if let Some((ch, is_prime, sc)) = best_tok {
                    let [cx0, cy0, cx1, cy1, _] = cb;
                    raw_letters.push(PhysicalLetter {
                        label: ch.to_string(),
                        norm_label: ch.to_ascii_lowercase().to_string(),
                        cx: 0.5 * (cx0 + cx1),
                        cy: 0.5 * (cy0 + cy1),
                        bbox: [cx0, cy0, cx1, cy1],
                        score: sc,
                        source: "caption_ocr".to_string(),
                        is_prime,
                    });
                }
            }
        }
    }

    // Deduplicate spatially close readings of the same letter
    raw_letters.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut dedup: Vec<PhysicalLetter> = Vec::new();
    for l in raw_letters {
        let dup = dedup.iter().any(|k| {
            (l.cx - k.cx).abs() < 0.03 && (l.cy - k.cy).abs() < 0.03 && l.norm_label == k.norm_label
        });
        if !dup {
            dedup.push(l);
        }
    }

    // For base (non-prime) anchors, if a single letter appears twice horizontally in the same row
    // (e.g. D and D' where OCR missed the prime on the right one), mark the rightmost as prime!
    let mut by_nl: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, l) in dedup.iter().enumerate() {
        if !l.is_prime {
            by_nl.entry(l.norm_label.clone()).or_default().push(i);
        }
    }
    for (_, mut group) in by_nl {
        if group.len() >= 2 {
            group.sort_by(|&a, &b| {
                let ra = (dedup[a].cy / 0.06).round() as i32;
                let rb = (dedup[b].cy / 0.06).round() as i32;
                ra.cmp(&rb).then_with(|| {
                    dedup[a]
                        .cx
                        .partial_cmp(&dedup[b].cx)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
            });
            let primary_cy = dedup[group[0]].cy;
            let primary_cx = dedup[group[0]].cx;
            for &idx in &group[1..] {
                if (dedup[idx].cy - primary_cy).abs() < 0.06 && dedup[idx].cx > primary_cx + 0.08 {
                    dedup[idx].is_prime = true;
                }
            }
        }
    }

    dedup
}

/// Preserve helpful partial overlaps (e.g. shared legends between adjacent panels),
/// while cleanly trimming pathological nesting where panel A swallows >82% of panel B
/// OR dips directly across a different panel B's confirmed printed letter.
pub fn trim_nested_panel_boxes(
    panels: &[PanelData],
    fig_bbox: [f32; 4],
    physical_letters: &[PhysicalLetter],
) -> Vec<PanelData> {
    if panels.len() < 2 {
        return panels.to_vec();
    }

    let mut primary_letters: HashMap<&str, &PhysicalLetter> = HashMap::new();
    for l in physical_letters {
        if !l.is_prime {
            primary_letters
                .entry(l.norm_label.as_str())
                .and_modify(|prev| {
                    if l.score > prev.score {
                        *prev = l;
                    }
                })
                .or_insert(l);
        }
    }

    let mut rels: Vec<[f32; 4]> = panels.iter().map(|p| page_to_rel(p.bbox, fig_bbox)).collect();

    let anchor_pt = |idx: usize, rels: &[[f32; 4]]| -> (f32, f32) {
        let p = &panels[idx];
        if let Some(pl) = primary_letters.get(p.norm_label.as_str()) {
            return (pl.cx, pl.cy);
        }
        if let Some(lb_page) = p.label_bbox {
            let lb = page_to_rel(lb_page, fig_bbox);
            return (0.5 * (lb[0] + lb[2]), 0.5 * (lb[1] + lb[3]));
        }
        (rels[idx][0], rels[idx][1])
    };

    for i in 0..panels.len() {
        for j in 0..panels.len() {
            if i == j {
                continue;
            }
            let ra = rels[i];
            let rb = rels[j];
            let (ax, ay) = anchor_pt(i, &rels);
            let (bx, by) = anchor_pt(j, &rels);

            let swallows_box = area(rb) < area(ra) * 0.94 && containment(rb, ra) >= 0.82;
            let b_letter = primary_letters.get(panels[j].norm_label.as_str()).copied();
            let mut a_swallows_b_letter = false;
            if let Some(bl) = b_letter {
                let a_contains_bl = (ra[0] + 0.008 <= bl.cx && bl.cx <= ra[2] - 0.008)
                    && (ra[1] + 0.008 <= bl.cy && bl.cy <= ra[3] - 0.008);
                let b_contains_al = (rb[0] - 0.005 <= ax && ax <= rb[2] + 0.005)
                    && (rb[1] - 0.005 <= ay && ay <= rb[3] + 0.005);
                if a_contains_bl && !b_contains_al {
                    a_swallows_b_letter = true;
                }
            }

            if !(swallows_box || a_swallows_b_letter) {
                continue;
            }

            let mut cuts: Vec<(f32, usize, f32)> = Vec::new();
            // Trim bottom of A above B (or above B's letter)
            if ay < by - 0.03 {
                let cut_y = if let Some(bl) = b_letter {
                    rb[1].min(bl.bbox[1] - 0.004)
                } else {
                    rb[1]
                };
                if cut_y - ra[1] > 0.04 && cut_y < ra[3] - 0.01 {
                    cuts.push(((cut_y - ra[1]) * (ra[2] - ra[0]), 3, cut_y));
                }
            }
            // Trim right of A left of B (preserve shared legend if B's letter is right of B.x0!)
            if ax < bx - 0.04 {
                let cut_x = if let Some(bl) = b_letter {
                    if bl.bbox[0] - rb[0] > 0.05 {
                        bl.bbox[0] - 0.005
                    } else {
                        rb[0]
                    }
                } else {
                    rb[0]
                };
                if cut_x - ra[0] > 0.04 && cut_x < ra[2] - 0.01 {
                    cuts.push(((ra[3] - ra[1]) * (cut_x - ra[0]), 2, cut_x));
                }
            }
            // Trim top of A below B
            if ay > rb[3] + 0.01 && ra[3] - rb[3] > 0.04 && rb[3] > ra[1] + 0.01 {
                cuts.push(((ra[3] - rb[3]) * (ra[2] - ra[0]), 1, rb[3]));
            }
            // Trim left of A right of B
            if ax > rb[2] - 0.01 && ra[2] - rb[2] > 0.04 && rb[2] > ra[0] + 0.01 {
                cuts.push(((ra[3] - ra[1]) * (ra[2] - rb[2]), 0, rb[2]));
            }

            if !cuts.is_empty() {
                cuts.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
                let (_, coord_idx, val) = cuts[0];
                rels[i][coord_idx] = val;
            }
        }
    }

    panels
        .iter()
        .zip(rels.into_iter())
        .map(|(p, r)| {
            let mut copy = p.clone();
            copy.bbox = rel_to_page(r, fig_bbox);
            copy
        })
        .collect()
}

/// Fast 1D horizontal dilation on a binary 0/1 slice of shape `(h, w)`.
fn dilate_h_1d(src: &[u8], w: usize, h: usize, k: usize) -> Vec<u8> {
    let mut dst = vec![0u8; w * h];
    if k <= 1 {
        dst.copy_from_slice(src);
        return dst;
    }
    let left = k / 2;
    let right = k - 1 - left;
    let mut ps = vec![0i32; w + 1];
    for y in 0..h {
        let row = &src[y * w..(y + 1) * w];
        ps[0] = 0;
        for x in 0..w {
            ps[x + 1] = ps[x] + if row[x] > 0 { 1 } else { 0 };
        }
        let drow = &mut dst[y * w..(y + 1) * w];
        for x in 0..w {
            let lo = x.saturating_sub(left);
            let hi = (x + right + 1).min(w);
            if ps[hi] - ps[lo] > 0 {
                drow[x] = 1;
            }
        }
    }
    dst
}

/// Fast 1D horizontal erosion on a binary 0/1 slice of shape `(h, w)`.
fn erode_h_1d(src: &[u8], w: usize, h: usize, k: usize) -> Vec<u8> {
    let mut dst = vec![0u8; w * h];
    if k <= 1 {
        dst.copy_from_slice(src);
        return dst;
    }
    let left = k / 2;
    let right = k - 1 - left;
    let mut ps = vec![0i32; w + 1];
    for y in 0..h {
        let row = &src[y * w..(y + 1) * w];
        ps[0] = 0;
        for x in 0..w {
            ps[x + 1] = ps[x] + if row[x] > 0 { 1 } else { 0 };
        }
        let drow = &mut dst[y * w..(y + 1) * w];
        for x in 0..w {
            // Match OpenCV BORDER_CONSTANT (border=0 for erosion? Actually OpenCV erode uses BORDER_CONSTANT=max_val,
            // wait: for horizontal line opening we want pixels inside window to all be 1)
            let lo = x.saturating_sub(left);
            let hi = (x + right + 1).min(w);
            let needed = (hi - lo) as i32;
            if ps[hi] - ps[lo] == needed && hi - lo >= k.min(w) {
                drow[x] = 1;
            }
        }
    }
    dst
}

/// Fast 1D vertical dilation on a binary 0/1 slice of shape `(h, w)`.
pub(crate) fn dilate_v_1d(src: &[u8], w: usize, h: usize, k: usize) -> Vec<u8> {
    let mut dst = vec![0u8; w * h];
    if k <= 1 {
        dst.copy_from_slice(src);
        return dst;
    }
    let top = k / 2;
    let bot = k - 1 - top;
    let mut ps = vec![0i32; h + 1];
    for x in 0..w {
        ps[0] = 0;
        for y in 0..h {
            ps[y + 1] = ps[y] + if src[y * w + x] > 0 { 1 } else { 0 };
        }
        for y in 0..h {
            let lo = y.saturating_sub(top);
            let hi = (y + bot + 1).min(h);
            if ps[hi] - ps[lo] > 0 {
                dst[y * w + x] = 1;
            }
        }
    }
    dst
}

/// Fast 1D vertical erosion on a binary 0/1 slice of shape `(h, w)`.
pub(crate) fn erode_v_1d(src: &[u8], w: usize, h: usize, k: usize) -> Vec<u8> {
    let mut dst = vec![0u8; w * h];
    if k <= 1 {
        dst.copy_from_slice(src);
        return dst;
    }
    let top = k / 2;
    let bot = k - 1 - top;
    let mut ps = vec![0i32; h + 1];
    for x in 0..w {
        ps[0] = 0;
        for y in 0..h {
            ps[y + 1] = ps[y] + if src[y * w + x] > 0 { 1 } else { 0 };
        }
        for y in 0..h {
            let lo = y.saturating_sub(top);
            let hi = (y + bot + 1).min(h);
            let needed = (hi - lo) as i32;
            if ps[hi] - ps[lo] == needed {
                dst[y * w + x] = 1;
            }
        }
    }
    dst
}

/// Fast separable square morphological closing (`dilate(k x k)` followed by `erode(k x k)`).
fn morph_close_square(src: &[u8], w: usize, h: usize, k: usize) -> Vec<u8> {
    let d1 = dilate_h_1d(src, w, h, k);
    let d2 = dilate_v_1d(&d1, w, h, k);
    let e1 = erode_h_1d(&d2, w, h, k);
    erode_v_1d(&e1, w, h, k)
}

/// Estimate dominant background RGB via 16-quantized color mode (robust to dense text).
fn mode_bg_rgb(raw: &[u8], iw: usize, x0: usize, y0: usize, x1: usize, y1: usize) -> [i16; 3] {
    let mut counts: HashMap<u16, u32> = HashMap::new();
    for y in y0..y1 {
        let row_base = y * iw * 3;
        for x in x0..x1 {
            let p = row_base + x * 3;
            let code = ((raw[p] as u16 / 16) << 8)
                | ((raw[p + 1] as u16 / 16) << 4)
                | (raw[p + 2] as u16 / 16);
            *counts.entry(code).or_insert(0) += 1;
        }
    }
    let dom_code = counts
        .into_iter()
        .max_by_key(|&(_, c)| c)
        .map(|(k, _)| k)
        .unwrap_or(0);

    let mut rs: Vec<u8> = Vec::new();
    let mut gs: Vec<u8> = Vec::new();
    let mut bs: Vec<u8> = Vec::new();
    for y in y0..y1 {
        let row_base = y * iw * 3;
        for x in x0..x1 {
            let p = row_base + x * 3;
            let code = ((raw[p] as u16 / 16) << 8)
                | ((raw[p + 1] as u16 / 16) << 4)
                | (raw[p + 2] as u16 / 16);
            if code == dom_code {
                rs.push(raw[p]);
                gs.push(raw[p + 1]);
                bs.push(raw[p + 2]);
            }
        }
    }
    if rs.is_empty() {
        return [255, 255, 255];
    }
    rs.sort_unstable();
    gs.sort_unstable();
    bs.sort_unstable();
    let mid = rs.len() / 2;
    [rs[mid] as i16, gs[mid] as i16, bs[mid] as i16]
}

/// Detect standalone rectangular horizontal header strips (both outlined white boxes
/// and colored/shaded solid-fill banners) using color-step edges.
fn detect_header_strips(rgb: &RgbImage) -> Vec<[f32; 4]> {
    let iw = rgb.width() as usize;
    let ih = rgb.height() as usize;
    if ih < 40 || iw < 60 {
        return Vec::new();
    }
    let raw = rgb.as_raw();

    // Vertical color-step edges: shape (ih - 1, iw)
    let dy_h = ih - 1;
    let mut dy1 = vec![0u8; dy_h * iw];
    for y in 0..dy_h {
        let r0 = y * iw * 3;
        let r1 = (y + 1) * iw * 3;
        for x in 0..iw {
            let dr = (raw[r1 + x * 3] as i16 - raw[r0 + x * 3] as i16).abs();
            let dg = (raw[r1 + x * 3 + 1] as i16 - raw[r0 + x * 3 + 1] as i16).abs();
            let db = (raw[r1 + x * 3 + 2] as i16 - raw[r0 + x * 3 + 2] as i16).abs();
            if dr.max(dg).max(db) >= 34 {
                dy1[y * iw + x] = 1;
            }
        }
    }

    // Horizontal color-step edges: shape (ih, iw - 1)
    let dx_w = iw - 1;
    let mut dx1 = vec![0u8; ih * dx_w];
    for y in 0..ih {
        let rb = y * iw * 3;
        for x in 0..dx_w {
            let p0 = rb + x * 3;
            let p1 = p0 + 3;
            let dr = (raw[p1] as i16 - raw[p0] as i16).abs();
            let dg = (raw[p1 + 1] as i16 - raw[p0 + 1] as i16).abs();
            let db = (raw[p1 + 2] as i16 - raw[p0 + 2] as i16).abs();
            if dr.max(dg).max(db) >= 34 {
                dx1[y * dx_w + x] = 1;
            }
        }
    }

    let min_hl = 28usize.max((iw as f32 * 0.12) as usize);
    // close(1x3) then open(1xmin_hl) on dy1
    let dy_closed = erode_h_1d(&dilate_h_1d(&dy1, iw, dy_h, 3), iw, dy_h, 3);
    let gy_open = dilate_h_1d(&erode_h_1d(&dy_closed, iw, dy_h, min_hl), iw, dy_h, min_hl);

    let mut raw_runs: Vec<(usize, usize, usize)> = Vec::new();
    for y in 0..dy_h {
        let row = &gy_open[y * iw..(y + 1) * iw];
        let mut in_run = false;
        let mut s = 0usize;
        for x in 0..iw {
            if row[x] > 0 && !in_run {
                s = x;
                in_run = true;
            } else if row[x] == 0 && in_run {
                if x - s >= min_hl {
                    raw_runs.push((y, s, x));
                }
                in_run = false;
            }
        }
        if in_run && iw - s >= min_hl {
            raw_runs.push((y, s, iw));
        }
    }
    if raw_runs.is_empty() {
        return Vec::new();
    }

    raw_runs.sort_by_key(|&(y, x0, _)| (y, x0));
    let mut h_segs: Vec<[usize; 4]> = Vec::new(); // [y0, y1, x0, x1]
    for (y, x0, x1) in raw_runs {
        let mut merged = false;
        for seg in h_segs.iter_mut().rev() {
            if y > seg[1] + 2 {
                if y > seg[1] + 4 {
                    break;
                }
                continue;
            }
            let ov = x1.min(seg[3]).saturating_sub(x0.max(seg[2]));
            let min_len = (x1 - x0).min(seg[3] - seg[2]);
            if (ov as f32) >= 0.85 * (min_len as f32)
                && x0.abs_diff(seg[2]) <= 12
                && x1.abs_diff(seg[3]) <= 12
                && (y + 1).saturating_sub(seg[0]) <= 4
            {
                seg[1] = seg[1].max(y + 1);
                seg[2] = seg[2].min(x0);
                seg[3] = seg[3].max(x1);
                merged = true;
                break;
            }
        }
        if !merged {
            h_segs.push([y, y + 1, x0, x1]);
        }
    }

    let mut gx = vec![0u8; ih * iw];
    for y in 0..ih {
        for x in 0..dx_w {
            let v = dx1[y * dx_w + x];
            if v > 0 {
                gx[y * iw + x] = 1;
                gx[y * iw + x + 1] = 1;
            }
        }
    }
    let gx_dil = dilate_h_1d(&gx, iw, ih, 3);

    let mut gy_full = vec![0u8; ih * iw];
    for y in 0..dy_h {
        for x in 0..iw {
            if dy1[y * iw + x] > 0 {
                gy_full[y * iw + x] = 1;
                gy_full[(y + 1) * iw + x] = 1;
            }
        }
    }
    let gy_dil = dilate_v_1d(&gy_full, iw, ih, 3);

    h_segs.sort_by_key(|s| (s[0], s[2]));
    let max_bh = 48usize.max(68usize.min((ih as f32 * 0.14) as usize));
    let mut candidates: Vec<[f32; 4]> = Vec::new();

    for i in 0..h_segs.len() {
        let [y0a, y1a, x0a, x1a] = h_segs[i];
        for j in (i + 1)..h_segs.len() {
            let [y0b, y1b, x0b, x1b] = h_segs[j];
            let y_top = y0a + 1;
            let y_bot = y1b;
            if y_bot <= y_top {
                continue;
            }
            let dy = y_bot - y_top;
            if dy < 11 {
                continue;
            }
            if dy > max_bh {
                break;
            }
            let ox0 = x0a.max(x0b);
            let ox1 = x1a.min(x1b);
            if ox1 <= ox0 || ox1 - ox0 < min_hl {
                continue;
            }

            let mut v_cols: Vec<usize> = Vec::new();
            for x in ox0..ox1 {
                let mut sum = 0usize;
                for y in y_top..y_bot {
                    sum += gx_dil[y * iw + x] as usize;
                }
                if (sum as f32 / dy as f32) >= 0.88 {
                    v_cols.push(x - ox0);
                }
            }
            if v_cols.len() < 2 {
                continue;
            }

            let mut walls: Vec<usize> = Vec::new();
            let mut st = v_cols[0];
            let mut pr = v_cols[0];
            for &ci in &v_cols[1..] {
                if ci <= pr + 4 {
                    pr = ci;
                } else {
                    walls.push((st + pr) / 2 + ox0);
                    st = ci;
                    pr = ci;
                }
            }
            walls.push((st + pr) / 2 + ox0);
            if walls.len() < 2 {
                continue;
            }

            for k in 0..(walls.len() - 1) {
                let bx0 = walls[k];
                let bx1 = walls[k + 1];
                let bw = bx1.saturating_sub(bx0);
                let bh = y_bot - y_top;
                if bw < min_hl || (bw as f32 / bh.max(1) as f32) < 2.4 {
                    continue;
                }

                // Check top and bottom edge coverage
                let mut top_hits = 0usize;
                let mut bot_hits = 0usize;
                for x in bx0..bx1 {
                    if (y0a..y1a).any(|y| gy_dil[y * iw + x] > 0) {
                        top_hits += 1;
                    }
                    if (y0b..y1b).any(|y| gy_dil[y * iw + x] > 0) {
                        bot_hits += 1;
                    }
                }
                let top_cov = top_hits as f32 / bw as f32;
                let bot_cov = bot_hits as f32 / bw as f32;
                if top_cov < 0.88 || bot_cov < 0.88 {
                    continue;
                }

                let in_y0 = (y1a + 1).min(y0b.saturating_sub(1));
                let in_y1 = y0b.max(in_y0 + 1);
                let in_x0 = bx0 + 3;
                let in_x1 = bx1.saturating_sub(3);
                if in_y1 <= in_y0 || in_y1 - in_y0 < 5 || in_x1 <= in_x0 || in_x1 - in_x0 < 16 {
                    continue;
                }

                let bg_rgb = mode_bg_rgb(raw, iw, in_x0, in_y0, in_x1, in_y1);
                let total_px = (in_y1 - in_y0) * (in_x1 - in_x0);
                let mut bg_cnt = 0usize;
                let mut fg_cnt = 0usize;
                let mut fg_col_flags = vec![false; in_x1 - in_x0];

                for y in in_y0..in_y1 {
                    let rb = y * iw * 3;
                    for (ci, x) in (in_x0..in_x1).enumerate() {
                        let p = rb + x * 3;
                        let dr = (raw[p] as i16 - bg_rgb[0]).abs();
                        let dg = (raw[p + 1] as i16 - bg_rgb[1]).abs();
                        let db = (raw[p + 2] as i16 - bg_rgb[2]).abs();
                        let dist = dr.max(dg).max(db);
                        if dist <= 30 {
                            bg_cnt += 1;
                        }
                        if dist > 45 {
                            fg_cnt += 1;
                            fg_col_flags[ci] = true;
                        }
                    }
                }
                let bg_frac = bg_cnt as f32 / total_px as f32;
                let fg_frac = fg_cnt as f32 / total_px as f32;
                if bg_frac < 0.36 || !(0.012..=0.56).contains(&fg_frac) {
                    continue;
                }

                if in_y1 - in_y0 >= 12 {
                    let mut max_mid_row = 0.0_f32;
                    for y in (in_y0 + 2)..(in_y1 - 2) {
                        if y >= dy_h {
                            break;
                        }
                        let row_sum: usize = (in_x0..in_x1).map(|x| dy1[y * iw + x] as usize).sum();
                        max_mid_row = max_mid_row.max(row_sum as f32 / (in_x1 - in_x0) as f32);
                    }
                    if max_mid_row > 0.72 {
                        continue;
                    }
                }

                let fg_cols =
                    fg_col_flags.iter().filter(|&&b| b).count() as f32 / fg_col_flags.len() as f32;
                if fg_cols < 0.03 {
                    continue;
                }

                candidates.push([
                    bx0 as f32 / iw as f32,
                    y_top as f32 / ih as f32,
                    bx1 as f32 / iw as f32,
                    y_bot as f32 / ih as f32,
                ]);
            }
        }
    }

    candidates.sort_by(|a, b| {
        a[1].partial_cmp(&b[1])
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a[0].partial_cmp(&b[0]).unwrap_or(std::cmp::Ordering::Equal))
            .then_with(|| {
                area(*a)
                    .partial_cmp(&area(*b))
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
    });

    let mut dedup: Vec<[f32; 4]> = Vec::new();
    for c in candidates {
        let mut dup = false;
        for &k in &dedup {
            let ix0 = c[0].max(k[0]);
            let iy0 = c[1].max(k[1]);
            let ix1 = c[2].min(k[2]);
            let iy1 = c[3].min(k[3]);
            let inter = (ix1 - ix0).max(0.0) * (iy1 - iy0).max(0.0);
            let a_min = area(c).min(area(k));
            if a_min > 0.0 && inter / a_min > 0.65 {
                dup = true;
                break;
            }
        }
        if !dup {
            dedup.push(c);
        }
    }

    dedup
}

/// Detect standalone framed/shaded panel header bars and:
///   1. Trim upper panels that erroneously extend downward to swallow a lower panel's header bar.
///   2. Expand lower panels upward to include their own missed (or top-clipped) header bar.
pub fn adjust_panel_header_bars(
    rgb: &RgbImage,
    panels: &[PanelData],
    fig_bbox: [f32; 4],
    physical_letters: &[PhysicalLetter],
) -> Vec<PanelData> {
    if panels.len() < 2 || panels.iter().all(|p| p.norm_label == "full") {
        return panels.to_vec();
    }

    let strips = detect_header_strips(rgb);
    if strips.is_empty() {
        return panels.to_vec();
    }

    let iw = rgb.width() as usize;
    let ih = rgb.height() as usize;
    let gray = rgb_image_to_gray_vec(rgb);
    let nonwhite: Vec<u8> = gray.iter().map(|&v| if v < 238 { 1 } else { 0 }).collect();

    // 1. Exclude multi-row tables / stacked facet boxes
    let mut standalone_strips: Vec<[f32; 4]> = Vec::new();
    let touch_tol = 0.008_f32.max(5.0 / ih as f32);
    for (idx, &h) in strips.iter().enumerate() {
        let [hx0, hy0, hx1, hy1] = h;
        let hw = hx1 - hx0;
        let mut is_stacked = false;
        for (j, &h2) in strips.iter().enumerate() {
            if j == idx {
                continue;
            }
            let x_ov = hx1.min(h2[2]) - hx0.max(h2[0]);
            if x_ov < 0.55 * hw.min(h2[2] - h2[0]) {
                continue;
            }
            if (hy0 - h2[3]).abs() <= touch_tol || (h2[1] - hy1).abs() <= touch_tol {
                is_stacked = true;
                break;
            }
        }
        if !is_stacked {
            standalone_strips.push(h);
        }
    }
    if standalone_strips.is_empty() {
        return panels.to_vec();
    }

    let mut rels: Vec<[f32; 4]> = panels.iter().map(|p| page_to_rel(p.bbox, fig_bbox)).collect();

    let mut primary_by_nl: HashMap<&str, &PhysicalLetter> = HashMap::new();
    for pl in physical_letters {
        if !pl.is_prime && pl.score >= 5.5 {
            primary_by_nl
                .entry(pl.norm_label.as_str())
                .and_modify(|prev| {
                    if pl.score > prev.score {
                        *prev = pl;
                    }
                })
                .or_insert(pl);
        }
    }

    let mut letter_y0: HashMap<usize, f32> = HashMap::new();
    for (i, p) in panels.iter().enumerate() {
        if let Some(pl) = primary_by_nl.get(p.norm_label.as_str()) {
            letter_y0.insert(i, pl.bbox[1]);
        } else if let Some(lb) = p.label_bbox {
            letter_y0.insert(i, page_to_rel(lb, fig_bbox)[1]);
        }
    }

    let pixel_gap_above = |hx0: f32, hy0: f32, hx1: f32| -> i32 {
        let px0 = ((hx0 * iw as f32) as usize + 4).min(iw.saturating_sub(2));
        let px1 = (((hx1 * iw as f32) as usize).saturating_sub(4))
            .min(iw)
            .max(px0 + 1);
        let y_start = (hy0 * ih as f32).round() as isize - 2;
        let mut gap = 0i32;
        let stop = (y_start - 40).max(-1);
        let mut yy = y_start;
        while yy > stop {
            if yy < 0 {
                break;
            }
            let row_off = (yy as usize) * iw;
            let sum: usize = (px0..px1).map(|x| nonwhite[row_off + x] as usize).sum();
            if sum as f32 / (px1 - px0) as f32 > 0.03 {
                break;
            }
            gap += 1;
            yy -= 1;
        }
        gap
    };

    let pixel_gap_below = |hx0: f32, hy1: f32, hx1: f32| -> i32 {
        let px0 = ((hx0 * iw as f32) as usize + 4).min(iw.saturating_sub(2));
        let px1 = (((hx1 * iw as f32) as usize).saturating_sub(4))
            .min(iw)
            .max(px0 + 1);
        let y_start = (hy1 * ih as f32).round() as usize + 2;
        let mut gap = 0i32;
        let stop = (y_start + 40).min(ih);
        for yy in y_start..stop {
            let row_off = yy * iw;
            let sum: usize = (px0..px1).map(|x| nonwhite[row_off + x] as usize).sum();
            if sum as f32 / (px1 - px0) as f32 > 0.03 {
                break;
            }
            gap += 1;
        }
        gap
    };

    // 2. Match each standalone strip 1-to-1 to the panel directly beneath it
    let mut dn_matches: Vec<(usize, usize, [f32; 4], bool)> = Vec::new();
    let mut panel_has_top_strip: HashSet<usize> = HashSet::new();

    for (s_idx, &h) in standalone_strips.iter().enumerate() {
        let [hx0, hy0, hx1, hy1] = h;
        let hw = hx1 - hx0;
        let hh = hy1 - hy0;
        let mut best_dn: Option<usize> = None;
        let mut best_dist = 1e9_f32;
        let mut best_fully_in = false;

        for (i, r) in rels.iter().enumerate() {
            let pw = r[2] - r[0];
            let x_ov = hx1.min(r[2]) - hx0.max(r[0]);
            if x_ov / hw.max(1e-4) < 0.78 || x_ov / pw.max(1e-4) < 0.62 {
                continue;
            }

            if r[1] - 0.008 <= hy0
                && hy0 <= r[1] + 0.015_f32.max(0.55 * hh)
                && hy1 <= r[1] + 0.045_f32.max(2.2 * hh)
            {
                if letter_y0.get(&i).map_or(true, |&ly0| hy1 <= ly0 + 0.012) {
                    let dist = (hy0 - r[1]).abs();
                    if dist < best_dist {
                        best_dist = dist;
                        best_dn = Some(i);
                        best_fully_in = r[1] <= hy0 + 0.001;
                    }
                    continue;
                }
            }

            if hy0 > r[1] + 0.006 {
                continue;
            }
            let gap_y = r[1] - hy1;
            let max_gap = 0.022_f32.min((12.0 / ih as f32).max(0.85 * hh));
            let min_gap = -0.022_f32.min(0.65 * hh);
            if !(min_gap..=max_gap).contains(&gap_y) {
                continue;
            }

            if let Some(&ly0) = letter_y0.get(&i) {
                if hy1 > ly0 + 0.010 {
                    continue;
                }
            }

            if gap_y > 4.0 / ih as f32 {
                let gy0 = (((hy1 * ih as f32).round() as usize) + 2).min(ih - 1);
                let gy1 = (((r[1] * ih as f32).round() as usize).saturating_sub(2)).max(gy0);
                let gx0 = ((hx0.max(r[0]) * iw as f32).round() as usize + 4).min(iw);
                let gx1 = ((hx1.min(r[2]) * iw as f32).round() as usize)
                    .saturating_sub(4)
                    .min(iw);
                if gy1 > gy0 + 2 && gx1 > gx0 + 8 {
                    let mut sum = 0usize;
                    let cnt = (gy1 - gy0) * (gx1 - gx0);
                    for y in gy0..gy1 {
                        let ro = y * iw;
                        for x in gx0..gx1 {
                            sum += nonwhite[ro + x] as usize;
                        }
                    }
                    if sum as f32 / cnt as f32 > 0.045 {
                        continue;
                    }
                }
            }

            let dist = gap_y.abs();
            if dist < best_dist {
                best_dist = dist;
                best_dn = Some(i);
                best_fully_in = false;
            }
        }

        if let Some(dn) = best_dn {
            dn_matches.push((s_idx, dn, h, best_fully_in));
            panel_has_top_strip.insert(dn);
        }
    }

    if dn_matches.is_empty() {
        return panels.to_vec();
    }

    let find_swallowing_uppers = |dn_idx: usize, h: [f32; 4], rels: &[[f32; 4]]| -> Vec<usize> {
        let [hx0, hy0, hx1, _] = h;
        let hw = hx1 - hx0;
        let mut uppers = Vec::new();
        for (u_idx, ur) in rels.iter().enumerate() {
            if u_idx == dn_idx {
                continue;
            }
            let x_ov = hx1.min(ur[2]) - hx0.max(ur[0]);
            if x_ov < 0.50 * hw {
                continue;
            }
            if ur[1] < hy0 - 0.03 && ur[3] > hy0 + 0.003 {
                uppers.push(u_idx);
            }
        }
        uppers
    };

    let swallowed_by: HashMap<usize, Vec<usize>> = dn_matches
        .iter()
        .map(|&(s_idx, dn_idx, h, _)| (s_idx, find_swallowing_uppers(dn_idx, h, &rels)))
        .collect();

    let mut changed = false;
    let pad_y = 0.003_f32.min(2.0 / ih as f32);

    for &(s_idx, dn_idx, h, fully_in) in &dn_matches {
        let [hx0, hy0, hx1, hy1] = h;
        let hh = hy1 - hy0;
        let uppers = &swallowed_by[&s_idx];

        if !uppers.is_empty() {
            if !uppers
                .iter()
                .all(|&u| rels[u][3] <= hy1 + 0.016_f32.max(0.60 * hh))
            {
                continue;
            }
            let proof_a = uppers.iter().all(|u| panel_has_top_strip.contains(u));
            let g_up = pixel_gap_above(hx0, hy0, hx1);
            let g_dn = pixel_gap_below(hx0, hy1, hx1);
            let proof_b = g_up >= 5 && g_up >= 2 * g_dn + 2 && g_dn <= 8;
            let mut proof_c = false;
            for &(s2, dn2, h2, _) in &dn_matches {
                if dn2 == dn_idx {
                    continue;
                }
                if (rels[dn2][1] - rels[dn_idx][1]).abs() < 0.035
                    && (h2[1] - hy0).abs() < 0.008
                    && (h2[3] - hy1).abs() < 0.008
                {
                    let up2 = &swallowed_by[&s2];
                    if up2.is_empty() {
                        proof_c = true;
                        break;
                    }
                    let g2_up = pixel_gap_above(h2[0], h2[1], h2[2]);
                    let g2_dn = pixel_gap_below(h2[0], h2[3], h2[2]);
                    if up2.iter().all(|u| panel_has_top_strip.contains(u))
                        || (g2_up >= 5 && g2_up >= 2 * g2_dn + 2)
                    {
                        proof_c = true;
                        break;
                    }
                }
            }

            if !(proof_a || proof_b || proof_c) {
                continue;
            }

            for &u in uppers {
                let new_y1 = (rels[u][1] + 0.04).max(hy0 - pad_y);
                if new_y1 < rels[u][3] - 0.003 {
                    rels[u][3] = new_y1;
                    changed = true;
                }
            }
            let new_y0 = (hy0 - pad_y).max(0.0);
            if new_y0 < rels[dn_idx][1] - 0.003 {
                rels[dn_idx][1] = new_y0;
                changed = true;
            }
        } else if !fully_in {
            let new_y0 = (hy0 - pad_y).max(0.0);
            if new_y0 < rels[dn_idx][1] - 0.003 {
                rels[dn_idx][1] = new_y0;
                changed = true;
            }
        }
    }

    if !changed {
        return panels.to_vec();
    }

    panels
        .iter()
        .zip(rels.into_iter())
        .map(|(p, r)| {
            let mut copy = p.clone();
            copy.bbox = rel_to_page(r, fig_bbox);
            copy
        })
        .collect()
}

/// Model-independent physical & semantic critic for panel bounding boxes.
pub fn verify_panels(
    rgb: &RgbImage,
    fig_bbox: [f32; 4],
    expected_panels: &[String],
    panels: &[PanelData],
    physical_letters: &[PhysicalLetter],
) -> VerificationReport {
    let mut issues: Vec<String> = Vec::new();
    let mut missing_expected: Vec<String> = Vec::new();
    let mut suspect_set: HashSet<String> = HashSet::new();
    let mut letter_violations: Vec<String> = Vec::new();
    let mut swallowed_letters: Vec<String> = Vec::new();
    let mut deep_nestings: Vec<String> = Vec::new();
    let mut severity = 0.0_f32;

    let exp_low: Vec<String> = expected_panels
        .iter()
        .map(|e| e.to_ascii_lowercase())
        .collect();
    let exp_case: HashMap<String, String> = expected_panels
        .iter()
        .map(|e| (e.to_ascii_lowercase(), e.clone()))
        .collect();

    let non_full: Vec<&PanelData> = panels.iter().filter(|p| p.norm_label != "full").collect();
    let panel_by_nl: HashMap<&str, &PanelData> = non_full
        .iter()
        .map(|&p| (p.norm_label.as_str(), p))
        .collect();
    let rel_by_nl: HashMap<&str, [f32; 4]> = non_full
        .iter()
        .map(|&p| (p.norm_label.as_str(), page_to_rel(p.bbox, fig_bbox)))
        .collect();

    // 1. Whole-figure fallback when multiple panels expected
    if exp_low.len() >= 2 && non_full.is_empty() {
        issues.push(format!(
            "Fell back to whole_figure even though caption lists {} panels ({}).",
            exp_low.len(),
            expected_panels.join(", ")
        ));
        return VerificationReport {
            passed: false,
            severity_score: 30.0,
            issues,
            missing_expected: expected_panels.to_vec(),
            suspect_panels: Vec::new(),
            letter_violations: Vec::new(),
            swallowed_letters: Vec::new(),
            deep_nestings: Vec::new(),
            ink_coverage: 1.0,
            order_guess_count: 0,
        };
    }

    // 2. Missing expected panels from caption
    for nl in &exp_low {
        if !panel_by_nl.contains_key(nl.as_str()) {
            let lbl = exp_case.get(nl).cloned().unwrap_or_else(|| nl.clone());
            missing_expected.push(lbl);
            severity += 10.0;
        }
    }
    if !missing_expected.is_empty() {
        issues.push(format!(
            "Missing expected panel(s) from caption: {}.",
            missing_expected.join(", ")
        ));
    }

    // 3. Physical printed letter invariants (only high-confidence primary letters)
    let mut primary_letters: HashMap<&str, &PhysicalLetter> = HashMap::new();
    for l in physical_letters {
        if l.is_prime || l.score < 6.0 {
            continue;
        }
        if l.source == "caption_ocr" && l.cx < 0.006 && l.cy > 0.15 {
            continue;
        }
        match primary_letters.get(l.norm_label.as_str()).copied() {
            None => {
                primary_letters.insert(l.norm_label.as_str(), l);
            }
            Some(prev) => {
                let l_rank = l.score
                    + if l.norm_label == "a" {
                        (1.0 - l.cy) * 1.5 + (1.0 - l.cx) * 0.8
                    } else {
                        0.0
                    };
                let p_rank = prev.score
                    + if prev.norm_label == "a" {
                        (1.0 - prev.cy) * 1.5 + (1.0 - prev.cx) * 0.8
                    } else {
                        0.0
                    };
                if l_rank > p_rank {
                    primary_letters.insert(l.norm_label.as_str(), l);
                }
            }
        }
    }

    let mut primary_keys: Vec<&str> = primary_letters.keys().copied().collect();
    primary_keys.sort_unstable();
    let exp_low_set: HashSet<&str> = exp_low.iter().map(|s| s.as_str()).collect();

    for nl in primary_keys {
        if !exp_low_set.is_empty() && !exp_low_set.contains(nl) {
            continue;
        }
        let pl = primary_letters[nl];
        let lx_1000 = (pl.cx * 1000.0).round() as i32;
        let ly_1000 = (pl.cy * 1000.0).round() as i32;

        if let Some(&r) = rel_by_nl.get(nl) {
            let in_own = (r[0] - 0.025 <= pl.cx && pl.cx <= r[2] + 0.025)
                && (r[1] - 0.025 <= pl.cy && pl.cy <= r[3] + 0.025);
            if !in_own {
                let msg = format!(
                    "Panel '{}' box [{},{},{},{}] does NOT contain its own printed letter '{}' at (x={}, y={}).",
                    pl.label,
                    (r[1] * 1000.0) as i32,
                    (r[0] * 1000.0) as i32,
                    (r[3] * 1000.0) as i32,
                    (r[2] * 1000.0) as i32,
                    pl.label,
                    lx_1000,
                    ly_1000
                );
                letter_violations.push(msg.clone());
                issues.push(msg);
                suspect_set.insert(nl.to_string());
                severity += 9.0;
            }
        }

        // Does any OTHER panel box strictly swallow physical letter X?
        for p in &non_full {
            let other_nl = p.norm_label.as_str();
            if other_nl == nl {
                continue;
            }
            let or_box = rel_by_nl[other_nl];
            let strictly_inside = (or_box[0] + 0.012 <= pl.cx && pl.cx <= or_box[2] - 0.012)
                && (or_box[1] + 0.012 <= pl.cy && pl.cy <= or_box[3] - 0.012);
            if strictly_inside {
                let msg = format!(
                    "Panel '{}' box [{},{},{},{}] improperly swallows a DIFFERENT printed letter '{}' at (x={}, y={}).",
                    p.label,
                    (or_box[1] * 1000.0) as i32,
                    (or_box[0] * 1000.0) as i32,
                    (or_box[3] * 1000.0) as i32,
                    (or_box[2] * 1000.0) as i32,
                    pl.label,
                    lx_1000,
                    ly_1000
                );
                swallowed_letters.push(msg.clone());
                issues.push(msg);
                suspect_set.insert(other_nl.to_string());
                severity += 10.0;
            }
        }
    }

    // 4. Pathological nesting / duplicates / slivers
    let nls: Vec<&str> = non_full.iter().map(|p| p.norm_label.as_str()).collect();
    for idx_a in 0..nls.len() {
        for idx_b in (idx_a + 1)..nls.len() {
            let na = nls[idx_a];
            let nb = nls[idx_b];
            if na == nb {
                continue;
            }
            let ra = rel_by_nl[na];
            let rb = rel_by_nl[nb];
            let la = &panel_by_nl[na].label;
            let lb = &panel_by_nl[nb].label;
            let ov_iou = iou(ra, rb);
            if ov_iou > 0.70 {
                let msg = format!(
                    "Panels '{}' and '{}' nearly duplicate each other (IoU={:.2}).",
                    la, lb, ov_iou
                );
                deep_nestings.push(msg.clone());
                issues.push(msg);
                suspect_set.insert(na.to_string());
                suspect_set.insert(nb.to_string());
                severity += 8.0;
            } else if containment(rb, ra) > 0.85 && area(rb) < area(ra) * 0.92 {
                let msg = format!("Panel '{}' swallows >85% of panel '{}'.", la, lb);
                deep_nestings.push(msg.clone());
                issues.push(msg);
                suspect_set.insert(na.to_string());
                suspect_set.insert(nb.to_string());
                severity += 8.0;
            } else if containment(ra, rb) > 0.85 && area(ra) < area(rb) * 0.92 {
                let msg = format!("Panel '{}' swallows >85% of panel '{}'.", lb, la);
                deep_nestings.push(msg.clone());
                issues.push(msg);
                suspect_set.insert(na.to_string());
                suspect_set.insert(nb.to_string());
                severity += 8.0;
            }
        }
    }

    for &p in &non_full {
        let r = rel_by_nl[p.norm_label.as_str()];
        if area(r) < 0.008 && non_full.len() >= 2 {
            issues.push(format!(
                "Panel '{}' is suspiciously tiny (area={:.1}%).",
                p.label,
                area(r) * 100.0
            ));
            suspect_set.insert(p.norm_label.clone());
            severity += 6.0;
        }
    }

    // 5. Foreground ink coverage check
    let mut ink_cov = 1.0_f32;
    let iw = rgb.width() as usize;
    let ih = rgb.height() as usize;
    if !non_full.is_empty() && iw > 0 && ih > 0 {
        let gray = rgb_image_to_gray_vec(rgb);
        let mut total_ink = 0usize;
        let mut cov_mask = vec![0u8; iw * ih];
        for r in rel_by_nl.values() {
            let x0 = ((r[0] * iw as f32) as usize).min(iw);
            let y0 = ((r[1] * ih as f32) as usize).min(ih);
            let x1 = ((r[2] * iw as f32) as usize).min(iw);
            let y1 = ((r[3] * ih as f32) as usize).min(ih);
            for y in y0..y1 {
                let ro = y * iw;
                for x in x0..x1 {
                    cov_mask[ro + x] = 1;
                }
            }
        }
        let mut covered_ink = 0usize;
        for (idx, &g) in gray.iter().enumerate() {
            if g < 238 {
                total_ink += 1;
                if cov_mask[idx] > 0 {
                    covered_ink += 1;
                }
            }
        }
        if total_ink > 200 {
            ink_cov = covered_ink as f32 / total_ink as f32;
            if exp_low.len() >= 2 && ink_cov < 0.72 {
                issues.push(format!(
                    "Panels only cover {:.0}% of the figure's foreground content (likely missing a sub-view or panel).",
                    ink_cov * 100.0
                ));
                severity += 5.0;
            }
        }
    }

    // 6. Heavy reliance on reading-order guessing (`neural+order`)
    let order_guesses: Vec<&PanelData> = non_full
        .iter()
        .copied()
        .filter(|p| p.detection_method == "neural+order")
        .collect();
    if order_guesses.len() >= 2
        && (order_guesses.len() as f32 / non_full.len().max(1) as f32) >= 0.25
    {
        let lbls: Vec<&str> = order_guesses.iter().map(|p| p.label.as_str()).collect();
        issues.push(format!(
            "{} panels ({}) could not be directly read by OCR/vector and were guessed by reading order.",
            order_guesses.len(),
            lbls.join(", ")
        ));
        for p in &order_guesses {
            suspect_set.insert(p.norm_label.clone());
        }
        severity += 4.0;
    }

    let mut suspect_panels: Vec<String> = Vec::new();
    let mut seen_suspect: HashSet<String> = HashSet::new();
    for p in &non_full {
        let nl = p.norm_label.to_ascii_lowercase();
        if suspect_set.contains(&nl) && seen_suspect.insert(nl.clone()) {
            suspect_panels.push(nl);
        }
    }

    let passed = severity < 5.0;
    VerificationReport {
        passed,
        severity_score: round2(severity),
        issues,
        missing_expected,
        suspect_panels,
        letter_violations,
        swallowed_letters,
        deep_nestings,
        ink_coverage: round3(ink_cov),
        order_guess_count: order_guesses.len(),
    }
}

/// Gently unclip panel edges when neural detectors slice across outer axis labels, titles,
/// colorbars, legends, or companion sub-views.
pub fn expand_clipped_panel_edges(
    rgb: &RgbImage,
    panels: &[PanelData],
    fig_bbox: [f32; 4],
    physical_letters: &[PhysicalLetter],
    expected_panels: Option<&[String]>,
) -> Vec<PanelData> {
    if panels.is_empty() {
        return panels.to_vec();
    }
    let non_full_idxs: Vec<usize> = panels
        .iter()
        .enumerate()
        .filter_map(|(i, p)| (p.norm_label != "full").then_some(i))
        .collect();
    if non_full_idxs.is_empty() {
        return panels.to_vec();
    }

    let iw = rgb.width() as i32;
    let ih = rgb.height() as i32;
    if ih < 40 || iw < 40 {
        return panels.to_vec();
    }
    let iw_u = iw as usize;
    let ih_u = ih as usize;

    let raw = rgb.as_raw();
    let mut ink = vec![0u8; iw_u * ih_u];
    for i in 0..(iw_u * ih_u) {
        let r = raw[i * 3];
        let g = raw[i * 3 + 1];
        let b = raw[i * 3 + 2];
        let min_c = r.min(g).min(b);
        let luma = rgb_to_gray_luma(r, g, b);
        if min_c < 238 || luma < 242 {
            ink[i] = 1;
        }
    }

    let mut px_boxes: Vec<[i32; 4]> = panels
        .iter()
        .map(|p| {
            let r = page_to_rel(p.bbox, fig_bbox);
            [
                ((r[0] * iw as f32).round() as i32).clamp(0, iw - 1),
                ((r[1] * ih as f32).round() as i32).clamp(0, ih - 1),
                ((r[2] * iw as f32).round() as i32).clamp(1, iw),
                ((r[3] * ih as f32).round() as i32).clamp(1, ih),
            ]
        })
        .collect();

    // Collect high-confidence non-prime physical letters in pixel coordinates
    let mut primary_letters_px: HashMap<String, (i32, i32, i32, i32, f32)> = HashMap::new();
    for l in physical_letters {
        if l.is_prime || l.score < 5.5 {
            continue;
        }
        if l.source == "caption_ocr" && l.cx < 0.006 && l.cy > 0.15 {
            continue;
        }
        let replace = primary_letters_px
            .get(&l.norm_label)
            .map_or(true, |prev| l.score > prev.4);
        if replace {
            primary_letters_px.insert(
                l.norm_label.clone(),
                (
                    ((l.bbox[0] * iw as f32).round() as i32).max(0),
                    ((l.bbox[1] * ih as f32).round() as i32).max(0),
                    ((l.bbox[2] * iw as f32).round() as i32).min(iw),
                    ((l.bbox[3] * ih as f32).round() as i32).min(ih),
                    l.score,
                ),
            );
        }
    }

    let other_letters: Vec<(String, i32, i32, i32, i32)> = primary_letters_px
        .iter()
        .map(|(nl, &(lx0, ly0, lx1, ly1, _))| (nl.clone(), lx0, ly0, lx1, ly1))
        .collect();

    let box_contains_other_letter = |nl: &str, bx0: i32, by0: i32, bx1: i32, by1: i32, pad: i32| {
        for (lnl, lx0, ly0, lx1, ly1) in &other_letters {
            if lnl == nl {
                continue;
            }
            let lcx = 0.5 * (*lx0 + *lx1) as f32;
            let lcy = 0.5 * (*ly0 + *ly1) as f32;
            if ((bx0 - pad) as f32 <= lcx && lcx <= (bx1 + pad) as f32)
                && ((by0 - pad) as f32 <= lcy && lcy <= (by1 + pad) as f32)
            {
                return true;
            }
        }
        false
    };

    #[derive(Copy, Clone)]
    enum Side {
        Top,
        Bottom,
        Left,
        Right,
    }

    let letter_limit = |idx: usize, side: Side, boxes: &[[i32; 4]]| -> i32 {
        let [x0, y0, x1, y1] = boxes[idx];
        let nl = panels[idx].norm_label.as_str();
        match side {
            Side::Top => {
                let mut lim = 0;
                for (lnl, lx0, _ly0, lx1, ly1) in &other_letters {
                    if lnl != nl && *lx1 > x0 - 4 && *lx0 < x1 + 4 && *ly1 <= y0 + 6 {
                        lim = lim.max(*ly1 + 2);
                    }
                }
                lim.min(y0)
            }
            Side::Bottom => {
                let mut lim = ih;
                for (lnl, lx0, ly0, lx1, _ly1) in &other_letters {
                    if lnl != nl && *lx1 > x0 - 4 && *lx0 < x1 + 4 && *ly0 >= y1 - 6 {
                        lim = lim.min(*ly0 - 2);
                    }
                }
                lim.max(y1)
            }
            Side::Left => {
                let mut lim = 0;
                for (lnl, _lx0, ly0, lx1, ly1) in &other_letters {
                    if lnl != nl && *ly1 > y0 - 4 && *ly0 < y1 + 4 && *lx1 <= x0 + 6 {
                        lim = lim.max(*lx1 + 2);
                    }
                }
                lim.min(x0)
            }
            Side::Right => {
                let mut lim = iw;
                for (lnl, lx0, ly0, _lx1, ly1) in &other_letters {
                    if lnl != nl && *ly1 > y0 - 4 && *ly0 < y1 + 4 && *lx0 >= x1 - 6 {
                        lim = lim.min(*lx0 - 2);
                    }
                }
                lim.max(x1)
            }
        }
    };

    let neighbor_limit = |idx: usize, side: Side, boxes: &[[i32; 4]]| -> i32 {
        let [x0, y0, x1, y1] = boxes[idx];
        let bw = (x1 - x0).max(1);
        let bh = (y1 - y0).max(1);
        let margin = 2;
        let mut lim = letter_limit(idx, side, boxes);
        match side {
            Side::Top => {
                for &j in &non_full_idxs {
                    if j == idx {
                        continue;
                    }
                    let [ox0, _oy0, ox1, oy1] = boxes[j];
                    let h_ov = x1.min(ox1) - x0.max(ox0);
                    if (h_ov as f32) > 0.12 * bw.min((ox1 - ox0).max(1)) as f32 && oy1 <= y0 + 10 {
                        lim = lim.max(oy1 + margin);
                    }
                }
                lim.min(y0)
            }
            Side::Bottom => {
                for &j in &non_full_idxs {
                    if j == idx {
                        continue;
                    }
                    let [ox0, oy0, ox1, _oy1] = boxes[j];
                    let h_ov = x1.min(ox1) - x0.max(ox0);
                    if (h_ov as f32) > 0.12 * bw.min((ox1 - ox0).max(1)) as f32 && oy0 >= y1 - 10 {
                        lim = lim.min(oy0 - margin);
                    }
                }
                lim.max(y1)
            }
            Side::Left => {
                for &j in &non_full_idxs {
                    if j == idx {
                        continue;
                    }
                    let [_ox0, oy0, ox1, oy1] = boxes[j];
                    let v_ov = y1.min(oy1) - y0.max(oy0);
                    if (v_ov as f32) > 0.12 * bh.min((oy1 - oy0).max(1)) as f32 && ox1 <= x0 + 10 {
                        lim = lim.max(ox1 + margin);
                    }
                }
                lim.min(x0)
            }
            Side::Right => {
                for &j in &non_full_idxs {
                    if j == idx {
                        continue;
                    }
                    let [ox0, oy0, _ox1, oy1] = boxes[j];
                    let v_ov = y1.min(oy1) - y0.max(oy0);
                    if (v_ov as f32) > 0.12 * bh.min((oy1 - oy0).max(1)) as f32 && ox0 >= x1 - 10 {
                        lim = lim.min(ox0 - margin);
                    }
                }
                lim.max(x1)
            }
        }
    };

    // Pass 0: Recover a panel's own confirmed printed letter in unowned top-left space
    for &idx in &non_full_idxs {
        let nl = panels[idx].norm_label.as_str();
        let Some(&(lx0, ly0, lx1, ly1, lsc)) = primary_letters_px.get(nl) else {
            continue;
        };
        if lsc < 6.0 {
            continue;
        }
        let lcx = 0.5 * (lx0 + lx1) as f32;
        let lcy = 0.5 * (ly0 + ly1) as f32;
        let [x0, y0, x1, y1] = px_boxes[idx];
        if (x0 as f32 <= lcx && lcx <= x1 as f32) && (y0 as f32 <= lcy && lcy <= y1 as f32) {
            continue;
        }
        if !(lcx >= (x0 - (iw as f32 * 0.22) as i32) as f32
            && lcx <= (x1 + 6) as f32
            && lcy >= (y0 - (ih as f32 * 0.12) as i32) as f32
            && lcy <= (y1 + 6) as f32)
        {
            continue;
        }
        if lcx > (x0 + ((x1 - x0) as f32 * 0.45) as i32) as f32
            || lcy > (y0 + ((y1 - y0) as f32 * 0.40) as i32) as f32
        {
            continue;
        }
        let in_other = non_full_idxs.iter().any(|&j| {
            j != idx
                && (px_boxes[j][0] - 2) as f32 <= lcx
                && lcx <= (px_boxes[j][2] + 2) as f32
                && (px_boxes[j][1] - 2) as f32 <= lcy
                && lcy <= (px_boxes[j][3] + 2) as f32
        });
        if in_other {
            continue;
        }
        let nx0 = x0.min((lx0 - 3).max(0));
        let ny0 = y0.min((ly0 - 3).max(0));
        let nx1 = x1.max((lx1 + 3).min(iw));
        let ny1 = y1.max((ly1 + 3).min(ih));
        if box_contains_other_letter(nl, nx0, ny0, nx1, ny1, 2) {
            continue;
        }
        let mut collides = false;
        for &j in &non_full_idxs {
            if j == idx {
                continue;
            }
            let [ox0, oy0, ox1, oy1] = px_boxes[j];
            let inter = (nx1.min(ox1) - nx0.max(ox0)).max(0) * (ny1.min(oy1) - ny0.max(oy0)).max(0);
            let other_a = ((ox1 - ox0) * (oy1 - oy0)).max(1);
            if (inter as f32) > 0.05 * other_a as f32 {
                collides = true;
                break;
            }
        }
        if !collides {
            px_boxes[idx] = [nx0, ny0, nx1, ny1];
        }
    }

    // Pass 1: Order-independent, local-ink-aware active-cut unclipping
    let max_walk_y = 38.min(16.max((ih as f32 * 0.038) as i32));
    let max_walk_x = 38.min(16.max((iw as f32 * 0.038) as i32));
    let max_neighbor_pen_y = 26.min(12.max((ih as f32 * 0.028) as i32));
    let max_neighbor_pen_x = 26.min(12.max((iw as f32 * 0.028) as i32));

    let orig_boxes = px_boxes.clone();
    let mut pass1_boxes = orig_boxes.clone();

    fn active_segments(
        mask_1d: &[bool],
        offset: i32,
        merge_gap: i32,
        dilate: i32,
        lo: i32,
        hi: i32,
    ) -> Vec<(i32, i32)> {
        let idxs: Vec<i32> = mask_1d
            .iter()
            .enumerate()
            .filter_map(|(i, &b)| b.then_some(i as i32))
            .collect();
        if idxs.is_empty() {
            return Vec::new();
        }
        let mut segs = Vec::new();
        let mut s = idxs[0];
        let mut prev = idxs[0];
        for &vi in &idxs[1..] {
            if vi <= prev + merge_gap {
                prev = vi;
            } else {
                segs.push(((offset + s - dilate).max(lo), (offset + prev + 1 + dilate).min(hi)));
                s = vi;
                prev = vi;
            }
        }
        segs.push(((offset + s - dilate).max(lo), (offset + prev + 1 + dilate).min(hi)));
        segs
    }

    fn eval_active_cut_1d<F>(
        edge: i32,
        direction: i32,
        lim_hard: i32,
        lim_neighbor_box: i32,
        max_pen: i32,
        dim_len: i32,
        panel_inner_lim: i32,
        line_ink_fn: F,
    ) -> Option<i32>
    where
        F: Fn(i32) -> i32,
    {
        let probe_out = if direction < 0 { edge - 1 } else { edge };
        let probe_out2 = if direction < 0 { edge - 2 } else { edge + 1 };
        if !(0..dim_len).contains(&probe_out) {
            return None;
        }
        let has_immediate = line_ink_fn(probe_out) > 0;
        let has_1px_out = (0..dim_len).contains(&probe_out2) && line_ink_fn(probe_out2) > 0;
        if !(has_immediate || has_1px_out) {
            return None;
        }

        let mut cur = if has_immediate { probe_out } else { probe_out2 };
        let mut last_ink = cur;
        let mut blank_run = 0;
        let mut terminated = false;

        loop {
            let nxt = cur + direction;
            if (direction < 0 && nxt < lim_hard) || (direction > 0 && nxt >= lim_hard) {
                if (direction < 0 && lim_hard == 0) || (direction > 0 && lim_hard == dim_len) {
                    terminated = true;
                }
                break;
            }
            if line_ink_fn(nxt) > 0 {
                last_ink = nxt;
                blank_run = 0;
            } else {
                blank_run += 1;
                if blank_run >= 2 {
                    terminated = true;
                    break;
                }
            }
            cur = nxt;
        }

        if !terminated {
            return None;
        }
        if direction < 0 && last_ink < lim_neighbor_box - max_pen {
            return None;
        }
        if direction > 0 && last_ink > lim_neighbor_box + max_pen {
            return None;
        }

        let mut outward_gap = 0;
        let mut scan = last_ink + direction;
        while (0..dim_len).contains(&scan) && outward_gap < 28 {
            if line_ink_fn(scan) > 0 {
                break;
            }
            outward_gap += 1;
            scan += direction;
        }
        if !(0..dim_len).contains(&scan) {
            outward_gap = 28;
        }

        // Symmetry check: walk INWARD from `edge`
        let mut in_pos = if direction < 0 { edge } else { edge - 1 };
        let in_step = -direction;
        let mut in_comp_walked = 0;
        let mut in_blank = 0;
        let mut in_gap_start: Option<i32> = None;
        while (0..dim_len).contains(&in_pos) && in_comp_walked < 18 {
            if (direction < 0 && in_pos >= panel_inner_lim)
                || (direction > 0 && in_pos < panel_inner_lim)
            {
                break;
            }
            if line_ink_fn(in_pos) > 0 {
                in_blank = 0;
            } else {
                in_blank += 1;
                if in_blank >= 2 {
                    in_gap_start = Some(in_pos - in_step);
                    break;
                }
            }
            in_pos += in_step;
            in_comp_walked += 1;
        }

        if let Some(gs) = in_gap_start {
            let mut inward_gap = 0;
            let mut gpos = gs;
            while (0..dim_len).contains(&gpos) && inward_gap < 28 {
                if (direction < 0 && gpos >= panel_inner_lim)
                    || (direction > 0 && gpos < panel_inner_lim)
                {
                    break;
                }
                if line_ink_fn(gpos) > 0 {
                    break;
                }
                inward_gap += 1;
                gpos += in_step;
            }
            if inward_gap >= 8 && outward_gap + 2 < inward_gap {
                return None;
            }
        }

        let pad = if outward_gap >= 2 {
            3.min(1.max(outward_gap / 2))
        } else {
            1
        };
        if direction < 0 {
            Some(lim_hard.max(last_ink - pad))
        } else {
            Some(lim_hard.min(last_ink + 1 + pad))
        }
    }

    let row_ink_sum = |y: i32, x_lo: i32, x_hi: i32| -> i32 {
        let ro = (y as usize) * iw_u;
        let mut s = 0i32;
        for x in (x_lo as usize)..(x_hi as usize) {
            s += ink[ro + x] as i32;
        }
        s
    };
    let col_ink_sum = |x: i32, y_lo: i32, y_hi: i32| -> i32 {
        let xu = x as usize;
        let mut s = 0i32;
        for y in (y_lo as usize)..(y_hi as usize) {
            s += ink[y * iw_u + xu] as i32;
        }
        s
    };

    for &idx in &non_full_idxs {
        let [x0, y0, x1, y1] = orig_boxes[idx];
        let nl = panels[idx].norm_label.as_str();
        let c0 = (x1 - 1).min(x0 + 2);
        let c1 = (c0 + 1).max(x1 - 2);
        let r0 = (y1 - 1).min(y0 + 2);
        let r1 = (r0 + 1).max(y1 - 2);

        // TOP edge
        let t_let = letter_limit(idx, Side::Top, &orig_boxes);
        let t_nb = neighbor_limit(idx, Side::Top, &orig_boxes);
        let t_hard = t_let.max(y0 - max_walk_y);
        if y0 > t_hard {
            let by0 = (y0 - 2).max(0) as usize;
            let by1 = (y0 + 2).min(ih) as usize;
            let mut band_sum = 0usize;
            let mut col_any = vec![false; (c1 - c0) as usize];
            for y in by0..by1 {
                let ro = y * iw_u;
                for (ci, x) in (c0 as usize..c1 as usize).enumerate() {
                    if ink[ro + x] > 0 {
                        band_sum += 1;
                        col_any[ci] = true;
                    }
                }
            }
            if band_sum >= 2 {
                let segs = active_segments(&col_any, c0, 8, 4, c0, c1);
                let mut best_y0 = y0;
                for (sx0, sx1) in segs {
                    if let Some(cand) = eval_active_cut_1d(
                        y0,
                        -1,
                        t_hard,
                        t_nb,
                        max_neighbor_pen_y,
                        ih,
                        y1,
                        |yy| row_ink_sum(yy, sx0, sx1),
                    ) {
                        if cand < best_y0 && !box_contains_other_letter(nl, x0, cand, x1, y1, 2) {
                            best_y0 = cand;
                        }
                    }
                }
                pass1_boxes[idx][1] = best_y0;
            }
        }

        // BOTTOM edge
        let b_let = letter_limit(idx, Side::Bottom, &orig_boxes);
        let b_nb = neighbor_limit(idx, Side::Bottom, &orig_boxes);
        let b_hard = b_let.min(y1 + max_walk_y);
        if y1 < b_hard {
            let by0 = (y1 - 2).max(0) as usize;
            let by1 = (y1 + 2).min(ih) as usize;
            let mut band_sum = 0usize;
            let mut col_any = vec![false; (c1 - c0) as usize];
            for y in by0..by1 {
                let ro = y * iw_u;
                for (ci, x) in (c0 as usize..c1 as usize).enumerate() {
                    if ink[ro + x] > 0 {
                        band_sum += 1;
                        col_any[ci] = true;
                    }
                }
            }
            if band_sum >= 2 {
                let segs = active_segments(&col_any, c0, 8, 4, c0, c1);
                let mut best_y1 = y1;
                for (sx0, sx1) in segs {
                    if let Some(cand) = eval_active_cut_1d(
                        y1,
                        1,
                        b_hard,
                        b_nb,
                        max_neighbor_pen_y,
                        ih,
                        y0,
                        |yy| row_ink_sum(yy, sx0, sx1),
                    ) {
                        if cand > best_y1 && !box_contains_other_letter(nl, x0, y0, x1, cand, 2) {
                            best_y1 = cand;
                        }
                    }
                }
                pass1_boxes[idx][3] = best_y1;
            }
        }

        // LEFT edge
        let l_let = letter_limit(idx, Side::Left, &orig_boxes);
        let l_nb = neighbor_limit(idx, Side::Left, &orig_boxes);
        let l_hard = l_let.max(x0 - max_walk_x);
        if x0 > l_hard {
            let bx0 = (x0 - 2).max(0) as usize;
            let bx1 = (x0 + 2).min(iw) as usize;
            let mut band_sum = 0usize;
            let mut row_any = vec![false; (r1 - r0) as usize];
            for (ri, y) in (r0 as usize..r1 as usize).enumerate() {
                let ro = y * iw_u;
                for x in bx0..bx1 {
                    if ink[ro + x] > 0 {
                        band_sum += 1;
                        row_any[ri] = true;
                    }
                }
            }
            if band_sum >= 2 {
                let segs = active_segments(&row_any, r0, 8, 4, r0, r1);
                let mut best_x0 = x0;
                for (sy0, sy1) in segs {
                    if let Some(cand) = eval_active_cut_1d(
                        x0,
                        -1,
                        l_hard,
                        l_nb,
                        max_neighbor_pen_x,
                        iw,
                        x1,
                        |xx| col_ink_sum(xx, sy0, sy1),
                    ) {
                        if cand < best_x0 && !box_contains_other_letter(nl, cand, y0, x1, y1, 2) {
                            best_x0 = cand;
                        }
                    }
                }
                pass1_boxes[idx][0] = best_x0;
            }
        }

        // RIGHT edge
        let r_let = letter_limit(idx, Side::Right, &orig_boxes);
        let r_nb = neighbor_limit(idx, Side::Right, &orig_boxes);
        let r_hard = r_let.min(x1 + max_walk_x);
        if x1 < r_hard {
            let bx0 = (x1 - 2).max(0) as usize;
            let bx1 = (x1 + 2).min(iw) as usize;
            let mut band_sum = 0usize;
            let mut row_any = vec![false; (r1 - r0) as usize];
            for (ri, y) in (r0 as usize..r1 as usize).enumerate() {
                let ro = y * iw_u;
                for x in bx0..bx1 {
                    if ink[ro + x] > 0 {
                        band_sum += 1;
                        row_any[ri] = true;
                    }
                }
            }
            if band_sum >= 2 {
                let segs = active_segments(&row_any, r0, 8, 4, r0, r1);
                let mut best_x1 = x1;
                for (sy0, sy1) in segs {
                    if let Some(cand) = eval_active_cut_1d(
                        x1,
                        1,
                        r_hard,
                        r_nb,
                        max_neighbor_pen_x,
                        iw,
                        x0,
                        |xx| col_ink_sum(xx, sy0, sy1),
                    ) {
                        if cand > best_x1 && !box_contains_other_letter(nl, x0, y0, cand, y1, 2) {
                            best_x1 = cand;
                        }
                    }
                }
                pass1_boxes[idx][2] = best_x1;
            }
        }
    }

    px_boxes = pass1_boxes;

    // Pass 2: Capture small unowned exterior edge labels / colorbars + kissing-edge pad
    let mut owned_mask = vec![0u8; iw_u * ih_u];
    for &j in &non_full_idxs {
        let [ox0, oy0, ox1, oy1] = px_boxes[j];
        for y in (oy0 as usize)..(oy1 as usize) {
            let ro = y * iw_u;
            for x in (ox0 as usize)..(ox1 as usize) {
                owned_mask[ro + x] = 1;
            }
        }
    }
    let unowned_ink: Vec<u8> = ink
        .iter()
        .zip(owned_mask.iter())
        .map(|(&i, &o)| if i > 0 && o == 0 { 1 } else { 0 })
        .collect();

    let perim_reach_y = 28.min(14.max((ih as f32 * 0.028) as i32));
    let perim_reach_x = 28.min(14.max((iw as f32 * 0.028) as i32));

    let rect_sum = |buf: &[u8], rx0: i32, ry0: i32, rx1: i32, ry1: i32| -> usize {
        if rx1 <= rx0 || ry1 <= ry0 {
            return 0;
        }
        let mut s = 0usize;
        for y in (ry0.max(0) as usize)..(ry1.min(ih) as usize) {
            let ro = y * iw_u;
            for x in (rx0.max(0) as usize)..(rx1.min(iw) as usize) {
                s += buf[ro + x] as usize;
            }
        }
        s
    };

    for &idx in &non_full_idxs {
        let [mut x0, mut y0, mut x1, mut y1] = px_boxes[idx];
        let nl = panels[idx].norm_label.as_str();

        // TOP unowned exterior strip
        let t_nb = neighbor_limit(idx, Side::Top, &px_boxes);
        if y0 > t_nb {
            let lo_y = t_nb.max(y0 - perim_reach_y);
            if rect_sum(&unowned_ink, x0, lo_y, x1, y0) >= 10 {
                let mut y_min = i32::MAX;
                let mut y_max = -1;
                for y in lo_y..y0 {
                    if rect_sum(&unowned_ink, x0, y, x1, y + 1) > 0 {
                        y_min = y_min.min(y);
                        y_max = y_max.max(y);
                    }
                }
                if y_max >= y_min {
                    let gap_to_panel = y0 - 1 - y_max;
                    let band_thick = y_max - y_min + 1;
                    let is_perim = t_nb == 0 && y0 <= perim_reach_y;
                    let far_gap = y_min - t_nb;
                    if (is_perim || (gap_to_panel <= 12 && band_thick <= 22 && far_gap >= gap_to_panel))
                        && !box_contains_other_letter(nl, x0, t_nb.max(y_min - 2), x1, y1, 2)
                    {
                        let pad = if t_nb > 0 { 3.min(1.max(far_gap / 2)) } else { 2 };
                        y0 = t_nb.max(y_min - pad);
                    }
                }
            }
        }

        // BOTTOM unowned exterior strip
        let b_nb = neighbor_limit(idx, Side::Bottom, &px_boxes);
        if y1 < b_nb {
            let hi_y = b_nb.min(y1 + perim_reach_y);
            if rect_sum(&unowned_ink, x0, y1, x1, hi_y) >= 10 {
                let mut y_min = i32::MAX;
                let mut y_max = -1;
                for y in y1..hi_y {
                    if rect_sum(&unowned_ink, x0, y, x1, y + 1) > 0 {
                        y_min = y_min.min(y);
                        y_max = y_max.max(y);
                    }
                }
                if y_max >= y_min {
                    let gap_to_panel = y_min - y1;
                    let band_thick = y_max - y_min + 1;
                    let is_perim = b_nb == ih && (ih - y1) <= perim_reach_y;
                    let left_spill =
                        rect_sum(&unowned_ink, (x0 - 24).max(0), y_min, (x0 - 4).max(0), y_max + 1);
                    let right_spill =
                        rect_sum(&unowned_ink, (x1 + 4).min(iw), y_min, (x1 + 24).min(iw), y_max + 1);
                    let spills_sideways = left_spill >= 18 || right_spill >= 18;
                    if !spills_sideways && (is_perim || (gap_to_panel <= 12 && band_thick <= 22)) {
                        let far_gap = b_nb - (y_max + 1);
                        if (is_perim || far_gap >= gap_to_panel)
                            && !box_contains_other_letter(nl, x0, y0, x1, b_nb.min(y_max + 3), 2)
                        {
                            let pad = if b_nb < ih { 3.min(1.max(far_gap / 2)) } else { 2 };
                            y1 = b_nb.min(y_max + 1 + pad);
                        }
                    }
                }
            }
        }

        // LEFT unowned exterior strip
        let l_nb = neighbor_limit(idx, Side::Left, &px_boxes);
        if x0 > l_nb {
            let lo_x = l_nb.max(x0 - perim_reach_x);
            if rect_sum(&unowned_ink, lo_x, y0, x0, y1) >= 10 {
                let mut x_min = i32::MAX;
                let mut x_max = -1;
                for x in lo_x..x0 {
                    if rect_sum(&unowned_ink, x, y0, x + 1, y1) > 0 {
                        x_min = x_min.min(x);
                        x_max = x_max.max(x);
                    }
                }
                if x_max >= x_min {
                    let gap_to_panel = x0 - 1 - x_max;
                    let band_thick = x_max - x_min + 1;
                    let is_perim = l_nb == 0 && x0 <= perim_reach_x;
                    let far_gap = x_min - l_nb;
                    if (is_perim || (gap_to_panel <= 12 && band_thick <= 24 && far_gap >= gap_to_panel))
                        && !box_contains_other_letter(nl, l_nb.max(x_min - 2), y0, x1, y1, 2)
                    {
                        let pad = if l_nb > 0 { 3.min(1.max(far_gap / 2)) } else { 2 };
                        x0 = l_nb.max(x_min - pad);
                    }
                }
            }
        }

        // RIGHT unowned exterior strip
        let r_nb = neighbor_limit(idx, Side::Right, &px_boxes);
        if x1 < r_nb {
            let hi_x = r_nb.min(x1 + perim_reach_x);
            if rect_sum(&unowned_ink, x1, y0, hi_x, y1) >= 10 {
                let mut x_min = i32::MAX;
                let mut x_max = -1;
                for x in x1..hi_x {
                    if rect_sum(&unowned_ink, x, y0, x + 1, y1) > 0 {
                        x_min = x_min.min(x);
                        x_max = x_max.max(x);
                    }
                }
                if x_max >= x_min {
                    let gap_to_panel = x_min - x1;
                    let band_thick = x_max - x_min + 1;
                    let is_perim = r_nb == iw && (iw - x1) <= perim_reach_x;
                    let far_gap = r_nb - (x_max + 1);
                    if (is_perim || (gap_to_panel <= 12 && band_thick <= 24 && far_gap >= gap_to_panel))
                        && !box_contains_other_letter(nl, x0, y0, r_nb.min(x_max + 3), y1, 2)
                    {
                        let pad = if r_nb < iw { 3.min(1.max(far_gap / 2)) } else { 2 };
                        x1 = r_nb.min(x_max + 1 + pad);
                    }
                }
            }
        }

        // Gentle 2px breathing pad on kissing edges
        px_boxes[idx] = [x0, y0, x1, y1];
        let t_nb2 = neighbor_limit(idx, Side::Top, &px_boxes);
        if y0 - t_nb2 >= 4
            && rect_sum(&ink, x0, y0, x1, (y0 + 2).min(ih)) >= 4
            && rect_sum(&ink, x0, (y0 - 3).max(0), x1, y0) == 0
        {
            y0 = t_nb2.max(y0 - 2);
        }
        let b_nb2 = neighbor_limit(idx, Side::Bottom, &px_boxes);
        if b_nb2 - y1 >= 4
            && rect_sum(&ink, x0, (y1 - 2).max(0), x1, y1) >= 4
            && rect_sum(&ink, x0, y1, x1, (y1 + 3).min(ih)) == 0
        {
            y1 = b_nb2.min(y1 + 2);
        }
        let l_nb2 = neighbor_limit(idx, Side::Left, &px_boxes);
        if x0 - l_nb2 >= 4
            && rect_sum(&ink, x0, y0, (x0 + 2).min(iw), y1) >= 4
            && rect_sum(&ink, (x0 - 3).max(0), y0, x0, y1) == 0
        {
            x0 = l_nb2.max(x0 - 2);
        }
        let r_nb2 = neighbor_limit(idx, Side::Right, &px_boxes);
        if r_nb2 - x1 >= 4
            && rect_sum(&ink, (x1 - 2).max(0), y0, x1, y1) >= 4
            && rect_sum(&ink, x1, y0, (x1 + 3).min(iw), y1) == 0
        {
            x1 = r_nb2.min(x1 + 2);
        }

        px_boxes[idx] = [x0, y0, x1, y1];
    }

    // Pass 3a: Sole full-width bottom panel legend absorption
    let max_y1 = non_full_idxs
        .iter()
        .map(|&i| px_boxes[i][3])
        .max()
        .unwrap_or(0);
    let bottom_cands: Vec<usize> = non_full_idxs
        .iter()
        .copied()
        .filter(|&i| px_boxes[i][3] >= max_y1 - (ih as f32 * 0.04) as i32)
        .collect();
    if bottom_cands.len() == 1 {
        let bidx = bottom_cands[0];
        let [bx0, _by0, bx1, by1] = px_boxes[bidx];
        if (bx1 - bx0) as f32 / iw as f32 >= 0.72 && (ih - by1) >= (ih as f32 * 0.04) as i32 {
            if rect_sum(&ink, 0, by1, iw, ih) >= 80 {
                let has_other_letter_below = other_letters
                    .iter()
                    .any(|(lnl, _, ly0, _, _)| lnl != &panels[bidx].norm_label && *ly0 >= by1 - 4);
                if !has_other_letter_below {
                    let mut x_min = iw;
                    let mut x_max = 0;
                    let mut y_max = by1;
                    for y in (by1 as usize)..ih_u {
                        let ro = y * iw_u;
                        for x in 0..iw_u {
                            if ink[ro + x] > 0 {
                                x_min = x_min.min(x as i32);
                                x_max = x_max.max(x as i32);
                                y_max = y_max.max(y as i32);
                            }
                        }
                    }
                    if x_max >= x_min && (x_max - x_min) as f32 / iw.max(1) as f32 >= 0.45 {
                        px_boxes[bidx][3] = ih.min(y_max + 3);
                        px_boxes[bidx][0] = bx0.min((x_min - 3).max(0));
                        px_boxes[bidx][2] = bx1.max((x_max + 3).min(iw));
                    }
                }
            }
        }
    }

    // Pass 3b: Unique-owner companion sub-view absorption
    let all_expected_present = expected_panels.map_or(true, |ep| non_full_idxs.len() >= ep.len());
    if all_expected_present && non_full_idxs.len() >= 2 {
        let mut owned2 = vec![0u8; iw_u * ih_u];
        for &j in &non_full_idxs {
            let [ox0, oy0, ox1, oy1] = px_boxes[j];
            for y in ((oy0 - 2).max(0) as usize)..((oy1 + 2).min(ih) as usize) {
                let ro = y * iw_u;
                for x in ((ox0 - 2).max(0) as usize)..((ox1 + 2).min(iw) as usize) {
                    owned2[ro + x] = 1;
                }
            }
        }
        let mut unowned2 = vec![0u8; iw_u * ih_u];
        let mut unowned2_sum = 0usize;
        for i in 0..(iw_u * ih_u) {
            if ink[i] > 0 && owned2[i] == 0 {
                unowned2[i] = 1;
                unowned2_sum += 1;
            }
        }

        if unowned2_sum >= 120 {
            let k_sz = (11usize.max(21usize.min((iw_u.min(ih_u) as f32 * 0.018) as usize))) | 1;
            let closed = morph_close_square(&unowned2, iw_u, ih_u, k_sz);
            let mut closed_img = GrayImage::new(iw_u as u32, ih_u as u32);
            for y in 0..ih_u {
                let ro = y * iw_u;
                for x in 0..iw_u {
                    if closed[ro + x] > 0 {
                        closed_img.put_pixel(x as u32, y as u32, Luma([255u8]));
                    }
                }
            }
            let cc = connected_components(&closed_img, Connectivity::Eight, Luma([0u8]));
            let mut max_lbl = 0u32;
            for p in cc.pixels() {
                max_lbl = max_lbl.max(p[0]);
            }

            #[derive(Clone)]
            struct Island {
                ux0: i32,
                uy0: i32,
                ux1: i32,
                uy1: i32,
                ink_cnt: usize,
            }
            let mut islands = vec![
                Island {
                    ux0: i32::MAX,
                    uy0: i32::MAX,
                    ux1: -1,
                    uy1: -1,
                    ink_cnt: 0,
                };
                max_lbl as usize + 1
            ];
            for y in 0..ih_u {
                let ro = y * iw_u;
                for x in 0..iw_u {
                    if unowned2[ro + x] == 0 {
                        continue;
                    }
                    let lbl = cc.get_pixel(x as u32, y as u32)[0] as usize;
                    if lbl == 0 {
                        continue;
                    }
                    let isl = &mut islands[lbl];
                    isl.ux0 = isl.ux0.min(x as i32);
                    isl.uy0 = isl.uy0.min(y as i32);
                    isl.ux1 = isl.ux1.max(x as i32 + 1);
                    isl.uy1 = isl.uy1.max(y as i32 + 1);
                    isl.ink_cnt += 1;
                }
            }

            for isl in islands.into_iter().skip(1) {
                if isl.ink_cnt < 100 || isl.ux1 <= isl.ux0 || isl.uy1 <= isl.uy0 {
                    continue;
                }
                let (ux0, uy0, ux1, uy1) = (isl.ux0, isl.uy0, isl.ux1, isl.uy1);
                let uw = ux1 - ux0;
                let uh = uy1 - uy0;
                let u_area = (uw as i64) * (uh as i64);

                let contains_any_letter = other_letters.iter().any(|(_, lx0, ly0, lx1, ly1)| {
                    let lcx = 0.5 * (*lx0 + *lx1) as f32;
                    let lcy = 0.5 * (*ly0 + *ly1) as f32;
                    (ux0 - 8) as f32 <= lcx
                        && lcx <= (ux1 + 8) as f32
                        && (uy0 - 8) as f32 <= lcy
                        && lcy <= (uy1 + 8) as f32
                });
                if contains_any_letter {
                    continue;
                }

                let try_unique_owner = |right_mode: bool, boxes: &[[i32; 4]]| -> Option<usize> {
                    let mut cands: Vec<(i32, usize)> = Vec::new();
                    for &j in &non_full_idxs {
                        let [bx0, by0, bx1, by1] = boxes[j];
                        if right_mode {
                            let gap = ux0 - bx1;
                            if !(-8..=(iw as f32 * 0.12) as i32).contains(&gap) {
                                continue;
                            }
                            let v_ov = by1.min(uy1) - by0.max(uy0);
                            if (v_ov as f32) < 0.45 * uh as f32 {
                                continue;
                            }
                            if uy0 < by0 - (ih as f32 * 0.04) as i32
                                || uy1 > by1 + (ih as f32 * 0.04) as i32
                            {
                                continue;
                            }
                            cands.push((gap.max(0), j));
                        } else {
                            let gap = uy0 - by1;
                            if !(-8..=(ih as f32 * 0.08) as i32).contains(&gap) {
                                continue;
                            }
                            let h_ov = bx1.min(ux1) - bx0.max(ux0);
                            if (h_ov as f32) < 0.45 * uw as f32 {
                                continue;
                            }
                            if ux0 < bx0 - (iw as f32 * 0.04) as i32
                                || ux1 > bx1 + (iw as f32 * 0.04) as i32
                            {
                                continue;
                            }
                            cands.push((gap.max(0), j));
                        }
                    }
                    if cands.len() != 1 {
                        return None;
                    }
                    let owner = cands[0].1;
                    let [bx0, by0, bx1, by1] = boxes[owner];
                    let p_area = ((bx1 - bx0) as i64 * (by1 - by0) as i64).max(1);
                    if (u_area as f64) > 1.40 * (p_area as f64) {
                        return None;
                    }
                    if !right_mode {
                        let above_panels: Vec<usize> = non_full_idxs
                            .iter()
                            .copied()
                            .filter(|&k| {
                                boxes[k][3] <= uy0 + 12
                                    && ((boxes[k][2].min(ux1) - boxes[k][0].max(ux0)) as f32)
                                        > 0.18 * uw.min((boxes[k][2] - boxes[k][0]).max(1)) as f32
                            })
                            .collect();
                        if above_panels.len() != 1 || above_panels[0] != owner {
                            return None;
                        }
                    } else {
                        let left_panels: Vec<usize> = non_full_idxs
                            .iter()
                            .copied()
                            .filter(|&k| {
                                boxes[k][2] <= ux0 + 12
                                    && ((boxes[k][3].min(uy1) - boxes[k][1].max(uy0)) as f32)
                                        > 0.18 * uh.min((boxes[k][3] - boxes[k][1]).max(1)) as f32
                            })
                            .collect();
                        if left_panels.len() != 1 || left_panels[0] != owner {
                            return None;
                        }
                    }

                    let nx0 = bx0.min((ux0 - 3).max(0));
                    let ny0 = by0.min((uy0 - 3).max(0));
                    let nx1 = bx1.max((ux1 + 3).min(iw));
                    let ny1 = by1.max((uy1 + 3).min(ih));
                    let nl = panels[owner].norm_label.as_str();
                    if box_contains_other_letter(nl, nx0, ny0, nx1, ny1, 2) {
                        return None;
                    }
                    for &k in &non_full_idxs {
                        if k == owner {
                            continue;
                        }
                        let [ox0, oy0, ox1, oy1] = boxes[k];
                        let ix0 = nx0.max(ox0);
                        let iy0 = ny0.max(oy0);
                        let ix1 = nx1.min(ox1);
                        let iy1 = ny1.min(oy1);
                        let inter = (ix1 - ix0).max(0) * (iy1 - iy0).max(0);
                        if inter <= 0 {
                            continue;
                        }
                        let other_a = ((ox1 - ox0) * (oy1 - oy0)).max(1);
                        if (inter as f32) > 0.025 * other_a as f32
                            || rect_sum(&ink, ix0, iy0, ix1, iy1) > 25
                        {
                            return None;
                        }
                    }
                    Some(owner)
                };

                let owner = try_unique_owner(true, &px_boxes)
                    .or_else(|| try_unique_owner(false, &px_boxes));
                if let Some(owner) = owner {
                    let [bx0, by0, bx1, by1] = px_boxes[owner];
                    px_boxes[owner] = [
                        bx0.min((ux0 - 3).max(0)),
                        by0.min((uy0 - 3).max(0)),
                        bx1.max((ux1 + 3).min(iw)),
                        by1.max((uy1 + 3).min(ih)),
                    ];
                }
            }
        }
    }

    panels
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let [bx0, by0, bx1, by1] = px_boxes[i];
            let rel = [
                bx0 as f32 / iw as f32,
                by0 as f32 / ih as f32,
                bx1 as f32 / iw as f32,
                by1 as f32 / ih as f32,
            ];
            let mut copy = p.clone();
            copy.bbox = rel_to_page(rel, fig_bbox);
            copy
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_panel(lbl: &str, bbox: [f32; 4], method: &str) -> PanelData {
        PanelData {
            id: format!("fig_1_{}", lbl.to_ascii_lowercase()),
            label: lbl.to_string(),
            norm_label: lbl.to_ascii_lowercase(),
            bbox,
            label_bbox: None,
            subcaption: String::new(),
            detection_method: method.to_string(),
            confidence: 0.9,
            mention_ids: Vec::new(),
        }
    }

    #[test]
    fn verify_panels_detects_missing_and_swallowed_letters() {
        let rgb = RgbImage::from_pixel(200, 200, image::Rgb([255, 255, 255]));
        let fig_bbox = [0.0, 0.0, 1.0, 1.0];
        let panels = vec![
            make_panel("A", [0.0, 0.0, 0.95, 0.95], "neural+vector"),
            make_panel("B", [0.55, 0.05, 0.95, 0.45], "neural+vector"),
        ];
        let letters = vec![
            PhysicalLetter {
                label: "A".into(),
                norm_label: "a".into(),
                cx: 0.05,
                cy: 0.05,
                bbox: [0.03, 0.03, 0.07, 0.07],
                score: 9.0,
                source: "vector".into(),
                is_prime: false,
            },
            PhysicalLetter {
                label: "B".into(),
                norm_label: "b".into(),
                cx: 0.60,
                cy: 0.10,
                bbox: [0.58, 0.08, 0.62, 0.12],
                score: 9.0,
                source: "vector".into(),
                is_prime: false,
            },
        ];
        let expected = vec!["A".into(), "B".into(), "C".into()];
        let report = verify_panels(&rgb, fig_bbox, &expected, &panels, &letters);
        assert!(!report.passed);
        assert_eq!(report.missing_expected, vec!["C"]);
        assert!(!report.swallowed_letters.is_empty());
        assert!(!report.deep_nestings.is_empty());

        // Now trim nested boxes and verify B is no longer swallowed
        let trimmed = trim_nested_panel_boxes(&panels, fig_bbox, &letters);
        assert!(trimmed[0].bbox[2] <= 0.56);
    }

    #[test]
    fn verify_panels_clean_two_panel_passes() {
        let mut rgb = RgbImage::from_pixel(200, 100, image::Rgb([255, 255, 255]));
        for y in 20..80 {
            for x in 15..85 {
                rgb.put_pixel(x, y, image::Rgb([20, 20, 20]));
            }
            for x in 115..185 {
                rgb.put_pixel(x, y, image::Rgb([20, 20, 20]));
            }
        }
        let fig_bbox = [0.0, 0.0, 1.0, 1.0];
        let panels = vec![
            make_panel("a", [0.02, 0.05, 0.48, 0.95], "neural+vector"),
            make_panel("b", [0.52, 0.05, 0.98, 0.95], "neural+vector"),
        ];
        let letters = vec![
            PhysicalLetter {
                label: "a".into(),
                norm_label: "a".into(),
                cx: 0.05,
                cy: 0.10,
                bbox: [0.03, 0.08, 0.07, 0.12],
                score: 9.0,
                source: "vector".into(),
                is_prime: false,
            },
            PhysicalLetter {
                label: "b".into(),
                norm_label: "b".into(),
                cx: 0.55,
                cy: 0.10,
                bbox: [0.53, 0.08, 0.57, 0.12],
                score: 9.0,
                source: "vector".into(),
                is_prime: false,
            },
        ];
        let expected = vec!["a".into(), "b".into()];
        let report = verify_panels(&rgb, fig_bbox, &expected, &panels, &letters);
        assert!(report.passed, "expected pass, issues: {:?}", report.issues);
        assert!(report.ink_coverage > 0.95);
    }
}
