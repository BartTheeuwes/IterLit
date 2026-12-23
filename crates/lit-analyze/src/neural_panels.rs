use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Result, anyhow};
use image::imageops::FilterType;
use image::{GrayImage, Luma, Rgb, RgbImage};
use imageproc::region_labelling::{Connectivity, connected_components};
use lit_core::models::PanelData;
use ndarray::Array4;
use once_cell::sync::{Lazy, OnceCell};
use ort::session::Session;
use ort::value::TensorRef;
use parking_lot::Mutex;
use regex::Regex;
use tracing::{info, warn};

use crate::ocr::{PanelOcrEngine, build_cpu_session, ort_intra_threads};
use crate::panel_verifier::{
    VerificationReport, adjust_panel_header_bars, dilate_v_1d, erode_v_1d,
    expand_clipped_panel_edges, extract_physical_letters, prep_padded_caption_crop,
    rgb_image_to_gray_vec, rgb_to_gray_luma, trim_nested_panel_boxes, verify_panels,
};
use crate::text_layout::{InputPage, norm_rect, page_needs_normalization};

/// Candidate panel letter location inside a figure (figure-relative normalized `0..1` coordinates).
#[derive(Debug, Clone)]
pub struct LabelCandidate {
    pub label: String,
    pub norm_label: String,
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
    pub score: f32,
    pub method: String, // "vector" | "ocr" | "rescue"
    pub font_key: String,
}

/// Neural subplot proposal in figure-relative normalized `0..1` coordinates.
#[derive(Debug, Clone)]
pub struct SubpanelProposal {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
    pub det_conf: f32,
    pub source: String, // "figpanel" | "medpmc"
    pub read_label: String,
    pub norm_label: String,
    pub is_prime: bool,
    pub read_score: f32,
    pub read_method: String, // "vector" | "caption_ocr" | "corner_ocr" | ""
    pub label_bbox: Option<[f32; 4]>,
}

impl SubpanelProposal {
    pub fn new(x0: f32, y0: f32, x1: f32, y1: f32, det_conf: f32, source: &str) -> Self {
        Self {
            x0,
            y0,
            x1,
            y1,
            det_conf,
            source: source.to_string(),
            read_label: String::new(),
            norm_label: String::new(),
            is_prime: false,
            read_score: 0.0,
            read_method: String::new(),
            label_bbox: None,
        }
    }

    #[inline]
    pub fn bbox(&self) -> [f32; 4] {
        [self.x0, self.y0, self.x1, self.y1]
    }
}

/// Lazy, thread-safe holder for `figpanel_yolov12` and `medpmc_yolov10` ONNX Runtime sessions.
pub struct NeuralModels {
    figpanel_path: PathBuf,
    medpmc_path: PathBuf,
    fp_session: OnceCell<Option<Mutex<Session>>>,
    mp_session: OnceCell<Option<Mutex<Session>>>,
}

static NEURAL_CACHE: Lazy<Mutex<HashMap<PathBuf, Arc<NeuralModels>>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));

/// Return a cached `Arc<NeuralModels>` for `models_dir`, reusing loaded ONNX sessions across calls.
pub fn get_neural_models(models_dir: &Path) -> Arc<NeuralModels> {
    let key = models_dir.to_path_buf();
    let mut cache = NEURAL_CACHE.lock();
    if let Some(existing) = cache.get(&key) {
        return Arc::clone(existing);
    }
    let created = Arc::new(NeuralModels::new(models_dir));
    cache.insert(key, Arc::clone(&created));
    created
}

/// Clear cached `NeuralModels` handles (call after downloading or updating ONNX weights on disk
/// so freshly installed models activate immediately without restarting the app).
pub fn clear_neural_models_cache() {
    NEURAL_CACHE.lock().clear();
}

impl NeuralModels {
    pub fn new(models_dir: &Path) -> Self {
        Self {
            figpanel_path: models_dir.join("figpanel_yolov12").join("v4.onnx"),
            medpmc_path: models_dir.join("medpmc_yolov10").join("model.onnx"),
            fp_session: OnceCell::new(),
            mp_session: OnceCell::new(),
        }
    }

    pub fn is_available(&self) -> bool {
        self.figpanel_path.is_file()
    }

    pub fn warmup(&self) {
        let _ = self.fp_session();
    }

    fn fp_session(&self) -> Option<&Mutex<Session>> {
        self.fp_session
            .get_or_init(|| {
                if !self.figpanel_path.is_file() {
                    return None;
                }
                match build_cpu_session(&self.figpanel_path, ort_intra_threads()) {
                    Ok(sess) => {
                        info!(path = %self.figpanel_path.display(), "Loaded figpanel_yolov12 ONNX");
                        Some(Mutex::new(sess))
                    }
                    Err(e) => {
                        warn!("Failed to load figpanel_yolov12 ONNX: {e}");
                        None
                    }
                }
            })
            .as_ref()
    }

    fn mp_session(&self) -> Option<&Mutex<Session>> {
        self.mp_session
            .get_or_init(|| {
                if !self.medpmc_path.is_file() {
                    return None;
                }
                match build_cpu_session(&self.medpmc_path, ort_intra_threads()) {
                    Ok(sess) => {
                        info!(path = %self.medpmc_path.display(), "Loaded medpmc_yolov10 ONNX");
                        Some(Mutex::new(sess))
                    }
                    Err(e) => {
                        warn!("Failed to load medpmc_yolov10 ONNX: {e}");
                        None
                    }
                }
            })
            .as_ref()
    }

    /// Dual-YOLO offline proposal engine (`figpanel_yolov12` primary + selective `medpmc_yolov10`).
    /// Returns `(subplot_proposals, caption_boxes)` where caption boxes are `[x0, y0, x1, y1, conf]`.
    pub fn propose_neural_subplots(
        &self,
        rgb: &RgbImage,
        expected_count: usize,
    ) -> (Vec<SubpanelProposal>, Vec<[f32; 5]>) {
        let Some(fp_sess) = self.fp_session() else {
            return (Vec::new(), Vec::new());
        };

        let fp_dets = match run_yolo_onnx(fp_sess, rgb, 0.22, 0.45) {
            Ok(d) => d,
            Err(e) => {
                warn!("figpanel_yolov12 inference failed: {e}");
                return (Vec::new(), Vec::new());
            }
        };

        // figpanel_v12 classes: 0 = caption (single-letter label), 1 = subplot (panel region)
        let cap_boxes: Vec<[f32; 5]> = fp_dets
            .iter()
            .filter(|d| (d[5] as i32) == 0 && d[4] >= 0.25)
            .map(|d| [d[0], d[1], d[2], d[3], d[4]])
            .collect();
        let mut raw_subs: Vec<[f32; 5]> = fp_dets
            .iter()
            .filter(|d| (d[5] as i32) == 1 && d[4] >= 0.28)
            .map(|d| [d[0], d[1], d[2], d[3], d[4]])
            .collect();

        // Drop ultra-thin horizontal/vertical banner slivers
        if raw_subs.len() >= 2 {
            let non_sliver: Vec<[f32; 5]> = raw_subs
                .iter()
                .copied()
                .filter(|b| {
                    let bw = b[2] - b[0];
                    let bh = b[3] - b[1];
                    let horiz_sliver = bh < 0.04 && (bw / bh.max(1e-4)) > 5.5 && b[4] < 0.85;
                    let vert_sliver = bw < 0.04 && (bh / bw.max(1e-4)) > 5.5 && b[4] < 0.85;
                    !(horiz_sliver || vert_sliver)
                })
                .collect();
            if !non_sliver.is_empty() {
                raw_subs = non_sliver;
            }
        }

        // Remove outer mega-boxes that strictly enclose >= 2 inner subplot boxes
        let mut kept_fp: Vec<[f32; 5]> = Vec::new();
        for (i, &b) in raw_subs.iter().enumerate() {
            let area_b = box_area([b[0], b[1], b[2], b[3]]);
            let children = raw_subs
                .iter()
                .enumerate()
                .filter(|&(j, o)| {
                    j != i
                        && box_area([o[0], o[1], o[2], o[3]]) < 0.78 * area_b
                        && containment([o[0], o[1], o[2], o[3]], [b[0], b[1], b[2], b[3]]) >= 0.80
                })
                .count();
            if children >= 2 {
                continue;
            }
            kept_fp.push(b);
        }

        // Deduplicate near-identical boxes (IoU > 0.78) while keeping genuine partial overlaps
        kept_fp.sort_by(|a, b| b[4].partial_cmp(&a[4]).unwrap_or(std::cmp::Ordering::Equal));
        let mut dedup_fp: Vec<[f32; 5]> = Vec::new();
        for b in kept_fp {
            if dedup_fp
                .iter()
                .any(|k| pair_iou([b[0], b[1], b[2], b[3]], [k[0], k[1], k[2], k[3]]) > 0.78)
            {
                continue;
            }
            dedup_fp.push(b);
        }

        // Selectively consult `medpmc_yolov10` ONLY when `figpanel` under-segmented
        let need_mp = dedup_fp.is_empty() || (expected_count >= 2 && dedup_fp.len() < expected_count);
        let mut proposals: Vec<SubpanelProposal> = Vec::new();

        if need_mp {
            if let Some(mp_sess) = self.mp_session() {
                let mp_dets = run_yolo_onnx(mp_sess, rgb, 0.72, 0.45).unwrap_or_default();
                let mp_boxes: Vec<[f32; 5]> = mp_dets
                    .iter()
                    .map(|d| [d[0], d[1], d[2], d[3], d[4]])
                    .collect();

                let mut clean_mp: Vec<[f32; 5]> = Vec::new();
                for (i, &b) in mp_boxes.iter().enumerate() {
                    let area_b = box_area([b[0], b[1], b[2], b[3]]);
                    let children = mp_boxes
                        .iter()
                        .enumerate()
                        .filter(|&(j, o)| {
                            j != i
                                && box_area([o[0], o[1], o[2], o[3]]) < 0.78 * area_b
                                && containment([o[0], o[1], o[2], o[3]], [b[0], b[1], b[2], b[3]])
                                    >= 0.80
                        })
                        .count();
                    if children >= 2 {
                        continue;
                    }
                    clean_mp.push(b);
                }

                if dedup_fp.is_empty() {
                    for mb in clean_mp {
                        proposals.push(SubpanelProposal::new(mb[0], mb[1], mb[2], mb[3], mb[4], "medpmc"));
                    }
                } else {
                    let mut used_mp: HashSet<usize> = HashSet::new();
                    for &fb in &dedup_fp {
                        let mut inside: Vec<usize> = clean_mp
                            .iter()
                            .enumerate()
                            .filter_map(|(idx, mb)| {
                                (mb[4] >= 0.78
                                    && containment(
                                        [mb[0], mb[1], mb[2], mb[3]],
                                        [fb[0], fb[1], fb[2], fb[3]],
                                    ) >= 0.72)
                                    .then_some(idx)
                            })
                            .collect();
                        inside.sort_by(|&a, &b| {
                            clean_mp[b][4]
                                .partial_cmp(&clean_mp[a][4])
                                .unwrap_or(std::cmp::Ordering::Equal)
                        });
                        let mut non_ov_inside: Vec<usize> = Vec::new();
                        for idx in inside {
                            let mbox = [
                                clean_mp[idx][0],
                                clean_mp[idx][1],
                                clean_mp[idx][2],
                                clean_mp[idx][3],
                            ];
                            if non_ov_inside.iter().all(|&j| {
                                pair_iou(
                                    mbox,
                                    [clean_mp[j][0], clean_mp[j][1], clean_mp[j][2], clean_mp[j][3]],
                                ) < 0.35
                            }) {
                                non_ov_inside.push(idx);
                            }
                        }
                        if non_ov_inside.len() >= 2 {
                            for idx in non_ov_inside {
                                if used_mp.insert(idx) {
                                    let mb = clean_mp[idx];
                                    proposals.push(SubpanelProposal::new(
                                        mb[0], mb[1], mb[2], mb[3], mb[4], "medpmc",
                                    ));
                                }
                            }
                        } else {
                            proposals.push(SubpanelProposal::new(
                                fb[0], fb[1], fb[2], fb[3], fb[4], "figpanel",
                            ));
                        }
                    }

                    // Add any high-confidence medpmc tiles missed completely by figpanel
                    for (idx, &mb) in clean_mp.iter().enumerate() {
                        if used_mp.contains(&idx) || mb[4] < 0.84 {
                            continue;
                        }
                        let mbox = [mb[0], mb[1], mb[2], mb[3]];
                        if proposals
                            .iter()
                            .all(|p| containment(mbox, p.bbox()) < 0.45 && pair_iou(mbox, p.bbox()) < 0.35)
                        {
                            proposals.push(SubpanelProposal::new(
                                mb[0], mb[1], mb[2], mb[3], mb[4], "medpmc",
                            ));
                        }
                    }
                }
            } else {
                for fb in dedup_fp {
                    proposals.push(SubpanelProposal::new(
                        fb[0], fb[1], fb[2], fb[3], fb[4], "figpanel",
                    ));
                }
            }
        } else {
            for fb in dedup_fp {
                proposals.push(SubpanelProposal::new(
                    fb[0], fb[1], fb[2], fb[3], fb[4], "figpanel",
                ));
            }
        }

        // Final deduplication across combined figpanel + medpmc proposals
        proposals.sort_by(|a, b| {
            b.det_conf
                .partial_cmp(&a.det_conf)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let mut dedup_final: Vec<SubpanelProposal> = Vec::new();
        for p in proposals {
            if dedup_final.iter().any(|k| pair_iou(p.bbox(), k.bbox()) > 0.72) {
                continue;
            }
            dedup_final.push(p);
        }

        (dedup_final, cap_boxes)
    }
}

/// Exact 2x2 bilinear resize matching OpenCV `cv2.resize(..., interpolation=cv2.INTER_LINEAR)`
/// with half-pixel center mapping (non-anti-aliased, preserving thin panel borders & letters).
pub(crate) fn resize_rgb_bilinear_cv2(img: &RgbImage, dst_w: u32, dst_h: u32) -> RgbImage {
    let src_w = img.width();
    let src_h = img.height();
    if dst_w == 0 || dst_h == 0 || src_w == 0 || src_h == 0 {
        return RgbImage::new(dst_w, dst_h);
    }
    if dst_w == src_w && dst_h == src_h {
        return img.clone();
    }

    let sw = src_w as usize;
    let sh = src_h as usize;
    let dw = dst_w as usize;
    let dh = dst_h as usize;
    let scale_x = sw as f64 / dw as f64;
    let scale_y = sh as f64 / dh as f64;
    let max_sx = (sw - 1) as f32;
    let max_sy = (sh - 1) as f32;

    let mut x_lut: Vec<(usize, usize, f32, f32)> = Vec::with_capacity(dw);
    for dx in 0..dw {
        let sx = (((dx as f64 + 0.5) * scale_x - 0.5) as f32).clamp(0.0, max_sx);
        let x0 = sx.floor() as usize;
        let x1 = (x0 + 1).min(sw - 1);
        let fx = sx - x0 as f32;
        x_lut.push((x0 * 3, x1 * 3, 1.0 - fx, fx));
    }

    let src_raw = img.as_raw();
    let mut dst_raw = vec![0u8; dw * dh * 3];
    let src_stride = sw * 3;
    let dst_stride = dw * 3;

    for dy in 0..dh {
        let sy = (((dy as f64 + 0.5) * scale_y - 0.5) as f32).clamp(0.0, max_sy);
        let y0 = sy.floor() as usize;
        let y1 = (y0 + 1).min(sh - 1);
        let fy = sy - y0 as f32;
        let wy0 = 1.0 - fy;
        let wy1 = fy;

        let row0 = y0 * src_stride;
        let row1 = y1 * src_stride;
        let dst_row = dy * dst_stride;

        for (dx, &(ox0, ox1, wx0, wx1)) in x_lut.iter().enumerate() {
            let p00 = row0 + ox0;
            let p01 = row0 + ox1;
            let p10 = row1 + ox0;
            let p11 = row1 + ox1;
            let dp = dst_row + dx * 3;

            for c in 0..3 {
                let top = src_raw[p00 + c] as f32 * wx0 + src_raw[p01 + c] as f32 * wx1;
                let bot = src_raw[p10 + c] as f32 * wx0 + src_raw[p11 + c] as f32 * wx1;
                let val = top * wy0 + bot * wy1;
                dst_raw[dp + c] = (val + 0.5).clamp(0.0, 255.0) as u8;
            }
        }
    }

    RgbImage::from_raw(dst_w, dst_h, dst_raw).expect("resized RGB buffer size matches dimensions")
}

/// Ultralytics-compatible 640x640 RGB letterbox with `(114, 114, 114)` padding and `/255.0` scaling.
/// Returns `(nchw_tensor, scale_ratio, pad_left, pad_top)`.
pub fn letterbox_640(rgb: &RgbImage) -> (Array4<f32>, f32, f32, f32) {
    const SIZE: usize = 640;
    let iw = rgb.width().max(1);
    let ih = rgb.height().max(1);
    let r = (SIZE as f32 / ih as f32).min(SIZE as f32 / iw as f32);
    let nw = ((iw as f32 * r).round() as u32).clamp(1, SIZE as u32);
    let nh = ((ih as f32 * r).round() as u32).clamp(1, SIZE as u32);
    let dw = (SIZE as f32 - nw as f32) / 2.0;
    let dh = (SIZE as f32 - nh as f32) / 2.0;
    let top = ((dh - 0.1).round().max(0.0) as usize).min(SIZE - nh as usize);
    let left = ((dw - 0.1).round().max(0.0) as usize).min(SIZE - nw as usize);

    let resized_owned;
    let src: &RgbImage = if nw != iw || nh != ih {
        resized_owned = resize_rgb_bilinear_cv2(rgb, nw, nh);
        &resized_owned
    } else {
        rgb
    };

    let pad_val = 114.0_f32 / 255.0_f32;
    let mut blob = Array4::<f32>::from_elem((1, 3, SIZE, SIZE), pad_val);
    let raw = src.as_raw();
    let nw_u = nw as usize;
    let nh_u = nh as usize;
    for y in 0..nh_u {
        let row_off = y * nw_u * 3;
        let dy = top + y;
        for x in 0..nw_u {
            let p = row_off + x * 3;
            let dx = left + x;
            blob[[0, 0, dy, dx]] = raw[p] as f32 / 255.0;
            blob[[0, 1, dy, dx]] = raw[p + 1] as f32 / 255.0;
            blob[[0, 2, dy, dx]] = raw[p + 2] as f32 / 255.0;
        }
    }

    (blob, r, left as f32, top as f32)
}

/// Run an Ultralytics-exported ONNX detector `(1, 3, 640, 640) -> (1, 4+nc, 8400)` on an RGB image.
/// Returns normalized figure-relative detections `[x0, y0, x1, y1, conf, cls_id]`.
pub fn run_yolo_onnx(
    sess: &Mutex<Session>,
    rgb: &RgbImage,
    conf_thresh: f32,
    iou_thresh: f32,
) -> Result<Vec<[f32; 6]>> {
    let iw = rgb.width() as f32;
    let ih = rgb.height() as f32;
    if iw < 2.0 || ih < 2.0 {
        return Ok(Vec::new());
    }
    let (blob, r, pad_x, pad_y) = letterbox_640(rgb);
    let tensor = TensorRef::from_array_view(blob.view())
        .map_err(|e| anyhow!("YOLO TensorRef failed: {e}"))?;

    let mut guard = sess.lock();
    let outputs = guard
        .run(ort::inputs![tensor])
        .map_err(|e| anyhow!("YOLO session.run failed: {e}"))?;
    let out_arr = outputs[0]
        .try_extract_array::<f32>()
        .map_err(|e| anyhow!("YOLO try_extract_array failed: {e}"))?;

    let shape = out_arr.shape();
    if shape.len() != 3 || shape[1] < 5 {
        return Err(anyhow!("Unexpected YOLO output shape: {shape:?}"));
    }
    let channels = shape[1];
    let num_preds = shape[2];
    let nc = channels - 4;

    let mut by_class: HashMap<usize, Vec<([f32; 4], f32)>> = HashMap::new();
    for p in 0..num_preds {
        let mut best_cid = 0usize;
        let mut best_conf = f32::NEG_INFINITY;
        for c in 0..nc {
            let v = out_arr[[0, 4 + c, p]];
            if v > best_conf {
                best_conf = v;
                best_cid = c;
            }
        }
        if best_conf < conf_thresh {
            continue;
        }
        let cx = out_arr[[0, 0, p]];
        let cy = out_arr[[0, 1, p]];
        let bw = out_arr[[0, 2, p]];
        let bh = out_arr[[0, 3, p]];
        let x0 = (((cx - bw * 0.5) - pad_x) / r / iw).clamp(0.0, 1.0);
        let y0 = (((cy - bh * 0.5) - pad_y) / r / ih).clamp(0.0, 1.0);
        let x1 = (((cx + bw * 0.5) - pad_x) / r / iw).clamp(0.0, 1.0);
        let y1 = (((cy + bh * 0.5) - pad_y) / r / ih).clamp(0.0, 1.0);
        by_class
            .entry(best_cid)
            .or_default()
            .push(([x0, y0, x1, y1], best_conf));
    }

    let mut results: Vec<[f32; 6]> = Vec::new();
    let mut cids: Vec<usize> = by_class.keys().copied().collect();
    cids.sort_unstable();
    for cid in cids {
        let items = &by_class[&cid];
        let keep = nms_boxes(items, iou_thresh);
        for k in keep {
            let (b, conf) = items[k];
            if (b[2] - b[0]) < 0.008 || (b[3] - b[1]) < 0.008 {
                continue;
            }
            results.push([b[0], b[1], b[2], b[3], conf, cid as f32]);
        }
    }
    Ok(results)
}

fn nms_boxes(items: &[([f32; 4], f32)], iou_thresh: f32) -> Vec<usize> {
    if items.is_empty() {
        return Vec::new();
    }
    let mut order: Vec<usize> = (0..items.len()).collect();
    order.sort_by(|&a, &b| {
        items[b]
            .1
            .partial_cmp(&items[a].1)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut keep = Vec::new();
    let mut suppressed = vec![false; items.len()];
    for pos in 0..order.len() {
        let i = order[pos];
        if suppressed[i] {
            continue;
        }
        keep.push(i);
        let bi = items[i].0;
        for &j in &order[(pos + 1)..] {
            if !suppressed[j] && pair_iou(bi, items[j].0) > iou_thresh {
                suppressed[j] = true;
            }
        }
    }
    keep
}

#[inline]
pub(crate) fn box_area(b: [f32; 4]) -> f32 {
    (b[2] - b[0]).max(0.0) * (b[3] - b[1]).max(0.0)
}

#[inline]
pub(crate) fn containment(inner: [f32; 4], outer: [f32; 4]) -> f32 {
    let ix0 = inner[0].max(outer[0]);
    let iy0 = inner[1].max(outer[1]);
    let ix1 = inner[2].min(outer[2]);
    let iy1 = inner[3].min(outer[3]);
    let inter = (ix1 - ix0).max(0.0) * (iy1 - iy0).max(0.0);
    inter / box_area(inner).max(1e-6)
}

#[inline]
pub(crate) fn pair_iou(a: [f32; 4], b: [f32; 4]) -> f32 {
    let ix0 = a[0].max(b[0]);
    let iy0 = a[1].max(b[1]);
    let ix1 = a[2].min(b[2]);
    let iy1 = a[3].min(b[3]);
    let inter = (ix1 - ix0).max(0.0) * (iy1 - iy0).max(0.0);
    inter / (box_area(a) + box_area(b) - inter).max(1e-6)
}

#[inline]
fn round5(v: f32) -> f32 {
    (v * 100_000.0).round() / 100_000.0
}

#[inline]
fn round2(v: f32) -> f32 {
    (v * 100.0).round() / 100.0
}

static LABEL_TOKEN_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"^\(?([A-Za-z])(['"′″\u{2018}\u{2019}\u{201c}\u{201d}]{1,2})?\)?[\.,:]?$"#).unwrap()
});
static LABEL_TOKEN_ALT_PRIME_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^([A-Za-z])([`´°\^])$").unwrap());
static VECTOR_SINGLE_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^\(?([A-Za-z])\)?$").unwrap());
static OCR_SINGLE_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^\(?([A-Za-z])\)?[\.,:]?$").unwrap());
static OCR_MERGED_LEFT_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^([A-Za-z])\s+[A-Z][a-z]{2,}").unwrap());

/// Parse a single panel letter token such as `"A"`, `"(b)"`, `"A'"`, `"E''"`, `"B′"`.
/// Returns `(base_letter, is_prime)`.
pub fn parse_single_panel_token(text: &str) -> Option<(char, bool)> {
    let t = text.trim();
    if t.is_empty() {
        return None;
    }
    if let Some(caps) = LABEL_TOKEN_RE.captures(t) {
        let ch = caps.get(1)?.as_str().chars().next()?;
        let is_prime = caps.get(2).is_some();
        return Some((ch, is_prime));
    }
    if let Some(caps) = LABEL_TOKEN_ALT_PRIME_RE.captures(t) {
        let ch = caps.get(1)?.as_str().chars().next()?;
        return Some((ch, true));
    }
    None
}

fn is_bold_font(is_bold_flag: bool, font_name: &str) -> bool {
    if is_bold_flag {
        return true;
    }
    let f = font_name.to_ascii_lowercase();
    f.contains("bold")
        || f.contains("black")
        || f.contains("blk")
        || f.contains("heavy")
        || f.ends_with(".b")
        || f.contains("-b")
        || f.contains("demi")
}

struct SpanInfo {
    txt: String,
    sb: [f32; 4],
    sz: f32,
    bold: bool,
    font_name: String,
    fkey: String,
    line_idx: usize,
}

/// Merge consecutive word-level PDF spans on the same visual line that share identical
/// `(font_name, bold, |font_size diff| < 0.6)` within a normal single-space gap, matching
/// PyMuPDF `page.get_text("dict")` span formation so phrases like `"a single region"` do
/// not emit isolated single-letter `"a"` candidates while standalone panel letters stay intact.
fn merge_vector_word_spans(
    mut raw_spans: Vec<SpanInfo>,
    page_w: f32,
    page_h: f32,
) -> Vec<SpanInfo> {
    if raw_spans.len() <= 1 {
        return raw_spans;
    }

    let aspect = if page_w > 10.0 && page_h > 10.0 {
        page_w / page_h
    } else {
        1.0
    };

    raw_spans.sort_by(|a, b| {
        let cya = 0.5 * (a.sb[1] + a.sb[3]);
        let cyb = 0.5 * (b.sb[1] + b.sb[3]);
        cya.total_cmp(&cyb).then_with(|| a.sb[0].total_cmp(&b.sb[0]))
    });

    let mut lines: Vec<Vec<SpanInfo>> = Vec::new();
    for sp in raw_spans {
        let sp_h = (sp.sb[3] - sp.sb[1]).max(1e-5);
        let sp_cy = 0.5 * (sp.sb[1] + sp.sb[3]);

        let fits_last = lines.last().map_or(false, |line| {
            let ref_sp = &line[0];
            let ref_h = (ref_sp.sb[3] - ref_sp.sb[1]).max(1e-5);
            let ref_cy = 0.5 * (ref_sp.sb[1] + ref_sp.sb[3]);
            let min_h = sp_h.min(ref_h);
            let y_ov = sp.sb[3].min(ref_sp.sb[3]) - sp.sb[1].max(ref_sp.sb[1]);
            (sp_cy - ref_cy).abs() <= 0.45 * min_h
                || y_ov >= 0.70 * min_h
                || (sp.line_idx > 0 && sp.line_idx == ref_sp.line_idx && y_ov > 0.25 * min_h)
        });

        if fits_last {
            lines.last_mut().unwrap().push(sp);
        } else {
            lines.push(vec![sp]);
        }
    }

    let mut merged: Vec<SpanInfo> = Vec::new();
    for mut line in lines {
        line.sort_by(|a, b| a.sb[0].total_cmp(&b.sb[0]));
        let mut line_merged: Vec<SpanInfo> = Vec::with_capacity(line.len());
        for sp in line {
            let mut did_merge = false;
            if let Some(prev) = line_merged.last_mut() {
                let prev_h = (prev.sb[3] - prev.sb[1]).max(1e-5);
                let sp_h = (sp.sb[3] - sp.sb[1]).max(1e-5);
                let prev_cy = 0.5 * (prev.sb[1] + prev.sb[3]);
                let sp_cy = 0.5 * (sp.sb[1] + sp.sb[3]);
                let min_h = prev_h.min(sp_h);
                let max_h = prev_h.max(sp_h);
                let y_ov = prev.sb[3].min(sp.sb[3]) - prev.sb[1].max(sp.sb[1]);
                let same_y = (prev_cy - sp_cy).abs() <= 0.45 * min_h
                    || y_ov >= 0.70 * min_h
                    || (sp.line_idx > 0 && sp.line_idx == prev.line_idx && y_ov > 0.25 * min_h);
                let same_style = prev.font_name == sp.font_name
                    && prev.bold == sp.bold
                    && (prev.sz - sp.sz).abs() < 0.6;
                let gap_y = (sp.sb[0] - prev.sb[2]) * aspect;
                if same_y && same_style && gap_y >= -0.25 * max_h && gap_y <= 0.65 * max_h {
                    prev.txt.push(' ');
                    prev.txt.push_str(&sp.txt);
                    prev.sb[0] = prev.sb[0].min(sp.sb[0]);
                    prev.sb[1] = prev.sb[1].min(sp.sb[1]);
                    prev.sb[2] = prev.sb[2].max(sp.sb[2]);
                    prev.sb[3] = prev.sb[3].max(sp.sb[3]);
                    did_merge = true;
                }
            }
            if !did_merge {
                line_merged.push(sp);
            }
        }
        merged.extend(line_merged);
    }

    merged
}

/// Extract single-letter panel label candidates from PDF vector words inside `fig_bbox`,
/// including bold/font-size/case/isolation scoring and sibling-font recovery.
pub fn detect_vector_labels(
    page: &InputPage,
    fig_bbox: [f32; 4],
    fig_page: usize,
    caption_page: usize,
    caption_bbox: Option<[f32; 4]>,
    expected_set: &HashSet<String>,
    expected_is_upper: Option<bool>,
) -> Vec<LabelCandidate> {
    let [fx0, fy0, fx1, fy1] = fig_bbox;
    let fw = (fx1 - fx0).max(1e-4);
    let fh = (fy1 - fy0).max(1e-4);

    let mut max_y1 = fy1;
    if caption_page == fig_page {
        if let Some(cb) = caption_bbox {
            if cb[1] >= fy1 - 0.015 {
                max_y1 = fy1.min(cb[1] - 0.004);
            }
        }
    }

    let needs_norm = page_needs_normalization(page);
    let mut raw_spans: Vec<SpanInfo> = Vec::new();
    for w in &page.words {
        let txt = w.text.trim();
        if txt.is_empty() {
            continue;
        }
        let sb = norm_rect(w.bbox, page, needs_norm);
        // Quick clip check against figure region
        if sb[2] < fx0 || sb[0] > fx1 || sb[3] < fy0 || sb[1] > max_y1 {
            continue;
        }
        let sz = if w.font_size > 0.1 { w.font_size } else { 8.0 };
        let bold = is_bold_font(w.is_bold, &w.font_name);
        let rounded_sz = (sz * 2.0).round() / 2.0;
        let fkey = format!("{}:{:.1}", w.font_name, rounded_sz);
        raw_spans.push(SpanInfo {
            txt: txt.to_string(),
            sb,
            sz,
            bold,
            font_name: w.font_name.clone(),
            fkey,
            line_idx: w.line_idx,
        });
    }

    if raw_spans.is_empty() {
        return Vec::new();
    }

    let all_spans = merge_vector_word_spans(raw_spans, page.width, page.height);

    let mut raw_single_cands: Vec<LabelCandidate> = Vec::new();
    for (idx, sp) in all_spans.iter().enumerate() {
        let Some(caps) = VECTOR_SINGLE_RE.captures(&sp.txt) else {
            continue;
        };
        let Some(ch) = caps.get(1).and_then(|m| m.as_str().chars().next()) else {
            continue;
        };
        let nl = ch.to_ascii_lowercase().to_string();
        let cx = 0.5 * (sp.sb[0] + sp.sb[2]);
        let cy = 0.5 * (sp.sb[1] + sp.sb[3]);
        if !(fx0 <= cx && cx <= fx1 && fy0 <= cy && cy <= max_y1) {
            continue;
        }

        // Check horizontal isolation on the same baseline
        let mut has_immediate_left = false;
        let mut has_immediate_right = false;
        let sp_h = (sp.sb[3] - sp.sb[1]).max(1e-4);
        for (j, osp) in all_spans.iter().enumerate() {
            if j == idx {
                continue;
            }
            let y_ov = sp.sb[3].min(osp.sb[3]) - sp.sb[1].max(osp.sb[1]);
            if y_ov > 0.35 * sp_h {
                let gap_l = sp.sb[0] - osp.sb[2];
                if (0.0..=0.012).contains(&gap_l) {
                    has_immediate_left = true;
                }
                let gap_r = osp.sb[0] - sp.sb[2];
                if (0.0..=0.008).contains(&gap_r) && osp.txt.chars().count() > 1 {
                    has_immediate_right = true;
                }
            }
        }

        let mut score = 0.0_f32;
        if sp.bold {
            score += 6.0;
        }
        if sp.sz >= 8.5 {
            score += 2.5;
        } else if sp.sz >= 5.5 {
            score += 1.0;
        } else {
            score -= 1.5;
        }
        if let Some(exp_up) = expected_is_upper {
            if ch.is_ascii_uppercase() == exp_up {
                score += 3.0;
            } else {
                score -= 2.5;
            }
        }
        if !has_immediate_left {
            score += 2.0;
        } else {
            score -= 3.0;
        }
        if has_immediate_right && !sp.bold {
            score -= 1.0;
        }
        if score < 3.0 {
            continue;
        }

        raw_single_cands.push(LabelCandidate {
            label: ch.to_string(),
            norm_label: nl,
            x0: ((sp.sb[0] - fx0) / fw).clamp(0.0, 1.0),
            y0: ((sp.sb[1] - fy0) / fh).clamp(0.0, 1.0),
            x1: ((sp.sb[2] - fx0) / fw).clamp(0.0, 1.0),
            y1: ((sp.sb[3] - fy0) / fh).clamp(0.0, 1.0),
            score,
            method: "vector".to_string(),
            font_key: sp.fkey.clone(),
        });
    }

    if expected_set.is_empty() {
        return raw_single_cands
            .into_iter()
            .filter(|c| c.score >= 5.0)
            .collect();
    }

    let mut matched: Vec<LabelCandidate> = raw_single_cands
        .iter()
        .filter(|c| expected_set.contains(&c.norm_label))
        .cloned()
        .collect();

    // Sibling-font recovery when >= 2 expected vector labels share the exact same bold font_key
    if matched.len() >= 2 {
        let mut fkey_counts: HashMap<&str, usize> = HashMap::new();
        for c in &matched {
            *fkey_counts.entry(c.font_key.as_str()).or_insert(0) += 1;
        }
        let dom_fkey_opt: Option<String> = fkey_counts
            .into_iter()
            .max_by_key(|&(_, cnt)| cnt)
            .and_then(|(fk, cnt)| (cnt >= 2).then(|| fk.to_string()));
        if let Some(dom_fkey) = dom_fkey_opt {
            let max_exp_ord = expected_set
                .iter()
                .filter_map(|s| s.bytes().next())
                .max()
                .unwrap_or(b'a');
            let upper_ord = b'z'.min(max_exp_ord.saturating_add(2));
            for c in &raw_single_cands {
                let b_ord = c.norm_label.bytes().next().unwrap_or(0);
                if !expected_set.contains(&c.norm_label)
                    && c.font_key == dom_fkey
                    && (b'a'..=upper_ord).contains(&b_ord)
                    && c.score >= 6.0
                {
                    matched.push(c.clone());
                }
            }
        }
    }

    matched
}

/// Populate `read_label`, `norm_label`, `is_prime`, `read_score`, `read_method`, `label_bbox`
/// on each neural proposal from:
///   1. PDF vector single-letter spans
///   2. `figpanel_yolov12` caption boxes -> batched normal + inverted `ocr.recognize_single_crops`
///   3. Targeted top-left corner patch OCR (2x normal + white-on-dark HSV isolation).
pub fn attach_labels_to_proposals(
    rgb: &RgbImage,
    proposals: &mut [SubpanelProposal],
    cap_boxes: &[[f32; 5]],
    vec_cands: &[LabelCandidate],
    expected_set: &HashSet<String>,
    expected_is_upper: Option<bool>,
    ocr_engine: &dyn PanelOcrEngine,
) {
    let iw = rgb.width() as usize;
    let ih = rgb.height() as usize;
    if iw == 0 || ih == 0 || proposals.is_empty() {
        return;
    }
    let gray = rgb_image_to_gray_vec(rgb);

    // --- Source 1: PDF vector candidates ---
    if !vec_cands.is_empty() {
        let mut sorted_vc = vec_cands.to_vec();
        sorted_vc.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        for vc in sorted_vc {
            let vcx = 0.5 * (vc.x0 + vc.x1);
            let vcy = 0.5 * (vc.y0 + vc.y1);
            let mut best_idx: Option<usize> = None;
            let mut best_d = 1e9_f32;
            for (i, p) in proposals.iter().enumerate() {
                let pw = p.x1 - p.x0;
                let ph = p.y1 - p.y0;
                let in_tl = (p.x0 - 0.045 <= vcx && vcx <= p.x0 + (pw * 0.40).max(0.08))
                    && (p.y0 - 0.035 <= vcy && vcy <= p.y0 + (ph * 0.35).max(0.07));
                if !in_tl {
                    continue;
                }
                let d = ((vcx - p.x0).powi(2) + (vcy - p.y0).powi(2)).sqrt();
                if d < best_d {
                    best_d = d;
                    best_idx = Some(i);
                }
            }
            if let Some(i) = best_idx {
                let p = &mut proposals[i];
                if vc.score > p.read_score {
                    p.read_label = vc.label;
                    p.norm_label = vc.norm_label;
                    p.is_prime = false;
                    p.read_score = (vc.score + 2.0).min(10.0);
                    p.read_method = "vector".to_string();
                    p.label_bbox = Some([vc.x0, vc.y0, vc.x1, vc.y1]);
                }
            }
        }
    }

    // --- Source 2: `figpanel_yolov12` caption boxes -> batched normal + inverted OCR ---
    if !cap_boxes.is_empty() {
        let mut sorted_caps = cap_boxes.to_vec();
        sorted_caps.sort_by(|a, b| b[4].partial_cmp(&a[4]).unwrap_or(std::cmp::Ordering::Equal));

        let mut crops_norm: Vec<GrayImage> = Vec::new();
        let mut crops_inv: Vec<GrayImage> = Vec::new();
        let mut cb_meta: Vec<([f32; 5], f32)> = Vec::new();

        for cb in sorted_caps {
            let [cx0, cy0, cx1, cy1, _] = cb;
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

            let mut read_caps: Vec<([f32; 5], char, bool, f32)> = Vec::new();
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
                    read_caps.push((cb, ch, is_prime, sc));
                }
            }

            read_caps.sort_by(|a, b| b.3.partial_cmp(&a.3).unwrap_or(std::cmp::Ordering::Equal));
            for (cb, ch, is_prime, sc) in read_caps {
                let [cx0, cy0, cx1, cy1, _] = cb;
                let ccx = 0.5 * (cx0 + cx1);
                let ccy = 0.5 * (cy0 + cy1);
                let nl = ch.to_ascii_lowercase().to_string();
                let mut best_idx: Option<usize> = None;
                let mut best_cost = 1e9_f32;

                for (i, p) in proposals.iter().enumerate() {
                    let pw = p.x1 - p.x0;
                    let ph = p.y1 - p.y0;
                    let in_top_zone = (p.x0 - 0.06 <= ccx && ccx <= p.x0 + (pw * 0.78).max(0.14))
                        && (p.y0 - 0.045 <= ccy && ccy <= p.y0 + (ph * 0.34).max(0.08));
                    if !in_top_zone {
                        continue;
                    }
                    let inside = p.x0 - 0.005 <= ccx
                        && ccx <= p.x1 + 0.005
                        && p.y0 - 0.005 <= ccy
                        && ccy <= p.y1 + 0.005;
                    let mut d = ((ccx - p.x0).powi(2) + (ccy - p.y0).powi(2)).sqrt();
                    if inside {
                        d -= 0.06;
                    }
                    if !p.norm_label.is_empty() && p.norm_label != nl && p.read_score >= 5.0 {
                        d += 0.45;
                    }
                    d += 0.08 * box_area(p.bbox());
                    if d < best_cost {
                        best_cost = d;
                        best_idx = Some(i);
                    }
                }

                if let Some(i) = best_idx {
                    let p = &mut proposals[i];
                    if p.norm_label.is_empty() || p.norm_label == nl || sc > p.read_score + 1.0 {
                        if p.norm_label == nl && is_prime {
                            p.is_prime = true;
                        } else if sc > p.read_score || p.norm_label.is_empty() {
                            p.read_label = ch.to_string();
                            p.norm_label = nl;
                            p.is_prime = is_prime;
                            p.read_score = sc;
                            p.read_method = "caption_ocr".to_string();
                            p.label_bbox = Some([cx0, cy0, cx1, cy1]);
                        }
                    }
                }
            }
        }
    }

    // --- Source 3: Targeted top-left corner patch OCR (2x normal + white-on-dark HSV isolation) ---
    let extra_tiles = !expected_set.is_empty() && proposals.len() > expected_set.len();
    for p in proposals.iter_mut() {
        if p.read_score >= 6.5 && !(extra_tiles && p.source == "medpmc" && !p.is_prime) {
            continue;
        }
        let px0 = ((p.x0 * iw as f32) as isize - 4).max(0) as usize;
        let py0 = ((p.y0 * ih as f32) as isize - 4).max(0) as usize;
        let bw_px = 20usize.max(((p.x1 - p.x0) * iw as f32) as usize);
        let bh_px = 20usize.max(((p.y1 - p.y0) * ih as f32) as usize);
        let px1 = (px0 + ((bw_px as f32 * 0.46) as usize).max(75).min(215)).min(iw);
        let py1 = (py0 + ((bh_px as f32 * 0.28) as usize).max(55).min(115)).min(ih);
        let pw_p = px1.saturating_sub(px0);
        let ph_p = py1.saturating_sub(py0);
        if pw_p < 10 || ph_p < 10 {
            continue;
        }

        let patch = image::imageops::crop_imm(rgb, px0 as u32, py0 as u32, pw_p as u32, ph_p as u32)
            .to_image();

        // Mode A: Normal 2x upscaled patch
        let up_rgb = image::imageops::resize(
            &patch,
            (pw_p * 2) as u32,
            (ph_p * 2) as u32,
            FilterType::CatmullRom,
        );
        let res_norm = ocr_engine.detect_and_recognize(&up_rgb);

        // Mode B: White-on-dark HSV isolation when 40th percentile gray < 145
        let mut patch_grays: Vec<u8> = Vec::with_capacity(pw_p * ph_p);
        for px in patch.as_raw().chunks_exact(3) {
            patch_grays.push(rgb_to_gray_luma(px[0], px[1], px[2]));
        }
        let p40_idx = (patch_grays.len() * 40) / 100;
        let p40 = if !patch_grays.is_empty() {
            let nth_idx = p40_idx.min(patch_grays.len() - 1);
            let (_, nth, _) = patch_grays.select_nth_unstable(nth_idx);
            *nth
        } else {
            255
        };

        let res_inv = if p40 < 145 {
            let mut inv_clean = RgbImage::new(pw_p as u32, ph_p as u32);
            for (x, y, px) in patch.enumerate_pixels() {
                let r = px[0];
                let g = px[1];
                let b = px[2];
                let v = r.max(g).max(b);
                let min_c = r.min(g).min(b);
                let s = if v == 0 {
                    0u32
                } else {
                    ((v - min_c) as u32 * 255) / v as u32
                };
                // OpenCV HSV white isolation: V > 180 && S < 90 -> black text (0) on white (255)
                let out_v = if v > 180 && s < 90 { 0u8 } else { 255u8 };
                inv_clean.put_pixel(x, y, Rgb([out_v, out_v, out_v]));
            }
            let inv_up = image::imageops::resize(
                &inv_clean,
                (pw_p * 2) as u32,
                (ph_p * 2) as u32,
                FilterType::CatmullRom,
            );
            ocr_engine.detect_and_recognize(&inv_up)
        } else {
            Vec::new()
        };

        let mut candidates_found: Vec<(char, bool, f32, [f32; 4])> = Vec::new();
        for det in res_norm.into_iter().chain(res_inv.into_iter()) {
            let Some((ch, is_prime)) = parse_single_panel_token(&det.text) else {
                continue;
            };
            let nl = ch.to_ascii_lowercase().to_string();
            if !expected_set.is_empty() && !expected_set.contains(&nl) {
                continue;
            }
            let mut qx0 = f32::INFINITY;
            let mut qy0 = f32::INFINITY;
            let mut qx1 = f32::NEG_INFINITY;
            let mut qy1 = f32::NEG_INFINITY;
            for pt in &det.quad {
                let ux = pt[0] * 0.5;
                let uy = pt[1] * 0.5;
                qx0 = qx0.min(ux);
                qy0 = qy0.min(uy);
                qx1 = qx1.max(ux);
                qy1 = qy1.max(uy);
            }
            let rel_x = qx0 / pw_p.max(1) as f32;
            let rel_y = qy0 / ph_p.max(1) as f32;
            if rel_x > 0.65 || rel_y > 0.65 {
                continue;
            }
            let mut sc = det.confidence * 6.0 + (1.0 - rel_x) * 1.2 + (1.0 - rel_y) * 1.2;
            if let Some(exp_up) = expected_is_upper {
                if ch.is_ascii_uppercase() == exp_up {
                    sc += 1.0;
                }
            }
            if is_prime {
                sc += 0.3;
            }
            let lb = [
                ((px0 as f32 + qx0) / iw as f32).clamp(0.0, 1.0),
                ((py0 as f32 + qy0) / ih as f32).clamp(0.0, 1.0),
                ((px0 as f32 + qx1) / iw as f32).clamp(0.0, 1.0),
                ((py0 as f32 + qy1) / ih as f32).clamp(0.0, 1.0),
            ];
            candidates_found.push((ch, is_prime, sc, lb));
        }

        if !candidates_found.is_empty() {
            candidates_found.sort_by(|a, b| b.2.partial_cmp(&a.2).unwrap_or(std::cmp::Ordering::Equal));
            let (ch, is_prime, sc, lb) = candidates_found[0];
            let nl = ch.to_ascii_lowercase().to_string();
            if p.norm_label == nl && is_prime {
                p.is_prime = true;
            } else if sc > p.read_score {
                p.read_label = ch.to_string();
                p.norm_label = nl;
                p.is_prime = is_prime;
                p.read_score = sc;
                p.read_method = "corner_ocr".to_string();
                p.label_bbox = Some(lb);
            }
        }
    }
}

fn union_proposals(a: &SubpanelProposal, b: &SubpanelProposal) -> SubpanelProposal {
    SubpanelProposal {
        x0: a.x0.min(b.x0),
        y0: a.y0.min(b.y0),
        x1: a.x1.max(b.x1),
        y1: a.y1.max(b.y1),
        det_conf: a.det_conf.max(b.det_conf),
        source: a.source.clone(),
        read_label: if !a.read_label.is_empty() {
            a.read_label.clone()
        } else {
            b.read_label.clone()
        },
        norm_label: if !a.norm_label.is_empty() {
            a.norm_label.clone()
        } else {
            b.norm_label.clone()
        },
        is_prime: false,
        read_score: a.read_score.max(b.read_score),
        read_method: if !a.read_method.is_empty() {
            a.read_method.clone()
        } else {
            b.read_method.clone()
        },
        label_bbox: a.label_bbox.or(b.label_bbox),
    }
}

/// Merge zoomed/inset sub-views (A', A'', B', E'), adjacent duplicate-letter tiles,
/// and unlabeled adjacent schematic cartoons immediately left of a labeled tile.
pub fn merge_subview_proposals(
    proposals: Vec<SubpanelProposal>,
    expected_panels: &[String],
) -> Vec<SubpanelProposal> {
    if expected_panels.is_empty() || proposals.len() <= expected_panels.len() {
        return proposals;
    }

    let mut items = proposals;
    items.sort_by(|a, b| {
        let ra = (a.y0 / 0.08).round() as i32;
        let rb = (b.y0 / 0.08).round() as i32;
        ra.cmp(&rb)
            .then_with(|| a.x0.partial_cmp(&b.x0).unwrap_or(std::cmp::Ordering::Equal))
    });

    // Pass 1: Merge explicit prime tiles into same-letter parent
    let mut merged: Vec<SubpanelProposal> = Vec::new();
    for p in items {
        if p.is_prime && !p.norm_label.is_empty() {
            let mut parent_idx: Option<usize> = None;
            for i in (0..merged.len()).rev() {
                let m = &merged[i];
                if m.norm_label != p.norm_label {
                    continue;
                }
                let y_ov = m.y1.min(p.y1) - m.y0.max(p.y0);
                let min_h = (m.y1 - m.y0).min(p.y1 - p.y0).max(1e-4);
                let x_gap = p.x0 - m.x1;
                let y_gap = p.y0 - m.y1;
                if (y_ov / min_h > 0.35 && (-0.05..=0.14).contains(&x_gap))
                    || ((m.x0 - p.x0).abs() < 0.08 && (-0.04..=0.10).contains(&y_gap))
                {
                    parent_idx = Some(i);
                    break;
                }
            }
            if let Some(pi) = parent_idx {
                merged[pi] = union_proposals(&merged[pi], &p);
                continue;
            }
        }
        merged.push(p);
    }

    // Pass 2: Merge immediately adjacent same-row tiles that read the exact same base letter
    if merged.len() > expected_panels.len() {
        let mut pass2: Vec<SubpanelProposal> = Vec::new();
        for p in merged {
            if !p.norm_label.is_empty() {
                if let Some(prev) = pass2.last_mut() {
                    let y_ov = prev.y1.min(p.y1) - prev.y0.max(p.y0);
                    let min_h = (prev.y1 - prev.y0).min(p.y1 - p.y0).max(1e-4);
                    let x_gap = p.x0 - prev.x1;
                    if prev.norm_label == p.norm_label
                        && y_ov / min_h > 0.45
                        && (-0.05..=0.12).contains(&x_gap)
                    {
                        *prev = union_proposals(prev, &p);
                        continue;
                    }
                }
            }
            pass2.push(p);
        }
        merged = pass2;
    }

    // Pass 3: Merge unlabeled schematic/sub-view tiles immediately LEFT of a labeled tile
    for _ in 0..3 {
        let mut excess = merged.len() as isize - expected_panels.len() as isize;
        if excess <= 0 {
            break;
        }
        let mut used = vec![false; merged.len()];
        let mut pass3: Vec<SubpanelProposal> = Vec::new();
        let mut changed = false;
        let mut i = 0usize;
        while i < merged.len() {
            if used[i] {
                i += 1;
                continue;
            }
            let cur = &merged[i];
            if excess > 0
                && cur.norm_label.is_empty()
                && i + 1 < merged.len()
                && !used[i + 1]
            {
                let nxt = &merged[i + 1];
                let y_ov = cur.y1.min(nxt.y1) - cur.y0.max(nxt.y0);
                let min_h = (cur.y1 - cur.y0).min(nxt.y1 - nxt.y0).max(1e-4);
                let x_gap = nxt.x0 - cur.x1;
                if !nxt.norm_label.is_empty()
                    && y_ov / min_h > 0.50
                    && (-0.04..=0.06).contains(&x_gap)
                {
                    pass3.push(union_proposals(nxt, cur));
                    used[i] = true;
                    used[i + 1] = true;
                    excess -= 1;
                    changed = true;
                    i += 2;
                    continue;
                }
            }
            pass3.push(cur.clone());
            used[i] = true;
            i += 1;
        }
        merged = pass3;
        if !changed {
            break;
        }
    }

    merged
}

/// Compute `0..(N-1)` reading-order ranks, automatically choosing between row-major and
/// column-major layout based on fewer alphabetical inversions among read labels.
pub fn compute_reading_ranks(proposals: &[SubpanelProposal]) -> Vec<f32> {
    let n = proposals.len();
    if n <= 1 {
        return vec![0.0; n];
    }

    let row_order = || -> Vec<usize> {
        let mut idxs: Vec<usize> = (0..n).collect();
        idxs.sort_by(|&a, &b| {
            proposals[a]
                .y0
                .partial_cmp(&proposals[b].y0)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let mut rows: Vec<Vec<usize>> = Vec::new();
        for i in idxs {
            let matches_prev = rows.last().map_or(false, |last| {
                let mean_y = last.iter().map(|&j| proposals[j].y0).sum::<f32>() / last.len() as f32;
                (proposals[i].y0 - mean_y).abs() <= 0.075
            });
            if matches_prev {
                rows.last_mut().unwrap().push(i);
            } else {
                rows.push(vec![i]);
            }
        }
        let mut out = Vec::with_capacity(n);
        for mut r in rows {
            r.sort_by(|&a, &b| {
                proposals[a]
                    .x0
                    .partial_cmp(&proposals[b].x0)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            out.extend(r);
        }
        out
    };

    let col_order = || -> Vec<usize> {
        let mut idxs: Vec<usize> = (0..n).collect();
        idxs.sort_by(|&a, &b| {
            proposals[a]
                .x0
                .partial_cmp(&proposals[b].x0)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let mut cols: Vec<Vec<usize>> = Vec::new();
        for i in idxs {
            let matches_prev = cols.last().map_or(false, |last| {
                let mean_x = last.iter().map(|&j| proposals[j].x0).sum::<f32>() / last.len() as f32;
                (proposals[i].x0 - mean_x).abs() <= 0.085
            });
            if matches_prev {
                cols.last_mut().unwrap().push(i);
            } else {
                cols.push(vec![i]);
            }
        }
        let mut out = Vec::with_capacity(n);
        for mut c in cols {
            c.sort_by(|&a, &b| {
                proposals[a]
                    .y0
                    .partial_cmp(&proposals[b].y0)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            out.extend(c);
        }
        out
    };

    let inversions = |order: &[usize]| -> usize {
        let ords: Vec<u8> = order
            .iter()
            .filter_map(|&i| {
                let p = &proposals[i];
                if !p.norm_label.is_empty() && p.read_score >= 4.0 {
                    p.norm_label.bytes().next()
                } else {
                    None
                }
            })
            .collect();
        let mut inv = 0usize;
        for a in 0..ords.len() {
            for b in (a + 1)..ords.len() {
                if ords[a] > ords[b] {
                    inv += 1;
                }
            }
        }
        inv
    };

    let r_ord = row_order();
    let c_ord = col_order();
    let chosen = if inversions(&c_ord) + 1 < inversions(&r_ord) {
        c_ord
    } else {
        r_ord
    };
    let mut ranks = vec![0.0_f32; n];
    for (rank, orig_idx) in chosen.into_iter().enumerate() {
        ranks[orig_idx] = rank as f32;
    }
    ranks
}

/// Exact minimum-cost rectangular linear sum assignment (Jonker-Volgenant / Hungarian shortest
/// augmenting path algorithm), equivalent to `scipy.optimize.linear_sum_assignment`.
/// Returns sorted pairs `(row_idx, col_idx)` of length `min(n_rows, n_cols)`.
pub fn linear_sum_assignment(cost: &[Vec<f64>]) -> Vec<(usize, usize)> {
    let nr = cost.len();
    if nr == 0 {
        return Vec::new();
    }
    let nc = cost[0].len();
    if nc == 0 {
        return Vec::new();
    }

    // Standard Hungarian shortest-augmenting-path requires n <= m (rows <= cols).
    // If nr > nc, transpose the cost matrix and swap returned pairs back.
    if nr > nc {
        let mut transposed = vec![vec![0.0_f64; nr]; nc];
        for r in 0..nr {
            for c in 0..nc {
                transposed[c][r] = cost[r][c];
            }
        }
        let mut pairs: Vec<(usize, usize)> = linear_sum_assignment(&transposed)
            .into_iter()
            .map(|(c, r)| (r, c))
            .collect();
        pairs.sort_by_key(|&(r, _)| r);
        return pairs;
    }

    let n = nr;
    let m = nc;
    // 1-indexed potentials u[0..=n], v[0..=m], column-to-row match p[0..=m], predecessor way[0..=m]
    let mut u = vec![0.0_f64; n + 1];
    let mut v = vec![0.0_f64; m + 1];
    let mut p = vec![0usize; m + 1];
    let mut way = vec![0usize; m + 1];

    for i in 1..=n {
        p[0] = i;
        let mut j0 = 0usize;
        let mut minv = vec![f64::INFINITY; m + 1];
        let mut used = vec![false; m + 1];
        loop {
            used[j0] = true;
            let i0 = p[j0];
            let mut delta = f64::INFINITY;
            let mut j1 = 0usize;
            for j in 1..=m {
                if !used[j] {
                    let cur = cost[i0 - 1][j - 1] - u[i0] - v[j];
                    if cur < minv[j] {
                        minv[j] = cur;
                        way[j] = j0;
                    }
                    if minv[j] < delta {
                        delta = minv[j];
                        j1 = j;
                    }
                }
            }
            for j in 0..=m {
                if used[j] {
                    u[p[j]] += delta;
                    v[j] -= delta;
                } else {
                    minv[j] -= delta;
                }
            }
            j0 = j1;
            if p[j0] == 0 {
                break;
            }
        }
        loop {
            let j1 = way[j0];
            p[j0] = p[j1];
            j0 = j1;
            if j0 == 0 {
                break;
            }
        }
    }

    let mut row_to_col = vec![0usize; n];
    for j in 1..=m {
        if p[j] > 0 {
            row_to_col[p[j] - 1] = j - 1;
        }
    }
    row_to_col.into_iter().enumerate().collect()
}

/// Trim pathological nesting where assigned panel A swallows >85% of assigned panel B.
pub fn trim_deep_nested_overlaps(assigned: &mut [(String, SubpanelProposal)]) {
    let n = assigned.len();
    for i in 0..n {
        for j in 0..n {
            if i == j {
                continue;
            }
            let pa_box = assigned[i].1.bbox();
            let pb_box = assigned[j].1.bbox();
            if box_area(pb_box) >= box_area(pa_box) * 0.92 {
                continue;
            }
            if containment(pb_box, pa_box) < 0.85 {
                continue;
            }
            let (ax, ay) = match assigned[i].1.label_bbox {
                Some(lb) => (lb[0], lb[1]),
                None => (pa_box[0], pa_box[1]),
            };
            let (bx, _by) = match assigned[j].1.label_bbox {
                Some(lb) => (lb[0], lb[1]),
                None => (pb_box[0], pb_box[1]),
            };
            let pb_has_lb = assigned[j].1.label_bbox.is_some();

            let mut cuts: Vec<(f32, usize, f32)> = Vec::new();
            if ay < pb_box[1] - 0.02 && pb_box[1] - pa_box[1] > 0.05 {
                cuts.push(((pb_box[1] - pa_box[1]) * (pa_box[2] - pa_box[0]), 3, pb_box[1]));
            }
            if ax < bx - 0.04 {
                let cut_x = if pb_has_lb && bx - pb_box[0] > 0.05 {
                    bx - 0.005
                } else {
                    pb_box[0]
                };
                if cut_x - pa_box[0] > 0.05 {
                    cuts.push(((pa_box[3] - pa_box[1]) * (cut_x - pa_box[0]), 2, cut_x));
                }
            }
            if ay > pb_box[3] + 0.02 && pa_box[3] - pb_box[3] > 0.05 {
                cuts.push(((pa_box[3] - pb_box[3]) * (pa_box[2] - pa_box[0]), 1, pb_box[3]));
            }
            if ax > pb_box[2] + 0.02 && pa_box[2] - pb_box[2] > 0.05 {
                cuts.push(((pa_box[3] - pa_box[1]) * (pa_box[2] - pb_box[2]), 0, pb_box[2]));
            }
            if !cuts.is_empty() {
                cuts.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
                let (_, coord_idx, val) = cuts[0];
                let pa = &mut assigned[i].1;
                match coord_idx {
                    0 => pa.x0 = val,
                    1 => pa.y0 = val,
                    2 => pa.x1 = val,
                    3 => pa.y1 = val,
                    _ => {}
                }
            }
        }
    }
}

/// Offline Neural + Vector + Targeted Corner-OCR + Global Reading-Order Panel Detector.
/// Returns `Some(panels)` when neural proposals cleanly match, or `None` to fall back to classic XY-cut.
pub fn segment_figure_panels_neural(
    models: &NeuralModels,
    fig_rgb: &RgbImage,
    fig_id: &str,
    fig_bbox: [f32; 4],
    expected_panels: &[String],
    subcaptions: &HashMap<String, String>,
    vec_cands: &[LabelCandidate],
    ocr_engine: &dyn PanelOcrEngine,
    out_cap_boxes: &mut Vec<[f32; 5]>,
) -> Option<Vec<PanelData>> {
    if !models.is_available() {
        return None;
    }

    let expected_set: HashSet<String> = expected_panels
        .iter()
        .map(|p| p.to_ascii_lowercase())
        .collect();
    let expected_is_upper: Option<bool> = if !expected_panels.is_empty() {
        let uppers = expected_panels
            .iter()
            .filter(|p| p.chars().next().map_or(false, |c| c.is_ascii_uppercase()))
            .count();
        Some(uppers * 2 >= expected_panels.len())
    } else {
        None
    };

    let (mut proposals, cap_boxes) =
        models.propose_neural_subplots(fig_rgb, expected_panels.len());
    out_cap_boxes.extend_from_slice(&cap_boxes);

    if proposals.len() < 2 && expected_panels.len() >= 2 {
        return None;
    }
    if proposals.is_empty() {
        return None;
    }

    attach_labels_to_proposals(
        fig_rgb,
        &mut proposals,
        &cap_boxes,
        vec_cands,
        &expected_set,
        expected_is_upper,
        ocr_engine,
    );
    proposals = merge_subview_proposals(proposals, expected_panels);

    let mut assigned: Vec<(String, SubpanelProposal)> = Vec::new();
    let mut display_case: HashMap<String, String> = expected_panels
        .iter()
        .map(|ep| (ep.to_ascii_lowercase(), ep.clone()))
        .collect();

    if !expected_panels.is_empty() {
        let ranks = compute_reading_ranks(&proposals);
        let n_b = proposals.len();
        let n_e = expected_panels.len();
        let mut cost = vec![vec![0.0_f64; n_e]; n_b];

        for (i, p) in proposals.iter().enumerate() {
            let norm_rank = ranks[i] as f64 / (n_b.saturating_sub(1).max(1)) as f64;
            for (j, ep) in expected_panels.iter().enumerate() {
                let nl = ep.to_ascii_lowercase();
                let norm_j = j as f64 / (n_e.saturating_sub(1).max(1)) as f64;
                let order_pen =
                    2.2 * (norm_rank - norm_j).abs() * (1.0_f64.max((n_e.min(10) as f64) * 0.45));

                let c_val = if p.norm_label == nl {
                    let vec_bonus = if p.read_method == "vector" { 3.0 } else { 0.0 };
                    let p_up = p
                        .read_label
                        .chars()
                        .next()
                        .map_or(false, |c| c.is_ascii_uppercase());
                    let ep_up = ep.chars().next().map_or(false, |c| c.is_ascii_uppercase());
                    let case_bonus = if !p.read_label.is_empty() && p_up == ep_up {
                        0.8
                    } else {
                        0.0
                    };
                    -(8.0 + (p.read_score.min(10.0) as f64) * 0.8 + vec_bonus + case_bonus)
                        + order_pen * 0.25
                } else if !p.norm_label.is_empty() && expected_set.contains(&p.norm_label) {
                    6.0 + (p.read_score.min(10.0) as f64) * 0.6 + order_pen
                } else {
                    0.5 + order_pen
                };
                cost[i][j] = c_val;
            }
        }

        let pairs = linear_sum_assignment(&cost);
        for (bi, ej) in pairs {
            let p = &proposals[bi];
            let nl = expected_panels[ej].to_ascii_lowercase();
            if !p.norm_label.is_empty()
                && p.norm_label != nl
                && p.read_score >= 6.5
                && n_b != n_e
            {
                continue;
            }
            assigned.push((nl, p.clone()));
        }

        let order_map: HashMap<String, usize> = expected_panels
            .iter()
            .enumerate()
            .map(|(idx, ep)| (ep.to_ascii_lowercase(), idx))
            .collect();
        assigned.sort_by_key(|(nl, _)| *order_map.get(nl).unwrap_or(&999));

        if assigned.is_empty() {
            return None;
        }
    } else {
        let mut labeled: Vec<SubpanelProposal> = proposals
            .into_iter()
            .filter(|p| !p.norm_label.is_empty() && p.read_score >= 4.0)
            .collect();
        if labeled.len() < 2 {
            return None;
        }
        labeled.sort_by(|a, b| {
            b.read_score
                .partial_cmp(&a.read_score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let mut by_lbl: HashMap<String, SubpanelProposal> = HashMap::new();
        for p in labeled {
            if !by_lbl.contains_key(&p.norm_label) {
                display_case.insert(p.norm_label.clone(), p.read_label.clone());
                by_lbl.insert(p.norm_label.clone(), p);
            }
        }
        if !by_lbl.contains_key("a") {
            return None;
        }
        let mut keys: Vec<String> = by_lbl.keys().cloned().collect();
        keys.sort();
        for nl in keys {
            if let Some(p) = by_lbl.remove(&nl) {
                assigned.push((nl, p));
            }
        }
    }

    trim_deep_nested_overlaps(&mut assigned);

    let [fx0, fy0, fx1, fy1] = fig_bbox;
    let fw = fx1 - fx0;
    let fh = fy1 - fy0;
    let mut panels: Vec<PanelData> = Vec::with_capacity(assigned.len());

    for (nl, p) in assigned {
        let mut bx0 = p.x0;
        let mut by0 = p.y0;
        let mut bx1 = p.x1;
        let mut by1 = p.y1;

        if let Some([lx0, ly0, lx1, ly1]) = p.label_bbox {
            if p.norm_label == nl {
                bx0 = bx0.min((lx0 - 0.004).max(0.0));
                by0 = by0.min((ly0 - 0.004).max(0.0));
                bx1 = bx1.max((lx1 + 0.004).min(1.0));
                by1 = by1.max((ly1 + 0.004).min(1.0));
            }
        }

        let page_bbox = [
            round5(fx0 + bx0 * fw),
            round5(fy0 + by0 * fh),
            round5(fx0 + bx1 * fw),
            round5(fy0 + by1 * fh),
        ];
        let label_page_bbox = if p.norm_label == nl {
            p.label_bbox.map(|[lx0, ly0, lx1, ly1]| {
                [
                    round5(fx0 + lx0 * fw),
                    round5(fy0 + ly0 * fh),
                    round5(fx0 + lx1 * fw),
                    round5(fy0 + ly1 * fh),
                ]
            })
        } else {
            None
        };

        let method_tag = if !p.read_method.is_empty() && p.norm_label == nl {
            format!("neural+{}", p.read_method)
        } else if p.norm_label != nl {
            "neural+order".to_string()
        } else {
            format!("neural_{}", p.source)
        };

        let conf = (0.55 + p.det_conf * 0.25 + p.read_score.min(10.0) * 0.02).clamp(0.55, 0.99);
        let label = display_case
            .get(&nl)
            .cloned()
            .unwrap_or_else(|| nl.to_ascii_uppercase());

        panels.push(PanelData {
            id: format!("{fig_id}_{nl}"),
            label,
            norm_label: nl.clone(),
            bbox: page_bbox,
            label_bbox: label_page_bbox,
            subcaption: subcaptions.get(&nl).cloned().unwrap_or_default(),
            detection_method: method_tag,
            confidence: round2(conf),
            mention_ids: Vec::new(),
        });
    }

    Some(panels)
}

// ============================================================================
// Classic OCR + Isolated-Glyph Rescue + Anchor-Guided Recursive XY-Cut Fallback
// (Exact parity with `backend/analyzer/panels.py`)
// ============================================================================

/// Run full-figure OCR to locate baked-in raster panel letters (classic fallback).
pub fn detect_ocr_labels(
    fig_rgb: &RgbImage,
    expected_set: &HashSet<String>,
    expected_is_upper: Option<bool>,
    ocr_engine: &dyn PanelOcrEngine,
) -> Vec<LabelCandidate> {
    let iw = fig_rgb.width() as usize;
    let ih = fig_rgb.height() as usize;
    if iw == 0 || ih == 0 {
        return Vec::new();
    }
    let dets = ocr_engine.detect_and_recognize(fig_rgb);
    if dets.is_empty() {
        return Vec::new();
    }

    let gray = rgb_image_to_gray_vec(fig_rgb);
    let mut candidates = Vec::new();

    for det in dets {
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for pt in &det.quad {
            min_x = min_x.min(pt[0]);
            min_y = min_y.min(pt[1]);
            max_x = max_x.max(pt[0]);
            max_y = max_y.max(pt[1]);
        }
        let px0 = (min_x.max(0.0) as usize).min(iw.saturating_sub(1));
        let py0 = (min_y.max(0.0) as usize).min(ih.saturating_sub(1));
        let mut px1 = (max_x.ceil() as usize).clamp(px0 + 1, iw);
        let py1 = (max_y.ceil() as usize).clamp(py0 + 1, ih);
        let mut bw = px1 - px0;
        let bh = py1 - py0;
        let nx0 = px0 as f32 / iw as f32;
        let ny0 = py0 as f32 / ih as f32;
        let mut nx1 = px1 as f32 / iw as f32;
        let ny1 = py1 as f32 / ih as f32;

        let t = det.text.trim();
        let mut ch_opt: Option<char> = None;
        let mut merged_left = false;
        if let Some(caps) = OCR_SINGLE_RE.captures(t) {
            ch_opt = caps.get(1).and_then(|m| m.as_str().chars().next());
        } else if !expected_set.is_empty() {
            if let Some(caps) = OCR_MERGED_LEFT_RE.captures(t) {
                if let Some(c) = caps.get(1).and_then(|m| m.as_str().chars().next()) {
                    if expected_set.contains(&c.to_ascii_lowercase().to_string()) {
                        ch_opt = Some(c);
                        merged_left = true;
                    }
                }
            }
        }
        let Some(ch) = ch_opt else {
            continue;
        };
        let nl = ch.to_ascii_lowercase().to_string();
        if !expected_set.is_empty() && !expected_set.contains(&nl) {
            continue;
        }
        if expected_set.is_empty() && det.confidence < 0.80 {
            continue;
        }

        if merged_left {
            let est_w = bw.min(((bh as f32 * 0.9) as usize).max(14));
            px1 = (px0 + est_w).min(iw);
            nx1 = px1 as f32 / iw as f32;
            bw = px1 - px0;
        }

        if bh < 9 || (bh as f32) > (65.0_f32.max(ih as f32 * 0.10)) {
            continue;
        }
        if (bw as f32) > (60.0_f32.max(bh as f32 * 2.2)) {
            continue;
        }
        if nx0 > 0.91 || ny0 > 0.94 {
            continue;
        }

        let mut g_min = 255u8;
        let mut g_max = 0u8;
        for y in py0..py1 {
            let ro = y * iw;
            for x in px0..px1 {
                let v = gray[ro + x];
                g_min = g_min.min(v);
                g_max = g_max.max(v);
            }
        }
        let contrast = (g_max - g_min) as f32;

        let mut score = det.confidence * 4.5;
        if bh >= 13 {
            score += 2.0;
        }
        if contrast >= 110.0 {
            score += 1.5;
        }
        if let Some(exp_up) = expected_is_upper {
            if ch.is_ascii_uppercase() == exp_up {
                score += 1.5;
            } else if !matches!(
                nl.as_str(),
                "c" | "k" | "o" | "p" | "s" | "u" | "v" | "w" | "x" | "z"
            ) {
                score -= 0.8;
            }
        }
        if merged_left {
            score -= 1.2;
        }

        let left_pad_x0 = px0.saturating_sub(8usize.max(bh / 2));
        if px0 > left_pad_x0 + 3 {
            let mut white_cnt = 0usize;
            let total = (py1 - py0) * (px0 - left_pad_x0);
            for y in py0..py1 {
                let ro = y * iw;
                for x in left_pad_x0..px0 {
                    if gray[ro + x] > 235 {
                        white_cnt += 1;
                    }
                }
            }
            if total > 0 && (white_cnt as f32 / total as f32) > 0.88 {
                score += 1.8;
            }
        }

        candidates.push(LabelCandidate {
            label: ch.to_string(),
            norm_label: nl,
            x0: nx0,
            y0: ny0,
            x1: nx1,
            y1: ny1,
            score,
            method: "ocr".to_string(),
            font_key: String::new(),
        });
    }

    candidates
}

/// Prepare a padded height-44 grayscale rescue crop matching Python `_rescue_missing_labels`,
/// using plain `255 - v` inversion for light-on-dark glyphs so anti-aliased strokes stay intact.
#[allow(clippy::too_many_arguments)]
fn prep_rescue_crop(
    gray: &[u8],
    iw: usize,
    x0: usize,
    y0: usize,
    x1: usize,
    y1: usize,
    h: usize,
    is_inv: bool,
) -> GrayImage {
    let cw = x1.saturating_sub(x0);
    let ch = y1.saturating_sub(y0);
    let pad = 8usize.max((h as f32 * 0.6) as usize);
    let full_w = (cw + 2 * pad) as u32;
    let full_h = (ch + 2 * pad) as u32;
    let mut canvas = GrayImage::from_pixel(full_w, full_h, Luma([255u8]));
    for yy in 0..ch {
        let row_off = (y0 + yy) * iw;
        for xx in 0..cw {
            let v = gray[row_off + x0 + xx];
            let pv = if is_inv { 255u8 - v } else { v };
            canvas.put_pixel((xx + pad) as u32, (yy + pad) as u32, Luma([pv]));
        }
    }
    let sc = 44.0_f32 / (full_h.max(1) as f32);
    let out_w = ((full_w as f32 * sc) as u32).max(24);
    image::imageops::resize(&canvas, out_w, 44, FilterType::CatmullRom)
}

/// Isolated-glyph rescue for expected panel letters missed by line-oriented OCR (classic fallback).
pub fn rescue_missing_labels(
    fig_rgb: &RgbImage,
    found_map: &HashMap<String, LabelCandidate>,
    missing_labels: &[String],
    expected_is_upper: Option<bool>,
    ocr_engine: &dyn PanelOcrEngine,
) -> Vec<LabelCandidate> {
    if missing_labels.is_empty() {
        return Vec::new();
    }
    let iw = fig_rgb.width() as usize;
    let ih = fig_rgb.height() as usize;
    if iw < 16 || ih < 16 {
        return Vec::new();
    }

    let gray = rgb_image_to_gray_vec(fig_rgb);
    let missing_set: HashSet<String> = missing_labels
        .iter()
        .map(|m| m.to_ascii_lowercase())
        .collect();
    let need_thin = missing_set.contains("i")
        || missing_set.contains("l")
        || missing_set.contains("j");

    let (med_h, min_h, max_h, anchor_ys, anchor_xs) = if !found_map.is_empty() {
        let mut hs: Vec<f32> = found_map
            .values()
            .map(|c| (c.y1 - c.y0) * ih as f32)
            .collect();
        hs.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let med = hs[hs.len() / 2];
        let ay: Vec<f32> = found_map.values().map(|c| 0.5 * (c.y0 + c.y1)).collect();
        let ax: Vec<f32> = found_map.values().map(|c| 0.5 * (c.x0 + c.x1)).collect();
        (
            med,
            8usize.max((med * 0.55) as usize),
            ((ih as f32 * 0.12) as usize).min((med * 1.65) as usize + 4),
            ay,
            ax,
        )
    } else {
        (0.0_f32, 10usize, 48usize.min((ih as f32 * 0.08) as usize), Vec::new(), Vec::new())
    };

    let dark_mask: Vec<u8> = gray.iter().map(|&v| if v < 130 { 1 } else { 0 }).collect();
    let nonwhite_mask: Vec<u8> = gray.iter().map(|&v| if v < 235 { 1 } else { 0 }).collect();

    // Fast 31x31 box blur via 2D integral image for light-on-dark mask
    let mut integ = vec![0u64; (ih + 1) * (iw + 1)];
    for y in 0..ih {
        let mut row_acc = 0u64;
        for x in 0..iw {
            row_acc += gray[y * iw + x] as u64;
            integ[(y + 1) * (iw + 1) + (x + 1)] = integ[y * (iw + 1) + (x + 1)] + row_acc;
        }
    }
    let mut light_on_dark_mask = vec![0u8; iw * ih];
    for y in 0..ih {
        let y0 = y.saturating_sub(15);
        let y1 = (y + 16).min(ih);
        for x in 0..iw {
            let g = gray[y * iw + x];
            if g <= 210 {
                continue;
            }
            let x0 = x.saturating_sub(15);
            let x1 = (x + 16).min(iw);
            let sum = integ[y1 * (iw + 1) + x1]
                + integ[y0 * (iw + 1) + x0]
                - integ[y0 * (iw + 1) + x1]
                - integ[y1 * (iw + 1) + x0];
            let area = ((y1 - y0) * (x1 - x0)).max(1) as u64;
            if sum / area < 95 {
                light_on_dark_mask[y * iw + x] = 1;
            }
        }
    }

    let rect_mean = |mask: &[u8], rx0: usize, ry0: usize, rx1: usize, ry1: usize| -> f32 {
        if rx1 <= rx0 || ry1 <= ry0 {
            return 0.0;
        }
        let mut s = 0usize;
        for y in ry0..ry1 {
            let ro = y * iw;
            for x in rx0..rx1 {
                s += mask[ro + x] as usize;
            }
        }
        s as f32 / ((rx1 - rx0) * (ry1 - ry0)) as f32
    };

    let mut blob_boxes: Vec<(f32, usize, usize, usize, usize, bool)> = Vec::new();
    let min_w_ratio = if need_thin { 0.12_f32 } else { 0.25_f32 };

    for (raw_mask, is_inv) in [(&dark_mask, false), (&light_on_dark_mask, true)] {
        // True 4x1 vertical morphological close so dotted lowercase 'i'/'j' merge into one CC
        let closed_owned: Vec<u8>;
        let eff_mask: &[u8] = if need_thin {
            closed_owned = erode_v_1d(&dilate_v_1d(raw_mask, iw, ih, 4), iw, ih, 4);
            &closed_owned
        } else {
            raw_mask.as_slice()
        };
        let mut mask_img = GrayImage::new(iw as u32, ih as u32);
        for y in 0..ih {
            let ro = y * iw;
            for x in 0..iw {
                if eff_mask[ro + x] > 0 {
                    mask_img.put_pixel(x as u32, y as u32, Luma([255u8]));
                }
            }
        }
        let cc = connected_components(&mask_img, Connectivity::Eight, Luma([0u8]));
        let mut max_lbl = 0u32;
        for p in cc.pixels() {
            max_lbl = max_lbl.max(p[0]);
        }

        #[derive(Clone)]
        struct Bb {
            x0: usize,
            y0: usize,
            x1: usize,
            y1: usize,
            area: usize,
        }
        let mut bbs = vec![
            Bb {
                x0: usize::MAX,
                y0: usize::MAX,
                x1: 0,
                y1: 0,
                area: 0,
            };
            max_lbl as usize + 1
        ];
        for y in 0..ih {
            for x in 0..iw {
                let lbl = cc.get_pixel(x as u32, y as u32)[0] as usize;
                if lbl == 0 {
                    continue;
                }
                let b = &mut bbs[lbl];
                b.x0 = b.x0.min(x);
                b.y0 = b.y0.min(y);
                b.x1 = b.x1.max(x + 1);
                b.y1 = b.y1.max(y + 1);
                b.area += 1;
            }
        }

        for b in bbs.into_iter().skip(1) {
            if b.area == 0 || b.x1 <= b.x0 || b.y1 <= b.y0 {
                continue;
            }
            let x = b.x0;
            let y = b.y0;
            let w = b.x1 - b.x0;
            let h = b.y1 - b.y0;
            if h < min_h || h > max_h {
                continue;
            }
            let min_w = 1usize.max((h as f32 * min_w_ratio) as usize);
            let max_w = (h as f32 * 1.55) as usize + 2;
            if w < min_w || w > max_w {
                continue;
            }
            let fill = b.area as f32 / (w * h).max(1) as f32;
            let is_thin_bar = need_thin && (w as f32) <= 3.0_f32.max(0.35 * h as f32) && fill >= 0.8;
            if !((0.14..=0.94).contains(&fill) || is_thin_bar) {
                continue;
            }

            let nx0 = x as f32 / iw as f32;
            let ny0 = y as f32 / ih as f32;
            if nx0 > 0.91 || ny0 > 0.94 {
                continue;
            }
            let cx = 0.5 * (nx0 + (x + w) as f32 / iw as f32);
            let cy = 0.5 * (ny0 + (y + h) as f32 / ih as f32);

            if found_map.values().any(|fc| {
                (cx - 0.5 * (fc.x0 + fc.x1)).abs() < 0.025
                    && (cy - 0.5 * (fc.y0 + fc.y1)).abs() < 0.025
            }) {
                continue;
            }

            let pad_side = 4usize.max((h as f32 * 0.45) as usize);
            let pad_top = 3usize.max((h as f32 * 0.35) as usize);
            let left_ink = rect_mean(raw_mask, x.saturating_sub(pad_side), y, x.saturating_sub(1), y + h);
            let right_ink = rect_mean(
                raw_mask,
                (x + w + 2).min(iw),
                y,
                (x + w + pad_side + 2).min(iw),
                y + h,
            );
            let top_ink = rect_mean(raw_mask, x, y.saturating_sub(pad_top), x + w, y.saturating_sub(1));
            if left_ink > 0.05 || top_ink > 0.08 || right_ink > 0.16 {
                continue;
            }

            if is_thin_bar {
                let ring = 6usize.max((0.9 * h as f32) as usize);
                let ring_v = 4usize.max((0.6 * h as f32) as usize);
                let lr = rect_mean(&nonwhite_mask, x.saturating_sub(ring), y, x.saturating_sub(1), y + h);
                let rr = rect_mean(
                    &nonwhite_mask,
                    (x + w + 2).min(iw),
                    y,
                    (x + w + (0.6 * h as f32) as usize + 2).min(iw),
                    y + h,
                );
                let tr = rect_mean(
                    &nonwhite_mask,
                    x.saturating_sub(ring_v),
                    y.saturating_sub(ring_v),
                    (x + w + ring_v).min(iw),
                    y.saturating_sub(1),
                );
                let br = rect_mean(
                    &nonwhite_mask,
                    x.saturating_sub(3),
                    (y + h + 1).min(ih),
                    (x + w + 3).min(iw),
                    (y + h + (0.4 * h as f32) as usize + 1).min(ih),
                );
                if x <= 1 || y <= 1 || lr > 0.02 || rr > 0.03 || tr > 0.02 || br > 0.08 {
                    continue;
                }
            }

            let mut priority = 0.0_f32;
            if anchor_ys
                .iter()
                .map(|ay| (cy - ay).abs())
                .fold(f32::INFINITY, f32::min)
                < 0.025
            {
                priority += 5.0;
            }
            if anchor_xs
                .iter()
                .map(|ax| (cx - ax).abs())
                .fold(f32::INFINITY, f32::min)
                < 0.025
            {
                priority += 4.5;
            }
            if right_ink < 0.02 && left_ink < 0.01 && top_ink < 0.01 {
                priority += 3.0;
            }
            if med_h > 0.0 {
                let rel_h = h as f32 / med_h;
                if (0.6..=1.08).contains(&rel_h) {
                    priority += 2.5;
                } else if rel_h < 0.5 || rel_h > 1.3 {
                    priority -= 1.5;
                }
            }
            if is_inv {
                priority += 0.5;
            }
            blob_boxes.push((priority, x, y, w, h, is_inv));
        }
    }

    if blob_boxes.is_empty() {
        return Vec::new();
    }

    blob_boxes.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    let mut top_blobs: Vec<(f32, usize, usize, usize, usize, bool)> = blob_boxes
        .iter()
        .copied()
        .filter(|bb| (bb.3 as f32) > 3.0_f32.max(0.35 * bb.4 as f32))
        .take(150)
        .collect();
    top_blobs.extend(
        blob_boxes
            .iter()
            .copied()
            .filter(|bb| (bb.3 as f32) <= 3.0_f32.max(0.35 * bb.4 as f32))
            .take(24),
    );

    let crops: Vec<GrayImage> = top_blobs
        .iter()
        .map(|&(_, x, y, w, h, is_inv)| {
            let x0 = x.saturating_sub(2);
            let y0 = y.saturating_sub(2);
            let x1 = (x + w + 2).min(iw);
            let y1 = (y + h + 2).min(ih);
            prep_rescue_crop(&gray, iw, x0, y0, x1, y1, h, is_inv)
        })
        .collect();

    let rec_out = ocr_engine.recognize_single_crops(&crops);
    let mut rescued = Vec::new();
    for (&(priority, x, y, w, h, _), rec_opt) in top_blobs.iter().zip(rec_out.into_iter()) {
        let Some((raw_txt, raw_conf)) = rec_opt else {
            continue;
        };
        let mut txt = raw_txt.trim().to_string();
        let mut conf = raw_conf;
        let thin = (w as f32) <= 3.0_f32.max(0.35 * h as f32);
        let height_ok = med_h <= 0.0 || (0.55..=1.15).contains(&(h as f32 / med_h));
        if thin
            && height_ok
            && matches!(txt.as_str(), "1" | "|" | "l" | "I" | "i" | "!" | "]" | "[")
        {
            if missing_set.contains("i")
                && (expected_is_upper == Some(true) || expected_is_upper.is_none())
            {
                txt = "I".to_string();
                conf = conf.max(0.7);
            } else if missing_set.contains("l") {
                txt = "l".to_string();
                conf = conf.max(0.7);
            } else if missing_set.contains("i") {
                txt = "i".to_string();
                conf = conf.max(0.7);
            }
        }
        let chars: Vec<char> = txt.chars().collect();
        if chars.len() != 1 || !chars[0].is_ascii_alphabetic() {
            continue;
        }
        let ch = chars[0];
        let nl = ch.to_ascii_lowercase().to_string();
        if !missing_set.contains(&nl) || conf < 0.55 {
            continue;
        }
        let mut score = conf * 4.0 + priority * 0.6;
        if let Some(exp_up) = expected_is_upper {
            if ch.is_ascii_uppercase() == exp_up {
                score += 1.0;
            }
        }
        rescued.push(LabelCandidate {
            label: ch.to_string(),
            norm_label: nl,
            x0: x as f32 / iw as f32,
            y0: y as f32 / ih as f32,
            x1: (x + w) as f32 / iw as f32,
            y1: (y + h) as f32 / ih as f32,
            score,
            method: "rescue".to_string(),
            font_key: String::new(),
        });
    }

    rescued
}

/// Pick at most one spatial location per panel label, balancing individual score,
/// row/column grid alignment, and natural reading-order priors.
pub fn select_best_label_set(
    candidates: &[LabelCandidate],
    expected_panels: &[String],
) -> HashMap<String, LabelCandidate> {
    if candidates.is_empty() {
        return HashMap::new();
    }

    let mut by_label: HashMap<String, Vec<LabelCandidate>> = HashMap::new();
    for c in candidates {
        by_label.entry(c.norm_label.clone()).or_default().push(c.clone());
    }

    for lst in by_label.values_mut() {
        lst.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
        let mut kept: Vec<LabelCandidate> = Vec::new();
        for c in lst.drain(..) {
            if !kept
                .iter()
                .any(|k| (c.x0 - k.x0).abs() < 0.025 && (c.y0 - k.y0).abs() < 0.025)
            {
                kept.push(c);
            }
        }
        *lst = kept;
    }

    let anchors: Vec<LabelCandidate> = by_label
        .values()
        .filter(|lst| lst.len() == 1 && lst[0].score >= 3.5)
        .map(|lst| lst[0].clone())
        .collect();
    let ref_pool: Vec<LabelCandidate> = if anchors.len() >= 2 {
        anchors
    } else {
        by_label.values().filter_map(|lst| lst.first().cloned()).collect()
    };

    let ordered_keys: Vec<String> = if !expected_panels.is_empty() {
        let mut keys: Vec<String> = expected_panels
            .iter()
            .map(|p| p.to_ascii_lowercase())
            .filter(|nl| by_label.contains_key(nl))
            .collect();
        let mut all_k: Vec<String> = by_label.keys().cloned().collect();
        all_k.sort();
        for nl in all_k {
            if !keys.contains(&nl)
                && by_label[&nl]
                    .iter()
                    .any(|c| c.method == "vector" && c.score >= 6.0)
            {
                keys.push(nl);
            }
        }
        keys
    } else {
        if !by_label.contains_key("a") {
            return HashMap::new();
        }
        let mut contiguous = Vec::new();
        let mut misses = 0usize;
        for b in b'a'..=b'z' {
            let ch = (b as char).to_string();
            if by_label.contains_key(&ch) {
                contiguous.push(ch);
                misses = 0;
            } else {
                misses += 1;
                if misses >= 2 {
                    break;
                }
            }
        }
        if contiguous.len() < 2 {
            return HashMap::new();
        }
        contiguous
    };

    let mut selected: HashMap<String, LabelCandidate> = HashMap::new();
    for nl in ordered_keys {
        let Some(lst) = by_label.get(&nl) else {
            continue;
        };
        let nl_ord = nl.bytes().next().unwrap_or(b'a') as i32;
        let mut best_c: Option<LabelCandidate> = None;
        let mut best_val = f32::NEG_INFINITY;

        for c in lst {
            let mut val = c.score;
            let row_align = ref_pool
                .iter()
                .filter(|r| r.norm_label != nl && (r.y0 - c.y0).abs() < 0.028)
                .count();
            let col_align = ref_pool
                .iter()
                .filter(|r| r.norm_label != nl && (r.x0 - c.x0).abs() < 0.028)
                .count();
            val += row_align.min(3) as f32 * 1.8 + col_align.min(3) as f32 * 1.8;
            if nl == "a" {
                val += (1.0 - c.y0) * 2.5 + (1.0 - c.x0) * 1.5;
            }
            for r in &ref_pool {
                if r.norm_label == nl && (r.x0 - c.x0).abs() < 1e-4 && (r.y0 - c.y0).abs() < 1e-4 {
                    continue;
                }
                let r_ord = r.norm_label.bytes().next().unwrap_or(b'a') as i32;
                let d = r_ord - nl_ord;
                if d == -1 && c.y0 < r.y0 - 0.03 && c.x0 < r.x0 - 0.03 {
                    val -= 3.0;
                } else if d == 1 && c.y0 > r.y0 + 0.03 && c.x0 > r.x0 + 0.03 {
                    val -= 3.0;
                }
            }
            if selected
                .values()
                .any(|s| (c.x0 - s.x0).abs() < 0.02 && (c.y0 - s.y0).abs() < 0.02)
            {
                val -= 10.0;
            }
            if val > best_val {
                best_val = val;
                best_c = Some(c.clone());
            }
        }
        if let Some(bc) = best_c {
            selected.insert(nl, bc);
        }
    }

    selected
}

fn find_best_gutter_pos(profile: &[f32], search_lo: usize, prefer_high: bool) -> (usize, f32, usize) {
    if profile.is_empty() {
        return (search_lo, 1.0, 0);
    }
    let min_ink = profile
        .iter()
        .copied()
        .fold(f32::INFINITY, f32::min);
    let tol = min_ink + 0.008;

    let mut runs: Vec<(usize, usize)> = Vec::new();
    let mut in_run = false;
    let mut rs = 0usize;
    for (idx, &v) in profile.iter().enumerate() {
        if v <= tol && !in_run {
            rs = idx;
            in_run = true;
        } else if v > tol && in_run {
            runs.push((rs, idx));
            in_run = false;
        }
    }
    if in_run {
        runs.push((rs, profile.len()));
    }

    if runs.is_empty() {
        let best_rel = profile
            .iter()
            .enumerate()
            .min_by(|a, b| a.1.partial_cmp(b.1).unwrap_or(std::cmp::Ordering::Equal))
            .map(|(i, _)| i)
            .unwrap_or(0);
        return (search_lo + best_rel, min_ink, 1);
    }

    let mut chosen = if prefer_high {
        *runs.last().unwrap()
    } else {
        runs[0]
    };
    if prefer_high && runs.len() >= 2 && (chosen.1 - chosen.0) <= 2 {
        let prev_r = runs[runs.len() - 2];
        if (prev_r.1 - prev_r.0) >= 5 && chosen.0.saturating_sub(prev_r.1) <= 12 {
            chosen = prev_r;
        }
    }
    let center_rel = (chosen.0 + chosen.1) / 2;
    (search_lo + center_rel, min_ink, chosen.1 - chosen.0)
}

/// Anchor-Guided Recursive XY-Cut (Binary Space Partitioning) classic fallback (`panels.py` parity).
pub fn partition_panels_xycut(
    fig_rgb: &RgbImage,
    fig_id: &str,
    fig_bbox: [f32; 4],
    expected_panels: &[String],
    subcaptions: &HashMap<String, String>,
    anchors: &HashMap<String, LabelCandidate>,
) -> Vec<PanelData> {
    let iw = fig_rgb.width() as usize;
    let ih = fig_rgb.height() as usize;
    if iw < 4 || ih < 4 || anchors.is_empty() {
        return Vec::new();
    }

    let raw = fig_rgb.as_raw();
    let mut ink_mask = vec![0u8; iw * ih];
    for i in 0..(iw * ih) {
        let r = raw[i * 3];
        let g = raw[i * 3 + 1];
        let b = raw[i * 3 + 2];
        let min_c = r.min(g).min(b);
        let luma = rgb_to_gray_luma(r, g, b);
        if min_c < 242 || luma < 245 {
            ink_mask[i] = 1;
        }
    }

    #[derive(Clone)]
    struct PxAnchor {
        cand: LabelCandidate,
        px0: usize,
        py0: usize,
        px1: usize,
        py1: usize,
    }

    let px_anchors: Vec<PxAnchor> = anchors
        .values()
        .map(|c| {
            let px0 = ((c.x0 * iw as f32) as usize).min(iw.saturating_sub(1));
            let py0 = ((c.y0 * ih as f32) as usize).min(ih.saturating_sub(1));
            let px1 = ((c.x1 * iw as f32) as usize).max(px0 + 4).min(iw);
            let py1 = ((c.y1 * ih as f32) as usize).max(py0 + 4).min(ih);
            PxAnchor {
                cand: c.clone(),
                px0,
                py0,
                px1,
                py1,
            }
        })
        .collect();

    let mut lhs: Vec<usize> = px_anchors.iter().map(|a| (a.py1 - a.py0).max(8)).collect();
    let mut lws: Vec<usize> = px_anchors.iter().map(|a| (a.px1 - a.px0).max(6)).collect();
    lhs.sort_unstable();
    lws.sort_unstable();
    let med_lh = lhs[lhs.len() / 2] as f32;
    let med_lw = lws[lws.len() / 2] as f32;
    let row_tol = 14usize
        .max((med_lh * 1.6) as usize)
        .max((ih as f32 * 0.032) as usize);
    let col_tol = 14usize
        .max((med_lw * 1.8) as usize)
        .max((iw as f32 * 0.032) as usize);

    let orphan_cost = |sx0: usize, sy0: usize, sx1: usize, sy1: usize, grp: &[PxAnchor]| -> f32 {
        if grp.is_empty() || sx1 <= sx0 + 8 {
            return 0.0;
        }
        let top_label = grp.iter().map(|a| a.py0).min().unwrap_or(sy0);
        let band_hi = top_label.saturating_sub((1.5 * med_lh) as usize).min(sy1);
        if band_hi <= sy0 || (band_hi - sy0) < (2.0 * med_lh) as usize {
            return 0.0;
        }
        let mut s = 0usize;
        let cnt = (band_hi - sy0) * (sx1 - sx0);
        for y in sy0..band_hi {
            let ro = y * iw;
            for x in sx0..sx1 {
                s += ink_mask[ro + x] as usize;
            }
        }
        let frac = s as f32 / cnt.max(1) as f32;
        if frac > 0.02 { frac } else { 0.0 }
    };

    fn cluster_1d(group: &[PxAnchor], by_y: bool, tol: usize) -> Vec<Vec<PxAnchor>> {
        let mut ordered = group.to_vec();
        ordered.sort_by_key(|a| if by_y { a.py0 } else { a.px0 });
        let mut clusters: Vec<Vec<PxAnchor>> = Vec::new();
        for a in ordered {
            let val = if by_y { a.py0 } else { a.px0 } as f32;
            let matches = clusters.last().map_or(false, |last| {
                let mean = last
                    .iter()
                    .map(|x| if by_y { x.py0 } else { x.px0 } as f32)
                    .sum::<f32>()
                    / last.len() as f32;
                (val - mean).abs() <= tol as f32
            });
            if matches {
                clusters.last_mut().unwrap().push(a);
            } else {
                clusters.push(vec![a]);
            }
        }
        clusters
    }

    let mut assigned_px: HashMap<String, (usize, usize, usize, usize)> = HashMap::new();

    #[allow(clippy::too_many_arguments)]
    fn recurse(
        rx0: usize,
        ry0: usize,
        rx1: usize,
        ry1: usize,
        group: Vec<PxAnchor>,
        iw: usize,
        ink_mask: &[u8],
        row_tol: usize,
        col_tol: usize,
        orphan_cost: &dyn Fn(usize, usize, usize, usize, &[PxAnchor]) -> f32,
        assigned_px: &mut HashMap<String, (usize, usize, usize, usize)>,
    ) {
        if group.is_empty() {
            return;
        }
        if group.len() == 1 {
            assigned_px.insert(group[0].cand.norm_label.clone(), (rx0, ry0, rx1, ry1));
            return;
        }

        struct CutCand {
            eff_cost: f32,
            raw_ink: f32,
            neg_gw: i32,
            axis_pref: u8,
            is_h: bool,
            cut_pos: usize,
            group_a: Vec<PxAnchor>,
            group_b: Vec<PxAnchor>,
        }
        let mut cands: Vec<CutCand> = Vec::new();

        // 1. Horizontal cuts
        let y_clusters = cluster_1d(&group, true, row_tol);
        for k in 1..y_clusters.len() {
            let top_g: Vec<PxAnchor> = y_clusters[..k].iter().flatten().cloned().collect();
            let bot_g: Vec<PxAnchor> = y_clusters[k..].iter().flatten().cloned().collect();
            let top_max_y1 = top_g.iter().map(|a| a.py1).max().unwrap_or(ry0);
            let bot_min_y0 = bot_g.iter().map(|a| a.py0).min().unwrap_or(ry1);
            if bot_min_y0 <= top_max_y1 + 2 {
                continue;
            }
            let mut search_lo = (ry0 + 6).max(top_max_y1 + 8usize.max(((bot_min_y0 - top_max_y1) as f32 * 0.25) as usize));
            let mut search_hi = ry1.saturating_sub(2).min(bot_min_y0.saturating_sub(1));
            if search_hi < search_lo {
                search_lo = (ry0 + 2).max(top_max_y1 + 1);
                search_hi = search_lo.max(bot_min_y0.saturating_sub(1)).min(ry1.saturating_sub(1));
            }
            let mut profile = Vec::with_capacity(search_hi.saturating_sub(search_lo) + 1);
            let w_span = rx1.saturating_sub(rx0).max(1) as f32;
            for y in search_lo..=search_hi {
                let ro = y * iw;
                let s: usize = (rx0..rx1).map(|x| ink_mask[ro + x] as usize).sum();
                profile.push(s as f32 / w_span);
            }
            let (cut_y, min_ink, g_width) = find_best_gutter_pos(&profile, search_lo, true);
            let mut eff_cost = if min_ink < 0.006 { 0.0 } else { min_ink };
            eff_cost += orphan_cost(rx0, ry0, rx1, cut_y, &top_g)
                + orphan_cost(rx0, cut_y, rx1, ry1, &bot_g);
            cands.push(CutCand {
                eff_cost,
                raw_ink: min_ink,
                neg_gw: -(g_width as i32),
                axis_pref: 0,
                is_h: true,
                cut_pos: cut_y,
                group_a: top_g,
                group_b: bot_g,
            });
        }

        // 2. Vertical cuts
        let x_clusters = cluster_1d(&group, false, col_tol);
        for k in 1..x_clusters.len() {
            let left_g: Vec<PxAnchor> = x_clusters[..k].iter().flatten().cloned().collect();
            let right_g: Vec<PxAnchor> = x_clusters[k..].iter().flatten().cloned().collect();
            let left_max_x1 = left_g.iter().map(|a| a.px1).max().unwrap_or(rx0);
            let right_min_x0 = right_g.iter().map(|a| a.px0).min().unwrap_or(rx1);
            if right_min_x0 <= left_max_x1 + 2 {
                continue;
            }
            let mut search_lo = (rx0 + 6).max(left_max_x1 + 8usize.max(((right_min_x0 - left_max_x1) as f32 * 0.25) as usize));
            let mut search_hi = rx1.saturating_sub(2).min(right_min_x0.saturating_sub(1));
            if search_hi < search_lo {
                search_lo = (rx0 + 2).max(left_max_x1 + 1);
                search_hi = search_lo.max(right_min_x0.saturating_sub(1)).min(rx1.saturating_sub(1));
            }
            let mut profile = Vec::with_capacity(search_hi.saturating_sub(search_lo) + 1);
            let h_span = ry1.saturating_sub(ry0).max(1) as f32;
            for x in search_lo..=search_hi {
                let s: usize = (ry0..ry1).map(|y| ink_mask[y * iw + x] as usize).sum();
                profile.push(s as f32 / h_span);
            }
            let (cut_x, min_ink, g_width) = find_best_gutter_pos(&profile, search_lo, true);
            let mut eff_cost = if min_ink < 0.006 { 0.0 } else { min_ink };
            eff_cost += orphan_cost(rx0, ry0, cut_x, ry1, &left_g)
                + orphan_cost(cut_x, ry0, rx1, ry1, &right_g);
            cands.push(CutCand {
                eff_cost,
                raw_ink: min_ink,
                neg_gw: -(g_width as i32),
                axis_pref: 1,
                is_h: false,
                cut_pos: cut_x,
                group_a: left_g,
                group_b: right_g,
            });
        }

        if cands.is_empty() {
            let mut s = group;
            if rx1.saturating_sub(rx0) >= ry1.saturating_sub(ry0) {
                s.sort_by_key(|a| a.px0);
                let mid = ((s[0].px1 + s[1].px0) / 2).max(rx0 + 4).min(rx1.saturating_sub(4).max(rx0 + 4));
                let rest = s.split_off(1);
                recurse(rx0, ry0, mid, ry1, s, iw, ink_mask, row_tol, col_tol, orphan_cost, assigned_px);
                recurse(mid, ry0, rx1, ry1, rest, iw, ink_mask, row_tol, col_tol, orphan_cost, assigned_px);
            } else {
                s.sort_by_key(|a| a.py0);
                let mid = ((s[0].py1 + s[1].py0) / 2).max(ry0 + 4).min(ry1.saturating_sub(4).max(ry0 + 4));
                let rest = s.split_off(1);
                recurse(rx0, ry0, rx1, mid, s, iw, ink_mask, row_tol, col_tol, orphan_cost, assigned_px);
                recurse(rx0, mid, rx1, ry1, rest, iw, ink_mask, row_tol, col_tol, orphan_cost, assigned_px);
            }
            return;
        }

        cands.sort_by(|a, b| {
            let k1 = (a.eff_cost * 1000.0).round() as i32;
            let k2 = (b.eff_cost * 1000.0).round() as i32;
            k1.cmp(&k2)
                .then_with(|| {
                    let r1 = (a.raw_ink * 10_000.0).round() as i32;
                    let r2 = (b.raw_ink * 10_000.0).round() as i32;
                    r1.cmp(&r2)
                })
                .then_with(|| (a.neg_gw / 4).cmp(&(b.neg_gw / 4)))
                .then_with(|| a.axis_pref.cmp(&b.axis_pref))
        });

        let best = cands.into_iter().next().unwrap();
        if best.is_h {
            recurse(rx0, ry0, rx1, best.cut_pos, best.group_a, iw, ink_mask, row_tol, col_tol, orphan_cost, assigned_px);
            recurse(rx0, best.cut_pos, rx1, ry1, best.group_b, iw, ink_mask, row_tol, col_tol, orphan_cost, assigned_px);
        } else {
            recurse(rx0, ry0, best.cut_pos, ry1, best.group_a, iw, ink_mask, row_tol, col_tol, orphan_cost, assigned_px);
            recurse(best.cut_pos, ry0, rx1, ry1, best.group_b, iw, ink_mask, row_tol, col_tol, orphan_cost, assigned_px);
        }
    }

    recurse(
        0,
        0,
        iw,
        ih,
        px_anchors,
        iw,
        &ink_mask,
        row_tol,
        col_tol,
        &orphan_cost,
        &mut assigned_px,
    );

    let mut display_order: Vec<String> = Vec::new();
    let mut display_case: HashMap<String, String> = HashMap::new();
    for ep in expected_panels {
        let nl = ep.to_ascii_lowercase();
        if assigned_px.contains_key(&nl) && !display_case.contains_key(&nl) {
            display_order.push(nl.clone());
            display_case.insert(nl, ep.clone());
        }
    }
    let mut extra_keys: Vec<String> = assigned_px.keys().cloned().collect();
    extra_keys.sort();
    for nl in extra_keys {
        if !display_case.contains_key(&nl) {
            display_order.push(nl.clone());
            display_case.insert(nl.clone(), anchors[&nl].label.clone());
        }
    }

    let [fx0, fy0, fx1, fy1] = fig_bbox;
    let fw = fx1 - fx0;
    let fh = fy1 - fy0;
    let mut panels = Vec::with_capacity(display_order.len());

    for nl in display_order {
        let (mut ix0, mut iy0, mut ix1, mut iy1) = assigned_px[&nl];
        let c = &anchors[&nl];

        // Shrink-wrap to foreground pixels
        let mut x_min = usize::MAX;
        let mut y_min = usize::MAX;
        let mut x_max = 0usize;
        let mut y_max = 0usize;
        let mut cnt = 0usize;
        for y in iy0..iy1.min(ih) {
            let ro = y * iw;
            for x in ix0..ix1.min(iw) {
                if ink_mask[ro + x] > 0 {
                    x_min = x_min.min(x);
                    y_min = y_min.min(y);
                    x_max = x_max.max(x);
                    y_max = y_max.max(y);
                    cnt += 1;
                }
            }
        }
        if cnt > 25 && x_max >= x_min && y_max >= y_min {
            let pad = 4usize;
            let mut tx0 = ix0.max(x_min.saturating_sub(pad));
            let mut ty0 = iy0.max(y_min.saturating_sub(pad));
            let tx1 = ix1.min(x_max + pad);
            let ty1 = iy1.min(y_max + pad);
            tx0 = tx0.min(ix0.max(((c.x0 * iw as f32) as usize).saturating_sub(2)));
            ty0 = ty0.min(iy0.max(((c.y0 * ih as f32) as usize).saturating_sub(2)));
            if tx1 >= tx0 + 16 && ty1 >= ty0 + 16 {
                ix0 = tx0;
                iy0 = ty0;
                ix1 = tx1;
                iy1 = ty1;
            }
        }

        let page_bbox = [
            round5(fx0 + (ix0 as f32 / iw as f32) * fw),
            round5(fy0 + (iy0 as f32 / ih as f32) * fh),
            round5(fx0 + (ix1 as f32 / iw as f32) * fw),
            round5(fy0 + (iy1 as f32 / ih as f32) * fh),
        ];
        let label_page_bbox = [
            round5(fx0 + c.x0 * fw),
            round5(fy0 + c.y0 * fh),
            round5(fx0 + c.x1 * fw),
            round5(fy0 + c.y1 * fh),
        ];
        let conf = (c.score / 10.0).clamp(0.45, 0.99);
        panels.push(PanelData {
            id: format!("{fig_id}_{nl}"),
            label: display_case[&nl].clone(),
            norm_label: nl.clone(),
            bbox: page_bbox,
            label_bbox: Some(label_page_bbox),
            subcaption: subcaptions.get(&nl).cloned().unwrap_or_default(),
            detection_method: c.method.clone(),
            confidence: round2(conf),
            mention_ids: Vec::new(),
        });
    }

    panels
}

/// Complete offline segmentation & physical verification for one prepared figure crop
/// (Primary ONNX YOLO + classic OCR/XY-cut fallback + nested trim + header-bar adjust +
/// clipped-edge expansion + inset-caption clamp + independent physical verification).
#[allow(clippy::too_many_arguments)]
pub fn segment_figure_offline(
    models: &NeuralModels,
    ocr_engine: &dyn PanelOcrEngine,
    fig_rgb: &RgbImage,
    fig_id: &str,
    fig_bbox: [f32; 4],
    fig_caption: &str,
    expected_panels: &[String],
    subcaptions: &HashMap<String, String>,
    vec_cands: &[LabelCandidate],
    vec_selected: &HashMap<String, LabelCandidate>,
    inset_cap_rels: &[[f32; 4]],
) -> (Vec<PanelData>, VerificationReport) {
    let expected_set: HashSet<String> = expected_panels
        .iter()
        .map(|p| p.to_ascii_lowercase())
        .collect();
    let expected_is_upper: Option<bool> = if !expected_panels.is_empty() {
        let uppers = expected_panels
            .iter()
            .filter(|p| p.chars().next().map_or(false, |c| c.is_ascii_uppercase()))
            .count();
        Some(uppers * 2 >= expected_panels.len())
    } else {
        None
    };

    let mut cap_boxes: Vec<[f32; 5]> = Vec::new();
    let mut offline_panels: Option<Vec<PanelData>> = None;

    if models.is_available() {
        if let Some(neural_panels) = segment_figure_panels_neural(
            models,
            fig_rgb,
            fig_id,
            fig_bbox,
            expected_panels,
            subcaptions,
            vec_cands,
            ocr_engine,
            &mut cap_boxes,
        ) {
            if !(vec_selected.len() >= 2 && neural_panels.len() < vec_selected.len()) {
                offline_panels = Some(neural_panels);
            }
        }
    }

    let mut panels = match offline_panels {
        Some(p) => p,
        None => {
            let mut selected = vec_selected.clone();
            let need_ocr = if !expected_set.is_empty() {
                selected.len() < expected_set.len()
            } else {
                selected.len() < 2
            };

            if need_ocr {
                let ocr_cands =
                    detect_ocr_labels(fig_rgb, &expected_set, expected_is_upper, ocr_engine);
                let mut merged_cands: Vec<LabelCandidate> = vec_cands.to_vec();
                merged_cands.extend(ocr_cands);
                selected = select_best_label_set(&merged_cands, expected_panels);

                if !expected_set.is_empty() {
                    let missing: Vec<String> = expected_panels
                        .iter()
                        .filter(|p| !selected.contains_key(&p.to_ascii_lowercase()))
                        .cloned()
                        .collect();
                    if !missing.is_empty() && missing.len() <= 6usize.max(expected_set.len()) {
                        let rescued = rescue_missing_labels(
                            fig_rgb,
                            &selected,
                            &missing,
                            expected_is_upper,
                            ocr_engine,
                        );
                        if !rescued.is_empty() {
                            merged_cands.extend(rescued);
                            selected = select_best_label_set(&merged_cands, expected_panels);
                        }
                    }
                }
            }

            if selected.is_empty() {
                vec![PanelData {
                    id: format!("{fig_id}_full"),
                    label: "Full".to_string(),
                    norm_label: "full".to_string(),
                    bbox: [
                        round5(fig_bbox[0]),
                        round5(fig_bbox[1]),
                        round5(fig_bbox[2]),
                        round5(fig_bbox[3]),
                    ],
                    label_bbox: None,
                    subcaption: fig_caption.to_string(),
                    detection_method: "whole_figure".to_string(),
                    confidence: 0.6,
                    mention_ids: Vec::new(),
                }]
            } else {
                partition_panels_xycut(
                    fig_rgb,
                    fig_id,
                    fig_bbox,
                    expected_panels,
                    subcaptions,
                    &selected,
                )
            }
        }
    };

    let phys_letters = extract_physical_letters(
        fig_rgb,
        vec_cands,
        &cap_boxes,
        &expected_set,
        expected_is_upper,
        ocr_engine,
    );
    panels = trim_nested_panel_boxes(&panels, fig_bbox, &phys_letters);
    panels = adjust_panel_header_bars(fig_rgb, &panels, fig_bbox, &phys_letters);
    panels = expand_clipped_panel_edges(
        fig_rgb,
        &panels,
        fig_bbox,
        &phys_letters,
        Some(expected_panels),
    );

    // Clamp panels away from masked L-shaped inset caption arms
    if !inset_cap_rels.is_empty() {
        let [fx0, fy0, fx1, fy1] = fig_bbox;
        let fw_fig = (fx1 - fx0).max(1e-5);
        let fh_fig = (fy1 - fy0).max(1e-5);
        for p in &mut panels {
            if p.norm_label == "full" {
                continue;
            }
            let mut rx0 = (p.bbox[0] - fx0) / fw_fig;
            let ry0 = (p.bbox[1] - fy0) / fh_fig;
            let mut rx1 = (p.bbox[2] - fx0) / fw_fig;
            let ry1 = (p.bbox[3] - fy0) / fh_fig;
            for &[rc0, rt0, rc1, rt1] in inset_cap_rels {
                let v_ov = ry1.min(rt1) - ry0.max(rt0);
                if v_ov <= 0.02 {
                    continue;
                }
                if rx0 < rc0 - 0.05 && rx1 > rc0 + 0.02 {
                    rx1 = (rx0 + 0.04).max(rc0 - 0.006);
                } else if rx1 > rc1 + 0.05 && rx0 < rc1 - 0.02 {
                    rx0 = (rx1 - 0.04).min(rc1 + 0.006);
                }
            }
            p.bbox = [
                round5(fx0 + rx0 * fw_fig),
                round5(fy0 + ry0 * fh_fig),
                round5(fx0 + rx1 * fw_fig),
                round5(fy0 + ry1 * fh_fig),
            ];
        }
    }

    let report = verify_panels(fig_rgb, fig_bbox, expected_panels, &panels, &phys_letters);
    (panels, report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_single_panel_token_variants() {
        assert_eq!(parse_single_panel_token("A"), Some(('A', false)));
        assert_eq!(parse_single_panel_token("(b)"), Some(('b', false)));
        assert_eq!(parse_single_panel_token("A'"), Some(('A', true)));
        assert_eq!(parse_single_panel_token("E''"), Some(('E', true)));
        assert_eq!(parse_single_panel_token("C′"), Some(('C', true)));
        assert_eq!(parse_single_panel_token("B°"), Some(('B', true)));
        assert_eq!(parse_single_panel_token("AB"), None);
        assert_eq!(parse_single_panel_token("12"), None);
    }

    #[test]
    fn linear_sum_assignment_square_and_rectangular() {
        // Square with negative weights
        let cost = vec![
            vec![-10.0, 5.0, 8.0],
            vec![4.0, -9.0, 2.0],
            vec![3.0, 6.0, -12.0],
        ];
        let pairs = linear_sum_assignment(&cost);
        assert_eq!(pairs, vec![(0, 0), (1, 1), (2, 2)]);

        // Rectangular: 3 rows x 2 cols
        let tall = vec![vec![10.0, 1.0], vec![2.0, 9.0], vec![50.0, 50.0]];
        let pairs_t = linear_sum_assignment(&tall);
        assert_eq!(pairs_t, vec![(0, 1), (1, 0)]);

        // Rectangular: 2 rows x 3 cols
        let wide = vec![vec![8.0, 1.0, 5.0], vec![2.0, 7.0, 0.5]];
        let pairs_w = linear_sum_assignment(&wide);
        assert_eq!(pairs_w, vec![(0, 1), (1, 2)]);
    }

    #[test]
    fn letterbox_640_geometry_preserves_aspect() {
        let rgb = RgbImage::from_pixel(320, 160, Rgb([255, 0, 0]));
        let (blob, r, pad_x, pad_y) = letterbox_640(&rgb);
        assert_eq!(blob.shape(), &[1, 3, 640, 640]);
        assert!((r - 2.0).abs() < 1e-4);
        assert_eq!(pad_x, 0.0);
        assert!((pad_y - 160.0).abs() <= 1.0);
        // Top border should be letterbox gray (114/255)
        assert!((blob[[0, 0, 10, 10]] - 114.0 / 255.0).abs() < 1e-3);
        // Center should be red (1.0, 0.0, 0.0)
        assert!((blob[[0, 0, 320, 320]] - 1.0).abs() < 1e-3);
        assert!(blob[[0, 1, 320, 320]].abs() < 1e-3);
    }

    #[test]
    fn compute_reading_ranks_detects_column_major() {
        // 3x2 column-major layout: col 0 = [a, b, c], col 1 = [d, e, f]
        let mk = |x0: f32, y0: f32, lbl: &str| {
            let mut p = SubpanelProposal::new(x0, y0, x0 + 0.42, y0 + 0.28, 0.9, "figpanel");
            p.norm_label = lbl.into();
            p.read_score = 8.0;
            p
        };
        let props = vec![
            mk(0.02, 0.02, "a"),
            mk(0.02, 0.35, "b"),
            mk(0.02, 0.68, "c"),
            mk(0.52, 0.02, "d"),
            mk(0.52, 0.35, "e"),
            mk(0.52, 0.68, "f"),
        ];
        let ranks = compute_reading_ranks(&props);
        assert_eq!(ranks, vec![0.0, 1.0, 2.0, 3.0, 4.0, 5.0]);
    }

    #[test]
    fn resize_rgb_bilinear_cv2_identity_downscale_and_upscale() {
        // 1. Identity mapping
        let mut ident = RgbImage::new(3, 2);
        for y in 0..2u32 {
            for x in 0..3u32 {
                ident.put_pixel(x, y, Rgb([(x * 50) as u8, (y * 100) as u8, ((x + y) * 30) as u8]));
            }
        }
        let got_ident = resize_rgb_bilinear_cv2(&ident, 3, 2);
        assert_eq!(got_ident.as_raw(), ident.as_raw());

        // 2. Exact 2x downscale (2x2 tap average without wider anti-aliasing bleed)
        let mut src4 = RgbImage::new(4, 4);
        src4.put_pixel(0, 0, Rgb([0, 100, 200]));
        src4.put_pixel(1, 0, Rgb([100, 100, 200]));
        src4.put_pixel(0, 1, Rgb([0, 200, 200]));
        src4.put_pixel(1, 1, Rgb([100, 200, 200]));
        for y in 0..2u32 {
            for x in 2..4u32 {
                src4.put_pixel(x, y, Rgb([20, 40, 60]));
            }
        }
        for y in 2..4u32 {
            for x in 0..2u32 {
                src4.put_pixel(x, y, Rgb([80, 120, 160]));
            }
        }
        for y in 2..4u32 {
            for x in 2..4u32 {
                src4.put_pixel(x, y, Rgb([240, 10, 30]));
            }
        }
        let down2 = resize_rgb_bilinear_cv2(&src4, 2, 2);
        assert_eq!(*down2.get_pixel(0, 0), Rgb([50, 150, 200]));
        assert_eq!(*down2.get_pixel(1, 0), Rgb([20, 40, 60]));
        assert_eq!(*down2.get_pixel(0, 1), Rgb([80, 120, 160]));
        assert_eq!(*down2.get_pixel(1, 1), Rgb([240, 10, 30]));

        // 3. Exact 2x upscale (half-pixel centers: 0.0, 0.25, 0.75, 1.0)
        let mut src2 = RgbImage::new(2, 1);
        src2.put_pixel(0, 0, Rgb([0, 40, 80]));
        src2.put_pixel(1, 0, Rgb([100, 140, 200]));
        let up4 = resize_rgb_bilinear_cv2(&src2, 4, 1);
        assert_eq!(*up4.get_pixel(0, 0), Rgb([0, 40, 80]));
        assert_eq!(*up4.get_pixel(1, 0), Rgb([25, 65, 110]));
        assert_eq!(*up4.get_pixel(2, 0), Rgb([75, 115, 170]));
        assert_eq!(*up4.get_pixel(3, 0), Rgb([100, 140, 200]));
    }

    #[test]
    fn detect_vector_labels_merges_same_style_phrase_keeps_standalone_panel_letter() {
        use crate::text_layout::InputWord;

        let mk_word = |text: &str, bbox: [f32; 4], font: &str, sz: f32, bold: bool, line: usize| {
            InputWord {
                text: text.to_string(),
                bbox,
                char_x: Vec::new(),
                font_size: sz,
                font_name: font.to_string(),
                is_bold: bold,
                is_italic: false,
                line_idx: line,
            }
        };

        let page = InputPage {
            page: 1,
            width: 600.0,
            height: 800.0,
            words: vec![
                // True bold panel letter "a" next to regular "Expression" -> must NOT merge
                mk_word("a", [0.080, 0.100, 0.090, 0.114], "Helvetica-Bold", 11.0, true, 1),
                mk_word("Expression", [0.095, 0.100, 0.180, 0.114], "Helvetica", 11.0, false, 1),
                // True bold panel letter "b" separated by wide gap from bold "Title" -> must NOT merge
                mk_word("b", [0.520, 0.100, 0.530, 0.114], "Helvetica-Bold", 11.0, true, 1),
                mk_word("Title", [0.552, 0.100, 0.600, 0.114], "Helvetica-Bold", 11.0, true, 1),
                // Same-style bold phrase "a single region" inside plot -> MUST merge and NOT emit 'a'
                mk_word("a", [0.300, 0.250, 0.308, 0.264], "Helvetica-Bold", 11.0, true, 2),
                mk_word("single", [0.312, 0.250, 0.354, 0.264], "Helvetica-Bold", 11.0, true, 2),
                mk_word("region", [0.358, 0.250, 0.402, 0.264], "Helvetica-Bold", 11.0, true, 2),
            ],
            objects: Vec::new(),
            links: Vec::new(),
        };

        let expected: HashSet<String> = ["a".to_string(), "b".to_string()].into_iter().collect();
        let cands = detect_vector_labels(
            &page,
            [0.05, 0.05, 0.95, 0.60],
            1,
            1,
            None,
            &expected,
            Some(false),
        );

        let a_cands: Vec<&LabelCandidate> = cands.iter().filter(|c| c.norm_label == "a").collect();
        let b_cands: Vec<&LabelCandidate> = cands.iter().filter(|c| c.norm_label == "b").collect();
        assert_eq!(a_cands.len(), 1, "phrase 'a single region' must not emit a bogus 'a' candidate");
        assert!(
            a_cands[0].y0 < 0.15,
            "retained 'a' must be the standalone top-left panel letter, got y0={}",
            a_cands[0].y0
        );
        assert_eq!(b_cands.len(), 1, "standalone bold 'b' with wide gap to 'Title' must survive");
    }

    #[test]
    fn vertical_close_4x1_merges_dotted_i_with_2px_gap() {
        let w = 7usize;
        let h = 16usize;
        let mut fg = vec![0u8; w * h];
        // Lowercase 'i': 2px dot at y=2..=3, 2px gap at y=4..=5, stem at y=6..=12
        for y in [2usize, 3, 6, 7, 8, 9, 10, 11, 12] {
            fg[y * w + 3] = 1;
        }
        let closed = erode_v_1d(&dilate_v_1d(&fg, w, h, 4), w, h, 4);
        assert_eq!(closed[4 * w + 3], 1, "2px gap row 4 should be bridged");
        assert_eq!(closed[5 * w + 3], 1, "2px gap row 5 should be bridged");

        let mut img = GrayImage::new(w as u32, h as u32);
        for y in 0..h {
            for x in 0..w {
                if closed[y * w + x] > 0 {
                    img.put_pixel(x as u32, y as u32, Luma([255u8]));
                }
            }
        }
        let cc = connected_components(&img, Connectivity::Eight, Luma([0u8]));
        let max_lbl = cc.pixels().map(|p| p[0]).max().unwrap_or(0);
        assert_eq!(max_lbl, 1, "dot and stem separated by 2px gap must merge into 1 CC");
    }

    #[test]
    fn live_onnx_models_load_and_run_smoke() {
        let models_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("data")
            .join("models");
        if !models_dir.join("figpanel_yolov12").join("v4.onnx").is_file() {
            return;
        }
        let models = get_neural_models(&models_dir);
        assert!(models.is_available());
        let blank = RgbImage::from_pixel(320, 240, Rgb([255, 255, 255]));
        let (props, caps) = models.propose_neural_subplots(&blank, 2);
        // Should execute cleanly through ORT without error
        assert!(props.len() <= 50 && caps.len() <= 50);
    }
}
