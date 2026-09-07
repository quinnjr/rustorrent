//! Rustorrent RSS Feed Monitor
//!
//! Watches configured RSS feeds for items matching search patterns,
//! downloads the .torrent files, and submits them to the Rustorrent
//! API with the specified category.
//!
//! Usage:
//!   rustorrent-rss                          # Use default config path
//!   rustorrent-rss -c /path/to/config.toml  # Specify config
//!   rustorrent-rss --init                   # Generate sample config
//!   rustorrent-rss --dry-run                # Check feeds without submitting

mod api;
mod config;
mod feed;
mod state;

use std::process::ExitCode;

use anyhow::Result;
use chrono::Utc;
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

/// CLI configuration parsed from arguments.
struct CliArgs {
    config_path: Option<String>,
    dry_run: bool,
    init: bool,
    once: bool,
}

fn parse_args() -> CliArgs {
    let mut args = CliArgs {
        config_path: None,
        dry_run: false,
        init: false,
        once: false,
    };

    let mut iter = std::env::args().skip(1);
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "-c" | "--config" => {
                args.config_path = iter.next();
            }
            "--dry-run" => {
                args.dry_run = true;
            }
            "--init" => {
                args.init = true;
            }
            "--once" => {
                args.once = true;
            }
            "-h" | "--help" => {
                print_help();
                std::process::exit(0);
            }
            "-V" | "--version" => {
                println!("rustorrent-rss {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            other => {
                eprintln!("Unknown argument: {}", other);
                eprintln!("Run with --help for usage.");
                std::process::exit(1);
            }
        }
    }

    args
}

fn print_help() {
    println!(
        "\
rustorrent-rss {version}
RSS feed monitor for Rustorrent

USAGE:
    rustorrent-rss [OPTIONS]

OPTIONS:
    -c, --config <PATH>   Path to config file
                          [default: ~/.config/rustorrent-rss/config.toml]
    --init                Generate a sample config file and exit
    --dry-run             Check feeds and report matches without submitting
    --once                Run one poll cycle and exit
    -h, --help            Print help
    -V, --version         Print version

ENVIRONMENT:
    RUSTORRENT_RSS_CONFIG  Alternative config file path
    RUST_LOG               Log level (default: rustorrent_rss=info)",
        version = env!("CARGO_PKG_VERSION"),
    );
}

#[tokio::main]
async fn main() -> ExitCode {
    let args = parse_args();

    // --init: write sample config and exit
    if args.init {
        return handle_init();
    }

    // Logging
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "rustorrent_rss=info".into()),
        )
        .with(tracing_subscriber::fmt::layer().with_target(false))
        .init();

    // Load config
    let config_path = config::resolve_config_path(args.config_path.as_deref());
    tracing::info!("Loading config from {}", config_path.display());

    let cfg = match config::Config::load(&config_path) {
        Ok(c) => c,
        Err(e) => {
            tracing::error!("Failed to load config: {:#}", e);
            tracing::info!("Run `rustorrent-rss --init` to generate a sample config");
            return ExitCode::FAILURE;
        }
    };

    // Resolve API password: config field > environment variable
    let api_password = cfg.api_password.clone()
        .or_else(|| std::env::var("RUSTORRENT_ADMIN_PASSWORD").ok())
        .filter(|p| !p.is_empty());

    if api_password.is_some() {
        tracing::info!("API authentication enabled");
    }

    let enabled_feeds: Vec<_> = cfg.feeds.iter().filter(|(_, f)| f.enabled).collect();
    if enabled_feeds.is_empty() {
        tracing::warn!("No enabled feeds configured");
        return ExitCode::SUCCESS;
    }

    tracing::info!(
        "Monitoring {} feed(s), polling every {}s, API: {}",
        enabled_feeds.len(),
        cfg.poll_interval,
        cfg.api_url
    );

    for (label, feed) in &enabled_feeds {
        tracing::info!(
            "  [{}] {} → category \"{}\" (search: {})",
            label,
            feed.url,
            feed.category,
            feed.search
        );
    }

    // Load seen state
    let state_path = config::state_dir().join("seen.json");
    let mut seen = match state::SeenState::load(&state_path) {
        Ok(s) => {
            if !s.is_empty() {
                tracing::info!("Loaded {} previously seen items", s.len());
            }
            s
        }
        Err(e) => {
            tracing::error!("Failed to load seen state: {:#}", e);
            return ExitCode::FAILURE;
        }
    };

    // Prune entries older than 90 days
    match seen.prune(90) {
        Ok(n) if n > 0 => tracing::info!("Pruned {} stale entries from seen state", n),
        Err(e) => tracing::warn!("Failed to prune seen state: {:#}", e),
        _ => {}
    }

    // HTTP client with cookie store for session persistence
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .cookie_store(true)
        .build()
        .expect("Failed to create HTTP client");

    // Check API connectivity (non-fatal)
    if !args.dry_run {
        if api::health_check(&client, &cfg.api_url).await {
            tracing::info!("Rustorrent API is reachable");
        } else {
            tracing::warn!(
                "Rustorrent API at {} is not reachable (will retry on each poll)",
                cfg.api_url
            );
        }
    }

    let poll_interval = tokio::time::Duration::from_secs(cfg.poll_interval);

    // Immediately run the first poll. Race it against SIGINT/SIGTERM so a
    // shutdown signal during a (potentially long) first poll still exits
    // promptly; the seen-state is flushed unconditionally below regardless
    // of which branch wins, since items are also flushed as they're marked
    // during the cycle (see `poll_cycle`).
    let mut shutdown_requested = false;
    tokio::select! {
        result = poll_cycle(&client, &cfg, &mut seen, args.dry_run, api_password.as_deref()) => {
            if let Err(e) = result {
                tracing::error!("Poll cycle error: {:#}", e);
            }
        }
        _ = shutdown_signal() => {
            tracing::info!("Shutdown signal received during initial poll");
            shutdown_requested = true;
        }
    }

    if let Err(e) = seen.flush() {
        tracing::error!("Failed to flush seen state: {:#}", e);
    }

    if shutdown_requested {
        tracing::info!("Shutting down");
        return ExitCode::SUCCESS;
    }

    if args.once {
        tracing::info!("Single poll complete, exiting");
        return ExitCode::SUCCESS;
    }

    // Poll loop
    loop {
        tokio::select! {
            _ = tokio::time::sleep(poll_interval) => {
                if let Err(e) = poll_cycle(&client, &cfg, &mut seen, args.dry_run, api_password.as_deref()).await {
                    tracing::error!("Poll cycle error: {:#}", e);
                }
                if let Err(e) = seen.flush() {
                    tracing::error!("Failed to flush seen state: {:#}", e);
                }
            }
            _ = shutdown_signal() => {
                tracing::info!("Shutdown signal received, flushing seen state and shutting down");
                if let Err(e) = seen.flush() {
                    tracing::error!("Failed to flush seen state on shutdown: {:#}", e);
                }
                break;
            }
        }
    }

    ExitCode::SUCCESS
}

/// Resolves when either SIGINT (Ctrl-C, all platforms) or SIGTERM (unix
/// only — sent by `systemctl stop`, `docker stop`, process managers, etc.)
/// is received. Used to trigger a prompt, flush-before-exit shutdown so a
/// signal arriving mid-cycle never loses already-submitted items.
async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut sig) => {
                sig.recv().await;
            }
            Err(e) => {
                tracing::warn!("Failed to install SIGTERM handler: {}", e);
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
}

/// Run one complete poll cycle across all enabled feeds.
async fn poll_cycle(
    client: &reqwest::Client,
    cfg: &config::Config,
    seen: &mut state::SeenState,
    dry_run: bool,
    api_password: Option<&str>,
) -> Result<()> {
    // Authenticate if a password is configured
    if !dry_run {
        if let Some(pw) = api_password {
            api::ensure_authenticated(client, &cfg.api_url, pw).await;
        }
    }

    tracing::info!("Checking feeds…");
    let mut total_new = 0u32;

    for (label, feed_config) in &cfg.feeds {
        if !feed_config.enabled {
            continue;
        }

        let items = match feed::fetch_and_match(client, label, feed_config, seen).await {
            Ok(items) => items,
            Err(e) => {
                tracing::warn!(feed = label, "Failed to fetch/parse feed: {:#}", e);
                continue;
            }
        };

        tracing::debug!(feed = label, matched = items.len(), "Feed check complete");

        for item in items {
            if seen.is_seen(&item.id) {
                continue;
            }

            tracing::info!(
                feed = item.feed_label,
                category = item.category,
                "New match: \"{}\"",
                item.title
            );

            if dry_run {
                tracing::info!(
                    "  [DRY RUN] Would download {} and submit to category \"{}\"",
                    item.torrent_url,
                    item.category
                );
                // Still mark as seen in dry-run so repeated dry-runs don't re-report.
                // Flushed immediately (not deferred to end-of-cycle) so a
                // SIGTERM/SIGINT mid-cycle can never lose it.
                seen.mark_seen_deferred(state::SeenItem {
                    id: item.id,
                    title: item.title,
                    feed: item.feed_label,
                    category: item.category,
                    seen_at: Utc::now(),
                });
                if let Err(e) = seen.flush() {
                    tracing::warn!("Failed to persist seen state: {:#}", e);
                }
                total_new += 1;
                continue;
            }

            // Download the .torrent file
            let torrent_bytes = match feed::download_torrent(client, &item.torrent_url).await {
                Ok(bytes) => bytes,
                Err(e) => {
                    tracing::warn!(
                        feed = item.feed_label,
                        title = item.title,
                        "Failed to download torrent: {:#}",
                        e
                    );
                    continue;
                }
            };

            // Submit to Rustorrent API
            match api::submit_torrent(client, &cfg.api_url, torrent_bytes, &item.category).await {
                Ok(resp) => {
                    if let Some(hash) = &resp.info_hash {
                        tracing::info!(
                            feed = item.feed_label,
                            info_hash = hash.as_str(),
                            category = item.category,
                            "Submitted: \"{}\"",
                            item.title
                        );
                    } else {
                        tracing::info!(
                            feed = item.feed_label,
                            category = item.category,
                            "Submitted: \"{}\" ({})",
                            item.title,
                            resp.message.as_deref().unwrap_or("ok")
                        );
                    }

                    // Mark as seen only after successful submission, and
                    // flush immediately: a SIGTERM/SIGINT arriving mid-cycle
                    // must never lose track of an item that was already
                    // submitted, or it would be re-downloaded on next start.
                    seen.mark_seen_deferred(state::SeenItem {
                        id: item.id,
                        title: item.title,
                        feed: item.feed_label,
                        category: item.category,
                        seen_at: Utc::now(),
                    });
                    if let Err(e) = seen.flush() {
                        tracing::warn!("Failed to persist seen state: {:#}", e);
                    }
                    total_new += 1;
                }
                Err(e) => {
                    tracing::warn!(
                        feed = item.feed_label,
                        title = item.title,
                        "Failed to submit torrent: {:#}",
                        e
                    );
                }
            }
        }
    }

    if total_new > 0 {
        tracing::info!("Poll complete: {} new torrent(s) submitted", total_new);
    } else {
        tracing::info!("Poll complete: no new matches");
    }

    Ok(())
}

/// Handle `--init`: write sample config to the default path.
fn handle_init() -> ExitCode {
    let path = config::default_config_path();

    if path.exists() {
        eprintln!("Config file already exists: {}", path.display());
        eprintln!("Remove it first if you want to regenerate.");
        return ExitCode::FAILURE;
    }

    if let Some(parent) = path.parent() {
        if let Err(e) = std::fs::create_dir_all(parent) {
            eprintln!("Failed to create config directory: {}", e);
            return ExitCode::FAILURE;
        }
    }

    match std::fs::write(&path, config::Config::sample()) {
        Ok(()) => {
            println!("Sample config written to: {}", path.display());
            println!("Edit it to add your RSS feeds, then start the service.");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("Failed to write config: {}", e);
            ExitCode::FAILURE
        }
    }
}
