use std::collections::{HashMap, HashSet};
use std::io::Cursor;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STD;
use image::imageops::FilterType;
use image::{DynamicImage, ImageFormat, RgbImage};
use lit_core::models::{FigureData, PanelData};
use lit_pdf::PdfEngine;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tracing::{info, warn};

use crate::figures::parse_caption_panels;
use crate::neural_panels::{
    LabelCandidate, NeuralModels, attach_labels_to_proposals, detect_vector_labels,
    get_neural_models,
};
use crate::ocr::{PanelOcrEngine, load_default_ocr};
use crate::panel_verifier::{
    VerificationReport, expand_clipped_panel_edges, extract_physical_letters,
    trim_nested_panel_boxes, verify_panels,
};
use crate::pipeline::raw_page_to_input_page;

pub const DEFAULT_OPENAI_VISION_MODEL: &str = "gpt-5.4-mini";

/// Diagnostic summary returned alongside closed-loop VLM panel refinement.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct VlmRefineMeta {
    pub baseline_severity: f32,
    pub baseline_issues: Vec<String>,
    pub v1_severity: f32,
    pub v1_issues: Vec<String>,
    pub retried: bool,
    pub v2_severity: Option<f32>,
    pub v2_issues: Option<Vec<String>>,
    pub chosen_severity: f32,
    pub cost_usd: f64,
    pub n_high_conf_proposals: usize,
    pub kept_baseline: bool,
    pub error: Option<String>,
}

const PALETTE: [[u8; 3]; 10] = [
    [220, 50, 47],
    [38, 139, 210],
    [42, 161, 152],
    [133, 153, 0],
    [181, 137, 0],
    [211, 54, 130],
    [108, 113, 196],
    [203, 75, 22],
    [0, 140, 100],
    [160, 50, 180],
];

/// Compact 5x7 pixel bitmap glyphs for OS-independent overlay labels (`0-9`, `A-Z`, `#`).
fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch.to_ascii_uppercase() {
        '0' => [0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110],
        '1' => [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        '2' => [0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111],
        '3' => [0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110],
        '4' => [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010],
        '5' => [0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110],
        '6' => [0b01110, 0b10000, 0b11110, 0b10001, 0b10001, 0b10001, 0b01110],
        '7' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000],
        '8' => [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110],
        '9' => [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00001, 0b01110],
        '#' => [0b01010, 0b01010, 0b11111, 0b01010, 0b11111, 0b01010, 0b01010],
        'A' => [0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        'B' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110],
        'C' => [0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110],
        'D' => [0b11110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b11110],
        'E' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111],
        'F' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000],
        'G' => [0b01110, 0b10001, 0b10000, 0b10111, 0b10001, 0b10001, 0b01110],
        'H' => [0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        'I' => [0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        'J' => [0b00111, 0b00010, 0b00010, 0b00010, 0b10010, 0b10010, 0b01100],
        'K' => [0b10001, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010, 0b10001],
        'L' => [0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111],
        'M' => [0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001],
        'N' => [0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001],
        'O' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        'P' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000],
        'Q' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10101, 0b10010, 0b01101],
        'R' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001],
        'S' => [0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110],
        'T' => [0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100],
        'U' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        'V' => [0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b01010, 0b00100],
        'W' => [0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b11011, 0b10001],
        'X' => [0b10001, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b10001],
        'Y' => [0b10001, 0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100],
        'Z' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111],
        _ => [0, 0, 0, 0, 0, 0, 0],
    }
}

fn blend_pixel(img: &mut RgbImage, x: i32, y: i32, color: [u8; 3], alpha: f32) {
    if x < 0 || y < 0 || x >= img.width() as i32 || y >= img.height() as i32 {
        return;
    }
    let px = img.get_pixel_mut(x as u32, y as u32);
    let inv = 1.0 - alpha;
    px[0] = (px[0] as f32 * inv + color[0] as f32 * alpha).round().clamp(0.0, 255.0) as u8;
    px[1] = (px[1] as f32 * inv + color[1] as f32 * alpha).round().clamp(0.0, 255.0) as u8;
    px[2] = (px[2] as f32 * inv + color[2] as f32 * alpha).round().clamp(0.0, 255.0) as u8;
}

fn fill_rect_alpha(img: &mut RgbImage, x0: i32, y0: i32, x1: i32, y1: i32, color: [u8; 3], alpha: f32) {
    let bx0 = x0.max(0);
    let by0 = y0.max(0);
    let bx1 = x1.min(img.width() as i32);
    let by1 = y1.min(img.height() as i32);
    for y in by0..by1 {
        for x in bx0..bx1 {
            blend_pixel(img, x, y, color, alpha);
        }
    }
}

fn stroke_rect(img: &mut RgbImage, x0: i32, y0: i32, x1: i32, y1: i32, color: [u8; 3], thickness: i32) {
    let t = thickness.max(1);
    fill_rect_alpha(img, x0, y0, x1, y0 + t, color, 1.0);
    fill_rect_alpha(img, x0, y1 - t, x1, y1, color, 1.0);
    fill_rect_alpha(img, x0, y0, x0 + t, y1, color, 1.0);
    fill_rect_alpha(img, x1 - t, y0, x1, y1, color, 1.0);
}

fn draw_bitmap_text(img: &mut RgbImage, x: i32, y: i32, text: &str, color: [u8; 3], scale: i32) {
    let s = scale.max(1);
    let mut cx = x;
    for ch in text.chars() {
        let rows = glyph_5x7(ch);
        for (ry, &bits) in rows.iter().enumerate() {
            for rx in 0..5 {
                if (bits & (1 << (4 - rx))) != 0 {
                    fill_rect_alpha(
                        img,
                        cx + rx * s,
                        y + ry as i32 * s,
                        cx + (rx + 1) * s,
                        y + (ry as i32 + 1) * s,
                        color,
                        1.0,
                    );
                }
            }
        }
        cx += 6 * s;
    }
}

/// Draw a semi-transparent cyan `0..1000` coordinate grid with numeric margin ticks onto an RGB crop.
pub fn add_internal_grid(rgb: &RgbImage) -> RgbImage {
    let mut out = rgb.clone();
    let iw = out.width() as i32;
    let ih = out.height() as i32;
    let scale = if iw.min(ih) >= 850 { 2 } else { 1 };
    let line_alpha = 70.0_f32 / 255.0_f32;
    let cyan = [0u8, 180u8, 220u8];
    let text_col = [0u8, 110u8, 150u8];

    for v in (100..1000).step_by(100) {
        let px = ((v as f32 / 1000.0) * iw as f32).round() as i32;
        let py = ((v as f32 / 1000.0) * ih as f32).round() as i32;
        for y in 0..ih {
            blend_pixel(&mut out, px, y, cyan, line_alpha);
        }
        for x in 0..iw {
            blend_pixel(&mut out, x, py, cyan, line_alpha);
        }
        let lbl = v.to_string();
        let tw = (lbl.len() as i32) * 6 * scale;
        let th = 7 * scale;
        fill_rect_alpha(
            &mut out,
            px - tw / 2 - 2,
            2,
            px + tw / 2 + 2,
            2 + th + 4,
            [255, 255, 255],
            195.0 / 255.0,
        );
        draw_bitmap_text(&mut out, px - tw / 2, 4, &lbl, text_col, scale);

        fill_rect_alpha(
            &mut out,
            2,
            py - th / 2 - 2,
            2 + tw + 4,
            py + th / 2 + 2,
            [255, 255, 255],
            195.0 / 255.0,
        );
        draw_bitmap_text(&mut out, 4, py - th / 2, &lbl, text_col, scale);
    }

    out
}

/// Draw colored labeled panel boxes on top of the cyan 0..1000 grid for visual self-critique.
pub fn draw_critique_overlay(rgb: &RgbImage, fig_bbox: [f32; 4], panels: &[PanelData]) -> RgbImage {
    let mut vis = add_internal_grid(rgb);
    let iw = vis.width() as i32;
    let ih = vis.height() as i32;
    let [fx0, fy0, fx1, fy1] = fig_bbox;
    let fw = (fx1 - fx0).max(1e-5);
    let fh = (fy1 - fy0).max(1e-5);
    let scale = if iw.min(ih) >= 700 { 2 } else { 1 };

    let mut rects: Vec<(i32, i32, i32, i32, [u8; 3], &str)> = Vec::new();
    for (idx, p) in panels.iter().enumerate() {
        let col = PALETTE[idx % PALETTE.len()];
        let x0 = (((p.bbox[0] - fx0) / fw * iw as f32).round() as i32).clamp(0, iw - 1);
        let y0 = (((p.bbox[1] - fy0) / fh * ih as f32).round() as i32).clamp(0, ih - 1);
        let x1 = (((p.bbox[2] - fx0) / fw * iw as f32).round() as i32).clamp(x0 + 2, iw - 1);
        let y1 = (((p.bbox[3] - fy0) / fh * ih as f32).round() as i32).clamp(y0 + 2, ih - 1);
        fill_rect_alpha(&mut vis, x0, y0, x1, y1, col, 0.14);
        rects.push((x0, y0, x1, y1, col, p.label.as_str()));
    }

    for (x0, y0, x1, y1, col, lbl) in rects {
        stroke_rect(&mut vis, x0, y0, x1, y1, col, 3);
        let tw = (lbl.chars().count().max(1) as i32) * 6 * scale;
        let th = 7 * scale;
        fill_rect_alpha(&mut vis, x0, y0, x0 + tw + 10, y0 + th + 8, col, 1.0);
        draw_bitmap_text(&mut vis, x0 + 5, y0 + 4, lbl, [255, 255, 255], scale);
    }

    vis
}

/// Resize an RGB image so its longest side is at most `max_dim`, encode as PNG, and return Base64.
pub fn encode_png_b64(rgb: &RgbImage, max_dim: u32) -> Result<String> {
    let w = rgb.width();
    let h = rgb.height();
    let max_side = w.max(h);
    let img = if max_side > max_dim && max_dim > 0 {
        let scale = max_dim as f32 / max_side as f32;
        let nw = ((w as f32 * scale) as u32).max(1);
        let nh = ((h as f32 * scale) as u32).max(1);
        image::imageops::resize(rgb, nw, nh, FilterType::Triangle)
    } else {
        rgb.clone()
    };

    let mut buf = Cursor::new(Vec::new());
    DynamicImage::ImageRgb8(img)
        .write_to(&mut buf, ImageFormat::Png)
        .context("PNG encoding failed")?;
    Ok(BASE64_STD.encode(buf.into_inner()))
}

fn openai_som_schema() -> Value {
    json!({
        "type": "json_schema",
        "json_schema": {
            "name": "figure_panels_som",
            "strict": true,
            "schema": {
                "type": "object",
                "properties": {
                    "panels": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "label": {"type": "string"},
                                "letter_x": {"type": "integer"},
                                "letter_y": {"type": "integer"},
                                "box_ids": {"type": "array", "items": {"type": "integer"}},
                                "use_custom_box": {"type": "boolean"},
                                "ymin": {"type": "integer"},
                                "xmin": {"type": "integer"},
                                "ymax": {"type": "integer"},
                                "xmax": {"type": "integer"}
                            },
                            "required": [
                                "label",
                                "letter_x",
                                "letter_y",
                                "box_ids",
                                "use_custom_box",
                                "ymin",
                                "xmin",
                                "ymax",
                                "xmax"
                            ],
                            "additionalProperties": false
                        }
                    }
                },
                "required": ["panels"],
                "additionalProperties": false
            }
        }
    })
}

fn call_openai_json(
    api_key: &str,
    model: &str,
    prompt: &str,
    img_rgb: &RgbImage,
    effort: &str,
) -> Result<(Value, f64)> {
    let b64 = encode_png_b64(img_rgb, 1024)?;
    let mut payload = json!({
        "model": model,
        "messages": [
            {
                "role": "user",
                "content": [
                    {"type": "text", "text": prompt},
                    {"type": "image_url", "image_url": {"url": format!("data:image/png;base64,{b64}"), "detail": "high"}}
                ]
            }
        ],
        "response_format": openai_som_schema()
    });
    if model.starts_with("gpt-5") {
        payload["reasoning_effort"] = json!(effort);
    } else {
        payload["temperature"] = json!(0.0);
    }

    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(75))
        .build()
        .context("Failed to build reqwest client")?;

    let resp = client
        .post("https://api.openai.com/v1/chat/completions")
        .header("Authorization", format!("Bearer {api_key}"))
        .header("Content-Type", "application/json")
        .json(&payload)
        .send()
        .context("OpenAI Vision HTTP request failed")?;

    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().unwrap_or_default();
        return Err(anyhow!(
            "OpenAI Vision returned HTTP {}: {}",
            status,
            &body[..body.len().min(300)]
        ));
    }

    let data: Value = resp.json().context("Invalid JSON from OpenAI Vision")?;
    let prompt_tokens = data["usage"]["prompt_tokens"].as_i64().unwrap_or(0) as f64;
    let completion_tokens = data["usage"]["completion_tokens"].as_i64().unwrap_or(0) as f64;
    let cost = (prompt_tokens * 0.75 + completion_tokens * 4.50) / 1_000_000.0;

    let content = data["choices"][0]["message"]["content"]
        .as_str()
        .ok_or_else(|| anyhow!("OpenAI Vision response missing message.content"))?;
    let parsed: Value =
        serde_json::from_str(content).context("Failed to parse OpenAI structured JSON content")?;
    Ok((parsed, cost))
}

#[inline]
fn round5(v: f32) -> f32 {
    (v * 100_000.0).round() / 100_000.0
}

fn parse_vlm_panels(
    parsed: &Value,
    figure_id: &str,
    fig_bbox: [f32; 4],
    cand_boxes: &[[i32; 4]],
    subcap_map: &HashMap<String, String>,
    mention_map: &HashMap<String, Vec<String>>,
    method_tag: &str,
) -> Vec<PanelData> {
    let [fx0, fy0, fx1, fy1] = fig_bbox;
    let fw = fx1 - fx0;
    let fh = fy1 - fy0;
    let mut out = Vec::new();
    let mut seen_nl: HashSet<String> = HashSet::new();

    let Some(items) = parsed["panels"].as_array() else {
        return out;
    };

    for item in items {
        let lbl = item["label"].as_str().unwrap_or("").trim();
        if lbl.is_empty() {
            continue;
        }
        let nl = lbl.to_ascii_lowercase();
        if seen_nl.contains(&nl) {
            continue;
        }

        let ids: Vec<usize> = item["box_ids"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_i64())
                    .filter(|&i| i >= 1 && (i as usize) <= cand_boxes.len())
                    .map(|i| i as usize)
                    .collect()
            })
            .unwrap_or_default();

        let use_custom = item["use_custom_box"].as_bool().unwrap_or(true);
        let (ymin, xmin, ymax, xmax, method) = if !use_custom && !ids.is_empty() {
            let mut y0 = 1000i32;
            let mut x0 = 1000i32;
            let mut y1 = 0i32;
            let mut x1 = 0i32;
            for i in ids {
                let b = cand_boxes[i - 1];
                y0 = y0.min(b[0]);
                x0 = x0.min(b[1]);
                y1 = y1.max(b[2]);
                x1 = x1.max(b[3]);
            }
            (
                y0 as f32 / 1000.0,
                x0 as f32 / 1000.0,
                y1 as f32 / 1000.0,
                x1 as f32 / 1000.0,
                format!("{method_tag}_som"),
            )
        } else {
            let y0 = (item["ymin"].as_f64().unwrap_or(0.0) as f32).clamp(0.0, 1000.0) / 1000.0;
            let x0 = (item["xmin"].as_f64().unwrap_or(0.0) as f32).clamp(0.0, 1000.0) / 1000.0;
            let y1 = (item["ymax"].as_f64().unwrap_or(0.0) as f32).clamp(0.0, 1000.0) / 1000.0;
            let x1 = (item["xmax"].as_f64().unwrap_or(0.0) as f32).clamp(0.0, 1000.0) / 1000.0;
            (y0, x0, y1, x1, method_tag.to_string())
        };

        if xmax <= xmin + 0.01 || ymax <= ymin + 0.01 {
            continue;
        }
        seen_nl.insert(nl.clone());
        out.push(PanelData {
            id: format!("{figure_id}_{nl}"),
            label: lbl.to_string(),
            norm_label: nl.clone(),
            bbox: [
                round5(fx0 + xmin * fw),
                round5(fy0 + ymin * fh),
                round5(fx0 + xmax * fw),
                round5(fy0 + ymax * fh),
            ],
            label_bbox: None,
            subcaption: subcap_map.get(&nl).cloned().unwrap_or_default(),
            detection_method: method,
            confidence: 0.96,
            mention_ids: mention_map.get(&nl).cloned().unwrap_or_default(),
        });
    }

    out
}

/// Closed-loop OpenAI Vision (`gpt-5.4-mini`) panel refinement with Set-of-Mark grounding,
/// independent physical-letter verification, and automatic 1-retry visual self-critique.
#[allow(clippy::too_many_arguments)]
pub fn refine_panels_closed_loop(
    api_key: &str,
    models: &NeuralModels,
    ocr_engine: &dyn PanelOcrEngine,
    rgb: &RgbImage,
    figure_id: &str,
    fig_bbox: [f32; 4],
    caption: &str,
    expected_panels: &[String],
    existing_panels: &[PanelData],
    vec_cands: &[LabelCandidate],
    subcap_map: &HashMap<String, String>,
    mention_map: &HashMap<String, Vec<String>>,
    model: &str,
    allow_keep_baseline: bool,
) -> (Option<Vec<PanelData>>, VlmRefineMeta) {
    let key = api_key.trim();
    if key.is_empty() {
        return (
            None,
            VlmRefineMeta {
                error: Some("OPENAI_API_KEY missing".to_string()),
                ..Default::default()
            },
        );
    }

    let expected_set: HashSet<String> = expected_panels
        .iter()
        .map(|e| e.to_ascii_lowercase())
        .collect();
    let expected_upper: Option<bool> = if !expected_panels.is_empty() {
        let up = expected_panels
            .iter()
            .filter(|e| e.chars().next().map_or(false, |c| c.is_ascii_uppercase()))
            .count();
        Some(up * 2 >= expected_panels.len())
    } else {
        None
    };

    let mut cand_boxes: Vec<[i32; 4]> = Vec::new();
    let mut box_hints: Vec<String> = Vec::new();
    let mut cap_boxes: Vec<[f32; 5]> = Vec::new();

    if models.is_available() {
        let (mut all_props, caps) = models.propose_neural_subplots(rgb, expected_panels.len());
        cap_boxes = caps;
        attach_labels_to_proposals(
            rgb,
            &mut all_props,
            &cap_boxes,
            vec_cands,
            &expected_set,
            expected_upper,
            ocr_engine,
        );
        // Only expose HIGH-CONFIDENCE proposals to SoM so weak trap boxes never mislead the VLM
        let mut hi_props: Vec<_> = all_props
            .into_iter()
            .filter(|p| {
                (p.source == "figpanel" && p.det_conf >= 0.55)
                    || (p.source == "medpmc" && p.det_conf >= 0.80)
            })
            .collect();
        hi_props.sort_by(|a, b| {
            let ra = (a.y0 / 0.08).round() as i32;
            let rb = (b.y0 / 0.08).round() as i32;
            ra.cmp(&rb)
                .then_with(|| a.x0.partial_cmp(&b.x0).unwrap_or(std::cmp::Ordering::Equal))
        });
        for p in hi_props {
            cand_boxes.push([
                (p.y0 * 1000.0).round() as i32,
                (p.x0 * 1000.0).round() as i32,
                (p.y1 * 1000.0).round() as i32,
                (p.x1 * 1000.0).round() as i32,
            ]);
            let hint = if !p.read_label.is_empty() {
                format!("{}{}", p.read_label, if p.is_prime { "'" } else { "" })
            } else {
                "none".to_string()
            };
            box_hints.push(format!("{hint}, conf={:.2}", p.det_conf));
        }
    }

    let physical_letters = extract_physical_letters(
        rgb,
        vec_cands,
        &cap_boxes,
        &expected_set,
        expected_upper,
        ocr_engine,
    );
    let baseline_report = verify_panels(rgb, fig_bbox, expected_panels, existing_panels, &physical_letters);

    // Render Call #1 image: cyan 0..1000 grid + ONLY high-confidence orange candidate boxes
    let mut som_img = add_internal_grid(rgb);
    let iw = som_img.width() as i32;
    let ih = som_img.height() as i32;
    let tag_scale = if iw.min(ih) >= 700 { 2 } else { 1 };
    for (idx, &[ymin, xmin, ymax, xmax]) in cand_boxes.iter().enumerate() {
        let x0 = ((xmin as f32 / 1000.0) * iw as f32).round() as i32;
        let y0 = ((ymin as f32 / 1000.0) * ih as f32).round() as i32;
        let x1 = ((xmax as f32 / 1000.0) * iw as f32).round() as i32;
        let y1 = ((ymax as f32 / 1000.0) * ih as f32).round() as i32;
        stroke_rect(&mut som_img, x0, y0, x1, y1, [255, 175, 0], 2);
        let tag = format!("#{}", idx + 1);
        let tw = (tag.len() as i32) * 6 * tag_scale;
        let th = 7 * tag_scale;
        let tx = (x0 + 2).max(x1 - tw - 10);
        let ty = (y0 + 2).max(y1 - th - 6);
        fill_rect_alpha(&mut som_img, tx - 3, ty - 2, tx + tw + 5, ty + th + 4, [220, 140, 0], 1.0);
        draw_bitmap_text(&mut som_img, tx, ty + 1, &tag, [255, 255, 255], tag_scale);
    }

    let [fx0, fy0, fx1, fy1] = fig_bbox;
    let fw = (fx1 - fx0).max(1e-5);
    let fh = (fy1 - fy0).max(1e-5);

    let exp_str = if expected_panels.is_empty() {
        "infer from image".to_string()
    } else {
        expected_panels.join(", ")
    };

    let mut sorted_letters = physical_letters.clone();
    sorted_letters.sort_by(|a, b| {
        a.norm_label
            .cmp(&b.norm_label)
            .then_with(|| a.is_prime.cmp(&b.is_prime))
            .then_with(|| a.cx.partial_cmp(&b.cx).unwrap_or(std::cmp::Ordering::Equal))
    });
    let letter_desc = if sorted_letters.is_empty() {
        "(none detected automatically)".to_string()
    } else {
        sorted_letters
            .iter()
            .map(|l| {
                format!(
                    "{}{}@({},{})",
                    l.label,
                    if l.is_prime { "'" } else { "" },
                    (l.cx * 1000.0) as i32,
                    (l.cy * 1000.0) as i32
                )
            })
            .collect::<Vec<_>>()
            .join(", ")
    };

    let box_desc = if cand_boxes.is_empty() {
        "  (none — draw all boxes using the cyan 0..1000 grid)".to_string()
    } else {
        cand_boxes
            .iter()
            .zip(box_hints.iter())
            .enumerate()
            .map(|(i, (b, h))| {
                format!(
                    "  #{}: [ymin={}, xmin={}, ymax={}, xmax={}] ({h})",
                    i + 1,
                    b[0],
                    b[1],
                    b[2],
                    b[3]
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };

    let existing_desc_lines: Vec<String> = existing_panels
        .iter()
        .filter(|p| p.norm_label != "full")
        .map(|p| {
            let ey0 = ((p.bbox[1] - fy0) / fh * 1000.0).round() as i32;
            let ex0 = ((p.bbox[0] - fx0) / fw * 1000.0).round() as i32;
            let ey1 = ((p.bbox[3] - fy0) / fh * 1000.0).round() as i32;
            let ex1 = ((p.bbox[2] - fx0) / fw * 1000.0).round() as i32;
            format!(
                "  {}: [ymin={}, xmin={}, ymax={}, xmax={}] ({})",
                p.label, ey0, ex0, ey1, ex1, p.detection_method
            )
        })
        .collect();
    let existing_desc = if existing_desc_lines.is_empty() {
        "  (none)".to_string()
    } else {
        existing_desc_lines.join("\n")
    };

    let issues_desc = if baseline_report.issues.is_empty() {
        "  - None flagged (user requested visual verification/refinement)".to_string()
    } else {
        baseline_report
            .issues
            .iter()
            .map(|iss| format!("  - {iss}"))
            .collect::<Vec<_>>()
            .join("\n")
    };

    let cap_trunc: String = caption.chars().take(1200).collect();
    let prompt_v1 = format!(
        "Locate every main panel in this scientific figure and return accurate bounding boxes.\n\
         Expected panel labels from caption: [{exp_str}]\n\
         Caption: {cap_trunc}\n\n\
         High-confidence printed letter locations detected on figure (x,y in 0..1000):\n  {letter_desc}\n\n\
         High-confidence pre-detected orange candidate boxes (#1..#N):\n{box_desc}\n\n\
         Current offline panel boxes (for reference — keep accurate ones, fix wrong/missing ones):\n{existing_desc}\n\
         Known issues in current boxes:\n{issues_desc}\n\n\
         STRICT RULES:\n\
         1. FIRST visually scan the ENTIRE figure image for ALL printed main panel letters (e.g. A, B, C, D, E, F, G...) \
         and record each letter's `(letter_x, letter_y)` on the cyan 0..1000 grid (-1,-1 only if author omitted it). \
         Note: the expected panel list above is auto-parsed from the caption and may occasionally omit ranges (like 'A to F'); \
         ALWAYS include EVERY physically printed main panel letter visible on the figure even if omitted from the expected list!\n\
         2. Each panel's box MUST contain its own printed letter and MUST NOT cross over or swallow a DIFFERENT panel's printed letter!\n\
         3. Use `box_ids` (`use_custom_box=false`) ONLY when high-confidence orange box(es) cleanly bound that panel \
         (merge zoom insets like D+D', E+E'+E'', F+F', A+A'+A'' or twin plots like wt+mutant by listing ALL their box IDs).\n\
         4. For any panel that has NO clean high-confidence orange box (e.g. top schematic timelines without orange boxes, \
         small plots, or a merged box), set `use_custom_box=true` and provide tight `[ymin, xmin, ymax, xmax]` coordinates read off the cyan 0..1000 grid \
         (you may keep accurate coordinates from the 'Current offline panel boxes' list above, and partial overlap on shared legends/axes IS allowed).\n\
         5. Return one entry per main panel in alphabetical order."
    );

    let mut total_cost = 0.0_f64;
    let (parsed_v1, cost1) = match call_openai_json(key, model, &prompt_v1, &som_img, "low") {
        Ok(res) => res,
        Err(e) => {
            warn!(figure_id, "OpenAI Vision Call #1 failed: {e}");
            return (
                None,
                VlmRefineMeta {
                    baseline_severity: baseline_report.severity_score,
                    baseline_issues: baseline_report.issues,
                    kept_baseline: true,
                    error: Some(e.to_string()),
                    ..Default::default()
                },
            );
        }
    };
    total_cost += cost1;

    let mut v1_panels = parse_vlm_panels(
        &parsed_v1,
        figure_id,
        fig_bbox,
        &cand_boxes,
        subcap_map,
        mention_map,
        "vlm_openai",
    );
    v1_panels = trim_nested_panel_boxes(&v1_panels, fig_bbox, &physical_letters);
    v1_panels = expand_clipped_panel_edges(
        rgb,
        &v1_panels,
        fig_bbox,
        &physical_letters,
        Some(expected_panels),
    );
    let v1_report = verify_panels(rgb, fig_bbox, expected_panels, &v1_panels, &physical_letters);

    let mut best_panels = v1_panels.clone();
    let mut best_report = v1_report.clone();
    let mut retried = false;
    let mut v2_report: Option<VerificationReport> = None;

    let only_missing_and_full = !v1_report.missing_expected.is_empty()
        && v1_report.letter_violations.is_empty()
        && v1_report.swallowed_letters.is_empty()
        && v1_report.deep_nestings.is_empty()
        && v1_report.ink_coverage >= 0.88;

    // Step 4: 1-Retry Visual Self-Critique ONLY if Call #1 failed verifier checks
    if v1_report.severity_score > 0.0 && !v1_panels.is_empty() && !only_missing_and_full {
        retried = true;
        let critique_img = draw_critique_overlay(rgb, fig_bbox, &v1_panels);
        let v1_boxes_str = v1_panels
            .iter()
            .map(|p| {
                format!(
                    "  {}: [ymin={}, xmin={}, ymax={}, xmax={}]",
                    p.label,
                    ((p.bbox[1] - fy0) / fh * 1000.0).round() as i32,
                    ((p.bbox[0] - fx0) / fw * 1000.0).round() as i32,
                    ((p.bbox[3] - fy0) / fh * 1000.0).round() as i32,
                    ((p.bbox[2] - fx0) / fw * 1000.0).round() as i32,
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        let v1_issues_str = v1_report
            .issues
            .iter()
            .map(|iss| format!("  - {iss}"))
            .collect::<Vec<_>>()
            .join("\n");

        let prompt_v2 = format!(
            "VISUAL SELF-CRITIQUE & REPAIR: Your previous panel bounding boxes are drawn in color directly on this image \
             over the cyan 0..1000 coordinate grid.\n\
             Expected panel labels: [{exp_str}]\n\
             Confirmed printed letters: {letter_desc}\n\n\
             Your previous boxes:\n{v1_boxes_str}\n\n\
             Specific errors detected by the verifier:\n{v1_issues_str}\n\n\
             Instructions:\n\
             1. Look directly at the colored boxes drawn on the image and see where the errors are.\n\
             2. Keep every colored box that already looks clean and accurate, and FIX the erroneous or missing boxes \
             using `use_custom_box=true` with exact `[ymin, xmin, ymax, xmax]` coordinates read off the cyan 0..1000 grid.\n\
             3. Ensure EVERY physically present panel contains its own printed letter and does NOT swallow any different printed letter.\n\
             4. If an expected caption letter genuinely does NOT exist anywhere on this image, do NOT hallucinate or duplicate boxes for it.\n\
             5. Return the complete corrected list of all main panels."
        );

        if let Ok((parsed_v2, cost2)) = call_openai_json(key, model, &prompt_v2, &critique_img, "low")
        {
            total_cost += cost2;
            let mut v2_panels = parse_vlm_panels(
                &parsed_v2,
                figure_id,
                fig_bbox,
                &[],
                subcap_map,
                mention_map,
                "vlm_repaired",
            );
            v2_panels = trim_nested_panel_boxes(&v2_panels, fig_bbox, &physical_letters);
            v2_panels = expand_clipped_panel_edges(
                rgb,
                &v2_panels,
                fig_bbox,
                &physical_letters,
                Some(expected_panels),
            );
            let rep2 = verify_panels(rgb, fig_bbox, expected_panels, &v2_panels, &physical_letters);
            if !v2_panels.is_empty() && rep2.severity_score <= v1_report.severity_score {
                best_panels = v2_panels;
                best_report = rep2.clone();
            }
            v2_report = Some(rep2);
        }
    }

    let kept_baseline = allow_keep_baseline
        && (best_panels.is_empty() || best_report.severity_score >= baseline_report.severity_score);

    let meta = VlmRefineMeta {
        baseline_severity: baseline_report.severity_score,
        baseline_issues: baseline_report.issues,
        v1_severity: v1_report.severity_score,
        v1_issues: v1_report.issues,
        retried,
        v2_severity: v2_report.as_ref().map(|r| r.severity_score),
        v2_issues: v2_report.map(|r| r.issues),
        chosen_severity: best_report.severity_score,
        cost_usd: (total_cost * 100_000.0).round() / 100_000.0,
        n_high_conf_proposals: cand_boxes.len(),
        kept_baseline,
        error: None,
    };

    info!(
        figure_id,
        baseline_sev = meta.baseline_severity,
        chosen_sev = meta.chosen_severity,
        retried = meta.retried,
        kept_baseline = meta.kept_baseline,
        cost_usd = meta.cost_usd,
        "Completed OpenAI Vision panel refinement"
    );

    if kept_baseline || best_panels.is_empty() {
        (None, meta)
    } else {
        (Some(best_panels), meta)
    }
}

/// On-demand OpenAI Vision (`gpt-5.4-mini`) closed-loop refinement for a single figure.
/// Uses the caller-supplied OpenAI API key (read from `lit_core::Database::get_openai_api_key()`).
pub fn refine_figure_panels_with_openai(
    pdf_engine: &PdfEngine,
    pdf_path: &Path,
    figure: &FigureData,
    models_dir: &Path,
    api_key: &str,
    hide_banners: bool,
    model: Option<&str>,
) -> Result<(Option<Vec<PanelData>>, VlmRefineMeta)> {
    let key = api_key.trim();
    if key.is_empty() {
        return Ok((
            None,
            VlmRefineMeta {
                error: Some("OPENAI_API_KEY missing".to_string()),
                ..Default::default()
            },
        ));
    }

    let (_, cap_expected, parsed_subcaps) = parse_caption_panels(&figure.caption);
    let mut expected_panels: Vec<String> = figure.expected_panels.clone();
    let mut seen_low: HashSet<String> = expected_panels
        .iter()
        .map(|e| e.to_ascii_lowercase())
        .collect();
    for ce in cap_expected {
        let low = ce.to_ascii_lowercase();
        if seen_low.insert(low) {
            expected_panels.push(ce);
        }
    }
    expected_panels.sort_by_key(|s| s.to_ascii_lowercase());

    // Fill obvious internal alphabetical gaps (2..=12 consecutive missing letters)
    let single_letters: Vec<&String> = expected_panels
        .iter()
        .filter(|e| e.len() == 1 && e.as_bytes()[0].is_ascii_alphabetic())
        .collect();
    if single_letters.len() >= 2 {
        let up_cnt = single_letters
            .iter()
            .filter(|e| e.as_bytes()[0].is_ascii_uppercase())
            .count();
        let use_up = up_cnt * 2 >= single_letters.len();
        let mut ords: Vec<u8> = single_letters
            .iter()
            .map(|e| e.as_bytes()[0].to_ascii_lowercase())
            .collect();
        ords.sort_unstable();
        ords.dedup();
        for win in ords.windows(2) {
            let gap = win[1].saturating_sub(win[0]).saturating_sub(1);
            if (2..=12).contains(&gap) {
                for code in (win[0] + 1)..win[1] {
                    let ch = if use_up {
                        (code as char).to_ascii_uppercase().to_string()
                    } else {
                        (code as char).to_string()
                    };
                    if seen_low.insert(ch.to_ascii_lowercase()) {
                        expected_panels.push(ch);
                    }
                }
            }
        }
        expected_panels.sort_by_key(|s| s.to_ascii_lowercase());
    }

    let expected_set: HashSet<String> = expected_panels
        .iter()
        .map(|e| e.to_ascii_lowercase())
        .collect();
    let expected_upper: Option<bool> = if !expected_panels.is_empty() {
        let up = expected_panels
            .iter()
            .filter(|e| e.chars().next().map_or(false, |c| c.is_ascii_uppercase()))
            .count();
        Some(up * 2 >= expected_panels.len())
    } else {
        None
    };

    let raw_page = pdf_engine.extract_page_data(pdf_path, figure.page, hide_banners)?;
    let input_page = raw_page_to_input_page(&raw_page);
    let (cw, ch, rgb_bytes) =
        pdf_engine.render_crop_rgb_sync(pdf_path, figure.page, figure.bbox, 150.0, hide_banners)?;
    let rgb = RgbImage::from_raw(cw, ch, rgb_bytes)
        .ok_or_else(|| anyhow!("Invalid RGB crop buffer dimensions {cw}x{ch}"))?;

    let mut vec_cands = detect_vector_labels(
        &input_page,
        figure.bbox,
        figure.page,
        figure.caption_page,
        figure.caption_bbox,
        &expected_set,
        expected_upper,
    );
    let distinct_vec: HashSet<&str> = vec_cands.iter().map(|c| c.norm_label.as_str()).collect();
    if expected_set.len() >= 3 && distinct_vec.len() < 2 {
        vec_cands.clear();
    }

    let mut subcap_map: HashMap<String, String> = parsed_subcaps.into_iter().collect();
    for p in &figure.panels {
        if !p.subcaption.is_empty() {
            subcap_map.insert(p.norm_label.clone(), p.subcaption.clone());
        }
    }
    let mention_map: HashMap<String, Vec<String>> = figure
        .panels
        .iter()
        .map(|p| (p.norm_label.clone(), p.mention_ids.clone()))
        .collect();

    let models = get_neural_models(models_dir);
    let ocr = load_default_ocr(models_dir);
    let chosen_model = model.unwrap_or(DEFAULT_OPENAI_VISION_MODEL);

    Ok(refine_panels_closed_loop(
        key,
        &models,
        ocr.as_ref(),
        &rgb,
        &figure.id,
        figure.bbox,
        &figure.caption,
        &expected_panels,
        &figure.panels,
        &vec_cands,
        &subcap_map,
        &mention_map,
        chosen_model,
        false,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_and_critique_overlay_produce_valid_png_b64() {
        let rgb = RgbImage::from_pixel(300, 200, image::Rgb([240, 240, 240]));
        let grid = add_internal_grid(&rgb);
        assert_eq!(grid.dimensions(), (300, 200));

        let panel = PanelData {
            id: "fig_1_a".into(),
            label: "A".into(),
            norm_label: "a".into(),
            bbox: [0.05, 0.05, 0.45, 0.90],
            ..Default::default()
        };
        let crit = draw_critique_overlay(&rgb, [0.0, 0.0, 1.0, 1.0], &[panel]);
        let b64 = encode_png_b64(&crit, 1024).unwrap();
        assert!(b64.len() > 100);
    }

    #[test]
    fn parse_vlm_panels_supports_som_and_custom_boxes() {
        let parsed = json!({
            "panels": [
                {
                    "label": "A",
                    "letter_x": 20,
                    "letter_y": 20,
                    "box_ids": [1, 2],
                    "use_custom_box": false,
                    "ymin": 0, "xmin": 0, "ymax": 100, "xmax": 100
                },
                {
                    "label": "B",
                    "letter_x": 520,
                    "letter_y": 20,
                    "box_ids": [],
                    "use_custom_box": true,
                    "ymin": 10, "xmin": 500, "ymax": 950, "xmax": 980
                }
            ]
        });
        let cand_boxes = vec![[10, 10, 450, 220], [10, 230, 450, 480]];
        let subcaps = HashMap::from([("a".into(), "Panel A caption".into())]);
        let mentions = HashMap::from([("b".into(), vec!["m1".into()])]);
        let panels = parse_vlm_panels(
            &parsed,
            "fig_1",
            [0.0, 0.0, 1.0, 1.0],
            &cand_boxes,
            &subcaps,
            &mentions,
            "vlm_openai",
        );
        assert_eq!(panels.len(), 2);
        assert_eq!(panels[0].detection_method, "vlm_openai_som");
        assert!((panels[0].bbox[2] - 0.48).abs() < 1e-4);
        assert_eq!(panels[0].subcaption, "Panel A caption");
        assert_eq!(panels[1].detection_method, "vlm_openai");
        assert_eq!(panels[1].mention_ids, vec!["m1"]);
    }
}
