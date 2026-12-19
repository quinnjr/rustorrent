//! Download engine — orchestrates active torrent downloads.
//!
//! For each torrent in `Downloading` state, the engine:
//! 1. Announces to trackers to discover peers
//! 2. Connects to peers and performs BitTorrent handshakes
//! 3. Uses rarest-first piece selection and pipelines block requests
//! 4. Writes verified piece data to disk
//! 5. Transitions completed torrents to Seeding state

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use sha1::{Sha1, Digest};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::{broadcast, RwLock};
use tokio::task::JoinHandle;

use crate::db::AppDatabase;
use crate::torrent::{TorrentMetadata, TorrentStatus, FilePriority};
use crate::torrent::parser::TorrentParser;
use super::dht::DhtNode;
use super::engine::{SeedEntry, SeedingEngine};
use super::manager::{DownloadManager, DownloadState, DownloadTask};
use super::protocol::{
    Handshake, Message,
    build_extension_handshake, parse_extension_handshake, parse_pex_message,
    parse_metadata_message, build_metadata_request,
    build_pex_message, UT_PEX_ID, UT_METADATA_ID,
    METADATA_REQUEST, METADATA_DATA, METADATA_REJECT, METADATA_PIECE_SIZE,
};
use super::tracker::{AnnounceEvent, TrackerClient};
use super::{DownloadConfig, DownloadEvent, resolve_file_path, info_hash_to_bytes};
use super::manager::MoveOutcome;

// ─── Constants ──────────────────────────────────────────────────────

const BLOCK_SIZE: u32 = 16 * 1024; // 16 KiB — standard BitTorrent block
const PIPELINE_DEPTH: usize = 5; // Max outstanding requests per peer
const MAX_PEERS_PER_TORRENT: usize = 50;
const ORCHESTRATE_INTERVAL: Duration = Duration::from_secs(3);
const TRACKER_INITIAL_DELAY: Duration = Duration::from_secs(2);
const TRACKER_REANNOUNCE: Duration = Duration::from_secs(120);
/// Max new download sessions to start per orchestration tick, preventing
/// a thundering herd when many queued torrents are promoted at once.
/// Each session does initial piece verification (reading from disk),
/// tracker announces, and peer connections — keep this low to avoid
/// overwhelming a NAS with limited memory/disk I/O.
const MAX_NEW_SESSIONS_PER_TICK: usize = 5;
const PEER_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const PEER_MSG_TIMEOUT: Duration = Duration::from_secs(120);
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(60);
/// How often an otherwise silent peer loop wakes up to look for work. Without
/// it, a peer with no outstanding requests never notices blocks freed by
/// another peer and sits idle until it is disconnected.
const PEER_TICK: Duration = Duration::from_secs(2);
/// Drop a peer that holds outstanding requests but delivers no block for this
/// long, even if it keeps the connection alive with other messages.
const REQUEST_STALL_TIMEOUT: Duration = Duration::from_secs(60);
/// Max peers the same block may be requested from at once during endgame.
const MAX_ENDGAME_REQUESTS: u8 = 3;

// ─── Internal snapshot types ────────────────────────────────────────

/// Snapshot of a downloading task, captured under a brief lock.
struct DownloadSnapshot {
    info_hash: String,
    metadata: TorrentMetadata,
    save_path: PathBuf,
    trackers: Vec<String>,
    downloaded: u64,
    /// Bumped by `recheck` when an active torrent must drop its session
    /// (see `DownloadTask::session_epoch`).
    epoch: u64,
}

/// True when the live session predates the task snapshot (e.g. `recheck`
/// bounced an active torrent): the session must be evicted so a fresh one
/// re-verifies the save dir.
fn session_is_stale(snapshot_epoch: u64, session_epoch: u64) -> bool {
    snapshot_epoch != session_epoch
}

/// Evict sessions whose task epoch moved (e.g. `recheck` bounced an
/// active torrent). Returns the evicted hashes. The caller spawns
/// replacements, which re-verify the save dir.
///
/// Must run before the spawn step in the same tick: spawning first would
/// keep the stale session (and its bitfield) alive.
fn evict_stale_sessions(
    active_sessions: &mut HashMap<String, Arc<TorrentSession>>,
    downloading: &HashMap<String, DownloadSnapshot>,
    last_bytes: &mut HashMap<String, (u64, Instant)>,
) -> Vec<String> {
    let stale: Vec<String> = active_sessions
        .iter()
        .filter(|(h, s)| {
            downloading
                .get(*h)
                .is_some_and(|snap| session_is_stale(snap.epoch, s.epoch))
        })
        .map(|(h, _)| h.clone())
        .collect();
    for hash in &stale {
        if let Some(session) = active_sessions.remove(hash) {
            tracing::info!(
                "Download engine: evicting stale session for {} (epoch moved)",
                hash
            );
            session.stop();
        }
        last_bytes.remove(hash);
    }
    stale
}

/// Stats collected from a session, used to update the DownloadManager.
struct SessionStats {
    verified_bytes: u64,
    progress: f64,
    is_complete: bool,
    /// Total bytes of selected (non-skipped) pieces.
    selected_bytes: u64,
}

// ═══════════════════════════════════════════════════════════════════
//  Download Engine
// ═══════════════════════════════════════════════════════════════════

/// The download engine manages active torrent downloads.
///
/// It runs an orchestration loop that polls the [`DownloadManager`] for
/// torrents in `Downloading` state, creates per-torrent sessions, and
/// synchronises progress back to the manager.
pub struct DownloadEngine {
    download_manager: Arc<DownloadManager>,
    seeding_engine: Arc<SeedingEngine>,
    db: Arc<AppDatabase>,
    peer_id: [u8; 20],
    config: Arc<RwLock<DownloadConfig>>,
    event_tx: broadcast::Sender<DownloadEvent>,
    http_client: reqwest::Client,
    dht: Option<Arc<DhtNode>>,
}

impl DownloadEngine {
    /// Create a new download engine (does not start yet).
    pub fn new(
        download_manager: Arc<DownloadManager>,
        seeding_engine: Arc<SeedingEngine>,
        db: Arc<AppDatabase>,
        peer_id: [u8; 20],
        config: Arc<RwLock<DownloadConfig>>,
        event_tx: broadcast::Sender<DownloadEvent>,
        dht: Option<Arc<DhtNode>>,
    ) -> Self {
        let http_client = download_manager.http_client();

        Self {
            download_manager,
            seeding_engine,
            db,
            peer_id,
            config,
            event_tx,
            http_client,
            dht,
        }
    }

    /// Start the engine. Returns a handle to the background task.
    pub fn start(self: Arc<Self>) -> JoinHandle<()> {
        tokio::spawn(async move {
            self.run().await;
        })
    }

    // ── orchestration loop ──────────────────────────────────────

    async fn run(&self) {
        let mut active_sessions: HashMap<String, Arc<TorrentSession>> = HashMap::new();
        let mut active_metadata_fetchers: HashMap<String, Arc<MetadataFetcher>> = HashMap::new();
        // Shared with the spawned fetch tasks so a failure can schedule its
        // own backoff and, past MAX_METADATA_ATTEMPTS, a terminal Error.
        let metadata_retries: Arc<std::sync::Mutex<HashMap<String, MetadataRetry>>> =
            Arc::new(std::sync::Mutex::new(HashMap::new()));
        let mut last_bytes: HashMap<String, (u64, Instant)> = HashMap::new();
        let mut interval = tokio::time::interval(ORCHESTRATE_INTERVAL);

        loop {
            interval.tick().await;

            // 0a. Magnet metadata promotion: move Queued (num_pieces==0)
            //     → FetchingMetadata, then start a MetadataFetcher.
            {
                let now = Instant::now();
                let arc = self.download_manager.tasks_arc();
                let mut tasks = arc.write().await;

                let magnets: Vec<String> = tasks.iter()
                    .filter(|(_, t)| t.state == DownloadState::Queued)
                    .filter(|(_, t)| t.torrent.metadata.needs_metadata())
                    .filter(|(h, _)| !active_metadata_fetchers.contains_key(*h))
                    // Respect the exponential backoff a previous failure
                    // scheduled: without this a dead swarm is retried every
                    // ORCHESTRATE_INTERVAL forever, and a backlog of dead
                    // magnets starves the one the user just added.
                    .filter(|(h, _)| {
                        metadata_retries
                            .lock()
                            .unwrap()
                            .get(*h)
                            .is_none_or(|r| r.next_attempt <= now)
                    })
                    .map(|(h, _)| h.clone())
                    .take(3) // limit concurrent metadata fetches
                    .collect();

                for hash in &magnets {
                    if let Some(task) = tasks.get_mut(hash) {
                        task.state = DownloadState::FetchingMetadata;
                        task.torrent.status = TorrentStatus::FetchingMetadata;
                    }
                }

                drop(tasks);

                let listen_port = self.seeding_engine.port().await;
                let port = if listen_port > 0 { listen_port } else { 6881 };

                for hash in magnets {
                    let info_hash_bytes = match info_hash_to_bytes(&hash) {
                        Some(b) => b,
                        None => {
                            // `parse_magnet` accepts a 32-char base32 info
                            // hash but `info_hash_to_bytes` only decodes hex,
                            // so this used to strand the task in
                            // FetchingMetadata with no fetcher and no log
                            // line — invisible forever. Surface it instead.
                            let arc2 = self.download_manager.tasks_arc();
                            let mut tasks2 = arc2.write().await;
                            if let Some(task) = tasks2.get_mut(&hash) {
                                tracing::warn!(
                                    "Cannot fetch metadata for {}: info hash is not decodable",
                                    hash,
                                );
                                task.state = DownloadState::Error;
                                task.torrent.set_error(
                                    "Unusable info hash — re-add the torrent with a 40-character \
                                     hex magnet link or the .torrent file",
                                );
                            }
                            continue;
                        }
                    };

                    // Trackers restored from the database live on the
                    // torrent, not on the (stubbed) metadata, so take both —
                    // a restored magnet otherwise gets an empty tracker list
                    // and can only ever find peers through the DHT.
                    let trackers = {
                        let arc2 = self.download_manager.tasks_arc();
                        let tasks2 = arc2.read().await;
                        tasks2.get(&hash)
                            .map(|t| {
                                let mut all = t.torrent.metadata.all_trackers();
                                for tr in &t.torrent.trackers {
                                    if !all.contains(tr) {
                                        all.push(tr.clone());
                                    }
                                }
                                all
                            })
                            .unwrap_or_default()
                    };

                    let fetcher = Arc::new(MetadataFetcher::new(
                        hash.clone(),
                        info_hash_bytes,
                        trackers,
                        self.peer_id,
                        port,
                        self.http_client.clone(),
                        self.dht.clone(),
                    ));

                    let f = fetcher.clone();
                    let dm = self.download_manager.clone();
                    let db = self.db.clone();
                    let event_tx = self.event_tx.clone();
                    let hash2 = hash.clone();
                    let retries = metadata_retries.clone();

                    tokio::spawn(async move {
                        let result = f.fetch().await;

                        let arc = dm.tasks_arc();
                        let mut tasks = arc.write().await;

                        if let Some(new_meta) = result {
                            tracing::info!(
                                "Metadata fetched for {} — {} pieces, {} bytes",
                                new_meta.name, new_meta.num_pieces, new_meta.total_size,
                            );

                            if let Some(task) = tasks.get_mut(&hash2) {
                                // Preserve identity fields from the original magnet task.
                                let mut enriched = new_meta;
                                enriched.info_hash = task.torrent.metadata.info_hash.clone();
                                if !task.torrent.metadata.name.is_empty()
                                    && task.torrent.metadata.name != task.torrent.metadata.info_hash
                                {
                                    enriched.name = task.torrent.metadata.name.clone();
                                }
                                // Merge trackers from the magnet.
                                let existing_trackers = task.torrent.metadata.all_trackers();
                                for tr in existing_trackers {
                                    if !enriched.all_trackers().contains(&tr) {
                                        enriched.announce_list.push(vec![tr]);
                                    }
                                }

                                task.torrent.metadata = enriched.clone();
                                task.torrent.name = enriched.name.clone();
                                task.state = DownloadState::Queued;
                                task.torrent.status = TorrentStatus::Queued;

                            }

                            // Lock released before the DB write below.
                            drop(tasks);

                            // Persist the enriched metadata with the actual
                            // location plus the still-pending move (see
                            // persistable_state): restore re-arms the move
                            // from those fields, so a restart resumes from
                            // staging with its destination intact instead of
                            // stranding finished data.
                            if let Some(mut ts) = dm.persistable_state(&hash2).await {
                                // Freshly enriched: nothing downloaded yet.
                                ts.progress = Some(0.0);
                                if let Err(e) = db.save_torrent_state(&ts) {
                                    tracing::warn!(
                                        "Failed to persist enriched metadata for {}: {}",
                                        hash2, e,
                                    );
                                }
                            }

                            retries.lock().unwrap().remove(&hash2);

                            // The file list only exists now, so this is the
                            // first moment an on-disk check is meaningful. Run
                            // it, or re-adding a magnet for content already in
                            // the library re-downloads every piece of it.
                            if let Err(e) = dm.recheck(&hash2).await {
                                tracing::debug!(
                                    "Post-metadata recheck for {} did not run: {}",
                                    hash2, e,
                                );
                            }
                        } else {
                            // Metadata fetch failed. Back off, and give up
                            // eventually: an unconditional requeue here left a
                            // dead magnet retrying every tick forever with no
                            // terminal state.
                            let (attempts, exhausted) = {
                                let mut guard = retries.lock().unwrap();
                                let entry = guard.entry(hash2.clone()).or_insert(MetadataRetry {
                                    attempts: 0,
                                    next_attempt: Instant::now(),
                                });
                                entry.attempts += 1;
                                entry.next_attempt =
                                    Instant::now() + metadata_backoff(entry.attempts);
                                (entry.attempts, entry.attempts >= MAX_METADATA_ATTEMPTS)
                            };

                            if let Some(task) = tasks.get_mut(&hash2) {
                                // Never overwrite a state the user chose. A
                                // blind reset here un-paused a paused magnet
                                // within two ticks.
                                if task.state == DownloadState::FetchingMetadata {
                                    if exhausted {
                                        task.state = DownloadState::Error;
                                        task.torrent.set_error(
                                            "No peer supplied metadata — re-add the .torrent \
                                             file, or start it again to retry",
                                        );
                                    } else {
                                        task.state = DownloadState::Queued;
                                        task.torrent.status = TorrentStatus::FetchingMetadata;
                                    }
                                }
                            }

                            if exhausted {
                                tracing::warn!(
                                    "Giving up on metadata for {} after {} attempts",
                                    hash2, attempts,
                                );
                                let _ = event_tx.send(DownloadEvent::Error {
                                    info_hash: hash2.clone(),
                                    message: "Failed to fetch metadata from peers".into(),
                                });
                            } else {
                                tracing::debug!(
                                    "Metadata fetch for {} failed (attempt {}), retrying later",
                                    hash2, attempts,
                                );
                            }
                        }
                    });

                    active_metadata_fetchers.insert(hash, fetcher);
                }
            }

            // 0b. Clean up completed metadata fetchers.
            active_metadata_fetchers.retain(|hash, fetcher| {
                let tasks_arc = self.download_manager.tasks_arc();
                let still_fetching = {
                    // Check without awaiting by trying a blocking read —
                    // we know the lock is available because we're the only
                    // writer between await points.
                    if let Ok(tasks) = tasks_arc.try_read() {
                        tasks.get(hash)
                            .map(|t| t.state == DownloadState::FetchingMetadata)
                            .unwrap_or(false)
                    } else {
                        true // Conservatively keep if lock unavailable.
                    }
                };
                if !still_fetching {
                    fetcher.stop();
                }
                still_fetching
            });

            // 0c. Queue promotion: move Queued → Downloading up to max_downloads
            //     (only for torrents WITH piece metadata).
            {
                let max_dl = self.config.read().await.max_downloads;
                let arc = self.download_manager.tasks_arc();
                let mut tasks = arc.write().await;

                let active = tasks.values()
                    .filter(|t| t.state == DownloadState::Downloading)
                    .count();

                if active < max_dl {
                    let slots = max_dl - active;
                    let queued: Vec<String> = tasks.iter()
                        .filter(|(_, t)| t.state == DownloadState::Queued)
                        .filter(|(_, t)| !t.torrent.metadata.needs_metadata())
                        .map(|(h, _)| h.clone())
                        .take(slots)
                        .collect();

                    for hash in queued {
                        if let Some(task) = tasks.get_mut(&hash) {
                            task.state = DownloadState::Downloading;
                            task.torrent.status = TorrentStatus::Downloading;
                            let _ = self.event_tx.send(
                                DownloadEvent::DownloadStarted(hash),
                            );
                        }
                    }
                }
            }

            // 1. Snapshot downloading tasks (brief read lock).
            //    Also collect any tasks whose metadata was never populated
            //    (see `TorrentMetadata::needs_metadata`) — they cannot be
            //    downloaded, but they can be recovered over BEP 9, so they
            //    are sent back to `Queued` for step 0a to pick up. Step 0a
            //    caps the attempts and parks them in `Error` once the
            //    backoff schedule is exhausted.
            let mut missing_metadata: Vec<(String, String)> = Vec::new();
            let downloading: HashMap<String, DownloadSnapshot> = {
                let arc = self.download_manager.tasks_arc();
                let tasks = arc.read().await;
                tasks
                    .iter()
                    .filter(|(_, t)| t.state == DownloadState::Downloading)
                    .filter_map(|(h, t)| {
                        if t.torrent.metadata.needs_metadata() {
                            missing_metadata.push((h.clone(), t.torrent.name.clone()));
                            return None;
                        }
                        Some((
                            h.clone(),
                            DownloadSnapshot {
                                info_hash: h.clone(),
                                metadata: t.torrent.metadata.clone(),
                                save_path: t.torrent.save_path.clone(),
                                trackers: t.torrent.trackers.clone(),
                                downloaded: t.torrent.downloaded,
                                epoch: t.session_epoch,
                            },
                        ))
                    })
                    .collect()
            };

            if !missing_metadata.is_empty() {
                let arc = self.download_manager.tasks_arc();
                let mut tasks = arc.write().await;
                for (hash, name) in &missing_metadata {
                    if let Some(task) = tasks.get_mut(hash) {
                        // No pieces means the metadata never arrived (a
                        // magnet still waiting on BEP 9, or a record restored
                        // without its metadata). That is recoverable: send it
                        // back to `Queued`, where step 0a promotes it into a
                        // `MetadataFetcher`. Erroring it out here left magnets
                        // permanently stuck instead of fetching.
                        tracing::info!(
                            "Download engine: {} ({}) has no piece metadata — requeueing for metadata fetch",
                            name, hash,
                        );
                        crate::download::requeue_for_metadata_fetch(
                            &mut task.torrent,
                            &mut task.state,
                        );
                    }
                }
            }

            let downloading_hashes: HashSet<&String> = downloading.keys().collect();

            // 1b. Evict sessions whose task epoch moved (e.g. `recheck`
            // bounced an active torrent): the replacement spawned below
            // re-verifies the save dir. Epoch comparison — not the
            // Downloading/Checking flap, which a fast scan can slip
            // between ticks without any tick observing it.
            // Must precede step 2: spawning before evicting would keep
            // the stale session (and its authoritative bitfield) alive.
            evict_stale_sessions(&mut active_sessions, &downloading, &mut last_bytes);

            // 2. Start sessions for newly-downloading torrents, capped
            //    per tick to avoid a resource spike on startup.
            let listen_port = self.seeding_engine.port().await;
            let port = if listen_port > 0 { listen_port } else { 6881 };
            let mut new_sessions_this_tick = 0usize;

            for (hash, snap) in &downloading {
                if active_sessions.contains_key(hash) {
                    continue;
                }
                if new_sessions_this_tick >= MAX_NEW_SESSIONS_PER_TICK {
                    break;
                }

                let info_hash_bytes = match info_hash_to_bytes(hash) {
                    Some(b) => b,
                    None => {
                        tracing::warn!(
                            "Download engine: skipping {} — cannot decode info_hash ({})",
                            snap.metadata.name, hash,
                        );
                        continue;
                    }
                };

                // Lazily reload full metadata from the database when
                // piece_hashes / files were stripped during bulk restore.
                // Only the few torrents actively starting sessions
                // (~10/tick) ever carry the heavy metadata in memory.
                let mut metadata = snap.metadata.clone();
                if metadata.piece_hashes.is_empty() && metadata.num_pieces > 0 {
                    match self.db.load_torrent_state(hash) {
                        Ok(Some(full_state)) => {
                            if let Some(full_meta) = full_state.metadata {
                                if !full_meta.piece_hashes.is_empty() {
                                    metadata.piece_hashes = full_meta.piece_hashes;
                                }
                                if !full_meta.files.is_empty() {
                                    metadata.files = full_meta.files;
                                    metadata.is_single_file = full_meta.is_single_file;
                                }
                                // Update the task so future snapshots carry
                                // the full metadata (avoids re-reading the
                                // DB every tick for the same torrent).
                                let arc = self.download_manager.tasks_arc();
                                let mut tasks = arc.write().await;
                                if let Some(task) = tasks.get_mut(hash) {
                                    task.torrent.metadata.piece_hashes =
                                        metadata.piece_hashes.clone();
                                    task.torrent.metadata.files =
                                        metadata.files.clone();
                                    task.torrent.metadata.is_single_file =
                                        metadata.is_single_file;
                                }
                            }
                        }
                        Ok(None) => {
                            tracing::warn!(
                                "Download engine: no DB record for {} — cannot load metadata",
                                hash,
                            );
                        }
                        Err(e) => {
                            tracing::warn!(
                                "Download engine: failed to reload metadata for {}: {:#}",
                                hash, e,
                            );
                        }
                    }
                }

                if metadata.piece_hashes.is_empty() && metadata.num_pieces > 0 {
                    // Persistent metadata is missing piece hashes despite
                    // num_pieces claiming there are pieces.  Without the
                    // hashes we can neither verify existing data nor
                    // request new blocks — re-download must start from
                    // the original .torrent (or magnet).  Move the task
                    // to Error so the user sees it, persist the state,
                    // and stop retrying on every tick (used to spam the
                    // log every 3 s).
                    tracing::warn!(
                        "Download engine: moving {} ({}) to Error — piece hashes missing from DB; re-add the torrent to recover",
                        snap.metadata.name, hash,
                    );
                    let arc = self.download_manager.tasks_arc();
                    let mut tasks = arc.write().await;
                    if let Some(task) = tasks.get_mut(hash) {
                        task.state = DownloadState::Error;
                        task.torrent.set_error(
                            "Piece hashes missing from database — re-add the .torrent file to recover",
                        );
                    }
                    continue;
                }

                tracing::info!(
                    "Download engine: starting session for {} ({})",
                    snap.metadata.name,
                    hash,
                );

                let cfg = self.config.read().await;
                let enable_pex = cfg.enable_pex;
                drop(cfg);

                let session = Arc::new({
                    let mut s = TorrentSession::new(
                        hash.clone(),
                        info_hash_bytes,
                        metadata.clone(),
                        snap.save_path.clone(),
                        snap.trackers.clone(),
                        self.peer_id,
                        port,
                        self.event_tx.clone(),
                        self.http_client.clone(),
                        self.dht.clone(),
                        enable_pex,
                        self.download_manager.bandwidth(),
                    );
                    s.epoch = snap.epoch;
                    s
                });

                let s = session.clone();
                let meta = metadata;
                let sp = snap.save_path.clone();
                tokio::spawn(async move {
                    // Always verify: persisted progress can lag behind what
                    // is on disk. Missing files fail fast.
                    s.initial_verify(&meta, &sp).await;
                    s.run().await;
                });

                active_sessions.insert(hash.clone(), session);
                last_bytes.insert(hash.clone(), (snap.downloaded, Instant::now()));
                new_sessions_this_tick += 1;
            }

            // 3. Stop sessions for torrents no longer downloading.
            let to_remove: Vec<String> = active_sessions
                .keys()
                .filter(|h| !downloading_hashes.contains(h))
                .cloned()
                .collect();
            if !to_remove.is_empty() {
                let arc = self.download_manager.tasks_arc();
                let mut tasks = arc.write().await;
                for hash in &to_remove {
                    if let Some(session) = active_sessions.remove(hash) {
                        tracing::info!("Download engine: stopping session for {}", hash);
                        session.stop();
                    }
                    last_bytes.remove(hash);
                    if let Some(task) = tasks.get_mut(hash) {
                        task.torrent.download_speed = 0;
                        task.torrent.upload_speed = 0;
                        task.download_speed = 0;
                    }
                }
            }

            // 4. Collect stats from sessions (no tasks lock held).
            let now = Instant::now();
            let mut stats_map: HashMap<String, (SessionStats, u64, u64)> = HashMap::new();
            for (hash, session) in &active_sessions {
                let ss = {
                    let tracker = session.piece_tracker.lock().unwrap();
                    SessionStats {
                        verified_bytes: tracker.verified_bytes,
                        progress: tracker.progress(),
                        is_complete: tracker.is_complete(),
                        selected_bytes: tracker.selected_bytes,
                    }
                };
                let pc = session.peer_count.load(Ordering::Relaxed);
                let sc = session.seed_count.load(Ordering::Relaxed);
                stats_map.insert(hash.clone(), (ss, pc, sc));
            }

            // 5. Sync progress to the download manager (brief write lock).
            let mut completed_hashes: Vec<(String, u64)> = Vec::new();
            {
                let arc = self.download_manager.tasks_arc();
                let mut tasks = arc.write().await;

                // Zero out stale speeds for any downloading task NOT in the
                // current stats_map (no active session producing data).
                for (hash, task) in tasks.iter_mut() {
                    if task.state == DownloadState::Downloading
                        && !stats_map.contains_key(hash)
                    {
                        task.torrent.download_speed = 0;
                        task.download_speed = 0;
                        task.torrent.peers = 0;
                        task.torrent.seeds = 0;
                    }
                }

                for (hash, (ss, pc, sc)) in &stats_map {
                    if let Some(task) = tasks.get_mut(hash) {
                        let speed = if let Some((prev, prev_t)) = last_bytes.get(hash) {
                            let elapsed = now.duration_since(*prev_t).as_secs_f64();
                            if elapsed > 0.5 {
                                let delta = ss.verified_bytes.saturating_sub(*prev);
                                (delta as f64 / elapsed) as u64
                            } else {
                                task.download_speed
                            }
                        } else {
                            0
                        };
                        last_bytes.insert(hash.clone(), (ss.verified_bytes, now));

                        task.torrent.downloaded = ss.verified_bytes;
                        task.torrent.progress = ss.progress;
                        task.torrent.download_speed = speed;
                        task.torrent.peers = *pc as usize;
                        task.torrent.seeds = *sc as usize;
                        task.download_speed = speed;

                        let _ = self.event_tx.send(DownloadEvent::Progress {
                            info_hash: hash.clone(),
                            progress: ss.progress,
                            speed,
                        });

                        if ss.is_complete {
                            completed_hashes.push((hash.clone(), ss.selected_bytes));
                        }
                    }
                }
            }

            // 6. Handle completed downloads.
            for (hash, selected_bytes) in completed_hashes {
                if let Some(session) = active_sessions.remove(&hash) {
                    session.stop();
                }
                last_bytes.remove(&hash);
                self.handle_completion(&hash, selected_bytes).await;
            }

            // 7. Sync seeding stats back to the download manager so the UI shows them.
            let seed_stats = self.seeding_engine.get_stats().await;
            {
                let seed_hashes: std::collections::HashSet<&str> =
                    seed_stats.iter().map(|s| s.info_hash.as_str()).collect();
                let arc = self.download_manager.tasks_arc();
                let mut tasks = arc.write().await;

                // Zero stale upload speed for seeding tasks not in the engine.
                for (hash, task) in tasks.iter_mut() {
                    if task.state == DownloadState::Seeding
                        && !seed_hashes.contains(hash.as_str())
                    {
                        task.torrent.upload_speed = 0;
                        task.upload_speed = 0;
                    }
                }

                for ss in &seed_stats {
                    if let Some(task) = tasks.get_mut(&ss.info_hash) {
                        let speed = if let Some((prev, prev_t)) = last_bytes.get(&ss.info_hash) {
                            let elapsed = now.duration_since(*prev_t).as_secs_f64();
                            if elapsed > 0.5 {
                                let delta = ss.uploaded.saturating_sub(*prev);
                                (delta as f64 / elapsed) as u64
                            } else {
                                task.torrent.upload_speed
                            }
                        } else {
                            0
                        };
                        // Refresh the sample every tick (not only when bytes
                        // changed) so a resumed upload after an idle gap isn't
                        // measured against a stale timestamp — matching the
                        // download-speed path.
                        last_bytes.insert(ss.info_hash.clone(), (ss.uploaded, now));

                        task.torrent.uploaded = ss.uploaded;
                        task.torrent.upload_speed = speed;
                        task.torrent.peers = ss.peer_count as usize;
                    }
                }

                // Drop rate-tracking entries for torrents that are no longer
                // downloading or seeding, so this map doesn't grow unbounded
                // over a long-running process as torrents cycle out.
                last_bytes.retain(|hash, _| {
                    active_sessions.contains_key(hash) || seed_hashes.contains(hash.as_str())
                });
            }
        }
    }

    /// Transition a completed download to Seeding.
    async fn handle_completion(&self, info_hash: &str, selected_bytes: u64) {
        // Phase 1 — update task state (brief write lock).
        let seed_entry = {
            let arc = self.download_manager.tasks_arc();
            let mut tasks = arc.write().await;
            if let Some(task) = tasks.get_mut(info_hash) {
                task.torrent.mark_completed_selective(selected_bytes);
                task.torrent.status = TorrentStatus::Seeding;
                task.state = DownloadState::Seeding;
                task.torrent.download_speed = 0;
                task.torrent.upload_speed = 0;
                task.download_speed = 0;
                let move_outcome = DownloadManager::maybe_move_completed(task);
                let entry = Self::create_seed_entry(task);
                // Free heavy metadata now that downloading is done. Only the
                // piece hashes go: the file list stays (see
                // `strip_seeding_metadata`) so probes and retries keep
                // resolving the on-disk layout.
                DownloadManager::strip_seeding_metadata(task);
                if move_outcome != MoveOutcome::Moved {
                    tracing::warn!(
                        "Completion-time move for {} did not settle ({move_outcome:?}); \
                         pending move will be retried by the startup check, sweep, or poll",
                        task.torrent.name,
                    );
                }
                entry
            } else {
                None
            }
        }; // lock released

        // Phase 2 — register with seeding engine (no lock held).
        if let Some(entry) = seed_entry {
            tracing::info!(
                "Download complete for {} — registering for seeding",
                entry.metadata.name,
            );

            // Announce as a seeder on DHT.
            if let Some(ref dht) = self.dht {
                let listen_port = self.seeding_engine.port().await;
                let port = if listen_port > 0 { listen_port } else { 6881 };
                dht.announce_async(entry.info_hash_bytes, port).await;
            }

            self.seeding_engine.add(entry).await;
        }

        let _ = self
            .event_tx
            .send(DownloadEvent::DownloadCompleted(info_hash.to_string()));
    }

    fn create_seed_entry(task: &DownloadTask) -> Option<SeedEntry> {
        let bytes: [u8; 20] = match info_hash_to_bytes(&task.torrent.info_hash) {
            Some(b) => b,
            _ => return None,
        };

        Some(SeedEntry {
            info_hash: task.torrent.info_hash.clone(),
            info_hash_bytes: bytes,
            metadata: Arc::new(task.torrent.metadata.clone()),
            save_path: task.torrent.save_path.clone(),
            trackers: task.torrent.trackers.clone(),
            total_size: task.torrent.metadata.total_size,
            uploaded: Arc::new(RwLock::new(task.torrent.uploaded)),
            peer_count: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        })
    }
}

// ═══════════════════════════════════════════════════════════════════
//  Metadata Fetcher  (BEP 9 — magnet link metadata exchange)
// ═══════════════════════════════════════════════════════════════════

/// How many consecutive BEP 9 fetch failures a torrent gets before it is
/// parked in `Error`. Without a cap a magnet whose swarm is dead is retried
/// every orchestration tick forever, and a backlog of such magnets starves
/// the fetch budget for the one the user just added.
/// Aborts the peer-discovery tasks however `MetadataFetcher::fetch` exits.
///
/// Dropping a `JoinHandle` detaches the task rather than cancelling it, so the
/// early returns in `fetch` used to leave a tracker announce loop and a DHT
/// query running into the next attempt — duplicate announces for the same info
/// hash, one extra pair per retry.
struct AbortOnDrop(Vec<tokio::task::JoinHandle<()>>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        for handle in &self.0 {
            handle.abort();
        }
    }
}

const MAX_METADATA_ATTEMPTS: u32 = 6;

/// Backoff between metadata-fetch attempts: 30s, 1m, 2m, 4m, 8m, 16m.
fn metadata_backoff(attempts: u32) -> Duration {
    Duration::from_secs(30u64 << attempts.min(5))
}

/// Failure bookkeeping for one torrent's metadata fetches.
#[derive(Debug, Clone, Copy)]
struct MetadataRetry {
    attempts: u32,
    next_attempt: Instant,
}

/// Fetches torrent metadata from peers for magnet links using BEP 9.
///
/// Connects to peers discovered via trackers and DHT, performs the
/// BEP 10 extension handshake, then requests all metadata pieces
/// via the `ut_metadata` extension.
///
/// Used both by the engine's magnet-promotion loop and by the
/// `/api/torrents/{hash}/refresh-metadata` route to recover piece
/// hashes for torrents whose DB record has been stripped.
pub struct MetadataFetcher {
    info_hash: String,
    info_hash_bytes: [u8; 20],
    trackers: Vec<String>,
    peer_id: [u8; 20],
    listen_port: u16,
    http_client: reqwest::Client,
    dht: Option<Arc<DhtNode>>,
    running: Arc<AtomicBool>,
    known_peers: Arc<StdMutex<HashSet<SocketAddr>>>,
}

impl MetadataFetcher {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        info_hash: String,
        info_hash_bytes: [u8; 20],
        trackers: Vec<String>,
        peer_id: [u8; 20],
        listen_port: u16,
        http_client: reqwest::Client,
        dht: Option<Arc<DhtNode>>,
    ) -> Self {
        Self {
            info_hash,
            info_hash_bytes,
            trackers,
            peer_id,
            listen_port,
            http_client,
            dht,
            running: Arc::new(AtomicBool::new(true)),
            known_peers: Arc::new(StdMutex::new(HashSet::new())),
        }
    }

    pub fn stop(&self) {
        self.running.store(false, Ordering::Relaxed);
    }

    /// Attempt to fetch the metadata. Returns the parsed `TorrentMetadata`
    /// on success, or `None` if the fetcher was stopped or no peer
    /// provided valid metadata within the timeout.
    pub async fn fetch(&self) -> Option<TorrentMetadata> {
        // Discover peers from trackers and DHT concurrently.
        let tracker_handle = {
            let info_hash = self.info_hash.clone();
            let trackers = self.trackers.clone();
            let peer_id = self.peer_id;
            let listen_port = self.listen_port;
            let http_client = self.http_client.clone();
            let known_peers = self.known_peers.clone();
            let running = self.running.clone();
            tokio::spawn(async move {
                let mut client = TrackerClient::with_client(
                    info_hash, trackers, Some(http_client),
                );
                client.set_peer_id(peer_id);
                client.set_port(listen_port);
                client.set_stats(0, 0, u64::MAX);

                for attempt in 0..3 {
                    if !running.load(Ordering::Relaxed) { break; }
                    if attempt > 0 {
                        tokio::time::sleep(Duration::from_secs(5)).await;
                    }
                    match client.announce(AnnounceEvent::Started).await {
                        Ok(resp) => {
                            let mut kp = known_peers.lock().unwrap();
                            for peer in resp.peers {
                                kp.insert(peer);
                            }
                            if !kp.is_empty() { break; }
                        }
                        Err(e) => {
                            tracing::debug!("Metadata fetch tracker error: {:#}", e);
                        }
                    }
                }
            })
        };

        let dht_handle = if let Some(ref dht) = self.dht {
            let dht = dht.clone();
            let info_hash_bytes = self.info_hash_bytes;
            let known_peers = self.known_peers.clone();
            Some(tokio::spawn(async move {
                let peers = dht.get_peers_async(info_hash_bytes, Duration::from_secs(15)).await;
                let mut kp = known_peers.lock().unwrap();
                for peer in peers {
                    kp.insert(peer);
                }
            }))
        } else {
            None
        };

        // Every exit below — stopped, no peers, no peer served metadata, or
        // success — must cancel these two tasks.
        let mut discovery = vec![tracker_handle];
        if let Some(h) = dht_handle {
            discovery.push(h);
        }
        let _discovery_guard = AbortOnDrop(discovery);

        // Wait for peer discovery (with timeout).
        let _ = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                if !self.running.load(Ordering::Relaxed) { break; }
                let count = self.known_peers.lock().unwrap().len();
                if count > 0 { break; }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        }).await;

        if !self.running.load(Ordering::Relaxed) {
            return None;
        }

        let peers: Vec<SocketAddr> = {
            let kp = self.known_peers.lock().unwrap();
            kp.iter().copied().take(30).collect()
        };

        if peers.is_empty() {
            tracing::warn!(
                "No peers found for metadata fetch of {}",
                self.info_hash,
            );
            return None;
        }

        tracing::info!(
            "Fetching metadata for {} from {} peer(s)",
            self.info_hash,
            peers.len(),
        );

        // Try peers one at a time until we get valid metadata.
        for addr in &peers {
            if !self.running.load(Ordering::Relaxed) {
                return None;
            }
            match self.try_fetch_from_peer(*addr).await {
                Ok(meta) => return Some(meta),
                Err(e) => {
                    tracing::debug!(
                        "Metadata fetch from {} failed for {}: {:#}",
                        addr, self.info_hash, e,
                    );
                }
            }
        }

        tracing::warn!(
            "Failed to fetch metadata from any peer for {}",
            self.info_hash,
        );
        None
    }

    async fn try_fetch_from_peer(&self, addr: SocketAddr) -> Result<TorrentMetadata> {
        let mut stream = tokio::time::timeout(
            PEER_CONNECT_TIMEOUT,
            TcpStream::connect(addr),
        ).await
        .context("Connection timeout")?
        .context("Connect failed")?;
        stream.set_nodelay(true)?;

        // BT handshake.
        let our_hs = Handshake::new(self.info_hash_bytes, self.peer_id);
        stream.write_all(&our_hs.serialize()).await?;
        stream.flush().await?;

        let mut hs_buf = [0u8; 68];
        tokio::time::timeout(PEER_CONNECT_TIMEOUT, stream.read_exact(&mut hs_buf))
            .await
            .context("Handshake timeout")?
            .context("Read handshake")?;

        let peer_hs = Handshake::deserialize(&hs_buf)?;
        if peer_hs.info_hash != self.info_hash_bytes {
            anyhow::bail!("Info hash mismatch");
        }
        if !peer_hs.supports_extensions() {
            anyhow::bail!("Peer does not support BEP 10 extensions");
        }

        // Send our extension handshake.
        let ext_payload = build_extension_handshake(None, false);
        send_msg_raw(&mut stream, &Message::Extended {
            id: 0,
            data: ext_payload,
        }).await?;

        let mut buf_stream = BufReader::new(stream);

        // Read messages until we get the extension handshake from peer.
        let (peer_ut_metadata_id, metadata_size) = tokio::time::timeout(
            Duration::from_secs(30),
            self.wait_for_ext_handshake(&mut buf_stream),
        ).await
        .context("Timeout waiting for extension handshake")?
        .context("Extension handshake")?;

        let num_pieces = metadata_size.div_ceil(METADATA_PIECE_SIZE);
        let mut metadata_buf = vec![0u8; metadata_size];
        let mut have_pieces = vec![false; num_pieces];

        // Request all metadata pieces.
        for piece in 0..num_pieces {
            let req = build_metadata_request(piece);
            send_msg(
                &mut buf_stream,
                &Message::Extended {
                    id: peer_ut_metadata_id,
                    data: req,
                },
            ).await?;
        }

        // Receive metadata pieces.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        while have_pieces.iter().any(|&h| !h) {
            if tokio::time::Instant::now() > deadline {
                anyhow::bail!("Timeout collecting metadata pieces");
            }
            if !self.running.load(Ordering::Relaxed) {
                anyhow::bail!("Stopped");
            }

            let msg = tokio::time::timeout(Duration::from_secs(30), recv_msg(&mut buf_stream))
                .await
                .context("Recv timeout")?
                .context("Recv message")?;

            match msg {
                Message::Extended { id, data } if id == UT_METADATA_ID => {
                    let (msg_type, piece, _total, payload) =
                        parse_metadata_message(&data)?;
                    match msg_type {
                        METADATA_DATA => {
                            if piece >= num_pieces {
                                continue;
                            }
                            let offset = piece * METADATA_PIECE_SIZE;
                            let end = (offset + payload.len()).min(metadata_size);
                            let copy_len = end - offset;
                            metadata_buf[offset..offset + copy_len]
                                .copy_from_slice(&payload[..copy_len]);
                            have_pieces[piece] = true;
                        }
                        METADATA_REJECT => {
                            anyhow::bail!("Peer rejected metadata request for piece {}", piece);
                        }
                        _ => {}
                    }
                }
                _ => {
                    // Ignore non-metadata messages during fetch.
                }
            }
        }

        // Validate and parse the info dict.
        TorrentParser::parse_info_dict(&metadata_buf, &self.info_hash)
    }

    /// Wait for the peer's extension handshake and extract ut_metadata
    /// ID and metadata_size.
    async fn wait_for_ext_handshake(
        &self,
        stream: &mut BufReader<TcpStream>,
    ) -> Result<(u8, usize)> {
        for _ in 0..50 {
            let msg = recv_msg(stream).await?;
            if let Message::Extended { id: 0, data } = msg {
                let hs = parse_extension_handshake(&data)?;
                let ut_meta_id = hs.m.get("ut_metadata")
                    .copied()
                    .context("Peer does not support ut_metadata")?;
                let meta_size = hs.metadata_size
                    .context("Peer did not provide metadata_size")?;
                if meta_size == 0 || meta_size > 10 * 1024 * 1024 {
                    anyhow::bail!("Invalid metadata_size: {}", meta_size);
                }
                return Ok((ut_meta_id, meta_size));
            }
        }
        anyhow::bail!("Never received extension handshake")
    }
}

/// RAII guard that decrements an atomic counter when dropped.
struct PeerCountGuard(Arc<AtomicU64>);

impl Drop for PeerCountGuard {
    fn drop(&mut self) {
        let prev = self.0.fetch_sub(1, Ordering::Relaxed);
        if prev == 0 {
            self.0.store(0, Ordering::Relaxed);
        }
    }
}

// ═══════════════════════════════════════════════════════════════════
//  Torrent Session  (per-torrent download coordinator)
// ═══════════════════════════════════════════════════════════════════

/// Connection history for one known peer address.
#[derive(Debug, Clone, Copy, Default)]
struct PeerRecord {
    /// Consecutive connections that delivered no data.
    failures: u32,
    /// Whether the most recent connection delivered data.
    useful: bool,
    last_attempt: Option<Instant>,
    /// Not eligible for another attempt before this time.
    retry_at: Option<Instant>,
}

/// Peers learned from trackers / DHT / PeX, with enough history to rotate
/// through them. Most addresses in a large swarm are unreachable, so picking
/// without memory lets the same dead peers occupy every slot forever.
#[derive(Default)]
struct PeerBook {
    peers: HashMap<SocketAddr, PeerRecord>,
}

impl PeerBook {
    /// Add an address; a peer already known keeps its history.
    fn insert(&mut self, addr: SocketAddr) {
        self.peers.entry(addr).or_default();
    }

    fn len(&self) -> usize {
        self.peers.len()
    }

    /// Backoff after consecutive failures: 30s, 1m, 2m, 4m, 8m, then 16m.
    fn backoff(failures: u32) -> Duration {
        Duration::from_secs(30u64 << failures.saturating_sub(1).min(5))
    }

    /// Pick up to `max` eligible peers: fewest failures first, then peers that
    /// delivered data last time, then never-tried / least recently tried.
    fn candidates(
        &self,
        now: Instant,
        connected: &HashSet<SocketAddr>,
        max: usize,
    ) -> Vec<SocketAddr> {
        let mut eligible: Vec<(&SocketAddr, &PeerRecord)> = self
            .peers
            .iter()
            .filter(|(a, r)| !connected.contains(a) && r.retry_at.is_none_or(|t| t <= now))
            .collect();
        eligible.sort_unstable_by_key(|(_, r)| (r.failures, !r.useful, r.last_attempt));
        eligible.into_iter().take(max).map(|(a, _)| *a).collect()
    }

    fn record_attempt(&mut self, addr: SocketAddr, now: Instant) {
        self.peers.entry(addr).or_default().last_attempt = Some(now);
    }

    /// Record how a connection ended and schedule the earliest retry.
    fn record_result(&mut self, addr: SocketAddr, delivered: bool, now: Instant) {
        let rec = self.peers.entry(addr).or_default();
        rec.useful = delivered;
        rec.failures = if delivered { 0 } else { rec.failures.saturating_add(1) };
        rec.retry_at = Some(now + Self::backoff(rec.failures));
    }
}

struct TorrentSession {
    info_hash: String,
    info_hash_bytes: [u8; 20],
    /// Immutable for the session's lifetime; `Arc` so the per-piece disk
    /// writer can share it into `spawn_blocking` without deep-copying the
    /// file list every piece.
    metadata: Arc<TorrentMetadata>,
    save_path: PathBuf,
    trackers: Vec<String>,
    peer_id: [u8; 20],
    listen_port: u16,
    event_tx: broadcast::Sender<DownloadEvent>,

    /// Shared piece download state.
    piece_tracker: Arc<StdMutex<PieceTracker>>,
    /// Epoch of the task snapshot this session was built from. When
    /// `recheck` bounces an active torrent it bumps the task epoch; the
    /// orchestration loop evicts sessions whose epoch no longer matches
    /// so a fresh session re-verifies the save dir.
    epoch: u64,
    /// Peer addresses learned from trackers / DHT / PeX.
    known_peers: Arc<StdMutex<PeerBook>>,
    /// Currently connected peer addresses (prevents duplicate connections).
    connected_addrs: Arc<StdMutex<HashSet<SocketAddr>>>,
    /// Stop flag.
    running: Arc<AtomicBool>,
    /// Live stats.
    peer_count: Arc<AtomicU64>,
    seed_count: Arc<AtomicU64>,
    /// Shared HTTP client for tracker announces.
    http_client: reqwest::Client,
    /// DHT node for peer discovery (None if DHT is disabled).
    dht: Option<Arc<DhtNode>>,
    /// Config snapshot flags.
    enable_pex: bool,
    /// Shared bandwidth limiters; the peer loop gates received blocks through
    /// this torrent's download handle.
    bandwidth: Arc<super::Bandwidth>,
}

impl TorrentSession {
    #[allow(clippy::too_many_arguments)]
    fn new(
        info_hash: String,
        info_hash_bytes: [u8; 20],
        metadata: TorrentMetadata,
        save_path: PathBuf,
        trackers: Vec<String>,
        peer_id: [u8; 20],
        listen_port: u16,
        event_tx: broadcast::Sender<DownloadEvent>,
        http_client: reqwest::Client,
        dht: Option<Arc<DhtNode>>,
        enable_pex: bool,
        bandwidth: Arc<super::Bandwidth>,
    ) -> Self {
        let piece_tracker = PieceTracker::new(&metadata);
        Self {
            info_hash,
            info_hash_bytes,
            metadata: Arc::new(metadata),
            save_path,
            trackers,
            peer_id,
            listen_port,
            event_tx,
            epoch: 0,
            piece_tracker: Arc::new(StdMutex::new(piece_tracker)),
            known_peers: Arc::new(StdMutex::new(PeerBook::default())),
            connected_addrs: Arc::new(StdMutex::new(HashSet::new())),
            running: Arc::new(AtomicBool::new(true)),
            peer_count: Arc::new(AtomicU64::new(0)),
            seed_count: Arc::new(AtomicU64::new(0)),
            http_client,
            dht,
            enable_pex,
            bandwidth,
        }
    }

    fn stop(&self) {
        self.running.store(false, Ordering::Relaxed);
    }

    /// Hash-verify pieces already on disk (for resumed downloads).
    ///
    /// Processes pieces in small batches to avoid spawning thousands of
    /// tasks upfront (each would capture cloned metadata and a future
    /// state, consuming megabytes per session with 100+ sessions).
    async fn initial_verify(&self, metadata: &TorrentMetadata, save_path: &Path) {
        tracing::info!(
            "Verifying existing pieces for {} …",
            self.metadata.name
        );

        let verified_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));

        let files = Arc::new(metadata.files.clone());
        let name = Arc::new(metadata.name.clone());
        let save_path = Arc::new(save_path.to_path_buf());

        const BATCH: usize = 64;
        for chunk_start in (0..metadata.num_pieces).step_by(BATCH) {
            if !self.running.load(Ordering::Relaxed) {
                break;
            }

            let chunk_end = (chunk_start + BATCH).min(metadata.num_pieces);
            let mut handles = Vec::with_capacity(chunk_end - chunk_start);

            for piece_idx in chunk_start..chunk_end {
                let piece_tracker = self.piece_tracker.clone();
                let running = self.running.clone();
                let verified_cnt = verified_count.clone();
                let files = files.clone();
                let name = name.clone();
                let save_path = save_path.clone();

                let piece_length = metadata.piece_length;
                let total_size = metadata.total_size;
                let num_pieces = metadata.num_pieces;
                let is_single = metadata.is_single_file;
                let expected_hash = metadata.piece_hashes.get(piece_idx).copied();

                handles.push(tokio::spawn(async move {
                    if !running.load(Ordering::Relaxed) {
                        return;
                    }

                    let expected = match expected_hash {
                        Some(h) => h,
                        None => return,
                    };

                    let data = match read_piece_from_disk_inner(
                        piece_idx, piece_length, total_size, num_pieces,
                        files, name, is_single, save_path,
                    ).await {
                        Ok(d) => d,
                        Err(_) => return,
                    };

                    let hash: [u8; 20] = Sha1::digest(&data).into();
                    if hash == expected {
                        let mut tracker = piece_tracker.lock().unwrap();
                        tracker.mark_verified(piece_idx);
                        verified_cnt.fetch_add(1, Ordering::Relaxed);
                    }
                }));
            }

            for h in handles {
                let _ = h.await;
            }
            tokio::task::yield_now().await;
        }

        let verified = verified_count.load(Ordering::Relaxed);
        tracing::info!(
            "Verified {}/{} existing pieces for {}",
            verified,
            metadata.num_pieces,
            self.metadata.name,
        );
    }

    /// Main session entry point — spawns tracker + peer-connector loops.
    async fn run(self: Arc<Self>) {
        let s1 = self.clone();
        tokio::spawn(async move { s1.tracker_loop().await });

        let s2 = self.clone();
        tokio::spawn(async move { s2.peer_connector_loop().await });
    }

    // ── tracker ─────────────────────────────────────────────────

    async fn tracker_loop(self: Arc<Self>) {
        tokio::time::sleep(TRACKER_INITIAL_DELAY).await;
        let mut first = true;

        while self.running.load(Ordering::Relaxed) {
            let complete = {
                let t = self.piece_tracker.lock().unwrap();
                t.is_complete()
            };
            if complete {
                break;
            }

            let event = if first {
                first = false;
                AnnounceEvent::Started
            } else {
                AnnounceEvent::None
            };

            let (left, downloaded) = {
                let t = self.piece_tracker.lock().unwrap();
                (t.total_size - t.verified_bytes, t.verified_bytes)
            };

            let mut client =
                TrackerClient::with_client(self.info_hash.clone(), self.trackers.clone(), Some(self.http_client.clone()));
            client.set_peer_id(self.peer_id);
            client.set_port(self.listen_port);
            client.set_stats(0, downloaded, left);

            // Default re-announce interval; overridden by whatever the tracker
            // asks for so we don't hammer (and get banned by) trackers that
            // mandate a longer minimum interval.
            let mut reannounce = TRACKER_REANNOUNCE;

            match client.announce(event).await {
                Ok(resp) => {
                    if !resp.peers.is_empty() {
                        let mut known = self.known_peers.lock().unwrap();
                        for peer in &resp.peers {
                            known.insert(*peer);
                        }
                        tracing::info!(
                            "Tracker returned {} peers for {} ({} total known)",
                            resp.peers.len(),
                            self.metadata.name,
                            known.len(),
                        );
                    }
                    // Respect the tracker-supplied interval, clamped to a sane
                    // window so a hostile value can't stall or hammer us.
                    if resp.interval > 0 {
                        let secs = (resp.interval as u64).clamp(60, 3600);
                        reannounce = Duration::from_secs(secs);
                    }
                    let _ = self.event_tx.send(DownloadEvent::TrackerResponse {
                        info_hash: self.info_hash.clone(),
                        peers: resp.peers.len(),
                    });
                }
                Err(e) => {
                    tracing::warn!(
                        "Tracker announce failed for {}: {:#}",
                        self.metadata.name,
                        e,
                    );
                }
            }

            // DHT peer discovery (runs alongside tracker announces).
            if let Some(ref dht) = self.dht {
                let peers = dht.get_peers_async(
                    self.info_hash_bytes,
                    Duration::from_secs(15),
                ).await;
                if !peers.is_empty() {
                    let mut known = self.known_peers.lock().unwrap();
                    let before = known.len();
                    for peer in &peers {
                        known.insert(*peer);
                    }
                    tracing::info!(
                        "DHT returned {} peers for {} ({} new, {} total known)",
                        peers.len(),
                        self.metadata.name,
                        known.len() - before,
                        known.len(),
                    );
                }
            }

            tokio::time::sleep(reannounce).await;
        }
    }

    // ── peer connector ──────────────────────────────────────────

    async fn peer_connector_loop(self: Arc<Self>) {
        // Give the tracker a head-start to discover peers.
        tokio::time::sleep(Duration::from_secs(5)).await;

        while self.running.load(Ordering::Relaxed) {
            let complete = {
                let t = self.piece_tracker.lock().unwrap();
                t.is_complete()
            };
            if complete {
                break;
            }

            // Includes connections still being established.
            let current = self.connected_addrs.lock().unwrap().len();
            if current >= MAX_PEERS_PER_TORRENT {
                tokio::time::sleep(Duration::from_secs(5)).await;
                continue;
            }

            let to_connect: Vec<SocketAddr> = {
                let known = self.known_peers.lock().unwrap();
                let connected = self.connected_addrs.lock().unwrap();
                known.candidates(Instant::now(), &connected, MAX_PEERS_PER_TORRENT - current)
            };

            if to_connect.is_empty() {
                tokio::time::sleep(Duration::from_secs(10)).await;
                continue;
            }

            for addr in to_connect {
                if !self.running.load(Ordering::Relaxed) {
                    break;
                }

                {
                    let mut connected = self.connected_addrs.lock().unwrap();
                    if connected.len() >= MAX_PEERS_PER_TORRENT {
                        break;
                    }
                    connected.insert(addr);
                }
                self.known_peers.lock().unwrap().record_attempt(addr, Instant::now());

                let s = self.clone();
                tokio::spawn(async move {
                    let delivered = AtomicBool::new(false);
                    if let Err(e) = s.run_peer(addr, &delivered).await {
                        tracing::debug!("Peer {} ({}): {:#}", addr, s.metadata.name, e);
                    }
                    // Record the result before freeing the address, so the
                    // connector can't re-pick it without its backoff.
                    s.known_peers.lock().unwrap().record_result(
                        addr,
                        delivered.load(Ordering::Relaxed),
                        Instant::now(),
                    );
                    s.connected_addrs.lock().unwrap().remove(&addr);
                    let _ = s.event_tx.send(DownloadEvent::PeerDisconnected {
                        info_hash: s.info_hash.clone(),
                        peer_addr: addr.to_string(),
                    });
                });
            }

            tokio::time::sleep(Duration::from_secs(3)).await;
        }
    }

    // ── single peer lifecycle ───────────────────────────────────

    /// `delivered` is set once the peer has sent us at least one block.
    async fn run_peer(&self, addr: SocketAddr, delivered: &AtomicBool) -> Result<()> {
        // 1. TCP connect.
        let mut stream = tokio::time::timeout(
            PEER_CONNECT_TIMEOUT,
            TcpStream::connect(addr),
        )
        .await
        .context("Connection timeout")?
        .context("Connect failed")?;
        stream.set_nodelay(true)?;

        // 2. Handshake.
        let our_hs = Handshake::new(self.info_hash_bytes, self.peer_id);
        stream.write_all(&our_hs.serialize()).await?;
        stream.flush().await?;

        let mut hs_buf = [0u8; 68];
        tokio::time::timeout(PEER_CONNECT_TIMEOUT, stream.read_exact(&mut hs_buf))
            .await
            .context("Handshake timeout")?
            .context("Read handshake")?;

        let peer_hs = Handshake::deserialize(&hs_buf)?;
        if peer_hs.info_hash != self.info_hash_bytes {
            anyhow::bail!("Info hash mismatch");
        }

        let peer_ext = peer_hs.supports_extensions();

        self.peer_count.fetch_add(1, Ordering::Relaxed);
        let _peer_guard = PeerCountGuard(self.peer_count.clone());
        let _ = self.event_tx.send(DownloadEvent::PeerConnected {
            info_hash: self.info_hash.clone(),
            peer_addr: addr.to_string(),
        });

        tracing::debug!("Connected to peer {} for {}", addr, self.metadata.name);

        // 3. If both sides support BEP 10, send our extension handshake.
        if peer_ext {
            let dht_port = self.dht.as_ref().map(|d| d.port());
            let ext_payload = build_extension_handshake(dht_port, self.enable_pex);
            send_msg_raw(&mut stream, &Message::Extended {
                id: 0,
                data: ext_payload,
            }).await?;
        }

        // 4. Send our bitfield.
        let bf = {
            let t = self.piece_tracker.lock().unwrap();
            t.bitfield()
        };
        send_msg_raw(&mut stream, &Message::Bitfield(bf)).await?;

        // 5. Wrap in BufReader for cancellation-safe reads, then enter message loop.
        let mut buf_stream = BufReader::new(stream);
        self.peer_message_loop(&mut buf_stream, addr, delivered).await
    }

    /// The core per-peer message loop.
    ///
    /// NOTE: No tokio::select! — read_exact is not cancellation-safe.
    /// When select! cancels a partial read_exact, bytes are consumed from the
    /// TCP stream and lost, causing message framing to go out of sync.
    /// Instead, we wait on `fill_buf` (which is cancellation-safe) with a short
    /// tick, and only call recv_msg once bytes are available.
    async fn peer_message_loop(
        &self,
        stream: &mut BufReader<TcpStream>,
        addr: SocketAddr,
        delivered: &AtomicBool,
    ) -> Result<()> {
        let mut peer_choking = true;
        let mut am_interested = false;
        let mut peer_bitfield: Vec<u8> = Vec::new();
        let is_seed = Arc::new(AtomicBool::new(false));
        let pending: Arc<StdMutex<Vec<BlockRequest>>> = Arc::new(StdMutex::new(Vec::new()));
        let mut last_keepalive = tokio::time::Instant::now();
        let mut last_message = Instant::now();
        // Last time a block arrived, or the pipeline went from empty to busy.
        let mut last_block_progress = Instant::now();

        // Download throttle: resolved once per peer connection (not per block).
        // Awaiting it on each received block caps this torrent's (and, via the
        // global limiter, the whole app's) download rate.
        let dl_throttle = self.bandwidth.download_handle(&self.info_hash).await;

        // BEP 10 / PeX / BEP 9 per-peer state
        let mut peer_pex_id: Option<u8> = None;
        let mut peer_ut_metadata_id: Option<u8> = None;
        let mut pex_peers_sent: HashSet<SocketAddr> = HashSet::new();
        let mut last_pex_send = Instant::now();

        struct SeedGuard {
            counter: Arc<AtomicU64>,
            is_seed: Arc<AtomicBool>,
        }
        impl Drop for SeedGuard {
            fn drop(&mut self) {
                if self.is_seed.load(Ordering::Relaxed) {
                    let prev = self.counter.fetch_sub(1, Ordering::Relaxed);
                    if prev == 0 {
                        self.counter.store(0, Ordering::Relaxed);
                    }
                }
            }
        }
        let _seed_guard = SeedGuard {
            counter: self.seed_count.clone(),
            is_seed: is_seed.clone(),
        };

        struct PendingGuard {
            pending: Arc<StdMutex<Vec<BlockRequest>>>,
            piece_tracker: Arc<StdMutex<PieceTracker>>,
        }
        impl Drop for PendingGuard {
            fn drop(&mut self) {
                let pending = self.pending.lock().unwrap();
                if !pending.is_empty() {
                    let mut t = self.piece_tracker.lock().unwrap();
                    for req in pending.iter() {
                        t.cancel_block(req.piece_idx, req.offset);
                    }
                }
            }
        }
        let _pending_guard = PendingGuard {
            pending: pending.clone(),
            piece_tracker: self.piece_tracker.clone(),
        };

        loop {
            // Stop flag.
            if !self.running.load(Ordering::Relaxed) {
                return Ok(());
            }

            // Check completion.
            let complete = {
                let t = self.piece_tracker.lock().unwrap();
                t.is_complete()
            };
            if complete {
                let _ = send_msg(stream, &Message::NotInterested).await;
                return Ok(());
            }

            // Cancel requests another peer already satisfied (endgame).
            let obsolete: Vec<BlockRequest> = {
                let mut p = pending.lock().unwrap();
                let t = self.piece_tracker.lock().unwrap();
                let (keep, done) = p.drain(..).partition(|r| t.is_block_needed(r));
                *p = keep;
                done
            };
            for req in obsolete {
                send_msg(
                    stream,
                    &Message::Cancel {
                        index: req.piece_idx as u32,
                        begin: req.offset,
                        length: req.length,
                    },
                )
                .await?;
            }

            // Fill the request pipeline when unchoked.
            let pending_len = pending.lock().unwrap().len();
            if !peer_choking && am_interested && pending_len < PIPELINE_DEPTH {
                if pending_len == 0 {
                    last_block_progress = Instant::now();
                }
                let fill = PIPELINE_DEPTH - pending_len;
                for _ in 0..fill {
                    // Record the request as pending *before* sending it: if the
                    // send fails, PendingGuard must release the block or no
                    // other peer would ever be asked for it.
                    let request = {
                        let mut p = pending.lock().unwrap();
                        let mut t = self.piece_tracker.lock().unwrap();
                        t.next_block(
                            |idx| peer_has_piece(&peer_bitfield, idx, is_seed.load(Ordering::Relaxed)),
                            &p,
                        )
                        .map(|req| {
                            let msg = Message::Request {
                                index: req.piece_idx as u32,
                                begin: req.offset,
                                length: req.length,
                            };
                            p.push(req);
                            msg
                        })
                    };
                    match request {
                        Some(msg) => send_msg(stream, &msg).await?,
                        None => break,
                    }
                }
            }

            if !pending.lock().unwrap().is_empty()
                && last_block_progress.elapsed() > REQUEST_STALL_TIMEOUT
            {
                anyhow::bail!("Peer stalled: no block received for outstanding requests");
            }

            // Wait for data, waking periodically to re-check for work.
            // `fill_buf` is cancellation-safe: a timeout here loses no bytes.
            let readable = match tokio::time::timeout(PEER_TICK, stream.fill_buf()).await {
                Ok(buf) => {
                    buf.context("Read")?;
                    true
                }
                Err(_) => false,
            };
            let msg = if readable {
                Some(recv_msg(stream).await)
            } else if last_message.elapsed() > PEER_MSG_TIMEOUT {
                anyhow::bail!("Read timeout");
            } else {
                None
            };

            // Send keepalive if overdue.
            if last_keepalive.elapsed() > Duration::from_secs(90) {
                let _ = send_msg(stream, &Message::KeepAlive).await;
                last_keepalive = tokio::time::Instant::now();
            }

            let Some(msg) = msg else { continue };
            let msg = msg?;
            last_message = Instant::now();
            match msg {
                Message::Bitfield(bf) => {
                    {
                        let mut t = self.piece_tracker.lock().unwrap();
                        t.update_availability(&bf, true);
                    }
                    let seed = bitfield_has_all(&bf, self.metadata.num_pieces);
                    is_seed.store(seed, Ordering::Relaxed);
                    if seed {
                        self.seed_count.fetch_add(1, Ordering::Relaxed);
                    }
                    peer_bitfield = bf;

                    if !am_interested {
                        let dominated = {
                            let t = self.piece_tracker.lock().unwrap();
                            t.peer_has_needed_pieces(|idx| {
                                peer_has_piece(&peer_bitfield, idx, seed)
                            })
                        };
                        if dominated {
                            send_msg(stream, &Message::Interested).await?;
                            am_interested = true;
                        }
                    }
                }
                Message::Have { index } => {
                    let idx = index as usize;
                    let byte_idx = idx / 8;
                    let bit_idx = 7 - (idx % 8);
                    if byte_idx >= peer_bitfield.len() {
                        peer_bitfield.resize(byte_idx + 1, 0);
                    }
                    peer_bitfield[byte_idx] |= 1 << bit_idx;

                    {
                        let mut t = self.piece_tracker.lock().unwrap();
                        if idx < t.availability.len() {
                            t.availability[idx] += 1;
                        }
                    }

                    if !am_interested {
                        let dominated = {
                            let t = self.piece_tracker.lock().unwrap();
                            idx < t.num_pieces && t.states[idx] != PieceDlState::Verified
                        };
                        if dominated {
                            send_msg(stream, &Message::Interested).await?;
                            am_interested = true;
                        }
                    }
                }
                Message::Unchoke => {
                    peer_choking = false;
                    tracing::debug!("Peer {} unchoked us for {}", addr, self.metadata.name);
                }
                Message::Choke => {
                    peer_choking = true;
                    {
                        let mut p = pending.lock().unwrap();
                        let mut t = self.piece_tracker.lock().unwrap();
                        for req in p.iter() {
                            t.cancel_block(req.piece_idx, req.offset);
                        }
                        p.clear();
                    }
                }
                Message::Piece { index, begin, data } => {
                    // Throttle to the configured download rate (per-torrent
                    // then global). Sustained-average: we wait after receiving
                    // the block, which slows how fast new blocks are requested.
                    dl_throttle.consume(data.len() as u64).await;
                    last_block_progress = Instant::now();
                    delivered.store(true, Ordering::Relaxed);

                    let piece_idx = index as usize;
                    let offset = begin;

                    // Remove matching request from pipeline.
                    pending.lock().unwrap().retain(|r| {
                        !(r.piece_idx == piece_idx && r.offset == offset)
                    });

                    // Write block into piece tracker.
                    let piece_complete = {
                        let mut t = self.piece_tracker.lock().unwrap();
                        t.receive_block(piece_idx, offset, &data)
                    };

                    if piece_complete {
                        let piece_data = {
                            let mut t = self.piece_tracker.lock().unwrap();
                            t.take_piece_buffer(piece_idx)
                        };

                        let valid = if let Some(ref d) = piece_data {
                            let hash: [u8; 20] = Sha1::digest(d).into();
                            let mut t = self.piece_tracker.lock().unwrap();
                            let ok = t.hash_matches(piece_idx, &hash);
                            if !ok {
                                t.reset_piece(piece_idx);
                            }
                            ok
                        } else {
                            false
                        };

                        if valid {
                            // Write first, then mark verified: otherwise the
                            // torrent can complete (and be moved) without its
                            // last piece, or despite a failed write.
                            if let Some(pd) = piece_data {
                                if let Err(e) = write_piece_to_disk(
                                    piece_idx,
                                    pd,
                                    self.metadata.clone(),
                                    &self.save_path,
                                )
                                .await
                                {
                                    tracing::error!(
                                        "Failed to write piece {} for {}: {:#}",
                                        piece_idx, self.metadata.name, e,
                                    );
                                    self.piece_tracker.lock().unwrap().reset_piece(piece_idx);
                                    return Err(e.context("Write piece"));
                                }
                            }
                            self.piece_tracker.lock().unwrap().mark_verified(piece_idx);

                            // Broadcast Have to this peer.
                            let _ = send_msg(stream, &Message::Have { index }).await;

                            let pct = {
                                let t = self.piece_tracker.lock().unwrap();
                                t.progress() * 100.0
                            };
                            tracing::info!(
                                "Piece {}/{} verified for {} ({:.1}%)",
                                piece_idx,
                                self.metadata.num_pieces,
                                self.metadata.name,
                                pct,
                            );
                        } else {
                            tracing::warn!(
                                "Piece {} hash mismatch for {} — will retry",
                                piece_idx, self.metadata.name,
                            );
                        }
                    }
                }
                Message::HaveAll => {
                    // BEP 6: Peer has all pieces — treat as full seed.
                    is_seed.store(true, Ordering::Relaxed);
                    self.seed_count.fetch_add(1, Ordering::Relaxed);
                    let num_pieces = self.metadata.num_pieces;
                    let bf_len = num_pieces.div_ceil(8);
                    peer_bitfield = vec![0xFF; bf_len];
                    {
                        let mut t = self.piece_tracker.lock().unwrap();
                        t.update_availability(&peer_bitfield, true);
                    }

                    if !am_interested {
                        let has_needed = {
                            let t = self.piece_tracker.lock().unwrap();
                            t.peer_has_needed_pieces(|idx| peer_has_piece(&peer_bitfield, idx, true))
                        };
                        if has_needed {
                            send_msg(stream, &Message::Interested).await?;
                            am_interested = true;
                        }
                    }
                }
                Message::HaveNone => {
                    // BEP 6: Peer has no pieces.
                    peer_bitfield.clear();
                }
                Message::RejectRequest { index, begin, length } => {
                    let piece_idx = index as usize;
                    let offset = begin;
                    let mut p = pending.lock().unwrap();
                    if let Some(pos) = p.iter().position(|r| {
                        r.piece_idx == piece_idx && r.offset == offset && r.length == length
                    }) {
                        let req = p.remove(pos);
                        let mut t = self.piece_tracker.lock().unwrap();
                        t.cancel_block(req.piece_idx, req.offset);
                    }
                }
                Message::KeepAlive => {}
                Message::Interested => {}
                Message::NotInterested => {}
                Message::Request { .. } => {
                    // We're leeching; ignore piece requests for now.
                }
                Message::Cancel { .. } => {}
                Message::Port(_port) => {
                    // BEP 5: Peer tells us its DHT port. We could ping their
                    // DHT node here, but for now just log it.
                    tracing::debug!("Peer {} advertises DHT port {}", addr, _port);
                }
                Message::Extended { id: 0, data } => {
                    // BEP 10: Extension handshake from peer.
                    match parse_extension_handshake(&data) {
                        Ok(hs) => {
                            if let Some(&id) = hs.m.get("ut_pex") {
                                peer_pex_id = Some(id);
                                tracing::debug!(
                                    "Peer {} supports ut_pex (id={}), client={:?}",
                                    addr, id, hs.v,
                                );
                            }
                            if let Some(&id) = hs.m.get("ut_metadata") {
                                peer_ut_metadata_id = Some(id);
                            }
                        }
                        Err(e) => {
                            tracing::debug!(
                                "Failed to parse extension handshake from {}: {:#}",
                                addr, e,
                            );
                        }
                    }
                }
                Message::Extended { id, data } if id == UT_METADATA_ID => {
                    // BEP 9: Incoming ut_metadata message (our local ID is 2).
                    if let Ok((msg_type, piece, _total, _payload)) =
                        parse_metadata_message(&data)
                    {
                        if msg_type == METADATA_REQUEST {
                            // We could serve metadata here, but for now reject.
                            let mut reject = Vec::with_capacity(32);
                            reject.push(b'd');
                            reject.extend_from_slice(b"8:msg_typei2e");
                            reject.extend_from_slice(b"5:piecei");
                            reject.extend_from_slice(piece.to_string().as_bytes());
                            reject.push(b'e');
                            reject.push(b'e');
                            if let Some(peer_id) = peer_ut_metadata_id {
                                let _ = send_msg(
                                    stream,
                                    &Message::Extended { id: peer_id, data: reject },
                                ).await;
                            }
                        }
                    }
                }
                Message::Extended { id, data } if id == UT_PEX_ID => {
                    // Incoming ut_pex message (our local ID is always 1).
                    if self.enable_pex {
                        match parse_pex_message(&data) {
                            Ok((added, _dropped)) => {
                                if !added.is_empty() {
                                    let mut known = self.known_peers.lock().unwrap();
                                    let before = known.len();
                                    for peer in &added {
                                        known.insert(*peer);
                                    }
                                    let new_count = known.len() - before;
                                    if new_count > 0 {
                                        tracing::debug!(
                                            "PeX from {}: {} new peers for {} ({} total)",
                                            addr, new_count, self.metadata.name, known.len(),
                                        );
                                    }
                                }
                            }
                            Err(e) => {
                                tracing::debug!(
                                    "Failed to parse PeX from {}: {:#}", addr, e,
                                );
                            }
                        }
                    }
                }
                Message::Extended { .. } => {}
                Message::SuggestPiece { .. } | Message::AllowedFast { .. } => {}
            }

            // ── Periodic PeX send ───────────────────────────────────
            if let Some(pex_id) = peer_pex_id {
                if self.enable_pex
                    && last_pex_send.elapsed() > Duration::from_secs(60)
                {
                    last_pex_send = Instant::now();

                    let current_peers: Vec<SocketAddr> = {
                        let connected = self.connected_addrs.lock().unwrap();
                        connected.iter().copied().collect()
                    };

                    let current_set: HashSet<SocketAddr> = current_peers.iter().copied().collect();
                    let added: Vec<SocketAddr> = current_peers
                        .iter()
                        .filter(|a| !pex_peers_sent.contains(a))
                        .copied()
                        .collect();
                    let dropped: Vec<SocketAddr> = pex_peers_sent
                        .iter()
                        .filter(|a| !current_set.contains(a))
                        .copied()
                        .collect();

                    if !added.is_empty() || !dropped.is_empty() {
                        let payload = build_pex_message(&added, &dropped);
                        let _ = send_msg(
                            stream,
                            &Message::Extended {
                                id: pex_id,
                                data: payload,
                            },
                        ).await;
                        tracing::debug!(
                            "PeX sent to {}: {} added, {} dropped",
                            addr, added.len(), dropped.len(),
                        );
                    }

                    pex_peers_sent = current_set;
                }
            }
        }
    }
}

// ═══════════════════════════════════════════════════════════════════
//  Piece Tracker  (shared piece/block state for a single torrent)
// ═══════════════════════════════════════════════════════════════════

#[derive(Clone, Copy, PartialEq)]
enum PieceDlState {
    Missing,
    Downloading,
    Verified,
}

#[derive(Clone, Copy, PartialEq)]
enum BlockReqState {
    Missing,
    /// Outstanding with this many peers (more than one only in endgame).
    Requested(u8),
    Received,
}

struct ActivePiece {
    buffer: Vec<u8>,
    blocks: Vec<BlockReqState>,
    piece_length: u64,
}

struct BlockRequest {
    piece_idx: usize,
    offset: u32,
    length: u32,
}

struct PieceTracker {
    num_pieces: usize,
    piece_length: u64,
    total_size: u64,
    piece_hashes: Arc<Vec<[u8; 20]>>,

    states: Vec<PieceDlState>,
    active_pieces: HashMap<usize, ActivePiece>,
    availability: Vec<u32>,

    verified_count: usize,
    verified_bytes: u64,

    /// Whether each piece is needed (any overlapping file has priority != Skip).
    selected: Vec<bool>,
    /// Number of selected pieces.
    selected_count: usize,
    /// Total bytes across all selected pieces.
    selected_bytes: u64,
    /// Verified pieces that are also selected.
    verified_selected: usize,
    /// Verified bytes among selected pieces.
    verified_selected_bytes: u64,
}

impl PieceTracker {
    fn new(metadata: &TorrentMetadata) -> Self {
        let mut tracker = Self {
            num_pieces: metadata.num_pieces,
            piece_length: metadata.piece_length,
            total_size: metadata.total_size,
            piece_hashes: metadata.piece_hashes.clone(),
            states: vec![PieceDlState::Missing; metadata.num_pieces],
            active_pieces: HashMap::new(),
            availability: vec![0; metadata.num_pieces],
            verified_count: 0,
            verified_bytes: 0,
            selected: vec![true; metadata.num_pieces],
            selected_count: metadata.num_pieces,
            selected_bytes: metadata.total_size,
            verified_selected: 0,
            verified_selected_bytes: 0,
        };
        tracker.compute_selection(&metadata.files);
        tracker
    }

    /// Recompute which pieces are selected based on file priorities.
    ///
    /// A piece is selected if ANY file overlapping it has priority != Skip.
    /// When no files have Skip priority, all pieces are selected (the common case).
    fn compute_selection(&mut self, files: &[crate::torrent::FileInfo]) {
        // If there are no files (magnet-only), select everything.
        if files.is_empty() {
            self.selected = vec![true; self.num_pieces];
        } else {
            self.selected = vec![false; self.num_pieces];
            for file in files {
                if file.priority != FilePriority::Skip {
                    for idx in file.start_piece..=file.end_piece.min(self.num_pieces.saturating_sub(1)) {
                        self.selected[idx] = true;
                    }
                }
            }
        }

        self.selected_count = 0;
        self.selected_bytes = 0;
        self.verified_selected = 0;
        self.verified_selected_bytes = 0;

        for idx in 0..self.num_pieces {
            if self.selected[idx] {
                self.selected_count += 1;
                self.selected_bytes += self.actual_piece_length(idx);
                if self.states[idx] == PieceDlState::Verified {
                    self.verified_selected += 1;
                    self.verified_selected_bytes += self.actual_piece_length(idx);
                }
            }
        }
    }

    fn actual_piece_length(&self, idx: usize) -> u64 {
        if idx == self.num_pieces - 1 {
            let rem = self.total_size % self.piece_length;
            if rem == 0 {
                self.piece_length
            } else {
                rem
            }
        } else {
            self.piece_length
        }
    }

    /// Mark a piece as already verified (used during initial verify).
    fn mark_verified(&mut self, idx: usize) {
        if idx < self.num_pieces && self.states[idx] != PieceDlState::Verified {
            self.states[idx] = PieceDlState::Verified;
            self.verified_count += 1;
            self.verified_bytes += self.actual_piece_length(idx);
            if self.selected[idx] {
                self.verified_selected += 1;
                self.verified_selected_bytes += self.actual_piece_length(idx);
            }
        }
    }

    /// Update piece availability from a peer's bitfield.
    fn update_availability(&mut self, bitfield: &[u8], increment: bool) {
        for idx in 0..self.num_pieces {
            let byte = idx / 8;
            let bit = 7 - (idx % 8);
            if byte < bitfield.len() && (bitfield[byte] >> bit) & 1 == 1 {
                if increment {
                    self.availability[idx] += 1;
                } else {
                    self.availability[idx] = self.availability[idx].saturating_sub(1);
                }
            }
        }
    }

    /// Returns `true` if the peer has at least one selected piece we still need.
    fn peer_has_needed_pieces(&self, peer_has: impl Fn(usize) -> bool) -> bool {
        (0..self.num_pieces).any(|i| self.selected[i] && self.states[i] != PieceDlState::Verified && peer_has(i))
    }

    /// Build our bitfield (for sending to peers).
    fn bitfield(&self) -> Vec<u8> {
        let n = self.num_pieces.div_ceil(8);
        let mut bf = vec![0u8; n];
        for i in 0..self.num_pieces {
            if self.states[i] == PieceDlState::Verified {
                bf[i / 8] |= 1 << (7 - (i % 8));
            }
        }
        bf
    }

    /// Pick the next block to request.
    ///
    /// Prioritises blocks from pieces already being downloaded (to
    /// finish them quickly), then picks the rarest missing piece. Once every
    /// remaining piece is in progress, falls back to endgame duplicates.
    /// `own_pending` is what the asking peer already has outstanding.
    fn next_block(
        &mut self,
        peer_has: impl Fn(usize) -> bool,
        own_pending: &[BlockRequest],
    ) -> Option<BlockRequest> {
        // 1. Blocks from in-progress pieces.
        let active_indices: Vec<usize> = self.active_pieces.keys().copied().collect();
        for idx in active_indices {
            if !self.selected[idx] || !peer_has(idx) {
                continue;
            }
            if let Some(ap) = self.active_pieces.get(&idx) {
                for (bi, st) in ap.blocks.iter().enumerate() {
                    if *st == BlockReqState::Missing {
                        let offset = bi as u32 * BLOCK_SIZE;
                        let remaining = ap.piece_length as u32 - offset;
                        let length = remaining.min(BLOCK_SIZE);

                        self.active_pieces.get_mut(&idx).unwrap().blocks[bi] =
                            BlockReqState::Requested(1);

                        return Some(BlockRequest {
                            piece_idx: idx,
                            offset,
                            length,
                        });
                    }
                }
            }
        }

        // 2. Pick a new missing piece — rarest first (O(n) scan, no sort).
        let Some(idx) = (0..self.num_pieces)
            .filter(|&i| self.selected[i] && self.states[i] == PieceDlState::Missing && peer_has(i))
            .min_by_key(|&i| self.availability[i])
        else {
            return self.next_endgame_block(peer_has, own_pending);
        };
        let pl = self.actual_piece_length(idx);
        let num_blocks = pl.div_ceil(BLOCK_SIZE as u64) as usize;

        let mut ap = ActivePiece {
            buffer: vec![0u8; pl as usize],
            blocks: vec![BlockReqState::Missing; num_blocks],
            piece_length: pl,
        };
        ap.blocks[0] = BlockReqState::Requested(1);
        self.states[idx] = PieceDlState::Downloading;
        self.active_pieces.insert(idx, ap);

        let length = (pl as u32).min(BLOCK_SIZE);
        Some(BlockRequest {
            piece_idx: idx,
            offset: 0,
            length,
        })
    }

    /// Endgame: with no unstarted pieces left, also request blocks that are
    /// outstanding with other (possibly slow or dead) peers, so a few stuck
    /// peers can't hold up completion. Least-duplicated blocks go first.
    fn next_endgame_block(
        &mut self,
        peer_has: impl Fn(usize) -> bool,
        own_pending: &[BlockRequest],
    ) -> Option<BlockRequest> {
        let unstarted = (0..self.num_pieces)
            .any(|i| self.selected[i] && self.states[i] == PieceDlState::Missing);
        if unstarted {
            return None;
        }

        let (count, piece_idx, bi) = self
            .active_pieces
            .iter()
            .filter(|(idx, _)| self.selected[**idx] && peer_has(**idx))
            .flat_map(|(idx, ap)| {
                ap.blocks.iter().enumerate().filter_map(move |(bi, st)| match st {
                    BlockReqState::Requested(n) if *n < MAX_ENDGAME_REQUESTS => {
                        Some((*n, *idx, bi))
                    }
                    _ => None,
                })
            })
            .filter(|(_, idx, bi)| {
                !own_pending
                    .iter()
                    .any(|r| r.piece_idx == *idx && r.offset == *bi as u32 * BLOCK_SIZE)
            })
            .min()?;

        let ap = self.active_pieces.get_mut(&piece_idx)?;
        ap.blocks[bi] = BlockReqState::Requested(count + 1);
        let offset = bi as u32 * BLOCK_SIZE;
        Some(BlockRequest {
            piece_idx,
            offset,
            length: (ap.piece_length as u32 - offset).min(BLOCK_SIZE),
        })
    }

    /// Whether a requested block is still outstanding (not yet received).
    fn is_block_needed(&self, req: &BlockRequest) -> bool {
        self.active_pieces
            .get(&req.piece_idx)
            .and_then(|ap| ap.blocks.get((req.offset / BLOCK_SIZE) as usize))
            .is_some_and(|st| *st != BlockReqState::Received)
    }

    /// Release one peer's request for a block (e.g. on choke). The block is
    /// up for grabs again once no peer has it outstanding.
    fn cancel_block(&mut self, piece_idx: usize, offset: u32) {
        if let Some(ap) = self.active_pieces.get_mut(&piece_idx) {
            let bi = (offset / BLOCK_SIZE) as usize;
            if let Some(BlockReqState::Requested(n)) = ap.blocks.get(bi).copied() {
                ap.blocks[bi] = if n > 1 {
                    BlockReqState::Requested(n - 1)
                } else {
                    BlockReqState::Missing
                };
            }
        }
    }

    /// Write a received block. Returns `true` when the piece is complete.
    fn receive_block(&mut self, piece_idx: usize, offset: u32, data: &[u8]) -> bool {
        let ap = match self.active_pieces.get_mut(&piece_idx) {
            Some(ap) => ap,
            None => return false,
        };
        let bi = (offset / BLOCK_SIZE) as usize;
        // Endgame duplicates: the first copy wins, and only the block that
        // finishes the piece may report it complete.
        if bi >= ap.blocks.len() || ap.blocks[bi] == BlockReqState::Received {
            return false;
        }

        // `offset` is peer-controlled and arrives unvalidated from the wire
        // (`Message::Piece { begin, .. }`). The block-index check above is not
        // enough: the final piece of a torrent is usually shorter than
        // `blocks.len() * BLOCK_SIZE`, so an offset inside the last block but
        // past the real buffer passes it and then panics in the slice below
        // (and poisons the piece-tracker mutex with it). Reject anything that
        // does not fit entirely within this piece's buffer.
        let start = offset as usize;
        let Some(end) = start.checked_add(data.len()) else {
            return false;
        };
        if end > ap.buffer.len() {
            return false;
        }

        ap.buffer[start..end].copy_from_slice(data);
        ap.blocks[bi] = BlockReqState::Received;

        ap.blocks.iter().all(|s| *s == BlockReqState::Received)
    }

    /// Extract the piece buffer (for verification + disk write).
    fn take_piece_buffer(&mut self, piece_idx: usize) -> Option<Vec<u8>> {
        self.active_pieces.remove(&piece_idx).map(|ap| ap.buffer)
    }

    /// Whether `hash` is the expected hash of the piece. `piece_hashes` can be
    /// shorter than `num_pieces` for bulk-restored torrents.
    fn hash_matches(&self, piece_idx: usize, hash: &[u8; 20]) -> bool {
        self.piece_hashes.get(piece_idx) == Some(hash)
    }

    /// Put a piece back up for download (bad hash or failed write).
    fn reset_piece(&mut self, piece_idx: usize) {
        self.active_pieces.remove(&piece_idx);
        if let Some(state) = self.states.get_mut(piece_idx) {
            if *state != PieceDlState::Verified {
                *state = PieceDlState::Missing;
            }
        }
    }

    fn is_complete(&self) -> bool {
        self.selected_count > 0 && self.verified_selected == self.selected_count
    }

    fn progress(&self) -> f64 {
        if self.selected_count == 0 {
            return 0.0;
        }
        self.verified_selected as f64 / self.selected_count as f64
    }
}

// ═══════════════════════════════════════════════════════════════════
//  Wire protocol helpers
// ═══════════════════════════════════════════════════════════════════

fn peer_has_piece(bitfield: &[u8], index: usize, is_seed: bool) -> bool {
    if is_seed {
        return true;
    }
    let byte_idx = index / 8;
    let bit_idx = 7 - (index % 8);
    byte_idx < bitfield.len() && (bitfield[byte_idx] >> bit_idx) & 1 == 1
}

/// Check whether a bitfield indicates the peer has all `num_pieces` pieces.
/// The last byte may have trailing padding bits that aren't required to be set.
fn bitfield_has_all(bitfield: &[u8], num_pieces: usize) -> bool {
    if num_pieces == 0 {
        return true;
    }
    let expected_len = num_pieces.div_ceil(8);
    if bitfield.len() < expected_len {
        return false;
    }
    let full_bytes = num_pieces / 8;
    if !bitfield[..full_bytes].iter().all(|&b| b == 0xFF) {
        return false;
    }
    let remaining_bits = num_pieces % 8;
    if remaining_bits > 0 {
        let mask = 0xFF << (8 - remaining_bits);
        bitfield[full_bytes] & mask == mask
    } else {
        true
    }
}

/// Send a message through a BufReader-wrapped stream.
async fn send_msg(stream: &mut BufReader<TcpStream>, msg: &Message) -> Result<()> {
    let data = msg.serialize();
    let raw = stream.get_mut();
    raw.write_all(&data).await?;
    raw.flush().await?;
    Ok(())
}

/// Send a message on a raw TcpStream (before BufReader wrapping).
async fn send_msg_raw(stream: &mut TcpStream, msg: &Message) -> Result<()> {
    let data = msg.serialize();
    stream.write_all(&data).await?;
    stream.flush().await?;
    Ok(())
}

async fn recv_msg(stream: &mut BufReader<TcpStream>) -> Result<Message> {
    let mut len_buf = [0u8; 4];
    tokio::time::timeout(PEER_MSG_TIMEOUT, stream.read_exact(&mut len_buf))
        .await
        .context("Read timeout")?
        .context("Read message length")?;

    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 {
        return Ok(Message::KeepAlive);
    }
    if len > 4 * 1024 * 1024 {
        anyhow::bail!("Message too large: {} bytes", len);
    }

    let mut buf = vec![0u8; len];
    // A peer that sent a valid 4-byte length prefix can still stall
    // before delivering the body, leaving our task blocked in
    // read_exact forever and the socket wedged in CLOSE_WAIT with
    // kernel bytes never drained.  Apply the same timeout we use for
    // the length prefix.
    tokio::time::timeout(PEER_MSG_TIMEOUT, stream.read_exact(&mut buf))
        .await
        .context("Read timeout (body)")?
        .context("Read message body")?;
    Message::deserialize(&buf)
}

// ═══════════════════════════════════════════════════════════════════
//  Disk I/O helpers
// ═══════════════════════════════════════════════════════════════════

#[allow(clippy::too_many_arguments)]
async fn read_piece_from_disk_inner(
    piece_idx: usize,
    piece_length: u64,
    total_size: u64,
    num_pieces: usize,
    files: Arc<Vec<crate::torrent::FileInfo>>,
    name: Arc<String>,
    is_single: bool,
    save_path: Arc<PathBuf>,
) -> Result<Vec<u8>> {
    let actual_length = if piece_idx == num_pieces - 1 {
        let rem = total_size % piece_length;
        if rem == 0 { piece_length } else { rem }
    } else {
        piece_length
    };

    let abs_offset = piece_idx as u64 * piece_length;

    tokio::task::spawn_blocking(move || {
        let mut result = vec![0u8; actual_length as usize];
        let mut remaining = actual_length as usize;
        let mut buf_pos = 0usize;
        let mut file_offset_cursor = 0u64;

        for file_info in files.iter() {
            let file_end = file_offset_cursor + file_info.size;
            if abs_offset + buf_pos as u64 >= file_end {
                file_offset_cursor = file_end;
                continue;
            }

            let file_path = resolve_file_path(save_path.as_path(), name.as_str(), &file_info.path, is_single);

            let offset_in_file =
                (abs_offset + buf_pos as u64).saturating_sub(file_offset_cursor);
            let can_read =
                (file_info.size - offset_in_file).min(remaining as u64) as usize;

            use std::io::{Read, Seek, SeekFrom};
            let mut f = std::fs::File::open(&file_path)
                .with_context(|| format!("Open {}", file_path.display()))?;
            f.seek(SeekFrom::Start(offset_in_file))?;
            f.read_exact(&mut result[buf_pos..buf_pos + can_read])?;

            buf_pos += can_read;
            remaining -= can_read;
            if remaining == 0 {
                break;
            }
            file_offset_cursor = file_end;
        }

        Ok(result)
    })
    .await?
}

/// Write a verified piece to disk files.
async fn write_piece_to_disk(
    piece_idx: usize,
    data: Vec<u8>,
    metadata: Arc<TorrentMetadata>,
    save_path: &Path,
) -> Result<()> {
    let piece_length = metadata.piece_length;
    let abs_offset = piece_idx as u64 * piece_length;
    let is_single = metadata.is_single_file;
    let save_path = save_path.to_path_buf();

    tokio::task::spawn_blocking(move || {
        let mut remaining = data.len();
        let mut buf_pos = 0usize;
        let mut file_offset_cursor = 0u64;

        for file_info in metadata.files.iter() {
            let file_end = file_offset_cursor + file_info.size;
            if abs_offset + buf_pos as u64 >= file_end {
                file_offset_cursor = file_end;
                continue;
            }

            let file_path = resolve_file_path(&save_path, &metadata.name, &file_info.path, is_single);

            if file_path.is_dir() {
                anyhow::bail!(
                    "Resolved path is a directory (file_info.path={:?}, is_single={}, name={}): {}",
                    file_info.path, is_single, metadata.name, file_path.display(),
                );
            }

            if let Some(parent) = file_path.parent() {
                std::fs::create_dir_all(parent)?;
            }

            let offset_in_file =
                (abs_offset + buf_pos as u64).saturating_sub(file_offset_cursor);
            let can_write =
                (file_info.size - offset_in_file).min(remaining as u64) as usize;

            use std::io::{Seek, SeekFrom, Write};
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(&file_path)
                .with_context(|| format!("Create/open {}", file_path.display()))?;
            f.seek(SeekFrom::Start(offset_in_file))?;
            f.write_all(&data[buf_pos..buf_pos + can_write])?;

            buf_pos += can_write;
            remaining -= can_write;
            if remaining == 0 {
                break;
            }
            file_offset_cursor = file_end;
        }

        Ok(())
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::torrent::FileInfo;

    fn metadata(
        num_pieces: usize,
        piece_length: u64,
        total_size: u64,
        hashes: Vec<[u8; 20]>,
        files: Vec<FileInfo>,
    ) -> TorrentMetadata {
        TorrentMetadata {
            info_hash: "a".repeat(40),
            name: "Test Torrent".to_string(),
            total_size,
            piece_length,
            num_pieces,
            piece_hashes: Arc::new(hashes),
            files,
            is_single_file: true,
            announce: None,
            announce_list: vec![],
            comment: None,
            created_by: None,
            creation_date: None,
            is_private: false,
        }
    }

    fn file(size: u64, end_piece: usize, priority: FilePriority) -> FileInfo {
        FileInfo {
            path: PathBuf::from("file.bin"),
            size,
            start_piece: 0,
            end_piece,
            start_offset: 0,
            priority,
        }
    }

    /// `offset` arrives unvalidated in a peer's `Piece` message. The final
    /// piece of a torrent is shorter than `blocks.len() * BLOCK_SIZE`, so an
    /// offset that passes the block-index check can still land past the real
    /// buffer — it must be rejected, not panic (and poison the tracker mutex).
    #[test]
    fn receive_block_rejects_offset_past_the_piece_buffer() {
        // One 100-byte piece with a 16 KiB piece length → exactly one block.
        let meta = metadata(1, 16384, 100, vec![[0u8; 20]], vec![file(100, 0, FilePriority::Normal)]);
        let mut tracker = PieceTracker::new(&meta);

        let req = tracker.next_block(|_| true, &[]).expect("the only piece must be requestable");
        assert_eq!(req.piece_idx, 0);
        assert_eq!(req.length, 100, "the short last piece bounds the block length");

        // 5000 / 16384 == 0, so the block index check passes — only the
        // buffer-length check can catch this.
        assert!(
            !tracker.receive_block(0, 5000, &[0u8; 4]),
            "an offset past the 100-byte buffer must be refused"
        );

        // Not vacuous: an in-range write is accepted and completes the piece.
        assert!(
            tracker.receive_block(0, 0, &[7u8; 100]),
            "a full in-range block must complete the piece"
        );
    }

    /// `num_pieces` and `piece_hashes` can disagree — a bulk-restored torrent
    /// has the piece count but no hashes. Bounding only against `num_pieces`
    /// would index out of range.
    #[test]
    fn hash_matches_handles_missing_piece_hashes() {
        let meta = metadata(10, 16384, 163840, Vec::new(), vec![]);
        let tracker = PieceTracker::new(&meta);

        assert!(!tracker.hash_matches(0, &[0u8; 20]), "no hash to compare against");
        assert!(!tracker.hash_matches(9, &[0u8; 20]));
        assert!(!tracker.hash_matches(10, &[0u8; 20]), "past num_pieces");

        // Not vacuous: with hashes present, a matching hash still verifies.
        let meta = metadata(1, 16384, 16384, vec![[3u8; 20]], vec![]);
        let tracker = PieceTracker::new(&meta);
        assert!(!tracker.hash_matches(0, &[4u8; 20]), "wrong hash must not verify");
        assert!(tracker.hash_matches(0, &[3u8; 20]), "matching hash must verify");
    }

    #[test]
    fn reset_piece_requeues_unverified_pieces_only() {
        let meta = metadata(1, 16384, 100, vec![[0u8; 20]], vec![file(100, 0, FilePriority::Normal)]);
        let mut t = PieceTracker::new(&meta);
        t.next_block(|_| true, &[]).unwrap();
        t.reset_piece(0);
        t.reset_piece(99);
        assert!(t.next_block(|_| true, &[]).is_some(), "requestable again");
        t.mark_verified(0);
        t.reset_piece(0);
        assert!(t.is_complete());
    }

    #[test]
    fn bitfield_has_all_handles_padding_bit_boundaries() {
        // Degenerate: a zero-piece torrent is trivially "all".
        assert!(bitfield_has_all(&[], 0));
        // Exactly one full byte, no padding bits.
        assert!(bitfield_has_all(&[0xFF], 8));
        // 11 pieces: 8 in the first byte + 3 in the second (mask 0xE0).
        assert!(bitfield_has_all(&[0xFF, 0xE0], 11));
        // Spare padding bits may be set — the spec doesn't require them clear.
        assert!(bitfield_has_all(&[0xFF, 0xFF], 11));
        // 0xC0 sets only 2 of the 3 required bits.
        assert!(!bitfield_has_all(&[0xFF, 0xC0], 11));
        // A hole in the first byte must be caught.
        assert!(!bitfield_has_all(&[0xEF, 0xE0], 11));
        // Bitfield shorter than ceil(11/8) bytes.
        assert!(!bitfield_has_all(&[0xFF], 11));
    }

    #[test]
    fn peer_has_piece_rejects_out_of_range_indices() {
        // An empty bitfield has nothing.
        assert!(!peer_has_piece(&[], 0, false));
        // An index past the end of a short bitfield must not index out of range.
        assert!(!peer_has_piece(&[0x80], 100, false));
        // Bit 0 is the most significant bit of byte 0.
        assert!(peer_has_piece(&[0x80], 0, false));
        assert!(!peer_has_piece(&[0x80], 1, false));
        // A declared seed short-circuits, even with no bitfield received yet.
        assert!(peer_has_piece(&[], 0, true));
    }

    /// If the resolved output path is an existing directory, opening it for
    /// writing would fail with a confusing OS error — the guard must name the
    /// real problem instead.
    #[tokio::test]
    async fn write_piece_to_disk_rejects_a_directory_target() {
        let dir = tempfile::tempdir().unwrap();
        // is_single + an empty file path resolves to `<save_path>/<name>`.
        std::fs::create_dir(dir.path().join("Test Torrent")).unwrap();

        let mut meta = metadata(1, 16384, 100, vec![[0u8; 20]], vec![]);
        meta.files = vec![FileInfo {
            path: PathBuf::new(),
            size: 100,
            start_piece: 0,
            end_piece: 0,
            start_offset: 0,
            priority: FilePriority::Normal,
        }];

        let err = write_piece_to_disk(0, vec![0u8; 100], Arc::new(meta), dir.path())
            .await
            .expect_err("writing a piece onto a directory must fail");
        assert!(
            err.to_string().contains("is a directory"),
            "unexpected error: {err}"
        );
    }

    /// Contract check: when every file is skipped, `PieceTracker` selects no
    /// pieces and reports 0% forever — `is_complete()` is deliberately false.
    /// (This differs from `FileChecker::scan`, which reports an all-skipped
    /// torrent as Complete. Pinning the divergence so a change is deliberate.)
    #[test]
    fn all_files_skipped_selects_nothing_and_never_completes() {
        let meta = metadata(
            4,
            16384,
            65536,
            vec![[0u8; 20]; 4],
            vec![file(65536, 3, FilePriority::Skip)],
        );
        let tracker = PieceTracker::new(&meta);

        assert_eq!(tracker.selected_count, 0, "a fully skipped torrent selects no pieces");
        assert!(!tracker.is_complete(), "is_complete() is false with nothing selected");
        assert_eq!(tracker.progress(), 0.0, "progress() is 0.0, not 1.0");

        // Not vacuous: the same torrent with a normal-priority file selects all.
        let meta = metadata(
            4,
            16384,
            65536,
            vec![[0u8; 20]; 4],
            vec![file(65536, 3, FilePriority::Normal)],
        );
        assert_eq!(PieceTracker::new(&meta).selected_count, 4);
    }

    #[test]
    fn session_is_stale_compares_snapshot_against_session_epoch() {
        assert!(session_is_stale(1, 0), "bumped task must evict the old session");
        assert!(!session_is_stale(1, 1), "matching epochs keep the session");
        assert!(!session_is_stale(0, 0), "fresh tasks never evict");
        // Direction matters, not just inequality: after a session_epoch
        // wrap the snapshot can read older, and ==/!= is the only correct
        // comparison (a > check would keep the stale session forever).
        assert!(session_is_stale(0, 1), "wrapped/newer session must still evict");
    }

    #[test]
    fn new_session_starts_at_epoch_zero() {
        let (tx, _) = tokio::sync::broadcast::channel(1);
        let meta = metadata(1, 16384, 100, vec![[0u8; 20]], vec![file(100, 0, FilePriority::Normal)]);
        let session = TorrentSession::new(
            "a".repeat(40),
            [0u8; 20],
            meta,
            PathBuf::from("/tmp"),
            vec![],
            [0u8; 20],
            6881,
            tx,
            reqwest::Client::new(),
            None,
            false,
            crate::download::Bandwidth::new(0, 0),
        );
        assert_eq!(session.epoch, 0, "eviction must not fire before the first bounce");
    }

    #[test]
    fn evict_stale_sessions_removes_only_epoch_mismatches() {
        let (tx, _) = tokio::sync::broadcast::channel(1);
        let mk_session = |epoch: u64| {
            let meta =
                metadata(1, 16384, 100, vec![[0u8; 20]], vec![file(100, 0, FilePriority::Normal)]);
            let mut s = TorrentSession::new(
                "a".repeat(40),
                [0u8; 20],
                meta,
                PathBuf::from("/tmp"),
                vec![],
                [0u8; 20],
                6881,
                tx.clone(),
                reqwest::Client::new(),
                None,
                false,
                crate::download::Bandwidth::new(0, 0),
            );
            s.epoch = epoch;
            Arc::new(s)
        };
        let mk_snap = |epoch: u64| DownloadSnapshot {
            info_hash: "a".repeat(40),
            metadata: metadata(
                1,
                16384,
                100,
                vec![[0u8; 20]],
                vec![file(100, 0, FilePriority::Normal)],
            ),
            save_path: PathBuf::from("/tmp"),
            trackers: vec![],
            downloaded: 0,
            epoch,
        };

        let mut active = HashMap::new();
        active.insert("stale".to_string(), mk_session(0));
        active.insert("fresh".to_string(), mk_session(2));
        active.insert("gone".to_string(), mk_session(0));
        let stale_handle = active["stale"].clone();
        let mut downloading = HashMap::new();
        downloading.insert("stale".to_string(), mk_snap(1));
        downloading.insert("fresh".to_string(), mk_snap(2));
        let mut last_bytes = HashMap::new();
        last_bytes.insert("stale".to_string(), (0u64, Instant::now()));
        last_bytes.insert("gone".to_string(), (0u64, Instant::now()));

        let evicted = evict_stale_sessions(&mut active, &downloading, &mut last_bytes);

        assert_eq!(evicted, vec!["stale".to_string()]);
        assert!(!active.contains_key("stale"), "stale session removed");
        assert!(active.contains_key("fresh"), "matching epoch kept");
        assert!(active.contains_key("gone"), "task gone from snapshots kept for step 3");
        assert!(!last_bytes.contains_key("stale"), "stale speed state cleaned");
        assert!(last_bytes.contains_key("gone"), "other speed state untouched");
        assert!(
            !stale_handle.running.load(std::sync::atomic::Ordering::Relaxed),
            "evicted session stopped"
        );
    }

    fn addr(n: u16) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], n))
    }

    #[test]
    fn peer_book_rotates_past_dead_peers() {
        let mut book = PeerBook::default();
        for n in 1..=500 {
            book.insert(addr(n));
        }
        let now = Instant::now();
        let mut tried = HashSet::new();
        for _ in 0..10 {
            let batch = book.candidates(now, &HashSet::new(), 50);
            assert_eq!(batch.len(), 50);
            for a in batch {
                assert!(tried.insert(a), "{a} retried before every peer had a turn");
                book.record_attempt(a, now);
                book.record_result(a, false, now);
            }
        }
        assert_eq!(tried.len(), 500);
        assert!(book.candidates(now, &HashSet::new(), 50).is_empty(), "all backing off");
        let later = now + Duration::from_secs(31);
        assert_eq!(book.candidates(later, &HashSet::new(), 50).len(), 50);
    }

    #[test]
    fn peer_book_prefers_useful_peers_and_keeps_backoff_on_reinsert() {
        let mut book = PeerBook::default();
        for n in 1..=3 {
            book.insert(addr(n));
        }
        let now = Instant::now();
        book.record_result(addr(1), false, now);
        book.record_result(addr(2), true, now);
        book.insert(addr(1));
        assert_eq!(book.candidates(now, &HashSet::new(), 9), vec![addr(3)]);
        let later = now + Duration::from_secs(31);
        assert_eq!(
            book.candidates(later, &HashSet::new(), 9),
            vec![addr(2), addr(3), addr(1)]
        );
        assert_eq!(
            book.candidates(later, &HashSet::from([addr(2)]), 9),
            vec![addr(3), addr(1)]
        );
        assert_eq!(PeerBook::backoff(1), Duration::from_secs(30));
        assert_eq!(PeerBook::backoff(u32::MAX), Duration::from_secs(960));
    }

    #[test]
    fn endgame_duplicates_only_after_all_pieces_started() {
        let two_pieces = metadata(
            2,
            16384,
            32768,
            vec![[0u8; 20]; 2],
            vec![file(32768, 1, FilePriority::Normal)],
        );
        let mut t = PieceTracker::new(&two_pieces);
        let a = t.next_block(|i| i == 0, &[]).unwrap();
        assert!(t.next_block(|i| i == 0, &[]).is_none(), "piece 1 is unstarted");
        let b = t.next_block(|_| true, &[]).unwrap();
        assert_eq!(b.piece_idx, 1);

        // Everything in flight: another peer may duplicate, the holder may not.
        let own = [BlockRequest { piece_idx: 0, offset: 0, length: 16384 }];
        assert!(t.next_block(|i| i == 0, &own).is_none());
        let dup = t.next_block(|i| i == 0, &[]).unwrap();
        assert_eq!(dup.piece_idx, a.piece_idx);
        assert!(t.next_block(|i| i == 0, &[]).is_some());
        assert!(t.next_block(|i| i == 0, &[]).is_none(), "duplicate cap");

        // The block only becomes missing once every requester released it.
        for _ in 0..3 {
            assert!(t.active_pieces[&0].blocks[0] != BlockReqState::Missing);
            t.cancel_block(0, 0);
        }
        assert!(t.active_pieces[&0].blocks[0] == BlockReqState::Missing);
    }

    #[test]
    fn duplicate_block_is_ignored() {
        let meta = metadata(1, 16384, 100, vec![[0u8; 20]], vec![file(100, 0, FilePriority::Normal)]);
        let mut t = PieceTracker::new(&meta);
        let req = t.next_block(|_| true, &[]).unwrap();
        assert!(t.is_block_needed(&req));
        assert!(t.receive_block(0, 0, &[7u8; 100]));
        assert!(!t.is_block_needed(&req));
        assert!(!t.receive_block(0, 0, &[9u8; 100]), "only one peer completes the piece");
        assert_eq!(t.take_piece_buffer(0).unwrap(), vec![7u8; 100]);
    }

    /// Minimal seed: handshakes, offers everything, unchokes. Answers requests
    /// only when `serve` is set; signals `asked` on the first request.
    async fn fake_seed(
        serve: Option<Vec<u8>>,
        num_pieces: usize,
        piece_length: usize,
        asked: Arc<tokio::sync::Notify>,
    ) -> SocketAddr {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let local = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut hs = [0u8; 68];
            s.read_exact(&mut hs).await.unwrap();
            s.write_all(&Handshake::new([0u8; 20], [1u8; 20]).serialize()).await.unwrap();
            send_msg_raw(&mut s, &Message::Bitfield(vec![0xFF; num_pieces.div_ceil(8)]))
                .await
                .unwrap();
            send_msg_raw(&mut s, &Message::Unchoke).await.unwrap();
            let mut s = BufReader::new(s);
            while let Ok(msg) = recv_msg(&mut s).await {
                if let Message::Request { index, begin, length } = msg {
                    asked.notify_one();
                    if let Some(content) = &serve {
                        let start = index as usize * piece_length + begin as usize;
                        let data = content[start..start + length as usize].to_vec();
                        if send_msg(&mut s, &Message::Piece { index, begin, data }).await.is_err() {
                            break;
                        }
                    }
                }
            }
        });
        local
    }

    /// Regression: a peer that accepted requests and went silent used to hold
    /// the last blocks while healthy seeds sat idle, so downloads hung at ~98%.
    #[tokio::test]
    async fn silent_peer_does_not_block_completion() {
        const PIECE: usize = 32768;
        const PIECES: usize = 8;
        let content: Vec<u8> = (0..PIECE * PIECES).map(|i| (i % 251) as u8).collect();
        let hashes = content.chunks(PIECE).map(|c| Sha1::digest(c).into()).collect();
        let size = content.len() as u64;
        let dir = tempfile::tempdir().unwrap();
        let (tx, _rx) = tokio::sync::broadcast::channel(64);
        let session = Arc::new(TorrentSession::new(
            "0".repeat(40),
            [0u8; 20],
            metadata(
                PIECES,
                PIECE as u64,
                size,
                hashes,
                vec![file(size, PIECES - 1, FilePriority::Normal)],
            ),
            dir.path().to_path_buf(),
            vec![],
            [2u8; 20],
            6881,
            tx,
            reqwest::Client::new(),
            None,
            false,
            crate::download::Bandwidth::new(0, 0),
        ));

        let asked = Arc::new(tokio::sync::Notify::new());
        let silent = fake_seed(None, PIECES, PIECE, asked.clone()).await;
        let healthy = fake_seed(Some(content), PIECES, PIECE, Arc::default()).await;

        let s = session.clone();
        let stuck = tokio::spawn(async move {
            let delivered = AtomicBool::new(false);
            let _ = s.run_peer(silent, &delivered).await;
            delivered.into_inner()
        });
        // The silent peer must be holding blocks before the healthy one joins.
        asked.notified().await;

        let delivered = AtomicBool::new(false);
        tokio::time::timeout(Duration::from_secs(20), session.run_peer(healthy, &delivered))
            .await
            .expect("download hung on blocks held by the silent peer")
            .unwrap();

        assert!(session.piece_tracker.lock().unwrap().is_complete());
        assert!(delivered.into_inner());
        assert!(!stuck.await.unwrap(), "silent peer is not credited with data");
    }
}
