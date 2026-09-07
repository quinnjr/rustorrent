//! Piece hash verification for torrents

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use anyhow::{Result, Context};
use sha1::{Sha1, Digest};

use crate::torrent::{TorrentMetadata, FileInfo, FilePriority};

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
    piece_hashes: Arc<Vec<[u8; 20]>>,
    files: Vec<FileInfo>,
    base_path: PathBuf,
    torrent_name: String,
    is_single_file: bool,
    /// Total byte size of all files, precomputed once.
    total_size: u64,
    /// Cumulative start offset of each file (len == files.len()), for
    /// binary-searching the first file a piece overlaps instead of scanning
    /// the whole list from 0 on every piece.
    file_starts: Vec<u64>,
}

impl HashVerifier {
    /// Create a new hash verifier
    pub fn new(metadata: &TorrentMetadata, base_path: impl Into<PathBuf>) -> Self {
        let mut file_starts = Vec::with_capacity(metadata.files.len());
        let mut acc = 0u64;
        for f in &metadata.files {
            file_starts.push(acc);
            acc = acc.saturating_add(f.size);
        }
        Self {
            piece_length: metadata.piece_length,
            piece_hashes: metadata.piece_hashes.clone(),
            files: metadata.files.clone(),
            base_path: base_path.into(),
            torrent_name: metadata.name.clone(),
            is_single_file: metadata.is_single_file,
            total_size: acc,
            file_starts,
        }
    }

    /// Index of the first file that could overlap a piece starting at
    /// `piece_start` (the last file whose start offset is <= piece_start).
    fn first_overlapping_file(&self, piece_start: u64) -> usize {
        match self.file_starts.binary_search(&piece_start) {
            Ok(i) => i,
            Err(0) => 0,
            Err(i) => i - 1,
        }
    }
    
    /// Iterate, in file order, over the files overlapping the byte range
    /// `[piece_start, piece_end)`, yielding `(file_info, file_offset,
    /// file_end)`. Starts from the first candidate found via binary search
    /// rather than scanning from file 0. Shared by `piece_overlaps_skipped`
    /// and `read_piece_data`, which both need this same "which files does
    /// this piece span" walk — previously duplicated between them.
    fn overlapping_files(
        &self,
        piece_start: u64,
        piece_end: u64,
    ) -> impl Iterator<Item = (&FileInfo, u64, u64)> {
        let start_idx = self.first_overlapping_file(piece_start);
        self.files
            .iter()
            .enumerate()
            .skip(start_idx)
            .take_while(move |(i, _)| self.file_starts[*i] < piece_end)
            .filter_map(move |(i, f)| {
                let file_offset = self.file_starts[i];
                let file_end = file_offset.saturating_add(f.size);
                (file_end > piece_start).then_some((f, file_offset, file_end))
            })
    }

    /// Whether the piece overlaps any file marked `Skip` (not downloaded).
    fn piece_overlaps_skipped(&self, piece_index: usize) -> bool {
        let piece_start = piece_index as u64 * self.piece_length;
        if piece_start >= self.total_size {
            return false;
        }
        let piece_end = piece_start.saturating_add(self.piece_length).min(self.total_size);
        self.overlapping_files(piece_start, piece_end)
            .any(|(f, _, _)| f.priority == FilePriority::Skip)
    }

    /// Verify a single piece
    pub fn verify_piece(&self, piece_index: usize) -> PieceVerification {
        if piece_index >= self.piece_hashes.len() {
            return PieceVerification::Invalid;
        }

        // A piece overlapping a skipped file can't be verified (the file was
        // intentionally not downloaded) — report Incomplete rather than a
        // ReadError so selective downloads don't verify as broken.
        if self.piece_overlaps_skipped(piece_index) {
            return PieceVerification::Incomplete;
        }

        match self.read_piece_data(piece_index) {
            Ok(data) => {
                let hash: [u8; 20] = Sha1::digest(&data).into();
                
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
            results.push(self.verify_piece(i));
            // Report after completing piece `i` so the final call reaches
            // `total`/`total` (100%).
            progress(i + 1, total);
        }

        results
    }
    
    /// Read data for a piece (may span multiple files)
    fn read_piece_data(&self, piece_index: usize) -> Result<Vec<u8>> {
        let piece_start = piece_index as u64 * self.piece_length;
        // A malformed/hostile torrent can declare more piece hashes than the
        // file data covers. Guard against a piece that begins past the end of
        // the data, and clamp the end to the total size so the length math
        // below can never underflow into a multi-gigabyte allocation.
        if piece_start >= self.total_size {
            anyhow::bail!(
                "piece {} starts at offset {} beyond torrent data ({} bytes)",
                piece_index, piece_start, self.total_size
            );
        }
        let piece_end = piece_start.saturating_add(self.piece_length).min(self.total_size);
        let piece_size = (piece_end - piece_start) as usize;

        let mut data = vec![0u8; piece_size];
        let mut data_offset = 0usize;

        for (file_info, file_offset, file_end) in self.overlapping_files(piece_start, piece_end) {
            // Calculate read boundaries within this file
            let read_start = piece_start.saturating_sub(file_offset);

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

        Ok(data)
    }
    
    /// Get completion percentage based on valid pieces
    pub fn completion_percent(&self, results: &[PieceVerification]) -> f64 {
        if results.is_empty() {
            return 0.0;
        }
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
        let num_bytes = results.len().div_ceil(8);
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
            let hash: [u8; 20] = Sha1::digest(&data).into();
            piece_hashes.push(hash);
        }
        
        TorrentMetadata {
            info_hash: "testhash123".to_string(),
            name: "TestTorrent".to_string(),
            total_size,
            piece_length,
            num_pieces,
            piece_hashes: Arc::new(piece_hashes),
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
            let cloned = v;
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
            
            let expected_hash: [u8; 20] = Sha1::digest(&data).into();
            
            // Create file
            create_test_file(temp_dir.path(), "testfile.dat", &data);
            
            // Create metadata with correct hash
            let metadata = TorrentMetadata {
                info_hash: "test".to_string(),
                name: "test".to_string(),
                total_size: piece_length,
                piece_length,
                num_pieces: 1,
                piece_hashes: Arc::new(vec![expected_hash]),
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
                piece_hashes: Arc::new(vec![[0u8; 20]]),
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
                piece_hashes: Arc::new(vec![]),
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
            // Progress is reported after each piece completes, so the final
            // call reaches 100% (3/3).
            assert_eq!(progress_calls[0], (1, 3));
            assert_eq!(progress_calls[1], (2, 3));
            assert_eq!(progress_calls[2], (3, 3));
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
                piece_hashes: Arc::new(vec![]),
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
            assert!((0.0..=100.0).contains(&percent));
        }
    }

    /// Coverage for the multi-file / binary-search offset-table path that the
    /// single-file tests above never exercise.
    mod multi_file {
        use super::*;

        /// Build multi-file metadata over deterministic data plus the concat
        /// bytes, and write each file to `base/<name>/<file>` (the layout
        /// `resolve_file_path` uses for multi-file torrents).
        fn build(
            base: &Path,
            piece_length: u64,
            files: &[(&str, u64)],
            priorities: &[FilePriority],
        ) -> TorrentMetadata {
            let total: u64 = files.iter().map(|(_, s)| *s).sum();
            let full: Vec<u8> = (0..total).map(|i| (i % 251) as u8).collect();
            let num_pieces = total.div_ceil(piece_length) as usize;

            let mut piece_hashes = Vec::new();
            for p in 0..num_pieces {
                let s = p as u64 * piece_length;
                let e = ((p as u64 + 1) * piece_length).min(total);
                piece_hashes.push(<[u8; 20]>::from(Sha1::digest(&full[s as usize..e as usize])));
            }

            let name = "multi";
            let mut file_infos = Vec::new();
            let mut off = 0u64;
            for (i, (fname, size)) in files.iter().enumerate() {
                // Write the file's slice under base/name/fname.
                let dir = base.join(name);
                std::fs::create_dir_all(&dir).unwrap();
                std::fs::write(dir.join(fname), &full[off as usize..(off + size) as usize]).unwrap();
                file_infos.push(FileInfo {
                    path: PathBuf::from(fname),
                    size: *size,
                    start_piece: (off / piece_length) as usize,
                    end_piece: (off + size).saturating_sub(1).max(off) as usize / piece_length as usize,
                    start_offset: off % piece_length,
                    priority: priorities.get(i).copied().unwrap_or(FilePriority::Normal),
                });
                off += size;
            }

            TorrentMetadata {
                info_hash: "multitest".to_string(),
                name: name.to_string(),
                total_size: total,
                piece_length,
                num_pieces,
                piece_hashes: Arc::new(piece_hashes),
                files: file_infos,
                is_single_file: false,
                announce: None,
                announce_list: vec![],
                comment: None,
                created_by: None,
                creation_date: None,
                is_private: false,
            }
        }

        #[test]
        fn boundary_spanning_piece_verifies() {
            // piece_length 100, two 60-byte files → piece 0 spans both files.
            let dir = TempDir::new().unwrap();
            let meta = build(dir.path(), 100, &[("a.bin", 60), ("b.bin", 60)], &[]);
            let v = HashVerifier::new(&meta, dir.path());
            assert_eq!(v.verify_piece(0), PieceVerification::Valid, "cross-file piece");
            assert_eq!(v.verify_piece(1), PieceVerification::Valid, "tail piece");
        }

        #[test]
        fn piece_aligned_to_file_boundary_verifies() {
            // Three 100-byte files, piece_length 100 → each piece starts
            // exactly on a file boundary (the binary_search `Ok(i)` arm).
            let dir = TempDir::new().unwrap();
            let meta = build(dir.path(), 100, &[("a", 100), ("b", 100), ("c", 100)], &[]);
            let v = HashVerifier::new(&meta, dir.path());
            for i in 0..3 {
                assert_eq!(v.verify_piece(i), PieceVerification::Valid, "piece {i}");
            }
        }

        #[test]
        fn piece_overlapping_skipped_file_is_incomplete() {
            // Second file is Skip and never written; a piece overlapping it
            // must report Incomplete, not ReadError.
            let dir = TempDir::new().unwrap();
            let meta = build(
                dir.path(), 100,
                &[("a", 100), ("skipme", 100)],
                &[FilePriority::Normal, FilePriority::Skip],
            );
            // Remove the skipped file so a read would fail if attempted.
            let _ = std::fs::remove_file(dir.path().join("multi").join("skipme"));
            let v = HashVerifier::new(&meta, dir.path());
            assert_eq!(v.verify_piece(0), PieceVerification::Valid);
            assert_eq!(v.verify_piece(1), PieceVerification::Incomplete);
        }

        #[test]
        fn piece_past_end_does_not_panic() {
            // Declare one extra hash beyond what the data covers; verifying it
            // must return an error (ReadError), never panic or over-allocate.
            let dir = TempDir::new().unwrap();
            let mut meta = build(dir.path(), 100, &[("a", 100)], &[]);
            let mut hashes = (*meta.piece_hashes).clone();
            hashes.push([0u8; 20]);
            meta.piece_hashes = Arc::new(hashes);
            meta.num_pieces += 1;
            let v = HashVerifier::new(&meta, dir.path());
            assert_eq!(v.verify_piece(0), PieceVerification::Valid);
            assert_eq!(v.verify_piece(1), PieceVerification::ReadError);
        }
    }
}
