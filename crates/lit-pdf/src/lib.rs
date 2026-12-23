//! Pure-Rust PDF rendering, text/object extraction, preprint banner stripping,
//! and annotated PDF import/export for IterLit.

pub mod annot_export;
pub mod annot_import;
pub mod preprint_banner;
pub mod renderer;
pub mod text;

pub use annot_export::export_annotated_pdf_bytes;
pub use annot_import::{extract_embedded_pdf_annotations, import_embedded_annotations_into_db};
pub use preprint_banner::{get_cleaned_pdf_bytes, strip_preprint_banners_in_memory};
pub use renderer::{
    MAX_CANVAS_PIXELS, PdfEngine, RenderKey, RenderPriority, RenderRequest, RenderedBitmap,
    bind_pdfium, invert_rgba_dark_mode,
};
pub use text::{
    DocumentMeta, PageChar, PageWord, PdfObjectBox, PdfObjectKind, RawPageData,
    merge_selection_rects, search_in_pages, select_text_between,
};

pub fn crate_ready() -> bool {
    true
}

#[cfg(test)]
mod integration_tests {
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    use lit_core::models::{AnnotationItem, FigureData, PanelData, default_highlight_labels};
    use lopdf::{Dictionary, Document, Object, Stream, StringFormat};

    use super::*;

    fn workspace_pdfs_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("pdfs")
    }

    fn workspace_bin_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("bin")
    }

    /// Build a minimal valid PDF in memory containing a bioRxiv banner `BT ... ET` block,
    /// body text `BT ... ET` block, a top-margin bioRxiv DOI link, and a body link.
    fn build_synthetic_biorxiv_pdf() -> Vec<u8> {
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let font_id = doc.add_object(Dictionary::from_iter(vec![
            ("Type", Object::Name(b"Font".to_vec())),
            ("Subtype", Object::Name(b"Type1".to_vec())),
            ("BaseFont", Object::Name(b"Helvetica".to_vec())),
        ]));
        let resources_id = doc.add_object(Dictionary::from_iter(vec![(
            "Font",
            Object::Dictionary(Dictionary::from_iter(vec![(
                "F1",
                Object::Reference(font_id),
            )])),
        )]));

        let stream_data = concat!(
            "BT /F1 12 Tf 72 600 Td (Abstract: Single-cell genomics of mouse embryos.) Tj ET\n",
            "BT /F1 8 Tf 40 765 Td (bioRxiv preprint doi: https://doi.org/10.1101/2025.01.01.999999; \\\n",
            "this version posted Jan 1, 2025. The copyright holder for this preprint (which was not certified by peer review) ",
            "is the author/funder, who has granted bioRxiv a license to display the preprint in perpetuity.) Tj ET\n"
        );
        let content_id = doc.add_object(Stream::new(
            Dictionary::new(),
            stream_data.as_bytes().to_vec(),
        ));

        // Top-margin bioRxiv DOI link (y=758..775 on 792pt page => top_y = (792-775)/792 = 2.1% < 8%)
        let top_action = Dictionary::from_iter(vec![
            ("S", Object::Name(b"URI".to_vec())),
            (
                "URI",
                Object::String(
                    b"https://doi.org/10.1101/2025.01.01.999999".to_vec(),
                    StringFormat::Literal,
                ),
            ),
        ]);
        let top_link_id = doc.add_object(Dictionary::from_iter(vec![
            ("Type", Object::Name(b"Annot".to_vec())),
            ("Subtype", Object::Name(b"Link".to_vec())),
            (
                "Rect",
                Object::Array(vec![
                    Object::Real(40.0),
                    Object::Real(758.0),
                    Object::Real(320.0),
                    Object::Real(775.0),
                ]),
            ),
            ("A", Object::Dictionary(top_action)),
        ]));

        // Body link (y=400..420 => top_y = 47% >= 8%, MUST be preserved!)
        let body_action = Dictionary::from_iter(vec![
            ("S", Object::Name(b"URI".to_vec())),
            (
                "URI",
                Object::String(
                    b"https://doi.org/10.1101/body-reference".to_vec(),
                    StringFormat::Literal,
                ),
            ),
        ]);
        let body_link_id = doc.add_object(Dictionary::from_iter(vec![
            ("Type", Object::Name(b"Annot".to_vec())),
            ("Subtype", Object::Name(b"Link".to_vec())),
            (
                "Rect",
                Object::Array(vec![
                    Object::Real(72.0),
                    Object::Real(400.0),
                    Object::Real(250.0),
                    Object::Real(420.0),
                ]),
            ),
            ("A", Object::Dictionary(body_action)),
        ]));

        let page_id = doc.add_object(Dictionary::from_iter(vec![
            ("Type", Object::Name(b"Page".to_vec())),
            ("Parent", Object::Reference(pages_id)),
            (
                "MediaBox",
                Object::Array(vec![
                    Object::Integer(0),
                    Object::Integer(0),
                    Object::Integer(612),
                    Object::Integer(792),
                ]),
            ),
            ("Resources", Object::Reference(resources_id)),
            ("Contents", Object::Reference(content_id)),
            (
                "Annots",
                Object::Array(vec![
                    Object::Reference(top_link_id),
                    Object::Reference(body_link_id),
                ]),
            ),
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

        let mut buf = Vec::new();
        doc.save_to(&mut buf).expect("save synthetic PDF");
        buf
    }

    #[test]
    fn test_render_cao_2019_page_1_sync_and_async() {
        let pdf_path = workspace_pdfs_dir()
            .join("Cao_2019_The_single_cell_transcriptional_landscape_of.pdf");
        if !pdf_path.exists() {
            return;
        }

        let Ok(engine) = PdfEngine::new(Some(&workspace_bin_dir())) else {
            return;
        };
        let meta = engine
            .inspect_document(&pdf_path, false)
            .expect("inspect Cao_2019");
        assert!(meta.page_count >= 10, "expected multi-page Nature paper");
        assert_eq!(meta.page_sizes.len(), meta.page_count);
        assert!(meta.page_sizes[0].width > 400.0 && meta.page_sizes[0].height > 500.0);

        // Synchronous page render + timing
        let t0 = Instant::now();
        let (w, h, rgba) = engine
            .render_page_rgba_sync(&pdf_path, 1, 1.5, 1.0, false, false)
            .expect("render page 1");
        let elapsed = t0.elapsed();
        println!("Cao_2019 page 1 rendered ({w}x{h}) in {elapsed:?}");

        assert!(w > 500 && h > 700, "unexpected dimensions {w}x{h}");
        assert_eq!(rgba.len(), (w as usize) * (h as usize) * 4);
        assert!((w as u64) * (h as u64) <= MAX_CANVAS_PIXELS as u64);

        // Verify non-blank (has dark ink pixels, not all pure white)
        let non_white = rgba
            .chunks_exact(4)
            .filter(|px| px[0] < 245 || px[1] < 245 || px[2] < 245)
            .count();
        assert!(non_white > 5_000, "rendered page appears blank ({non_white} non-white px)");

        // Test dark-mode inversion render
        let (dw, dh, drgba) = engine
            .render_page_rgba_sync(&pdf_path, 1, 1.0, 1.0, false, true)
            .expect("dark-mode render page 1");
        assert!(dw > 300 && dh > 400);
        // Corner margin pixel should map near soft dark #121826 (18, 24, 38)
        assert_eq!(&drgba[0..3], &[18, 24, 38]);

        // Test crop RGB render (used by lit-analyze / Inspector)
        let (cw, ch, crgb) = engine
            .render_crop_rgb_sync(&pdf_path, 1, [0.05, 0.05, 0.95, 0.35], 150.0, false)
            .expect("render crop rgb");
        assert!(cw > 200 && ch > 100);
        assert_eq!(crgb.len(), (cw as usize) * (ch as usize) * 3);

        // Test async preemptive queue (Visible before Prefetch, stale generation dropped per-doc)
        engine.cancel_doc_generation_below(&pdf_path, 2);
        engine.request_render(RenderRequest {
            job_id: 1,
            generation: 1, // stale, must be ignored
            priority: RenderPriority::Visible,
            key: RenderKey {
                path: pdf_path.clone(),
                page: 2,
                width_px: 300,
                height_px: 400,
                hide_banners: false,
                dark_invert: false,
            },
            crop_norm: None,
        });
        engine.request_render(RenderRequest {
            job_id: 2,
            generation: 2,
            priority: RenderPriority::Prefetch,
            key: RenderKey {
                path: pdf_path.clone(),
                page: 3,
                width_px: 300,
                height_px: 400,
                hide_banners: false,
                dark_invert: false,
            },
            crop_norm: None,
        });
        engine.request_render(RenderRequest {
            job_id: 3,
            generation: 2,
            priority: RenderPriority::Visible,
            key: RenderKey {
                path: pdf_path.clone(),
                page: 1,
                width_px: 300,
                height_px: 400,
                hide_banners: false,
                dark_invert: false,
            },
            crop_norm: None,
        });

        let deadline = Instant::now() + Duration::from_secs(10);
        let mut received = Vec::new();
        while received.len() < 2 && Instant::now() < deadline {
            received.extend(engine.poll_rendered());
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(received.len(), 2, "stale gen=1 must be dropped, 2 valid jobs rendered");
        assert!(received.iter().all(|b| b.generation == 2));
        assert!(received.iter().any(|b| b.job_id == 3 && b.width == 300 && b.height == 400));

        // Test async crop request (RenderPriority::Crop)
        engine.request_render(RenderRequest {
            job_id: 4,
            generation: 2,
            priority: RenderPriority::Crop,
            key: RenderKey {
                path: pdf_path.clone(),
                page: 1,
                width_px: 240,
                height_px: 120,
                hide_banners: false,
                dark_invert: false,
            },
            crop_norm: Some([0.05, 0.05, 0.95, 0.30]),
        });
        let crop_deadline = Instant::now() + Duration::from_secs(10);
        let mut crop_got = Vec::new();
        while crop_got.is_empty() && Instant::now() < crop_deadline {
            crop_got.extend(engine.poll_rendered());
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(crop_got.len(), 1);
        assert_eq!(crop_got[0].job_id, 4);
        assert_eq!(crop_got[0].width, 240);
        assert_eq!(crop_got[0].height, 120);
        assert_eq!(crop_got[0].rgba.len(), 240 * 120 * 4);
    }

    #[test]
    fn test_extract_text_select_and_search_real_pdf() {
        let pdf_path = workspace_pdfs_dir()
            .join("Cao_2019_The_single_cell_transcriptional_landscape_of.pdf");
        if !pdf_path.exists() {
            return;
        }
        let Ok(engine) = PdfEngine::new(Some(&workspace_bin_dir())) else {
            return;
        };

        let page1 = engine
            .extract_page_data(&pdf_path, 1, false)
            .expect("extract page 1");
        assert!(page1.chars.len() > 500, "expected rich char extraction");
        assert!(page1.words.len() > 80, "expected grouped words");
        assert!(
            page1.full_text.to_lowercase().contains("organogenesis")
                || page1.full_text.to_lowercase().contains("transcriptional"),
            "expected paper title/abstract text, got: {}",
            &page1.full_text[..page1.full_text.len().min(300)]
        );

        // Verify exact `char_x` invariant on every word
        for w in &page1.words {
            assert_eq!(
                w.char_x.len(),
                w.text.chars().count() + 1,
                "char_x length mismatch for word {:?}",
                w.text
            );
        }

        // Test `search_in_pages` on a known phrase in Cao 2019 page 1
        let matches = search_in_pages(&[page1.clone()], "transcriptional");
        assert!(!matches.is_empty(), "expected search matches for 'transcriptional'");
        let first_hit = &matches[0];
        assert_eq!(first_hit.page, 1);
        assert!(first_hit.rect[2] > first_hit.rect[0] && first_hit.rect[3] > first_hit.rect[1]);
        assert!(first_hit.snippet.to_lowercase().contains("transcriptional"));

        // Test `select_text_between` across two words on page 1
        let w_a = &page1.words[2];
        let w_b = &page1.words[6];
        let start_pt = [0.5 * (w_a.bbox[0] + w_a.bbox[2]), 0.5 * (w_a.bbox[1] + w_a.bbox[3])];
        let end_pt = [0.5 * (w_b.bbox[0] + w_b.bbox[2]), 0.5 * (w_b.bbox[1] + w_b.bbox[3])];
        let (selected, rects) =
            select_text_between(&page1, start_pt, end_pt).expect("expected text selection");
        assert!(!selected.is_empty());
        assert!(!rects.is_empty());
        for r in &rects {
            assert!(r[0] >= 0.0 && r[2] <= 1.0 && r[2] > r[0]);
            assert!(r[1] >= 0.0 && r[3] <= 1.0 && r[3] > r[1]);
        }

        // Test `extract_all_pages_data` on a multi-page Nature supplement PDF
        let supp_pdf = workspace_pdfs_dir()
            .join("Cao_2019_The_single_cell_transcriptional_landscape_of_supp1.pdf");
        let (supp_meta, supp_pages) = engine
            .extract_all_pages_data(&supp_pdf, false)
            .expect("extract_all_pages_data");
        assert!(supp_meta.page_count >= 1);
        assert_eq!(supp_pages.len(), supp_meta.page_count);
        assert_eq!(supp_pages[0].page, 1);
    }

    #[test]
    fn test_preprint_banner_synthetic_real_biorxiv_and_fast_nature_rejection() {
        preprint_banner::clear_cache();

        // 1. Synthetic bioRxiv PDF: banner & top link removed, body text & body link preserved!
        let synth = build_synthetic_biorxiv_pdf();
        let cleaned = strip_preprint_banners_in_memory(&synth)
            .expect("synthetic bioRxiv PDF must be cleaned");

        let Ok(engine) = PdfEngine::new(Some(&workspace_bin_dir())) else {
            return;
        };
        let tmp_dir = std::env::temp_dir();
        let tmp_cleaned = tmp_dir.join("lit_pdf_test_cleaned_synth.pdf");
        std::fs::write(&tmp_cleaned, &cleaned).expect("write temp cleaned PDF");
        let cleaned_page = engine
            .extract_page_data(&tmp_cleaned, 1, false)
            .expect("PDFium must read cleaned PDF cleanly");
        let _ = std::fs::remove_file(&tmp_cleaned);

        assert!(
            cleaned_page.full_text.contains("Single-cell genomics"),
            "body text must be preserved"
        );
        assert!(
            !cleaned_page
                .full_text
                .to_lowercase()
                .contains("not certified by peer review"),
            "banner text must be stripped"
        );
        assert_eq!(
            cleaned_page.links.len(),
            1,
            "top-margin bioRxiv link must be stripped while body link stays"
        );
        assert!(cleaned_page.links[0].0.contains("body-reference"));

        // 2. Real bioRxiv PDF check among candidate preprints in `pdfs/`
        let preprint_candidates = [
            "Harland_2025_A_spatiotemporal_atlas_of_mouse_gastrulation.pdf",
            "Jones_2024_Spatiotemporal_lineage_tracing_reveals_the.pdf",
            "Linneberg_Agerholm_2026_Clonal_memory_in_human_embryonic_stem_cells.pdf",
        ];
        if !preprint_candidates
            .iter()
            .any(|f| workspace_pdfs_dir().join(f).exists())
        {
            return;
        }
        let mut found_real_biorxiv = false;
        for fname in preprint_candidates {
            let p = workspace_pdfs_dir().join(fname);
            if !p.exists() {
                continue;
            }
            if let Some(cleaned_real) = get_cleaned_pdf_bytes(&p) {
                println!(
                    "Stripped bioRxiv banner from {fname} ({} bytes)",
                    cleaned_real.len()
                );
                found_real_biorxiv = true;
                // Verify PDFium reads cleaned bytes cleanly & banner text is gone on page 1
                let page_with_banner = engine.extract_page_data(&p, 1, false).expect("raw p1");
                let page_no_banner = engine.extract_page_data(&p, 1, true).expect("clean p1");
                assert!(page_with_banner
                    .full_text
                    .to_lowercase()
                    .contains("not certified by peer review"));
                assert!(!page_no_banner
                    .full_text
                    .to_lowercase()
                    .contains("not certified by peer review"));
                assert!(page_no_banner.words.len() > 20, "body content must remain intact");
                break;
            }
        }
        assert!(
            found_real_biorxiv,
            "expected at least one bioRxiv preprint in pdfs/ to be stripped"
        );

        // 3. Non-bioRxiv Nature PDF must return None quickly (< 15 ms!)
        let nature_supp_pdf = workspace_pdfs_dir()
            .join("Cao_2019_The_single_cell_transcriptional_landscape_of_supp1.pdf");
        assert!(nature_supp_pdf.exists());
        // Pre-warm OS file cache (avoid cold Windows Defender disk scan skewing pure-Rust timing)
        let raw_nature_supp = std::fs::read(&nature_supp_pdf).expect("read nature pdf");
        let t0 = Instant::now();
        let res_mem = strip_preprint_banners_in_memory(&raw_nature_supp);
        let mem_elapsed = t0.elapsed();
        println!("Non-bioRxiv Nature PDF in-memory 2-page rejection took {mem_elapsed:?}");
        assert!(res_mem.is_none(), "Nature PDF must not be modified");
        assert!(
            mem_elapsed < Duration::from_millis(15),
            "Non-bioRxiv Nature PDF check exceeded 15ms: {mem_elapsed:?}"
        );

        let t_file = Instant::now();
        let res_file = get_cleaned_pdf_bytes(&nature_supp_pdf);
        let file_elapsed = t_file.elapsed();
        println!("Non-bioRxiv Nature PDF get_cleaned_pdf_bytes took {file_elapsed:?}");
        assert!(res_file.is_none(), "Nature PDF must not be modified");
        assert!(
            file_elapsed < Duration::from_millis(15),
            "Non-bioRxiv Nature PDF get_cleaned_pdf_bytes exceeded 15ms: {file_elapsed:?}"
        );

        // Also verify full Nature article PDF (Cao_2019 27.5 MB & Spanjaard_2018 1.09 MB) return None
        let spanjaard_pdf = workspace_pdfs_dir()
            .join("Spanjaard_2018_Simultaneous_lineage_tracing_and_cell_type.pdf");
        assert!(get_cleaned_pdf_bytes(&spanjaard_pdf).is_none());

        // Cached negative hit must be instantaneous (< 1 ms)
        let t1 = Instant::now();
        assert!(get_cleaned_pdf_bytes(&nature_supp_pdf).is_none());
        assert!(t1.elapsed() < Duration::from_millis(2));
    }

    #[test]
    fn test_export_annotated_pdf_bytes_readable_by_pdf_engine() {
        let pdf_path = workspace_pdfs_dir()
            .join("Spanjaard_2018_Simultaneous_lineage_tracing_and_cell_type.pdf");
        if !pdf_path.exists() {
            return;
        }

        let annotations = vec![
            AnnotationItem {
                id: "ann_1".into(),
                paper_id: "p1".into(),
                ann_type: "highlight".into(),
                page: 1,
                color: "yellow".into(),
                rects: vec![[0.10, 0.20, 0.45, 0.22], [0.10, 0.225, 0.35, 0.245]],
                selected_text: "Simultaneous lineage tracing".into(),
                comment: "Key methodological advance".into(),
                ..Default::default()
            },
            AnnotationItem {
                id: "ann_2".into(),
                paper_id: "p1".into(),
                ann_type: "note".into(),
                page: 1,
                color: "blue".into(),
                rects: vec![[0.52, 0.30, 0.85, 0.32]],
                selected_text: "CRISPR barcode".into(),
                comment: "Text-anchored note".into(),
                ..Default::default()
            },
            AnnotationItem {
                id: "ann_3".into(),
                paper_id: "p1".into(),
                ann_type: "note".into(),
                page: 1,
                color: "pink".into(),
                rects: vec![[0.25, 0.50, 0.25, 0.50]],
                comment: "Pin note at point".into(),
                ..Default::default()
            },
            AnnotationItem {
                id: "ann_4".into(),
                paper_id: "p1".into(),
                ann_type: "panel_note".into(),
                page: 2,
                color: "purple".into(),
                rects: vec![],
                comment: "Look at cluster α enrichment".into(),
                figure_id: Some("fig_1".into()),
                panel_label: Some("a".into()),
                ..Default::default()
            },
        ];

        let figures = vec![FigureData {
            id: "fig_1".into(),
            label: "Figure 1".into(),
            page: 2,
            bbox: [0.08, 0.08, 0.92, 0.55],
            panels: vec![PanelData {
                id: "fig_1_a".into(),
                label: "A".into(),
                norm_label: "a".into(),
                bbox: [0.08, 0.08, 0.48, 0.32],
                ..Default::default()
            }],
            ..Default::default()
        }];

        let labels: BTreeMap<String, String> = default_highlight_labels();
        let exported = export_annotated_pdf_bytes(&pdf_path, &annotations, &figures, &labels)
            .expect("export annotated PDF bytes");
        assert!(exported.starts_with(b"%PDF-"));

        // Verify with lopdf that all expected annotation subtypes were written
        let reloaded = Document::load_mem(&exported).expect("lopdf reloads exported PDF");
        let pages: Vec<_> = reloaded.get_pages().into_values().collect();
        let p1_dict = reloaded.get_dictionary(pages[0]).expect("p1 dict");
        let p1_annots = match p1_dict.get(b"Annots").expect("p1 annots") {
            Object::Reference(id) => reloaded.get_object(*id).unwrap().as_array().unwrap(),
            Object::Array(a) => a,
            _ => panic!("unexpected Annots type"),
        };
        let p1_subtypes: Vec<String> = p1_annots
            .iter()
            .filter_map(|o| reloaded.dereference(o).ok().map(|(_, v)| v))
            .filter_map(|o| o.as_dict().ok())
            .filter_map(|d| d.get(b"Subtype").ok()?.as_name_str().ok())
            .map(|s| s.to_string())
            .collect();
        assert!(p1_subtypes.contains(&"Highlight".to_string()));
        assert!(p1_subtypes.contains(&"Underline".to_string()));
        assert!(p1_subtypes.contains(&"Text".to_string()));

        let p2_dict = reloaded.get_dictionary(pages[1]).expect("p2 dict");
        let p2_annots = match p2_dict.get(b"Annots").expect("p2 annots") {
            Object::Reference(id) => reloaded.get_object(*id).unwrap().as_array().unwrap(),
            Object::Array(a) => a,
            _ => panic!("unexpected Annots type"),
        };
        let p2_subtypes: Vec<String> = p2_annots
            .iter()
            .filter_map(|o| reloaded.dereference(o).ok().map(|(_, v)| v))
            .filter_map(|o| o.as_dict().ok())
            .filter_map(|d| d.get(b"Subtype").ok()?.as_name_str().ok())
            .map(|s| s.to_string())
            .collect();
        assert!(p2_subtypes.contains(&"Square".to_string()));
        assert!(p2_subtypes.contains(&"Text".to_string()));

        // Verify PdfEngine reads and renders the exported annotated PDF cleanly!
        let tmp_export = std::env::temp_dir().join("lit_pdf_test_annotated_export.pdf");
        std::fs::write(&tmp_export, &exported).expect("write temp exported PDF");
        let Ok(engine) = PdfEngine::new(Some(&workspace_bin_dir())) else {
            let _ = std::fs::remove_file(&tmp_export);
            return;
        };
        let meta = engine
            .inspect_document(&tmp_export, false)
            .expect("PdfEngine inspects exported PDF");
        assert!(meta.page_count >= 2);
        let (w, h, rgba) = engine
            .render_page_rgba_sync(&tmp_export, 1, 1.0, 1.0, false, false)
            .expect("PdfEngine renders exported page 1");
        let _ = std::fs::remove_file(&tmp_export);
        assert!(w > 300 && h > 400 && rgba.len() == (w as usize) * (h as usize) * 4);
    }

    #[test]
    fn test_per_doc_cancel_does_not_block_second_doc_and_drain_failed() {
        let doc_a = workspace_pdfs_dir()
            .join("Cao_2019_The_single_cell_transcriptional_landscape_of.pdf");
        let doc_b = workspace_pdfs_dir()
            .join("Spanjaard_2018_Simultaneous_lineage_tracing_and_cell_type.pdf");
        if !doc_a.exists() || !doc_b.exists() {
            return;
        }

        let Ok(engine) = PdfEngine::new(Some(&workspace_bin_dir())) else {
            return;
        };

        // Zooming / cancelling Doc A to gen=5 MUST NOT drop Doc B requests at gen=1 or gen=2!
        engine.cancel_doc_generation_below(&doc_a, 5);

        // Stale Doc A request (gen=1 < 5) -> must be dropped
        engine.request_render(RenderRequest {
            job_id: 100,
            generation: 1,
            priority: RenderPriority::Visible,
            key: RenderKey {
                path: doc_a.clone(),
                page: 1,
                width_px: 200,
                height_px: 260,
                hide_banners: false,
                dark_invert: false,
            },
            crop_norm: None,
        });
        // Valid Doc A request (gen=5 >= 5) -> must render
        engine.request_render(RenderRequest {
            job_id: 101,
            generation: 5,
            priority: RenderPriority::Visible,
            key: RenderKey {
                path: doc_a.clone(),
                page: 1,
                width_px: 220,
                height_px: 280,
                hide_banners: false,
                dark_invert: false,
            },
            crop_norm: None,
        });
        // Doc B at gen=1 -> MUST render (Tab #2 after Tab #1 zoomed!)
        engine.request_render(RenderRequest {
            job_id: 102,
            generation: 1,
            priority: RenderPriority::Visible,
            key: RenderKey {
                path: doc_b.clone(),
                page: 1,
                width_px: 220,
                height_px: 280,
                hide_banners: false,
                dark_invert: false,
            },
            crop_norm: None,
        });
        // Doc B at gen=2 -> MUST render
        engine.request_render(RenderRequest {
            job_id: 103,
            generation: 2,
            priority: RenderPriority::Visible,
            key: RenderKey {
                path: doc_b.clone(),
                page: 2,
                width_px: 220,
                height_px: 280,
                hide_banners: false,
                dark_invert: false,
            },
            crop_norm: None,
        });

        let deadline = Instant::now() + Duration::from_secs(10);
        let mut received = Vec::new();
        while received.len() < 3 && Instant::now() < deadline {
            received.extend(engine.poll_rendered());
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            received.len(),
            3,
            "expected Doc A gen=5 + Doc B gen=1 + Doc B gen=2 (got {:?})",
            received.iter().map(|b| b.job_id).collect::<Vec<_>>()
        );
        assert!(!received.iter().any(|b| b.job_id == 100), "stale Doc A gen=1 must be dropped");
        assert!(received.iter().any(|b| b.job_id == 101 && b.key.path == doc_a));
        assert!(received.iter().any(|b| b.job_id == 102 && b.key.path == doc_b && b.generation == 1));
        assert!(received.iter().any(|b| b.job_id == 103 && b.key.path == doc_b && b.generation == 2));

        // Failed render for missing PDF + out-of-range page must be surfaced via drain_failed()
        let missing_key = RenderKey {
            path: workspace_pdfs_dir().join("does_not_exist_99999.pdf"),
            page: 1,
            width_px: 300,
            height_px: 400,
            hide_banners: false,
            dark_invert: false,
        };
        let bad_page_key = RenderKey {
            path: doc_b.clone(),
            page: 9999,
            width_px: 300,
            height_px: 400,
            hide_banners: false,
            dark_invert: false,
        };
        engine.request_render(RenderRequest {
            job_id: 201,
            generation: 1,
            priority: RenderPriority::Visible,
            key: missing_key.clone(),
            crop_norm: None,
        });
        engine.request_render(RenderRequest {
            job_id: 202,
            generation: 2,
            priority: RenderPriority::Visible,
            key: bad_page_key.clone(),
            crop_norm: None,
        });

        let fail_deadline = Instant::now() + Duration::from_secs(5);
        let mut failed = Vec::new();
        while failed.len() < 2 && Instant::now() < fail_deadline {
            failed.extend(engine.drain_failed());
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(failed.len(), 2, "both failed renders must report via drain_failed()");
        assert!(failed.iter().any(|(k, msg)| *k == missing_key && !msg.is_empty()));
        assert!(failed.iter().any(|(k, msg)| *k == bad_page_key && !msg.is_empty()));
        assert!(engine.poll_rendered().is_empty());
    }

    #[test]
    fn test_visible_render_preempts_extract_all_pages_data() {
        let doc_a = workspace_pdfs_dir()
            .join("Cao_2019_The_single_cell_transcriptional_landscape_of.pdf");
        let doc_b = workspace_pdfs_dir()
            .join("Spanjaard_2018_Simultaneous_lineage_tracing_and_cell_type.pdf");
        if !doc_a.exists() || !doc_b.exists() {
            return;
        }

        let Ok(engine) = PdfEngine::new(Some(&workspace_bin_dir())) else {
            return;
        };
        let eng_bg = engine.clone();
        let doc_a_bg = doc_a.clone();

        // Start a heavy multi-page ExtractAllPagesData on background thread
        let bg = std::thread::spawn(move || {
            let res = eng_bg.extract_all_pages_data(&doc_a_bg, false);
            let done_at = Instant::now();
            (res, done_at)
        });

        // Give the background thread a moment to enter ExtractAllPagesData on the worker
        std::thread::sleep(Duration::from_millis(20));

        // Now request a Visible page render for Tab #2 while extraction is mid-flight
        let req_at = Instant::now();
        engine.request_render(RenderRequest {
            job_id: 301,
            generation: 1,
            priority: RenderPriority::Visible,
            key: RenderKey {
                path: doc_b.clone(),
                page: 1,
                width_px: 300,
                height_px: 400,
                hide_banners: false,
                dark_invert: false,
            },
            crop_norm: None,
        });

        let deadline = Instant::now() + Duration::from_secs(10);
        let mut visible_done_at = None;
        while visible_done_at.is_none() && Instant::now() < deadline {
            let got = engine.poll_rendered();
            if got.iter().any(|b| b.job_id == 301) {
                visible_done_at = Some(Instant::now());
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }

        let visible_at = visible_done_at.expect("Visible render must complete promptly");
        let (extract_res, extract_at) = bg.join().expect("extract thread join");
        let (meta, pages) = extract_res.expect("extract_all_pages_data must succeed cleanly");
        assert_eq!(pages.len(), meta.page_count);
        assert!(meta.page_count >= 10);

        println!(
            "Visible page rendered in {:?} (finished {:?} before full {}-page extraction completed)",
            visible_at.duration_since(req_at),
            extract_at.saturating_duration_since(visible_at),
            meta.page_count
        );
        assert!(
            visible_at <= extract_at,
            "Visible render should preempt multi-page ExtractAllPagesData rather than waiting for all {} pages",
            meta.page_count
        );
    }
}
