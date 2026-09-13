//! Rustorrent mDNS client
//!
//! Standalone listener that discovers torrent completion announcements
//! broadcast by Rustorrent instances on the local network.
//!
//! Run on any machine on the same LAN as a Rustorrent server to receive
//! real-time notifications when torrents finish downloading.
//!
//! # Usage
//!
//! ```text
//! rustorrent-mdns [OPTIONS]
//!
//! Options:
//!   --json      Output events as newline-delimited JSON
//!   --quiet     Only print completion events (no status messages)
//!   --help      Show this help message
//! ```
//!
//! # Environment
//!
//! - `RUST_LOG` – Controls log verbosity (e.g. `RUST_LOG=debug`)

use std::process::ExitCode;

use chrono::{DateTime, Utc};
use rustorrent_mdns::{DiscoveryEvent, MdnsListener};
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

const VERSION: &str = env!("CARGO_PKG_VERSION");

struct Config {
    json: bool,
    quiet: bool,
}

fn parse_args() -> Option<Config> {
    let mut json = false;
    let mut quiet = false;

    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--json" => json = true,
            "--quiet" | "-q" => quiet = true,
            "--help" | "-h" => {
                print_help();
                return None;
            }
            "--version" | "-V" => {
                println!("rustorrent-mdns {VERSION}");
                return None;
            }
            other => {
                eprintln!("Unknown option: {other}");
                eprintln!("Run with --help for usage information.");
                std::process::exit(1);
            }
        }
    }

    Some(Config { json, quiet })
}

fn print_help() {
    println!(
        "\
rustorrent-mdns {VERSION} — Rustorrent mDNS listener

Discovers Rustorrent servers and torrent completion announcements on the
local network via mDNS-SD.

USAGE:
    rustorrent-mdns [OPTIONS]

OPTIONS:
    --json          Output each event as a JSON line (for piping/scripting)
    --quiet, -q     Suppress status banners; only print completion events
    --help, -h      Show this help message
    --version, -V   Show version

ENVIRONMENT:
    RUST_LOG        Controls log verbosity (e.g. RUST_LOG=debug)

EXAMPLES:
    rustorrent-mdns                    # Interactive terminal output
    rustorrent-mdns --json             # Machine-readable JSON lines
    rustorrent-mdns --json | jq .      # Pipe into jq for pretty JSON"
    );
}

#[tokio::main]
async fn main() -> ExitCode {
    let config = match parse_args() {
        Some(c) => c,
        None => return ExitCode::SUCCESS,
    };

    // Only initialize tracing if not in json mode (avoid mixing logs with json output)
    if !config.json {
        tracing_subscriber::registry()
            .with(
                tracing_subscriber::EnvFilter::try_from_default_env()
                    .unwrap_or_else(|_| "rustorrent_mdns=info".into()),
            )
            .with(tracing_subscriber::fmt::layer())
            .init();
    }

    if !config.quiet && !config.json {
        println!("┌─────────────────────────────────────────────────────────┐");
        println!("│  Rustorrent mDNS Listener v{:<28}│", VERSION);
        println!("│  Discovering servers and torrent completions on LAN…    │");
        println!("│  Press Ctrl+C to stop                                   │");
        println!("└─────────────────────────────────────────────────────────┘");
        println!();
    }

    let mut listener = match MdnsListener::new(512) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("Failed to start mDNS listener: {e}");
            eprintln!("Ensure multicast is available on your network interface.");
            return ExitCode::FAILURE;
        }
    };

    if !config.quiet && !config.json {
        println!("Listening for _rustorrent._tcp.local. announcements…\n");
    }

    // Handle Ctrl+C gracefully
    let shutdown = tokio::signal::ctrl_c();
    tokio::pin!(shutdown);

    loop {
        tokio::select! {
            event = listener.recv() => {
                match event {
                    Some(ev) => handle_event(&ev, &config),
                    None => {
                        if !config.quiet {
                            eprintln!("Listener channel closed unexpectedly.");
                        }
                        break;
                    }
                }
            }
            _ = &mut shutdown => {
                if !config.quiet && !config.json {
                    println!("\nShutting down…");
                }
                break;
            }
        }
    }

    if let Err(e) = listener.shutdown() {
        eprintln!("Warning: clean shutdown failed: {e}");
    }

    ExitCode::SUCCESS
}

fn handle_event(event: &DiscoveryEvent, config: &Config) {
    match event {
        DiscoveryEvent::CompletionDiscovered {
            announcement,
            host,
            port,
            addresses,
        } => {
            if config.json {
                let json = serde_json::json!({
                    "event": "completion",
                    "info_hash": announcement.info_hash,
                    "name": announcement.name,
                    "total_size": announcement.total_size,
                    "timestamp": announcement.timestamp,
                    "instance_id": announcement.instance_id,
                    "host": host,
                    "port": port,
                    "addresses": addresses,
                });
                println!("{json}");
            } else {
                let ts = DateTime::<Utc>::from_timestamp(announcement.timestamp, 0)
                    .map(|dt| dt.format("%Y-%m-%d %H:%M:%S UTC").to_string())
                    .unwrap_or_else(|| announcement.timestamp.to_string());

                let size = format_size(announcement.total_size);
                let addrs = addresses.join(", ");

                println!("  Torrent completed on network");
                println!("  ├─ Name:      {}", announcement.name);
                println!("  ├─ Size:      {size}");
                println!("  ├─ Hash:      {}", announcement.info_hash);
                println!("  ├─ Instance:  {} ({})", announcement.instance_id, host);
                println!("  ├─ Address:   {addrs}:{port}");
                println!("  └─ Time:      {ts}");
                println!();
            }
        }
        DiscoveryEvent::CompletionRemoved {
            info_hash_prefix,
            fullname,
        } => {
            if config.json {
                let json = serde_json::json!({
                    "event": "removed",
                    "info_hash_prefix": info_hash_prefix,
                    "fullname": fullname,
                });
                println!("{json}");
            } else if !config.quiet {
                println!("  Completion withdrawn: {info_hash_prefix} ({fullname})");
                println!();
            }
        }
        DiscoveryEvent::ServerDiscovered {
            announcement,
            host,
            port,
            addresses,
        } => {
            if config.json {
                let json = serde_json::json!({
                    "event": "server",
                    "instance_id": announcement.instance_id,
                    "version": announcement.version,
                    "host": host,
                    "port": port,
                    "addresses": addresses,
                });
                println!("{json}");
            } else if !config.quiet {
                let addrs = addresses.join(", ");
                println!("  Rustorrent server on network");
                println!("  ├─ Instance:  {} ({})", announcement.instance_id, host);
                println!("  ├─ Version:   {}", announcement.version);
                println!("  └─ Address:   {addrs}:{port}");
                println!();
            }
        }
        DiscoveryEvent::ServerRemoved {
            instance_id,
            fullname,
        } => {
            if config.json {
                let json = serde_json::json!({
                    "event": "server_removed",
                    "instance_id": instance_id,
                    "fullname": fullname,
                });
                println!("{json}");
            } else if !config.quiet {
                println!("  Server withdrawn: {instance_id} ({fullname})");
                println!();
            }
        }
    }
}

fn format_size(bytes: u64) -> String {
    const UNITS: &[&str] = &["B", "KB", "MB", "GB", "TB"];
    let mut size = bytes as f64;
    let mut unit = 0;
    while size >= 1024.0 && unit < UNITS.len() - 1 {
        size /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{size:.0} {}", UNITS[unit])
    } else {
        format!("{size:.1} {}", UNITS[unit])
    }
}
