//! Pure-Rust `lopdf` annotated PDF exporter.
//!
//! Parity with `backend/analyzer/library_extras.py` (`export_annotated_pdf_bytes`):
//! Bakes LitReader highlights, text-anchored notes, pin notes, and figure-panel notes into
//! standard PDF annotations readable in Adobe Acrobat, macOS Preview, Chrome, and PDFium.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use anyhow::{Context, Result};
use lit_core::models::{AnnotationItem, FigureData, highlight_rgb_f32};
use lopdf::{Dictionary, Document, Object, ObjectId, StringFormat};

use crate::preprint_banner::{get_page_box, save_lopdf_cleanly};

/// Encode a UTF-8 Rust string as a PDF text string (ASCII literal or UTF-16BE with BOM).
fn pdf_text_string(s: &str) -> Object {
    if s.is_ascii() {
        Object::String(s.as_bytes().to_vec(), StringFormat::Literal)
    } else {
        let mut bytes = Vec::with_capacity(2 + s.len() * 2);
        bytes.push(0xFE);
        bytes.push(0xFF);
        for unit in s.encode_utf16() {
            bytes.extend_from_slice(&unit.to_be_bytes());
        }
        Object::String(bytes, StringFormat::Literal)
    }
}

/// Convert a normalized top-left rectangle `[x0, y0, x1, y1]` into PDF bottom-left coordinates
/// `(llx, lly, urx, ury)` for a page with box `[bx0, by0, bx1, by1]`.
///
/// When the page origin is `(0, 0)` with size `(W, H)`, this produces:
/// `(x0 * W, (1 - y1) * H, x1 * W, (1 - y0) * H)`.
fn norm_rect_to_pdf(r: [f32; 4], page_box: [f64; 4]) -> Option<[f64; 4]> {
    let bx0 = page_box[0];
    let by0 = page_box[1];
    let pw = (page_box[2] - page_box[0]).max(1.0);
    let ph = (page_box[3] - page_box[1]).max(1.0);

    let nx0 = (r[0].min(r[2]) as f64).clamp(0.0, 1.0);
    let nx1 = (r[0].max(r[2]) as f64).clamp(0.0, 1.0);
    let ny0 = (r[1].min(r[3]) as f64).clamp(0.0, 1.0);
    let ny1 = (r[1].max(r[3]) as f64).clamp(0.0, 1.0);

    let llx = bx0 + nx0 * pw;
    let urx = bx0 + nx1 * pw;
    let lly = by0 + (1.0 - ny1) * ph;
    let ury = by0 + (1.0 - ny0) * ph;

    if (urx - llx) > 0.5 && (ury - lly) > 0.5 {
        Some([llx, lly, urx, ury])
    } else {
        None
    }
}

fn pdf_rect_array(r: [f64; 4]) -> Object {
    Object::Array(vec![
        Object::Real(r[0] as f32),
        Object::Real(r[1] as f32),
        Object::Real(r[2] as f32),
        Object::Real(r[3] as f32),
    ])
}

fn pdf_color_array(rgb: [f32; 3]) -> Object {
    Object::Array(vec![
        Object::Real(rgb[0]),
        Object::Real(rgb[1]),
        Object::Real(rgb[2]),
    ])
}

fn union_pdf_rects(rects: &[[f64; 4]]) -> [f64; 4] {
    let mut llx = f64::INFINITY;
    let mut lly = f64::INFINITY;
    let mut urx = f64::NEG_INFINITY;
    let mut ury = f64::NEG_INFINITY;
    for r in rects {
        llx = llx.min(r[0]);
        lly = lly.min(r[1]);
        urx = urx.max(r[2]);
        ury = ury.max(r[3]);
    }
    [llx, lly, urx, ury]
}

/// Build PDF `/QuadPoints` array (8 floats per quad: UL, UR, LL, LR) for highlight/underline markup.
fn build_quad_points(rects: &[[f64; 4]]) -> Object {
    let mut pts = Vec::with_capacity(rects.len() * 8);
    for &[llx, lly, urx, ury] in rects {
        // Upper-left, upper-right, lower-left, lower-right (standard Acrobat/PDFium/PyMuPDF order)
        pts.push(Object::Real(llx as f32));
        pts.push(Object::Real(ury as f32));
        pts.push(Object::Real(urx as f32));
        pts.push(Object::Real(ury as f32));
        pts.push(Object::Real(llx as f32));
        pts.push(Object::Real(lly as f32));
        pts.push(Object::Real(urx as f32));
        pts.push(Object::Real(lly as f32));
    }
    Object::Array(pts)
}

/// Attach a newly added annotation object ID to `page_id`'s `/Annots` array.
fn append_annot_to_page(doc: &mut Document, page_id: ObjectId, annot_id: ObjectId) {
    let existing_ref = doc
        .get_dictionary(page_id)
        .ok()
        .and_then(|d| d.get(b"Annots").ok())
        .and_then(|o| o.as_reference().ok());

    if let Some(arr_id) = existing_ref {
        if let Ok(Object::Array(arr)) = doc.get_object_mut(arr_id) {
            arr.push(Object::Reference(annot_id));
            return;
        }
    }

    if let Ok(page_dict) = doc.get_dictionary_mut(page_id) {
        if let Ok(Object::Array(arr)) = page_dict.get_mut(b"Annots") {
            arr.push(Object::Reference(annot_id));
        } else {
            page_dict.set("Annots", Object::Array(vec![Object::Reference(annot_id)]));
        }
    }
}

fn sticky_note_rect(anchor_x: f64, anchor_y_top: f64, page_box: [f64; 4]) -> [f64; 4] {
    const ICON_SIZE: f64 = 18.0;
    let bx0 = page_box[0];
    let by0 = page_box[1];
    let bx1 = page_box[2];
    let by1 = page_box[3];

    let x0 = anchor_x.clamp(bx0 + 4.0, (bx1 - ICON_SIZE).max(bx0 + 4.0));
    let y1 = anchor_y_top.clamp((by0 + ICON_SIZE).min(by1), by1 - 4.0);
    let y0 = (y1 - ICON_SIZE).max(by0);
    [x0, y0, x0 + ICON_SIZE, y1]
}

/// Bake LitReader annotations (`highlight`, `note`, `panel_note`) into standard PDF annotations
/// and return the serialized PDF bytes without modifying the original file on disk.
pub fn export_annotated_pdf_bytes(
    pdf_path: &Path,
    annotations: &[AnnotationItem],
    figures: &[FigureData],
    highlight_labels: &BTreeMap<String, String>,
) -> Result<Vec<u8>> {
    let mut doc = Document::load(pdf_path)
        .with_context(|| format!("Failed to load PDF with lopdf: {}", pdf_path.display()))?;

    if doc.is_encrypted() {
        doc.decrypt(b"")
            .with_context(|| format!("PDF is encrypted and could not be decrypted: {}", pdf_path.display()))?;
    }

    let pages: Vec<ObjectId> = doc.get_pages().into_values().collect();
    if pages.is_empty() {
        return save_lopdf_cleanly(&mut doc)
            .context("Failed to serialize empty annotated PDF bytes");
    }

    let fig_by_id: HashMap<&str, &FigureData> =
        figures.iter().map(|f| (f.id.as_str(), f)).collect();

    for ann in annotations {
        let pno = ann.page.saturating_sub(1).min(pages.len() - 1);
        let page_id = pages[pno];
        let page_box = get_page_box(&doc, page_id).unwrap_or([0.0, 0.0, 612.0, 792.0]);
        let bx0 = page_box[0];
        let by0 = page_box[1];
        let pw = (page_box[2] - page_box[0]).max(1.0);
        let ph = (page_box[3] - page_box[1]).max(1.0);

        let color_key = if ann.color.is_empty() {
            "yellow"
        } else {
            ann.color.as_str()
        };
        let rgb = highlight_rgb_f32(color_key);
        let color_tag = highlight_labels
            .get(color_key)
            .map(|s| s.as_str())
            .unwrap_or("");
        let author_title = if color_tag.is_empty() {
            "IterLit".to_string()
        } else {
            format!("IterLit ({color_tag})")
        };

        let pdf_rects: Vec<[f64; 4]> = ann
            .rects
            .iter()
            .filter_map(|&r| norm_rect_to_pdf(r, page_box))
            .collect();

        match ann.ann_type.as_str() {
            "highlight" if !pdf_rects.is_empty() => {
                let bounds = union_pdf_rects(&pdf_rects);
                let contents = if !ann.comment.is_empty() {
                    ann.comment.as_str()
                } else {
                    ann.selected_text.as_str()
                };
                let subj = if !color_tag.is_empty() {
                    color_tag
                } else {
                    "Highlight"
                };

                let mut dict = Dictionary::new();
                dict.set("Type", Object::Name(b"Annot".to_vec()));
                dict.set("Subtype", Object::Name(b"Highlight".to_vec()));
                dict.set("Rect", pdf_rect_array(bounds));
                dict.set("QuadPoints", build_quad_points(&pdf_rects));
                dict.set("C", pdf_color_array(rgb));
                dict.set("T", pdf_text_string(&author_title));
                dict.set("Contents", pdf_text_string(contents));
                dict.set("Subj", pdf_text_string(subj));
                dict.set("F", Object::Integer(4));
                dict.set("P", Object::Reference(page_id));

                let annot_id = doc.add_object(Object::Dictionary(dict));
                append_annot_to_page(&mut doc, page_id, annot_id);
            }

            "note" => {
                let is_text_anchored = !pdf_rects.is_empty()
                    && pdf_rects
                        .iter()
                        .any(|r| (r[2] - r[0]) > 12.0 && (r[3] - r[1]) > 4.0);

                let note_rect = if is_text_anchored {
                    // Subtle underline + sticky note anchored at end of last line
                    let bounds = union_pdf_rects(&pdf_rects);
                    let mut udict = Dictionary::new();
                    udict.set("Type", Object::Name(b"Annot".to_vec()));
                    udict.set("Subtype", Object::Name(b"Underline".to_vec()));
                    udict.set("Rect", pdf_rect_array(bounds));
                    udict.set("QuadPoints", build_quad_points(&pdf_rects));
                    udict.set("C", pdf_color_array([0.31, 0.27, 0.90]));
                    udict.set("T", pdf_text_string(&author_title));
                    udict.set("Contents", pdf_text_string(&ann.comment));
                    udict.set("Subj", pdf_text_string("Underline"));
                    udict.set("F", Object::Integer(4));
                    udict.set("P", Object::Reference(page_id));

                    let u_id = doc.add_object(Object::Dictionary(udict));
                    append_annot_to_page(&mut doc, page_id, u_id);

                    let last_r = pdf_rects[pdf_rects.len() - 1];
                    let ax = (bx0 + pw - 18.0).min(last_r[2] + 2.0);
                    let ay_top = (by0 + ph - 12.0).min(last_r[3]);
                    sticky_note_rect(ax, ay_top, page_box)
                } else if let Some(first_raw) = ann.rects.first() {
                    let ax = (bx0 + (first_raw[0] as f64) * pw).clamp(bx0 + 10.0, bx0 + pw - 18.0);
                    let ay_top =
                        (by0 + (1.0 - first_raw[1] as f64) * ph).clamp(by0 + 18.0, by0 + ph - 10.0);
                    sticky_note_rect(ax, ay_top, page_box)
                } else {
                    sticky_note_rect(bx0 + 24.0, by0 + ph - 24.0, page_box)
                };

                let text_body = if ann.comment.is_empty() {
                    "(Empty note)"
                } else {
                    ann.comment.as_str()
                };

                let mut tdict = Dictionary::new();
                tdict.set("Type", Object::Name(b"Annot".to_vec()));
                tdict.set("Subtype", Object::Name(b"Text".to_vec()));
                tdict.set("Rect", pdf_rect_array(note_rect));
                tdict.set("Name", Object::Name(b"Comment".to_vec()));
                tdict.set("C", pdf_color_array(rgb));
                tdict.set("T", pdf_text_string(&author_title));
                tdict.set("Contents", pdf_text_string(text_body));
                tdict.set("Subj", pdf_text_string("Comment"));
                tdict.set("Open", Object::Boolean(false));
                tdict.set("F", Object::Integer(4));
                tdict.set("P", Object::Reference(page_id));

                let t_id = doc.add_object(Object::Dictionary(tdict));
                append_annot_to_page(&mut doc, page_id, t_id);
            }

            "panel_note" => {
                let mut panel_rect = pdf_rects.first().copied();
                let mut fig_label = ann
                    .figure_id
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Figure");

                if let Some(fid) = ann.figure_id.as_deref() {
                    if let Some(fig) = fig_by_id.get(fid) {
                        if !fig.label.is_empty() {
                            fig_label = fig.label.as_str();
                        }
                        if panel_rect.is_none() {
                            if let Some(pl) = ann.panel_label.as_deref().filter(|s| !s.is_empty()) {
                                for pan in &fig.panels {
                                    if pan.norm_label.eq_ignore_ascii_case(pl) {
                                        panel_rect = norm_rect_to_pdf(pan.bbox, page_box);
                                        if panel_rect.is_some() {
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                        if panel_rect.is_none() {
                            panel_rect = norm_rect_to_pdf(fig.bbox, page_box);
                        }
                    }
                }

                let prefix = match ann.panel_label.as_deref().filter(|s| !s.is_empty()) {
                    Some(pl) => format!("[{fig_label} Panel {}] ", pl.to_uppercase()),
                    None => format!("[{fig_label}] "),
                };
                let full_content = format!("{prefix}{}", ann.comment);
                let panel_rgb = [0.49f32, 0.23, 0.93];

                let note_rect = if let Some(pr) = panel_rect {
                    // Dashed border square around panel
                    let mut bs = Dictionary::new();
                    bs.set("W", Object::Real(1.2));
                    bs.set("S", Object::Name(b"D".to_vec()));
                    bs.set(
                        "D",
                        Object::Array(vec![Object::Integer(4), Object::Integer(3)]),
                    );

                    let mut sq = Dictionary::new();
                    sq.set("Type", Object::Name(b"Annot".to_vec()));
                    sq.set("Subtype", Object::Name(b"Square".to_vec()));
                    sq.set("Rect", pdf_rect_array(pr));
                    sq.set("C", pdf_color_array(panel_rgb));
                    sq.set("BS", Object::Dictionary(bs));
                    sq.set("T", pdf_text_string(&author_title));
                    sq.set("Contents", pdf_text_string(&full_content));
                    sq.set("Subj", pdf_text_string("Figure Panel Note"));
                    sq.set("F", Object::Integer(4));
                    sq.set("P", Object::Reference(page_id));

                    let sq_id = doc.add_object(Object::Dictionary(sq));
                    append_annot_to_page(&mut doc, page_id, sq_id);

                    let ax = (pr[2] - 14.0).clamp(bx0 + 10.0, bx0 + pw - 18.0);
                    let ay_top = (pr[3] - 4.0).clamp(by0 + 18.0, by0 + ph - 10.0);
                    sticky_note_rect(ax, ay_top, page_box)
                } else {
                    sticky_note_rect(bx0 + 24.0, by0 + ph - 24.0, page_box)
                };

                let mut tdict = Dictionary::new();
                tdict.set("Type", Object::Name(b"Annot".to_vec()));
                tdict.set("Subtype", Object::Name(b"Text".to_vec()));
                tdict.set("Rect", pdf_rect_array(note_rect));
                tdict.set("Name", Object::Name(b"Note".to_vec()));
                tdict.set("C", pdf_color_array(panel_rgb));
                tdict.set("T", pdf_text_string(&author_title));
                tdict.set("Contents", pdf_text_string(&full_content));
                tdict.set("Subj", pdf_text_string("Figure Panel Note"));
                tdict.set("Open", Object::Boolean(false));
                tdict.set("F", Object::Integer(4));
                tdict.set("P", Object::Reference(page_id));

                let t_id = doc.add_object(Object::Dictionary(tdict));
                append_annot_to_page(&mut doc, page_id, t_id);
            }

            _ => {}
        }
    }

    save_lopdf_cleanly(&mut doc).context("Failed to serialize annotated PDF bytes")
}
