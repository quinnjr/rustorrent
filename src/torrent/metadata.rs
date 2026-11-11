//! Torrent metadata structures

use serde::{Deserialize, Deserializer, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Information about a single file in a torrent
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileInfo {
    /// Path relative to torrent root
    pub path: PathBuf,
    /// File size in bytes
    pub size: u64,
    /// Starting piece index
    pub start_piece: usize,
    /// Ending piece index
    pub end_piece: usize,
    /// Offset within start piece
    pub start_offset: u64,
    /// Whether this file should be downloaded
    pub priority: FilePriority,
}

/// File download priority
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum FilePriority {
    /// Don't download
    Skip,
    /// Low priority
    Low,
    #[default]
    /// Normal priority
    Normal,
    /// High priority
    High,
    /// Maximum priority
    Maximum,
}

/// Complete torrent metadata
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TorrentMetadata {
    /// Info hash (hex string)
    pub info_hash: String,
    /// Torrent name
    pub name: String,
    /// Total size of all files
    pub total_size: u64,
    /// Piece length in bytes
    pub piece_length: u64,
    /// Number of pieces
    pub num_pieces: usize,
    /// SHA1 hashes of each piece (raw 20-byte digests).
    /// Wrapped in `Arc` so cloning metadata doesn't duplicate potentially
    /// megabytes of hash data per torrent.
    #[serde(deserialize_with = "deserialize_piece_hashes")]
    pub piece_hashes: Arc<Vec<[u8; 20]>>,
    /// List of files
    pub files: Vec<FileInfo>,
    /// Whether this is a single-file torrent
    pub is_single_file: bool,
    /// Announce URL (primary tracker)
    pub announce: Option<String>,
    /// Announce list (multiple trackers)
    pub announce_list: Vec<Vec<String>>,
    /// Comment
    pub comment: Option<String>,
    /// Created by
    pub created_by: Option<String>,
    /// Creation date (unix timestamp)
    pub creation_date: Option<i64>,
    /// Private torrent flag
    pub is_private: bool,
}

/// Deserialize piece hashes from either the new `[[u8; 20], ...]` format or
/// the legacy `["hex_string", ...]` format stored in older databases.
fn deserialize_piece_hashes<'de, D>(deserializer: D) -> Result<Arc<Vec<[u8; 20]>>, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum HashEntry {
        Bytes([u8; 20]),
        Hex(String),
    }

    let entries: Vec<HashEntry> = Vec::deserialize(deserializer)?;
    let hashes: Vec<[u8; 20]> = entries
        .into_iter()
        .map(|e| match e {
            HashEntry::Bytes(b) => Ok(b),
            HashEntry::Hex(s) => {
                let bytes = hex::decode(&s).map_err(serde::de::Error::custom)?;
                bytes
                    .try_into()
                    .map_err(|_| serde::de::Error::custom("SHA1 hash must be 20 bytes"))
            }
        })
        .collect::<Result<_, _>>()?;
    Ok(Arc::new(hashes))
}

impl TorrentMetadata {
    /// True while the real metadata has not arrived yet.
    ///
    /// A magnet link starts life with only an info hash: no piece hashes, no
    /// file list, no size. Such a torrent cannot be downloaded, verified,
    /// scanned or seeded — it can only be handed to the BEP 9 metadata
    /// fetcher, which needs nothing but the info hash. Records restored from
    /// the database with a stripped/absent metadata blob look the same and
    /// are recovered the same way.
    ///
    /// This is the single definition of "metadata-less"; do not re-spell it
    /// as `num_pieces == 0 && total_size == 0` or `files.is_empty()` at call
    /// sites — those variants disagree with each other.
    pub fn needs_metadata(&self) -> bool {
        self.num_pieces == 0
    }

    /// Get all tracker URLs flattened
    pub fn all_trackers(&self) -> Vec<String> {
        let mut trackers = Vec::new();

        if let Some(ref announce) = self.announce {
            trackers.push(announce.clone());
        }

        for tier in &self.announce_list {
            for tracker in tier {
                if !trackers.contains(tracker) {
                    trackers.push(tracker.clone());
                }
            }
        }

        trackers
    }

    /// Get the expected path for a file on disk.
    ///
    /// Delegates to [`crate::download::resolve_file_path`] so that the
    /// attacker-controlled torrent `name` and per-file paths are sanitized
    /// against directory traversal, identically to the download/scan paths.
    pub fn file_path(&self, file_index: usize, base_path: &Path) -> Option<PathBuf> {
        self.files.get(file_index).map(|f| {
            crate::download::resolve_file_path(base_path, &self.name, &f.path, self.is_single_file)
        })
    }
}

/// Wrapper for torrent file with raw data
#[derive(Debug, Clone)]
pub struct TorrentFile {
    /// Parsed metadata
    pub metadata: TorrentMetadata,
    /// Raw .torrent file contents
    pub raw_data: Vec<u8>,
}

impl TorrentFile {
    pub fn new(metadata: TorrentMetadata, raw_data: Vec<u8>) -> Self {
        Self { metadata, raw_data }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create_test_metadata() -> TorrentMetadata {
        TorrentMetadata {
            info_hash: "abc123def456".to_string(),
            name: "TestTorrent".to_string(),
            total_size: 1024 * 1024, // 1 MB
            piece_length: 16384,
            num_pieces: 64,
            piece_hashes: Arc::new(
                (0..64)
                    .map(|i| {
                        let mut h = [0u8; 20];
                        h[0] = i as u8;
                        h
                    })
                    .collect(),
            ),
            files: vec![
                FileInfo {
                    path: PathBuf::from("file1.txt"),
                    size: 512 * 1024,
                    start_piece: 0,
                    end_piece: 31,
                    start_offset: 0,
                    priority: FilePriority::Normal,
                },
                FileInfo {
                    path: PathBuf::from("subdir/file2.txt"),
                    size: 512 * 1024,
                    start_piece: 32,
                    end_piece: 63,
                    start_offset: 0,
                    priority: FilePriority::Normal,
                },
            ],
            is_single_file: false,
            announce: Some("http://tracker.example.com/announce".to_string()),
            announce_list: vec![
                vec!["http://tracker1.com/announce".to_string()],
                vec![
                    "http://tracker2.com/announce".to_string(),
                    "http://tracker3.com/announce".to_string(),
                ],
            ],
            comment: Some("Test comment".to_string()),
            created_by: Some("Test Creator".to_string()),
            creation_date: Some(1609459200), // 2021-01-01
            is_private: false,
        }
    }

    mod file_priority {
        use super::*;

        #[test]
        fn test_default_priority() {
            let priority = FilePriority::default();
            assert_eq!(priority, FilePriority::Normal);
        }

        #[test]
        fn test_priority_equality() {
            assert_eq!(FilePriority::Skip, FilePriority::Skip);
            assert_eq!(FilePriority::Low, FilePriority::Low);
            assert_eq!(FilePriority::Normal, FilePriority::Normal);
            assert_eq!(FilePriority::High, FilePriority::High);
            assert_ne!(FilePriority::Skip, FilePriority::High);
        }

        #[test]
        fn test_priority_clone() {
            let priority = FilePriority::High;
            let cloned = priority;
            assert_eq!(priority, cloned);
        }

        #[test]
        fn test_maximum_priority_serde_roundtrip() {
            let json = serde_json::to_string(&FilePriority::Maximum).unwrap();
            assert_eq!(json, "\"Maximum\"");
            let back: FilePriority = serde_json::from_str(&json).unwrap();
            assert_eq!(back, FilePriority::Maximum);
        }
    }

    mod torrent_metadata {
        use super::*;

        #[test]
        fn test_all_trackers_with_announce() {
            let metadata = create_test_metadata();
            let trackers = metadata.all_trackers();

            // Should include main announce URL
            assert!(trackers.contains(&"http://tracker.example.com/announce".to_string()));
        }

        #[test]
        fn test_all_trackers_flattened() {
            let metadata = create_test_metadata();
            let trackers = metadata.all_trackers();

            // Should flatten all tiers
            assert!(trackers.contains(&"http://tracker1.com/announce".to_string()));
            assert!(trackers.contains(&"http://tracker2.com/announce".to_string()));
            assert!(trackers.contains(&"http://tracker3.com/announce".to_string()));
        }

        #[test]
        fn test_all_trackers_no_duplicates() {
            let mut metadata = create_test_metadata();
            // Add duplicate in announce_list
            metadata
                .announce_list
                .push(vec![metadata.announce.clone().unwrap()]);

            let trackers = metadata.all_trackers();
            let _unique_count = trackers.len();

            // Count should not increase for duplicates
            let announce_url = metadata.announce.as_ref().unwrap();
            let occurrences = trackers.iter().filter(|t| *t == announce_url).count();
            assert_eq!(occurrences, 1);
        }

        #[test]
        fn test_all_trackers_empty() {
            let mut metadata = create_test_metadata();
            metadata.announce = None;
            metadata.announce_list = vec![];

            let trackers = metadata.all_trackers();
            assert!(trackers.is_empty());
        }

        #[test]
        fn test_file_path_multi_file() {
            let metadata = create_test_metadata();
            let base_path = PathBuf::from("/downloads");

            let path = metadata.file_path(0, &base_path);
            assert!(path.is_some());

            // For multi-file torrents, includes torrent name
            let expected = base_path.join(&metadata.name).join("file1.txt");
            assert_eq!(path.unwrap(), expected);
        }

        #[test]
        fn test_file_path_single_file() {
            let mut metadata = create_test_metadata();
            metadata.is_single_file = true;
            metadata.files = vec![FileInfo {
                path: PathBuf::from("single.txt"),
                size: 1024,
                start_piece: 0,
                end_piece: 0,
                start_offset: 0,
                priority: FilePriority::Normal,
            }];

            let base_path = PathBuf::from("/downloads");
            let path = metadata.file_path(0, &base_path);

            // For single-file, just base + filename
            assert_eq!(path.unwrap(), base_path.join("single.txt"));
        }

        #[test]
        fn test_file_path_invalid_index() {
            let metadata = create_test_metadata();
            let base_path = PathBuf::from("/downloads");

            let path = metadata.file_path(999, &base_path);
            assert!(path.is_none());
        }
    }

    mod file_info {
        use super::*;

        #[test]
        fn test_file_info_creation() {
            let info = FileInfo {
                path: PathBuf::from("test.txt"),
                size: 1024,
                start_piece: 0,
                end_piece: 1,
                start_offset: 512,
                priority: FilePriority::High,
            };

            assert_eq!(info.size, 1024);
            assert_eq!(info.start_piece, 0);
            assert_eq!(info.end_piece, 1);
            assert_eq!(info.start_offset, 512);
            assert_eq!(info.priority, FilePriority::High);
        }

        #[test]
        fn test_file_info_clone() {
            let info = FileInfo {
                path: PathBuf::from("test.txt"),
                size: 2048,
                start_piece: 5,
                end_piece: 10,
                start_offset: 0,
                priority: FilePriority::Normal,
            };

            let cloned = info.clone();
            assert_eq!(info.path, cloned.path);
            assert_eq!(info.size, cloned.size);
            assert_eq!(info.start_piece, cloned.start_piece);
        }
    }

    mod torrent_file {
        use super::*;

        #[test]
        fn test_torrent_file_creation() {
            let metadata = create_test_metadata();
            let raw_data = vec![1, 2, 3, 4, 5];

            let torrent_file = TorrentFile::new(metadata.clone(), raw_data.clone());

            assert_eq!(torrent_file.metadata.info_hash, metadata.info_hash);
            assert_eq!(torrent_file.raw_data, raw_data);
        }
    }

    mod serialization {
        use super::*;

        #[test]
        fn test_metadata_json_roundtrip() {
            let metadata = create_test_metadata();

            let json = serde_json::to_string(&metadata).unwrap();
            let deserialized: TorrentMetadata = serde_json::from_str(&json).unwrap();

            assert_eq!(metadata.info_hash, deserialized.info_hash);
            assert_eq!(metadata.name, deserialized.name);
            assert_eq!(metadata.total_size, deserialized.total_size);
            assert_eq!(metadata.files.len(), deserialized.files.len());
        }

        #[test]
        fn test_file_priority_json_roundtrip() {
            let priorities = vec![
                FilePriority::Skip,
                FilePriority::Low,
                FilePriority::Normal,
                FilePriority::High,
            ];

            for priority in priorities {
                let json = serde_json::to_string(&priority).unwrap();
                let deserialized: FilePriority = serde_json::from_str(&json).unwrap();
                assert_eq!(priority, deserialized);
            }
        }
    }

    mod legacy_piece_hashes {
        use super::*;

        /// Build the metadata JSON with `piece_hashes` replaced by `raw`.
        fn metadata_json_with_hashes(raw: &str) -> String {
            let mut value = serde_json::to_value(create_test_metadata()).unwrap();
            value["piece_hashes"] = serde_json::from_str(raw).unwrap();
            value.to_string()
        }

        #[test]
        fn legacy_hex_string_hashes_are_accepted() {
            let json = metadata_json_with_hashes(&format!("[\"{}\"]", "00".repeat(20)));
            let parsed: TorrentMetadata = serde_json::from_str(&json).unwrap();
            assert_eq!(parsed.piece_hashes.len(), 1);
            assert_eq!(parsed.piece_hashes[0], [0u8; 20]);
        }

        #[test]
        fn non_hex_legacy_hash_is_rejected() {
            let json = metadata_json_with_hashes("[\"zzzz\"]");
            let err = serde_json::from_str::<TorrentMetadata>(&json).unwrap_err();
            assert!(
                err.to_string().to_lowercase().contains("hex")
                    || err.to_string().to_lowercase().contains("character"),
                "unexpected error: {}",
                err
            );
        }

        #[test]
        fn wrong_length_legacy_hash_is_rejected() {
            // Valid hex but only 2 bytes — not a SHA1 digest.
            let json = metadata_json_with_hashes("[\"aabb\"]");
            let err = serde_json::from_str::<TorrentMetadata>(&json).unwrap_err();
            assert!(
                err.to_string().contains("20 bytes"),
                "unexpected error: {}",
                err
            );
        }
    }
}
