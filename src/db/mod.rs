//! Embedded database layer using redb
//!
//! Stores all persistent application state: configuration, torrent states,
//! and NAS configurations. Designed for headless NAS deployment where
//! a single file database is ideal.

use std::path::Path;
use std::sync::Arc;
use anyhow::{Result, Context};
use redb::{Database, TableDefinition, ReadableTable};

use crate::config::{AppConfig, TorrentState};
use crate::torrent::TorrentMetadata;

/// Table for application configuration (key -> JSON bytes)
const CONFIG_TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new("config");

/// Table for torrent states (info_hash -> JSON bytes)
const TORRENT_TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new("torrents");

/// The main configuration key
const APP_CONFIG_KEY: &str = "app_config";

/// Application database backed by redb
pub struct AppDatabase {
    db: Database,
}

impl AppDatabase {
    /// Open or create the database at the given path
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();

        // Ensure parent directory exists
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("Failed to create database directory: {}", parent.display()))?;
        }

        let db = Database::create(path)
            .with_context(|| format!("Failed to open database: {}", path.display()))?;

        let app_db = Self { db };

        // Initialize tables
        app_db.init_tables()?;

        Ok(app_db)
    }

    /// Create tables if they don't exist
    fn init_tables(&self) -> Result<()> {
        let write_txn = self.db.begin_write()?;
        {
            let _ = write_txn.open_table(CONFIG_TABLE)?;
            let _ = write_txn.open_table(TORRENT_TABLE)?;
        }
        write_txn.commit()?;
        Ok(())
    }

    // ── Configuration ─────────────────────────────────────────────

    /// Load application configuration, or return default if not stored
    pub fn load_config(&self) -> Result<AppConfig> {
        let read_txn = self.db.begin_read()?;
        let table = read_txn.open_table(CONFIG_TABLE)?;

        match table.get(APP_CONFIG_KEY)? {
            Some(value) => {
                let bytes = value.value();
                let config: AppConfig = serde_json::from_slice(bytes)
                    .context("Failed to deserialize configuration")?;
                Ok(config)
            }
            None => Ok(AppConfig::default()),
        }
    }

    /// Save application configuration
    pub fn save_config(&self, config: &AppConfig) -> Result<()> {
        let bytes = serde_json::to_vec(config)
            .context("Failed to serialize configuration")?;

        let write_txn = self.db.begin_write()?;
        {
            let mut table = write_txn.open_table(CONFIG_TABLE)?;
            table.insert(APP_CONFIG_KEY, bytes.as_slice())?;
        }
        write_txn.commit()?;

        Ok(())
    }

    // ── Torrent States ────────────────────────────────────────────

    /// Load all persisted torrent states with minimal memory footprint.
    ///
    /// Uses lightweight "bulk" deserialization structs that tell serde to
    /// skip `piece_hashes` and `files` entirely.  The database stores
    /// piece hashes as JSON arrays of 20-element byte arrays — for 2000+
    /// torrents this can total hundreds of megabytes.  By using
    /// `#[serde(skip)]`, serde_json tokenises past those fields without
    /// allocating any Rust data structures, dramatically reducing both
    /// peak memory and CPU time.
    ///
    /// The download engine lazily reloads full metadata from the
    /// database (via [`load_torrent_state`]) for the small number of
    /// torrents that are actively downloading at any given time.
    pub fn load_torrent_states(&self) -> Result<Vec<TorrentState>> {
        let read_txn = self.db.begin_read()?;
        let table = read_txn.open_table(TORRENT_TABLE)?;

        let mut states = Vec::new();
        let iter = table.iter()?;
        for entry in iter {
            let (_, value) = entry?;
            let bulk: BulkTorrentState = serde_json::from_slice(value.value())
                .context("Failed to deserialize torrent state")?;
            states.push(bulk.into_torrent_state());
        }

        Ok(states)
    }

    /// Load a single torrent state by info hash with full metadata.
    pub fn load_torrent_state(&self, info_hash: &str) -> Result<Option<TorrentState>> {
        let read_txn = self.db.begin_read()?;
        let table = read_txn.open_table(TORRENT_TABLE)?;
        match table.get(info_hash)? {
            Some(value) => {
                let state: TorrentState = serde_json::from_slice(value.value())
                    .context("Failed to deserialize torrent state")?;
                Ok(Some(state))
            }
            None => Ok(None),
        }
    }

    /// Save a single torrent state.
    ///
    /// Bulk-restored torrents carry an empty `piece_hashes`/`files` in
    /// memory by design (see [`load_torrent_states`]).  A naive write
    /// would clobber the heavy fields that were preserved on disk —
    /// which is exactly how torrents have been progressively losing
    /// their hash data on every state change.  Merge them back from
    /// the existing record when the incoming copy is empty.
    pub fn save_torrent_state(&self, state: &TorrentState) -> Result<()> {
        let write_txn = self.db.begin_write()?;
        {
            let mut table = write_txn.open_table(TORRENT_TABLE)?;
            let existing = table.get(state.info_hash.as_str())?;
            let merged = merge_with_existing(state, existing.as_ref().map(|v| v.value()));
            let bytes = serde_json::to_vec(&merged)
                .context("Failed to serialize torrent state")?;
            drop(existing);
            table.insert(state.info_hash.as_str(), bytes.as_slice())?;
        }
        write_txn.commit()?;

        Ok(())
    }

    /// Remove a torrent state by info hash
    pub fn remove_torrent_state(&self, info_hash: &str) -> Result<()> {
        let write_txn = self.db.begin_write()?;
        {
            let mut table = write_txn.open_table(TORRENT_TABLE)?;
            table.remove(info_hash)?;
        }
        write_txn.commit()?;

        Ok(())
    }

    /// Save multiple torrent states in a single transaction.
    ///
    /// Like [`save_torrent_state`], merges `piece_hashes`/`files` from
    /// the existing record when the incoming copy has them stripped.
    pub fn save_torrent_states(&self, states: &[TorrentState]) -> Result<()> {
        let write_txn = self.db.begin_write()?;
        {
            let mut table = write_txn.open_table(TORRENT_TABLE)?;
            for state in states {
                let existing = table.get(state.info_hash.as_str())?;
                let merged = merge_with_existing(state, existing.as_ref().map(|v| v.value()));
                let bytes = serde_json::to_vec(&merged)
                    .context("Failed to serialize torrent state")?;
                drop(existing);
                table.insert(state.info_hash.as_str(), bytes.as_slice())?;
            }
        }
        write_txn.commit()?;

        Ok(())
    }

    /// Get a single torrent state by info hash
    pub fn get_torrent_state(&self, info_hash: &str) -> Result<Option<TorrentState>> {
        let read_txn = self.db.begin_read()?;
        let table = read_txn.open_table(TORRENT_TABLE)?;

        match table.get(info_hash)? {
            Some(value) => {
                let state: TorrentState = serde_json::from_slice(value.value())
                    .context("Failed to deserialize torrent state")?;
                Ok(Some(state))
            }
            None => Ok(None),
        }
    }

    /// Compact the database (reclaim space)
    pub fn compact(&mut self) -> Result<()> {
        self.db.compact()
            .context("Failed to compact database")?;
        Ok(())
    }
}

/// Create a shared database handle
pub fn open_shared(path: impl AsRef<Path>) -> Result<Arc<AppDatabase>> {
    Ok(Arc::new(AppDatabase::open(path)?))
}

/// Returns a `TorrentState` to write to the DB, restoring `piece_hashes`
/// / `files` from the existing record when the incoming copy was
/// stripped during bulk restore.
///
/// Bulk-loading at startup deliberately drops the heavy metadata
/// fields to keep memory bounded; without this merge any subsequent
/// `save_torrent_state` clobbers the persisted hashes with empty
/// vectors and the torrent permanently loses its piece hashes.
fn merge_with_existing(incoming: &TorrentState, existing_bytes: Option<&[u8]>) -> TorrentState {
    let Some(incoming_meta) = incoming.metadata.as_ref() else {
        return incoming.clone();
    };
    let needs_piece_hashes = incoming_meta.piece_hashes.is_empty();
    let needs_files = incoming_meta.files.is_empty();
    if !needs_piece_hashes && !needs_files {
        return incoming.clone();
    }
    let Some(bytes) = existing_bytes else {
        return incoming.clone();
    };
    let Ok(existing) = serde_json::from_slice::<TorrentState>(bytes) else {
        return incoming.clone();
    };
    let Some(existing_meta) = existing.metadata else {
        return incoming.clone();
    };

    let mut merged = incoming.clone();
    if let Some(meta) = merged.metadata.as_mut() {
        if needs_piece_hashes && !existing_meta.piece_hashes.is_empty() {
            meta.piece_hashes = existing_meta.piece_hashes;
        }
        if needs_files && !existing_meta.files.is_empty() {
            meta.files = existing_meta.files;
            meta.is_single_file = existing_meta.is_single_file;
        }
    }
    merged
}

// ── Lightweight bulk-loading structs ───────────────────────────────
//
// These mirror `TorrentMetadata` and `TorrentState` but use
// `#[serde(skip)]` on the heavyweight fields (`piece_hashes`,
// `files`).  When serde_json encounters those keys in the JSON it
// tokenises past them with `IgnoredAny` — no `Vec` allocation, no
// per-element parsing.  This turns a multi-minute, multi-GiB
// deserialisation into a seconds-long, low-memory scan.

#[derive(serde::Deserialize)]
struct BulkTorrentMetadata {
    #[serde(default)]
    pub info_hash: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub total_size: u64,
    #[serde(default)]
    pub piece_length: u64,
    #[serde(default)]
    pub num_pieces: usize,
    #[serde(default)]
    pub is_single_file: bool,
    #[serde(default)]
    pub announce: Option<String>,
    #[serde(default)]
    pub announce_list: Vec<Vec<String>>,
    #[serde(default)]
    pub comment: Option<String>,
    #[serde(default)]
    pub created_by: Option<String>,
    #[serde(default)]
    pub creation_date: Option<i64>,
    #[serde(default)]
    pub is_private: bool,
}

impl BulkTorrentMetadata {
    fn into_metadata(self) -> TorrentMetadata {
        TorrentMetadata {
            info_hash: self.info_hash,
            name: self.name,
            total_size: self.total_size,
            piece_length: self.piece_length,
            num_pieces: self.num_pieces,
            piece_hashes: Arc::new(Vec::new()),
            files: Vec::new(),
            is_single_file: self.is_single_file,
            announce: self.announce,
            announce_list: self.announce_list,
            comment: self.comment,
            created_by: self.created_by,
            creation_date: self.creation_date,
            is_private: self.is_private,
        }
    }
}

#[derive(serde::Deserialize)]
struct BulkTorrentState {
    pub info_hash: String,
    pub name: String,
    pub save_path: std::path::PathBuf,
    #[serde(default)]
    pub torrent_file: Option<std::path::PathBuf>,
    pub added_at: i64,
    pub completed: bool,
    pub downloaded: u64,
    pub uploaded: u64,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub metadata: Option<BulkTorrentMetadata>,
    #[serde(default)]
    pub trackers: Vec<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub progress: Option<f64>,
    #[serde(default)]
    pub completed_at: Option<i64>,
}

impl BulkTorrentState {
    fn into_torrent_state(self) -> TorrentState {
        TorrentState {
            info_hash: self.info_hash,
            name: self.name,
            save_path: self.save_path,
            torrent_file: self.torrent_file,
            added_at: self.added_at,
            completed: self.completed,
            downloaded: self.downloaded,
            uploaded: self.uploaded,
            category: self.category,
            tags: self.tags,
            metadata: self.metadata.map(BulkTorrentMetadata::into_metadata),
            trackers: self.trackers,
            status: self.status,
            progress: self.progress,
            completed_at: self.completed_at,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;
    use std::path::PathBuf;

    fn create_test_db() -> (TempDir, AppDatabase) {
        let temp_dir = TempDir::new().unwrap();
        let db_path = temp_dir.path().join("test.redb");
        let db = AppDatabase::open(&db_path).unwrap();
        (temp_dir, db)
    }

    #[test]
    fn test_open_creates_database() {
        let temp_dir = TempDir::new().unwrap();
        let db_path = temp_dir.path().join("new.redb");
        assert!(!db_path.exists());

        let _db = AppDatabase::open(&db_path).unwrap();
        assert!(db_path.exists());
    }

    #[test]
    fn test_open_creates_parent_dirs() {
        let temp_dir = TempDir::new().unwrap();
        let db_path = temp_dir.path().join("nested/dir/test.redb");

        let _db = AppDatabase::open(&db_path).unwrap();
        assert!(db_path.exists());
    }

    #[test]
    fn test_default_config_on_empty_db() {
        let (_dir, db) = create_test_db();
        let config = db.load_config().unwrap();
        assert_eq!(config.web_port, 8080);
        assert_eq!(config.bind_address, "0.0.0.0");
    }

    #[test]
    fn test_config_roundtrip() {
        let (_dir, db) = create_test_db();

        let mut config = AppConfig::default();
        config.web_port = 9090;
        config.auto_start = false;

        db.save_config(&config).unwrap();

        let loaded = db.load_config().unwrap();
        assert_eq!(loaded.web_port, 9090);
        assert!(!loaded.auto_start);
    }

    #[test]
    fn test_torrent_state_save_and_load() {
        let (_dir, db) = create_test_db();

        let state = TorrentState {
            info_hash: "abc123".to_string(),
            name: "Test Torrent".to_string(),
            save_path: PathBuf::from("/downloads"),
            torrent_file: None,
            added_at: 1609459200,
            completed: false,
            downloaded: 1024,
            uploaded: 512,
            category: Some("Movies".to_string()),
            tags: vec!["HD".to_string()],
            metadata: None,
            trackers: vec![],
            status: None,
            progress: None,
            completed_at: None,
        };

        db.save_torrent_state(&state).unwrap();

        let loaded = db.get_torrent_state("abc123").unwrap();
        assert!(loaded.is_some());

        let loaded = loaded.unwrap();
        assert_eq!(loaded.name, "Test Torrent");
        assert_eq!(loaded.downloaded, 1024);
    }

    #[test]
    fn test_torrent_state_preserves_completed_at_across_roundtrip() {
        // Regression test for the bug where TorrentState had no completed_at
        // field, causing the field to be reset to Utc::now() on every restart
        // in restore_torrent (manager.rs).  Both the single-record getter and
        // the bulk-load path must round-trip the timestamp.
        let (_dir, db) = create_test_db();

        let state = TorrentState {
            info_hash: "deadbeef".to_string(),
            name: "Persisted Seeder".to_string(),
            save_path: PathBuf::from("/downloads/Movies"),
            torrent_file: None,
            added_at: 1_700_000_000,
            completed: true,
            downloaded: 4096,
            uploaded: 2048,
            category: Some("Movies".to_string()),
            tags: vec![],
            metadata: None,
            trackers: vec![],
            status: Some("Seeding".to_string()),
            progress: Some(1.0),
            completed_at: Some(1_700_500_000),
        };

        db.save_torrent_state(&state).unwrap();

        let single = db.get_torrent_state("deadbeef").unwrap().unwrap();
        assert_eq!(single.completed_at, Some(1_700_500_000));

        let bulk = db.load_torrent_states().unwrap();
        assert_eq!(bulk.len(), 1);
        assert_eq!(bulk[0].completed_at, Some(1_700_500_000));
    }

    #[test]
    fn test_torrent_state_list_all() {
        let (_dir, db) = create_test_db();

        for i in 0..5 {
            let state = TorrentState {
                info_hash: format!("hash_{}", i),
                name: format!("Torrent {}", i),
                save_path: PathBuf::from("/downloads"),
                torrent_file: None,
                added_at: 0,
                completed: false,
                downloaded: 0,
                uploaded: 0,
                category: None,
                tags: vec![],
                metadata: None,
                trackers: vec![],
                status: None,
                progress: None,
                completed_at: None,
            };
            db.save_torrent_state(&state).unwrap();
        }

        let states = db.load_torrent_states().unwrap();
        assert_eq!(states.len(), 5);
    }

    #[test]
    fn test_torrent_state_remove() {
        let (_dir, db) = create_test_db();

        let state = TorrentState {
            info_hash: "to_remove".to_string(),
            name: "Remove Me".to_string(),
            save_path: PathBuf::from("/downloads"),
            torrent_file: None,
            added_at: 0,
            completed: false,
            downloaded: 0,
            uploaded: 0,
            category: None,
            tags: vec![],
            metadata: None,
            trackers: vec![],
            status: None,
            progress: None,
            completed_at: None,
        };

        db.save_torrent_state(&state).unwrap();
        assert!(db.get_torrent_state("to_remove").unwrap().is_some());

        db.remove_torrent_state("to_remove").unwrap();
        assert!(db.get_torrent_state("to_remove").unwrap().is_none());
    }

    #[test]
    fn test_batch_save_torrent_states() {
        let (_dir, db) = create_test_db();

        let states: Vec<TorrentState> = (0..10)
            .map(|i| TorrentState {
                info_hash: format!("batch_{}", i),
                name: format!("Batch Torrent {}", i),
                save_path: PathBuf::from("/downloads"),
                torrent_file: None,
                added_at: 0,
                completed: false,
                downloaded: 0,
                uploaded: 0,
                category: None,
                tags: vec![],
                metadata: None,
                trackers: vec![],
                status: None,
                progress: None,
                completed_at: None,
            })
            .collect();

        db.save_torrent_states(&states).unwrap();

        let loaded = db.load_torrent_states().unwrap();
        assert_eq!(loaded.len(), 10);
    }

    #[test]
    fn test_get_nonexistent_torrent() {
        let (_dir, db) = create_test_db();
        let result = db.get_torrent_state("nonexistent").unwrap();
        assert!(result.is_none());
    }

    /// Regression: persisting a bulk-restored state (with stripped
    /// piece_hashes/files) must not clobber the heavy fields that
    /// were preserved on disk.  Without merge-on-write, every
    /// state-changing route call permanently destroyed the torrent's
    /// piece hashes.
    #[test]
    fn test_save_preserves_existing_metadata_when_incoming_is_stripped() {
        use crate::torrent::{TorrentMetadata, FileInfo, FilePriority};
        let (_dir, db) = create_test_db();

        let full_meta = TorrentMetadata {
            info_hash: "deadbeef".into(),
            name: "Big Torrent".into(),
            total_size: 8192,
            piece_length: 4096,
            num_pieces: 2,
            piece_hashes: Arc::new(vec![[1u8; 20], [2u8; 20]]),
            files: vec![FileInfo {
                path: PathBuf::from("video.mkv"),
                size: 8192,
                start_piece: 0,
                end_piece: 1,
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
        };

        let initial = TorrentState {
            info_hash: "deadbeef".into(),
            name: "Big Torrent".into(),
            save_path: PathBuf::from("/downloads"),
            torrent_file: None,
            added_at: 0,
            completed: true,
            downloaded: 8192,
            uploaded: 0,
            category: None,
            tags: vec![],
            metadata: Some(full_meta.clone()),
            trackers: vec![],
            status: Some("Seeding".into()),
            progress: Some(1.0),
            completed_at: Some(1_700_500_000),
        };
        db.save_torrent_state(&initial).unwrap();

        // Simulate the bulk-load + persist round-trip: in-memory copy
        // has piece_hashes and files stripped, but num_pieces and other
        // lightweight fields preserved.
        let stripped_meta = TorrentMetadata {
            piece_hashes: Arc::new(Vec::new()),
            files: Vec::new(),
            ..full_meta
        };
        let stripped = TorrentState {
            metadata: Some(stripped_meta),
            uploaded: 1024,
            ..initial.clone()
        };
        db.save_torrent_state(&stripped).unwrap();

        let loaded = db.get_torrent_state("deadbeef").unwrap().unwrap();
        let meta = loaded.metadata.expect("metadata round-tripped");
        assert_eq!(meta.piece_hashes.len(), 2, "piece_hashes preserved");
        assert_eq!(meta.piece_hashes[0], [1u8; 20]);
        assert_eq!(meta.files.len(), 1, "files preserved");
        assert_eq!(meta.files[0].path, PathBuf::from("video.mkv"));
        assert_eq!(loaded.uploaded, 1024, "lightweight fields still update");
    }

    #[test]
    fn test_save_overwrites_metadata_when_incoming_has_full_data() {
        use crate::torrent::{TorrentMetadata, FileInfo, FilePriority};
        let (_dir, db) = create_test_db();

        let v1 = TorrentMetadata {
            info_hash: "abcd".into(),
            name: "v1".into(),
            total_size: 4096,
            piece_length: 4096,
            num_pieces: 1,
            piece_hashes: Arc::new(vec![[0xaa; 20]]),
            files: vec![FileInfo {
                path: PathBuf::from("a.bin"),
                size: 4096,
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
        };
        let v2 = TorrentMetadata {
            piece_hashes: Arc::new(vec![[0xbb; 20]]),
            files: vec![FileInfo {
                path: PathBuf::from("b.bin"),
                size: 4096,
                start_piece: 0,
                end_piece: 0,
                start_offset: 0,
                priority: FilePriority::Normal,
            }],
            name: "v2".into(),
            ..v1.clone()
        };

        let state = |meta: TorrentMetadata| TorrentState {
            info_hash: "abcd".into(),
            name: meta.name.clone(),
            save_path: PathBuf::from("/d"),
            torrent_file: None,
            added_at: 0,
            completed: false,
            downloaded: 0,
            uploaded: 0,
            category: None,
            tags: vec![],
            metadata: Some(meta),
            trackers: vec![],
            status: None,
            progress: None,
            completed_at: None,
        };

        db.save_torrent_state(&state(v1)).unwrap();
        db.save_torrent_state(&state(v2)).unwrap();

        let loaded = db.get_torrent_state("abcd").unwrap().unwrap();
        let meta = loaded.metadata.unwrap();
        assert_eq!(meta.piece_hashes[0], [0xbb; 20], "non-empty incoming wins");
        assert_eq!(meta.files[0].path, PathBuf::from("b.bin"));
    }
}
