//! Rustorrent - A headless NAS-deployable torrent client with web UI
//!
//! Features:
//! - Web UI on configurable port with TailwindCSS
//! - Import torrents and configuration from qBittorrent
//! - Configuration stored in redb embedded database
//! - NAS connectivity (SMB/CIFS, NFS)
//! - BitTorrent protocol with DHT, PeX, LPD support

// Allow dead code for engine modules not yet fully wired up
#![allow(dead_code)]

mod torrent;
mod qbittorrent;
mod nas;
mod scanner;
mod download;
mod config;
mod db;
mod web;
mod webhook;
mod email;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{broadcast, Mutex, RwLock};
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

use download::{DownloadManager, DownloadEvent, SeedingEngine, DownloadEngine, DhtNode, ReconcileStatus};
use rustorrent_mdns::{MdnsAnnouncer, MdnsListener, CompletionAnnouncement, DiscoveryEvent, ServerAnnouncement};

/// Application name
const APP_NAME: &str = "Rustorrent";

/// How often the background location poll sweeps completed torrents.
/// Overridable via `RUSTORRENT_LOCATION_POLL_SECS`; `0` disables the poll.
const LOCATION_POLL_INTERVAL: Duration = Duration::from_secs(5 * 60);
/// Delay before the first poll so startup (restore + pending-move retry)
/// settles instead of racing it. Overridable via
/// `RUSTORRENT_LOCATION_POLL_INITIAL_DELAY_SECS`.
const LOCATION_POLL_INITIAL_DELAY: Duration = Duration::from_secs(60);

/// Location-poll timing from the environment. Returns `None` when the poll
/// is disabled (`RUSTORRENT_LOCATION_POLL_SECS=0`).
fn location_poll_config() -> Option<(Duration, Duration)> {
    fn secs(var: &str, default: u64) -> u64 {
        match std::env::var(var) {
            Ok(raw) => match raw.parse() {
                Ok(v) => v,
                Err(_) => {
                    tracing::warn!(
                        "{var}={raw:?} is not a number of seconds; using default {default}"
                    );
                    default
                }
            },
            Err(_) => default,
        }
    }
    let interval = secs(
        "RUSTORRENT_LOCATION_POLL_SECS",
        LOCATION_POLL_INTERVAL.as_secs(),
    );
    if interval == 0 {
        return None;
    }
    let initial = secs(
        "RUSTORRENT_LOCATION_POLL_INITIAL_DELAY_SECS",
        LOCATION_POLL_INITIAL_DELAY.as_secs(),
    );
    Some((Duration::from_secs(initial), Duration::from_secs(interval)))
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Initialize logging
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "rustorrent=info,tower_http=info".into()),
        )
        .with(tracing_subscriber::fmt::layer())
        .init();

    tracing::info!("Starting {} v{}", APP_NAME, env!("CARGO_PKG_VERSION"));

    // Open database
    let db_path = config::db_path();
    tracing::info!("Database: {}", db_path.display());

    let database = db::open_shared(&db_path)?;

    // Load or create configuration
    let mut app_config = database.load_config()?;

    // Allow port override via environment variable
    if let Ok(port_str) = std::env::var("RUSTORRENT_PORT") {
        if let Ok(port) = port_str.parse::<u16>() {
            app_config.web_port = port;
        }
    }

    // Allow incomplete path override via environment variable
    if let Ok(inc) = std::env::var("RUSTORRENT_INCOMPLETE_DIR") {
        app_config.incomplete_path = Some(PathBuf::from(inc));
    }

    // Allow global speed caps to be overridden via environment variables
    // (decimal MB/s). Absent → keep stored config; a valid value overrides;
    // empty/0 → unlimited; garbage → warn and keep stored config.
    fn env_speed_limit(var: &str, label: &str, stored: u64) -> u64 {
        match std::env::var(var) {
            Err(_) => stored,
            Ok(raw) => match config::parse_mb_per_sec(&raw) {
                Some(bps) => {
                    tracing::info!("{} speed limit from {}: {} bytes/sec", label, var, bps);
                    bps
                }
                None => {
                    let t = raw.trim();
                    if t.is_empty() || t == "0" {
                        tracing::info!("{} speed limit from {}: unlimited", label, var);
                        0
                    } else {
                        tracing::warn!("Ignoring invalid {}='{}' (expected MB/s)", var, raw);
                        stored
                    }
                }
            },
        }
    }
    app_config.download.download_limit =
        env_speed_limit("RUSTORRENT_DOWNLOAD_LIMIT_MB", "Download", app_config.download.download_limit);
    app_config.download.upload_limit =
        env_speed_limit("RUSTORRENT_UPLOAD_LIMIT_MB", "Upload", app_config.download.upload_limit);

    // Seed webhook URLs from environment variable
    if let Ok(urls_str) = std::env::var("RUSTORRENT_WEBHOOK_URLS") {
        let urls: Vec<String> = urls_str
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if !urls.is_empty() {
            tracing::info!("Webhook URLs configured from environment: {}", urls.len());
            app_config.webhook.urls = urls;
        }
    }

    // Admin password (optional — when unset, no authentication required)
    let admin_password = std::env::var("RUSTORRENT_ADMIN_PASSWORD").ok().filter(|s| !s.is_empty());
    let jwt_secret_path = config::data_dir().join("jwt_secret.key");
    let auth_state = web::AuthState::new(admin_password.clone(), jwt_secret_path);
    if admin_password.is_some() {
        tracing::info!("Admin authentication is ENABLED (RUSTORRENT_ADMIN_PASSWORD is set)");
    } else {
        tracing::info!("Admin authentication is DISABLED (set RUSTORRENT_ADMIN_PASSWORD to enable)");
    }

    tracing::info!("Web UI will be available at http://{}", app_config.socket_addr());

    // Initialize download manager
    let download_manager = Arc::new(DownloadManager::new(app_config.download.clone()));

    // Set incomplete download path if configured
    if let Some(ref inc) = app_config.incomplete_path {
        tracing::info!("Incomplete downloads will go to: {}", inc.display());
        download_manager.set_incomplete_path(Some(inc.clone())).await;
    }

    // Restore persisted torrent states into the download manager.
    // Process one at a time so we don't hold all metadata in memory
    // simultaneously (piece_hashes for 2000+ torrents can exceed 2GB).
    {
        let torrent_states = database.load_torrent_states()?;
        let total = torrent_states.len();
        if total > 0 {
            tracing::info!("Restoring {} torrent(s) from database", total);
            let mut restored = 0usize;
            let mut hashes_fixed = 0usize;
            // Old keys that were successfully re-restored under a corrected
            // hash — only these may be pruned. Records we could not restore
            // keep their (bad) key so a later run can retry them.
            let mut bad_hashes: Vec<String> = Vec::new();
            let mut unmigrated_hashes: Vec<String> = Vec::new();
            let mut normalized_records = 0usize;

            for state in torrent_states {
                let needs_fix = state.info_hash.len() == 80;
                match download_manager.restore_torrent(&state).await {
                    Ok(outcome) => {
                        restored += 1;
                        if needs_fix {
                            hashes_fixed += 1;
                            bad_hashes.push(state.info_hash.clone());
                        }
                        // An older build stamped completion on metadata-less
                        // magnets. `restore_torrent` corrects the in-memory
                        // copy; rewrite the row so the correction sticks
                        // instead of being re-read (and re-applied) forever.
                        if outcome.normalized_bogus_completion {
                            if let Some(ts) =
                                download_manager.persistable_state(&state.info_hash).await
                            {
                                if let Err(e) = database.save_torrent_state(&ts) {
                                    tracing::warn!(
                                        "Failed to rewrite normalised record for {}: {}",
                                        state.info_hash,
                                        e,
                                    );
                                } else {
                                    normalized_records += 1;
                                }
                            }
                        }
                        tracing::debug!("  {} ({})", state.name, state.info_hash);
                    }
                    Err(e) => {
                        if needs_fix {
                            unmigrated_hashes.push(state.info_hash.clone());
                        }
                        tracing::warn!("  Failed to restore {}: {}", state.info_hash, e);
                    }
                }
                // `state` is dropped here, freeing its metadata
            }
            if !unmigrated_hashes.is_empty() {
                tracing::warn!(
                    "Migration: {} double-hex-encoded record(s) could not be restored and were \
                     left untouched in the database (will retry next start): {}",
                    unmigrated_hashes.len(),
                    unmigrated_hashes.join(", ")
                );
            }
            if normalized_records > 0 {
                tracing::info!(
                    "Cleared bogus completion on {} metadata-less torrent(s) in the database",
                    normalized_records,
                );
            }
            tracing::info!("Restored {}/{} torrent(s) into download manager", restored, total);

            if hashes_fixed > 0 {
                tracing::info!("Fixing {} double-hex-encoded info hash(es) in database", hashes_fixed);
                // Write the corrected records FIRST, then remove the old keys.
                // If the process dies mid-migration, the worst case is a
                // duplicate record — never a lost torrent (which the old
                // remove-then-save ordering risked).
                //
                // One committed transaction instead of N serial fsyncs, using
                // the same actual-location-plus-pending-move records as every
                // other persist path.
                let batch = download_manager.snapshot_all_states().await;
                let saved_ok = match database.save_torrent_states(&batch) {
                    Ok(()) => true,
                    Err(e) => {
                        tracing::error!("Migration: failed to save corrected records: {}", e);
                        false
                    }
                };
                // Only prune the old (bad) keys once the corrected records are
                // safely persisted.
                if saved_ok {
                    // Never delete a key we just wrote a corrected record under.
                    let written: std::collections::HashSet<&str> =
                        batch.iter().map(|s| s.info_hash.as_str()).collect();
                    let mut pruned = 0usize;
                    for old_hash in &bad_hashes {
                        if written.contains(old_hash.as_str()) {
                            continue;
                        }
                        match database.remove_torrent_state(old_hash) {
                            Ok(()) => pruned += 1,
                            Err(e) => tracing::warn!(
                                "Migration: failed to remove stale hash {} (record kept): {}",
                                old_hash,
                                e
                            ),
                        }
                    }
                    tracing::info!(
                        "Database migration complete — {} hash(es) corrected, {} stale key(s) pruned, {} left for retry",
                        hashes_fixed,
                        pruned,
                        unmigrated_hashes.len()
                    );
                } else {
                    tracing::warn!(
                        "Migration incomplete — leaving old records in place to avoid data loss; will retry next start"
                    );
                }
            }
        }
    }

    // ── Retry incomplete→final moves left pending ────────────────
    // Finished torrents whose completion-time move failed (or that were
    // restored from records predating explicit pending-move persistence)
    // still owe their data a move into the library. The engine only moves
    // at completion time, so drive those retries once at startup; anything
    // still failing stays pending for the reconcile endpoint.
    {
        let outcome = download_manager.retry_pending_moves().await;
        // Persist relocated torrents and cleared vanished-data moves alike:
        // a cleared move left unflushed would resurrect from the stale row.
        // Failures warn here (one-shot at boot); the poll and sweeps re-drive.
        let mut settled = outcome.moved;
        settled.extend(outcome.cleared_missing);
        let failed = download_manager.persist_hashes(&database, &settled).await;
        if !failed.is_empty() {
            tracing::warn!(
                "Startup retry: failed to persist {} settled torrent(s); sweeps will re-drive them",
                failed.len()
            );
        }
    }

    // ── Enrich metadata from qBittorrent BT_backup ──────────────
    // Torrents imported from qBittorrent may lack piece info
    // (num_pieces, piece_length, piece_hashes). If a BT_backup
    // directory is available, re-parse the .torrent files to fill
    // in the missing metadata so the seeding engine can serve data.
    if let Ok(bt_backup) = std::env::var("RUSTORRENT_BT_BACKUP") {
        tracing::info!("BT_backup path configured: {}", bt_backup);
        let bt_path = std::path::Path::new(&bt_backup);
        if bt_path.is_dir() {
            use crate::torrent::TorrentParser;
            let torrents = download_manager.get_torrents().await;
            let needs_enrich = torrents.iter().filter(|t| t.metadata.num_pieces == 0).count();
            tracing::info!(
                "BT_backup: {} torrents total, {} need metadata enrichment",
                torrents.len(), needs_enrich,
            );
            let mut enriched = 0usize;
            let mut missing = 0usize;
            // Accumulate the enriched records and flush them in a single
            // transaction instead of one fsync-committed write per torrent.
            let mut enriched_batch: Vec<config::TorrentState> = Vec::new();
            for t in &torrents {
                if t.metadata.num_pieces > 0 {
                    continue; // already has piece info
                }
                let torrent_path = bt_path.join(format!("{}.torrent", t.info_hash));
                if torrent_path.exists() {
                    match TorrentParser::parse_file(&torrent_path) {
                        Ok(tf) => {
                            if download_manager
                                .enrich_metadata(&t.info_hash, &tf.metadata)
                                .await
                            {
                                enriched += 1;
                                // Re-persist with full metadata, recording the
                                // actual location plus any pending move (see
                                // persistable_state) instead of the pending
                                // destination as the location.
                                if let Some(ts) =
                                    download_manager.persistable_state(&t.info_hash).await
                                {
                                    enriched_batch.push(ts);
                                }
                            }
                        }
                        Err(e) => {
                            tracing::debug!(
                                "Could not parse {}: {:#}",
                                torrent_path.display(), e
                            );
                        }
                    }
                } else {
                    missing += 1;
                }
            }
            if !enriched_batch.is_empty() {
                if let Err(e) = database.save_torrent_states(&enriched_batch) {
                    tracing::error!("Failed to persist enriched metadata batch: {}", e);
                }
            }
            if enriched > 0 || missing > 0 {
                tracing::info!(
                    "Metadata enrichment from BT_backup: {} enriched, {} without .torrent file",
                    enriched, missing,
                );
            }
        }
    }

    // ── DHT node ──────────────────────────────────────────────────
    let dht_node = {
        let config_arc = download_manager.config_arc();
        let cfg = config_arc.read().await;
        let enable_dht = cfg.enable_dht;
        let dht_port = cfg.port_range.0;
        drop(cfg);

        if enable_dht {
            match DhtNode::new(dht_port) {
                Ok(node) => {
                    tracing::info!("DHT node started on port {}", node.port());
                    Some(Arc::new(node))
                }
                Err(e) => {
                    tracing::warn!("Failed to start DHT node: {:#}", e);
                    None
                }
            }
        } else {
            tracing::info!("DHT disabled by configuration");
            None
        }
    };

    // ── Seeding engine ────────────────────────────────────────────
    // Spin up background tasks that announce to trackers and serve
    // piece data to peers for all torrents in Seeding state.
    let mut seeding_engine = SeedingEngine::new(
        download_manager.peer_id(),
        download_manager.config_arc(),
        download_manager.event_sender(),
        dht_node.clone(),
        download_manager.http_client(),
        download_manager.bandwidth(),
    );
    match seeding_engine.start().await {
        Ok(()) => {
            let entries = download_manager.seeding_entries().await;
            let n = entries.len();
            // Register seeding torrents in batches to avoid overwhelming
            // the system with thousands of entries at once.
            const REG_BATCH: usize = 100;
            for (i, chunk) in entries.chunks(REG_BATCH).enumerate() {
                for entry in chunk {
                    seeding_engine.add(entry.clone()).await;
                }
                if i > 0 && (i + 1) * REG_BATCH < n {
                    tokio::task::yield_now().await;
                }
            }
            tracing::info!(
                "Seeding engine started — {} torrent(s) registered, port {}",
                n,
                seeding_engine.port().await,
            );
        }
        Err(e) => {
            tracing::error!("Failed to start seeding engine: {:#}", e);
        }
    }
    let seeding_engine = Arc::new(seeding_engine);

    // ── Download engine ───────────────────────────────────────────
    // Spin up background tasks that actively download torrents in
    // Downloading state: tracker announces, peer connections, piece
    // requests, verification, and disk writes.
    let download_engine = Arc::new(DownloadEngine::new(
        download_manager.clone(),
        seeding_engine.clone(),
        database.clone(),
        download_manager.peer_id(),
        download_manager.config_arc(),
        download_manager.event_sender(),
        dht_node.clone(),
    ));
    let _download_handle = download_engine.clone().start();
    tracing::info!("Download engine started");

    // Event channel for WebSocket broadcast
    let (event_tx, _) = broadcast::channel::<DownloadEvent>(1000);

    // Forward download manager events to the broadcast channel
    let mut event_rx = download_manager.subscribe();
    let event_tx_clone = event_tx.clone();
    tokio::spawn(async move {
        loop {
            match event_rx.recv().await {
                Ok(event) => {
                    let _ = event_tx_clone.send(event);
                }
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    tracing::warn!("Event forwarder lagged by {} events", n);
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    });

    // ── mDNS completion announcer ──────────────────────────────────
    let instance_id = hostname::get()
        .map(|h| h.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "rustorrent".to_string());

    let mdns_announcer = match MdnsAnnouncer::new(&instance_id, app_config.web_port) {
        Ok(mut a) => {
            // Advertise the server itself, not just completions, so peers can
            // discover it even when no torrent has finished recently.
            let announcement = ServerAnnouncement {
                instance_id: instance_id.clone(),
                version: env!("CARGO_PKG_VERSION").to_string(),
            };
            match a.announce_server(&announcement) {
                Ok(()) => tracing::info!("mDNS server advertised (instance: {})", instance_id),
                Err(e) => tracing::warn!("mDNS server advertisement failed: {}", e),
            }
            tracing::info!("mDNS announcer started (instance: {})", instance_id);
            Some(Arc::new(Mutex::new(a)))
        }
        Err(e) => {
            tracing::warn!("mDNS announcer unavailable: {}", e);
            None
        }
    };

    // Forward DownloadCompleted events to the mDNS announcer
    if let Some(announcer) = mdns_announcer.clone() {
        let mut completion_rx = event_tx.subscribe();
        let dm = download_manager.clone();
        tokio::spawn(async move {
            loop {
                match completion_rx.recv().await {
                    Ok(DownloadEvent::DownloadCompleted(info_hash)) => {
                        if let Some(torrent) = dm.get_torrent(&info_hash).await {
                            let ann = CompletionAnnouncement {
                                info_hash: torrent.info_hash.clone(),
                                name: torrent.name.clone(),
                                total_size: torrent.total_size(),
                                timestamp: chrono::Utc::now().timestamp(),
                                instance_id: instance_id.clone(),
                            };
                            let mut guard = announcer.lock().await;
                            if let Err(e) = guard.announce_completion(&ann) {
                                tracing::warn!("mDNS announce failed: {}", e);
                            }
                        }
                    }
                    Ok(_) => {}
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        tracing::debug!("mDNS forwarder lagged by {} events", n);
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        });
    }

    // ── mDNS completion listener ───────────────────────────────────
    match MdnsListener::new(256) {
        Ok(mut listener) => {
            tracing::info!("mDNS listener started, discovering peers on LAN");
            tokio::spawn(async move {
                while let Some(event) = listener.recv().await {
                    match event {
                        DiscoveryEvent::CompletionDiscovered { announcement, host, port, addresses } => {
                            tracing::info!(
                                peer = %host,
                                port = port,
                                addrs = ?addresses,
                                info_hash = %announcement.info_hash,
                                name = %announcement.name,
                                size = announcement.total_size,
                                "Peer completed torrent"
                            );
                        }
                        DiscoveryEvent::CompletionRemoved { info_hash_prefix, .. } => {
                            tracing::debug!(
                                prefix = %info_hash_prefix,
                                "Peer revoked completion announcement"
                            );
                        }
                        DiscoveryEvent::ServerDiscovered { announcement, host, port, addresses } => {
                            tracing::info!(
                                peer = %host,
                                port = port,
                                addrs = ?addresses,
                                instance = %announcement.instance_id,
                                version = %announcement.version,
                                "Rustorrent server discovered on LAN"
                            );
                        }
                        DiscoveryEvent::ServerRemoved { instance_id, .. } => {
                            tracing::debug!(
                                instance = %instance_id,
                                "Rustorrent server withdrew its announcement"
                            );
                        }
                    }
                }
                // recv() returning None means the mDNS daemon's channel closed
                // (e.g. its background thread died); surface it instead of
                // letting LAN discovery go quiet with no explanation.
                tracing::warn!("mDNS listener stopped; LAN peer discovery is now inactive");
            });
        }
        Err(e) => {
            tracing::warn!("mDNS listener unavailable: {}", e);
        }
    }

    // ── Persist torrent state on download completion ───────────────────
    // After maybe_move_completed runs, the save_path may have changed
    // from the incomplete dir to the final category path.  Persist so
    // the correct path survives a restart.
    {
        let mut completion_rx = event_tx.subscribe();
        let dm = download_manager.clone();
        let db = database.clone();
        tokio::spawn(async move {
            loop {
                match completion_rx.recv().await {
                    Ok(DownloadEvent::DownloadCompleted(info_hash)) => {
                        // Persist the actual post-move location plus any
                        // still-pending move (see persistable_state) so the
                        // correct paths — and a retryable move — survive a
                        // restart.
                        if let Some(ts) = dm.persistable_state(&info_hash).await {
                            if let Err(e) = db.save_torrent_state(&ts) {
                                tracing::warn!(
                                    "Failed to persist completed state for {}: {}",
                                    info_hash, e
                                );
                            }
                        }
                    }
                    Ok(_) => {}
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        // A dropped DownloadCompleted would otherwise leave a
                        // torrent pointing at the incomplete dir after restart.
                        // Resync by persisting every completed/seeding torrent's
                        // current (possibly post-move) save path.
                        tracing::warn!(
                            "Completion persister lagged by {} events — resyncing completed state",
                            n
                        );
                        let completed: Vec<_> = dm.snapshot_all_states().await
                            .into_iter()
                            .filter(|ts| ts.completed)
                            .collect();
                        // One transaction, and surface failures — this path
                        // exists precisely to protect durability, so a silent
                        // write error would defeat it.
                        if let Err(e) = db.save_torrent_states(&completed) {
                            tracing::error!("Lagged-resync save failed: {}", e);
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        });
    }

    // ── Periodic seed ratio enforcement ──────────────────────────────
    let dm_ratio = download_manager.clone();
    let db_ratio = database.clone();
    let se_ratio = seeding_engine.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(60));
        loop {
            interval.tick().await;
            let stopped = dm_ratio.enforce_seed_ratio().await;
            // Persist stopped torrents so they stay Completed on restart
            for hash in &stopped {
                // Deregister from the seeding engine so it stops uploading
                // past the ratio cap and stops announcing the torrent.
                se_ratio.remove(hash).await;
                if let Some(ts) = dm_ratio.persistable_state(hash).await {
                    let _ = db_ratio.save_torrent_state(&ts);
                }
            }
        }
    });

    // Single global producer for the periodic SSE stats snapshot, so many
    // connected clients don't each clone+serialize the whole torrent list.
    let stats_rx = web::sse::spawn_stats_producer(download_manager.clone());

    // Build application state
    let state = web::AppState {
        db: database.clone(),
        download_manager: download_manager.clone(),
        config: Arc::new(RwLock::new(app_config)),
        event_tx,
        stats_rx,
        seeding_engine: seeding_engine.clone(),
        dht: dht_node.clone(),
        auth: auth_state,
        // Replaced by `start_server` with a receiver wired to the real signal.
        shutdown_rx: web::inert_shutdown(),
    };

    // ── Webhook notifications ───────────────────────────────────────
    {
        let webhook_rx = state.event_tx.subscribe();
        webhook::spawn_webhook_listener(
            webhook_rx,
            download_manager.clone(),
            state.config.clone(),
        );
        tracing::info!("Webhook notification listener started");
    }

    // ── Email notifications ─────────────────────────────────────────
    {
        let email_rx = state.event_tx.subscribe();
        email::spawn_email_listener(
            email_rx,
            download_manager.clone(),
            state.config.clone(),
        );
        tracing::info!("Email notification listener started");
    }

    // ── Background location poll ──────────────────────────────────
    // Every few minutes, sweep finished torrents and move any whose files
    // are not where they belong: stuck incomplete→final moves (e.g. a
    // storage hiccup at completion time) and wrong category folders. This
    // is the automatic counterpart of the manual
    // `/api/torrents/{hash}/move-to-final`, `/api/admin/retry-pending-moves`
    // and `/api/admin/reconcile-save-paths` endpoints — transient failures
    // heal themselves instead of stranding data in the staging directory.
    // Sweep + persist semantics live in `reconcile_and_persist`, shared with
    // the manual endpoint.
    if let Some((initial_delay, poll_interval)) = location_poll_config() {
        let dm_sweep = state.download_manager.clone();
        let db_sweep = database.clone();
        let cfg_sweep = state.config.clone();
        let se_sweep = state.seeding_engine.clone();
        let sweep_in_flight = Arc::new(AtomicBool::new(false));
        tokio::spawn(async move {
            /// Resets the in-flight flag on scope exit — including on panic —
            /// so one failed sweep cannot wedge all future self-healing.
            struct SweepGuard(Arc<AtomicBool>);
            impl Drop for SweepGuard {
                fn drop(&mut self) {
                    self.0.store(false, Ordering::SeqCst);
                }
            }

            tokio::time::sleep(initial_delay).await;
            let mut interval = tokio::time::interval(poll_interval);
            // A sweep longer than the interval must be followed by a full
            // quiet interval, not an immediate burst of catch-up sweeps.
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            // Torrents whose post-sweep persistence failed: re-driven every
            // tick until the DB accepts them, so memory and DB cannot
            // silently diverge on a transient redb error.
            let mut persist_dirty: Vec<String> = Vec::new();
            loop {
                tokio::select! {
                    _ = interval.tick() => {},
                    _ = shutdown_signal() => {
                        tracing::info!("Location poll stopping for shutdown");
                        break;
                    }
                }
                // Skip the tick while the previous sweep is still running
                // rather than stacking blocking filesystem work.
                if sweep_in_flight
                    .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                    .is_err()
                {
                    tracing::debug!("Location poll: previous sweep still running — skipping tick");
                    continue;
                }
                let _guard = SweepGuard(sweep_in_flight.clone());

                let app_config = cfg_sweep.read().await.clone();
                let (report, persist_failed) = dm_sweep
                    .reconcile_and_persist(&db_sweep, &app_config, false)
                    .await;
                // Refresh seeding entries for relocated torrents: entries
                // built at completion time still point at the old paths.
                // Both Moved (bytes relocated) and MetadataCorrected
                // (pointer advanced to where the bytes already were) leave
                // a stale entry behind.
                for action in &report.actions {
                    if matches!(
                        action.status,
                        ReconcileStatus::Moved | ReconcileStatus::MetadataCorrected
                    ) {
                        if let Some(entry) = dm_sweep.seed_entry_for(&action.info_hash).await {
                            se_sweep.add(entry).await;
                        }
                    }
                }
                if !persist_dirty.is_empty() {
                    // Fold previously failed persists into this tick's retry.
                    let mut retry_set = std::mem::take(&mut persist_dirty);
                    retry_set.extend(persist_failed);
                    retry_set.sort();
                    retry_set.dedup();
                    persist_dirty = dm_sweep.persist_hashes(&db_sweep, &retry_set).await;
                    if !persist_dirty.is_empty() {
                        tracing::warn!(
                            "Location poll: still unable to persist {} torrent(s)",
                            persist_dirty.len()
                        );
                    }
                } else {
                    persist_dirty = persist_failed;
                }

                tracing::info!(
                    "Location poll: completed={} already_correct={} moved={} \
                     metadata_corrected={} missing={} errors={}",
                    report.total_completed,
                    report.already_correct,
                    report.moved,
                    report.metadata_corrected,
                    report.missing,
                    report.errors,
                );
            }
        });
        tracing::info!("Location poll started (every {}s)", poll_interval.as_secs());
    } else {
        tracing::info!("Location poll disabled (RUSTORRENT_LOCATION_POLL_SECS=0)");
    }

    // Start web server. It runs until a shutdown signal (SIGTERM/SIGINT)
    // arrives, then drains in-flight requests and returns so we can flush
    // torrent state — critical because Docker sends SIGTERM on every
    // `docker stop`/redeploy and the default disposition is immediate death.
    tracing::info!("{} is ready", APP_NAME);
    let flush_dm = download_manager.clone();
    let flush_db = database.clone();
    web::start_server(state, shutdown_signal()).await?;

    tracing::info!("Shutdown signal received — flushing torrent state");
    let states = flush_dm.snapshot_all_states().await;
    match flush_db.save_torrent_states(&states) {
        Ok(()) => tracing::info!("Persisted {} torrent state(s) on shutdown", states.len()),
        Err(e) => tracing::error!("Failed to flush torrent state on shutdown: {}", e),
    }

    Ok(())
}

/// Resolve when the process receives SIGINT (Ctrl-C) or SIGTERM.
async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut sig) => {
                sig.recv().await;
            }
            Err(e) => {
                tracing::warn!("Failed to install SIGTERM handler: {}", e);
                // Never resolve so ctrl_c remains the shutdown trigger.
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn test_app_name() {
        assert_eq!(super::APP_NAME, "Rustorrent");
    }

    /// Serializes poll-config env cases: env vars are process-global, so
    /// parallel mutation would race.
    static POLL_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn location_poll_config_defaults_disable_and_fallback() {
        let _guard = POLL_ENV_LOCK.lock().unwrap();
        unsafe {
            std::env::remove_var("RUSTORRENT_LOCATION_POLL_SECS");
            std::env::remove_var("RUSTORRENT_LOCATION_POLL_INITIAL_DELAY_SECS");
        }

        // Unset → compiled defaults.
        assert_eq!(
            location_poll_config(),
            Some((Duration::from_secs(60), Duration::from_secs(300)))
        );

        // Zero disables the poll entirely.
        unsafe {
            std::env::set_var("RUSTORRENT_LOCATION_POLL_SECS", "0");
        }
        assert_eq!(location_poll_config(), None);

        // Garbage falls back to defaults (with a warn, asserted by eye).
        unsafe {
            std::env::set_var("RUSTORRENT_LOCATION_POLL_SECS", "bogus");
        }
        assert_eq!(
            location_poll_config(),
            Some((Duration::from_secs(60), Duration::from_secs(300)))
        );

        // Custom values honored.
        unsafe {
            std::env::set_var("RUSTORRENT_LOCATION_POLL_SECS", "30");
            std::env::set_var("RUSTORRENT_LOCATION_POLL_INITIAL_DELAY_SECS", "5");
        }
        assert_eq!(
            location_poll_config(),
            Some((Duration::from_secs(5), Duration::from_secs(30)))
        );

        unsafe {
            std::env::remove_var("RUSTORRENT_LOCATION_POLL_SECS");
            std::env::remove_var("RUSTORRENT_LOCATION_POLL_INITIAL_DELAY_SECS");
        }
    }
}
