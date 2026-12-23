use crate::alerts::{
    is_non_journal_published_candidate, is_preprint_doi_or_journal,
};
use crate::backup::{create_rolling_backup, ensure_daily_backup, list_backups};
use crate::citation_styles::{
    format_document_citations, list_styles, match_legacy_csl_items, paper_to_csl_json,
    short_authors_display,
};
use crate::db::{Database, compute_paper_id, matches_smart_rules};
use crate::importers::{
    format_bibtex, format_library_bibtex, format_library_ris, format_ris,
    import_references_into_db, parse_bibtex, parse_references_file, parse_ris,
};
use crate::metadata::{
    clean_doi, extract_doi_from_text, format_authors_display, resolve_citation_online_url,
    sequence_similarity, title_similarity,
};
use crate::models::{
    ANALYSIS_VERSION, AnnotationCreate, AnnotationUpdate, AppSettingsData, FigureData,
    FigureMention, MetadataUpdate, PageSize, PanelData, PaperAlertUpdate, PaperAnalysis,
    PaperSummary, SmartCollectionRules, WordCitationCluster, WordCitationItem,
};
use crate::oa_download::validate_pdf_bytes;
use crate::paths::RuntimePaths;
use crate::rename::{build_clean_pdf_filename, rename_paper_pdf_clean};
use crate::sync::{
    list_watched_folder_latest, scan_watched_folder_new_pdfs, sync_library_with_folder,
};
use crate::word_docx::{
    MANIFEST_ID, create_litreader_starter_docx, enable_litreader_in_docx,
    is_litreader_installed_in_ooxml, remove_litreader_from_ooxml,
};
use serde_json::json;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use tempfile::TempDir;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

fn sample_pdf_bytes(extra_tag: &str) -> Vec<u8> {
    let mut data = format!(
        "%PDF-1.7\n1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n\
         2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj\n\
         3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >> endobj\n\
         % {extra_tag}\n"
    )
    .into_bytes();
    while data.len() < 7000 {
        data.extend_from_slice(b"0123456789abcdef\n");
    }
    data.extend_from_slice(b"%%EOF\n");
    data
}

fn make_paper(
    id: &str,
    title: &str,
    authors_list: &[&str],
    journal: &str,
    year: Option<i32>,
    doi: Option<&str>,
) -> PaperSummary {
    let al: Vec<String> = authors_list.iter().map(|s| s.to_string()).collect();
    PaperSummary {
        paper_id: id.to_string(),
        title: title.to_string(),
        authors: format_authors_display(&al),
        authors_list: al,
        journal: journal.to_string(),
        year,
        volume: "610".to_string(),
        issue: "4".to_string(),
        pages: "123-130".to_string(),
        doi: doi.map(String::from),
        ..Default::default()
    }
}

#[test]
fn test_real_litreader_db_copy_compatibility() {
    let ws_data = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("data");
    let orig_db = if ws_data.join("iterlit.db").is_file() {
        ws_data.join("iterlit.db")
    } else {
        ws_data.join("litreader.db")
    };
    if !orig_db.is_file() {
        // Skip cleanly on fresh checkouts / CI where no local personal library DB exists.
        return;
    }

    let td = TempDir::new().unwrap();
    let copy_db = td.path().join("iterlit.db");
    fs::copy(&orig_db, &copy_db).unwrap();

    let db = Database::open(&copy_db).unwrap();
    let papers = db.list_papers().unwrap();
    assert!(!papers.is_empty(), "Temp copy of litreader.db should have papers");

    // Verify collections listing works cleanly
    let _collections = db.list_collections().unwrap();

    // Verify every analyzed paper deserializes cleanly via get_analysis()
    let analyzed_papers: Vec<&PaperSummary> = papers.iter().filter(|p| p.analyzed).collect();
    for p in &analyzed_papers {
        let an = db.get_analysis(&p.paper_id).unwrap();
        assert!(
            an.is_some(),
            "Expected cached analysis for analyzed paper {}",
            p.paper_id
        );
        let an = an.unwrap();
        assert_eq!(an.paper_id, p.paper_id);
        assert_eq!(an.analysis_version, ANALYSIS_VERSION);
    }

    // Verify FTS5 ranked search on real DB
    // Pick a distinctive word from the first paper's title and also test a fulltext query
    let title_word = papers[0]
        .title
        .split_whitespace()
        .find(|w| w.len() >= 5 && w.chars().all(|c| c.is_ascii_alphabetic()))
        .unwrap_or("cell");
    let hits = db.search_papers_ranked(title_word).unwrap();
    assert!(
        !hits.is_empty(),
        "Expected ranked search hits for '{title_word}'"
    );
    assert!(
        hits.contains_key(&papers[0].paper_id),
        "Expected first paper to match its own title word '{title_word}'"
    );

    // Index a unique phrase into fulltext on a paper in the temp DB and verify FTS5 bm25 + snippet + count
    let target_pid = papers[0].paper_id.clone();
    db.index_paper_fulltext_pages(
        &target_pid,
        Path::new("synthetic_test.pdf"),
        &[
            "Page one discusses xylophagic morphogen gradients and xylophagic patterning.".into(),
            "Page two revisits xylophagic signaling in detail.".into(),
        ],
    )
    .unwrap();
    let ft_hits = db.search_papers_ranked("xylophagic").unwrap();
    let hit = ft_hits
        .get(&target_pid)
        .expect("FTS5 fulltext search must match indexed unique token");
    assert_eq!(hit.match_source, "fulltext");
    assert!(hit.match_count >= 3, "Expected >=3 occurrences, got {}", hit.match_count);
    assert!(
        hit.match_snippet.to_lowercase().contains("xylophagic"),
        "Snippet should include matched term: {}",
        hit.match_snippet
    );

    // Verify open_connection works against openalex_works_cache
    {
        let conn = db.open_connection().unwrap();
        let cnt: i64 = conn
            .query_row("SELECT COUNT(*) FROM openalex_works_cache", [], |r| r.get(0))
            .unwrap();
        assert!(cnt >= 0);
    }

    // Verify rolling backup creation, daily no-op, and pruning
    let b1 = create_rolling_backup(&copy_db, 2).unwrap();
    assert!(Path::new(&b1.path).is_file());
    assert!(b1.size_bytes > 0);
    let backup_db = Database::open(&b1.path).unwrap();
    assert_eq!(backup_db.list_papers().unwrap().len(), papers.len());

    // ensure_daily_backup should be a no-op since today's backup exists
    assert!(ensure_daily_backup(&copy_db, 2).unwrap().is_none());

    // Creating 2 more backups with keep=2 should prune to at most 2 snapshots
    let _b2 = create_rolling_backup(&copy_db, 2).unwrap();
    let _b3 = create_rolling_backup(&copy_db, 2).unwrap();
    let all_backups = list_backups(&copy_db).unwrap();
    assert_eq!(all_backups.len(), 2);
}

#[test]
fn test_db_crud_overrides_smart_collections_duplicates_and_bulk() {
    let td = TempDir::new().unwrap();
    let db = Database::open(td.path().join("test.db")).unwrap();
    let pdfs_dir = td.path().join("pdfs");
    fs::create_dir_all(&pdfs_dir).unwrap();

    // Create collection
    let col = db.create_collection("Neural Crest", "#10b981").unwrap();
    assert_eq!(col.name, "Neural Crest");
    let col_upd = db
        .update_collection(&col.id, Some("Cranial Neural Crest"), None)
        .unwrap()
        .unwrap();
    assert_eq!(col_upd.name, "Cranial Neural Crest");

    // Create PDF-backed paper & metadata-only duplicate
    let pdf_path = pdfs_dir.join("raw_download_123.pdf");
    fs::write(&pdf_path, sample_pdf_bytes("main_paper")).unwrap();
    let pid = compute_paper_id(&pdf_path).unwrap();
    assert_eq!(pid.len(), 12);

    let meta = MetadataUpdate {
        title: Some("Neural crest migration and craniofacial patterning".into()),
        authors_list: Some(vec!["Marie Minoux".into(), "Filippo M. Rijli".into()]),
        journal: Some("Development".into()),
        year: Some(2009),
        doi: Some("10.1242/dev.040048".into()),
        abstract_text: Some("Craniofacial development relies on cranial neural crest cells.".into()),
        metadata_status: Some("verified".into()),
        metadata_source: Some("crossref".into()),
        ..Default::default()
    };
    let p1 = db
        .upsert_paper_record(&pid, "raw_download_123.pdf", &pdf_path, 12, false, None, Some(&meta))
        .unwrap();
    assert!(p1.has_pdf);
    assert_eq!(p1.authors, "Marie Minoux, Filippo M. Rijli");

    // Tags, collections, status, notes, annotations
    db.set_paper_tags(&pid, &["DevBio".into(), "devbio".into(), "NCC".into()])
        .unwrap();
    db.set_paper_collections(&pid, std::slice::from_ref(&col.id))
        .unwrap();
    db.update_paper_status(&pid, Some(true), Some(true)).unwrap();
    db.save_paper_note(&pid, "Key review on Hox genes in pharyngeal arches.")
        .unwrap();
    let ann = db
        .create_annotation(
            &pid,
            &AnnotationCreate {
                ann_type: "highlight".into(),
                page: 2,
                color: "green".into(),
                rects: vec![[0.1, 0.2, 0.5, 0.22]],
                selected_text: "cranial neural crest cells".into(),
                comment: "Important definition".into(),
                figure_id: None,
                panel_label: None,
            },
        )
        .unwrap();
    let ann_upd = db
        .update_annotation(
            &ann.id,
            &AnnotationUpdate {
                color: Some("blue".into()),
                comment: Some("Updated comment".into()),
                rects: None,
            },
        )
        .unwrap()
        .unwrap();
    assert_eq!(ann_upd.color, "blue");
    assert_eq!(db.list_annotations(&pid).unwrap().len(), 1);

    // Highlights Hub
    let hub_all = db.list_highlights_hub("", "", "all", &col.id).unwrap();
    assert_eq!(hub_all.len(), 2); // 1 annotation + 1 notebook
    let hub_blue = db.list_highlights_hub("Updated", "blue", "highlight", "").unwrap();
    assert_eq!(hub_blue.len(), 1);

    // Smart collection
    let rules = SmartCollectionRules {
        query: "neural crest".into(),
        year_min: Some(2005),
        year_max: Some(2015),
        tag: "ncc".into(),
        collection_id: col.id.clone(),
        read_status: "read".into(),
        starred_only: true,
        pdf_status: "has_pdf".into(),
        has_notes_only: true,
    };
    let sc = db
        .create_smart_collection("Starred NCC", "#0ea5e9", &rules)
        .unwrap();
    assert_eq!(sc.match_count, 1);
    assert!(matches_smart_rules(&db.get_paper(&pid).unwrap().unwrap(), &rules));

    // Analysis & manual panel override
    let analysis = PaperAnalysis {
        paper_id: pid.clone(),
        filename: p1.filename.clone(),
        title: p1.title.clone(),
        authors: p1.authors.clone(),
        doi: p1.doi.clone(),
        page_count: 12,
        page_sizes: vec![PageSize {
            page: 1,
            width: 612.0,
            height: 792.0,
        }],
        analysis_version: ANALYSIS_VERSION.into(),
        figures: vec![FigureData {
            id: "fig_1".into(),
            kind: "main".into(),
            number: "1".into(),
            label: "Figure 1".into(),
            source_paper_id: pid.clone(),
            page: 2,
            caption_page: 2,
            bbox: [0.1, 0.1, 0.9, 0.5],
            panels: vec![PanelData {
                id: "fig_1_a".into(),
                label: "A".into(),
                norm_label: "a".into(),
                bbox: [0.1, 0.1, 0.4, 0.5],
                ..Default::default()
            }],
            ..Default::default()
        }],
        mentions: vec![FigureMention {
            id: "m_1".into(),
            page: 2,
            raw_text: "Fig. 1B".into(),
            figure_id: "fig_1".into(),
            figure_kind: "main".into(),
            figure_number: "1".into(),
            panel_labels: vec!["b".into()],
            ..Default::default()
        }],
        ..Default::default()
    };
    db.save_analysis(&analysis).unwrap();
    db.save_manual_panel_override(
        &pid,
        "fig_1",
        &[
            PanelData {
                id: "fig_1_a".into(),
                label: "A".into(),
                norm_label: "a".into(),
                bbox: [0.1, 0.1, 0.45, 0.48],
                detection_method: "manual".into(),
                ..Default::default()
            },
            PanelData {
                id: "fig_1_b".into(),
                label: "B".into(),
                norm_label: "b".into(),
                bbox: [0.5, 0.1, 0.9, 0.48],
                detection_method: "manual".into(),
                ..Default::default()
            },
        ],
        Some([0.08, 0.08, 0.92, 0.52]),
    )
    .unwrap();
    let loaded_an = db.get_analysis(&pid).unwrap().unwrap();
    assert_eq!(loaded_an.figures[0].panels.len(), 2);
    assert_eq!(loaded_an.figures[0].panels[1].mention_ids, vec!["m_1"]);
    assert!((loaded_an.figures[0].bbox[0] - 0.08).abs() < 1e-4);
    db.delete_manual_panel_override(&pid, "fig_1").unwrap();
    assert_eq!(db.get_analysis(&pid).unwrap().unwrap().figures[0].panels.len(), 1);

    // Settings & API key
    let mut settings = AppSettingsData::default();
    settings.auto_rename_pdfs = false;
    let saved_s = db
        .save_settings(&settings, Some("sk-proj-1234567890abcdef"))
        .unwrap();
    assert!(!saved_s.auto_rename_pdfs);
    assert!(saved_s.openai_api_key_set);
    assert_eq!(saved_s.openai_api_key_source, "settings");
    assert_eq!(saved_s.openai_api_key_masked, "sk-proj…cdef");
    let (k, src) = db.get_openai_api_key();
    assert_eq!(k, "sk-proj-1234567890abcdef");
    assert_eq!(src, "settings");
    let cleared = db.save_settings(&settings, Some("")).unwrap();
    assert_ne!(cleared.openai_api_key_source, "settings");

    // Alerts + dismiss prevents re-surfacing
    db.update_paper_alerts(
        &pid,
        &PaperAlertUpdate {
            is_retracted: false,
            retraction_note: String::new(),
            published_doi: "10.1038/s41586-024-99999-x".into(),
            published_journal: "Nature".into(),
            published_year: Some(2024),
        },
    )
    .unwrap();
    assert_eq!(
        db.get_paper(&pid).unwrap().unwrap().published_doi,
        "10.1038/s41586-024-99999-x"
    );
    db.dismiss_published_alert(&pid).unwrap();
    assert!(db.get_paper(&pid).unwrap().unwrap().published_doi.is_empty());
    // Re-applying the same dismissed DOI must stay cleared
    db.update_paper_alerts(
        &pid,
        &PaperAlertUpdate {
            is_retracted: false,
            retraction_note: String::new(),
            published_doi: "10.1038/s41586-024-99999-x".into(),
            published_journal: "Nature".into(),
            published_year: Some(2024),
        },
    )
    .unwrap();
    assert!(db.get_paper(&pid).unwrap().unwrap().published_doi.is_empty());

    // Duplicate detection & merge
    let dup = db
        .create_reference_record(&MetadataUpdate {
            title: Some("Neural crest migration and craniofacial patterning".into()),
            doi: Some("10.1242/dev.040048".into()),
            publisher: Some("The Company of Biologists".into()),
            ..Default::default()
        })
        .unwrap();
    db.set_paper_tags(&dup.paper_id, &["ExtraTag".into()]).unwrap();
    db.save_paper_note(&dup.paper_id, "Second note from duplicate.")
        .unwrap();

    let groups = db.find_duplicates().unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].reason, "Matching DOI");
    assert_eq!(groups[0].papers[0].paper_id, pid); // PDF-backed verified paper sorted first

    let merged = db
        .merge_duplicates(&pid, std::slice::from_ref(&dup.paper_id))
        .unwrap()
        .unwrap();
    assert_eq!(merged.publisher, "The Company of Biologists");
    assert!(merged.tags.iter().any(|t| t == "ExtraTag"));
    assert!(db.get_paper(&dup.paper_id).unwrap().is_none());
    let merged_note = db.get_paper_note(&pid).unwrap();
    assert!(merged_note.content.contains("Key review"));
    assert!(merged_note.content.contains("Second note from duplicate."));

    // Bulk action
    let bulk_res = db
        .bulk_action(std::slice::from_ref(&pid), "add_tag", Some("BulkTag"))
        .unwrap();
    assert_eq!(bulk_res.affected, 1);
    assert!(
        db.get_paper(&pid)
            .unwrap()
            .unwrap()
            .tags
            .iter()
            .any(|t| t == "BulkTag")
    );
}

#[test]
fn test_clean_pdf_renaming_main_and_supplements() {
    let td = TempDir::new().unwrap();
    let pdfs_dir = td.path().join("pdfs");
    fs::create_dir_all(&pdfs_dir).unwrap();
    let db = Database::open(td.path().join("rename.db")).unwrap();

    let p = make_paper(
        "p1",
        "Hox Gene Dosage-Dependent Patterning in Cranial Neural Crest Cells",
        &["Lukas Müller", "Jane Doe"],
        "Nature",
        Some(2024),
        Some("10.1038/s41586-024-00001-1"),
    );
    let clean_main = build_clean_pdf_filename(&p, "");
    assert_eq!(
        clean_main,
        "Muller_2024_Hox_Gene_Dosage_Dependent_Patterning_in_Cranial.pdf"
    );
    let clean_supp = build_clean_pdf_filename(&p, "supp1");
    assert_eq!(
        clean_supp,
        "Muller_2024_Hox_Gene_Dosage_Dependent_Patterning_in_Cranial_supp1.pdf"
    );

    let main_src = pdfs_dir.join("1-s2.0-S009286742400001X-main.pdf");
    let supp_src = pdfs_dir.join("MOESM1_ESM.pdf");
    fs::write(&main_src, sample_pdf_bytes("m")).unwrap();
    fs::write(&supp_src, sample_pdf_bytes("s")).unwrap();

    let main_id = compute_paper_id(&main_src).unwrap();
    let supp_id = compute_paper_id(&supp_src).unwrap();
    let meta = MetadataUpdate {
        title: Some(p.title.clone()),
        authors_list: Some(p.authors_list.clone()),
        year: p.year,
        ..Default::default()
    };
    db.upsert_paper_record(&main_id, "1-s2.0-S009286742400001X-main.pdf", &main_src, 10, false, None, Some(&meta))
        .unwrap();
    db.upsert_paper_record(&supp_id, "MOESM1_ESM.pdf", &supp_src, 5, true, Some(&main_id), None)
        .unwrap();
    db.link_supplement(&supp_id, &main_id).unwrap();

    let renamed_path = rename_paper_pdf_clean(&db, &pdfs_dir, &main_id)
        .unwrap()
        .expect("Expected PDF to be renamed");
    assert_eq!(
        renamed_path.file_name().unwrap().to_str().unwrap(),
        clean_main
    );
    assert!(renamed_path.is_file());
    assert!(!main_src.exists());

    let expected_supp_path = pdfs_dir.join(&clean_supp);
    assert!(expected_supp_path.is_file());
    assert!(!supp_src.exists());
    assert_eq!(
        db.get_paper(&supp_id).unwrap().unwrap().filename,
        clean_supp
    );

    // Second call should be a no-op returning None
    assert!(rename_paper_pdf_clean(&db, &pdfs_dir, &main_id).unwrap().is_none());
}

#[test]
fn test_alerts_preprint_and_non_publisher_filtering() {
    // Preprint detection
    assert!(is_preprint_doi_or_journal(Some("10.1101/2024.01.01.574000"), "", None));
    assert!(is_preprint_doi_or_journal(Some("10.64898/2026.02.10.123456"), "", None));
    assert!(is_preprint_doi_or_journal(Some("10.48550/arXiv.2401.12345"), "", None));
    assert!(is_preprint_doi_or_journal(None, "bioRxiv", None));
    assert!(is_preprint_doi_or_journal(None, "", Some("2401.12345")));
    assert!(!is_preprint_doi_or_journal(Some("10.1038/s41586-024-00001-1"), "Nature", None));

    // Non-journal repositories MUST be rejected as "published" candidates!
    assert!(is_non_journal_published_candidate(Some("10.5281/zenodo.1234567"), "Zenodo", "dataset", "repository"));
    assert!(is_non_journal_published_candidate(Some("10.6084/m9.figshare.12345"), "figshare", "article", "journal"));
    assert!(is_non_journal_published_candidate(Some("10.5061/dryad.abc123"), "Dryad", "article", "journal"));
    assert!(is_non_journal_published_candidate(Some("10.17605/OSF.IO/ABCD"), "OSF", "article", "journal"));
    assert!(is_non_journal_published_candidate(Some("10.17632/xyz.1"), "Mendeley Data", "article", "journal"));
    assert!(is_non_journal_published_candidate(Some("10.7910/DVN/ABC"), "Harvard Dataverse", "article", "journal"));
    assert!(is_non_journal_published_candidate(Some("10.24433/CO.1234"), "Code Ocean", "article", "journal"));
    assert!(is_non_journal_published_candidate(Some("10.17504/protocols.io.abc"), "protocols.io", "article", "journal"));
    assert!(is_non_journal_published_candidate(Some("10.18129/B9.bioc.DESeq2"), "Bioconductor", "article", "journal"));
    assert!(is_non_journal_published_candidate(Some("10.32614/CRAN.package.dplyr"), "CRAN", "article", "journal"));
    assert!(is_non_journal_published_candidate(Some("10.1000/valid-doi"), "Some Journal", "dataset", "journal"));
    assert!(is_non_journal_published_candidate(Some("10.1000/valid-doi"), "Some Repo", "article", "repository"));

    // Real peer-reviewed journal/conference/book-series articles MUST be accepted!
    assert!(!is_non_journal_published_candidate(
        Some("10.1038/s41586-024-00001-1"),
        "Nature",
        "article",
        "journal"
    ));
    assert!(!is_non_journal_published_candidate(
        Some("10.1016/j.cell.2024.01.001"),
        "Cell",
        "journal-article",
        "journal"
    ));
    assert!(!is_non_journal_published_candidate(
        Some("10.1145/123456.789012"),
        "NeurIPS",
        "proceedings-article",
        "conference"
    ));
}

#[test]
fn test_bibtex_and_ris_parse_export_roundtrip() {
    let p1 = make_paper(
        "p1",
        "Single-cell Spatial Transcriptomics of Mouse Gastrulation",
        &["Tim Lohoff", "Shila Ghazanfar", "John C. Marioni"],
        "Nature Biotechnology",
        Some(2022),
        Some("10.1038/s41587-021-01006-2"),
    );

    // BibTeX roundtrip
    let bib = format_bibtex(&p1);
    assert!(bib.contains("@article{Lohoff2022single,"));
    assert!(bib.contains("10.1038/s41587-021-01006-2"));
    let parsed_bib = parse_bibtex(&bib);
    assert_eq!(parsed_bib.len(), 1);
    assert_eq!(parsed_bib[0].title, p1.title);
    assert_eq!(parsed_bib[0].authors_list, p1.authors_list);
    assert_eq!(parsed_bib[0].year, Some(2022));
    assert_eq!(parsed_bib[0].doi.as_deref(), Some("10.1038/s41587-021-01006-2"));

    // LaTeX accents & local PDF file parsing
    let accented_bib = r#"
@article{Muller2023,
  title = {Embryonic Patterning by Fran\c{c}ois and M{\"u}ller\'s Factors},
  author = {M{\"u}ller, Lukas and Garc{\'i}a, Jos{\'e}},
  journal = {Developmental Cell},
  year = {2023},
  keywords = {morphogen, neural crest},
  file = {:C\:/Users/Test/Papers/muller2023.pdf:pdf}
}
"#;
    let parsed_acc = parse_references_file("export.bib", accented_bib);
    assert_eq!(parsed_acc.len(), 1);
    assert!(parsed_acc[0].title.contains("François"));
    assert!(parsed_acc[0].title.contains("Müller"));
    assert_eq!(parsed_acc[0].authors_list, vec!["Lukas Müller", "José García"]);
    assert_eq!(parsed_acc[0].tags, vec!["morphogen", "neural crest"]);
    assert_eq!(parsed_acc[0].local_pdfs, vec!["C:/Users/Test/Papers/muller2023.pdf"]);

    // RIS roundtrip
    let ris = format_ris(&p1);
    assert!(ris.contains("TY  - JOUR"));
    assert!(ris.contains("SP  - 123"));
    assert!(ris.contains("EP  - 130"));
    let parsed_ris = parse_ris(&ris);
    assert_eq!(parsed_ris.len(), 1);
    assert_eq!(parsed_ris[0].title, p1.title);
    assert_eq!(parsed_ris[0].authors_list, p1.authors_list);
    assert_eq!(parsed_ris[0].pages, "123–130");
    assert_eq!(parsed_ris[0].doi.as_deref(), Some("10.1038/s41587-021-01006-2"));

    // Library export skips supplements
    let mut supp = p1.clone();
    supp.paper_id = "s1".into();
    supp.is_supplement = true;
    assert_eq!(parse_bibtex(&format_library_bibtex(&[p1.clone(), supp.clone()])).len(), 1);
    assert_eq!(parse_ris(&format_library_ris(&[p1.clone(), supp])).len(), 1);

    // Import into DB with deduplication
    let td = TempDir::new().unwrap();
    let db = Database::open(td.path().join("imp.db")).unwrap();
    let res1 = import_references_into_db(&db, "refs.bib", &bib).unwrap();
    assert_eq!(res1.imported, 1);
    assert_eq!(res1.skipped_duplicates, 0);
    let res2 = import_references_into_db(&db, "refs.ris", &ris).unwrap();
    assert_eq!(res2.imported, 0);
    assert_eq!(res2.skipped_duplicates, 1);
}

#[test]
fn test_citation_styles_formatting_and_legacy_matching() {
    assert_eq!(list_styles().len(), 11);

    let p1 = make_paper("p1", "Alpha Lineage Tracing", &["Marie Minoux", "Filippo M. Rijli"], "Nature", Some(2022), Some("10.1038/a"));
    let p2 = make_paper("p2", "Beta Lineage Tracing", &["Marie Minoux", "Filippo M. Rijli"], "Cell", Some(2022), Some("10.1016/b"));
    let p3 = make_paper("p3", "Gamma Gastrulation Map", &["Tim Lohoff", "Alice Smith", "Bob Jones"], "Science", Some(2025), Some("10.1126/c"));
    let p4 = make_paper("p4", "Delta Organogenesis", &["Clara Novak"], "PNAS", Some(2021), Some("10.1073/d"));

    assert_eq!(short_authors_display(&p1), "Minoux & Rijli");
    assert_eq!(short_authors_display(&p3), "Lohoff et al.");
    assert_eq!(short_authors_display(&p4), "Novak");

    let mut map = HashMap::new();
    map.insert(p1.paper_id.clone(), p1.clone());
    map.insert(p2.paper_id.clone(), p2.clone());
    map.insert(p3.paper_id.clone(), p3.clone());
    map.insert(p4.paper_id.clone(), p4.clone());

    let clusters = vec![WordCitationCluster {
        cluster_id: "c1".into(),
        items: vec![
            WordCitationItem { paper_id: "p1".into(), ..Default::default() },
            WordCitationItem { paper_id: "p2".into(), ..Default::default() },
            WordCitationItem { paper_id: "p3".into(), ..Default::default() },
        ],
    }];

    // Nature: superscript compressed range 1–3
    let nat = format_document_citations(&map, "nature", &clusters);
    assert_eq!(nat.clusters[0].text, "1–3");
    assert_eq!(nat.clusters[0].html, "<sup>1–3</sup>");
    assert_eq!(nat.bibliography.count, 3);
    assert!(nat.bibliography.entries[0].html.contains("<i>Nature</i>"));

    // IEEE: [1]–[3]
    let ieee = format_document_citations(&map, "ieee", &clusters);
    assert_eq!(ieee.clusters[0].text, "[1]–[3]");
    assert!(ieee.bibliography.entries[0].text.starts_with("[1] "));

    // Cell: author-year disambiguation 2022a / 2022b
    let cell = format_document_citations(&map, "cell", &clusters);
    assert_eq!(
        cell.clusters[0].text,
        "(Minoux and Rijli, 2022a; Minoux and Rijli, 2022b; Lohoff et al., 2025)"
    );
    assert!(cell.bibliography.entries[0].text.starts_with("Lohoff, T.")); // alphabetical!

    // APA: uses '&'
    let apa = format_document_citations(&map, "apa", &clusters);
    assert!(apa.clusters[0].text.contains("Minoux & Rijli, 2022a"));
    assert!(apa.bibliography.text.contains(", & Rijli, F. M."));

    // CSL-JSON + Legacy matching
    let csl = paper_to_csl_json(&p1);
    assert_eq!(csl["DOI"], "10.1038/a");
    assert_eq!(csl["issued"]["date-parts"][0][0], 2022);

    let td = TempDir::new().unwrap();
    let db = Database::open(td.path().join("legacy.db")).unwrap();
    let created = db
        .create_reference_record(&MetadataUpdate {
            title: Some(p1.title.clone()),
            doi: p1.doi.clone(),
            year: p1.year,
            ..Default::default()
        })
        .unwrap();
    let legacy_items = vec![
        json!({ "id": "m1", "DOI": "10.1038/a", "title": "Alpha Lineage Tracing" }),
        json!({ "id": "m2", "DOI": "10.1038/new", "title": "Imported From Word", "issued": { "date-parts": [[2023]] } }),
    ];
    let matched = match_legacy_csl_items(&db, &legacy_items, true).unwrap();
    assert_eq!(matched[0]["matched_paper_id"], created.paper_id);
    assert_eq!(matched[0]["imported"], false);
    assert_eq!(matched[1]["imported"], true);
    assert!(matched[1]["matched_paper_id"].is_string());
}

#[test]
fn test_word_docx_starter_inject_and_remove_roundtrip() {
    let td = TempDir::new().unwrap();
    let starter = td.path().join("New LitReader Document.docx");
    create_litreader_starter_docx(&starter).unwrap();
    assert!(starter.is_file());
    assert!(is_litreader_installed_in_ooxml(&starter));

    // Re-enabling detects already_enabled == true
    let (_, already) = enable_litreader_in_docx(&starter, None, true).unwrap();
    assert!(already);

    // Removing strips LitReader cleanly while keeping document.xml intact
    let removed = remove_litreader_from_ooxml(&starter).unwrap();
    assert!(removed);
    assert!(!is_litreader_installed_in_ooxml(&starter));

    // Verify document.xml still exists and taskpanes.xml was cleaned up
    {
        let mut zin = ZipArchive::new(File::open(&starter).unwrap()).unwrap();
        assert!(zin.by_name("word/document.xml").is_ok());
        assert!(zin.by_name("word/webextensions/taskpanes.xml").is_err());
    }

    // Re-injecting into the now-clean docx succeeds with already_enabled == false
    let (_, already2) = enable_litreader_in_docx(&starter, None, false).unwrap();
    assert!(!already2);
    assert!(is_litreader_installed_in_ooxml(&starter));

    // Test coexistence with a third-party WebExtension
    let multi = td.path().join("with_other_addin.docx");
    {
        let mut zf = ZipWriter::new(File::create(&multi).unwrap());
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        zf.start_file("[Content_Types].xml", opts).unwrap();
        zf.write_all(
            br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/><Override PartName="/word/webextensions/webextension1.xml" ContentType="application/vnd.ms-office.webextension+xml"/><Override PartName="/word/webextensions/taskpanes.xml" ContentType="application/vnd.ms-office.webextensiontaskpanes+xml"/></Types>"#,
        ).unwrap();
        zf.start_file("_rels/.rels", opts).unwrap();
        zf.write_all(
            br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/><Relationship Id="rId2" Type="http://schemas.microsoft.com/office/2011/relationships/webextensiontaskpanes" Target="word/webextensions/taskpanes.xml"/></Relationships>"#,
        ).unwrap();
        zf.start_file("word/document.xml", opts).unwrap();
        zf.write_all(b"<w:document><w:body><w:p><w:r><w:t>Hello Manuscript</w:t></w:r></w:p></w:body></w:document>").unwrap();
        zf.start_file("word/webextensions/webextension1.xml", opts).unwrap();
        zf.write_all(b"<we:webextension id=\"{other}\"><we:reference id=\"other-addin-guid\"/></we:webextension>").unwrap();
        zf.start_file("word/webextensions/taskpanes.xml", opts).unwrap();
        zf.write_all(b"<wetp:taskpanes xmlns:wetp=\"http://schemas.microsoft.com/office/webextensions/taskpanes/2010/11\"><wetp:taskpane dockstate=\"right\"><wetp:webextensionref r:id=\"rId1\"/></wetp:taskpane></wetp:taskpanes>").unwrap();
        zf.start_file("word/webextensions/_rels/taskpanes.xml.rels", opts).unwrap();
        zf.write_all(b"<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><Relationship Id=\"rId1\" Type=\"http://schemas.microsoft.com/office/2011/relationships/webextension\" Target=\"webextension1.xml\"/></Relationships>").unwrap();
        zf.finish().unwrap();
    }

    let (_, already_multi) = enable_litreader_in_docx(&multi, None, true).unwrap();
    assert!(!already_multi);
    assert!(is_litreader_installed_in_ooxml(&multi));
    {
        let mut zin = ZipArchive::new(File::open(&multi).unwrap()).unwrap();
        assert!(zin.by_name("word/webextensions/webextension1.xml").is_ok());
        let mut ext2 = String::new();
        zin.by_name("word/webextensions/webextension2.xml")
            .unwrap()
            .read_to_string(&mut ext2)
            .unwrap();
        assert!(ext2.contains(MANIFEST_ID));
    }

    // Removing LitReader must leave third-party webextension1.xml and Hello Manuscript intact!
    assert!(remove_litreader_from_ooxml(&multi).unwrap());
    assert!(!is_litreader_installed_in_ooxml(&multi));
    {
        let mut zin = ZipArchive::new(File::open(&multi).unwrap()).unwrap();
        assert!(zin.by_name("word/webextensions/webextension1.xml").is_ok());
        assert!(zin.by_name("word/webextensions/webextension2.xml").is_err());
        let mut doc_txt = String::new();
        zin.by_name("word/document.xml")
            .unwrap()
            .read_to_string(&mut doc_txt)
            .unwrap();
        assert!(doc_txt.contains("Hello Manuscript"));
    }
}

#[test]
fn test_sync_folder_and_watched_folder() {
    let td = TempDir::new().unwrap();
    let pdfs_a = td.path().join("pdfs_a");
    let pdfs_b = td.path().join("pdfs_b");
    let sync_dir = td.path().join("cloud_sync");
    let watched = td.path().join("watched");
    fs::create_dir_all(&pdfs_a).unwrap();
    fs::create_dir_all(&pdfs_b).unwrap();
    fs::create_dir_all(&watched).unwrap();

    let db_a = Database::open(td.path().join("a.db")).unwrap();
    let db_b = Database::open(td.path().join("b.db")).unwrap();

    let pdf_a = pdfs_a.join("paper_a.pdf");
    fs::write(&pdf_a, sample_pdf_bytes("sync_a")).unwrap();
    let pid_a = compute_paper_id(&pdf_a).unwrap();
    db_a.upsert_paper_record(
        &pid_a,
        "paper_a.pdf",
        &pdf_a,
        4,
        false,
        None,
        Some(&MetadataUpdate {
            title: Some("Synced Paper Alpha".into()),
            doi: Some("10.1038/sync-alpha".into()),
            year: Some(2024),
            ..Default::default()
        }),
    )
    .unwrap();
    db_a.save_paper_note(&pid_a, "Original note from Device A")
        .unwrap();
    db_a.create_annotation(
        &pid_a,
        &AnnotationCreate {
            ann_type: "highlight".into(),
            page: 1,
            color: "yellow".into(),
            rects: vec![[0.1, 0.1, 0.5, 0.12]],
            selected_text: "Synced highlight".into(),
            comment: "Note A".into(),
            figure_id: None,
            panel_label: None,
        },
    )
    .unwrap();

    // Sync A -> folder
    let rep_a = sync_library_with_folder(&db_a, &sync_dir, &pdfs_a).unwrap();
    assert_eq!(rep_a.exported_papers, 1);
    assert_eq!(rep_a.exported_pdfs, 1);
    assert!(sync_dir.join("litreader_sync_manifest.json").is_file());
    assert!(sync_dir.join("papers").join(&pid_a).join("meta.json").is_file());

    // Sync folder -> Device B (brand-new DB)
    let rep_b = sync_library_with_folder(&db_b, &sync_dir, &pdfs_b).unwrap();
    assert_eq!(rep_b.imported_papers, 1);
    let papers_b = db_b.list_papers().unwrap();
    assert_eq!(papers_b.len(), 1);
    assert_eq!(papers_b[0].title, "Synced Paper Alpha");
    assert!(papers_b[0].has_pdf);
    assert!(db_b.get_paper_note(&papers_b[0].paper_id).unwrap().content.contains("Device A"));
    assert_eq!(db_b.list_annotations(&papers_b[0].paper_id).unwrap().len(), 1);

    // Watched folder listing & scanning
    fs::write(watched.join("valid_article.pdf"), sample_pdf_bytes("watched_1")).unwrap();
    fs::write(watched.join("corrupt.pdf"), b"<html>not a pdf</html>").unwrap();
    let latest = list_watched_folder_latest(&watched, 6);
    assert_eq!(latest.len(), 2);

    let copied = scan_watched_folder_new_pdfs(&db_a, &watched, &pdfs_a).unwrap();
    assert_eq!(copied.len(), 1);
    assert!(copied[0].is_file());
    // Second scan is idempotent
    let copied2 = scan_watched_folder_new_pdfs(&db_a, &watched, &pdfs_a).unwrap();
    assert!(copied2.is_empty());
}

#[test]
fn test_metadata_helpers_and_paths() {
    assert_eq!(
        clean_doi("https://doi.org/10.1016/j. devcel.2025.06.001."),
        Some("10.1016/j.devcel.2025.06.001".into())
    );
    assert_eq!(
        extract_doi_from_text("See article at doi: 10.1038/s41586-\n024-00001-1 for details."),
        Some("10.1038/s41586-024-00001-1".into())
    );
    assert_eq!(
        format_authors_display(&[
            "A One".into(),
            "B Two".into(),
            "C Three".into(),
            "D Four".into(),
            "E Five".into(),
        ]),
        "A One, B Two, C Three, D Four, E Five"
    );
    assert_eq!(
        format_authors_display(&[
            "A One".into(),
            "B Two".into(),
            "C Three".into(),
            "D Four".into(),
            "E Five".into(),
            "F Six".into(),
        ]),
        "A One, B Two, C Three, …, E Five, F Six"
    );
    assert!(title_similarity("Neural crest patterning in mouse", "Neural crest patterning in mouse!") > 0.99);
    assert!(sequence_similarity("abcdef", "abcxef") > 0.8);
    assert_eq!(
        resolve_citation_online_url("12. Smith et al. doi: 10.1038/nature12373 (2013)", "Smith", Some("2013")),
        "https://doi.org/10.1038/nature12373"
    );
    assert_eq!(
        resolve_citation_online_url("Preprint arXiv:2401.12345v2", "", None),
        "https://arxiv.org/abs/2401.12345v2"
    );
    assert!(validate_pdf_bytes(&sample_pdf_bytes("ok")).is_some());
    assert!(validate_pdf_bytes(b"<html>not pdf</html>").is_none());

    // RuntimePaths
    let detected = RuntimePaths::detect();
    assert!(detected.root_dir.exists());
    let td = TempDir::new().unwrap();
    let custom = RuntimePaths::from_root(PathBuf::from(td.path()));
    custom.ensure_dirs().unwrap();
    assert!(custom.data_dir.is_dir());
    assert!(custom.pdfs_dir.is_dir());
    assert!(custom.models_dir.is_dir());
    assert!(custom.certs_dir.is_dir());
}
