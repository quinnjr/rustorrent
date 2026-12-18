//! Configuration for the RSS feed monitor.
//!
//! Reads a TOML file from:
//! 1. Path given via `--config` / `-c`
//! 2. `$RUSTORRENT_RSS_CONFIG`
//! 3. `~/.config/rustorrent-rss/config.toml`

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// Top-level configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Config {
    /// Rustorrent API base URL (default: `http://localhost:8080`)
    #[serde(default = "default_api_url")]
    pub api_url: String,

    /// Admin password for the Rustorrent API.  When set, the RSS
    /// monitor will authenticate before submitting torrents.
    /// Can also be supplied via `$RUSTORRENT_ADMIN_PASSWORD`.
    #[serde(default)]
    pub api_password: Option<String>,

    /// How often to poll feeds, in seconds (default: 300 = 5 min)
    #[serde(default = "default_poll_interval")]
    pub poll_interval: u64,

    /// Configured RSS feeds, keyed by a user-chosen label.
    #[serde(default)]
    pub feeds: HashMap<String, FeedConfig>,
}

/// Configuration for a single RSS feed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FeedConfig {
    /// RSS/Atom feed URL
    pub url: String,

    /// Regex search pattern applied to the item title.
    /// If the pattern matches, the torrent is downloaded.
    pub search: String,

    /// Category to assign to matched torrents.
    /// The category is created on the Rustorrent side if it doesn't exist.
    pub category: String,

    /// Whether this feed is enabled (default: true).
    #[serde(default = "default_true")]
    pub enabled: bool,

    /// Optional: also match against the item description.
    #[serde(default)]
    pub search_description: bool,

    /// Skip items that look like batch/season releases (e.g. "Batch",
    /// "Complete", episode ranges like "01-12") instead of a single
    /// episode. Default: false — there is no UI toggle for this yet, so
    /// defaulting to true would silently change behaviour for existing
    /// feeds that have never heard of this setting.
    #[serde(default)]
    pub exclude_batch: bool,
}

fn default_api_url() -> String {
    "http://localhost:8080".to_string()
}

fn default_poll_interval() -> u64 {
    300
}

fn default_true() -> bool {
    true
}

impl Default for Config {
    fn default() -> Self {
        Self {
            api_url: default_api_url(),
            api_password: None,
            poll_interval: default_poll_interval(),
            feeds: HashMap::new(),
        }
    }
}

impl Config {
    /// Load configuration from a TOML file.
    pub fn load(path: &Path) -> Result<Self> {
        let contents = std::fs::read_to_string(path)
            .with_context(|| format!("Failed to read config file: {}", path.display()))?;
        let config: Config = toml::from_str(&contents)
            .with_context(|| format!("Failed to parse config file: {}", path.display()))?;
        config.validate()?;
        Ok(config)
    }

    /// Validate the configuration.
    fn validate(&self) -> Result<()> {
        if self.poll_interval == 0 {
            anyhow::bail!("poll_interval must be > 0");
        }
        for (label, feed) in &self.feeds {
            if feed.url.is_empty() {
                anyhow::bail!("Feed \"{}\" has an empty URL", label);
            }
            if feed.search.is_empty() {
                anyhow::bail!("Feed \"{}\" has an empty search pattern", label);
            }
            if feed.category.is_empty() {
                anyhow::bail!("Feed \"{}\" has an empty category", label);
            }
            // Validate regex
            regex::Regex::new(&feed.search)
                .with_context(|| format!("Feed \"{}\" has invalid search regex: {}", label, feed.search))?;
        }
        Ok(())
    }

    /// Generate a sample config file as a string.
    pub fn sample() -> &'static str {
        r#"# Rustorrent RSS Feed Monitor Configuration
#
# Place this file at ~/.config/rustorrent-rss/config.toml
# or specify a path with --config / -c

# Rustorrent API endpoint
api_url = "http://localhost:8080"

# How often to check feeds (seconds)
poll_interval = 300

# Each [feeds.<label>] block defines one RSS feed to monitor.
# - url:                RSS/Atom feed URL
# - search:             Regex pattern matched against item titles
# - category:           Category to assign (created automatically if needed)
# - enabled:            Optional, defaults to true
# - search_description: Optional, also match against item description
# - exclude_batch:       Optional, skip batch/season releases (default: false)

[feeds.linux-isos]
url = "https://distrowatch.com/news/torrents.xml"
search = "(?i)ubuntu.*amd64"
category = "Linux ISOs"

[feeds.example-movies]
url = "https://example.com/movies/rss"
search = "(?i)1080p\\.bluray"
category = "Movies"
enabled = false

[feeds.example-anime]
url = "https://example.com/anime/rss"
search = "(?i)my-anime-show"
category = "Anime"
exclude_batch = true
"#
    }
}

/// Resolve the config file path from CLI arg, env var, or default XDG location.
pub fn resolve_config_path(cli_path: Option<&str>) -> PathBuf {
    if let Some(p) = cli_path {
        return PathBuf::from(p);
    }
    if let Ok(p) = std::env::var("RUSTORRENT_RSS_CONFIG") {
        return PathBuf::from(p);
    }
    default_config_path()
}

/// Default config path: `~/.config/rustorrent-rss/config.toml`
pub fn default_config_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("rustorrent-rss")
        .join("config.toml")
}

/// Default state directory: `~/.local/share/rustorrent-rss/`
pub fn state_dir() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("rustorrent-rss")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_config() {
        let config = Config::default();
        assert_eq!(config.api_url, "http://localhost:8080");
        assert_eq!(config.poll_interval, 300);
        assert!(config.feeds.is_empty());
    }

    #[test]
    fn test_parse_sample_config() {
        let config: Config = toml::from_str(Config::sample()).unwrap();
        assert_eq!(config.feeds.len(), 3);
        assert!(config.feeds.contains_key("linux-isos"));
        assert!(config.feeds.contains_key("example-movies"));
        assert!(config.feeds.contains_key("example-anime"));

        let linux = &config.feeds["linux-isos"];
        assert_eq!(linux.category, "Linux ISOs");
        assert!(linux.enabled);

        let movies = &config.feeds["example-movies"];
        assert!(!movies.enabled);

        let anime = &config.feeds["example-anime"];
        assert!(anime.exclude_batch);
    }

    #[test]
    fn test_validate_empty_url_fails() {
        let config = Config {
            feeds: HashMap::from([(
                "bad".to_string(),
                FeedConfig {
                    url: "".to_string(),
                    search: "test".to_string(),
                    category: "Test".to_string(),
                    enabled: true,
                    search_description: false,
                    exclude_batch: true,
                },
            )]),
            ..Config::default()
        };
        assert!(config.validate().is_err());
    }

    #[test]
    fn test_validate_bad_regex_fails() {
        let config = Config {
            feeds: HashMap::from([(
                "bad".to_string(),
                FeedConfig {
                    url: "https://example.com/rss".to_string(),
                    search: "[invalid".to_string(),
                    category: "Test".to_string(),
                    enabled: true,
                    search_description: false,
                    exclude_batch: true,
                },
            )]),
            ..Config::default()
        };
        assert!(config.validate().is_err());
    }

    #[test]
    fn test_validate_zero_poll_interval_fails() {
        let config = Config {
            poll_interval: 0,
            ..Config::default()
        };
        assert!(config.validate().is_err());
    }

    #[test]
    fn test_validate_good_config() {
        let config: Config = toml::from_str(Config::sample()).unwrap();
        assert!(config.validate().is_ok());
    }

    #[test]
    fn test_resolve_config_path_cli_override() {
        let path = resolve_config_path(Some("/tmp/my.toml"));
        assert_eq!(path, PathBuf::from("/tmp/my.toml"));
    }

    #[test]
    fn test_feed_config_defaults() {
        let toml_str = r#"
            [feeds.test]
            url = "https://example.com/rss"
            search = "test"
            category = "Test"
        "#;
        let config: Config = toml::from_str(toml_str).unwrap();
        let feed = &config.feeds["test"];
        assert!(feed.enabled);
        assert!(!feed.search_description);
        assert!(!feed.exclude_batch);
    }

    fn feed(url: &str, search: &str, category: &str) -> FeedConfig {
        FeedConfig {
            url: url.to_string(),
            search: search.to_string(),
            category: category.to_string(),
            enabled: true,
            search_description: false,
            exclude_batch: false,
        }
    }

    fn config_with(label: &str, feed: FeedConfig) -> Config {
        let mut c = Config::default();
        c.feeds.insert(label.to_string(), feed);
        c
    }

    #[test]
    fn test_validate_empty_search_fails() {
        let c = config_with("bad", feed("https://example.com/rss", "", "Test"));
        let err = c.validate().unwrap_err().to_string();
        assert!(err.contains("empty search pattern"), "unexpected error: {}", err);
    }

    #[test]
    fn test_validate_empty_category_fails() {
        let c = config_with("bad", feed("https://example.com/rss", "test", ""));
        let err = c.validate().unwrap_err().to_string();
        assert!(err.contains("empty category"), "unexpected error: {}", err);
    }

    #[test]
    fn test_load_missing_file_fails() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("nope").join("config.toml");
        let err = Config::load(&missing).unwrap_err();
        assert!(
            format!("{:#}", err).contains("Failed to read config file"),
            "unexpected error: {:#}",
            err
        );
    }

    #[test]
    fn test_load_malformed_toml_fails() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "not = [valid toml").unwrap();
        let err = Config::load(&path).unwrap_err();
        assert!(
            format!("{:#}", err).contains("Failed to parse config file"),
            "unexpected error: {:#}",
            err
        );
    }
}
