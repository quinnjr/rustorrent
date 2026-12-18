# Rustorrent

A headless, NAS-deployable BitTorrent client with a built-in web UI.

Rustorrent is designed to run as a background service on a NAS or home server, exposing a modern browser-based interface on a configurable port. Configuration is persisted in an embedded [redb](https://github.com/cberner/redb) database, and completed downloads are announced to other Rustorrent instances on the local network via mDNS.

## Features

- **Headless operation** -- runs as a daemon with no desktop dependencies
- **Web UI** -- Svelte 5 SPA with compiled TailwindCSS, dark theme, and live updates over Server-Sent Events
- **qBittorrent import** -- import torrents, categories, and metadata from an existing qBittorrent installation (fastresume + SQLite)
- **NAS storage** -- first-class support for SMB/CIFS, NFS, and WebDAV mount points
- **mDNS discovery** -- advertises the server on the LAN and broadcasts completed torrents so other instances can discover them in real time
- **RSS feed subscriptions** -- automatically download new torrents from RSS feeds with per-feed filtering
- **Embedded database** -- all configuration and torrent state stored in redb (no external database required)
- **BitTorrent protocol** -- tracker announces (HTTP), rarest-first piece selection, pipelined block requests, and the peer wire protocol
- **File scanning** -- detects already-downloaded content and optionally verifies piece hashes
- **JWT authentication** -- cookie-based JWT auth with sliding-window refresh
- **Bulk operations** -- add multiple torrents at once, assign categories in bulk
- **Single binary** -- the web UI is compiled and embedded at build time via `rust-embed`; deploy one file and go

## Building

Requires **Rust 1.85+** (edition 2024) and **pnpm** for the frontend.

```bash
# Build the frontend first
cd frontend && pnpm install && pnpm build && cd ..

# Debug build
cargo build --workspace

# Optimised release build (LTO, stripped)
cargo build --workspace --release
```

The workspace contains three crates:

| Crate | Description |
|---|---|
| `rustorrent` (root) | The torrent client + web server |
| `rustorrent-mdns` | mDNS-SD library + standalone listener CLI |
| `rustorrent-rss` | RSS feed parsing and subscription management |

## Quick Start

```bash
# Run with defaults (web UI on 0.0.0.0:8080, data in ./data/)
cargo run --release

# Override the data directory
RUSTORRENT_DATA=/srv/rustorrent cargo run --release

# Adjust log verbosity
RUST_LOG=rustorrent=debug,tower_http=info cargo run --release
```

Open `http://<host>:8080` in a browser to access the web UI.

## Configuration

Configuration is managed through the web UI (Settings modal) and persisted in the redb database at `$RUSTORRENT_DATA/rustorrent.redb`.

Defaults on first run:

| Setting | Default |
|---|---|
| Bind address | `0.0.0.0` |
| Web port | `8080` |
| Max concurrent downloads | `5` |
| Max peers per torrent | `50` |
| Auto-start new downloads | yes |

### Environment Variables

| Variable | Purpose | Default |
|---|---|---|
| `RUSTORRENT_DATA` | Data & database directory | `./data` |
| `RUSTORRENT_COMPACT_ON_START` | If set, compact the redb database on startup to reclaim space (can be slow on a large DB) | unset |
| `RUST_LOG` | Tracing filter | `rustorrent=info,tower_http=info` |

## REST API

All endpoints are under `/api`. The web UI consumes these same routes.

### Torrents

| Method | Path | Description |
|---|---|---|
| `GET` | `/api/torrents` | List all torrents |
| `POST` | `/api/torrents` | Add torrent (multipart file or magnet) |
| `POST` | `/api/torrents/bulk` | Bulk-add multiple torrents |
| `GET` | `/api/torrents/:hash` | Get single torrent |
| `DELETE` | `/api/torrents/:hash` | Remove torrent |
| `POST` | `/api/torrents/:hash/start` | Start/resume download |
| `POST` | `/api/torrents/:hash/pause` | Pause download |
| `POST` | `/api/torrents/:hash/recheck` | Re-verify piece hashes |
| `POST` | `/api/torrents/:hash/verify` | Verify torrent files |
| `PUT` | `/api/torrents/:hash/category` | Set torrent category |
| `PUT` | `/api/torrents/:hash/edit` | Edit torrent properties |

### Categories

| Method | Path | Description |
|---|---|---|
| `GET` | `/api/categories` | List categories |
| `POST` | `/api/categories` | Create category |
| `DELETE` | `/api/categories/:name` | Delete category |

### RSS Feeds

| Method | Path | Description |
|---|---|---|
| `GET` | `/api/rss` | Get RSS configuration |
| `PUT` | `/api/rss` | Update RSS configuration |
| `GET` | `/api/rss/feeds` | List RSS feeds |
| `POST` | `/api/rss/feeds` | Add RSS feed |
| `PUT` | `/api/rss/feeds/:label` | Update RSS feed |
| `DELETE` | `/api/rss/feeds/:label` | Delete RSS feed |
| `POST` | `/api/rss/feeds/:label/toggle` | Enable/disable RSS feed |

### System

| Method | Path | Description |
|---|---|---|
| `GET` | `/api/stats` | Global transfer statistics |
| `GET` | `/api/config` | Read configuration |
| `PUT` | `/api/config` | Update configuration |
| `GET` | `/api/auth/status` | Check authentication status |
| `POST` | `/api/login` | Log in (returns JWT cookie) |
| `GET` | `/logout` | Log out (clears cookie) |
| `POST` | `/api/import/qbittorrent` | Import from qBittorrent |
| `GET` | `/api/nas` | List NAS mounts |
| `POST` | `/api/nas` | Add NAS mount |
| `DELETE` | `/api/nas/:index` | Remove NAS mount |
| `GET` | `/events` | Server-Sent Events stream for live updates |

## mDNS Discovery

Rustorrent announces itself on the local network under `_rustorrent._tcp.local.` two ways:

- **Server advertisement** — at startup, a persistent `server-<instance>` instance carrying the host, web port, and version. Peers (and the standalone `rustorrent-mdns` listener) can find a running server at any time, even if nothing has completed recently.
- **Completion announcement** — when a torrent finishes, a per-completion instance with TXT records containing the info hash, torrent name, size, and timestamp.

Both share the `_rustorrent._tcp.local.` service type; a `kind` TXT property (`server`) distinguishes the server advertisement, and completion records carry an `ih` (info hash). Any other Rustorrent instance (or the standalone `rustorrent-mdns` listener) on the same network will discover them automatically.

### Standalone Listener

The `rustorrent-mdns` binary can run independently on any machine to receive both server and completion events:

```bash
# Interactive output
rustorrent-mdns

# Machine-readable JSON (one object per line)
rustorrent-mdns --json

# Pipe into jq
rustorrent-mdns --json | jq '.name'
```

## Deployment

### Docker image from GitHub (NAS)

`.github/workflows/docker.yml` builds the image (server, `rustorrent-rss` and
`rustorrent-mdns`) on every push to `develop` or `main` and every `v*` tag, and
publishes it to `ghcr.io/quinnjr/rustorrent` tagged with the branch, `sha-<short>`,
the version, and `latest` for `main`.

```bash
scripts/deploy-image-to-nas.sh            # pull :develop on the NAS, recreate both containers
scripts/deploy-image-to-nas.sh 0.3.2      # or any published tag
```

The package is private, so the NAS needs a one-time `docker login ghcr.io` with a
token that has `read:packages`. `docker-compose.yml` runs `RUSTORRENT_IMAGE` when
it is set (the script pins it in the NAS's `.env`) and a local build otherwise.

### Systemd (Arch Linux)

Arch PKGBUILDs are provided in `pkg/`. After building and installing:

```bash
# Enable and start the service
sudo systemctl enable --now rustorrent

# View logs
journalctl -u rustorrent -f
```

The systemd unit runs as a dedicated `rustorrent` user with hardened sandboxing, storing data in `/var/lib/rustorrent`.

### Docker (manual)

```dockerfile
FROM rust:1.85 AS build
WORKDIR /src
COPY . .
RUN npm install -g pnpm && cd frontend && pnpm install && pnpm build && cd ..
RUN cargo build --release --bin rustorrent

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y ca-certificates && rm -rf /var/lib/apt/lists/*
COPY --from=build /src/target/release/rustorrent /usr/bin/
ENV RUSTORRENT_DATA=/data
EXPOSE 8080
VOLUME /data
CMD ["rustorrent"]
```

## Benchmarks

Criterion benchmarks are available for critical paths:

```bash
cargo bench --bench piece_hashing
```

Covers SHA1 hashing throughput at various piece sizes, raw-bytes vs hex-string hash comparison, and piece selection algorithm performance.

## Project Layout

```
rustorrent/
├── src/
│   ├── main.rs            # Entry point, daemon startup
│   ├── config/            # AppConfig, themes, paths
│   ├── db/                # redb persistence layer
│   ├── web/               # Axum router, REST handlers, SSE
│   ├── torrent/           # Metadata parsing, piece management
│   ├── download/          # Download engine, peer wire protocol, trackers
│   ├── qbittorrent/       # qBittorrent fastresume + SQLite import
│   ├── nas/               # SMB/NFS/WebDAV connection management
│   └── scanner/           # File presence checking, hash verification
├── frontend/              # Svelte 5 + Vite + TailwindCSS v4 SPA
│   ├── src/
│   │   ├── components/    # Svelte UI components
│   │   └── lib/           # Stores, API client, SSE, utilities
│   ├── index.html         # Main app entry
│   └── login.html         # Login page entry
├── crates/
│   ├── rustorrent-mdns/   # mDNS-SD library + standalone listener CLI
│   └── rustorrent-rss/    # RSS feed parsing and subscriptions
├── benches/               # Criterion benchmarks
└── pkg/
    ├── rustorrent-git/        # Arch PKGBUILD + systemd units
    ├── rustorrent-mdns-git/
    └── rustorrent-rss-git/
```

## License

MIT -- Joseph R. Quinn <quinn.josephr@protonmail.com>
