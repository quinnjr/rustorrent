//! qBittorrent SQLite database parser

use std::path::{Path, PathBuf};
use anyhow::{Context, Result, bail};
use rusqlite::Connection;
use rusqlite::types::ValueRef;
use walkdir::WalkDir;

use super::{QBTorrent, ImportResult, FastResumeParser};

/// qBittorrent database handler
pub struct QBittorrentDatabase {
    /// Path to qBittorrent config directory
    config_path: PathBuf,
}

impl QBittorrentDatabase {
    /// Create new database handler with config path
    pub fn new(config_path: impl Into<PathBuf>) -> Self {
        Self {
            config_path: config_path.into(),
        }
    }
    
    /// Find default qBittorrent config path for the current platform
    pub fn default_config_path() -> Option<PathBuf> {
        #[cfg(target_os = "linux")]
        {
            let home = std::env::var("HOME").ok()?;
            let path = PathBuf::from(home).join(".local/share/qBittorrent");
            if path.exists() {
                return Some(path);
            }
            // Also check XDG_DATA_HOME
            if let Ok(data_home) = std::env::var("XDG_DATA_HOME") {
                let path = PathBuf::from(data_home).join("qBittorrent");
                if path.exists() {
                    return Some(path);
                }
            }
        }
        
        #[cfg(target_os = "macos")]
        {
            let home = std::env::var("HOME").ok()?;
            let path = PathBuf::from(home).join("Library/Application Support/qBittorrent");
            if path.exists() {
                return Some(path);
            }
        }
        
        #[cfg(target_os = "windows")]
        {
            if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
                let path = PathBuf::from(local_app_data).join("qBittorrent");
                if path.exists() {
                    return Some(path);
                }
            }
        }
        
        None
    }
    
    /// Get path to BT_backup folder
    pub fn bt_backup_path(&self) -> PathBuf {
        self.config_path.join("BT_backup")
    }
    
    /// Import all torrents from qBittorrent
    pub fn import_all(&self) -> Result<ImportResult> {
        let mut result = ImportResult::new(self.config_path.clone());
        
        let bt_backup = self.bt_backup_path();
        if !bt_backup.exists() {
            bail!("BT_backup directory not found: {}", bt_backup.display());
        }
        
        // Find all .fastresume files
        for entry in WalkDir::new(&bt_backup)
            .max_depth(1)
            .into_iter()
            .filter_map(|e| e.ok())
        {
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "fastresume") {
                match self.parse_fastresume(path) {
                    Ok(torrent) => result.torrents.push(torrent),
                    Err(e) => result.add_error(format!(
                        "Failed to parse {}: {}", 
                        path.display(), 
                        e
                    )),
                }
            }
        }
        
        // Also try to read from SQLite database if it exists
        let db_path = self.config_path.join("torrents.db");
        if db_path.exists() {
            if let Err(e) = self.import_from_sqlite(&db_path, &mut result) {
                result.add_error(format!("SQLite import error: {}", e));
            }
        }
        
        Ok(result)
    }
    
    /// Parse a single .fastresume file
    fn parse_fastresume(&self, path: &Path) -> Result<QBTorrent> {
        FastResumeParser::parse(path)
    }
    
    /// Import from SQLite database (qBittorrent 4.4+).
    ///
    /// qBittorrent's `torrents.db` schema has changed across versions — the
    /// save path moved from `save_path` to `target_save_path`, and the info
    /// hash is a `torrent_id` blob rather than the integer `id`. Instead of
    /// hardcoding one layout (which silently fails with "no such column" on
    /// any other version), introspect the table and read whatever columns
    /// this database actually exposes.
    fn import_from_sqlite(&self, db_path: &Path, result: &mut ImportResult) -> Result<()> {
        let conn = Connection::open(db_path)
            .context("Failed to open qBittorrent database")?;
        read_torrents_from_conn(&conn, result)
    }

    /// Find .torrent file for an info hash
    pub fn find_torrent_file(&self, info_hash: &str) -> Option<PathBuf> {
        let bt_backup = self.bt_backup_path();
        let torrent_path = bt_backup.join(format!("{}.torrent", info_hash));

        if torrent_path.exists() {
            Some(torrent_path)
        } else {
            // Also check lowercase
            let torrent_path = bt_backup.join(format!("{}.torrent", info_hash.to_lowercase()));
            if torrent_path.exists() {
                Some(torrent_path)
            } else {
                None
            }
        }
    }
}

/// Read torrents from an open qBittorrent SQLite connection, introspecting the
/// schema. Split out from [`QBittorrentDatabase::import_from_sqlite`] so it can
/// be tested against an in-memory database.
fn read_torrents_from_conn(conn: &Connection, result: &mut ImportResult) -> Result<()> {
        let columns: std::collections::HashSet<String> = {
            let mut stmt = conn.prepare("PRAGMA table_info(torrents)")?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
            rows.flatten().collect()
        };

        // Identify the info-hash column. Without it we can't key torrents, so
        // there's nothing useful to import from SQLite (the fastresume walk
        // already covered everything anyway).
        let hash_col = if columns.contains("torrent_id") {
            "torrent_id"
        } else if columns.contains("hash") {
            "hash"
        } else {
            result.add_error(
                "qBittorrent torrents.db has no recognizable info-hash column; \
                 relying on BT_backup .fastresume files".to_string(),
            );
            return Ok(());
        };

        let save_col = if columns.contains("target_save_path") {
            "target_save_path"
        } else if columns.contains("save_path") {
            "save_path"
        } else {
            "" // will select NULL
        };
        let name_col = if columns.contains("name") { "name" } else { "" };
        let category_col = if columns.contains("category") { "category" } else { "" };

        let select = |col: &str| if col.is_empty() { "NULL".to_string() } else { col.to_string() };
        let query = format!(
            "SELECT {}, {}, {}, {} FROM torrents",
            hash_col, select(name_col), select(category_col), select(save_col)
        );

        let mut stmt = conn.prepare(&query)?;
        let rows = stmt.query_map([], |row| {
            // The hash column may be a BLOB (raw 20 bytes) or hex TEXT.
            let hash = match row.get_ref(0)? {
                ValueRef::Blob(b) => hex::encode(b),
                ValueRef::Text(t) => String::from_utf8_lossy(t).to_string(),
                _ => String::new(),
            };
            let name: Option<String> = row.get(1)?;
            let category: Option<String> = row.get(2)?;
            let save_path: Option<String> = row.get(3)?;
            Ok((hash, name, category, save_path))
        })?;

        // Index existing (fastresume-sourced) hashes once so the dedup check
        // is O(1) per row instead of a linear scan (O(n²) overall).
        let mut seen: std::collections::HashSet<String> =
            result.torrents.iter().map(|t| t.info_hash.clone()).collect();

        for (hash, name, category, save_path) in rows.flatten() {
            if hash.is_empty() {
                continue;
            }
            // Check if we already have this torrent from fastresume
            if seen.insert(hash.clone()) {
                result.torrents.push(QBTorrent {
                    name: name.unwrap_or_else(|| hash.clone()),
                    info_hash: hash,
                    save_path: PathBuf::from(save_path.unwrap_or_default()),
                    content_path: None,
                    category: category.filter(|c| !c.is_empty()),
                    tags: Vec::new(),
                    added_on: 0,
                    completed_on: None,
                    total_size: 0,
                    downloaded: 0,
                    uploaded: 0,
                    ratio: 0.0,
                    is_complete: false,
                    torrent_file_path: None,
                    file_priorities: Vec::new(),
                    trackers: Vec::new(),
                });
            }
        }

        Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    #[test]
    fn reads_modern_schema_with_blob_hash() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE torrents (torrent_id BLOB, name TEXT, category TEXT, target_save_path TEXT);",
        ).unwrap();
        let hash_bytes: [u8; 20] = [0xAB; 20];
        conn.execute(
            "INSERT INTO torrents VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![hash_bytes.to_vec(), "My Torrent", "Movies", "/data/movies"],
        ).unwrap();

        let mut result = ImportResult::new(PathBuf::from("/x"));
        read_torrents_from_conn(&conn, &mut result).unwrap();

        assert_eq!(result.torrents.len(), 1);
        let t = &result.torrents[0];
        assert_eq!(t.info_hash, hex::encode(hash_bytes));
        assert_eq!(t.name, "My Torrent");
        assert_eq!(t.category.as_deref(), Some("Movies"));
        assert_eq!(t.save_path, PathBuf::from("/data/movies"));
    }

    #[test]
    fn reads_legacy_schema_with_text_hash() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE torrents (hash TEXT, name TEXT, category TEXT, save_path TEXT);",
        ).unwrap();
        conn.execute(
            "INSERT INTO torrents VALUES ('abcdef', 'Old', '', '/legacy')",
            [],
        ).unwrap();

        let mut result = ImportResult::new(PathBuf::from("/x"));
        read_torrents_from_conn(&conn, &mut result).unwrap();

        assert_eq!(result.torrents.len(), 1);
        assert_eq!(result.torrents[0].info_hash, "abcdef");
        // Empty category is normalized to None.
        assert_eq!(result.torrents[0].category, None);
        assert_eq!(result.torrents[0].save_path, PathBuf::from("/legacy"));
    }

    #[test]
    fn missing_hash_column_records_error_not_panic() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE torrents (name TEXT, save_path TEXT);").unwrap();

        let mut result = ImportResult::new(PathBuf::from("/x"));
        // Must not error/panic — records a note and returns Ok.
        read_torrents_from_conn(&conn, &mut result).unwrap();
        assert!(result.torrents.is_empty());
        assert!(!result.errors.is_empty());
    }

    #[test]
    fn dedups_against_existing_and_skips_empty_hash() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE torrents (hash TEXT, name TEXT, category TEXT, save_path TEXT);",
        ).unwrap();
        conn.execute("INSERT INTO torrents VALUES ('dup', 'A', '', '/a')", []).unwrap();
        conn.execute("INSERT INTO torrents VALUES ('', 'B', '', '/b')", []).unwrap();

        let mut result = ImportResult::new(PathBuf::from("/x"));
        // Pre-seed the same hash as if from fastresume.
        result.torrents.push(QBTorrent {
            info_hash: "dup".to_string(),
            name: "existing".to_string(),
            save_path: PathBuf::from("/existing"),
            content_path: None,
            category: None,
            tags: Vec::new(),
            added_on: 0,
            completed_on: None,
            total_size: 0,
            downloaded: 0,
            uploaded: 0,
            ratio: 0.0,
            is_complete: false,
            torrent_file_path: None,
            file_priorities: Vec::new(),
            trackers: Vec::new(),
        });

        read_torrents_from_conn(&conn, &mut result).unwrap();
        // 'dup' not re-added, '' skipped → still just the pre-seeded one.
        assert_eq!(result.torrents.len(), 1);
        assert_eq!(result.torrents[0].name, "existing");
    }

    #[test]
    fn import_all_bails_when_bt_backup_missing() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let db = QBittorrentDatabase::new(temp_dir.path());

        let err = db.import_all().unwrap_err();
        assert!(
            err.to_string().contains("BT_backup"),
            "error should mention BT_backup: {err}"
        );
    }

    #[test]
    fn import_all_ok_with_zero_torrents_for_empty_bt_backup() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(temp_dir.path().join("BT_backup")).unwrap();
        let db = QBittorrentDatabase::new(temp_dir.path());

        let result = db.import_all().unwrap();
        assert!(result.torrents.is_empty());
    }

    #[test]
    fn find_torrent_file_matches_case_insensitively_and_none_when_absent() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let bt_backup = temp_dir.path().join("BT_backup");
        std::fs::create_dir_all(&bt_backup).unwrap();
        std::fs::write(bt_backup.join("abcdef.torrent"), b"data").unwrap();

        let db = QBittorrentDatabase::new(temp_dir.path());

        assert_eq!(
            db.find_torrent_file("abcdef"),
            Some(bt_backup.join("abcdef.torrent"))
        );
        // Case-insensitive volumes resolve the uppercase query to the on-disk
        // file without the lowercase fallback, so assert the contract (the file
        // is found) rather than the exact spelling of the returned path.
        let found = db
            .find_torrent_file("ABCDEF")
            .expect("case-insensitive lookup finds the file");
        assert!(found.exists());
        assert_eq!(
            found.file_name().unwrap().to_string_lossy().to_lowercase(),
            "abcdef.torrent"
        );
        assert_eq!(db.find_torrent_file("nonexistent"), None);
    }
}
