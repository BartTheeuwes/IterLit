//! Pure-Rust `lopdf` embedded PDF annotation importer.
//!
//! Reads standard PDF annotations (`/Highlight`, `/Underline`, `/Squiggly`,
//! `/StrikeOut`, `/Text` sticky notes, and `/FreeText` callouts) created by
//! Mendeley, Zotero, Adobe Acrobat, macOS Preview, or IterLit itself, and
//! converts them into IterLit `AnnotationCreate` records so they appear in the
//! Notes drawer, Cross-Paper Highlights Hub, and full-text search.

use std::path::Path;

use anyhow::{Context, Result};
use lit_core::db::Database;
use lit_core::models::{AnnotationCreate, AnnotationItem, highlight_rgb_f32};
use lopdf::{Dictionary, Document, Object};

use crate::preprint_banner::get_page_box;
use crate::text::RawPageData;

const ITERLIT_COLOR_IDS: [&str; 6] = ["yellow", "green", "blue", "pink", "orange", "purple"];

/// Decode a PDF text string (UTF-16BE/LE with BOM, UTF-8, or PDFDocEncoding/Latin-1).
fn decode_pdf_text(obj: &Object) -> String {
    let bytes = match obj {
        Object::String(b, _) => b.as_slice(),
        _ => return String::new(),
    };
    if bytes.is_empty() {
        return String::new();
    }
    if bytes.len() >= 2 && bytes[0] == 0xFE && bytes[1] == 0xFF {
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&units)
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .trim()
            .to_string();
    }
    if bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0xFE {
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&units)
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .trim()
            .to_string();
    }
    let slice = if bytes.len() >= 3 && bytes[0] == 0xEF && bytes[1] == 0xBB && bytes[2] == 0xBF {
        &bytes[3..]
    } else {
        bytes
    };
    let s = match std::str::from_utf8(slice) {
        Ok(valid) => valid.to_string(),
        Err(_) => slice.iter().map(|&b| b as char).collect(),
    };
    s.replace("\r\n", "\n").replace('\r', "\n").trim().to_string()
}

fn obj_to_f64(doc: &Document, obj: &Object) -> Option<f64> {
    let resolved = match obj {
        Object::Reference(id) => doc.get_object(*id).ok()?,
        other => other,
    };
    match resolved {
        Object::Real(v) => Some(*v as f64),
        Object::Integer(v) => Some(*v as f64),
        _ => None,
    }
}

fn resolve_dict<'a>(doc: &'a Document, obj: &'a Object) -> Option<&'a Dictionary> {
    match obj {
        Object::Dictionary(d) => Some(d),
        Object::Reference(id) => doc.get_dictionary(*id).ok(),
        _ => None,
    }
}

fn resolve_array<'a>(doc: &'a Document, obj: &'a Object) -> Option<&'a [Object]> {
    match obj {
        Object::Array(a) => Some(a.as_slice()),
        Object::Reference(id) => match doc.get_object(*id).ok()? {
            Object::Array(a) => Some(a.as_slice()),
            _ => None,
        },
        _ => None,
    }
}

/// Convert PDF bottom-left `(llx, lly, urx, ury)` into normalized top-left `[x0, y0, x1, y1]`.
fn pdf_rect_to_norm(r: [f64; 4], page_box: [f64; 4]) -> Option<[f32; 4]> {
    let bx0 = page_box[0];
    let by0 = page_box[1];
    let pw = (page_box[2] - page_box[0]).max(1.0);
    let ph = (page_box[3] - page_box[1]).max(1.0);

    let llx = r[0].min(r[2]);
    let urx = r[0].max(r[2]);
    let lly = r[1].min(r[3]);
    let ury = r[1].max(r[3]);

    let nx0 = ((llx - bx0) / pw).clamp(0.0, 1.0) as f32;
    let nx1 = ((urx - bx0) / pw).clamp(0.0, 1.0) as f32;
    let ny0 = (1.0 - (ury - by0) / ph).clamp(0.0, 1.0) as f32;
    let ny1 = (1.0 - (lly - by0) / ph).clamp(0.0, 1.0) as f32;

    if (nx1 - nx0) > 0.001 && (ny1 - ny0) > 0.001 {
        Some([nx0, ny0, nx1, ny1])
    } else {
        None
    }
}

fn map_pdf_color_to_iterlit(doc: &Document, dict: &Dictionary) -> String {
    let Some(c_obj) = dict.get(b"C").ok() else {
        return "yellow".to_string();
    };
    let Some(arr) = resolve_array(doc, c_obj) else {
        return "yellow".to_string();
    };
    let vals: Vec<f32> = arr
        .iter()
        .filter_map(|o| obj_to_f64(doc, o).map(|v| v.clamp(0.0, 1.0) as f32))
        .collect();

    let rgb = match vals.as_slice() {
        [r, g, b] => [*r, *g, *b],
        [c, m, y, k] => [
            (1.0 - c) * (1.0 - k),
            (1.0 - m) * (1.0 - k),
            (1.0 - y) * (1.0 - k),
        ],
        [gray] => [*gray, *gray, *gray],
        _ => return "yellow".to_string(),
    };

    let mut best_id = "yellow";
    let mut best_dist = f32::INFINITY;
    for cid in ITERLIT_COLOR_IDS {
        let target = highlight_rgb_f32(cid);
        let d = (rgb[0] - target[0]).powi(2)
            + (rgb[1] - target[1]).powi(2)
            + (rgb[2] - target[2]).powi(2);
        if d < best_dist {
            best_dist = d;
            best_id = cid;
        }
    }
    best_id.to_string()
}

fn extract_quad_rects(doc: &Document, dict: &Dictionary, page_box: [f64; 4]) -> Vec<[f32; 4]> {
    let Some(qp_obj) = dict.get(b"QuadPoints").ok() else {
        return Vec::new();
    };
    let Some(arr) = resolve_array(doc, qp_obj) else {
        return Vec::new();
    };
    let nums: Vec<f64> = arr.iter().filter_map(|o| obj_to_f64(doc, o)).collect();
    let mut out = Vec::new();
    for chunk in nums.chunks_exact(8) {
        let xs = [chunk[0], chunk[2], chunk[4], chunk[6]];
        let ys = [chunk[1], chunk[3], chunk[5], chunk[7]];
        let llx = xs.into_iter().fold(f64::INFINITY, f64::min);
        let urx = xs.into_iter().fold(f64::NEG_INFINITY, f64::max);
        let lly = ys.into_iter().fold(f64::INFINITY, f64::min);
        let ury = ys.into_iter().fold(f64::NEG_INFINITY, f64::max);
        if let Some(nr) = pdf_rect_to_norm([llx, lly, urx, ury], page_box) {
            out.push(nr);
        }
    }
    out
}

fn extract_single_rect(doc: &Document, dict: &Dictionary, page_box: [f64; 4]) -> Option<[f32; 4]> {
    let rect_obj = dict.get(b"Rect").ok()?;
    let arr = resolve_array(doc, rect_obj)?;
    if arr.len() < 4 {
        return None;
    }
    let r = [
        obj_to_f64(doc, &arr[0])?,
        obj_to_f64(doc, &arr[1])?,
        obj_to_f64(doc, &arr[2])?,
        obj_to_f64(doc, &arr[3])?,
    ];
    pdf_rect_to_norm(r, page_box)
}

fn extract_contents_or_popup(doc: &Document, dict: &Dictionary) -> String {
    if let Ok(obj) = dict.get(b"Contents") {
        let resolved = match obj {
            Object::Reference(id) => doc.get_object(*id).ok().unwrap_or(obj),
            other => other,
        };
        let s = decode_pdf_text(resolved);
        if !s.is_empty() {
            return s;
        }
    }
    if let Ok(popup_obj) = dict.get(b"Popup")
        && let Some(popup_dict) = resolve_dict(doc, popup_obj)
        && let Ok(obj) = popup_dict.get(b"Contents")
    {
        let resolved = match obj {
            Object::Reference(id) => doc.get_object(*id).ok().unwrap_or(obj),
            other => other,
        };
        return decode_pdf_text(resolved);
    }
    String::new()
}

/// Recover highlighted passage text from PDFium-extracted page words overlapping `rects`.
fn recover_text_under_rects(page_data: &RawPageData, rects: &[[f32; 4]]) -> String {
    if page_data.words.is_empty() || rects.is_empty() {
        return String::new();
    }
    let mut parts: Vec<&str> = Vec::new();
    for w in &page_data.words {
        let cx = (w.bbox[0] + w.bbox[2]) * 0.5;
        let cy = (w.bbox[1] + w.bbox[3]) * 0.5;
        let hits = rects.iter().any(|r| {
            let pad_x = 0.004;
            let pad_y = 0.004;
            cx >= (r[0] - pad_x)
                && cx <= (r[2] + pad_x)
                && cy >= (r[1] - pad_y)
                && cy <= (r[3] + pad_y)
        });
        if hits && !w.text.trim().is_empty() {
            parts.push(w.text.trim());
        }
    }
    let joined = parts.join(" ");
    if joined.chars().count() > 2000 {
        joined.chars().take(2000).collect()
    } else {
        joined
    }
}

/// Extract embedded PDF highlights, underlines, sticky notes, and FreeText callouts
/// from `pdf_path` as `AnnotationCreate` items.
///
/// If `raw_pages` (from PDFium text extraction) is provided, highlighted text is
/// automatically recovered for highlights whose PDF metadata does not include it.
pub fn extract_embedded_pdf_annotations(
    pdf_path: &Path,
    raw_pages: Option<&[RawPageData]>,
) -> Result<Vec<AnnotationCreate>> {
    let mut doc = Document::load(pdf_path)
        .with_context(|| format!("Failed to load PDF for annotation scan: {}", pdf_path.display()))?;

    if doc.is_encrypted() && doc.decrypt(b"").is_err() {
        return Ok(Vec::new());
    }

    let pages: Vec<_> = doc.get_pages().into_values().collect();
    let mut results = Vec::new();

    for (page_idx, page_id) in pages.into_iter().enumerate() {
        let page_num = page_idx + 1;
        let page_box = get_page_box(&doc, page_id).unwrap_or([0.0, 0.0, 612.0, 792.0]);
        let Ok(page_dict) = doc.get_dictionary(page_id) else {
            continue;
        };
        let Ok(annots_obj) = page_dict.get(b"Annots") else {
            continue;
        };
        let Some(annot_objs) = resolve_array(&doc, annots_obj) else {
            continue;
        };

        let page_raw = raw_pages.and_then(|rp| rp.get(page_idx));

        for a_obj in annot_objs {
            let Some(dict) = resolve_dict(&doc, a_obj) else {
                continue;
            };
            let subtype = dict
                .get(b"Subtype")
                .ok()
                .and_then(|o| o.as_name_str().ok())
                .unwrap_or("");

            match subtype {
                "Highlight" | "Underline" | "Squiggly" | "StrikeOut" => {
                    let mut rects = extract_quad_rects(&doc, dict, page_box);
                    if rects.is_empty()
                        && let Some(r) = extract_single_rect(&doc, dict, page_box)
                    {
                        rects.push(r);
                    }
                    if rects.is_empty() {
                        continue;
                    }
                    let color = map_pdf_color_to_iterlit(&doc, dict);
                    let contents = extract_contents_or_popup(&doc, dict);
                    let recovered = page_raw
                        .map(|rp| recover_text_under_rects(rp, &rects))
                        .unwrap_or_default();

                    let (selected_text, comment) = if !recovered.is_empty() {
                        // If /Contents repeats the exact selected text (common in Zotero/LitReader export),
                        // keep it as selected_text only so comment isn't duplicated.
                        let dup = !contents.is_empty()
                            && contents.trim().eq_ignore_ascii_case(recovered.trim());
                        (recovered, if dup { String::new() } else { contents })
                    } else {
                        // Without page words, treat short/plain contents as comment/quote
                        (String::new(), contents)
                    };

                    results.push(AnnotationCreate {
                        ann_type: "highlight".to_string(),
                        page: page_num,
                        color,
                        rects,
                        selected_text,
                        comment,
                        figure_id: None,
                        panel_label: None,
                    });
                }
                "Text" | "FreeText" => {
                    let comment = extract_contents_or_popup(&doc, dict);
                    if comment.is_empty() {
                        continue;
                    }
                    // If a text-anchored note was exported as an Underline + Text pair with identical
                    // comment on the same page, convert that entry cleanly into a single anchored note.
                    if let Some(prev) = results.iter_mut().rev().find(|r| {
                        r.page == page_num
                            && r.ann_type == "highlight"
                            && !r.comment.is_empty()
                            && r.comment == comment
                    }) {
                        prev.ann_type = "note".to_string();
                        prev.color = map_pdf_color_to_iterlit(&doc, dict);
                        continue;
                    }
                    let rects = extract_single_rect(&doc, dict, page_box)
                        .into_iter()
                        .collect();
                    let color = map_pdf_color_to_iterlit(&doc, dict);
                    results.push(AnnotationCreate {
                        ann_type: "note".to_string(),
                        page: page_num,
                        color,
                        rects,
                        selected_text: String::new(),
                        comment,
                        figure_id: None,
                        panel_label: None,
                    });
                }
                _ => {}
            }
        }
    }

    Ok(results)
}

fn rect_close(a: [f32; 4], b: [f32; 4]) -> bool {
    (a[0] - b[0]).abs() < 0.025
        && (a[1] - b[1]).abs() < 0.025
        && (a[2] - b[2]).abs() < 0.025
        && (a[3] - b[3]).abs() < 0.025
}

fn is_duplicate_annotation(existing: &[AnnotationItem], candidate: &AnnotationCreate) -> bool {
    existing.iter().any(|ex| {
        if ex.page != candidate.page || ex.ann_type != candidate.ann_type {
            return false;
        }
        if !candidate.comment.is_empty()
            && ex.comment.trim() == candidate.comment.trim()
        {
            return true;
        }
        if let (Some(&r1), Some(&r2)) = (ex.rects.first(), candidate.rects.first())
            && rect_close(r1, r2)
        {
            return true;
        }
        false
    })
}

/// Extract embedded PDF annotations from `pdf_path` and persist any non-duplicate
/// highlights/notes into `db` for `paper_id`. Returns the count of newly imported annotations.
pub fn import_embedded_annotations_into_db(
    db: &Database,
    paper_id: &str,
    pdf_path: &Path,
    raw_pages: Option<&[RawPageData]>,
) -> Result<usize> {
    let extracted = extract_embedded_pdf_annotations(pdf_path, raw_pages)?;
    if extracted.is_empty() {
        return Ok(0);
    }
    let mut existing = db.list_annotations(paper_id).unwrap_or_default();
    let mut imported = 0usize;
    for cand in extracted {
        if is_duplicate_annotation(&existing, &cand) {
            continue;
        }
        if let Ok(created) = db.create_annotation(paper_id, &cand) {
            existing.push(created);
            imported += 1;
        }
    }
    Ok(imported)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::annot_export::export_annotated_pdf_bytes;
    use lit_core::models::default_highlight_labels;
    use lopdf::{Dictionary, Document, Object, Stream};

    fn make_blank_pdf() -> Vec<u8> {
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let content_id = doc.add_object(Stream::new(Dictionary::new(), Vec::new()));
        let page_id = doc.add_object(Dictionary::from_iter(vec![
            ("Type", Object::Name(b"Page".to_vec())),
            ("Parent", Object::Reference(pages_id)),
            (
                "MediaBox",
                Object::Array(vec![0.into(), 0.into(), 612.into(), 792.into()]),
            ),
            ("Contents", Object::Reference(content_id)),
        ]));
        doc.objects.insert(
            pages_id,
            Object::Dictionary(Dictionary::from_iter(vec![
                ("Type", Object::Name(b"Pages".to_vec())),
                ("Kids", Object::Array(vec![Object::Reference(page_id)])),
                ("Count", Object::Integer(1)),
            ])),
        );
        let catalog_id = doc.add_object(Dictionary::from_iter(vec![
            ("Type", Object::Name(b"Catalog".to_vec())),
            ("Pages", Object::Reference(pages_id)),
        ]));
        doc.trailer.set("Root", catalog_id);
        let mut out = Vec::new();
        doc.save_to(&mut out).unwrap();
        out
    }

    #[test]
    fn roundtrip_highlight_and_sticky_note() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "iterlit_annot_import_test_{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let src_pdf = tmp_dir.join("blank.pdf");
        std::fs::write(&src_pdf, make_blank_pdf()).unwrap();

        let anns = vec![
            AnnotationItem {
                id: "a1".into(),
                paper_id: "p1".into(),
                ann_type: "highlight".into(),
                page: 1,
                color: "green".into(),
                rects: vec![[0.15, 0.20, 0.75, 0.23]],
                selected_text: String::new(),
                comment: "Key method finding".into(),
                ..Default::default()
            },
            AnnotationItem {
                id: "a2".into(),
                paper_id: "p1".into(),
                ann_type: "note".into(),
                page: 1,
                color: "blue".into(),
                rects: vec![[0.50, 0.45, 0.52, 0.47]],
                selected_text: String::new(),
                comment: "Check supplemental table S2".into(),
                ..Default::default()
            },
        ];

        let baked = export_annotated_pdf_bytes(&src_pdf, &anns, &[], &default_highlight_labels())
            .expect("export annotated pdf");
        let baked_pdf = tmp_dir.join("annotated.pdf");
        std::fs::write(&baked_pdf, baked).unwrap();

        let imported = extract_embedded_pdf_annotations(&baked_pdf, None).expect("import");
        let _ = std::fs::remove_dir_all(&tmp_dir);
        assert_eq!(imported.len(), 2);
        assert_eq!(imported[0].ann_type, "highlight");
        assert_eq!(imported[0].color, "green");
        assert_eq!(imported[0].comment, "Key method finding");
        assert!((imported[0].rects[0][0] - 0.15).abs() < 0.02);

        assert_eq!(imported[1].ann_type, "note");
        assert_eq!(imported[1].color, "blue");
        assert_eq!(imported[1].comment, "Check supplemental table S2");
    }
}
