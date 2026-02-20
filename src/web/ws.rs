//! WebSocket handler for live torrent updates
//!
//! Clients connect to /ws and receive JSON messages about:
//! - Torrent progress updates
//! - Speed changes
//! - Status transitions
//! - Global statistics

use axum::{
    extract::{State, ws::{Message, WebSocket, WebSocketUpgrade}},
    response::IntoResponse,
};
use serde::Serialize;
use tokio::sync::broadcast;
use std::time::Duration;

use super::AppState;
use crate::download::DownloadEvent;

/// WebSocket upgrade handler
pub async fn ws_handler(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_socket(socket, state))
}

/// Handle an active WebSocket connection
async fn handle_socket(mut socket: WebSocket, state: AppState) {
    let mut event_rx = state.event_tx.subscribe();

    // Periodic stats ticker
    let mut interval = tokio::time::interval(Duration::from_secs(2));

    loop {
        tokio::select! {
            // Forward download events to the client
            event = event_rx.recv() => {
                match event {
                    Ok(download_event) => {
                        let ws_msg = WsMessage::from_event(&download_event);
                        let json = match serde_json::to_string(&ws_msg) {
                            Ok(j) => j,
                            Err(_) => continue,
                        };
                        if socket.send(Message::Text(json.into())).await.is_err() {
                            break; // Client disconnected
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        tracing::warn!("WebSocket client lagged by {} events", n);
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        break;
                    }
                }
            }

            // Send periodic stats updates
            _ = interval.tick() => {
                let stats = state.download_manager.get_stats().await;
                let torrents = state.download_manager.get_torrents().await;

                let update = WsMessage::StatsUpdate {
                    download_speed: stats.download_speed,
                    upload_speed: stats.upload_speed,
                    active_torrents: stats.active_torrents,
                    total_peers: stats.total_peers,
                    torrents: torrents.iter().map(|t| TorrentUpdate {
                        info_hash: t.info_hash.clone(),
                        progress: t.progress,
                        status: t.status.to_string(),
                        download_speed: t.download_speed,
                        upload_speed: t.upload_speed,
                        peers: t.peers,
                        seeds: t.seeds,
                        downloaded: t.downloaded,
                        uploaded: t.uploaded,
                    }).collect(),
                };

                let json = match serde_json::to_string(&update) {
                    Ok(j) => j,
                    Err(_) => continue,
                };
                if socket.send(Message::Text(json.into())).await.is_err() {
                    break;
                }
            }

            // Handle incoming messages from client
            msg = socket.recv() => {
                match msg {
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(Message::Ping(data))) => {
                        if socket.send(Message::Pong(data)).await.is_err() {
                            break;
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

/// WebSocket message types sent to clients
#[derive(Serialize)]
#[serde(tag = "type")]
pub enum WsMessage {
    /// A download event occurred
    #[serde(rename = "event")]
    Event {
        event_type: String,
        info_hash: Option<String>,
        message: Option<String>,
        progress: Option<f64>,
        speed: Option<u64>,
        peers: Option<usize>,
    },

    /// Periodic stats and torrent status update
    #[serde(rename = "stats_update")]
    StatsUpdate {
        download_speed: u64,
        upload_speed: u64,
        active_torrents: usize,
        total_peers: usize,
        torrents: Vec<TorrentUpdate>,
    },
}

/// Per-torrent update info sent via WebSocket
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

impl WsMessage {
    fn from_event(event: &DownloadEvent) -> Self {
        match event {
            DownloadEvent::TorrentAdded(hash) => Self::Event {
                event_type: "torrent_added".to_string(),
                info_hash: Some(hash.clone()),
                message: None,
                progress: None,
                speed: None,
                peers: None,
            },
            DownloadEvent::DownloadStarted(hash) => Self::Event {
                event_type: "download_started".to_string(),
                info_hash: Some(hash.clone()),
                message: None,
                progress: None,
                speed: None,
                peers: None,
            },
            DownloadEvent::Progress { info_hash, progress, speed } => Self::Event {
                event_type: "progress".to_string(),
                info_hash: Some(info_hash.clone()),
                message: None,
                progress: Some(*progress),
                speed: Some(*speed),
                peers: None,
            },
            DownloadEvent::DownloadCompleted(hash) => Self::Event {
                event_type: "download_completed".to_string(),
                info_hash: Some(hash.clone()),
                message: None,
                progress: Some(1.0),
                speed: None,
                peers: None,
            },
            DownloadEvent::Error { info_hash, message } => Self::Event {
                event_type: "error".to_string(),
                info_hash: Some(info_hash.clone()),
                message: Some(message.clone()),
                progress: None,
                speed: None,
                peers: None,
            },
            DownloadEvent::PeerConnected { info_hash, peer_addr } => Self::Event {
                event_type: "peer_connected".to_string(),
                info_hash: Some(info_hash.clone()),
                message: Some(peer_addr.clone()),
                progress: None,
                speed: None,
                peers: None,
            },
            DownloadEvent::PeerDisconnected { info_hash, peer_addr } => Self::Event {
                event_type: "peer_disconnected".to_string(),
                info_hash: Some(info_hash.clone()),
                message: Some(peer_addr.clone()),
                progress: None,
                speed: None,
                peers: None,
            },
            DownloadEvent::HashCheckCompleted { info_hash, valid } => Self::Event {
                event_type: "hash_check_completed".to_string(),
                info_hash: Some(info_hash.clone()),
                message: Some(if *valid { "valid" } else { "invalid" }.to_string()),
                progress: None,
                speed: None,
                peers: None,
            },
            DownloadEvent::TrackerResponse { info_hash, peers } => Self::Event {
                event_type: "tracker_response".to_string(),
                info_hash: Some(info_hash.clone()),
                message: None,
                progress: None,
                speed: None,
                peers: Some(*peers),
            },
            DownloadEvent::SeedRatioMet { info_hash, ratio } => Self::Event {
                event_type: "seed_ratio_met".to_string(),
                info_hash: Some(info_hash.clone()),
                message: Some(format!("Seed ratio {:.2} reached, seeding stopped", ratio)),
                progress: None,
                speed: None,
                peers: None,
            },
        }
    }
}
