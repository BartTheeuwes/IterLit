//! Surgical, non-destructive in-memory bioRxiv / medRxiv preprint header stripper.
//!
//! Parity with `backend/analyzer/preprint_banner.py`:
//! - Never writes to disk or mutates original PDF files.
//! - Uses a bounded in-memory LRU cache (max 8 entries, max 64 MB per entry, max 180 MB total)
//!   caching both positive cleaned bytes (`Some(Arc<Vec<u8>>)`) and negative hits (`None`).
//! - Performs an ultra-fast lazy 2-page marker pre-check inspecting ONLY the decompressed content
//!   streams of pages 1-2 before doing a full `lopdf` document parse.
//! - Strictly strips ONLY isolated `BT ... ET` blocks `< 2200` bytes containing all required
//!   bioRxiv/medRxiv legal stamp phrases (after unwrapping PDF backslash line continuations).
//! - ONLY on pages where a banner `BT ... ET` block was removed, removes `/Link` annotations in
//!   the top 8% margin whose `/A /URI` points to Creative Commons or bioRxiv/medRxiv DOI URLs.

use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::path::Path;
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use lopdf::xref::{Xref, XrefEntry, XrefType};
use lopdf::{Dictionary, Document, Object, ObjectId, ObjectStream, Reader};
use lru::LruCache;
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use regex::bytes::Regex;

const MAX_STAMP_BLOCK_BYTES: usize = 2200;
const MAX_CACHE_ENTRIES: usize = 8;
const MAX_CACHE_PDF_BYTES: usize = 64 * 1024 * 1024; // 64 MB per entry
const MAX_CACHE_TOTAL_BYTES: usize = 180 * 1024 * 1024; // 180 MB total across cached entries

type CacheKey = (String, i128, u64);

static BT_ET_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?-u)(?s)\bBT\b.*?\bET\b").expect("valid BT..ET byte regex"));

static SERVER_HINT_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?-u)(?i)biorxiv|medrxiv").expect("valid server hint regex"));

static PEER_REVIEW_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?-u)(?i)not certified by peer review").expect("valid peer-review regex")
});

static CLEAN_PDF_LRU: Lazy<Mutex<LruCache<CacheKey, Option<Arc<Vec<u8>>>>>> = Lazy::new(|| {
    Mutex::new(LruCache::new(
        NonZeroUsize::new(MAX_CACHE_ENTRIES).expect("non-zero cache capacity"),
    ))
});

/// Sanitize trailer entries left over from XRef streams / incremental updates and serialize
/// cleanly with a standard cross-reference table readable by all PDF viewers & `lopdf`.
pub(crate) fn save_lopdf_cleanly(doc: &mut Document) -> lopdf::Result<Vec<u8>> {
    doc.trailer.remove(b"Prev");
    doc.trailer.remove(b"XRefStm");
    doc.trailer.remove(b"DecodeParms");
    doc.trailer.remove(b"Filter");
    doc.trailer.remove(b"W");
    doc.trailer.remove(b"Index");
    doc.trailer.remove(b"Length");
    doc.trailer.remove(b"Type");
    if let Some(&(max_obj_id, _)) = doc.objects.keys().next_back() {
        if max_obj_id > doc.max_id {
            doc.max_id = max_obj_id;
        }
    }
    doc.reference_table.cross_reference_type = XrefType::CrossReferenceTable;
    let mut out = Vec::new();
    doc.save_to(&mut out)?;
    Ok(out)
}

/// Unwrap PDF literal-string backslash line continuations (`\<CR><LF>`, `\<CR>`, `\<LF>`)
/// and fold ASCII bytes to lowercase.
fn unwrap_and_lowercase(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            match bytes[i + 1] {
                b'\r' => {
                    if i + 2 < bytes.len() && bytes[i + 2] == b'\n' {
                        i += 3;
                    } else {
                        i += 2;
                    }
                    continue;
                }
                b'\n' => {
                    i += 2;
                    continue;
                }
                _ => {}
            }
        }
        out.push(bytes[i].to_ascii_lowercase());
        i += 1;
    }
    out
}

/// Strictly verify that a single `BT ... ET` block is purely a bioRxiv / medRxiv legal banner.
fn is_preprint_stamp_block(block_bytes: &[u8]) -> bool {
    if block_bytes.len() > MAX_STAMP_BLOCK_BYTES {
        return false;
    }
    let low = unwrap_and_lowercase(block_bytes);
    let has_server = contains_bytes(&low, b"biorxiv preprint")
        || contains_bytes(&low, b"medrxiv preprint");
    if !has_server {
        return false;
    }
    if !contains_bytes(&low, b"not certified by peer review") {
        return false;
    }
    contains_bytes(&low, b"perpetuity")
        || contains_bytes(&low, b"copyright holder")
        || contains_bytes(&low, b"author/funder")
}

#[inline]
fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// Check whether a raw decompressed content stream contains the preprint marker phrases.
#[inline]
fn stream_has_preprint_marker(raw: &[u8]) -> bool {
    // Fast SIMD-accelerated check for `biorxiv` or `medrxiv` first (exits immediately on 99% of streams).
    if !SERVER_HINT_RE.is_match(raw) {
        return false;
    }
    if PEER_REVIEW_RE.is_match(raw) {
        return true;
    }
    // Fallback if a PDF backslash line-continuation split `not certified by peer review`.
    let unwrapped = unwrap_and_lowercase(raw);
    contains_bytes(&unwrapped, b"not certified by peer review")
}

/// Extract a PDF number (`Integer` or `Real`) as `f64`.
pub(crate) fn obj_as_f64(obj: &Object) -> Option<f64> {
    match obj {
        Object::Real(v) => Some(*v as f64),
        Object::Integer(v) => Some(*v as f64),
        _ => None,
    }
}

/// Extract a 4-element PDF rectangle `[x0, y0, x1, y1]` resolving indirect references.
pub(crate) fn extract_rect_from_obj(doc: &Document, obj: &Object) -> Option<[f64; 4]> {
    let resolved = doc.dereference(obj).ok()?.1;
    let arr = resolved.as_array().ok()?;
    if arr.len() < 4 {
        return None;
    }
    let x0 = obj_as_f64(doc.dereference(&arr[0]).ok()?.1)?;
    let y0 = obj_as_f64(doc.dereference(&arr[1]).ok()?.1)?;
    let x1 = obj_as_f64(doc.dereference(&arr[2]).ok()?.1)?;
    let y1 = obj_as_f64(doc.dereference(&arr[3]).ok()?.1)?;
    Some([x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)])
}

/// Resolve the visible page box (`CropBox` falling back to `MediaBox`, inheriting via `/Parent`).
pub(crate) fn get_page_box(doc: &Document, page_id: ObjectId) -> Option<[f64; 4]> {
    let mut cur_id = Some(page_id);
    let mut depth = 0;
    let mut fallback_media: Option<[f64; 4]> = None;

    while let Some(id) = cur_id {
        if depth > 32 {
            break;
        }
        depth += 1;
        let Ok(dict) = doc.get_dictionary(id) else {
            break;
        };
        if let Ok(crop_obj) = dict.get(b"CropBox") {
            if let Some(rect) = extract_rect_from_obj(doc, crop_obj) {
                return Some(rect);
            }
        }
        if fallback_media.is_none() {
            if let Ok(media_obj) = dict.get(b"MediaBox") {
                fallback_media = extract_rect_from_obj(doc, media_obj);
            }
        }
        cur_id = dict.get(b"Parent").ok().and_then(|o| o.as_reference().ok());
    }
    fallback_media
}

/// Decode a PDF string object to UTF-8 text (handling UTF-16BE BOM when present).
fn decode_pdf_string(bytes: &[u8]) -> String {
    if bytes.len() >= 2 && bytes[0] == 0xFE && bytes[1] == 0xFF {
        let utf16: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&utf16)
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    }
}

fn is_preprint_banner_uri(uri_lower: &str) -> bool {
    uri_lower.contains("creativecommons.org/")
        || uri_lower.contains("doi.org/10.1101/")
        || uri_lower.contains("doi.org/10.64898/")
        || uri_lower.contains("biorxiv.org/")
        || uri_lower.contains("medrxiv.org/")
}

/// Determine if an annotation entry in a page's `/Annots` array is a top-margin bioRxiv/medRxiv
/// or Creative Commons `/Link` annotation that should be removed.
fn should_remove_banner_link(
    doc: &Document,
    annot_item: &Object,
    page_y0: f64,
    page_y1: f64,
) -> bool {
    let Ok((_, annot_obj)) = doc.dereference(annot_item) else {
        return false;
    };
    let Ok(dict) = annot_obj.as_dict() else {
        return false;
    };
    let is_link = dict
        .get(b"Subtype")
        .ok()
        .and_then(|o| doc.dereference(o).ok().map(|(_, v)| v))
        .and_then(|o| o.as_name_str().ok())
        .map(|s| s == "Link")
        .unwrap_or(false);
    if !is_link {
        return false;
    }

    let Some(rect) = dict
        .get(b"Rect")
        .ok()
        .and_then(|o| extract_rect_from_obj(doc, o))
    else {
        return false;
    };

    // PDF coordinates have y=0 at bottom and y=page_h at top.
    // Top 8% of the page means normalized top_y < 0.08, i.e., rect_top >= page_y0 + page_h * 0.92.
    let page_h = (page_y1 - page_y0).max(1.0);
    let rect_top = rect[3];
    let norm_top_y = (page_y1 - rect_top) / page_h;
    if norm_top_y >= 0.08 {
        return false;
    }

    let Ok(action_dict) = doc.get_dict_in_dict(dict, b"A") else {
        return false;
    };
    let Ok(uri_obj) = action_dict
        .get(b"URI")
        .and_then(|o| doc.dereference(o).map(|(_, v)| v))
    else {
        return false;
    };
    let Ok(uri_bytes) = uri_obj.as_str() else {
        return false;
    };
    let uri_lower = decode_pdf_string(uri_bytes).to_ascii_lowercase();
    is_preprint_banner_uri(&uri_lower)
}

fn page_stream_has_preprint_marker(doc: &Document, page_id: ObjectId) -> bool {
    for stream_id in doc.get_page_contents(page_id) {
        let Ok(Object::Stream(stream)) = doc.get_object(stream_id) else {
            continue;
        };
        let Ok(raw) = stream.get_plain_content() else {
            continue;
        };
        if !raw.is_empty() && stream_has_preprint_marker(&raw) {
            return true;
        }
    }
    false
}

/// Remove banner `BT ... ET` block(s) from one page and, ONLY if removed, strip matching
/// top-8% `/Link` annotations from that page.
fn strip_preprint_banner_from_page(doc: &mut Document, page_id: ObjectId) -> bool {
    let mut removed_any = false;
    let stream_ids = doc.get_page_contents(page_id);

    for stream_id in stream_ids {
        let raw = match doc.get_object(stream_id) {
            Ok(Object::Stream(stream)) => match stream.get_plain_content() {
                Ok(b) if !b.is_empty() => b,
                _ => continue,
            },
            _ => continue,
        };

        if !stream_has_preprint_marker(&raw) {
            continue;
        }

        let mut matched_here = false;
        let mut cleaned = Vec::with_capacity(raw.len());
        let mut last_end = 0usize;

        for m in BT_ET_RE.find_iter(&raw) {
            let blk = &raw[m.start()..m.end()];
            if is_preprint_stamp_block(blk) {
                cleaned.extend_from_slice(&raw[last_end..m.start()]);
                last_end = m.end();
                matched_here = true;
            }
        }

        if matched_here {
            cleaned.extend_from_slice(&raw[last_end..]);
            if cleaned != raw {
                if let Ok(Object::Stream(stream)) = doc.get_object_mut(stream_id) {
                    stream.set_plain_content(cleaned);
                    removed_any = true;
                }
            }
        }
    }

    if removed_any {
        let page_box = get_page_box(doc, page_id).unwrap_or([0.0, 0.0, 612.0, 792.0]);
        let page_y0 = page_box[1];
        let page_y1 = page_box[3];

        enum AnnotsLoc {
            Indirect(ObjectId, Vec<Object>),
            Inline(Vec<Object>),
        }

        let annots_loc = doc.get_dictionary(page_id).ok().and_then(|page_dict| {
            let annots_entry = page_dict.get(b"Annots").ok()?;
            match annots_entry {
                Object::Reference(arr_id) => {
                    let arr = doc.get_object(*arr_id).ok()?.as_array().ok()?;
                    Some(AnnotsLoc::Indirect(*arr_id, arr.clone()))
                }
                Object::Array(arr) => Some(AnnotsLoc::Inline(arr.clone())),
                _ => None,
            }
        });

        if let Some(loc) = annots_loc {
            match loc {
                AnnotsLoc::Indirect(arr_id, items) => {
                    let orig_len = items.len();
                    let filtered: Vec<Object> = items
                        .into_iter()
                        .filter(|item| !should_remove_banner_link(doc, item, page_y0, page_y1))
                        .collect();
                    if filtered.len() != orig_len {
                        if let Ok(obj) = doc.get_object_mut(arr_id) {
                            *obj = Object::Array(filtered);
                        }
                    }
                }
                AnnotsLoc::Inline(items) => {
                    let orig_len = items.len();
                    let filtered: Vec<Object> = items
                        .into_iter()
                        .filter(|item| !should_remove_banner_link(doc, item, page_y0, page_y1))
                        .collect();
                    if filtered.len() != orig_len {
                        if let Ok(page_dict) = doc.get_dictionary_mut(page_id) {
                            page_dict.set("Annots", Object::Array(filtered));
                        }
                    }
                }
            }
        }
    }

    removed_any
}

// ---------- Ultra-fast lazy 2-page PDF marker pre-check ----------

fn skip_pdf_ws(buf: &[u8], mut i: usize) -> usize {
    while i < buf.len() && matches!(buf[i], b' ' | b'\t' | b'\r' | b'\n' | b'\x00' | b'\x0C') {
        i += 1;
    }
    i
}

fn parse_ascii_u64(buf: &[u8], start: usize) -> Option<(u64, usize)> {
    let i = skip_pdf_ws(buf, start);
    let mut j = i;
    let mut val = 0u64;
    while j < buf.len() && buf[j].is_ascii_digit() {
        val = val.checked_mul(10)?.checked_add((buf[j] - b'0') as u64)?;
        j += 1;
    }
    if j == i {
        None
    } else {
        Some((val, j))
    }
}

fn find_last_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).rposition(|w| w == needle)
}

fn find_startxref(raw_pdf: &[u8]) -> Option<usize> {
    let tail_start = raw_pdf.len().saturating_sub(1024);
    let tail = &raw_pdf[tail_start..];
    let rel_pos = find_last_subsequence(tail, b"startxref")?;
    let (offset, _) = parse_ascii_u64(tail, rel_pos + b"startxref".len())?;
    let off = offset as usize;
    if off < raw_pdf.len() {
        Some(off)
    } else {
        None
    }
}

fn parse_dict_via_lopdf(slice: &[u8]) -> Option<Dictionary> {
    let start = slice.windows(2).position(|w| w == b"<<")?;
    let body = &slice[start..];
    let mut tmp = Vec::with_capacity(body.len() + 24);
    tmp.extend_from_slice(b"1 0 obj\n");
    tmp.extend_from_slice(body);
    tmp.extend_from_slice(b"\nendobj\n");

    let mut doc = Document::new();
    doc.reference_table.insert(
        1,
        XrefEntry::Normal {
            offset: 0,
            generation: 0,
        },
    );
    let reader = Reader {
        buffer: &tmp,
        document: doc,
    };
    let obj = reader.get_object((1, 0), &mut HashSet::new()).ok()?;
    obj.as_dict().ok().cloned()
}

fn read_be_u64(bytes: &[u8]) -> u64 {
    let mut v = 0u64;
    for &b in bytes {
        v = (v << 8) | (b as u64);
    }
    v
}

#[derive(Debug, Clone)]
struct AsciiXrefSection {
    first_id: u32,
    count: u32,
    data_start: usize,
    stride: usize,
}

#[derive(Debug, Clone)]
enum ParsedXref {
    AsciiSections(Vec<AsciiXrefSection>),
    Full(Xref),
}

fn parse_ascii_xref_entry_at(raw_pdf: &[u8], pos: usize) -> Option<XrefEntry> {
    let (entry_off, e1) = parse_ascii_u64(raw_pdf, pos)?;
    let (entry_gen, e2) = parse_ascii_u64(raw_pdf, e1)?;
    let flag_pos = skip_pdf_ws(raw_pdf, e2);
    if flag_pos >= raw_pdf.len() {
        return None;
    }
    let flag = raw_pdf[flag_pos];
    if flag == b'n' {
        Some(XrefEntry::Normal {
            offset: entry_off as u32,
            generation: entry_gen as u16,
        })
    } else if flag == b'f' {
        Some(XrefEntry::Free)
    } else {
        None
    }
}

fn detect_ascii_xref_stride(raw_pdf: &[u8], data_start: usize, count: usize) -> Option<usize> {
    if count == 0 {
        return Some(20);
    }
    for stride in [20usize, 19usize] {
        let total = count.checked_mul(stride)?;
        let end = data_start.checked_add(total)?;
        if end > raw_pdf.len() {
            continue;
        }
        if parse_ascii_xref_entry_at(raw_pdf, data_start).is_none() {
            continue;
        }
        if count > 1
            && parse_ascii_xref_entry_at(raw_pdf, data_start + (count - 1) * stride).is_none()
        {
            continue;
        }
        let after = skip_pdf_ws(raw_pdf, end);
        if after < raw_pdf.len()
            && (raw_pdf[after..].starts_with(b"trailer") || raw_pdf[after].is_ascii_digit())
        {
            return Some(stride);
        }
    }
    None
}

fn parse_one_xref_section(raw_pdf: &[u8], offset: usize) -> Option<(ParsedXref, Dictionary)> {
    let pos = skip_pdf_ws(raw_pdf, offset);
    if pos >= raw_pdf.len() {
        return None;
    }

    if raw_pdf[pos..].starts_with(b"xref") {
        let mut cursor = pos + 4;
        let mut sections: Vec<AsciiXrefSection> = Vec::new();
        let mut fallback_xref: Option<Xref> = None;

        loop {
            cursor = skip_pdf_ws(raw_pdf, cursor);
            if cursor >= raw_pdf.len() {
                return None;
            }
            if raw_pdf[cursor..].starts_with(b"trailer") {
                cursor += b"trailer".len();
                break;
            }
            let (first_id, c1) = parse_ascii_u64(raw_pdf, cursor)?;
            let (count, c2) = parse_ascii_u64(raw_pdf, c1)?;
            let data_start = skip_pdf_ws(raw_pdf, c2);

            if fallback_xref.is_none() {
                if let Some(stride) = detect_ascii_xref_stride(raw_pdf, data_start, count as usize) {
                    sections.push(AsciiXrefSection {
                        first_id: first_id as u32,
                        count: count as u32,
                        data_start,
                        stride,
                    });
                    cursor = data_start + (count as usize) * stride;
                    continue;
                }
                let mut xref = Xref::new(0, XrefType::CrossReferenceTable);
                for sec in sections.drain(..) {
                    for k in 0..sec.count {
                        if let Some(ent) = parse_ascii_xref_entry_at(
                            raw_pdf,
                            sec.data_start + (k as usize) * sec.stride,
                        ) {
                            xref.insert(sec.first_id + k, ent);
                        }
                    }
                }
                fallback_xref = Some(xref);
            }

            let xref = fallback_xref.as_mut().expect("fallback initialized");
            cursor = data_start;
            for k in 0..count {
                let (entry_off, e1) = parse_ascii_u64(raw_pdf, cursor)?;
                let (entry_gen, e2) = parse_ascii_u64(raw_pdf, e1)?;
                let flag_pos = skip_pdf_ws(raw_pdf, e2);
                if flag_pos >= raw_pdf.len() {
                    return None;
                }
                let flag = raw_pdf[flag_pos];
                cursor = flag_pos + 1;
                let id = (first_id + k) as u32;
                if flag == b'n' {
                    xref.insert(
                        id,
                        XrefEntry::Normal {
                            offset: entry_off as u32,
                            generation: entry_gen as u16,
                        },
                    );
                } else {
                    xref.insert(id, XrefEntry::Free);
                }
            }
        }

        let max_scan = raw_pdf.len().saturating_sub(cursor).min(8192);
        let tail_limit = raw_pdf[cursor..cursor + max_scan]
            .windows(b"startxref".len())
            .position(|w| w == b"startxref")
            .unwrap_or(max_scan);
        let trailer = parse_dict_via_lopdf(&raw_pdf[cursor..cursor + tail_limit])?;
        let parsed = match fallback_xref {
            Some(x) => ParsedXref::Full(x),
            None => ParsedXref::AsciiSections(sections),
        };
        Some((parsed, trailer))
    } else {
        let (obj_num, c1) = parse_ascii_u64(raw_pdf, pos)?;
        let (gen_num, _) = parse_ascii_u64(raw_pdf, c1)?;
        let obj_id: ObjectId = (obj_num as u32, gen_num as u16);

        let mut tmp_doc = Document::new();
        tmp_doc.reference_table.insert(
            obj_id.0,
            XrefEntry::Normal {
                offset: pos as u32,
                generation: obj_id.1,
            },
        );
        let tmp_reader = Reader {
            buffer: raw_pdf,
            document: tmp_doc,
        };
        let obj = tmp_reader.get_object(obj_id, &mut HashSet::new()).ok()?;
        let stream = obj.as_stream().ok()?;
        let trailer = stream.dict.clone();
        let data = stream.get_plain_content().ok()?;

        let w_arr = trailer.get(b"W").ok()?.as_array().ok()?;
        if w_arr.len() != 3 {
            return None;
        }
        let w0 = w_arr[0].as_i64().ok()? as usize;
        let w1 = w_arr[1].as_i64().ok()? as usize;
        let w2 = w_arr[2].as_i64().ok()? as usize;
        let entry_len = w0 + w1 + w2;
        if entry_len == 0 || w0 > 8 || w1 > 8 || w2 > 8 {
            return None;
        }

        let size = trailer.get(b"Size").ok()?.as_i64().ok()? as u64;
        let index_pairs: Vec<(u64, u64)> =
            if let Ok(idx_arr) = trailer.get(b"Index").and_then(|o| o.as_array()) {
                let mut pairs = Vec::with_capacity(idx_arr.len() / 2);
                for chunk in idx_arr.chunks_exact(2) {
                    let start = chunk[0].as_i64().ok()? as u64;
                    let count = chunk[1].as_i64().ok()? as u64;
                    pairs.push((start, count));
                }
                pairs
            } else {
                vec![(0, size)]
            };

        let mut xref = Xref::new(size as u32, XrefType::CrossReferenceStream);
        let mut cursor = 0usize;
        for (start, count) in index_pairs {
            for k in 0..count {
                if cursor + entry_len > data.len() {
                    break;
                }
                let entry_type = if w0 == 0 {
                    1
                } else {
                    read_be_u64(&data[cursor..cursor + w0])
                };
                let f2 = if w1 == 0 {
                    0
                } else {
                    read_be_u64(&data[cursor + w0..cursor + w0 + w1])
                };
                let f3 = if w2 == 0 {
                    0
                } else {
                    read_be_u64(&data[cursor + w0 + w1..cursor + entry_len])
                };
                cursor += entry_len;

                let id = (start + k) as u32;
                match entry_type {
                    0 => xref.insert(id, XrefEntry::Free),
                    1 => xref.insert(
                        id,
                        XrefEntry::Normal {
                            offset: f2 as u32,
                            generation: f3 as u16,
                        },
                    ),
                    2 => xref.insert(
                        id,
                        XrefEntry::Compressed {
                            container: f2 as u32,
                            index: f3 as u16,
                        },
                    ),
                    _ => {}
                }
            }
        }

        Some((ParsedXref::Full(xref), trailer))
    }
}

struct LazyPdf<'a> {
    raw_pdf: &'a [u8],
    xref_layers: Vec<ParsedXref>,
    trailer: Dictionary,
    obj_cache: HashMap<ObjectId, Object>,
    objstm_cache: HashMap<u32, HashMap<ObjectId, Object>>,
}

impl<'a> LazyPdf<'a> {
    fn open(raw_pdf: &'a [u8]) -> Option<Self> {
        let start_off = find_startxref(raw_pdf)?;
        let (first_xref, trailer) = parse_one_xref_section(raw_pdf, start_off)?;
        if trailer.has(b"Encrypt") {
            return None;
        }

        let mut xref_layers = vec![first_xref];
        let mut seen_offsets = HashSet::new();
        seen_offsets.insert(start_off);

        if let Ok(stm_off) = trailer.get(b"XRefStm").and_then(|o| o.as_i64()) {
            let off = stm_off as usize;
            if stm_off > 0 && off < raw_pdf.len() && seen_offsets.insert(off) {
                if let Some((stm_xref, _)) = parse_one_xref_section(raw_pdf, off) {
                    xref_layers.push(stm_xref);
                }
            }
        }

        let mut prev_opt = trailer.get(b"Prev").and_then(|o| o.as_i64()).ok();
        let mut hops = 0usize;
        while let Some(prev_off) = prev_opt {
            hops += 1;
            if hops > 16 || prev_off < 0 || (prev_off as usize) >= raw_pdf.len() {
                break;
            }
            let off = prev_off as usize;
            if !seen_offsets.insert(off) {
                break;
            }
            let Some((prev_xref, prev_trailer)) = parse_one_xref_section(raw_pdf, off) else {
                break;
            };
            xref_layers.push(prev_xref);
            if let Ok(stm_off) = prev_trailer.get(b"XRefStm").and_then(|o| o.as_i64()) {
                let soff = stm_off as usize;
                if stm_off > 0 && soff < raw_pdf.len() && seen_offsets.insert(soff) {
                    if let Some((stm_xref, _)) = parse_one_xref_section(raw_pdf, soff) {
                        xref_layers.push(stm_xref);
                    }
                }
            }
            prev_opt = prev_trailer.get(b"Prev").and_then(|o| o.as_i64()).ok();
        }

        Some(Self {
            raw_pdf,
            xref_layers,
            trailer,
            obj_cache: HashMap::new(),
            objstm_cache: HashMap::new(),
        })
    }

    fn lookup_entry(&self, obj_num: u32) -> Option<XrefEntry> {
        for layer in &self.xref_layers {
            match layer {
                ParsedXref::AsciiSections(secs) => {
                    for sec in secs {
                        if obj_num >= sec.first_id && obj_num < sec.first_id + sec.count {
                            let pos =
                                sec.data_start + ((obj_num - sec.first_id) as usize) * sec.stride;
                            if let Some(ent) = parse_ascii_xref_entry_at(self.raw_pdf, pos) {
                                return Some(ent);
                            }
                        }
                    }
                }
                ParsedXref::Full(xref) => {
                    if let Some(ent) = xref.get(obj_num) {
                        return Some(ent.clone());
                    }
                }
            }
        }
        None
    }

    fn read_normal_object(&self, id: ObjectId, offset: u32, generation: u16) -> Option<Object> {
        let mut tmp_doc = Document::new();
        tmp_doc
            .reference_table
            .insert(id.0, XrefEntry::Normal { offset, generation });
        let reader = Reader {
            buffer: self.raw_pdf,
            document: tmp_doc,
        };
        reader.get_object(id, &mut HashSet::new()).ok()
    }

    fn resolve_id(&mut self, id: ObjectId) -> Option<Object> {
        if let Some(cached) = self.obj_cache.get(&id) {
            return Some(cached.clone());
        }

        let entry = self.lookup_entry(id.0)?;
        let obj = match entry {
            XrefEntry::Normal { offset, generation } => {
                let mut obj = self.read_normal_object(id, offset, generation)?;
                if let Object::Stream(ref mut stream) = obj {
                    if stream.content.is_empty() {
                        if let Some(start_pos) = stream.start_position {
                            if let Ok(len_obj) = stream.dict.get(b"Length").cloned() {
                                let len = match len_obj {
                                    Object::Integer(v) => Some(v),
                                    Object::Reference(len_id) => self
                                        .resolve_id(len_id)
                                        .and_then(|o| o.as_i64().ok()),
                                    _ => None,
                                };
                                if let Some(len) = len {
                                    if len >= 0 {
                                        let end = start_pos.checked_add(len as usize)?;
                                        if end <= self.raw_pdf.len() {
                                            stream.set_content(self.raw_pdf[start_pos..end].to_vec());
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                obj
            }
            XrefEntry::Compressed { container, .. } => {
                if !self.objstm_cache.contains_key(&container) {
                    let XrefEntry::Normal { offset, generation } = self.lookup_entry(container)?
                    else {
                        return None;
                    };
                    let mut stm_obj = self.read_normal_object((container, 0), offset, generation)?;
                    let stm = stm_obj.as_stream_mut().ok()?;
                    let parsed = ObjectStream::new(stm).ok()?;
                    let map: HashMap<ObjectId, Object> = parsed.objects.into_iter().collect();
                    self.objstm_cache.insert(container, map);
                }
                self.objstm_cache.get(&container)?.get(&id)?.clone()
            }
            _ => return None,
        };

        self.obj_cache.insert(id, obj.clone());
        Some(obj)
    }

    fn resolve_obj(&mut self, obj: &Object) -> Option<Object> {
        let mut cur = obj.clone();
        for _ in 0..16 {
            if let Object::Reference(id) = cur {
                cur = self.resolve_id(id)?;
            } else {
                return Some(cur);
            }
        }
        None
    }

    fn first_n_pages(&mut self, limit: usize) -> Option<Vec<Dictionary>> {
        let root_ref = self.trailer.get(b"Root").ok()?.as_reference().ok()?;
        let catalog = self.resolve_id(root_ref)?.as_dict().ok()?.clone();
        let pages_ref = catalog.get(b"Pages").ok()?.as_reference().ok()?;

        let mut result = Vec::with_capacity(limit);
        let mut stack = vec![pages_ref];
        let mut visited = HashSet::new();

        while let Some(node_id) = stack.pop() {
            if result.len() >= limit {
                break;
            }
            if !visited.insert(node_id) {
                continue;
            }
            let dict = self.resolve_id(node_id)?.as_dict().ok()?.clone();
            let type_name = dict
                .get(b"Type")
                .ok()
                .and_then(|o| o.as_name_str().ok())
                .unwrap_or("");
            if type_name == "Page" {
                result.push(dict);
            } else if let Ok(kids_obj) = dict.get(b"Kids").cloned() {
                let kids_resolved = self.resolve_obj(&kids_obj)?;
                let kids = kids_resolved.as_array().ok()?;
                for kid in kids.iter().rev() {
                    if let Ok(kid_id) = kid.as_reference() {
                        stack.push(kid_id);
                    }
                }
            }
        }

        if result.is_empty() {
            None
        } else {
            Some(result)
        }
    }

    /// Resolve an object by ID without inserting large content streams into `obj_cache`.
    fn resolve_stream_obj(&mut self, id: ObjectId) -> Option<Object> {
        if let Some(cached) = self.obj_cache.get(&id) {
            return Some(cached.clone());
        }
        let entry = self.lookup_entry(id.0)?;
        match entry {
            XrefEntry::Normal { offset, generation } => {
                let mut obj = self.read_normal_object(id, offset, generation)?;
                if let Object::Stream(ref mut stream) = obj {
                    if stream.content.is_empty() {
                        if let Some(start_pos) = stream.start_position {
                            if let Ok(len_obj) = stream.dict.get(b"Length").cloned() {
                                let len = match len_obj {
                                    Object::Integer(v) => Some(v),
                                    Object::Reference(len_id) => self
                                        .resolve_id(len_id)
                                        .and_then(|o| o.as_i64().ok()),
                                    _ => None,
                                };
                                if let Some(len) = len {
                                    if len >= 0 {
                                        let end = start_pos.checked_add(len as usize)?;
                                        if end <= self.raw_pdf.len() {
                                            stream.set_content(self.raw_pdf[start_pos..end].to_vec());
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                Some(obj)
            }
            _ => self.resolve_id(id),
        }
    }

    fn check_first_two_pages_for_preprint_marker(&mut self) -> Option<bool> {
        let pages = self.first_n_pages(2)?;
        let mut inspected_any_stream = false;

        for page_dict in pages {
            let Ok(contents_entry) = page_dict.get(b"Contents").cloned() else {
                continue;
            };
            let stream_objs: Vec<Object> = match contents_entry {
                Object::Reference(id) => match self.resolve_stream_obj(id)? {
                    Object::Array(arr) => {
                        let mut v = Vec::with_capacity(arr.len());
                        for item in arr {
                            match item {
                                Object::Reference(sid) => v.push(self.resolve_stream_obj(sid)?),
                                other => v.push(self.resolve_obj(&other)?),
                            }
                        }
                        v
                    }
                    other => vec![other],
                },
                Object::Array(arr) => {
                    let mut v = Vec::with_capacity(arr.len());
                    for item in arr {
                        match item {
                            Object::Reference(sid) => v.push(self.resolve_stream_obj(sid)?),
                            other => v.push(self.resolve_obj(&other)?),
                        }
                    }
                    v
                }
                other => vec![other],
            };

            for obj in stream_objs {
                let stream = obj.as_stream().ok()?;
                let raw = stream.get_plain_content().ok()?;
                inspected_any_stream = true;
                if !raw.is_empty() && stream_has_preprint_marker(&raw) {
                    return Some(true);
                }
            }
        }

        if inspected_any_stream {
            Some(false)
        } else {
            None
        }
    }
}

fn load_lopdf_for_strip(raw_pdf: &[u8]) -> Option<Document> {
    let mut doc = Document::load_mem(raw_pdf).ok()?;
    if doc.is_encrypted() && doc.decrypt(b"").is_err() {
        return None;
    }
    Some(doc)
}

/// Pure-Rust `lopdf` non-destructive in-memory bioRxiv / medRxiv preprint banner stripper.
///
/// Returns `Some(cleaned_pdf_bytes)` if at least one banner `BT ... ET` block was stripped,
/// or `None` if this PDF is not a bioRxiv/medRxiv preprint (or on any parse error).
pub fn strip_preprint_banners_in_memory(raw_pdf: &[u8]) -> Option<Vec<u8>> {
    if raw_pdf.len() < 16 {
        return None;
    }

    // Ultra-fast lazy 2-page marker pre-check.
    if let Some(mut lazy) = LazyPdf::open(raw_pdf) {
        if let Some(false) = lazy.check_first_two_pages_for_preprint_marker() {
            return None;
        }
    }

    let mut doc = load_lopdf_for_strip(raw_pdf)?;
    let pages: Vec<ObjectId> = doc.get_pages().into_values().collect();
    if pages.is_empty() {
        return None;
    }

    let check_count = pages.len().min(2);
    let has_banner = pages[..check_count]
        .iter()
        .any(|&pid| page_stream_has_preprint_marker(&doc, pid));

    if !has_banner {
        return None;
    }

    let mut stripped_pages = 0usize;
    for pid in pages {
        if strip_preprint_banner_from_page(&mut doc, pid) {
            stripped_pages += 1;
        }
    }

    if stripped_pages == 0 {
        return None;
    }

    save_lopdf_cleanly(&mut doc).ok()
}

/// Return in-memory PDF bytes with bioRxiv / medRxiv header banners stripped, or `None` if the
/// PDF has no preprint banner (or on any I/O / parse error).
///
/// Never writes to disk and never mutates the original file. Uses a bounded in-memory LRU cache
/// (max 8 entries, max 64 MB per entry, max 180 MB total) caching both positive and negative hits.
pub fn get_cleaned_pdf_bytes(pdf_path: &Path) -> Option<Arc<Vec<u8>>> {
    let meta = std::fs::metadata(pdf_path).ok()?;
    let size = meta.len();
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as i128)
        .unwrap_or(0);
    let canonical = std::fs::canonicalize(pdf_path)
        .unwrap_or_else(|_| pdf_path.to_path_buf())
        .to_string_lossy()
        .into_owned();
    let cache_key: CacheKey = (canonical, mtime_ns, size);

    {
        let mut cache = CLEAN_PDF_LRU.lock();
        if let Some(hit) = cache.get(&cache_key) {
            return hit.clone();
        }
    }

    let raw_pdf = std::fs::read(pdf_path).ok()?;
    let cleaned = strip_preprint_banners_in_memory(&raw_pdf).map(Arc::new);

    let should_cache = match &cleaned {
        None => true,
        Some(bytes) => bytes.len() <= MAX_CACHE_PDF_BYTES,
    };

    if should_cache {
        let mut cache = CLEAN_PDF_LRU.lock();
        cache.put(cache_key, cleaned.clone());
        while cache.len() > 1 {
            let total_bytes: usize = cache
                .iter()
                .filter_map(|(_, v)| v.as_ref().map(|b| b.len()))
                .sum();
            if total_bytes <= MAX_CACHE_TOTAL_BYTES {
                break;
            }
            cache.pop_lru();
        }
    }

    cleaned
}

/// Clear the in-memory preprint banner LRU cache (useful in tests or low-memory cleanup).
pub fn clear_cache() {
    CLEAN_PDF_LRU.lock().clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_is_preprint_stamp_block_matches_valid_banner_with_line_continuations() {
        let block = b"BT\n/F1 10 Tf\n1 0 0 1 50 760 Tm\n(bioRxiv preprint doi: https://doi.org/10.1101/2025.01.01.123456; \\\nthis version posted January 1, 2025. The copyright holder for this preprint (which was not certi\\\r\nfied by peer review) is the author/funder, who has granted bioRxiv a license to display the preprint in perpetuity.) Tj\nET";
        assert!(is_preprint_stamp_block(block));
    }

    #[test]
    fn test_is_preprint_stamp_block_rejects_oversized_or_incomplete_blocks() {
        let mut huge = b"BT (bioRxiv preprint not certified by peer review perpetuity ".to_vec();
        huge.extend(std::iter::repeat_n(b'a', 2300));
        huge.extend_from_slice(b") Tj ET");
        assert!(!is_preprint_stamp_block(&huge));

        let body_mention = b"BT (We posted an earlier bioRxiv preprint of this study.) Tj ET";
        assert!(!is_preprint_stamp_block(body_mention));
    }
}
