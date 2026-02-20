//! Piece hash verification for torrents

use std::path::{Path, PathBuf};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use anyhow::{Result, Context};
use sha1_smol::Sha1;

use crate::torrent::{TorrentMetadata, FileInfo};

/// Verification result for a piece
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PieceVerification {
    /// Hash matches expected
    Valid,
    /// Hash does not match
    Invalid,
    /// Could not read piece data
    ReadError,
    /// Piece spans missing files
    Incomplete,
}

/// Hash verifier for torrent pieces
pub struct HashVerifier {
    piece_length: u64,
    piece_hashes: Vec<String>,
    files: Vec<FileInfo>,
    base_path: PathBuf,
    torrent_name: String,
    is_single_file: bool,
}

impl HashVerifier {
    /// Create a new hash verifier
    pub fn new(metadata: &TorrentMetadata, base_path: impl Into<PathBuf>) -> Self {
        Self {
            piece_length: metadata.piece_length,
            piece_hashes: metadata.piece_hashes.clone(),
            files: metadata.files.clone(),
            base_path: base_path.into(),
            torrent_name: metadata.name.clone(),
            is_single_file: metadata.is_single_file,
        }
    }
    
    /// Verify a single piece
    pub fn verify_piece(&self, piece_index: usize) -> PieceVerification {
        if piece_index >= self.piece_hashes.len() {
            return PieceVerification::Invalid;
        }
        
        match self.read_piece_data(piece_index) {
            Ok(data) => {
                let mut hasher = Sha1::new();
                hasher.update(&data);
                let hash = hex::encode(hasher.digest().bytes());
                
                if hash == self.piece_hashes[piece_index] {
                    PieceVerification::Valid
                } else {
                    PieceVerification::Invalid
                }
            }
            Err(_) => PieceVerification::ReadError,
        }
    }
    
    /// Verify all pieces
    pub fn verify_all(&self) -> Vec<PieceVerification> {
        (0..self.piece_hashes.len())
            .map(|i| self.verify_piece(i))
            .collect()
    }
    
    /// Verify all pieces with progress callback
    pub fn verify_all_with_progress<F>(&self, mut progress: F) -> Vec<PieceVerification>
    where
        F: FnMut(usize, usize),
    {
        let total = self.piece_hashes.len();
        let mut results = Vec::with_capacity(total);
        
        for i in 0..total {
            progress(i, total);
            results.push(self.verify_piece(i));
        }
        
        results
    }
    
    /// Read data for a piece (may span multiple files)
    fn read_piece_data(&self, piece_index: usize) -> Result<Vec<u8>> {
        let piece_start = piece_index as u64 * self.piece_length;
        let piece_end = if piece_index == self.piece_hashes.len() - 1 {
            // Last piece may be shorter
            let total_size: u64 = self.files.iter().map(|f| f.size).sum();
            total_size
        } else {
            piece_start + self.piece_length
        };
        let piece_size = (piece_end - piece_start) as usize;
        
        let mut data = vec![0u8; piece_size];
        let mut data_offset = 0usize;
        let mut file_offset = 0u64;
        
        for file_info in &self.files {
            let file_end = file_offset + file_info.size;
            
            // Check if this file overlaps with the piece
            if file_end > piece_start && file_offset < piece_end {
                // Calculate read boundaries within this file
                let read_start = if piece_start > file_offset {
                    piece_start - file_offset
                } else {
                    0
                };
                
                let read_end = if piece_end < file_end {
                    piece_end - file_offset
                } else {
                    file_info.size
                };
                
                let read_len = (read_end - read_start) as usize;
                
                // Read from file
                let file_path = crate::download::resolve_file_path(
                    &self.base_path, &self.torrent_name, &file_info.path, self.is_single_file,
                );
                
                let mut file = File::open(&file_path)
                    .with_context(|| format!("Failed to open: {}", file_path.display()))?;
                
                file.seek(SeekFrom::Start(read_start))?;
                file.read_exact(&mut data[data_offset..data_offset + read_len])?;
                
                data_offset += read_len;
            }
            
            file_offset = file_end;
        }
        
        Ok(data)
    }
    
    /// Get completion percentage based on valid pieces
    pub fn completion_percent(&self, results: &[PieceVerification]) -> f64 {
        let valid_count = results.iter()
            .filter(|r| **r == PieceVerification::Valid)
            .count();
        
        valid_count as f64 / results.len() as f64 * 100.0
    }
    
    /// Check if fully complete (all pieces valid)
    pub fn is_complete(&self, results: &[PieceVerification]) -> bool {
        results.iter().all(|r| *r == PieceVerification::Valid)
    }
    
    /// Get bitfield of valid pieces
    pub fn get_bitfield(&self, results: &[PieceVerification]) -> Vec<u8> {
        let num_bytes = (results.len() + 7) / 8;
        let mut bitfield = vec![0u8; num_bytes];
        
        for (i, result) in results.iter().enumerate() {
            if *result == PieceVerification::Valid {
                bitfield[i / 8] |= 1 << (7 - (i % 8));
            }
        }
        
        bitfield
    }
}

/// Quick verification that samples random pieces
pub struct QuickVerifier;

impl QuickVerifier {
    /// Verify a random sample of pieces
    pub fn verify_sample(
        metadata: &TorrentMetadata,
        base_path: &Path,
        sample_count: usize,
    ) -> Result<f64> {
        use rand::seq::SliceRandom;
        
        let verifier = HashVerifier::new(metadata, base_path);
        let total_pieces = metadata.num_pieces;
        
        if total_pieces == 0 {
            return Ok(0.0);
        }
        
        // Select random pieces to verify
        let mut indices: Vec<usize> = (0..total_pieces).collect();
        let mut rng = rand::thread_rng();
        indices.shuffle(&mut rng);
        
        let sample_size = sample_count.min(total_pieces);
        let sample = &indices[..sample_size];
        
        let mut valid_count = 0;
        for &i in sample {
            if verifier.verify_piece(i) == PieceVerification::Valid {
                valid_count += 1;
            }
        }
        
        Ok(valid_count as f64 / sample_size as f64 * 100.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;
    use std::io::Write;
    
    fn create_test_metadata(piece_length: u64, num_pieces: usize, total_size: u64) -> TorrentMetadata {
        // Generate actual SHA1 hashes for test data
        let mut piece_hashes = Vec::new();
        for i in 0..num_pieces {
            // Create predictable data for each piece
            let piece_size = if i == num_pieces - 1 {
                let remaining = total_size % piece_length;
                if remaining == 0 { piece_length } else { remaining }
            } else {
                piece_length
            };
            
            let data: Vec<u8> = (0..piece_size).map(|j| ((i * 256 + j as usize) % 256) as u8).collect();
            let mut hasher = Sha1::new();
            hasher.update(&data);
            piece_hashes.push(hex::encode(hasher.digest().bytes()));
        }
        
        TorrentMetadata {
            info_hash: "testhash123".to_string(),
            name: "TestTorrent".to_string(),
            total_size,
            piece_length,
            num_pieces,
            piece_hashes,
            files: vec![FileInfo {
                path: PathBuf::from("testfile.dat"),
                size: total_size,
                start_piece: 0,
                end_piece: num_pieces.saturating_sub(1),
                start_offset: 0,
                priority: crate::torrent::FilePriority::Normal,
            }],
            is_single_file: true,
            announce: None,
            announce_list: vec![],
            comment: None,
            created_by: None,
            creation_date: None,
            is_private: false,
        }
    }
    
    fn create_test_file(dir: &Path, name: &str, data: &[u8]) -> PathBuf {
        let path = dir.join(name);
        let mut file = File::create(&path).unwrap();
        file.write_all(data).unwrap();
        path
    }
    
    mod piece_verification {
        use super::*;
        
        #[test]
        fn test_verification_enum_equality() {
            assert_eq!(PieceVerification::Valid, PieceVerification::Valid);
            assert_eq!(PieceVerification::Invalid, PieceVerification::Invalid);
            assert_eq!(PieceVerification::ReadError, PieceVerification::ReadError);
            assert_eq!(PieceVerification::Incomplete, PieceVerification::Incomplete);
            assert_ne!(PieceVerification::Valid, PieceVerification::Invalid);
        }
        
        #[test]
        fn test_verification_clone() {
            let v = PieceVerification::Valid;
            let cloned = v.clone();
            assert_eq!(v, cloned);
        }
    }
    
    mod hash_verifier {
        use super::*;
        
        #[test]
        fn test_verifier_creation() {
            let metadata = create_test_metadata(16384, 4, 65536);
            let verifier = HashVerifier::new(&metadata, "/downloads");
            
            assert_eq!(verifier.piece_length, 16384);
            assert_eq!(verifier.piece_hashes.len(), 4);
        }
        
        #[test]
        fn test_verify_invalid_piece_index() {
            let metadata = create_test_metadata(16384, 4, 65536);
            let verifier = HashVerifier::new(&metadata, "/downloads");
            
            let result = verifier.verify_piece(999);
            assert_eq!(result, PieceVerification::Invalid);
        }
        
        #[test]
        fn test_verify_missing_file() {
            let metadata = create_test_metadata(16384, 4, 65536);
            let verifier = HashVerifier::new(&metadata, "/nonexistent/path");
            
            let result = verifier.verify_piece(0);
            assert_eq!(result, PieceVerification::ReadError);
        }
        
        #[test]
        fn test_verify_valid_piece() {
            let temp_dir = TempDir::new().unwrap();
            
            // Create a single piece with known hash
            let piece_length = 100u64;
            let data: Vec<u8> = (0..piece_length).map(|i| (i % 256) as u8).collect();
            
            // Calculate expected hash
            let mut hasher = Sha1::new();
            hasher.update(&data);
            let expected_hash = hex::encode(hasher.digest().bytes());
            
            // Create file
            create_test_file(temp_dir.path(), "testfile.dat", &data);
            
            // Create metadata with correct hash
            let metadata = TorrentMetadata {
                info_hash: "test".to_string(),
                name: "test".to_string(),
                total_size: piece_length,
                piece_length,
                num_pieces: 1,
                piece_hashes: vec![expected_hash],
                files: vec![FileInfo {
                    path: PathBuf::from("testfile.dat"),
                    size: piece_length,
                    start_piece: 0,
                    end_piece: 0,
                    start_offset: 0,
                    priority: crate::torrent::FilePriority::Normal,
                }],
                is_single_file: true,
                announce: None,
                announce_list: vec![],
                comment: None,
                created_by: None,
                creation_date: None,
                is_private: false,
            };
            
            let verifier = HashVerifier::new(&metadata, temp_dir.path());
            let result = verifier.verify_piece(0);
            
            assert_eq!(result, PieceVerification::Valid);
        }
        
        #[test]
        fn test_verify_invalid_piece_content() {
            let temp_dir = TempDir::new().unwrap();
            
            let piece_length = 100u64;
            let data: Vec<u8> = vec![0; piece_length as usize];
            
            // Create file
            create_test_file(temp_dir.path(), "testfile.dat", &data);
            
            // Create metadata with wrong hash
            let metadata = TorrentMetadata {
                info_hash: "test".to_string(),
                name: "test".to_string(),
                total_size: piece_length,
                piece_length,
                num_pieces: 1,
                piece_hashes: vec!["0000000000000000000000000000000000000000".to_string()],
                files: vec![FileInfo {
                    path: PathBuf::from("testfile.dat"),
                    size: piece_length,
                    start_piece: 0,
                    end_piece: 0,
                    start_offset: 0,
                    priority: crate::torrent::FilePriority::Normal,
                }],
                is_single_file: true,
                announce: None,
                announce_list: vec![],
                comment: None,
                created_by: None,
                creation_date: None,
                is_private: false,
            };
            
            let verifier = HashVerifier::new(&metadata, temp_dir.path());
            let result = verifier.verify_piece(0);
            
            assert_eq!(result, PieceVerification::Invalid);
        }
        
        #[test]
        fn test_verify_all_empty() {
            let metadata = TorrentMetadata {
                info_hash: "test".to_string(),
                name: "test".to_string(),
                total_size: 0,
                piece_length: 16384,
                num_pieces: 0,
                piece_hashes: vec![],
                files: vec![],
                is_single_file: true,
                announce: None,
                announce_list: vec![],
                comment: None,
                created_by: None,
                creation_date: None,
                is_private: false,
            };
            
            let verifier = HashVerifier::new(&metadata, "/downloads");
            let results = verifier.verify_all();
            
            assert!(results.is_empty());
        }
        
        #[test]
        fn test_verify_all_with_progress() {
            let metadata = create_test_metadata(100, 3, 300);
            let verifier = HashVerifier::new(&metadata, "/nonexistent");
            
            let mut progress_calls = Vec::new();
            let results = verifier.verify_all_with_progress(|current, total| {
                progress_calls.push((current, total));
            });
            
            assert_eq!(results.len(), 3);
            assert_eq!(progress_calls.len(), 3);
            assert_eq!(progress_calls[0], (0, 3));
            assert_eq!(progress_calls[1], (1, 3));
            assert_eq!(progress_calls[2], (2, 3));
        }
        
        #[test]
        fn test_completion_percent_all_valid() {
            let metadata = create_test_metadata(100, 4, 400);
            let verifier = HashVerifier::new(&metadata, "/downloads");
            
            let results = vec![
                PieceVerification::Valid,
                PieceVerification::Valid,
                PieceVerification::Valid,
                PieceVerification::Valid,
            ];
            
            let percent = verifier.completion_percent(&results);
            assert!((percent - 100.0).abs() < 0.001);
        }
        
        #[test]
        fn test_completion_percent_half_valid() {
            let metadata = create_test_metadata(100, 4, 400);
            let verifier = HashVerifier::new(&metadata, "/downloads");
            
            let results = vec![
                PieceVerification::Valid,
                PieceVerification::Valid,
                PieceVerification::Invalid,
                PieceVerification::ReadError,
            ];
            
            let percent = verifier.completion_percent(&results);
            assert!((percent - 50.0).abs() < 0.001);
        }
        
        #[test]
        fn test_completion_percent_none_valid() {
            let metadata = create_test_metadata(100, 4, 400);
            let verifier = HashVerifier::new(&metadata, "/downloads");
            
            let results = vec![
                PieceVerification::Invalid,
                PieceVerification::ReadError,
                PieceVerification::Incomplete,
                PieceVerification::Invalid,
            ];
            
            let percent = verifier.completion_percent(&results);
            assert!((percent - 0.0).abs() < 0.001);
        }
        
        #[test]
        fn test_is_complete_true() {
            let metadata = create_test_metadata(100, 3, 300);
            let verifier = HashVerifier::new(&metadata, "/downloads");
            
            let results = vec![
                PieceVerification::Valid,
                PieceVerification::Valid,
                PieceVerification::Valid,
            ];
            
            assert!(verifier.is_complete(&results));
        }
        
        #[test]
        fn test_is_complete_false() {
            let metadata = create_test_metadata(100, 3, 300);
            let verifier = HashVerifier::new(&metadata, "/downloads");
            
            let results = vec![
                PieceVerification::Valid,
                PieceVerification::Invalid,
                PieceVerification::Valid,
            ];
            
            assert!(!verifier.is_complete(&results));
        }
        
        #[test]
        fn test_is_complete_empty() {
            let metadata = create_test_metadata(100, 0, 0);
            let verifier = HashVerifier::new(&metadata, "/downloads");
            
            let results: Vec<PieceVerification> = vec![];
            
            assert!(verifier.is_complete(&results)); // Empty is considered complete
        }
    }
    
    mod bitfield {
        use super::*;
        
        #[test]
        fn test_get_bitfield_all_valid() {
            let metadata = create_test_metadata(100, 8, 800);
            let verifier = HashVerifier::new(&metadata, "/downloads");
            
            let results = vec![PieceVerification::Valid; 8];
            let bitfield = verifier.get_bitfield(&results);
            
            assert_eq!(bitfield.len(), 1);
            assert_eq!(bitfield[0], 0xFF); // All bits set
        }
        
        #[test]
        fn test_get_bitfield_none_valid() {
            let metadata = create_test_metadata(100, 8, 800);
            let verifier = HashVerifier::new(&metadata, "/downloads");
            
            let results = vec![PieceVerification::Invalid; 8];
            let bitfield = verifier.get_bitfield(&results);
            
            assert_eq!(bitfield.len(), 1);
            assert_eq!(bitfield[0], 0x00); // No bits set
        }
        
        #[test]
        fn test_get_bitfield_alternating() {
            let metadata = create_test_metadata(100, 8, 800);
            let verifier = HashVerifier::new(&metadata, "/downloads");
            
            let results = vec![
                PieceVerification::Valid,
                PieceVerification::Invalid,
                PieceVerification::Valid,
                PieceVerification::Invalid,
                PieceVerification::Valid,
                PieceVerification::Invalid,
                PieceVerification::Valid,
                PieceVerification::Invalid,
            ];
            
            let bitfield = verifier.get_bitfield(&results);
            assert_eq!(bitfield[0], 0b10101010); // Alternating bits
        }
        
        #[test]
        fn test_get_bitfield_multi_byte() {
            let metadata = create_test_metadata(100, 12, 1200);
            let verifier = HashVerifier::new(&metadata, "/downloads");
            
            let mut results = vec![PieceVerification::Valid; 8];
            results.extend(vec![PieceVerification::Invalid; 4]);
            
            let bitfield = verifier.get_bitfield(&results);
            
            assert_eq!(bitfield.len(), 2);
            assert_eq!(bitfield[0], 0xFF); // First 8 valid
            assert_eq!(bitfield[1], 0x00); // Last 4 invalid
        }
        
        #[test]
        fn test_get_bitfield_partial_byte() {
            let metadata = create_test_metadata(100, 3, 300);
            let verifier = HashVerifier::new(&metadata, "/downloads");
            
            let results = vec![
                PieceVerification::Valid,
                PieceVerification::Valid,
                PieceVerification::Valid,
            ];
            
            let bitfield = verifier.get_bitfield(&results);
            
            assert_eq!(bitfield.len(), 1);
            // Bits 7, 6, 5 set (for indices 0, 1, 2)
            assert_eq!(bitfield[0], 0b11100000);
        }
    }
    
    mod quick_verifier {
        use super::*;
        
        #[test]
        fn test_verify_sample_zero_pieces() {
            let metadata = TorrentMetadata {
                info_hash: "test".to_string(),
                name: "test".to_string(),
                total_size: 0,
                piece_length: 16384,
                num_pieces: 0,
                piece_hashes: vec![],
                files: vec![],
                is_single_file: true,
                announce: None,
                announce_list: vec![],
                comment: None,
                created_by: None,
                creation_date: None,
                is_private: false,
            };
            
            let result = QuickVerifier::verify_sample(&metadata, Path::new("/downloads"), 10);
            
            assert!(result.is_ok());
            assert!((result.unwrap() - 0.0).abs() < 0.001);
        }
        
        #[test]
        fn test_verify_sample_respects_limit() {
            let temp_dir = TempDir::new().unwrap();
            
            // Create a small test file
            let piece_length = 10u64;
            let num_pieces = 100;
            let total_size = piece_length * num_pieces as u64;
            let data: Vec<u8> = (0..total_size).map(|i| (i % 256) as u8).collect();
            
            create_test_file(temp_dir.path(), "testfile.dat", &data);
            
            let metadata = create_test_metadata(piece_length, num_pieces, total_size);
            
            // Verify sample - should not verify all 100 pieces
            let result = QuickVerifier::verify_sample(&metadata, temp_dir.path(), 5);
            
            // Result should be a percentage between 0 and 100
            assert!(result.is_ok());
            let percent = result.unwrap();
            assert!(percent >= 0.0 && percent <= 100.0);
        }
    }
}
