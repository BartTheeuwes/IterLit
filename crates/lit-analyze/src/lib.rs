//! Pure-Rust scientific PDF analysis engine for LitReader:
//! text layout, acronyms, bibliography citations, figure/caption discovery,
//! bidirectional figure/panel reference linking, OpenAlex citation graph,
//! native ONNX Runtime PP-OCRv4 & YOLO panel segmentation, physical-letter
//! panel verification, optional OpenAI Vision closed-loop refinement, and
//! progressive analysis pipeline.

pub mod acronyms;
pub mod citation_graph;
pub mod citations;
pub mod figures;
pub mod neural_panels;
pub mod ocr;
pub mod panel_verifier;
pub mod pipeline;
pub mod references;
pub mod text_layout;
pub mod vlm_optional;

pub use neural_panels::{
    LabelCandidate, NeuralModels, SubpanelProposal, attach_labels_to_proposals,
    clear_neural_models_cache, compute_reading_ranks, detect_vector_labels, get_neural_models,
    letterbox_640, linear_sum_assignment, merge_subview_proposals, parse_single_panel_token,
    partition_panels_xycut, run_yolo_onnx, segment_figure_offline, segment_figure_panels_neural,
    select_best_label_set, trim_deep_nested_overlaps,
};
pub use ocr::{
    NoopOcrEngine, OcrDetection, PanelOcrEngine, PpOcrOrtEngine, clear_ocr_cache, ensure_ort_env,
    find_ort_dylib, load_default_ocr, ort_intra_threads,
};
pub use panel_verifier::{
    PhysicalLetter, VerificationReport, adjust_panel_header_bars, expand_clipped_panel_edges,
    extract_physical_letters, trim_nested_panel_boxes, verify_panels,
};
pub use pipeline::{
    AnalyzeOptions, analyze_pdf_progressive, attach_supplements_to_analysis,
    raw_page_to_input_page, resegment_single_figure,
};
pub use vlm_optional::{
    DEFAULT_OPENAI_VISION_MODEL, VlmRefineMeta, add_internal_grid, draw_critique_overlay,
    encode_png_b64, refine_figure_panels_with_openai, refine_panels_closed_loop,
};

pub fn crate_ready() -> bool {
    true
}
