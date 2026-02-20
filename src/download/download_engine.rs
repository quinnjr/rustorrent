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
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use sha1_smol::Sha1;
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::{broadcast, RwLock};
use tokio::task::JoinHandle;

use crate::torrent::{TorrentMetadata, TorrentStatus};
use super::engine::{SeedEntry, SeedingEngine};
use super::manager::{DownloadManager, DownloadState, DownloadTask};
use super::protocol::{Handshake, Message};
use super::tracker::{AnnounceEvent, TrackerClient};
use super::{DownloadConfig, DownloadEvent, resolve_file_path, info_hash_to_bytes};

// ─── Constants ──────────────────────────────────────────────────────

const BLOCK_SIZE: u32 = 16 * 1024; // 16 KiB — standard BitTorrent block
const PIPELINE_DEPTH: usize = 5; // Max outstanding requests per peer
const MAX_PEERS_PER_TORRENT: usize = 50;
const ORCHESTRATE_INTERVAL: Duration = Duration::from_secs(3);
const TRACKER_INITIAL_DELAY: Duration = Duration::from_secs(2);
const TRACKER_REANNOUNCE: Duration = Duration::from_secs(120);
const PEER_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const PEER_MSG_TIMEOUT: Duration = Duration::from_secs(120);
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(60);

// ─── Internal snapshot types ────────────────────────────────────────

/// Snapshot of a downloading task, captured under a brief lock.
struct DownloadSnapshot {
    info_hash: String,
    metadata: TorrentMetadata,
    save_path: PathBuf,
    trackers: Vec<String>,
    downloaded: u64,
}

/// Stats collected from a session, used to update the DownloadManager.
struct SessionStats {
    verified_bytes: u64,
    progress: f64,
    is_complete: bool,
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
    peer_id: [u8; 20],
    #[allow(dead_code)]
    config: Arc<RwLock<DownloadConfig>>,
    event_tx: broadcast::Sender<DownloadEvent>,
}

impl DownloadEngine {
    /// Create a new download engine (does not start yet).
    pub fn new(
        download_manager: Arc<DownloadManager>,
        seeding_engine: Arc<SeedingEngine>,
        peer_id: [u8; 20],
        config: Arc<RwLock<DownloadConfig>>,
        event_tx: broadcast::Sender<DownloadEvent>,
    ) -> Self {
        Self {
            download_manager,
            seeding_engine,
            peer_id,
            config,
            event_tx,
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
        let mut last_bytes: HashMap<String, (u64, Instant)> = HashMap::new();
        let mut interval = tokio::time::interval(ORCHESTRATE_INTERVAL);

        loop {
            interval.tick().await;

            // 1. Snapshot downloading tasks (brief read lock).
            let downloading: HashMap<String, DownloadSnapshot> = {
                let arc = self.download_manager.tasks_arc();
                let tasks = arc.read().await;
                tasks
                    .iter()
                    .filter(|(_, t)| t.state == DownloadState::Downloading || t.state == DownloadState::Queued)
                    .filter(|(_, t)| {
                        if t.torrent.metadata.num_pieces == 0 {
                            tracing::warn!(
                                "Skipping {} ({}): no piece metadata available",
                                t.torrent.name, t.torrent.info_hash,
                            );
                            false
                        } else {
                            true
                        }
                    })
                    .map(|(h, t)| {
                        (
                            h.clone(),
                            DownloadSnapshot {
                                info_hash: h.clone(),
                                metadata: t.torrent.metadata.clone(),
                                save_path: t.torrent.save_path.clone(),
                                trackers: t.torrent.trackers.clone(),
                                downloaded: t.torrent.downloaded,
                            },
                        )
                    })
                    .collect()
            };

            let downloading_hashes: HashSet<&String> = downloading.keys().collect();

            // 2. Start sessions for newly-downloading torrents.
            let listen_port = self.seeding_engine.port().await;
            let port = if listen_port > 0 { listen_port } else { 6881 };

            for (hash, snap) in &downloading {
                if active_sessions.contains_key(hash) {
                    continue;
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

                tracing::info!(
                    "Download engine: starting session for {} ({})",
                    snap.metadata.name,
                    hash,
                );

                let session = Arc::new(TorrentSession::new(
                    hash.clone(),
                    info_hash_bytes,
                    snap.metadata.clone(),
                    snap.save_path.clone(),
                    snap.trackers.clone(),
                    self.peer_id,
                    port,
                    self.event_tx.clone(),
                ));

                // If there's existing progress, verify pieces first.
                let s = session.clone();
                let has_progress = snap.downloaded > 0;
                let meta = snap.metadata.clone();
                let sp = snap.save_path.clone();
                tokio::spawn(async move {
                    if has_progress {
                        s.initial_verify(&meta, &sp).await;
                    }
                    s.run().await;
                });

                active_sessions.insert(hash.clone(), session);
                last_bytes.insert(hash.clone(), (snap.downloaded, Instant::now()));
            }

            // 3. Stop sessions for torrents no longer downloading.
            let to_remove: Vec<String> = active_sessions
                .keys()
                .filter(|h| !downloading_hashes.contains(h))
                .cloned()
                .collect();
            for hash in &to_remove {
                if let Some(session) = active_sessions.remove(hash) {
                    tracing::info!("Download engine: stopping session for {}", hash);
                    session.stop();
                }
                last_bytes.remove(hash);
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
                    }
                };
                let pc = session.peer_count.load(Ordering::Relaxed);
                let sc = session.seed_count.load(Ordering::Relaxed);
                stats_map.insert(hash.clone(), (ss, pc, sc));
            }

            // 5. Sync progress to the download manager (brief write lock).
            let mut completed_hashes: Vec<String> = Vec::new();
            {
                let arc = self.download_manager.tasks_arc();
                let mut tasks = arc.write().await;
                for (hash, (ss, pc, sc)) in &stats_map {
                    if let Some(task) = tasks.get_mut(hash) {
                        // Calculate speed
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
                            completed_hashes.push(hash.clone());
                        }
                    }
                }
            }

            // 6. Handle completed downloads.
            for hash in completed_hashes {
                if let Some(session) = active_sessions.remove(&hash) {
                    session.stop();
                }
                last_bytes.remove(&hash);
                self.handle_completion(&hash).await;
            }

            // 7. Sync seeding stats back to the download manager so the UI shows them.
            let seed_stats = self.seeding_engine.get_stats().await;
            if !seed_stats.is_empty() {
                let arc = self.download_manager.tasks_arc();
                let mut tasks = arc.write().await;
                for ss in &seed_stats {
                    if let Some(task) = tasks.get_mut(&ss.info_hash) {
                        // Calculate upload speed.
                        let prev_uploaded = task.torrent.uploaded;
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
                        if ss.uploaded != prev_uploaded {
                            last_bytes.insert(ss.info_hash.clone(), (ss.uploaded, now));
                        }

                        task.torrent.uploaded = ss.uploaded;
                        task.torrent.upload_speed = speed;
                        task.torrent.peers = ss.peer_count as usize;
                    }
                }
            }
        }
    }

    /// Transition a completed download to Seeding.
    async fn handle_completion(&self, info_hash: &str) {
        // Phase 1 — update task state (brief write lock).
        let seed_entry = {
            let arc = self.download_manager.tasks_arc();
            let mut tasks = arc.write().await;
            if let Some(task) = tasks.get_mut(info_hash) {
                task.torrent.mark_completed();
                task.torrent.status = TorrentStatus::Seeding;
                task.state = DownloadState::Seeding;
                DownloadManager::maybe_move_completed(task);
                Self::create_seed_entry(task)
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
            metadata: task.torrent.metadata.clone(),
            save_path: task.torrent.save_path.clone(),
            trackers: task.torrent.trackers.clone(),
            total_size: task.torrent.metadata.total_size,
            uploaded: Arc::new(RwLock::new(task.torrent.uploaded)),
            peer_count: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        })
    }
}

// ═══════════════════════════════════════════════════════════════════
//  Torrent Session  (per-torrent download coordinator)
// ═══════════════════════════════════════════════════════════════════

struct TorrentSession {
    info_hash: String,
    info_hash_bytes: [u8; 20],
    metadata: TorrentMetadata,
    save_path: PathBuf,
    trackers: Vec<String>,
    peer_id: [u8; 20],
    listen_port: u16,
    event_tx: broadcast::Sender<DownloadEvent>,

    /// Shared piece download state.
    piece_tracker: Arc<StdMutex<PieceTracker>>,
    /// Peer addresses learned from trackers.
    known_peers: Arc<StdMutex<Vec<SocketAddr>>>,
    /// Currently connected peer addresses (prevents duplicate connections).
    connected_addrs: Arc<StdMutex<HashSet<SocketAddr>>>,
    /// Stop flag.
    running: Arc<AtomicBool>,
    /// Live stats.
    peer_count: Arc<AtomicU64>,
    seed_count: Arc<AtomicU64>,
}

impl TorrentSession {
    fn new(
        info_hash: String,
        info_hash_bytes: [u8; 20],
        metadata: TorrentMetadata,
        save_path: PathBuf,
        trackers: Vec<String>,
        peer_id: [u8; 20],
        listen_port: u16,
        event_tx: broadcast::Sender<DownloadEvent>,
    ) -> Self {
        let piece_tracker = PieceTracker::new(&metadata);
        Self {
            info_hash,
            info_hash_bytes,
            metadata,
            save_path,
            trackers,
            peer_id,
            listen_port,
            event_tx,
            piece_tracker: Arc::new(StdMutex::new(piece_tracker)),
            known_peers: Arc::new(StdMutex::new(Vec::new())),
            connected_addrs: Arc::new(StdMutex::new(HashSet::new())),
            running: Arc::new(AtomicBool::new(true)),
            peer_count: Arc::new(AtomicU64::new(0)),
            seed_count: Arc::new(AtomicU64::new(0)),
        }
    }

    fn stop(&self) {
        self.running.store(false, Ordering::Relaxed);
    }

    /// Hash-verify pieces already on disk (for resumed downloads).
    async fn initial_verify(&self, metadata: &TorrentMetadata, save_path: &PathBuf) {
        tracing::info!(
            "Verifying existing pieces for {} …",
            self.metadata.name
        );
        let mut verified = 0usize;
        for piece_idx in 0..metadata.num_pieces {
            if !self.running.load(Ordering::Relaxed) {
                return;
            }
            match read_piece_from_disk(piece_idx, metadata, save_path).await {
                Ok(data) => {
                    let mut hasher = Sha1::new();
                    hasher.update(&data);
                    let hash = hex::encode(hasher.digest().bytes());
                    if piece_idx < metadata.piece_hashes.len()
                        && hash == metadata.piece_hashes[piece_idx]
                    {
                        let mut tracker = self.piece_tracker.lock().unwrap();
                        tracker.mark_verified(piece_idx);
                        verified += 1;
                    }
                }
                Err(_) => {} // piece not on disk yet
            }
        }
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

            let left = {
                let t = self.piece_tracker.lock().unwrap();
                t.total_size - t.verified_bytes
            };

            let mut client =
                TrackerClient::new(self.info_hash.clone(), self.trackers.clone());
            client.set_peer_id(self.peer_id);
            client.set_port(self.listen_port);
            client.set_stats(0, 0, left);

            match client.announce(event).await {
                Ok(resp) => {
                    if !resp.peers.is_empty() {
                        let mut known = self.known_peers.lock().unwrap();
                        for peer in &resp.peers {
                            if !known.contains(peer) {
                                known.push(*peer);
                            }
                        }
                        tracing::info!(
                            "Tracker returned {} peers for {} ({} total known)",
                            resp.peers.len(),
                            self.metadata.name,
                            known.len(),
                        );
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

            tokio::time::sleep(TRACKER_REANNOUNCE).await;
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

            let current = self.peer_count.load(Ordering::Relaxed) as usize;
            if current >= MAX_PEERS_PER_TORRENT {
                tokio::time::sleep(Duration::from_secs(5)).await;
                continue;
            }

            let to_connect: Vec<SocketAddr> = {
                let known = self.known_peers.lock().unwrap();
                let connected = self.connected_addrs.lock().unwrap();
                known
                    .iter()
                    .filter(|a| !connected.contains(a))
                    .take(MAX_PEERS_PER_TORRENT - current)
                    .copied()
                    .collect()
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

                let s = self.clone();
                tokio::spawn(async move {
                    if let Err(e) = s.run_peer(addr).await {
                        tracing::debug!("Peer {} ({}): {:#}", addr, s.metadata.name, e);
                    }
                    // Cleanup on disconnect.
                    s.connected_addrs.lock().unwrap().remove(&addr);
                    let prev = s.peer_count.fetch_sub(1, Ordering::Relaxed);
                    // Guard against underflow (fetch_sub returns previous value).
                    if prev == 0 {
                        s.peer_count.store(0, Ordering::Relaxed);
                    }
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

    async fn run_peer(&self, addr: SocketAddr) -> Result<()> {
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
        let _ = self.event_tx.send(DownloadEvent::PeerConnected {
            info_hash: self.info_hash.clone(),
            peer_addr: addr.to_string(),
        });

        tracing::debug!("Connected to peer {} for {}", addr, self.metadata.name);

        // 3. If both sides support BEP 10, send our extension handshake.
        if peer_ext {
            let ext_payload = b"d1:v14:Rustorrent/0.1e";
            send_msg_raw(&mut stream, &Message::Extended {
                id: 0,
                data: ext_payload.to_vec(),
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
        self.peer_message_loop(&mut buf_stream, addr).await
    }

    /// The core per-peer message loop.
    ///
    /// NOTE: No tokio::select! — read_exact is not cancellation-safe.
    /// When select! cancels a partial read_exact, bytes are consumed from the
    /// TCP stream and lost, causing message framing to go out of sync.
    /// Instead, recv_msg has its own built-in timeout.
    async fn peer_message_loop(
        &self,
        stream: &mut BufReader<TcpStream>,
        addr: SocketAddr,
    ) -> Result<()> {
        let mut peer_choking = true;
        let mut am_interested = false;
        let mut peer_bitfield: Vec<u8> = Vec::new();
        let mut is_seed = false;
        let mut pending: Vec<BlockRequest> = Vec::new();
        let mut last_keepalive = tokio::time::Instant::now();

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

            // Fill the request pipeline when unchoked.
            if !peer_choking && am_interested && pending.len() < PIPELINE_DEPTH {
                let fill = PIPELINE_DEPTH - pending.len();
                for _ in 0..fill {
                    let block = {
                        let mut t = self.piece_tracker.lock().unwrap();
                        t.next_block(|idx| peer_has_piece(&peer_bitfield, idx, is_seed))
                    };
                    match block {
                        Some(req) => {
                            send_msg(
                                stream,
                                &Message::Request {
                                    index: req.piece_idx as u32,
                                    begin: req.offset,
                                    length: req.length,
                                },
                            )
                            .await?;
                            pending.push(req);
                        }
                        None => break,
                    }
                }
            }

            // Receive next message (has built-in 120s timeout).
            let msg = recv_msg(stream).await;

            // Send keepalive if overdue.
            if last_keepalive.elapsed() > Duration::from_secs(90) {
                let _ = send_msg(stream, &Message::KeepAlive).await;
                last_keepalive = tokio::time::Instant::now();
            }

            let msg = msg?;
            match msg {
                Message::Bitfield(bf) => {
                    {
                        let mut t = self.piece_tracker.lock().unwrap();
                        t.update_availability(&bf, true);
                    }
                    is_seed = bf.iter().all(|&b| b == 0xFF);
                    if is_seed {
                        self.seed_count.fetch_add(1, Ordering::Relaxed);
                    }
                    peer_bitfield = bf;

                    if !am_interested {
                        let dominated = {
                            let t = self.piece_tracker.lock().unwrap();
                            t.peer_has_needed_pieces(|idx| {
                                peer_has_piece(&peer_bitfield, idx, is_seed)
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
                        let mut t = self.piece_tracker.lock().unwrap();
                        for req in &pending {
                            t.cancel_block(req.piece_idx, req.offset);
                        }
                    }
                    pending.clear();
                }
                Message::Piece { index, begin, data } => {
                    let piece_idx = index as usize;
                    let offset = begin;

                    // Remove matching request from pipeline.
                    pending.retain(|r| {
                        !(r.piece_idx == piece_idx && r.offset == offset)
                    });

                    // Write block into piece tracker.
                    let piece_complete = {
                        let mut t = self.piece_tracker.lock().unwrap();
                        t.receive_block(piece_idx, offset, &data)
                    };

                    if piece_complete {
                        // Extract buffer and verify.
                        let (valid, piece_data) = {
                            let mut t = self.piece_tracker.lock().unwrap();
                            let buf = t.take_piece_buffer(piece_idx);
                            let ok = if let Some(ref d) = buf {
                                t.verify_piece(piece_idx, d)
                            } else {
                                false
                            };
                            (ok, buf)
                        };

                        if valid {
                            if let Some(ref pd) = piece_data {
                                if let Err(e) = write_piece_to_disk(
                                    piece_idx,
                                    pd,
                                    &self.metadata,
                                    &self.save_path,
                                )
                                .await
                                {
                                    tracing::error!(
                                        "Failed to write piece {} for {}: {:#}",
                                        piece_idx, self.metadata.name, e,
                                    );
                                }
                            }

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
                    is_seed = true;
                    self.seed_count.fetch_add(1, Ordering::Relaxed);
                    // Fill bitfield as all-ones.
                    let num_pieces = self.metadata.num_pieces;
                    let bf_len = (num_pieces + 7) / 8;
                    peer_bitfield = vec![0xFF; bf_len];
                    {
                        let mut t = self.piece_tracker.lock().unwrap();
                        t.update_availability(&peer_bitfield, true);
                    }

                    if !am_interested {
                        let has_needed = {
                            let t = self.piece_tracker.lock().unwrap();
                            t.peer_has_needed_pieces(|idx| peer_has_piece(&peer_bitfield, idx, is_seed))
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
                    // BEP 6: Peer rejected our request — cancel the pending block.
                    let piece_idx = index as usize;
                    let offset = begin;
                    if let Some(pos) = pending.iter().position(|r| {
                        r.piece_idx == piece_idx && r.offset == offset && r.length == length
                    }) {
                        let req = pending.remove(pos);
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
                Message::Port(_) => {}
                Message::Extended { .. } => {}
                Message::SuggestPiece { .. } | Message::AllowedFast { .. } => {}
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
    Requested,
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
    piece_hashes: Vec<String>,

    states: Vec<PieceDlState>,
    active_pieces: HashMap<usize, ActivePiece>,
    availability: Vec<u32>,

    verified_count: usize,
    verified_bytes: u64,
}

impl PieceTracker {
    fn new(metadata: &TorrentMetadata) -> Self {
        Self {
            num_pieces: metadata.num_pieces,
            piece_length: metadata.piece_length,
            total_size: metadata.total_size,
            piece_hashes: metadata.piece_hashes.clone(),
            states: vec![PieceDlState::Missing; metadata.num_pieces],
            active_pieces: HashMap::new(),
            availability: vec![0; metadata.num_pieces],
            verified_count: 0,
            verified_bytes: 0,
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

    /// Returns `true` if the peer has at least one piece we still need.
    fn peer_has_needed_pieces(&self, peer_has: impl Fn(usize) -> bool) -> bool {
        (0..self.num_pieces).any(|i| self.states[i] != PieceDlState::Verified && peer_has(i))
    }

    /// Build our bitfield (for sending to peers).
    fn bitfield(&self) -> Vec<u8> {
        let n = (self.num_pieces + 7) / 8;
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
    /// finish them quickly), then picks the rarest missing piece.
    fn next_block(&mut self, peer_has: impl Fn(usize) -> bool) -> Option<BlockRequest> {
        // 1. Blocks from in-progress pieces.
        let active_indices: Vec<usize> = self.active_pieces.keys().copied().collect();
        for idx in active_indices {
            if !peer_has(idx) {
                continue;
            }
            if let Some(ap) = self.active_pieces.get(&idx) {
                for (bi, st) in ap.blocks.iter().enumerate() {
                    if *st == BlockReqState::Missing {
                        let offset = bi as u32 * BLOCK_SIZE;
                        let remaining = ap.piece_length as u32 - offset;
                        let length = remaining.min(BLOCK_SIZE);

                        self.active_pieces.get_mut(&idx).unwrap().blocks[bi] =
                            BlockReqState::Requested;

                        return Some(BlockRequest {
                            piece_idx: idx,
                            offset,
                            length,
                        });
                    }
                }
            }
        }

        // 2. Pick a new missing piece — rarest first.
        let mut candidates: Vec<(usize, u32)> = (0..self.num_pieces)
            .filter(|&i| self.states[i] == PieceDlState::Missing && peer_has(i))
            .map(|i| (i, self.availability[i]))
            .collect();

        if candidates.is_empty() {
            return None;
        }

        candidates.sort_by_key(|&(_, avail)| avail);
        let idx = candidates[0].0;
        let pl = self.actual_piece_length(idx);
        let num_blocks = ((pl + BLOCK_SIZE as u64 - 1) / BLOCK_SIZE as u64) as usize;

        let mut ap = ActivePiece {
            buffer: vec![0u8; pl as usize],
            blocks: vec![BlockReqState::Missing; num_blocks],
            piece_length: pl,
        };
        ap.blocks[0] = BlockReqState::Requested;
        self.states[idx] = PieceDlState::Downloading;
        self.active_pieces.insert(idx, ap);

        let length = (pl as u32).min(BLOCK_SIZE);
        Some(BlockRequest {
            piece_idx: idx,
            offset: 0,
            length,
        })
    }

    /// Cancel a previously-requested block (e.g. on choke).
    fn cancel_block(&mut self, piece_idx: usize, offset: u32) {
        if let Some(ap) = self.active_pieces.get_mut(&piece_idx) {
            let bi = (offset / BLOCK_SIZE) as usize;
            if bi < ap.blocks.len() && ap.blocks[bi] == BlockReqState::Requested {
                ap.blocks[bi] = BlockReqState::Missing;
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
        if bi >= ap.blocks.len() {
            return false;
        }

        let start = offset as usize;
        let end = (start + data.len()).min(ap.buffer.len());
        ap.buffer[start..end].copy_from_slice(&data[..end - start]);
        ap.blocks[bi] = BlockReqState::Received;

        ap.blocks.iter().all(|s| *s == BlockReqState::Received)
    }

    /// Extract the piece buffer (for verification + disk write).
    fn take_piece_buffer(&mut self, piece_idx: usize) -> Option<Vec<u8>> {
        self.active_pieces.get(&piece_idx).map(|ap| ap.buffer.clone())
    }

    /// Verify a piece hash. Marks as Verified or resets to Missing.
    fn verify_piece(&mut self, piece_idx: usize, data: &[u8]) -> bool {
        if piece_idx >= self.num_pieces {
            return false;
        }

        let mut hasher = Sha1::new();
        hasher.update(data);
        let hash = hex::encode(hasher.digest().bytes());

        if hash == self.piece_hashes[piece_idx] {
            self.states[piece_idx] = PieceDlState::Verified;
            self.active_pieces.remove(&piece_idx);
            self.verified_count += 1;
            self.verified_bytes += self.actual_piece_length(piece_idx);
            true
        } else {
            self.states[piece_idx] = PieceDlState::Missing;
            self.active_pieces.remove(&piece_idx);
            false
        }
    }

    fn is_complete(&self) -> bool {
        self.num_pieces > 0 && self.verified_count == self.num_pieces
    }

    fn progress(&self) -> f64 {
        if self.num_pieces == 0 {
            return 0.0;
        }
        self.verified_count as f64 / self.num_pieces as f64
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
    stream.read_exact(&mut buf).await?;
    Message::deserialize(&buf)
}

// ═══════════════════════════════════════════════════════════════════
//  Disk I/O helpers
// ═══════════════════════════════════════════════════════════════════

/// Read a piece from disk files (for initial verification).
async fn read_piece_from_disk(
    piece_idx: usize,
    metadata: &TorrentMetadata,
    save_path: &PathBuf,
) -> Result<Vec<u8>> {
    let piece_length = metadata.piece_length;
    let total_size = metadata.total_size;
    let num_pieces = metadata.num_pieces;
    let files = metadata.files.clone();
    let name = metadata.name.clone();
    let is_single = metadata.is_single_file;
    let save_path = save_path.clone();

    let actual_length = if piece_idx == num_pieces - 1 {
        let rem = total_size % piece_length;
        if rem == 0 {
            piece_length
        } else {
            rem
        }
    } else {
        piece_length
    };

    let abs_offset = piece_idx as u64 * piece_length;

    tokio::task::spawn_blocking(move || {
        let mut result = vec![0u8; actual_length as usize];
        let mut remaining = actual_length as usize;
        let mut buf_pos = 0usize;
        let mut file_offset_cursor = 0u64;

        for file_info in &files {
            let file_end = file_offset_cursor + file_info.size;
            if abs_offset + buf_pos as u64 >= file_end {
                file_offset_cursor = file_end;
                continue;
            }

            let file_path = resolve_file_path(&save_path, &name, &file_info.path, is_single);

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
    data: &[u8],
    metadata: &TorrentMetadata,
    save_path: &PathBuf,
) -> Result<()> {
    let piece_length = metadata.piece_length;
    let abs_offset = piece_idx as u64 * piece_length;
    let files = metadata.files.clone();
    let name = metadata.name.clone();
    let is_single = metadata.is_single_file;
    let save_path = save_path.clone();
    let data = data.to_vec();

    tokio::task::spawn_blocking(move || {
        let mut remaining = data.len();
        let mut buf_pos = 0usize;
        let mut file_offset_cursor = 0u64;

        for file_info in &files {
            let file_end = file_offset_cursor + file_info.size;
            if abs_offset + buf_pos as u64 >= file_end {
                file_offset_cursor = file_end;
                continue;
            }

            let file_path = resolve_file_path(&save_path, &name, &file_info.path, is_single);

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
