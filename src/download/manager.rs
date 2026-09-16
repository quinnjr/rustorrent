//! Download manager - coordinates torrents and downloads

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::Serialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::{RwLock, broadcast};

use super::engine::SeedEntry;
use super::{DownloadConfig, DownloadEvent, DownloadStats, TrackerClient};
use crate::config::{AppConfig, TorrentState};
use crate::db::AppDatabase;
use crate::scanner::hash_verifier::PieceVerification;
use crate::scanner::{CompletionStatus, FileChecker, HashVerifier, ScanOptions};
use crate::torrent::piece::PieceManager;
use crate::torrent::{FileInfo, FilePriority, ManagedTorrent, TorrentMetadata, TorrentStatus};

/// Normalise an info hash string.
///
/// qBittorrent import data that was persisted to the database may
/// contain *double* hex-encoded hashes (80 hex chars instead of 40).
/// This function detects the common case and recovers the correct
/// 40-character lower-case hex hash.
pub(crate) fn normalize_info_hash(raw: &str) -> String {
    if raw.len() == 80 {
        // Try to interpret the 80-char string as hex(hex(20 bytes)).
        // hex::decode("64626330...") → [0x64,0x62,...] = b"dbc0..."
        if let Ok(bytes) = hex::decode(raw) {
            if bytes.len() == 40 {
                if let Ok(inner) = std::str::from_utf8(&bytes) {
                    // Validate the inner string is itself valid hex
                    if inner.len() == 40
                        && hex::decode(inner).map(|v| v.len() == 20).unwrap_or(false)
                    {
                        return inner.to_lowercase();
                    }
                }
            }
        }
    }
    // Already a proper 40-char hex hash (or something else — leave it)
    raw.to_lowercase()
}

/// State of a download task
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadState {
    /// Queued for download
    Queued,
    /// Checking existing files
    Checking,
    /// Downloading
    Downloading,
    /// Paused
    Paused,
    /// Seeding
    Seeding,
    /// Stopped
    Stopped,
    /// Error
    Error,
    /// Fetching metadata from peers (magnet link)
    FetchingMetadata,
}

/// Result of attempting to add a torrent.
#[derive(Debug)]
pub enum AddTorrentResult {
    /// Torrent was newly added.
    Added(String),
    /// Torrent already existed; trackers were merged.
    Merged {
        info_hash: String,
        new_trackers: usize,
    },
}

/// A download task
pub struct DownloadTask {
    pub torrent: ManagedTorrent,
    pub state: DownloadState,
    pub piece_manager: PieceManager,
    pub tracker_client: TrackerClient,
    pub download_speed: u64,
    pub upload_speed: u64,
    pub last_activity: DateTime<Utc>,
    /// Where the torrent should ultimately live once completed.
    /// When an incomplete-path is in use the torrent downloads into
    /// the incomplete dir and is moved here on completion.
    /// When `None`, the torrent is already at its final location.
    pub final_save_path: Option<PathBuf>,
    /// Bumped whenever `recheck` sends an active torrent back to
    /// `Downloading`. The engine drops sessions whose epoch no longer
    /// matches and spawns a replacement that re-verifies the save dir,
    /// so externally-added bytes become visible without a restart.
    /// Memory-only: never persisted (kept out of `TorrentState`
    /// deliberately — restoring it could pin or suppress eviction).
    pub(crate) session_epoch: u64,
    /// Bumped on every `recheck` entry. The apply block drops its result
    /// when the generation moved (overlapping recheck, or remove + re-add
    /// under the same hash mid-scan) instead of writing a stale scan into
    /// a newer generation. Memory-only: never persisted (a restored 0 is
    /// the fresh-task sentinel live generations never take).
    pub(crate) scan_gen: u64,
}

/// Process-unique recheck generations: a re-added task restarts at 0,
/// so the counter must be global — otherwise a stale scan from a prior
/// incarnation could numerically match the new task and slip through.
/// Starts at 1: generation 0 is the fresh-task sentinel and must never
/// be a live generation.
static SCAN_GEN: AtomicU64 = AtomicU64::new(1);

/// Allocate a fresh recheck generation, skipping the fresh-task sentinel
/// 0 (including after `u64` wraparound) so a live generation never
/// equals it.
fn alloc_scan_gen(counter: &AtomicU64) -> u64 {
    loop {
        let g = counter.fetch_add(1, Ordering::Relaxed);
        if g != 0 {
            return g;
        }
    }
}

/// Restores a task's pre-recheck state when the `recheck()` future is
/// dropped mid-scan (client disconnect, shutdown): without it the task
/// would sit in `Checking` forever, and the overlap guard would turn
/// every later recheck into a silent no-op.
///
/// Fires only while the task still carries this scan's `Checking` mark
/// with a matching generation — any applied outcome, intervention, or
/// newer generation disables it implicitly. Best-effort by necessity
/// (`Drop` cannot await): if the lock is contended the restore is
/// skipped rather than blocking shutdown.
struct RecheckGuard {
    tasks: Arc<RwLock<HashMap<String, DownloadTask>>>,
    info_hash: String,
    generation: u64,
    prev_state: DownloadState,
    prev_status: TorrentStatus,
}

impl Drop for RecheckGuard {
    fn drop(&mut self) {
        if let Ok(mut tasks) = self.tasks.try_write() {
            if let Some(task) = tasks.get_mut(&self.info_hash) {
                if task.state == DownloadState::Checking && task.scan_gen == self.generation {
                    task.state = self.prev_state;
                    task.torrent.status = self.prev_status;
                }
            }
        } else {
            tracing::warn!(
                "Recheck guard: tasks lock contended, leaving {} unrestored",
                self.info_hash,
            );
        }
    }
}

impl DownloadTask {
    pub fn new(
        torrent: ManagedTorrent,
        _save_path: PathBuf,
        http_client: Option<reqwest::Client>,
    ) -> Self {
        Self::new_inner(torrent, false, http_client)
    }

    pub fn new_completed(
        torrent: ManagedTorrent,
        _save_path: PathBuf,
        http_client: Option<reqwest::Client>,
    ) -> Self {
        Self::new_inner(torrent, true, http_client)
    }

    fn new_inner(
        torrent: ManagedTorrent,
        already_complete: bool,
        http_client: Option<reqwest::Client>,
    ) -> Self {
        let piece_manager = if already_complete {
            PieceManager::completed(torrent.metadata.num_pieces)
        } else {
            PieceManager::new(
                torrent.metadata.piece_length,
                torrent.metadata.total_size,
                &torrent.metadata.piece_hashes,
            )
        };

        let tracker_client = TrackerClient::with_client(
            torrent.metadata.info_hash.clone(),
            torrent.metadata.all_trackers(),
            http_client,
        );

        Self {
            torrent,
            state: DownloadState::Queued,
            piece_manager,
            tracker_client,
            download_speed: 0,
            upload_speed: 0,
            last_activity: Utc::now(),
            final_save_path: None,
            // Zeros are load-bearing sentinels: scan_gen 0 means "no live
            // generation" (SCAN_GEN starts at 1) and session_epoch 0
            // matches a fresh session. See both field docs.
            session_epoch: 0,
            scan_gen: 0,
        }
    }

    pub fn progress(&self) -> f64 {
        self.piece_manager.completion()
    }
}

/// Download manager
pub struct DownloadManager {
    /// Active download tasks
    tasks: Arc<RwLock<HashMap<String, DownloadTask>>>,
    /// Configuration
    config: Arc<RwLock<DownloadConfig>>,
    /// Event sender
    event_tx: broadcast::Sender<DownloadEvent>,
    /// File checker for completion detection
    file_checker: Arc<FileChecker>,
    /// Shared HTTP client for all tracker communication.
    /// `reqwest::Client` uses `Arc` internally so clones are cheap.
    /// Sharing one client avoids allocating a separate TLS context
    /// (and loading the root certificate store) for each of the 2000+
    /// torrents.
    http_client: reqwest::Client,
    /// Our peer ID
    #[allow(dead_code)]
    peer_id: [u8; 20],
    /// Optional incomplete / in-progress download directory.
    /// When set, new (incomplete) torrents download here and are moved
    /// to their final `save_path` on completion.
    incomplete_path: Arc<RwLock<Option<PathBuf>>>,
}

/// Record a verified-complete data set without stamping a terminal
/// status: progress, bytes and first-completion timestamp for the UI
/// and persisters, leaving state/status to the caller.
fn stamp_complete_counters(torrent: &mut ManagedTorrent) {
    torrent.progress = 1.0;
    torrent.downloaded = torrent.metadata.total_size;
    torrent.completed_at = torrent.completed_at.or(Some(Utc::now()));
}

impl DownloadManager {
    /// Create a new download manager
    pub fn new(config: DownloadConfig) -> Self {
        let (event_tx, _) = broadcast::channel(1000);

        // Generate peer ID (-RT0001-xxxxxxxxxxxx format)
        let mut peer_id = [0u8; 20];
        peer_id[0..8].copy_from_slice(b"-RT0001-");
        for byte in &mut peer_id[8..20] {
            *byte = rand::random();
        }

        let http_client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .unwrap_or_default();

        Self {
            tasks: Arc::new(RwLock::new(HashMap::new())),
            config: Arc::new(RwLock::new(config)),
            event_tx,
            file_checker: Arc::new(FileChecker::new(ScanOptions::quick())),
            http_client,
            peer_id,
            incomplete_path: Arc::new(RwLock::new(None)),
        }
    }

    /// Get a clone of the shared HTTP client.
    pub fn http_client(&self) -> reqwest::Client {
        self.http_client.clone()
    }

    /// Set the incomplete download directory.
    pub async fn set_incomplete_path(&self, path: Option<PathBuf>) {
        *self.incomplete_path.write().await = path;
    }

    /// Get the current incomplete download directory.
    pub async fn incomplete_path(&self) -> Option<PathBuf> {
        self.incomplete_path.read().await.clone()
    }

    /// Subscribe to download events
    pub fn subscribe(&self) -> broadcast::Receiver<DownloadEvent> {
        self.event_tx.subscribe()
    }

    /// Add a torrent for download.
    ///
    /// `save_path` must already include any category subdirectory --
    /// the caller is responsible for computing this via
    /// `AppConfig::effective_torrent_save_path()`.
    ///
    /// When an `incomplete_path` is configured on this manager, new
    /// torrents that are NOT already complete on-disk will download
    /// into `<incomplete_path>/<torrent_name>` and get moved to
    /// `save_path` on completion.
    pub async fn add_torrent(
        &self,
        metadata: TorrentMetadata,
        save_path: PathBuf,
        source: String,
        category: Option<String>,
    ) -> Result<AddTorrentResult> {
        let mut metadata = metadata;
        metadata.info_hash = normalize_info_hash(&metadata.info_hash);
        let info_hash = metadata.info_hash.clone();

        // If the torrent already exists, merge trackers and return
        {
            let mut tasks = self.tasks.write().await;
            if let Some(task) = tasks.get_mut(&info_hash) {
                let merged = self.merge_trackers_inner(task, &metadata);
                if merged > 0 {
                    tracing::info!(
                        "Torrent {} already exists — merged {} new tracker(s)",
                        info_hash,
                        merged,
                    );
                }
                return Ok(AddTorrentResult::Merged {
                    info_hash,
                    new_trackers: merged,
                });
            }
        }

        // Ensure the final save directory exists (including category subdirectory)
        if let Err(e) = std::fs::create_dir_all(&save_path) {
            tracing::warn!(
                "Failed to create save directory {}: {}",
                save_path.display(),
                e
            );
        }

        // `FileChecker::scan` now reports a torrent with no file list as
        // `CompletionStatus::Unknown` rather than `Complete`, so scanning a
        // metadata-less magnet is safe and simply tells us nothing. Use
        // `should_skip_download()` for the "already on disk" decision instead
        // of re-spelling the predicate here.
        let checker = self.file_checker.clone();
        let meta_c = metadata.clone();
        let sp_c = save_path.clone();
        let scan_result = tokio::task::spawn_blocking(move || checker.scan(&meta_c, &sp_c))
            .await
            .expect("spawn_blocking panicked");
        let already_complete = scan_result.should_skip_download();

        // Decide where to actually download: incomplete dir or final path
        let incomplete_dir = self.incomplete_path.read().await.clone();
        let (active_path, final_path) = match incomplete_dir {
            Some(inc) if !already_complete => {
                if let Err(e) = std::fs::create_dir_all(&inc) {
                    tracing::warn!("Failed to create incomplete dir {}: {}", inc.display(), e);
                }
                (inc, Some(save_path.clone()))
            }
            _ => (save_path.clone(), None),
        };

        // Create managed torrent with the active download path
        let mut torrent = ManagedTorrent::new(metadata.clone(), active_path.clone(), source)
            .with_category(category);
        torrent.trackers = metadata.all_trackers();

        // Apply scan result
        match &scan_result.status {
            CompletionStatus::Complete | CompletionStatus::PresentUnverified => {
                // Files already complete at save_path — torrent uses save_path directly
                torrent.save_path = save_path.clone();
                torrent.mark_already_complete();
                tracing::info!(
                    "Torrent {} already complete at {}",
                    info_hash,
                    save_path.display()
                );
            }
            CompletionStatus::Partial {
                bytes_present,
                bytes_total,
                ..
            } if final_path.is_none() => {
                // Partial at the final path (no incomplete dir)
                torrent.progress = *bytes_present as f64 / *bytes_total as f64;
                torrent.downloaded = *bytes_present;
                tracing::info!(
                    "Torrent {} partially complete: {:.1}%",
                    info_hash,
                    torrent.progress * 100.0
                );
            }
            _ if final_path.is_some() => {
                let checker = self.file_checker.clone();
                let meta_c = metadata.clone();
                let ap_c = active_path.clone();
                let inc_scan = tokio::task::spawn_blocking(move || checker.scan(&meta_c, &ap_c))
                    .await
                    .expect("spawn_blocking panicked");
                match &inc_scan.status {
                    CompletionStatus::Partial {
                        bytes_present,
                        bytes_total,
                        ..
                    } => {
                        torrent.progress = *bytes_present as f64 / *bytes_total as f64;
                        torrent.downloaded = *bytes_present;
                        tracing::info!(
                            "Torrent {} partially complete in incomplete dir: {:.1}%",
                            info_hash,
                            torrent.progress * 100.0
                        );
                    }
                    CompletionStatus::Complete | CompletionStatus::PresentUnverified => {
                        // Actually complete in the incomplete dir — move it
                        torrent.mark_already_complete();
                        tracing::info!(
                            "Torrent {} complete in incomplete dir, will be moved",
                            info_hash
                        );
                    }
                    _ => {}
                }
            }
            _ => {}
        }

        let is_already_complete = torrent.status == TorrentStatus::AlreadyComplete;
        let client = Some(self.http_client.clone());
        let mut task = if is_already_complete {
            DownloadTask::new_completed(torrent, active_path, client)
        } else {
            DownloadTask::new(torrent, active_path, client)
        };
        task.final_save_path = final_path;

        if task.torrent.status == TorrentStatus::AlreadyComplete {
            task.state = DownloadState::Seeding;
            task.torrent.status = TorrentStatus::Seeding;
        }

        // Add to tasks
        {
            let mut tasks = self.tasks.write().await;
            tasks.insert(info_hash.clone(), task);
        }

        // Send event
        let _ = self
            .event_tx
            .send(DownloadEvent::TorrentAdded(info_hash.clone()));

        Ok(AddTorrentResult::Added(info_hash))
    }

    /// Restore a torrent from a persisted `TorrentState`.
    ///
    /// Re-creates the in-memory `ManagedTorrent` + `DownloadTask` from the
    /// database record.  If the state contains full `metadata`, hash
    /// verification is possible later.  The torrent keeps whatever status
    /// it had when it was persisted (Seeding, Completed, Downloading, etc.).
    pub async fn restore_torrent(&self, state: &TorrentState) -> Result<RestoreOutcome> {
        // Normalise info hash — earlier imports may have double-hex-encoded
        // the hash, producing 80-char strings instead of 40.
        let info_hash = normalize_info_hash(&state.info_hash);

        // Skip duplicates
        {
            let tasks = self.tasks.read().await;
            if tasks.contains_key(&info_hash) {
                return Ok(RestoreOutcome::default());
            }
        }

        let is_completed = state.completed
            || state.progress.unwrap_or(0.0) >= 1.0
            || matches!(
                state.status.as_deref(),
                Some("Seeding") | Some("Completed") | Some("Already Complete")
            );

        // Build a TorrentMetadata from the persisted copy or a minimal
        // stub.  Piece hashes are intentionally empty here (stripped
        // during bulk DB load) to keep memory low when restoring
        // thousands of torrents.  The download engine lazily reloads
        // them from the database for the few torrents that actually
        // start downloading.
        let mut metadata = state.metadata.clone().unwrap_or_else(|| {
            TorrentMetadata {
                info_hash: info_hash.clone(),
                name: state.name.clone(),
                total_size: state.downloaded, // best guess
                piece_length: 0,
                num_pieces: 0,
                piece_hashes: std::sync::Arc::new(vec![]),
                files: vec![],
                is_single_file: false,
                announce: None,
                announce_list: vec![],
                comment: None,
                created_by: None,
                creation_date: None,
                is_private: false,
            }
        });

        // Sanitize file paths — old parser could produce absolute paths
        // (e.g., "/") from malformed path components.  Strip non-Normal
        // components so they stay relative to save_path.
        let file_count = metadata.files.len();
        for (idx, file_info) in metadata.files.iter_mut().enumerate() {
            let safe = super::sanitize_relative_path(&file_info.path);
            if safe.as_os_str().is_empty() {
                if !file_info.path.as_os_str().is_empty() {
                    tracing::warn!(
                        "Torrent {} file {:?} sanitized to empty — recovering",
                        state.name,
                        file_info.path,
                    );
                }
                // Recover: single-entry multi-file → use torrent name;
                // otherwise generate a sequential filename.
                file_info.path = if file_count == 1 {
                    std::path::PathBuf::from(&state.name)
                } else {
                    std::path::PathBuf::from(format!("file_{}", idx))
                };
                // A single-entry torrent with an empty path is effectively
                // single-file; fix the flag so resolve_file_path works.
                if file_count == 1 {
                    metadata.is_single_file = true;
                }
            } else {
                file_info.path = safe;
            }
        }

        // Ensure the metadata's info_hash is also normalised
        metadata.info_hash = normalize_info_hash(&metadata.info_hash);

        // Whatever the persisted flags claim, a record with no piece
        // metadata is not complete (older builds stamped completion on
        // magnets because an empty file list used to scan as `Complete`).
        // Correct it here, before it decides the download path — otherwise a
        // recovered magnet silently bypasses the configured incomplete
        // directory and downloads straight into the library.
        let is_completed = is_completed && !metadata.needs_metadata();

        let final_save_path = state.save_path.clone();

        // If the torrent is NOT complete and an incomplete path is
        // configured, the active path should be the incomplete dir.
        let incomplete_dir = self.incomplete_path.read().await.clone();
        let (active_path, final_path) = match incomplete_dir {
            Some(inc) if !is_completed && inc.exists() => (inc, Some(final_save_path.clone())),
            _ => (final_save_path.clone(), None),
        };

        let mut torrent =
            ManagedTorrent::new(metadata.clone(), active_path.clone(), "Restored".into())
                .with_category(state.category.clone());
        torrent.info_hash = info_hash.clone();
        torrent.name = state.name.clone();
        torrent.downloaded = state.downloaded;
        torrent.uploaded = state.uploaded;
        torrent.added_at =
            chrono::DateTime::from_timestamp(state.added_at, 0).unwrap_or_else(Utc::now);
        torrent.completed_at = state
            .completed_at
            .and_then(|t| chrono::DateTime::from_timestamp(t, 0));
        torrent.tags = state.tags.clone();
        torrent.trackers = state.trackers.clone();
        torrent.torrent_file = state.torrent_file.clone();
        torrent.sequential = state.sequential;
        torrent.first_last_first = state.first_last_first;

        // Restore status
        let progress = state
            .progress
            .unwrap_or(if is_completed { 1.0 } else { 0.0 });
        torrent.progress = progress;

        let (mut status, mut dl_state) = match state.status.as_deref() {
            Some("Seeding") => (TorrentStatus::Seeding, DownloadState::Seeding),
            Some("Completed") | Some("Already Complete") if is_completed => {
                (TorrentStatus::Seeding, DownloadState::Seeding)
            }
            Some("Completed") | Some("Already Complete") => {
                (TorrentStatus::Queued, DownloadState::Queued)
            }
            Some("Paused") => (TorrentStatus::Paused, DownloadState::Paused),
            Some("Error") => (TorrentStatus::Error, DownloadState::Error),
            Some("Fetching Metadata") | Some("FetchingMetadata") => (
                TorrentStatus::FetchingMetadata,
                DownloadState::FetchingMetadata,
            ),
            Some("Downloading") if is_completed => (TorrentStatus::Seeding, DownloadState::Seeding),
            Some("Downloading") => (TorrentStatus::Downloading, DownloadState::Downloading),
            Some("Queued") if is_completed => (TorrentStatus::Seeding, DownloadState::Seeding),
            Some("Queued") => (TorrentStatus::Queued, DownloadState::Queued),
            _ if is_completed => (TorrentStatus::Seeding, DownloadState::Seeding),
            _ => (TorrentStatus::Downloading, DownloadState::Downloading),
        };

        // A torrent restored without piece metadata cannot be downloaded,
        // verified or seeded — only re-fetched over BEP 9. Judge that from
        // the metadata actually being restored (`metadata`, the stub built
        // above), not from the persisted `state.metadata` Option: the stub
        // sets `total_size` from `state.downloaded`, so a record that
        // round-trips once with progress on it would otherwise stop matching
        // and be stranded forever.
        //
        // The reroute is an allowlist, not a "everything except Paused"
        // denylist: a deliberately terminal state must survive a restart.
        // `Error` in particular is where the previous build parked every
        // magnet it gave up on, and resurrecting that whole backlog at once
        // on upgrade would flood the fetch pipeline.
        let mut normalized = false;
        let metadata_missing = metadata.needs_metadata();
        let reroute_for_metadata = metadata_missing
            && matches!(
                dl_state,
                DownloadState::Queued
                    | DownloadState::Downloading
                    | DownloadState::Seeding
                    | DownloadState::FetchingMetadata
            );

        if reroute_for_metadata {
            status = TorrentStatus::FetchingMetadata;
            dl_state = DownloadState::Queued;

            // Older builds stamped a bogus completion on metadata-less
            // magnets (an empty file list used to scan as `Complete`).
            // Overriding only the status would leave the row rendering as
            // "Fetching Metadata — 100% — completed <date>", and the next
            // persist would compute `completed = progress >= 1.0` and write
            // the corruption straight back. Normalise the progress fields
            // too; `needs_repersist` tells the caller to rewrite the record.
            if torrent.progress > 0.0 || torrent.completed_at.is_some() || torrent.downloaded > 0 {
                tracing::info!(
                    "Normalising bogus completion on metadata-less torrent {} ({})",
                    torrent.name,
                    info_hash,
                );
                torrent.progress = 0.0;
                torrent.downloaded = 0;
                torrent.completed_at = None;
                normalized = true;
            }
        }

        // Lightweight check for non-complete torrents: does the content
        // directory / file already exist on disk?  Full per-file
        // scanning is skipped during bulk restore to keep memory low
        // (the file list is stripped from bulk-loaded metadata).
        // The download engine will do proper piece verification when
        // it actually starts a session for a queued torrent.
        //
        // Skipped entirely for a metadata-less torrent: the probe ends in
        // `mark_already_complete()`, which would undo the reroute above and
        // re-mark the magnet as a 100% seed on every single restart.
        //
        // Also skipped for explicitly user-pinned states: a paused (or
        // errored) torrent with complete files on disk must stay put —
        // promoting it here would resurrect the pause as Seeding across
        // the restart.
        if dl_state != DownloadState::Seeding
            && !metadata_missing
            && !matches!(status, TorrentStatus::Paused | TorrentStatus::Error)
        {
            // The names are untrusted; probe where the data would actually
            // have been written (see `safe_name_path`).
            let dir = final_save_path.join(safe_name_path(&metadata.name));
            let single = final_save_path.join(safe_name_path(&torrent.name));
            if dir.is_dir() || single.is_file() {
                tracing::debug!(
                    "Restored torrent {} found on disk — promoting to Seeding",
                    info_hash,
                );
                torrent.save_path = final_save_path.clone();
                // `mark_already_complete` stamps `completed_at` with "now";
                // keep the persisted timestamp when the record already had
                // one (e.g. a completed torrent restored as Paused/Error).
                let persisted_completed_at = torrent.completed_at;
                torrent.mark_already_complete();
                if persisted_completed_at.is_some() {
                    torrent.completed_at = persisted_completed_at;
                }
                status = TorrentStatus::Seeding;
                dl_state = DownloadState::Seeding;
            }
        }

        torrent.status = status;
        if dl_state == DownloadState::Seeding {
            torrent.completed_at = torrent.completed_at.or(Some(Utc::now()));
        }

        // Always use the lightweight constructor during restore.
        // Piece hashes were stripped during bulk DB load, so PieceManager
        // cannot do per-piece tracking anyway.  The download engine
        // creates its own PieceTracker (with lazily-reloaded hashes) for
        // torrents that actually start downloading.
        let mut task =
            DownloadTask::new_completed(torrent, active_path, Some(self.http_client.clone()));
        task.state = dl_state;
        task.final_save_path = final_path;

        let hash_was_fixed = info_hash != state.info_hash;

        {
            let mut tasks = self.tasks.write().await;
            tasks.insert(info_hash.clone(), task);
        }

        // If the hash was normalised (double-hex → proper hex), report it
        // so the caller can re-persist with the corrected value.
        if hash_was_fixed {
            tracing::debug!(
                "Fixed double-hex info_hash for {}: {} → {}",
                state.name,
                state.info_hash.len(),
                info_hash.len(),
            );
        }

        Ok(RestoreOutcome {
            normalized_bogus_completion: normalized,
        })
    }

    /// Start downloading a torrent.
    ///
    /// If the torrent is already complete (files verified on disk), it
    /// transitions to Seeding instead of Downloading so the seeding
    /// engine can pick it up.
    pub async fn start(&self, info_hash: &str) -> Result<()> {
        let mut tasks = self.tasks.write().await;
        let task = tasks.get_mut(info_hash).context("Torrent not found")?;

        // Already complete — transition to seeding, not downloading
        if task.torrent.status == TorrentStatus::AlreadyComplete
            || task.torrent.status == TorrentStatus::Completed
            || task.torrent.status == TorrentStatus::Seeding
        {
            task.state = DownloadState::Seeding;
            task.torrent.status = TorrentStatus::Seeding;
            return Ok(());
        }

        // A torrent whose metadata has not arrived has no pieces to
        // download. Putting it in `Downloading` makes the engine reject it;
        // it belongs in the metadata-fetch pipeline instead. `requeue_...`
        // leaves a task that is already fetching untouched, so re-issuing
        // Start on a magnet mid-fetch no longer kills its live fetcher.
        if task.torrent.metadata.needs_metadata() {
            requeue_for_metadata_fetch(&mut task.torrent, &mut task.state);
        } else {
            task.state = DownloadState::Downloading;
            task.torrent.status = TorrentStatus::Downloading;
        }

        // Emitted for every kind of torrent, magnets included: event-driven
        // subscribers must not have to special-case one status.
        let _ = self
            .event_tx
            .send(DownloadEvent::DownloadStarted(info_hash.to_string()));

        Ok(())
    }

    /// Pause a torrent
    pub async fn pause(&self, info_hash: &str) -> Result<()> {
        let mut tasks = self.tasks.write().await;
        let task = tasks.get_mut(info_hash).context("Torrent not found")?;

        task.state = DownloadState::Paused;
        task.torrent.status = TorrentStatus::Paused;

        Ok(())
    }

    /// Resume a paused torrent
    pub async fn resume(&self, info_hash: &str) -> Result<()> {
        let mut tasks = self.tasks.write().await;
        let task = tasks.get_mut(info_hash).context("Torrent not found")?;

        if task.state == DownloadState::Paused {
            if task.torrent.metadata.needs_metadata() {
                // Still waiting on metadata — resume into the fetch
                // pipeline, not into `Downloading` (see `start`).
                requeue_for_metadata_fetch(&mut task.torrent, &mut task.state);
            } else {
                task.state = DownloadState::Downloading;
                task.torrent.status = TorrentStatus::Downloading;
            }
        }

        Ok(())
    }

    /// Remove a torrent
    pub async fn remove(&self, info_hash: &str, delete_files: bool) -> Result<()> {
        // Remove the task under the lock, but compute the deletion target and
        // release the lock *before* touching the disk. `remove_dir_all` on a
        // large or NAS-mounted directory can take seconds, and holding the
        // global tasks lock across it would stall every other torrent and API
        // request.
        let delete_target: Option<(PathBuf, bool)> = {
            let mut tasks = self.tasks.write().await;
            match tasks.remove(info_hash) {
                Some(task) if delete_files => {
                    // Compute the deletion target with the SAME sanitization the
                    // write path uses (`resolve_file_path` → `sanitize_relative_path`).
                    // The torrent `name` is stored raw and is attacker-controlled;
                    // joining it directly would let a name like `../../etc` make
                    // `remove_dir_all` escape the save directory, and would target a
                    // path the data was never actually written to.
                    let save_path = &task.torrent.save_path;
                    let name = &task.torrent.metadata.name;
                    if task.torrent.metadata.is_single_file {
                        let file = task
                            .torrent
                            .metadata
                            .files
                            .first()
                            .map(|f| super::resolve_file_path(save_path, name, &f.path, true))
                            .unwrap_or_else(|| {
                                save_path
                                    .join(super::sanitize_relative_path(std::path::Path::new(name)))
                            });
                        Some((file, true))
                    } else {
                        // Multi-file content lives under `save_path/<sanitized name>/`.
                        let safe_name = super::sanitize_relative_path(std::path::Path::new(name));
                        let dir = if safe_name.as_os_str().is_empty() {
                            save_path.join("_")
                        } else {
                            save_path.join(safe_name)
                        };
                        Some((dir, false))
                    }
                }
                _ => None,
            }
        };

        if let Some((path, is_file)) = delete_target {
            let result = tokio::task::spawn_blocking(move || {
                if is_file {
                    std::fs::remove_file(&path)
                } else {
                    std::fs::remove_dir_all(&path)
                }
            })
            .await;
            match result {
                Ok(Err(e)) if e.kind() != std::io::ErrorKind::NotFound => {
                    // Best-effort: a missing file/dir is fine, but surface real
                    // I/O failures instead of silently swallowing them.
                    tracing::warn!("Failed to delete files for {}: {}", info_hash, e);
                }
                Err(e) => tracing::warn!("Delete task for {} panicked: {}", info_hash, e),
                _ => {}
            }
        }

        Ok(())
    }

    /// Get all torrents
    pub async fn get_torrents(&self) -> Vec<ManagedTorrent> {
        let tasks = self.tasks.read().await;
        tasks.values().map(|t| t.torrent.clone()).collect()
    }

    /// Map each torrent to a lightweight value under a single read lock,
    /// without cloning the whole `ManagedTorrent` (which carries the file
    /// list, trackers, and tags). Used by the SSE stats producer and the
    /// list endpoints, which only need a few scalar fields per torrent.
    pub async fn map_torrents<T, F>(&self, f: F) -> Vec<T>
    where
        F: for<'a> Fn(&'a ManagedTorrent) -> T,
    {
        let tasks = self.tasks.read().await;
        tasks.values().map(|t| f(&t.torrent)).collect()
    }

    /// Get a specific torrent
    pub async fn get_torrent(&self, info_hash: &str) -> Option<ManagedTorrent> {
        let tasks = self.tasks.read().await;
        tasks.get(info_hash).map(|t| t.torrent.clone())
    }

    pub async fn update_tags(&self, info_hash: &str, tags: Vec<String>) -> Result<()> {
        let mut tasks = self.tasks.write().await;
        let task = tasks.get_mut(info_hash).context("Torrent not found")?;
        task.torrent.tags = tags;
        Ok(())
    }

    /// Set the sequential / first-and-last-piece download-ordering flags.
    pub async fn set_download_options(
        &self,
        info_hash: &str,
        sequential: bool,
        first_last_first: bool,
    ) -> Result<()> {
        let mut tasks = self.tasks.write().await;
        let task = tasks.get_mut(info_hash).context("Torrent not found")?;
        task.torrent.sequential = sequential;
        task.torrent.first_last_first = first_last_first;
        Ok(())
    }

    /// Set the torrent's display name (does not touch the save path).
    pub async fn set_display_name(&self, info_hash: &str, name: String) -> Result<()> {
        let mut tasks = self.tasks.write().await;
        let task = tasks.get_mut(info_hash).context("Torrent not found")?;
        task.torrent.name = name;
        Ok(())
    }

    /// Update file priorities for a torrent.
    ///
    /// Changes the priority of individual files.  When a previously-completed
    /// torrent now has un-skipped files that require new pieces, it transitions
    /// back to Queued so the download engine picks it up.  When a downloading
    /// torrent's priorities change, it is briefly set to Queued so the engine
    /// restarts its session with the updated metadata.
    pub async fn set_file_priorities(
        &self,
        info_hash: &str,
        priorities: Vec<(usize, FilePriority)>,
    ) -> Result<()> {
        let mut tasks = self.tasks.write().await;
        let task = tasks.get_mut(info_hash).context("Torrent not found")?;

        // Bulk-restored torrents have their file list stripped; silently
        // dropping the priorities here would report success while changing
        // nothing. Surface it so the caller can hydrate and retry.
        if task.torrent.metadata.files.is_empty() {
            anyhow::bail!(
                "No file list loaded for {} — cannot set file priorities",
                info_hash,
            );
        }

        for (idx, priority) in &priorities {
            if let Some(file) = task.torrent.metadata.files.get_mut(*idx) {
                file.priority = *priority;
            }
        }

        // If the torrent was completed/seeding, check whether new pieces are
        // now needed — if so, transition back to downloading.
        let was_done = matches!(task.state, DownloadState::Seeding | DownloadState::Stopped)
            || task.torrent.status == TorrentStatus::Completed
            || task.torrent.status == TorrentStatus::AlreadyComplete;

        if was_done {
            // Check if any previously-skipped file is now un-skipped
            let has_selected = task
                .torrent
                .metadata
                .files
                .iter()
                .any(|f| f.priority != FilePriority::Skip);
            if has_selected {
                task.torrent.status = TorrentStatus::Queued;
                task.state = DownloadState::Queued;
                task.torrent.progress = 0.0;
                let _ = self
                    .event_tx
                    .send(DownloadEvent::DownloadStarted(info_hash.to_string()));
            }
        } else if task.state == DownloadState::Downloading {
            // Restart the session so PieceTracker picks up new selection.
            // Briefly transition to Queued; the 3s orchestration tick will
            // stop the old session and start a new one.
            task.torrent.status = TorrentStatus::Queued;
            task.state = DownloadState::Queued;
        }

        Ok(())
    }

    /// Get download statistics
    pub async fn get_stats(&self) -> DownloadStats {
        let tasks = self.tasks.read().await;

        let mut stats = DownloadStats::default();

        for task in tasks.values() {
            stats.total_downloaded += task.torrent.downloaded;
            stats.total_uploaded += task.torrent.uploaded;

            match task.state {
                DownloadState::Downloading | DownloadState::Queued => {
                    stats.download_speed += task.torrent.download_speed;
                    stats.active_torrents += 1;
                }
                DownloadState::Seeding => {
                    stats.upload_speed += task.torrent.upload_speed;
                    stats.active_torrents += 1;
                }
                _ => {}
            }

            stats.total_peers += task.torrent.peers;
            stats.total_seeds += task.torrent.seeds;
        }

        stats
    }

    /// Update configuration
    pub async fn set_config(&self, config: DownloadConfig) {
        let mut cfg = self.config.write().await;
        *cfg = config;
    }

    /// Get current configuration
    pub async fn get_config(&self) -> DownloadConfig {
        self.config.read().await.clone()
    }

    /// Check all seeding torrents against the seed ratio limit.
    ///
    /// Any torrent whose share ratio (uploaded / downloaded) meets or
    /// exceeds the configured `seed_ratio_limit` is transitioned from
    /// `Seeding` to `Completed` and stopped.  Returns the info hashes
    /// of torrents that were stopped.
    pub async fn enforce_seed_ratio(&self) -> Vec<String> {
        let ratio_limit = {
            let cfg = self.config.read().await;
            cfg.seed_ratio_limit
        };

        // 0.0 means disabled
        if ratio_limit <= 0.0 {
            return Vec::new();
        }

        let mut stopped = Vec::new();
        let mut tasks = self.tasks.write().await;

        for (hash, task) in tasks.iter_mut() {
            if task.state != DownloadState::Seeding {
                continue;
            }

            let ratio = task.torrent.ratio();
            if ratio >= ratio_limit {
                tracing::info!(
                    "Torrent {} hit seed ratio {:.2} (limit {:.2}) — stopping",
                    task.torrent.name,
                    ratio,
                    ratio_limit,
                );
                task.state = DownloadState::Stopped;
                task.torrent.status = TorrentStatus::Completed;
                stopped.push(hash.clone());
            }
        }

        stopped
    }

    /// Change a torrent's category and save path.
    ///
    /// `new_save_path` must already be the resolved category path
    /// (computed via `AppConfig::effective_torrent_save_path`).
    /// The directory will be created if it doesn't exist.
    ///
    /// When the torrent is downloading to the incomplete directory,
    /// this updates `final_save_path` (the post-completion destination)
    /// rather than the active download path.
    ///
    /// For completed torrents whose files are at the old save path,
    /// the files are moved to the new location.
    pub async fn set_category(
        &self,
        info_hash: &str,
        category: Option<String>,
        new_save_path: PathBuf,
    ) -> Result<()> {
        if let Err(e) = std::fs::create_dir_all(&new_save_path) {
            tracing::warn!(
                "Failed to create category directory {}: {}",
                new_save_path.display(),
                e
            );
        }

        let mut tasks = self.tasks.write().await;
        let task = tasks.get_mut(info_hash).context("Torrent not found")?;

        task.torrent.category = category;
        Self::apply_new_save_path(task, new_save_path);

        Ok(())
    }

    /// Update a torrent's category and/or save path.
    ///
    /// Either field may be `None` to leave unchanged.  When only the
    /// category changes, `new_save_path` should carry the computed
    /// category path; when an explicit save path is supplied, pass it
    /// directly.
    ///
    /// When the torrent is downloading to the incomplete directory,
    /// path updates go to `final_save_path` so the move-on-completion
    /// targets the correct destination.
    ///
    /// For completed torrents whose files are at the old save path,
    /// the files are moved to the new location.
    pub async fn update_properties(
        &self,
        info_hash: &str,
        category: Option<Option<String>>,
        new_save_path: Option<PathBuf>,
    ) -> Result<()> {
        let mut tasks = self.tasks.write().await;
        let task = tasks.get_mut(info_hash).context("Torrent not found")?;

        if let Some(cat) = category {
            task.torrent.category = cat;
        }

        if let Some(path) = new_save_path {
            if let Err(e) = std::fs::create_dir_all(&path) {
                tracing::warn!("Failed to create directory {}: {}", path.display(), e);
            }
            Self::apply_new_save_path(task, path);
        }

        Ok(())
    }

    /// Update category and save_path metadata without moving any files.
    ///
    /// Use this when files have already been relocated externally and
    /// Rustorrent just needs its internal state updated to match.
    pub async fn update_properties_no_move(
        &self,
        info_hash: &str,
        category: Option<String>,
        new_save_path: PathBuf,
    ) -> Result<()> {
        let mut tasks = self.tasks.write().await;
        let task = tasks.get_mut(info_hash).context("Torrent not found")?;

        task.torrent.category = category;

        if let Err(e) = std::fs::create_dir_all(&new_save_path) {
            tracing::warn!(
                "Failed to create directory {}: {}",
                new_save_path.display(),
                e
            );
        }
        task.torrent.save_path = new_save_path;

        Ok(())
    }

    /// Apply a new save path to a task, moving files when the torrent
    /// is already complete and the path actually changed.
    fn apply_new_save_path(task: &mut DownloadTask, new_path: PathBuf) {
        if task.final_save_path.is_some() {
            task.final_save_path = Some(new_path);
            return;
        }

        let old_path = &task.torrent.save_path;
        if *old_path == new_path {
            return;
        }

        let is_complete = matches!(
            task.torrent.status,
            TorrentStatus::Seeding | TorrentStatus::Completed | TorrentStatus::AlreadyComplete
        );

        if is_complete {
            Self::move_torrent_files(task, &new_path);
        } else {
            task.torrent.save_path = new_path;
        }
    }

    /// Move a completed torrent's files from the current save path to
    /// `dest`, updating `task.torrent.save_path` on success.
    ///
    /// Performs blocking filesystem work; callers on the async runtime that
    /// hold the tasks lock should use [`DownloadManager::move_torrent_files_offloaded`]
    /// instead.
    fn move_torrent_files(task: &mut DownloadTask, dest: &PathBuf) {
        let req = MoveRequest::from_task(task);
        if move_torrent_data(&req, dest) {
            task.torrent.save_path = dest.clone();
        }
    }

    /// Async counterpart of [`Self::move_torrent_files`]: snapshots the task
    /// under a short read lock, runs the (blocking) move on a blocking thread,
    /// then re-acquires the write lock only to record the new save path.
    ///
    /// Returns `true` when the torrent's `save_path` now points at `dest`.
    async fn move_torrent_files_offloaded(&self, info_hash: &str, dest: PathBuf) -> bool {
        let req = {
            let tasks = self.tasks.read().await;
            match tasks.get(info_hash) {
                Some(task) => MoveRequest::from_task(task),
                None => return false,
            }
        };

        let dest_for_move = dest.clone();
        let moved = tokio::task::spawn_blocking(move || move_torrent_data(&req, &dest_for_move))
            .await
            .unwrap_or(false);

        if moved {
            if let Some(task) = self.tasks.write().await.get_mut(info_hash) {
                task.torrent.save_path = dest;
            }
        }
        moved
    }

    /// Park a still-incomplete torrent in `Queued`, or bounce it back to
    /// `Downloading` when it was active and untouched mid-scan, so the
    /// engine replaces its stale session (via the bumped `session_epoch`)
    /// instead of stranding it. A mid-scan user action (pause/stop) always
    /// wins — except landing back on `Downloading`,
    /// which still bumps the epoch so the engine re-verifies.
    fn park_or_bounce_incomplete(
        task: &mut DownloadTask,
        was_downloading: bool,
        intervened: bool,
    ) {
        if intervened {
            if was_downloading && task.state == DownloadState::Downloading {
                task.session_epoch = task.session_epoch.wrapping_add(1);
            }
            return;
        }
        if !was_downloading {
            task.state = DownloadState::Queued;
            task.torrent.status = TorrentStatus::Queued;
            return;
        }
        tracing::info!(
            "Recheck: {} incomplete — bouncing live session to reconcile engine state with disk",
            task.torrent.name,
        );
        task.state = DownloadState::Downloading;
        task.torrent.status = TorrentStatus::Downloading;
        task.session_epoch = task.session_epoch.wrapping_add(1);
    }

    /// Quick recheck of torrent files (size-based, no hash verification).
    ///
    /// Use `verify()` for full SHA1 piece-by-piece hash verification.
    ///
    /// A `Partial`/`Missing` result on an actively-downloading torrent
    /// returns it to `Downloading` (bumping `session_epoch` so the engine
    /// replaces the stale session); otherwise the torrent parks in `Queued`.
    pub async fn recheck(&self, info_hash: &str) -> Result<()> {
        // Mark the torrent as Checking and snapshot what the scan needs, then
        // release the lock so the (blocking, potentially NAS-bound) disk scan
        // doesn't stall every other torrent and API request. Mirrors the
        // `spawn_blocking` offload that `add_torrent` already uses.
        let (metadata, save_path, display_name, was_downloading, scan_gen, guard) = {
            let mut tasks = self.tasks.write().await;
            let task = tasks.get_mut(info_hash).context("Torrent not found")?;
            if task.state == DownloadState::Checking {
                // A scan is already in flight and owns the generation
                // guard. A second scan would snapshot was_downloading=false
                // from this mark and, winning the race, park an active
                // torrent in Queued with no epoch bump — the exact
                // stranding this feature exists to fix. Let the live scan
                // finish instead.
                tracing::info!(
                    "Recheck: scan already in flight for {} — leaving it to finish",
                    info_hash,
                );
                return Ok(());
            }
            let was_downloading = task.state == DownloadState::Downloading;
            let prev_state = task.state;
            let prev_status = task.torrent.status;
            // A paused torrent stays paused through the scan: the apply
            // block only transitions out of Checking, so leaving Paused in
            // place is what preserves an explicit user stop across recheck
            // (both paused-before and paused-mid-scan end up preserved).
            if task.state != DownloadState::Paused {
                task.state = DownloadState::Checking;
                task.torrent.status = TorrentStatus::Checking;
            }
            // Generation-guard the slow scan below: an overlapping recheck
            // is refused above, but a remove + re-add under this hash still
            // moves the process-unique generation on, and the apply block
            // drops this stale result instead of writing it into the newer
            // generation. The bump must stay under this lock, before it is
            // released for the scan otherwise the race reopens.
            task.scan_gen = alloc_scan_gen(&SCAN_GEN);
            let scan_gen = task.scan_gen;
            let guard = RecheckGuard {
                tasks: self.tasks.clone(),
                info_hash: info_hash.to_string(),
                generation: scan_gen,
                prev_state,
                prev_status,
            };
            (
                task.torrent.metadata.clone(),
                task.torrent.save_path.clone(),
                task.torrent.name.clone(),
                was_downloading,
                scan_gen,
                guard,
            )
        };
        // Hold the guard across every await below: dropping the future
        // mid-scan restores the pre-recheck state (see RecheckGuard).
        let _guard = guard;

        // Quick file-presence + size scan off the runtime.
        //
        // When metadata.files is empty (magnet-only imports that never
        // fetched the file list from peers), the scanner can't check
        // individual files.  Fall back to checking whether a directory
        // named after the torrent exists at the save path and contains
        // any files at all — if so, assume complete.
        let checker = self.file_checker.clone();
        let scan_metadata = metadata.clone();
        let scan_save_path = save_path.clone();
        let scan = tokio::task::spawn_blocking(move || {
            checker.scan(&scan_metadata, &scan_save_path)
        })
        .await;

        // If the scan task panicked, record the failure without overriding
        // user state or a newer generation, then propagate.
        let result = match scan {
            Ok(result) => result,
            Err(e) => {
                if let Some(task) = self.tasks.write().await.get_mut(info_hash) {
                    if task.scan_gen == scan_gen {
                        let msg = format!("recheck scan failed: {e}");
                        task.torrent.error_message = Some(msg);
                        if task.state == DownloadState::Checking {
                            task.state = DownloadState::Error;
                            task.torrent.status = TorrentStatus::Error;
                        }
                    }
                }
                return Err(anyhow::anyhow!("recheck scan task panicked: {e}"));
            }
        };

        // No file list in metadata — try directory-based detection.  This is
        // blocking I/O, so probe before taking the tasks write lock.  The
        // names are untrusted, so look where the data would actually have
        // been written (see `safe_name_path`).
        let found_on_disk = if matches!(result.status, CompletionStatus::Unknown)
            && !metadata.needs_metadata()
        {
            let probe_save_path = save_path.clone();
            let meta_name = metadata.name.clone();
            let torrent_name = display_name.clone();
            tokio::task::spawn_blocking(move || {
                let dir = probe_save_path.join(safe_name_path(&meta_name));
                if dir.is_dir() {
                    return Some(dir);
                }
                let single = probe_save_path.join(safe_name_path(&torrent_name));
                if single.is_file() {
                    return Some(single);
                }
                None
            })
            .await
            .unwrap_or_else(|e| {
                tracing::warn!("Recheck disk probe panicked for {}: {}", info_hash, e);
                None
            })
        } else {
            None
        };

        // Apply the scan outcome under the write lock, recording whether a
        // move out of the incomplete directory is still owed.  The move
        // itself is blocking, so it runs after the lock is released.
        let needs_move = {
            let mut tasks = self.tasks.write().await;
            let task = tasks.get_mut(info_hash).context("Torrent not found")?;
            // Drop stale results outright: an overlapping recheck or a
            // remove + re-add under this hash moved the generation on, and
            // writing this scan into the newer generation would corrupt it
            // (phantom progress, or a Seeding flip for unverified data).
            if task.scan_gen != scan_gen {
                tracing::info!(
                    "Recheck: dropping stale scan result for {} (scan gen {}, current {})",
                    info_hash,
                    scan_gen,
                    task.scan_gen,
                );
                return Ok(());
            }
            // The scan ran without the lock: a pause/stop issued mid-scan
            // must win over this stale snapshot, so transitions below only
            // fire while the task is still in the Checking state recheck
            // left it in. Progress counters update regardless.
            let intervened = task.state != DownloadState::Checking;

            match &result.status {
                CompletionStatus::Complete | CompletionStatus::PresentUnverified => {
                    if intervened {
                        // The user acted mid-scan: report the complete data
                        // honestly, but stamp nothing — AlreadyComplete would
                        // persist and resurrect the pause as Seeding on the
                        // next restart. The move waits for an uninterrupted
                        // recheck.
                        stamp_complete_counters(&mut task.torrent);
                        false
                    } else {
                        task.torrent.mark_already_complete();
                        task.state = DownloadState::Seeding;
                        task.torrent.status = TorrentStatus::Seeding;
                        // Move from incomplete dir to final path if needed
                        true
                    }
                }
                CompletionStatus::Partial {
                    bytes_present,
                    bytes_total,
                    ..
                } => {
                    task.torrent.progress = *bytes_present as f64 / *bytes_total as f64;
                    task.torrent.downloaded = *bytes_present;
                    Self::park_or_bounce_incomplete(task, was_downloading, intervened);
                    false
                }
                CompletionStatus::Unknown => {
                    if task.torrent.metadata.needs_metadata() {
                        // A magnet whose metadata has not arrived: there is
                        // nothing on disk to judge it by. Rechecking one used
                        // to scan an empty file list, read the old
                        // `Complete` verdict and mark it seeded at 100% —
                        // re-creating by hand exactly the corruption the
                        // restore path exists to undo. Send it back to the
                        // metadata fetcher instead (unless the user acted
                        // mid-scan — their state wins).
                        if !intervened {
                            requeue_for_metadata_fetch(&mut task.torrent, &mut task.state);
                        }
                        false
                    } else if let Some(found) = &found_on_disk {
                        // Metadata is known but the file list was stripped by
                        // a bulk restore; the content directory being present
                        // is the only evidence available.
                        tracing::info!(
                            "Recheck: no file list for {} but found on disk at {} — marking complete",
                            task.torrent.name,
                            found.display(),
                        );
                        if intervened {
                            stamp_complete_counters(&mut task.torrent);
                            false
                        } else {
                            task.torrent.mark_already_complete();
                            task.state = DownloadState::Seeding;
                            task.torrent.status = TorrentStatus::Seeding;
                            true
                        }
                    } else {
                        task.torrent.progress = 0.0;
                        task.torrent.downloaded = 0;
                        if !intervened {
                            task.state = DownloadState::Queued;
                            task.torrent.status = TorrentStatus::Queued;
                        }
                        false
                    }
                }
                CompletionStatus::Missing => {
                    task.torrent.progress = 0.0;
                    task.torrent.downloaded = 0;
                    Self::park_or_bounce_incomplete(task, was_downloading, intervened);
                    false
                }
                CompletionStatus::Error(msg) => {
                    // Record the failure without overriding an explicit user
                    // state: the message stays visible, the pause stays.
                    task.torrent.error_message = Some(msg.clone());
                    if !intervened {
                        task.torrent.status = TorrentStatus::Error;
                        task.state = DownloadState::Error;
                    }
                    false
                }
            }
        };

        if needs_move {
            self.maybe_move_completed_offloaded(info_hash).await;
        }

        let _ = self.event_tx.send(DownloadEvent::HashCheckCompleted {
            info_hash: info_hash.to_string(),
            valid: matches!(
                result.status,
                CompletionStatus::Complete | CompletionStatus::PresentUnverified
            ),
        });

        Ok(())
    }

    /// Reload full metadata (`piece_hashes`, `files`) from the database
    /// when the in-memory copy was stripped during bulk restore.
    ///
    /// At startup the manager bulk-loads torrent records with
    /// `piece_hashes`/`files` deliberately stripped to keep memory low.
    /// Operations that need those fields (verification, piece-tracked
    /// downloads) must hydrate first or they'll see empty hashes and
    /// silently skip work.
    pub async fn hydrate_metadata(&self, db: &AppDatabase, info_hash: &str) -> Result<()> {
        // Fast path: nothing to do.
        {
            let tasks = self.tasks.read().await;
            let task = tasks.get(info_hash).context("Torrent not found")?;
            let m = &task.torrent.metadata;
            if !m.piece_hashes.is_empty() || m.num_pieces == 0 {
                return Ok(());
            }
        }

        let full_state = db
            .load_torrent_state(info_hash)
            .with_context(|| format!("Failed to read DB record for {info_hash}"))?
            .with_context(|| format!("Torrent {info_hash} has no DB record"))?;

        let full_meta = full_state
            .metadata
            .with_context(|| format!("DB record for {info_hash} has no metadata"))?;

        if full_meta.piece_hashes.is_empty() {
            anyhow::bail!(
                "DB record for {info_hash} is missing piece hashes — re-add the .torrent to recover"
            );
        }

        let mut tasks = self.tasks.write().await;
        if let Some(task) = tasks.get_mut(info_hash) {
            task.torrent.metadata.piece_hashes = full_meta.piece_hashes;
            if !full_meta.files.is_empty() {
                task.torrent.metadata.files = full_meta.files;
                task.torrent.metadata.is_single_file = full_meta.is_single_file;
            }
        }
        Ok(())
    }

    /// Full SHA1 piece-by-piece hash verification — read-only.
    ///
    /// Reads every piece from disk, computes its SHA1, and compares
    /// against the expected hash. Returns counts plus the indices of
    /// pieces that failed verification or could not be read. Does not
    /// modify any in-memory torrent state and does not persist.
    ///
    /// Callers must invoke [`hydrate_metadata`](Self::hydrate_metadata)
    /// first when the torrent may have been bulk-restored — otherwise
    /// `piece_hashes` is empty and verification is a no-op.
    pub async fn verify(&self, info_hash: &str) -> Result<VerifyResult> {
        let (metadata, save_path) = {
            let tasks = self.tasks.read().await;
            let task = tasks.get(info_hash).context("Torrent not found")?;
            (
                task.torrent.metadata.clone(),
                task.torrent.save_path.clone(),
            )
        };

        let hash = info_hash.to_string();
        let verify_result = tokio::task::spawn_blocking(move || {
            let verifier = HashVerifier::new(&metadata, &save_path);
            let piece_results = verifier.verify_all();

            let mut invalid_pieces = Vec::new();
            let mut read_error_pieces = Vec::new();
            let mut valid_pieces = 0usize;
            let mut skipped_pieces = 0usize;
            for (idx, r) in piece_results.iter().enumerate() {
                match r {
                    PieceVerification::Valid => valid_pieces += 1,
                    PieceVerification::Invalid => invalid_pieces.push(idx),
                    PieceVerification::ReadError => read_error_pieces.push(idx),
                    // Pieces overlapping intentionally-skipped files are not
                    // errors and don't count toward the verifiable total.
                    PieceVerification::Incomplete => skipped_pieces += 1,
                }
            }
            let total_pieces = piece_results.len();
            // Only pieces we actually expect on disk count toward completion.
            let verifiable = total_pieces.saturating_sub(skipped_pieces);
            let all_valid = verifiable > 0
                && valid_pieces == verifiable
                && invalid_pieces.is_empty()
                && read_error_pieces.is_empty();
            let progress = if verifiable > 0 {
                valid_pieces as f64 / verifiable as f64
            } else {
                0.0
            };
            let verified_bytes = (progress * metadata.total_size as f64) as u64;

            VerifyResult {
                info_hash: hash,
                valid_pieces,
                total_pieces,
                all_valid,
                progress,
                verified_bytes,
                total_bytes: metadata.total_size,
                invalid_pieces,
                read_error_pieces,
            }
        })
        .await?;

        tracing::info!(
            "Torrent {} verified: {}/{} pieces valid ({:.1}%), {} invalid, {} read errors",
            verify_result.info_hash,
            verify_result.valid_pieces,
            verify_result.total_pieces,
            verify_result.progress * 100.0,
            verify_result.invalid_pieces.len(),
            verify_result.read_error_pieces.len(),
        );

        let _ = self.event_tx.send(DownloadEvent::HashCheckCompleted {
            info_hash: verify_result.info_hash.clone(),
            valid: verify_result.all_valid,
        });

        Ok(verify_result)
    }

    /// Splice newly-fetched metadata into an existing in-memory task.
    ///
    /// Used by the refresh-metadata route after `MetadataFetcher` returns.
    /// Preserves the torrent's identity (info_hash) and any user-set name,
    /// merges trackers from both sides, and replaces the heavy fields
    /// (`piece_hashes`, `files`, `piece_length`, `num_pieces`,
    /// `total_size`).  Status, progress, and disk path are untouched.
    pub async fn apply_refreshed_metadata(
        &self,
        info_hash: &str,
        mut new_meta: TorrentMetadata,
    ) -> Result<()> {
        let mut tasks = self.tasks.write().await;
        let task = tasks.get_mut(info_hash).context("Torrent not found")?;

        // Identity must come from the torrent we already have, not the
        // fetched copy (peer-supplied data could be lying).
        new_meta.info_hash = task.torrent.metadata.info_hash.clone();

        // Preserve a user-set name when one exists; otherwise take the
        // peer-supplied name (often more useful than an info_hash placeholder).
        if !task.torrent.metadata.name.is_empty()
            && task.torrent.metadata.name != task.torrent.metadata.info_hash
        {
            new_meta.name = task.torrent.metadata.name.clone();
        }

        // Merge trackers from the existing metadata into the fetched
        // metadata so refresh isn't a one-way overwrite.
        let existing_trackers = task.torrent.metadata.all_trackers();
        for tr in existing_trackers {
            if !new_meta.all_trackers().contains(&tr) {
                new_meta.announce_list.push(vec![tr]);
            }
        }

        task.torrent.metadata = new_meta;
        // Refresh the flat trackers list on the torrent so persisted
        // state.trackers picks up the merged set.
        task.torrent.trackers = task.torrent.metadata.all_trackers();
        Ok(())
    }

    /// Walk every completed torrent and ensure its files live at the
    /// path implied by its category.  Returns one `ReconcileAction`
    /// per completed torrent describing what the sweep observed (and,
    /// in non-dry-run mode, did).
    ///
    /// "Completed" means status is Seeding / Completed / AlreadyComplete
    /// AND `final_save_path` is `None` (torrents still in the
    /// incomplete dir are owned by the engine's move-on-completion
    /// path; we don't race with it).
    ///
    /// Behaviour per torrent:
    ///
    /// - Files at the expected path → `AlreadyCorrect`.
    /// - Files at the current `save_path`, expected path is empty →
    ///   `Moved` (or `WouldMove` in dry-run).
    /// - Files at expected path AND `save_path` already points there
    ///   but in-memory metadata says otherwise → `MetadataCorrected`
    ///   (just updates the task's `save_path`, no I/O).
    /// - Files at neither location → `Missing`.
    /// - Move attempt failed → `Error`.
    pub async fn reconcile_save_paths(
        &self,
        app_config: &AppConfig,
        dry_run: bool,
    ) -> ReconcileReport {
        let mut report = ReconcileReport {
            dry_run,
            ..ReconcileReport::default()
        };

        let info_hashes: Vec<String> = {
            let tasks = self.tasks.read().await;
            tasks.keys().cloned().collect()
        };

        for info_hash in info_hashes {
            // Snapshot under a short read lock so we can decide what
            // to do without holding the write lock during disk I/O.
            let snap = {
                let tasks = self.tasks.read().await;
                let Some(task) = tasks.get(&info_hash) else {
                    continue;
                };
                if task.final_save_path.is_some() {
                    // Engine owns the move; skip.
                    continue;
                }
                let is_done = matches!(
                    task.torrent.status,
                    TorrentStatus::Seeding
                        | TorrentStatus::Completed
                        | TorrentStatus::AlreadyComplete,
                );
                if !is_done {
                    continue;
                }
                ReconcileSnapshot {
                    info_hash: info_hash.clone(),
                    name: task.torrent.metadata.name.clone(),
                    category: task.torrent.category.clone(),
                    current_save_path: task.torrent.save_path.clone(),
                }
            };

            let expected = app_config.effective_torrent_save_path(snap.category.as_deref());
            let mut action = ReconcileAction {
                info_hash: snap.info_hash.clone(),
                name: snap.name.clone(),
                category: snap.category.clone(),
                current: snap.current_save_path.clone(),
                expected: expected.clone(),
                status: ReconcileStatus::AlreadyCorrect,
                error: None,
            };

            // Presence probes are blocking filesystem calls; run them off the
            // runtime with no lock held.
            let probe_expected = expected.clone();
            let probe_current = snap.current_save_path.clone();
            let probe_name = snap.name.clone();
            let presence = tokio::task::spawn_blocking(move || {
                (
                    files_present_at(&probe_expected, &probe_name),
                    files_present_at(&probe_current, &probe_name),
                )
            })
            .await;
            let (present_at_expected, present_at_current) = match presence {
                Ok(pair) => pair,
                Err(e) => {
                    action.status = ReconcileStatus::Error;
                    action.error = Some(format!("presence check failed: {e}"));
                    report.actions.push(action);
                    continue;
                }
            };

            if snap.current_save_path == expected {
                if present_at_current {
                    action.status = ReconcileStatus::AlreadyCorrect;
                } else {
                    action.status = ReconcileStatus::Missing;
                }
            } else if present_at_expected && !present_at_current {
                // Files already live at the right place; just heal metadata.
                action.status = if dry_run {
                    ReconcileStatus::WouldCorrectMetadata
                } else {
                    let mut tasks = self.tasks.write().await;
                    if let Some(task) = tasks.get_mut(&snap.info_hash) {
                        task.torrent.save_path = expected.clone();
                    }
                    ReconcileStatus::MetadataCorrected
                };
            } else if present_at_current {
                // Files need to move from current → expected.
                if dry_run {
                    action.status = ReconcileStatus::WouldMove;
                } else {
                    // The move is blocking I/O: it runs on a blocking thread
                    // with the tasks lock released (see
                    // `move_torrent_files_offloaded`).
                    let move_err = if self
                        .move_torrent_files_offloaded(&snap.info_hash, expected.clone())
                        .await
                    {
                        None
                    } else {
                        Some(format!(
                            "move did not update save_path (still {})",
                            snap.current_save_path.display(),
                        ))
                    };
                    match move_err {
                        None => action.status = ReconcileStatus::Moved,
                        Some(e) => {
                            action.status = ReconcileStatus::Error;
                            action.error = Some(e);
                        }
                    }
                }
            } else {
                // No files at either path.
                action.status = ReconcileStatus::Missing;
            }

            report.actions.push(action);
        }

        // The summary counters are a pure function of `actions`; derive them
        // once instead of tracking a parallel set of tallies.
        report.summarize();
        report
    }

    /// Merge new tracker URLs into an existing task. Returns the number
    /// of trackers that were actually new.
    fn merge_trackers_inner(&self, task: &mut DownloadTask, metadata: &TorrentMetadata) -> usize {
        merge_tracker_list(task, &metadata.all_trackers())
    }

    /// Merge a raw list of tracker URLs into an existing torrent.
    ///
    /// Returns `Some(added)` with the count of newly inserted tracker
    /// URLs (de-duplicated against the torrent's existing list), or
    /// `None` if no torrent with `info_hash` is registered.
    ///
    /// Empty / blank URLs in `urls` are silently ignored.
    pub async fn merge_tracker_urls(&self, info_hash: &str, urls: &[String]) -> Option<usize> {
        let mut tasks = self.tasks.write().await;
        let task = tasks.get_mut(info_hash)?;
        Some(merge_tracker_list(task, urls))
    }

    /// Enrich metadata for a torrent from a parsed `.torrent` file.
    ///
    /// Returns `true` if the metadata was actually updated (i.e. the
    /// existing metadata had no piece info and the new one does).
    pub async fn enrich_metadata(&self, info_hash: &str, new_meta: &TorrentMetadata) -> bool {
        let mut tasks = self.tasks.write().await;
        if let Some(task) = tasks.get_mut(info_hash) {
            let old = &task.torrent.metadata;
            if old.num_pieces == 0 && new_meta.num_pieces > 0 {
                // Keep identity fields from old metadata, take piece info from new
                let mut enriched = new_meta.clone();
                enriched.info_hash = old.info_hash.clone();
                // Preserve any name the user set
                if !old.name.is_empty() {
                    enriched.name = old.name.clone();
                }
                task.torrent.metadata = enriched;
                return true;
            }
        }
        false
    }

    /// Collect all seeding torrents as [`SeedEntry`] values for the engine.
    pub async fn seeding_entries(&self) -> Vec<SeedEntry> {
        let tasks = self.tasks.read().await;
        let mut out = Vec::new();
        for task in tasks.values() {
            if task.state != DownloadState::Seeding {
                continue;
            }
            let meta = &task.torrent.metadata;
            let bytes: [u8; 20] = match super::info_hash_to_bytes(&meta.info_hash) {
                Some(b) => b,
                None => continue,
            };
            out.push(SeedEntry {
                info_hash: meta.info_hash.clone(),
                info_hash_bytes: bytes,
                metadata: Arc::new(meta.clone()),
                save_path: task.torrent.save_path.clone(),
                trackers: task.torrent.trackers.clone(),
                total_size: meta.total_size,
                uploaded: Arc::new(RwLock::new(task.torrent.uploaded)),
                peer_count: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            });
        }
        out
    }

    /// Get our peer ID.
    pub fn peer_id(&self) -> [u8; 20] {
        self.peer_id
    }

    /// Get a clone of the config lock.
    pub fn config_arc(&self) -> Arc<RwLock<DownloadConfig>> {
        self.config.clone()
    }

    /// Get a clone of the event sender.
    pub fn event_sender(&self) -> broadcast::Sender<DownloadEvent> {
        self.event_tx.clone()
    }

    /// Get the final save path for a torrent (where it should end up
    /// after completion). Returns `final_save_path` if set, otherwise
    /// the torrent's current `save_path`.
    pub async fn get_final_save_path(&self, info_hash: &str) -> Option<PathBuf> {
        let tasks = self.tasks.read().await;
        tasks.get(info_hash).map(|t| {
            t.final_save_path
                .clone()
                .unwrap_or_else(|| t.torrent.save_path.clone())
        })
    }

    /// Get a reference to the tasks map (for the download engine).
    pub fn tasks_arc(&self) -> Arc<RwLock<HashMap<String, DownloadTask>>> {
        self.tasks.clone()
    }

    /// Snapshot every torrent's current state for persistence (e.g. on
    /// graceful shutdown), using the resolved final save path for each.
    pub async fn snapshot_all_states(&self) -> Vec<crate::config::TorrentState> {
        let tasks = self.tasks.read().await;
        tasks
            .values()
            .map(|t| {
                let save_path = t
                    .final_save_path
                    .clone()
                    .unwrap_or_else(|| t.torrent.save_path.clone());
                let completed = matches!(
                    t.torrent.status,
                    TorrentStatus::Completed
                        | TorrentStatus::Seeding
                        | TorrentStatus::AlreadyComplete
                );
                crate::config::TorrentState::from_managed(&t.torrent, save_path, completed)
            })
            .collect()
    }

    /// If a task has a `final_save_path` set (i.e. it was downloading
    /// to the incomplete directory), move the torrent's files to the
    /// final location and update the task's paths.
    ///
    /// Performs blocking filesystem work; callers on the async runtime that
    /// hold the tasks lock should use
    /// [`DownloadManager::maybe_move_completed_offloaded`] instead.
    pub(crate) fn maybe_move_completed(task: &mut DownloadTask) {
        let final_dest = match task.final_save_path.take() {
            Some(p) => p,
            None => return,
        };

        if task.torrent.save_path == final_dest {
            return;
        }

        let req = MoveRequest::from_task(task);
        if move_to_final_dest(&req, &final_dest) {
            task.torrent.save_path = final_dest;
        } else {
            // Put the final path back so we can retry later.
            task.final_save_path = Some(final_dest);
        }
    }

    /// Async counterpart of [`Self::maybe_move_completed`]: takes the pending
    /// final path under a short write lock, runs the (blocking) move on a
    /// blocking thread with no lock held, then re-acquires the lock only to
    /// record the outcome.
    pub(crate) async fn maybe_move_completed_offloaded(&self, info_hash: &str) {
        let (req, final_dest) = {
            let mut tasks = self.tasks.write().await;
            let Some(task) = tasks.get_mut(info_hash) else {
                return;
            };
            let Some(final_dest) = task.final_save_path.take() else {
                return;
            };
            if task.torrent.save_path == final_dest {
                return;
            }
            (MoveRequest::from_task(task), final_dest)
        };

        let req_for_move = req;
        let dest_for_move = final_dest.clone();
        let moved =
            tokio::task::spawn_blocking(move || move_to_final_dest(&req_for_move, &dest_for_move))
                .await
                .unwrap_or(false);

        if let Some(task) = self.tasks.write().await.get_mut(info_hash) {
            if moved {
                task.torrent.save_path = final_dest;
            } else {
                // Put the final path back so we can retry later.
                task.final_save_path = Some(final_dest);
            }
        }
    }
}

/// Everything the blocking move helpers need from a task, snapshotted so the
/// filesystem work can run on a blocking thread without holding the tasks lock.
#[derive(Debug, Clone)]
struct MoveRequest {
    /// User-facing torrent name — logging only.
    display_name: String,
    /// Metadata name: the on-disk directory/file name. Untrusted, so it is
    /// only ever joined through `safe_name_path` / `resolve_file_path`.
    name: String,
    is_single: bool,
    src: PathBuf,
    files: Vec<FileInfo>,
}

impl MoveRequest {
    fn from_task(task: &DownloadTask) -> Self {
        Self {
            display_name: task.torrent.name.clone(),
            name: task.torrent.metadata.name.clone(),
            is_single: task.torrent.metadata.is_single_file,
            src: task.torrent.save_path.clone(),
            files: task.torrent.metadata.files.clone(),
        }
    }

    /// Path of the first file entry, falling back to the torrent name for
    /// metadata-less (magnet) torrents.
    fn first_entry_path(&self) -> PathBuf {
        self.files
            .first()
            .map(|f| f.path.clone())
            .unwrap_or_else(|| PathBuf::from(&self.name))
    }
}

/// Blocking half of `DownloadManager::move_torrent_files`: move the torrent's
/// data from `req.src` to `dest`.
///
/// Returns `true` when the torrent's `save_path` should now be `dest`.
fn move_torrent_data(req: &MoveRequest, dest: &Path) -> bool {
    if let Err(e) = std::fs::create_dir_all(dest) {
        tracing::error!(
            "Failed to create destination directory {}: {}",
            dest.display(),
            e
        );
        return false;
    }

    let safe_name = safe_name_path(&req.name);

    let from = if req.is_single {
        super::resolve_file_path(&req.src, &req.name, &req.first_entry_path(), true)
    } else {
        req.src.join(&safe_name)
    };

    if !from.exists() {
        tracing::warn!(
            "Cannot move torrent {}: source {} does not exist, updating path only",
            req.name,
            from.display()
        );
        return true;
    }

    let to = if req.is_single {
        super::resolve_file_path(dest, &req.name, &req.first_entry_path(), true)
    } else {
        dest.join(&safe_name)
    };

    if let Some(parent) = to.parent() {
        let _ = std::fs::create_dir_all(parent);
    }

    if let Err(e) = std::fs::rename(&from, &to) {
        tracing::warn!(
            "rename failed ({} → {}), trying copy: {}",
            from.display(),
            to.display(),
            e
        );
        let copied = if from.is_dir() {
            copy_dir_recursive(&from, &to).map(|_| {
                let _ = std::fs::remove_dir_all(&from);
            })
        } else {
            std::fs::copy(&from, &to).map(|_| {
                let _ = std::fs::remove_file(&from);
            })
        };
        if let Err(e2) = copied {
            tracing::error!(
                "Failed to move {} → {}: {}",
                from.display(),
                to.display(),
                e2
            );
            return false;
        }
    }

    tracing::info!(
        "Moved torrent {} from {} → {}",
        req.display_name,
        req.src.display(),
        dest.display()
    );
    true
}

/// Blocking half of `DownloadManager::maybe_move_completed`: move a finished
/// torrent's data out of the incomplete directory into `final_dest`.
///
/// Returns `true` when the move succeeded and `save_path` should now be
/// `final_dest`.
fn move_to_final_dest(req: &MoveRequest, final_dest: &Path) -> bool {
    if let Err(e) = std::fs::create_dir_all(final_dest) {
        tracing::error!(
            "Failed to create final directory {}: {}",
            final_dest.display(),
            e
        );
        return false;
    }

    // The torrent name is untrusted; join it the same way the download path
    // did (see `safe_name_path`).
    let safe_name = safe_name_path(&req.name);
    let from = req.src.join(&safe_name);
    let to = final_dest.join(&safe_name);

    if !from.exists() {
        // Might be a single-file torrent without a subdirectory.
        // In that case move the individual files.
        let mut all_ok = true;
        for file_info in &req.files {
            let src_file =
                super::resolve_file_path(&req.src, &req.name, &file_info.path, req.is_single);
            let dst_file =
                super::resolve_file_path(final_dest, &req.name, &file_info.path, req.is_single);
            if !src_file.exists() {
                continue;
            }
            if let Some(parent) = dst_file.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Err(e) = std::fs::rename(&src_file, &dst_file) {
                tracing::warn!(
                    "rename failed ({} → {}), trying copy: {}",
                    src_file.display(),
                    dst_file.display(),
                    e
                );
                match std::fs::copy(&src_file, &dst_file) {
                    Ok(_) => {
                        let _ = std::fs::remove_file(&src_file);
                    }
                    Err(e2) => {
                        tracing::error!(
                            "Failed to move file {} → {}: {}",
                            src_file.display(),
                            dst_file.display(),
                            e2
                        );
                        all_ok = false;
                    }
                }
            }
        }
        if all_ok {
            tracing::info!(
                "Moved torrent {} from incomplete → {}",
                req.display_name,
                final_dest.display()
            );
        }
        return all_ok;
    }

    // Try rename first (fast, same filesystem), fall back to copy.
    if let Err(e) = std::fs::rename(&from, &to) {
        tracing::warn!(
            "rename failed ({} → {}), trying recursive copy: {}",
            from.display(),
            to.display(),
            e
        );
        match copy_dir_recursive(&from, &to) {
            Ok(_) => {
                let _ = std::fs::remove_dir_all(&from);
                tracing::info!(
                    "Copied+removed torrent {} from incomplete → {}",
                    req.display_name,
                    final_dest.display()
                );
                true
            }
            Err(e2) => {
                tracing::error!(
                    "Failed to copy torrent {} → {}: {}",
                    from.display(),
                    to.display(),
                    e2
                );
                false
            }
        }
    } else {
        tracing::info!(
            "Moved torrent {} from incomplete → {}",
            req.display_name,
            final_dest.display()
        );
        true
    }
}


/// Recursively copy a directory tree.
fn copy_dir_recursive(src: &std::path::Path, dst: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        let dest = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_recursive(&entry.path(), &dest)?;
        } else {
            std::fs::copy(entry.path(), &dest)?;
        }
    }
    Ok(())
}

/// One row in a save-path reconcile sweep.
#[derive(Debug, Clone, Serialize)]
pub struct ReconcileAction {
    pub info_hash: String,
    pub name: String,
    pub category: Option<String>,
    pub current: PathBuf,
    pub expected: PathBuf,
    pub status: ReconcileStatus,
    pub error: Option<String>,
}

/// Outcome of inspecting one completed torrent during a reconcile sweep.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ReconcileStatus {
    /// Files are at the expected path; nothing to do.
    AlreadyCorrect,
    /// Files were moved from current → expected (non-dry-run).
    Moved,
    /// Files would be moved (dry-run preview).
    WouldMove,
    /// Files were already at expected path; just updated the task's
    /// save_path metadata to match (non-dry-run).
    MetadataCorrected,
    /// Same as above, but reported by a dry-run.
    WouldCorrectMetadata,
    /// Files exist at neither path; no action possible.
    Missing,
    /// Move attempt failed; see `error`.
    Error,
}

/// Aggregate result of a save-path reconcile sweep.
#[derive(Debug, Clone, Serialize, Default)]
pub struct ReconcileReport {
    pub dry_run: bool,
    pub total_completed: usize,
    pub already_correct: usize,
    pub moved: usize,
    pub would_move: usize,
    pub metadata_corrected: usize,
    pub would_correct_metadata: usize,
    pub missing: usize,
    pub errors: usize,
    pub actions: Vec<ReconcileAction>,
}

impl ReconcileReport {
    /// Recompute every summary counter from `actions`.
    fn summarize(&mut self) {
        let count = |status: ReconcileStatus| {
            self.actions.iter().filter(|a| a.status == status).count()
        };
        let already_correct = count(ReconcileStatus::AlreadyCorrect);
        let moved = count(ReconcileStatus::Moved);
        let would_move = count(ReconcileStatus::WouldMove);
        let metadata_corrected = count(ReconcileStatus::MetadataCorrected);
        let would_correct_metadata = count(ReconcileStatus::WouldCorrectMetadata);
        let missing = count(ReconcileStatus::Missing);
        let errors = count(ReconcileStatus::Error);

        self.total_completed = self.actions.len();
        self.already_correct = already_correct;
        self.moved = moved;
        self.would_move = would_move;
        self.metadata_corrected = metadata_corrected;
        self.would_correct_metadata = would_correct_metadata;
        self.missing = missing;
        self.errors = errors;
    }
}

#[derive(Debug, Clone)]
struct ReconcileSnapshot {
    info_hash: String,
    name: String,
    category: Option<String>,
    current_save_path: PathBuf,
}

/// Merge `urls` into a task's tracker list, keeping the metadata announce
/// data in sync so piece verification / seeding use the expanded set.
///
/// Blank URLs are ignored and duplicates are skipped. Returns the number of
/// trackers that were actually new.
fn merge_tracker_list(task: &mut DownloadTask, urls: &[String]) -> usize {
    let mut added = 0usize;
    for url in urls {
        let url = url.trim();
        if url.is_empty() || task.torrent.trackers.iter().any(|t| t == url) {
            continue;
        }
        task.torrent.trackers.push(url.to_string());
        added += 1;
    }

    if added > 0 {
        for url in urls {
            let url = url.trim();
            if url.is_empty() {
                continue;
            }
            if task.torrent.metadata.announce.is_none() {
                task.torrent.metadata.announce = Some(url.to_string());
            }
            let dominated = task
                .torrent
                .metadata
                .announce_list
                .iter()
                .any(|tier| tier.iter().any(|t| t == url));
            if !dominated {
                task.torrent
                    .metadata
                    .announce_list
                    .push(vec![url.to_string()]);
            }
        }
    }

    added
}

/// What `DownloadManager::restore_torrent` had to do to a persisted record.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RestoreOutcome {
    /// The record claimed completion (progress/`completed_at`/`downloaded`)
    /// for a torrent that has no piece metadata — an artefact of an older
    /// build. The in-memory copy was corrected and the database row should be
    /// rewritten so the correction survives the next restart.
    pub normalized_bogus_completion: bool,
}

/// Park a task in the BEP 9 metadata-fetch pipeline.
///
/// `DownloadState::Queued` is the only state the download engine's metadata
/// promotion step polls; `TorrentStatus::FetchingMetadata` is what the UI
/// shows. Setting `DownloadState::FetchingMetadata` here instead would strand
/// the task: no step of the orchestration loop looks at that state unless a
/// fetcher for it is already registered, which is never true after a restart.
///
/// A task already mid-fetch is left alone — re-queueing it makes the engine
/// tear down the live fetcher and emit a failure the user never had.
pub(crate) fn requeue_for_metadata_fetch(torrent: &mut ManagedTorrent, state: &mut DownloadState) {
    if *state == DownloadState::FetchingMetadata {
        return;
    }
    *state = DownloadState::Queued;
    torrent.status = TorrentStatus::FetchingMetadata;
}

/// Sanitize an untrusted torrent `name` into a safe relative path, falling
/// back to `_` when nothing survives sanitization.
///
/// Mirrors what `resolve_file_path` does with the name so that every place
/// that joins a torrent name onto a save path agrees on the resulting
/// location — and so a crafted name (`../..`, `/etc`) can never escape it.
fn safe_name_path(name: &str) -> PathBuf {
    let safe = super::sanitize_relative_path(Path::new(name));
    if safe.as_os_str().is_empty() {
        PathBuf::from("_")
    } else {
        safe
    }
}

/// True iff the torrent's data is present at `save_path` — either as
/// a `save_path/name` directory (multi-file) or as a `save_path/name`
/// file (single-file).  Conservative: empty in-memory file lists
/// (bulk-restored torrents) can't drive `FileChecker`, so we use the
/// same name-based fallback that `recheck` uses for that case.
fn files_present_at(save_path: &Path, name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    // Sanitize the (attacker-controlled) name so this presence check looks in
    // the same place the data was actually written, matching the write path.
    let safe = super::sanitize_relative_path(Path::new(name));
    if safe.as_os_str().is_empty() {
        return false;
    }
    let candidate = save_path.join(safe);
    candidate.is_dir() || candidate.is_file()
}

/// Result of a full piece-hash verification
#[derive(Debug, Clone, Serialize)]
pub struct VerifyResult {
    pub info_hash: String,
    pub valid_pieces: usize,
    pub total_pieces: usize,
    pub all_valid: bool,
    pub progress: f64,
    pub verified_bytes: u64,
    pub total_bytes: u64,
    /// Indices of pieces whose SHA1 didn't match the expected hash.
    pub invalid_pieces: Vec<usize>,
    /// Indices of pieces that couldn't be read (missing file, I/O error,
    /// or the piece spans a missing file).
    pub read_error_pieces: Vec<usize>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::download::DownloadConfig;
    use crate::torrent::{FileInfo, FilePriority, TorrentMetadata, TorrentStatus};
    use std::sync::Arc;

    /// Build a minimal single-file torrent for exercising the manager.
    fn test_metadata(info_hash: &str) -> TorrentMetadata {
        TorrentMetadata {
            info_hash: info_hash.to_string(),
            name: "Test Torrent".to_string(),
            total_size: 4096,
            piece_length: 4096,
            num_pieces: 1,
            piece_hashes: Arc::new(vec![[0u8; 20]]),
            files: vec![FileInfo {
                path: PathBuf::from("file.bin"),
                size: 4096,
                start_piece: 0,
                end_piece: 0,
                start_offset: 0,
                priority: FilePriority::Normal,
            }],
            is_single_file: true,
            announce: None,
            announce_list: vec![],
            comment: None,
            created_by: None,
            creation_date: None,
            is_private: false,
        }
    }

    /// A magnet before its BEP 9 metadata arrives: no files, no pieces.
    fn magnet_metadata(info_hash: &str) -> TorrentMetadata {
        TorrentMetadata {
            name: "Magnet Torrent".to_string(),
            total_size: 0,
            piece_length: 0,
            num_pieces: 0,
            piece_hashes: Arc::new(vec![]),
            files: vec![],
            is_single_file: false,
            ..test_metadata(info_hash)
        }
    }

    /// A persisted record for a magnet, as older builds wrote it: no piece
    /// metadata, but stamped complete because an empty file list used to
    /// scan as `Complete`.
    fn bogus_complete_magnet_state(info_hash: &str, save_path: &std::path::Path) -> TorrentState {
        TorrentState {
            info_hash: info_hash.to_string(),
            name: "Magnet Torrent".to_string(),
            save_path: save_path.to_path_buf(),
            torrent_file: None,
            added_at: 1_700_000_000,
            completed: true,
            downloaded: 0,
            uploaded: 0,
            category: None,
            tags: vec![],
            metadata: Some(magnet_metadata(info_hash)),
            trackers: vec!["udp://tracker.example:6969/announce".to_string()],
            status: Some("Already Complete".to_string()),
            progress: Some(1.0),
            completed_at: Some(1_700_000_500),
            sequential: false,
            first_last_first: false,
        }
    }

    #[tokio::test]
    async fn magnet_added_with_an_incomplete_dir_downloads_into_it() {
        // The add path's incomplete-dir branch is only reachable for a
        // torrent that is NOT already complete — which a magnet became only
        // after the scan stopped calling an empty file list "Complete". A
        // manager with no incomplete_path (the old test setup) exercises
        // neither branch.
        let root = tempfile::tempdir().unwrap();
        let library = root.path().join("library");
        let incomplete = root.path().join("incomplete");
        std::fs::create_dir_all(&library).unwrap();
        std::fs::create_dir_all(&incomplete).unwrap();

        let mgr = DownloadManager::new(DownloadConfig::default());
        mgr.set_incomplete_path(Some(incomplete.clone())).await;
        mgr.add_torrent(
            magnet_metadata("ab01"),
            library.clone(),
            "test".into(),
            None,
        )
        .await
        .unwrap();

        let tasks = mgr.tasks.read().await;
        let task = tasks.get("ab01").unwrap();
        assert_eq!(task.torrent.save_path, incomplete, "must download into the incomplete dir");
        assert_eq!(
            task.final_save_path.as_ref(),
            Some(&library),
            "the library path must be remembered as the move destination",
        );
        assert_eq!(task.state, DownloadState::Queued);
        assert_ne!(task.torrent.status, TorrentStatus::Seeding);
    }

    #[tokio::test]
    async fn restoring_a_bogus_complete_magnet_normalises_and_requeues_it() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = DownloadManager::new(DownloadConfig::default());
        let state = bogus_complete_magnet_state("ba01", dir.path());

        let outcome = mgr.restore_torrent(&state).await.unwrap();
        assert!(
            outcome.normalized_bogus_completion,
            "the caller must be told to rewrite the corrupt row",
        );

        let tasks = mgr.tasks.read().await;
        let task = tasks.get("ba01").unwrap();
        // `Queued` is the only state the metadata fetcher polls; the display
        // status is what the UI shows.
        assert_eq!(task.state, DownloadState::Queued);
        assert_eq!(task.torrent.status, TorrentStatus::FetchingMetadata);
        assert_eq!(task.torrent.progress, 0.0);
        assert_eq!(task.torrent.downloaded, 0);
        assert!(task.torrent.completed_at.is_none());
    }

    #[tokio::test]
    async fn restoring_a_magnet_does_not_promote_it_from_an_on_disk_directory() {
        // The restore probe marks a torrent complete when a directory
        // matching its name exists. For a metadata-less magnet that probe is
        // meaningless — and it used to undo the requeue on every restart.
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("Magnet Torrent")).unwrap();

        let mgr = DownloadManager::new(DownloadConfig::default());
        let mut state = bogus_complete_magnet_state("ca01", root.path());
        state.status = Some("Queued".to_string());
        state.completed = false;
        state.progress = Some(0.0);
        state.completed_at = None;

        mgr.restore_torrent(&state).await.unwrap();

        let tasks = mgr.tasks.read().await;
        let task = tasks.get("ca01").unwrap();
        assert_eq!(task.state, DownloadState::Queued);
        assert_eq!(task.torrent.status, TorrentStatus::FetchingMetadata);
        assert_ne!(task.torrent.status, TorrentStatus::Seeding);
    }

    #[tokio::test]
    async fn restoring_preserves_deliberately_terminal_states() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = DownloadManager::new(DownloadConfig::default());

        // Error: where the previous build parked every magnet it gave up on.
        // Resurrecting that whole backlog on upgrade would flood the fetch
        // pipeline on the first tick after a restart.
        let mut errored = bogus_complete_magnet_state("da01", dir.path());
        errored.status = Some("Error".to_string());
        errored.completed = false;
        errored.progress = Some(0.0);
        errored.completed_at = None;
        mgr.restore_torrent(&errored).await.unwrap();

        // Paused: an explicit user choice.
        let mut paused = bogus_complete_magnet_state("db01", dir.path());
        paused.status = Some("Paused".to_string());
        paused.completed = false;
        paused.progress = Some(0.0);
        paused.completed_at = None;
        mgr.restore_torrent(&paused).await.unwrap();

        let tasks = mgr.tasks.read().await;
        assert_eq!(tasks.get("da01").unwrap().state, DownloadState::Error);
        assert_eq!(tasks.get("db01").unwrap().state, DownloadState::Paused);
    }

    #[tokio::test]
    async fn starting_a_magnet_mid_fetch_leaves_the_live_fetcher_alone() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = DownloadManager::new(DownloadConfig::default());
        mgr.add_torrent(magnet_metadata("ea01"), dir.path().to_path_buf(), "test".into(), None)
            .await
            .unwrap();

        // Simulate the engine having promoted it and spawned a fetcher.
        {
            let mut tasks = mgr.tasks.write().await;
            let task = tasks.get_mut("ea01").unwrap();
            task.state = DownloadState::FetchingMetadata;
            task.torrent.status = TorrentStatus::FetchingMetadata;
        }

        mgr.start("ea01").await.unwrap();

        // Resetting to Queued here would make the engine's cleanup step tear
        // the fetcher down and emit a failure the user never had.
        let tasks = mgr.tasks.read().await;
        assert_eq!(
            tasks.get("ea01").unwrap().state,
            DownloadState::FetchingMetadata,
        );
    }

    #[tokio::test]
    async fn rechecking_a_magnet_requeues_it_instead_of_marking_it_complete() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = DownloadManager::new(DownloadConfig::default());
        mgr.add_torrent(magnet_metadata("fa01"), dir.path().to_path_buf(), "test".into(), None)
            .await
            .unwrap();

        mgr.recheck("fa01").await.unwrap();

        let tasks = mgr.tasks.read().await;
        let task = tasks.get("fa01").unwrap();
        assert_ne!(task.torrent.status, TorrentStatus::Seeding, "one Recheck click must not fake completion");
        assert_eq!(task.torrent.status, TorrentStatus::FetchingMetadata);
        assert_eq!(task.state, DownloadState::Queued);
        assert_eq!(task.torrent.progress, 0.0);
    }

    /// A two-file torrent with one file on disk: the recheck scan reports
    /// `Partial`.
    fn partial_metadata(info_hash: &str) -> TorrentMetadata {
        TorrentMetadata {
            name: "Partial Torrent".to_string(),
            total_size: 8192,
            piece_length: 4096,
            num_pieces: 2,
            files: vec![
                FileInfo {
                    path: PathBuf::from("a.bin"),
                    size: 4096,
                    start_piece: 0,
                    end_piece: 0,
                    start_offset: 0,
                    priority: FilePriority::Normal,
                },
                FileInfo {
                    path: PathBuf::from("b.bin"),
                    size: 4096,
                    start_piece: 1,
                    end_piece: 1,
                    start_offset: 4096,
                    priority: FilePriority::Normal,
                },
            ],
            is_single_file: false,
            ..test_metadata(info_hash)
        }
    }

    /// Stage a partial download on disk: `a.bin` complete, `b.bin` absent.
    fn stage_partial_download(dir: &std::path::Path) {
        let torrent_dir = dir.join("Partial Torrent");
        std::fs::create_dir_all(&torrent_dir).unwrap();
        std::fs::write(torrent_dir.join("a.bin"), vec![0xabu8; 4096]).unwrap();
    }

    /// A many-file torrent: its scan takes milliseconds, wide enough to
    /// interleave test actions mid-scan deterministically (modulo a loud
    /// failure if the scan ever outruns setup).
    fn many_files_metadata(info_hash: &str, n: usize) -> TorrentMetadata {
        let files = (0..n)
            .map(|i| FileInfo {
                path: PathBuf::from(format!("{i:05}.bin")),
                size: 4096,
                start_piece: i,
                end_piece: i,
                start_offset: (i as u64) * 4096,
                priority: FilePriority::Normal,
            })
            .collect();
        TorrentMetadata {
            name: "Many Files".to_string(),
            total_size: (n as u64) * 4096,
            piece_length: 4096,
            num_pieces: n,
            files,
            is_single_file: false,
            ..test_metadata(info_hash)
        }
    }

    fn stage_many_files(dir: &std::path::Path, n: usize) {
        let torrent_dir = dir.join("Many Files");
        std::fs::create_dir_all(&torrent_dir).unwrap();
        for i in 0..n {
            std::fs::write(torrent_dir.join(format!("{i:05}.bin")), vec![0xabu8; 4096])
                .unwrap();
        }
    }

    #[tokio::test]
    async fn rechecking_an_active_torrent_bounces_it_back_to_downloading() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = DownloadManager::new(DownloadConfig::default());
        mgr.add_torrent(
            partial_metadata("ac71"),
            dir.path().to_path_buf(),
            "test".into(),
            None,
        )
        .await
        .unwrap();
        stage_partial_download(dir.path());

        // Simulate the engine running a live session for it.
        {
            let mut tasks = mgr.tasks.write().await;
            let task = tasks.get_mut("ac71").unwrap();
            task.state = DownloadState::Downloading;
            task.torrent.status = TorrentStatus::Downloading;
        }

        mgr.recheck("ac71").await.unwrap();

        let tasks = mgr.tasks.read().await;
        let task = tasks.get("ac71").unwrap();
        assert_eq!(task.state, DownloadState::Downloading);
        assert_eq!(task.torrent.status, TorrentStatus::Downloading);
        assert_eq!(task.torrent.progress, 0.5);
        assert_eq!(task.torrent.downloaded, 4096);
        // The epoch bump is what evicts the stale engine session: without
        // it the loop would keep the old bitfield and the bounce would be
        // a state-label no-op.
        assert_eq!(task.session_epoch, 1);
    }

    #[tokio::test]
    async fn rechecking_an_inactive_torrent_stays_queued() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = DownloadManager::new(DownloadConfig::default());
        mgr.add_torrent(
            partial_metadata("ac72"),
            dir.path().to_path_buf(),
            "test".into(),
            None,
        )
        .await
        .unwrap();
        stage_partial_download(dir.path());

        // No live session: nothing to bounce, so the historical
        // park-in-Queued behaviour must be preserved.
        {
            let mut tasks = mgr.tasks.write().await;
            let task = tasks.get_mut("ac72").unwrap();
            task.state = DownloadState::Queued;
            task.torrent.status = TorrentStatus::Queued;
        }

        mgr.recheck("ac72").await.unwrap();

        let tasks = mgr.tasks.read().await;
        let task = tasks.get("ac72").unwrap();
        assert_eq!(task.state, DownloadState::Queued);
        assert_eq!(task.torrent.status, TorrentStatus::Queued);
        assert_eq!(task.torrent.progress, 0.5);
        assert_eq!(task.torrent.downloaded, 4096);
        assert_eq!(task.session_epoch, 0);
    }

    #[tokio::test]
    async fn rechecking_a_paused_torrent_preserves_the_pause() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = DownloadManager::new(DownloadConfig::default());
        mgr.add_torrent(
            partial_metadata("ac74"),
            dir.path().to_path_buf(),
            "test".into(),
            None,
        )
        .await
        .unwrap();
        stage_partial_download(dir.path());

        // The user paused mid-scan (or before it): recheck must update
        // the counters from disk but never resurrect the download.
        {
            let mut tasks = mgr.tasks.write().await;
            let task = tasks.get_mut("ac74").unwrap();
            task.state = DownloadState::Paused;
            task.torrent.status = TorrentStatus::Paused;
        }

        mgr.recheck("ac74").await.unwrap();

        let tasks = mgr.tasks.read().await;
        let task = tasks.get("ac74").unwrap();
        assert_eq!(task.state, DownloadState::Paused);
        assert_eq!(task.torrent.status, TorrentStatus::Paused);
        assert_eq!(task.torrent.progress, 0.5);
        assert_eq!(task.torrent.downloaded, 4096);
        assert_eq!(task.session_epoch, 0);
    }

    #[tokio::test]
    async fn rechecking_an_active_torrent_with_missing_files_bounces_it() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = DownloadManager::new(DownloadConfig::default());
        mgr.add_torrent(
            partial_metadata("ac75"),
            dir.path().to_path_buf(),
            "test".into(),
            None,
        )
        .await
        .unwrap();
        // No files staged: the save dir is empty (wiped mid-download).

        {
            let mut tasks = mgr.tasks.write().await;
            let task = tasks.get_mut("ac75").unwrap();
            task.state = DownloadState::Downloading;
            task.torrent.status = TorrentStatus::Downloading;
        }

        mgr.recheck("ac75").await.unwrap();

        // Same stranding rule as Partial: an active torrent must not
        // park in Queued. The fresh session re-verifies, finds nothing,
        // and refetches from peers.
        let tasks = mgr.tasks.read().await;
        let task = tasks.get("ac75").unwrap();
        assert_eq!(task.state, DownloadState::Downloading);
        assert_eq!(task.torrent.status, TorrentStatus::Downloading);
        assert_eq!(task.torrent.progress, 0.0);
        assert_eq!(task.torrent.downloaded, 0);
        assert_eq!(task.session_epoch, 1);
    }

    #[tokio::test]
    async fn rechecking_an_inactive_torrent_with_missing_files_stays_queued() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = DownloadManager::new(DownloadConfig::default());
        mgr.add_torrent(
            partial_metadata("ac76"),
            dir.path().to_path_buf(),
            "test".into(),
            None,
        )
        .await
        .unwrap();

        {
            let mut tasks = mgr.tasks.write().await;
            let task = tasks.get_mut("ac76").unwrap();
            task.state = DownloadState::Queued;
            task.torrent.status = TorrentStatus::Queued;
        }

        mgr.recheck("ac76").await.unwrap();

        let tasks = mgr.tasks.read().await;
        let task = tasks.get("ac76").unwrap();
        assert_eq!(task.state, DownloadState::Queued);
        assert_eq!(task.torrent.status, TorrentStatus::Queued);
        assert_eq!(task.torrent.progress, 0.0);
        assert_eq!(task.torrent.downloaded, 0);
        assert_eq!(task.session_epoch, 0);
    }

    #[tokio::test]
    async fn rechecking_a_paused_torrent_with_complete_files_preserves_the_pause() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = DownloadManager::new(DownloadConfig::default());
        mgr.add_torrent(
            partial_metadata("ac77"),
            dir.path().to_path_buf(),
            "test".into(),
            None,
        )
        .await
        .unwrap();
        stage_partial_download(dir.path());
        std::fs::write(
            dir.path().join("Partial Torrent").join("b.bin"),
            vec![0xcdu8; 4096],
        )
        .unwrap();

        {
            let mut tasks = mgr.tasks.write().await;
            let task = tasks.get_mut("ac77").unwrap();
            task.state = DownloadState::Paused;
            task.torrent.status = TorrentStatus::Paused;
        }

        mgr.recheck("ac77").await.unwrap();

        // Counters honestly report the complete data; the explicit stop
        // stands — no Seeding flip (which would resurrect as seeding on
        // restart), no AlreadyComplete stamp, no session bounce.
        let tasks = mgr.tasks.read().await;
        let task = tasks.get("ac77").unwrap();
        assert_eq!(task.state, DownloadState::Paused);
        assert_eq!(task.torrent.status, TorrentStatus::Paused);
        assert_eq!(task.torrent.progress, 1.0);
        assert_eq!(task.torrent.downloaded, 8192);
        assert_eq!(task.session_epoch, 0);
    }

    #[tokio::test]
    async fn rechecking_a_paused_torrent_with_stripped_file_list_preserves_the_pause() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = DownloadManager::new(DownloadConfig::default());
        // Bulk-restore shape: piece metadata known, file list stripped.
        let mut meta = partial_metadata("ac78");
        meta.files = vec![];
        mgr.add_torrent(meta, dir.path().to_path_buf(), "test".into(), None)
            .await
            .unwrap();
        std::fs::create_dir_all(dir.path().join("Partial Torrent")).unwrap();

        {
            let mut tasks = mgr.tasks.write().await;
            let task = tasks.get_mut("ac78").unwrap();
            task.state = DownloadState::Paused;
            task.torrent.status = TorrentStatus::Paused;
        }

        mgr.recheck("ac78").await.unwrap();

        let tasks = mgr.tasks.read().await;
        let task = tasks.get("ac78").unwrap();
        assert_eq!(task.state, DownloadState::Paused);
        assert_eq!(task.torrent.status, TorrentStatus::Paused);
        assert_eq!(task.torrent.progress, 1.0);
        assert_eq!(task.session_epoch, 0);
    }

    #[tokio::test]
    async fn rechecking_a_stripped_torrent_with_nothing_on_disk_stays_queued() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = DownloadManager::new(DownloadConfig::default());
        // Stripped file list and no content dir: the Unknown else-branch.
        let mut meta = partial_metadata("ac79");
        meta.files = vec![];
        mgr.add_torrent(meta, dir.path().to_path_buf(), "test".into(), None)
            .await
            .unwrap();

        {
            let mut tasks = mgr.tasks.write().await;
            let task = tasks.get_mut("ac79").unwrap();
            task.state = DownloadState::Queued;
            task.torrent.status = TorrentStatus::Queued;
        }

        mgr.recheck("ac79").await.unwrap();

        // Zeroed counters, parked — and crucially not flipped to Seeding
        // (the corruption the restore path exists to prevent).
        let tasks = mgr.tasks.read().await;
        let task = tasks.get("ac79").unwrap();
        assert_eq!(task.state, DownloadState::Queued);
        assert_eq!(task.torrent.status, TorrentStatus::Queued);
        assert_eq!(task.torrent.progress, 0.0);
        assert_eq!(task.torrent.downloaded, 0);
        assert_eq!(task.session_epoch, 0);
    }

    #[tokio::test]
    async fn rechecking_a_stripped_torrent_with_nothing_on_disk_preserves_pause() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = DownloadManager::new(DownloadConfig::default());
        let mut meta = partial_metadata("ac7a");
        meta.files = vec![];
        mgr.add_torrent(meta, dir.path().to_path_buf(), "test".into(), None)
            .await
            .unwrap();

        {
            let mut tasks = mgr.tasks.write().await;
            let task = tasks.get_mut("ac7a").unwrap();
            task.state = DownloadState::Paused;
            task.torrent.status = TorrentStatus::Paused;
        }

        mgr.recheck("ac7a").await.unwrap();

        let tasks = mgr.tasks.read().await;
        let task = tasks.get("ac7a").unwrap();
        assert_eq!(task.state, DownloadState::Paused);
        assert_eq!(task.torrent.status, TorrentStatus::Paused);
        assert_eq!(task.torrent.progress, 0.0);
        assert_eq!(task.session_epoch, 0);
    }

    #[tokio::test]
    async fn rechecking_a_paused_magnet_preserves_the_pause() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = DownloadManager::new(DownloadConfig::default());
        mgr.add_torrent(magnet_metadata("ac7b"), dir.path().to_path_buf(), "test".into(), None)
            .await
            .unwrap();

        {
            let mut tasks = mgr.tasks.write().await;
            let task = tasks.get_mut("ac7b").unwrap();
            task.state = DownloadState::Paused;
            task.torrent.status = TorrentStatus::Paused;
        }

        mgr.recheck("ac7b").await.unwrap();

        // No requeue into the metadata fetch pipeline: an explicit stop
        // stays stopped.
        let tasks = mgr.tasks.read().await;
        let task = tasks.get("ac7b").unwrap();
        assert_eq!(task.state, DownloadState::Paused);
        assert_eq!(task.torrent.status, TorrentStatus::Paused);
        assert_ne!(task.torrent.status, TorrentStatus::FetchingMetadata);
        assert_ne!(task.torrent.status, TorrentStatus::Seeding);
        assert_eq!(task.session_epoch, 0);
    }

    #[tokio::test]
    async fn rechecking_a_live_torrent_with_stripped_file_list_seeds() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = DownloadManager::new(DownloadConfig::default());
        let mut meta = partial_metadata("ac7c");
        meta.files = vec![];
        mgr.add_torrent(meta, dir.path().to_path_buf(), "test".into(), None)
            .await
            .unwrap();
        std::fs::create_dir_all(dir.path().join("Partial Torrent")).unwrap();

        {
            let mut tasks = mgr.tasks.write().await;
            let task = tasks.get_mut("ac7c").unwrap();
            task.state = DownloadState::Downloading;
            task.torrent.status = TorrentStatus::Downloading;
        }

        mgr.recheck("ac7c").await.unwrap();

        // Content dir present with a known-good file list absent: the only
        // evidence available says complete. No session bounce needed —
        // the loop stops sessions for anything not Downloading.
        let tasks = mgr.tasks.read().await;
        let task = tasks.get("ac7c").unwrap();
        assert_eq!(task.state, DownloadState::Seeding);
        assert_eq!(task.torrent.status, TorrentStatus::Seeding);
        assert_eq!(task.torrent.progress, 1.0);
        assert_eq!(task.session_epoch, 0);
    }

    #[tokio::test]
    async fn restoring_a_paused_complete_torrent_preserves_the_pause() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = DownloadManager::new(DownloadConfig::default());
        // Finished, then paused, files sitting at the final path: without
        // the restore-probe guard this resurrects as Seeding on restart.
        std::fs::create_dir_all(dir.path().join("Partial Torrent")).unwrap();
        let state = TorrentState {
            info_hash: "pa01".to_string(),
            name: "Partial Torrent".to_string(),
            save_path: dir.path().to_path_buf(),
            torrent_file: None,
            added_at: 1_700_000_000,
            completed: true,
            downloaded: 8192,
            uploaded: 0,
            category: None,
            tags: vec![],
            metadata: Some(partial_metadata("pa01")),
            trackers: vec![],
            status: Some("Paused".to_string()),
            progress: Some(1.0),
            completed_at: Some(1_700_000_500),
            sequential: false,
            first_last_first: false,
        };

        mgr.restore_torrent(&state).await.unwrap();

        let tasks = mgr.tasks.read().await;
        let task = tasks.get("pa01").unwrap();
        assert_eq!(task.state, DownloadState::Paused);
        assert_eq!(task.torrent.status, TorrentStatus::Paused);
    }

    #[tokio::test]
    async fn rechecking_a_finished_active_torrent_still_seeds() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = DownloadManager::new(DownloadConfig::default());
        mgr.add_torrent(
            partial_metadata("ac73"),
            dir.path().to_path_buf(),
            "test".into(),
            None,
        )
        .await
        .unwrap();
        stage_partial_download(dir.path());
        std::fs::write(
            dir.path().join("Partial Torrent").join("b.bin"),
            vec![0xcdu8; 4096],
        )
        .unwrap();

        {
            let mut tasks = mgr.tasks.write().await;
            let task = tasks.get_mut("ac73").unwrap();
            task.state = DownloadState::Downloading;
            task.torrent.status = TorrentStatus::Downloading;
        }

        mgr.recheck("ac73").await.unwrap();

        // Complete needs no session bounce: the orchestration loop stops
        // sessions for anything not Downloading on its next tick.
        let tasks = mgr.tasks.read().await;
        let task = tasks.get("ac73").unwrap();
        assert_eq!(task.state, DownloadState::Seeding);
        assert_eq!(task.torrent.status, TorrentStatus::Seeding);
        assert_eq!(task.torrent.progress, 1.0);
        assert_eq!(task.torrent.downloaded, 8192);
        assert_eq!(task.session_epoch, 0);
    }

    #[tokio::test]
    async fn park_or_bounce_incomplete_matrix() {
        // Deterministic proxy for mid-scan interleavings (which would need
        // timing injection): drive the pure apply-branch guard directly on
        // every cell.
        let dir = tempfile::tempdir().unwrap();
        let mgr = DownloadManager::new(DownloadConfig::default());
        mgr.add_torrent(
            partial_metadata("bx01"),
            dir.path().to_path_buf(),
            "test".into(),
            None,
        )
        .await
        .unwrap();

        // intervened ∧ back on Downloading (pause→resume inside one scan
        // window): still bump, so the engine re-verifies.
        {
            let mut tasks = mgr.tasks.write().await;
            let task = tasks.get_mut("bx01").unwrap();
            task.state = DownloadState::Downloading;
            task.torrent.status = TorrentStatus::Downloading;
            DownloadManager::park_or_bounce_incomplete(task, true, true);
        }
        {
            let tasks = mgr.tasks.read().await;
            let task = tasks.get("bx01").unwrap();
            assert_eq!(task.state, DownloadState::Downloading);
            assert_eq!(task.session_epoch, 1);
        }

        // intervened ∧ parked (paused mid-scan): untouched.
        {
            let mut tasks = mgr.tasks.write().await;
            let task = tasks.get_mut("bx01").unwrap();
            task.state = DownloadState::Paused;
            task.torrent.status = TorrentStatus::Paused;
            DownloadManager::park_or_bounce_incomplete(task, true, true);
        }
        {
            let tasks = mgr.tasks.read().await;
            let task = tasks.get("bx01").unwrap();
            assert_eq!(task.state, DownloadState::Paused);
            assert_eq!(task.session_epoch, 1);
        }

        // untouched active → Downloading + bump.
        {
            let mut tasks = mgr.tasks.write().await;
            let task = tasks.get_mut("bx01").unwrap();
            task.state = DownloadState::Downloading;
            task.torrent.status = TorrentStatus::Downloading;
            DownloadManager::park_or_bounce_incomplete(task, true, false);
        }
        {
            let tasks = mgr.tasks.read().await;
            let task = tasks.get("bx01").unwrap();
            assert_eq!(task.state, DownloadState::Downloading);
            assert_eq!(task.session_epoch, 2);
        }

        // untouched inactive → Queued, no bump.
        {
            let mut tasks = mgr.tasks.write().await;
            let task = tasks.get_mut("bx01").unwrap();
            task.state = DownloadState::Queued;
            task.torrent.status = TorrentStatus::Queued;
            DownloadManager::park_or_bounce_incomplete(task, false, false);
        }
        {
            let tasks = mgr.tasks.read().await;
            let task = tasks.get("bx01").unwrap();
            assert_eq!(task.state, DownloadState::Queued);
            assert_eq!(task.session_epoch, 2);
        }
    }

    #[tokio::test]
    async fn recheck_result_is_dropped_when_generation_moves_mid_scan() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = Arc::new(DownloadManager::new(DownloadConfig::default()));
        const N: usize = 1500;
        mgr.add_torrent(
            many_files_metadata("bx04", N),
            dir.path().to_path_buf(),
            "test".into(),
            None,
        )
        .await
        .unwrap();
        stage_many_files(dir.path(), N);
        {
            let mut tasks = mgr.tasks.write().await;
            let task = tasks.get_mut("bx04").unwrap();
            task.state = DownloadState::Downloading;
            task.torrent.status = TorrentStatus::Downloading;
        }

        let handle = tokio::spawn({
            let mgr = mgr.clone();
            async move { mgr.recheck("bx04").await }
        });
        // Wait for the entry mark. The wide scan window makes observing
        // Checking before apply near-certain; a finished handle here
        // means the scan outran setup — fail loudly, never silently pass.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            if handle.is_finished() {
                panic!("scan outran test setup; rerun");
            }
            {
                let tasks = mgr.tasks.read().await;
                if tasks.get("bx04").is_none_or(|t| t.state == DownloadState::Checking) {
                    break;
                }
            }
            assert!(std::time::Instant::now() < deadline, "recheck never started");
            tokio::task::yield_now().await;
        }
        // Simulate exactly what a concurrent recheck entry (or a
        // remove + re-add) does to the generation, then let the stale
        // scan land: it must write nothing.
        {
            let mut tasks = mgr.tasks.write().await;
            let task = tasks.get_mut("bx04").unwrap();
            task.scan_gen = alloc_scan_gen(&SCAN_GEN);
        }
        handle.await.unwrap().unwrap();

        let tasks = mgr.tasks.read().await;
        let task = tasks.get("bx04").unwrap();
        assert_eq!(task.state, DownloadState::Checking);
        assert_eq!(task.torrent.status, TorrentStatus::Checking);
        assert_eq!(task.session_epoch, 0);
    }

    #[tokio::test]
    async fn recheck_result_is_dropped_for_a_paused_task_mid_scan() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = Arc::new(DownloadManager::new(DownloadConfig::default()));
        const N: usize = 1500;
        mgr.add_torrent(
            many_files_metadata("bx05", N),
            dir.path().to_path_buf(),
            "test".into(),
            None,
        )
        .await
        .unwrap();
        stage_many_files(dir.path(), N);
        // Paused entries never enter Checking; their stale-drop residue
        // is Paused with untouched counters.
        {
            let mut tasks = mgr.tasks.write().await;
            let task = tasks.get_mut("bx05").unwrap();
            task.state = DownloadState::Paused;
            task.torrent.status = TorrentStatus::Paused;
        }

        let handle = tokio::spawn({
            let mgr = mgr.clone();
            async move { mgr.recheck("bx05").await }
        });
        // Wait for the entry bump (the only observable pre-apply signal
        // for a paused task — entry leaves Paused unmarked), then move
        // the generation again before the wide scan window closes. A
        // finished handle here means the scan outran setup — fail
        // loudly, never silently pass.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            if handle.is_finished() {
                panic!("scan outran test setup; rerun");
            }
            {
                let tasks = mgr.tasks.read().await;
                if tasks.get("bx05").is_none_or(|t| t.scan_gen != 0) {
                    break;
                }
            }
            assert!(std::time::Instant::now() < deadline, "recheck never started");
            tokio::task::yield_now().await;
        }
        {
            let mut tasks = mgr.tasks.write().await;
            let task = tasks.get_mut("bx05").unwrap();
            task.scan_gen = alloc_scan_gen(&SCAN_GEN);
        }
        handle.await.unwrap().unwrap();

        let tasks = mgr.tasks.read().await;
        let task = tasks.get("bx05").unwrap();
        assert_eq!(task.state, DownloadState::Paused);
        assert_eq!(task.torrent.status, TorrentStatus::Paused);
        assert_eq!(task.session_epoch, 0);
        assert!(task.torrent.error_message.is_none());
    }

    #[tokio::test]
    async fn rechecking_while_checking_returns_ok_without_touching_state() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = DownloadManager::new(DownloadConfig::default());
        mgr.add_torrent(
            partial_metadata("bx06"),
            dir.path().to_path_buf(),
            "test".into(),
            None,
        )
        .await
        .unwrap();
        stage_partial_download(dir.path());

        // Simulate an in-flight scan owned by someone else.
        {
            let mut tasks = mgr.tasks.write().await;
            let task = tasks.get_mut("bx06").unwrap();
            task.state = DownloadState::Checking;
            task.torrent.status = TorrentStatus::Checking;
        }

        mgr.recheck("bx06").await.unwrap();

        // A second scan would snapshot was_downloading=false from the
        // Checking mark and park an active torrent in Queued: refused.
        let tasks = mgr.tasks.read().await;
        let task = tasks.get("bx06").unwrap();
        assert_eq!(task.state, DownloadState::Checking);
        assert_eq!(task.torrent.status, TorrentStatus::Checking);
        assert_eq!(task.scan_gen, 0);
        assert_eq!(task.session_epoch, 0);
    }

    #[tokio::test]
    async fn rechecking_a_paused_torrent_with_missing_files_preserves_the_pause() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = DownloadManager::new(DownloadConfig::default());
        mgr.add_torrent(
            partial_metadata("bx07"),
            dir.path().to_path_buf(),
            "test".into(),
            None,
        )
        .await
        .unwrap();
        // Save dir empty (wiped mid-download).

        {
            let mut tasks = mgr.tasks.write().await;
            let task = tasks.get_mut("bx07").unwrap();
            task.state = DownloadState::Paused;
            task.torrent.status = TorrentStatus::Paused;
        }

        mgr.recheck("bx07").await.unwrap();

        let tasks = mgr.tasks.read().await;
        let task = tasks.get("bx07").unwrap();
        assert_eq!(task.state, DownloadState::Paused);
        assert_eq!(task.torrent.status, TorrentStatus::Paused);
        assert_eq!(task.torrent.progress, 0.0);
        assert_eq!(task.torrent.downloaded, 0);
        assert_eq!(task.session_epoch, 0);
    }

    #[tokio::test]
    async fn recheck_future_dropped_mid_scan_restores_prior_state() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = Arc::new(DownloadManager::new(DownloadConfig::default()));
        const N: usize = 1500;
        mgr.add_torrent(
            many_files_metadata("bx08", N),
            dir.path().to_path_buf(),
            "test".into(),
            None,
        )
        .await
        .unwrap();
        stage_many_files(dir.path(), N);
        {
            let mut tasks = mgr.tasks.write().await;
            let task = tasks.get_mut("bx08").unwrap();
            task.state = DownloadState::Downloading;
            task.torrent.status = TorrentStatus::Downloading;
        }

        let handle = tokio::spawn({
            let mgr = mgr.clone();
            async move { mgr.recheck("bx08").await }
        });
        // Same wide-window poll as the stale-drop test: abort strictly
        // after the entry mark, so the drop guard (not the apply path)
        // is what restores the state.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            if handle.is_finished() {
                panic!("scan outran test setup; rerun");
            }
            {
                let tasks = mgr.tasks.read().await;
                if tasks.get("bx08").is_none_or(|t| t.state == DownloadState::Checking) {
                    break;
                }
            }
            assert!(std::time::Instant::now() < deadline, "recheck never started");
            tokio::task::yield_now().await;
        }
        handle.abort();
        // Let the abort land and the guard's try_write succeed.
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        // Without the guard the task would sit in Checking forever (and
        // the overlap refusal would wedge every later recheck).
        let tasks = mgr.tasks.read().await;
        let task = tasks.get("bx08").unwrap();
        assert_eq!(task.state, DownloadState::Downloading);
        assert_eq!(task.torrent.status, TorrentStatus::Downloading);
        assert_eq!(task.session_epoch, 0);
    }

    #[test]
    fn alloc_scan_gen_never_returns_zero() {
        let fresh = AtomicU64::new(0);
        assert_eq!(alloc_scan_gen(&fresh), 1);
        assert_eq!(alloc_scan_gen(&fresh), 2);
        // u64 wraparound lands on the sentinel and must skip it.
        let wrapping = AtomicU64::new(u64::MAX);
        assert_eq!(alloc_scan_gen(&wrapping), u64::MAX);
        assert_eq!(alloc_scan_gen(&wrapping), 1);
    }

    #[tokio::test]
    async fn metadata_less_magnet_is_not_marked_complete_on_add() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = DownloadManager::new(DownloadConfig::default());
        mgr.add_torrent(
            magnet_metadata("bb00"),
            dir.path().to_path_buf(),
            "test".into(),
            None,
        )
        .await
        .unwrap();

        // `FileChecker::scan` calls an empty file list "complete"; a magnet
        // must not inherit that verdict, or it flips to Seeding at 100% and
        // the metadata fetcher never sees it.
        let t = mgr.get_torrent("bb00").await.unwrap();
        assert_ne!(t.status, TorrentStatus::Seeding);
        assert_ne!(t.status, TorrentStatus::AlreadyComplete);
        assert_eq!(t.progress, 0.0);
        assert!(t.completed_at.is_none());
    }

    #[tokio::test]
    async fn starting_a_metadata_less_magnet_queues_it_for_metadata_fetch() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = DownloadManager::new(DownloadConfig::default());
        mgr.add_torrent(
            magnet_metadata("cc00"),
            dir.path().to_path_buf(),
            "test".into(),
            None,
        )
        .await
        .unwrap();

        mgr.start("cc00").await.unwrap();

        // Downloading would make the engine error it out ("no piece
        // metadata available"); Queued is what the metadata fetcher polls.
        let tasks = mgr.tasks.read().await;
        let task = tasks.get("cc00").unwrap();
        assert_eq!(task.state, DownloadState::Queued);
        assert_eq!(task.torrent.status, TorrentStatus::FetchingMetadata);
    }

    #[tokio::test]
    async fn resuming_a_metadata_less_magnet_queues_it_for_metadata_fetch() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = DownloadManager::new(DownloadConfig::default());
        mgr.add_torrent(
            magnet_metadata("dd00"),
            dir.path().to_path_buf(),
            "test".into(),
            None,
        )
        .await
        .unwrap();
        mgr.pause("dd00").await.unwrap();

        mgr.resume("dd00").await.unwrap();

        let tasks = mgr.tasks.read().await;
        let task = tasks.get("dd00").unwrap();
        assert_eq!(task.state, DownloadState::Queued);
        assert_eq!(task.torrent.status, TorrentStatus::FetchingMetadata);
    }

    /// Add a torrent and return its info hash.
    async fn add(mgr: &DownloadManager, dir: &std::path::Path, hash: &str) -> String {
        match mgr
            .add_torrent(test_metadata(hash), dir.to_path_buf(), "test".into(), None)
            .await
            .unwrap()
        {
            AddTorrentResult::Added(h) => h,
            other => panic!("expected Added, got {:?}", other),
        }
    }

    #[tokio::test]
    async fn added_paused_torrent_is_not_queued_for_promotion() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = DownloadManager::new(DownloadConfig::default());
        let hash = add(&mgr, dir.path(), "aa00").await;

        // A fresh add starts Queued; the promotion tick would move it to
        // Downloading. "Add paused" must flip the load-bearing DownloadTask
        // state to Paused, not merely the display status.
        mgr.pause(&hash).await.unwrap();

        let t = mgr.get_torrent(&hash).await.unwrap();
        assert_eq!(
            t.status,
            TorrentStatus::Paused,
            "display status must be Paused"
        );

        // Assert the field the engine tick actually filters on
        // (download_engine.rs: promote where state == Queued && num_pieces > 0).
        let tasks = mgr.tasks_arc();
        let guard = tasks.read().await;
        let task = guard.get(&hash).expect("task exists");
        assert_eq!(
            task.state,
            DownloadState::Paused,
            "paused torrent must NOT be left Queued, or the promotion tick would start it"
        );
        let promotable = guard
            .values()
            .any(|t| t.state == DownloadState::Queued && t.torrent.metadata.num_pieces > 0);
        assert!(
            !promotable,
            "no task should be eligible for queue promotion"
        );
    }

    #[tokio::test]
    async fn set_download_options_updates_flags() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = DownloadManager::new(DownloadConfig::default());
        let hash = add(&mgr, dir.path(), "bb00").await;

        mgr.set_download_options(&hash, true, true).await.unwrap();
        let t = mgr.get_torrent(&hash).await.unwrap();
        assert!(t.sequential);
        assert!(t.first_last_first);

        // Unknown hash is an error, not a silent no-op.
        assert!(mgr.set_download_options("nope", true, true).await.is_err());
    }

    #[tokio::test]
    async fn set_display_name_renames_without_touching_save_path() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = DownloadManager::new(DownloadConfig::default());
        let hash = add(&mgr, dir.path(), "cc00").await;
        let original_path = mgr.get_torrent(&hash).await.unwrap().save_path;

        mgr.set_display_name(&hash, "Renamed".into()).await.unwrap();
        let t = mgr.get_torrent(&hash).await.unwrap();
        assert_eq!(t.name, "Renamed");
        assert_eq!(
            t.save_path, original_path,
            "rename must not move the save path"
        );

        assert!(mgr.set_display_name("nope", "x".into()).await.is_err());
    }

    /// A crafted torrent name must never escape the save directory when it
    /// is joined onto a path.
    #[test]
    fn safe_name_path_contains_traversal() {
        let base = PathBuf::from("/data");
        for hostile in ["../..", "/etc/passwd", "..", ".", "../../../etc"] {
            let joined = base.join(safe_name_path(hostile));
            assert!(
                joined.starts_with("/data"),
                "{hostile:?} escaped the save dir as {}",
                joined.display()
            );
            assert!(
                !joined
                    .components()
                    .any(|c| matches!(c, std::path::Component::ParentDir)),
                "{hostile:?} left a `..` component in {}",
                joined.display()
            );
        }
    }

    /// A name that sanitizes away entirely must not collapse to the save
    /// directory itself (which always exists, and would read as "complete").
    #[test]
    fn safe_name_path_never_empty() {
        assert_eq!(safe_name_path(""), PathBuf::from("_"));
        assert_eq!(safe_name_path(".."), PathBuf::from("_"));
        assert_eq!(safe_name_path("/"), PathBuf::from("_"));
    }

    /// Ordinary names pass through unchanged.
    #[test]
    fn safe_name_path_keeps_normal_names() {
        assert_eq!(
            safe_name_path("Some.Torrent-2024"),
            PathBuf::from("Some.Torrent-2024")
        );
    }

    /// Bulk-restored torrents have no file list; setting priorities on one
    /// must fail loudly rather than silently doing nothing.
    #[tokio::test]
    async fn set_file_priorities_errors_without_a_file_list() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = DownloadManager::new(DownloadConfig::default());
        let mut meta = test_metadata("dd00");
        meta.files.clear();
        let hash = match mgr
            .add_torrent(meta, dir.path().to_path_buf(), "test".into(), None)
            .await
            .unwrap()
        {
            AddTorrentResult::Added(h) => h,
            other => panic!("expected Added, got {:?}", other),
        };

        assert!(
            mgr.set_file_priorities(&hash, vec![(0, FilePriority::Skip)])
                .await
                .is_err(),
            "empty file list must be reported as a failure"
        );
    }
    /// `remove(delete_files = true)` computes its deletion target from the
    /// attacker-controlled torrent name. A `../` name must not escape the
    /// save directory and take a sibling tree with it.
    #[tokio::test]
    async fn remove_with_delete_files_cannot_escape_the_save_path() {
        let root = tempfile::tempdir().unwrap();
        let victim = root.path().join("victim");
        std::fs::create_dir_all(&victim).unwrap();
        let keepme = victim.join("keepme.txt");
        std::fs::write(&keepme, b"do not delete me").unwrap();

        let save_path = root.path().join("downloads");
        std::fs::create_dir_all(&save_path).unwrap();

        let mgr = DownloadManager::new(DownloadConfig::default());
        let mut meta = test_metadata("ee00");
        meta.name = "../victim".to_string();
        // Multi-file torrents delete `<save_path>/<name>/` as a whole tree —
        // the dangerous path.
        meta.is_single_file = false;
        let hash = match mgr
            .add_torrent(meta, save_path.clone(), "test".into(), None)
            .await
            .unwrap()
        {
            AddTorrentResult::Added(h) => h,
            other => panic!("expected Added, got {:?}", other),
        };

        mgr.remove(&hash, true).await.unwrap();

        assert!(
            keepme.exists(),
            "remove_dir_all escaped {} and deleted a sibling tree",
            save_path.display()
        );
        assert!(victim.exists(), "the sibling directory itself must survive");
        assert!(mgr.get_torrent(&hash).await.is_none(), "the task must be gone");
    }

    #[test]
    fn normalize_info_hash_collapses_double_encoding() {
        let inner = "0123456789abcdef0123456789abcdef01234567";
        // Some sources store hex(hex(20 bytes)) — 80 chars that decode to the
        // ASCII of the real 40-char hash.
        let doubled = hex::encode(inner.as_bytes());
        assert_eq!(doubled.len(), 80);
        assert_eq!(normalize_info_hash(&doubled), inner);

        // Ordinary hashes are only case-normalised.
        assert_eq!(normalize_info_hash(&inner.to_uppercase()), inner);

        // 80 chars that are not hex at all pass through, lowercased.
        let junk = "Z".repeat(80);
        assert_eq!(normalize_info_hash(&junk), "z".repeat(80));

        // 80 chars that ARE hex but whose decoded bytes are not hex text must
        // not be mistaken for a double encoding.
        let zeros = "00".repeat(40);
        assert_eq!(normalize_info_hash(&zeros), zeros);
    }

    /// Lifecycle calls on an unknown hash error — except `remove`, which is
    /// deliberately idempotent. Pinning the divergent contract.
    #[tokio::test]
    async fn lifecycle_calls_on_an_unknown_hash() {
        let mgr = DownloadManager::new(DownloadConfig::default());

        assert!(mgr.start("nope").await.is_err(), "start on a missing torrent errors");
        assert!(mgr.pause("nope").await.is_err(), "pause on a missing torrent errors");
        assert!(mgr.resume("nope").await.is_err(), "resume on a missing torrent errors");
        assert!(
            mgr.remove("nope", false).await.is_ok(),
            "remove is intentionally a no-op for an unknown hash"
        );
    }

    /// `resume` only un-pauses. A Queued task must stay Queued — promoting it
    /// straight to Downloading would bypass the queue.
    #[tokio::test]
    async fn resume_does_not_start_a_queued_torrent() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = DownloadManager::new(DownloadConfig::default());
        let hash = add(&mgr, dir.path(), "ff00").await;

        {
            let tasks = mgr.tasks_arc();
            let guard = tasks.read().await;
            assert_eq!(guard.get(&hash).unwrap().state, DownloadState::Queued);
        }

        mgr.resume(&hash).await.unwrap();

        {
            let tasks = mgr.tasks_arc();
            let guard = tasks.read().await;
            assert_eq!(
                guard.get(&hash).unwrap().state,
                DownloadState::Queued,
                "resume must not promote a Queued torrent to Downloading"
            );
        }

        // Not vacuous: pause then resume does transition.
        mgr.pause(&hash).await.unwrap();
        mgr.resume(&hash).await.unwrap();
        let tasks = mgr.tasks_arc();
        let guard = tasks.read().await;
        assert_eq!(guard.get(&hash).unwrap().state, DownloadState::Downloading);
    }
}
