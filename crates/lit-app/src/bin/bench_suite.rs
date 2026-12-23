use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use lit_analyze::pipeline::{AnalyzeOptions, analyze_pdf_progressive};
use lit_core::db::Database;
use lit_core::models::PaperAnalysis;
use lit_core::paths::RuntimePaths;
use lit_pdf::preprint_banner::get_cleaned_pdf_bytes;
use lit_pdf::renderer::PdfEngine;

#[cfg(target_os = "windows")]
fn current_rss_mb() -> f64 {
    use std::process::Command;
    let pid = std::process::id();
    let out = Command::new("powershell")
        .args([
            "-NoProfile",
            "-Command",
            &format!("(Get-Process -Id {pid}).WorkingSet64"),
        ])
        .output();
    if let Ok(o) = out {
        if let Ok(s) = String::from_utf8(o.stdout) {
            if let Ok(bytes) = s.trim().parse::<u64>() {
                return bytes as f64 / (1024.0 * 1024.0);
            }
        }
    }
    0.0
}

#[cfg(not(target_os = "windows"))]
fn current_rss_mb() -> f64 {
    0.0
}

fn load_python_baselines(db: &Database) -> HashMap<String, PaperAnalysis> {
    let mut map = HashMap::new();
    if let Ok(papers) = db.list_papers() {
        for p in papers {
            if let Ok(Some(an)) = db.get_analysis(&p.paper_id) {
                map.insert(p.filename.clone(), an);
            }
        }
    }
    map
}

fn main() -> anyhow::Result<()> {
    let paths = RuntimePaths::detect();
    println!("=== LITREADER PURE-RUST RELEASE BENCHMARK SUITE ===");
    println!("Root: {}", paths.root_dir.display());
    println!("Idle RSS before PDFium/ONNX load: {:.1} MB", current_rss_mb());

    let t0 = Instant::now();
    let db = Database::open(&paths.db_path)?;
    let papers = db.list_papers()?;
    let db_ms = t0.elapsed().as_secs_f64() * 1000.0;
    println!(
        "DB open + list {} papers: {:.1} ms",
        papers.len(),
        db_ms
    );

    let t_fts = Instant::now();
    let fts_hits = db.list_papers_with_search(Some("gastrulation"))?;
    println!(
        "FTS5 ranked search ('gastrulation'): {} hits in {:.2} ms",
        fts_hits.len(),
        t_fts.elapsed().as_secs_f64() * 1000.0
    );

    let t_pdf = Instant::now();
    let engine = PdfEngine::new(Some(&paths.bin_dir))?;
    println!(
        "PDFium worker startup: {:.1} ms (RSS: {:.1} MB)",
        t_pdf.elapsed().as_secs_f64() * 1000.0,
        current_rss_mb()
    );

    // 1. BioRxiv banner pre-check & in-memory stripping latency
    println!("\n--- 1. Preprint Banner Stripping (In-Memory lopdf) ---");
    for fname in [
        "Cao_2019_The_single_cell_transcriptional_landscape_of.pdf",
        "Jones_2024_Spatiotemporal_lineage_tracing_reveals_the.pdf",
        "Harland_2025_A_spatiotemporal_atlas_of_mouse_gastrulation.pdf",
    ] {
        let p = paths.pdfs_dir.join(fname);
        if p.is_file() {
            let ts = Instant::now();
            let cleaned = get_cleaned_pdf_bytes(&p);
            let ms = ts.elapsed().as_secs_f64() * 1000.0;
            println!(
                "  {fname}: stripped={} ({:.1} ms)",
                cleaned.is_some(),
                ms
            );
        }
    }

    // 2. Heavy UMAP / Microscopy PDF page render latency (1.5x & 2.0x DPR, Light & Dark invert)
    println!("\n--- 2. Dense Single-Cell UMAP / Microscopy Page Render Latency ---");
    for (fname, pages_to_test) in [
        ("Cao_2019_The_single_cell_transcriptional_landscape_of.pdf", vec![1, 2, 3, 4]),
        ("Biddy_2018_Single_cell_mapping_of_lineage_and_identity.pdf", vec![1, 2, 3, 4]),
    ] {
        let p = paths.pdfs_dir.join(fname);
        if !p.is_file() {
            continue;
        }
        let mut light_times = Vec::new();
        let mut dark_times = Vec::new();
        for &pg in &pages_to_test {
            let t1 = Instant::now();
            let (w, h, _) = engine.render_page_rgba_sync(&p, pg, 1.5, 1.0, true, false)?;
            light_times.push(t1.elapsed().as_secs_f64() * 1000.0);

            let t2 = Instant::now();
            let (_, _, _) = engine.render_page_rgba_sync(&p, pg, 1.5, 1.0, true, true)?;
            dark_times.push(t2.elapsed().as_secs_f64() * 1000.0);
            println!(
                "  {fname} p.{pg} ({w}x{h}): light={:.1} ms, dark_invert={:.1} ms",
                light_times.last().unwrap(),
                dark_times.last().unwrap()
            );
        }
        let avg_l: f64 = light_times.iter().sum::<f64>() / light_times.len() as f64;
        let avg_d: f64 = dark_times.iter().sum::<f64>() / dark_times.len() as f64;
        println!("  -> avg light={avg_l:.1} ms, avg dark={avg_d:.1} ms");
    }

    // 3. Simulated 5-tab working set RSS (5 real heavy PDFs open, 3 visible+prefetch bitmaps each = 15 textures bounded by LRU)
    println!("\n--- 3. Simulated 5-Tab Heavy PDF Footprint ---");
    let five_tabs = [
        "Cao_2019_The_single_cell_transcriptional_landscape_of.pdf",
        "Biddy_2018_Single_cell_mapping_of_lineage_and_identity.pdf",
        "Chan_2019_Molecular_recording_of_mammalian_embryogenesis.pdf",
        "Guibentif_2021_Diverse_Routes_toward_Early_Somites_in_the.pdf",
        "Jones_2024_Spatiotemporal_lineage_tracing_reveals_the.pdf",
    ];
    let mut held_textures: Vec<Vec<u8>> = Vec::new();
    for fname in &five_tabs {
        let p = paths.pdfs_dir.join(fname);
        if !p.is_file() {
            continue;
        }
        let _ = engine.inspect_document(&p, true)?;
        for pg in 1..=3 {
            if let Ok((_, _, rgba)) = engine.render_page_rgba_sync(&p, pg, 1.5, 1.0, true, false) {
                held_textures.push(rgba);
                // Enforce 18-texture LRU cap just like TextureCache
                if held_textures.len() > 18 {
                    held_textures.remove(0);
                }
            }
        }
    }
    let tex_mb: f64 =
        held_textures.iter().map(|b| b.len()).sum::<usize>() as f64 / (1024.0 * 1024.0);
    println!(
        "  5 heavy PDFs open, {} cached RGBA page textures ({:.1} MB bitmap bytes), Process RSS: {:.1} MB",
        held_textures.len(),
        tex_mb,
        current_rss_mb()
    );
    drop(held_textures);

    // 4. Full-paper progressive Rust analysis (Text + Figures + ONNX YOLO + PP-OCRv4 + Verifier)
    //    compared side-by-side against Python's cached analysis_json in the copied DB!
    println!("\n--- 4. Full-Paper Analysis Benchmark (Rust vs Python Reference DB) ---");
    let py_baselines = load_python_baselines(&db);

    let corpus = [
        ("Cao_2019_The_single_cell_transcriptional_landscape_of.pdf", "Nature"),
        ("Biddy_2018_Single_cell_mapping_of_lineage_and_identity.pdf", "Nature"),
        ("Chan_2019_Molecular_recording_of_mammalian_embryogenesis.pdf", "Nature"),
        ("Guibentif_2021_Diverse_Routes_toward_Early_Somites_in_the.pdf", "Dev Cell"),
        ("Jones_2024_Spatiotemporal_lineage_tracing_reveals_the.pdf", "bioRxiv"),
        ("Schule_2023_Eomes_restricts_Brachyury_functions_at_the.pdf", "Nature Comms / Dev"),
        ("Spanjaard_2018_Simultaneous_lineage_tracing_and_cell_type.pdf", "Nat Biotech"),
        ("Ernst_2017_Chromatin_state_discovery_and_genome_annotation.pdf", "Nat Protocols"),
    ];

    println!(
        "{:<24} | {:<10} | {:>6} | {:>7} | {:>11} | {:>11} | {:>11} | {:>11} | {:>9}",
        "Paper", "Venue", "Stage1", "Total", "Figs(R/P)", "Pans(R/P)", "Ment(R/P)", "Refs(R/P)", "PassRate"
    );
    println!("{}", "-".repeat(120));

    let opts = AnalyzeOptions {
        models_dir: paths.models_dir.clone(),
        is_supplement: false,
        parent_paper_id: None,
        hide_preprint_banners: true,
        auto_ai_refine: false,
        openai_api_key: String::new(),
    };

    for (fname, venue) in &corpus {
        let p = paths.pdfs_dir.join(fname);
        if !p.is_file() {
            continue;
        }
        let short_name: String = fname.chars().take(23).collect();
        let t_start = Instant::now();
        let mut stage1_ms = 0.0f64;

        match analyze_pdf_progressive(&engine, &p, fname, &opts, |_snap, evt| {
            if evt.stage == "text_annotations" && stage1_ms == 0.0 {
                stage1_ms = t_start.elapsed().as_secs_f64() * 1000.0;
            }
        }) {
            Ok(an) => {
                let total_s = t_start.elapsed().as_secs_f64();
                let r_figs = an.figures.len();
                let r_pans: usize = an.figures.iter().map(|f| f.panels.len()).sum();
                let r_ment = an.mentions.len();
                let r_refs = an.citations.len();
                let verified = an.figures.iter().filter(|f| !f.needs_ai_refine).count();
                let pass_pct = if r_figs > 0 {
                    (verified as f64 / r_figs as f64) * 100.0
                } else {
                    100.0
                };

                let (p_figs, p_pans, p_ment, p_refs) = if let Some(py) = py_baselines.get(*fname) {
                    (
                        py.figures.len().to_string(),
                        py.figures.iter().map(|f| f.panels.len()).sum::<usize>().to_string(),
                        py.mentions.len().to_string(),
                        py.citations.len().to_string(),
                    )
                } else {
                    ("-".into(), "-".into(), "-".into(), "-".into())
                };

                println!(
                    "{:<24} | {:<10} | {:>4.0}ms | {:>6.2}s | {:>5}/{:<5} | {:>5}/{:<5} | {:>5}/{:<5} | {:>5}/{:<5} | {:>3}/{:<3} ({:>3.0}%)",
                    short_name,
                    venue,
                    stage1_ms,
                    total_s,
                    r_figs,
                    p_figs,
                    r_pans,
                    p_pans,
                    r_ment,
                    p_ment,
                    r_refs,
                    p_refs,
                    verified,
                    r_figs,
                    pass_pct
                );
            }
            Err(err) => {
                println!("{short_name:<24} | ERROR: {err}");
            }
        }
    }

    println!(
        "\nPost-ONNX-analysis Process RSS: {:.1} MB",
        current_rss_mb()
    );
    Ok(())
}
