//! Web server module
//!
//! Exposes a REST API and SSE event stream for the torrent engine,
//! serving a TailwindCSS-based web UI on a configurable port.

pub mod auth;
pub mod routes;
pub mod sse;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::middleware;
use axum::routing::{delete, get, post, put};
use std::sync::Arc;
use tokio::sync::{RwLock, broadcast};
use tower_http::trace::TraceLayer;

use crate::config::AppConfig;
use crate::db::AppDatabase;
use crate::download::{DhtNode, DownloadEvent, DownloadManager, SeedingEngine};

pub use auth::AuthState;

/// Shared application state passed to all route handlers
#[derive(Clone)]
pub struct AppState {
    pub db: Arc<AppDatabase>,
    pub download_manager: Arc<DownloadManager>,
    pub config: Arc<RwLock<AppConfig>>,
    pub event_tx: broadcast::Sender<DownloadEvent>,
    /// Latest pre-serialized stats snapshot, refreshed by one global task and
    /// shared by all SSE clients (see `sse::spawn_stats_producer`).
    pub stats_rx: tokio::sync::watch::Receiver<String>,
    pub seeding_engine: Arc<SeedingEngine>,
    /// Shared DHT node — needed by routes that discover peers
    /// outside the engine's tick loop (e.g. metadata refresh).
    pub dht: Option<Arc<DhtNode>>,
    pub auth: AuthState,
    /// Flips to `true` when the process begins shutting down. Long-lived
    /// responses (the SSE stream) select on this so they terminate instead of
    /// holding graceful shutdown open forever. `start_server` installs the real
    /// channel; callers construct `AppState` with [`inert_shutdown`].
    pub shutdown_rx: tokio::sync::watch::Receiver<bool>,
}

/// A shutdown receiver that never fires.
///
/// Used as the placeholder in a freshly built [`AppState`]: [`start_server`]
/// replaces it with the receiver wired to the real shutdown signal. The sender
/// is kept alive for the process lifetime so `changed()`/`wait_for()` on the
/// placeholder pends rather than erroring out.
pub fn inert_shutdown() -> tokio::sync::watch::Receiver<bool> {
    static INERT: std::sync::OnceLock<tokio::sync::watch::Sender<bool>> =
        std::sync::OnceLock::new();
    INERT
        .get_or_init(|| tokio::sync::watch::channel(false).0)
        .subscribe()
}

/// Default request-body limit for the JSON API surface.
const DEFAULT_BODY_LIMIT: usize = 2 * 1024 * 1024;
/// Larger limit for routes that accept uploaded `.torrent` files.
const UPLOAD_BODY_LIMIT: usize = 250 * 1024 * 1024;

/// Build the axum router with all routes
pub fn build_router(state: AppState) -> Router {
    let auth_state = state.auth.clone();

    Router::new()
        // ── Public routes (login / logout) ───────────────────────
        .route("/login", get(routes::login_page))
        .route("/api/login", post(routes::login_submit))
        .route("/logout", get(routes::logout))
        // ── Protected routes ─────────────────────────────────────
        // Web UI
        .route("/", get(routes::index))
        // Torrent API
        .route("/api/torrents", get(routes::list_torrents))
        .route(
            "/api/torrents",
            post(routes::add_torrent).layer(DefaultBodyLimit::max(UPLOAD_BODY_LIMIT)),
        )
        .route(
            "/api/torrents/bulk-v2",
            post(routes::bulk_add_torrents_v2).layer(DefaultBodyLimit::max(UPLOAD_BODY_LIMIT)),
        )
        .route("/api/torrents/scan-preview", post(routes::scan_preview))
        .route("/api/torrents/{hash}", get(routes::get_torrent))
        .route("/api/torrents/{hash}", delete(routes::remove_torrent))
        .route("/api/torrents/{hash}/start", post(routes::start_torrent))
        .route("/api/torrents/{hash}/pause", post(routes::pause_torrent))
        .route(
            "/api/torrents/{hash}/recheck",
            post(routes::recheck_torrent),
        )
        .route("/api/torrents/{hash}/verify", post(routes::verify_torrent))
        .route(
            "/api/torrents/{hash}/move-to-final",
            post(routes::move_torrent_to_final),
        )
        .route(
            "/api/torrents/{hash}/refresh-metadata",
            post(routes::refresh_torrent_metadata),
        )
        .route(
            "/api/admin/scan-missing-metadata",
            get(routes::scan_missing_metadata),
        )
        .route(
            "/api/admin/reconcile-save-paths",
            post(routes::reconcile_save_paths),
        )
        .route(
            "/api/admin/retry-pending-moves",
            post(routes::retry_pending_moves),
        )
        .route(
            "/api/torrents/{hash}/category",
            put(routes::set_torrent_category),
        )
        .route("/api/torrents/{hash}/edit", put(routes::edit_torrent))
        .route(
            "/api/torrents/{hash}/limits",
            post(routes::set_torrent_limits),
        )
        .route(
            "/api/torrents/{hash}/files",
            post(routes::set_file_priorities),
        )
        .route(
            "/api/torrents/{hash}/trackers",
            post(routes::add_torrent_trackers),
        )
        // Category management
        .route("/api/categories", get(routes::list_categories))
        .route("/api/categories", post(routes::add_category))
        .route("/api/categories/{name}", put(routes::update_category))
        .route("/api/categories/{name}", delete(routes::remove_category))
        // Auth status (protected — 200 means authenticated)
        .route("/api/auth/status", get(routes::auth_status))
        // Statistics
        .route("/api/stats", get(routes::get_stats))
        // Configuration
        .route("/api/config", get(routes::get_config))
        .route("/api/config", put(routes::update_config))
        .route("/api/smtp/test", post(routes::test_smtp))
        // qBittorrent import
        .route("/api/import/qbittorrent", post(routes::import_qbittorrent))
        // NAS management
        .route("/api/nas", get(routes::list_nas))
        .route("/api/nas", post(routes::add_nas))
        .route("/api/nas/{index}", delete(routes::remove_nas))
        // RSS feed management
        .route("/api/rss", get(routes::get_rss_config))
        .route("/api/rss", put(routes::update_rss_config))
        .route("/api/rss/feeds", get(routes::list_rss_feeds))
        .route("/api/rss/feeds", post(routes::add_rss_feed))
        .route("/api/rss/feeds/{label}", put(routes::update_rss_feed))
        .route("/api/rss/feeds/{label}", delete(routes::remove_rss_feed))
        .route(
            "/api/rss/feeds/{label}/toggle",
            post(routes::toggle_rss_feed),
        )
        // SSE stream for live updates
        .route("/events", get(sse::sse_handler))
        // Static frontend assets (JS, CSS, etc.)
        .route("/assets/{*path}", get(routes::static_asset))
        // ── Middleware ────────────────────────────────────────────
        // Modest default request-body cap for the JSON/API surface; the
        // torrent-upload routes above opt into a much larger limit. Applying
        // 250 MB globally let unauthenticated endpoints like /api/login buffer
        // huge bodies and exhaust memory.
        .layer(DefaultBodyLimit::max(DEFAULT_BODY_LIMIT))
        .layer(middleware::from_fn_with_state(
            auth_state,
            auth::require_auth,
        ))
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

/// Start the web server on the configured address and port.
///
/// Runs until `shutdown` resolves, at which point axum stops accepting new
/// connections and drains in-flight requests before returning — giving the
/// caller a chance to flush persistent state.
pub async fn start_server<F>(state: AppState, shutdown: F) -> anyhow::Result<()>
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    let addr = {
        let config = state.config.read().await;
        config.socket_addr()
    };

    tracing::info!("Web UI available at http://{}", addr);

    // Wire the caller's shutdown future to a watch channel so long-lived
    // responses (the SSE stream) can observe it and end themselves. Without
    // this, a single connected SSE client keeps `with_graceful_shutdown`
    // waiting forever and the caller's flush/persist work never runs.
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let mut drain_rx = shutdown_tx.subscribe();

    let mut state = state;
    state.shutdown_rx = shutdown_rx;

    let listener = tokio::net::TcpListener::bind(&addr).await?;

    let signal = async move {
        shutdown.await;
        let _ = shutdown_tx.send(true);
    };

    let server = std::future::IntoFuture::into_future(
        axum::serve(listener, build_router(state)).with_graceful_shutdown(signal),
    );
    tokio::pin!(server);

    // Phase 1: run until either the server exits on its own or shutdown starts.
    tokio::select! {
        res = &mut server => return Ok(res?),
        _ = drain_rx.wait_for(|started| *started) => {}
    }

    // Phase 2: shutdown has begun — bound the drain so a wedged connection
    // can never block the state flush the caller performs after we return.
    match tokio::time::timeout(SHUTDOWN_DRAIN_TIMEOUT, &mut server).await {
        Ok(res) => res?,
        Err(_) => tracing::warn!(
            "Graceful shutdown still draining after {}s — abandoning in-flight connections",
            SHUTDOWN_DRAIN_TIMEOUT.as_secs()
        ),
    }

    Ok(())
}

/// Upper bound on how long we wait for in-flight connections to drain after a
/// shutdown signal before giving up and returning to the caller.
const SHUTDOWN_DRAIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
