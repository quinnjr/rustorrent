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

    /// Load all persisted torrent states
    pub fn load_torrent_states(&self) -> Result<Vec<TorrentState>> {
        let read_txn = self.db.begin_read()?;
        let table = read_txn.open_table(TORRENT_TABLE)?;

        let mut states = Vec::new();
        let iter = table.iter()?;
        for entry in iter {
            let (_, value) = entry?;
            let state: TorrentState = serde_json::from_slice(value.value())
                .context("Failed to deserialize torrent state")?;
            states.push(state);
        }

        Ok(states)
    }

    /// Save a single torrent state
    pub fn save_torrent_state(&self, state: &TorrentState) -> Result<()> {
        let bytes = serde_json::to_vec(state)
            .context("Failed to serialize torrent state")?;

        let write_txn = self.db.begin_write()?;
        {
            let mut table = write_txn.open_table(TORRENT_TABLE)?;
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

    /// Save multiple torrent states in a single transaction
    pub fn save_torrent_states(&self, states: &[TorrentState]) -> Result<()> {
        let write_txn = self.db.begin_write()?;
        {
            let mut table = write_txn.open_table(TORRENT_TABLE)?;
            for state in states {
                let bytes = serde_json::to_vec(state)
                    .context("Failed to serialize torrent state")?;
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
        };

        db.save_torrent_state(&state).unwrap();

        let loaded = db.get_torrent_state("abc123").unwrap();
        assert!(loaded.is_some());

        let loaded = loaded.unwrap();
        assert_eq!(loaded.name, "Test Torrent");
        assert_eq!(loaded.downloaded, 1024);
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
}
