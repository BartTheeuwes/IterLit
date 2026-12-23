#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

mod app;
mod citation_graph_view;
mod command_palette;
mod drawers;
mod hover_card;
mod icons;
mod inspector_panel;
mod library_view;
mod modals;
mod notes_hub;
mod os_integration;
mod panel_editor_modal;
mod reader_view;
mod theme;
mod word_sidebar;

use std::sync::Arc;

use egui::{IconData, Vec2, ViewportBuilder};
use lit_core::paths::RuntimePaths;
use tracing_subscriber::EnvFilter;

use crate::app::LitReaderApp;
use crate::os_integration::{
    SingleInstanceGuard, SingleInstanceStatus, WindowState, build_fallback_icon_rgba,
    extract_pdf_args,
};

fn load_window_icon(assets_dir: &std::path::Path) -> Option<Arc<IconData>> {
    let png = assets_dir.join("icon.png");
    if png.is_file() {
        if let Ok(img) = image::open(&png) {
            let rgba = img.to_rgba8();
            let (w, h) = rgba.dimensions();
            return Some(Arc::new(IconData {
                rgba: rgba.into_raw(),
                width: w,
                height: h,
            }));
        }
    }
    let (rgba, width, height) = build_fallback_icon_rgba();
    Some(Arc::new(IconData {
        rgba,
        width,
        height,
    }))
}

fn append_crash_log(data_dir: &std::path::Path, message: &str) {
    let log_path = data_dir.join("iterlit_crash.log");
    let ts = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
    {
        use std::io::Write;
        let _ = writeln!(file, "[{ts}] {message}");
    }
}

fn install_panic_hook(data_dir: std::path::PathBuf) {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        append_crash_log(&data_dir, &format!("PANIC: {info}"));
        default_hook(info);
    }));
}

fn main() -> eframe::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_target(false)
        .init();

    // Ensure rustls ring CryptoProvider is installed once before any reqwest / HTTPS bridge call.
    lit_bridge::tls::ensure_rustls_crypto_provider();

    let args: Vec<String> = std::env::args().skip(1).collect();
    let start_hidden = args.iter().any(|a| a == "--hidden" || a == "--background");
    let smoke_test = args.iter().any(|a| a == "--smoke-test");
    let screenshot_dir: Option<std::path::PathBuf> = args
        .windows(2)
        .find(|w| w[0] == "--screenshot-tour")
        .map(|w| std::path::PathBuf::from(&w[1]));
    let cli_pdfs = extract_pdf_args(
        args.iter()
            .filter(|a| !a.starts_with('-'))
            .cloned()
            .collect::<Vec<_>>(),
    );

    let paths = RuntimePaths::detect();
    let _ = paths.ensure_dirs();
    install_panic_hook(paths.data_dir.clone());

    if smoke_test {
        // Headless boot verification: DB + PDFium + ONNX models check, then exit cleanly.
        let db = lit_core::db::Database::open(&paths.db_path)
            .expect("smoke-test: failed opening database");
        let papers = db.list_papers().expect("smoke-test: failed listing papers");
        let engine = lit_pdf::PdfEngine::new(Some(&paths.bin_dir))
            .expect("smoke-test: failed loading pdfium");
        drop(engine);
        println!(
            "SMOKE_TEST_RESULT=PASS papers={} db={}",
            papers.len(),
            paths.db_path.display()
        );
        return Ok(());
    }

    // If a healthy primary instance is already running, forward CLI PDFs & focus signal and exit
    // before initializing the GPU backend. (The new listener is bound inside the app creator below
    // so a failed GPU init can never leave a zombie single-instance listener behind.)
    if screenshot_dir.is_none()
        && SingleInstanceGuard::try_forward_existing(&paths.data_dir, &cli_pdfs)
    {
        return Ok(());
    }

    let win_state = WindowState::load(&paths.data_dir);
    let mut viewport = ViewportBuilder::default()
        .with_title("IterLit")
        .with_inner_size(if screenshot_dir.is_some() {
            Vec2::new(1440.0, 900.0)
        } else {
            Vec2::new(win_state.width, win_state.height)
        })
        .with_min_inner_size(Vec2::new(960.0, 620.0))
        .with_maximized(if screenshot_dir.is_some() {
            false
        } else {
            win_state.maximized
        })
        .with_visible(!start_hidden);

    if screenshot_dir.is_none() {
        if let (Some(x), Some(y)) = (win_state.x, win_state.y) {
            viewport = viewport.with_position(egui::Pos2::new(x, y));
        }
    }
    if let Some(icon) = load_window_icon(&paths.assets_dir) {
        viewport = viewport.with_icon(icon);
    }

    #[allow(unused_mut)]
    let mut native_options = eframe::NativeOptions {
        viewport,
        // Keep eframe UI persistence inside IterLit's data/ directory.
        persistence_path: Some(paths.data_dir.join("eframe_state.ron")),
        ..Default::default()
    };

    // On Windows, prefer DirectX 12 (with OpenGL fallback) unless WGPU_BACKEND is explicitly set.
    // Some Windows Intel UHD Graphics Vulkan drivers hang indefinitely during swapchain creation.
    #[cfg(target_os = "windows")]
    if std::env::var_os("WGPU_BACKEND").is_none() {
        if let eframe::egui_wgpu::WgpuSetup::CreateNew(ref mut create_new) =
            native_options.wgpu_options.wgpu_setup
        {
            create_new.instance_descriptor.backends =
                eframe::wgpu::Backends::DX12 | eframe::wgpu::Backends::GL;
        }
    }

    let crash_data_dir = paths.data_dir.clone();
    let result = eframe::run_native(
        "IterLit",
        native_options,
        Box::new(move |cc| {
            let single_instance = if screenshot_dir.is_some() {
                None
            } else {
                match SingleInstanceGuard::acquire(&paths.data_dir, &cli_pdfs) {
                    Ok(SingleInstanceStatus::Primary(guard)) => Some(guard),
                    Ok(SingleInstanceStatus::SecondaryForwarded) | Err(_) => None,
                }
            };
            let mut app = LitReaderApp::new(cc, paths, single_instance, cli_pdfs);
            if let Some(dir) = screenshot_dir {
                app.enable_screenshot_tour(dir, &cc.egui_ctx);
            }
            Ok(Box::new(app))
        }),
    );

    if let Err(ref err) = result {
        append_crash_log(&crash_data_dir, &format!("eframe::run_native failed: {err}"));
    }
    result
}
