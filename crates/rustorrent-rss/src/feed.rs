//! RSS/Atom feed fetching and item matching.

use anyhow::{Context, Result};
use regex::Regex;

use crate::config::FeedConfig;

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
