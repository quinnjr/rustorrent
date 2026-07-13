//! Persistent state for tracking already-seen RSS items.
//!
//! Stores item IDs (GUIDs / links) that have been successfully submitted
//! to avoid re-downloading on every poll cycle.  The state is a simple
//! JSON file at `~/.local/share/rustorrent-rss/seen.json`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// A single seen-item record.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SeenItem {
    /// The unique identifier (GUID or link)
    pub id: String,
    /// Item title for human readability
    pub title: String,
    /// Feed label it came from
    pub feed: String,
    /// Category it was assigned to
    pub category: String,
    /// When it was seen
    pub seen_at: DateTime<Utc>,
}

/// Persistent set of seen RSS items.
#[derive(Debug)]
pub struct SeenState {
    path: PathBuf,
    items: Vec<SeenItem>,
    ids: HashSet<String>,
}

impl SeenState {
    /// Load from disk, or start fresh if the file doesn't exist.
    ///
    /// A corrupt or unparseable state file (e.g. truncated by a crash during
    /// a previous save) is logged and treated as empty rather than aborting
    /// the whole service — otherwise a single bad write would brick RSS
    /// scanning until the file is manually deleted.
    pub fn load(path: &Path) -> Result<Self> {
        let items = if path.exists() {
            let data = std::fs::read_to_string(path)
                .with_context(|| format!("Failed to read state file: {}", path.display()))?;
            match serde_json::from_str::<Vec<SeenItem>>(&data) {
                Ok(items) => items,
                Err(e) => {
                    tracing::error!(
                        "State file {} is corrupt ({}); starting with empty seen-set. \
                         Previously-seen items may be re-submitted once.",
                        path.display(), e
                    );
                    Vec::new()
                }
            }
        } else {
            Vec::new()
        };

        let ids: HashSet<String> = items.iter().map(|i| i.id.clone()).collect();

        Ok(Self {
            path: path.to_path_buf(),
            items,
            ids,
        })
    }

    /// Check if an item has already been seen.
    pub fn is_seen(&self, id: &str) -> bool {
        self.ids.contains(id)
    }

    /// Mark an item as seen and persist to disk immediately.
    ///
    /// Test-only convenience wrapper that marks the item and flushes right
    /// away. Production uses the deferred form and flushes once per cycle.
    #[cfg(test)]
    pub fn mark_seen(&mut self, item: SeenItem) -> Result<()> {
        let was_new = !self.ids.contains(&item.id);
        self.mark_seen_deferred(item);
        if was_new {
            self.flush()?;
        }
        Ok(())
    }

    /// Mark an item as seen in memory only. Call [`flush`](Self::flush) once
    /// at the end of a poll cycle to persist — avoids rewriting the whole
    /// state file once per accepted item (O(items²) I/O on a big first poll).
    pub fn mark_seen_deferred(&mut self, item: SeenItem) {
        if self.ids.insert(item.id.clone()) {
            self.items.push(item);
        }
    }

    /// Persist the current in-memory state to disk.
    pub fn flush(&self) -> Result<()> {
        self.save()
    }

    /// Number of tracked items.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Whether no items are tracked.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Prune entries older than `max_age` days.  Keeps the state file
    /// from growing unbounded over months of operation.
    pub fn prune(&mut self, max_age_days: i64) -> Result<usize> {
        let cutoff = Utc::now() - chrono::Duration::days(max_age_days);
        let before = self.items.len();

        self.items.retain(|i| i.seen_at > cutoff);
        self.ids = self.items.iter().map(|i| i.id.clone()).collect();

        let pruned = before - self.items.len();
        if pruned > 0 {
            self.save()?;
        }
        Ok(pruned)
    }

    /// Write the state to disk.
    fn save(&self) -> Result<()> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("Failed to create state directory: {}", parent.display()))?;
        }
        let json = serde_json::to_string_pretty(&self.items)
            .context("Failed to serialize seen state")?;
        // Write to a temp file and rename so a crash mid-write can never leave
        // a truncated state file (rename is atomic on the same filesystem).
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, json)
            .with_context(|| format!("Failed to write temp state file: {}", tmp.display()))?;
        std::fs::rename(&tmp, &self.path)
            .with_context(|| format!("Failed to replace state file: {}", self.path.display()))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn test_item(id: &str) -> SeenItem {
        SeenItem {
            id: id.to_string(),
            title: format!("Item {}", id),
            feed: "test-feed".to_string(),
            category: "Test".to_string(),
            seen_at: Utc::now(),
        }
    }

    #[test]
    fn test_fresh_state_is_empty() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("seen.json");
        let state = SeenState::load(&path).unwrap();
        assert!(state.is_empty());
        assert_eq!(state.len(), 0);
    }

    #[test]
    fn test_mark_seen_and_persist() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("seen.json");

        {
            let mut state = SeenState::load(&path).unwrap();
            state.mark_seen(test_item("a")).unwrap();
            state.mark_seen(test_item("b")).unwrap();
            assert_eq!(state.len(), 2);
            assert!(state.is_seen("a"));
            assert!(state.is_seen("b"));
            assert!(!state.is_seen("c"));
        }

        // Reload and verify persistence
        let state = SeenState::load(&path).unwrap();
        assert_eq!(state.len(), 2);
        assert!(state.is_seen("a"));
    }

    #[test]
    fn test_duplicate_mark_is_idempotent() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("seen.json");

        let mut state = SeenState::load(&path).unwrap();
        state.mark_seen(test_item("x")).unwrap();
        state.mark_seen(test_item("x")).unwrap();
        assert_eq!(state.len(), 1);
    }

    #[test]
    fn test_prune_old_items() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("seen.json");

        let mut state = SeenState::load(&path).unwrap();

        // Add an old item
        let mut old = test_item("old");
        old.seen_at = Utc::now() - chrono::Duration::days(100);
        state.mark_seen(old).unwrap();

        // Add a fresh item
        state.mark_seen(test_item("new")).unwrap();
        assert_eq!(state.len(), 2);

        let pruned = state.prune(30).unwrap();
        assert_eq!(pruned, 1);
        assert_eq!(state.len(), 1);
        assert!(!state.is_seen("old"));
        assert!(state.is_seen("new"));
    }

    #[test]
    fn test_load_creates_parent_dirs() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("nested").join("dir").join("seen.json");

        let mut state = SeenState::load(&path).unwrap();
        state.mark_seen(test_item("a")).unwrap();
        assert!(path.exists());
    }

    #[test]
    fn test_load_tolerates_corrupt_file() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("seen.json");
        // Truncated/garbage JSON, as a crash mid-write could leave.
        std::fs::write(&path, b"{ this is not valid json").unwrap();

        // Must not error — starts with an empty seen-set instead of bricking.
        let state = SeenState::load(&path).unwrap();
        assert!(state.is_empty());
    }

    #[test]
    fn test_deferred_mark_then_flush_persists_and_leaves_no_tmp() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("seen.json");

        let mut state = SeenState::load(&path).unwrap();
        state.mark_seen_deferred(test_item("a"));
        state.mark_seen_deferred(test_item("b"));
        // Not persisted until flush.
        assert!(!path.exists());
        state.flush().unwrap();

        // No leftover temp file, and everything reloads.
        assert!(!dir.path().join("seen.json.tmp").exists());
        let reloaded = SeenState::load(&path).unwrap();
        assert_eq!(reloaded.len(), 2);
        assert!(reloaded.is_seen("a") && reloaded.is_seen("b"));
    }
}
