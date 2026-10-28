//! Seeding engine — connects to trackers and serves pieces to peers.
//!
//! The engine runs as a background task, periodically announcing to
//! trackers for all seeding torrents and listening for incoming peer
//! connections on a configurable port.  It also *actively* connects
//! out to peers returned by trackers so that seeding works behind NAT.

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result};
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{broadcast, RwLock};
use tokio::task::JoinHandle;

use crate::torrent::TorrentMetadata;
use super::protocol::{
    Handshake, Message,
    build_extension_handshake, parse_extension_handshake, parse_pex_message,
    UT_PEX_ID,
};
use super::dht::DhtNode;
use super::tracker::{AnnounceEvent, TrackerClient};
use super::{DownloadConfig, DownloadEvent};

/// Largest block a peer may ask for in a single Request message (16 KiB, the
/// de-facto BitTorrent maximum). `length` is peer-controlled, so anything
/// bigger is rejected instead of allocated.
pub(crate) const MAX_REQUEST_BLOCK_SIZE: usize = 16 * 1024;

/// Information the engine needs about a seeding torrent.
#[derive(Clone)]
pub struct SeedEntry {
    pub info_hash: String,
    /// Raw 20-byte info hash for the wire protocol.
    pub info_hash_bytes: [u8; 20],
    /// `Arc` so serving a block doesn't deep-copy the file list every
    /// 16 KiB request across all connected leechers.
    pub metadata: Arc<TorrentMetadata>,
    pub save_path: PathBuf,
    pub trackers: Vec<String>,
    pub total_size: u64,
    pub uploaded: Arc<RwLock<u64>>,
    /// Number of currently connected peers for this torrent.
    pub peer_count: Arc<AtomicU64>,
}

/// Per-torrent seeding statistics snapshot.
pub struct SeedStats {
    pub info_hash: String,
    pub uploaded: u64,
    pub peer_count: u64,
}

/// RAII guard that decrements a peer count when dropped.
struct PeerCountGuard(Arc<AtomicU64>);

impl Drop for PeerCountGuard {
    fn drop(&mut self) {
        let prev = self.0.fetch_sub(1, Ordering::Relaxed);
        // Guard against underflow.
        if prev == 0 {
            self.0.store(0, Ordering::Relaxed);
        }
    }
}

/// The seeding engine.
///
/// Call [`SeedingEngine::start`] once during application startup.
/// It spawns background tasks for:
///   - A TCP listener that accepts incoming peer connections.
///   - A periodic tracker announcer for all registered torrents.
///   - Outbound connections to peers returned by trackers.
pub struct SeedingEngine {
    /// Torrents we are seeding, keyed by hex info-hash.
    entries: Arc<RwLock<HashMap<String, SeedEntry>>>,
    /// Our peer ID.
    peer_id: [u8; 20],
    /// Listening port (first port that binds successfully).
    listen_port: Arc<RwLock<u16>>,
    /// Config snapshot.
    config: Arc<RwLock<DownloadConfig>>,
    /// Event sender.
    event_tx: broadcast::Sender<DownloadEvent>,
    /// Addresses we've already connected/attempted so we don't spam.
    connected_addrs: Arc<RwLock<HashSet<(String, SocketAddr)>>>,
    /// Shared HTTP client for tracker announces.
    http_client: reqwest::Client,
    /// Background handles.
    _handles: Vec<JoinHandle<()>>,
    /// DHT node (None if disabled).
    dht: Option<Arc<DhtNode>>,
    /// Shared bandwidth limiters; serve loops gate uploaded blocks through
    /// each torrent's upload handle.
    bandwidth: Arc<super::Bandwidth>,
}

impl SeedingEngine {
    /// Create the engine (does not start yet).
    pub fn new(
        peer_id: [u8; 20],
        config: Arc<RwLock<DownloadConfig>>,
        event_tx: broadcast::Sender<DownloadEvent>,
        dht: Option<Arc<DhtNode>>,
        http_client: reqwest::Client,
        bandwidth: Arc<super::Bandwidth>,
    ) -> Self {
        Self {
            entries: Arc::new(RwLock::new(HashMap::new())),
            peer_id,
            listen_port: Arc::new(RwLock::new(0)),
            config,
            event_tx,
            connected_addrs: Arc::new(RwLock::new(HashSet::new())),
            http_client,
            _handles: Vec::new(),
            dht,
            bandwidth,
        }
    }

    /// Spawn background tasks.  Must be called once.
    pub async fn start(&mut self) -> Result<()> {
        let (port_start, port_end) = {
            let cfg = self.config.read().await;
            cfg.port_range
        };

        // Bind listener to the first available port in range.
        let listener = Self::bind_listener(port_start, port_end).await?;
        let bound_port = listener.local_addr()?.port();
        *self.listen_port.write().await = bound_port;
        tracing::info!("Seeding engine listening on port {}", bound_port);

        let dht_port = self.dht.as_ref().map(|d| d.port());
        let enable_pex = {
            let cfg = self.config.read().await;
            cfg.enable_pex
        };

        // Spawn TCP accept loop.
        let entries = self.entries.clone();
        let peer_id = self.peer_id;
        let event_tx = self.event_tx.clone();
        let bandwidth = self.bandwidth.clone();
        let h1 = tokio::spawn(async move {
            Self::accept_loop(listener, entries, peer_id, event_tx, dht_port, enable_pex, bandwidth).await;
        });

        // Spawn tracker announce loop (also connects out to peers).
        let entries2 = self.entries.clone();
        let peer_id2 = self.peer_id;
        let listen_port = self.listen_port.clone();
        let event_tx2 = self.event_tx.clone();
        let connected2 = self.connected_addrs.clone();
        let http_client = self.http_client.clone();
        let bandwidth2 = self.bandwidth.clone();
        let h2 = tokio::spawn(async move {
            Self::announce_loop(entries2, peer_id2, listen_port, event_tx2, connected2, dht_port, enable_pex, http_client, bandwidth2).await;
        });

        self._handles.push(h1);
        self._handles.push(h2);
        Ok(())
    }

    /// Register a torrent for seeding.
    pub async fn add(&self, entry: SeedEntry) {
        tracing::info!(
            "Seeding engine: registering {} ({})",
            entry.metadata.name,
            entry.info_hash
        );
        self.entries.write().await.insert(entry.info_hash.clone(), entry);
    }

    /// Remove a torrent from seeding.
    pub async fn remove(&self, info_hash: &str) {
        self.entries.write().await.remove(info_hash);
    }

    /// Get the port the engine is listening on.
    pub async fn port(&self) -> u16 {
        *self.listen_port.read().await
    }

    /// Number of torrents currently registered.
    pub async fn count(&self) -> usize {
        self.entries.read().await.len()
    }

    /// Get per-torrent seeding stats for syncing to the UI.
    pub async fn get_stats(&self) -> Vec<SeedStats> {
        let entries = self.entries.read().await;
        let mut stats = Vec::with_capacity(entries.len());
        for entry in entries.values() {
            stats.push(SeedStats {
                info_hash: entry.info_hash.clone(),
                uploaded: *entry.uploaded.read().await,
                peer_count: entry.peer_count.load(Ordering::Relaxed),
            });
        }
        stats
    }

    // ─── internal ───────────────────────────────────────────────

    async fn bind_listener(start: u16, end: u16) -> Result<TcpListener> {
        for port in start..=end {
            match TcpListener::bind(("0.0.0.0", port)).await {
                Ok(l) => return Ok(l),
                Err(_) => continue,
            }
        }
        anyhow::bail!("No port available in range {}–{}", start, end);
    }

    /// Accept incoming peer connections.
    async fn accept_loop(
        listener: TcpListener,
        entries: Arc<RwLock<HashMap<String, SeedEntry>>>,
        our_peer_id: [u8; 20],
        event_tx: broadcast::Sender<DownloadEvent>,
        dht_port: Option<u16>,
        enable_pex: bool,
        bandwidth: Arc<super::Bandwidth>,
    ) {
        loop {
            match listener.accept().await {
                Ok((stream, addr)) => {
                    tracing::debug!("Incoming connection from {}", addr);
                    let entries = entries.clone();
                    let event_tx = event_tx.clone();
                    let bandwidth = bandwidth.clone();
                    tokio::spawn(async move {
                        if let Err(e) =
                            Self::handle_peer(stream, addr, entries, our_peer_id, event_tx, dht_port, enable_pex, bandwidth).await
                        {
                            tracing::debug!("Peer {} disconnected: {:#}", addr, e);
                        }
                    });
                }
                Err(e) => {
                    tracing::warn!("Accept error: {}", e);
                    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                }
            }
        }
    }

    /// Handle a single peer connection (handshake → message loop).
    #[allow(clippy::too_many_arguments)]
    async fn handle_peer(
        mut stream: TcpStream,
        addr: SocketAddr,
        entries: Arc<RwLock<HashMap<String, SeedEntry>>>,
        our_peer_id: [u8; 20],
        event_tx: broadcast::Sender<DownloadEvent>,
        dht_port: Option<u16>,
        enable_pex: bool,
        bandwidth: Arc<super::Bandwidth>,
    ) -> Result<()> {
        // Set TCP keepalive / timeouts.
        stream.set_nodelay(true)?;

        // 1. Read the peer's handshake (raw, before BufReader wrapping).
        let mut hs_buf = [0u8; 68];
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            stream.read_exact(&mut hs_buf),
        )
        .await
        .context("Handshake read timeout")?
        .context("Read handshake")?;

        let peer_hs = Handshake::deserialize(&hs_buf)?;
        let info_hash_hex = hex::encode(peer_hs.info_hash);

        // 2. Look up the torrent.
        let entry = {
            let map = entries.read().await;
            map.get(&info_hash_hex).cloned()
        };
        let entry = entry.context("Unknown info hash from peer")?;

        // 3. Send our handshake (raw write before wrapping).
        let our_hs = Handshake::new(entry.info_hash_bytes, our_peer_id);
        stream.write_all(&our_hs.serialize()).await?;
        stream.flush().await?;

        // Wrap in BufReader for cancellation-safe reads in the select! loop.
        let mut stream = BufReader::new(stream);

        tracing::info!(
            "Peer {} connected for {} ({})",
            addr,
            entry.metadata.name,
            info_hash_hex
        );

        let _ = event_tx.send(DownloadEvent::PeerConnected {
            info_hash: info_hash_hex.clone(),
            peer_addr: addr.to_string(),
        });

        // Track peer count for this torrent.
        entry.peer_count.fetch_add(1, Ordering::Relaxed);
        // Ensure we decrement on any exit path.
        let _peer_guard = PeerCountGuard(entry.peer_count.clone());

        // 4. Send bitfield (all pieces available).
        let num_pieces = entry.metadata.num_pieces;
        let bitfield = Self::make_seed_bitfield(num_pieces);
        Self::send_msg(&mut stream, &Message::Bitfield(bitfield)).await?;

        // 5. Unchoke the peer immediately (we're a seed, be generous).
        Self::send_msg(&mut stream, &Message::Unchoke).await?;

        // 6. Message loop — serve piece requests.
        // NOTE: We intentionally avoid tokio::select! here because
        // read_exact is NOT cancellation-safe on TcpStream — select!
        // can cancel a partial read, consuming bytes from the stream
        // and causing message framing to go out of sync.
        // Instead, we rely on recv_msg's built-in 120s timeout.
        let mut blocks_served: u64 = 0;
        let mut last_keepalive = tokio::time::Instant::now();

        // Upload throttle for this torrent (per-torrent then global),
        // resolved once per connection.
        let up_throttle = bandwidth.upload_handle(&info_hash_hex).await;

        loop {
            let msg = Self::recv_msg(&mut stream).await;

            // Send keepalive if overdue (after each message or timeout)
            if last_keepalive.elapsed() > std::time::Duration::from_secs(90) {
                let _ = Self::send_msg(&mut stream, &Message::KeepAlive).await;
                last_keepalive = tokio::time::Instant::now();
            }

            match msg {
                Ok(Message::Request { index, begin, length }) => {
                    match Self::read_piece_data(&entry, index, begin, length).await {
                        Ok(data) => {
                            let bytes = data.len() as u64;
                            // Throttle to the configured upload rate before sending.
                            up_throttle.consume(bytes).await;
                            Self::send_msg(
                                &mut stream,
                                &Message::Piece {
                                    index,
                                    begin,
                                    data,
                                },
                            )
                            .await?;
                            *entry.uploaded.write().await += bytes;
                            blocks_served += 1;
                            if blocks_served <= 3 || blocks_served % 100 == 0 {
                                tracing::info!(
                                    "Serving piece {}/{} ({} bytes) to {} for {} [block #{}]",
                                    index, begin, bytes, addr, entry.metadata.name, blocks_served,
                                );
                            }
                        }
                        Err(e) => {
                            tracing::warn!(
                                "Failed to read piece {}/{} for {}: {:#}",
                                index, begin, entry.metadata.name, e,
                            );
                        }
                    }
                }
                Ok(Message::Interested) => {
                    tracing::info!("Peer {} interested in {}", addr, entry.metadata.name);
                }
                Ok(Message::NotInterested) | Ok(Message::Choke) => {}
                Ok(Message::Have { .. }) | Ok(Message::Bitfield(_)) => {}
                Ok(Message::HaveAll) | Ok(Message::HaveNone) => {}
                Ok(Message::SuggestPiece { .. }) | Ok(Message::AllowedFast { .. }) => {}
                Ok(Message::RejectRequest { .. }) => {}
                Ok(Message::KeepAlive) => {}
                Ok(Message::Cancel { .. }) => {}
                Ok(Message::Port(_port)) => {
                    tracing::debug!("Peer {} advertises DHT port {}", addr, _port);
                }
                Ok(Message::Extended { id: 0, data }) => {
                    // BEP 10: Extension handshake — respond with ours.
                    Self::send_ext_handshake(&mut stream, dht_port, enable_pex).await?;
                    if let Ok(hs) = parse_extension_handshake(&data) {
                        tracing::debug!(
                            "Peer {} extension handshake: client={:?}, m={:?}",
                            addr, hs.v, hs.m,
                        );
                    }
                }
                Ok(Message::Extended { id, data }) if id == UT_PEX_ID => {
                    if enable_pex {
                        if let Ok((added, _dropped)) = parse_pex_message(&data) {
                            if !added.is_empty() {
                                tracing::debug!(
                                    "PeX from seeding peer {}: {} added peers",
                                    addr, added.len(),
                                );
                            }
                        }
                    }
                }
                Ok(Message::Extended { .. }) => {}
                Ok(_) => {}
                Err(e) => {
                    if blocks_served > 0 {
                        tracing::info!(
                            "Peer {} disconnected from {} after serving {} blocks: {:#}",
                            addr, entry.metadata.name, blocks_served, e,
                        );
                    } else {
                        tracing::debug!(
                            "Peer {} for {} disconnected without requesting data: {:#}",
                            addr, entry.metadata.name, e,
                        );
                    }
                    return Err(e);
                }
            }
        }
    }

    /// Read a block of piece data from disk.
    async fn read_piece_data(
        entry: &SeedEntry,
        piece_index: u32,
        begin: u32,
        length: u32,
    ) -> Result<Vec<u8>> {
        let save_path = entry.save_path.clone();
        let piece_length = entry.metadata.piece_length;
        let is_single = entry.metadata.is_single_file;
        // Arc clone (refcount bump) rather than a deep copy of the file list.
        let metadata = entry.metadata.clone();

        // Calculate the absolute byte offset within the torrent.
        let abs_offset = piece_index as u64 * piece_length + begin as u64;

        // `length` comes straight off the wire in a peer's Request message.
        // Refuse anything above the standard maximum block size rather than
        // letting a remote peer dictate a multi-gigabyte allocation.
        if length as usize > MAX_REQUEST_BLOCK_SIZE {
            anyhow::bail!(
                "Peer requested oversized block: {} bytes (max {})",
                length,
                MAX_REQUEST_BLOCK_SIZE,
            );
        }
        let wanted = length as usize;

        // A bulk-restored torrent has an empty file list; without file
        // entries the loop below would fall through and return zero-filled
        // data, silently seeding garbage to peers.
        if metadata.files.is_empty() {
            anyhow::bail!(
                "No file list for {} — cannot serve piece data",
                metadata.name,
            );
        }

        tokio::task::spawn_blocking(move || {
            let mut result = vec![0u8; wanted];
            let mut remaining = wanted;
            let mut buf_pos = 0usize;
            let mut file_offset_cursor = 0u64;

            for file_info in metadata.files.iter() {
                let file_end = file_offset_cursor + file_info.size;
                if abs_offset + buf_pos as u64 >= file_end {
                    file_offset_cursor = file_end;
                    continue;
                }

                let file_path = super::resolve_file_path(&save_path, &metadata.name, &file_info.path, is_single);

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

            if remaining > 0 {
                anyhow::bail!(
                    "Requested block extends past the torrent's file data \
                     ({} of {} bytes unread)",
                    remaining,
                    wanted,
                );
            }

            Ok(result)
        })
        .await?
    }

    /// Send a protocol message.
    /// Build a bitfield with all pieces set, properly zeroing spare bits
    /// in the last byte per the BitTorrent specification.
    fn make_seed_bitfield(num_pieces: usize) -> Vec<u8> {
        if num_pieces == 0 {
            return vec![];
        }
        let bf_len = num_pieces.div_ceil(8);
        let mut bitfield = vec![0xFFu8; bf_len];
        // Clear spare bits in the last byte
        let spare = bf_len * 8 - num_pieces;
        if spare > 0 {
            let last = bf_len - 1;
            bitfield[last] = 0xFF << spare;
        }
        bitfield
    }

    async fn send_msg(stream: &mut BufReader<TcpStream>, msg: &Message) -> Result<()> {
        let data = msg.serialize();
        let inner = stream.get_mut();
        inner.write_all(&data).await?;
        inner.flush().await?;
        Ok(())
    }

    /// Send a BEP 10 extension handshake with ut_pex and optional DHT port.
    async fn send_ext_handshake(
        stream: &mut BufReader<TcpStream>,
        dht_port: Option<u16>,
        enable_pex: bool,
    ) -> Result<()> {
        let payload = build_extension_handshake(dht_port, enable_pex);
        Self::send_msg(stream, &Message::Extended {
            id: 0,
            data: payload,
        }).await
    }

    /// Receive a protocol message.
    async fn recv_msg(stream: &mut BufReader<TcpStream>) -> Result<Message> {
        let mut len_buf = [0u8; 4];
        tokio::time::timeout(
            std::time::Duration::from_secs(120),
            stream.read_exact(&mut len_buf),
        )
        .await
        .context("Read timeout")?
        .context("Read message length")?;

        let len = u32::from_be_bytes(len_buf) as usize;
        if len == 0 {
            return Ok(Message::KeepAlive);
        }

        // Log the raw length prefix for every non-keepalive message.
        // This is key for diagnosing stream alignment issues.
        tracing::debug!(
            "recv_msg: len_raw={:02x?} len={}",
            len_buf, len,
        );

        // Max message: 16 KiB block + 9-byte header = ~16 KiB for pieces.
        // Extension handshakes can be larger, and bitfields for large
        // torrents can be sizable.  Use 4 MiB as a generous limit.
        if len > 4 * 1024 * 1024 {
            // Log the raw bytes for diagnostics
            let ascii: String = len_buf.iter()
                .map(|b| if b.is_ascii_graphic() || *b == b' ' { *b as char } else { '.' })
                .collect();
            // Also peek ahead to see what's in the stream
            let mut peek_ahead = [0u8; 32];
            let peeked = stream.get_ref().peek(&mut peek_ahead).await.unwrap_or(0);
            anyhow::bail!(
                "Message too large: {} bytes (raw: {:02x}{:02x}{:02x}{:02x} = {:?}, peek_ahead[{}]={:02x?})",
                len, len_buf[0], len_buf[1], len_buf[2], len_buf[3], ascii,
                peeked, &peek_ahead[..peeked.min(32)],
            );
        }

        let mut buf = vec![0u8; len];
        // Protect the body read with the same 120 s ceiling as the
        // length prefix — without it, a peer that delivers 4 bytes and
        // then stalls wedges this task indefinitely.
        tokio::time::timeout(
            std::time::Duration::from_secs(120),
            stream.read_exact(&mut buf),
        )
        .await
        .context("Read timeout (body)")?
        .context("Read message body")?;
        let msg = Message::deserialize(&buf)?;

        // Log non-trivial messages for diagnostics
        match &msg {
            Message::KeepAlive => {}
            Message::Extended { id, data } => {
                tracing::debug!(
                    "recv: Extended(id={}, {} bytes)", id, data.len(),
                );
            }
            other => {
                tracing::debug!("recv: {:?}", std::mem::discriminant(other));
            }
        }

        Ok(msg)
    }

    /// Periodically announce to trackers for all seeding torrents and
    /// connect out to peers returned by the tracker.
    #[allow(clippy::too_many_arguments)]
    async fn announce_loop(
        entries: Arc<RwLock<HashMap<String, SeedEntry>>>,
        our_peer_id: [u8; 20],
        listen_port: Arc<RwLock<u16>>,
        event_tx: broadcast::Sender<DownloadEvent>,
        connected_addrs: Arc<RwLock<HashSet<(String, SocketAddr)>>>,
        dht_port: Option<u16>,
        enable_pex: bool,
        http_client: reqwest::Client,
        bandwidth: Arc<super::Bandwidth>,
    ) {
        // Wait for the listener to be ready and the system to settle
        // after restoring potentially thousands of torrents.
        tokio::time::sleep(std::time::Duration::from_secs(15)).await;

        // Global limit on concurrent outbound peer connections to avoid
        // overwhelming the system (especially with hundreds of seeding
        // torrents each wanting dozens of peers).
        let outbound_sem = Arc::new(tokio::sync::Semaphore::new(50));

        let mut interval = tokio::time::interval(std::time::Duration::from_secs(1800));
        let mut first = true;

        loop {
            interval.tick().await;

            let port = *listen_port.read().await;
            if port == 0 {
                continue;
            }

            let snapshot: Vec<SeedEntry> = {
                entries.read().await.values().cloned().collect()
            };

            if snapshot.is_empty() {
                continue;
            }

            let event = if first {
                first = false;
                AnnounceEvent::Started
            } else {
                AnnounceEvent::None
            };

            tracing::info!(
                "Announcing {} seeding torrent(s) to trackers (port {})",
                snapshot.len(),
                port,
            );

            // Process in batches to avoid overwhelming the system on
            // startup with thousands of seeding torrents.
            const BATCH_SIZE: usize = 50;
            const BATCH_DELAY: std::time::Duration = std::time::Duration::from_secs(2);
            let announce_sem = Arc::new(tokio::sync::Semaphore::new(10));

            for (batch_idx, batch) in snapshot.chunks(BATCH_SIZE).enumerate() {
                if batch_idx > 0 {
                    tokio::time::sleep(BATCH_DELAY).await;
                }

                let mut announce_handles = Vec::new();

                for entry in batch {
                    let sem = announce_sem.clone();
                    let event_tx_c = event_tx.clone();
                    let connected_c = connected_addrs.clone();
                    let peer_id = our_peer_id;
                    let osem = outbound_sem.clone();
                    let entry = entry.clone();
                    let hc = http_client.clone();
                    let bw_t = bandwidth.clone();

                    let handle = tokio::spawn(async move {
                        let _permit = sem.acquire().await;
                        let mut client =
                            TrackerClient::with_client(entry.info_hash.clone(), entry.trackers.clone(), Some(hc));
                        client.set_port(port);
                        let uploaded = *entry.uploaded.read().await;
                        client.set_stats(uploaded, entry.total_size, 0);

                        match client.announce(event).await {
                            Ok(resp) => {
                                if !resp.peers.is_empty() {
                                    tracing::info!(
                                        "Tracker OK for {}: {} seeds, {} leeches, {} peers, interval {}s",
                                        &entry.metadata.name,
                                        resp.complete,
                                        resp.incomplete,
                                        resp.peers.len(),
                                        resp.interval,
                                    );
                                }
                                let _ = event_tx_c.send(DownloadEvent::TrackerResponse {
                                    info_hash: entry.info_hash.clone(),
                                    peers: resp.peers.len(),
                                });

                                const MAX_OUTBOUND_PER_TORRENT: usize = 3;
                                let mut outbound_count = 0;

                                for peer_addr in &resp.peers {
                                    if outbound_count >= MAX_OUTBOUND_PER_TORRENT {
                                        break;
                                    }
                                    let key = (entry.info_hash.clone(), *peer_addr);
                                    let already = {
                                        let set = connected_c.read().await;
                                        set.contains(&key)
                                    };
                                    if already {
                                        continue;
                                    }
                                    connected_c.write().await.insert(key);
                                    outbound_count += 1;

                                    let entry_c2 = entry.clone();
                                    let addr = *peer_addr;
                                    let etx = event_tx_c.clone();
                                    let cc = connected_c.clone();
                                    let osem_c = osem.clone();
                                    let bw = bw_t.clone();
                                    tokio::spawn(async move {
                                        let _permit = osem_c.acquire().await;
                                        if let Err(e) = Self::connect_to_peer(
                                            addr, &entry_c2, peer_id, etx, dht_port, enable_pex, bw,
                                        ).await {
                                            tracing::debug!(
                                                "Outbound peer {} for {} failed: {:#}",
                                                addr, entry_c2.metadata.name, e,
                                            );
                                        }
                                        cc.write().await.remove(&(entry_c2.info_hash.clone(), addr));
                                    });
                                }
                            }
                            Err(e) => {
                                tracing::warn!(
                                    "Tracker announce failed for {}: {:#}",
                                    &entry.metadata.name,
                                    e
                                );
                            }
                        }
                    });
                    announce_handles.push(handle);
                }

                for h in announce_handles {
                    let _ = h.await;
                }

                tracing::info!(
                    "Announce batch {}/{} complete",
                    batch_idx + 1,
                    snapshot.len().div_ceil(BATCH_SIZE),
                );
            }

            tracing::info!("Announce cycle complete");

            // `connected_addrs` entries are removed when each connection ends
            // (see `connect_to_peer`), so under normal churn the set tracks
            // only live connections and stays small. Hitting this cap means
            // entries are leaking; clear as an OOM backstop but log it, since
            // wiping the set also drops dedup for currently-live connections.
            let max_tracked = 50_000;
            let mut set = connected_addrs.write().await;
            if set.len() > max_tracked {
                tracing::warn!(
                    "connected_addrs exceeded {} entries — clearing (possible connection-tracking leak)",
                    max_tracked
                );
                set.clear();
            }
        }
    }

    /// Connect outbound to a peer and serve pieces (seeder-initiated).
    #[allow(clippy::too_many_arguments)]
    async fn connect_to_peer(
        addr: SocketAddr,
        entry: &SeedEntry,
        our_peer_id: [u8; 20],
        event_tx: broadcast::Sender<DownloadEvent>,
        dht_port: Option<u16>,
        enable_pex: bool,
        bandwidth: Arc<super::Bandwidth>,
    ) -> Result<()> {
        // Connect with timeout
        let mut stream = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            TcpStream::connect(addr),
        )
        .await
        .context("Connect timeout")?
        .context("Connect failed")?;

        stream.set_nodelay(true)?;

        // Send our handshake first (we're initiating)
        let our_hs = Handshake::new(entry.info_hash_bytes, our_peer_id);
        stream.write_all(&our_hs.serialize()).await?;
        stream.flush().await?;

        // Read the peer's handshake (raw, before BufReader wrapping)
        let mut hs_buf = [0u8; 68];
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            stream.read_exact(&mut hs_buf),
        )
        .await
        .context("Handshake read timeout")?
        .context("Read handshake")?;

        let peer_hs = Handshake::deserialize(&hs_buf)?;
        if peer_hs.info_hash != entry.info_hash_bytes {
            anyhow::bail!("Info hash mismatch from peer");
        }

        let peer_ext = peer_hs.supports_extensions();
        tracing::debug!(
            "Connected to peer {} for {} ({}) [reserved: {:02x?}, peer_id: {:?}, ext: {}]",
            addr,
            entry.metadata.name,
            entry.info_hash,
            &peer_hs.reserved,
            std::str::from_utf8(&peer_hs.peer_id[..8]).unwrap_or("?"),
            peer_ext,
        );

        let _ = event_tx.send(DownloadEvent::PeerConnected {
            info_hash: entry.info_hash.clone(),
            peer_addr: addr.to_string(),
        });

        // Track peer count for this torrent.
        entry.peer_count.fetch_add(1, Ordering::Relaxed);
        let _peer_guard = PeerCountGuard(entry.peer_count.clone());

        // Wrap in BufReader for cancellation-safe reads.
        let mut stream = BufReader::new(stream);

        // If both sides support BEP 10, send our extension handshake first
        if peer_ext {
            Self::send_ext_handshake(&mut stream, dht_port, enable_pex).await?;
        }

        // Send bitfield (all pieces available)
        let num_pieces = entry.metadata.num_pieces;
        let bitfield = Self::make_seed_bitfield(num_pieces);
        Self::send_msg(&mut stream, &Message::Bitfield(bitfield)).await?;

        // Unchoke the peer immediately
        Self::send_msg(&mut stream, &Message::Unchoke).await?;

        // Message loop — serve piece requests to the peer.
        // NOTE: No tokio::select! — read_exact is not cancellation-safe.
        let mut blocks_served: u64 = 0;
        let mut last_keepalive = tokio::time::Instant::now();

        // Upload throttle for this torrent (per-torrent then global).
        let up_throttle = bandwidth.upload_handle(&entry.info_hash).await;

        loop {
            let msg = Self::recv_msg(&mut stream).await;

            if last_keepalive.elapsed() > std::time::Duration::from_secs(90) {
                let _ = Self::send_msg(&mut stream, &Message::KeepAlive).await;
                last_keepalive = tokio::time::Instant::now();
            }

            match msg {
                Ok(Message::Request { index, begin, length }) => {
                    match Self::read_piece_data(entry, index, begin, length).await {
                        Ok(data) => {
                            let bytes = data.len() as u64;
                            // Throttle to the configured upload rate before sending.
                            up_throttle.consume(bytes).await;
                            Self::send_msg(
                                &mut stream,
                                &Message::Piece {
                                    index,
                                    begin,
                                    data,
                                },
                            )
                            .await?;
                            *entry.uploaded.write().await += bytes;
                            blocks_served += 1;
                            if blocks_served <= 3 || blocks_served % 100 == 0 {
                                tracing::info!(
                                    "Serving piece {}/{} ({} bytes) to {} for {} [block #{}]",
                                    index, begin, bytes, addr, entry.metadata.name, blocks_served,
                                );
                            }
                        }
                        Err(e) => {
                            tracing::warn!(
                                "Failed to read piece {}/{} for {}: {:#}",
                                index, begin, entry.metadata.name, e,
                            );
                        }
                    }
                }
                Ok(Message::Interested) => {
                    tracing::info!("Peer {} interested in {}", addr, entry.metadata.name);
                }
                Ok(Message::NotInterested) | Ok(Message::Choke) => {}
                Ok(Message::Have { .. }) | Ok(Message::Bitfield(_)) => {}
                Ok(Message::HaveAll) | Ok(Message::HaveNone) => {}
                Ok(Message::SuggestPiece { .. }) | Ok(Message::AllowedFast { .. }) => {}
                Ok(Message::RejectRequest { .. }) => {}
                Ok(Message::KeepAlive) => {}
                Ok(Message::Cancel { .. }) => {}
                Ok(Message::Port(_port)) => {
                    tracing::debug!("Peer {} advertises DHT port {}", addr, _port);
                }
                Ok(Message::Extended { id: 0, data }) => {
                    // BEP 10 — we already sent ours proactively, just parse theirs.
                    if let Ok(hs) = parse_extension_handshake(&data) {
                        tracing::debug!(
                            "Peer {} extension handshake: client={:?}, m={:?}",
                            addr, hs.v, hs.m,
                        );
                    }
                }
                Ok(Message::Extended { id, data }) if id == UT_PEX_ID => {
                    if enable_pex {
                        if let Ok((added, _dropped)) = parse_pex_message(&data) {
                            if !added.is_empty() {
                                tracing::debug!(
                                    "PeX from outbound seeding peer {}: {} added peers",
                                    addr, added.len(),
                                );
                            }
                        }
                    }
                }
                Ok(Message::Extended { .. }) => {}
                Ok(_) => {}
                Err(e) => {
                    if blocks_served > 0 {
                        tracing::info!(
                            "Peer {} disconnected from {} after serving {} blocks: {:#}",
                            addr, entry.metadata.name, blocks_served, e,
                        );
                    } else {
                        tracing::debug!(
                            "Peer {} for {} disconnected without requesting data: {:#}",
                            addr, entry.metadata.name, e,
                        );
                    }
                    return Err(e);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::torrent::{FileInfo, FilePriority};

    fn seed_entry(files: Vec<FileInfo>, total_size: u64) -> SeedEntry {
        let metadata = TorrentMetadata {
            info_hash: "a".repeat(40),
            name: "Test Torrent".to_string(),
            total_size,
            piece_length: 16384,
            num_pieces: 1,
            piece_hashes: Arc::new(vec![[0u8; 20]]),
            files,
            is_single_file: true,
            announce: None,
            announce_list: vec![],
            comment: None,
            created_by: None,
            creation_date: None,
            is_private: false,
        };
        SeedEntry {
            info_hash: metadata.info_hash.clone(),
            info_hash_bytes: [0u8; 20],
            metadata: Arc::new(metadata),
            save_path: PathBuf::from("/nonexistent"),
            trackers: vec![],
            total_size,
            uploaded: Arc::new(RwLock::new(0)),
            peer_count: Arc::new(AtomicU64::new(0)),
        }
    }

    /// A peer-supplied Request length above the 16 KiB maximum must be
    /// rejected outright rather than driving a huge allocation.
    #[tokio::test]
    async fn rejects_oversized_request_length() {
        let entry = seed_entry(
            vec![FileInfo {
                path: PathBuf::from("file.bin"),
                size: 16384,
                start_piece: 0,
                end_piece: 0,
                start_offset: 0,
                priority: FilePriority::Normal,
            }],
            16384,
        );
        let err = SeedingEngine::read_piece_data(&entry, 0, 0, 1 << 30)
            .await
            .expect_err("oversized request must be rejected");
        assert!(
            err.to_string().contains("oversized"),
            "unexpected error: {err}"
        );
    }

    /// A block exactly at the maximum size is not rejected by the cap
    /// (it fails later, on the missing file, not on the length check).
    #[tokio::test]
    async fn allows_max_sized_request() {
        let entry = seed_entry(
            vec![FileInfo {
                path: PathBuf::from("file.bin"),
                size: 16384,
                start_piece: 0,
                end_piece: 0,
                start_offset: 0,
                priority: FilePriority::Normal,
            }],
            16384,
        );
        let err = SeedingEngine::read_piece_data(&entry, 0, 0, MAX_REQUEST_BLOCK_SIZE as u32)
            .await
            .expect_err("no file on disk");
        assert!(
            !err.to_string().contains("oversized"),
            "max-size request must pass the length cap: {err}"
        );
    }

    /// Torrents restored without a file list must not serve zero-filled
    /// garbage to peers.
    #[tokio::test]
    async fn rejects_request_without_file_list() {
        let entry = seed_entry(Vec::new(), 16384);
        let err = SeedingEngine::read_piece_data(&entry, 0, 0, 1024)
            .await
            .expect_err("empty file list must be an error");
        assert!(
            err.to_string().contains("No file list"),
            "unexpected error: {err}"
        );
    }
    /// A request whose tail runs past the end of the real file data must be
    /// refused rather than served as partially zero-filled bytes. The other
    /// tests here use a nonexistent save_path and short-circuit on the file
    /// open, never reaching this guard.
    #[tokio::test]
    async fn rejects_request_past_end_of_file_data() {
        let dir = tempfile::tempdir().unwrap();
        let contents: Vec<u8> = (0..100u8).collect();
        // is_single_file + path "file.bin" resolves to <save_path>/file.bin.
        std::fs::write(dir.path().join("file.bin"), &contents).unwrap();

        let mut entry = seed_entry(
            vec![FileInfo {
                path: PathBuf::from("file.bin"),
                size: 100,
                start_piece: 0,
                end_piece: 0,
                start_offset: 0,
                priority: FilePriority::Normal,
            }],
            100,
        );
        entry.save_path = dir.path().to_path_buf();

        let err = SeedingEngine::read_piece_data(&entry, 0, 50, 100)
            .await
            .expect_err("50..150 runs 50 bytes past the 100-byte file");
        assert!(
            err.to_string().contains("past the torrent's file data"),
            "unexpected error: {err}"
        );

        // Not vacuous: a request fully inside the file returns the real bytes.
        let data = SeedingEngine::read_piece_data(&entry, 0, 25, 50)
            .await
            .expect("an in-range request must succeed");
        assert_eq!(data, contents[25..75].to_vec());
    }

    /// An inverted (therefore empty) port range must fail immediately with a
    /// clear error rather than binding anything.
    #[tokio::test]
    async fn bind_listener_rejects_an_empty_port_range() {
        let err = SeedingEngine::bind_listener(1, 0)
            .await
            .expect_err("1..=0 contains no ports");
        assert!(
            err.to_string().contains("No port available"),
            "unexpected error: {err}"
        );
    }
}
