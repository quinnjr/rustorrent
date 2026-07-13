//! File presence and size checker

use std::path::{Path, PathBuf};
use std::fs;
use walkdir::WalkDir;

use crate::torrent::{TorrentMetadata, FileInfo, FilePriority};
use super::{CompletionStatus, ScanOptions};

/// Status of a single file
#[derive(Debug, Clone)]
pub enum FileStatus {
    /// File exists with correct size
    Present,
    /// File exists but size differs
    SizeMismatch { expected: u64, actual: u64 },
    /// File exists and hash verified
    Verified,
    /// File exists but hash verification failed
    HashMismatch,
    /// File does not exist
    Missing,
    /// Error checking file
    Error(String),
}

impl FileStatus {
    pub fn is_present(&self) -> bool {
        matches!(self, Self::Present | Self::Verified | Self::SizeMismatch { .. })
    }
    
    pub fn is_complete(&self) -> bool {
        matches!(self, Self::Present | Self::Verified)
    }
}

/// Result of scanning a torrent
#[derive(Debug, Clone)]
pub struct ScanResult {
    /// Info hash of scanned torrent
    pub info_hash: String,
    /// Overall status
    pub status: CompletionStatus,
    /// Individual file statuses
    pub file_statuses: Vec<(PathBuf, FileStatus)>,
    /// Total bytes present on disk
    pub bytes_present: u64,
    /// Total bytes expected
    pub bytes_total: u64,
    /// Time taken to scan (ms)
    pub scan_time_ms: u64,
}

impl ScanResult {
    /// Get completion percentage
    pub fn completion_percent(&self) -> f64 {
        if self.bytes_total == 0 {
            return 0.0;
        }
        self.bytes_present as f64 / self.bytes_total as f64 * 100.0
    }
    
    /// Check if download can be skipped
    pub fn should_skip_download(&self) -> bool {
        matches!(self.status, CompletionStatus::Complete | CompletionStatus::PresentUnverified)
    }
}

/// File checker for torrent completion detection
pub struct FileChecker {
    options: ScanOptions,
}

impl FileChecker {
    pub fn new(options: ScanOptions) -> Self {
        Self { options }
    }
    
    pub fn with_default_options() -> Self {
        Self::new(ScanOptions::default())
    }
    
    /// Scan a torrent's files at the given base path.
    ///
    /// Files with `priority == Skip` are excluded from the completion
    /// calculation — a torrent is "complete" when all non-skipped files
    /// are present with correct sizes.
    pub fn scan(&self, metadata: &TorrentMetadata, base_path: &Path) -> ScanResult {
        let start = std::time::Instant::now();

        let mut file_statuses = Vec::new();
        let mut bytes_present: u64 = 0;
        let mut bytes_total: u64 = 0;
        let mut files_present = 0;
        let mut files_total = 0;

        for file_info in &metadata.files {
            let file_path = crate::download::resolve_file_path(
                base_path, &metadata.name, &file_info.path, metadata.is_single_file,
            );

            let status = self.check_file(&file_path, file_info);

            // Always record the status, but only count non-skipped files
            // towards completion.
            if file_info.priority != FilePriority::Skip {
                files_total += 1;
                bytes_total += file_info.size;
                if status.is_present() {
                    files_present += 1;
                    if status.is_complete() {
                        bytes_present += file_info.size;
                    } else if let FileStatus::SizeMismatch { actual, expected } = &status {
                        // Count at most the expected size — otherwise an
                        // oversized file could paper over an undersized one and
                        // push `bytes_present >= bytes_total` to a false
                        // "complete".
                        bytes_present += (*actual).min(*expected);
                    }
                }
            }

            file_statuses.push((file_path, status));
        }

        let status = if files_total == 0 {
            // All files skipped or no files — treat as complete.
            CompletionStatus::Complete
        } else if files_present == 0 {
            CompletionStatus::Missing
        } else if files_present == files_total && bytes_present >= bytes_total {
            if self.options.verify_hashes {
                CompletionStatus::Complete
            } else {
                CompletionStatus::PresentUnverified
            }
        } else {
            CompletionStatus::Partial {
                present: files_present,
                total: files_total,
                bytes_present,
                bytes_total,
            }
        };

        ScanResult {
            info_hash: metadata.info_hash.clone(),
            status,
            file_statuses,
            bytes_present,
            bytes_total,
            scan_time_ms: start.elapsed().as_millis() as u64,
        }
    }
    
    /// Check a single file
    fn check_file(&self, path: &Path, file_info: &FileInfo) -> FileStatus {
        // Fetch metadata with a single syscall (avoids an exists()+metadata()
        // TOCTOU). When symlinks are not to be followed, use lstat so a
        // symlink pointing at some right-sized unrelated file isn't accepted
        // as the torrent's data.
        let metadata = if self.options.follow_symlinks {
            fs::metadata(path)
        } else {
            fs::symlink_metadata(path)
        };
        let metadata = match metadata {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return FileStatus::Missing,
            Err(e) => return FileStatus::Error(e.to_string()),
        };

        // A symlink here (only reachable when follow_symlinks is false) is not
        // the actual file.
        if !metadata.is_file() {
            return FileStatus::Error("Not a regular file".to_string());
        }

        let actual_size = metadata.len();
        let expected_size = file_info.size;
        
        // Size check
        if self.options.check_sizes && actual_size != expected_size {
            return FileStatus::SizeMismatch {
                expected: expected_size,
                actual: actual_size,
            };
        }
        
        FileStatus::Present
    }
    
    /// Search for a torrent's files in multiple locations
    pub fn search_locations(
        &self,
        metadata: &TorrentMetadata,
        locations: &[PathBuf],
    ) -> Option<(PathBuf, ScanResult)> {
        for location in locations {
            let result = self.scan(metadata, location);
            
            match &result.status {
                CompletionStatus::Complete |
                CompletionStatus::PresentUnverified => {
                    return Some((location.clone(), result));
                }
                CompletionStatus::Partial { bytes_present, bytes_total, .. } => {
                    // If mostly complete, consider it found
                    if *bytes_present as f64 / *bytes_total as f64 > 0.95 {
                        return Some((location.clone(), result));
                    }
                }
                _ => {}
            }
        }
        
        None
    }
    
    /// Scan a directory for any matching torrent files
    pub fn find_torrent_files(
        &self,
        metadata: &TorrentMetadata,
        search_root: &Path,
        max_depth: usize,
    ) -> Vec<PathBuf> {
        let mut matches = Vec::new();
        
        // Look for the torrent name as a directory or file
        let target_name = &metadata.name;
        
        for entry in WalkDir::new(search_root)
            .max_depth(max_depth)
            .follow_links(self.options.follow_symlinks)
            .into_iter()
            .filter_map(|e| e.ok())
        {
            let name = entry.file_name().to_string_lossy();
            
            // Skip hidden files if configured
            if self.options.skip_hidden && name.starts_with('.') {
                continue;
            }
            
            if name == target_name.as_str() {
                // Found a match, verify it's the right content
                let parent = entry.path().parent().unwrap_or(search_root);
                let result = self.scan(metadata, parent);
                
                if result.should_skip_download() {
                    matches.push(parent.to_path_buf());
                }
            }
        }
        
        matches
    }
}

/// Batch scanner for multiple torrents
pub struct BatchScanner {
    checker: FileChecker,
}

impl BatchScanner {
    pub fn new(options: ScanOptions) -> Self {
        Self {
            checker: FileChecker::new(options),
        }
    }
    
    /// Scan multiple torrents at a location
    pub fn scan_all(
        &self,
        torrents: &[&TorrentMetadata],
        base_path: &Path,
    ) -> Vec<ScanResult> {
        torrents
            .iter()
            .map(|t| self.checker.scan(t, base_path))
            .collect()
    }
    
    /// Scan with progress callback
    pub fn scan_with_progress<F>(
        &self,
        torrents: &[&TorrentMetadata],
        base_path: &Path,
        mut progress: F,
    ) -> Vec<ScanResult>
    where
        F: FnMut(usize, usize, &str),
    {
        let total = torrents.len();
        let mut results = Vec::with_capacity(total);
        
        for (i, torrent) in torrents.iter().enumerate() {
            progress(i, total, &torrent.name);
            results.push(self.checker.scan(torrent, base_path));
        }
        
        results
    }
}
