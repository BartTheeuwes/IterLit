//! Native OS integration for LitReader RS:
//! - System tray icon & context menu (`tray-icon` + `muda`)
//! - Cross-platform start-at-login registration (isolated from legacy Electron LitReader)
//! - Lightweight localhost single-instance guard & CLI PDF forwarding
//! - Staggered external browser URL launcher
//! - Window geometry persistence (`window-state-rs.json`)

use std::{
    fs,
    io::{BufRead, BufReader, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use anyhow::{Context, Result};
use crossbeam_channel::{Receiver, Sender, unbounded};
use muda::{CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use serde::{Deserialize, Serialize};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

/// Auto-start registry / LaunchAgent identifier for IterLit.
pub const AUTO_START_APP_NAME: &str = "IterLit";
#[cfg(target_os = "windows")]
const LEGACY_AUTO_START_APP_NAME: &str = "LitReaderRS";
/// Distinct lock/port file inside `data_dir` for the single-instance localhost IPC listener.
const SINGLE_INSTANCE_PORT_FILE: &str = "single-instance-port.txt";
/// Protocol greeting ensuring we only forward to a genuine LitReader RS process.
const IPC_MAGIC_HEADER: &str = "LITREADER_RS_SINGLE_INSTANCE_V1";
const IPC_MAGIC_ACK: &str = "LITREADER_RS_OK";
/// Distinct window state file name inside `data_dir`.
const WINDOW_STATE_FILE: &str = "window-state-rs.json";
/// Hard cap on URLs opened in a single batch (mirrors Electron `desktop/main.js`).
const MAX_STAGGERED_URLS: usize = 50;
/// Delay between consecutive `open::that_detached` launches so browsers accept every tab.
const STAGGER_DELAY_MS: u64 = 130;

/// High-level commands emitted by the system tray icon and its context menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayCommand {
    ShowWindow,
    ToggleCloseToTray(bool),
    ToggleStartAtLogin(bool),
    OpenPdfsFolder,
    Quit,
}

/// Manages the native system tray icon and its context menu.
pub struct TrayController {
    _tray: TrayIcon,
    _menu: Menu,
    show_id: MenuId,
    close_to_tray_item: CheckMenuItem,
    start_at_login_item: CheckMenuItem,
    open_pdfs_id: MenuId,
    quit_id: MenuId,
}

impl TrayController {
    /// Attempt to create a native system tray icon and context menu.
    ///
    /// Gracefully returns `None` in headless/CI environments or if OS tray setup fails.
    pub fn new(assets_dir: &Path, close_to_tray: bool, start_at_login: bool) -> Option<Self> {
        if is_headless_env() {
            return None;
        }

        let icon = load_or_build_tray_icon(assets_dir)?;

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let show_item = MenuItem::new("Open IterLit", true, None);
            let sep_1 = PredefinedMenuItem::separator();
            let close_to_tray_item = CheckMenuItem::new(
                "Keep running in tray when closed",
                true,
                close_to_tray,
                None,
            );
            let start_at_login_item = CheckMenuItem::new(
                "Start silently in background at login",
                true,
                start_at_login,
                None,
            );
            let sep_2 = PredefinedMenuItem::separator();
            let open_pdfs_item = MenuItem::new("Open PDFs Folder", true, None);
            let sep_3 = PredefinedMenuItem::separator();
            let quit_item = MenuItem::new("Quit IterLit Completely", true, None);

            let show_id = show_item.id().clone();
            let open_pdfs_id = open_pdfs_item.id().clone();
            let quit_id = quit_item.id().clone();

            let menu = Menu::new();
            menu.append_items(&[
                &show_item,
                &sep_1,
                &close_to_tray_item,
                &start_at_login_item,
                &sep_2,
                &open_pdfs_item,
                &sep_3,
                &quit_item,
            ])
            .ok()?;

            let tray = TrayIconBuilder::new()
                .with_tooltip(
                    "IterLit — Running in background (Browser Extension & Word Add-in active)",
                )
                .with_icon(icon)
                .with_menu(Box::new(menu.clone()))
                .with_menu_on_left_click(false)
                .build()
                .ok()?;

            Some(Self {
                _tray: tray,
                _menu: menu,
                show_id,
                close_to_tray_item,
                start_at_login_item,
                open_pdfs_id,
                quit_id,
            })
        }));

        match result {
            Ok(Some(ctrl)) => Some(ctrl),
            Ok(None) => {
                tracing::warn!("Could not initialize native system tray; continuing without tray");
                None
            }
            Err(_) => {
                tracing::warn!("System tray initialization panicked in headless/unsupported environment");
                None
            }
        }
    }

    /// Synchronize tray menu checkboxes when settings change from inside the app UI.
    pub fn sync_checks(&self, close_to_tray: bool, start_at_login: bool) {
        self.close_to_tray_item.set_checked(close_to_tray);
        self.start_at_login_item.set_checked(start_at_login);
    }

    /// Drain all pending tray icon and tray menu events into [`TrayCommand`]s.
    pub fn poll_commands(&self) -> Vec<TrayCommand> {
        let mut cmds = Vec::new();
        let mut saw_show = false;

        for event in TrayIconEvent::receiver().try_iter() {
            match event {
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                }
                | TrayIconEvent::DoubleClick {
                    button: MouseButton::Left,
                    ..
                } => {
                    if !saw_show {
                        saw_show = true;
                        cmds.push(TrayCommand::ShowWindow);
                    }
                }
                _ => {}
            }
        }

        for event in MenuEvent::receiver().try_iter() {
            if event.id == self.show_id {
                if !saw_show {
                    saw_show = true;
                    cmds.push(TrayCommand::ShowWindow);
                }
            } else if event.id == *self.close_to_tray_item.id() {
                cmds.push(TrayCommand::ToggleCloseToTray(
                    self.close_to_tray_item.is_checked(),
                ));
            } else if event.id == *self.start_at_login_item.id() {
                cmds.push(TrayCommand::ToggleStartAtLogin(
                    self.start_at_login_item.is_checked(),
                ));
            } else if event.id == self.open_pdfs_id {
                cmds.push(TrayCommand::OpenPdfsFolder);
            } else if event.id == self.quit_id {
                cmds.push(TrayCommand::Quit);
            }
        }

        cmds
    }
}

fn is_headless_env() -> bool {
    if std::env::var("ITERLIT_HEADLESS")
        .or_else(|_| std::env::var("LITREADER_HEADLESS"))
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
    {
        return true;
    }
    #[cfg(target_os = "linux")]
    {
        let has_display = std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty());
        let has_wayland = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
        if !has_display && !has_wayland {
            return true;
        }
    }
    false
}

/// Load `assets_dir/icon.png` via the `image` crate or fall back to a crisp 32x32 indigo-teal icon.
fn load_or_build_tray_icon(assets_dir: &Path) -> Option<Icon> {
    let icon_path = assets_dir.join("icon.png");
    if icon_path.is_file()
        && let Ok(img) = image::open(&icon_path)
    {
        let rgba = if img.width() > 64 || img.height() > 64 {
            img.resize_exact(32, 32, image::imageops::FilterType::Lanczos3)
                .into_rgba8()
        } else {
            img.into_rgba8()
        };
        let (w, h) = rgba.dimensions();
        if let Ok(icon) = Icon::from_rgba(rgba.into_raw(), w, h) {
            return Some(icon);
        }
    }

    let (rgba, w, h) = build_fallback_icon_rgba();
    Icon::from_rgba(rgba, w, h).ok()
}

/// Generate a crisp 32x32 indigo-to-teal rounded-square IterLit pictogram fallback icon
/// (a folded document page inside a circular iteration ring).
pub fn build_fallback_icon_rgba() -> (Vec<u8>, u32, u32) {
    const SIZE: u32 = 32;
    let mut buf = vec![0u8; (SIZE * SIZE * 4) as usize];

    let (r0, g0, b0) = (79.0_f32, 70.0_f32, 229.0_f32);
    let (r1, g1, b1) = (13.0_f32, 148.0_f32, 136.0_f32);

    let half = (SIZE as f32 - 1.0) * 0.5;
    let box_half = 14.5_f32;
    let corner_r = 6.5_f32;

    for y in 0..SIZE {
        for x in 0..SIZE {
            let px = x as f32 - half;
            let py = y as f32 - half;

            let qx = px.abs() - (box_half - corner_r);
            let qy = py.abs() - (box_half - corner_r);
            let outside = qx.max(0.0).hypot(qy.max(0.0));
            let inside = qx.max(qy).min(0.0);
            let sdf = outside + inside - corner_r;

            let alpha_f = (0.75 - sdf).clamp(0.0, 1.0);
            if alpha_f <= 0.0 {
                continue;
            }

            let t = ((x + y) as f32 / ((SIZE - 1) * 2) as f32).clamp(0.0, 1.0);
            let mut r = r0 + (r1 - r0) * t;
            let mut g = g0 + (g1 - g0) * t;
            let mut b = b0 + (b1 - b0) * t;

            // Orbiting circular iteration ring (two arcs)
            let dist = px.hypot(py);
            let ang = py.atan2(px).to_degrees();
            let in_ring = (dist - 11.4).abs() <= 1.25
                && !((ang > -32.0 && ang < 16.0) || (ang > 148.0 && ang <= 180.0) || ang < -164.0);

            // Centered folded-corner page
            let in_page = (11..=20).contains(&x)
                && (10..=21).contains(&y)
                && !((x as i32 - 17) + (13 - y as i32) > 3);
            let in_line = in_page
                && (13..=18).contains(&x)
                && (y == 15 || (y == 18 && x <= 17));

            if in_ring || (in_page && !in_line) {
                r = 255.0;
                g = 255.0;
                b = 255.0;
            }

            let idx = ((y * SIZE + x) * 4) as usize;
            buf[idx] = r.round() as u8;
            buf[idx + 1] = g.round() as u8;
            buf[idx + 2] = b.round() as u8;
            buf[idx + 3] = (alpha_f * 255.0).round() as u8;
        }
    }

    (buf, SIZE, SIZE)
}

/// Enable or disable starting IterLit silently (`--hidden`) at OS login.
pub fn set_auto_start_login(enabled: bool) -> Result<()> {
    let exe_path = std::env::current_exe().context("Could not determine current executable path")?;

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        use std::process::Command;

        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";

        // Clean up any legacy pre-rebrand startup entry
        let _ = Command::new("reg.exe")
            .args(["delete", RUN_KEY, "/v", LEGACY_AUTO_START_APP_NAME, "/f"])
            .creation_flags(CREATE_NO_WINDOW)
            .output();

        if enabled {
            let cmd_val = format!("\"{}\" --hidden", exe_path.display());
            let output = Command::new("reg.exe")
                .args([
                    "add",
                    RUN_KEY,
                    "/v",
                    AUTO_START_APP_NAME,
                    "/t",
                    "REG_SZ",
                    "/d",
                    &cmd_val,
                    "/f",
                ])
                .creation_flags(CREATE_NO_WINDOW)
                .output()
                .context("Failed to execute reg.exe to add auto-start entry")?;

            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                anyhow::bail!("reg.exe add failed: {}", stderr.trim());
            }
        } else {
            let output = Command::new("reg.exe")
                .args(["delete", RUN_KEY, "/v", AUTO_START_APP_NAME, "/f"])
                .creation_flags(CREATE_NO_WINDOW)
                .output()
                .context("Failed to execute reg.exe to remove auto-start entry")?;

            // Deleting an already-absent registry value is a clean no-op.
            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr).to_ascii_lowercase();
                let stdout = String::from_utf8_lossy(&output.stdout).to_ascii_lowercase();
                let missing = stderr.contains("unable to find")
                    || stdout.contains("unable to find")
                    || stderr.contains("cannot find");
                if !missing {
                    anyhow::bail!("reg.exe delete failed: {}", stderr.trim());
                }
            }
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    {
        let base_dirs =
            directories::BaseDirs::new().context("Could not locate user home directory")?;
        let agents_dir = base_dirs.home_dir().join("Library").join("LaunchAgents");
        let _ = fs::remove_file(agents_dir.join("com.litreader.rs.plist"));
        let plist_path = agents_dir.join("app.iterlit.desktop.plist");

        if enabled {
            fs::create_dir_all(&agents_dir)?;
            let plist = format_macos_launch_agent_plist(&exe_path);
            fs::write(&plist_path, plist)?;
        } else if plist_path.exists() {
            fs::remove_file(&plist_path)?;
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    {
        let base_dirs =
            directories::BaseDirs::new().context("Could not locate XDG config directory")?;
        let autostart_dir = base_dirs.config_dir().join("autostart");
        let _ = fs::remove_file(autostart_dir.join("litreader-rs.desktop"));
        let desktop_path = autostart_dir.join("iterlit.desktop");

        if enabled {
            fs::create_dir_all(&autostart_dir)?;
            let entry = format_linux_desktop_entry(&exe_path);
            fs::write(&desktop_path, entry)?;
        } else if desktop_path.exists() {
            fs::remove_file(&desktop_path)?;
        }
        Ok(())
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        let _ = (enabled, exe_path);
        Ok(())
    }
}

#[allow(dead_code)]
fn format_macos_launch_agent_plist(exe_path: &Path) -> String {
    let escaped = xml_escape(&exe_path.display().to_string());
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>app.iterlit.desktop</string>
  <key>ProgramArguments</key>
  <array>
    <string>{escaped}</string>
    <string>--hidden</string>
  </array>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <false/>
</dict>
</plist>
"#
    )
}

#[allow(dead_code)]
fn format_linux_desktop_entry(exe_path: &Path) -> String {
    let escaped = exe_path.display().to_string().replace('"', "\\\"");
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Version=1.0\n\
         Name=IterLit\n\
         Comment=Interactive academic PDF reader and reference manager\n\
         Exec=\"{escaped}\" --hidden\n\
         Terminal=false\n\
         X-GNOME-Autostart-enabled=true\n"
    )
}

#[allow(dead_code)]
fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Extract existing `.pdf` paths from command-line arguments (ignoring flags starting with `-`).
pub fn extract_pdf_args(args: impl IntoIterator<Item = String>) -> Vec<PathBuf> {
    args.into_iter()
        .filter(|arg| !arg.starts_with('-'))
        .map(PathBuf::from)
        .filter(|p| {
            p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
                && p.is_file()
        })
        .collect()
}

#[derive(Debug, Serialize, Deserialize)]
struct SingleInstancePayload {
    show: bool,
    pdfs: Vec<String>,
}

/// Result of attempting to acquire the LitReader RS single-instance guard.
pub enum SingleInstanceStatus {
    /// This process is the primary LitReader RS instance and holds the active IPC listener.
    Primary(SingleInstanceGuard),
    /// An existing LitReader RS instance was detected; CLI PDF paths & focus signal were forwarded.
    SecondaryForwarded,
}

/// Guards single-instance execution via a lightweight localhost TCP listener recorded in
/// `<data_dir>/single-instance-port.txt`, forwarding `.pdf` CLI arguments to the primary instance.
pub struct SingleInstanceGuard {
    port: u16,
    port_file: PathBuf,
    incoming_rx: Receiver<PathBuf>,
    show_requested: Arc<AtomicBool>,
    shutdown: Arc<AtomicBool>,
    listener_thread: Option<JoinHandle<()>>,
}

impl SingleInstanceGuard {
    /// Check whether a healthy primary LitReader RS instance is already listening and, if so,
    /// forward `pdf_paths` plus a window-focus signal and return `true`.
    pub fn try_forward_existing(data_dir: &Path, pdf_paths: &[PathBuf]) -> bool {
        let port_file = data_dir.join(SINGLE_INSTANCE_PORT_FILE);
        if let Some(existing_port) = read_port_file(&port_file) {
            return try_forward_to_primary(existing_port, pdf_paths);
        }
        false
    }

    /// Acquire the single-instance lock for `data_dir`.
    ///
    /// If another live LitReader RS process is listening on the recorded port, forwards `pdf_paths`
    /// (plus a window-focus signal) and returns [`SingleInstanceStatus::SecondaryForwarded`].
    /// Otherwise binds a new localhost listener and returns [`SingleInstanceStatus::Primary`].
    pub fn acquire(data_dir: &Path, pdf_paths: &[PathBuf]) -> Result<SingleInstanceStatus> {
        fs::create_dir_all(data_dir)
            .with_context(|| format!("Failed to create data dir {}", data_dir.display()))?;

        let port_file = data_dir.join(SINGLE_INSTANCE_PORT_FILE);

        // 1. Check if a live primary instance is already listening on the saved port.
        if let Some(existing_port) = read_port_file(&port_file)
            && try_forward_to_primary(existing_port, pdf_paths)
        {
            return Ok(SingleInstanceStatus::SecondaryForwarded);
        }

        // 2. No live primary responded; bind our own ephemeral localhost listener.
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .context("Failed to bind LitReader RS single-instance localhost listener")?;
        let port = listener.local_addr()?.port();

        fs::write(&port_file, format!("{port}\n"))
            .with_context(|| format!("Failed to write {}", port_file.display()))?;

        let (tx, rx): (Sender<PathBuf>, Receiver<PathBuf>) = unbounded();
        let show_requested = Arc::new(AtomicBool::new(false));
        let shutdown = Arc::new(AtomicBool::new(false));

        let show_flag = Arc::clone(&show_requested);
        let stop_flag = Arc::clone(&shutdown);

        let handle = thread::Builder::new()
            .name("litreader-rs-single-instance".into())
            .spawn(move || {
                for incoming in listener.incoming() {
                    if stop_flag.load(Ordering::Acquire) {
                        break;
                    }
                    let Ok(stream) = incoming else {
                        continue;
                    };
                    if stop_flag.load(Ordering::Acquire) {
                        break;
                    }
                    handle_ipc_client(stream, &tx, &show_flag);
                }
            })
            .context("Failed to spawn single-instance listener thread")?;

        Ok(SingleInstanceStatus::Primary(Self {
            port,
            port_file,
            incoming_rx: rx,
            show_requested,
            shutdown,
            listener_thread: Some(handle),
        }))
    }

    /// Return the localhost TCP port bound by this primary instance.
    #[cfg_attr(not(test), allow(dead_code))]
    #[inline]
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Drain all `.pdf` file paths forwarded by secondary launches since the last poll.
    pub fn poll_incoming_pdfs(&self) -> Vec<PathBuf> {
        self.incoming_rx.try_iter().collect()
    }

    /// Returns `true` once whenever a secondary instance asked to bring the primary window to front.
    pub fn take_show_request(&self) -> bool {
        self.show_requested.swap(false, Ordering::AcqRel)
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        // Wake blocking `accept()` so the background thread exits promptly.
        let _ = TcpStream::connect_timeout(
            &SocketAddr::from(([127, 0, 0, 1], self.port)),
            Duration::from_millis(120),
        );
        if let Some(handle) = self.listener_thread.take() {
            let _ = handle.join();
        }
        // Only remove the port file if it still refers to our port.
        if read_port_file(&self.port_file) == Some(self.port) {
            let _ = fs::remove_file(&self.port_file);
        }
    }
}

fn read_port_file(path: &Path) -> Option<u16> {
    let raw = fs::read_to_string(path).ok()?;
    raw.lines().next()?.trim().parse::<u16>().ok().filter(|&p| p > 0)
}

fn try_forward_to_primary(port: u16, pdf_paths: &[PathBuf]) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(350)) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));

    let payload = SingleInstancePayload {
        show: true,
        pdfs: pdf_paths
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect(),
    };
    let Ok(json_line) = serde_json::to_string(&payload) else {
        return false;
    };

    if writeln!(stream, "{IPC_MAGIC_HEADER}").is_err()
        || writeln!(stream, "{json_line}").is_err()
        || stream.flush().is_err()
    {
        return false;
    }

    let mut reader = BufReader::new(stream);
    let mut ack = String::new();
    match reader.read_line(&mut ack) {
        Ok(n) if n > 0 => ack.trim() == IPC_MAGIC_ACK,
        _ => false,
    }
}

fn handle_ipc_client(stream: TcpStream, tx: &Sender<PathBuf>, show_flag: &Arc<AtomicBool>) {
    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));

    let Ok(mut writer) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(stream);

    let mut header = String::new();
    if reader.read_line(&mut header).is_err() || header.trim() != IPC_MAGIC_HEADER {
        return;
    }

    let mut body = String::new();
    if reader.read_line(&mut body).is_err() {
        return;
    }

    if let Ok(payload) = serde_json::from_str::<SingleInstancePayload>(body.trim()) {
        if payload.show {
            show_flag.store(true, Ordering::Release);
        }
        for raw_path in payload.pdfs {
            let p = PathBuf::from(raw_path.trim());
            let is_pdf = p
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("pdf"));
            if is_pdf {
                let _ = tx.send(p);
            }
        }
        let _ = writeln!(writer, "{IPC_MAGIC_ACK}");
        let _ = writer.flush();
    }
}

/// Filter to valid `http://` / `https://` URLs (trimmed) and cap to 50 items.
pub fn filter_http_urls(urls: Vec<String>) -> Vec<String> {
    urls.into_iter()
        .map(|u| u.trim().to_string())
        .filter(|u| {
            let lower = u.to_ascii_lowercase();
            lower.starts_with("http://") || lower.starts_with("https://")
        })
        .take(MAX_STAGGERED_URLS)
        .collect()
}

/// Open up to 50 `http://` / `https://` URLs in the user's default browser on a background thread,
/// staggering consecutive launches by 130 ms so the browser opens every tab reliably.
pub fn open_urls_staggered(urls: Vec<String>) {
    let filtered = filter_http_urls(urls);
    if filtered.is_empty() {
        return;
    }

    let _ = thread::Builder::new()
        .name("litreader-open-urls".into())
        .spawn(move || {
            let count = filtered.len();
            for (idx, url) in filtered.into_iter().enumerate() {
                if let Err(err) = open::that_detached(&url) {
                    tracing::warn!("Failed to open external URL {url}: {err}");
                }
                if idx + 1 < count {
                    thread::sleep(Duration::from_millis(STAGGER_DELAY_MS));
                }
            }
        });
}

/// Persisted desktop window bounds stored in `<data_dir>/window-state-rs.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowState {
    pub width: f32,
    pub height: f32,
    pub x: Option<f32>,
    pub y: Option<f32>,
    pub maximized: bool,
}

impl Default for WindowState {
    fn default() -> Self {
        Self {
            width: 1440.0,
            height: 920.0,
            x: None,
            y: None,
            maximized: false,
        }
    }
}

impl WindowState {
    /// Load persisted window state from `<data_dir>/window-state-rs.json`,
    /// falling back gracefully to sensible defaults on missing or invalid data.
    pub fn load(data_dir: &Path) -> Self {
        let path = data_dir.join(WINDOW_STATE_FILE);
        let Ok(raw) = fs::read_to_string(&path) else {
            return Self::default();
        };
        let Ok(mut state) = serde_json::from_str::<Self>(&raw) else {
            return Self::default();
        };
        state.sanitize();
        state
    }

    /// Persist window geometry to `<data_dir>/window-state-rs.json`.
    pub fn save(&self, data_dir: &Path) -> Result<()> {
        fs::create_dir_all(data_dir)
            .with_context(|| format!("Failed to create data dir {}", data_dir.display()))?;
        let mut sanitized = self.clone();
        sanitized.sanitize();

        let path = data_dir.join(WINDOW_STATE_FILE);
        let tmp_path = data_dir.join(format!("{WINDOW_STATE_FILE}.tmp"));
        let json = serde_json::to_string_pretty(&sanitized)?;
        fs::write(&tmp_path, &json)?;
        if fs::rename(&tmp_path, &path).is_err() {
            // Windows rename over existing file can fail in some cases; fall back to direct write.
            fs::write(&path, &json)?;
            let _ = fs::remove_file(&tmp_path);
        }
        Ok(())
    }

    fn sanitize(&mut self) {
        if !self.width.is_finite() || self.width < 640.0 {
            self.width = 1440.0;
        } else {
            self.width = self.width.clamp(640.0, 8192.0);
        }
        if !self.height.is_finite() || self.height < 480.0 {
            self.height = 920.0;
        } else {
            self.height = self.height.clamp(480.0, 8192.0);
        }
        if self.x.is_some_and(|v| !v.is_finite() || v.abs() > 32768.0) {
            self.x = None;
        }
        if self.y.is_some_and(|v| !v.is_finite() || v.abs() > 32768.0) {
            self.y = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_test_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "litreader_rs_os_test_{}_{}_{}",
            tag,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn fallback_icon_has_valid_32x32_rgba_buffer() {
        let (rgba, w, h) = build_fallback_icon_rgba();
        assert_eq!(w, 32);
        assert_eq!(h, 32);
        assert_eq!(rgba.len(), (32 * 32 * 4) as usize);
        // Corner pixel (0,0) should be transparent outside rounded square.
        assert_eq!(rgba[3], 0);
        // Center pixel (16,16) should be opaque.
        let center_idx = ((16 * 32 + 16) * 4) as usize;
        assert_eq!(rgba[center_idx + 3], 255);
    }

    #[test]
    fn window_state_roundtrip_and_sanitization() {
        let dir = temp_test_dir("winstate");
        assert_eq!(WindowState::load(&dir), WindowState::default());

        let saved = WindowState {
            width: 1600.0,
            height: 980.0,
            x: Some(120.0),
            y: Some(80.0),
            maximized: true,
        };
        saved.save(&dir).expect("save window state");
        let loaded = WindowState::load(&dir);
        assert_eq!(loaded, saved);
        assert!(dir.join("window-state-rs.json").is_file());

        // Corrupt / out-of-range values recover gracefully.
        fs::write(
            dir.join("window-state-rs.json"),
            r#"{"width": 100.0, "height": -50.0, "x": 999999.0, "y": 42.0, "maximized": false}"#,
        )
        .unwrap();
        let recovered = WindowState::load(&dir);
        assert_eq!(recovered.width, 1440.0);
        assert_eq!(recovered.height, 920.0);
        assert_eq!(recovered.x, None);
        assert_eq!(recovered.y, Some(42.0));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn single_instance_primary_and_secondary_pdf_forwarding() {
        let dir = temp_test_dir("single_inst");

        let primary = match SingleInstanceGuard::acquire(&dir, &[]).expect("acquire primary") {
            SingleInstanceStatus::Primary(g) => g,
            SingleInstanceStatus::SecondaryForwarded => panic!("expected primary instance"),
        };
        assert!(primary.port() > 0);
        assert!(dir.join(SINGLE_INSTANCE_PORT_FILE).is_file());

        let forwarded_pdfs = vec![
            PathBuf::from(r"C:\papers\alpha.pdf"),
            PathBuf::from(r"C:\papers\ignore.txt"),
            PathBuf::from(r"C:\papers\beta.PDF"),
        ];
        let secondary =
            SingleInstanceGuard::acquire(&dir, &forwarded_pdfs).expect("acquire secondary");
        assert!(matches!(secondary, SingleInstanceStatus::SecondaryForwarded));

        // Allow brief scheduling window for listener thread to deliver on channel.
        let mut received = Vec::new();
        for _ in 0..20 {
            received.extend(primary.poll_incoming_pdfs());
            if received.len() >= 2 {
                break;
            }
            thread::sleep(Duration::from_millis(15));
        }

        assert_eq!(
            received,
            vec![
                PathBuf::from(r"C:\papers\alpha.pdf"),
                PathBuf::from(r"C:\papers\beta.PDF"),
            ]
        );
        assert!(primary.take_show_request());
        assert!(!primary.take_show_request());

        drop(primary);
        assert!(!dir.join(SINGLE_INSTANCE_PORT_FILE).exists());

        // Stale port file pointing to an unused port should cleanly fall through to Primary.
        fs::write(dir.join(SINGLE_INSTANCE_PORT_FILE), "1\n").unwrap();
        let recovered =
            SingleInstanceGuard::acquire(&dir, &[]).expect("acquire after stale port file");
        assert!(matches!(recovered, SingleInstanceStatus::Primary(_)));
        drop(recovered);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn filter_http_urls_validates_scheme_and_caps_at_50() {
        let mut raw = vec![
            "  https://doi.org/10.1000/xyz  ".to_string(),
            "HTTP://example.com/paper".to_string(),
            "file:///etc/passwd".to_string(),
            "javascript:alert(1)".to_string(),
            "".to_string(),
        ];
        for i in 0..70 {
            raw.push(format!("https://openalex.org/W{i}"));
        }

        let filtered = filter_http_urls(raw);
        assert_eq!(filtered.len(), 50);
        assert_eq!(filtered[0], "https://doi.org/10.1000/xyz");
        assert_eq!(filtered[1], "HTTP://example.com/paper");
        assert!(filtered.iter().all(|u| {
            let l = u.to_ascii_lowercase();
            l.starts_with("http://") || l.starts_with("https://")
        }));
    }

    #[test]
    fn auto_start_templates_use_isolated_iterlit_identifiers() {
        let plist = format_macos_launch_agent_plist(Path::new("/Applications/IterLit.app/bin"));
        assert!(plist.contains("app.iterlit.desktop"));
        assert!(plist.contains("--hidden"));

        let desktop = format_linux_desktop_entry(Path::new("/usr/local/bin/iterlit"));
        assert!(desktop.contains("Name=IterLit"));
        assert!(desktop.contains("--hidden"));
    }

    #[test]
    fn load_or_build_tray_icon_reads_png_and_falls_back() {
        let dir = temp_test_dir("tray_icon_png");
        // Fallback path when icon.png does not exist
        assert!(load_or_build_tray_icon(&dir).is_some());

        // Real PNG path via `image` crate
        let (rgba, w, h) = build_fallback_icon_rgba();
        let img = image::RgbaImage::from_raw(w, h, rgba).expect("rgba image");
        img.save(dir.join("icon.png")).expect("save png");
        assert!(load_or_build_tray_icon(&dir).is_some());

        let _ = fs::remove_dir_all(&dir);
    }
}
