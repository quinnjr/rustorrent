//! mDNS listener for discovering torrent completion events from peers
//!
//! Browses for `_rustorrent._tcp.local.` services on the local network
//! and converts resolved service instances into [`DiscoveryEvent`]s
//! that the application can act upon.

use mdns_sd::{ResolvedService, ServiceDaemon, ServiceEvent};
use tokio::sync::mpsc;

use crate::{CompletionAnnouncement, DiscoveryEvent, Error, Result, SERVICE_TYPE};

/// Discovers torrent completion announcements from other Rustorrent
/// instances on the local network.
///
/// Internally runs an mDNS-SD browser in a background thread and
/// forwards [`DiscoveryEvent`]s through a Tokio mpsc channel so
/// the caller can `.recv().await` in an async context.
pub struct MdnsListener {
    daemon: ServiceDaemon,
    rx: mpsc::Receiver<DiscoveryEvent>,
    /// Hold the join handle so the background task lives as long as Self
    _task: std::thread::JoinHandle<()>,
}

impl MdnsListener {
    /// Start listening for Rustorrent completion announcements.
    ///
    /// * `buffer` – size of the internal event channel (default 256).
    pub fn new(buffer: usize) -> Result<Self> {
        let daemon = ServiceDaemon::new().map_err(|e| Error::Daemon(e.to_string()))?;

        let receiver = daemon
            .browse(SERVICE_TYPE)
            .map_err(|e| Error::Browse(e.to_string()))?;

        let (tx, rx) = mpsc::channel(buffer);

        let task = std::thread::Builder::new()
            .name("mdns-listener".into())
            .spawn(move || {
                Self::run_loop(receiver, tx);
            })
            .map_err(|e| Error::Daemon(format!("Failed to spawn listener thread: {e}")))?;

        tracing::info!("mDNS listener started, browsing for {}", SERVICE_TYPE);

        Ok(Self {
            daemon,
            rx,
            _task: task,
        })
    }

    /// Receive the next discovery event (async).
    ///
    /// Returns `None` if the listener has been shut down.
    pub async fn recv(&mut self) -> Option<DiscoveryEvent> {
        self.rx.recv().await
    }

    /// Gracefully shut down the mDNS daemon and stop listening.
    pub fn shutdown(self) -> Result<()> {
        self.daemon
            .shutdown()
            .map_err(|e| Error::Daemon(e.to_string()))?;
        tracing::debug!("mDNS listener shut down");
        Ok(())
    }

    /// Background loop that translates raw mDNS-SD events into
    /// `DiscoveryEvent` values.
    fn run_loop(
        receiver: mdns_sd::Receiver<ServiceEvent>,
        tx: mpsc::Sender<DiscoveryEvent>,
    ) {
        while let Ok(event) = receiver.recv() {
            let discovery = match event {
                ServiceEvent::ServiceResolved(info) => {
                    match Self::parse_announcement(&info) {
                        Some(ann) => {
                            tracing::info!(
                                info_hash = %ann.info_hash,
                                name = %ann.name,
                                host = %info.host,
                                "Discovered torrent completion from peer"
                            );
                            Some(DiscoveryEvent::CompletionDiscovered {
                                announcement: ann,
                                host: info.host.clone(),
                                port: info.port,
                                addresses: info
                                    .addresses
                                    .iter()
                                    .map(|a| a.to_string())
                                    .collect(),
                            })
                        }
                        None => {
                            tracing::debug!(
                                fullname = %info.fullname,
                                "Ignoring mDNS service with missing/invalid TXT records"
                            );
                            None
                        }
                    }
                }
                ServiceEvent::ServiceRemoved(_, fullname) => {
                    let info_hash_prefix = info_hash_prefix(&fullname);

                    if let Some(prefix) = info_hash_prefix {
                        tracing::info!(
                            prefix = %prefix,
                            "Peer removed torrent completion announcement"
                        );
                        Some(DiscoveryEvent::CompletionRemoved {
                            info_hash_prefix: prefix,
                            fullname,
                        })
                    } else {
                        None
                    }
                }
                // Ignore search-started, search-stopped, found (pre-resolve)
                _ => None,
            };

            if let Some(event) = discovery {
                // If the channel is full or closed, stop
                if tx.blocking_send(event).is_err() {
                    tracing::debug!("Listener channel closed, stopping mDNS browse loop");
                    break;
                }
            }
        }
    }

    /// Extract a [`CompletionAnnouncement`] from a resolved service's TXT records.
    fn parse_announcement(info: &ResolvedService) -> Option<CompletionAnnouncement> {
        let props = &info.txt_properties;

        let info_hash = props.get("ih")?.val_str().to_string();
        let name = props.get("name")?.val_str().to_string();
        let total_size = props.get("size")?.val_str().parse().ok()?;
        let timestamp = props.get("ts")?.val_str().parse().ok()?;
        let instance_id = props
            .get("inst")
            .map(|p| p.val_str().to_string())
            .unwrap_or_default();

        Some(CompletionAnnouncement {
            info_hash,
            name,
            total_size,
            timestamp,
            instance_id,
        })
    }
}

/// Extract the info-hash prefix from an mDNS service instance name.
///
/// Instances are published as
/// `<hash_prefix>-<instance_id>._rustorrent._tcp.local.`, so the prefix is
/// everything before the first `-` of the first `.`-delimited segment.
///
/// Note this never returns `None` for a non-empty name: `split` always yields
/// at least one (possibly empty) piece, so a name that does not follow the
/// convention is passed through rather than rejected.
fn info_hash_prefix(fullname: &str) -> Option<String> {
    fullname
        .split('.')
        .next()
        .and_then(|inst| inst.split('-').next())
        .map(|s| s.to_string())
}

#[cfg(test)]
mod tests {
    use super::info_hash_prefix;

    #[test]
    fn extracts_the_hash_prefix_from_a_conventional_instance_name() {
        assert_eq!(
            info_hash_prefix("aabbccddeeff0011-node7._rustorrent._tcp.local."),
            Some("aabbccddeeff0011".to_string()),
        );
    }

    #[test]
    fn passes_through_names_that_do_not_follow_the_convention() {
        // No hyphen: `split('-').next()` yields the whole segment, so the
        // caller's `else { None }` branch is unreachable in practice.
        assert_eq!(
            info_hash_prefix("nohyphen._rustorrent._tcp.local."),
            Some("nohyphen".to_string()),
        );
        // Empty and dot-leading names still produce Some(""), not None.
        assert_eq!(info_hash_prefix(""), Some(String::new()));
        assert_eq!(info_hash_prefix("._rustorrent._tcp.local."), Some(String::new()));
        // A leading hyphen yields an empty prefix rather than the instance id.
        assert_eq!(info_hash_prefix("-node7._rustorrent._tcp.local."), Some(String::new()));
    }
}
