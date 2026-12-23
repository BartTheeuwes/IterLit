pub mod alerts;
pub mod backup;
pub mod citation_styles;
pub mod db;
pub mod importers;
pub mod metadata;
pub mod model_assets;
pub mod models;
pub mod oa_download;
pub mod paths;
pub mod rename;
pub mod sync;
pub mod word_docx;
pub mod word_setup;

#[cfg(test)]
mod tests;

pub use alerts::{
    RetractionMatch, check_library_alerts, check_papers_retractions_only,
    is_non_journal_published_candidate, is_preprint_doi_or_journal,
    parse_crossref_retraction_info, parse_europepmc_retraction_info,
};
pub use backup::{create_rolling_backup, ensure_daily_backup, get_backups_dir, list_backups};
pub use citation_styles::{
    ParsedAuthor, abbreviate_journal_title, format_bibliography_entry, format_bibliography_list,
    format_bibliography_list_with_dir, format_document_citations,
    format_document_citations_with_dir, format_intext_citation_list, get_paper_authors,
    get_style_info, get_style_info_with_dir, get_styles_dir, import_local_csl_file,
    install_csl_style, invalidate_style_cache, list_installed_custom_styles, list_styles,
    list_styles_with_dir, match_legacy_csl_items, paper_to_csl_json, parse_author_name,
    remove_installed_csl_style, search_csl_catalog, set_styles_dir, short_authors_display,
};
pub use db::{BulkActionResult, Database, SearchHit, compute_paper_id, matches_smart_rules};
pub use importers::{
    ImportReferencesOptions, ParsedReference, format_bibtex, format_library_bibtex,
    format_library_ris, format_ris, import_references_into_db,
    import_references_into_db_with_options, import_references_with_options, parse_bibtex,
    parse_references_file, parse_ris,
};
pub use metadata::{
    USER_AGENT, VerifyMetadataResult, clean_doi, extract_arxiv_from_text, extract_doi_from_text,
    extract_pmcid_from_text, extract_pmid_from_text, fetch_by_doi, format_authors_compact_str,
    format_authors_display, resolve_citation_online_url, resolve_citation_reference,
    search_metadata_online, sequence_similarity, title_similarity, verify_paper_metadata,
};
pub use model_assets::{
    DEFAULT_MODELS_BUNDLE_URL, ModelDownloadProgress, ModelFileSpec, ModelFileStatus,
    PanelModelsStatus, REQUIRED_PANEL_MODELS, download_and_install_panel_models,
    inspect_panel_models, install_panel_models_from_zip, resolve_models_bundle_url,
    resolve_writable_models_dir,
};
pub use models::*;
pub use oa_download::{download_open_access_paper, validate_pdf_bytes};
pub use paths::RuntimePaths;
pub use rename::{
    RenamePdfResult, build_clean_pdf_filename, rename_paper_pdf_clean, rename_paper_pdf_detailed,
};
pub use sync::{
    WatchedFolderFile, list_watched_folder_latest, scan_watched_folder_new_pdfs,
    sync_library_with_folder,
};
pub use word_docx::{
    MANIFEST_ID, MANIFEST_VERSION, NormalTemplateStatus, create_litreader_starter_docx,
    enable_litreader_in_docx, find_normal_template_path, get_normal_template_status,
    install_litreader_in_normal_template, is_litreader_installed_in_ooxml, is_word_running,
    remove_litreader_from_normal_template, remove_litreader_from_ooxml,
};
pub use word_setup::{
    EMBEDDED_ITERLIT_DOTM, GLOBAL_WORD_PLUGIN_FILENAME, GlobalWordPluginStatus, WordOneClickResult,
    WordSetupStatus, clear_word_wef_cache, find_word_startup_dir, generate_localhost_tls_cert,
    get_global_word_plugin_status, get_word_setup_status, install_global_word_plugin,
    install_global_word_plugin_to_dir, is_localhost_cert_trusted, is_word_manifest_registered,
    register_word_manifest, remove_all_word_integrations, remove_global_word_plugin,
    remove_global_word_plugin_from_dir, run_one_click_word_setup, trust_localhost_cert,
    unregister_word_manifest,
};
