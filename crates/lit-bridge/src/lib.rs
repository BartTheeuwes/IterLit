pub mod routes_clipper;
pub mod routes_word;
pub mod tls;

use anyhow::{Context, Result};
use axum::Json;
use axum::Router;
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{HeaderName, HeaderValue, header};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::routing::{get, post};
use futures_util::stream::{self, Stream, StreamExt};
use lit_core::db::Database;
use lit_core::models::WordCitationItem;
use lit_core::paths::RuntimePaths;
use lit_pdf::PdfEngine;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::convert::Infallible;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::{Notify, broadcast};
use tokio_stream::wrappers::BroadcastStream;
use tokio_stream::wrappers::errors::BroadcastStreamRecvError;
use tower_http::cors::CorsLayer;
use tower_http::services::ServeDir;

/// Mode requested by the Global Word Plugin (`IterLit.dotm`) when opening an in-app picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WordPickerMode {
    Cite,
    Style,
}

/// Snapshot of the active Microsoft Word document's IterLit citation state.
#[derive(Debug, Clone, Default)]
pub struct WordDocSnapshot {
    pub doc_name: String,
    pub style_id: String,
    pub active_cluster_id: Option<String>,
    pub active_cluster_items: Vec<WordCitationItem>,
    pub cited_paper_ids: Vec<String>,
    pub has_bib: bool,
}

/// Request sent from the Global Word Plugin (`IterLit.dotm`) to open the docked
/// IterLit Cite sidebar focused on Citation or Style mode.
#[derive(Debug, Clone)]
pub struct WordPickerRequest {
    pub session_id: String,
    pub mode: WordPickerMode,
    pub doc_name: String,
    pub style_id: String,
    pub active_cluster_id: Option<String>,
    pub initial_items: Vec<WordCitationItem>,
    pub cited_paper_ids: Vec<String>,
    pub has_bib: bool,
}

/// Command queued by the docked IterLit Cite sidebar to execute directly inside
/// the active Microsoft Word document via `IterLit_ApplyPending`.
#[derive(Debug, Clone)]
pub enum WordSidebarCommand {
    InsertOrUpdate {
        style_id: String,
        items: Vec<WordCitationItem>,
        edit_cluster_id: Option<String>,
    },
    ChangeStyle {
        style_id: String,
    },
    InsertBibliography {
        style_id: String,
    },
    Refresh {
        style_id: Option<String>,
    },
    SyncState,
}

/// User's decision returned from the native Quick Cite / Style picker back to Word.
#[derive(Debug, Clone)]
pub enum WordPickerResolution {
    InsertOrUpdate {
        style_id: String,
        items: Vec<WordCitationItem>,
    },
    ChangeStyle {
        style_id: String,
    },
    Cancel,
}

/// Document metadata stored inside `.docx` CustomXMLPart (`urn:litreader:cite:v1`),
/// byte-for-byte compatible with the Office.js `IterLit Cite` add-in.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WordDocMeta {
    #[serde(default = "default_word_meta_version")]
    pub version: u32,
    #[serde(default = "default_word_style_id")]
    pub style_id: String,
    #[serde(default)]
    pub clusters: BTreeMap<String, WordDocClusterMeta>,
}

impl Default for WordDocMeta {
    fn default() -> Self {
        Self {
            version: default_word_meta_version(),
            style_id: default_word_style_id(),
            clusters: BTreeMap::new(),
        }
    }
}

fn default_word_meta_version() -> u32 {
    1
}

fn default_word_style_id() -> String {
    "nature".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct WordDocClusterMeta {
    #[serde(default)]
    pub items: Vec<WordCitationItem>,
}

/// Active pending session between Microsoft Word (`IterLit.dotm`) and IterLit's Cite Sidebar.
pub struct WordVbaSession {
    pub mode: WordPickerMode,
    pub doc_name: String,
    pub active_cluster_id: Option<String>,
    pub order: Vec<String>,
    pub has_bib: bool,
    pub doc_meta: WordDocMeta,
    pub resolution: Option<WordPickerResolution>,
    pub notify: Arc<Notify>,
    pub created_at: Instant,
}

#[derive(Default)]
pub struct WordVbaSessionStore {
    pub sessions: Mutex<HashMap<String, WordVbaSession>>,
    pub pending_sidebar_cmd: Mutex<Option<(WordSidebarCommand, Instant)>>,
}

impl WordVbaSessionStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert_session(&self, session_id: String, session: WordVbaSession) {
        let mut map = self.sessions.lock();
        // Cancel any previous pending session so an older Word poll exits cleanly
        for prev in map.values_mut() {
            if prev.resolution.is_none() {
                prev.resolution = Some(WordPickerResolution::Cancel);
                prev.notify.notify_waiters();
            }
        }
        // Prune sessions older than 15 minutes
        let now = Instant::now();
        map.retain(|_, s| now.duration_since(s.created_at) < Duration::from_secs(900));
        map.insert(session_id, session);
    }

    pub fn resolve(&self, session_id: &str, resolution: WordPickerResolution) -> bool {
        let mut map = self.sessions.lock();
        if let Some(sess) = map.get_mut(session_id) {
            sess.resolution = Some(resolution);
            sess.notify.notify_waiters();
            return true;
        }
        false
    }

    pub fn queue_sidebar_command(&self, cmd: WordSidebarCommand) {
        let mut guard = self.pending_sidebar_cmd.lock();
        *guard = Some((cmd, Instant::now()));
    }

    pub fn take_sidebar_command(&self) -> Option<WordSidebarCommand> {
        let mut guard = self.pending_sidebar_cmd.lock();
        let (cmd, ts) = guard.take()?;
        if Instant::now().duration_since(ts) > Duration::from_secs(30) {
            return None;
        }
        Some(cmd)
    }
}

/// Events emitted by the embedded HTTP/HTTPS bridge to notify the native desktop UI
/// (and connected SSE clients such as the Microsoft Word Add-in).
#[derive(Debug, Clone)]
pub enum BridgeEvent {
    LibraryChanged { reason: String },
    OpenPaperInApp { paper_id: String },
    FocusAppWindow,
    WordPickerRequested(WordPickerRequest),
    WordSidebarToggle { snapshot: WordDocSnapshot },
    WordDocStateUpdated {
        snapshot: WordDocSnapshot,
        status_msg: Option<String>,
    },
}

/// Shared application state accessible from all embedded HTTP/HTTPS route handlers.
pub struct BridgeState {
    pub db: Database,
    pub paths: RuntimePaths,
    pub pdf_engine: Option<PdfEngine>,
    pub events_tx: broadcast::Sender<BridgeEvent>,
    pub https_running: Arc<AtomicBool>,
    pub http_port: u16,
    pub https_port: u16,
    pub word_vba_sessions: Arc<WordVbaSessionStore>,
}

/// Cloneable handle to trigger the embedded HTTPS listener from any background thread.
#[derive(Clone)]
pub struct HttpsStarter {
    state: Arc<BridgeState>,
    rt_handle: tokio::runtime::Handle,
}

impl HttpsStarter {
    /// Start the localhost HTTPS listener immediately (e.g. right after one-click cert generation).
    pub fn start_https_now(&self) -> Result<bool> {
        let state = self.state.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        self.rt_handle.spawn(async move {
            let router = build_router(state.clone());
            let res = tls::start_https_server(state, router).await;
            let _ = tx.send(res);
        });
        rx.recv()
            .unwrap_or_else(|_| Err(anyhow::anyhow!("Bridge HTTPS start task cancelled")))
    }
}

/// Handle returned to the native desktop shell after launching the embedded bridge.
pub struct BridgeHandle {
    pub http_port: u16,
    pub https_port: u16,
    pub events_rx: broadcast::Receiver<BridgeEvent>,
    pub state: Arc<BridgeState>,
    rt_handle: tokio::runtime::Handle,
}

impl BridgeHandle {
    pub fn https_starter(&self) -> HttpsStarter {
        HttpsStarter {
            state: self.state.clone(),
            rt_handle: self.rt_handle.clone(),
        }
    }

    /// Start the localhost HTTPS listener immediately (e.g. right after one-click cert generation).
    pub fn start_https_now(&self) -> Result<bool> {
        self.https_starter().start_https_now()
    }

    /// Resolve a pending Quick Cite / Style Picker request triggered from `IterLit.dotm` in Word.
    pub fn resolve_word_picker(
        &self,
        session_id: &str,
        resolution: WordPickerResolution,
    ) -> bool {
        self.state.word_vba_sessions.resolve(session_id, resolution)
    }

    /// Queue a direct sidebar command (`InsertOrUpdate`, `ChangeStyle`, `InsertBibliography`,
    /// `Refresh`, `SyncState`) to be pulled by `IterLit_ApplyPending` in Word.
    pub fn queue_word_sidebar_command(&self, cmd: WordSidebarCommand) {
        self.state.word_vba_sessions.queue_sidebar_command(cmd);
    }
}

static SSE_REVISION: AtomicU64 = AtomicU64::new(1);

const MAX_UPLOAD_BODY_BYTES: usize = 256 * 1024 * 1024; // 256 MiB for large scientific PDFs

/// Outer middleware that injects `Access-Control-Allow-Private-Network: true` on EVERY
/// response — including `OPTIONS` CORS preflights handled by `CorsLayer` — so Chrome/Edge
/// Private Network Access (PNA) and remotely hosted Microsoft Word Add-in taskpanes can
/// communicate cleanly with `127.0.0.1` / `localhost`.
async fn private_network_and_cache_middleware(req: Request, next: Next) -> Response {
    let is_word_addin = req.uri().path().starts_with("/word-addin");
    let mut response = next.run(req).await;

    response.headers_mut().insert(
        HeaderName::from_static("access-control-allow-private-network"),
        HeaderValue::from_static("true"),
    );

    if is_word_addin {
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-cache, must-revalidate"),
        );
    }

    response
}

async fn api_health() -> Json<Value> {
    Json(json!({
        "status": "ok",
        "app": "IterLit",
        "engine": "litreader-rust",
        "version": "0.1.0",
    }))
}

async fn api_focus_app(State(state): State<Arc<BridgeState>>) -> Json<Value> {
    let _ = state.events_tx.send(BridgeEvent::FocusAppWindow);
    Json(json!({
        "status": "ok",
        "brought_to_front": true,
    }))
}

async fn api_events(
    State(state): State<Arc<BridgeState>>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let rx = state.events_tx.subscribe();
    let initial_rev = SSE_REVISION.load(Ordering::Relaxed);
    let connected = stream::once(async move {
        let payload = json!({
            "type": "connected",
            "revision": initial_rev,
        });
        Ok::<Event, Infallible>(Event::default().data(payload.to_string()))
    });

    let updates = BroadcastStream::new(rx).filter_map(|msg| async move {
        match msg {
            Ok(BridgeEvent::LibraryChanged { reason }) => {
                let rev = SSE_REVISION.fetch_add(1, Ordering::Relaxed) + 1;
                let payload = json!({
                    "type": "library_changed",
                    "reason": reason,
                    "revision": rev,
                });
                Some(Ok(Event::default().data(payload.to_string())))
            }
            Ok(BridgeEvent::OpenPaperInApp { paper_id }) => {
                let payload = json!({
                    "type": "open_paper",
                    "paper_id": paper_id,
                });
                Some(Ok(Event::default().data(payload.to_string())))
            }
            Ok(BridgeEvent::FocusAppWindow) => {
                let payload = json!({
                    "type": "focus_window",
                });
                Some(Ok(Event::default().data(payload.to_string())))
            }
            Ok(BridgeEvent::WordPickerRequested(_))
            | Ok(BridgeEvent::WordSidebarToggle { .. })
            | Ok(BridgeEvent::WordDocStateUpdated { .. }) => None,
            Err(BroadcastStreamRecvError::Lagged(_)) => {
                let rev = SSE_REVISION.load(Ordering::Relaxed);
                let payload = json!({
                    "type": "library_changed",
                    "reason": "resync",
                    "revision": rev,
                });
                Some(Ok(Event::default().data(payload.to_string())))
            }
        }
    });

    Sse::new(connected.chain(updates)).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(20))
            .text("keepalive"),
    )
}

/// Build the complete Axum router shared by both the HTTP (`:8000`) and HTTPS (`:8443`)
/// embedded bridge listeners.
pub fn build_router(state: Arc<BridgeState>) -> Router {
    let word_addin_service = ServeDir::new(&state.paths.word_addin_dir);

    Router::new()
        .route("/api/health", get(api_health))
        .route("/api/app/focus", post(api_focus_app))
        .route("/api/events", get(api_events))
        .merge(routes_clipper::router())
        .merge(routes_word::router())
        .nest_service("/word-addin", word_addin_service)
        .with_state(state)
        .layer(DefaultBodyLimit::max(MAX_UPLOAD_BODY_BYTES))
        .layer(CorsLayer::very_permissive())
        .layer(middleware::from_fn(private_network_and_cache_middleware))
}

fn parse_env_port(primary: &str, legacy: &str, default_port: u16) -> u16 {
    std::env::var(primary)
        .ok()
        .or_else(|| std::env::var(legacy).ok())
        .and_then(|s| s.trim().parse::<u16>().ok())
        .filter(|&p| p > 0)
        .unwrap_or(default_port)
}

async fn spawn_bridge_listeners(state: Arc<BridgeState>) {
    let http_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, state.http_port));
    match tokio::net::TcpListener::bind(http_addr).await {
        Ok(listener) => {
            let http_router = build_router(state.clone());
            tokio::spawn(async move {
                tracing::info!("IterLit HTTP bridge listening on http://{http_addr}");
                if let Err(err) = axum::serve(listener, http_router).await {
                    tracing::warn!("IterLit HTTP bridge exited with error: {err}");
                }
            });
        }
        Err(err) => {
            tracing::warn!(
                "IterLit HTTP bridge could not bind http://{http_addr} (port may already be in use): {err}"
            );
        }
    }

    if tls::certs_exist(&state.paths.certs_dir) {
        let https_router = build_router(state.clone());
        match tls::start_https_server(state.clone(), https_router).await {
            Ok(true) => {}
            Ok(false) => {}
            Err(err) => {
                tracing::warn!("IterLit HTTPS bridge could not start on port {}: {err}", state.https_port);
            }
        }
    }
}

/// Start the embedded HTTP (`127.0.0.1:8000` or `ITERLIT_PORT`) and optional HTTPS
/// (`127.0.0.1:8443` or `ITERLIT_HTTPS_PORT`) bridge servers in the background.
///
/// - If called from an existing Tokio runtime, spawns listeners directly on it.
/// - If called from a synchronous GUI thread (e.g. `eframe`), spawns a dedicated
///   multi-thread Tokio runtime on a background OS thread (`iterlit-bridge-rt`).
/// - Port conflicts log a clean warning instead of panicking.
pub fn start_embedded_bridge(
    db: Database,
    paths: RuntimePaths,
    pdf_engine: Option<PdfEngine>,
) -> Result<BridgeHandle> {
    tls::ensure_rustls_crypto_provider();
    lit_core::set_styles_dir(paths.styles_dir.clone());

    let http_port = parse_env_port("ITERLIT_PORT", "LITREADER_PORT", 8000);
    let https_port = parse_env_port("ITERLIT_HTTPS_PORT", "LITREADER_HTTPS_PORT", 8443);

    let (events_tx, events_rx) = broadcast::channel(128);
    let state = Arc::new(BridgeState {
        db,
        paths,
        pdf_engine,
        events_tx,
        https_running: Arc::new(AtomicBool::new(false)),
        http_port,
        https_port,
        word_vba_sessions: Arc::new(WordVbaSessionStore::new()),
    });

    let rt_handle = if let Ok(handle) = tokio::runtime::Handle::try_current() {
        let state_bg = state.clone();
        handle.spawn(async move {
            spawn_bridge_listeners(state_bg).await;
        });
        handle
    } else {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .thread_name("lit-bridge-worker")
            .enable_all()
            .build()
            .context("Failed to build Tokio runtime for IterLit embedded bridge")?;
        let handle = rt.handle().clone();

        let state_bg = state.clone();
        std::thread::Builder::new()
            .name("iterlit-bridge-rt".to_string())
            .spawn(move || {
                rt.block_on(async move {
                    spawn_bridge_listeners(state_bg).await;
                    std::future::pending::<()>().await;
                });
            })
            .context("Failed to spawn IterLit bridge runtime thread")?;
        handle
    };

    Ok(BridgeHandle {
        http_port,
        https_port,
        events_rx,
        state,
        rt_handle,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    struct TestResponse {
        status: u16,
        headers: Vec<(String, String)>,
        body_bytes: Vec<u8>,
        body: String,
    }

    impl TestResponse {
        fn header(&self, name: &str) -> Option<&str> {
            self.headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.as_str())
        }
    }

    async fn spawn_test_server(state: Arc<BridgeState>) -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind ephemeral test port");
        let addr = listener.local_addr().unwrap();
        let router = build_router(state);
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        addr
    }

    fn decode_chunked_body(raw: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut pos = 0usize;
        while pos < raw.len() {
            let Some(rel_crlf) = raw[pos..].windows(2).position(|w| w == b"\r\n") else {
                break;
            };
            let size_str = String::from_utf8_lossy(&raw[pos..pos + rel_crlf]);
            let size_hex = size_str.split(';').next().unwrap_or("").trim();
            let Ok(chunk_len) = usize::from_str_radix(size_hex, 16) else {
                break;
            };
            pos += rel_crlf + 2;
            if chunk_len == 0 {
                break;
            }
            if pos + chunk_len > raw.len() {
                break;
            }
            out.extend_from_slice(&raw[pos..pos + chunk_len]);
            pos += chunk_len + 2;
        }
        out
    }

    async fn send_raw_http_bytes(addr: SocketAddr, raw_request: &[u8]) -> TestResponse {
        let mut stream = TcpStream::connect(addr).await.expect("connect test server");
        stream
            .write_all(raw_request)
            .await
            .expect("write request");
        stream.flush().await.expect("flush request");

        let mut buf = Vec::new();
        stream.read_to_end(&mut buf).await.expect("read response");

        let split_pos = buf
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .unwrap_or(buf.len());
        let head = String::from_utf8_lossy(&buf[..split_pos]).into_owned();
        let raw_body = if split_pos + 4 <= buf.len() {
            &buf[split_pos + 4..]
        } else {
            &[]
        };

        let mut lines = head.lines();
        let status_line = lines.next().unwrap_or("");
        let status = status_line
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(0);

        let headers: Vec<(String, String)> = lines
            .filter_map(|line| {
                let (k, v) = line.split_once(':')?;
                Some((k.trim().to_string(), v.trim().to_string()))
            })
            .collect();

        let is_chunked = headers.iter().any(|(k, v)| {
            k.eq_ignore_ascii_case("transfer-encoding")
                && v.to_ascii_lowercase().contains("chunked")
        });
        let body_bytes = if is_chunked {
            decode_chunked_body(raw_body)
        } else {
            raw_body.to_vec()
        };
        let body = String::from_utf8_lossy(&body_bytes).into_owned();

        TestResponse {
            status,
            headers,
            body_bytes,
            body,
        }
    }

    async fn send_raw_http(addr: SocketAddr, raw_request: &str) -> TestResponse {
        send_raw_http_bytes(addr, raw_request.as_bytes()).await
    }

    async fn send_json_post(addr: SocketAddr, path: &str, body: &Value) -> TestResponse {
        let payload = serde_json::to_vec(body).expect("serialize json");
        let mut req = format!(
            "POST {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            payload.len()
        )
        .into_bytes();
        req.extend_from_slice(&payload);
        send_raw_http_bytes(addr, &req).await
    }

    fn make_test_state() -> (tempfile::TempDir, Arc<BridgeState>) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let paths = RuntimePaths::from_root(tmp.path().to_path_buf());
        paths.ensure_dirs().expect("ensure_dirs");
        std::fs::create_dir_all(&paths.word_addin_dir).expect("word_addin_dir");
        std::fs::write(
            paths.word_addin_dir.join("taskpane.html"),
            "<!doctype html><title>LitReader Cite</title>",
        )
        .expect("write taskpane");

        let db = Database::open(&paths.db_path).expect("open test db");
        let (events_tx, _) = broadcast::channel(32);
        let state = Arc::new(BridgeState {
            db,
            paths,
            pdf_engine: None,
            events_tx,
            https_running: Arc::new(AtomicBool::new(false)),
            http_port: 8000,
            https_port: 8443,
            word_vba_sessions: Arc::new(WordVbaSessionStore::new()),
        });
        (tmp, state)
    }

    #[tokio::test]
    async fn test_health_and_cors_pna_headers() {
        let (_tmp, state) = make_test_state();
        let addr = spawn_test_server(state).await;

        let resp = send_raw_http(
            addr,
            "GET /api/health HTTP/1.1\r\nHost: localhost\r\nOrigin: https://example.org\r\nConnection: close\r\n\r\n",
        )
        .await;

        assert_eq!(resp.status, 200);
        assert_eq!(
            resp.header("access-control-allow-private-network"),
            Some("true")
        );
        assert!(resp.header("access-control-allow-origin").is_some());

        let parsed: Value = serde_json::from_str(&resp.body).expect("json body");
        assert_eq!(parsed["status"], "ok");
        assert_eq!(parsed["engine"], "litreader-rust");
        assert_eq!(parsed["version"], "0.1.0");
    }

    #[tokio::test]
    async fn test_options_preflight_has_cors_and_pna_headers() {
        let (_tmp, state) = make_test_state();
        let addr = spawn_test_server(state).await;

        let resp = send_raw_http(
            addr,
            "OPTIONS /api/word/styles HTTP/1.1\r\n\
             Host: localhost\r\n\
             Origin: https://appsource.microsoft.com\r\n\
             Access-Control-Request-Method: GET\r\n\
             Access-Control-Request-Private-Network: true\r\n\
             Connection: close\r\n\r\n",
        )
        .await;

        assert_eq!(resp.status, 200);
        assert_eq!(
            resp.header("access-control-allow-private-network"),
            Some("true")
        );
        assert!(resp.header("access-control-allow-origin").is_some());
        assert!(resp.header("access-control-allow-methods").is_some());
    }

    #[tokio::test]
    async fn test_clipper_status_endpoint() {
        let (_tmp, state) = make_test_state();
        let addr = spawn_test_server(state).await;

        let resp = send_raw_http(
            addr,
            "GET /api/clipper/status?doi=10.1038/s41586-024-07069-w HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        )
        .await;

        assert_eq!(resp.status, 200);
        assert_eq!(
            resp.header("access-control-allow-private-network"),
            Some("true")
        );
        let parsed: Value = serde_json::from_str(&resp.body).expect("json body");
        assert_eq!(parsed["status"], "ok");
        assert_eq!(parsed["enabled"], true);
        assert!(parsed["collections"].is_array());
        assert!(parsed["existing_paper"].is_null());
    }

    #[tokio::test]
    async fn test_clipper_import_check_batch_and_word_endpoints() {
        let (_tmp, state) = make_test_state();
        let mut rx = state.events_tx.subscribe();
        let addr = spawn_test_server(state.clone()).await;

        // 1. Multipart clipper import with main PDF + supplement PDF
        let boundary = "----LitReaderTestBoundary";
        let minimal_pdf = b"%PDF-1.4\n1 0 obj << /Type /Page >> endobj\n%%EOF\n";
        let minimal_supp_pdf = b"%PDF-1.4\n% Supplement PDF\n1 0 obj << /Type /Page >> endobj\n%%EOF\n";
        let meta_json = json!({
            "title": "Single-cell atlas of mouse organogenesis",
            "authors": "Jane Doe, John Smith",
            "authors_list": ["Jane Doe", "John Smith"],
            "journal": "Nature",
            "year": 2024,
            "doi": "10.1038/s41586-024-99999-x"
        })
        .to_string();

        let mut body = Vec::new();
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"metadata_json\"\r\n\r\n{meta_json}\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"tags_json\"\r\n\r\n[\"embryo\",\"atlas\"]\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"main_pdf\"; filename=\"main_article.pdf\"\r\nContent-Type: application/pdf\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(minimal_pdf);
        body.extend_from_slice(b"\r\n");
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"supplement_pdfs\"; filename=\"supp_1.pdf\"\r\nContent-Type: application/pdf\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(minimal_supp_pdf);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

        let mut req = format!(
            "POST /api/clipper/import HTTP/1.1\r\nHost: localhost\r\nContent-Type: multipart/form-data; boundary={boundary}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        req.extend_from_slice(&body);

        let import_resp = send_raw_http_bytes(addr, &req).await;
        assert_eq!(import_resp.status, 200, "body: {}", import_resp.body);
        let imported: Value = serde_json::from_str(&import_resp.body).expect("import json");
        assert_eq!(imported["status"], "ok");
        assert_eq!(imported["already_existed"], false);
        assert_eq!(imported["supplements_attached"], 1);
        let paper_id = imported["paper"]["paper_id"]
            .as_str()
            .expect("paper_id")
            .to_string();

        // Verify LibraryChanged event emitted
        let ev = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .expect("event timeout")
            .expect("event");
        assert!(matches!(ev, BridgeEvent::LibraryChanged { reason } if reason == "clipper_import"));

        // 2. Check batch matches imported DOI
        let batch_resp = send_json_post(
            addr,
            "/api/clipper/check-batch",
            &json!({
                "items": [
                    { "key": "tab_1", "doi": "10.1038/s41586-024-99999-x", "title": "" },
                    { "key": "tab_2", "doi": "10.1000/nonexistent", "title": "Other" }
                ]
            }),
        )
        .await;
        assert_eq!(batch_resp.status, 200);
        let batch_json: Value = serde_json::from_str(&batch_resp.body).expect("batch json");
        assert_eq!(batch_json["matches"]["tab_1"]["paper_id"], paper_id);
        assert_eq!(batch_json["matches"]["tab_1"]["has_pdf"], true);
        assert!(batch_json["matches"]["tab_2"].is_null());

        // 3. Word papers + Word format
        let wp_resp = send_raw_http(
            addr,
            "GET /api/word/papers?q=organogenesis HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert_eq!(wp_resp.status, 200);
        let wp_json: Value = serde_json::from_str(&wp_resp.body).expect("word papers json");
        assert_eq!(wp_json["total"], 1);
        assert_eq!(wp_json["papers"][0]["short_authors"], "Doe & Smith");

        let fmt_resp = send_json_post(
            addr,
            "/api/word/format",
            &json!({
                "style_id": "nature",
                "clusters": [{
                    "cluster_id": "c1",
                    "items": [{
                        "paper_id": paper_id,
                        "prefix": "",
                        "suffix": "",
                        "locator": "",
                        "suppress_author": false
                    }]
                }]
            }),
        )
        .await;
        assert_eq!(fmt_resp.status, 200);
        let fmt_json: Value = serde_json::from_str(&fmt_resp.body).expect("format json");
        assert_eq!(fmt_json["clusters"][0]["html"], "<sup>1</sup>");
        assert_eq!(fmt_json["bibliography"]["count"], 1);

        // 4. Open paper in LitReader emits OpenPaperInApp + FocusAppWindow
        let open_resp = send_json_post(
            addr,
            "/api/word/open-in-litreader",
            &json!({ "paper_id": paper_id }),
        )
        .await;
        assert_eq!(open_resp.status, 200);
        let ev1 = rx.recv().await.expect("open event");
        let ev2 = rx.recv().await.expect("focus event");
        assert!(matches!(ev1, BridgeEvent::OpenPaperInApp { paper_id: ref id } if id == &paper_id));
        assert!(matches!(ev2, BridgeEvent::FocusAppWindow));

        // 5. Word HTTPS status endpoint
        let https_resp = send_raw_http(
            addr,
            "GET /api/word/https-status HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert_eq!(https_resp.status, 200);
        let https_json: Value = serde_json::from_str(&https_resp.body).expect("https json");
        assert_eq!(https_json["https_running"], false);
        assert_eq!(https_json["https_port"], 8443);
        assert!(https_json["normal_template"].is_object());

        // 6. Word match-legacy matches existing DOI and imports missing item
        let legacy_resp = send_json_post(
            addr,
            "/api/word/match-legacy",
            &json!({
                "items": [
                    { "id": "m1", "DOI": "10.1038/s41586-024-99999-x", "title": "Single-cell atlas" },
                    { "id": "m2", "DOI": "10.1126/science.1234567", "title": "Legacy Imported Paper", "issued": { "date-parts": [[2021]] } }
                ],
                "import_missing": true
            }),
        )
        .await;
        assert_eq!(legacy_resp.status, 200, "body: {}", legacy_resp.body);
        let legacy_json: Value = serde_json::from_str(&legacy_resp.body).expect("legacy json");
        assert_eq!(legacy_json["matched_count"], 2);
        assert_eq!(legacy_json["imported_count"], 1);
        assert_eq!(legacy_json["unmatched_count"], 0);

        // 7. Word enable-docx-upload round-trip with starter docx
        let docx_path = state.paths.word_addin_dir.join("sample.docx");
        lit_core::word_docx::create_litreader_starter_docx(&docx_path).expect("create sample docx");
        let docx_bytes = std::fs::read(&docx_path).expect("read sample docx");
        let docx_boundary = "----LitReaderDocxBoundary";
        let mut docx_body = Vec::new();
        docx_body.extend_from_slice(
            format!(
                "--{docx_boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"manuscript.docx\"\r\nContent-Type: application/vnd.openxmlformats-officedocument.wordprocessingml.document\r\n\r\n"
            )
            .as_bytes(),
        );
        docx_body.extend_from_slice(&docx_bytes);
        docx_body.extend_from_slice(format!("\r\n--{docx_boundary}--\r\n").as_bytes());
        let mut docx_req = format!(
            "POST /api/word/enable-docx-upload HTTP/1.1\r\nHost: localhost\r\nContent-Type: multipart/form-data; boundary={docx_boundary}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            docx_body.len()
        )
        .into_bytes();
        docx_req.extend_from_slice(&docx_body);
        let upload_resp = send_raw_http_bytes(addr, &docx_req).await;
        assert_eq!(upload_resp.status, 200);
        assert_eq!(
            upload_resp.header("content-type"),
            Some("application/vnd.openxmlformats-officedocument.wordprocessingml.document")
        );
        assert!(upload_resp.body_bytes.starts_with(b"PK\x03\x04"));
    }

    #[tokio::test]
    async fn test_word_styles_and_static_word_addin() {
        let (_tmp, state) = make_test_state();
        let addr = spawn_test_server(state).await;

        let resp = send_raw_http(
            addr,
            "GET /api/word/styles HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert_eq!(resp.status, 200);
        let parsed: Value = serde_json::from_str(&resp.body).expect("json body");
        let styles = parsed["styles"].as_array().expect("styles array");
        assert!(styles.len() >= 11, "expected 11 citation styles");
        assert!(styles.iter().any(|s| s["id"] == "nature"));

        let static_resp = send_raw_http(
            addr,
            "GET /word-addin/taskpane.html HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert_eq!(static_resp.status, 200);
        assert_eq!(
            static_resp.header("cache-control"),
            Some("no-cache, must-revalidate")
        );
        assert!(static_resp.body.contains("LitReader Cite"));
        assert!(!static_resp.body_bytes.is_empty());
    }

    #[tokio::test]
    async fn test_sse_events_broadcasts_library_changed() {
        let (_tmp, state) = make_test_state();
        let tx = state.events_tx.clone();
        let addr = spawn_test_server(state).await;

        let mut stream = TcpStream::connect(addr).await.expect("connect sse");
        stream
            .write_all(b"GET /api/events HTTP/1.1\r\nHost: localhost\r\nAccept: text/event-stream\r\n\r\n")
            .await
            .expect("write sse req");

        let mut collected = String::new();
        let mut chunk = [0u8; 2048];

        // Read initial connected chunk
        let n = tokio::time::timeout(Duration::from_secs(2), stream.read(&mut chunk))
            .await
            .expect("initial sse timeout")
            .expect("read initial sse");
        collected.push_str(&String::from_utf8_lossy(&chunk[..n]));
        assert!(collected.contains("text/event-stream"));

        // Broadcast a library_changed event
        let _ = tx.send(BridgeEvent::LibraryChanged {
            reason: "clipper_import".to_string(),
        });

        // Read until library_changed arrives
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while !collected.contains("clipper_import") && tokio::time::Instant::now() < deadline {
            let n = tokio::time::timeout(Duration::from_secs(1), stream.read(&mut chunk))
                .await
                .expect("event timeout")
                .expect("read event");
            if n == 0 {
                break;
            }
            collected.push_str(&String::from_utf8_lossy(&chunk[..n]));
        }

        assert!(collected.contains("\"type\":\"library_changed\""));
        assert!(collected.contains("\"reason\":\"clipper_import\""));
    }

    #[test]
    fn test_clipper_filename_sanitization_and_pdf_header() {
        assert_eq!(
            routes_clipper::sanitize_pdf_filename(Some("../../evil/my paper (2025)"), "fallback.pdf"),
            "my_paper__2025_.pdf"
        );
        assert_eq!(
            routes_clipper::sanitize_pdf_filename(None, "clipped_paper.pdf"),
            "clipped_paper.pdf"
        );
        assert!(routes_clipper::has_pdf_header(b"%PDF-1.7\n1 0 obj"));
        assert!(!routes_clipper::has_pdf_header(b"<html><body>Login</body></html>"));
    }
}
