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

        let status = if metadata.files.is_empty() {
            // Nothing to check: the torrent has no file list yet (a magnet
            // before its BEP 9 metadata arrives, or a record whose files were
            // stripped by a bulk restore). Reporting `Complete` here — as this
            // did — made every fresh magnet look 100% done on disk, which
            // flipped it straight to Seeding and starved the metadata fetcher.
            CompletionStatus::Unknown
        } else if files_total == 0 {
            // A real file list in which every file is explicitly skipped:
            // genuinely complete, because there is nothing left to fetch.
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
        // Always resolve through symlinks (`fs::metadata`, not
        // `symlink_metadata`) to determine whether the torrent's data file is
        // present and its real size. `self.options.follow_symlinks` controls
        // whether `WalkDir` descends into symlinked *directories* while
        // searching for candidate download locations (see `scan_directory`)
        // — an unrelated concern about traversal loops/escaping the search
        // root. A data file that is itself a symlink (e.g. the user relocated
        // the actual data and left a symlink in its place) is a completely
        // normal, valid setup and must resolve to its target's metadata; using
        // `symlink_metadata` here made every symlinked data file `is_file()`
        // false (lstat reports the link itself, a distinct file type), which
        // was reported as `Error("Not a regular file")`, then treated as
        // effectively missing and re-downloaded.
        let metadata = match fs::metadata(path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return FileStatus::Missing,
            Err(e) => return FileStatus::Error(e.to_string()),
        };

        // Still not a regular file even after following symlinks (e.g. it
        // resolves to a directory or a broken/dangling link) — genuinely not
        // usable as the torrent's data.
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::Arc;
    use tempfile::TempDir;

    fn single_file_metadata(size: u64) -> TorrentMetadata {
        TorrentMetadata {
            info_hash: "abc123".to_string(),
            name: "test-torrent".to_string(),
            total_size: size,
            piece_length: 16384,
            num_pieces: 1,
            piece_hashes: Arc::new(vec![[0u8; 20]]),
            files: vec![FileInfo {
                path: PathBuf::from("data.bin"),
                size,
                start_piece: 0,
                end_piece: 0,
                start_offset: 0,
                priority: FilePriority::Normal,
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

    #[cfg(unix)]
    #[test]
    fn test_symlinked_data_file_is_present_not_error() {
        // A data file that is itself a symlink to the real file (e.g. the
        // user relocated storage and left a symlink behind) must resolve
        // through the link and be reported Present — even with
        // `follow_symlinks: false` (the default / `quick()` options used in
        // production), since that flag governs directory-traversal only.
        // Before the fix, `check_file` used `symlink_metadata` whenever
        // `follow_symlinks` was false, so `is_file()` was false for the link
        // itself and every symlinked data file came back
        // `Error("Not a regular file")` — treated as Missing and
        // re-downloaded.
        use std::os::unix::fs::symlink;

        let dir = TempDir::new().unwrap();

        let real_dir = dir.path().join("real-storage");
        fs::create_dir_all(&real_dir).unwrap();
        let content = b"this is the torrent's actual data";
        let real_file = real_dir.join("actual-data.bin");
        fs::File::create(&real_file)
            .unwrap()
            .write_all(content)
            .unwrap();

        let base_path = dir.path().join("downloads");
        fs::create_dir_all(&base_path).unwrap();
        symlink(&real_file, base_path.join("data.bin")).unwrap();

        let metadata = single_file_metadata(content.len() as u64);
        let checker = FileChecker::with_default_options();
        assert!(!checker.options.follow_symlinks, "test assumes the default (non-following) option");

        let result = checker.scan(&metadata, &base_path);

        let (_, status) = &result.file_statuses[0];
        assert!(
            matches!(status, FileStatus::Present),
            "expected Present for a symlinked data file, got {:?}",
            status
        );
        assert!(
            matches!(
                result.status,
                CompletionStatus::PresentUnverified | CompletionStatus::Complete
            ),
            "expected the torrent to be considered present, got {:?}",
            result.status
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_dangling_symlink_is_missing() {
        // A symlink whose target doesn't exist must still resolve to Missing
        // (not, say, panic or report Present via stale link metadata).
        use std::os::unix::fs::symlink;

        let dir = TempDir::new().unwrap();
        let base_path = dir.path().join("downloads");
        fs::create_dir_all(&base_path).unwrap();
        symlink(dir.path().join("nonexistent-target"), base_path.join("data.bin")).unwrap();

        let metadata = single_file_metadata(10);
        let checker = FileChecker::with_default_options();
        let result = checker.scan(&metadata, &base_path);

        let (_, status) = &result.file_statuses[0];
        assert!(matches!(status, FileStatus::Missing), "expected Missing, got {:?}", status);
    }

    #[test]
    fn test_no_file_list_scans_as_unknown_not_complete() {
        // A magnet before BEP 9 metadata (and a bulk-restored record whose
        // files were stripped) has an empty file list. Reporting `Complete`
        // for that — "nothing to check" read as "everything is here" — is
        // what made every fresh magnet flip to Seeding at 100% and starve
        // the metadata fetcher.
        let dir = TempDir::new().unwrap();
        let mut metadata = single_file_metadata(100);
        metadata.files.clear();
        metadata.num_pieces = 0;
        metadata.total_size = 0;

        let result = FileChecker::with_default_options().scan(&metadata, dir.path());
        assert!(matches!(result.status, CompletionStatus::Unknown), "got {:?}", result.status);
        assert!(!result.should_skip_download(), "an unknown torrent must not skip downloading");
    }

    #[test]
    fn test_all_files_skipped_is_still_complete() {
        // The sibling case must keep its old verdict: a real file list in
        // which the user skipped everything genuinely has nothing left to
        // fetch.
        let dir = TempDir::new().unwrap();
        let mut metadata = single_file_metadata(100);
        metadata.files[0].priority = FilePriority::Skip;

        let result = FileChecker::with_default_options().scan(&metadata, dir.path());
        assert_eq!(result.status, CompletionStatus::Complete);
        assert!(result.should_skip_download());
    }
}
