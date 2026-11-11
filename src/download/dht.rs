//! DHT (BEP 5) peer discovery via the `mainline` crate.

use std::net::SocketAddr;
use std::time::Duration;

use mainline::{Dht, Id};

/// Wrapper around the mainline DHT node.
pub struct DhtNode {
    dht: Dht,
    port: u16,
}

impl DhtNode {
    /// Start a new DHT node bound to the given UDP port.
    /// Falls back to an OS-assigned port if binding the requested one fails.
    pub fn new(port: u16) -> anyhow::Result<Self> {
        let dht = match Dht::builder().port(port).build() {
            Ok(dht) => dht,
            Err(e) => {
                tracing::warn!(
                    "DHT failed to bind UDP port {} ({}); retrying with an OS-assigned port",
                    port, e
                );
                Dht::builder().build()?
            }
        };

        let local_port = dht.info().local_addr().port();
        tracing::info!("DHT node started on UDP port {}", local_port);

        Ok(Self { dht, port: local_port })
    }

    /// Collect peers from the DHT for up to `timeout`, capped at 200 entries.
    fn collect_peers(dht: &Dht, info_hash: [u8; 20], timeout: Duration) -> Vec<SocketAddr> {
        let id = Id::from(info_hash);
        let iter = dht.get_peers(id);
        let mut peers = Vec::new();
        let deadline = std::time::Instant::now() + timeout;

        for addrs in iter {
            for addr in addrs {
                peers.push(SocketAddr::V4(addr));
            }
            if std::time::Instant::now() >= deadline || peers.len() >= 200 {
                break;
            }
        }

        peers
    }

    /// The UDP port the DHT node is listening on.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Query the DHT for peers seeding/downloading a torrent.
    /// Collects results for up to `timeout` before returning.
    pub fn get_peers(&self, info_hash: [u8; 20], timeout: Duration) -> Vec<SocketAddr> {
        Self::collect_peers(&self.dht, info_hash, timeout)
    }

    /// Announce ourselves as a peer for the given info_hash.
    pub fn announce(&self, info_hash: [u8; 20], peer_port: u16) {
        let id = Id::from(info_hash);
        match self.dht.announce_peer(id, Some(peer_port)) {
            Ok(_) => {
                tracing::debug!("DHT announce succeeded for {}", hex::encode(info_hash));
            }
            Err(e) => {
                tracing::warn!("DHT announce failed for {}: {:?}", hex::encode(info_hash), e);
            }
        }
    }

    /// Get peers asynchronously (runs blocking DHT query on a thread).
    ///
    /// The `mainline` iterator only yields between response batches, so it can
    /// block well past `timeout` on a slow/dead swarm. We bound the caller's
    /// wait with a hard tokio timeout (plus a small grace) so callers like the
    /// tracker loop never stall indefinitely.
    pub async fn get_peers_async(&self, info_hash: [u8; 20], timeout: Duration) -> Vec<SocketAddr> {
        let dht = self.dht.clone();
        let handle = tokio::task::spawn_blocking(move || {
            Self::collect_peers(&dht, info_hash, timeout)
        });
        match tokio::time::timeout(timeout + Duration::from_secs(2), handle).await {
            Ok(Ok(peers)) => peers,
            Ok(Err(e)) => {
                tracing::warn!("DHT get_peers task panicked: {}", e);
                Vec::new()
            }
            Err(_) => {
                tracing::debug!("DHT get_peers exceeded deadline; returning no peers");
                Vec::new()
            }
        }
    }

    /// Announce asynchronously (runs blocking DHT query on a thread).
    pub async fn announce_async(&self, info_hash: [u8; 20], peer_port: u16) {
        let dht = self.dht.clone();
        tokio::task::spawn_blocking(move || {
            let id = Id::from(info_hash);
            match dht.announce_peer(id, Some(peer_port)) {
                Ok(_) => {
                    tracing::debug!("DHT announce succeeded for {}", hex::encode(info_hash));
                }
                Err(e) => {
                    tracing::warn!("DHT announce failed for {}: {:?}", hex::encode(info_hash), e);
                }
            }
        })
        .await
        .ok();
    }
}
