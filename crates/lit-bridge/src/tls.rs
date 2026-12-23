use crate::BridgeState;
use anyhow::{Context, Result};
use axum::Router;
use axum_server::tls_rustls::RustlsConfig;
use parking_lot::Mutex;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, LazyLock, Once};

static CRYPTO_PROVIDER_INIT: Once = Once::new();
static HTTPS_LAST_ERROR: LazyLock<Mutex<String>> = LazyLock::new(|| Mutex::new(String::new()));

/// Install the `rustls` ring crypto provider once safely across the process.
#[allow(deprecated)]
pub fn ensure_rustls_crypto_provider() {
    CRYPTO_PROVIDER_INIT.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

/// Return the expected `(localhost.crt, localhost.key)` paths inside `certs_dir`.
pub fn cert_paths(certs_dir: &Path) -> (PathBuf, PathBuf) {
    (certs_dir.join("localhost.crt"), certs_dir.join("localhost.key"))
}

/// Return `true` when both `localhost.crt` and `localhost.key` exist as files.
pub fn certs_exist(certs_dir: &Path) -> bool {
    let (cert, key) = cert_paths(certs_dir);
    cert.is_file() && key.is_file()
}

/// Return the most recent HTTPS startup/runtime error message (empty if healthy).
pub fn last_https_error() -> String {
    HTTPS_LAST_ERROR.lock().clone()
}

fn set_last_https_error(msg: impl Into<String>) {
    *HTTPS_LAST_ERROR.lock() = msg.into();
}

/// Start the embedded localhost HTTPS listener on `127.0.0.1:<state.https_port>`
/// (and opportunistically `[::1]:<state.https_port>`) whenever `localhost.crt` and
/// `localhost.key` exist in `state.paths.certs_dir`.
///
/// Returns:
/// - `Ok(false)` if HTTPS is disabled (`LITREADER_DISABLE_HTTPS=1`) or cert/key files do not exist.
/// - `Ok(true)` if the HTTPS server is already running or was started successfully.
/// - `Err(_)` if certificates are invalid or the port could not be bound.
pub async fn start_https_server(state: Arc<BridgeState>, router: Router) -> Result<bool> {
    if std::env::var("ITERLIT_DISABLE_HTTPS").ok().as_deref() == Some("1")
        || std::env::var("LITREADER_DISABLE_HTTPS").ok().as_deref() == Some("1")
    {
        return Ok(false);
    }

    let (cert_path, key_path) = cert_paths(&state.paths.certs_dir);
    if !cert_path.is_file() || !key_path.is_file() {
        return Ok(false);
    }

    if state
        .https_running
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Ok(true);
    }

    ensure_rustls_crypto_provider();

    let config = match RustlsConfig::from_pem_file(&cert_path, &key_path)
        .await
        .with_context(|| {
            format!(
                "Failed to load TLS certificate/key from {} and {}",
                cert_path.display(),
                key_path.display()
            )
        }) {
        Ok(cfg) => cfg,
        Err(err) => {
            set_last_https_error(err.to_string());
            state.https_running.store(false, Ordering::SeqCst);
            return Err(err);
        }
    };

    let port = state.https_port;
    let v4_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let v4_listener = match TcpListener::bind(v4_addr).with_context(|| {
        format!("Could not bind localhost HTTPS listener on https://{v4_addr}")
    }) {
        Ok(listener) => listener,
        Err(err) => {
            set_last_https_error(err.to_string());
            state.https_running.store(false, Ordering::SeqCst);
            return Err(err);
        }
    };

    let bound_port = v4_listener.local_addr().map(|a| a.port()).unwrap_or(port);
    set_last_https_error("");

    // Opportunistically bind IPv6 loopback too so Windows `https://localhost:8443` connects
    // immediately without IPv6-to-IPv4 fallback delay.
    if port != 0 {
        let v6_addr = SocketAddr::from((Ipv6Addr::LOCALHOST, bound_port));
        if let Ok(v6_listener) = TcpListener::bind(v6_addr) {
            let v6_config = config.clone();
            let v6_router = router.clone();
            tokio::spawn(async move {
                tracing::debug!("IterLit HTTPS bridge also listening on https://{v6_addr}");
                if let Err(err) = axum_server::from_tcp_rustls(v6_listener, v6_config)
                    .serve(v6_router.into_make_service())
                    .await
                {
                    tracing::debug!("IPv6 HTTPS bridge listener exited: {err}");
                }
            });
        }
    }

    let state_for_task = state.clone();
    tokio::spawn(async move {
        tracing::info!("IterLit HTTPS bridge listening on https://127.0.0.1:{bound_port}");
        let res = axum_server::from_tcp_rustls(v4_listener, config)
            .serve(router.into_make_service())
            .await;
        if let Err(err) = res {
            let msg = format!("HTTPS bridge server stopped with error: {err}");
            tracing::warn!("{msg}");
            set_last_https_error(msg);
        }
        state_for_task.https_running.store(false, Ordering::SeqCst);
    });

    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn generated_self_signed_cert_loads_in_rustls() {
        ensure_rustls_crypto_provider();
        let tmp = tempfile::tempdir().unwrap();
        let (crt, key, created) =
            lit_core::word_setup::generate_localhost_tls_cert(tmp.path(), false).unwrap();
        assert!(created);
        let cfg = RustlsConfig::from_pem_file(&crt, &key).await;
        assert!(
            cfg.is_ok(),
            "RustlsConfig failed to load generated ECDSA P-256 cert: {:?}",
            cfg.err()
        );
    }
}
