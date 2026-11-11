//! Tracker communication

use std::net::SocketAddr;
use anyhow::{Result, Context, bail};
use reqwest::Client;
use url::Url;
use bendy::decoding::{Object, Decoder};

/// Announce event types
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnnounceEvent {
    None,
    Started,
    Stopped,
    Completed,
}

impl AnnounceEvent {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::None => "",
            Self::Started => "started",
            Self::Stopped => "stopped",
            Self::Completed => "completed",
        }
    }

    /// BEP 15 numeric event code used in UDP announces.
    pub fn udp_code(&self) -> u32 {
        match self {
            Self::None => 0,
            Self::Completed => 1,
            Self::Started => 2,
            Self::Stopped => 3,
        }
    }
}

/// Response from a tracker
#[derive(Debug, Clone)]
pub struct TrackerResponse {
    /// Interval between announces (seconds)
    pub interval: u32,
    /// Minimum interval (optional)
    pub min_interval: Option<u32>,
    /// Tracker ID for subsequent requests
    pub tracker_id: Option<String>,
    /// Number of seeders
    pub complete: u32,
    /// Number of leechers  
    pub incomplete: u32,
    /// List of peers
    pub peers: Vec<SocketAddr>,
    /// Warning message (optional)
    pub warning_message: Option<String>,
    /// Failure reason (if request failed)
    pub failure_reason: Option<String>,
}

impl Default for TrackerResponse {
    fn default() -> Self {
        Self {
            interval: 1800,
            min_interval: None,
            tracker_id: None,
            complete: 0,
            incomplete: 0,
            peers: Vec::new(),
            warning_message: None,
            failure_reason: None,
        }
    }
}

/// Tracker client
pub struct TrackerClient {
    info_hash: String,
    trackers: Vec<String>,
    http_client: Client,
    peer_id: [u8; 20],
    port: u16,
    uploaded: u64,
    downloaded: u64,
    left: u64,
}

impl TrackerClient {
    /// Create a new tracker client
    pub fn new(info_hash: String, trackers: Vec<String>) -> Self {
        Self::with_client(info_hash, trackers, None)
    }

    /// Create with a shared HTTP client to enable connection reuse.
    pub fn with_client(info_hash: String, trackers: Vec<String>, client: Option<Client>) -> Self {
        let mut peer_id = [0u8; 20];
        peer_id[0..8].copy_from_slice(b"-RT0001-");
        for byte in &mut peer_id[8..20] {
            *byte = rand::random();
        }

        let http_client = client.unwrap_or_else(|| {
            Client::builder()
                .timeout(std::time::Duration::from_secs(30))
                .build()
                .unwrap_or_default()
        });

        Self {
            info_hash,
            trackers,
            http_client,
            peer_id,
            port: 6881,
            uploaded: 0,
            downloaded: 0,
            left: 0,
        }
    }
    
    /// Set peer ID (to match the one used in handshakes).
    pub fn set_peer_id(&mut self, id: [u8; 20]) {
        self.peer_id = id;
    }

    /// Set download statistics
    pub fn set_stats(&mut self, uploaded: u64, downloaded: u64, left: u64) {
        self.uploaded = uploaded;
        self.downloaded = downloaded;
        self.left = left;
    }
    
    /// Set listening port
    pub fn set_port(&mut self, port: u16) {
        self.port = port;
    }
    
    /// Announce to trackers
    pub async fn announce(&self, event: AnnounceEvent) -> Result<TrackerResponse> {
        for tracker_url in &self.trackers {
            match self.announce_single(tracker_url, event).await {
                Ok(response) => {
                    if response.failure_reason.is_none() {
                        return Ok(response);
                    }
                }
                Err(e) => {
                    tracing::warn!("Tracker {} failed: {}", tracker_url, e);
                }
            }
        }
        
        bail!("All trackers failed");
    }
    
    /// Announce to a single tracker
    async fn announce_single(&self, tracker_url: &str, event: AnnounceEvent) -> Result<TrackerResponse> {
        let url = Url::parse(tracker_url)
            .context("Invalid tracker URL")?;
        
        // Handle different tracker protocols
        match url.scheme() {
            "http" | "https" => {
                let announce_url = self.build_http_announce_url(&url, event)?;
                self.http_announce(announce_url).await
            }
            "udp" => self.udp_announce(url, event).await,
            scheme => bail!("Unsupported tracker protocol: {}", scheme),
        }
    }

    /// Build the HTTP announce URL with properly percent-encoded info_hash and peer_id.
    ///
    /// info_hash and peer_id must be raw percent-encoded bytes in the query string.
    /// Using url.query_pairs_mut().append_pair() would double-encode the `%` chars,
    /// so we construct the query string manually.
    fn build_http_announce_url(&self, base: &Url, event: AnnounceEvent) -> Result<Url> {
        let info_hash_bytes = super::info_hash_to_bytes(&self.info_hash)
            .context("Invalid info hash for HTTP announce")?;

        let ih_enc = url_encode_bytes(&info_hash_bytes);
        let pid_enc = url_encode_bytes(&self.peer_id);

        let mut query = format!(
            "info_hash={}&peer_id={}&port={}&uploaded={}&downloaded={}&left={}&compact=1&numwant=50",
            ih_enc,
            pid_enc,
            self.port,
            self.uploaded,
            self.downloaded,
            self.left,
        );

        let event_str = event.as_str();
        if !event_str.is_empty() {
            query.push_str(&format!("&event={}", event_str));
        }

        let mut url = base.clone();
        url.set_query(Some(&query));
        Ok(url)
    }
    
    /// HTTP tracker announce
    async fn http_announce(&self, url: Url) -> Result<TrackerResponse> {
        // Bound each announce so a dead tracker doesn't burn the client's full
        // 30 s timeout before the next tracker in the list is tried. Applied
        // per-request so other users of the shared client are unaffected.
        let response = self.http_client
            .get(url.as_str())
            .timeout(std::time::Duration::from_secs(15))
            .send()
            .await
            .context("HTTP request failed")?;

        // Cap the response body: a malicious or misbehaving tracker could
        // otherwise stream hundreds of MB before the bencode parse fails.
        // Read incrementally and bail as soon as the running total exceeds the
        // cap — a hostile tracker that omits Content-Length (or uses chunked
        // encoding) must not be able to buffer unbounded data first.
        const MAX_TRACKER_RESPONSE: usize = 2 * 1024 * 1024;
        if let Some(len) = response.content_length() {
            if len > MAX_TRACKER_RESPONSE as u64 {
                bail!("Tracker response too large: {} bytes", len);
            }
        }
        let mut response = response;
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.context("Failed to read response")? {
            if bytes.len() + chunk.len() > MAX_TRACKER_RESPONSE {
                bail!("Tracker response exceeded {} bytes", MAX_TRACKER_RESPONSE);
            }
            bytes.extend_from_slice(&chunk);
        }

        self.parse_tracker_response(&bytes)
    }
    
    /// UDP tracker announce (BEP 15).
    async fn udp_announce(&self, url: Url, event: AnnounceEvent) -> Result<TrackerResponse> {
        let host = url.host_str().context("Missing host")?;
        // UDP tracker URLs conventionally imply the BitTorrent default port
        // 6969, not the HTTP port 80.
        let port = url.port().unwrap_or(6969);
        let addr = format!("{}:{}", host, port);

        let socket = tokio::net::UdpSocket::bind("0.0.0.0:0").await?;
        socket.connect(&addr).await?;

        // Connection request
        let connect_txn: u32 = rand::random();
        let mut connect_req = [0u8; 16];
        connect_req[0..8].copy_from_slice(&0x41727101980u64.to_be_bytes()); // Protocol ID
        connect_req[8..12].copy_from_slice(&0u32.to_be_bytes()); // Action: connect
        connect_req[12..16].copy_from_slice(&connect_txn.to_be_bytes());

        socket.send(&connect_req).await?;

        // Connection response: must be at least 16 bytes, action 0 (connect),
        // and echo our transaction ID. An off-path attacker who guesses our
        // ephemeral port could otherwise inject a spoofed connection id.
        let mut buf = [0u8; 16];
        let len = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            socket.recv(&mut buf)
        ).await??;
        if len < 16 {
            bail!("UDP connect response too short ({} bytes)", len);
        }
        let resp_action = u32::from_be_bytes(buf[0..4].try_into()?);
        let resp_txn = u32::from_be_bytes(buf[4..8].try_into()?);
        if resp_action != 0 || resp_txn != connect_txn {
            bail!("UDP connect response mismatch (action={}, txn ok={})", resp_action, resp_txn == connect_txn);
        }
        let connection_id = u64::from_be_bytes(buf[8..16].try_into()?);

        // Announce request
        let info_hash_bytes = super::info_hash_to_bytes(&self.info_hash)
            .context("Invalid info hash for UDP announce")?;
        let announce_txn: u32 = rand::random();
        let mut announce_req = vec![0u8; 98];

        announce_req[0..8].copy_from_slice(&connection_id.to_be_bytes());
        announce_req[8..12].copy_from_slice(&1u32.to_be_bytes()); // Action: announce
        announce_req[12..16].copy_from_slice(&announce_txn.to_be_bytes());
        announce_req[16..36].copy_from_slice(&info_hash_bytes);
        announce_req[36..56].copy_from_slice(&self.peer_id);
        announce_req[56..64].copy_from_slice(&self.downloaded.to_be_bytes());
        announce_req[64..72].copy_from_slice(&self.left.to_be_bytes());
        announce_req[72..80].copy_from_slice(&self.uploaded.to_be_bytes());
        announce_req[80..84].copy_from_slice(&event.udp_code().to_be_bytes()); // Event
        announce_req[84..88].copy_from_slice(&0u32.to_be_bytes()); // IP
        announce_req[88..92].copy_from_slice(&0u32.to_be_bytes()); // Key
        announce_req[92..96].copy_from_slice(&50i32.to_be_bytes()); // Num want
        announce_req[96..98].copy_from_slice(&self.port.to_be_bytes());

        socket.send(&announce_req).await?;

        // Announce response
        let mut buf = vec![0u8; 1024];
        let len = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            socket.recv(&mut buf)
        ).await??;

        buf.truncate(len);
        self.parse_udp_response(&buf, announce_txn)
    }
    
    /// Parse HTTP tracker response (bencoded)
    fn parse_tracker_response(&self, data: &[u8]) -> Result<TrackerResponse> {
        let mut decoder = Decoder::new(data);
        let dict = decoder.next_object()
            .ok()
            .flatten()
            .context("Empty response")?;
        
        let Object::Dict(mut dict_decoder) = dict else {
            bail!("Expected dictionary");
        };
        
        let mut response = TrackerResponse::default();
        
        while let Ok(Some(pair)) = dict_decoder.next_pair() {
            let (key, value) = pair;
            let key = String::from_utf8_lossy(key);
            
            match key.as_ref() {
                "interval" => {
                    if let Object::Integer(int_str) = value {
                        response.interval = int_str.parse().unwrap_or(1800);
                    }
                }
                "min interval" => {
                    if let Object::Integer(int_str) = value {
                        response.min_interval = int_str.parse().ok();
                    }
                }
                "complete" => {
                    if let Object::Integer(int_str) = value {
                        response.complete = int_str.parse().unwrap_or(0);
                    }
                }
                "incomplete" => {
                    if let Object::Integer(int_str) = value {
                        response.incomplete = int_str.parse().unwrap_or(0);
                    }
                }
                "peers" => {
                    match value {
                        // Compact format (6 bytes per peer)
                        Object::Bytes(bytes) => {
                            for chunk in bytes.chunks(6) {
                                if chunk.len() == 6 {
                                    let ip = std::net::Ipv4Addr::new(
                                        chunk[0], chunk[1], chunk[2], chunk[3]
                                    );
                                    let port = u16::from_be_bytes([chunk[4], chunk[5]]);
                                    if port != 0 {
                                        response.peers.push(SocketAddr::new(ip.into(), port));
                                    }
                                }
                            }
                        }
                        // Dictionary format
                        Object::List(mut list) => {
                            while let Ok(Some(item)) = list.next_object() {
                                if let Object::Dict(mut peer_dict) = item {
                                    let mut ip: Option<String> = None;
                                    let mut port: u16 = 0;
                                    
                                    while let Ok(Some((k, v))) = peer_dict.next_pair() {
                                        match String::from_utf8_lossy(k).as_ref() {
                                            "ip" => {
                                                if let Object::Bytes(b) = v {
                                                    ip = Some(String::from_utf8_lossy(b).to_string());
                                                }
                                            }
                                            "port" => {
                                                if let Object::Integer(int_str) = v {
                                                    port = int_str.parse().unwrap_or(0);
                                                }
                                            }
                                            _ => {}
                                        }
                                    }
                                    
                                    if let Some(ip_str) = ip {
                                        if let Ok(addr) = format!("{}:{}", ip_str, port).parse() {
                                            response.peers.push(addr);
                                        }
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
                "failure reason" => {
                    if let Object::Bytes(bytes) = value {
                        response.failure_reason = Some(String::from_utf8_lossy(bytes).to_string());
                    }
                }
                "warning message" => {
                    if let Object::Bytes(bytes) = value {
                        response.warning_message = Some(String::from_utf8_lossy(bytes).to_string());
                    }
                }
                _ => {}
            }
        }
        
        Ok(response)
    }
    
    /// Parse UDP tracker response, verifying the echoed transaction ID.
    fn parse_udp_response(&self, data: &[u8], expected_txn: u32) -> Result<TrackerResponse> {
        // A BEP 15 error response is only action(4) + txn(4) + message, often
        // shorter than 20 bytes — validate the 8-byte header first so we can
        // surface the actual error message rather than "Response too short".
        if data.len() < 8 {
            bail!("Response too short");
        }

        let action = u32::from_be_bytes(data[0..4].try_into()?);
        let resp_txn = u32::from_be_bytes(data[4..8].try_into()?);
        // Reject spoofed/mismatched datagrams before trusting the peer list.
        if resp_txn != expected_txn {
            bail!("UDP announce transaction ID mismatch");
        }
        if action != 1 {
            // Action 3 is an error response; surface its message if present.
            if action == 3 {
                let msg = String::from_utf8_lossy(&data[8..]).to_string();
                bail!("UDP tracker error: {}", msg);
            }
            bail!("Unexpected action: {}", action);
        }

        // The announce (success) path needs the full 20-byte fixed header.
        if data.len() < 20 {
            bail!("UDP announce response too short ({} bytes)", data.len());
        }

        let mut response = TrackerResponse {
            interval: u32::from_be_bytes(data[8..12].try_into()?),
            incomplete: u32::from_be_bytes(data[12..16].try_into()?),
            complete: u32::from_be_bytes(data[16..20].try_into()?),
            ..Default::default()
        };

        // Parse peers (6 bytes each: 4 IP + 2 port)
        for chunk in data[20..].chunks(6) {
            if chunk.len() == 6 {
                let ip = std::net::Ipv4Addr::new(
                    chunk[0], chunk[1], chunk[2], chunk[3]
                );
                let port = u16::from_be_bytes([chunk[4], chunk[5]]);
                // Skip padding/invalid entries with a zero port.
                if port != 0 {
                    response.peers.push(SocketAddr::new(ip.into(), port));
                }
            }
        }

        Ok(response)
    }
}

/// URL-encode bytes (for info_hash and peer_id)
fn url_encode_bytes(bytes: &[u8]) -> String {
    use std::fmt::Write;
    // Each byte expands to at most 3 chars (`%XX`); size the buffer once
    // instead of allocating a String per byte.
    let mut out = String::with_capacity(bytes.len() * 3);
    for &b in bytes {
        if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.' || b == b'~' {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{:02X}", b);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const HASH_40: &str = "0123456789abcdef0123456789abcdef01234567";

    fn client() -> TrackerClient {
        TrackerClient::new(HASH_40.to_string(), vec![])
    }

    /// Build a BEP 15 announce (action=1) response with the given transaction
    /// ID, interval/leechers/seeders and a single 6-byte compact peer.
    fn udp_announce_datagram(txn: u32) -> Vec<u8> {
        let mut d = Vec::new();
        d.extend_from_slice(&1u32.to_be_bytes()); // action: announce
        d.extend_from_slice(&txn.to_be_bytes());
        d.extend_from_slice(&1800u32.to_be_bytes()); // interval
        d.extend_from_slice(&3u32.to_be_bytes()); // leechers
        d.extend_from_slice(&7u32.to_be_bytes()); // seeders
        d.extend_from_slice(&[10, 0, 0, 1]); // peer IP
        d.extend_from_slice(&6881u16.to_be_bytes()); // peer port
        d
    }

    #[test]
    fn parse_udp_response_rejects_transaction_id_mismatch() {
        let c = client();
        let expected: u32 = 0x1234_5678;
        let spoofed = udp_announce_datagram(0xDEAD_BEEF);

        let err = c
            .parse_udp_response(&spoofed, expected)
            .expect_err("a datagram echoing the wrong transaction ID must be rejected");
        assert!(
            err.to_string().contains("transaction ID mismatch"),
            "unexpected error: {err}"
        );

        // Not vacuous: the identical datagram with the matching txn parses and
        // yields the peer, so the rejection above is due to the txn alone.
        let good = udp_announce_datagram(expected);
        let resp = c.parse_udp_response(&good, expected).expect("matching txn must parse");
        assert_eq!(resp.interval, 1800);
        assert_eq!(resp.incomplete, 3);
        assert_eq!(resp.complete, 7);
        assert_eq!(resp.peers, vec!["10.0.0.1:6881".parse::<SocketAddr>().unwrap()]);
    }

    #[test]
    fn parse_udp_response_rejects_short_datagram() {
        let c = client();
        // Fewer than the 8 bytes of action + transaction ID.
        let err = c.parse_udp_response(&[0u8; 7], 1).expect_err("must reject a truncated header");
        assert!(err.to_string().contains("too short"), "unexpected error: {err}");
    }

    #[test]
    fn parse_udp_response_surfaces_tracker_error_message() {
        let c = client();
        let txn: u32 = 42;
        let mut d = Vec::new();
        d.extend_from_slice(&3u32.to_be_bytes()); // action: error
        d.extend_from_slice(&txn.to_be_bytes());
        d.extend_from_slice(b"torrent not registered");

        let err = c.parse_udp_response(&d, txn).expect_err("action=3 is an error response");
        let msg = err.to_string();
        // The tracker's own message must survive — not be masked by a length check.
        assert!(msg.contains("torrent not registered"), "unexpected error: {msg}");
        assert!(!msg.contains("too short"), "error message was masked by a length check: {msg}");
    }

    #[test]
    fn parse_udp_response_rejects_unknown_action() {
        let c = client();
        let txn: u32 = 9;
        let mut d = Vec::new();
        d.extend_from_slice(&7u32.to_be_bytes()); // action: not connect/announce/scrape/error
        d.extend_from_slice(&txn.to_be_bytes());
        d.extend_from_slice(&[0u8; 12]);

        let err = c.parse_udp_response(&d, txn).expect_err("unknown action must be rejected");
        assert!(err.to_string().contains("Unexpected action: 7"), "unexpected error: {err}");
    }

    #[test]
    fn parse_udp_response_rejects_truncated_announce_body() {
        let c = client();
        let txn: u32 = 11;
        let mut d = Vec::new();
        d.extend_from_slice(&1u32.to_be_bytes()); // action: announce
        d.extend_from_slice(&txn.to_be_bytes());
        d.extend_from_slice(&[0u8; 8]); // only 16 bytes total — seeders field missing

        let err = c
            .parse_udp_response(&d, txn)
            .expect_err("an announce body shorter than the 20-byte header must be rejected");
        assert!(err.to_string().contains("too short"), "unexpected error: {err}");
    }

    #[test]
    fn parse_tracker_response_rejects_non_dictionary_bodies() {
        let c = client();

        assert!(c.parse_tracker_response(b"").is_err(), "empty body must be rejected");

        let err = c.parse_tracker_response(b"l4:spame").expect_err("a bencoded list is not a response");
        assert!(err.to_string().contains("Expected dictionary"), "unexpected error: {err}");

        let err = c.parse_tracker_response(b"i42e").expect_err("a bencoded integer is not a response");
        assert!(err.to_string().contains("Expected dictionary"), "unexpected error: {err}");

        // Not vacuous: a minimal well-formed dictionary does parse.
        let ok = c
            .parse_tracker_response(b"d8:intervali900e5:peers0:e")
            .expect("a minimal valid dict must parse");
        assert_eq!(ok.interval, 900);
        assert!(ok.peers.is_empty());
    }

    #[test]
    fn parse_tracker_response_captures_failure_and_warning() {
        let c = client();

        let failed = c
            .parse_tracker_response(b"d14:failure reason17:torrent not founde")
            .expect("a failure dict is still a well-formed response");
        assert_eq!(failed.failure_reason.as_deref(), Some("torrent not found"));

        // A warning is advisory only: it must not be reported as a failure.
        let warned = c
            .parse_tracker_response(b"d15:warning message12:seeding onlye")
            .expect("a warning dict must parse");
        assert_eq!(warned.warning_message.as_deref(), Some("seeding only"));
        assert!(warned.failure_reason.is_none(), "a warning must not be treated as a failure");
    }

    #[test]
    fn parse_tracker_response_skips_bad_compact_peers() {
        let c = client();

        // Three chunks: a good peer, a zero-port peer, and a 4-byte trailing
        // fragment. Only the first is usable.
        let mut peers = Vec::new();
        peers.extend_from_slice(&[10, 0, 0, 1, 0x1A, 0xE1]); // 10.0.0.1:6881
        peers.extend_from_slice(&[10, 0, 0, 2, 0x00, 0x00]); // zero port
        peers.extend_from_slice(&[10, 0, 0, 3]); // truncated chunk

        let mut body = format!("d5:peers{}:", peers.len()).into_bytes();
        body.extend_from_slice(&peers);
        body.push(b'e');

        let resp = c.parse_tracker_response(&body).expect("compact peers must parse");
        assert_eq!(resp.peers, vec!["10.0.0.1:6881".parse::<SocketAddr>().unwrap()]);
    }

    #[tokio::test]
    async fn announce_single_rejects_bad_urls_without_network_io() {
        let c = client();

        let err = c
            .announce_single("wss://tracker.example.com/announce", AnnounceEvent::Started)
            .await
            .expect_err("websocket trackers are not supported");
        assert!(
            err.to_string().contains("Unsupported tracker protocol"),
            "unexpected error: {err}"
        );

        let err = c
            .announce_single("not a tracker url", AnnounceEvent::Started)
            .await
            .expect_err("an unparseable URL must fail fast");
        assert!(err.to_string().contains("Invalid tracker URL"), "unexpected error: {err}");
    }

    #[test]
    fn build_http_announce_url_rejects_non_hex_info_hash() {
        // A 32-char base32 magnet hash is not hex-decodable.
        let c = TrackerClient::new("ABCDEFGHIJKLMNOPQRSTUVWXYZ234567".to_string(), vec![]);
        let base = Url::parse("http://tracker.example.com/announce").unwrap();

        let err = c
            .build_http_announce_url(&base, AnnounceEvent::Started)
            .expect_err("a base32 info hash cannot be percent-encoded as 20 raw bytes");
        assert!(
            err.to_string().contains("Invalid info hash"),
            "unexpected error: {err}"
        );

        // Not vacuous: a 40-char hex hash builds a URL.
        assert!(client().build_http_announce_url(&base, AnnounceEvent::Started).is_ok());
    }
}
