//! mDNS announcer for broadcasting torrent completion events
//!
//! Registers a Rustorrent service instance on the local network and
//! publishes individual completed torrents as mDNS-SD service instances,
//! allowing other Rustorrent clients to discover them.

use std::collections::HashMap;

use mdns_sd::{ServiceDaemon, ServiceInfo};
use tracing;

use crate::{CompletionAnnouncement, Error, Result, SERVICE_TYPE};

/// Broadcasts torrent completion events over mDNS-SD.
///
/// Each completed torrent is registered as a distinct service instance
/// under the `_rustorrent._tcp.local.` service type. TXT records carry
/// the info hash, torrent name, total size, and a unix timestamp.
///
/// Other Rustorrent instances on the same network can discover these
/// using [`crate::MdnsListener`].
pub struct MdnsAnnouncer {
    daemon: ServiceDaemon,
    instance_id: String,
    host_name: String,
    web_port: u16,
    /// Tracks registered service full-names so we can unregister them
    registered: HashMap<String, String>,
}

impl MdnsAnnouncer {
    /// Create a new announcer.
    ///
    /// * `instance_id` – A short identifier for this Rustorrent instance
    ///   (e.g. truncated peer-id or hostname). Used as a prefix in the
    ///   mDNS instance name to avoid collisions on the same machine.
    /// * `web_port` – The port the Rustorrent web UI is running on.
    ///   Advertised in the SRV record so discovering clients know where
    ///   to connect.
    pub fn new(instance_id: impl Into<String>, web_port: u16) -> Result<Self> {
        let daemon = ServiceDaemon::new().map_err(|e| Error::Daemon(e.to_string()))?;
        let host = hostname::get()
            .map(|h| h.to_string_lossy().into_owned())
            .unwrap_or_else(|_| "rustorrent".to_string());
        let host_name = format!("{}.local.", host);

        Ok(Self {
            daemon,
            instance_id: instance_id.into(),
            host_name,
            web_port,
            registered: HashMap::new(),
        })
    }

    /// Announce a completed torrent on the local network.
    ///
    /// Registers an mDNS-SD service instance whose name encodes the
    /// info-hash and originating instance, with TXT records holding
    /// the full metadata.
    pub fn announce_completion(&mut self, announcement: &CompletionAnnouncement) -> Result<()> {
        let instance_name = format!(
            "{}-{}",
            &announcement.info_hash[..16.min(announcement.info_hash.len())],
            &self.instance_id,
        );

        let properties = [
            ("ih", announcement.info_hash.as_str()),
            ("name", announcement.name.as_str()),
            ("size", &announcement.total_size.to_string()),
            ("ts", &announcement.timestamp.to_string()),
            ("inst", &self.instance_id),
        ];

        let service = ServiceInfo::new(
            SERVICE_TYPE,
            &instance_name,
            &self.host_name,
            "",  // empty → auto-detect local IPs
            self.web_port,
            &properties[..],
        )
        .map_err(|e| Error::Registration(e.to_string()))?;

        let fullname = service.get_fullname().to_owned();

        self.daemon
            .register(service)
            .map_err(|e| Error::Registration(e.to_string()))?;

        tracing::info!(
            info_hash = %announcement.info_hash,
            name = %announcement.name,
            "Announced torrent completion via mDNS"
        );

        self.registered
            .insert(announcement.info_hash.clone(), fullname);

        Ok(())
    }

    /// Revoke a previously announced completion (e.g. torrent removed).
    pub fn revoke(&mut self, info_hash: &str) -> Result<()> {
        if let Some(fullname) = self.registered.remove(info_hash) {
            self.daemon
                .unregister(&fullname)
                .map_err(|e| Error::Registration(e.to_string()))?;

            tracing::info!(info_hash = %info_hash, "Revoked mDNS completion announcement");
        }
        Ok(())
    }

    /// Return a list of currently announced info-hashes.
    pub fn announced(&self) -> Vec<&str> {
        self.registered.keys().map(|s| s.as_str()).collect()
    }

    /// Gracefully shut down the mDNS daemon thread.
    pub fn shutdown(self) -> Result<()> {
        self.daemon
            .shutdown()
            .map_err(|e| Error::Daemon(e.to_string()))?;
        tracing::debug!("mDNS announcer shut down");
        Ok(())
    }
}
