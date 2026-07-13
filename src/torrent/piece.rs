//! Piece management for torrents

use serde::{Deserialize, Serialize};
use sha1::{Sha1, Digest};

/// State of a single piece
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[derive(Default)]
pub enum PieceState {
    /// Not downloaded
    #[default]
    Missing,
    /// Partially downloaded
    Partial,
    /// Downloaded but not verified
    Downloaded,
    /// Downloaded and hash verified
    Verified,
    /// Hash verification failed
    Invalid,
}


/// A piece with its state and data tracking
#[derive(Debug, Clone)]
pub struct Piece {
    /// Piece index
    pub index: usize,
    /// Expected SHA1 hash (raw 20-byte digest)
    pub expected_hash: [u8; 20],
    /// Piece length
    pub length: u64,
    /// Current state
    pub state: PieceState,
    /// Number of bytes downloaded
    pub downloaded: u64,
    /// Block download states (16KB blocks typically)
    pub blocks: Vec<BlockState>,
}

/// State of a block within a piece
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[derive(Default)]
pub enum BlockState {
    #[default]
    Missing,
    Requested,
    Received,
}


impl Piece {
    /// Standard block size (16KB)
    pub const BLOCK_SIZE: u64 = 16 * 1024;
    
    /// Create a new piece
    pub fn new(index: usize, length: u64, expected_hash: [u8; 20]) -> Self {
        let num_blocks = length.div_ceil(Self::BLOCK_SIZE);
        
        Self {
            index,
            expected_hash,
            length,
            state: PieceState::Missing,
            downloaded: 0,
            blocks: vec![BlockState::Missing; num_blocks as usize],
        }
    }
    
    /// Check if all blocks are received
    pub fn is_complete(&self) -> bool {
        self.downloaded >= self.length
    }
    
    /// Get the next missing block
    pub fn next_missing_block(&self) -> Option<(u64, u64)> {
        for (i, state) in self.blocks.iter().enumerate() {
            if *state == BlockState::Missing {
                let offset = i as u64 * Self::BLOCK_SIZE;
                let length = (self.length - offset).min(Self::BLOCK_SIZE);
                return Some((offset, length));
            }
        }
        None
    }
    
    /// Mark a block as requested
    pub fn mark_requested(&mut self, block_offset: u64) {
        let block_index = (block_offset / Self::BLOCK_SIZE) as usize;
        if block_index < self.blocks.len() {
            self.blocks[block_index] = BlockState::Requested;
        }
    }
    
    /// Mark a block as received
    pub fn mark_received(&mut self, block_offset: u64, length: u64) {
        let block_index = (block_offset / Self::BLOCK_SIZE) as usize;
        if block_index < self.blocks.len() {
            // Only count a block once. A duplicate block from another peer
            // would otherwise inflate `downloaded` and make `is_complete()`
            // fire before every block has actually arrived, triggering a
            // premature (failing) hash check.
            if self.blocks[block_index] == BlockState::Received {
                return;
            }
            self.blocks[block_index] = BlockState::Received;
            self.downloaded += length;
        }
    }
    
    /// Reset all requested blocks to missing (for timeouts)
    pub fn reset_requested(&mut self) {
        for block in &mut self.blocks {
            if *block == BlockState::Requested {
                *block = BlockState::Missing;
            }
        }
    }
    
    /// Verify piece data against expected hash
    pub fn verify(&mut self, data: &[u8]) -> bool {
        let hash: [u8; 20] = Sha1::digest(data).into();
        let valid = hash == self.expected_hash;
        
        self.state = if valid {
            PieceState::Verified
        } else {
            PieceState::Invalid
        };
        
        valid
    }
}

/// Manages pieces for a torrent.
///
/// For completed/seeding torrents, only stores counts (no per-piece `Piece`
/// structs) to avoid allocating megabytes of memory for thousands of idle
/// torrents.
#[derive(Debug)]
pub struct PieceManager {
    pub pieces: Vec<Piece>,
    pub total_pieces: usize,
    pub verified_pieces: usize,
}

impl PieceManager {
    /// Create from torrent metadata.  Allocates per-piece tracking data;
    /// prefer [`PieceManager::completed`] for torrents already at 100%.
    pub fn new(piece_length: u64, total_size: u64, piece_hashes: &[[u8; 20]]) -> Self {
        let total_pieces = piece_hashes.len();
        let mut pieces = Vec::with_capacity(total_pieces);
        
        for (i, &hash) in piece_hashes.iter().enumerate() {
            let is_last = i == total_pieces - 1;
            let length = if is_last {
                let remainder = total_size % piece_length;
                if remainder == 0 { piece_length } else { remainder }
            } else {
                piece_length
            };
            
            pieces.push(Piece::new(i, length, hash));
        }
        
        Self {
            pieces,
            total_pieces,
            verified_pieces: 0,
        }
    }

    /// Lightweight constructor for torrents that are already complete.
    /// No per-piece allocations.
    pub fn completed(num_pieces: usize) -> Self {
        Self {
            pieces: Vec::new(),
            total_pieces: num_pieces,
            verified_pieces: num_pieces,
        }
    }
    
    /// Get completion percentage
    pub fn completion(&self) -> f64 {
        if self.total_pieces == 0 {
            return 0.0;
        }
        self.verified_pieces as f64 / self.total_pieces as f64
    }
    
    /// Mark a piece as verified
    pub fn mark_verified(&mut self, index: usize) {
        if let Some(piece) = self.pieces.get_mut(index) {
            if piece.state != PieceState::Verified {
                piece.state = PieceState::Verified;
                self.verified_pieces += 1;
            }
        }
    }
    
    /// Get next piece to download (rarest-first strategy)
    pub fn next_piece(&self) -> Option<usize> {
        self.pieces
            .iter()
            .enumerate()
            .find(|(_, p)| p.state == PieceState::Missing)
            .map(|(i, _)| i)
    }
    
    /// Get bitfield for peer communication
    pub fn bitfield(&self) -> Vec<u8> {
        let num_bytes = self.total_pieces.div_ceil(8);
        let mut bitfield = vec![0u8; num_bytes];
        
        for (i, piece) in self.pieces.iter().enumerate() {
            if piece.state == PieceState::Verified {
                bitfield[i / 8] |= 1 << (7 - (i % 8));
            }
        }
        
        bitfield
    }
}
