//! Outbound webhook notifications for torrent lifecycle events.
//!
//! Listens on the download event broadcast channel and delivers JSON
//! payloads to configured webhook URLs when torrents are added or
//! downloads complete.

pub mod sender;

use std::sync::Arc;
use std::time::Duration;
use reqwest::Client;
use serde::Serialize;
use tokio::sync::{broadcast, RwLock};

use crate::config::AppConfig;
use crate::download::{DownloadEvent, DownloadManager};

/// JSON payload sent to webhook endpoints.
#[derive(Debug, Clone, Serialize)]
pub struct WebhookPayload {
    pub event: String,
    pub timestamp: String,
    pub torrent: WebhookTorrentInfo,
}

/// Torrent information included in webhook payloads.
#[derive(Debug, Clone, Serialize)]
pub struct WebhookTorrentInfo {
    pub info_hash: String,
    pub name: String,
    pub total_size: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    pub save_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub downloaded: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uploaded: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_elapsed_secs: Option<i64>,
}

/// Spawn a background task that listens for download events and
/// delivers webhook notifications to all configured URLs.
///
/// The task runs until the broadcast channel closes (i.e. the
/// application shuts down).  Individual delivery failures are logged
/// but never propagate — a misbehaving webhook endpoint must not
/// take down the torrent engine.
pub fn spawn_webhook_listener(
    mut event_rx: broadcast::Receiver<DownloadEvent>,
    download_manager: Arc<DownloadManager>,
    config: Arc<RwLock<AppConfig>>,
) {
    let client = Client::builder()
        .user_agent("rustorrent-webhook")
        // A hard default timeout so a black-holed endpoint can't leave a
        // delivery task (and its spawned children) hanging forever even when
        // the configured per-request timeout is 0 ("use client default").
        .timeout(Duration::from_secs(30))
        .build()
        .expect("failed to build webhook HTTP client");

    tokio::spawn(async move {
        loop {
            let event = match event_rx.recv().await {
                Ok(ev) => ev,
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    tracing::warn!("webhook listener lagged by {} events", n);
                    continue;
                }
                Err(broadcast::error::RecvError::Closed) => break,
            };

            // Only fire webhooks for addition and completion events.
            let info_hash = match &event {
                DownloadEvent::TorrentAdded(h) => h.clone(),
                DownloadEvent::DownloadCompleted(h) => h.clone(),
                _ => continue,
            };

            // Read webhook configuration — skip if disabled or empty.
            let cfg = config.read().await;
            if !cfg.webhook.enabled || cfg.webhook.urls.is_empty() {
                continue;
            }
            let urls = cfg.webhook.urls.clone();
            // A misconfigured `max_retries = 0` would silently send nothing;
            // guarantee at least one delivery attempt.
            let max_retries = cfg.webhook.max_retries.max(1);
            let timeout_secs = cfg.webhook.timeout_secs;
            drop(cfg);

            // Look up the torrent so we can populate the payload.
            let torrent = match download_manager.get_torrent(&info_hash).await {
                Some(t) => t,
                None => {
                    tracing::warn!(
                        info_hash = %info_hash,
                        "webhook: torrent not found in download manager, skipping",
                    );
                    continue;
                }
            };

            let payload = match &event {
                DownloadEvent::TorrentAdded(_) => WebhookPayload {
                    event: "torrent_added".into(),
                    timestamp: chrono::Utc::now().to_rfc3339(),
                    torrent: WebhookTorrentInfo {
                        info_hash: torrent.info_hash.clone(),
                        name: torrent.name.clone(),
                        total_size: torrent.total_size(),
                        category: torrent.category.clone(),
                        save_path: torrent.save_path.to_string_lossy().into_owned(),
                        downloaded: None,
                        uploaded: None,
                        time_elapsed_secs: None,
                    },
                },
                DownloadEvent::DownloadCompleted(_) => {
                    let time_elapsed_secs = torrent.completed_at.map(|completed| {
                        (completed - torrent.added_at).num_seconds()
                    });
                    WebhookPayload {
                        event: "download_completed".into(),
                        timestamp: chrono::Utc::now().to_rfc3339(),
                        torrent: WebhookTorrentInfo {
                            info_hash: torrent.info_hash.clone(),
                            name: torrent.name.clone(),
                            total_size: torrent.total_size(),
                            category: torrent.category.clone(),
                            save_path: torrent.save_path.to_string_lossy().into_owned(),
                            downloaded: Some(torrent.downloaded),
                            uploaded: Some(torrent.uploaded),
                            time_elapsed_secs,
                        },
                    }
                }
                _ => unreachable!(),
            };

            let json = match serde_json::to_string(&payload) {
                Ok(j) => j,
                Err(e) => {
                    tracing::error!("webhook: failed to serialize payload: {}", e);
                    continue;
                }
            };

            let timeout = Duration::from_secs(timeout_secs);

            for url in &urls {
                let c = client.clone();
                let u = url.clone();
                let body = json.clone();
                tokio::spawn(async move {
                    sender::deliver(&c, &u, &body, max_retries, timeout).await;
                });
            }
        }

        tracing::debug!("webhook listener shut down");
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_webhook_payload_serialization() {
        let payload = WebhookPayload {
            event: "torrent_added".into(),
            timestamp: "2026-03-01T14:30:00Z".into(),
            torrent: WebhookTorrentInfo {
                info_hash: "abc123".into(),
                name: "Test Torrent".into(),
                total_size: 1024,
                category: Some("Movies".into()),
                save_path: "/downloads/Movies".into(),
                downloaded: None,
                uploaded: None,
                time_elapsed_secs: None,
            },
        };

        let json = serde_json::to_string(&payload).unwrap();
        assert!(json.contains(r#""event":"torrent_added""#));
        assert!(json.contains(r#""info_hash":"abc123""#));
        // Optional None fields should be absent
        assert!(!json.contains("downloaded"));
        assert!(!json.contains("uploaded"));
        assert!(!json.contains("time_elapsed_secs"));
    }

    #[test]
    fn test_completed_payload_includes_stats() {
        let payload = WebhookPayload {
            event: "download_completed".into(),
            timestamp: "2026-03-01T15:45:00Z".into(),
            torrent: WebhookTorrentInfo {
                info_hash: "abc123".into(),
                name: "Test Torrent".into(),
                total_size: 1024,
                category: None,
                save_path: "/downloads".into(),
                downloaded: Some(1024),
                uploaded: Some(512),
                time_elapsed_secs: Some(3600),
            },
        };

        let json = serde_json::to_string(&payload).unwrap();
        assert!(json.contains(r#""downloaded":1024"#));
        assert!(json.contains(r#""uploaded":512"#));
        assert!(json.contains(r#""time_elapsed_secs":3600"#));
        // category is None — should be absent
        assert!(!json.contains("category"));
    }
}
