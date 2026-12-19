//! File completion scanner module
//! Scans directories to detect already-downloaded torrent files

mod file_checker;
pub mod hash_verifier;

pub use file_checker::{FileChecker, ScanResult};
pub use hash_verifier::HashVerifier;
use serde::{Deserialize, Serialize};

/// Overall completion status for a torrent
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CompletionStatus {
    /// All files present and verified
    Complete,
    /// All files present, not verified
    PresentUnverified,
    /// Some files present
    Partial {
        present: usize,
        total: usize,
        bytes_present: u64,
        bytes_total: u64,
    },
    /// No files present
    Missing,
    /// Nothing could be checked because the torrent has no file list yet —
    /// a magnet waiting on BEP 9 metadata, or a record whose file list was
    /// stripped during a bulk restore. Distinct from `Complete`: "nothing to
    /// check" is not "everything is here".
    Unknown,
    /// Error during scan
    Error(String),
}

impl std::fmt::Display for CompletionStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Complete => write!(f, "Complete"),
            Self::PresentUnverified => write!(f, "Present (unverified)"),
            Self::Partial { present, total, bytes_present, bytes_total } => {
                let percent = if *bytes_total > 0 {
                    (*bytes_present as f64 / *bytes_total as f64 * 100.0) as u32
                } else {
                    0
                };
                write!(f, "Partial ({}/{} files, {}%)", present, total, percent)
            }
            Self::Missing => write!(f, "Missing"),
            Self::Unknown => write!(f, "Unknown (no file list)"),
            Self::Error(msg) => write!(f, "Error: {}", msg),
        }
    }
}

/// Options for scanning
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanOptions {
    /// Verify file hashes (slower but more accurate)
    pub verify_hashes: bool,
    /// Check file sizes only (fast)
    pub check_sizes: bool,
    /// Maximum files to verify hashes for
    pub max_hash_verify: Option<usize>,
    /// Skip hidden files/directories
    pub skip_hidden: bool,
    /// Follow symbolic links
    pub follow_symlinks: bool,
}

impl Default for ScanOptions {
    fn default() -> Self {
        Self {
            verify_hashes: false,
            check_sizes: true,
            max_hash_verify: Some(10),
            skip_hidden: true,
            follow_symlinks: false,
        }
    }
}

impl ScanOptions {
    /// Quick scan (size check only)
    pub fn quick() -> Self {
        Self {
            verify_hashes: false,
            check_sizes: true,
            max_hash_verify: None,
            skip_hidden: true,
            follow_symlinks: false,
        }
    }
    
    /// Full verification scan
    pub fn full() -> Self {
        Self {
            verify_hashes: true,
            check_sizes: true,
            max_hash_verify: None,
            skip_hidden: false,
            follow_symlinks: true,
        }
    }
}
