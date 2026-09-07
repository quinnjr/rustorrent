//! Server-Sent Events (SSE) handler for live torrent updates
//!
//! Clients connect to /events and receive named SSE events:
//! - `stats_update` — periodic full state (every 2 s)
//! - `torrent_added`, `download_started`, `progress`, etc. — real-time events

use axum::{
    extract::State,
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse,
    },
};
use futures_core::Stream;
use serde::Serialize;
use std::{convert::Infallible, time::Duration};
use tokio::sync::broadcast;

use super::AppState;
use crate::download::{DownloadEvent, DownloadManager};

pub async fn sse_handler(
    State(state): State<AppState>,
) -> impl IntoResponse {
    let stream = build_stream(state);
    Sse::new(stream).keep_alive(KeepAlive::default())
}

/// Compute the periodic stats payload once and serialize it. This is shared by
/// the single global producer task (see [`spawn_stats_producer`]) so that N
/// connected SSE clients don't each independently clone the whole torrent list
/// and re-serialize it every tick.
pub async fn compute_stats_json(dm: &DownloadManager) -> Option<String> {
    let stats = dm.get_stats().await;
    // Map straight to the lightweight per-torrent shape under the read lock —
    // never clone the full ManagedTorrent (file list, trackers, tags) just to
    // read nine scalar fields every 2 s.
    let torrents = dm.map_torrents(|t| TorrentUpdate {
        info_hash: t.info_hash.clone(),
        progress: t.progress,
        status: t.status.to_string(),
        download_speed: t.download_speed,
        upload_speed: t.upload_speed,
        peers: t.peers,
        seeds: t.seeds,
        downloaded: t.downloaded,
        uploaded: t.uploaded,
    }).await;

    let payload = StatsPayload {
        download_speed: stats.download_speed,
        upload_speed: stats.upload_speed,
        active_torrents: stats.active_torrents,
        total_peers: stats.total_peers,
        torrents,
    };

    serde_json::to_string(&payload).ok()
}

/// Spawn the single task that refreshes the shared stats snapshot every 2 s.
/// SSE handlers read the latest value from the returned watch receiver.
pub fn spawn_stats_producer(
    dm: std::sync::Arc<DownloadManager>,
) -> tokio::sync::watch::Receiver<String> {
    let (tx, rx) = tokio::sync::watch::channel(String::new());
    tokio::spawn(async move {
        // Single global producer that runs for the process lifetime — `AppState`
        // holds a permanent receiver, so the channel never closes. Each SSE
        // handler clones that receiver and reads the latest value.
        let mut interval = tokio::time::interval(Duration::from_secs(2));
        loop {
            interval.tick().await;
            if let Some(json) = compute_stats_json(&dm).await {
                let _ = tx.send(json);
            }
        }
    });
    rx
}

fn build_stream(
    state: AppState,
) -> impl Stream<Item = Result<Event, Infallible>> {
    async_stream::stream! {
        let mut event_rx = state.event_tx.subscribe();
        let mut stats_rx = state.stats_rx.clone();
        let mut shutdown_rx = state.shutdown_rx.clone();

        loop {
            tokio::select! {
                // End the stream as soon as the process starts shutting down —
                // an SSE response that never completes would otherwise hold
                // axum's graceful shutdown open indefinitely.
                // The `wait_for` guard isn't `Send`, so drop it inside the
                // block — the stream itself must stay `Send` for axum.
                _ = async { let _ = shutdown_rx.wait_for(|started| *started).await; } => {
                    tracing::debug!("SSE stream closing: server is shutting down");
                    break;
                }

                event = event_rx.recv() => {
                    match event {
                        Ok(download_event) => {
                            if let Some(sse_event) = event_to_sse(&download_event) {
                                yield Ok(sse_event);
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(n)) => {
                            tracing::warn!("SSE client lagged by {} events", n);
                        }
                        Err(broadcast::error::RecvError::Closed) => {
                            break;
                        }
                    }
                }

                changed = stats_rx.changed() => {
                    if changed.is_err() {
                        break; // producer gone
                    }
                    let json = stats_rx.borrow_and_update().clone();
                    if !json.is_empty() {
                        yield Ok(Event::default().event("stats_update").data(json));
                    }
                }
            }
        }
    }
}

fn event_to_sse(event: &DownloadEvent) -> Option<Event> {
    let (event_name, payload) = match event {
        DownloadEvent::TorrentAdded(hash) => (
            "torrent_added",
            EventPayload {
                info_hash: Some(hash.clone()),
                ..Default::default()
            },
        ),
        DownloadEvent::DownloadStarted(hash) => (
            "download_started",
            EventPayload {
                info_hash: Some(hash.clone()),
                ..Default::default()
            },
        ),
        DownloadEvent::Progress {
            info_hash,
            progress,
            speed,
        } => (
            "progress",
            EventPayload {
                info_hash: Some(info_hash.clone()),
                progress: Some(*progress),
                speed: Some(*speed),
                ..Default::default()
            },
        ),
        DownloadEvent::DownloadCompleted(hash) => (
            "download_completed",
            EventPayload {
                info_hash: Some(hash.clone()),
                progress: Some(1.0),
                ..Default::default()
            },
        ),
        DownloadEvent::Error { info_hash, message } => (
            "error",
            EventPayload {
                info_hash: Some(info_hash.clone()),
                message: Some(message.clone()),
                ..Default::default()
            },
        ),
        DownloadEvent::PeerConnected {
            info_hash,
            peer_addr,
        } => (
            "peer_connected",
            EventPayload {
                info_hash: Some(info_hash.clone()),
                message: Some(peer_addr.clone()),
                ..Default::default()
            },
        ),
        DownloadEvent::PeerDisconnected {
            info_hash,
            peer_addr,
        } => (
            "peer_disconnected",
            EventPayload {
                info_hash: Some(info_hash.clone()),
                message: Some(peer_addr.clone()),
                ..Default::default()
            },
        ),
        DownloadEvent::HashCheckCompleted { info_hash, valid } => (
            "hash_check_completed",
            EventPayload {
                info_hash: Some(info_hash.clone()),
                message: Some(if *valid { "valid" } else { "invalid" }.to_string()),
                ..Default::default()
            },
        ),
        DownloadEvent::TrackerResponse { info_hash, peers } => (
            "tracker_response",
            EventPayload {
                info_hash: Some(info_hash.clone()),
                peers: Some(*peers),
                ..Default::default()
            },
        ),
        DownloadEvent::SeedRatioMet { info_hash, ratio } => (
            "seed_ratio_met",
            EventPayload {
                info_hash: Some(info_hash.clone()),
                message: Some(format!("Seed ratio {:.2} reached, seeding stopped", ratio)),
                ..Default::default()
            },
        ),
    };

    let json = serde_json::to_string(&payload).ok()?;
    Some(Event::default().event(event_name).data(json))
}

// ── Serializable payloads ──────────────────────────────────────────

#[derive(Serialize)]
struct StatsPayload {
    download_speed: u64,
    upload_speed: u64,
    active_torrents: usize,
    total_peers: usize,
    torrents: Vec<TorrentUpdate>,
}

#[derive(Serialize)]
pub struct TorrentUpdate {
    pub info_hash: String,
    pub progress: f64,
    pub status: String,
    pub download_speed: u64,
    pub upload_speed: u64,
    pub peers: usize,
    pub seeds: usize,
    pub downloaded: u64,
    pub uploaded: u64,
}

#[derive(Serialize, Default)]
struct EventPayload {
    #[serde(skip_serializing_if = "Option::is_none")]
    info_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    progress: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    speed: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    peers: Option<usize>,
}
