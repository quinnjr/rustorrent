//! REST API route handlers

use axum::{
    Json,
    extract::{Multipart, Path, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use rust_embed::Embed;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;

use super::AppState;
use super::auth::SESSION_COOKIE;
use crate::config::{AppConfig, CategoryConfig};
use crate::download::{
    AddTorrentResult, DownloadStats, MetadataFetcher, MoveOutcome, MoveReadiness, info_hash_to_bytes,
};
use crate::qbittorrent::QBittorrentDatabase;
use crate::torrent::{FilePriority, ManagedTorrent, TorrentMetadata, TorrentParser, TorrentStatus};

// ── Embedded Frontend Assets ─────────────────────────────────────

#[derive(Embed)]
#[folder = "frontend/dist/"]
struct FrontendAssets;

fn serve_embedded(path: &str) -> Response {
    match FrontendAssets::get(path) {
        Some(content) => {
            let mime = mime_guess::from_path(path).first_or_octet_stream();
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, mime.as_ref())
                .header(header::CACHE_CONTROL, "public, max-age=31536000, immutable")
                .body(axum::body::Body::from(content.data.to_vec()))
                .unwrap()
        }
        None => Response::builder()
            .status(StatusCode::NOT_FOUND)
            .body(axum::body::Body::from("Not Found"))
            .unwrap(),
    }
}

/// Serve the main web UI
pub async fn index() -> Response {
    serve_embedded("index.html")
}

/// Serve static frontend assets (JS, CSS, etc.)
pub async fn static_asset(Path(path): Path<String>) -> Response {
    serve_embedded(&format!("assets/{}", path))
}

// ── Authentication ────────────────────────────────────────────────

/// Returns whether authentication is enabled.
///
/// This is a protected route — if it responds 200 the caller is
/// authenticated (or auth is disabled).  The frontend uses this to
/// decide whether to show the logout button, since the JWT cookie
/// is HttpOnly and invisible to JavaScript.
pub async fn auth_status(State(state): State<AppState>) -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "auth_enabled": state.auth.is_enabled()
    }))
}

/// Serve the login page.
pub async fn login_page(State(state): State<AppState>) -> Response {
    if !state.auth.is_enabled() {
        // No password configured — redirect straight to the main UI.
        return Response::builder()
            .status(StatusCode::SEE_OTHER)
            .header(header::LOCATION, "/")
            .body(axum::body::Body::empty())
            .unwrap()
            .into_response();
    }
    serve_embedded("login.html").into_response()
}

/// Request body for the login endpoint.
#[derive(Deserialize)]
pub struct LoginRequest {
    pub password: String,
}

/// Handle a login attempt.
pub async fn login_submit(
    State(state): State<AppState>,
    Json(req): Json<LoginRequest>,
) -> Response {
    match state.auth.login(&req.password) {
        Some(token) => {
            let cookie = format!(
                "{}={}; Path=/; HttpOnly; SameSite=Strict; Max-Age={}",
                SESSION_COOKIE,
                token,
                60 * 60 * 24 * 30, // 30 days
            );
            Response::builder()
                .status(StatusCode::OK)
                .header(header::SET_COOKIE, cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(r#"{"ok":true}"#))
                .unwrap()
                .into_response()
        }
        None => (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"error":"Invalid password"})),
        )
            .into_response(),
    }
}

/// Log out (clear JWT cookie).
pub async fn logout() -> Response {
    // Clear both the new JWT cookie and the legacy session cookie
    let clear_jwt = format!(
        "{}=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0",
        SESSION_COOKIE,
    );
    let clear_legacy = "rustorrent_session=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0";
    Response::builder()
        .status(StatusCode::SEE_OTHER)
        .header(header::SET_COOKIE, clear_jwt)
        .header(header::SET_COOKIE, clear_legacy)
        .header(header::LOCATION, "/login")
        .body(axum::body::Body::empty())
        .unwrap()
        .into_response()
}

// ── Torrent API ───────────────────────────────────────────────────

/// Serializable torrent info for the API
#[derive(Serialize, Debug)]
pub struct TorrentInfo {
    pub info_hash: String,
    pub name: String,
    pub status: String,
    pub progress: f64,
    pub total_size: u64,
    pub downloaded: u64,
    pub uploaded: u64,
    pub download_speed: u64,
    pub upload_speed: u64,
    pub peers: usize,
    pub seeds: usize,
    pub save_path: String,
    pub added_at: String,
    pub completed_at: Option<String>,
    pub eta: Option<u64>,
    pub category: Option<String>,
    pub tags: Vec<String>,
    pub source: String,
    /// Share ratio (uploaded / downloaded)
    pub ratio: f64,
    /// Populated when the engine has set an error on the torrent —
    /// explains why downloading stopped so the user can act on it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    /// Per-torrent download speed limit, bytes/sec (0 = inherit/unlimited).
    pub download_limit: u64,
    /// Per-torrent upload speed limit, bytes/sec (0 = inherit/unlimited).
    pub upload_limit: u64,
}

impl From<&ManagedTorrent> for TorrentInfo {
    fn from(t: &ManagedTorrent) -> Self {
        Self {
            info_hash: t.info_hash.clone(),
            name: t.name.clone(),
            status: t.status.to_string(),
            progress: t.progress,
            total_size: t.total_size(),
            downloaded: t.downloaded,
            uploaded: t.uploaded,
            download_speed: t.download_speed,
            upload_speed: t.upload_speed,
            peers: t.peers,
            seeds: t.seeds,
            save_path: t.save_path.display().to_string(),
            added_at: t.added_at.to_rfc3339(),
            completed_at: t.completed_at.map(|dt| dt.to_rfc3339()),
            eta: t.eta().map(|d| d.as_secs()),
            category: t.category.clone(),
            tags: t.tags.clone(),
            source: t.source.clone(),
            ratio: t.ratio(),
            error_message: t.error_message.clone(),
            // Filled from the Bandwidth map by the list/detail handlers;
            // `From` has no async access, so default to inherit here.
            download_limit: 0,
            upload_limit: 0,
        }
    }
}

/// File info for the API
#[derive(Serialize, Debug)]
pub struct FileInfoResponse {
    pub index: usize,
    pub path: String,
    pub size: u64,
    pub priority: String,
}

/// Detailed torrent info (single-torrent endpoint) — includes file list.
#[derive(Serialize, Debug)]
pub struct TorrentDetailInfo {
    #[serde(flatten)]
    pub info: TorrentInfo,
    pub files: Vec<FileInfoResponse>,
}

/// List all torrents
pub async fn list_torrents(State(state): State<AppState>) -> Json<Vec<TorrentInfo>> {
    let mut info = state
        .download_manager
        .map_torrents(|t| TorrentInfo::from(t))
        .await;
    // Overlay per-torrent speed limits from the live Bandwidth map.
    let bw = state.download_manager.bandwidth();
    for ti in &mut info {
        let (d, u) = bw.torrent_rates(&ti.info_hash).await;
        ti.download_limit = d;
        ti.upload_limit = u;
    }
    Json(info)
}

/// Get a specific torrent (with file list)
pub async fn get_torrent(
    State(state): State<AppState>,
    Path(hash): Path<String>,
) -> Result<Json<TorrentDetailInfo>, StatusCode> {
    match state.download_manager.get_torrent(&hash).await {
        Some(torrent) => {
            // Files may have been stripped during bulk restore to save
            // memory.  Reload from the database on demand for the detail
            // view.
            let file_list = if torrent.metadata.files.is_empty() {
                state
                    .db
                    .load_torrent_state(&hash)
                    .ok()
                    .flatten()
                    .and_then(|s| s.metadata)
                    .map(|m| m.files)
                    .unwrap_or_default()
            } else {
                torrent.metadata.files.clone()
            };

            let files: Vec<FileInfoResponse> = file_list
                .iter()
                .enumerate()
                .map(|(i, f)| FileInfoResponse {
                    index: i,
                    path: f.path.display().to_string(),
                    size: f.size,
                    priority: format!("{:?}", f.priority),
                })
                .collect();
            let mut info = TorrentInfo::from(&torrent);
            let (d, u) = state.download_manager.bandwidth().torrent_rates(&hash).await;
            info.download_limit = d;
            info.upload_limit = u;
            Ok(Json(TorrentDetailInfo { info, files }))
        }
        None => Err(StatusCode::NOT_FOUND),
    }
}

// ── File priority API ────────────────────────────────────────────

#[derive(Deserialize)]
pub struct FilePriorityEntry {
    pub index: usize,
    pub priority: String,
}

#[derive(Deserialize)]
pub struct SetFilePrioritiesRequest {
    pub priorities: Vec<FilePriorityEntry>,
}

fn parse_priority(s: &str) -> Result<FilePriority, String> {
    match s.to_ascii_lowercase().as_str() {
        "skip" => Ok(FilePriority::Skip),
        "low" => Ok(FilePriority::Low),
        "normal" => Ok(FilePriority::Normal),
        "high" => Ok(FilePriority::High),
        "maximum" => Ok(FilePriority::Maximum),
        _ => Err(format!("Invalid priority: {}", s)),
    }
}

/// Set file priorities for a torrent
pub async fn set_file_priorities(
    State(state): State<AppState>,
    Path(hash): Path<String>,
    Json(req): Json<SetFilePrioritiesRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let mut priorities = Vec::new();
    for entry in &req.priorities {
        let p = parse_priority(&entry.priority).map_err(|e| (StatusCode::BAD_REQUEST, e))?;
        priorities.push((entry.index, p));
    }

    state
        .download_manager
        .set_file_priorities(&hash, priorities)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    persist_torrent_state(&state, &hash).await;

    Ok(Json(
        serde_json::json!({ "message": "File priorities updated" }),
    ))
}

/// Request body for adding a torrent via magnet link
#[derive(Deserialize)]
pub struct AddTorrentRequest {
    pub magnet: Option<String>,
    pub save_path: Option<String>,
    pub category: Option<String>,
}

/// Add a torrent (multipart upload or magnet link).
///
/// When a `category` field is provided, the torrent is saved under
/// `<download_dir>/<category>/` automatically.
pub async fn add_torrent(
    State(state): State<AppState>,
    mut multipart: Multipart,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let mut magnet: Option<String> = None;
    let mut torrent_data: Option<Vec<u8>> = None;
    let mut save_path_override: Option<String> = None;
    let mut category: Option<String> = None;

    while let Ok(Some(field)) = multipart.next_field().await {
        let name = field.name().unwrap_or("").to_string();
        match name.as_str() {
            "torrent" => {
                torrent_data = field.bytes().await.ok().map(|b| b.to_vec());
            }
            "magnet" => {
                magnet = field.text().await.ok();
            }
            "save_path" => {
                save_path_override = field.text().await.ok();
            }
            "category" => {
                category = field.text().await.ok().filter(|s| !s.is_empty());
            }
            _ => {}
        }
    }

    // Validate + auto-register the category before it is joined into the save
    // path below.
    if let Some(ref cat) = category {
        validate_and_register_category(&state, cat).await?;
    }

    // Resolve save path: explicit override > category subpath > default
    let save_path = {
        let config = state.config.read().await;
        if let Some(ref explicit) = save_path_override {
            PathBuf::from(explicit)
        } else {
            config.effective_torrent_save_path(category.as_deref())
        }
    };

    // Parse torrent file or magnet link
    let metadata = if let Some(data) = torrent_data {
        TorrentParser::parse_bytes(&data)
            .map(|f| f.metadata)
            .map_err(|e| {
                (
                    StatusCode::BAD_REQUEST,
                    format!("Invalid torrent file: {}", e),
                )
            })?
    } else if let Some(magnet_uri) = magnet {
        TorrentParser::parse_magnet(&magnet_uri).map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                format!("Invalid magnet link: {}", e),
            )
        })?
    } else {
        return Err((
            StatusCode::BAD_REQUEST,
            "No torrent file or magnet link provided".to_string(),
        ));
    };

    match state
        .download_manager
        .add_torrent(metadata, save_path, "Web UI".to_string(), category.clone())
        .await
    {
        Ok(AddTorrentResult::Added(hash)) => {
            persist_torrent_state(&state, &hash).await;
            maybe_register_seeding(&state, &hash).await;

            let auto_start = state.config.read().await.auto_start;
            if auto_start {
                let _ = state.download_manager.start(&hash).await;
            }

            Ok(Json(serde_json::json!({
                "info_hash": hash,
                "message": "Torrent added successfully"
            })))
        }
        Ok(AddTorrentResult::Merged {
            info_hash,
            new_trackers,
        }) => {
            persist_torrent_state(&state, &info_hash).await;
            let msg = if new_trackers > 0 {
                format!(
                    "Torrent already exists — merged {} new tracker(s)",
                    new_trackers
                )
            } else {
                "Torrent already exists".to_string()
            };
            Ok(Json(serde_json::json!({
                "info_hash": info_hash,
                "message": msg
            })))
        }
        Err(e) => Err((StatusCode::CONFLICT, e.to_string())),
    }
}

// ── Two-step bulk add (v2) ──────────────────────────────────────

#[derive(Deserialize, Default)]
pub struct BulkV2TorrentItem {
    pub torrent_data: Option<String>,
    pub magnet: Option<String>,
    pub server_path: Option<String>,
    pub category: Option<String>,
    pub save_path: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub file_priorities: Vec<FilePriorityEntry>,
    /// Optional display-name override.
    #[serde(default)]
    pub rename: Option<String>,
    /// Per-item auto-start override; `None` falls back to the global setting.
    /// `Some(false)` adds the torrent paused.
    #[serde(default)]
    pub auto_start: Option<bool>,
    /// qBittorrent-style download-ordering toggles (persisted; ordering effect
    /// lands with the engine work).
    #[serde(default)]
    pub sequential: bool,
    #[serde(default)]
    pub first_last_first: bool,
    /// Content layout on disk. Only `Original` is implemented; any other value
    /// is rejected rather than silently ignored (see [`bulk_add_torrents_v2`]).
    #[serde(default)]
    pub content_layout: Option<ContentLayout>,
    /// Skip the initial hash check. Not implemented by the download engine, so
    /// a `true` value is rejected rather than silently ignored.
    #[serde(default)]
    pub skip_hash_check: bool,
}

/// How to lay a torrent's content out on disk. Only `Original` is supported;
/// the other variants are parsed so the API can return a clear error instead
/// of silently ignoring them. Mirrors the frontend `ContentLayout` union.
#[derive(Debug, Clone, Copy, Deserialize, Default, PartialEq, Eq)]
pub enum ContentLayout {
    #[default]
    Original,
    Subfolder,
    NoSubfolder,
}

#[derive(Deserialize)]
pub struct BulkV2Request {
    pub torrents: Vec<BulkV2TorrentItem>,
}

pub async fn bulk_add_torrents_v2(
    State(state): State<AppState>,
    Json(req): Json<BulkV2Request>,
) -> Json<BulkAddResponse> {
    use base64::Engine;

    let auto_start = state.config.read().await.auto_start;
    let mut added = 0;
    let mut merged = 0;
    let mut failed = 0;
    let mut errors = Vec::new();

    for item in &req.torrents {
        // These two knobs have no engine support yet. Accepting and ignoring
        // them would silently give the caller behaviour they didn't ask for, so
        // reject the item instead.
        if item.skip_hash_check {
            errors.push(
                "skip_hash_check is not supported: existing data is always hash-checked"
                    .to_string(),
            );
            failed += 1;
            continue;
        }
        if !matches!(item.content_layout, None | Some(ContentLayout::Original)) {
            errors.push(
                "content_layout is not supported: only \"Original\" layout is available"
                    .to_string(),
            );
            failed += 1;
            continue;
        }

        let category = item.category.as_deref().filter(|s| !s.is_empty());
        let tags: Vec<String> = item
            .tags
            .iter()
            .filter(|s| !s.is_empty())
            .cloned()
            .collect();

        if let Some(cat) = category {
            if let Err((_, msg)) = validate_category_name(cat) {
                errors.push(format!("Invalid category \"{}\": {}", cat, msg));
                failed += 1;
                continue;
            }
            ensure_category_registered(&state, cat).await;
        }

        let save_path = match item.save_path.as_deref().filter(|s| !s.is_empty()) {
            Some(explicit) => PathBuf::from(explicit),
            None => state
                .config
                .read()
                .await
                .effective_torrent_save_path(category),
        };

        // Decode/parse is CPU work, and `server_path` may read a slow/hung NAS
        // mount — run it off the async runtime like `scan_preview` does.
        let torrent_data = item.torrent_data.clone();
        let magnet = item.magnet.clone();
        let server_path = item.server_path.clone();
        let parsed = tokio::task::spawn_blocking(move || -> Result<TorrentMetadata, String> {
            if let Some(b64) = torrent_data {
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(&b64)
                    .map_err(|e| format!("Invalid base64: {}", e))?;
                Ok(TorrentParser::parse_bytes(&bytes)
                    .map_err(|e| format!("Invalid torrent: {}", e))?
                    .metadata)
            } else if let Some(magnet_uri) = magnet {
                TorrentParser::parse_magnet(&magnet_uri)
                    .map_err(|e| format!("Invalid magnet: {}", e))
            } else if let Some(path) = server_path {
                Ok(TorrentParser::parse_file(&path)
                    .map_err(|e| format!("{}: {}", path, e))?
                    .metadata)
            } else {
                Err("Item has no torrent data, magnet, or server path".to_string())
            }
        })
        .await;

        let metadata = match parsed {
            Ok(Ok(m)) => m,
            Ok(Err(msg)) => {
                errors.push(msg);
                failed += 1;
                continue;
            }
            Err(join_err) => {
                errors.push(format!("Parse task failed: {}", join_err));
                failed += 1;
                continue;
            }
        };

        // Apply file priorities from the request before adding.
        let mut metadata = metadata;
        for fp in &item.file_priorities {
            if let Ok(p) = parse_priority(&fp.priority) {
                if let Some(file) = metadata.files.get_mut(fp.index) {
                    file.priority = p;
                }
            }
        }

        match state
            .download_manager
            .add_torrent(
                metadata,
                save_path,
                "Web UI".to_string(),
                category.map(|s| s.to_string()),
            )
            .await
        {
            Ok(AddTorrentResult::Added(hash)) => {
                if !tags.is_empty() {
                    if let Err(e) = state.download_manager.update_tags(&hash, tags).await {
                        tracing::warn!("Failed to set tags for {}: {}", hash, e);
                    }
                }
                // Per-torrent download-ordering flags (only when non-default).
                if item.sequential || item.first_last_first {
                    if let Err(e) = state
                        .download_manager
                        .set_download_options(&hash, item.sequential, item.first_last_first)
                        .await
                    {
                        tracing::warn!("Failed to set download options for {}: {}", hash, e);
                    }
                }
                if let Some(new_name) = item
                    .rename
                    .as_ref()
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                {
                    if let Err(e) = state
                        .download_manager
                        .set_display_name(&hash, new_name.to_string())
                        .await
                    {
                        tracing::warn!("Failed to rename {}: {}", hash, e);
                    }
                }
                // Decide start/pause BEFORE persisting so the recorded status is
                // correct. Per-item auto-start override; None → global setting.
                // `Some(false)` must actively PAUSE — a torrent merely left in
                // Queued is auto-promoted to Downloading by the orchestration
                // tick, so "add paused" wouldn't hold (in memory or on restart).
                let mut pause_failed = false;
                if item.auto_start.unwrap_or(auto_start) {
                    // A failed start is user-recoverable (they click play), so
                    // warn-only is fine.
                    if let Err(e) = state.download_manager.start(&hash).await {
                        tracing::warn!("Failed to start {}: {}", hash, e);
                    }
                } else if let Err(e) = state.download_manager.pause(&hash).await {
                    // A failed pause actively does the wrong thing (the tick will
                    // promote the still-Queued torrent to Downloading), so surface
                    // it to the caller instead of silently reporting success.
                    tracing::warn!("Failed to pause {}: {}", hash, e);
                    errors.push(format!("Added {} but failed to pause it: {}", hash, e));
                    pause_failed = true;
                }
                persist_torrent_state(&state, &hash).await;
                maybe_register_seeding(&state, &hash).await;
                // The torrent exists either way, but a request that asked for
                // "add paused" and didn't get it is not a success — count it as
                // failed so the tallies agree with `errors`.
                if pause_failed {
                    failed += 1;
                } else {
                    added += 1;
                }
            }
            Ok(AddTorrentResult::Merged {
                info_hash,
                new_trackers,
            }) => {
                // A duplicate add merges into the existing torrent; its per-add
                // settings (sequential/first_last/rename/auto_start) are
                // intentionally NOT re-applied so a re-add can't clobber the
                // live torrent's config. Only newly-seen trackers are persisted.
                if new_trackers > 0 {
                    persist_torrent_state(&state, &info_hash).await;
                }
                merged += 1;
            }
            Err(e) => {
                errors.push(e.to_string());
                failed += 1;
            }
        }
    }

    Json(BulkAddResponse {
        added,
        merged,
        failed,
        errors,
    })
}

#[derive(Deserialize)]
pub struct ScanPreviewRequest {
    pub directory: String,
}

#[derive(Serialize, Debug)]
pub struct ScanPreviewItem {
    pub name: String,
    pub info_hash: String,
    pub total_size: u64,
    pub path: String,
}

#[derive(Serialize, Debug)]
pub struct ScanPreviewResponse {
    pub torrents: Vec<ScanPreviewItem>,
    pub errors: Vec<String>,
}

pub async fn scan_preview(
    Json(req): Json<ScanPreviewRequest>,
) -> Result<Json<ScanPreviewResponse>, (StatusCode, String)> {
    let dir = req.directory.trim().to_string();
    if dir.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "Directory path is required".into()));
    }

    // Directory listing + parsing every .torrent is blocking I/O (and the
    // directory may live on a slow/hung NAS mount) — run it off the runtime.
    let (torrents, errors) = tokio::task::spawn_blocking(move || {
        let entries =
            std::fs::read_dir(&dir).map_err(|e| format!("Cannot read directory: {}", e))?;

        let mut torrents = Vec::new();
        let mut errors = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "torrent") {
                match TorrentParser::parse_file(&path) {
                    Ok(f) => torrents.push(ScanPreviewItem {
                        name: f.metadata.name.clone(),
                        info_hash: f.metadata.info_hash.clone(),
                        total_size: f.metadata.total_size,
                        path: path.to_string_lossy().into_owned(),
                    }),
                    Err(e) => errors.push(format!("{}: {}", path.display(), e)),
                }
            }
        }
        Ok::<_, String>((torrents, errors))
    })
    .await
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Scan task panicked: {}", e),
        )
    })?
    .map_err(|e| (StatusCode::BAD_REQUEST, e))?;

    Ok(Json(ScanPreviewResponse { torrents, errors }))
}

/// Remove a torrent. Pass `?delete_files=true` to also delete its data on disk.
pub async fn remove_torrent(
    State(state): State<AppState>,
    Path(hash): Path<String>,
    axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    let delete_files = params
        .get("delete_files")
        .map(|v| v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);

    state
        .download_manager
        .remove(&hash, delete_files)
        .await
        .map_err(|_| StatusCode::NOT_FOUND)?;

    // Stop seeding it too — otherwise the SeedingEngine keeps announcing the
    // (now-removed, possibly deleted) torrent to trackers and serving pieces.
    state.seeding_engine.remove(&hash).await;

    // Remove from database
    let _ = state.db.remove_torrent_state(&hash);

    Ok(Json(serde_json::json!({
        "message": "Torrent removed"
    })))
}

/// Start a torrent
pub async fn start_torrent(
    State(state): State<AppState>,
    Path(hash): Path<String>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    state
        .download_manager
        .start(&hash)
        .await
        .map_err(|_| StatusCode::NOT_FOUND)?;
    persist_torrent_state(&state, &hash).await;
    Ok(Json(serde_json::json!({"message": "Torrent started"})))
}

/// Pause a torrent
pub async fn pause_torrent(
    State(state): State<AppState>,
    Path(hash): Path<String>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    state
        .download_manager
        .pause(&hash)
        .await
        .map_err(|_| StatusCode::NOT_FOUND)?;
    persist_torrent_state(&state, &hash).await;
    Ok(Json(serde_json::json!({"message": "Torrent paused"})))
}

/// Recheck a torrent's files against its piece hashes and apply the result:
/// damaged or partial data goes back to the download queue.
pub async fn recheck_torrent(
    State(state): State<AppState>,
    Path(hash): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    // Bulk-restored torrents have no hashes in memory; without them the
    // recheck can only compare sizes, which partial files pass.
    if let Err(e) = state.download_manager.hydrate_metadata(&state.db, &hash).await {
        tracing::warn!("Recheck of {hash} is size-only, no piece hashes: {e:#}");
    }

    state
        .download_manager
        .recheck(&hash)
        .await
        .map_err(|e| (StatusCode::NOT_FOUND, e.to_string()))?;

    // Persist state after recheck
    persist_torrent_state(&state, &hash).await;
    // Register with the seeding engine if now seeding; otherwise make sure it
    // stops offering data that just failed the check.
    if state.download_manager.seed_entry_for(&hash).await.is_some() {
        maybe_register_seeding(&state, &hash).await;
    } else {
        state.seeding_engine.remove(&hash).await;
    }

    Ok(Json(serde_json::json!({"message": "Recheck completed"})))
}

/// Manually retry a stuck incomplete→final move for one finished torrent.
///
/// Finished torrents normally move out of the staging (incomplete) directory
/// at completion time, but a transient failure (e.g. a storage hiccup) can
/// leave the bytes behind with the move still pending. This endpoint drives
/// that owed move on demand instead of waiting for the next restart,
/// reconcile sweep, or location poll.
pub async fn move_torrent_to_final(
    State(state): State<AppState>,
    Path(hash): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let dest = match state.download_manager.pending_move_status(&hash).await {
        MoveReadiness::Unknown => {
            return Err((StatusCode::NOT_FOUND, "Torrent not found".to_string()));
        }
        MoveReadiness::Unfinished => {
            return Err((
                StatusCode::CONFLICT,
                "Torrent is not finished yet; its move runs at completion".to_string(),
            ));
        }
        MoveReadiness::NoPendingMove => {
            return Err((
                StatusCode::CONFLICT,
                "No pending move: files are already at their final location".to_string(),
            ));
        }
        MoveReadiness::Ready(dest) => dest,
    };

    match state.download_manager.retry_one_pending_move(&hash).await {
        MoveOutcome::Moved => {}
        MoveOutcome::StillPending => {
            // Server-local paths stay in the logs, not the API response.
            tracing::warn!(
                "Manual move for {} to {} failed; still pending",
                hash,
                dest.display()
            );
            return Err((
                StatusCode::UNPROCESSABLE_ENTITY,
                "Move failed; see server logs — still pending".to_string(),
            ));
        }
        MoveOutcome::Missing => {
            // The pending move is cleared in memory; flush the clear so it
            // cannot resurrect from the stale row on restart.
            persist_torrent_state(&state, &hash).await;
            return Err((
                StatusCode::UNPROCESSABLE_ENTITY,
                "Torrent files are missing at both the staging and destination paths".to_string(),
            ));
        }
    }

    // Persist the settled location and refresh the seeding entry, which was
    // built against the old (staging) path.
    persist_torrent_state(&state, &hash).await;
    refresh_seeding_entry(&state, &hash).await;

    let Some(torrent) = state.download_manager.get_torrent(&hash).await else {
        return Err((
            StatusCode::NOT_FOUND,
            "Torrent moved but no longer exists".to_string(),
        ));
    };
    Ok(Json(serde_json::json!({
        "message": "Torrent moved to its final location",
        "moved": true,
        "save_path": torrent.save_path.display().to_string(),
    })))
}

/// Full SHA1 hash verification of all pieces — read-only.
///
/// Reads every piece from disk, hashes it, and compares against the
/// torrent metadata. The torrent's status, progress, and on-disk
/// location are never modified by this endpoint; callers can use
/// `recheck` afterwards if they want to apply the result.
pub async fn verify_torrent(
    State(state): State<AppState>,
    Path(hash): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state
        .download_manager
        .hydrate_metadata(&state.db, &hash)
        .await
        .map_err(|e| (StatusCode::UNPROCESSABLE_ENTITY, e.to_string()))?;

    let result = state
        .download_manager
        .verify(&hash)
        .await
        .map_err(|e| (StatusCode::NOT_FOUND, e.to_string()))?;

    Ok(Json(serde_json::json!({
        "message": if result.all_valid { "All pieces valid" } else { "Pieces failed verification" },
        "info_hash": result.info_hash,
        "valid_pieces": result.valid_pieces,
        "total_pieces": result.total_pieces,
        "all_valid": result.all_valid,
        "progress": result.progress,
        "verified_bytes": result.verified_bytes,
        "total_bytes": result.total_bytes,
        "invalid_pieces": result.invalid_pieces,
        "read_error_pieces": result.read_error_pieces,
    })))
}

/// Refresh a torrent's metadata (piece_hashes, files, trackers) by
/// asking peers via BEP 9 ut_metadata.
///
/// Intended for torrents whose DB record has had its piece_hashes
/// stripped by the old persist bug: the heavy fields can't be
/// reconstructed from existing state, but peers still seeding the
/// torrent can serve the original info dictionary.  Peer discovery
/// uses the torrent's existing trackers plus DHT; if both sets are
/// empty we can't do anything but return 422.
///
/// Status/progress/path are left untouched.  Callers typically follow
/// up with a POST /verify to check the restored metadata against the
/// on-disk files.
/// Ceiling on the peer-discovery + ut_metadata exchange performed by
/// [`refresh_torrent_metadata`].
const METADATA_REFRESH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

pub async fn refresh_torrent_metadata(
    State(state): State<AppState>,
    Path(hash): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let (info_hash_bytes, trackers, in_memory_has_hashes) = {
        let torrent = state
            .download_manager
            .get_torrent(&hash)
            .await
            .ok_or((StatusCode::NOT_FOUND, "Torrent not found".to_string()))?;
        let bytes = info_hash_to_bytes(&torrent.metadata.info_hash)
            .ok_or((StatusCode::BAD_REQUEST, "Invalid info_hash".to_string()))?;
        let trackers = torrent.metadata.all_trackers();
        let has = !torrent.metadata.piece_hashes.is_empty();
        (bytes, trackers, has)
    };

    // Bulk-restore strips piece_hashes from the in-memory copy, so
    // absence there doesn't mean the DB record is actually broken.
    // Check the DB before spending ~30s on peer discovery.  If either
    // side has full metadata, hydrate from the DB and we're done.
    if !in_memory_has_hashes {
        if let Ok(Some(st)) = state.db.load_torrent_state(&hash) {
            if st
                .metadata
                .as_ref()
                .map(|m| !m.piece_hashes.is_empty())
                .unwrap_or(false)
            {
                state
                    .download_manager
                    .hydrate_metadata(&state.db, &hash)
                    .await
                    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
                return Ok(Json(serde_json::json!({
                    "message": "Metadata restored from local database; no peer fetch needed",
                    "refreshed": false,
                })));
            }
        }
    } else {
        return Ok(Json(serde_json::json!({
            "message": "Metadata already present; no refresh needed",
            "refreshed": false,
        })));
    }

    if trackers.is_empty() && state.dht.is_none() {
        return Err((
            StatusCode::UNPROCESSABLE_ENTITY,
            "No trackers and no DHT available — cannot discover peers".to_string(),
        ));
    }

    let fetcher = Arc::new(MetadataFetcher::new(
        hash.clone(),
        info_hash_bytes,
        trackers,
        state.download_manager.peer_id(),
        state.seeding_engine.port().await,
        state.download_manager.http_client(),
        state.dht.clone(),
    ));

    // Peer discovery + the ut_metadata exchange are unbounded network work;
    // without a ceiling a single request can pin a connection (and its handler
    // task) indefinitely.
    let new_meta = match tokio::time::timeout(METADATA_REFRESH_TIMEOUT, fetcher.fetch()).await {
        Ok(Some(meta)) => meta,
        Ok(None) => {
            return Err((
                StatusCode::GATEWAY_TIMEOUT,
                "No peer provided valid metadata within the timeout".to_string(),
            ));
        }
        Err(_) => {
            return Err((
                StatusCode::GATEWAY_TIMEOUT,
                format!(
                    "Metadata fetch did not complete within {}s",
                    METADATA_REFRESH_TIMEOUT.as_secs()
                ),
            ));
        }
    };

    let num_pieces = new_meta.num_pieces;
    let total_size = new_meta.total_size;
    let piece_length = new_meta.piece_length;
    let files_count = new_meta.files.len();

    state
        .download_manager
        .apply_refreshed_metadata(&hash, new_meta)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    // Persist the refreshed metadata.  The merge-on-save logic in
    // db::save_torrent_state is harmless here (incoming piece_hashes
    // is non-empty, so it wins) and protects us if some race were to
    // strip them before this write lands.
    persist_torrent_state(&state, &hash).await;

    tracing::info!(
        "Refreshed metadata for {}: {} pieces, {} bytes, piece_length={}, files={}",
        hash,
        num_pieces,
        total_size,
        piece_length,
        files_count,
    );

    Ok(Json(serde_json::json!({
        "message": "Metadata refreshed from peers",
        "refreshed": true,
        "num_pieces": num_pieces,
        "total_size": total_size,
        "piece_length": piece_length,
        "files": files_count,
    })))
}

/// Result of the blocking DB sweep performed by [`scan_missing_metadata`].
struct ScanResult {
    total: usize,
    healthy: usize,
    broken_recoverable: Vec<serde_json::Value>,
    broken_unrecoverable: Vec<serde_json::Value>,
    unreadable: Vec<String>,
}

/// Scan the DB for torrents with stripped piece_hashes.
///
/// Returns three buckets: `broken_recoverable` (empty piece_hashes +
/// has trackers or DHT is available), `broken_unrecoverable` (empty
/// piece_hashes + no trackers + no DHT), and `healthy_count` (total
/// torrents with piece_hashes intact).  Intended as the pre-check for
/// a fleet-wide refresh-metadata backfill.
pub async fn scan_missing_metadata(
    State(state): State<AppState>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let dht_available = state.dht.is_some();
    let db = state.db.clone();

    // Every step below is synchronous redb work (a full table scan plus a
    // multi-MB deserialize per broken record) — it must not run on an async
    // executor thread or it stalls every other request.
    let scan = tokio::task::spawn_blocking(move || -> anyhow::Result<ScanResult> {
        let states = db.load_torrent_states()?;
        let total = states.len();

        // load_torrent_states uses the bulk deserializer which strips
        // piece_hashes to save memory — re-read each record individually
        // to inspect real state.  Trackers live on the bulk struct so
        // they survive, but piece_hashes require the full load.
        let mut broken_recoverable = Vec::new();
        let mut broken_unrecoverable = Vec::new();
        let mut healthy = 0usize;
        let mut unreadable = Vec::new();

        // Cheap one-pass probe of piece-hash presence. Only the (typically few)
        // records that lack hashes get a full deserialize below; the healthy
        // majority never pays the multi-MB parse cost.
        let presence: std::collections::HashMap<String, bool> =
            db.scan_piece_hash_presence()?.into_iter().collect();

        for st in &states {
            if presence.get(&st.info_hash).copied().unwrap_or(false) {
                healthy += 1;
                continue;
            }

            // No piece hashes — load the full record only for these to inspect
            // metadata trackers for the recoverable/unrecoverable classification.
            let metadata_has_trackers = match db.load_torrent_state(&st.info_hash) {
                Ok(Some(full)) => full
                    .metadata
                    .as_ref()
                    .map(|m| !m.all_trackers().is_empty())
                    .unwrap_or(false),
                Ok(None) => {
                    unreadable.push(st.info_hash.clone());
                    continue;
                }
                Err(e) => {
                    tracing::warn!("scan: failed to load {}: {}", st.info_hash, e);
                    unreadable.push(st.info_hash.clone());
                    continue;
                }
            };

            let has_trackers = !st.trackers.is_empty() || metadata_has_trackers;
            let entry = serde_json::json!({
                "info_hash": st.info_hash,
                "name": st.name,
                "trackers": st.trackers.len(),
            });
            if has_trackers || dht_available {
                broken_recoverable.push(entry);
            } else {
                broken_unrecoverable.push(entry);
            }
        }

        Ok(ScanResult {
            total,
            healthy,
            broken_recoverable,
            broken_unrecoverable,
            unreadable,
        })
    })
    .await
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Scan task panicked: {}", e),
        )
    })?
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let ScanResult {
        total,
        healthy,
        broken_recoverable,
        broken_unrecoverable,
        unreadable,
    } = scan;

    Ok(Json(serde_json::json!({
        "total": total,
        "healthy_count": healthy,
        "broken_recoverable_count": broken_recoverable.len(),
        "broken_unrecoverable_count": broken_unrecoverable.len(),
        "dht_available": dht_available,
        "broken_recoverable": broken_recoverable,
        "broken_unrecoverable": broken_unrecoverable,
        "unreadable": unreadable,
    })))
}

/// Walk every completed torrent and re-place it under its category's
/// expected directory, persisting any changes made.
///
/// Defaults to a dry-run (no I/O, no DB writes); pass
/// `?dry_run=false` to actually move files and persist the new
/// save_paths.  Useful after a category restructure, after manual
/// disk moves, or for fleet hygiene when categories drift from
/// configured defaults.
pub async fn reconcile_save_paths(
    State(state): State<AppState>,
    axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Result<Json<crate::download::ReconcileReport>, (StatusCode, String)> {
    use crate::download::ReconcileStatus;
    let dry_run = params
        .get("dry_run")
        .map(|v| !v.eq_ignore_ascii_case("false"))
        .unwrap_or(true);

    let app_config = state.config.read().await.clone();
    // Sweep, persist what moved, and surface persist failures — one shared
    // helper with the background location poll (see `reconcile_and_persist`).
    // The report shape stays bare `ReconcileReport` for the web UI; persist
    // failures ride the warn log with re-invoke guidance.
    let (report, persist_failed) = state
        .download_manager
        .reconcile_and_persist(&state.db, &app_config, dry_run)
        .await;
    if !persist_failed.is_empty() {
        tracing::warn!(
            "Reconcile sweep: persistence failed for {} torrent(s); re-invoke to retry (no background poll to re-drive them if disabled)",
            persist_failed.len()
        );
    }
    if !dry_run {
        // Refresh seeding entries for relocated torrents: entries built at
        // completion time still point at the old paths. Both Moved (bytes
        // relocated) and MetadataCorrected (pointer advanced to where the
        // bytes already were) leave a stale entry behind.
        for action in &report.actions {
            if matches!(
                action.status,
                ReconcileStatus::Moved | ReconcileStatus::MetadataCorrected
            ) {
                refresh_seeding_entry(&state, &action.info_hash).await;
            }
        }
    }

    tracing::info!(
        "Reconcile sweep ({}): completed={} already_correct={} moved={} would_move={} \
         metadata_corrected={} would_correct={} missing={} errors={}",
        if dry_run { "dry-run" } else { "live" },
        report.total_completed,
        report.already_correct,
        report.moved,
        report.would_move,
        report.metadata_corrected,
        report.would_correct_metadata,
        report.missing,
        report.errors,
    );

    Ok(Json(report))
}

/// Manually retry every stuck incomplete→final move across all finished
/// torrents. Performs the same work as the startup check, the reconcile
/// sweep, and the background location poll — this endpoint just triggers it
/// on demand.
pub async fn retry_pending_moves(
    State(state): State<AppState>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let outcome = state.download_manager.retry_pending_moves().await;
    let moved_count = outcome.moved.len();
    if !outcome.moved.is_empty() || !outcome.cleared_missing.is_empty() {
        // Persist relocated torrents and cleared vanished-data moves alike.
        let mut settled = outcome.moved.clone();
        settled.extend(outcome.cleared_missing.iter().cloned());
        persist_torrent_states(&state, &settled).await;
        for hash in &outcome.moved {
            refresh_seeding_entry(&state, hash).await;
        }
    }
    Ok(Json(serde_json::json!({
        "moved": outcome.moved,
        "moved_count": moved_count,
        "cleared_missing": outcome.cleared_missing,
    })))
}

/// Helper: persist a torrent's current state into the database.
///
/// Records the torrent's ACTUAL location plus any still-pending
/// incomplete→final move (see `DownloadManager::persistable_state`) so a
/// restart restores both where the data is and where it still needs to go.
/// Persisting the pending destination as the location instead would record
/// a failed move as a success and strand the data in the staging directory.
async fn persist_torrent_state(state: &AppState, info_hash: &str) {
    if !state
        .download_manager
        .persist_hashes(&state.db, &[info_hash.to_string()])
        .await
        .is_empty()
    {
        tracing::warn!("Failed to persist torrent state for {}", info_hash);
    }
}

/// Helper: persist several torrents' current state in one transaction.
///
/// Same actual-location-plus-pending-move rule as [`persist_torrent_state`],
/// but a single committed write instead of one fsync per torrent —
/// meaningfully faster for the bulk paths (imports, reconcile sweeps).
/// Returns the hashes still failing so callers can re-drive them.
async fn persist_torrent_states(state: &AppState, info_hashes: &[String]) -> Vec<String> {
    if info_hashes.is_empty() {
        return Vec::new();
    }
    let failed = state
        .download_manager
        .persist_hashes(&state.db, info_hashes)
        .await;
    if !failed.is_empty() {
        tracing::warn!("Failed to persist {} torrent state(s)", failed.len());
    }
    failed
}

/// Register a torrent with the seeding engine if it is in Seeding state.
async fn maybe_register_seeding(state: &AppState, info_hash: &str) {
    if let Some(entry) = state.download_manager.seed_entry_for(info_hash).await {
        state.seeding_engine.add(entry).await;
    }
}

/// Refresh a torrent's seeding entry after its files moved, warning when a
/// Seeding torrent yields no entry (the engine would keep serving the old
/// path with zero visibility).
async fn refresh_seeding_entry(state: &AppState, info_hash: &str) {
    if let Some(entry) = state.download_manager.seed_entry_for(info_hash).await {
        state.seeding_engine.add(entry).await;
    } else if let Some(torrent) = state.download_manager.get_torrent(info_hash).await {
        if torrent.status == TorrentStatus::Seeding {
            tracing::warn!(
                "Moved torrent {info_hash} is Seeding but produced no seeding entry; \
                 engine still serves the old path"
            );
        }
    }
}

// ── Statistics ────────────────────────────────────────────────────

/// Get global download statistics
pub async fn get_stats(State(state): State<AppState>) -> Json<DownloadStats> {
    let stats = state.download_manager.get_stats().await;
    Json(stats)
}

// ── Configuration ─────────────────────────────────────────────────

/// Get current configuration
pub async fn get_config(State(state): State<AppState>) -> Json<AppConfig> {
    let config = state.config.read().await;
    Json(config.clone())
}

/// Update configuration
pub async fn update_config(
    State(state): State<AppState>,
    Json(new_config): Json<AppConfig>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    // Save to database
    state.db.save_config(&new_config).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Failed to save config: {}", e),
        )
    })?;

    // Update in-memory config
    {
        let mut config = state.config.write().await;
        *config = new_config;
    }

    // Update download manager config
    let config = state.config.read().await;
    state
        .download_manager
        .set_config(config.download.clone())
        .await;
    state
        .download_manager
        .set_incomplete_path(config.incomplete_path.clone())
        .await;

    Ok(Json(
        serde_json::json!({"message": "Configuration updated"}),
    ))
}

/// Send a test email using the SMTP settings in the request body.
///
/// The body is the (possibly unsaved) SMTP config from the settings form,
/// so users can verify credentials before committing them.
pub async fn test_smtp(
    Json(smtp): Json<crate::config::SmtpConfig>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    if !smtp.is_configured() {
        return Err((
            StatusCode::BAD_REQUEST,
            "SMTP host, From address and at least one recipient are required".to_string(),
        ));
    }
    crate::email::send_test(&smtp)
        .await
        .map_err(|e| (StatusCode::BAD_GATEWAY, format!("{:#}", e)))?;
    Ok(Json(serde_json::json!({"message": "Test email sent"})))
}

// ── qBittorrent Import ────────────────────────────────────────────

#[derive(Deserialize)]
pub struct ImportRequest {
    pub path: Option<String>,
}

#[derive(Serialize, Debug)]
pub struct ImportResponse {
    pub imported: usize,
    pub merged: usize,
    pub errors: Vec<String>,
}

#[derive(Serialize)]
pub struct BulkAddResponse {
    pub added: usize,
    pub merged: usize,
    pub failed: usize,
    pub errors: Vec<String>,
}

/// Import torrents from qBittorrent.
///
/// Categories from qBittorrent are preserved and used to place imported
/// torrents into the correct category subdirectories.
pub async fn import_qbittorrent(
    State(state): State<AppState>,
    Json(req): Json<ImportRequest>,
) -> Result<Json<ImportResponse>, (StatusCode, String)> {
    // Find qBittorrent config path
    let config_path = if let Some(path) = req.path {
        PathBuf::from(path)
    } else {
        QBittorrentDatabase::default_config_path().ok_or((
            StatusCode::NOT_FOUND,
            "qBittorrent config not found. Provide a path.".to_string(),
        ))?
    };

    let qbt_db = std::sync::Arc::new(QBittorrentDatabase::new(&config_path));

    // Reading the qBittorrent SQLite DB and walking BT_backup is blocking,
    // synchronous I/O — run it off the async runtime so a large or NAS-hosted
    // backup can't pin a tokio worker and stall other requests.
    let import_db = qbt_db.clone();
    let result = tokio::task::spawn_blocking(move || import_db.import_all())
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Import task panicked: {}", e),
            )
        })?
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Import failed: {}", e),
            )
        })?;

    let mut imported = 0;
    let mut merged = 0;
    let mut errors = result.errors;

    // Locate and parse every torrent's .torrent file in ONE blocking pass
    // rather than a thread-pool round-trip per torrent.
    let find_db = qbt_db.clone();
    let hashes: Vec<String> = result
        .torrents
        .iter()
        .map(|q| q.info_hash.clone())
        .collect();
    let parsed_all = tokio::task::spawn_blocking(move || {
        hashes
            .into_iter()
            .map(|info_hash| {
                find_db
                    .find_torrent_file(&info_hash)
                    .map(|tf| TorrentParser::parse_file(&tf).map(|f| f.metadata))
            })
            .collect::<Vec<_>>()
    })
    .await
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Parse task panicked: {}", e),
        )
    })?;

    // Collect the touched hashes and flush them in one transaction after the
    // loop rather than fsyncing once per imported torrent.
    let mut to_persist: Vec<String> = Vec::new();

    for (qbt, parsed) in result.torrents.iter().zip(parsed_all) {
        let metadata = match parsed {
            Some(Ok(md)) => Some(md),
            Some(Err(e)) => {
                errors.push(format!("Failed to parse {}: {}", qbt.name, e));
                continue;
            }
            None => {
                errors.push(format!("No .torrent file found for {}", qbt.name));
                continue;
            }
        };

        if let Some(metadata) = metadata {
            let category = qbt.category.clone().filter(|c| !c.is_empty());

            // Reject a category name that would escape the download root; skip
            // the torrent rather than import it under an unsafe category.
            if let Some(ref cat) = category {
                if let Err((_, msg)) = validate_category_name(cat) {
                    errors.push(format!(
                        "Skipping {}: invalid category \"{}\" — {}",
                        qbt.name, cat, msg
                    ));
                    continue;
                }
                ensure_category_registered(&state, cat).await;
            }

            // Use the original qBittorrent save path if it exists,
            // otherwise compute a category-aware path from our config
            let torrent_save_path = if qbt.save_path.exists() {
                qbt.save_path.clone()
            } else {
                let config = state.config.read().await;
                config.effective_torrent_save_path(category.as_deref())
            };

            match state
                .download_manager
                .add_torrent(
                    metadata,
                    torrent_save_path.clone(),
                    "qBittorrent Import".to_string(),
                    category.clone(),
                )
                .await
            {
                Ok(AddTorrentResult::Added(hash)) => {
                    to_persist.push(hash);
                    imported += 1;
                }
                Ok(AddTorrentResult::Merged {
                    info_hash,
                    new_trackers,
                }) => {
                    if new_trackers > 0 {
                        to_persist.push(info_hash);
                    }
                    merged += 1;
                }
                Err(e) => {
                    errors.push(format!("{}: {}", qbt.name, e));
                }
            }
        }
    }

    persist_torrent_states(&state, &to_persist).await;

    Ok(Json(ImportResponse {
        imported,
        merged,
        errors,
    }))
}

// ── NAS Management ────────────────────────────────────────────────

/// Serializable NAS info
#[derive(Serialize)]
pub struct NasInfo {
    pub index: usize,
    pub name: String,
    pub storage_type: String,
    pub host: String,
    pub share: String,
    pub mount_point: String,
    pub save_path: String,
    pub is_active: bool,
}

/// List NAS configurations
pub async fn list_nas(State(state): State<AppState>) -> Json<Vec<NasInfo>> {
    let config = state.config.read().await;
    let nas_list: Vec<NasInfo> = config
        .nas_configs
        .iter()
        .enumerate()
        .map(|(i, nas)| NasInfo {
            index: i,
            name: nas.name.clone(),
            storage_type: nas.storage_type.to_string(),
            host: nas.host.clone(),
            share: nas.share.clone(),
            mount_point: nas.mount_point.display().to_string(),
            save_path: nas.full_save_path().display().to_string(),
            is_active: config.active_nas == Some(i),
        })
        .collect();
    Json(nas_list)
}

/// Add a NAS configuration
pub async fn add_nas(
    State(state): State<AppState>,
    Json(nas): Json<crate::nas::NasConfig>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    if let Err(e) = nas.validate() {
        return Err((StatusCode::BAD_REQUEST, e));
    }

    let mut config = state.config.write().await;
    config.add_nas(nas);

    state
        .db
        .save_config(&config)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(serde_json::json!({"message": "NAS added"})))
}

/// Remove a NAS configuration
pub async fn remove_nas(
    State(state): State<AppState>,
    Path(index): Path<usize>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let mut config = state.config.write().await;

    if index >= config.nas_configs.len() {
        return Err((StatusCode::NOT_FOUND, "NAS index out of range".to_string()));
    }

    config.remove_nas(index);

    state
        .db
        .save_config(&config)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(serde_json::json!({"message": "NAS removed"})))
}

// ── Category Management ───────────────────────────────────────────

/// Category info returned by the API, including torrent counts
#[derive(Serialize)]
pub struct CategoryInfo {
    pub name: String,
    pub save_subpath: Option<String>,
    /// Absolute default-save-path override, if configured.
    pub default_save_path: Option<String>,
    pub save_path: String,
    pub torrent_count: usize,
}

/// List all configured categories with torrent counts
pub async fn list_categories(State(state): State<AppState>) -> Json<Vec<CategoryInfo>> {
    let config = state.config.read().await;

    // Count torrents per category in a single pass under the read lock, without
    // cloning every ManagedTorrent (O(n) instead of the previous O(n²) filter).
    let mut counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    state
        .download_manager
        .map_torrents(|t| t.category.clone())
        .await
        .into_iter()
        .flatten()
        .filter(|c| !c.is_empty())
        .for_each(|c| *counts.entry(c).or_insert(0) += 1);

    let mut infos: Vec<CategoryInfo> = config
        .categories
        .iter()
        .map(|cat| CategoryInfo {
            name: cat.name.clone(),
            save_subpath: cat.save_subpath.clone(),
            default_save_path: cat
                .default_save_path
                .as_ref()
                .map(|p| p.display().to_string()),
            save_path: config.category_save_path(&cat.name).display().to_string(),
            torrent_count: counts.get(&cat.name).copied().unwrap_or(0),
        })
        .collect();

    // Also report any ad-hoc categories present on torrents but not in the
    // configured list (e.g. from older imports). Sort for a stable response
    // order (HashMap iteration order is non-deterministic).
    let mut ad_hoc: Vec<(&String, &usize)> = counts
        .iter()
        .filter(|(cat, _)| !infos.iter().any(|i| i.name == **cat))
        .collect();
    ad_hoc.sort_by(|a, b| a.0.cmp(b.0));
    for (cat, count) in ad_hoc {
        infos.push(CategoryInfo {
            name: cat.clone(),
            save_subpath: None,
            default_save_path: None,
            save_path: config.category_save_path(cat).display().to_string(),
            torrent_count: *count,
        });
    }

    Json(infos)
}

/// Reject a category name that could escape the download root when joined to
/// the save directory: backslashes, `..` path components, or an absolute path.
/// Category names may contain `/` for subcategories. Shared by every endpoint
/// that creates or assigns a category from a user-supplied string.
fn validate_category_name(name: &str) -> Result<(), (StatusCode, String)> {
    use std::path::{Component, Path};
    // `Path::is_absolute` alone is not portable: on Windows a root-relative path
    // such as `/etc/cron.d` carries no prefix and is therefore *not* absolute,
    // yet joining it still escapes the parent directory. Reject roots and
    // prefixes explicitly so the check behaves identically on every platform.
    if name.contains('\\')
        || Path::new(name).components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "Category name contains invalid characters".to_string(),
        ));
    }
    Ok(())
}

/// Reject category paths that could escape the download root. `save_subpath`
/// must be a relative fragment with no traversal; `default_save_path` must be
/// an absolute path with no `..`.
fn validate_category_paths(
    save_subpath: Option<&str>,
    default_save_path: Option<&str>,
) -> Result<(), (StatusCode, String)> {
    use std::path::{Component, Path};
    let has_traversal = |s: &str| Path::new(s).components().any(|c| c == Component::ParentDir);

    if let Some(sub) = save_subpath.filter(|s| !s.is_empty()) {
        // Identical predicate to a category name: relative, no traversal, no
        // backslashes — reuse the helper instead of restating it.
        if validate_category_name(sub).is_err() {
            return Err((
                StatusCode::BAD_REQUEST,
                "save_subpath must be a relative path without '..'".to_string(),
            ));
        }
    }
    if let Some(p) = default_save_path.filter(|s| !s.is_empty()) {
        if has_traversal(p) || !Path::new(p).is_absolute() {
            return Err((
                StatusCode::BAD_REQUEST,
                "default_save_path must be an absolute path without '..'".to_string(),
            ));
        }
    }
    Ok(())
}

/// Register `cat` as a category if it isn't already known, persisting the
/// updated config (best-effort). Callers must validate the name first (see
/// [`validate_category_name`]).
async fn ensure_category_registered(state: &AppState, cat: &str) {
    let mut config = state.config.write().await;
    if config.get_category(cat).is_none() {
        config.add_category(CategoryConfig::new(cat.to_string()));
        if let Err(e) = state.db.save_config(&config) {
            tracing::warn!("Failed to persist auto-created category \"{}\": {}", cat, e);
        }
        tracing::info!("Auto-created category \"{}\"", cat);
    }
}

/// Validate a category name and register it if new. Used by the handlers that
/// return `Result` (single add / set-category / edit); the per-item bulk and
/// import paths validate inline so they can push to their error vec instead.
async fn validate_and_register_category(
    state: &AppState,
    cat: &str,
) -> Result<(), (StatusCode, String)> {
    validate_category_name(cat)?;
    ensure_category_registered(state, cat).await;
    Ok(())
}

/// Request body for creating a category
#[derive(Deserialize)]
pub struct CreateCategoryRequest {
    pub name: String,
    pub save_subpath: Option<String>,
    /// Optional absolute default save path override for this category.
    #[serde(default)]
    pub default_save_path: Option<String>,
}

/// Add a new category definition
pub async fn add_category(
    State(state): State<AppState>,
    Json(req): Json<CreateCategoryRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    if req.name.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "Category name cannot be empty".to_string(),
        ));
    }
    validate_category_name(&req.name)?;
    validate_category_paths(
        req.save_subpath.as_deref(),
        req.default_save_path.as_deref(),
    )?;

    let mut cat = match req.save_subpath {
        Some(ref sub) if !sub.is_empty() => CategoryConfig::with_subpath(&req.name, sub),
        _ => CategoryConfig::new(&req.name),
    };
    cat.default_save_path = req
        .default_save_path
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);

    let mut config = state.config.write().await;
    if !config.add_category(cat) {
        return Err((
            StatusCode::CONFLICT,
            format!("Category \"{}\" already exists", req.name),
        ));
    }

    // Pre-create the directory so the user can see it immediately
    let dir = config.category_save_path(&req.name);
    if let Err(e) = std::fs::create_dir_all(&dir) {
        tracing::warn!(
            "Failed to create category directory {}: {}",
            dir.display(),
            e
        );
    }

    state
        .db
        .save_config(&config)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(serde_json::json!({
        "message": format!("Category \"{}\" created", req.name),
        "save_path": dir.display().to_string()
    })))
}

/// Request body for updating a category.
#[derive(Deserialize, Default)]
pub struct UpdateCategoryRequest {
    /// Absent = leave unchanged; explicit null = clear; string = set.
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub save_subpath: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub default_save_path: Option<Option<String>>,
}

/// Deserialize a field so an omitted key (→ `None`, leave unchanged) is
/// distinguishable from an explicit `null` (→ `Some(None)`, clear). serde only
/// invokes this when the key is present, so absence falls back to the default.
fn deserialize_double_option<'de, D, T>(de: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    Ok(Some(Option::deserialize(de)?))
}

/// Update an existing category's `save_subpath` / `default_save_path`.
///
/// Empty strings clear the respective override. Returns 404 if the category
/// isn't configured.
pub async fn update_category(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Json(req): Json<UpdateCategoryRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    // Validate only the fields actually being set (present + non-null).
    validate_category_paths(
        req.save_subpath.as_ref().and_then(|o| o.as_deref()),
        req.default_save_path.as_ref().and_then(|o| o.as_deref()),
    )?;

    let mut config = state.config.write().await;
    // Apply the partial update, snapshotting the prior values for rollback.
    let (prev_subpath, prev_default) = {
        let cat = config
            .categories
            .iter_mut()
            .find(|c| c.name == name)
            .ok_or((
                StatusCode::NOT_FOUND,
                format!("Category \"{}\" not found", name),
            ))?;
        let prev = (cat.save_subpath.clone(), cat.default_save_path.clone());
        if let Some(sub) = req.save_subpath {
            cat.save_subpath = sub.filter(|s| !s.is_empty());
        }
        if let Some(def) = req.default_save_path {
            cat.default_save_path = def.filter(|s| !s.is_empty()).map(PathBuf::from);
        }
        prev
    };

    let dir = config.category_save_path(&name);
    if let Err(e) = state.db.save_config(&config) {
        // Roll back the in-memory mutation so it doesn't diverge from disk.
        if let Some(cat) = config.categories.iter_mut().find(|c| c.name == name) {
            cat.save_subpath = prev_subpath;
            cat.default_save_path = prev_default;
        }
        return Err((StatusCode::INTERNAL_SERVER_ERROR, e.to_string()));
    }

    Ok(Json(serde_json::json!({
        "message": format!("Category \"{}\" updated", name),
        "save_path": dir.display().to_string()
    })))
}

/// Remove a category definition.
///
/// Existing torrents that use this category keep their current save path
/// but have their category field cleared.
pub async fn remove_category(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let mut config = state.config.write().await;

    if !config.remove_category(&name) {
        return Err((
            StatusCode::NOT_FOUND,
            format!("Category \"{}\" not found", name),
        ));
    }

    state
        .db
        .save_config(&config)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    // Clear category on torrents that were using it (but keep their save path)
    let base_path = config.effective_save_path();
    drop(config);

    let torrents = state.download_manager.get_torrents().await;
    let mut cleared: Vec<String> = Vec::new();
    for t in &torrents {
        if t.category.as_deref() == Some(name.as_str()) {
            // Keep the current path (pending destination for staging
            // torrents, actual location otherwise); only the label clears.
            // `set_category` applies that, then the live task is persisted
            // so actual location + pending destination survive a restart.
            let keep_path = state
                .download_manager
                .get_final_save_path(&t.info_hash)
                .await
                .unwrap_or_else(|| t.save_path.clone());
            if let Err(e) = state
                .download_manager
                .set_category(&t.info_hash, None, keep_path)
                .await
            {
                tracing::warn!("Failed to clear category on {}: {}", t.info_hash, e);
            } else {
                cleared.push(t.info_hash.clone());
            }
        }
    }
    // One transaction for the whole batch (piece_hashes are merged back on
    // write for stripped records).
    let batch = state.download_manager.persistable_states(&cleared).await;
    if !batch.is_empty() {
        if let Err(e) = state.db.save_torrent_states(&batch) {
            tracing::warn!(
                "Failed to persist {} torrent(s) after removing category \"{}\": {}",
                batch.len(),
                name,
                e
            );
        }
    }

    Ok(Json(serde_json::json!({
        "message": format!("Category \"{}\" removed", name),
        "default_save_path": base_path.display().to_string()
    })))
}

/// Request body for changing a torrent's category
#[derive(Deserialize)]
pub struct SetCategoryRequest {
    /// New category name, or null/empty to remove the category
    pub category: Option<String>,
}

/// Change a torrent's category.
///
/// This updates both the torrent's category label and its save path
/// to the appropriate category subdirectory.
pub async fn set_torrent_category(
    State(state): State<AppState>,
    Path(hash): Path<String>,
    Json(req): Json<SetCategoryRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    // Verify the torrent exists
    let torrent = state
        .download_manager
        .get_torrent(&hash)
        .await
        .ok_or((StatusCode::NOT_FOUND, "Torrent not found".to_string()))?;

    let category = req.category.filter(|c| !c.is_empty());

    // Validate & auto-register category
    if let Some(ref cat) = category {
        validate_and_register_category(&state, cat).await?;
    }

    // Compute the new save path
    let new_save_path = {
        let config = state.config.read().await;
        config.effective_torrent_save_path(category.as_deref())
    };

    // Update in the download manager
    state
        .download_manager
        .set_category(&hash, category.clone(), new_save_path.clone())
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    // Persist from live state (not a read-modify-write of the stored row:
    // a pending retry settling between the DB read and write would make a
    // stale `final_save_path` test resurrect a cleared move or flatten a
    // live one). A failed write means the new category silently vanishes on
    // restart, so never swallow it.
    persist_torrent_state(&state, &hash).await;
    // `set_category` may have relocated settled files; refresh the entry.
    refresh_seeding_entry(&state, &hash).await;

    Ok(Json(serde_json::json!({
        "message": format!("Category updated for {}", torrent.name),
        "category": category,
        "save_path": new_save_path.display().to_string()
    })))
}

// ── Per-torrent speed limits ─────────────────────────────────────

/// Request body for setting a torrent's speed limits (bytes/sec, 0 = inherit).
#[derive(Deserialize)]
pub struct SetLimitsRequest {
    pub download_limit: u64,
    pub upload_limit: u64,
}

/// Set a torrent's per-torrent download/upload speed limits.
///
/// Updates the live limiters immediately and persists the values so they
/// survive a restart.
pub async fn set_torrent_limits(
    State(state): State<AppState>,
    Path(hash): Path<String>,
    Json(req): Json<SetLimitsRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    // Verify the torrent exists.
    state
        .download_manager
        .get_torrent(&hash)
        .await
        .ok_or((StatusCode::NOT_FOUND, "Torrent not found".to_string()))?;

    // Apply live, then persist from the live state (persistable_state overlays
    // the limits we just set from the Bandwidth map).
    state
        .download_manager
        .set_torrent_limits(&hash, req.download_limit, req.upload_limit)
        .await;
    persist_torrent_state(&state, &hash).await;

    Ok(Json(serde_json::json!({
        "download_limit": req.download_limit,
        "upload_limit": req.upload_limit,
    })))
}

// ── Edit Torrent Properties ──────────────────────────────────────

/// Request body for editing a torrent's properties.
#[derive(Deserialize)]
pub struct EditTorrentRequest {
    /// New category (null or empty to clear).
    pub category: Option<String>,
    /// Explicit save path override.  When omitted the path is computed
    /// from the category (or falls back to the global default).
    pub save_path: Option<String>,
    /// When true, update category and save_path in-place without
    /// attempting to move files on disk.  Useful when files have
    /// already been relocated externally.
    #[serde(default)]
    pub skip_move: bool,
}

/// Edit a torrent's category and/or save location.
pub async fn edit_torrent(
    State(state): State<AppState>,
    Path(hash): Path<String>,
    Json(req): Json<EditTorrentRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let torrent = state
        .download_manager
        .get_torrent(&hash)
        .await
        .ok_or((StatusCode::NOT_FOUND, "Torrent not found".to_string()))?;

    let category = req.category.filter(|c| !c.is_empty());

    // Validate & auto-register category
    if let Some(ref cat) = category {
        validate_and_register_category(&state, cat).await?;
    }

    // Determine the effective save path
    let save_path: PathBuf = if let Some(ref explicit) = req.save_path {
        let p = explicit.trim();
        if p.is_empty() {
            let config = state.config.read().await;
            config.effective_torrent_save_path(category.as_deref())
        } else {
            PathBuf::from(p)
        }
    } else {
        let config = state.config.read().await;
        config.effective_torrent_save_path(category.as_deref())
    };

    // Apply changes
    if req.skip_move {
        // Update metadata only — caller has already moved files externally
        state
            .download_manager
            .update_properties_no_move(&hash, category.clone(), save_path.clone())
            .await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    } else {
        state
            .download_manager
            .update_properties(&hash, Some(category.clone()), Some(save_path.clone()))
            .await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    }

    // Persist from live state (not a read-modify-write of the stored row:
    // a pending retry settling between the DB read and write would make a
    // stale `final_save_path` test resurrect a cleared move or flatten a
    // live one). Skipping this silently would leave the edit in memory only.
    persist_torrent_state(&state, &hash).await;
    // The edit may have relocated settled files; refresh the entry.
    refresh_seeding_entry(&state, &hash).await;

    Ok(Json(serde_json::json!({
        "message": format!("Updated {}", torrent.name),
        "category": category,
        "save_path": save_path.display().to_string()
    })))
}

/// Request body for `POST /api/torrents/{hash}/trackers`
#[derive(Deserialize)]
pub struct AddTrackersRequest {
    /// Tracker URLs to merge into the torrent's announce list.
    pub trackers: Vec<String>,
}

/// Validate a tracker announce URL.
///
/// Accepts only the schemes BitTorrent trackers actually speak (`http`,
/// `https`, `udp`) and requires a parseable URL with a host.
fn validate_tracker_url(url: &str) -> Result<(), String> {
    let parsed =
        url::Url::parse(url).map_err(|e| format!("Invalid tracker URL \"{}\": {}", url, e))?;
    match parsed.scheme() {
        "http" | "https" | "udp" => {}
        other => {
            return Err(format!(
                "Unsupported tracker scheme \"{}\" in \"{}\" (expected http, https or udp)",
                other, url
            ));
        }
    }
    if parsed.host_str().unwrap_or("").is_empty() {
        return Err(format!("Tracker URL \"{}\" has no host", url));
    }
    Ok(())
}

/// Merge a list of tracker URLs into a torrent's announce list.
///
/// Returns `{ added, total }` — the number of newly inserted URLs and
/// the resulting tracker count. Existing trackers are preserved and
/// duplicates (by exact-string match) are skipped.
///
/// Persists the updated tracker list to redb and re-registers the
/// seeding entry (if applicable) so the new trackers are announced
/// to on the next cycle without a restart.
pub async fn add_torrent_trackers(
    State(state): State<AppState>,
    Path(hash): Path<String>,
    Json(req): Json<AddTrackersRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    // Reject junk before it is merged into the announce list and persisted —
    // an unparseable or non-tracker URL would otherwise fail forever on every
    // announce cycle.
    let mut trackers: Vec<String> = Vec::with_capacity(req.trackers.len());
    for raw in &req.trackers {
        let url = raw.trim();
        if url.is_empty() {
            continue;
        }
        validate_tracker_url(url).map_err(|e| (StatusCode::BAD_REQUEST, e))?;
        trackers.push(url.to_string());
    }
    if trackers.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "No tracker URLs provided".to_string(),
        ));
    }

    let added = state
        .download_manager
        .merge_tracker_urls(&hash, &trackers)
        .await
        .ok_or((StatusCode::NOT_FOUND, "Torrent not found".to_string()))?;

    let total = state
        .download_manager
        .get_torrent(&hash)
        .await
        .map(|t| t.trackers.len())
        .unwrap_or(0);

    if added > 0 {
        persist_torrent_state(&state, &hash).await;
        maybe_register_seeding(&state, &hash).await;
    }

    Ok(Json(serde_json::json!({
        "added": added,
        "total": total,
    })))
}

// ── RSS Feed Management ───────────────────────────────────────────

use crate::config::RssFeedConfig;

/// Full RSS configuration returned by the API
#[derive(Serialize)]
pub struct RssConfigResponse {
    pub poll_interval: u64,
    pub feeds: Vec<RssFeedConfig>,
    pub config_path: String,
}

/// Get the RSS feed configuration
pub async fn get_rss_config(State(state): State<AppState>) -> Json<RssConfigResponse> {
    let config = state.config.read().await;
    Json(RssConfigResponse {
        poll_interval: config.rss.poll_interval,
        feeds: config.rss.feeds.clone(),
        config_path: crate::config::rss_config_path().display().to_string(),
    })
}

/// Request body for updating global RSS settings
#[derive(Deserialize)]
pub struct UpdateRssSettingsRequest {
    pub poll_interval: Option<u64>,
}

/// Update global RSS settings (poll interval, etc.)
pub async fn update_rss_config(
    State(state): State<AppState>,
    Json(req): Json<UpdateRssSettingsRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let mut config = state.config.write().await;

    if let Some(interval) = req.poll_interval {
        if interval == 0 {
            return Err((
                StatusCode::BAD_REQUEST,
                "poll_interval must be > 0".to_string(),
            ));
        }
        config.rss.poll_interval = interval;
    }

    state
        .db
        .save_config(&config)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    // Write the TOML config for the RSS service
    let api_url = format!("http://localhost:{}", config.web_port);
    if let Err(e) = config.rss.write_toml(&api_url) {
        tracing::warn!("Failed to write RSS config TOML: {:#}", e);
    }

    Ok(Json(serde_json::json!({"message": "RSS settings updated"})))
}

/// List all RSS feeds
pub async fn list_rss_feeds(State(state): State<AppState>) -> Json<Vec<RssFeedConfig>> {
    let config = state.config.read().await;
    Json(config.rss.feeds.clone())
}

/// Add a new RSS feed
pub async fn add_rss_feed(
    State(state): State<AppState>,
    Json(feed): Json<RssFeedConfig>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    // Validate
    if feed.label.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "Feed label cannot be empty".to_string(),
        ));
    }
    if feed.url.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "Feed URL cannot be empty".to_string(),
        ));
    }
    if feed.search.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "Search pattern cannot be empty".to_string(),
        ));
    }
    if feed.category.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "Category cannot be empty".to_string(),
        ));
    }

    // Validate regex
    regex::Regex::new(&feed.search)
        .map_err(|e| (StatusCode::BAD_REQUEST, format!("Invalid regex: {}", e)))?;

    let mut config = state.config.write().await;
    if !config.rss.add_feed(feed.clone()) {
        return Err((
            StatusCode::CONFLICT,
            format!("Feed \"{}\" already exists", feed.label),
        ));
    }

    state
        .db
        .save_config(&config)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    // Write the TOML config for the RSS service
    let api_url = format!("http://localhost:{}", config.web_port);
    if let Err(e) = config.rss.write_toml(&api_url) {
        tracing::warn!("Failed to write RSS config TOML: {:#}", e);
    }

    Ok(Json(serde_json::json!({
        "message": format!("Feed \"{}\" added", feed.label)
    })))
}

/// Update an existing RSS feed
pub async fn update_rss_feed(
    State(state): State<AppState>,
    Path(label): Path<String>,
    Json(feed): Json<RssFeedConfig>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    // Validate
    if feed.url.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "Feed URL cannot be empty".to_string(),
        ));
    }
    if feed.search.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "Search pattern cannot be empty".to_string(),
        ));
    }
    if feed.category.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "Category cannot be empty".to_string(),
        ));
    }

    // Validate regex
    regex::Regex::new(&feed.search)
        .map_err(|e| (StatusCode::BAD_REQUEST, format!("Invalid regex: {}", e)))?;

    let mut config = state.config.write().await;
    if !config.rss.update_feed(&label, feed) {
        return Err((
            StatusCode::NOT_FOUND,
            format!("Feed \"{}\" not found", label),
        ));
    }

    state
        .db
        .save_config(&config)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    // Write the TOML config for the RSS service
    let api_url = format!("http://localhost:{}", config.web_port);
    if let Err(e) = config.rss.write_toml(&api_url) {
        tracing::warn!("Failed to write RSS config TOML: {:#}", e);
    }

    Ok(Json(
        serde_json::json!({"message": format!("Feed \"{}\" updated", label)}),
    ))
}

/// Delete an RSS feed
pub async fn remove_rss_feed(
    State(state): State<AppState>,
    Path(label): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let mut config = state.config.write().await;

    if !config.rss.remove_feed(&label) {
        return Err((
            StatusCode::NOT_FOUND,
            format!("Feed \"{}\" not found", label),
        ));
    }

    state
        .db
        .save_config(&config)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    // Write the TOML config for the RSS service
    let api_url = format!("http://localhost:{}", config.web_port);
    if let Err(e) = config.rss.write_toml(&api_url) {
        tracing::warn!("Failed to write RSS config TOML: {:#}", e);
    }

    Ok(Json(
        serde_json::json!({"message": format!("Feed \"{}\" removed", label)}),
    ))
}

/// Toggle an RSS feed's enabled state
pub async fn toggle_rss_feed(
    State(state): State<AppState>,
    Path(label): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let mut config = state.config.write().await;

    let feed = config
        .rss
        .feeds
        .iter_mut()
        .find(|f| f.label == label)
        .ok_or((
            StatusCode::NOT_FOUND,
            format!("Feed \"{}\" not found", label),
        ))?;

    feed.enabled = !feed.enabled;
    let now_enabled = feed.enabled;

    state
        .db
        .save_config(&config)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    // Write the TOML config for the RSS service
    let api_url = format!("http://localhost:{}", config.web_port);
    if let Err(e) = config.rss.write_toml(&api_url) {
        tracing::warn!("Failed to write RSS config TOML: {:#}", e);
    }

    Ok(Json(serde_json::json!({
        "message": format!("Feed \"{}\" {}", label, if now_enabled { "enabled" } else { "disabled" }),
        "enabled": now_enabled
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{AppConfig, CategoryConfig};
    use crate::db::AppDatabase;
    use crate::download::{DownloadEvent, DownloadManager, SeedingEngine};
    use crate::torrent::TorrentStatus;
    use crate::web::AuthState;
    use std::sync::Arc;
    use tokio::sync::{RwLock, broadcast, watch};

    #[test]
    fn parse_priority_is_case_insensitive_and_covers_all_tiers() {
        assert_eq!(parse_priority("skip").unwrap(), FilePriority::Skip);
        assert_eq!(parse_priority("low").unwrap(), FilePriority::Low);
        assert_eq!(parse_priority("normal").unwrap(), FilePriority::Normal);
        assert_eq!(parse_priority("high").unwrap(), FilePriority::High);
        assert_eq!(parse_priority("maximum").unwrap(), FilePriority::Maximum);
        assert_eq!(parse_priority("MAXIMUM").unwrap(), FilePriority::Maximum);
        assert_eq!(parse_priority("High").unwrap(), FilePriority::High);
        assert!(parse_priority("bogus").is_err());
    }

    #[test]
    fn validate_category_paths_rejects_traversal_and_relative_absolute() {
        // `default_save_path` must be absolute for the platform under test, so
        // derive those fixtures from a platform-appropriate root.
        let abs = if cfg!(windows) { "C:/data" } else { "/data" };
        let abs_ok = format!("{abs}/movies");
        let abs_dotted = format!("{abs}/my..movies");

        assert!(validate_category_paths(Some("shows/tv"), None).is_ok());
        assert!(validate_category_paths(Some("../etc"), None).is_err());
        assert!(validate_category_paths(Some("a/../b"), None).is_err());
        assert!(validate_category_paths(Some("a\\b"), None).is_err());
        assert!(validate_category_paths(Some("/etc/cron.d"), None).is_err());
        assert!(validate_category_paths(Some("season..2"), None).is_ok());
        assert!(validate_category_paths(None, Some(&abs_ok)).is_ok());
        assert!(validate_category_paths(None, Some("/data/../etc")).is_err());
        assert!(validate_category_paths(None, Some("relative/path")).is_err());
        assert!(validate_category_paths(None, Some(&abs_dotted)).is_ok());
        assert!(validate_category_paths(Some(""), Some("")).is_ok());
    }

    #[test]
    fn validate_tracker_url_accepts_bittorrent_schemes_only() {
        assert!(validate_tracker_url("http://tracker.example/announce").is_ok());
        assert!(validate_tracker_url("https://tracker.example:443/announce").is_ok());
        assert!(validate_tracker_url("udp://tracker.example:6969/announce").is_ok());
        assert!(validate_tracker_url("ftp://tracker.example/announce").is_err());
        assert!(validate_tracker_url("javascript:alert(1)").is_err());
        assert!(validate_tracker_url("not a url").is_err());
        assert!(validate_tracker_url("").is_err());
        assert!(validate_tracker_url("http://").is_err());
    }

    #[test]
    fn validate_category_name_rejects_traversal_and_absolute() {
        assert!(validate_category_name("Movies").is_ok());
        assert!(validate_category_name("Movies/HD").is_ok());
        assert!(validate_category_name("my..show").is_ok());
        assert!(validate_category_name("a/../b").is_err());
        assert!(validate_category_name("..").is_err());
        assert!(validate_category_name("a\\b").is_err());
        assert!(validate_category_name("/etc/cron.d").is_err());
    }

    /// Build a minimal in-memory `AppState` for exercising route handlers.
    async fn test_state() -> (tempfile::TempDir, AppState) {
        let dir = tempfile::tempdir().unwrap();
        let db = Arc::new(AppDatabase::open(dir.path().join("test.redb")).unwrap());

        let app_config = AppConfig {
            default_save_path: dir.path().join("downloads"),
            ..AppConfig::default()
        };

        let download_manager = Arc::new(DownloadManager::new(app_config.download.clone()));
        let (event_tx, _rx) = broadcast::channel::<DownloadEvent>(64);
        let (_stats_tx, stats_rx) = watch::channel(String::new());
        let dl_cfg = Arc::new(RwLock::new(app_config.download.clone()));
        let seeding_engine = Arc::new(SeedingEngine::new(
            [0u8; 20],
            dl_cfg,
            event_tx.clone(),
            None,
            reqwest::Client::new(),
            download_manager.bandwidth(),
        ));
        let auth = AuthState::new(None, dir.path().join("jwt.key"));

        let state = AppState {
            db,
            download_manager,
            config: Arc::new(RwLock::new(app_config)),
            event_tx,
            stats_rx,
            seeding_engine,
            dht: None,
            auth,
            shutdown_rx: crate::web::inert_shutdown(),
        };
        (dir, state)
    }

    /// Write a real single-file .torrent into `dir` and return its path.
    /// `seed` varies the payload bytes so different fixtures have different
    /// info hashes (adding two identical payloads to one manager merges).
    fn make_torrent(dir: &std::path::Path, seed: u8) -> String {
        use lava_torrent::torrent::v1::TorrentBuilder;
        let data = dir.join("payload.bin");
        std::fs::write(&data, vec![seed; 8192]).unwrap();
        let torrent = TorrentBuilder::new(&data, 4096).build().unwrap();
        let tpath = dir.join("fixture.torrent");
        torrent.write_into_file(&tpath).unwrap();
        tpath.to_string_lossy().into_owned()
    }

    fn server_item(path: String) -> BulkV2TorrentItem {
        BulkV2TorrentItem {
            server_path: Some(path),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn bulk_add_v2_auto_start_false_leaves_torrent_paused() {
        let (dir, state) = test_state().await;
        let req = BulkV2Request {
            torrents: vec![BulkV2TorrentItem {
                auto_start: Some(false),
                ..server_item(make_torrent(dir.path(), 7))
            }],
        };
        let resp = bulk_add_torrents_v2(State(state.clone()), Json(req)).await;
        assert_eq!(resp.0.added, 1, "torrent added: {:?}", resp.0.errors);

        let t = state.download_manager.get_torrents().await.remove(0);
        assert_eq!(
            t.status,
            TorrentStatus::Paused,
            "auto_start:false must pause the torrent, not leave it running"
        );
    }

    #[tokio::test]
    async fn bulk_add_v2_auto_start_true_starts_torrent() {
        let (dir, state) = test_state().await;
        let req = BulkV2Request {
            torrents: vec![BulkV2TorrentItem {
                auto_start: Some(true),
                ..server_item(make_torrent(dir.path(), 7))
            }],
        };
        assert_eq!(
            bulk_add_torrents_v2(State(state.clone()), Json(req))
                .await
                .0
                .added,
            1
        );

        let t = state.download_manager.get_torrents().await.remove(0);
        assert_eq!(
            t.status,
            TorrentStatus::Downloading,
            "auto_start:true must actively start the torrent, not leave it Queued"
        );
    }

    #[tokio::test]
    async fn bulk_add_v2_applies_rename_and_flags() {
        let (dir, state) = test_state().await;
        let req = BulkV2Request {
            torrents: vec![BulkV2TorrentItem {
                rename: Some("  Custom Name  ".to_string()),
                sequential: true,
                first_last_first: true,
                auto_start: Some(false),
                ..server_item(make_torrent(dir.path(), 7))
            }],
        };
        assert_eq!(
            bulk_add_torrents_v2(State(state.clone()), Json(req))
                .await
                .0
                .added,
            1
        );

        let t = state.download_manager.get_torrents().await.remove(0);
        assert_eq!(t.name, "Custom Name", "rename is trimmed and applied");
        assert!(
            t.sequential && t.first_last_first,
            "download-ordering flags applied"
        );
    }

    #[tokio::test]
    async fn bulk_add_v2_reexisting_merges_without_clobbering_flags() {
        let (dir, state) = test_state().await;
        let path = make_torrent(dir.path(), 7);

        let first = BulkV2Request {
            torrents: vec![BulkV2TorrentItem {
                sequential: false,
                auto_start: Some(false),
                ..server_item(path.clone())
            }],
        };
        assert_eq!(
            bulk_add_torrents_v2(State(state.clone()), Json(first))
                .await
                .0
                .added,
            1
        );

        let second = BulkV2Request {
            torrents: vec![BulkV2TorrentItem {
                sequential: true,
                rename: Some("Should Not Win".to_string()),
                ..server_item(path)
            }],
        };
        let resp = bulk_add_torrents_v2(State(state.clone()), Json(second)).await;
        assert_eq!(resp.0.merged, 1, "duplicate add merges");
        assert_eq!(resp.0.added, 0);

        let t = state.download_manager.get_torrents().await.remove(0);
        assert!(
            !t.sequential,
            "merge must not turn on the re-add's sequential flag"
        );
        assert_ne!(
            t.name, "Should Not Win",
            "merge must not rename the live torrent"
        );
    }

    #[tokio::test]
    async fn bulk_add_v2_rejects_absolute_category() {
        let (dir, state) = test_state().await;
        let req = BulkV2Request {
            torrents: vec![BulkV2TorrentItem {
                category: Some("/etc/cron.d".to_string()),
                ..server_item(make_torrent(dir.path(), 7))
            }],
        };
        let resp = bulk_add_torrents_v2(State(state.clone()), Json(req)).await;
        assert_eq!(resp.0.added, 0, "absolute category must not be added");
        assert_eq!(resp.0.failed, 1);
        assert!(
            state
                .config
                .read()
                .await
                .get_category("/etc/cron.d")
                .is_none()
        );
    }

    #[tokio::test]
    async fn add_category_rejects_absolute_name() {
        let (_dir, state) = test_state().await;
        let err = add_category(
            State(state.clone()),
            Json(CreateCategoryRequest {
                name: "/etc/cron.d".to_string(),
                save_subpath: None,
                default_save_path: None,
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.0, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn update_category_sets_clears_and_reports_not_found() {
        let (_dir, state) = test_state().await;
        // A save-path override must be absolute for the platform under test.
        let abs_movies = if cfg!(windows) {
            "C:/data/movies"
        } else {
            "/data/movies"
        };
        {
            let mut c = state.config.write().await;
            c.add_category(CategoryConfig::with_subpath("Movies", "movies-sub"));
        }

        // Set default_save_path only; the omitted save_subpath must survive.
        let _ = update_category(
            State(state.clone()),
            Path("Movies".to_string()),
            Json(UpdateCategoryRequest {
                save_subpath: None,
                default_save_path: Some(Some(abs_movies.to_string())),
            }),
        )
        .await
        .expect("set override");
        {
            let c = state.config.read().await;
            let cat = c.categories.iter().find(|x| x.name == "Movies").unwrap();
            assert_eq!(cat.default_save_path, Some(PathBuf::from(abs_movies)));
            assert_eq!(
                cat.save_subpath.as_deref(),
                Some("movies-sub"),
                "an omitted save_subpath must be left unchanged, not wiped"
            );
        }

        // Explicit empty clears the override; save_subpath still untouched.
        let _ = update_category(
            State(state.clone()),
            Path("Movies".to_string()),
            Json(UpdateCategoryRequest {
                save_subpath: None,
                default_save_path: Some(Some(String::new())),
            }),
        )
        .await
        .expect("clear override");
        {
            let c = state.config.read().await;
            let cat = c.categories.iter().find(|x| x.name == "Movies").unwrap();
            assert!(
                cat.default_save_path.is_none(),
                "empty string clears the override"
            );
            assert_eq!(cat.save_subpath.as_deref(), Some("movies-sub"));
        }

        let err = update_category(
            State(state.clone()),
            Path("Nope".to_string()),
            Json(UpdateCategoryRequest::default()),
        )
        .await
        .unwrap_err();
        assert_eq!(err.0, StatusCode::NOT_FOUND);

        let err = update_category(
            State(state.clone()),
            Path("Movies".to_string()),
            Json(UpdateCategoryRequest {
                save_subpath: None,
                default_save_path: Some(Some("/data/../etc".to_string())),
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.0, StatusCode::BAD_REQUEST);
    }

    // ── Negative-path coverage ────────────────────────────────────

    #[tokio::test]
    async fn scan_preview_rejects_blank_and_missing_directories() {
        let err = scan_preview(Json(ScanPreviewRequest {
            directory: "   \t ".to_string(),
        }))
        .await
        .expect_err("handler must fail");
        assert_eq!(err.0, StatusCode::BAD_REQUEST);

        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("no-such-dir");
        let err = scan_preview(Json(ScanPreviewRequest {
            directory: missing.to_string_lossy().into_owned(),
        }))
        .await
        .expect_err("handler must fail");
        assert_eq!(err.0, StatusCode::BAD_REQUEST);
        assert!(
            err.1.contains("Cannot read directory"),
            "unexpected message: {}",
            err.1
        );
    }

    #[tokio::test]
    async fn remove_torrent_unknown_hash_is_idempotent_not_404() {
        // DELETE is deliberately idempotent: `DownloadManager::remove` returns
        // Ok for a hash it does not hold, so the handler's
        // `.map_err(|_| NOT_FOUND)` never fires and the caller gets 200. This
        // pins the real contract, which differs from the sibling lifecycle
        // routes (start/pause/recheck all 404 on an unknown hash) — see
        // `lifecycle_routes_reject_unknown_hash` below.
        let (_dir, state) = test_state().await;
        let mut params = std::collections::HashMap::new();
        params.insert("delete_files".to_string(), "true".to_string());
        let result = remove_torrent(
            State(state.clone()),
            Path("deadbeef".repeat(5)),
            axum::extract::Query(params),
        )
        .await;
        assert!(result.is_ok(), "unknown hash is a no-op, not an error");
        assert!(state.download_manager.get_torrents().await.is_empty());
    }

    #[tokio::test]
    async fn lifecycle_routes_reject_unknown_hash() {
        let (_dir, state) = test_state().await;
        let hash = "0".repeat(40);

        assert_eq!(
            start_torrent(State(state.clone()), Path(hash.clone()))
                .await
                .expect_err("handler must fail"),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            pause_torrent(State(state.clone()), Path(hash.clone()))
                .await
                .expect_err("handler must fail"),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            recheck_torrent(State(state), Path(hash)).await.expect_err("handler must fail").0,
            StatusCode::NOT_FOUND
        );
    }

    #[tokio::test]
    async fn get_torrent_unknown_hash_is_not_found() {
        let (_dir, state) = test_state().await;
        let err = get_torrent(State(state), Path("1".repeat(40)))
            .await
            .expect_err("handler must fail");
        assert_eq!(err, StatusCode::NOT_FOUND);
    }

    /// Add a real single-file torrent downloading into a staging dir, stage
    /// its bytes there, and optionally mark it finished — i.e. a torrent
    /// stuck in incomplete. Returns (info_hash, library, incomplete).
    async fn add_stuck_torrent(
        state: &AppState,
        dir: &std::path::Path,
        tag: &str,
        finished: bool,
        seed: u8,
    ) -> (String, std::path::PathBuf, std::path::PathBuf) {
        let tpath = make_torrent(dir, seed);
        let tf = TorrentParser::parse_file(&tpath).unwrap();
        let info_hash = tf.metadata.info_hash.clone();
        let library = dir.join(format!("lib-{tag}"));
        let incomplete = dir.join(format!("inc-{tag}"));
        std::fs::create_dir_all(&library).unwrap();
        std::fs::create_dir_all(&incomplete).unwrap();
        state
            .download_manager
            .set_incomplete_path(Some(incomplete.clone()))
            .await;
        state
            .download_manager
            .add_torrent(tf.metadata, library.clone(), "test".into(), None)
            .await
            .unwrap();
        // Stage the bytes where the download would have written them
        // (single-file layout: `<staging>/<file_name>`).
        std::fs::write(incomplete.join("payload.bin"), vec![seed; 8192]).unwrap();
        if finished {
            // Mark finished without running the engine.
            let tasks = state.download_manager.tasks_arc();
            let mut guard = tasks.write().await;
            guard.get_mut(&info_hash).unwrap().torrent.status = TorrentStatus::Seeding;
        }
        (info_hash, library, incomplete)
    }

    #[tokio::test]
    async fn move_to_final_unknown_hash_is_not_found() {
        let (_dir, state) = test_state().await;
        let (status, _) = move_torrent_to_final(State(state), Path("3".repeat(40)))
            .await
            .expect_err("handler must fail");
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn move_to_final_unfinished_torrent_is_conflict() {
        let (dir, state) = test_state().await;
        let (hash, _, _) = add_stuck_torrent(&state, dir.path(), "unfin", false, 7).await;
        let (status, _) = move_torrent_to_final(State(state), Path(hash))
            .await
            .expect_err("handler must fail");
        assert_eq!(status, StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn move_to_final_finished_without_pending_is_conflict() {
        let (dir, state) = test_state().await;
        let tpath = make_torrent(dir.path(), 7);
        let tf = TorrentParser::parse_file(&tpath).unwrap();
        let info_hash = tf.metadata.info_hash.clone();
        let library = dir.path().join("lib-done");
        std::fs::create_dir_all(&library).unwrap();
        // Bytes already complete at the library: no staging, no pending move.
        std::fs::write(library.join("payload.bin"), vec![7u8; 8192]).unwrap();
        state
            .download_manager
            .add_torrent(tf.metadata, library, "test".into(), None)
            .await
            .unwrap();

        let (status, _) = move_torrent_to_final(State(state), Path(info_hash))
            .await
            .expect_err("handler must fail");
        assert_eq!(status, StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn move_to_final_moves_stuck_torrent_and_persists() {
        let (dir, state) = test_state().await;
        let (hash, library, incomplete) =
            add_stuck_torrent(&state, dir.path(), "stuck", true, 7).await;

        let resp = move_torrent_to_final(State(state.clone()), Path(hash.clone()))
            .await
            .expect("handler must succeed");
        assert_eq!(resp.0["moved"], serde_json::json!(true));

        assert!(
            library.join("payload.bin").is_file(),
            "bytes must arrive at the library"
        );
        assert!(
            !incomplete.join("payload.bin").exists(),
            "staging copy must be gone"
        );
        let record = state.db.load_torrent_state(&hash).unwrap().unwrap();
        assert_eq!(
            record.save_path, library,
            "settled location must be persisted, not the staging dir"
        );
        assert!(record.final_save_path.is_none());
    }

    #[tokio::test]
    async fn retry_pending_moves_moves_stuck_torrents() {
        let (dir, state) = test_state().await;
        let (hash, library, incomplete) =
            add_stuck_torrent(&state, dir.path(), "bulk", true, 7).await;

        let resp = retry_pending_moves(State(state.clone()))
            .await
            .expect("handler must succeed");
        assert_eq!(resp.0["moved_count"], serde_json::json!(1));
        assert_eq!(
            resp.0["moved"],
            serde_json::json!([hash]),
            "response must name the moved torrent"
        );
        assert!(library.join("payload.bin").is_file());
        assert!(
            !incomplete.join("payload.bin").exists(),
            "staging copy must be gone"
        );
        let torrent = state.download_manager.get_torrent(&hash).await.unwrap();
        assert_eq!(torrent.save_path, library);
        let record = state.db.load_torrent_state(&hash).unwrap().unwrap();
        assert_eq!(record.save_path, library);
        assert!(record.final_save_path.is_none());
    }

    #[tokio::test]
    async fn retry_pending_moves_empty_when_nothing_stuck() {
        let (_dir, state) = test_state().await;
        let resp = retry_pending_moves(State(state))
            .await
            .expect("handler must succeed");
        assert_eq!(resp.0["moved_count"], serde_json::json!(0));
    }

    #[tokio::test]
    async fn retry_pending_moves_persists_cleared_missing() {
        // One movable torrent plus one whose bytes vanished: the endpoint
        // must report both and persist the cleared pending move, or it
        // resurrects from the stale DB row on restart.
        let (dir, state) = test_state().await;
        let (movable, library, _) = add_stuck_torrent(&state, dir.path(), "mok", true, 7).await;
        let (gone, _, incomplete) = add_stuck_torrent(&state, dir.path(), "gone", true, 8).await;
        std::fs::remove_file(incomplete.join("payload.bin")).unwrap();

        let resp = retry_pending_moves(State(state.clone()))
            .await
            .expect("handler must succeed");
        assert_eq!(resp.0["moved"], serde_json::json!([movable]));
        assert_eq!(resp.0["cleared_missing"], serde_json::json!([gone]));
        assert!(library.join("payload.bin").is_file());

        let record = state.db.load_torrent_state(&gone).unwrap().unwrap();
        assert!(
            record.final_save_path.is_none(),
            "cleared pending move must be flushed, not resurrected"
        );
    }

    #[tokio::test]
    async fn move_to_final_failed_move_is_422_and_stays_pending() {
        let (dir, state) = test_state().await;
        let (hash, _, incomplete) = add_stuck_torrent(&state, dir.path(), "bad42", true, 7).await;
        // Block the destination: a plain file where a directory is needed.
        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, b"x").unwrap();
        {
            let tasks = state.download_manager.tasks_arc();
            let mut guard = tasks.write().await;
            guard.get_mut(&hash).unwrap().final_save_path = Some(blocker.join("subdir"));
        }

        let (status, _) = move_torrent_to_final(State(state.clone()), Path(hash.clone()))
            .await
            .expect_err("handler must fail");
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        let torrent = state.download_manager.get_torrent(&hash).await.unwrap();
        assert_eq!(
            torrent.save_path, incomplete,
            "failed move stays at the staging dir"
        );
        assert_eq!(
            state.download_manager.pending_move_status(&hash).await,
            crate::download::MoveReadiness::Ready(blocker.join("subdir")),
            "failed move stays pending to the same destination"
        );
        assert!(incomplete.join("payload.bin").is_file());
    }

    #[tokio::test]
    async fn move_to_final_missing_is_422_and_clears() {
        let (dir, state) = test_state().await;
        let (hash, _, incomplete) = add_stuck_torrent(&state, dir.path(), "miss42", true, 7).await;
        std::fs::remove_file(incomplete.join("payload.bin")).unwrap();

        let (status, msg) = move_torrent_to_final(State(state.clone()), Path(hash.clone()))
            .await
            .expect_err("handler must fail");
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(msg.contains("missing at both"), "unexpected message: {msg}");
        // Vanished data is not owed: pending clears so nothing retries.
        assert_eq!(
            state.download_manager.pending_move_status(&hash).await,
            crate::download::MoveReadiness::NoPendingMove
        );
        let record = state.db.load_torrent_state(&hash).unwrap().unwrap();
        assert!(record.final_save_path.is_none());
    }

    #[tokio::test]
    async fn set_torrent_category_on_stuck_torrent_retargets_pending() {
        let (dir, state) = test_state().await;
        let (hash, _, incomplete) = add_stuck_torrent(&state, dir.path(), "catp", true, 7).await;

        set_torrent_category(
            State(state.clone()),
            Path(hash.clone()),
            Json(SetCategoryRequest {
                category: Some("TV".to_string()),
            }),
        )
        .await
        .expect("handler must succeed");

        let expected = dir.path().join("downloads").join("TV");
        let record = state.db.load_torrent_state(&hash).unwrap().unwrap();
        assert_eq!(
            record.save_path, incomplete,
            "staging location must be kept while a move is owed"
        );
        assert_eq!(record.final_save_path, Some(expected));
    }

    #[tokio::test]
    async fn edit_torrent_on_stuck_torrent_retargets_pending() {
        let (dir, state) = test_state().await;
        let (hash, _, incomplete) = add_stuck_torrent(&state, dir.path(), "editp", true, 7).await;
        let custom = dir.path().join("custom-dir");

        edit_torrent(
            State(state.clone()),
            Path(hash.clone()),
            Json(EditTorrentRequest {
                category: None,
                save_path: Some(custom.to_string_lossy().into_owned()),
                skip_move: false,
            }),
        )
        .await
        .expect("handler must succeed");

        let record = state.db.load_torrent_state(&hash).unwrap().unwrap();
        assert_eq!(record.save_path, incomplete);
        assert_eq!(record.final_save_path, Some(custom));
    }

    #[tokio::test]
    async fn set_torrent_category_without_pending_updates_save_path() {
        // Control: a settled torrent persists the new location directly.
        let (dir, state) = test_state().await;
        let tpath = make_torrent(dir.path(), 7);
        let tf = TorrentParser::parse_file(&tpath).unwrap();
        let info_hash = tf.metadata.info_hash.clone();
        let library = dir.path().join("lib-settled");
        std::fs::create_dir_all(&library).unwrap();
        std::fs::write(library.join("payload.bin"), vec![7u8; 8192]).unwrap();
        state
            .download_manager
            .add_torrent(tf.metadata, library.clone(), "test".into(), None)
            .await
            .unwrap();

        set_torrent_category(
            State(state.clone()),
            Path(info_hash.clone()),
            Json(SetCategoryRequest {
                category: Some("TV".to_string()),
            }),
        )
        .await
        .expect("handler must succeed");

        let expected = dir.path().join("downloads").join("TV");
        let record = state.db.load_torrent_state(&info_hash).unwrap().unwrap();
        assert_eq!(record.save_path, expected);
        assert!(record.final_save_path.is_none());
        assert!(expected.join("payload.bin").is_file());
    }

    #[tokio::test]
    async fn set_file_priorities_rejects_bad_priority_and_unknown_hash() {
        let (_dir, state) = test_state().await;

        // An unparseable priority is rejected before the manager is touched.
        let err = set_file_priorities(
            State(state.clone()),
            Path("2".repeat(40)),
            Json(SetFilePrioritiesRequest {
                priorities: vec![FilePriorityEntry {
                    index: 0,
                    priority: "urgent".to_string(),
                }],
            }),
        )
        .await
        .expect_err("handler must fail");
        assert_eq!(err.0, StatusCode::BAD_REQUEST);
        assert!(err.1.contains("Invalid priority"), "got: {}", err.1);

        // A well-formed request for a torrent that doesn't exist surfaces the
        // manager's error as a 500.
        let err = set_file_priorities(
            State(state),
            Path("2".repeat(40)),
            Json(SetFilePrioritiesRequest {
                priorities: vec![FilePriorityEntry {
                    index: 0,
                    priority: "high".to_string(),
                }],
            }),
        )
        .await
        .expect_err("handler must fail");
        assert_eq!(err.0, StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[tokio::test]
    async fn add_category_rejects_empty_name_and_duplicates() {
        let (_dir, state) = test_state().await;

        let err = add_category(
            State(state.clone()),
            Json(CreateCategoryRequest {
                name: String::new(),
                save_subpath: None,
                default_save_path: None,
            }),
        )
        .await
        .expect_err("handler must fail");
        assert_eq!(err.0, StatusCode::BAD_REQUEST);

        add_category(
            State(state.clone()),
            Json(CreateCategoryRequest {
                name: "Movies".to_string(),
                save_subpath: None,
                default_save_path: None,
            }),
        )
        .await
        .map(|Json(_)| ())
        .expect("first create succeeds");

        let err = add_category(
            State(state.clone()),
            Json(CreateCategoryRequest {
                name: "Movies".to_string(),
                save_subpath: None,
                default_save_path: None,
            }),
        )
        .await
        .expect_err("handler must fail");
        assert_eq!(err.0, StatusCode::CONFLICT);
        assert_eq!(
            state.config.read().await.categories.len(),
            1,
            "a rejected duplicate must not add a second entry"
        );
    }

    #[tokio::test]
    async fn add_category_rejects_bad_paths_without_persisting() {
        let (_dir, state) = test_state().await;

        let err = add_category(
            State(state.clone()),
            Json(CreateCategoryRequest {
                name: "Escape".to_string(),
                save_subpath: Some("../../etc".to_string()),
                default_save_path: None,
            }),
        )
        .await
        .expect_err("handler must fail");
        assert_eq!(err.0, StatusCode::BAD_REQUEST);

        let err = add_category(
            State(state.clone()),
            Json(CreateCategoryRequest {
                name: "Relative".to_string(),
                save_subpath: None,
                default_save_path: Some("not/absolute".to_string()),
            }),
        )
        .await
        .expect_err("handler must fail");
        assert_eq!(err.0, StatusCode::BAD_REQUEST);

        let config = state.config.read().await;
        assert!(config.get_category("Escape").is_none());
        assert!(config.get_category("Relative").is_none());
        assert!(
            config.categories.is_empty(),
            "no rejected category may be persisted"
        );
    }

    #[tokio::test]
    async fn remove_category_unknown_name_is_not_found() {
        let (_dir, state) = test_state().await;
        let err = remove_category(State(state), Path("Nope".to_string()))
            .await
            .expect_err("handler must fail");
        assert_eq!(err.0, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn set_torrent_category_rejects_unknown_hash_and_bad_category() {
        let (dir, state) = test_state().await;

        let err = set_torrent_category(
            State(state.clone()),
            Path("3".repeat(40)),
            Json(SetCategoryRequest {
                category: Some("Movies".to_string()),
            }),
        )
        .await
        .expect_err("handler must fail");
        assert_eq!(err.0, StatusCode::NOT_FOUND);

        // With a real torrent, a hostile category name is still refused and
        // must not be auto-registered.
        let req = BulkV2Request {
            torrents: vec![BulkV2TorrentItem {
                auto_start: Some(false),
                ..server_item(make_torrent(dir.path(), 7))
            }],
        };
        assert_eq!(
            bulk_add_torrents_v2(State(state.clone()), Json(req))
                .await
                .0
                .added,
            1
        );
        let hash = state.download_manager.get_torrents().await[0]
            .info_hash
            .clone();

        for bad in ["/etc/cron.d", "a/../b"] {
            let err = set_torrent_category(
                State(state.clone()),
                Path(hash.clone()),
                Json(SetCategoryRequest {
                    category: Some(bad.to_string()),
                }),
            )
            .await
            .expect_err("handler must fail");
            assert_eq!(err.0, StatusCode::BAD_REQUEST, "category {} allowed", bad);
            assert!(
                state.config.read().await.get_category(bad).is_none(),
                "rejected category {} must not be registered",
                bad
            );
        }
    }

    #[tokio::test]
    async fn edit_torrent_unknown_hash_is_not_found() {
        let (_dir, state) = test_state().await;
        let err = edit_torrent(
            State(state),
            Path("4".repeat(40)),
            Json(EditTorrentRequest {
                category: None,
                save_path: None,
                skip_move: true,
            }),
        )
        .await
        .expect_err("handler must fail");
        assert_eq!(err.0, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn add_trackers_rejects_bad_urls_and_unknown_hash() {
        let (_dir, state) = test_state().await;
        let hash = "5".repeat(40);

        let err = add_torrent_trackers(
            State(state.clone()),
            Path(hash.clone()),
            Json(AddTrackersRequest {
                trackers: vec!["javascript:alert(1)".to_string()],
            }),
        )
        .await
        .expect_err("handler must fail");
        assert_eq!(err.0, StatusCode::BAD_REQUEST);

        // Blank entries are skipped, which leaves nothing to merge.
        let err = add_torrent_trackers(
            State(state.clone()),
            Path(hash.clone()),
            Json(AddTrackersRequest {
                trackers: vec![String::new(), "   ".to_string()],
            }),
        )
        .await
        .expect_err("handler must fail");
        assert_eq!(err.0, StatusCode::BAD_REQUEST);
        assert!(err.1.contains("No tracker URLs"), "got: {}", err.1);

        // A perfectly good URL still 404s when the torrent doesn't exist.
        let err = add_torrent_trackers(
            State(state),
            Path(hash),
            Json(AddTrackersRequest {
                trackers: vec!["udp://tracker.example:6969/announce".to_string()],
            }),
        )
        .await
        .expect_err("handler must fail");
        assert_eq!(err.0, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn add_nas_rejects_invalid_config_without_persisting() {
        let (_dir, state) = test_state().await;
        // Default NasConfig has an empty host/share/mount point → invalid.
        let err = add_nas(State(state.clone()), Json(crate::nas::NasConfig::default()))
            .await
            .expect_err("handler must fail");
        assert_eq!(err.0, StatusCode::BAD_REQUEST);
        assert!(
            state.config.read().await.nas_configs.is_empty(),
            "an invalid NAS must not be stored"
        );
    }

    #[tokio::test]
    async fn remove_nas_index_out_of_range_is_not_found() {
        let (_dir, state) = test_state().await;
        let err = remove_nas(State(state), Path(0usize)).await.expect_err("handler must fail");
        assert_eq!(err.0, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn update_rss_config_rejects_zero_poll_interval() {
        let (_dir, state) = test_state().await;
        let before = state.config.read().await.rss.poll_interval;

        let err = update_rss_config(
            State(state.clone()),
            Json(UpdateRssSettingsRequest {
                poll_interval: Some(0),
            }),
        )
        .await
        .expect_err("handler must fail");
        assert_eq!(err.0, StatusCode::BAD_REQUEST);
        assert_eq!(
            state.config.read().await.rss.poll_interval,
            before,
            "a rejected interval must leave the stored value alone"
        );
    }

    fn rss_feed(label: &str, search: &str) -> RssFeedConfig {
        RssFeedConfig {
            label: label.to_string(),
            url: "https://example.invalid/feed.xml".to_string(),
            search: search.to_string(),
            category: "Shows".to_string(),
            enabled: true,
            search_description: false,
            exclude_batch: true,
        }
    }

    #[tokio::test]
    async fn add_rss_feed_rejects_empty_label_bad_regex_and_duplicates() {
        let (_dir, state) = test_state().await;

        let err = add_rss_feed(State(state.clone()), Json(rss_feed("", "foo")))
            .await
            .expect_err("handler must fail");
        assert_eq!(err.0, StatusCode::BAD_REQUEST);

        let err = add_rss_feed(State(state.clone()), Json(rss_feed("Bad", "[")))
            .await
            .expect_err("handler must fail");
        assert_eq!(err.0, StatusCode::BAD_REQUEST);
        assert!(err.1.contains("Invalid regex"), "got: {}", err.1);

        // Seed the feed directly so the duplicate check is exercised without
        // the successful path's side effects (it writes an RSS TOML file).
        state
            .config
            .write()
            .await
            .rss
            .feeds
            .push(rss_feed("Dupe", "foo"));

        let err = add_rss_feed(State(state.clone()), Json(rss_feed("Dupe", "bar")))
            .await
            .expect_err("handler must fail");
        assert_eq!(err.0, StatusCode::CONFLICT);
        assert_eq!(
            state.config.read().await.rss.feeds.len(),
            1,
            "a rejected duplicate must not be appended"
        );
    }

    #[tokio::test]
    async fn rss_feed_mutations_reject_unknown_label() {
        let (_dir, state) = test_state().await;
        let label = "ghost".to_string();

        let err = update_rss_feed(
            State(state.clone()),
            Path(label.clone()),
            Json(rss_feed("ghost", "foo")),
        )
        .await
        .expect_err("handler must fail");
        assert_eq!(err.0, StatusCode::NOT_FOUND);

        let err = remove_rss_feed(State(state.clone()), Path(label.clone()))
            .await
            .expect_err("handler must fail");
        assert_eq!(err.0, StatusCode::NOT_FOUND);

        let err = toggle_rss_feed(State(state), Path(label)).await.expect_err("handler must fail");
        assert_eq!(err.0, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn bulk_add_v2_rejects_unimplemented_knobs() {
        let (dir, state) = test_state().await;
        let path = make_torrent(dir.path(), 7);

        let req = BulkV2Request {
            torrents: vec![
                BulkV2TorrentItem {
                    skip_hash_check: true,
                    ..server_item(path.clone())
                },
                BulkV2TorrentItem {
                    content_layout: Some(ContentLayout::Subfolder),
                    ..server_item(path.clone())
                },
                BulkV2TorrentItem {
                    content_layout: Some(ContentLayout::NoSubfolder),
                    ..server_item(path)
                },
            ],
        };
        let resp = bulk_add_torrents_v2(State(state.clone()), Json(req)).await;
        assert_eq!(resp.0.added, 0);
        assert_eq!(resp.0.merged, 0);
        assert_eq!(resp.0.failed, 3, "errors: {:?}", resp.0.errors);
        assert!(resp.0.errors.iter().any(|e| e.contains("skip_hash_check")));
        assert!(resp.0.errors.iter().any(|e| e.contains("content_layout")));
        assert!(state.download_manager.get_torrents().await.is_empty());
    }

    #[tokio::test]
    async fn bulk_add_v2_reports_per_item_parse_failures() {
        let (dir, state) = test_state().await;

        let req = BulkV2Request {
            torrents: vec![
                // No source at all.
                BulkV2TorrentItem::default(),
                // Undecodable base64.
                BulkV2TorrentItem {
                    torrent_data: Some("!!!not base64!!!".to_string()),
                    ..Default::default()
                },
                // Magnet with no info hash.
                BulkV2TorrentItem {
                    magnet: Some("magnet:?x=1".to_string()),
                    ..Default::default()
                },
                // A server path that isn't there.
                server_item(
                    dir.path()
                        .join("absent.torrent")
                        .to_string_lossy()
                        .into_owned(),
                ),
            ],
        };
        let resp = bulk_add_torrents_v2(State(state.clone()), Json(req)).await;
        assert_eq!(resp.0.added, 0);
        assert_eq!(resp.0.merged, 0);
        assert_eq!(resp.0.failed, 4, "errors: {:?}", resp.0.errors);
        assert_eq!(resp.0.errors.len(), 4);
        assert!(state.download_manager.get_torrents().await.is_empty());
    }

    #[tokio::test]
    async fn import_qbittorrent_without_bt_backup_fails() {
        let (_dir, state) = test_state().await;
        let empty = tempfile::tempdir().unwrap();

        let err = import_qbittorrent(
            State(state),
            Json(ImportRequest {
                path: Some(empty.path().to_string_lossy().into_owned()),
            }),
        )
        .await
        .expect_err("handler must fail");
        assert_eq!(err.0, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(err.1.contains("BT_backup"), "got: {}", err.1);
    }

    #[tokio::test]
    async fn test_smtp_rejects_unconfigured_settings() {
        let err = test_smtp(Json(crate::config::SmtpConfig::default()))
            .await
            .expect_err("handler must fail");
        assert_eq!(err.0, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn login_submit_rejects_a_wrong_password() {
        let (dir, mut state) = test_state().await;
        state.auth = AuthState::new(Some("hunter2".to_string()), dir.path().join("jwt2.key"));

        let resp = login_submit(
            State(state.clone()),
            Json(LoginRequest {
                password: "wrong".to_string(),
            }),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        assert!(
            resp.headers().get(header::SET_COOKIE).is_none(),
            "a failed login must not hand out a session cookie"
        );

        let resp = login_submit(
            State(state),
            Json(LoginRequest {
                password: "hunter2".to_string(),
            }),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(resp.headers().get(header::SET_COOKIE).is_some());
    }

    #[tokio::test]
    async fn refresh_metadata_unknown_hash_is_not_found() {
        let (_dir, state) = test_state().await;
        let err = refresh_torrent_metadata(State(state), Path("6".repeat(40)))
            .await
            .expect_err("handler must fail");
        assert_eq!(err.0, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn login_page_redirects_when_auth_is_disabled() {
        let (_dir, state) = test_state().await;
        assert!(!state.auth.is_enabled());
        let resp = login_page(State(state)).await;
        assert_eq!(resp.status(), StatusCode::SEE_OTHER);
        assert_eq!(
            resp.headers().get(header::LOCATION).unwrap(),
            "/",
            "with no password configured the login page must bounce to the UI"
        );
    }
}
