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
    pub fn load(path: &Path) -> Result<Self> {
        let items = if path.exists() {
            let data = std::fs::read_to_string(path)
                .with_context(|| format!("Failed to read state file: {}", path.display()))?;
            serde_json::from_str::<Vec<SeenItem>>(&data)
                .with_context(|| format!("Failed to parse state file: {}", path.display()))?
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

    /// Mark an item as seen and persist to disk.
    pub fn mark_seen(&mut self, item: SeenItem) -> Result<()> {
        if self.ids.insert(item.id.clone()) {
            self.items.push(item);
            self.save()?;
        }
        Ok(())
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
        std::fs::write(&self.path, json)
            .with_context(|| format!("Failed to write state file: {}", self.path.display()))?;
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
}
