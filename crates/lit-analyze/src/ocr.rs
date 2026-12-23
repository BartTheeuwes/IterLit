use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, anyhow};
use image::{GrayImage, Luma, Rgb, RgbImage};
use imageproc::region_labelling::{Connectivity, connected_components};
use ndarray::Array4;
use once_cell::sync::OnceCell;
use ort::environment::Environment;
use ort::session::Session;
use ort::session::builder::GraphOptimizationLevel;
use ort::value::TensorRef;
use parking_lot::Mutex;
use tracing::{info, warn};

use crate::neural_panels::resize_rgb_bilinear_cv2;

/// Single text detection + recognition result in pixel coordinates of the input image.
#[derive(Debug, Clone)]
pub struct OcrDetection {
    /// Four clockwise polygon corners `[[x0, y0], [x1, y0], [x1, y1], [x0, y1]]` in pixels.
    pub quad: [[f32; 2]; 4],
    pub text: String,
    pub confidence: f32,
}

/// Abstract OCR engine interface used by neural panel segmentation and physical-letter verification.
pub trait PanelOcrEngine: Send + Sync {
    /// Fast batched CTC recognition for isolated single-label crops (e.g., `figpanel_yolov12` class-0 caption boxes).
    fn recognize_single_crops(&self, gray_crops: &[GrayImage]) -> Vec<Option<(String, f32)>>;

    /// Full DBNet text detection + CTC recognition on an RGB crop (used for corner patches & HSV white-on-dark isolation).
    fn detect_and_recognize(&self, rgb: &RgbImage) -> Vec<OcrDetection>;
}

static SHARED_ORT_ENV: OnceCell<Arc<Environment>> = OnceCell::new();

#[cfg(target_os = "windows")]
const ORT_DYLIB_FILENAME: &str = "onnxruntime.dll";
#[cfg(target_os = "macos")]
const ORT_DYLIB_FILENAME: &str = "libonnxruntime.dylib";
#[cfg(not(any(target_os = "windows", target_os = "macos")))]
const ORT_DYLIB_FILENAME: &str = "libonnxruntime.so";

/// Locate the ONNX Runtime shared library across executable directory, `bin/`, and workspace defaults.
pub fn find_ort_dylib() -> Option<PathBuf> {
    if let Ok(env_path) = std::env::var("ORT_DYLIB_PATH") {
        let p = PathBuf::from(env_path.trim());
        if !p.as_os_str().is_empty() && p.is_file() {
            return Some(p);
        }
    }

    let mut candidates: Vec<PathBuf> = Vec::new();

    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            candidates.push(exe_dir.join(ORT_DYLIB_FILENAME));
            candidates.push(exe_dir.join("bin").join(ORT_DYLIB_FILENAME));
            // Walk up a few ancestors (covers `target/debug/deps` during `cargo test`)
            let mut cur = exe_dir.to_path_buf();
            for _ in 0..4 {
                if let Some(parent) = cur.parent() {
                    candidates.push(parent.join("bin").join(ORT_DYLIB_FILENAME));
                    cur = parent.to_path_buf();
                } else {
                    break;
                }
            }
        }
    }

    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("bin").join(ORT_DYLIB_FILENAME));
        candidates.push(cwd.join(ORT_DYLIB_FILENAME));
    }

    if let Some(ws_root) = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
    {
        candidates.push(ws_root.join("bin").join(ORT_DYLIB_FILENAME));
    }

    candidates.into_iter().find(|p| p.is_file())
}

/// Process-global lazy initialization of the ONNX Runtime environment (`ort 2.0.0-rc.15`, `load-dynamic`).
pub fn ensure_ort_env() -> Result<Arc<Environment>> {
    SHARED_ORT_ENV
        .get_or_try_init(|| {
            let env = if let Some(dll_path) = find_ort_dylib() {
                info!(path = %dll_path.display(), "Initializing ONNX Runtime dynamically");
                ort::init_from(&dll_path)
                    .map_err(|e| anyhow!("ort::init_from({}) failed: {e}", dll_path.display()))?
                    .with_name("iterlit")
                    .with_telemetry(false)
                    .build()
                    .map_err(|e| anyhow!("ort Environment build failed: {e}"))?
            } else {
                info!("Initializing ONNX Runtime via default system library search");
                ort::init()
                    .with_name("litreader")
                    .with_telemetry(false)
                    .build()
                    .map_err(|e| anyhow!("ort Environment build failed: {e}"))?
            };
            Ok(Arc::new(env))
        })
        .cloned()
}

/// Choose a cross-platform ONNX intra-op thread count that pairs cleanly with parallel figure workers.
pub fn ort_intra_threads() -> usize {
    let cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    if cpus <= 2 {
        1
    } else if cpus <= 6 {
        2
    } else {
        4
    }
}

/// Build an optimized CPU ONNX Runtime session using the shared environment.
pub(crate) fn build_cpu_session(model_path: &Path, intra_threads: usize) -> Result<Session> {
    let env = ensure_ort_env()?;
    let mut builder = Session::builder(&env)
        .map_err(|e| anyhow!("Session::builder failed: {e}"))?
        .with_optimization_level(GraphOptimizationLevel::All)
        .map_err(|e| anyhow!("with_optimization_level failed: {e}"))?
        .with_intra_threads(intra_threads.max(1))
        .map_err(|e| anyhow!("with_intra_threads failed: {e}"))?
        .with_inter_threads(1)
        .map_err(|e| anyhow!("with_inter_threads failed: {e}"))?;

    builder
        .commit_from_file(model_path)
        .map_err(|e| anyhow!("Failed to load ONNX model {}: {e}", model_path.display()))
}

/// No-op OCR fallback used when PP-OCRv4 ONNX models are not present on disk.
#[derive(Debug, Default)]
pub struct NoopOcrEngine;

impl PanelOcrEngine for NoopOcrEngine {
    fn recognize_single_crops(&self, gray_crops: &[GrayImage]) -> Vec<Option<(String, f32)>> {
        vec![None; gray_crops.len()]
    }

    fn detect_and_recognize(&self, _rgb: &RgbImage) -> Vec<OcrDetection> {
        Vec::new()
    }
}

const REC_IMG_H: usize = 48;
const REC_MIN_W: usize = 320;
const REC_BATCH_NUM: usize = 6;

/// Map fullwidth ASCII characters (e.g. `'Ａ'`, `'ｂ'`, `'１'`, `'（'`) back to standard ASCII.
fn normalize_fullwidth_ascii(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\u{FF01}'..='\u{FF5E}' => {
                let ascii = ((c as u32) - 0xFEE0) as u8 as char;
                out.push(ascii);
            }
            '\u{3000}' => out.push(' '),
            _ => out.push(c),
        }
    }
    out
}

/// Return valid (non-zero dimension) crop indices sorted by ascending aspect ratio `w / h`.
fn sort_valid_crop_indices_by_aspect(dims: &[(u32, u32)]) -> Vec<usize> {
    let mut indices: Vec<usize> = dims
        .iter()
        .enumerate()
        .filter_map(|(i, &(w, h))| (w > 0 && h > 0).then_some(i))
        .collect();
    indices.sort_by(|&a, &b| {
        let ra = dims[a].0 as f64 / dims[a].1 as f64;
        let rb = dims[b].0 as f64 / dims[b].1 as f64;
        ra.total_cmp(&rb).then_with(|| a.cmp(&b))
    });
    indices
}

/// Compute RapidOCR-exact `batch_w` (`>= 320`) and per-crop natural `target_w` (`1..=batch_w`)
/// so narrow single letters (like `'i'`/`'I'`) keep their natural width and right-pad with `0.0`.
fn compute_rec_batch_dims(batch_dims: &[(u32, u32)], max_w_cap: usize) -> (usize, Vec<usize>) {
    let effective_cap = max_w_cap.max(REC_MIN_W);
    let mut max_wh_ratio = REC_MIN_W as f64 / REC_IMG_H as f64;
    for &(w, h) in batch_dims {
        let wh = w as f64 / h.max(1) as f64;
        if wh > max_wh_ratio {
            max_wh_ratio = wh;
        }
    }
    let batch_w = ((REC_IMG_H as f64 * max_wh_ratio).floor() as usize)
        .clamp(REC_MIN_W, effective_cap);
    let target_ws: Vec<usize> = batch_dims
        .iter()
        .map(|&(w, h)| {
            let wh = w as f64 / h.max(1) as f64;
            ((REC_IMG_H as f64 * wh).ceil() as usize).clamp(1, batch_w)
        })
        .collect();
    (batch_w, target_ws)
}

/// Compute RapidOCR pre-scale dimensions (`max <= 2000`, `min >= 30`) and vertical letterbox pad.
fn compute_dbnet_prescale_and_pad(orig_w: u32, orig_h: u32) -> (u32, u32, u32) {
    let mut cur_w = orig_w.max(1);
    let mut cur_h = orig_h.max(1);

    if cur_w.max(cur_h) > 2000 {
        let scale = 2000.0_f64 / cur_w.max(cur_h) as f64;
        cur_w = ((cur_w as f64 * scale).round() as u32).max(1);
        cur_h = ((cur_h as f64 * scale).round() as u32).max(1);
    }

    if cur_w.min(cur_h) < 30 {
        let scale = 30.0_f64 / cur_w.min(cur_h) as f64;
        cur_w = ((cur_w as f64 * scale).round() as u32).max(1);
        cur_h = ((cur_h as f64 * scale).round() as u32).max(1);
    }

    let pad_top = if cur_h <= 30 || (cur_w as f32 / cur_h.max(1) as f32) > 8.0 {
        let new_h = ((cur_w as f32 / 8.0).floor() as u32).max(30) * 2;
        ((new_h as i32 - cur_h as i32).abs() as u32) / 2
    } else {
        0
    };

    (cur_w, cur_h, pad_top)
}

/// Compute DBNet resize target (`limit_type = "min"`, `limit_side_len = 736`, max OOM guard `2400`),
/// rounded to nearest multiple of `32` (`>= 32`).
fn compute_dbnet_resize_dims(w: u32, h: u32) -> (u32, u32) {
    let min_side = w.min(h).max(1) as f64;
    let ratio = if min_side < 736.0 {
        736.0 / min_side
    } else {
        1.0
    };
    let mut new_w = w as f64 * ratio;
    let mut new_h = h as f64 * ratio;
    let max_new = new_w.max(new_h);
    if max_new > 2400.0 {
        let cap_scale = 2400.0 / max_new;
        new_w *= cap_scale;
        new_h *= cap_scale;
    }
    let resize_w = ((new_w / 32.0).round() as u32 * 32).max(32);
    let resize_h = ((new_h / 32.0).round() as u32 * 32).max(32);
    (resize_w, resize_h)
}

/// Native Rust PP-OCRv4 engine backed by ONNX Runtime (`ch_PP-OCRv4_det_infer.onnx` + `ch_PP-OCRv4_rec_infer.onnx`).
pub struct PpOcrOrtEngine {
    det_session: Mutex<Session>,
    rec_session: Mutex<Session>,
    charset: Vec<String>,
}

impl PpOcrOrtEngine {
    pub fn load(det_path: &Path, rec_path: &Path) -> Result<Self> {
        let cpus = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);
        // `det_session` and `rec_session` are Mutex-serialized across figure workers,
        // so let each session use up to half the logical cores (clamped 2..=6) without thrashing.
        let threads = (cpus / 2).clamp(2, 6);
        let det_session = build_cpu_session(det_path, threads)
            .with_context(|| format!("loading PP-OCRv4 det model {}", det_path.display()))?;
        let rec_session = build_cpu_session(rec_path, threads)
            .with_context(|| format!("loading PP-OCRv4 rec model {}", rec_path.display()))?;

        let charset = extract_rec_charset(&rec_session);
        info!(
            charset_len = charset.len(),
            det = %det_path.display(),
            rec = %rec_path.display(),
            "Loaded PP-OCRv4 ONNX engine"
        );

        Ok(Self {
            det_session: Mutex::new(det_session),
            rec_session: Mutex::new(rec_session),
            charset,
        })
    }

    /// Run aspect-sorted batched CTC recognition on pre-cropped RGB text regions
    /// (OpenCV BGR order, `batch_w >= 320`, right zero-padding matching RapidOCR `TextRecognizer`).
    fn recognize_rgb_batch(&self, crops: &[RgbImage], max_w_cap: usize) -> Vec<Option<(String, f32)>> {
        if crops.is_empty() {
            return Vec::new();
        }
        let mut results: Vec<Option<(String, f32)>> = vec![None; crops.len()];
        let dims: Vec<(u32, u32)> = crops.iter().map(|c| (c.width(), c.height())).collect();
        let sorted_indices = sort_valid_crop_indices_by_aspect(&dims);
        if sorted_indices.is_empty() {
            return results;
        }

        for batch_idxs in sorted_indices.chunks(REC_BATCH_NUM) {
            let batch_dims: Vec<(u32, u32)> = batch_idxs.iter().map(|&i| dims[i]).collect();
            let (batch_w, target_ws) = compute_rec_batch_dims(&batch_dims, max_w_cap);
            let b_len = batch_idxs.len();

            // Zero-initialized NCHW buffer: right-padding with 0.0 matches RapidOCR `(127.5/255 - 0.5)/0.5 == 0.0`.
            let mut input = Array4::<f32>::zeros((b_len, 3, REC_IMG_H, batch_w));
            for (bi, (&orig_idx, &target_w)) in batch_idxs.iter().zip(target_ws.iter()).enumerate() {
                let crop = &crops[orig_idx];
                let resized = resize_rgb_bilinear_cv2(crop, target_w as u32, REC_IMG_H as u32);
                let rw = (resized.width() as usize).min(batch_w);
                for y in 0..REC_IMG_H {
                    for x in 0..rw {
                        let px = resized.get_pixel(x as u32, y as u32);
                        // PP-OCRv4 expects OpenCV BGR order normalized to [-1, 1]
                        input[[bi, 0, y, x]] = (px[2] as f32 / 255.0 - 0.5) / 0.5;
                        input[[bi, 1, y, x]] = (px[1] as f32 / 255.0 - 0.5) / 0.5;
                        input[[bi, 2, y, x]] = (px[0] as f32 / 255.0 - 0.5) / 0.5;
                    }
                }
            }

            match self.run_rec_tensor(&input) {
                Ok(decoded_vec) => {
                    for (bi, &orig_idx) in batch_idxs.iter().enumerate() {
                        if let Some(res) = decoded_vec.get(bi) {
                            results[orig_idx] = res.clone();
                        }
                    }
                }
                Err(e) => {
                    warn!("PP-OCRv4 rec batch failed: {e}");
                }
            }
        }

        results
    }

    fn run_rec_tensor(&self, input: &Array4<f32>) -> Result<Vec<Option<(String, f32)>>> {
        let tensor = TensorRef::from_array_view(input.view())
            .map_err(|e| anyhow!("rec TensorRef failed: {e}"))?;
        let mut sess = self.rec_session.lock();
        let outputs = sess
            .run(ort::inputs![tensor])
            .map_err(|e| anyhow!("rec session.run failed: {e}"))?;
        let out_arr = outputs[0]
            .try_extract_array::<f32>()
            .map_err(|e| anyhow!("rec try_extract_array failed: {e}"))?;

        let shape = out_arr.shape();
        if shape.len() != 3 {
            return Err(anyhow!("Unexpected PP-OCRv4 rec output shape: {shape:?}"));
        }
        let (batch, steps, num_classes) = (shape[0], shape[1], shape[2]);
        let mut out = Vec::with_capacity(batch);

        for b in 0..batch {
            let mut text = String::new();
            let mut conf_sum = 0.0_f32;
            let mut conf_cnt = 0usize;
            let mut prev_idx = 0usize;

            for t in 0..steps {
                let mut best_c = 0usize;
                let mut best_v = f32::NEG_INFINITY;
                let mut min_v = f32::INFINITY;
                for c in 0..num_classes {
                    let v = out_arr[[b, t, c]];
                    if v > best_v {
                        best_v = v;
                        best_c = c;
                    }
                    if v < min_v {
                        min_v = v;
                    }
                }

                // PP-OCRv4 rec outputs softmax probabilities directly; fallback to softmax if raw logits
                let prob = if best_v > 1.001 || min_v < -0.001 {
                    let mut denom = 0.0_f32;
                    for c in 0..num_classes {
                        denom += (out_arr[[b, t, c]] - best_v).exp();
                    }
                    if denom > 0.0 { 1.0 / denom } else { 0.0 }
                } else {
                    best_v.clamp(0.0, 1.0)
                };

                if best_c != 0 && best_c != prev_idx {
                    if let Some(ch) = self.charset.get(best_c) {
                        text.push_str(ch);
                        conf_sum += prob;
                        conf_cnt += 1;
                    }
                }
                prev_idx = best_c;
            }

            let text = normalize_fullwidth_ascii(&text);
            if conf_cnt > 0 && !text.trim().is_empty() {
                out.push(Some((text, conf_sum / conf_cnt as f32)));
            } else {
                out.push(None);
            }
        }

        Ok(out)
    }

    /// Run DBNet text detection and return unclipped axis-aligned bounding boxes in original pixel coords.
    fn detect_text_boxes(&self, rgb: &RgbImage) -> Result<Vec<[f32; 4]>> {
        let orig_w = rgb.width();
        let orig_h = rgb.height();
        if orig_w < 2 || orig_h < 2 {
            return Ok(Vec::new());
        }

        // 1. Pre-scale (max <= 2000, min >= 30) & vertical letterbox guard for tiny/wide strips
        let (pre_w, pre_h, pad_top) = compute_dbnet_prescale_and_pad(orig_w, orig_h);
        let ratio_w = orig_w as f32 / pre_w as f32;
        let ratio_h = orig_h as f32 / pre_h as f32;

        let pre_owned: RgbImage;
        let pre_ref: &RgbImage = if pre_w != orig_w || pre_h != orig_h {
            pre_owned = resize_rgb_bilinear_cv2(rgb, pre_w, pre_h);
            &pre_owned
        } else {
            rgb
        };

        let padded_owned: RgbImage;
        let det_src: &RgbImage = if pad_top > 0 {
            let mut canvas = RgbImage::from_pixel(pre_w, pre_h + 2 * pad_top, Rgb([255, 255, 255]));
            for y in 0..pre_h {
                for x in 0..pre_w {
                    canvas.put_pixel(x, y + pad_top, *pre_ref.get_pixel(x, y));
                }
            }
            padded_owned = canvas;
            &padded_owned
        } else {
            pre_ref
        };

        // 2. DBNet resize (`limit_type = "min"`, `limit_side_len = 736`, max OOM guard `2400`)
        let det_src_w = det_src.width();
        let det_src_h = det_src.height();
        let (resize_w, resize_h) = compute_dbnet_resize_dims(det_src_w, det_src_h);

        let resized_owned: RgbImage;
        let resized: &RgbImage = if resize_w != det_src_w || resize_h != det_src_h {
            resized_owned = resize_rgb_bilinear_cv2(det_src, resize_w, resize_h);
            &resized_owned
        } else {
            det_src
        };

        let rw = resize_w as usize;
        let rh = resize_h as usize;
        let mut input = Array4::<f32>::zeros((1, 3, rh, rw));

        // 3. PP-OCRv4 DBNet normalization: OpenCV BGR order with mean=0.5, std=0.5 -> [-1, 1]
        for y in 0..rh {
            for x in 0..rw {
                let px = resized.get_pixel(x as u32, y as u32);
                input[[0, 0, y, x]] = (px[2] as f32 / 255.0 - 0.5) / 0.5;
                input[[0, 1, y, x]] = (px[1] as f32 / 255.0 - 0.5) / 0.5;
                input[[0, 2, y, x]] = (px[0] as f32 / 255.0 - 0.5) / 0.5;
            }
        }

        let tensor = TensorRef::from_array_view(input.view())
            .map_err(|e| anyhow!("det TensorRef failed: {e}"))?;
        let mut sess = self.det_session.lock();
        let outputs = sess
            .run(ort::inputs![tensor])
            .map_err(|e| anyhow!("det session.run failed: {e}"))?;
        let out_arr = outputs[0]
            .try_extract_array::<f32>()
            .map_err(|e| anyhow!("det try_extract_array failed: {e}"))?;

        let shape = out_arr.shape();
        if shape.len() != 4 {
            return Err(anyhow!("Unexpected PP-OCRv4 det output shape: {shape:?}"));
        }
        let (out_h, out_w) = (shape[2], shape[3]);

        // 4. Threshold probability map > 0.30 and apply 2x2 dilation (`use_dilation = True`)
        let mut raw_bin = vec![0u8; out_w * out_h];
        for y in 0..out_h {
            let ro = y * out_w;
            for x in 0..out_w {
                if out_arr[[0, 0, y, x]] > 0.30 {
                    raw_bin[ro + x] = 1;
                }
            }
        }

        let mut mask = GrayImage::new(out_w as u32, out_h as u32);
        for y in 0..out_h {
            let y_prev = y.saturating_sub(1);
            let r_cur = y * out_w;
            let r_prev = y_prev * out_w;
            for x in 0..out_w {
                let x_prev = x.saturating_sub(1);
                if raw_bin[r_cur + x] != 0
                    || raw_bin[r_cur + x_prev] != 0
                    || raw_bin[r_prev + x] != 0
                    || raw_bin[r_prev + x_prev] != 0
                {
                    mask.put_pixel(x as u32, y as u32, Luma([255u8]));
                }
            }
        }

        let labels = connected_components(&mask, Connectivity::Eight, Luma([0u8]));
        let mut max_label = 0u32;
        for p in labels.pixels() {
            if p[0] > max_label {
                max_label = p[0];
            }
        }
        if max_label == 0 {
            return Ok(Vec::new());
        }

        #[derive(Clone)]
        struct CompStats {
            min_x: u32,
            min_y: u32,
            max_x: u32,
            max_y: u32,
            count: u32,
        }

        let mut stats = vec![
            CompStats {
                min_x: u32::MAX,
                min_y: u32::MAX,
                max_x: 0,
                max_y: 0,
                count: 0,
            };
            max_label as usize + 1
        ];

        for y in 0..out_h {
            for x in 0..out_w {
                let lbl = labels.get_pixel(x as u32, y as u32)[0] as usize;
                if lbl == 0 {
                    continue;
                }
                let st = &mut stats[lbl];
                let xu = x as u32;
                let yu = y as u32;
                st.min_x = st.min_x.min(xu);
                st.min_y = st.min_y.min(yu);
                st.max_x = st.max_x.max(xu);
                st.max_y = st.max_y.max(yu);
                st.count += 1;
            }
        }

        let det_scale_x = det_src_w as f32 / out_w as f32;
        let det_scale_y = det_src_h as f32 / out_h as f32;
        let mut boxes: Vec<[f32; 4]> = Vec::new();

        for st in stats.into_iter().skip(1) {
            if st.count < 4 {
                continue;
            }
            let bw = (st.max_x - st.min_x + 1) as f32;
            let bh = (st.max_y - st.min_y + 1) as f32;
            if bw < 3.0 || bh < 3.0 {
                continue;
            }

            // Full-box mean probability score matching RapidOCR `box_score_fast` (`box_thresh = 0.50`)
            let mut box_prob_sum = 0.0_f32;
            let box_pixels = (st.max_x - st.min_x + 1) * (st.max_y - st.min_y + 1);
            for y in st.min_y as usize..=st.max_y as usize {
                for x in st.min_x as usize..=st.max_x as usize {
                    box_prob_sum += out_arr[[0, 0, y, x]];
                }
            }
            let box_score = box_prob_sum / box_pixels.max(1) as f32;
            if box_score < 0.50 {
                continue;
            }

            // DBNet Vatti-style unclip expansion (`unclip_ratio = 1.6`)
            let area = bw * bh;
            let perim = 2.0 * (bw + bh);
            let dist = (area * 1.6 / perim.max(1.0)).max(1.0);

            let ux0 = (st.min_x as f32 - dist).max(0.0);
            let uy0 = (st.min_y as f32 - dist).max(0.0);
            let ux1 = ((st.max_x + 1) as f32 + dist).min(out_w as f32);
            let uy1 = ((st.max_y + 1) as f32 + dist).min(out_h as f32);
            if (ux1 - ux0) < 5.0 || (uy1 - uy0) < 5.0 {
                continue;
            }

            // Map back: DBNet output -> det_src -> undo vertical pad -> undo pre-scale -> original image
            let dx0 = ux0 * det_scale_x;
            let dy0 = uy0 * det_scale_y - pad_top as f32;
            let dx1 = ux1 * det_scale_x;
            let dy1 = uy1 * det_scale_y - pad_top as f32;

            let x0 = (dx0 * ratio_w).clamp(0.0, orig_w as f32);
            let y0 = (dy0 * ratio_h).clamp(0.0, orig_h as f32);
            let x1 = (dx1 * ratio_w).clamp(0.0, orig_w as f32);
            let y1 = (dy1 * ratio_h).clamp(0.0, orig_h as f32);

            if (x1 - x0) >= 4.0 && (y1 - y0) >= 4.0 {
                boxes.push([x0, y0, x1, y1]);
            }
        }

        // Reading-order sort (top-to-bottom, left-to-right) and RapidOCR `max_candidates` cap
        boxes.sort_by(|a, b| {
            let row_a = (a[1] / 12.0).round() as i32;
            let row_b = (b[1] / 12.0).round() as i32;
            row_a
                .cmp(&row_b)
                .then_with(|| a[0].partial_cmp(&b[0]).unwrap_or(std::cmp::Ordering::Equal))
        });
        if boxes.len() > 1000 {
            boxes.truncate(1000);
        }

        Ok(boxes)
    }
}

impl PanelOcrEngine for PpOcrOrtEngine {
    fn recognize_single_crops(&self, gray_crops: &[GrayImage]) -> Vec<Option<(String, f32)>> {
        if gray_crops.is_empty() {
            return Vec::new();
        }
        let rgb_crops: Vec<RgbImage> = gray_crops
            .iter()
            .map(|g| {
                let mut rgb = RgbImage::new(g.width(), g.height());
                for (x, y, px) in g.enumerate_pixels() {
                    let v = px[0];
                    rgb.put_pixel(x, y, image::Rgb([v, v, v]));
                }
                rgb
            })
            .collect();
        self.recognize_rgb_batch(&rgb_crops, 640)
    }

    fn detect_and_recognize(&self, rgb: &RgbImage) -> Vec<OcrDetection> {
        let boxes = match self.detect_text_boxes(rgb) {
            Ok(b) => b,
            Err(e) => {
                warn!("PP-OCRv4 detect_text_boxes failed: {e}");
                return Vec::new();
            }
        };
        if boxes.is_empty() {
            return Vec::new();
        }

        let mut crops: Vec<RgbImage> = Vec::with_capacity(boxes.len());
        for b in &boxes {
            let x0 = (b[0].floor() as u32).min(rgb.width().saturating_sub(1));
            let y0 = (b[1].floor() as u32).min(rgb.height().saturating_sub(1));
            let x1 = (b[2].ceil() as u32).clamp(x0 + 1, rgb.width());
            let y1 = (b[3].ceil() as u32).clamp(y0 + 1, rgb.height());
            let mut sub = image::imageops::crop_imm(rgb, x0, y0, x1 - x0, y1 - y0).to_image();
            if (sub.height() as f32 / sub.width().max(1) as f32) >= 1.5 {
                sub = image::imageops::rotate270(&sub);
            }
            crops.push(sub);
        }

        let recs = self.recognize_rgb_batch(&crops, 1280);
        let mut detections = Vec::new();
        for (b, rec_opt) in boxes.into_iter().zip(recs.into_iter()) {
            if let Some((text, conf)) = rec_opt {
                if conf >= 0.50 && !text.trim().is_empty() {
                    detections.push(OcrDetection {
                        quad: [[b[0], b[1]], [b[2], b[1]], [b[2], b[3]], [b[0], b[3]]],
                        text,
                        confidence: conf,
                    });
                }
            }
        }
        detections
    }
}

fn extract_rec_charset(rec_session: &Session) -> Vec<String> {
    let mut charset = vec![String::new()]; // index 0 = CTC blank
    if let Ok(meta) = rec_session.metadata() {
        if let Some(raw) = meta.custom("character") {
            for line in raw.lines() {
                charset.push(line.to_string());
            }
            charset.push(" ".to_string());
        }
    }
    if charset.len() <= 2 {
        charset.clear();
        charset.push(String::new());
        for c in 33u8..=126u8 {
            charset.push((c as char).to_string());
        }
        charset.push(" ".to_string());
    }
    charset
}

static OCR_CACHE: once_cell::sync::Lazy<Mutex<std::collections::HashMap<PathBuf, Arc<dyn PanelOcrEngine>>>> =
    once_cell::sync::Lazy::new(|| Mutex::new(std::collections::HashMap::new()));

/// Clear cached PP-OCRv4 engines so newly downloaded or repaired ONNX OCR weights are picked up immediately.
pub fn clear_ocr_cache() {
    OCR_CACHE.lock().clear();
}

/// Load (and cache) PP-OCRv4 from `models_dir/ocr/{ch_PP-OCRv4_det_infer.onnx, ch_PP-OCRv4_rec_infer.onnx}`,
/// falling back gracefully to `NoopOcrEngine` if models are absent or fail to initialize.
pub fn load_default_ocr(models_dir: &Path) -> Arc<dyn PanelOcrEngine> {
    let key = models_dir.to_path_buf();
    {
        let cache = OCR_CACHE.lock();
        if let Some(existing) = cache.get(&key) {
            return Arc::clone(existing);
        }
    }

    let det_path = models_dir.join("ocr").join("ch_PP-OCRv4_det_infer.onnx");
    let rec_path = models_dir.join("ocr").join("ch_PP-OCRv4_rec_infer.onnx");
    if !det_path.is_file() || !rec_path.is_file() {
        warn!(
            det = %det_path.display(),
            rec = %rec_path.display(),
            "PP-OCRv4 ONNX models not found; using NoopOcrEngine"
        );
        return Arc::new(NoopOcrEngine);
    }

    let engine: Arc<dyn PanelOcrEngine> = match PpOcrOrtEngine::load(&det_path, &rec_path) {
        Ok(engine) => Arc::new(engine),
        Err(e) => {
            warn!("Failed to initialize PP-OCRv4 ONNX engine: {e}; falling back to NoopOcrEngine");
            return Arc::new(NoopOcrEngine);
        }
    };

    let mut cache = OCR_CACHE.lock();
    cache.insert(key, Arc::clone(&engine));
    engine
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn noop_ocr_returns_empty() {
        let noop = NoopOcrEngine;
        let g = GrayImage::from_pixel(32, 32, Luma([255u8]));
        let res = noop.recognize_single_crops(&[g]);
        assert_eq!(res.len(), 1);
        assert!(res[0].is_none());

        let rgb = RgbImage::from_pixel(64, 64, image::Rgb([255, 255, 255]));
        assert!(noop.detect_and_recognize(&rgb).is_empty());
    }

    #[test]
    fn load_default_ocr_missing_dir_falls_back() {
        let eng = load_default_ocr(Path::new("nonexistent_models_dir_xyz"));
        let g = GrayImage::from_pixel(16, 16, Luma([255u8]));
        assert_eq!(eng.recognize_single_crops(&[g]), vec![None]);
    }

    #[test]
    fn rec_batch_dims_and_aspect_sorting() {
        // Small single-letter crops (including narrow 'i' of width 10):
        // batch_w must stay >= 320 and narrow 'i' must NOT be clamped up to 32.
        let (batch_w, target_ws) = compute_rec_batch_dims(&[(44, 48), (10, 48)], 320);
        assert_eq!(batch_w, 320);
        assert_eq!(target_ws, vec![44, 10]);

        // Even if caller passes a cap < 320, batch_w is never below 320.
        let (batch_w_floor, target_ws_floor) = compute_rec_batch_dims(&[(18, 48)], 128);
        assert_eq!(batch_w_floor, 320);
        assert_eq!(target_ws_floor, vec![18]);

        // Wide text-line crops expand batch_w up to max_w_cap (1280).
        let (batch_w_wide, target_ws_wide) = compute_rec_batch_dims(&[(600, 48), (200, 48)], 1280);
        assert_eq!(batch_w_wide, 600);
        assert_eq!(target_ws_wide, vec![600, 200]);

        let (batch_w_capped, target_ws_capped) = compute_rec_batch_dims(&[(2000, 48)], 1280);
        assert_eq!(batch_w_capped, 1280);
        assert_eq!(target_ws_capped, vec![1280]);

        // Aspect sorting skips zero-sized crops and preserves original index mapping.
        let dims = vec![(200, 48), (12, 48), (0, 48), (80, 48), (44, 48)];
        let sorted = sort_valid_crop_indices_by_aspect(&dims);
        assert_eq!(sorted, vec![1, 4, 3, 0]);

        let mut scattered: Vec<Option<usize>> = vec![None; dims.len()];
        for &orig_idx in &sorted {
            scattered[orig_idx] = Some(orig_idx * 10);
        }
        assert_eq!(scattered, vec![Some(0), Some(10), None, Some(30), Some(40)]);
    }

    #[test]
    fn dbnet_prescale_pad_and_resize_dims() {
        assert_eq!(compute_dbnet_prescale_and_pad(1200, 900), (1200, 900, 0));
        assert_eq!(compute_dbnet_prescale_and_pad(4000, 2000), (2000, 1000, 0));
        // Tiny strip: min side scaled to 30, then vertically letterboxed
        let (pw, ph, pad) = compute_dbnet_prescale_and_pad(150, 15);
        assert_eq!((pw, ph), (300, 30));
        assert!(pad > 0);
        // Wide strip (w/h > 8): vertically letterboxed
        let (pw2, ph2, pad2) = compute_dbnet_prescale_and_pad(1000, 80);
        assert_eq!((pw2, ph2), (1000, 80));
        assert_eq!(pad2, 85);

        // limit_type="min", limit_side_len=736, max OOM guard 2400
        assert_eq!(compute_dbnet_resize_dims(300, 180), (1216, 736));
        assert_eq!(compute_dbnet_resize_dims(1400, 1000), (1408, 992));
        assert_eq!(compute_dbnet_resize_dims(3000, 800), (2400, 640));
    }

    #[test]
    fn normalize_fullwidth_ascii_maps_fullwidth_chars() {
        assert_eq!(normalize_fullwidth_ascii("Ａ"), "A");
        assert_eq!(normalize_fullwidth_ascii("（ｂ）１２３"), "(b)123");
        assert_eq!(normalize_fullwidth_ascii("A′"), "A′");
    }

    #[test]
    fn live_ppocr_ort_loads_and_runs_smoke() {
        let models_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("data")
            .join("models");
        let det_path = models_dir.join("ocr").join("ch_PP-OCRv4_det_infer.onnx");
        let rec_path = models_dir.join("ocr").join("ch_PP-OCRv4_rec_infer.onnx");
        if !det_path.is_file() || !rec_path.is_file() {
            return;
        }
        let eng = PpOcrOrtEngine::load(&det_path, &rec_path)
            .expect("PP-OCRv4 ONNX engine must load with bin/onnxruntime.dll");
        assert!(
            eng.charset.len() > 6000,
            "Expected PP-OCRv4 metadata charset (>6000), got {}",
            eng.charset.len()
        );
        // Smoke-test recognize_single_crops and detect_and_recognize on synthetic images
        let blank_gray = GrayImage::from_pixel(48, 48, Luma([255u8]));
        let rec_res = eng.recognize_single_crops(&[blank_gray]);
        assert_eq!(rec_res.len(), 1);

        let blank_rgb = RgbImage::from_pixel(160, 96, image::Rgb([255, 255, 255]));
        let det_res = eng.detect_and_recognize(&blank_rgb);
        assert!(det_res.is_empty());
    }
}
