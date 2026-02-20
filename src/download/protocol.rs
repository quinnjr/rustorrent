//! BitTorrent peer wire protocol

use anyhow::{Result, bail};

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
    /// Create a new handshake
    pub fn new(info_hash: [u8; 20], peer_id: [u8; 20]) -> Self {
        let mut reserved = [0u8; 8];
        // Enable extension protocol (BEP 10)
        reserved[5] = 0x10;
        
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
    
    /// Check if extension protocol is supported
    pub fn supports_extensions(&self) -> bool {
        self.reserved[5] & 0x10 != 0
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
            // Reserved byte 5, bit 4 should be set for extension protocol
            assert!(handshake.supports_extensions());
            assert_eq!(handshake.reserved[5] & 0x10, 0x10);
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
            let data = [99]; // Unknown type
            let result = Message::deserialize(&data);
            assert!(result.is_err());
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
}
