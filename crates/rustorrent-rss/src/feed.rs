//! RSS/Atom feed fetching and item matching.

use anyhow::{Context, Result};
use regex::Regex;
use std::sync::LazyLock;

use crate::config::FeedConfig;
use crate::state::{SeenItem, SeenState};

/// Matches batch/season-release keywords and explicitly-marked ranges
/// (e.g. "Batch", "Complete Series", "S01-S03") that are never confusable
/// with a date, so they can be trusted on their own.
///
/// A season or volume range is either marked on both ends ("S01 - S03",
/// "Season 1 ~ Season 3") or written without spaces ("S1-3", "Vol.1-4").
/// A spaced dash after a single marker is the title separator before an
/// episode number: "Show S2 - 05" and "Show Season 2 - 05" are episode 5
/// of season 2, the usual way sequels are released, and must never be
/// skipped (and marked seen) as a batch.
static BATCH_KEYWORD_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?ix)
        \b(batch|complete\s*series|complete\s*season|complete\s*collection)\b
        | \bS\d{1,2}(?:\s*[-~]\s*S\d{1,2}|[-~]\d{1,2})\b
        | \b(?:vol(?:ume)?\.?|season)\s*\d+
            (?:\s*[-~]\s*(?:vol(?:ume)?\.?|season)\s*\d+|[-~]\d+)\b
        ",
    )
    .expect("static batch keyword pattern is valid regex")
});

/// Matches a bare numeric episode range such as "01-12", "(01~24)" or
/// "1071-1090". Episode ranges only count as a batch when the end of the
/// range is at least two digits (>= 10): requiring `\d{2,4}` on the
/// right-hand side avoids false positives on single-episode titles that
/// merely end in a small range like "1-2" or "Part 1-2", while still
/// catching real batch ranges such as "01-12" and tilde ranges like
/// "01~24". The two numbers must be joined with no surrounding whitespace
/// (`[-~]` directly between digits) so that a title-separator dash with
/// spaces around it (e.g. "Ranma 1-2 - 07") is never mistaken for a range
/// spanning unrelated numbers. Unlike a plain regex-only approach,
/// candidate matches are cross-checked against `ISO_DATE_PATTERN` in
/// `is_batch_release` below so that date-like tails (e.g. "2024-01-02")
/// are not mistaken for a batch range — the `regex` crate has no
/// lookaround support, so that exclusion has to happen as a second pass
/// over the match spans in Rust.
static EPISODE_RANGE_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b\d{1,4}[-~]\d{2,4}\b").expect("static episode range pattern is valid regex")
});

/// Matches ISO-ish date fragments such as "2024-01-02" or "2024-01" so
/// that they can be excluded from `EPISODE_RANGE_PATTERN` matches.
static ISO_DATE_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b\d{4}[-/]\d{1,2}(?:[-/]\d{1,2})?\b").expect("static ISO date pattern is valid regex")
});

/// Returns true if the title looks like a batch/season release rather
/// than a single episode.
fn is_batch_release(title: &str) -> bool {
    if BATCH_KEYWORD_PATTERN.is_match(title) {
        return true;
    }

    let date_spans: Vec<(usize, usize)> = ISO_DATE_PATTERN
        .find_iter(title)
        .map(|m| (m.start(), m.end()))
        .collect();

    EPISODE_RANGE_PATTERN.find_iter(title).any(|m| {
        !date_spans
            .iter()
            .any(|&(start, end)| m.start() < end && start < m.end())
    })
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
    seen: &mut SeenState,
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

        // Unique ID: prefer GUID, fall back to link, then title hash.
        // Computed up front so batch-skipped items below can also be
        // marked seen (otherwise they'd be re-evaluated on every poll
        // forever, since they never reach the "matched" list).
        let id = item
            .guid()
            .map(|g| g.value().to_string())
            .or_else(|| item.link().map(|l| l.to_string()))
            .unwrap_or_else(|| format!("{}:{}", label, title));

        if feed_config.exclude_batch && is_batch_release(title) {
            tracing::info!(
                feed = label,
                title = title,
                "Skipping batch/season release (individual episodes preferred)"
            );
            if !seen.is_seen(&id) {
                seen.mark_seen_deferred(SeenItem {
                    id,
                    title: title.to_string(),
                    feed: label.to_string(),
                    category: feed_config.category.clone(),
                    seen_at: chrono::Utc::now(),
                });
                if let Err(e) = seen.flush() {
                    tracing::warn!("Failed to persist seen state: {:#}", e);
                }
            }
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
    fn test_sequel_episode_not_batch() {
        // Sequels are released as "S2 - 05" / "Season 2 - 05": a season
        // marker, the title separator, then the episode. Reading that as the
        // range "2 - 05" dropped every episode of every sequel.
        assert!(!is_batch_release(
            "[SubsPlease] Otonari no Tenshi-sama ni Itsunomanika Dame Ningen ni Sareteita Ken S2 - 12 (1080p) [1C882FDF].mkv"
        ));
        assert!(!is_batch_release(
            "[SubsPlease] Azur Lane - Bisoku Zenshin! S2 - 05 (1080p) [B5E225C6].mkv"
        ));
        assert!(!is_batch_release("[Erai-raws] Show Season 2 - 05 [1080p].mkv"));
        assert!(!is_batch_release("[Group] Show S02E05 [1080p].mkv"));
        assert!(!is_batch_release("[Group] Show Vol.2 - 05 [1080p].mkv"));
        // A sequel's real batch is still one.
        assert!(is_batch_release(
            "[SubsPlease] Azur Lane - Bisoku Zenshin! S2 (01-12) (1080p) [Batch]"
        ));
    }

    #[test]
    fn test_season_and_volume_ranges_detected() {
        assert!(is_batch_release("[Group] Show S01 - S03 [1080p]"));
        assert!(is_batch_release("[Group] Show S1-3 [1080p]"));
        assert!(is_batch_release("[Group] Show Season 1-3 [1080p]"));
        assert!(is_batch_release("[Group] Show Season 1 ~ Season 3 [1080p]"));
        assert!(is_batch_release("[Group] Show Vol.1-4 [BD]"));
    }

    #[test]
    fn test_small_range_not_false_positive() {
        // A single episode whose title merely ends in a small range must not
        // be misclassified as a batch and silently dropped forever.
        assert!(!is_batch_release("[Group] Ranma 1-2 - 07 (1080p).mkv"));
        assert!(!is_batch_release("[Group] Show - Part 1-2 (1080p).mkv"));
    }

    #[test]
    fn test_iso_date_tail_not_false_positive() {
        // A single-episode release dated like an ISO date must not be
        // mistaken for a numeric episode range.
        assert!(!is_batch_release(
            "[Group] My Show - 2024-01-02 (1080p) [ABCDEF12].mkv"
        ));
        assert!(!is_batch_release(
            "[Group] My Show - 2024-01 (1080p) [ABCDEF12].mkv"
        ));
    }

    #[test]
    fn test_episode_range_not_adjacent_to_bracket_detected() {
        // A real batch range that is *not* immediately followed by a
        // closing bracket/paren or end-of-string (e.g. followed by other
        // release-group tags) must still be detected.
        assert!(is_batch_release(
            "[Group] My Anime Show - 01-12 (1080p) [ABCDEF12].mkv"
        ));
        assert!(is_batch_release(
            "[Group] Long Show - 1071-1090 (1080p) [ABCDEF12].mkv"
        ));
    }

    fn test_feed(url: &str, search: &str) -> FeedConfig {
        FeedConfig {
            url: url.to_string(),
            search: search.to_string(),
            category: "Anime".to_string(),
            enabled: true,
            search_description: false,
            exclude_batch: false,
        }
    }

    fn seen_state(dir: &std::path::Path) -> SeenState {
        SeenState::load(&dir.join("seen.json")).expect("fresh state loads")
    }

    #[tokio::test]
    async fn fetch_and_match_rejects_an_invalid_regex_before_any_request() {
        // `Config::validate` catches this at startup, but a hot-reloaded or
        // directly-constructed feed can still reach here — this is the last
        // guard, and it must fail before the network call.
        let dir = tempfile::tempdir().unwrap();
        let mut seen = seen_state(dir.path());
        let client = reqwest::Client::new();
        let cfg = test_feed("http://127.0.0.1:1/never-contacted", "[");

        let err = fetch_and_match(&client, "bad", &cfg, &mut seen)
            .await
            .unwrap_err();
        assert!(
            format!("{:#}", err).contains("Invalid regex"),
            "unexpected error: {:#}",
            err
        );
    }

    #[tokio::test]
    async fn fetch_and_match_errors_cleanly_on_a_non_rss_body() {
        // Trackers routinely serve HTML maintenance pages in place of a feed.
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path("/rss"))
            .respond_with(
                wiremock::ResponseTemplate::new(200)
                    .set_body_string("<html><body>maintenance</body></html>"),
            )
            .mount(&server)
            .await;

        let dir = tempfile::tempdir().unwrap();
        let mut seen = seen_state(dir.path());
        let client = reqwest::Client::new();
        let cfg = test_feed(&format!("{}/rss", server.uri()), "Show");

        let err = fetch_and_match(&client, "html", &cfg, &mut seen)
            .await
            .unwrap_err();
        assert!(
            format!("{:#}", err).contains("Failed to parse RSS feed"),
            "unexpected error: {:#}",
            err
        );
    }

    #[tokio::test]
    async fn download_torrent_errors_on_a_non_2xx_status() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path("/gone.torrent"))
            .respond_with(wiremock::ResponseTemplate::new(404))
            .mount(&server)
            .await;

        let client = reqwest::Client::new();
        let url = format!("{}/gone.torrent", server.uri());
        let err = download_torrent(&client, &url).await.unwrap_err();
        let msg = format!("{:#}", err);
        assert!(msg.contains("HTTP 404"), "unexpected error: {}", msg);
        assert!(msg.contains(&url), "the URL must be in the message: {}", msg);
    }
}
