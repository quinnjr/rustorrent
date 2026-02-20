//! Peer connection management

use std::net::SocketAddr;
use std::sync::Arc;
use tokio::net::TcpStream;
use tokio::sync::RwLock;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use anyhow::{Result, Context};
use chrono::{DateTime, Utc};

use super::protocol::{Message, Handshake};

/// State of a peer connection
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerState {
    /// Not connected
    Disconnected,
    /// Connection in progress
    Connecting,
    /// Connected, handshake pending
    Handshaking,
    /// Connected and ready
    Connected,
    /// Disconnecting
    Disconnecting,
}

impl Default for PeerState {
    fn default() -> Self {
        Self::Disconnected
    }
}

/// A peer in the swarm
#[derive(Debug)]
pub struct Peer {
    /// Peer address
    pub addr: SocketAddr,
    /// Peer ID (after handshake)
    pub peer_id: Option<[u8; 20]>,
    /// Connection state
    pub state: PeerState,
    /// Are we choking this peer
    pub am_choking: bool,
    /// Are we interested in this peer
    pub am_interested: bool,
    /// Is this peer choking us
    pub peer_choking: bool,
    /// Is this peer interested in us
    pub peer_interested: bool,
    /// Bitfield of pieces this peer has
    pub bitfield: Vec<u8>,
    /// Download speed from this peer
    pub download_speed: u64,
    /// Upload speed to this peer
    pub upload_speed: u64,
    /// Total downloaded from this peer
    pub downloaded: u64,
    /// Total uploaded to this peer
    pub uploaded: u64,
    /// Last activity timestamp
    pub last_activity: DateTime<Utc>,
    /// Client software (parsed from peer ID)
    pub client: Option<String>,
    /// Is this peer a seed
    pub is_seed: bool,
}

impl Peer {
    pub fn new(addr: SocketAddr) -> Self {
        Self {
            addr,
            peer_id: None,
            state: PeerState::Disconnected,
            am_choking: true,
            am_interested: false,
            peer_choking: true,
            peer_interested: false,
            bitfield: Vec::new(),
            download_speed: 0,
            upload_speed: 0,
            downloaded: 0,
            uploaded: 0,
            last_activity: Utc::now(),
            client: None,
            is_seed: false,
        }
    }
    
    /// Parse client name from peer ID
    pub fn parse_client(&mut self) {
        if let Some(id) = &self.peer_id {
            // Azureus-style: -XX0000-
            if id[0] == b'-' && id[7] == b'-' {
                let client_id = String::from_utf8_lossy(&id[1..3]);
                let version = String::from_utf8_lossy(&id[3..7]);
                
                self.client = Some(match client_id.as_ref() {
                    "qB" => format!("qBittorrent {}", version),
                    "TR" => format!("Transmission {}", version),
                    "UT" => format!("µTorrent {}", version),
                    "DE" => format!("Deluge {}", version),
                    "RT" => format!("Rustorrent {}", version),
                    "LT" => format!("libtorrent {}", version),
                    "AZ" => format!("Azureus {}", version),
                    _ => format!("{} {}", client_id, version),
                });
            }
        }
    }
    
    /// Check if we can request from this peer
    pub fn can_request(&self) -> bool {
        self.state == PeerState::Connected &&
            !self.peer_choking &&
            self.am_interested
    }
    
    /// Check if this peer has a piece
    pub fn has_piece(&self, index: usize) -> bool {
        if self.bitfield.is_empty() {
            return self.is_seed;
        }
        
        let byte_index = index / 8;
        let bit_index = 7 - (index % 8);
        
        if byte_index < self.bitfield.len() {
            (self.bitfield[byte_index] >> bit_index) & 1 == 1
        } else {
            false
        }
    }
    
    /// Set bitfield
    pub fn set_bitfield(&mut self, bitfield: Vec<u8>) {
        self.bitfield = bitfield;
        
        // Check if this is a seed (all bits set)
        self.is_seed = self.bitfield.iter().all(|&b| b == 0xFF);
    }
    
    /// Update piece in bitfield (from Have message)
    pub fn set_piece(&mut self, index: usize) {
        let byte_index = index / 8;
        let bit_index = 7 - (index % 8);
        
        if byte_index >= self.bitfield.len() {
            self.bitfield.resize(byte_index + 1, 0);
        }
        
        self.bitfield[byte_index] |= 1 << bit_index;
    }
}

/// Active peer connection
pub struct PeerConnection {
    peer: Arc<RwLock<Peer>>,
    stream: Option<TcpStream>,
    info_hash: [u8; 20],
    our_peer_id: [u8; 20],
}

impl PeerConnection {
    pub fn new(addr: SocketAddr, info_hash: [u8; 20], our_peer_id: [u8; 20]) -> Self {
        Self {
            peer: Arc::new(RwLock::new(Peer::new(addr))),
            stream: None,
            info_hash,
            our_peer_id,
        }
    }
    
    /// Connect to the peer
    pub async fn connect(&mut self) -> Result<()> {
        {
            let mut peer = self.peer.write().await;
            peer.state = PeerState::Connecting;
        }
        
        let addr = {
            let peer = self.peer.read().await;
            peer.addr
        };
        
        let stream = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            TcpStream::connect(addr)
        ).await
            .context("Connection timeout")?
            .context("Failed to connect")?;
        
        self.stream = Some(stream);
        
        {
            let mut peer = self.peer.write().await;
            peer.state = PeerState::Handshaking;
        }
        
        Ok(())
    }
    
    /// Perform handshake
    pub async fn handshake(&mut self) -> Result<()> {
        let stream = self.stream.as_mut()
            .context("Not connected")?;
        
        // Send our handshake
        let handshake = Handshake::new(self.info_hash, self.our_peer_id);
        stream.write_all(&handshake.serialize()).await?;
        stream.flush().await?;
        
        // Read peer's handshake
        let mut buf = [0u8; 68];
        stream.read_exact(&mut buf).await?;
        
        let peer_handshake = Handshake::deserialize(&buf)?;
        
        // Verify info hash
        if peer_handshake.info_hash != self.info_hash {
            anyhow::bail!("Info hash mismatch");
        }
        
        // Update peer state
        {
            let mut peer = self.peer.write().await;
            peer.peer_id = Some(peer_handshake.peer_id);
            peer.state = PeerState::Connected;
            peer.parse_client();
        }
        
        Ok(())
    }
    
    /// Send a message
    pub async fn send(&mut self, msg: Message) -> Result<()> {
        let stream = self.stream.as_mut()
            .context("Not connected")?;
        
        let data = msg.serialize();
        stream.write_all(&data).await?;
        stream.flush().await?;
        
        Ok(())
    }
    
    /// Receive a message
    pub async fn recv(&mut self) -> Result<Message> {
        let stream = self.stream.as_mut()
            .context("Not connected")?;
        
        // Read message length
        let mut len_buf = [0u8; 4];
        stream.read_exact(&mut len_buf).await?;
        let len = u32::from_be_bytes(len_buf) as usize;
        
        if len == 0 {
            return Ok(Message::KeepAlive);
        }
        
        // Read message body
        let mut buf = vec![0u8; len];
        stream.read_exact(&mut buf).await?;
        
        Message::deserialize(&buf)
    }
    
    /// Close the connection
    pub async fn close(&mut self) {
        if let Some(mut stream) = self.stream.take() {
            let _ = stream.shutdown().await;
        }
        
        let mut peer = self.peer.write().await;
        peer.state = PeerState::Disconnected;
    }
    
    /// Get peer reference
    pub fn peer(&self) -> Arc<RwLock<Peer>> {
        self.peer.clone()
    }
}
