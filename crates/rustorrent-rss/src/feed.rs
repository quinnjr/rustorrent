//! RSS/Atom feed fetching and item matching.

use anyhow::{Context, Result};
use regex::Regex;
use std::sync::LazyLock;

use crate::config::FeedConfig;

/// Matches common batch/season-release title conventions (e.g. "Batch",
/// "Complete Series", episode ranges like "01-12" or "S01-S03"), as
/// opposed to a single-episode release.
static BATCH_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    // Episode ranges only count as a batch when the end of the range is at
    // least two digits (>= 10). Requiring `\d{2,4}` on the right-hand side
    // avoids false positives on single-episode titles that merely end in a
    // small range like "1-2" or "Part 1-2", while still catching real batch
    // ranges such as "01-12", "1071-1090", and tilde ranges like "01~24".
    Regex::new(
        r"(?ix)
        \b(batch|complete\s*series|complete\s*season|complete\s*collection)\b
        | \bS\d{1,2}\s*[-~]\s*S?\d{1,2}\b
        | \b(?:vol(?:ume)?\.?|season)\s*\d+\s*[-~]\s*\d+\b
        | \(\s*\d{1,4}\s*[-~]\s*\d{2,4}\s*\)
        | \[\s*\d{1,4}\s*[-~]\s*\d{2,4}\s*\]
        | \b\d{1,4}\s*[-~]\s*\d{2,4}\s*(?:\)|\]|$)
        ",
    )
    .expect("static batch pattern is valid regex")
});

/// Returns true if the title looks like a batch/season release rather
/// than a single episode.
fn is_batch_release(title: &str) -> bool {
    BATCH_PATTERN.is_match(title)
}

/// A matched RSS item ready for download.
#[derive(Debug, Clone)]
pub struct MatchedItem {
    /// Unique identifier for deduplication (GUID or link)
    pub id: String,
    /// Item title
    pub title: String,
    /// URL to the .torrent file (enclosure or link)
    pub torrent_url: String,
    /// Category to assign
    pub category: String,
    /// Feed label this came from
    pub feed_label: String,
}

/// Fetch an RSS feed and return items whose title matches the search pattern.
pub async fn fetch_and_match(
    client: &reqwest::Client,
    label: &str,
    feed_config: &FeedConfig,
) -> Result<Vec<MatchedItem>> {
    let pattern = Regex::new(&feed_config.search)
        .with_context(|| format!("Invalid regex in feed \"{}\": {}", label, feed_config.search))?;

    let body = client
        .get(&feed_config.url)
        .header("User-Agent", "rustorrent-rss/0.1")
        .send()
        .await
        .with_context(|| format!("Failed to fetch feed \"{}\"", label))?
        .bytes()
        .await
        .with_context(|| format!("Failed to read body of feed \"{}\"", label))?;

    let channel = rss::Channel::read_from(&body[..])
        .with_context(|| format!("Failed to parse RSS feed \"{}\"", label))?;

    let mut matched = Vec::new();

    for item in channel.items() {
        let title = item.title().unwrap_or("");

        // Match against title
        let title_match = pattern.is_match(title);

        // Optionally match against description
        let desc_match = if feed_config.search_description {
            item.description()
                .map(|d| pattern.is_match(d))
                .unwrap_or(false)
        } else {
            false
        };

        if !title_match && !desc_match {
            continue;
        }

        if feed_config.exclude_batch && is_batch_release(title) {
            tracing::info!(
                feed = label,
                title = title,
                "Skipping batch/season release (individual episodes preferred)"
            );
            continue;
        }

        // Find the torrent URL: prefer enclosure, fall back to link
        let torrent_url = item
            .enclosure()
            .map(|e| e.url().to_string())
            .or_else(|| item.link().map(|l| l.to_string()));

        let torrent_url = match torrent_url {
            Some(url) if !url.is_empty() => url,
            _ => {
                tracing::debug!(
                    feed = label,
                    title = title,
                    "Matched item has no download URL, skipping"
                );
                continue;
            }
        };

        // Unique ID: prefer GUID, fall back to link, then title hash
        let id = item
            .guid()
            .map(|g| g.value().to_string())
            .or_else(|| item.link().map(|l| l.to_string()))
            .unwrap_or_else(|| format!("{}:{}", label, title));

        matched.push(MatchedItem {
            id,
            title: title.to_string(),
            torrent_url,
            category: feed_config.category.clone(),
            feed_label: label.to_string(),
        });
    }

    Ok(matched)
}

/// Download a .torrent file from the given URL, returning the raw bytes.
pub async fn download_torrent(
    client: &reqwest::Client,
    url: &str,
) -> Result<Vec<u8>> {
    let resp = client
        .get(url)
        .header("User-Agent", "rustorrent-rss/0.1")
        .send()
        .await
        .with_context(|| format!("Failed to download torrent from {}", url))?;

    let status = resp.status();
    if !status.is_success() {
        anyhow::bail!("HTTP {} downloading torrent from {}", status, url);
    }

    let bytes = resp
        .bytes()
        .await
        .with_context(|| format!("Failed to read torrent body from {}", url))?;

    Ok(bytes.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_single_episode_not_batch() {
        assert!(!is_batch_release(
            "[SubsPlease] My Anime Show - 07 (1080p) [ABCDEF12].mkv"
        ));
        assert!(!is_batch_release(
            "[Erai-raws] My Anime Show - 12 [1080p][Multiple Subtitle].mkv"
        ));
    }

    #[test]
    fn test_batch_keyword_detected() {
        assert!(is_batch_release(
            "[Group] My Anime Show (Batch) [1080p][BD]"
        ));
        assert!(is_batch_release("My Anime Show - Complete Series [1080p]"));
    }

    #[test]
    fn test_episode_range_detected() {
        assert!(is_batch_release(
            "[Group] My Anime Show - 01-12 (1080p) [Batch]"
        ));
        assert!(is_batch_release("[Group] My Anime Show (01-24) [1080p]"));
        assert!(is_batch_release("[Group] My Anime Show S01-S03 [1080p]"));
    }

    #[test]
    fn test_tilde_and_wide_ranges_detected() {
        // Anime trackers commonly use tilde ranges.
        assert!(is_batch_release("[Group] My Anime Show (01~24) [1080p]"));
        // Four-digit absolute episode ranges (long-running series).
        assert!(is_batch_release("[Group] Long Show (1071-1090) [1080p]"));
    }

    #[test]
    fn test_small_range_not_false_positive() {
        // A single episode whose title merely ends in a small range must not
        // be misclassified as a batch and silently dropped forever.
        assert!(!is_batch_release("[Group] Ranma 1-2 - 07 (1080p).mkv"));
        assert!(!is_batch_release("[Group] Show - Part 1-2 (1080p).mkv"));
    }
}
