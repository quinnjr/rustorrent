# Design: Configurable upload/download speed caps

**Date:** 2026-10-28
**Status:** Awaiting approval
**Repo:** rustorrent (github.com/quinnjr/rustorrent)

## Intent and why

The app should let the operator cap how fast it transfers data, so it
doesn't saturate a home connection. Two scopes are wanted:

- a **global** cap across everything the app is doing at once, and
- an optional **per-torrent** cap on an individual torrent.

Both are speed caps (a rate), expressed to the user in **MB/s**.

Critically: the config already *has* `download_limit` / `upload_limit`
fields (bytes/sec, `0` = unlimited), the Settings modal already shows
them, and they persist and live-update into the engines — **but nothing
in the engine reads them.** They are dead knobs today. The core of this
work is building the enforcement that makes them real, then adding the
per-torrent scope and environment-variable configuration.

## Goals

- Enforce a **global download** and **global upload** speed cap across
  all active transfers combined.
- Enforce an optional **per-torrent** download/upload cap, combined with
  the global cap (both apply at once).
- Configurable from the **UI** in MB/s (global in Settings; per-torrent
  via a dialog opened from a torrent's actions).
- Configurable from **environment variables** for the global caps.
- **Live-updatable**: changing a limit in the UI takes effect without a
  restart (the config is already an `Arc<RwLock<_>>`).

## Non-goals

- Total / cumulative **volume** caps ("stop after N MB transferred").
  This feature is strictly about *speed*, not amount transferred.
- Per-torrent caps via environment variables (torrents are dynamic;
  env configures the global caps only).
- Per-peer fairness/priority, QoS, or scheduling by time of day.
- Alternative/"temporary" global speed modes (qBittorrent-style toggle).

## Anti-goals (would be a failure even if it "works")

- A cap that is wildly inaccurate — real sustained throughput must track
  the configured cap within a reasonable tolerance (target: within
  ~10–15% over a multi-second window), not 2–3× over.
- Throttling that can **stall or deadlock** a transfer — e.g. a bucket
  whose capacity is smaller than a single block, so a block is never
  admitted.
- Shipping another **dead knob**: enforcement must be covered by tests
  that prove bytes are actually rate-limited.

## Decisions already made (with the user)

1. **Unit:** MB/s, **decimal** (1 MB = 1,000,000 bytes). Stored
   internally as bytes/sec.
2. **Fields:** reuse the existing `download_limit` / `upload_limit`
   config fields (bytes/sec). The UI inputs accept MB/s and convert;
   no new global config fields, no migration.
3. **Per-torrent UI:** a small "Speed Limits" dialog opened from each
   torrent row's actions menu, with download/upload MB/s inputs
   (`0` = inherit / unlimited).

### Decisions made by the author (open to correction)

4. **Env vars:** `RUSTORRENT_DOWNLOAD_LIMIT_MB` and
   `RUSTORRENT_UPLOAD_LIMIT_MB`, global only, MB/s, `0`/empty =
   unlimited. Applied in `main.rs` as a startup override of the stored
   global config — same pattern as `RUSTORRENT_PORT`. A UI change later
   persists and applies live, but a set env var wins again on next
   restart.
5. **Interaction:** global and per-torrent apply simultaneously. A
   torrent's block waits on its per-torrent bucket (when set) *then* the
   global bucket. Per-torrent `0` = inherit (global only).
6. **Internal storage of per-torrent limits:** on `TorrentState` in
   redb, as `download_limit` / `upload_limit` (bytes/sec, `0` =
   inherit), both `#[serde(default)]` for backward compatibility.
7. **Download accuracy (user call):** sustained-average is the target.
   The download cap holds the average at the configured rate; brief
   transient overshoot is accepted when many peers are feeding at once
   (already-requested in-flight blocks arrive regardless). This keeps a
   single download enforcement point — we do **not** also throttle
   request issuance. The upload side is likewise sustained-average.
8. **Fairness under the global cap (author call):** a single
   mutex-guarded global bucket with rough FIFO admission is sufficient.
   Per-peer / per-torrent fairness is a non-goal; one busy torrent may
   take a larger share under a tight global cap, which is acceptable.

## Constraints

- `read_exact` is **not** cancellation-safe on `TcpStream`; the code
  deliberately avoids wrapping reads in `tokio::select!`. Throttling must
  therefore happen *between whole messages* (await the limiter before/
  after a complete block), never mid-read.
- Config is already `Arc<RwLock<DownloadConfig>>`, shared by
  `DownloadManager` into both engines; keep the live-update property.
- redb/serde changes must be backward compatible (`#[serde(default)]`).
- MB is decimal (×1,000,000).
- Frontend uses **pnpm** (not npm/yarn) and Svelte 5 + TS;
  `pnpm check` must pass.

## Current state (what exists, what's wired)

- `DownloadConfig { download_limit: u64, upload_limit: u64, .. }`
  (`src/download/mod.rs`) — bytes/sec, `0` = unlimited. Persisted,
  live-updated via `DownloadManager::set_config`, but **read nowhere**.
- Settings modal (`frontend/src/components/SettingsModal.svelte`) binds
  "Download/Upload Limit (B/s)" to those fields; `types.ts` declares
  them; `GET/POST /api/config` (`src/web/routes.rs`) carry them.
- `TorrentState` (`src/config/mod.rs`) has **no** per-torrent limit
  fields.
- Socket I/O (block level, 16 KiB blocks, `BLOCK_SIZE`):
  - **Download:** per-peer message loop in `src/download/download_engine.rs`
    handles incoming `Message::Piece { .. }` blocks.
  - **Upload:** `src/download/engine.rs` (`SeedingEngine`) serves
    `Message::Request` → `send_msg(Message::Piece { data })` and already
    tallies `entry.uploaded`, in both the inbound (`handle_incoming`) and
    outbound (`connect_to_peer`) serve paths.

## The design

### 1. Rate limiter (token bucket)

A small, self-contained async token-bucket limiter (no new crate; a
hand-rolled bucket keeps rates dynamic, testable, and dependency-free).

- Holds: current rate (bytes/sec), capacity (burst), available tokens,
  last-refill instant — behind a `Mutex` so it's shareable across tasks.
- `async fn acquire(&self, n: u64)`: refill by elapsed × rate, then if
  `n` tokens are available consume and return immediately; else sleep for
  the time needed to accrue them, then consume.
- **Rate `0` = unlimited:** `acquire` returns immediately, no locking
  cost worth worrying about.
- **Dynamic rate:** `set_rate(bytes_per_sec)` updates the rate live
  (called from `set_config` for globals, from the per-torrent API and on
  torrent load for per-torrent).
- **Capacity / stall-safety:** capacity = `max(rate × burst_window,
  2 × MAX_BLOCK)` so even a tiny cap can always eventually admit one
  block (prevents the deadlock anti-goal). `burst_window` ≈ 1s.
  *(Exact tolerance/window left to the builder; these are my defaults.)*

### 2. Where the limiters live

`DownloadManager` owns a `Bandwidth` holder (shared via `Arc`, like the
config):

- `global_down: Arc<Limiter>`, `global_up: Arc<Limiter>`.
- `per_torrent: Arc<RwLock<HashMap<InfoHash, TorrentLimiters>>>` where
  `TorrentLimiters { down: Arc<Limiter>, up: Arc<Limiter> }`.

Both engines are constructed from the manager, so they receive clones of
these `Arc`s (mirroring how `config_arc()` is already shared).

- Global rates set at construction from `DownloadConfig`, updated in
  `set_config`.
- Per-torrent entries created/updated when a torrent is added/restored
  (from `TorrentState`) and when the per-torrent API is called; removed
  when a torrent is removed.

### 3. Enforcement points

- **Download:** in `download_engine.rs`, when a `Message::Piece` block of
  `N` bytes is received, before continuing the request pipeline,
  `await` the torrent's download limiter (if present) then the global
  download limiter for `N` bytes. Awaiting naturally throttles how fast
  new block requests drain.
- **Upload:** in every `Request → send_msg(Message::Piece{data})` site
  (both serve paths in `engine.rs`, plus any serve path in
  `download_engine.rs`), `await` the torrent's upload limiter then the
  global upload limiter for `data.len()` bytes *before* sending.
- Order is torrent-then-global; since `acquire` sleeps, sustained
  throughput settles to the tighter of the two constraints.

**Verified implementation notes (from builder review):**

- **Normalize info-hash keys.** The per-torrent `HashMap<InfoHash, _>`
  must be keyed with `normalize_info_hash` consistently across the
  `:info_hash` route param, restore-on-load, and the engine lookup.
  Existing code normalizes everywhere; keying raw vs. normalized in one
  place would silently make the per-torrent knob dead (the exact
  anti-goal).
- **Resolve the per-torrent limiter once per peer session,** not on every
  16 KiB block, to avoid needless `RwLock<HashMap>` traffic in the hot
  loop.
- **Upload serve points are exactly two:** `engine.rs` `handle_incoming`
  (~line 333) and `connect_to_peer` (~line 885). The download engine's
  `Message::Request` arm rejects rather than serving, so there is no
  third upload site to gate.

### 4. Config / data model

- Global: **no change** to `DownloadConfig` (reuse existing fields).
- `TorrentState`: add `download_limit: u64` and `upload_limit: u64`
  (bytes/sec, `0` = inherit), both `#[serde(default)]`.

### 5. Environment variables (`main.rs`)

After `load_config()`, parse `RUSTORRENT_DOWNLOAD_LIMIT_MB` /
`RUSTORRENT_UPLOAD_LIMIT_MB` as `f64` MB/s; convert to bytes/sec
(`round`); override `app_config.download.{download,upload}_limit`.
Empty, `0`, or unparseable → treated as unset/unlimited (log a warning on
unparseable). Log when a limit is applied from env, matching the existing
env-override style.

### 6. API

- Global caps already flow through `GET/POST /api/config` (bytes/sec;
  frontend converts to/from MB/s). No backend change.
- **New:** `POST /api/torrents/:info_hash/limits` with body
  `{ "download_limit": <bytes_per_sec>, "upload_limit": <bytes_per_sec> }`
  (`0` = inherit). Handler: persist onto the `TorrentState` in redb,
  update the per-torrent limiter rate live, return the updated values.
- The torrent listing/info response must include each torrent's
  `download_limit` / `upload_limit` so the dialog can prefill. *(Builder:
  confirm the exact listing endpoint and add the two fields to its
  serialized shape and the TS type.)*

### 7. Frontend

- `SettingsModal.svelte`: relabel the two global inputs to **MB/s**, bind
  to MB/s working values, and convert to/from bytes/sec on load/save
  (×/÷ 1,000,000). `0` stays `0` (unlimited).
- New **Speed Limits** dialog reachable from a torrent row's actions
  menu: download/upload MB/s inputs (`0` = inherit/unlimited), prefilled
  from the torrent's current values, saving via the new endpoint.
- `types.ts`: add per-torrent limit fields to the torrent type.
- `pnpm check` must pass.

## Testing plan

- **Token bucket (unit):** sustained `acquire` over a shared limiter
  yields ≈ rate within tolerance; rate `0` imposes no delay; a block
  larger than one refill is still admitted (no stall); `set_rate` mid-run
  changes throughput; capacity floor ≥ one block.
- **Aggregate:** N concurrent tasks sharing one global limiter are capped
  in aggregate (proves global scope).
- **Conversion/env (unit):** MB/s↔bytes/sec; env parse for valid, empty,
  `0`, and garbage values.
- **Config (unit):** `TorrentState` roundtrip with the new fields;
  backward-compat deserialize of old state without them.
- **Frontend:** `pnpm check` (svelte-check + tsc) passes.

## Left to the builder

- Exact token-bucket tuning (tolerance, burst window) — defaults above.
- Whether per-torrent limiters are keyed/owned in the manager (preferred,
  recommended) vs engines.
- Exact torrent-listing endpoint to extend with the per-torrent fields,
  and the per-torrent limits REST path/shape (recommended above).
- UI dialog markup/styling to match the existing modal components.

## Process notes

- This repo uses git flow in a worktree (per global rules). Work happens
  on `feature/speed-limits` (branched from `origin/develop`) in
  `.worktrees/speed-limits`.
- No Jira (personal GitHub repo).
