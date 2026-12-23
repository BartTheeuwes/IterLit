//! Full-corpus head-to-head Rust vs reference analyzer parity audit (strictly READ-ONLY).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result};
use lit_analyze::pipeline::{AnalyzeOptions, analyze_pdf_progressive};
use lit_core::models::{FigureData, PaperAnalysis};
use lit_pdf::PdfEngine;
use rusqlite::{Connection, OpenFlags};
use serde::Serialize;

fn bbox_iou(a: [f32; 4], b: [f32; 4]) -> f32 {
    let ix0 = a[0].max(b[0]);
    let iy0 = a[1].max(b[1]);
    let ix1 = a[2].min(b[2]);
    let iy1 = a[3].min(b[3]);
    let iw = (ix1 - ix0).max(0.0);
    let ih = (iy1 - iy0).max(0.0);
    let inter = iw * ih;
    let aa = (a[2] - a[0]).max(0.0) * (a[3] - a[1]).max(0.0);
    let ba = (b[2] - b[0]).max(0.0) * (b[3] - b[1]).max(0.0);
    let uni = aa + ba - inter;
    if uni <= 1e-6 { 0.0 } else { inter / uni }
}

#[derive(Debug, Serialize)]
struct FigDiff {
    id: String,
    label: String,
    py_page: usize,
    rs_page: usize,
    py_cap_page: usize,
    rs_cap_page: usize,
    bbox_iou: f32,
    py_bbox: [f32; 4],
    rs_bbox: [f32; 4],
    py_cap_len: usize,
    rs_cap_len: usize,
    py_expected: Vec<String>,
    rs_expected: Vec<String>,
    py_panels: Vec<String>,
    rs_panels: Vec<String>,
    panel_mean_iou: f32,
    panel_low_iou: Vec<(String, f32)>,
    py_needs_ai: bool,
    rs_needs_ai: bool,
}

#[derive(Debug, Serialize)]
struct PaperDiff {
    paper_id: String,
    filename: String,
    is_supplement: bool,
    elapsed_ms: u128,
    py_figs: usize,
    rs_figs: usize,
    missing_figs: Vec<String>,
    extra_figs: Vec<String>,
    page_mismatches: Vec<String>,
    low_fig_iou: Vec<(String, f32)>,
    mean_fig_iou: f32,
    expected_exact_matches: usize,
    expected_diffs: Vec<(String, Vec<String>, Vec<String>)>,
    panel_label_exact_matches: usize,
    panel_mean_iou: f32,
    low_panel_iou_count: usize,
    py_mentions: usize,
    rs_mentions: usize,
    py_resolved_mentions: usize,
    rs_resolved_mentions: usize,
    py_cites: usize,
    rs_cites: usize,
    py_cite_mentions: usize,
    rs_cite_mentions: usize,
    py_acronyms: usize,
    rs_acronyms: usize,
    fig_diffs: Vec<FigDiff>,
}

fn norm_set(v: &[String]) -> Vec<String> {
    let mut s: Vec<String> = v
        .iter()
        .map(|x| x.trim().to_ascii_lowercase())
        .filter(|x| !x.is_empty() && x != "full")
        .collect();
    s.sort();
    s.dedup();
    s
}

fn non_full_panels(f: &FigureData) -> HashMap<String, [f32; 4]> {
    let mut m = HashMap::new();
    for p in &f.panels {
        let nl = if p.norm_label.trim().is_empty() {
            p.label.trim().to_ascii_lowercase()
        } else {
            p.norm_label.trim().to_ascii_lowercase()
        };
        if nl != "full" && !nl.is_empty() {
            m.insert(nl, p.bbox);
        }
    }
    m
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let include_supps = args.iter().any(|a| a == "--all");
    let filters: Vec<String> = args
        .windows(2)
        .find(|w| w[0] == "--filter")
        .map(|w| {
            w[1].split(',')
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let out_path = args
        .windows(2)
        .find(|w| w[0] == "--out")
        .map(|w| PathBuf::from(&w[1]))
        .unwrap_or_else(|| std::env::temp_dir().join("iterlit_parity_audit.json"));

    let root = std::env::var_os("ITERLIT_ROOT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let py_db = args
        .windows(2)
        .find(|w| w[0] == "--ref-db")
        .map(|w| PathBuf::from(&w[1]))
        .unwrap_or_else(|| root.join("data").join("iterlit.db"));

    // Ensure ORT finds bin/onnxruntime.dll
    let ort_dll = root.join("bin").join("onnxruntime.dll");
    if ort_dll.is_file() && std::env::var_os("ORT_DYLIB_PATH").is_none() {
        unsafe { std::env::set_var("ORT_DYLIB_PATH", &ort_dll) };
    }

    let engine = PdfEngine::new(Some(&root.join("bin"))).context("Failed loading PDFium")?;
    let conn = Connection::open_with_flags(&py_db, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("Failed opening read-only {}", py_db.display()))?;

    let mut stmt = conn.prepare(
        "SELECT paper_id, filename, filepath, is_supplement, parent_paper_id, analysis_json
         FROM papers
         WHERE analysis_json IS NOT NULL
         ORDER BY is_supplement ASC, filename ASC",
    )?;
    let rows: Vec<(String, String, String, bool, Option<String>, String)> = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3).unwrap_or(0) != 0,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, String>(5)?,
            ))
        })?
        .filter_map(|r| r.ok())
        .filter(|(_, fn_str, _, is_supp, _, _)| {
            (include_supps || !*is_supp)
                && (filters.is_empty()
                    || filters
                        .iter()
                        .any(|f| fn_str.to_ascii_lowercase().contains(f)))
        })
        .collect();

    println!(
        "Starting full Rust vs Python parity audit across {} papers (include_supps={})...",
        rows.len(),
        include_supps
    );

    let mut results = Vec::new();
    let total_t0 = Instant::now();

    for (idx, (pid, filename, filepath, is_supp, parent_id, py_json)) in rows.iter().enumerate() {
        let pdf_path = Path::new(filepath);
        if !pdf_path.is_file() {
            eprintln!("[{}/{}] SKIP missing PDF: {}", idx + 1, rows.len(), filename);
            continue;
        }
        let py: PaperAnalysis = match serde_json::from_str(py_json) {
            Ok(a) => a,
            Err(err) => {
                eprintln!("[{}/{}] SKIP bad py json {}: {}", idx + 1, rows.len(), filename, err);
                continue;
            }
        };

        let opts = AnalyzeOptions {
            models_dir: root.join("data").join("models"),
            is_supplement: *is_supp,
            parent_paper_id: parent_id.clone(),
            hide_preprint_banners: true,
            auto_ai_refine: false,
            openai_api_key: String::new(),
        };

        let t0 = Instant::now();
        let rs = match analyze_pdf_progressive(&engine, pdf_path, pid, &opts, |_, _| {}) {
            Ok(a) => a,
            Err(err) => {
                eprintln!("[{}/{}] ERROR analyzing {}: {err:#}", idx + 1, rows.len(), filename);
                continue;
            }
        };
        let elapsed_ms = t0.elapsed().as_millis();

        // Exclude supplement figures that were attached into parent paper's Python analysis
        let py_own_figs: Vec<&FigureData> = py
            .figures
            .iter()
            .filter(|f| *is_supp || !f.source_is_supplement)
            .collect();
        let rs_own_figs: Vec<&FigureData> = rs
            .figures
            .iter()
            .filter(|f| *is_supp || !f.source_is_supplement)
            .collect();

        let py_map: HashMap<&str, &FigureData> =
            py_own_figs.iter().map(|f| (f.id.as_str(), *f)).collect();
        let rs_map: HashMap<&str, &FigureData> =
            rs_own_figs.iter().map(|f| (f.id.as_str(), *f)).collect();

        let mut missing_figs = Vec::new();
        let mut extra_figs = Vec::new();
        let mut page_mismatches = Vec::new();
        let mut low_fig_iou = Vec::new();
        let mut expected_diffs = Vec::new();
        let mut fig_diffs = Vec::new();
        let mut fig_ious = Vec::new();
        let mut all_panel_ious = Vec::new();
        let mut expected_exact = 0usize;
        let mut panel_label_exact = 0usize;
        let mut low_panel_iou_count = 0usize;

        for pf in &py_own_figs {
            if let Some(rf) = rs_map.get(pf.id.as_str()) {
                let iou = if pf.page == rf.page {
                    bbox_iou(pf.bbox, rf.bbox)
                } else {
                    0.0
                };
                fig_ious.push(iou);
                if pf.page != rf.page {
                    page_mismatches.push(format!("{}(py:p{} rs:p{})", pf.id, pf.page, rf.page));
                }
                if iou < 0.75 {
                    low_fig_iou.push((pf.id.clone(), (iou * 100.0).round() / 100.0));
                }

                let py_exp = norm_set(&pf.expected_panels);
                let rs_exp = norm_set(&rf.expected_panels);
                if py_exp == rs_exp {
                    expected_exact += 1;
                } else {
                    expected_diffs.push((pf.id.clone(), py_exp.clone(), rs_exp.clone()));
                }

                let py_pmap = non_full_panels(pf);
                let rs_pmap = non_full_panels(rf);
                let mut py_pl: Vec<String> = py_pmap.keys().cloned().collect();
                let mut rs_pl: Vec<String> = rs_pmap.keys().cloned().collect();
                py_pl.sort();
                rs_pl.sort();
                if py_pl == rs_pl {
                    panel_label_exact += 1;
                }

                let mut p_ious = Vec::new();
                let mut p_low = Vec::new();
                for (lbl, pb) in &py_pmap {
                    if let Some(rb) = rs_pmap.get(lbl) {
                        let piou = if pf.page == rf.page {
                            bbox_iou(*pb, *rb)
                        } else {
                            0.0
                        };
                        p_ious.push(piou);
                        all_panel_ious.push(piou);
                        if piou < 0.65 {
                            low_panel_iou_count += 1;
                            p_low.push((lbl.clone(), (piou * 100.0).round() / 100.0));
                        }
                    }
                }
                let pm_iou = if p_ious.is_empty() {
                    1.0
                } else {
                    p_ious.iter().sum::<f32>() / p_ious.len() as f32
                };

                fig_diffs.push(FigDiff {
                    id: pf.id.clone(),
                    label: pf.label.clone(),
                    py_page: pf.page,
                    rs_page: rf.page,
                    py_cap_page: pf.caption_page,
                    rs_cap_page: rf.caption_page,
                    bbox_iou: (iou * 1000.0).round() / 1000.0,
                    py_bbox: pf.bbox,
                    rs_bbox: rf.bbox,
                    py_cap_len: pf.caption.len(),
                    rs_cap_len: rf.caption.len(),
                    py_expected: py_exp,
                    rs_expected: rs_exp,
                    py_panels: py_pl,
                    rs_panels: rs_pl,
                    panel_mean_iou: (pm_iou * 1000.0).round() / 1000.0,
                    panel_low_iou: p_low,
                    py_needs_ai: pf.needs_ai_refine,
                    rs_needs_ai: rf.needs_ai_refine,
                });
            } else {
                missing_figs.push(format!("{}(p{})", pf.id, pf.page));
            }
        }
        for rf in &rs_own_figs {
            if !py_map.contains_key(rf.id.as_str()) {
                extra_figs.push(format!("{}(p{})", rf.id, rf.page));
            }
        }

        let mean_fig_iou = if fig_ious.is_empty() {
            1.0
        } else {
            fig_ious.iter().sum::<f32>() / fig_ious.len() as f32
        };
        let panel_mean_iou = if all_panel_ious.is_empty() {
            1.0
        } else {
            all_panel_ious.iter().sum::<f32>() / all_panel_ious.len() as f32
        };

        let py_own_ids: HashSet<&str> = py_map.keys().copied().collect();
        let rs_own_ids: HashSet<&str> = rs_map.keys().copied().collect();
        let py_res_m = py
            .mentions
            .iter()
            .filter(|m| {
                m.resolved_figure_id
                    .as_deref()
                    .is_some_and(|id| py_own_ids.contains(id))
            })
            .count();
        let rs_res_m = rs
            .mentions
            .iter()
            .filter(|m| {
                m.resolved_figure_id
                    .as_deref()
                    .is_some_and(|id| rs_own_ids.contains(id))
            })
            .count();

        println!(
            "[{:2}/{}] {:42} {:5}ms | Figs {:2}/{:2} IoU={:.2} miss={:?} extra={:?} | PanIoU={:.2} | Ment {:3}/{:3} | Cite {:3}/{:3} ({:3}/{:3}) | Acr {:2}/{:2}",
            idx + 1,
            rows.len(),
            filename.chars().take(42).collect::<String>(),
            elapsed_ms,
            rs_own_figs.len(),
            py_own_figs.len(),
            mean_fig_iou,
            missing_figs,
            extra_figs,
            panel_mean_iou,
            rs.mentions.len(),
            py.mentions.len(),
            rs.citations.len(),
            py.citations.len(),
            rs.citation_mentions.len(),
            py.citation_mentions.len(),
            rs.acronyms.len(),
            py.acronyms.len(),
        );

        results.push(PaperDiff {
            paper_id: pid.clone(),
            filename: filename.clone(),
            is_supplement: *is_supp,
            elapsed_ms,
            py_figs: py_own_figs.len(),
            rs_figs: rs_own_figs.len(),
            missing_figs,
            extra_figs,
            page_mismatches,
            low_fig_iou,
            mean_fig_iou: (mean_fig_iou * 1000.0).round() / 1000.0,
            expected_exact_matches: expected_exact,
            expected_diffs,
            panel_label_exact_matches: panel_label_exact,
            panel_mean_iou: (panel_mean_iou * 1000.0).round() / 1000.0,
            low_panel_iou_count,
            py_mentions: py.mentions.len(),
            rs_mentions: rs.mentions.len(),
            py_resolved_mentions: py_res_m,
            rs_resolved_mentions: rs_res_m,
            py_cites: py.citations.len(),
            rs_cites: rs.citations.len(),
            py_cite_mentions: py.citation_mentions.len(),
            rs_cite_mentions: rs.citation_mentions.len(),
            py_acronyms: py.acronyms.len(),
            rs_acronyms: rs.acronyms.len(),
            fig_diffs,
        });
    }

    if let Some(parent) = out_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    std::fs::write(&out_path, serde_json::to_string_pretty(&results)?)?;
    println!(
        "\nDONE {} papers in {:.1}s -> {}",
        results.len(),
        total_t0.elapsed().as_secs_f32(),
        out_path.display()
    );
    Ok(())
}
