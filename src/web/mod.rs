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
            "/api/torrents/bulk",
            post(routes::bulk_add_torrents).layer(DefaultBodyLimit::max(UPLOAD_BODY_LIMIT)),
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
            "/api/torrents/{hash}/category",
            put(routes::set_torrent_category),
        )
        .route("/api/torrents/{hash}/edit", put(routes::edit_torrent))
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

    let listener = tokio::net::TcpListener::bind(&addr).await?;
    axum::serve(listener, build_router(state))
        .with_graceful_shutdown(shutdown)
        .await?;

    Ok(())
}
