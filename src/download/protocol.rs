//! BitTorrent peer wire protocol

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};

use anyhow::{Context, Result, bail};
use bendy::decoding::{Decoder, Object};

/// BitTorrent protocol identifier
pub const PROTOCOL_ID: &[u8] = b"BitTorrent protocol";

/// Handshake message
#[derive(Debug, Clone)]
pub struct Handshake {
    pub info_hash: [u8; 20],
    pub peer_id: [u8; 20],
    pub reserved: [u8; 8],
}

impl Handshake {
    /// Create a new handshake with DHT + BEP 10 extension bits set.
    pub fn new(info_hash: [u8; 20], peer_id: [u8; 20]) -> Self {
        let mut reserved = [0u8; 8];
        reserved[5] |= 0x10; // BEP 10: Extension Protocol
        reserved[7] |= 0x01; // BEP 5: DHT

        Self {
            info_hash,
            peer_id,
            reserved,
        }
    }
    
    /// Serialize handshake to bytes
    pub fn serialize(&self) -> Vec<u8> {
        let mut buf = Vec::with_capacity(68);
        buf.push(PROTOCOL_ID.len() as u8);
        buf.extend_from_slice(PROTOCOL_ID);
        buf.extend_from_slice(&self.reserved);
        buf.extend_from_slice(&self.info_hash);
        buf.extend_from_slice(&self.peer_id);
        buf
    }
    
    /// Deserialize handshake from bytes
    pub fn deserialize(data: &[u8]) -> Result<Self> {
        if data.len() < 68 {
            bail!("Handshake too short");
        }
        
        let pstrlen = data[0] as usize;
        if pstrlen != PROTOCOL_ID.len() {
            bail!("Invalid protocol string length");
        }
        
        let pstr = &data[1..1 + pstrlen];
        if pstr != PROTOCOL_ID {
            bail!("Invalid protocol string");
        }
        
        let reserved: [u8; 8] = data[1 + pstrlen..1 + pstrlen + 8].try_into()?;
        let info_hash: [u8; 20] = data[1 + pstrlen + 8..1 + pstrlen + 28].try_into()?;
        let peer_id: [u8; 20] = data[1 + pstrlen + 28..1 + pstrlen + 48].try_into()?;
        
        Ok(Self {
            info_hash,
            peer_id,
            reserved,
        })
    }
    
    /// Check if extension protocol is supported (BEP 10)
    pub fn supports_extensions(&self) -> bool {
        self.reserved[5] & 0x10 != 0
    }

    /// Check if DHT is supported (BEP 5)
    pub fn supports_dht(&self) -> bool {
        self.reserved[7] & 0x01 != 0
    }
}

/// Peer wire protocol messages
#[derive(Debug, Clone)]
pub enum Message {
    /// Keep connection alive
    KeepAlive,
    /// Choke the peer
    Choke,
    /// Unchoke the peer
    Unchoke,
    /// Express interest
    Interested,
    /// Express disinterest
    NotInterested,
    /// Announce having a piece
    Have { index: u32 },
    /// Bitfield of available pieces
    Bitfield(Vec<u8>),
    /// Request a block
    Request { index: u32, begin: u32, length: u32 },
    /// Send a block
    Piece { index: u32, begin: u32, data: Vec<u8> },
    /// Cancel a request
    Cancel { index: u32, begin: u32, length: u32 },
    /// Port for DHT
    Port(u16),
    // ── BEP 6: Fast Extension ──
    /// Suggest Piece (BEP 6)
    SuggestPiece { index: u32 },
    /// Have All (BEP 6) — peer has every piece
    HaveAll,
    /// Have None (BEP 6) — peer has no pieces
    HaveNone,
    /// Reject Request (BEP 6)
    RejectRequest { index: u32, begin: u32, length: u32 },
    /// Allowed Fast (BEP 6)
    AllowedFast { index: u32 },
    /// Extension message (BEP 10)
    Extended { id: u8, data: Vec<u8> },
}

impl Message {
    /// Message type IDs
    const CHOKE: u8 = 0;
    const UNCHOKE: u8 = 1;
    const INTERESTED: u8 = 2;
    const NOT_INTERESTED: u8 = 3;
    const HAVE: u8 = 4;
    const BITFIELD: u8 = 5;
    const REQUEST: u8 = 6;
    const PIECE: u8 = 7;
    const CANCEL: u8 = 8;
    const PORT: u8 = 9;
    // BEP 6: Fast Extension
    const SUGGEST_PIECE: u8 = 13;
    const HAVE_ALL: u8 = 14;
    const HAVE_NONE: u8 = 15;
    const REJECT_REQUEST: u8 = 16;
    const ALLOWED_FAST: u8 = 17;
    const EXTENDED: u8 = 20;
    
    /// Serialize message to bytes (including length prefix)
    pub fn serialize(&self) -> Vec<u8> {
        match self {
            Self::KeepAlive => {
                vec![0, 0, 0, 0]
            }
            Self::Choke => {
                vec![0, 0, 0, 1, Self::CHOKE]
            }
            Self::Unchoke => {
                vec![0, 0, 0, 1, Self::UNCHOKE]
            }
            Self::Interested => {
                vec![0, 0, 0, 1, Self::INTERESTED]
            }
            Self::NotInterested => {
                vec![0, 0, 0, 1, Self::NOT_INTERESTED]
            }
            Self::Have { index } => {
                let mut buf = vec![0, 0, 0, 5, Self::HAVE];
                buf.extend_from_slice(&index.to_be_bytes());
                buf
            }
            Self::Bitfield(bitfield) => {
                let len = (1 + bitfield.len()) as u32;
                let mut buf = Vec::with_capacity(4 + len as usize);
                buf.extend_from_slice(&len.to_be_bytes());
                buf.push(Self::BITFIELD);
                buf.extend_from_slice(bitfield);
                buf
            }
            Self::Request { index, begin, length } => {
                let mut buf = vec![0, 0, 0, 13, Self::REQUEST];
                buf.extend_from_slice(&index.to_be_bytes());
                buf.extend_from_slice(&begin.to_be_bytes());
                buf.extend_from_slice(&length.to_be_bytes());
                buf
            }
            Self::Piece { index, begin, data } => {
                let len = (9 + data.len()) as u32;
                let mut buf = Vec::with_capacity(4 + len as usize);
                buf.extend_from_slice(&len.to_be_bytes());
                buf.push(Self::PIECE);
                buf.extend_from_slice(&index.to_be_bytes());
                buf.extend_from_slice(&begin.to_be_bytes());
                buf.extend_from_slice(data);
                buf
            }
            Self::Cancel { index, begin, length } => {
                let mut buf = vec![0, 0, 0, 13, Self::CANCEL];
                buf.extend_from_slice(&index.to_be_bytes());
                buf.extend_from_slice(&begin.to_be_bytes());
                buf.extend_from_slice(&length.to_be_bytes());
                buf
            }
            Self::Port(port) => {
                let mut buf = vec![0, 0, 0, 3, Self::PORT];
                buf.extend_from_slice(&port.to_be_bytes());
                buf
            }
            Self::SuggestPiece { index } => {
                let mut buf = vec![0, 0, 0, 5, Self::SUGGEST_PIECE];
                buf.extend_from_slice(&index.to_be_bytes());
                buf
            }
            Self::HaveAll => {
                vec![0, 0, 0, 1, Self::HAVE_ALL]
            }
            Self::HaveNone => {
                vec![0, 0, 0, 1, Self::HAVE_NONE]
            }
            Self::RejectRequest { index, begin, length } => {
                let mut buf = vec![0, 0, 0, 13, Self::REJECT_REQUEST];
                buf.extend_from_slice(&index.to_be_bytes());
                buf.extend_from_slice(&begin.to_be_bytes());
                buf.extend_from_slice(&length.to_be_bytes());
                buf
            }
            Self::AllowedFast { index } => {
                let mut buf = vec![0, 0, 0, 5, Self::ALLOWED_FAST];
                buf.extend_from_slice(&index.to_be_bytes());
                buf
            }
            Self::Extended { id, data } => {
                let len = (2 + data.len()) as u32;
                let mut buf = Vec::with_capacity(4 + len as usize);
                buf.extend_from_slice(&len.to_be_bytes());
                buf.push(Self::EXTENDED);
                buf.push(*id);
                buf.extend_from_slice(data);
                buf
            }
        }
    }
    
    /// Deserialize message from bytes (without length prefix)
    pub fn deserialize(data: &[u8]) -> Result<Self> {
        if data.is_empty() {
            return Ok(Self::KeepAlive);
        }
        
        let msg_type = data[0];
        let payload = &data[1..];
        
        match msg_type {
            Self::CHOKE => Ok(Self::Choke),
            Self::UNCHOKE => Ok(Self::Unchoke),
            Self::INTERESTED => Ok(Self::Interested),
            Self::NOT_INTERESTED => Ok(Self::NotInterested),
            Self::HAVE => {
                if payload.len() < 4 {
                    bail!("Invalid Have message");
                }
                let index = u32::from_be_bytes(payload[0..4].try_into()?);
                Ok(Self::Have { index })
            }
            Self::BITFIELD => {
                Ok(Self::Bitfield(payload.to_vec()))
            }
            Self::REQUEST => {
                if payload.len() < 12 {
                    bail!("Invalid Request message");
                }
                let index = u32::from_be_bytes(payload[0..4].try_into()?);
                let begin = u32::from_be_bytes(payload[4..8].try_into()?);
                let length = u32::from_be_bytes(payload[8..12].try_into()?);
                Ok(Self::Request { index, begin, length })
            }
            Self::PIECE => {
                if payload.len() < 8 {
                    bail!("Invalid Piece message");
                }
                let index = u32::from_be_bytes(payload[0..4].try_into()?);
                let begin = u32::from_be_bytes(payload[4..8].try_into()?);
                let data = payload[8..].to_vec();
                Ok(Self::Piece { index, begin, data })
            }
            Self::CANCEL => {
                if payload.len() < 12 {
                    bail!("Invalid Cancel message");
                }
                let index = u32::from_be_bytes(payload[0..4].try_into()?);
                let begin = u32::from_be_bytes(payload[4..8].try_into()?);
                let length = u32::from_be_bytes(payload[8..12].try_into()?);
                Ok(Self::Cancel { index, begin, length })
            }
            Self::PORT => {
                if payload.len() < 2 {
                    bail!("Invalid Port message");
                }
                let port = u16::from_be_bytes(payload[0..2].try_into()?);
                Ok(Self::Port(port))
            }
            Self::SUGGEST_PIECE => {
                if payload.len() < 4 {
                    bail!("Invalid SuggestPiece message");
                }
                let index = u32::from_be_bytes(payload[0..4].try_into()?);
                Ok(Self::SuggestPiece { index })
            }
            Self::HAVE_ALL => Ok(Self::HaveAll),
            Self::HAVE_NONE => Ok(Self::HaveNone),
            Self::REJECT_REQUEST => {
                if payload.len() < 12 {
                    bail!("Invalid RejectRequest message");
                }
                let index = u32::from_be_bytes(payload[0..4].try_into()?);
                let begin = u32::from_be_bytes(payload[4..8].try_into()?);
                let length = u32::from_be_bytes(payload[8..12].try_into()?);
                Ok(Self::RejectRequest { index, begin, length })
            }
            Self::ALLOWED_FAST => {
                if payload.len() < 4 {
                    bail!("Invalid AllowedFast message");
                }
                let index = u32::from_be_bytes(payload[0..4].try_into()?);
                Ok(Self::AllowedFast { index })
            }
            Self::EXTENDED => {
                if payload.is_empty() {
                    bail!("Invalid Extended message");
                }
                let id = payload[0];
                let data = payload[1..].to_vec();
                Ok(Self::Extended { id, data })
            }
            _ => {
                // Unknown message type — log and treat as no-op instead of disconnecting
                tracing::warn!("Unknown message type: {} (len={})", msg_type, data.len());
                Ok(Self::KeepAlive) // Treat as no-op
            }
        }
    }
}

// ═══════════════════════════════════════════════════════════════════
//  BEP 10 — Extension Handshake & PeX helpers
// ═══════════════════════════════════════════════════════════════════

pub const UT_PEX_ID: u8 = 1;
pub const UT_METADATA_ID: u8 = 2;

/// Parsed extension handshake from a peer.
#[derive(Debug, Clone)]
pub struct ExtensionHandshake {
    /// Extension name → local message ID (the peer's mapping).
    pub m: HashMap<String, u8>,
    /// Client name/version.
    pub v: Option<String>,
    /// DHT port the peer is listening on.
    pub p: Option<u16>,
    /// BEP 9: size of the info dictionary in bytes.
    pub metadata_size: Option<usize>,
}

/// Build our extension handshake payload (bencoded dict sent with
/// `Extended { id: 0, data }`).
///
/// Advertises `ut_pex` (ID 1) and `ut_metadata` (ID 2), and
/// optionally includes the DHT listen port and our metadata size.
pub fn build_extension_handshake(
    dht_port: Option<u16>,
    enable_pex: bool,
) -> Vec<u8> {
    build_extension_handshake_with_metadata_size(dht_port, enable_pex, None)
}

/// Build the extension handshake, optionally including `metadata_size`
/// so peers know the size of our info dictionary (required for serving
/// BEP 9 metadata requests).
pub fn build_extension_handshake_with_metadata_size(
    dht_port: Option<u16>,
    enable_pex: bool,
    metadata_size: Option<usize>,
) -> Vec<u8> {
    let mut buf = Vec::with_capacity(128);
    buf.push(b'd');

    // m dict — advertise supported extensions
    buf.extend_from_slice(b"1:md");
    buf.extend_from_slice(b"11:ut_metadatai2e");
    if enable_pex {
        buf.extend_from_slice(b"6:ut_pexi1e");
    }
    buf.push(b'e');

    // metadata_size — BEP 9: total size of the info dictionary
    if let Some(size) = metadata_size {
        buf.extend_from_slice(b"13:metadata_sizei");
        buf.extend_from_slice(size.to_string().as_bytes());
        buf.push(b'e');
    }

    // p — DHT port
    if let Some(port) = dht_port {
        buf.extend_from_slice(b"1:pi");
        buf.extend_from_slice(port.to_string().as_bytes());
        buf.push(b'e');
    }

    // v — client id
    let v = "Rustorrent/0.1";
    buf.extend_from_slice(b"1:v");
    buf.extend_from_slice(v.len().to_string().as_bytes());
    buf.push(b':');
    buf.extend_from_slice(v.as_bytes());

    buf.push(b'e');
    buf
}

/// Parse a peer's extension handshake payload.
pub fn parse_extension_handshake(data: &[u8]) -> Result<ExtensionHandshake> {
    let mut m = HashMap::new();
    let mut v = None;
    let mut p = None;
    let mut metadata_size = None;

    let mut decoder = Decoder::new(data);
    let dict = match decoder.next_object().map_err(|e| anyhow::anyhow!("{:?}", e))? {
        Some(Object::Dict(d)) => d,
        _ => bail!("Extension handshake is not a dict"),
    };

    let mut dict = dict;
    while let Some(pair) = dict.next_pair().map_err(|e| anyhow::anyhow!("{:?}", e))? {
        let (key, value) = pair;
        match key {
            b"m" => {
                if let Object::Dict(mut mdict) = value {
                    while let Some(mpair) = mdict.next_pair().map_err(|e| anyhow::anyhow!("{:?}", e))? {
                        let (mkey, mval) = mpair;
                        if let Object::Integer(id_str) = mval {
                            let name = String::from_utf8_lossy(mkey).into_owned();
                            if let Ok(id) = u8::try_from(id_str.parse::<i64>().unwrap_or(-1)) {
                                m.insert(name, id);
                            }
                        }
                    }
                }
            }
            b"v" => {
                if let Object::Bytes(bytes) = value {
                    v = Some(String::from_utf8_lossy(bytes).into_owned());
                }
            }
            b"p" => {
                if let Object::Integer(s) = value {
                    if let Ok(port) = s.parse::<u16>() {
                        p = Some(port);
                    }
                }
            }
            b"metadata_size" => {
                if let Object::Integer(s) = value {
                    if let Ok(size) = s.parse::<usize>() {
                        metadata_size = Some(size);
                    }
                }
            }
            _ => {}
        }
    }

    Ok(ExtensionHandshake { m, v, p, metadata_size })
}

// ── BEP 9 — ut_metadata (Metadata Extension) ───────────────────

/// BEP 9 message type IDs.
pub const METADATA_REQUEST: u8 = 0;
pub const METADATA_DATA: u8 = 1;
pub const METADATA_REJECT: u8 = 2;

/// Maximum metadata piece size (BEP 9 standard: 16 KiB).
pub const METADATA_PIECE_SIZE: usize = 16 * 1024;

/// Build a BEP 9 metadata request message for the given piece index.
pub fn build_metadata_request(piece: usize) -> Vec<u8> {
    let mut buf = Vec::with_capacity(32);
    buf.push(b'd');
    buf.extend_from_slice(b"8:msg_typei0e");
    buf.extend_from_slice(b"5:piecei");
    buf.extend_from_slice(piece.to_string().as_bytes());
    buf.push(b'e');
    buf.push(b'e');
    buf
}

/// Parse a BEP 9 ut_metadata message.
///
/// Returns `(msg_type, piece_index, total_size_if_data)` and optionally
/// the raw metadata bytes appended after the bencoded dict (for data
/// messages).
pub fn parse_metadata_message(data: &[u8]) -> Result<(u8, usize, Option<usize>, Vec<u8>)> {
    let mut msg_type: Option<u8> = None;
    let mut piece: Option<usize> = None;
    let mut total_size: Option<usize> = None;

    let mut decoder = Decoder::new(data);
    let dict = match decoder.next_object().map_err(|e| anyhow::anyhow!("{:?}", e))? {
        Some(Object::Dict(d)) => d,
        _ => bail!("Metadata message is not a dict"),
    };

    let mut dict = dict;
    while let Some(pair) = dict.next_pair().map_err(|e| anyhow::anyhow!("{:?}", e))? {
        let (key, value) = pair;
        match key {
            b"msg_type" => {
                if let Object::Integer(s) = value {
                    msg_type = s.parse::<u8>().ok();
                }
            }
            b"piece" => {
                if let Object::Integer(s) = value {
                    piece = s.parse::<usize>().ok();
                }
            }
            b"total_size" => {
                if let Object::Integer(s) = value {
                    total_size = s.parse::<usize>().ok();
                }
            }
            _ => {}
        }
    }

    let msg_type = msg_type.context("Missing msg_type in metadata message")?;
    let piece = piece.context("Missing piece in metadata message")?;

    // For data messages, the raw info dict bytes are appended after
    // the bencoded dict.  We need to find where the dict ends.
    let trailing = if msg_type == METADATA_DATA {
        let dict_end = find_bencode_dict_end(data).unwrap_or(data.len());
        data[dict_end..].to_vec()
    } else {
        Vec::new()
    };

    Ok((msg_type, piece, total_size, trailing))
}

/// Find the end position of a bencoded dictionary in the byte slice.
/// BEP 9 data messages append raw bytes after the bencoded dict.
fn find_bencode_dict_end(data: &[u8]) -> Option<usize> {
    if data.first() != Some(&b'd') {
        return None;
    }
    let mut depth = 0i32;
    let mut i = 0;
    while i < data.len() {
        match data[i] {
            b'd' | b'l' => {
                depth += 1;
                i += 1;
            }
            b'e' => {
                depth -= 1;
                i += 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            b'i' => {
                i += 1;
                while i < data.len() && data[i] != b'e' {
                    i += 1;
                }
                i += 1; // skip 'e'
            }
            b'0'..=b'9' => {
                let start = i;
                while i < data.len() && data[i].is_ascii_digit() {
                    i += 1;
                }
                if i < data.len() && data[i] == b':' {
                    let len_str = std::str::from_utf8(&data[start..i]).ok()?;
                    let len: usize = len_str.parse().ok()?;
                    // Guard against a crafted length overflowing the index (or
                    // pointing past the buffer), which would otherwise wrap in
                    // release builds and spin this scan forever.
                    i = i.checked_add(1)?.checked_add(len)?;
                    if i > data.len() {
                        return None;
                    }
                } else {
                    return None;
                }
            }
            _ => return None,
        }
    }
    None
}

// ── PeX (BEP 11) compact peer encoding ─────────────────────────

/// Encode a set of IPv4 socket addresses into the compact 6-byte format.
pub fn encode_compact_peers(addrs: &[SocketAddr]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(addrs.len() * 6);
    for addr in addrs {
        if let SocketAddr::V4(v4) = addr {
            buf.extend_from_slice(&v4.ip().octets());
            buf.extend_from_slice(&v4.port().to_be_bytes());
        }
    }
    buf
}

/// Decode compact 6-byte peer list into socket addresses.
pub fn decode_compact_peers(data: &[u8]) -> Vec<SocketAddr> {
    let mut peers = Vec::with_capacity(data.len() / 6);
    for chunk in data.chunks_exact(6) {
        let ip = Ipv4Addr::new(chunk[0], chunk[1], chunk[2], chunk[3]);
        let port = u16::from_be_bytes([chunk[4], chunk[5]]);
        if port > 0 {
            peers.push(SocketAddr::V4(SocketAddrV4::new(ip, port)));
        }
    }
    peers
}

/// Build a ut_pex message payload (bencoded dict with `added`,
/// `added.f`, and `dropped` keys).
pub fn build_pex_message(
    added: &[SocketAddr],
    dropped: &[SocketAddr],
) -> Vec<u8> {
    let added_compact = encode_compact_peers(added);
    let added_flags = vec![0u8; added.len()]; // 0x00 = no special flags
    let dropped_compact = encode_compact_peers(dropped);

    let mut buf = Vec::with_capacity(64 + added_compact.len() + dropped_compact.len());
    buf.push(b'd');

    // "added" key
    buf.extend_from_slice(b"5:added");
    buf.extend_from_slice(added_compact.len().to_string().as_bytes());
    buf.push(b':');
    buf.extend_from_slice(&added_compact);

    // "added.f" key
    buf.extend_from_slice(b"7:added.f");
    buf.extend_from_slice(added_flags.len().to_string().as_bytes());
    buf.push(b':');
    buf.extend_from_slice(&added_flags);

    // "dropped" key
    buf.extend_from_slice(b"7:dropped");
    buf.extend_from_slice(dropped_compact.len().to_string().as_bytes());
    buf.push(b':');
    buf.extend_from_slice(&dropped_compact);

    buf.push(b'e');
    buf
}

/// Parse a ut_pex message payload, returning (added, dropped) peer lists.
pub fn parse_pex_message(data: &[u8]) -> Result<(Vec<SocketAddr>, Vec<SocketAddr>)> {
    let mut added_raw: Option<Vec<u8>> = None;
    let mut dropped_raw: Option<Vec<u8>> = None;

    let mut decoder = Decoder::new(data);
    let dict = match decoder.next_object().map_err(|e| anyhow::anyhow!("{:?}", e))? {
        Some(Object::Dict(d)) => d,
        _ => bail!("PeX message is not a dict"),
    };

    let mut dict = dict;
    while let Some(pair) = dict.next_pair().map_err(|e| anyhow::anyhow!("{:?}", e))? {
        let (key, value) = pair;
        match key {
            b"added" => {
                if let Object::Bytes(bytes) = value {
                    added_raw = Some(bytes.to_vec());
                }
            }
            b"dropped" => {
                if let Object::Bytes(bytes) = value {
                    dropped_raw = Some(bytes.to_vec());
                }
            }
            _ => {}
        }
    }

    let added = added_raw
        .map(|r| decode_compact_peers(&r))
        .unwrap_or_default();
    let dropped = dropped_raw
        .map(|r| decode_compact_peers(&r))
        .unwrap_or_default();

    Ok((added, dropped))
}

#[cfg(test)]
mod tests {
    use super::*;
    
    mod handshake {
        use super::*;
        
        fn create_test_handshake() -> Handshake {
            let info_hash = [0x12; 20];
            let peer_id = [0xAB; 20];
            Handshake::new(info_hash, peer_id)
        }
        
        #[test]
        fn test_handshake_creation() {
            let info_hash = [1u8; 20];
            let peer_id = [2u8; 20];
            let handshake = Handshake::new(info_hash, peer_id);
            
            assert_eq!(handshake.info_hash, info_hash);
            assert_eq!(handshake.peer_id, peer_id);
        }
        
        #[test]
        fn test_handshake_extension_protocol_enabled() {
            let handshake = create_test_handshake();
            assert!(handshake.supports_extensions());
            assert_eq!(handshake.reserved[5] & 0x10, 0x10);
        }

        #[test]
        fn test_handshake_dht_enabled() {
            let handshake = create_test_handshake();
            assert!(handshake.supports_dht());
            assert_eq!(handshake.reserved[7] & 0x01, 0x01);
        }
        
        #[test]
        fn test_handshake_serialize_length() {
            let handshake = create_test_handshake();
            let bytes = handshake.serialize();
            // 1 (pstrlen) + 19 (protocol) + 8 (reserved) + 20 (info_hash) + 20 (peer_id) = 68
            assert_eq!(bytes.len(), 68);
        }
        
        #[test]
        fn test_handshake_serialize_protocol_id() {
            let handshake = create_test_handshake();
            let bytes = handshake.serialize();
            
            assert_eq!(bytes[0], 19); // Protocol string length
            assert_eq!(&bytes[1..20], b"BitTorrent protocol");
        }
        
        #[test]
        fn test_handshake_roundtrip() {
            let original = create_test_handshake();
            let bytes = original.serialize();
            let parsed = Handshake::deserialize(&bytes).unwrap();
            
            assert_eq!(original.info_hash, parsed.info_hash);
            assert_eq!(original.peer_id, parsed.peer_id);
            assert_eq!(original.reserved, parsed.reserved);
        }
        
        #[test]
        fn test_handshake_deserialize_too_short() {
            let bytes = vec![0u8; 50]; // Too short
            let result = Handshake::deserialize(&bytes);
            assert!(result.is_err());
        }
        
        #[test]
        fn test_handshake_deserialize_invalid_protocol_length() {
            let mut bytes = vec![0u8; 68];
            bytes[0] = 10; // Wrong protocol length
            let result = Handshake::deserialize(&bytes);
            assert!(result.is_err());
        }
        
        #[test]
        fn test_handshake_deserialize_invalid_protocol_string() {
            let mut bytes = create_test_handshake().serialize();
            bytes[5] = b'X'; // Corrupt protocol string
            let result = Handshake::deserialize(&bytes);
            assert!(result.is_err());
        }
    }
    
    mod messages {
        use super::*;
        
        #[test]
        fn test_keepalive_serialize() {
            let msg = Message::KeepAlive;
            let bytes = msg.serialize();
            assert_eq!(bytes, vec![0, 0, 0, 0]); // Length = 0
        }
        
        #[test]
        fn test_choke_serialize() {
            let msg = Message::Choke;
            let bytes = msg.serialize();
            assert_eq!(bytes, vec![0, 0, 0, 1, 0]); // Length = 1, ID = 0
        }
        
        #[test]
        fn test_unchoke_serialize() {
            let msg = Message::Unchoke;
            let bytes = msg.serialize();
            assert_eq!(bytes, vec![0, 0, 0, 1, 1]); // Length = 1, ID = 1
        }
        
        #[test]
        fn test_interested_serialize() {
            let msg = Message::Interested;
            let bytes = msg.serialize();
            assert_eq!(bytes, vec![0, 0, 0, 1, 2]); // Length = 1, ID = 2
        }
        
        #[test]
        fn test_not_interested_serialize() {
            let msg = Message::NotInterested;
            let bytes = msg.serialize();
            assert_eq!(bytes, vec![0, 0, 0, 1, 3]); // Length = 1, ID = 3
        }
        
        #[test]
        fn test_have_serialize() {
            let msg = Message::Have { index: 42 };
            let bytes = msg.serialize();
            assert_eq!(bytes.len(), 9); // 4 (length) + 1 (id) + 4 (index)
            assert_eq!(bytes[4], 4); // ID = 4
            assert_eq!(u32::from_be_bytes([bytes[5], bytes[6], bytes[7], bytes[8]]), 42);
        }
        
        #[test]
        fn test_bitfield_serialize() {
            let bitfield = vec![0xFF, 0xF0, 0x00];
            let msg = Message::Bitfield(bitfield.clone());
            let bytes = msg.serialize();
            
            let length = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            assert_eq!(length, 4); // 1 (id) + 3 (bitfield)
            assert_eq!(bytes[4], 5); // ID = 5
            assert_eq!(&bytes[5..], &bitfield[..]);
        }
        
        #[test]
        fn test_request_serialize() {
            let msg = Message::Request { index: 1, begin: 0, length: 16384 };
            let bytes = msg.serialize();
            
            assert_eq!(bytes.len(), 17); // 4 + 1 + 4 + 4 + 4
            assert_eq!(bytes[4], 6); // ID = 6
        }
        
        #[test]
        fn test_piece_serialize() {
            let data = vec![1, 2, 3, 4, 5];
            let msg = Message::Piece { index: 10, begin: 0, data: data.clone() };
            let bytes = msg.serialize();
            
            assert_eq!(bytes[4], 7); // ID = 7
            assert_eq!(&bytes[13..], &data[..]);
        }
        
        #[test]
        fn test_cancel_serialize() {
            let msg = Message::Cancel { index: 5, begin: 1024, length: 16384 };
            let bytes = msg.serialize();
            
            assert_eq!(bytes.len(), 17);
            assert_eq!(bytes[4], 8); // ID = 8
        }
        
        #[test]
        fn test_port_serialize() {
            let msg = Message::Port(6881);
            let bytes = msg.serialize();
            
            assert_eq!(bytes.len(), 7); // 4 + 1 + 2
            assert_eq!(bytes[4], 9); // ID = 9
            assert_eq!(u16::from_be_bytes([bytes[5], bytes[6]]), 6881);
        }
        
        #[test]
        fn test_extended_serialize() {
            let data = vec![0xDE, 0xAD, 0xBE, 0xEF];
            let msg = Message::Extended { id: 1, data: data.clone() };
            let bytes = msg.serialize();
            
            assert_eq!(bytes[4], 20); // ID = 20 (extended)
            assert_eq!(bytes[5], 1); // Extension ID
            assert_eq!(&bytes[6..], &data[..]);
        }
        
        // Deserialization tests
        #[test]
        fn test_keepalive_deserialize() {
            let msg = Message::deserialize(&[]).unwrap();
            assert!(matches!(msg, Message::KeepAlive));
        }
        
        #[test]
        fn test_choke_deserialize() {
            let msg = Message::deserialize(&[0]).unwrap();
            assert!(matches!(msg, Message::Choke));
        }
        
        #[test]
        fn test_unchoke_deserialize() {
            let msg = Message::deserialize(&[1]).unwrap();
            assert!(matches!(msg, Message::Unchoke));
        }
        
        #[test]
        fn test_interested_deserialize() {
            let msg = Message::deserialize(&[2]).unwrap();
            assert!(matches!(msg, Message::Interested));
        }
        
        #[test]
        fn test_not_interested_deserialize() {
            let msg = Message::deserialize(&[3]).unwrap();
            assert!(matches!(msg, Message::NotInterested));
        }
        
        #[test]
        fn test_have_deserialize() {
            let data = [4, 0, 0, 0, 100]; // ID + big-endian 100
            let msg = Message::deserialize(&data).unwrap();
            
            if let Message::Have { index } = msg {
                assert_eq!(index, 100);
            } else {
                panic!("Expected Have message");
            }
        }
        
        #[test]
        fn test_bitfield_deserialize() {
            let data = [5, 0xFF, 0x00, 0xF0];
            let msg = Message::deserialize(&data).unwrap();
            
            if let Message::Bitfield(bf) = msg {
                assert_eq!(bf, vec![0xFF, 0x00, 0xF0]);
            } else {
                panic!("Expected Bitfield message");
            }
        }
        
        #[test]
        fn test_request_deserialize() {
            let mut data = vec![6];
            data.extend_from_slice(&1u32.to_be_bytes());
            data.extend_from_slice(&2048u32.to_be_bytes());
            data.extend_from_slice(&16384u32.to_be_bytes());
            
            let msg = Message::deserialize(&data).unwrap();
            
            if let Message::Request { index, begin, length } = msg {
                assert_eq!(index, 1);
                assert_eq!(begin, 2048);
                assert_eq!(length, 16384);
            } else {
                panic!("Expected Request message");
            }
        }
        
        #[test]
        fn test_piece_deserialize() {
            let mut data = vec![7];
            data.extend_from_slice(&5u32.to_be_bytes());
            data.extend_from_slice(&0u32.to_be_bytes());
            data.extend_from_slice(&[1, 2, 3, 4]);
            
            let msg = Message::deserialize(&data).unwrap();
            
            if let Message::Piece { index, begin, data: piece_data } = msg {
                assert_eq!(index, 5);
                assert_eq!(begin, 0);
                assert_eq!(piece_data, vec![1, 2, 3, 4]);
            } else {
                panic!("Expected Piece message");
            }
        }
        
        #[test]
        fn test_unknown_message_type() {
            let data = [99]; // Unknown type — treated as no-op (KeepAlive)
            let result = Message::deserialize(&data).unwrap();
            assert!(matches!(result, Message::KeepAlive));
        }
        
        #[test]
        fn test_have_too_short() {
            let data = [4, 0, 0]; // Missing byte
            let result = Message::deserialize(&data);
            assert!(result.is_err());
        }
        
        #[test]
        fn test_request_too_short() {
            let data = [6, 0, 0, 0, 1, 0, 0]; // Missing bytes
            let result = Message::deserialize(&data);
            assert!(result.is_err());
        }
    }
    
    mod roundtrip {
        use super::*;
        
        fn test_message_roundtrip(msg: Message) {
            let bytes = msg.serialize();
            // Skip the length prefix (first 4 bytes)
            let parsed = Message::deserialize(&bytes[4..]).unwrap();
            
            // Compare serialization to ensure equality
            assert_eq!(msg.serialize(), parsed.serialize());
        }
        
        #[test]
        fn test_all_simple_messages_roundtrip() {
            test_message_roundtrip(Message::Choke);
            test_message_roundtrip(Message::Unchoke);
            test_message_roundtrip(Message::Interested);
            test_message_roundtrip(Message::NotInterested);
        }
        
        #[test]
        fn test_have_roundtrip() {
            test_message_roundtrip(Message::Have { index: 0 });
            test_message_roundtrip(Message::Have { index: 12345 });
            test_message_roundtrip(Message::Have { index: u32::MAX });
        }
        
        #[test]
        fn test_bitfield_roundtrip() {
            test_message_roundtrip(Message::Bitfield(vec![]));
            test_message_roundtrip(Message::Bitfield(vec![0xFF]));
            test_message_roundtrip(Message::Bitfield(vec![0xFF, 0x00, 0xAA, 0x55]));
        }
        
        #[test]
        fn test_request_roundtrip() {
            test_message_roundtrip(Message::Request { index: 0, begin: 0, length: 16384 });
            test_message_roundtrip(Message::Request { index: 100, begin: 32768, length: 16384 });
        }
        
        #[test]
        fn test_piece_roundtrip() {
            test_message_roundtrip(Message::Piece { index: 0, begin: 0, data: vec![] });
            test_message_roundtrip(Message::Piece { index: 5, begin: 1024, data: vec![1, 2, 3, 4, 5] });
        }
        
        #[test]
        fn test_cancel_roundtrip() {
            test_message_roundtrip(Message::Cancel { index: 10, begin: 0, length: 16384 });
        }
        
        #[test]
        fn test_port_roundtrip() {
            test_message_roundtrip(Message::Port(6881));
            test_message_roundtrip(Message::Port(51413));
        }
        
        #[test]
        fn test_extended_roundtrip() {
            test_message_roundtrip(Message::Extended { id: 0, data: vec![] });
            test_message_roundtrip(Message::Extended { id: 1, data: b"test data".to_vec() });
        }
    }

    mod extension_handshake {
        use super::*;

        #[test]
        fn test_build_and_parse_extension_handshake_with_pex_and_dht() {
            let payload = build_extension_handshake(Some(6881), true);
            let hs = parse_extension_handshake(&payload).unwrap();

            assert_eq!(hs.m.get("ut_pex"), Some(&1u8));
            assert_eq!(hs.p, Some(6881));
            assert_eq!(hs.v.as_deref(), Some("Rustorrent/0.1"));
        }

        #[test]
        fn test_build_extension_handshake_no_dht() {
            let payload = build_extension_handshake(None, true);
            let hs = parse_extension_handshake(&payload).unwrap();

            assert_eq!(hs.m.get("ut_pex"), Some(&1u8));
            assert_eq!(hs.p, None);
        }

        #[test]
        fn test_build_extension_handshake_no_pex() {
            let payload = build_extension_handshake(Some(6881), false);
            let hs = parse_extension_handshake(&payload).unwrap();

            assert!(!hs.m.contains_key("ut_pex"));
            assert_eq!(hs.p, Some(6881));
        }
    }

    mod pex {
        use super::*;

        #[test]
        fn test_compact_peers_roundtrip() {
            let addrs = vec![
                "192.168.1.1:6881".parse().unwrap(),
                "10.0.0.1:51413".parse().unwrap(),
            ];
            let encoded = encode_compact_peers(&addrs);
            assert_eq!(encoded.len(), 12);

            let decoded = decode_compact_peers(&encoded);
            assert_eq!(decoded, addrs);
        }

        #[test]
        fn test_pex_message_roundtrip() {
            let added: Vec<SocketAddr> = vec![
                "192.168.1.1:6881".parse().unwrap(),
            ];
            let dropped: Vec<SocketAddr> = vec![
                "10.0.0.1:51413".parse().unwrap(),
            ];

            let payload = build_pex_message(&added, &dropped);
            let (parsed_added, parsed_dropped) = parse_pex_message(&payload).unwrap();

            assert_eq!(parsed_added, added);
            assert_eq!(parsed_dropped, dropped);
        }

        #[test]
        fn test_pex_empty_lists() {
            let payload = build_pex_message(&[], &[]);
            let (added, dropped) = parse_pex_message(&payload).unwrap();
            assert!(added.is_empty());
            assert!(dropped.is_empty());
        }
    }

    mod message_length_guards {
        use super::*;

        #[test]
        fn piece_payload_shorter_than_header_is_rejected() {
            // Piece needs index (4) + begin (4); 7 payload bytes is short.
            assert!(Message::deserialize(&[7, 0, 0, 0, 5, 0, 0]).is_err());
        }

        #[test]
        fn piece_with_exactly_the_header_and_no_data_is_ok() {
            let msg = Message::deserialize(&[7, 0, 0, 0, 5, 0, 0, 0, 0]).unwrap();
            match msg {
                Message::Piece { index, begin, data } => {
                    assert_eq!(index, 5);
                    assert_eq!(begin, 0);
                    assert!(data.is_empty());
                }
                other => panic!("expected Piece, got {:?}", other),
            }
        }

        #[test]
        fn extended_with_empty_payload_is_rejected() {
            // An Extended message must carry at least the extension ID byte.
            assert!(Message::deserialize(&[20]).is_err());
        }

        #[test]
        fn truncated_cancel_port_suggest_reject_and_allowed_fast_are_rejected() {
            assert!(Message::deserialize(&[8, 0, 0, 0, 1]).is_err(), "Cancel");
            assert!(Message::deserialize(&[9, 0]).is_err(), "Port");
            assert!(Message::deserialize(&[13, 0]).is_err(), "SuggestPiece");
            assert!(Message::deserialize(&[16, 0, 0]).is_err(), "RejectRequest");
            assert!(Message::deserialize(&[17, 0, 0, 0]).is_err(), "AllowedFast");
        }

        #[test]
        fn handshake_length_boundary_is_exact() {
            let full = Handshake::new([7u8; 20], [8u8; 20]).serialize();
            assert_eq!(full.len(), 68);
            // One byte short must fail; the exact length must succeed.
            assert!(Handshake::deserialize(&full[..67]).is_err(), "67 bytes rejected");
            assert!(Handshake::deserialize(&full).is_ok(), "68 bytes accepted");
        }
    }

    mod metadata_messages {
        use super::*;

        #[test]
        fn metadata_request_roundtrip() {
            let payload = build_metadata_request(3);
            let (msg_type, piece, total_size, trailing) =
                parse_metadata_message(&payload).unwrap();
            assert_eq!(msg_type, METADATA_REQUEST);
            assert_eq!(piece, 3);
            assert_eq!(total_size, None);
            assert!(trailing.is_empty(), "requests carry no trailing data");
        }

        #[test]
        fn non_dict_metadata_payload_is_rejected() {
            assert!(parse_metadata_message(b"li0ee").is_err());
        }

        #[test]
        fn metadata_dict_missing_msg_type_is_rejected() {
            let err = parse_metadata_message(b"d5:piecei0ee").unwrap_err();
            assert!(
                format!("{:#}", err).contains("msg_type"),
                "unexpected error: {:#}",
                err
            );
        }

        #[test]
        fn metadata_dict_missing_piece_is_rejected() {
            let err = parse_metadata_message(b"d8:msg_typei0ee").unwrap_err();
            assert!(
                format!("{:#}", err).contains("piece"),
                "unexpected error: {:#}",
                err
            );
        }

        #[test]
        fn metadata_data_message_returns_trailing_bytes() {
            let mut payload = b"d8:msg_typei1e5:piecei0e10:total_sizei4ee".to_vec();
            payload.extend_from_slice(b"INFO");
            let (msg_type, piece, total_size, trailing) =
                parse_metadata_message(&payload).unwrap();
            assert_eq!(msg_type, METADATA_DATA);
            assert_eq!(piece, 0);
            assert_eq!(total_size, Some(4));
            assert_eq!(trailing, b"INFO");
        }

        #[test]
        fn oversized_string_length_terminates_the_dict_scan() {
            // A crafted length that overflows `usize` (or simply runs past the
            // buffer) must make the scan bail out immediately rather than
            // wrapping and spinning forever.
            let overflow = format!("d{}:x", u64::MAX);
            assert_eq!(find_bencode_dict_end(overflow.as_bytes()), None);

            let past_end = b"d99999999:x";
            assert_eq!(find_bencode_dict_end(past_end), None);

            // Sanity: a well-formed dict still reports its true end, and the
            // trailing bytes after it are what a BEP 9 data message carries.
            let ok = b"d1:ai0eeTRAILING";
            assert_eq!(find_bencode_dict_end(ok), Some(8));

            // A non-dict payload yields None (parse_metadata_message then
            // falls back to an empty trailing slice rather than panicking).
            assert_eq!(find_bencode_dict_end(b"i0e"), None);
        }
    }

    mod extension_handshake_negative {
        use super::*;

        #[test]
        fn non_dict_extension_handshakes_are_rejected() {
            assert!(parse_extension_handshake(b"i42e").is_err(), "integer");
            assert!(parse_extension_handshake(b"5:hello").is_err(), "byte string");
            assert!(parse_extension_handshake(b"d").is_err(), "truncated dict");
        }

        #[test]
        fn metadata_size_roundtrips_at_realistic_sizes() {
            for size in [1usize, 10 * 1024 * 1024] {
                let payload =
                    build_extension_handshake_with_metadata_size(None, true, Some(size));
                let hs = parse_extension_handshake(&payload).unwrap();
                assert_eq!(hs.metadata_size, Some(size), "size {}", size);
            }

            // Zero is a legitimate (if useless) value and must survive as
            // Some(0), not collapse into None.
            let zero = build_extension_handshake_with_metadata_size(None, true, Some(0));
            assert_eq!(parse_extension_handshake(&zero).unwrap().metadata_size, Some(0));

            // Omitting it entirely leaves the field absent.
            let none = build_extension_handshake_with_metadata_size(None, true, None);
            assert_eq!(parse_extension_handshake(&none).unwrap().metadata_size, None);
        }
    }

    mod pex_negative {
        use super::*;

        #[test]
        fn non_dict_pex_payloads_are_rejected() {
            assert!(parse_pex_message(b"le").is_err(), "list");
            assert!(parse_pex_message(b"i0e").is_err(), "integer");
        }

        #[test]
        fn compact_peers_skips_zero_ports_and_partial_chunks() {
            let mut data = Vec::new();
            // Port 0 is not a connectable peer and must be dropped.
            data.extend_from_slice(&[192, 168, 1, 1, 0, 0]);
            // A real peer.
            data.extend_from_slice(&[10, 0, 0, 1, 0x1A, 0xE1]); // port 6881
            // A trailing partial chunk (4 of 6 bytes) must be ignored.
            data.extend_from_slice(&[1, 2, 3, 4]);

            let peers = decode_compact_peers(&data);
            assert_eq!(peers.len(), 1);
            assert_eq!(peers[0], "10.0.0.1:6881".parse::<SocketAddr>().unwrap());
        }
    }
}
