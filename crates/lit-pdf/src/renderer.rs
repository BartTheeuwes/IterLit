//! Native PDFium renderer engine with a dedicated single-thread worker, preemptive
//! priority scheduling, document LRU caching, hue-preserving dark-mode page inversion,
//! high-DPI crop rasterization, and full text/object extraction.

use std::collections::{HashMap, VecDeque};
use std::io::Cursor;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::UNIX_EPOCH;

use anyhow::{Context, Result, anyhow, bail};
use crossbeam_channel::{Receiver, Sender};
use lit_core::models::PageSize;
use lopdf::Document as LopdfDocument;
use lru::LruCache;
use once_cell::sync::Lazy;
use parking_lot::{Condvar, Mutex};
use pdfium_render::prelude::*;

use crate::preprint_banner;
use crate::text::{
    DocumentMeta, PageChar, PdfObjectBox, PdfObjectKind, RawPageData, build_words_and_full_text,
    expand_ligature, is_bold_font_name, is_italic_font_name,
};

/// Maximum pixels per rendered PDF canvas (~2050x2050) to keep GPU texture uploads and
/// heavy 50k-path UMAP pages snappy and bounded in RAM.
pub const MAX_CANVAS_PIXELS: u32 = 4_200_000;

/// Maximum number of open `PdfDocument` handles kept warm on the PDFium worker thread.
const MAX_OPEN_DOCS: usize = 8;

static PDFIUM_BIND_LOCK: Lazy<Mutex<()>> = Lazy::new(|| Mutex::new(()));

/// Dynamically locate and bind the PDFium shared library (`pdfium.dll` / `libpdfium.dylib` / `libpdfium.so`).
///
/// Search order:
/// 1. Explicit `bin_dir` (file or directory)
/// 2. Executable directory (`exe_dir`, `exe_dir/bin`, walking up ancestors for `bin/pdfium.*`)
/// 3. Workspace `bin/` directory (`CARGO_MANIFEST_DIR/../../bin`)
/// 4. Current working directory (`./` and `./bin`)
/// 5. System library path (`Pdfium::bind_to_system_library`)
///
/// Safe to call multiple times in the same process: if `pdfium-render`'s global bindings
/// `OnceCell` is already initialized, cleanly reuses the existing bindings.
pub fn bind_pdfium(bin_dir: Option<&Path>) -> Result<Pdfium> {
    let _guard = PDFIUM_BIND_LOCK.lock();

    let mut candidates: Vec<PathBuf> = Vec::new();
    let lib_name = Pdfium::pdfium_platform_library_name();

    let push_dir = |list: &mut Vec<PathBuf>, dir: &Path| {
        let p = dir.join(&lib_name);
        if !list.contains(&p) {
            list.push(p);
        }
    };

    if let Some(dir) = bin_dir {
        if dir.is_file() {
            candidates.push(dir.to_path_buf());
        } else {
            push_dir(&mut candidates, dir);
        }
    }

    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            push_dir(&mut candidates, exe_dir);
            push_dir(&mut candidates, &exe_dir.join("bin"));
            // Walk up up to 4 ancestors (covers `target/debug/deps` during `cargo test`)
            let mut anc = exe_dir.parent();
            for _ in 0..4 {
                if let Some(a) = anc {
                    push_dir(&mut candidates, &a.join("bin"));
                    anc = a.parent();
                } else {
                    break;
                }
            }
        }
    }

    // Compile-time workspace bin directory
    if let Some(manifest_dir) = option_env!("CARGO_MANIFEST_DIR") {
        let ws_bin = Path::new(manifest_dir)
            .join("..")
            .join("..")
            .join("bin");
        push_dir(&mut candidates, &ws_bin);
    }

    if let Ok(cwd) = std::env::current_dir() {
        push_dir(&mut candidates, &cwd);
        push_dir(&mut candidates, &cwd.join("bin"));
    }

    let mut tried = Vec::new();
    for path in &candidates {
        if !path.exists() {
            continue;
        }
        tried.push(path.display().to_string());
        match Pdfium::bind_to_library(path) {
            Ok(bindings) => return Ok(Pdfium::new(bindings)),
            Err(PdfiumError::PdfiumLibraryBindingsAlreadyInitialized) => {
                // Global OnceCell bindings already loaded; `Pdfium::default()` reuses them safely.
                return Ok(Pdfium::default());
            }
            Err(_) => continue,
        }
    }

    match Pdfium::bind_to_system_library() {
        Ok(bindings) => Ok(Pdfium::new(bindings)),
        Err(PdfiumError::PdfiumLibraryBindingsAlreadyInitialized) => Ok(Pdfium::default()),
        Err(err) => Err(anyhow!(
            "Failed to bind PDFium library ({err}). Checked existing candidate paths: {tried:?}"
        )),
    }
}

/// Fast hue-preserving dark-mode PDF page inversion (in-place over RGBA8 pixels).
///
/// Mathematically inverts HSL lightness (`L -> 1 - L`) while preserving exact Hue and Saturation
/// (`r' = r + (255 - max - min)`), so colored plots, UMAP clusters, heatmaps, and fluorescence
/// imagery keep their true hues and remain vivid and legible.
///
/// Then tone-maps pure black/white into a soft dark slate canvas:
/// - Pure white `(255, 255, 255)` -> `#121826` `(18, 24, 38)`
/// - Pure black `(0, 0, 0)`       -> `#ECF0F6` `(236, 240, 246)`
/// Alpha channel is left untouched.
pub fn invert_rgba_dark_mode(rgba: &mut [u8]) {
    const BG_R: u32 = 18;
    const BG_G: u32 = 24;
    const BG_B: u32 = 38;
    const FG_R: u32 = 236;
    const FG_G: u32 = 240;
    const FG_B: u32 = 246;

    const SPAN_R: u32 = FG_R - BG_R; // 218
    const SPAN_G: u32 = FG_G - BG_G; // 216
    const SPAN_B: u32 = FG_B - BG_B; // 208

    for px in rgba.chunks_exact_mut(4) {
        let r = px[0];
        let g = px[1];
        let b = px[2];

        // Exact HSL lightness inversion preserving Hue & Saturation:
        // delta = 255 - (max(r,g,b) + min(r,g,b)); new_c = c + delta in 0..=255.
        let max_c = r.max(g).max(b) as i32;
        let min_c = r.min(g).min(b) as i32;
        let shift = 255 - max_c - min_c;

        let r1 = (r as i32 + shift) as u32;
        let g1 = (g as i32 + shift) as u32;
        let b1 = (b as i32 + shift) as u32;

        // Soft gamut mapping into #121826 .. #ECF0F6
        px[0] = (BG_R + (r1 * SPAN_R + 127) / 255) as u8;
        px[1] = (BG_G + (g1 * SPAN_G + 127) / 255) as u8;
        px[2] = (BG_B + (b1 * SPAN_B + 127) / 255) as u8;
    }
}

/// Priority level for asynchronous PDF page/crop rendering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum RenderPriority {
    Visible = 0,
    Prefetch = 1,
    Crop = 2,
}

/// Cache/deduplication key for a rendered PDF page request.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RenderKey {
    pub path: PathBuf,
    pub page: usize, // 1-indexed
    pub width_px: u32,
    pub height_px: u32,
    pub hide_banners: bool,
    pub dark_invert: bool,
}

/// Asynchronous render request enqueued on `PdfEngine`.
#[derive(Debug, Clone)]
pub struct RenderRequest {
    pub job_id: u64,
    pub generation: u64,
    pub priority: RenderPriority,
    pub key: RenderKey,
    pub crop_norm: Option<[f32; 4]>,
}

/// Completed RGBA8 bitmap produced by the PDFium worker thread.
#[derive(Debug, Clone)]
pub struct RenderedBitmap {
    pub job_id: u64,
    pub generation: u64,
    pub key: RenderKey,
    pub crop_norm: Option<[f32; 4]>,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Newtype allowing zero-copy `Cursor<SharedBytes>` streaming of `Arc<Vec<u8>>` into PDFium.
struct SharedBytes(Arc<Vec<u8>>);

impl AsRef<[u8]> for SharedBytes {
    fn as_ref(&self) -> &[u8] {
        self.0.as_slice()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct DocCacheKey {
    canonical_path: String,
    mtime_ns: i128,
    size: u64,
    hide_banners: bool,
}

fn make_doc_cache_key(path: &Path, hide_banners: bool) -> Result<DocCacheKey> {
    let meta = std::fs::metadata(path)
        .with_context(|| format!("PDF file not accessible: {}", path.display()))?;
    let size = meta.len();
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as i128)
        .unwrap_or(0);
    let canonical_path = std::fs::canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .into_owned();
    Ok(DocCacheKey {
        canonical_path,
        mtime_ns,
        size,
        hide_banners,
    })
}

fn clamp_canvas_dims(w: u32, h: u32, max_pixels: u32) -> (u32, u32) {
    let w = w.max(1);
    let h = h.max(1);
    let pixels = (w as u64) * (h as u64);
    if pixels <= max_pixels as u64 {
        return (w, h);
    }
    let scale = ((max_pixels as f64) / (pixels as f64)).sqrt();
    let cw = ((w as f64) * scale).floor().max(1.0) as u32;
    let ch = ((h as f64) * scale).floor().max(1.0) as u32;
    (cw, ch)
}

#[inline]
fn crop_eq(a: Option<[f32; 4]>, b: Option<[f32; 4]>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => {
            x[0].to_bits() == y[0].to_bits()
                && x[1].to_bits() == y[1].to_bits()
                && x[2].to_bits() == y[2].to_bits()
                && x[3].to_bits() == y[3].to_bits()
        }
        _ => false,
    }
}

#[inline]
fn async_schedule_rank(priority: RenderPriority) -> u8 {
    match priority {
        RenderPriority::Visible => 0,
        RenderPriority::Crop => 1,
        RenderPriority::Prefetch => 2,
    }
}

/// Async renders with rank <= `URGENT_ASYNC_MAX_RANK` (`Visible` and `Crop`) preempt
/// heavy multi-page `ExtractAllPagesData` extraction.
const URGENT_ASYNC_MAX_RANK: u8 = 1;

struct QueuedRender {
    seq: u64,
    req: RenderRequest,
}

struct InProgressRender {
    key: RenderKey,
    crop_norm: Option<[f32; 4]>,
    generation: u64,
    job_id: u64,
}

enum SyncRpc {
    InspectDocument {
        path: PathBuf,
        hide_banners: bool,
        reply: Sender<Result<DocumentMeta>>,
    },
    ExtractPageData {
        path: PathBuf,
        page: usize,
        hide_banners: bool,
        reply: Sender<Result<RawPageData>>,
    },
    ExtractAllPagesData {
        path: PathBuf,
        hide_banners: bool,
        reply: Sender<Result<(DocumentMeta, Vec<RawPageData>)>>,
    },
    RenderCropRgb {
        path: PathBuf,
        page: usize,
        crop_norm: [f32; 4],
        dpi: f32,
        hide_banners: bool,
        reply: Sender<Result<(u32, u32, Vec<u8>)>>,
    },
    RenderPageRgba {
        path: PathBuf,
        page: usize,
        scale: f32,
        dpr: f32,
        hide_banners: bool,
        dark_invert: bool,
        reply: Sender<Result<(u32, u32, Vec<u8>)>>,
    },
}

impl SyncRpc {
    #[inline]
    fn is_heavy_bulk(&self) -> bool {
        matches!(self, SyncRpc::ExtractAllPagesData { .. })
    }
}

struct QueueState {
    min_generation_by_doc: HashMap<PathBuf, u64>,
    next_seq: u64,
    async_renders: Vec<QueuedRender>,
    in_progress: Option<InProgressRender>,
    fast_sync_rpcs: VecDeque<SyncRpc>,
    bulk_sync_rpcs: VecDeque<SyncRpc>,
    shutdown: bool,
}

impl QueueState {
    fn new() -> Self {
        Self {
            min_generation_by_doc: HashMap::new(),
            next_seq: 0,
            async_renders: Vec::new(),
            in_progress: None,
            fast_sync_rpcs: VecDeque::new(),
            bulk_sync_rpcs: VecDeque::new(),
            shutdown: false,
        }
    }

    #[inline]
    fn min_gen_for(&self, path: &Path) -> u64 {
        self.min_generation_by_doc.get(path).copied().unwrap_or(0)
    }

    /// Returns `true` if a full-page render request is older than the document's active
    /// generation floor.
    ///
    /// Figure/panel crops (`crop_norm.is_some()`) are fixed-DPI and independent of page zoom,
    /// so page-zoom generation bumps never drop or cancel figure crops (which also prevents
    /// cross-document supplementary crops from being dropped when the supplement tab was
    /// zoomed to a higher generation than the active main-paper tab).
    #[inline]
    fn is_stale_page_request(
        &self,
        path: &Path,
        generation: u64,
        crop_norm: Option<[f32; 4]>,
    ) -> bool {
        crop_norm.is_none() && generation < self.min_gen_for(path)
    }

    fn prune_stale_renders(&mut self) {
        if self.async_renders.is_empty() || self.min_generation_by_doc.is_empty() {
            return;
        }
        let floors = &self.min_generation_by_doc;
        self.async_renders.retain(|q| {
            q.req.crop_norm.is_some()
                || q.req.generation >= floors.get(&q.req.key.path).copied().unwrap_or(0)
        });
    }

    /// Enqueue an async render request. Returns `true` if the worker should be notified.
    fn enqueue_render(&mut self, req: RenderRequest) -> bool {
        if self.shutdown || self.is_stale_page_request(&req.key.path, req.generation, req.crop_norm)
        {
            return false;
        }

        // Prevent duplicate re-queuing while the worker is actively rasterizing this exact
        // (key, crop_norm). If a newer generation arrives for the exact same pixel geometry,
        // promote the active job's generation/job_id so the nearly-finished bitmap is emitted
        // instead of dropped and re-rendered.
        if let Some(in_prog) = self.in_progress.as_mut()
            && in_prog.key == req.key
            && crop_eq(in_prog.crop_norm, req.crop_norm)
        {
            if req.generation > in_prog.generation {
                in_prog.generation = req.generation;
                in_prog.job_id = req.job_id;
            }
            return false;
        }

        if let Some(existing) = self
            .async_renders
            .iter_mut()
            .find(|q| q.req.key == req.key && crop_eq(q.req.crop_norm, req.crop_norm))
        {
            if req.generation >= existing.req.generation {
                existing.req.job_id = req.job_id;
                existing.req.generation = req.generation;
                if async_schedule_rank(req.priority) < async_schedule_rank(existing.req.priority) {
                    existing.req.priority = req.priority;
                }
            } else if async_schedule_rank(req.priority) < async_schedule_rank(existing.req.priority)
            {
                existing.req.priority = req.priority;
            }
        } else {
            let seq = self.next_seq;
            self.next_seq = self.next_seq.wrapping_add(1);
            self.async_renders.push(QueuedRender { seq, req });
        }
        true
    }

    fn cancel_doc_generation_below(&mut self, pdf_path: &Path, min_generation: u64) {
        let entry = self
            .min_generation_by_doc
            .entry(pdf_path.to_path_buf())
            .or_insert(0);
        if min_generation > *entry {
            *entry = min_generation;
        }
        let floor = *entry;
        self.async_renders.retain(|q| {
            q.req.crop_norm.is_some() || q.req.key.path != pdf_path || q.req.generation >= floor
        });
    }

    fn cancel_generation_below(&mut self, min_generation: u64) {
        self.async_renders
            .retain(|q| q.req.crop_norm.is_some() || q.req.generation >= min_generation);
    }

    fn reset_doc_generation(&mut self, pdf_path: &Path) {
        self.min_generation_by_doc.remove(pdf_path);
    }

    fn pop_best_async(&mut self, max_rank: u8) -> Option<RenderRequest> {
        self.prune_stale_renders();
        let mut best_idx: Option<usize> = None;
        let mut best_key: Option<(u8, std::cmp::Reverse<u64>, u64)> = None;
        for (i, item) in self.async_renders.iter().enumerate() {
            let rank = async_schedule_rank(item.req.priority);
            if rank > max_rank {
                continue;
            }
            let cand_key = (rank, std::cmp::Reverse(item.req.generation), item.seq);
            if best_key.is_none_or(|bk| cand_key < bk) {
                best_idx = Some(i);
                best_key = Some(cand_key);
            }
        }
        let idx = best_idx?;
        let chosen = self.async_renders.swap_remove(idx);
        self.in_progress = Some(InProgressRender {
            key: chosen.req.key.clone(),
            crop_norm: chosen.req.crop_norm,
            generation: chosen.req.generation,
            job_id: chosen.req.job_id,
        });
        Some(chosen.req)
    }

    fn pop_urgent_job(&mut self) -> Option<UrgentJob> {
        if self.shutdown {
            return Some(UrgentJob::Shutdown);
        }
        if let Some(rpc) = self.fast_sync_rpcs.pop_front() {
            return Some(UrgentJob::FastSync(rpc));
        }
        if let Some(req) = self.pop_best_async(URGENT_ASYNC_MAX_RANK) {
            return Some(UrgentJob::Async(req));
        }
        None
    }

    fn pop_next_job(&mut self) -> Option<WorkerJob> {
        self.prune_stale_renders();
        if self.shutdown {
            return None;
        }
        // 1. Fast synchronous RPCs (InspectDocument, single-page render/extract)
        if let Some(rpc) = self.fast_sync_rpcs.pop_front() {
            return Some(WorkerJob::FastSync(rpc));
        }
        // 2. Interactive async renders (Visible pages, then figure Crops) BEFORE bulk extraction
        if let Some(req) = self.pop_best_async(URGENT_ASYNC_MAX_RANK) {
            return Some(WorkerJob::Async(req));
        }
        // 3. Heavy multi-page background RPCs (ExtractAllPagesData — also yields between pages)
        if let Some(rpc) = self.bulk_sync_rpcs.pop_front() {
            return Some(WorkerJob::BulkSync(rpc));
        }
        // 4. Speculative off-screen Prefetch renders
        if let Some(req) = self.pop_best_async(u8::MAX) {
            return Some(WorkerJob::Async(req));
        }
        None
    }
}

struct WorkerShared {
    state: Mutex<QueueState>,
    cv: Condvar,
    results_tx: Sender<RenderedBitmap>,
    results_rx: Receiver<RenderedBitmap>,
    failed_tx: Sender<(RenderKey, String)>,
    failed_rx: Receiver<(RenderKey, String)>,
}

struct WorkerHandle {
    shared: Arc<WorkerShared>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Drop for WorkerHandle {
    fn drop(&mut self) {
        {
            let mut st = self.shared.state.lock();
            st.shutdown = true;
            st.async_renders.clear();
            st.fast_sync_rpcs.clear();
            st.bulk_sync_rpcs.clear();
        }
        self.shared.cv.notify_all();
        if let Some(handle) = self.thread.lock().take() {
            let _ = handle.join();
        }
    }
}

/// Thread-safe handle to the dedicated single-thread PDFium rendering & extraction engine.
///
/// Cloning `PdfEngine` is cheap (`Arc` bump) and all clones share the same worker thread,
/// preemptive priority queue, and warm document cache.
#[derive(Clone)]
pub struct PdfEngine {
    inner: Arc<WorkerHandle>,
}

impl PdfEngine {
    /// Start a new `PdfEngine` with a dedicated PDFium worker thread.
    ///
    /// Fails immediately if `pdfium` shared library cannot be loaded on the worker thread.
    pub fn new(bin_dir: Option<&Path>) -> Result<Self> {
        let bin_dir_owned = bin_dir.map(|p| p.to_path_buf());
        let (results_tx, results_rx) = crossbeam_channel::unbounded();
        let (failed_tx, failed_rx) = crossbeam_channel::unbounded();
        let shared = Arc::new(WorkerShared {
            state: Mutex::new(QueueState::new()),
            cv: Condvar::new(),
            results_tx,
            results_rx,
            failed_tx,
            failed_rx,
        });

        let (init_tx, init_rx) = crossbeam_channel::bounded::<Result<()>>(1);
        let worker_shared = Arc::clone(&shared);

        let handle = thread::Builder::new()
            .name("lit-pdfium-worker".to_string())
            .spawn(move || {
                match bind_pdfium(bin_dir_owned.as_deref()) {
                    Ok(pdfium) => {
                        let _ = init_tx.send(Ok(()));
                        worker_loop(pdfium, worker_shared);
                    }
                    Err(err) => {
                        let _ = init_tx.send(Err(err));
                    }
                }
            })
            .context("Failed to spawn lit-pdfium-worker thread")?;

        match init_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                inner: Arc::new(WorkerHandle {
                    shared,
                    thread: Mutex::new(Some(handle)),
                }),
            }),
            Ok(Err(err)) => {
                let _ = handle.join();
                Err(err)
            }
            Err(_) => {
                let _ = handle.join();
                Err(anyhow!("PDFium worker thread terminated during initialization"))
            }
        }
    }

    /// Enqueue an asynchronous page or crop render request (never blocks the UI thread).
    ///
    /// - Full-page requests older than that document's active generation floor are silently ignored.
    /// - Requests matching the exact `(key, crop_norm)` currently being rasterized are deduplicated.
    /// - Duplicate queued requests with the same `(key, crop_norm)` are coalesced, promoting priority.
    /// - `Visible` and `Crop` renders preempt heavy background `ExtractAllPagesData` and `Prefetch`.
    pub fn request_render(&self, req: RenderRequest) {
        let notify = self.inner.shared.state.lock().enqueue_render(req);
        if notify {
            self.inner.shared.cv.notify_one();
        }
    }

    /// Drop all queued full-page async render requests for `pdf_path` with
    /// `generation < min_generation` and raise that document's generation floor so stale
    /// in-flight full-page bitmaps for `pdf_path` are not emitted.
    ///
    /// Other open documents are completely unaffected.
    pub fn cancel_doc_generation_below(&self, pdf_path: &Path, min_generation: u64) {
        self.inner
            .shared
            .state
            .lock()
            .cancel_doc_generation_below(pdf_path, min_generation);
    }

    /// Backwards-compatible queue pruning helper: drops currently-queued full-page async render
    /// requests with `generation < min_generation`, without setting a global generation floor
    /// that would block newly opened tabs or other documents.
    ///
    /// Prefer [`Self::cancel_doc_generation_below`] for per-document zoom cancellation.
    pub fn cancel_generation_below(&self, min_generation: u64) {
        self.inner
            .shared
            .state
            .lock()
            .cancel_generation_below(min_generation);
    }

    /// Reset the per-document generation floor for `pdf_path` (e.g. when a tab is closed and
    /// later reopened starting back at generation 1).
    pub fn reset_doc_generation(&self, pdf_path: &Path) {
        self.inner
            .shared
            .state
            .lock()
            .reset_doc_generation(pdf_path);
    }

    /// Non-blocking poll returning all newly finished rendered bitmaps since the last poll.
    pub fn poll_rendered(&self) -> Vec<RenderedBitmap> {
        let st = self.inner.shared.state.lock();
        self.inner
            .shared
            .results_rx
            .try_iter()
            .filter(|b| !st.is_stale_page_request(&b.key.path, b.generation, b.crop_norm))
            .collect()
    }

    /// Non-blocking drain returning all failed async render requests `(key, error_message)` since
    /// the last call so callers can immediately clear in-flight tracking and surface errors.
    pub fn drain_failed(&self) -> Vec<(RenderKey, String)> {
        self.inner.shared.failed_rx.try_iter().collect()
    }

    /// Inspect document metadata, page count, page sizes, and XMP XML without loading page graphics.
    pub fn inspect_document(&self, path: &Path, hide_banners: bool) -> Result<DocumentMeta> {
        let (tx, rx) = crossbeam_channel::bounded(1);
        self.send_sync_rpc(SyncRpc::InspectDocument {
            path: path.to_path_buf(),
            hide_banners,
            reply: tx,
        })?;
        rx.recv().context("PDFium worker closed before replying to inspect_document")?
    }

    /// Extract characters, grouped words, graphical objects, full text, and URI links for one
    /// 1-indexed page.
    pub fn extract_page_data(
        &self,
        path: &Path,
        page: usize,
        hide_banners: bool,
    ) -> Result<RawPageData> {
        let (tx, rx) = crossbeam_channel::bounded(1);
        self.send_sync_rpc(SyncRpc::ExtractPageData {
            path: path.to_path_buf(),
            page,
            hide_banners,
            reply: tx,
        })?;
        rx.recv().context("PDFium worker closed before replying to extract_page_data")?
    }

    /// Extract document metadata and full `RawPageData` for every page in one marshalled pass.
    pub fn extract_all_pages_data(
        &self,
        path: &Path,
        hide_banners: bool,
    ) -> Result<(DocumentMeta, Vec<RawPageData>)> {
        let (tx, rx) = crossbeam_channel::bounded(1);
        self.send_sync_rpc(SyncRpc::ExtractAllPagesData {
            path: path.to_path_buf(),
            hide_banners,
            reply: tx,
        })?;
        rx.recv().context("PDFium worker closed before replying to extract_all_pages_data")?
    }

    /// Synchronously render a normalized top-left crop `[x0, y0, x1, y1]` of a 1-indexed page at
    /// `dpi` into tightly packed RGB8 bytes `(width, height, rgb)`.
    pub fn render_crop_rgb_sync(
        &self,
        path: &Path,
        page: usize,
        crop_norm: [f32; 4],
        dpi: f32,
        hide_banners: bool,
    ) -> Result<(u32, u32, Vec<u8>)> {
        let (tx, rx) = crossbeam_channel::bounded(1);
        self.send_sync_rpc(SyncRpc::RenderCropRgb {
            path: path.to_path_buf(),
            page,
            crop_norm,
            dpi,
            hide_banners,
            reply: tx,
        })?;
        rx.recv().context("PDFium worker closed before replying to render_crop_rgb_sync")?
    }

    /// Synchronously render a full 1-indexed page at `scale * dpr` into RGBA8 bytes
    /// `(width, height, rgba)`, with optional hue-preserving dark-mode inversion.
    pub fn render_page_rgba_sync(
        &self,
        path: &Path,
        page: usize,
        scale: f32,
        dpr: f32,
        hide_banners: bool,
        dark_invert: bool,
    ) -> Result<(u32, u32, Vec<u8>)> {
        let (tx, rx) = crossbeam_channel::bounded(1);
        self.send_sync_rpc(SyncRpc::RenderPageRgba {
            path: path.to_path_buf(),
            page,
            scale,
            dpr,
            hide_banners,
            dark_invert,
            reply: tx,
        })?;
        rx.recv().context("PDFium worker closed before replying to render_page_rgba_sync")?
    }

    fn send_sync_rpc(&self, rpc: SyncRpc) -> Result<()> {
        let mut st = self.inner.shared.state.lock();
        if st.shutdown {
            bail!("PdfEngine worker has shut down");
        }
        if rpc.is_heavy_bulk() {
            st.bulk_sync_rpcs.push_back(rpc);
        } else {
            st.fast_sync_rpcs.push_back(rpc);
        }
        self.inner.shared.cv.notify_one();
        Ok(())
    }
}

enum WorkerJob {
    FastSync(SyncRpc),
    BulkSync(SyncRpc),
    Async(RenderRequest),
}

enum UrgentJob {
    Shutdown,
    FastSync(SyncRpc),
    Async(RenderRequest),
}

fn worker_loop(pdfium: Pdfium, shared: Arc<WorkerShared>) {
    let mut doc_cache: LruCache<DocCacheKey, PdfDocument<'_>> =
        LruCache::new(NonZeroUsize::new(MAX_OPEN_DOCS).expect("non-zero doc cache"));

    loop {
        let job = {
            let mut st = shared.state.lock();
            loop {
                if st.shutdown {
                    return;
                }
                if let Some(job) = st.pop_next_job() {
                    break job;
                }
                shared.cv.wait(&mut st);
            }
        };

        match job {
            WorkerJob::FastSync(rpc) => run_fast_sync_rpc(&pdfium, &mut doc_cache, rpc),
            WorkerJob::BulkSync(rpc) => match rpc {
                SyncRpc::ExtractAllPagesData {
                    path,
                    hide_banners,
                    reply,
                } => {
                    let res = run_extract_all_pages_data(
                        &pdfium,
                        &mut doc_cache,
                        &shared,
                        &path,
                        hide_banners,
                    );
                    let _ = reply.send(res);
                }
                other => run_fast_sync_rpc(&pdfium, &mut doc_cache, other),
            },
            WorkerJob::Async(req) => run_async_render(&pdfium, &mut doc_cache, &shared, req),
        }
    }
}

fn run_fast_sync_rpc<'a>(
    pdfium: &'a Pdfium,
    doc_cache: &mut LruCache<DocCacheKey, PdfDocument<'a>>,
    rpc: SyncRpc,
) {
    match rpc {
        SyncRpc::InspectDocument {
            path,
            hide_banners,
            reply,
        } => {
            let res = get_or_open_doc(pdfium, doc_cache, &path, hide_banners)
                .and_then(|doc| build_document_meta(doc, &path));
            let _ = reply.send(res);
        }
        SyncRpc::ExtractPageData {
            path,
            page,
            hide_banners,
            reply,
        } => {
            let res = get_or_open_doc(pdfium, doc_cache, &path, hide_banners)
                .and_then(|doc| extract_single_page_data(doc, page));
            let _ = reply.send(res);
        }
        SyncRpc::RenderCropRgb {
            path,
            page,
            crop_norm,
            dpi,
            hide_banners,
            reply,
        } => {
            let res = get_or_open_doc(pdfium, doc_cache, &path, hide_banners)
                .and_then(|doc| render_crop_rgb_from_doc(doc, page, crop_norm, dpi));
            let _ = reply.send(res);
        }
        SyncRpc::RenderPageRgba {
            path,
            page,
            scale,
            dpr,
            hide_banners,
            dark_invert,
            reply,
        } => {
            let res = get_or_open_doc(pdfium, doc_cache, &path, hide_banners).and_then(|doc| {
                render_page_rgba_scale_from_doc(doc, page, scale, dpr, dark_invert)
            });
            let _ = reply.send(res);
        }
        SyncRpc::ExtractAllPagesData {
            path,
            hide_banners,
            reply,
        } => {
            let res = get_or_open_doc(pdfium, doc_cache, &path, hide_banners).and_then(|doc| {
                let meta = build_document_meta(doc, &path)?;
                let mut pages = Vec::with_capacity(meta.page_count);
                for p in 1..=meta.page_count {
                    pages.push(extract_single_page_data(doc, p)?);
                }
                Ok((meta, pages))
            });
            let _ = reply.send(res);
        }
    }
}

fn run_extract_all_pages_data<'a>(
    pdfium: &'a Pdfium,
    doc_cache: &mut LruCache<DocCacheKey, PdfDocument<'a>>,
    shared: &WorkerShared,
    path: &Path,
    hide_banners: bool,
) -> Result<(DocumentMeta, Vec<RawPageData>)> {
    const MAX_URGENT_PREEMPTS_PER_PAGE: usize = 16;

    let cache_key = make_doc_cache_key(path, hide_banners)?;
    let meta = {
        let doc = get_or_open_doc_with_key(pdfium, doc_cache, path, hide_banners, &cache_key)?;
        build_document_meta(doc, path)?
    };

    let mut pages = Vec::with_capacity(meta.page_count);
    for p in 1..=meta.page_count {
        // Yield between pages so newly opened tabs, zooms, scrolls, and figure crops
        // never stall behind a multi-page background text/object extraction pass.
        for _ in 0..MAX_URGENT_PREEMPTS_PER_PAGE {
            let urgent = shared.state.lock().pop_urgent_job();
            match urgent {
                Some(UrgentJob::Shutdown) => {
                    bail!("PdfEngine worker shutting down during extract_all_pages_data");
                }
                Some(UrgentJob::FastSync(rpc)) => run_fast_sync_rpc(pdfium, doc_cache, rpc),
                Some(UrgentJob::Async(req)) => run_async_render(pdfium, doc_cache, shared, req),
                None => break,
            }
        }

        let doc = get_or_open_doc_with_key(pdfium, doc_cache, path, hide_banners, &cache_key)?;
        pages.push(extract_single_page_data(doc, p)?);
    }

    Ok((meta, pages))
}

fn run_async_render<'a>(
    pdfium: &'a Pdfium,
    doc_cache: &mut LruCache<DocCacheKey, PdfDocument<'a>>,
    shared: &WorkerShared,
    req: RenderRequest,
) {
    // Re-check per-document generation before rasterizing (clearing `in_progress` if stale)
    {
        let mut st = shared.state.lock();
        let cur_gen = st
            .in_progress
            .as_ref()
            .map(|ip| ip.generation)
            .unwrap_or(req.generation);
        if st.is_stale_page_request(&req.key.path, cur_gen, req.crop_norm) {
            st.in_progress = None;
            return;
        }
    }

    let rendered =
        get_or_open_doc(pdfium, doc_cache, &req.key.path, req.key.hide_banners).and_then(|doc| {
            if let Some(crop) = req.crop_norm {
                render_crop_rgba_px_from_doc(
                    doc,
                    req.key.page,
                    crop,
                    req.key.width_px,
                    req.key.height_px,
                    req.key.dark_invert,
                )
            } else {
                render_page_rgba_px_from_doc(
                    doc,
                    req.key.page,
                    req.key.width_px,
                    req.key.height_px,
                    req.key.dark_invert,
                )
            }
        });

    let mut st = shared.state.lock();
    let (emit_job_id, emit_gen) = match st.in_progress.take() {
        Some(ip) => (ip.job_id, ip.generation),
        None => (req.job_id, req.generation),
    };

    match rendered {
        Ok((width, height, rgba)) => {
            if !st.is_stale_page_request(&req.key.path, emit_gen, req.crop_norm) {
                let _ = shared.results_tx.send(RenderedBitmap {
                    job_id: emit_job_id,
                    generation: emit_gen,
                    key: req.key,
                    crop_norm: req.crop_norm,
                    width,
                    height,
                    rgba,
                });
            }
        }
        Err(err) => {
            let err_msg = format!("{err:#}");
            tracing::warn!(
                "Async PDF render failed (path={}, page={}): {err_msg}",
                req.key.path.display(),
                req.key.page
            );
            let _ = shared.failed_tx.send((req.key, err_msg));
        }
    }
}

fn get_or_open_doc<'a, 'b>(
    pdfium: &'a Pdfium,
    cache: &'b mut LruCache<DocCacheKey, PdfDocument<'a>>,
    path: &Path,
    hide_banners: bool,
) -> Result<&'b PdfDocument<'a>> {
    let key = make_doc_cache_key(path, hide_banners)?;
    get_or_open_doc_with_key(pdfium, cache, path, hide_banners, &key)
}

fn get_or_open_doc_with_key<'a, 'b>(
    pdfium: &'a Pdfium,
    cache: &'b mut LruCache<DocCacheKey, PdfDocument<'a>>,
    path: &Path,
    hide_banners: bool,
    key: &DocCacheKey,
) -> Result<&'b PdfDocument<'a>> {
    if cache.contains(key) {
        return Ok(cache.get(key).expect("just checked contains"));
    }

    let doc = if hide_banners {
        if let Some(cleaned_arc) = preprint_banner::get_cleaned_pdf_bytes(path) {
            pdfium
                .load_pdf_from_reader(Cursor::new(SharedBytes(cleaned_arc)), None)
                .or_else(|_| pdfium.load_pdf_from_file(path, None))
                .with_context(|| format!("PDFium failed to load PDF: {}", path.display()))?
        } else {
            pdfium
                .load_pdf_from_file(path, None)
                .with_context(|| format!("PDFium failed to load PDF: {}", path.display()))?
        }
    } else {
        pdfium
            .load_pdf_from_file(path, None)
            .with_context(|| format!("PDFium failed to load PDF: {}", path.display()))?
    };

    cache.put(key.clone(), doc);
    Ok(cache.get(key).expect("just inserted"))
}

fn load_pdf_page<'b>(doc: &'b PdfDocument<'_>, page_1based: usize) -> Result<PdfPage<'b>> {
    let count = doc.pages().len() as usize;
    if page_1based == 0 || page_1based > count {
        bail!("Page {page_1based} out of range (document has {count} pages)");
    }
    let idx = (page_1based - 1) as PdfPageIndex;
    doc.pages()
        .get(idx)
        .map_err(|e| anyhow!("Failed to load page {page_1based}: {e}"))
}

fn render_page_rgba_px_from_doc(
    doc: &PdfDocument<'_>,
    page_1based: usize,
    width_px: u32,
    height_px: u32,
    dark_invert: bool,
) -> Result<(u32, u32, Vec<u8>)> {
    let page = load_pdf_page(doc, page_1based)?;
    let (cw, ch) = clamp_canvas_dims(width_px, height_px, MAX_CANVAS_PIXELS);

    let config = PdfRenderConfig::new()
        .set_fixed_size(cw as Pixels, ch as Pixels)
        .set_format(PdfBitmapFormat::BGRA)
        .set_reverse_byte_order(true)
        .set_clear_color(PdfColor::WHITE)
        .render_annotations(true);

    let bitmap = page
        .render_with_config(&config)
        .map_err(|e| anyhow!("PDFium render failed on page {page_1based}: {e}"))?;

    let out_w = bitmap.width() as u32;
    let out_h = bitmap.height() as u32;
    let mut rgba = bitmap.as_rgba_bytes();
    if dark_invert {
        invert_rgba_dark_mode(&mut rgba);
    }
    Ok((out_w, out_h, rgba))
}

fn render_page_rgba_scale_from_doc(
    doc: &PdfDocument<'_>,
    page_1based: usize,
    scale: f32,
    dpr: f32,
    dark_invert: bool,
) -> Result<(u32, u32, Vec<u8>)> {
    let page = load_pdf_page(doc, page_1based)?;
    let eff = (scale * dpr).max(0.1);
    let target_w = (page.width().value * eff).round().max(1.0) as u32;
    let target_h = (page.height().value * eff).round().max(1.0) as u32;
    let (cw, ch) = clamp_canvas_dims(target_w, target_h, MAX_CANVAS_PIXELS);

    let config = PdfRenderConfig::new()
        .set_fixed_size(cw as Pixels, ch as Pixels)
        .set_format(PdfBitmapFormat::BGRA)
        .set_reverse_byte_order(true)
        .set_clear_color(PdfColor::WHITE)
        .render_annotations(true);

    let bitmap = page
        .render_with_config(&config)
        .map_err(|e| anyhow!("PDFium render failed on page {page_1based}: {e}"))?;

    let out_w = bitmap.width() as u32;
    let out_h = bitmap.height() as u32;
    let mut rgba = bitmap.as_rgba_bytes();
    if dark_invert {
        invert_rgba_dark_mode(&mut rgba);
    }
    Ok((out_w, out_h, rgba))
}

/// Render a normalized top-left crop `[x0, y0, x1, y1]` directly into an `(out_w, out_h)` RGBA
/// buffer using PDFium negative origin offsets (avoids allocating a giant full-page bitmap).
fn render_crop_rgba_px_from_doc(
    doc: &PdfDocument<'_>,
    page_1based: usize,
    crop_norm: [f32; 4],
    target_w: u32,
    target_h: u32,
    dark_invert: bool,
) -> Result<(u32, u32, Vec<u8>)> {
    let page = load_pdf_page(doc, page_1based)?;
    let x0 = crop_norm[0].min(crop_norm[2]).clamp(0.0, 1.0);
    let y0 = crop_norm[1].min(crop_norm[3]).clamp(0.0, 1.0);
    let x1 = crop_norm[0].max(crop_norm[2]).clamp(0.0, 1.0);
    let y1 = crop_norm[1].max(crop_norm[3]).clamp(0.0, 1.0);

    let frac_w = (x1 - x0).max(1e-4) as f64;
    let frac_h = (y1 - y0).max(1e-4) as f64;

    let (out_w, out_h) = clamp_canvas_dims(target_w, target_h, MAX_CANVAS_PIXELS);
    let max_dim = (i32::MAX / 2) as f64;
    let full_w = ((out_w as f64) / frac_w)
        .round()
        .clamp(out_w as f64, max_dim) as Pixels;
    let full_h = ((out_h as f64) / frac_h)
        .round()
        .clamp(out_h as f64, max_dim) as Pixels;
    let off_x = ((x0 as f64) * (full_w as f64)).round().clamp(0.0, max_dim) as Pixels;
    let off_y = ((y0 as f64) * (full_h as f64)).round().clamp(0.0, max_dim) as Pixels;

    let mut rgba = vec![255u8; (out_w as usize) * (out_h as usize) * 4];
    {
        let mut bitmap = PdfBitmap::from_bytes(
            out_w as Pixels,
            out_h as Pixels,
            PdfBitmapFormat::BGRA,
            rgba.as_mut_slice(),
        )
        .map_err(|e| anyhow!("Failed to create crop PdfBitmap ({out_w}x{out_h}): {e}"))?;

        let config = PdfRenderConfig::new()
            .set_fixed_size(full_w, full_h)
            .set_origin(-off_x, -off_y)
            .set_format(PdfBitmapFormat::BGRA)
            .set_reverse_byte_order(true)
            .clear_before_rendering(false)
            .render_annotations(true);

        page.render_into_bitmap_with_config(&mut bitmap, &config)
            .map_err(|e| anyhow!("PDFium crop render failed on page {page_1based}: {e}"))?;
    }

    if dark_invert {
        invert_rgba_dark_mode(&mut rgba);
    }
    Ok((out_w, out_h, rgba))
}

fn render_crop_rgb_from_doc(
    doc: &PdfDocument<'_>,
    page_1based: usize,
    crop_norm: [f32; 4],
    dpi: f32,
) -> Result<(u32, u32, Vec<u8>)> {
    let page = load_pdf_page(doc, page_1based)?;
    let x0 = crop_norm[0].min(crop_norm[2]).clamp(0.0, 1.0);
    let y0 = crop_norm[1].min(crop_norm[3]).clamp(0.0, 1.0);
    let x1 = crop_norm[0].max(crop_norm[2]).clamp(0.0, 1.0);
    let y1 = crop_norm[1].max(crop_norm[3]).clamp(0.0, 1.0);

    let scale = dpi.max(18.0) / 72.0;
    let raw_w = ((x1 - x0) * page.width().value * scale).round().max(1.0) as u32;
    let raw_h = ((y1 - y0) * page.height().value * scale).round().max(1.0) as u32;
    drop(page);

    let (w, h, rgba) = render_crop_rgba_px_from_doc(doc, page_1based, crop_norm, raw_w, raw_h, false)?;
    let mut rgb = Vec::with_capacity((w as usize) * (h as usize) * 3);
    for px in rgba.chunks_exact(4) {
        rgb.push(px[0]);
        rgb.push(px[1]);
        rgb.push(px[2]);
    }
    Ok((w, h, rgb))
}

#[inline]
fn pdf_rect_to_norm(rect: PdfRect, page_w: f32, page_h: f32) -> [f32; 4] {
    let pw = page_w.max(1.0);
    let ph = page_h.max(1.0);
    let nx0 = (rect.left().value / pw).clamp(0.0, 1.0);
    let nx1 = (rect.right().value / pw).clamp(0.0, 1.0);
    let ny0 = (1.0 - rect.top().value / ph).clamp(0.0, 1.0);
    let ny1 = (1.0 - rect.bottom().value / ph).clamp(0.0, 1.0);
    [nx0.min(nx1), ny0.min(ny1), nx0.max(nx1), ny0.max(ny1)]
}

fn is_char_bold(ch: &PdfPageTextChar<'_>, font_name: &str) -> bool {
    if let Some(weight) = ch.font_weight() {
        let heavy = match weight {
            PdfFontWeight::Weight600
            | PdfFontWeight::Weight700Bold
            | PdfFontWeight::Weight800
            | PdfFontWeight::Weight900 => true,
            PdfFontWeight::Custom(w) => w >= 600,
            _ => false,
        };
        if heavy {
            return true;
        }
    }
    ch.font_is_bold_reenforced() || is_bold_font_name(font_name)
}

/// Normalize or filter raw PDFium Unicode characters before word assembly:
/// - Cell Press soft-hyphen STX (`\u{0002}`) -> ASCII hyphen `'-'` so downstream de-hyphenation joins wrapped words.
/// - Non-breaking space (`\u{00A0}`) -> ASCII space `' '`.
/// - Null, soft-hyphen (`\u{00AD}`), zero-width space, BOM, DEL, and non-whitespace ASCII control chars -> skipped.
#[inline]
pub(crate) fn sanitize_pdf_char(raw_ch: char) -> Option<char> {
    match raw_ch {
        '\u{0002}' => Some('-'),
        '\u{00A0}' => Some(' '),
        '\u{0000}' | '\u{00AD}' | '\u{200B}' | '\u{FEFF}' | '\u{007F}' => None,
        c if c < '\u{0020}' && !matches!(c, '\t' | '\r' | '\n') => None,
        other => Some(other),
    }
}

/// Maximum nesting depth when recursively decomposing `PdfPageObjectType::XObjectForm` containers.
const MAX_FORM_RECURSION_DEPTH: usize = 8;

/// Returns `true` if a paint color is visibly opaque (`alpha > 5`) and not near-white
/// (`!(r >= 245 && g >= 245 && b >= 245)`).
#[inline]
fn is_visible_paint_color(r: u8, g: u8, b: u8, a: u8) -> bool {
    a > 5 && !(r >= 245 && g >= 245 && b >= 245)
}

/// Returns `true` if a PDF path object has either a visible non-white fill or a visible
/// non-white stroke of positive width. Filters out invisible clip-only paths, transparent
/// paths (`alpha <= 5`), and solid white background rectangles.
fn is_path_visible(path: &PdfPagePathObject<'_>) -> bool {
    let fill_vis = path
        .fill_mode()
        .is_ok_and(|mode| mode != PdfPathFillMode::None)
        && path
            .fill_color()
            .is_ok_and(|c| is_visible_paint_color(c.red(), c.green(), c.blue(), c.alpha()));
    if fill_vis {
        return true;
    }

    path.is_stroked().unwrap_or(false)
        && path.stroke_width().is_ok_and(|w| w.value > 1e-4)
        && path
            .stroke_color()
            .is_ok_and(|c| is_visible_paint_color(c.red(), c.green(), c.blue(), c.alpha()))
}

/// Intersect two PDF-point rectangles. Returns `None` if disjoint, non-positive area,
/// or containing non-finite coordinates.
#[inline]
fn intersect_pdf_rects(a: PdfRect, b: PdfRect) -> Option<PdfRect> {
    let left = a.left().value.max(b.left().value);
    let right = a.right().value.min(b.right().value);
    let bottom = a.bottom().value.max(b.bottom().value);
    let top = a.top().value.min(b.top().value);
    if left.is_finite()
        && right.is_finite()
        && bottom.is_finite()
        && top.is_finite()
        && right > left
        && top > bottom
    {
        Some(PdfRect::new_from_values(bottom, left, top, right))
    } else {
        None
    }
}

/// Compose a child `XObjectForm`'s matrix (relative to its immediate parent) with the
/// accumulated `parent_ctm` (immediate parent -> page) using PDF's row-vector convention
/// (`p_page = (p_local * form_matrix) * parent_ctm`).
#[inline]
fn compose_form_ctm(form_matrix: PdfMatrix, parent_ctm: PdfMatrix) -> PdfMatrix {
    form_matrix.multiply(parent_ctm)
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum ObjectClip {
    /// Object has no effective clip path constraint.
    Unclipped,
    /// Object is constrained to this bounding rectangle in PDF page space.
    Rect(PdfRect),
    /// Clip path intersection is empty (object is completely clipped away).
    ClippedOut,
}

/// Combine an inherited parent Form clip rect with an object's own page-space clip state.
#[inline]
fn combine_clips(parent_clip: Option<PdfRect>, own_clip: ObjectClip) -> ObjectClip {
    match own_clip {
        ObjectClip::ClippedOut => ObjectClip::ClippedOut,
        ObjectClip::Unclipped => match parent_clip {
            Some(p) => ObjectClip::Rect(p),
            None => ObjectClip::Unclipped,
        },
        ObjectClip::Rect(r) => match parent_clip {
            None => ObjectClip::Rect(r),
            Some(p) => match intersect_pdf_rects(p, r) {
                Some(inter) => ObjectClip::Rect(inter),
                None => ObjectClip::ClippedOut,
            },
        },
    }
}

/// Compute the conservative page-space bounding box of an object's PDF clip path.
///
/// In PDFium, a `PdfClipPath` contains the stack of successive `W`/`W*` clip paths in the
/// object's immediate parent coordinate space (also including any enclosing Form `/BBox` clip):
/// - Within each path `p`, its vertices/Bezier control points are transformed by `parent_ctm`
///   and unioned into `p`'s axis-aligned page-space bbox.
/// - Across multiple paths in the stack, the effective clip region is their intersection.
fn object_clip_rect_in_page_space(obj: &PdfPageObject<'_>, parent_ctm: PdfMatrix) -> ObjectClip {
    let Some(clip_path) = obj.get_clip_path() else {
        return ObjectClip::Unclipped;
    };
    if clip_path.is_empty() {
        return ObjectClip::Unclipped;
    }

    let mut acc: Option<PdfRect> = None;
    for path in clip_path.iter() {
        if path.is_empty() {
            continue;
        }
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        let mut has_pt = false;

        for seg in path.iter() {
            let (sx, sy) = seg.point();
            let (px, py) = parent_ctm.apply_to_points(sx, sy);
            let (x, y) = (px.value, py.value);
            if x.is_finite() && y.is_finite() {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
                has_pt = true;
            }
        }

        if !has_pt {
            continue;
        }
        if max_x <= min_x || max_y <= min_y {
            return ObjectClip::ClippedOut;
        }
        let path_rect = PdfRect::new_from_values(min_y, min_x, max_y, max_x);
        acc = match acc {
            None => Some(path_rect),
            Some(prev) => match intersect_pdf_rects(prev, path_rect) {
                Some(inter) => Some(inter),
                None => return ObjectClip::ClippedOut,
            },
        };
    }

    match acc {
        Some(r) => ObjectClip::Rect(r),
        None => ObjectClip::Unclipped,
    }
}

/// Transform a leaf object's bounds into page space via `parent_ctm`, intersect with its
/// own clip path and any inherited Form clip rect, normalize to `[0..=1]` top-left coordinates,
/// and append to `out` if non-degenerate.
fn emit_clipped_object(
    obj: &PdfPageObject<'_>,
    kind: PdfObjectKind,
    parent_ctm: PdfMatrix,
    parent_clip: Option<PdfRect>,
    page_w: f32,
    page_h: f32,
    out: &mut Vec<PdfObjectBox>,
) {
    let Ok(bounds) = obj.bounds() else {
        return;
    };
    let mut rect = bounds.transform(parent_ctm).to_rect();
    if !rect.left().value.is_finite()
        || !rect.right().value.is_finite()
        || !rect.bottom().value.is_finite()
        || !rect.top().value.is_finite()
    {
        return;
    }

    let own_clip = object_clip_rect_in_page_space(obj, parent_ctm);
    let effective_clip = match combine_clips(parent_clip, own_clip) {
        ObjectClip::ClippedOut => return,
        ObjectClip::Unclipped => None,
        ObjectClip::Rect(r) => Some(r),
    };

    if let Some(clip_rect) = effective_clip {
        let Some(clipped) = intersect_pdf_rects(rect, clip_rect) else {
            return;
        };
        rect = clipped;
    }

    let bbox = pdf_rect_to_norm(rect, page_w, page_h);
    if (bbox[2] - bbox[0]) > 1e-5 && (bbox[3] - bbox[1]) > 1e-5 {
        out.push(PdfObjectBox { kind, bbox });
    }
}

/// Recursively extract visible graphical objects from a PDF page object tree.
///
/// - `XObjectForm`: never emitted as an opaque `PdfObjectKind::Form`; its matrix is composed
///   into `parent_ctm`, its clip path is intersected into `parent_clip`, and its children are
///   traversed recursively up to `MAX_FORM_RECURSION_DEPTH`.
/// - `Text`: skipped (already extracted by `page.text()`).
/// - `Image`: transformed, clipped, normalized, emitted as `PdfObjectKind::Image`.
/// - `Shading`: transformed, clipped, normalized, emitted as `PdfObjectKind::Path`.
/// - `Path`: filtered by `is_path_visible`, then transformed, clipped, normalized, and emitted
///   as `PdfObjectKind::Path`.
fn collect_page_objects(
    obj: &PdfPageObject<'_>,
    parent_ctm: PdfMatrix,
    parent_clip: Option<PdfRect>,
    depth: usize,
    page_w: f32,
    page_h: f32,
    out: &mut Vec<PdfObjectBox>,
) {
    if depth > MAX_FORM_RECURSION_DEPTH {
        return;
    }

    match obj.object_type() {
        PdfPageObjectType::XObjectForm => {
            if depth == MAX_FORM_RECURSION_DEPTH {
                return;
            }
            let Some(form) = obj.as_x_object_form_object() else {
                return;
            };
            let own_clip = object_clip_rect_in_page_space(obj, parent_ctm);
            let child_clip = match combine_clips(parent_clip, own_clip) {
                ObjectClip::ClippedOut => return,
                ObjectClip::Unclipped => None,
                ObjectClip::Rect(r) => Some(r),
            };
            let form_matrix = obj.matrix().unwrap_or(PdfMatrix::IDENTITY);
            let child_ctm = compose_form_ctm(form_matrix, parent_ctm);

            for i in 0..form.len() {
                if let Ok(child) = form.get(i) {
                    collect_page_objects(
                        &child,
                        child_ctm,
                        child_clip,
                        depth + 1,
                        page_w,
                        page_h,
                        out,
                    );
                }
            }
        }
        PdfPageObjectType::Text => {}
        PdfPageObjectType::Image => {
            emit_clipped_object(
                obj,
                PdfObjectKind::Image,
                parent_ctm,
                parent_clip,
                page_w,
                page_h,
                out,
            );
        }
        PdfPageObjectType::Shading => {
            emit_clipped_object(
                obj,
                PdfObjectKind::Path,
                parent_ctm,
                parent_clip,
                page_w,
                page_h,
                out,
            );
        }
        PdfPageObjectType::Path => {
            let Some(path) = obj.as_path_object() else {
                return;
            };
            if !is_path_visible(path) {
                return;
            }
            emit_clipped_object(
                obj,
                PdfObjectKind::Path,
                parent_ctm,
                parent_clip,
                page_w,
                page_h,
                out,
            );
        }
        PdfPageObjectType::Unsupported => {}
    }
}

fn extract_single_page_data(doc: &PdfDocument<'_>, page_1based: usize) -> Result<RawPageData> {
    let page = load_pdf_page(doc, page_1based)?;
    let page_w = page.width().value.max(1.0);
    let page_h = page.height().value.max(1.0);

    // 1. Extract characters with font styling & ligature expansion
    let mut chars: Vec<PageChar> = Vec::new();
    if let Ok(text_page) = page.text() {
        let text_chars = text_page.chars();
        chars.reserve(text_chars.len());
        for tc in text_chars.iter() {
            let Some(raw_ch) = tc.unicode_char() else {
                continue;
            };
            let Some(ch) = sanitize_pdf_char(raw_ch) else {
                continue;
            };

            let bbox = if ch == '\r' || ch == '\n' {
                [0.0, 0.0, 0.0, 0.0]
            } else {
                tc.loose_bounds()
                    .ok()
                    .filter(|r| r.width().value > 0.0 && r.height().value > 0.0)
                    .or_else(|| tc.tight_bounds().ok())
                    .map(|r| pdf_rect_to_norm(r, page_w, page_h))
                    .unwrap_or([0.0, 0.0, 0.0, 0.0])
            };

            let font_size = tc.scaled_font_size().value.abs();
            let font_size = if font_size > 0.5 && font_size.is_finite() {
                font_size
            } else {
                tc.unscaled_font_size().value.abs().max(1.0)
            };
            let font_name = tc.font_name();
            let is_bold = is_char_bold(&tc, &font_name);
            let is_italic = tc.font_is_italic() || is_italic_font_name(&font_name);

            if let Some(expanded) = expand_ligature(ch) {
                let count = expanded.len() as f32;
                let dx = (bbox[2] - bbox[0]) / count;
                for (k, ech) in expanded.chars().enumerate() {
                    let sub_bbox = [
                        bbox[0] + (k as f32) * dx,
                        bbox[1],
                        bbox[0] + ((k + 1) as f32) * dx,
                        bbox[3],
                    ];
                    chars.push(PageChar {
                        ch: ech,
                        bbox: sub_bbox,
                        font_size,
                        font_name: font_name.clone(),
                        is_bold,
                        is_italic,
                    });
                }
            } else {
                chars.push(PageChar {
                    ch,
                    bbox,
                    font_size,
                    font_name,
                    is_bold,
                    is_italic,
                });
            }
        }
    }

    let (words, full_text) = build_words_and_full_text(&chars, page_w);

    // 2. Extract visible graphical page objects (Image, visible Path, Shading; recursively unpacking XObjectForm)
    let mut objects: Vec<PdfObjectBox> = Vec::new();
    for obj in page.objects().iter() {
        collect_page_objects(
            &obj,
            PdfMatrix::IDENTITY,
            None,
            0,
            page_w,
            page_h,
            &mut objects,
        );
    }

    // 3. Extract clickable URI links
    let mut links: Vec<(String, [f32; 4])> = Vec::new();
    for link in page.links().iter() {
        if let Some(PdfAction::Uri(uri_action)) = link.action() {
            if let (Ok(uri), Ok(rect)) = (uri_action.uri(), link.rect()) {
                if !uri.is_empty() {
                    links.push((uri, pdf_rect_to_norm(rect, page_w, page_h)));
                }
            }
        }
    }

    Ok(RawPageData {
        page: page_1based,
        width: page_w,
        height: page_h,
        chars,
        words,
        objects,
        full_text,
        links,
    })
}

/// Fast extraction of raw XMP XML metadata packet from a PDF file.
///
/// Per ISO 16684-1 / PDF 1.7 §14.3.2, XMP streams are required to be stored uncompressed,
/// so scanning raw bytes for `<x:xmpmeta` ... `</x:xmpmeta>` succeeds in < 1 ms without parsing
/// the full object graph. Falls back to `lopdf` `/Catalog /Metadata` if compressed.
fn extract_xmp_xml(path: &Path) -> String {
    let Ok(bytes) = std::fs::read(path) else {
        return String::new();
    };
    const START_TAG: &[u8] = b"<x:xmpmeta";
    const END_TAG: &[u8] = b"</x:xmpmeta>";

    if let Some(s) = bytes.windows(START_TAG.len()).position(|w| w == START_TAG) {
        if let Some(rel_e) = bytes[s..]
            .windows(END_TAG.len())
            .position(|w| w == END_TAG)
        {
            let end = s + rel_e + END_TAG.len();
            if end - s <= 512 * 1024 {
                return String::from_utf8_lossy(&bytes[s..end]).into_owned();
            }
        }
    }

    // Fallback for rare PDFs with compressed `/Catalog /Metadata` stream (skip huge files to keep
    // `inspect_document` ultra-responsive if no uncompressed XMP packet exists).
    if bytes.len() <= 8 * 1024 * 1024 {
        if let Ok(doc) = LopdfDocument::load_mem(&bytes) {
            if let Ok(cat) = doc.catalog() {
                if let Ok(meta_ref) = cat.get(b"Metadata").and_then(|o| o.as_reference()) {
                    if let Ok(lopdf::Object::Stream(stream)) = doc.get_object(meta_ref) {
                        if let Ok(plain) = stream.get_plain_content() {
                            return String::from_utf8_lossy(&plain).into_owned();
                        }
                    }
                }
            }
        }
    }

    String::new()
}

fn build_document_meta(doc: &PdfDocument<'_>, path: &Path) -> Result<DocumentMeta> {
    let pages = doc.pages();
    let page_count = pages.len() as usize;
    let rects = pages
        .page_sizes()
        .map_err(|e| anyhow!("Failed to read PDF page sizes: {e}"))?;

    let page_sizes: Vec<PageSize> = rects
        .into_iter()
        .enumerate()
        .map(|(i, r)| PageSize {
            page: i + 1,
            width: r.width().value,
            height: r.height().value,
        })
        .collect();

    let meta = doc.metadata();
    let get_tag = |tag: PdfDocumentMetadataTagType| -> String {
        meta.get(tag)
            .map(|t| t.value().trim().to_string())
            .unwrap_or_default()
    };

    Ok(DocumentMeta {
        page_count,
        page_sizes,
        title: get_tag(PdfDocumentMetadataTagType::Title),
        author: get_tag(PdfDocumentMetadataTagType::Author),
        subject: get_tag(PdfDocumentMetadataTagType::Subject),
        keywords: get_tag(PdfDocumentMetadataTagType::Keywords),
        xmp_xml: extract_xmp_xml(path),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_key(path: &str, page: usize) -> RenderKey {
        RenderKey {
            path: PathBuf::from(path),
            page,
            width_px: 400,
            height_px: 560,
            hide_banners: false,
            dark_invert: false,
        }
    }

    fn make_req(
        job_id: u64,
        generation: u64,
        priority: RenderPriority,
        path: &str,
        page: usize,
        crop_norm: Option<[f32; 4]>,
    ) -> RenderRequest {
        RenderRequest {
            job_id,
            generation,
            priority,
            key: make_key(path, page),
            crop_norm,
        }
    }

    #[test]
    fn test_invert_rgba_dark_mode_preserves_hue_and_maps_white_to_slate() {
        let mut px = vec![
            255, 255, 255, 255, // Pure white -> #121826 (18, 24, 38)
            0, 0, 0, 255,       // Pure black -> crisp light text
            255, 0, 0, 200,     // Pure red   -> stays vivid red, alpha preserved
            0, 0, 180, 255,     // Dark blue  -> brighter blue (B > R == G)
        ];
        invert_rgba_dark_mode(&mut px);

        assert_eq!(&px[0..4], &[18, 24, 38, 255]);
        assert!(px[4] > 225 && px[5] > 225 && px[6] > 225 && px[7] == 255);
        // Red stays strongly red-dominant with alpha 200 preserved
        assert!(px[8] > 200 && px[9] < 40 && px[10] < 50 && px[11] == 200);
        // Dark blue becomes brighter blue while remaining blue-dominant
        assert!(px[14] > 220 && px[14] > px[12] + 100 && px[12] < 110);
    }

    #[test]
    fn test_cancel_doc_generation_below_isolated_per_document() {
        let mut st = QueueState::new();
        let doc_a = Path::new("doc_a.pdf");

        // Enqueue initial page requests for Doc A and Doc B
        assert!(st.enqueue_render(make_req(1, 1, RenderPriority::Visible, "doc_a.pdf", 1, None)));
        assert!(st.enqueue_render(make_req(2, 1, RenderPriority::Visible, "doc_b.pdf", 1, None)));

        // Zooming Doc A to gen=5 prunes Doc A gen<5 only; Doc B gen=1 stays queued
        st.cancel_doc_generation_below(doc_a, 5);
        assert_eq!(st.async_renders.len(), 1);
        assert_eq!(st.async_renders[0].req.key.path, Path::new("doc_b.pdf"));

        // Further stale Doc A requests are dropped, while Doc A gen=5 is accepted
        assert!(!st.enqueue_render(make_req(3, 4, RenderPriority::Visible, "doc_a.pdf", 2, None)));
        assert!(st.enqueue_render(make_req(4, 5, RenderPriority::Visible, "doc_a.pdf", 2, None)));

        // Newly opened Doc B requests at gen=1 and gen=2 MUST NOT be dropped!
        assert!(st.enqueue_render(make_req(5, 1, RenderPriority::Visible, "doc_b.pdf", 2, None)));
        assert!(st.enqueue_render(make_req(6, 2, RenderPriority::Visible, "doc_b.pdf", 3, None)));

        // Figure crops (crop_norm.is_some()) are fixed-DPI and never dropped by page-zoom bumps
        assert!(st.enqueue_render(make_req(
            7,
            2,
            RenderPriority::Crop,
            "doc_a.pdf",
            1,
            Some([0.1, 0.1, 0.8, 0.5]),
        )));

        // Resetting Doc A floor (e.g. tab closed & reopened) allows gen=1 again
        st.reset_doc_generation(doc_a);
        assert!(st.enqueue_render(make_req(8, 1, RenderPriority::Visible, "doc_a.pdf", 3, None)));
    }

    #[test]
    fn test_legacy_cancel_generation_below_does_not_set_global_floor() {
        let mut st = QueueState::new();
        assert!(st.enqueue_render(make_req(1, 1, RenderPriority::Visible, "doc_a.pdf", 1, None)));
        assert!(st.enqueue_render(make_req(2, 2, RenderPriority::Visible, "doc_a.pdf", 2, None)));
        assert!(st.enqueue_render(make_req(3, 5, RenderPriority::Visible, "doc_a.pdf", 3, None)));

        // Prunes queued renders below 5 without installing a global floor
        st.cancel_generation_below(5);
        assert_eq!(st.async_renders.len(), 1);
        assert_eq!(st.async_renders[0].req.job_id, 3);

        // Subsequent requests from a newly opened tab at gen=1 and gen=2 succeed
        assert!(st.enqueue_render(make_req(4, 1, RenderPriority::Visible, "doc_b.pdf", 1, None)));
        assert!(st.enqueue_render(make_req(5, 2, RenderPriority::Visible, "doc_b.pdf", 2, None)));
        assert_eq!(st.async_renders.len(), 3);
    }

    #[test]
    fn test_in_progress_deduplication_prevents_duplicate_queuing() {
        let mut st = QueueState::new();
        assert!(st.enqueue_render(make_req(
            10,
            1,
            RenderPriority::Visible,
            "paper.pdf",
            1,
            None
        )));

        // Worker pops page 1 -> now tracked as in_progress
        let job = st.pop_next_job().expect("expected job");
        assert!(matches!(job, WorkerJob::Async(ref r) if r.job_id == 10));
        assert!(st.async_renders.is_empty());
        assert!(st.in_progress.is_some());

        // Re-requesting the exact same visible page while worker is rasterizing does NOT queue a dup
        assert!(!st.enqueue_render(make_req(
            11,
            1,
            RenderPriority::Visible,
            "paper.pdf",
            1,
            None
        )));
        assert!(st.async_renders.is_empty());

        // A higher generation for the exact same pixel key promotes in_progress without re-queuing
        assert!(!st.enqueue_render(make_req(
            12,
            2,
            RenderPriority::Visible,
            "paper.pdf",
            1,
            None
        )));
        assert!(st.async_renders.is_empty());
        assert_eq!(st.in_progress.as_ref().unwrap().generation, 2);
        assert_eq!(st.in_progress.as_ref().unwrap().job_id, 12);

        // A different page OR a crop on the same page IS queued normally
        assert!(st.enqueue_render(make_req(
            13,
            2,
            RenderPriority::Visible,
            "paper.pdf",
            2,
            None
        )));
        assert!(st.enqueue_render(make_req(
            14,
            2,
            RenderPriority::Crop,
            "paper.pdf",
            1,
            Some([0.1, 0.1, 0.5, 0.5]),
        )));
        assert_eq!(st.async_renders.len(), 2);

        // Clear page 1 in_progress, pop page 2, then pop crop 1 and test crop dedup vs distinct crop
        st.in_progress = None;
        let _ = st.pop_next_job(); // page 2 (Visible)
        st.in_progress = None;
        let crop_job = st.pop_next_job().expect("expected crop job");
        assert!(matches!(crop_job, WorkerJob::Async(ref r) if r.job_id == 14));
        assert!(!st.enqueue_render(make_req(
            15,
            2,
            RenderPriority::Crop,
            "paper.pdf",
            1,
            Some([0.1, 0.1, 0.5, 0.5]),
        )));
        assert!(st.enqueue_render(make_req(
            16,
            2,
            RenderPriority::Crop,
            "paper.pdf",
            1,
            Some([0.5, 0.5, 0.9, 0.9]),
        )));
        assert_eq!(st.async_renders.len(), 1);
    }

    #[test]
    fn test_visible_and_crop_preempt_extract_all_pages_data_in_queue() {
        let mut st = QueueState::new();
        let (tx_bulk, _rx_bulk) = crossbeam_channel::bounded(1);
        let (tx_fast, _rx_fast) = crossbeam_channel::bounded(1);

        st.bulk_sync_rpcs.push_back(SyncRpc::ExtractAllPagesData {
            path: PathBuf::from("big.pdf"),
            hide_banners: false,
            reply: tx_bulk,
        });
        st.enqueue_render(make_req(1, 1, RenderPriority::Prefetch, "big.pdf", 4, None));
        st.enqueue_render(make_req(
            2,
            1,
            RenderPriority::Crop,
            "big.pdf",
            1,
            Some([0.1, 0.1, 0.5, 0.5]),
        ));
        st.enqueue_render(make_req(3, 1, RenderPriority::Visible, "big.pdf", 1, None));
        st.fast_sync_rpcs.push_back(SyncRpc::InspectDocument {
            path: PathBuf::from("tab2.pdf"),
            hide_banners: false,
            reply: tx_fast,
        });

        // 1. FastSync (InspectDocument) runs first
        assert!(matches!(
            st.pop_next_job(),
            Some(WorkerJob::FastSync(SyncRpc::InspectDocument { .. }))
        ));
        // 2. Visible page runs ahead of ExtractAllPagesData
        assert!(matches!(
            st.pop_next_job(),
            Some(WorkerJob::Async(r)) if r.job_id == 3 && r.priority == RenderPriority::Visible
        ));
        st.in_progress = None;
        // 3. Crop runs ahead of ExtractAllPagesData
        assert!(matches!(
            st.pop_next_job(),
            Some(WorkerJob::Async(r)) if r.job_id == 2 && r.priority == RenderPriority::Crop
        ));
        st.in_progress = None;
        // 4. Bulk ExtractAllPagesData runs before speculative Prefetch
        assert!(matches!(
            st.pop_next_job(),
            Some(WorkerJob::BulkSync(SyncRpc::ExtractAllPagesData { .. }))
        ));
        // 5. Prefetch runs last
        assert!(matches!(
            st.pop_next_job(),
            Some(WorkerJob::Async(r)) if r.job_id == 1 && r.priority == RenderPriority::Prefetch
        ));
    }

    #[test]
    fn test_sanitize_pdf_char_cell_press_soft_hyphen_and_controls() {
        assert_eq!(sanitize_pdf_char('\u{0002}'), Some('-'));
        assert_eq!(sanitize_pdf_char('\u{00A0}'), Some(' '));
        for skipped in ['\u{0000}', '\u{0001}', '\u{0003}', '\u{0007}', '\u{001F}', '\u{007F}', '\u{00AD}', '\u{200B}', '\u{FEFF}'] {
            assert_eq!(sanitize_pdf_char(skipped), None, "expected {skipped:?} to be skipped");
        }
        for kept in ['\t', '\r', '\n', 'A', '-', '–'] {
            assert_eq!(sanitize_pdf_char(kept), Some(kept));
        }
    }

    #[test]
    fn test_is_visible_paint_color_boundaries() {
        // Opaque dark & colored paints are visible
        assert!(is_visible_paint_color(0, 0, 0, 255));
        assert!(is_visible_paint_color(255, 0, 0, 255));
        assert!(is_visible_paint_color(244, 245, 245, 255));
        assert!(is_visible_paint_color(245, 244, 255, 255));
        assert!(is_visible_paint_color(245, 245, 244, 255));
        assert!(is_visible_paint_color(100, 100, 100, 6));

        // Near-white (all channels >= 245) is filtered out
        assert!(!is_visible_paint_color(245, 245, 245, 255));
        assert!(!is_visible_paint_color(255, 255, 255, 255));
        assert!(!is_visible_paint_color(250, 248, 246, 200));

        // Transparent / near-transparent (alpha <= 5) is filtered out
        assert!(!is_visible_paint_color(0, 0, 0, 0));
        assert!(!is_visible_paint_color(0, 0, 0, 5));
        assert!(!is_visible_paint_color(255, 0, 0, 3));
    }

    #[test]
    fn test_intersect_pdf_rects_and_combine_clips() {
        let a = PdfRect::new_from_values(10.0, 20.0, 100.0, 200.0);
        let b = PdfRect::new_from_values(50.0, 80.0, 150.0, 180.0);
        let inter = intersect_pdf_rects(a, b).expect("overlapping rects");
        assert_eq!(inter.left().value, 80.0);
        assert_eq!(inter.bottom().value, 50.0);
        assert_eq!(inter.right().value, 180.0);
        assert_eq!(inter.top().value, 100.0);

        // Touching edge (zero area) -> None
        let touching = PdfRect::new_from_values(100.0, 20.0, 200.0, 200.0);
        assert!(intersect_pdf_rects(a, touching).is_none());

        // Disjoint -> None
        let disjoint = PdfRect::new_from_values(200.0, 300.0, 250.0, 350.0);
        assert!(intersect_pdf_rects(a, disjoint).is_none());

        // Non-finite -> None
        let nan_rect = PdfRect::new_from_values(f32::NAN, 0.0, 10.0, 10.0);
        assert!(intersect_pdf_rects(a, nan_rect).is_none());

        // combine_clips matrix
        assert_eq!(combine_clips(None, ObjectClip::Unclipped), ObjectClip::Unclipped);
        assert_eq!(combine_clips(Some(a), ObjectClip::Unclipped), ObjectClip::Rect(a));
        assert_eq!(combine_clips(None, ObjectClip::Rect(b)), ObjectClip::Rect(b));
        assert_eq!(combine_clips(Some(a), ObjectClip::Rect(b)), ObjectClip::Rect(inter));
        assert_eq!(combine_clips(Some(a), ObjectClip::Rect(disjoint)), ObjectClip::ClippedOut);
        assert_eq!(combine_clips(Some(a), ObjectClip::ClippedOut), ObjectClip::ClippedOut);
    }

    #[test]
    fn test_compose_form_ctm_row_vector_order() {
        // Inner form translates by (+10, +20); outer form scales by (2, 3) and translates (+100, +50).
        // Applying inner first then outer to (5, 4):
        //   inner: (15, 24)
        //   outer: (2*15 + 100, 3*24 + 50) = (130, 122).
        let inner = PdfMatrix::new(1.0, 0.0, 0.0, 1.0, 10.0, 20.0);
        let outer = PdfMatrix::new(2.0, 0.0, 0.0, 3.0, 100.0, 50.0);
        let composed = compose_form_ctm(inner, outer);

        let p = (PdfPoints::new(5.0), PdfPoints::new(4.0));
        let (ix, iy) = inner.apply_to_points(p.0, p.1);
        let (expected_x, expected_y) = outer.apply_to_points(ix, iy);
        let (got_x, got_y) = composed.apply_to_points(p.0, p.1);

        assert!((got_x.value - 130.0).abs() < 1e-4);
        assert!((got_y.value - 122.0).abs() < 1e-4);
        assert!((got_x.value - expected_x.value).abs() < 1e-4);
        assert!((got_y.value - expected_y.value).abs() < 1e-4);

        // Also test 90-degree CCW rotation inside a non-uniformly scaled outer Form
        let rot90 = PdfMatrix::new(0.0, 1.0, -1.0, 0.0, 12.0, -4.0);
        let composed2 = compose_form_ctm(rot90, outer);
        let (rx, ry) = rot90.apply_to_points(p.0, p.1);
        let (ex2, ey2) = outer.apply_to_points(rx, ry);
        let (gx2, gy2) = composed2.apply_to_points(p.0, p.1);
        assert!((gx2.value - ex2.value).abs() < 1e-4);
        assert!((gy2.value - ey2.value).abs() < 1e-4);
    }

    #[test]
    fn test_extract_objects_nested_forms_clips_visibility_and_shading() {
        use lopdf::{Dictionary, Document, Object, Stream};

        let Ok(pdfium) = bind_pdfium(None) else {
            return;
        };
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();

        let font_id = doc.add_object(Dictionary::from_iter(vec![
            ("Type", Object::Name(b"Font".to_vec())),
            ("Subtype", Object::Name(b"Type1".to_vec())),
            ("BaseFont", Object::Name(b"Helvetica".to_vec())),
        ]));
        let gs_transp_id = doc.add_object(Dictionary::from_iter(vec![
            ("Type", Object::Name(b"ExtGState".to_vec())),
            ("ca", Object::Real(0.01)), // alpha ~= 2 <= 5 -> invisible
            ("CA", Object::Real(0.01)),
        ]));
        let sh_func_id = doc.add_object(Dictionary::from_iter(vec![
            ("FunctionType", Object::Integer(2)),
            ("Domain", Object::Array(vec![Object::Real(0.0), Object::Real(1.0)])),
            ("C0", Object::Array(vec![Object::Real(1.0), Object::Real(0.0), Object::Real(0.0)])),
            ("C1", Object::Array(vec![Object::Real(0.0), Object::Real(0.0), Object::Real(1.0)])),
            ("N", Object::Real(1.0)),
        ]));
        let shading_id = doc.add_object(Dictionary::from_iter(vec![
            ("ShadingType", Object::Integer(2)),
            ("ColorSpace", Object::Name(b"DeviceRGB".to_vec())),
            (
                "Coords",
                Object::Array(vec![
                    Object::Real(400.0),
                    Object::Real(500.0),
                    Object::Real(500.0),
                    Object::Real(500.0),
                ]),
            ),
            ("Function", Object::Reference(sh_func_id)),
            ("Extend", Object::Array(vec![Object::Boolean(true), Object::Boolean(true)])),
        ]));

        // Inner form Fm2: /BBox [0 0 15 8], /Matrix [1 0 0 1 5 7], contains red rect (0,0,20,10)
        // After /Matrix: rect=(5,7)..(25,17), clipped by /BBox=(5,7)..(20,15).
        let fm2_id = doc.add_object(Stream::new(
            Dictionary::from_iter(vec![
                ("Type", Object::Name(b"XObject".to_vec())),
                ("Subtype", Object::Name(b"Form".to_vec())),
                (
                    "BBox",
                    Object::Array(vec![
                        Object::Integer(0),
                        Object::Integer(0),
                        Object::Integer(15),
                        Object::Integer(8),
                    ]),
                ),
                (
                    "Matrix",
                    Object::Array(vec![
                        Object::Integer(1),
                        Object::Integer(0),
                        Object::Integer(0),
                        Object::Integer(1),
                        Object::Integer(5),
                        Object::Integer(7),
                    ]),
                ),
            ]),
            b"q 1 0 0 rg 0 0 20 10 re f Q\n".to_vec(),
        ));

        // Outer form Fm1: /Matrix [0.5 0 0 0.5 10 20]
        // - Child 0: blue rect (0,0,40,40) -> in Fm1 post-/Matrix: (10,20)..(30,40) -> page (120,110)..(160,170)
        //   Clipped by page double-clip (130..170, 120..170) ∩ (125..155, 115..155) = (130..155, 120..155)
        //   -> final page rect: (130..155, 120..155)
        // - Child 1: white background rect (0,0,100,100) -> MUST be filtered out!
        // - Child 2: Fm2 invoked under [1 0 0 1 30 40] -> post-Fm1-/Matrix mat [0.5 0 0 0.5 25 40]
        //   Under page CTM [2 0 0 3 100 50]: combined CTM = [1 0 0 1.5 150 170]
        //   Fm2 clipped rect (5..20, 7..15) -> page (155..170, 180.5..192.5), OUTSIDE page clip (130..155, 120..155) -> clipped out!
        let fm1_id = doc.add_object(Stream::new(
            Dictionary::from_iter(vec![
                ("Type", Object::Name(b"XObject".to_vec())),
                ("Subtype", Object::Name(b"Form".to_vec())),
                (
                    "BBox",
                    Object::Array(vec![
                        Object::Integer(0),
                        Object::Integer(0),
                        Object::Integer(200),
                        Object::Integer(200),
                    ]),
                ),
                (
                    "Matrix",
                    Object::Array(vec![
                        Object::Real(0.5),
                        Object::Integer(0),
                        Object::Integer(0),
                        Object::Real(0.5),
                        Object::Integer(10),
                        Object::Integer(20),
                    ]),
                ),
                (
                    "Resources",
                    Object::Dictionary(Dictionary::from_iter(vec![(
                        "XObject",
                        Object::Dictionary(Dictionary::from_iter(vec![(
                            "Fm2",
                            Object::Reference(fm2_id),
                        )])),
                    )])),
                ),
            ]),
            b"q 0 0 1 rg 0 0 40 40 re f Q\nq 1 1 1 rg 0 0 100 100 re f Q\nq 1 0 0 1 30 40 cm /Fm2 Do Q\n".to_vec(),
        ));

        // Text-only Form spanning full page: MUST produce 0 graphical objects!
        let text_form_id = doc.add_object(Stream::new(
            Dictionary::from_iter(vec![
                ("Type", Object::Name(b"XObject".to_vec())),
                ("Subtype", Object::Name(b"Form".to_vec())),
                (
                    "BBox",
                    Object::Array(vec![
                        Object::Integer(0),
                        Object::Integer(0),
                        Object::Integer(600),
                        Object::Integer(800),
                    ]),
                ),
                (
                    "Resources",
                    Object::Dictionary(Dictionary::from_iter(vec![(
                        "Font",
                        Object::Dictionary(Dictionary::from_iter(vec![(
                            "F1",
                            Object::Reference(font_id),
                        )])),
                    )])),
                ),
            ]),
            b"BT /F1 12 Tf 40 760 Td (Header) Tj 0 -720 Td (Footer) Tj ET\n".to_vec(),
        ));

        // Page content (600 x 800):
        // 1) Text-only Form -> 0 objs
        // 2) Double-clipped transformed Fm1 -> 1 obj: blue rect clipped to (130..155, 120..155)
        // 3) Unclipped transformed Fm2 directly at CTM [2 0 0 2 200 200]:
        //    Fm2 clipped rect (5..20, 7..15) -> page (210..240, 214..230) -> 1 obj!
        // 4) Invisible clip-only path (n) -> 0 objs
        // 5) Near-white filled rect (0.97 0.97 0.97 rg, RGB 247) -> 0 objs
        // 6) Transparent filled rect (GS1 ca=0.01) -> 0 objs
        // 7) White-filled rect WITH black stroke (1 w) at (300, 300, 60, 40) -> 1 obj!
        // 8) Clipped axial shading at (400, 500, 100, 80) -> 1 obj!
        let content_stream = concat!(
            "q /TextForm Do Q\n",
            "q 130 120 40 50 re W n 125 115 30 40 re W n 2 0 0 3 100 50 cm /Fm1 Do Q\n",
            "q 2 0 0 2 200 200 cm /Fm2 Do Q\n",
            "q 10 10 500 500 re n Q\n",
            "q 0.97 0.97 0.97 rg 0 0 600 800 re f Q\n",
            "q /GS1 gs 1 0 0 rg 50 50 100 100 re f Q\n",
            "q 1 1 1 rg 0 0 0 RG 1 w 300 300 60 40 re B Q\n",
            "q 400 500 100 80 re W n /Sh1 sh Q\n",
        );
        let content_id = doc.add_object(Stream::new(
            Dictionary::new(),
            content_stream.as_bytes().to_vec(),
        ));
        let resources_id = doc.add_object(Dictionary::from_iter(vec![
            (
                "XObject",
                Object::Dictionary(Dictionary::from_iter(vec![
                    ("Fm1", Object::Reference(fm1_id)),
                    ("Fm2", Object::Reference(fm2_id)),
                    ("TextForm", Object::Reference(text_form_id)),
                ])),
            ),
            (
                "ExtGState",
                Object::Dictionary(Dictionary::from_iter(vec![(
                    "GS1",
                    Object::Reference(gs_transp_id),
                )])),
            ),
            (
                "Shading",
                Object::Dictionary(Dictionary::from_iter(vec![(
                    "Sh1",
                    Object::Reference(shading_id),
                )])),
            ),
        ]));

        let page_id = doc.add_object(Dictionary::from_iter(vec![
            ("Type", Object::Name(b"Page".to_vec())),
            ("Parent", Object::Reference(pages_id)),
            (
                "MediaBox",
                Object::Array(vec![
                    Object::Integer(0),
                    Object::Integer(0),
                    Object::Integer(600),
                    Object::Integer(800),
                ]),
            ),
            ("Resources", Object::Reference(resources_id)),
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
        doc.trailer.set("Root", Object::Reference(catalog_id));
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).expect("save synthetic pdf");

        let pdoc = pdfium
            .load_pdf_from_byte_vec(bytes, None)
            .expect("load synthetic pdf");
        let raw = extract_single_page_data(&pdoc, 1).expect("extract synthetic page");

        // Never emit PdfObjectKind::Form
        assert!(
            raw.objects.iter().all(|o| o.kind != PdfObjectKind::Form),
            "must never emit opaque Form boxes: {:?}",
            raw.objects
        );
        assert_eq!(
            raw.objects.len(),
            4,
            "expected exactly 4 visible graphical objects (clipped Fm1 blue rect, BBox-clipped Fm2 red rect, black-stroked white rect, clipped shading), got: {:?}",
            raw.objects
        );

        let approx = |a: [f32; 4], b: [f32; 4], tol: f32| {
            (a[0] - b[0]).abs() < tol
                && (a[1] - b[1]).abs() < tol
                && (a[2] - b[2]).abs() < tol
                && (a[3] - b[3]).abs() < tol
        };

        // 1. Clipped Fm1 blue rect: page (130..155, 120..155) on 600x800
        let exp_fm1_blue = [130.0 / 600.0, 1.0 - 155.0 / 800.0, 155.0 / 600.0, 1.0 - 120.0 / 800.0];
        assert!(
            raw.objects.iter().any(|o| o.kind == PdfObjectKind::Path && approx(o.bbox, exp_fm1_blue, 2e-3)),
            "missing clipped Fm1 blue rect {exp_fm1_blue:?} in {:?}",
            raw.objects
        );

        // 2. BBox-clipped Fm2 red rect: page (210..240, 214..230) on 600x800
        let exp_fm2_red = [210.0 / 600.0, 1.0 - 230.0 / 800.0, 240.0 / 600.0, 1.0 - 214.0 / 800.0];
        assert!(
            raw.objects.iter().any(|o| o.kind == PdfObjectKind::Path && approx(o.bbox, exp_fm2_red, 2e-3)),
            "missing BBox-clipped Fm2 red rect {exp_fm2_red:?} in {:?}",
            raw.objects
        );

        // 3. White-filled, black-stroked rect: ~(300..360, 300..340) (stroke inflates by ~0.5pt)
        let exp_stroked = [300.0 / 600.0, 1.0 - 340.0 / 800.0, 360.0 / 600.0, 1.0 - 300.0 / 800.0];
        assert!(
            raw.objects.iter().any(|o| o.kind == PdfObjectKind::Path && approx(o.bbox, exp_stroked, 3e-3)),
            "missing black-stroked white rect {exp_stroked:?} in {:?}",
            raw.objects
        );

        // 4. Clipped axial shading: page (400..500, 500..580) on 600x800
        let exp_shading = [400.0 / 600.0, 1.0 - 580.0 / 800.0, 500.0 / 600.0, 1.0 - 500.0 / 800.0];
        assert!(
            raw.objects.iter().any(|o| o.kind == PdfObjectKind::Path && approx(o.bbox, exp_shading, 2e-3)),
            "missing clipped shading {exp_shading:?} in {:?}",
            raw.objects
        );
    }

    #[test]
    fn test_real_pdfs_graphical_object_extraction_accuracy() {
        // Strictly read-only empirical verification against local scientific PDFs (skipped in CI/fresh clones).
        let Some(pdf_dir) = std::env::var_os("ITERLIT_TEST_PDFS_DIR").map(PathBuf::from) else {
            return;
        };
        if !pdf_dir.exists() {
            return;
        }
        let Ok(pdfium) = bind_pdfium(None) else {
            return;
        };

        // 1. Wagner_2020: text-only full-page Form [0.074, 0.025, 0.928, 0.975] MUST be gone,
        //    and Shading objects on p3 (179 shadings) MUST be extracted.
        let wagner = pdf_dir.join("Wagner_2020_Lineage_tracing_meets_single_cell_omics.pdf");
        if wagner.exists() {
            let doc = pdfium.load_pdf_from_file(&wagner, None).expect("load Wagner_2020");
            let p2 = extract_single_page_data(&doc, 2).expect("extract Wagner p2");
            assert!(p2.objects.iter().all(|o| o.kind != PdfObjectKind::Form));
            assert!(
                p2.objects.iter().all(|o| (o.bbox[3] - o.bbox[1]) < 0.50),
                "giant full-page text Form should be gone on Wagner p2, got: {:?}",
                p2.objects
            );
            let p3 = extract_single_page_data(&doc, 3).expect("extract Wagner p3");
            assert!(p3.objects.iter().all(|o| o.kind != PdfObjectKind::Form));
            assert!(
                p3.objects.len() > 350,
                "expected paths + 179 shadings on Wagner p3, got {}",
                p3.objects.len()
            );
            assert!(
                p3.objects.iter().all(|o| !((o.bbox[2] - o.bbox[0]) > 0.80 && (o.bbox[3] - o.bbox[1]) > 0.80)),
                "no full-page Form/background rect should remain on Wagner p3"
            );
            println!(
                "Wagner_2020 verified: p2 objs={}, p3 objs={} (0 Forms)",
                p2.objects.len(),
                p3.objects.len()
            );
        }

        // 2. Wang_2026 p4: figure XObjectForm has non-identity matrix (5.76x, 7.14x, +90, +115.1),
        //    clip [0.151, 0.253, 0.848, 0.863], white bg path [0.122, 0.238, 0.862, 0.935],
        //    and unclipped image spill [0.122, 0.238, 0.862, 0.935].
        let wang = pdf_dir.join("Wang_2026_High_Fidelity_Long_term_Whole_embryo_Lineage.pdf");
        if wang.exists() {
            let doc = pdfium.load_pdf_from_file(&wang, None).expect("load Wang_2026");
            let p4 = extract_single_page_data(&doc, 4).expect("extract Wang p4");
            assert!(p4.objects.iter().all(|o| o.kind != PdfObjectKind::Form));
            let img_count = p4.objects.iter().filter(|o| o.kind == PdfObjectKind::Image).count();
            let path_count = p4.objects.iter().filter(|o| o.kind == PdfObjectKind::Path).count();
            assert!(img_count >= 50, "expected >=50 unpacked figure images on Wang p4, got {img_count}");
            assert!(path_count >= 150, "expected >=150 unpacked visible paths on Wang p4, got {path_count}");
            // Every extracted object from the figure Form MUST respect the Form clip [0.151..0.848, 0.252..0.864]
            // (no unclipped spill down to y=0.935 or left to x=0.122, and no untransformed cluster at bottom-left!)
            for o in &p4.objects {
                assert!(
                    o.bbox[0] >= 0.149 && o.bbox[2] <= 0.850 && o.bbox[1] >= 0.250 && o.bbox[3] <= 0.866,
                    "Wang p4 object escaped Form clip or used wrong CTM: {:?} {:?}",
                    o.kind,
                    o.bbox
                );
            }
            println!(
                "Wang_2026 p4 verified: imgs={img_count}, paths={path_count} (0 Forms, all clipped inside [0.151..0.848, 0.253..0.863])"
            );
        }

        // 3. Rodriguez_Fraticelli_2018 p2 & p3: 0 Forms, white paths filtered out, shadings & images preserved
        let rodriguez =
            pdf_dir.join("Rodriguez_Fraticelli_2018_Clonal_analysis_of_lineage_fate_in_native.pdf");
        if rodriguez.exists() {
            let doc = pdfium
                .load_pdf_from_file(&rodriguez, None)
                .expect("load Rodriguez_2018");
            let p2 = extract_single_page_data(&doc, 2).expect("extract Rodriguez p2");
            let p3 = extract_single_page_data(&doc, 3).expect("extract Rodriguez p3");
            assert!(p2.objects.iter().all(|o| o.kind != PdfObjectKind::Form));
            assert!(p3.objects.iter().all(|o| o.kind != PdfObjectKind::Form));
            assert!(p2.objects.iter().filter(|o| o.kind == PdfObjectKind::Image).count() >= 4);
            assert!(p3.objects.iter().filter(|o| o.kind == PdfObjectKind::Image).count() >= 40);
            // Verify no full-page border/background object exists
            for (pn, page) in [(2, &p2), (3, &p3)] {
                assert!(
                    page.objects.iter().all(|o| !((o.bbox[2] - o.bbox[0]) > 0.90 && (o.bbox[3] - o.bbox[1]) > 0.85)),
                    "unexpected full-page object on Rodriguez p{pn}"
                );
            }
            println!(
                "Rodriguez_2018 verified: p2 objs={} (imgs={}), p3 objs={} (imgs={}) (0 Forms)",
                p2.objects.len(),
                p2.objects.iter().filter(|o| o.kind == PdfObjectKind::Image).count(),
                p3.objects.len(),
                p3.objects.iter().filter(|o| o.kind == PdfObjectKind::Image).count(),
            );
        }
    }
}
