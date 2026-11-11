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
            // A zero `piece_length` reaches here only from corrupt or hostile
            // metadata, but `total_size % piece_length` would panic with a
            // divide-by-zero. Yield zero-length pieces instead.
            let length = if piece_length == 0 {
                0
            } else if is_last {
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

#[cfg(test)]
mod tests {
    use super::*;
    use sha1::{Digest, Sha1};

    fn hash_of(data: &[u8]) -> [u8; 20] {
        Sha1::digest(data).into()
    }

    #[test]
    fn zero_piece_length_does_not_panic() {
        // Corrupt metadata (piece_length = 0) must not divide by zero.
        let manager = PieceManager::new(0, 0, &[[0u8; 20]]);
        assert_eq!(manager.total_pieces, 1);
        assert_eq!(manager.pieces.len(), 1);
        assert_eq!(manager.pieces[0].length, 0);
        assert!(manager.pieces[0].blocks.is_empty());
        // A zero-length piece is trivially "complete" and must not be
        // reported as partially downloaded.
        assert_eq!(manager.pieces[0].downloaded, 0);
    }

    #[test]
    fn duplicate_block_counted_once() {
        let mut piece = Piece::new(0, 3 * Piece::BLOCK_SIZE, [0u8; 20]);
        piece.mark_received(0, Piece::BLOCK_SIZE);
        piece.mark_received(0, Piece::BLOCK_SIZE); // duplicate from another peer
        assert_eq!(piece.downloaded, Piece::BLOCK_SIZE);
        assert!(!piece.is_complete(), "duplicate must not complete the piece");

        piece.mark_received(Piece::BLOCK_SIZE, Piece::BLOCK_SIZE);
        piece.mark_received(2 * Piece::BLOCK_SIZE, Piece::BLOCK_SIZE);
        assert_eq!(piece.downloaded, 3 * Piece::BLOCK_SIZE);
        assert!(piece.is_complete());
    }

    #[test]
    fn verify_sets_invalid_on_hash_mismatch() {
        let data = b"the real piece data";
        let mut piece = Piece::new(0, data.len() as u64, [0xAA; 20]);
        assert!(!piece.verify(data));
        assert_eq!(piece.state, PieceState::Invalid);
    }

    #[test]
    fn verify_sets_verified_on_hash_match() {
        let data = b"the real piece data";
        let mut piece = Piece::new(0, data.len() as u64, hash_of(data));
        assert!(piece.verify(data));
        assert_eq!(piece.state, PieceState::Verified);
    }

    #[test]
    fn mark_verified_is_idempotent_and_bounds_checked() {
        let mut manager = PieceManager::new(16, 32, &[[1u8; 20], [2u8; 20]]);
        assert_eq!(manager.completion(), 0.0);

        manager.mark_verified(0);
        manager.mark_verified(0); // repeat must not double-count
        assert_eq!(manager.verified_pieces, 1);

        manager.mark_verified(99); // out of range is ignored
        assert_eq!(manager.verified_pieces, 1);

        manager.mark_verified(1);
        assert_eq!(manager.verified_pieces, 2);
        assert!(manager.completion() <= 1.0);
        assert_eq!(manager.completion(), 1.0);
    }

    #[test]
    fn completion_is_zero_not_nan_without_pieces() {
        let manager = PieceManager::new(16384, 0, &[]);
        assert_eq!(manager.total_pieces, 0);
        let c = manager.completion();
        assert!(c.is_finite(), "completion must not be NaN");
        assert_eq!(c, 0.0);
    }

    #[test]
    fn out_of_range_block_offsets_are_ignored() {
        let mut piece = Piece::new(0, Piece::BLOCK_SIZE, [0u8; 20]);
        assert_eq!(piece.blocks.len(), 1);

        // Offsets past the end of the piece must be silently dropped, not panic.
        piece.mark_requested(100 * Piece::BLOCK_SIZE);
        assert_eq!(piece.blocks[0], BlockState::Missing);

        piece.mark_received(100 * Piece::BLOCK_SIZE, Piece::BLOCK_SIZE);
        assert_eq!(piece.downloaded, 0);
        assert_eq!(piece.blocks[0], BlockState::Missing);
        assert!(!piece.is_complete());
    }
}
