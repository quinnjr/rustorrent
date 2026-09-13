//! # rustorrent-mdns
//!
//! mDNS service discovery for Rustorrent servers and torrent completion
//! announcements.
//!
//! At startup [`MdnsAnnouncer`] publishes a persistent server advertisement
//! (`server-<instance_id>`) on the local network under the service type
//! `_rustorrent._tcp.local.`, so peers can find the server's host and port at
//! any time. When a torrent finishes downloading, it additionally publishes a
//! per-completion instance. Other Rustorrent instances running
//! [`MdnsListener`] discover both in real-time and can act on them (e.g.
//! display a notification, skip re-downloading, or fetch directly from the
//! peer).
//!
//! ## Quick start
//!
//! **Announcing** (on the machine that completed the download):
//!
//! ```no_run
//! use rustorrent_mdns::{MdnsAnnouncer, CompletionAnnouncement};
//!
//! let mut announcer = MdnsAnnouncer::new("nas-01", 8080).unwrap();
//! announcer.announce_completion(&CompletionAnnouncement {
//!     info_hash: "abc123def456abc123de".into(),
//!     name: "My.Linux.ISO".into(),
//!     total_size: 4_000_000_000,
//!     timestamp: 1700000000,
//!     instance_id: "nas-01".into(),
//! }).unwrap();
//! ```
//!
//! **Listening** (on another machine):
//!
//! ```no_run
//! use rustorrent_mdns::{MdnsListener, DiscoveryEvent};
//!
//! # async fn example() {
//! let mut listener = MdnsListener::new(256).unwrap();
//! while let Some(event) = listener.recv().await {
//!     match event {
//!         DiscoveryEvent::CompletionDiscovered { announcement, host, .. } => {
//!             println!("{} completed '{}' on {}", announcement.instance_id, announcement.name, host);
//!         }
//!         DiscoveryEvent::CompletionRemoved { info_hash_prefix, .. } => {
//!             println!("Completion removed: {}", info_hash_prefix);
//!         }
//!         DiscoveryEvent::ServerDiscovered { announcement, host, port, .. } => {
//!             println!("Server {} v{} at {}:{}", announcement.instance_id, announcement.version, host, port);
//!         }
//!         DiscoveryEvent::ServerRemoved { instance_id, .. } => {
//!             println!("Server gone: {}", instance_id);
//!         }
//!     }
//! }
//! # }
//! ```

mod announcer;
mod listener;

pub use announcer::MdnsAnnouncer;
pub use listener::MdnsListener;

use serde::{Deserialize, Serialize};

/// The mDNS-SD service type used for Rustorrent announcements.
///
/// Follows RFC 6763 naming: `_<service>._<transport>.local.`
///
/// Both completion announcements and the persistent server advertisement
/// share this type; the `kind` TXT property discriminates them. Sharing the
/// type means existing listeners keep working unchanged — a server record
/// carries no `ih`, so completion parsers ignore it.
pub const SERVICE_TYPE: &str = "_rustorrent._tcp.local.";

/// TXT property key that discriminates an announcement's kind.
pub const KIND_KEY: &str = "kind";

/// [`KIND_KEY`] value marking a persistent server advertisement.
pub const KIND_SERVER: &str = "server";

/// Metadata about a running Rustorrent server, carried in mDNS TXT records.
///
/// Registered once at startup and held for the process lifetime, so peers
/// can discover the server even when no torrent has completed recently.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerAnnouncement {
    /// Identifier of the Rustorrent instance (e.g. hostname).
    pub instance_id: String,
    /// Version of the announcing binary.
    pub version: String,
}

/// Metadata about a completed torrent, carried in mDNS TXT records.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompletionAnnouncement {
    /// Full info-hash of the torrent (hex-encoded, 40 characters).
    pub info_hash: String,
    /// Human-readable torrent name.
    pub name: String,
    /// Total size of the torrent content in bytes.
    pub total_size: u64,
    /// Unix timestamp (seconds) when the download completed.
    pub timestamp: i64,
    /// Identifier of the Rustorrent instance that completed the download.
    pub instance_id: String,
}

/// Events emitted by [`MdnsListener`] when services are discovered
/// or removed on the local network.
#[derive(Debug, Clone)]
pub enum DiscoveryEvent {
    /// A peer announced that it completed a torrent.
    CompletionDiscovered {
        /// The parsed torrent completion metadata.
        announcement: CompletionAnnouncement,
        /// The hostname of the peer (e.g. `"nas-01.local."`).
        host: String,
        /// The web UI port of the peer.
        port: u16,
        /// Resolved IP addresses of the peer.
        addresses: Vec<String>,
    },
    /// A previously announced completion was withdrawn.
    CompletionRemoved {
        /// The info-hash prefix extracted from the service instance name.
        info_hash_prefix: String,
        /// The full mDNS service name that was removed.
        fullname: String,
    },
    /// A Rustorrent server advertised itself on the local network.
    ServerDiscovered {
        /// The parsed server metadata.
        announcement: ServerAnnouncement,
        /// The hostname of the peer (e.g. `"nas-01.local."`).
        host: String,
        /// The web UI port of the peer.
        port: u16,
        /// Resolved IP addresses of the peer.
        addresses: Vec<String>,
    },
    /// A server advertisement was withdrawn (e.g. the service stopped).
    ServerRemoved {
        /// The instance identifier extracted from the service instance name.
        instance_id: String,
        /// The full mDNS service name that was removed.
        fullname: String,
    },
}

/// Errors from the mDNS subsystem.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Failed to start or shut down the mDNS daemon.
    #[error("mDNS daemon error: {0}")]
    Daemon(String),

    /// Failed to register or unregister a service.
    #[error("mDNS registration error: {0}")]
    Registration(String),

    /// Failed to start browsing for services.
    #[error("mDNS browse error: {0}")]
    Browse(String),
}

/// Convenience result type for this crate.
pub type Result<T> = std::result::Result<T, Error>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_service_type_format() {
        assert!(SERVICE_TYPE.starts_with('_'));
        assert!(SERVICE_TYPE.ends_with(".local."));
        assert!(SERVICE_TYPE.contains("._tcp."));
    }

    #[test]
    fn test_completion_announcement_serde() {
        let ann = CompletionAnnouncement {
            info_hash: "abcdef1234567890abcdef1234567890abcdef12".into(),
            name: "Test Torrent".into(),
            total_size: 1_000_000,
            timestamp: 1700000000,
            instance_id: "test-node".into(),
        };

        let json = serde_json::to_string(&ann).unwrap();
        let parsed: CompletionAnnouncement = serde_json::from_str(&json).unwrap();

        assert_eq!(parsed.info_hash, ann.info_hash);
        assert_eq!(parsed.name, ann.name);
        assert_eq!(parsed.total_size, ann.total_size);
        assert_eq!(parsed.timestamp, ann.timestamp);
        assert_eq!(parsed.instance_id, ann.instance_id);
    }

    #[test]
    fn test_discovery_event_variants() {
        let discovered = DiscoveryEvent::CompletionDiscovered {
            announcement: CompletionAnnouncement {
                info_hash: "abc123".into(),
                name: "test".into(),
                total_size: 100,
                timestamp: 0,
                instance_id: "node".into(),
            },
            host: "peer.local.".into(),
            port: 8080,
            addresses: vec!["192.168.1.100".into()],
        };
        assert!(matches!(discovered, DiscoveryEvent::CompletionDiscovered { .. }));

        let removed = DiscoveryEvent::CompletionRemoved {
            info_hash_prefix: "abc123".into(),
            fullname: "abc123-node._rustorrent._tcp.local.".into(),
        };
        assert!(matches!(removed, DiscoveryEvent::CompletionRemoved { .. }));
    }

    #[test]
    fn test_server_announcement_serde_round_trips() {
        let ann = ServerAnnouncement {
            instance_id: "nas-01".into(),
            version: "0.1.0".into(),
        };
        let json = serde_json::to_string(&ann).unwrap();
        let parsed: ServerAnnouncement = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.instance_id, ann.instance_id);
        assert_eq!(parsed.version, ann.version);
    }

    #[test]
    fn test_server_discovery_events() {
        let discovered = DiscoveryEvent::ServerDiscovered {
            announcement: ServerAnnouncement {
                instance_id: "nas-01".into(),
                version: "0.1.0".into(),
            },
            host: "nas-01.local.".into(),
            port: 8080,
            addresses: vec!["192.168.1.15".into()],
        };
        assert!(matches!(discovered, DiscoveryEvent::ServerDiscovered { .. }));

        let removed = DiscoveryEvent::ServerRemoved {
            instance_id: "nas-01".into(),
            fullname: "server-nas-01._rustorrent._tcp.local.".into(),
        };
        assert!(matches!(removed, DiscoveryEvent::ServerRemoved { .. }));
    }

    #[test]
    fn test_error_display() {
        let e = Error::Daemon("test failure".into());
        assert_eq!(e.to_string(), "mDNS daemon error: test failure");

        let e = Error::Registration("reg failure".into());
        assert_eq!(e.to_string(), "mDNS registration error: reg failure");

        let e = Error::Browse("browse failure".into());
        assert_eq!(e.to_string(), "mDNS browse error: browse failure");
    }
}
