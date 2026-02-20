# Rustorrent

A headless, NAS-deployable BitTorrent client with a built-in web UI.

Rustorrent is designed to run as a background service on a NAS or home server, exposing a modern browser-based interface on a configurable port. Configuration is persisted in an embedded [redb](https://github.com/cberner/redb) database, and completed downloads are announced to other Rustorrent instances on the local network via mDNS.

## Features

- **Headless operation** -- runs as a daemon with no desktop dependencies
- **Web UI** -- TailwindCSS dark-theme SPA served on a configurable port, with live updates over WebSocket
- **qBittorrent import** -- import torrents, categories, and metadata from an existing qBittorrent installation (fastresume + SQLite)
- **NAS storage** -- first-class support for SMB/CIFS, NFS, and WebDAV mount points
- **mDNS completion announcements** -- broadcasts completed torrents to the LAN so other instances can discover them in real time
- **Embedded database** -- all configuration and torrent state stored in redb (no external database required)
- **BitTorrent protocol** -- DHT, PeX, LPD, tracker announces (HTTP/UDP), and the peer wire protocol
- **File scanning** -- detects already-downloaded content and optionally verifies piece hashes
- **Single binary** -- the web UI is embedded at compile time; deploy one file and go

## Building

Requires **Rust 1.85+** (edition 2024).

```bash
# Debug build
cargo build --workspace

# Optimised release build (LTO, stripped)
cargo build --workspace --release
```

The workspace produces two binaries:

| Binary | Crate | Description |
|---|---|---|
| `rustorrent` | root | The torrent client + web server |
| `rustorrent-mdns` | `crates/rustorrent-mdns` | Standalone mDNS listener CLI |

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
| DHT | enabled |
| Peer Exchange | enabled |
| Auto-start new downloads | yes |

### Environment Variables

| Variable | Purpose | Default |
|---|---|---|
| `RUSTORRENT_DATA` | Data & database directory | `./data` |
| `RUST_LOG` | Tracing filter | `rustorrent=info,tower_http=info` |

## REST API

All endpoints are under `/api`. The web UI consumes these same routes.

| Method | Path | Description |
|---|---|---|
| `GET` | `/api/torrents` | List all torrents |
| `POST` | `/api/torrents` | Add torrent (multipart file or magnet) |
| `GET` | `/api/torrents/:hash` | Get single torrent |
| `DELETE` | `/api/torrents/:hash` | Remove torrent |
| `POST` | `/api/torrents/:hash/start` | Start/resume download |
| `POST` | `/api/torrents/:hash/pause` | Pause download |
| `POST` | `/api/torrents/:hash/recheck` | Re-verify piece hashes |
| `GET` | `/api/stats` | Global transfer statistics |
| `GET` | `/api/config` | Read configuration |
| `PUT` | `/api/config` | Update configuration |
| `POST` | `/api/import/qbittorrent` | Import from qBittorrent |
| `GET` | `/api/nas` | List NAS mounts |
| `POST` | `/api/nas` | Add NAS mount |
| `DELETE` | `/api/nas/:index` | Remove NAS mount |
| `GET` | `/ws` | WebSocket for live updates |

## mDNS Completion Announcements

When a torrent finishes, Rustorrent registers an mDNS-SD service instance under `_rustorrent._tcp.local.` with TXT records containing the info hash, torrent name, size, and timestamp. Any other Rustorrent instance (or the standalone `rustorrent-mdns` listener) on the same network will discover it automatically.

### Standalone Listener

The `rustorrent-mdns` binary can run independently on any machine to receive these announcements:

```bash
# Interactive output
rustorrent-mdns

# Machine-readable JSON (one object per line)
rustorrent-mdns --json

# Pipe into jq
rustorrent-mdns --json | jq '.name'
```

## Deployment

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
RUN cargo build --release --bin rustorrent

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y ca-certificates && rm -rf /var/lib/apt/lists/*
COPY --from=build /src/target/release/rustorrent /usr/bin/
ENV RUSTORRENT_DATA=/data
EXPOSE 8080
VOLUME /data
CMD ["rustorrent"]
```

## Project Layout

```
rustorrent/
├── src/
│   ├── main.rs            # Entry point, daemon startup
│   ├── config/            # AppConfig, themes, paths
│   ├── db/                # redb persistence layer
│   ├── web/               # Axum router, REST handlers, WebSocket
│   ├── torrent/           # Metadata parsing, piece management
│   ├── download/          # Download manager, peer wire protocol, trackers
│   ├── qbittorrent/       # qBittorrent fastresume + SQLite import
│   ├── nas/               # SMB/NFS/WebDAV connection management
│   └── scanner/           # File presence checking, hash verification
├── crates/
│   └── rustorrent-mdns/   # mDNS-SD library + standalone listener CLI
├── assets/
│   └── index.html         # Web UI SPA (embedded into binary)
└── pkg/
    ├── rustorrent-git/    # Arch PKGBUILD + systemd units
    └── rustorrent-mdns-git/
```

## License

MIT -- Joseph R. Quinn &lt;quinn.josephr@protonmail.com&gt;
