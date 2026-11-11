# Speed Limits Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Enforce configurable global and per-torrent upload/download speed caps, configurable from the UI (MB/s) and environment variables.

**Architecture:** A hand-rolled async token-bucket `RateLimiter`. A `Bandwidth` holder owns two global limiters (down/up) plus a per-torrent map, and hands out `ThrottleHandle`s that await the per-torrent bucket then the global bucket. `DownloadManager` owns the `Bandwidth`; both engines reach it and `await` a handle around block-level socket I/O. Global caps reuse existing `DownloadConfig` fields (bytes/sec); per-torrent caps are stored on `TorrentState`.

**Tech Stack:** Rust (tokio, axum, redb), Svelte 5 + TypeScript + Vite (pnpm).

**Spec:** `docs/superpowers/specs/2026-10-28-speed-limits-design.md`

## Global Constraints

- MB is **decimal**: 1 MB = 1,000,000 bytes. All limits stored internally as **bytes/sec**; `0` = unlimited.
- Per-torrent `0` = inherit (global only). Per-torrent map keyed by `normalize_info_hash(hash)` **everywhere** (route param, restore, engine lookup).
- Config/engine live-update must be preserved: changing a limit applies without restart.
- redb/serde changes must be backward compatible (`#[serde(default)]`).
- Throttle only **between whole messages** (await the limiter before/after a complete block); never wrap `read_exact` in `select!`.
- Download & upload are **sustained-average**; a single enforcement point per direction (do not throttle request issuance).
- Fairness is a non-goal: one `Mutex`-guarded global bucket, rough FIFO.
- Frontend: **pnpm** only; `pnpm check` (svelte-check + tsc) must pass.
- Commit messages follow the repo convention (Conventional Commits, e.g. `feat:`), no Jira key (personal GitHub repo). End each commit message with the `Co-Authored-By` attribution line.

## Review Focus

- **Un-normalized per-torrent key** → the per-torrent knob silently does nothing (the anti-goal). Pinned in Task 2 (`set_torrent`/`torrent_rates` round-trip through `normalize_info_hash`).
- **Block larger than bucket capacity at a tiny cap** → transfer stalls forever. Pinned in Task 1 (`acquire` of a block > capacity still completes).
- **Env var set to garbage/negative** → must be treated as unlimited, never panic. Pinned in Task 5 (`parse_mb_per_sec`).
- **Limit changed positive→0 live** → becomes unlimited immediately. Pinned in Task 1 (`set_rate` to 0 removes delay).
- **Old `TorrentState` without the new fields** → deserializes to `0`/inherit. Pinned in Task 3 (backward-compat deserialize).

---

### Task 1: RateLimiter (token bucket)

**Files:**
- Create: `src/download/rate_limiter.rs`
- Modify: `src/download/mod.rs` (add `mod rate_limiter;` and `pub use rate_limiter::RateLimiter;`)
- Test: inline `#[cfg(test)]` module in `src/download/rate_limiter.rs`

**Interfaces:**
- Produces:
  - `RateLimiter::new(rate_bytes_per_sec: u64) -> RateLimiter`
  - `RateLimiter::set_rate(&self, rate_bytes_per_sec: u64)`
  - `async RateLimiter::acquire(&self, n: u64)`
  - `const MIN_CAPACITY_BYTES: u64 = 32 * 1024;` (≥ 2 × 16 KiB block)

**Design notes (algorithm the signature doesn't determine):**
- Internal `Mutex<Bucket>` where `Bucket { rate: f64, tokens: f64, capacity: f64, last: tokio::time::Instant }`.
- `capacity = max(rate * 1.0 /*burst secs*/, MIN_CAPACITY_BYTES as f64)`; recompute on `set_rate`.
- `acquire(n)`: if `rate == 0.0` return immediately. Else lock; refill `tokens = min(capacity, tokens + elapsed_secs * rate)`, update `last`; if `tokens >= n` subtract and return; else compute `wait = (n - tokens) / rate`, set `tokens = tokens - n` (may go negative, repaid by refill), drop lock, `tokio::time::sleep(wait)`. Clamp `n`'s effective debt so a single `n > capacity` still drains in bounded time (never deadlocks).
- Use `tokio::time` so tests can use `tokio::time::pause()`.

- [ ] **Step 1: Write failing tests**

```rust
// rate `0` imposes no delay
#[tokio::test(start_paused = true)]
async fn unlimited_does_not_block() {
    let l = RateLimiter::new(0);
    let start = tokio::time::Instant::now();
    for _ in 0..1000 { l.acquire(16 * 1024).await; }
    assert_eq!(start.elapsed(), std::time::Duration::ZERO);
}

// sustained throughput ≈ rate
#[tokio::test(start_paused = true)]
async fn sustained_rate_is_capped() {
    let rate = 1_000_000; // 1 MB/s
    let l = RateLimiter::new(rate);
    let start = tokio::time::Instant::now();
    // consume 5 MB in 16 KiB blocks
    for _ in 0..(5_000_000 / (16 * 1024)) { l.acquire(16 * 1024).await; }
    let secs = start.elapsed().as_secs_f64();
    assert!((4.0..=6.0).contains(&secs), "took {secs}s"); // ~5s ± capacity/burst
}

// a block larger than capacity still completes (no stall)
#[tokio::test(start_paused = true)]
async fn oversized_block_completes() {
    let l = RateLimiter::new(100_000); // tiny cap
    l.acquire(1_000_000).await; // 10x/sec worth; must return, not hang
}

// set_rate(0) makes it unlimited immediately
#[tokio::test(start_paused = true)]
async fn set_rate_to_zero_unblocks() {
    let l = RateLimiter::new(1_000);
    l.set_rate(0);
    let start = tokio::time::Instant::now();
    l.acquire(10_000_000).await;
    assert_eq!(start.elapsed(), std::time::Duration::ZERO);
}
```

- [ ] **Step 2: Run tests, verify they fail** — `cargo test rate_limiter` → FAIL (unresolved `RateLimiter`).
- [ ] **Step 3: Implement `RateLimiter` in `src/download/rate_limiter.rs`** per the design notes; register the module in `src/download/mod.rs`.
- [ ] **Step 4: Run tests, verify they pass** — `cargo test rate_limiter` → PASS.
- [ ] **Step 5: Commit** — `feat(download): add async token-bucket RateLimiter`.

---

### Task 2: Bandwidth holder + ThrottleHandle

**Files:**
- Create: `src/download/bandwidth.rs`
- Modify: `src/download/mod.rs` (`mod bandwidth;` + `pub use bandwidth::{Bandwidth, ThrottleHandle};`)
- Test: inline `#[cfg(test)]` in `src/download/bandwidth.rs`

**Interfaces:**
- Consumes: `RateLimiter` (Task 1), `normalize_info_hash` (`crate::download::normalize_info_hash`).
- Produces:
  - `Bandwidth::new(global_down_bps: u64, global_up_bps: u64) -> Arc<Bandwidth>`
  - `Bandwidth::set_global(&self, down_bps: u64, up_bps: u64)`
  - `async Bandwidth::set_torrent(&self, info_hash: &str, down_bps: u64, up_bps: u64)`
  - `async Bandwidth::remove_torrent(&self, info_hash: &str)`
  - `async Bandwidth::torrent_rates(&self, info_hash: &str) -> (u64, u64)` (down, up; `(0,0)` if unset)
  - `async Bandwidth::download_handle(&self, info_hash: &str) -> ThrottleHandle`
  - `async Bandwidth::upload_handle(&self, info_hash: &str) -> ThrottleHandle`
  - `async ThrottleHandle::consume(&self, n: u64)` — awaits the per-torrent limiter then the global limiter.

**Design notes:**
- Fields: `global_down: Arc<RateLimiter>`, `global_up: Arc<RateLimiter>`, `per_torrent: RwLock<HashMap<String, TorrentLimiters>>` where `TorrentLimiters { down: Arc<RateLimiter>, up: Arc<RateLimiter> }`.
- `#[derive(Clone)] ThrottleHandle { torrent: Arc<RateLimiter>, global: Arc<RateLimiter> }`; `consume` takes `&self`, so a single handle is shared/cloned across a torrent's peer tasks.
- **Stable Arc for live updates:** the global limiter Arcs are created once in `new` and never replaced; `set_global` calls `set_rate` on them. `set_torrent` likewise **mutates the existing entry's limiters in place via `set_rate`** when present, inserting a new `TorrentLimiters` only when absent. `*_handle` inserts a fresh `(0,0)` entry if absent, so the resolved `Arc<RateLimiter>` stays identity-stable and a later `set_torrent`/`set_global` reaches sessions already holding a handle.
- All map access keys through `normalize_info_hash`.

- [ ] **Step 1: Write failing tests**

```rust
#[tokio::test]
async fn set_and_get_torrent_rates_normalizes_key() {
    let bw = Bandwidth::new(0, 0);
    bw.set_torrent("ABCDEF", 1_000_000, 2_000_000).await;
    // look up with differently-cased/normalized form → same entry
    let (d, u) = bw.torrent_rates("abcdef").await;
    assert_eq!((d, u), (1_000_000, 2_000_000));
}

#[tokio::test]
async fn remove_torrent_clears_rates() {
    let bw = Bandwidth::new(0, 0);
    bw.set_torrent("aa", 5, 5).await;
    bw.remove_torrent("aa").await;
    assert_eq!(bw.torrent_rates("aa").await, (0, 0));
}

#[tokio::test(start_paused = true)]
async fn handle_consume_respects_tighter_global() {
    let bw = Bandwidth::new(1_000_000, 0); // global down 1MB/s, torrent unlimited
    let h = bw.download_handle("aa").await;
    let start = tokio::time::Instant::now();
    for _ in 0..(2_000_000 / (16*1024)) { h.consume(16*1024).await; }
    assert!(start.elapsed().as_secs_f64() >= 1.0);
}
```

- [ ] **Step 2: Run tests, verify fail** — `cargo test bandwidth` → FAIL.
- [ ] **Step 3: Implement `Bandwidth`, `TorrentLimiters`, `ThrottleHandle`** in `src/download/bandwidth.rs`; register module.
- [ ] **Step 4: Run tests, verify pass** — `cargo test bandwidth` → PASS.
- [ ] **Step 5: Commit** — `feat(download): add Bandwidth holder with per-torrent limiters`.

---

### Task 3: Per-torrent limit fields on `TorrentState`

**Files:**
- Modify: `src/config/mod.rs` (`TorrentState` struct ~408-433; add tests near existing `torrent_state` test module ~676)

**Interfaces:**
- Produces: `TorrentState.download_limit: u64`, `TorrentState.upload_limit: u64` (bytes/sec, `0` = inherit), both `#[serde(default)]`.

- [ ] **Step 1: Write failing tests** (in `mod torrent_state`):

```rust
#[test]
fn test_torrent_state_limits_roundtrip() {
    let mut s = create_test_state();
    s.download_limit = 1_000_000;
    s.upload_limit = 2_000_000;
    let json = serde_json::to_string(&s).unwrap();
    let back: TorrentState = serde_json::from_str(&json).unwrap();
    assert_eq!(back.download_limit, 1_000_000);
    assert_eq!(back.upload_limit, 2_000_000);
}

#[test]
fn test_torrent_state_limits_backward_compat() {
    // JSON written before these fields existed
    let json = r#"{"info_hash":"abc","name":"n","save_path":"/d","torrent_file":null,
      "added_at":0,"completed":false,"downloaded":0,"uploaded":0,"category":null,"tags":[]}"#;
    let s: TorrentState = serde_json::from_str(json).unwrap();
    assert_eq!(s.download_limit, 0);
    assert_eq!(s.upload_limit, 0);
}
```
(Also set the two new fields to `0` in the existing `create_test_state()` and `test_torrent_state_optional_fields` literals so they compile.)

- [ ] **Step 2: Run, verify fail** — `cargo test torrent_state` → FAIL (missing fields).
- [ ] **Step 3: Add the two `#[serde(default)]` `u64` fields to `TorrentState`.**
- [ ] **Step 4: Run, verify pass** — `cargo test torrent_state` → PASS.
- [ ] **Step 5: Commit** — `feat(config): add per-torrent speed-limit fields to TorrentState`.

---

### Task 4: Wire `Bandwidth` into `DownloadManager`

**Files:**
- Modify: `src/download/manager.rs` (struct ~135-157, `new` ~161-185, `add_torrent` ~217, `restore_torrent` ~364, `remove`/delete path, `set_config` ~727-731)
- Test: inline `#[cfg(test)]` in `src/download/manager.rs`

**Interfaces:**
- Consumes: `Bandwidth` (Task 2), `TorrentState` limit fields (Task 3).
- Produces:
  - `DownloadManager::bandwidth(&self) -> Arc<Bandwidth>`
  - `async DownloadManager::set_torrent_limits(&self, info_hash: &str, down_bps: u64, up_bps: u64)` (updates the in-memory `Bandwidth` only; DB persistence is the route's job, Task 7)

**Steps:**
- Add field `bandwidth: Arc<Bandwidth>`; in `new`, `Bandwidth::new(config.download_limit, config.upload_limit)`.
- In `set_config`, after storing, call `self.bandwidth.set_global(cfg.download_limit, cfg.upload_limit)`.
- In `restore_torrent`, after inserting, `self.bandwidth.set_torrent(&info_hash, state.download_limit, state.upload_limit).await`.
- In the torrent-removal path, `self.bandwidth.remove_torrent(info_hash).await`.
- `add_torrent` for brand-new torrents: no call needed (defaults to inherit); optional explicit `set_torrent(hash,0,0)` for clarity.

- [ ] **Step 1: Write failing tests**

```rust
#[tokio::test]
async fn manager_seeds_global_rates_from_config() {
    let mut cfg = DownloadConfig::default();
    cfg.download_limit = 1_000_000;
    cfg.upload_limit = 2_000_000;
    let m = DownloadManager::new(cfg);
    let h = m.bandwidth().download_handle("x").await; // exists, no panic
    let _ = h; // global limiter constructed at the configured rate
}

#[tokio::test]
async fn set_config_updates_global_rates() {
    let m = DownloadManager::new(DownloadConfig::default());
    let mut cfg = DownloadConfig::default();
    cfg.download_limit = 500_000;
    m.set_config(cfg).await;
    // no direct getter; assert via torrent_rates unaffected + no panic
    assert_eq!(m.bandwidth().torrent_rates("none").await, (0, 0));
}

#[tokio::test]
async fn set_torrent_limits_round_trips() {
    let m = DownloadManager::new(DownloadConfig::default());
    m.set_torrent_limits("AA", 10, 20).await;
    assert_eq!(m.bandwidth().torrent_rates("aa").await, (10, 20));
}
```
(If `DownloadConfig` field reads behind the limiter aren't observable, these tests assert construction + `set_torrent_limits` behavior; that is sufficient — rate enforcement itself is proven in Tasks 1–2.)

- [ ] **Step 2: Run, verify fail** — `cargo test --lib manager` (or `cargo test manager`) → FAIL.
- [ ] **Step 3: Implement the field, constructor, `bandwidth()`, `set_torrent_limits`, and the `set_config`/`restore_torrent`/`remove` hooks.**
- [ ] **Step 4: Run, verify pass.**
- [ ] **Step 5: Commit** — `feat(download): own Bandwidth in DownloadManager and sync limits`.

---

### Task 5: Environment-variable overrides (global)

**Files:**
- Modify: `src/config/mod.rs` (add `parse_mb_per_sec` helper + tests)
- Modify: `src/main.rs` (apply overrides after `load_config`, ~line 61, before `DownloadManager::new` at ~94)
- Modify: `CLAUDE.md` + `AGENTS.md` env-var tables (add the two vars)

**Interfaces:**
- Produces: `pub fn parse_mb_per_sec(raw: &str) -> Option<u64>` in `config` — parses decimal MB/s to bytes/sec; returns `None` for empty/`0`/unparseable/negative.

- [ ] **Step 1: Write failing tests** (in `config` tests):

```rust
#[test]
fn test_parse_mb_per_sec() {
    assert_eq!(parse_mb_per_sec("5"), Some(5_000_000));
    assert_eq!(parse_mb_per_sec("2.5"), Some(2_500_000));
    assert_eq!(parse_mb_per_sec(""), None);
    assert_eq!(parse_mb_per_sec("0"), None);
    assert_eq!(parse_mb_per_sec("-3"), None);
    assert_eq!(parse_mb_per_sec("abc"), None);
}
```

- [ ] **Step 2: Run, verify fail** — `cargo test parse_mb_per_sec` → FAIL.
- [ ] **Step 3: Implement `parse_mb_per_sec`.** Then in `main.rs`, after loading config: for `RUSTORRENT_DOWNLOAD_LIMIT_MB` / `RUSTORRENT_UPLOAD_LIMIT_MB`, if `env::var` is `Ok`, set `app_config.download.download_limit` / `upload_limit` to `parse_mb_per_sec(..).unwrap_or(0)` and `tracing::info!` the applied cap (warn on a non-empty value that failed to parse). Mirror the existing `RUSTORRENT_PORT` block style.
- [ ] **Step 4: Run, verify pass** — `cargo test parse_mb_per_sec` → PASS; `cargo build`.
- [ ] **Step 5: Commit** — `feat(config): add RUSTORRENT_{DOWNLOAD,UPLOAD}_LIMIT_MB env overrides`.

---

### Task 6: Enforce caps at the socket I/O points

**Files:**
- Modify: `src/download/download_engine.rs` (`TorrentSession` struct ~1042, `new` ~1073, the per-peer message loop containing the `Message::Piece` arm; `TorrentSession::new` call site in `run`)
- Modify: `src/download/engine.rs` (`SeedingEngine` struct ~72 + `new` ~95; thread `Arc<Bandwidth>` through `accept_loop`→`handle_incoming` and `announce_loop`→`connect_to_peer`; both `Request → send_msg(Piece)` sites at ~330 and ~845)
- Modify: `src/main.rs` (`SeedingEngine::new` call ~267 — pass `download_manager.bandwidth()`)

**Interfaces:**
- Consumes: `DownloadManager::bandwidth()` (Task 4); `Bandwidth::{download_handle, upload_handle}` and `ThrottleHandle::consume` (Task 2).

**Steps — download side:**
- Add field `download_handle: ThrottleHandle` to `TorrentSession`; add a param to `TorrentSession::new`. At the `new` call site in `DownloadEngine::run`, pass `self.download_manager.bandwidth().download_handle(&info_hash).await`.
- In the per-peer message loop, in the `Message::Piece { .. }` arm, after the block is accepted/written, `self.download_handle.consume(block_len as u64).await;` (resolve-once: the handle lives on `&self`, shared by all this torrent's peer tasks).

**Steps — upload side:**
- Add field `bandwidth: Arc<Bandwidth>` to `SeedingEngine`; add the param to `new`; clone it into `accept_loop` and `announce_loop`, and forward into `handle_incoming` / `connect_to_peer`.
- In each serve function, resolve `let up = bandwidth.upload_handle(&entry.info_hash).await;` once before the message loop. In the `Request → send_msg(Piece)` arm, call `up.consume(bytes).await;` immediately **before** `send_msg(.. Message::Piece ..)`.

- [ ] **Step 1: Adjust/extend tests** — enforcement correctness is already proven by Tasks 1–2; this task has no new unit test (live sockets). Add/keep a compile-level guard: `cargo test` still green.
- [ ] **Step 2: Implement download-side throttle** in `download_engine.rs`.
- [ ] **Step 3: Implement upload-side threading + throttle** in `engine.rs` and update the `main.rs` call site.
- [ ] **Step 4: Verify** — `cargo build --workspace` and `cargo test` → PASS (no regressions).
- [ ] **Step 5: Commit** — `feat(download): enforce global and per-torrent speed caps at block I/O`.

---

### Task 7: Per-torrent limits API + expose on `TorrentInfo`

**Files:**
- Modify: `src/web/routes.rs` (`TorrentInfo` struct ~141 + `From` impl ~168; `list_torrents` ~213; `get_torrent`; add handler `set_torrent_limits`)
- Modify: `src/web/mod.rs` (register `POST /api/torrents/{hash}/limits`)

**Interfaces:**
- Consumes: `AppState.download_manager` (+ `.bandwidth()`), `AppState.db` (`get_torrent_state`/`save_torrent_state`), `DownloadManager::set_torrent_limits` (Task 4).
- Produces: `TorrentInfo.download_limit: u64`, `TorrentInfo.upload_limit: u64` (bytes/sec).

**Steps:**
- Add the two fields to `TorrentInfo`; set them to `0` in the `From<&ManagedTorrent>` impl. In `list_torrents` and `get_torrent`, after building each `TorrentInfo`, fill the two fields from `state.download_manager.bandwidth().torrent_rates(&info_hash).await`.
- Add request type `struct SetLimitsRequest { download_limit: u64, upload_limit: u64 }` and handler `set_torrent_limits(State, Path(hash), Json(req))`: load `TorrentState` via `db.get_torrent_state`; if present, set the two fields and `db.save_torrent_state`; call `download_manager.set_torrent_limits(&hash, req.download_limit, req.upload_limit).await`; return the applied `{download_limit, upload_limit}` as JSON. 404 if no such torrent state.
- Register the route after the other `/api/torrents/{hash}/…` routes in `web/mod.rs`.

- [ ] **Step 1: Write failing test** — DB-level round-trip proving the persisted shape (handler glue is thin and covered by Task 4's `set_torrent_limits` + Task 3's serde tests):

```rust
// in src/db tests
#[test]
fn test_torrent_state_persists_limits() {
    let (db, _tmp) = test_db();
    let mut s = sample_state("hh");
    s.download_limit = 1_000_000;
    s.upload_limit = 500_000;
    db.save_torrent_state(&s).unwrap();
    let got = db.get_torrent_state("hh").unwrap().unwrap();
    assert_eq!((got.download_limit, got.upload_limit), (1_000_000, 500_000));
}
```
(Use the existing db test helpers/fixtures; match their naming.)

- [ ] **Step 2: Run, verify fail** → FAIL.
- [ ] **Step 3: Implement the fields, population, handler, and route.**
- [ ] **Step 4: Verify** — `cargo test` and `cargo build` → PASS.
- [ ] **Step 5: Commit** — `feat(web): per-torrent speed-limit endpoint and TorrentInfo fields`.

---

### Task 8: Settings modal — global limits in MB/s

**Files:**
- Modify: `frontend/src/components/SettingsModal.svelte` (inputs ~205-219, load ~43-44, save ~69-70)
- Modify: `frontend/src/lib/utils.ts` (add conversion helpers)

**Interfaces:**
- Produces: `bytesPerSecToMbps(n: number): number` and `mbpsToBytesPerSec(n: number): number` in `utils.ts` (decimal, ÷/×1e6; `0 → 0`).

**Steps:**
- Add the two helpers to `utils.ts`.
- In `SettingsModal.svelte`: relabel both inputs to "Download/Upload Limit (MB/s, 0 = unlimited)"; on load set `downloadLimit = bytesPerSecToMbps($config.download?.download_limit ?? 0)` (same for upload); on save set `updated.download.download_limit = mbpsToBytesPerSec(Number(downloadLimit) || 0)` (same for upload). Use `step="0.1"` on the inputs.

- [ ] **Step 1: Implement helpers + modal changes.**
- [ ] **Step 2: Verify** — `cd frontend && pnpm check` → no errors.
- [ ] **Step 3: Commit** — `feat(frontend): show global speed limits in MB/s`.

---

### Task 9: Per-torrent Speed Limits dialog

**Files:**
- Create: `frontend/src/components/SpeedLimitsModal.svelte`
- Modify: `frontend/src/App.svelte` (`let speedLimitsOpen = false;`; `handleShowModal` add `else if (modal === "speedLimitsModal") speedLimitsOpen = true;`; render `<SpeedLimitsModal bind:open={speedLimitsOpen} on:close={() => (speedLimitsOpen = false)} />`)
- Modify: `frontend/src/components/DetailPanel.svelte` (add a "Speed Limits" button next to the Edit button ~195, dispatching `"speedLimitsModal"`)
- Modify: `frontend/src/lib/types.ts` (`TorrentInfo`: add `download_limit: number; upload_limit: number;`)

**Interfaces:**
- Consumes: `POST /api/torrents/{hash}/limits` (Task 7); stores `selectedHash`, `torrents`; `fetchTorrents` from `lib/data`; conversion helpers from `utils.ts` (Task 8).

**Steps:**
- Model `SpeedLimitsModal.svelte` on `EditTorrentModal.svelte`: `export let open`; derive `selectedTorrent` from `$selectedHash`/`$torrents`; when opened, prefill `downloadMbps = bytesPerSecToMbps(selectedTorrent.download_limit)` and upload likewise; on submit, `api("/api/torrents/${hash}/limits", { method: "POST", body: JSON.stringify({ download_limit: mbpsToBytesPerSec(...), upload_limit: mbpsToBytesPerSec(...) }) })`, then `fetchTorrents()` and `dispatch("close")`. Inputs labeled "MB/s (0 = inherit / unlimited)".
- Add the two fields to the `TorrentInfo` TS interface.

- [ ] **Step 1: Implement the component, wiring, button, and type.**
- [ ] **Step 2: Verify** — `cd frontend && pnpm check` → no errors.
- [ ] **Step 3: Commit** — `feat(frontend): per-torrent Speed Limits dialog`.

---

### Task 10: Full verification

- [ ] **Step 1:** `cargo build --workspace` → success.
- [ ] **Step 2:** `cargo test` → all pass.
- [ ] **Step 3:** `cd frontend && pnpm install && pnpm check && pnpm build` → success.
- [ ] **Step 4:** Manual smoke (optional, via `superpowers:run` or `/run`): set a global cap in Settings, set a per-torrent cap from the dialog, confirm they round-trip and persist across restart; set `RUSTORRENT_DOWNLOAD_LIMIT_MB=5` and confirm the log line and that Settings reflects it.
- [ ] **Step 5:** No commit (verification only); proceed to code review / finishing the branch.
