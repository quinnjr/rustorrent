# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Build & Test Commands

```bash
# Build
cargo build                          # debug build
cargo build --release --workspace    # release build (all workspace members)

# Test
cargo test                           # run all tests (binary crate — no --lib flag)
cargo test <test_name>               # run a single test by name
cargo test --package rustorrent-mdns # test a workspace crate

# Benchmark
cargo bench --bench piece_hashing    # criterion benchmark for SHA1 hashing

# Frontend (Svelte + Vite + TailwindCSS)
cd frontend && pnpm install && pnpm build    # production build → frontend/dist/
cd frontend && pnpm dev                       # dev server with HMR
cd frontend && pnpm check                     # svelte-check + tsc

# Docker
docker build -t rustorrent .         # multi-stage: builds frontend then Rust
```

## Architecture

**Binary crate** (`src/main.rs`) — no library target. Workspace includes two companion crates:
- `crates/rustorrent-mdns` — mDNS announcer/listener for LAN peer discovery
- `crates/rustorrent-rss` — RSS feed scanner (standalone binary)

### Core Modules

| Module | Purpose |
|--------|---------|
| `download/` | BitTorrent engine: `DownloadManager` (torrent state), `DownloadEngine` (active downloads), `SeedingEngine` (upload/announce), `DhtNode`, peer protocol, tracker client |
| `config/` | `AppConfig` with nested configs (`DownloadConfig`, `NasConfig`, `WebhookConfig`, `RssConfig`, `CategoryConfig`). Persisted in redb via the `db` module |
| `web/` | Axum HTTP server: REST API (`routes.rs`), SSE event stream (`sse.rs`), JWT auth (`auth.rs`) |
| `webhook/` | HTTP POST notifications on `TorrentAdded`/`DownloadCompleted` events with exponential-backoff retry |
| `torrent/` | .torrent file parsing (`TorrentParser`), metadata types, piece hashing |
| `scanner/` | On-disk file verification: `FileChecker` (existence/size) and `HashVerifier` (piece hash validation) |
| `nas/` | NAS mount management (SMB/CIFS, NFS) with platform-specific implementations |
| `qbittorrent/` | Import from qBittorrent: SQLite database reader + BT_backup .torrent parser |
| `db/` | redb wrapper (`AppDatabase`) for config and torrent state persistence |

### Event System

`DownloadEvent` enum (in `download/mod.rs`) drives a `tokio::broadcast` channel. Subscribers:
- **SSE stream** — pushes events to web clients
- **mDNS announcer** — announces completions on LAN
- **Completion persister** — saves final state to redb
- **Webhook listener** — POSTs to configured URLs

New event subscribers follow this pattern: subscribe to `event_tx` in `main.rs`, spawn a `tokio::spawn` loop that `recv()`s and handles events.

### Shared State

`web::AppState` is the central struct passed to route handlers. Key fields:
- `download_manager: Arc<DownloadManager>` — all torrent state and operations
- `config: Arc<RwLock<AppConfig>>` — live-reloadable configuration
- `event_tx: broadcast::Sender<DownloadEvent>` — event bus
- `db: Arc<AppDatabase>` — persistence layer

### Frontend

Svelte 5 + Vite + TailwindCSS 4 in `frontend/`. Built assets are embedded into the binary via `rust-embed`. The Rust binary serves them directly — no separate static file server needed.

## Environment Variables

| Variable | Purpose |
|----------|---------|
| `RUSTORRENT_PORT` | Override web server port |
| `RUSTORRENT_INCOMPLETE_DIR` | Incomplete download directory |
| `RUSTORRENT_DOWNLOAD_LIMIT_MB` | Global download speed cap in MB/s (0 = unlimited; unset/empty keeps the UI setting) |
| `RUSTORRENT_UPLOAD_LIMIT_MB` | Global upload speed cap in MB/s (0 = unlimited; unset/empty keeps the UI setting) |
| `RUSTORRENT_WEBHOOK_URLS` | Comma-separated webhook endpoints |
| `RUSTORRENT_ADMIN_PASSWORD` | Enable JWT auth (unset = no auth) |
| `RUSTORRENT_BT_BACKUP` | Path to qBittorrent BT_backup for metadata enrichment |
| `RUSTORRENT_DATA` | Data directory (Docker default: `/var/lib/rustorrent`) |
| `RUST_LOG` | Tracing filter (default: `rustorrent=info,tower_http=info`) |

## Key Dependencies

- **tokio** — async runtime (full features)
- **axum** + **tower-http** — web framework
- **redb** — embedded key-value database (config + torrent state)
- **reqwest** — HTTP client (tracker announces, webhook delivery)
- **lava_torrent** + **bendy** — torrent file parsing/bencoding
- **mainline** — DHT (Kademlia) implementation
- **rusqlite** — qBittorrent SQLite import only
- **rust-embed** — embeds `frontend/dist/` into binary
- **jsonwebtoken** — JWT auth tokens

## Plans and Design Docs

Never commit plan files or design documents (`docs/plans/`) to git. Keep them local-only as working references.
