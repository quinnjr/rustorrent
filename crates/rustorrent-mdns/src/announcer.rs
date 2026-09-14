//! mDNS announcer for broadcasting torrent completion events
//!
//! Registers a Rustorrent service instance on the local network and
//! publishes individual completed torrents as mDNS-SD service instances,
//! allowing other Rustorrent clients to discover them.

use std::collections::HashMap;

use mdns_sd::{ServiceDaemon, ServiceInfo};

use crate::{CompletionAnnouncement, Error, Result, ServerAnnouncement, SERVICE_TYPE, KIND_KEY, KIND_SERVER};

/// The mDNS instance name for a server advertisement. Prefixed so it can
/// never collide with the hex info-hash prefix of a completion instance.
pub fn server_instance_name(instance_id: &str) -> String {
    format!("server-{instance_id}")
}

/// TXT records for a server advertisement: the kind discriminator plus the
/// instance id and version. Borrowed from `announcement`, so the caller must
/// keep it alive until the `ServiceInfo` is built.
fn server_txt(announcement: &ServerAnnouncement) -> [(&str, &str); 3] {
    [
        (KIND_KEY, KIND_SERVER),
        ("inst", announcement.instance_id.as_str()),
        ("ver", announcement.version.as_str()),
    ]
}

/// Build the `ServiceInfo` for a server advertisement. Split out from
/// [`MdnsAnnouncer::announce_server`] so the wire shape (name, port, TXT
/// records) is testable without starting an mDNS daemon.
///
/// `enable_addr_auto` is essential: mdns-sd treats an empty IP string as an
/// *empty* address set (not "auto-detect"), and without auto-addresses the
/// daemon logs "no valid addrs" per interface and announces nothing.
fn build_server_service(
    host_name: &str,
    web_port: u16,
    announcement: &ServerAnnouncement,
) -> Result<ServiceInfo> {
    ServiceInfo::new(
        SERVICE_TYPE,
        &server_instance_name(&announcement.instance_id),
        host_name,
        "",
        web_port,
        &server_txt(announcement)[..],
    )
    .map_err(|e| Error::Registration(e.to_string()))
    .map(ServiceInfo::enable_addr_auto)
}

/// Build the `ServiceInfo` for a torrent completion. Same auto-address
/// requirement as [`build_server_service`]; split out for the same reason.
fn build_completion_service(
    host_name: &str,
    web_port: u16,
    instance_id: &str,
    announcement: &CompletionAnnouncement,
) -> Result<ServiceInfo> {
    let instance_name = format!(
        "{}-{}",
        &announcement.info_hash[..16.min(announcement.info_hash.len())],
        instance_id,
    );
    let size = announcement.total_size.to_string();
    let ts = announcement.timestamp.to_string();
    let properties = [
        ("ih", announcement.info_hash.as_str()),
        ("name", announcement.name.as_str()),
        ("size", size.as_str()),
        ("ts", ts.as_str()),
        ("inst", instance_id),
    ];

    ServiceInfo::new(
        SERVICE_TYPE,
        &instance_name,
        host_name,
        "",
        web_port,
        &properties[..],
    )
    .map_err(|e| Error::Registration(e.to_string()))
    .map(ServiceInfo::enable_addr_auto)
}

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
    /// Tracks registered service full-names so we can unregister them.
    registered: HashMap<String, String>,
    /// Full name of the persistent server advertisement, once registered.
    server_fullname: Option<String>,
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
            server_fullname: None,
        })
    }

    /// Advertise this server on the local network for its process lifetime.
    ///
    /// Registers a single persistent instance named `server-<instance_id>`
    /// whose TXT records carry the [`KIND_SERVER`] discriminator, instance id
    /// and version. Unlike [`Self::announce_completion`], this is not tied to
    /// a torrent event: peers can find the server's host and port at any time.
    pub fn announce_server(&mut self, announcement: &ServerAnnouncement) -> Result<()> {
        let service = build_server_service(&self.host_name, self.web_port, announcement)?;

        let fullname = service.get_fullname().to_owned();

        self.daemon
            .register(service)
            .map_err(|e| Error::Registration(e.to_string()))?;

        tracing::info!(
            instance = %self.instance_id,
            port = self.web_port,
            version = %announcement.version,
            "Announced server via mDNS"
        );

        self.server_fullname = Some(fullname);

        Ok(())
    }

    /// Withdraw the server advertisement (e.g. before shutdown).
    pub fn revoke_server(&mut self) -> Result<()> {
        if let Some(fullname) = self.server_fullname.take() {
            self.daemon
                .unregister(&fullname)
                .map_err(|e| Error::Registration(e.to_string()))?;

            tracing::info!(instance = %self.instance_id, "Revoked mDNS server announcement");
        }
        Ok(())
    }

    /// Whether a server advertisement is currently registered.
    pub fn server_announced(&self) -> bool {
        self.server_fullname.is_some()
    }

    /// Announce a completed torrent on the local network.
    ///
    /// Registers an mDNS-SD service instance whose name encodes the
    /// info-hash and originating instance, with TXT records holding
    /// the full metadata.
    pub fn announce_completion(&mut self, announcement: &CompletionAnnouncement) -> Result<()> {
        let service =
            build_completion_service(&self.host_name, self.web_port, &self.instance_id, announcement)?;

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

#[cfg(test)]
mod tests {
    use super::{build_completion_service, build_server_service, server_instance_name, server_txt};
    use crate::{CompletionAnnouncement, ServerAnnouncement, KIND_KEY, KIND_SERVER};

    #[test]
    fn server_instance_name_is_prefixed_and_cannot_look_like_a_hash() {
        assert_eq!(server_instance_name("nas-01"), "server-nas-01");
        // A completion prefix is hex, so `server-` can never be mistaken for one.
        assert!(server_instance_name("0123abcd").starts_with("server-"));
    }

    #[test]
    fn server_txt_carries_the_kind_discriminator() {
        let ann = ServerAnnouncement {
            instance_id: "nas-01".into(),
            version: "0.1.0".into(),
        };
        let txt = server_txt(&ann);
        assert_eq!(txt[0], (KIND_KEY, KIND_SERVER));
        assert_eq!(txt[1], ("inst", "nas-01"));
        assert_eq!(txt[2], ("ver", "0.1.0"));
    }

    #[test]
    fn server_service_info_has_the_expected_name_port_and_txt() {
        let ann = ServerAnnouncement {
            instance_id: "nas-01".into(),
            version: "1.2.3".into(),
        };
        let info = build_server_service("nas-01.local.", 8080, &ann).expect("service info");

        assert_eq!(
            info.get_fullname(),
            "server-nas-01._rustorrent._tcp.local."
        );
        assert_eq!(info.get_port(), 8080);
        assert_eq!(info.get_property_val_str(KIND_KEY), Some(KIND_SERVER));
        assert_eq!(info.get_property_val_str("inst"), Some("nas-01"));
        assert_eq!(info.get_property_val_str("ver"), Some("1.2.3"));
        // Without auto-addresses the daemon logs "no valid addrs" and
        // announces nothing: mdns-sd needs this to publish on any interface.
        assert!(info.is_addr_auto(), "server ad must enable auto addresses");
    }

    #[test]
    fn completion_service_info_enables_auto_addresses() {
        let ann = CompletionAnnouncement {
            info_hash: "aabbccddeeff00112233445566778899aabbccdd".into(),
            name: "Test Torrent".into(),
            total_size: 42,
            timestamp: 1700000000,
            instance_id: "nas-01".into(),
        };
        let info =
            build_completion_service("nas-01.local.", 8080, "nas-01", &ann).expect("service info");

        assert_eq!(
            info.get_fullname(),
            "aabbccddeeff0011-nas-01._rustorrent._tcp.local."
        );
        assert_eq!(info.get_property_val_str("ih"), Some(ann.info_hash.as_str()));
        assert!(info.is_addr_auto(), "completion ad must enable auto addresses");
    }
}
