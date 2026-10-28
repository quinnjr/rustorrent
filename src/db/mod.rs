//! Embedded database layer using redb
//!
//! Stores all persistent application state: configuration, torrent states,
//! and NAS configurations. Designed for headless NAS deployment where
//! a single file database is ideal.
//!
//! ## Torrent storage layout (split tables)
//!
//! Heavy, immutable per-torrent metadata (`piece_hashes` + `files`) lives in
//! `torrent_meta`, keyed by info_hash; the frequently-mutated lightweight
//! `TorrentState` lives in `torrents`. This keeps scalar updates (progress,
//! ratio, category) from re-serializing a multi-MB piece-hash blob on every
//! save. Pre-split records that still carry the heavy fields inline are read
//! correctly and migrated into `torrent_meta` the next time they are saved
//! (lazy, atomic — see [`write_state_split`]).
//!
//! **Downgrade caveat:** this migration is forward-only. Once a record has
//! been split, a pre-split binary (which never opens `torrent_meta`) would
//! read the lightweight record as having no piece hashes and would need to
//! re-fetch/re-verify them. Don't run an older binary against a migrated DB.

use anyhow::{Context, Result};
use redb::{Database, ReadableTable, TableDefinition};
use std::path::Path;
use std::sync::Arc;

use crate::config::{AppConfig, TorrentState};
use crate::torrent::{FileInfo, TorrentMetadata};

/// Table for application configuration (key -> JSON bytes)
const CONFIG_TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new("config");

/// Table for torrent states (info_hash -> JSON bytes). Since the split, the
/// stored `TorrentState` here has its heavy `piece_hashes`/`files` stripped —
/// those live in [`TORRENT_META_TABLE`]. Pre-split records still carry them
/// inline and read correctly until re-saved (lazy migration).
const TORRENT_TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new("torrents");

/// Table for the heavy, immutable per-torrent metadata (`piece_hashes` +
/// `files`), keyed by info_hash. Split out so that frequent scalar updates
/// (progress, ratio, category) never re-serialize a multi-MB piece-hash blob.
const TORRENT_META_TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new("torrent_meta");

/// The main configuration key
const APP_CONFIG_KEY: &str = "app_config";

/// Key under which a corrupt/unreadable config blob is preserved so it is
/// not silently overwritten when the daemon falls back to defaults.
const APP_CONFIG_BACKUP_KEY: &str = "app_config.corrupt_backup";

/// Key storing the on-disk schema version (in `CONFIG_TABLE`).
const SCHEMA_VERSION_KEY: &str = "schema_version";

/// Current schema version. Bumped to 2 with the split-table storage layout
/// (`torrent_meta`). A binary opening a DB whose stored version is *higher*
/// than this warns loudly, since a forward-only migration (e.g. the split)
/// means an older binary would read migrated records as hash-less.
const CURRENT_SCHEMA_VERSION: u32 = 2;

/// Application database backed by redb
pub struct AppDatabase {
    db: Database,
}

impl AppDatabase {
    /// Open or create the database at the given path
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();

        // Ensure parent directory exists
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).with_context(|| {
                format!("Failed to create database directory: {}", parent.display())
            })?;
        }

        let db = Database::create(path)
            .with_context(|| format!("Failed to open database: {}", path.display()))?;

        let app_db = Self { db };

        // Initialize tables
        app_db.init_tables()?;
        app_db.check_and_set_schema_version()?;

        Ok(app_db)
    }

    /// Create tables if they don't exist
    fn init_tables(&self) -> Result<()> {
        let write_txn = self.db.begin_write()?;
        {
            let _ = write_txn.open_table(CONFIG_TABLE)?;
            let _ = write_txn.open_table(TORRENT_TABLE)?;
            let _ = write_txn.open_table(TORRENT_META_TABLE)?;
        }
        write_txn.commit()?;
        Ok(())
    }

    /// Warn loudly if the DB was written by a newer schema, then stamp the
    /// current version. Turns a silent, data-loss-inducing downgrade into a
    /// visible operator warning.
    fn check_and_set_schema_version(&self) -> Result<()> {
        let write_txn = self.db.begin_write()?;
        {
            let mut table = write_txn.open_table(CONFIG_TABLE)?;
            let stored = table.get(SCHEMA_VERSION_KEY)?.and_then(|v| {
                std::str::from_utf8(v.value())
                    .ok()
                    .and_then(|s| s.parse::<u32>().ok())
            });
            if let Some(v) = stored {
                if v > CURRENT_SCHEMA_VERSION {
                    tracing::warn!(
                        "Database schema version {} is newer than this binary supports ({}). \
                         Torrent metadata written by the newer version may load as hash-less \
                         and trigger re-verification. Running an older binary against a \
                         migrated database is not supported.",
                        v,
                        CURRENT_SCHEMA_VERSION
                    );
                }
            }
            table.insert(
                SCHEMA_VERSION_KEY,
                CURRENT_SCHEMA_VERSION.to_string().as_bytes(),
            )?;
        }
        write_txn.commit()?;
        Ok(())
    }

    // ── Configuration ─────────────────────────────────────────────

    /// Load application configuration, or return default if not stored
    pub fn load_config(&self) -> Result<AppConfig> {
        let read_txn = self.db.begin_read()?;
        let table = read_txn.open_table(CONFIG_TABLE)?;

        match table.get(APP_CONFIG_KEY)? {
            Some(value) => {
                let bytes = value.value();
                match serde_json::from_slice::<AppConfig>(bytes) {
                    Ok(config) => Ok(config),
                    Err(e) => {
                        // Rather than crash-loop on a corrupt/forward-incompatible
                        // config blob, preserve the raw bytes under a backup key
                        // and start from defaults so the service stays up.
                        tracing::error!(
                            "Config is unreadable ({}); backing it up and starting with defaults",
                            e
                        );
                        let raw = bytes.to_vec();
                        drop(value);
                        drop(table);
                        drop(read_txn);
                        if let Err(be) = self.backup_raw_config(&raw) {
                            tracing::warn!("Failed to back up corrupt config: {}", be);
                        }
                        Ok(AppConfig::default())
                    }
                }
            }
            None => Ok(AppConfig::default()),
        }
    }

    /// Preserve a corrupt config blob under a backup key for later recovery.
    fn backup_raw_config(&self, raw: &[u8]) -> Result<()> {
        let write_txn = self.db.begin_write()?;
        {
            let mut table = write_txn.open_table(CONFIG_TABLE)?;
            table.insert(APP_CONFIG_BACKUP_KEY, raw)?;
        }
        write_txn.commit()?;
        Ok(())
    }

    /// Save application configuration
    pub fn save_config(&self, config: &AppConfig) -> Result<()> {
        let bytes = serde_json::to_vec(config).context("Failed to serialize configuration")?;

        let write_txn = self.db.begin_write()?;
        {
            let mut table = write_txn.open_table(CONFIG_TABLE)?;
            table.insert(APP_CONFIG_KEY, bytes.as_slice())?;
        }
        write_txn.commit()?;

        Ok(())
    }

    // ── Torrent States ────────────────────────────────────────────

    /// Report, for every stored torrent, whether its record has a non-empty
    /// `piece_hashes` array — in a single read transaction, using a cheap raw
    /// substring probe instead of fully deserializing each (multi-MB) record.
    ///
    /// Returns `(info_hash, has_piece_hashes)` pairs.
    pub fn scan_piece_hash_presence(&self) -> Result<Vec<(String, bool)>> {
        let read_txn = self.db.begin_read()?;
        let table = read_txn.open_table(TORRENT_TABLE)?;
        let meta_table = read_txn.open_table(TORRENT_META_TABLE)?;

        // Since the split, hashes usually live in the meta table; a pre-split
        // record may still carry them inline. Collect meta keys that hold a
        // non-empty hash array, then a torrent has hashes if either source does.
        let meta_with_hashes: std::collections::HashSet<String> = {
            let mut s = std::collections::HashSet::new();
            // Skip (rather than abort on) a bad meta page so one corrupt entry
            // in the newly-added table can't blind the whole diagnostic scan.
            for entry in meta_table.iter()?.flatten() {
                let (k, v) = entry;
                if record_has_piece_hashes(v.value()) {
                    s.insert(k.value().to_string());
                }
            }
            s
        };

        let mut out = Vec::new();
        for entry in table.iter()? {
            let (key, value) = entry?;
            let k = key.value().to_string();
            let has = record_has_piece_hashes(value.value()) || meta_with_hashes.contains(&k);
            out.push((k, has));
        }
        Ok(out)
    }

    /// Load all persisted torrent states with minimal memory footprint.
    ///
    /// Uses lightweight "bulk" deserialization structs that tell serde to
    /// skip `piece_hashes` and `files` entirely.  The database stores
    /// piece hashes as JSON arrays of 20-element byte arrays — for 2000+
    /// torrents this can total hundreds of megabytes.  By using
    /// `#[serde(skip)]`, serde_json tokenises past those fields without
    /// allocating any Rust data structures, dramatically reducing both
    /// peak memory and CPU time.
    ///
    /// The download engine lazily reloads full metadata from the
    /// database (via [`load_torrent_state`]) for the small number of
    /// torrents that are actively downloading at any given time.
    pub fn load_torrent_states(&self) -> Result<Vec<TorrentState>> {
        let read_txn = self.db.begin_read()?;
        let table = read_txn.open_table(TORRENT_TABLE)?;

        let mut states = Vec::new();
        let mut skipped = 0usize;
        let iter = table.iter()?;
        for entry in iter {
            let (key, value) = entry?;
            match serde_json::from_slice::<BulkTorrentState>(value.value()) {
                Ok(bulk) => states.push(bulk.into_torrent_state()),
                Err(e) => {
                    // A single corrupt/incompatible record must not prevent the
                    // whole daemon from starting — log it and carry on so the
                    // remaining thousands of torrents stay available.
                    skipped += 1;
                    tracing::error!("Skipping unreadable torrent record {}: {}", key.value(), e);
                }
            }
        }
        if skipped > 0 {
            tracing::warn!(
                "Skipped {} unreadable torrent record(s) during load",
                skipped
            );
        }

        Ok(states)
    }

    /// Load a single torrent state by info hash with full metadata.
    ///
    /// The lightweight record in `TORRENT_TABLE` has `piece_hashes`/`files`
    /// stripped (post-split); this hydrates them from `TORRENT_META_TABLE`.
    /// Pre-split records that still carry them inline are returned as-is.
    pub fn load_torrent_state(&self, info_hash: &str) -> Result<Option<TorrentState>> {
        let read_txn = self.db.begin_read()?;
        let table = read_txn.open_table(TORRENT_TABLE)?;
        let mut state: TorrentState = match table.get(info_hash)? {
            Some(value) => serde_json::from_slice(value.value())
                .context("Failed to deserialize torrent state")?,
            None => return Ok(None),
        };

        // Hydrate heavy fields from the meta table when the main record is
        // stripped (a pre-split record already has them inline, so this is a
        // no-op for it).
        let needs_hydrate = state
            .metadata
            .as_ref()
            .is_some_and(|m| m.piece_hashes.is_empty() || m.files.is_empty());
        if needs_hydrate {
            let meta_table = read_txn.open_table(TORRENT_META_TABLE)?;
            if let Some(hv) = meta_table.get(info_hash)? {
                // A corrupt meta blob must not make the torrent unloadable —
                // piece hashes are re-derivable. Log and return the un-hydrated
                // state, consistent with the bulk loader's skip-and-continue.
                if let Err(e) = hydrate_state(&mut state, hv.value()) {
                    tracing::error!(
                        "Corrupt piece-hash meta for {}; returning un-hydrated state: {}",
                        info_hash,
                        e
                    );
                }
            }
        }
        Ok(Some(state))
    }

    /// Save a single torrent state.
    ///
    /// Heavy `piece_hashes`/`files` are written once to `TORRENT_META_TABLE`;
    /// the lightweight remainder goes to `TORRENT_TABLE`. A stripped incoming
    /// copy (bulk-restored torrent) never clobbers the stored hashes: they are
    /// preserved in the meta table, migrating there from a pre-split inline
    /// record if necessary — all within one atomic transaction.
    pub fn save_torrent_state(&self, state: &TorrentState) -> Result<()> {
        let write_txn = self.db.begin_write()?;
        {
            let mut torrent_table = write_txn.open_table(TORRENT_TABLE)?;
            let mut meta_table = write_txn.open_table(TORRENT_META_TABLE)?;
            write_state_split(&mut torrent_table, &mut meta_table, state)?;
        }
        write_txn.commit()?;
        Ok(())
    }

    /// Remove a torrent state (and its heavy metadata) by info hash
    pub fn remove_torrent_state(&self, info_hash: &str) -> Result<()> {
        let write_txn = self.db.begin_write()?;
        {
            write_txn.open_table(TORRENT_TABLE)?.remove(info_hash)?;
            write_txn
                .open_table(TORRENT_META_TABLE)?
                .remove(info_hash)?;
        }
        write_txn.commit()?;
        Ok(())
    }

    /// Save multiple torrent states in a single transaction.
    ///
    /// Applies the same heavy/light split as [`save_torrent_state`] to every
    /// record within one commit.
    pub fn save_torrent_states(&self, states: &[TorrentState]) -> Result<()> {
        let write_txn = self.db.begin_write()?;
        {
            let mut torrent_table = write_txn.open_table(TORRENT_TABLE)?;
            let mut meta_table = write_txn.open_table(TORRENT_META_TABLE)?;
            for state in states {
                write_state_split(&mut torrent_table, &mut meta_table, state)?;
            }
        }
        write_txn.commit()?;
        Ok(())
    }

    /// Get a single torrent state by info hash (hydrated, same as
    /// [`load_torrent_state`]).
    pub fn get_torrent_state(&self, info_hash: &str) -> Result<Option<TorrentState>> {
        self.load_torrent_state(info_hash)
    }

    /// Compact the database (reclaim space).
    ///
    /// redb is copy-on-write, so the file only ever grows as records are
    /// rewritten; compaction reclaims the garbage pages. Requires exclusive
    /// (`&mut`) access, so it can only run before the handle is shared —
    /// see [`open_shared`], which invokes it at startup when requested.
    pub fn compact(&mut self) -> Result<()> {
        self.db.compact().context("Failed to compact database")?;
        Ok(())
    }
}

/// Create a shared database handle.
///
/// When `RUSTORRENT_COMPACT_ON_START` is set, the database is compacted first
/// (while we still hold exclusive access) to reclaim space accumulated by the
/// copy-on-write record rewrites. Compaction can be slow on a large file, so
/// it is opt-in rather than run on every boot.
pub fn open_shared(path: impl AsRef<Path>) -> Result<Arc<AppDatabase>> {
    let mut db = AppDatabase::open(path)?;
    if std::env::var_os("RUSTORRENT_COMPACT_ON_START").is_some() {
        // Eagerly migrate every torrent to the split layout BEFORE compacting.
        // The split is otherwise lazy (records migrate on their next save), so
        // compacting first would leave the pre-split inline blobs unreclaimed
        // (and idle torrents never saved would never migrate). Forcing a
        // bulk-load → save pass moves all inline hashes into `torrent_meta`,
        // then compaction reclaims the now-garbage pages in this same boot.
        match db
            .load_torrent_states()
            .and_then(|all| db.save_torrent_states(&all))
        {
            Ok(()) => tracing::info!("Migrated all torrents to split-table layout"),
            Err(e) => tracing::warn!("Pre-compaction migration pass failed: {}", e),
        }
        match db.compact() {
            Ok(()) => tracing::info!("Database compacted on startup"),
            Err(e) => tracing::warn!("Startup compaction failed: {}", e),
        }
    }
    Ok(Arc::new(db))
}

/// Return the index of the first occurrence of `needle` in `haystack`.
fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Cheap check for a non-empty `piece_hashes` array in a raw serialized
/// record, without deserializing. `serde_json` emits no whitespace, so a
/// populated array is `"piece_hashes":[` followed by a non-`]` byte, while an
/// empty one is `"piece_hashes":[]`. This is format-agnostic: it matches both
/// the current byte-array serialization (`[[...`) and the legacy hex-string
/// form (`["...`) that `deserialize_piece_hashes` still supports.
fn record_has_piece_hashes(bytes: &[u8]) -> bool {
    const KEY: &[u8] = b"\"piece_hashes\":[";
    match find_subslice(bytes, KEY) {
        Some(idx) => bytes.get(idx + KEY.len()) != Some(&b']'),
        None => false,
    }
}

/// Cheap check for a non-empty `files` array in a raw serialized record
/// (`HeavyMeta` or an inline `TorrentState`). Same probe technique as
/// [`record_has_piece_hashes`].
fn record_has_files(bytes: &[u8]) -> bool {
    const KEY: &[u8] = b"\"files\":[";
    match find_subslice(bytes, KEY) {
        Some(idx) => bytes.get(idx + KEY.len()) != Some(&b']'),
        None => false,
    }
}

/// The heavy, immutable metadata split into `TORRENT_META_TABLE`.
/// The heavy, immutable metadata stored in `TORRENT_META_TABLE`.
///
/// NOTE: the set of "heavy" fields is duplicated across four sites that must
/// stay in sync — this struct, [`HeavyMetaRef`], [`strip_heavy_state`], and
/// [`hydrate_state`]. If `TorrentMetadata` gains another large field that
/// should be split out, update all four (there is no compile error to catch a
/// missed one — the field would silently keep bloating `TORRENT_TABLE`).
#[derive(serde::Serialize, serde::Deserialize, Default)]
struct HeavyMeta {
    #[serde(default)]
    piece_hashes: Vec<[u8; 20]>,
    #[serde(default)]
    files: Vec<FileInfo>,
}

/// Borrowed, serialize-only twin of [`HeavyMeta`] — lets us write the meta
/// blob without deep-copying the (potentially multi-MB) `piece_hashes` Vec or
/// the `files` Vec out of the live metadata. Produces byte-identical JSON.
#[derive(serde::Serialize)]
struct HeavyMetaRef<'a> {
    piece_hashes: &'a [[u8; 20]],
    files: &'a [FileInfo],
}

/// Deserialization target for reading back only the `files` field of a
/// [`HeavyMeta`] blob. Unlike `HeavyMeta`, this doesn't allocate a
/// `Vec<[u8; 20]>` for `piece_hashes` (potentially multi-MB): serde skips the
/// unrecognized `piece_hashes` field with a cheap, allocation-free scan.
/// Used to detect in-place changes to `files` (e.g. `FileInfo::priority`)
/// that a bare presence probe like [`record_has_files`] can't see.
#[derive(serde::Deserialize, Default)]
struct HeavyMetaFilesOnly {
    #[serde(default)]
    files: Vec<FileInfo>,
}

/// Whether two `files` lists differ in content — including fields like
/// [`FileInfo::priority`] that can change after the torrent was first
/// stored. `FileInfo` intentionally doesn't derive `PartialEq` (it lives in
/// `torrent::metadata`, outside this module's edit scope for this fix), so
/// fields are compared individually here instead.
fn files_differ(a: &[FileInfo], b: &[FileInfo]) -> bool {
    a.len() != b.len()
        || a.iter().zip(b.iter()).any(|(x, y)| {
            x.path != y.path
                || x.size != y.size
                || x.start_piece != y.start_piece
                || x.end_piece != y.end_piece
                || x.start_offset != y.start_offset
                || x.priority != y.priority
        })
}

/// Return a copy of `state` with the heavy metadata fields cleared (the form
/// stored in `TORRENT_TABLE`). `piece_hashes` is an `Arc`, so clearing it is
/// cheap; `is_single_file` is intentionally kept (it's a scalar the bulk
/// loader reads).
fn strip_heavy_state(state: &TorrentState) -> TorrentState {
    let mut s = state.clone();
    if let Some(m) = s.metadata.as_mut() {
        m.piece_hashes = Arc::new(Vec::new());
        m.files = Vec::new();
    }
    s
}

/// Populate `state`'s empty heavy fields from a serialized [`HeavyMeta`] blob.
fn hydrate_state(state: &mut TorrentState, meta_bytes: &[u8]) -> Result<()> {
    if let Some(m) = state.metadata.as_mut() {
        if m.piece_hashes.is_empty() || m.files.is_empty() {
            let heavy: HeavyMeta =
                serde_json::from_slice(meta_bytes).context("Failed to deserialize torrent meta")?;
            if m.piece_hashes.is_empty() && !heavy.piece_hashes.is_empty() {
                m.piece_hashes = Arc::new(heavy.piece_hashes);
            }
            if m.files.is_empty() && !heavy.files.is_empty() {
                m.files = heavy.files;
            }
        }
    }
    Ok(())
}

/// Write one `TorrentState` across the split tables in the caller's write
/// transaction.
///
/// The heavy fields (`piece_hashes`/`files`) are immutable per info_hash, so
/// the meta row is written **only** for fields the store is missing, and each
/// field is handled independently — a stripped or partial incoming state can
/// never clobber a stored field with an empty one. Cases:
///
/// - **No metadata** → write as-is; leave the meta table untouched.
/// - **Incoming carries heavy data** → write to the meta table only the
///   fields it currently lacks (usually a no-op after the first save — the
///   perf win), never overwriting a populated field.
/// - **Fully stripped incoming** (bulk-restored torrent) → keep the heavy
///   data: if the meta table lacks it, migrate from a pre-split inline record.
///   If that inline record is unparseable but still carries piece data, the
///   record is left intact rather than stripped (avoids total data loss).
///
/// All operations happen within one transaction, so a crash can never leave a
/// stripped main record without its heavy meta.
fn write_state_split(
    torrent_table: &mut redb::Table<&str, &[u8]>,
    meta_table: &mut redb::Table<&str, &[u8]>,
    state: &TorrentState,
) -> Result<()> {
    let info_hash = state.info_hash.clone();

    let Some(m) = state.metadata.as_ref() else {
        // No metadata — write as-is; the meta table is untouched.
        let bytes = serde_json::to_vec(state).context("Failed to serialize torrent state")?;
        torrent_table.insert(info_hash.as_str(), bytes.as_slice())?;
        return Ok(());
    };

    let inc_has_hashes = !m.piece_hashes.is_empty();
    let inc_has_files = !m.files.is_empty();

    if inc_has_hashes || inc_has_files {
        // Incoming carries heavy data. Read the existing meta row once.
        //
        // `piece_hashes` is genuinely immutable per info_hash, so a cheap
        // byte-probe (no deserialize) is enough to decide whether it needs
        // writing at all.
        //
        // `files` is NOT immutable — `FileInfo::priority` can change after
        // the torrent is first saved — so a bare presence probe isn't
        // sufficient: it would silently drop priority updates forever
        // (`need_files` would always be false once any file data was
        // stored once). Instead, decode just the stored `files` field
        // (skipping the — possibly huge — `piece_hashes` field without
        // allocating it, via `HeavyMetaFilesOnly`) and compare content.
        let existing = meta_table
            .get(info_hash.as_str())?
            .map(|v| v.value().to_vec());
        let meta_has_hashes = existing.as_deref().is_some_and(record_has_piece_hashes);
        let need_hashes = inc_has_hashes && !meta_has_hashes;
        let need_files = inc_has_files
            && match existing
                .as_deref()
                .and_then(|b| serde_json::from_slice::<HeavyMetaFilesOnly>(b).ok())
            {
                Some(stored) => files_differ(&stored.files, &m.files),
                // No existing meta row, or it's unparseable: needs writing.
                None => true,
            };

        if need_hashes || need_files {
            match existing
                .as_deref()
                .and_then(|b| serde_json::from_slice::<HeavyMeta>(b).ok())
            {
                // Common first write (no/unreadable existing meta): serialize
                // the incoming heavy fields directly from borrows — no clone.
                None => {
                    let hb = serde_json::to_vec(&HeavyMetaRef {
                        piece_hashes: &m.piece_hashes,
                        files: &m.files,
                    })
                    .context("Failed to serialize torrent meta")?;
                    meta_table.insert(info_hash.as_str(), hb.as_slice())?;
                }
                // Partial overlay (rare): keep the stored fields, add only the
                // missing ones — never overwrite a populated field with empty.
                Some(mut merged) => {
                    if need_hashes {
                        merged.piece_hashes = (*m.piece_hashes).clone();
                    }
                    if need_files {
                        merged.files = m.files.clone();
                    }
                    let hb =
                        serde_json::to_vec(&merged).context("Failed to serialize torrent meta")?;
                    meta_table.insert(info_hash.as_str(), hb.as_slice())?;
                }
            }
        }
    } else {
        // Fully stripped incoming: ensure the heavy data survives. If the meta
        // table lacks it, migrate from an existing pre-split inline record.
        let has_meta = meta_table.get(info_hash.as_str())?.is_some();
        if !has_meta {
            if let Some(existing) = torrent_table.get(info_hash.as_str())? {
                let bytes = existing.value();
                match serde_json::from_slice::<TorrentState>(bytes) {
                    Ok(old) => {
                        if let Some(om) = old
                            .metadata
                            .filter(|om| !om.piece_hashes.is_empty() || !om.files.is_empty())
                        {
                            let hb = serde_json::to_vec(&HeavyMetaRef {
                                piece_hashes: &om.piece_hashes,
                                files: &om.files,
                            })
                            .context("Failed to serialize torrent meta")?;
                            meta_table.insert(info_hash.as_str(), hb.as_slice())?;
                        }
                    }
                    // Existing record is unparseable but still carries piece
                    // data — do NOT strip it, or the hashes are lost from both
                    // tables. Leave it intact and surface the error.
                    Err(e) if record_has_piece_hashes(bytes) || record_has_files(bytes) => {
                        tracing::error!(
                            "Existing record for {} is unparseable but carries piece data; \
                             leaving it intact to avoid data loss: {}",
                            info_hash,
                            e
                        );
                        return Ok(());
                    }
                    // Genuinely empty/corrupt inline record — safe to overwrite.
                    Err(_) => {}
                }
            }
        }
    }

    let stripped = strip_heavy_state(state);
    let bytes = serde_json::to_vec(&stripped).context("Failed to serialize torrent state")?;
    torrent_table.insert(info_hash.as_str(), bytes.as_slice())?;
    Ok(())
}

// ── Lightweight bulk-loading structs ───────────────────────────────
//
// These mirror `TorrentMetadata` and `TorrentState` but use
// `#[serde(skip)]` on the heavyweight fields (`piece_hashes`,
// `files`).  When serde_json encounters those keys in the JSON it
// tokenises past them with `IgnoredAny` — no `Vec` allocation, no
// per-element parsing.  This turns a multi-minute, multi-GiB
// deserialisation into a seconds-long, low-memory scan.

#[derive(serde::Deserialize)]
struct BulkTorrentMetadata {
    #[serde(default)]
    pub info_hash: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub total_size: u64,
    #[serde(default)]
    pub piece_length: u64,
    #[serde(default)]
    pub num_pieces: usize,
    #[serde(default)]
    pub is_single_file: bool,
    #[serde(default)]
    pub announce: Option<String>,
    #[serde(default)]
    pub announce_list: Vec<Vec<String>>,
    #[serde(default)]
    pub comment: Option<String>,
    #[serde(default)]
    pub created_by: Option<String>,
    #[serde(default)]
    pub creation_date: Option<i64>,
    #[serde(default)]
    pub is_private: bool,
}

impl BulkTorrentMetadata {
    fn into_metadata(self) -> TorrentMetadata {
        TorrentMetadata {
            info_hash: self.info_hash,
            name: self.name,
            total_size: self.total_size,
            piece_length: self.piece_length,
            num_pieces: self.num_pieces,
            piece_hashes: Arc::new(Vec::new()),
            files: Vec::new(),
            is_single_file: self.is_single_file,
            announce: self.announce,
            announce_list: self.announce_list,
            comment: self.comment,
            created_by: self.created_by,
            creation_date: self.creation_date,
            is_private: self.is_private,
        }
    }
}

#[derive(serde::Deserialize)]
struct BulkTorrentState {
    pub info_hash: String,
    pub name: String,
    pub save_path: std::path::PathBuf,
    #[serde(default)]
    pub torrent_file: Option<std::path::PathBuf>,
    pub added_at: i64,
    pub completed: bool,
    pub downloaded: u64,
    pub uploaded: u64,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub metadata: Option<BulkTorrentMetadata>,
    #[serde(default)]
    pub trackers: Vec<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub progress: Option<f64>,
    #[serde(default)]
    pub completed_at: Option<i64>,
    #[serde(default)]
    pub sequential: bool,
    #[serde(default)]
    pub first_last_first: bool,
    /// Pending post-completion destination (see `TorrentState::final_save_path`).
    #[serde(default)]
    pub final_save_path: Option<std::path::PathBuf>,
    /// Per-torrent download speed limit, bytes/sec (0 = inherit).
    #[serde(default)]
    pub download_limit: u64,
    /// Per-torrent upload speed limit, bytes/sec (0 = inherit).
    #[serde(default)]
    pub upload_limit: u64,
}

impl BulkTorrentState {
    fn into_torrent_state(self) -> TorrentState {
        TorrentState {
            info_hash: self.info_hash,
            name: self.name,
            save_path: self.save_path,
            torrent_file: self.torrent_file,
            added_at: self.added_at,
            completed: self.completed,
            downloaded: self.downloaded,
            uploaded: self.uploaded,
            category: self.category,
            tags: self.tags,
            metadata: self.metadata.map(BulkTorrentMetadata::into_metadata),
            trackers: self.trackers,
            status: self.status,
            progress: self.progress,
            completed_at: self.completed_at,
            sequential: self.sequential,
            first_last_first: self.first_last_first,
            final_save_path: self.final_save_path,
            download_limit: self.download_limit,
            upload_limit: self.upload_limit,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use tempfile::TempDir;

    fn create_test_db() -> (TempDir, AppDatabase) {
        let temp_dir = TempDir::new().unwrap();
        let db_path = temp_dir.path().join("test.redb");
        let db = AppDatabase::open(&db_path).unwrap();
        (temp_dir, db)
    }

    #[test]
    fn torrent_state_limits_survive_bulk_roundtrip() {
        let (_tmp, db) = create_test_db();
        let mut s = full_state("hh", 1);
        s.download_limit = 1_000_000;
        s.upload_limit = 500_000;
        db.save_torrent_state(&s).unwrap();
        // load_torrent_states goes through the BulkTorrentState light-record
        // path — the one used at startup restore.
        let loaded = db.load_torrent_states().unwrap();
        let got = loaded.iter().find(|x| x.info_hash == "hh").expect("state present");
        assert_eq!((got.download_limit, got.upload_limit), (1_000_000, 500_000));
    }

    #[test]
    fn test_open_creates_database() {
        let temp_dir = TempDir::new().unwrap();
        let db_path = temp_dir.path().join("new.redb");
        assert!(!db_path.exists());

        let _db = AppDatabase::open(&db_path).unwrap();
        assert!(db_path.exists());
    }

    #[test]
    fn test_open_creates_parent_dirs() {
        let temp_dir = TempDir::new().unwrap();
        let db_path = temp_dir.path().join("nested/dir/test.redb");

        let _db = AppDatabase::open(&db_path).unwrap();
        assert!(db_path.exists());
    }

    #[test]
    fn test_default_config_on_empty_db() {
        let (_dir, db) = create_test_db();
        let config = db.load_config().unwrap();
        assert_eq!(config.web_port, 8080);
        assert_eq!(config.bind_address, "0.0.0.0");
    }

    #[test]
    fn test_config_roundtrip() {
        let (_dir, db) = create_test_db();

        let config = AppConfig {
            web_port: 9090,
            auto_start: false,
            ..Default::default()
        };

        db.save_config(&config).unwrap();

        let loaded = db.load_config().unwrap();
        assert_eq!(loaded.web_port, 9090);
        assert!(!loaded.auto_start);
    }

    #[test]
    fn test_torrent_state_save_and_load() {
        let (_dir, db) = create_test_db();

        let state = TorrentState {
            info_hash: "abc123".to_string(),
            name: "Test Torrent".to_string(),
            save_path: PathBuf::from("/downloads"),
            torrent_file: None,
            added_at: 1609459200,
            completed: false,
            downloaded: 1024,
            uploaded: 512,
            category: Some("Movies".to_string()),
            tags: vec!["HD".to_string()],
            metadata: None,
            trackers: vec![],
            status: None,
            progress: None,
            completed_at: None,
            sequential: false,
            first_last_first: false,
            final_save_path: None,
            download_limit: 0,
            upload_limit: 0,
        };

        db.save_torrent_state(&state).unwrap();

        let loaded = db.get_torrent_state("abc123").unwrap();
        assert!(loaded.is_some());

        let loaded = loaded.unwrap();
        assert_eq!(loaded.name, "Test Torrent");
        assert_eq!(loaded.downloaded, 1024);
    }

    #[test]
    fn test_torrent_state_preserves_completed_at_across_roundtrip() {
        // Regression test for the bug where TorrentState had no completed_at
        // field, causing the field to be reset to Utc::now() on every restart
        // in restore_torrent (manager.rs).  Both the single-record getter and
        // the bulk-load path must round-trip the timestamp.
        let (_dir, db) = create_test_db();

        let state = TorrentState {
            info_hash: "deadbeef".to_string(),
            name: "Persisted Seeder".to_string(),
            save_path: PathBuf::from("/downloads/Movies"),
            torrent_file: None,
            added_at: 1_700_000_000,
            completed: true,
            downloaded: 4096,
            uploaded: 2048,
            category: Some("Movies".to_string()),
            tags: vec![],
            metadata: None,
            trackers: vec![],
            status: Some("Seeding".to_string()),
            progress: Some(1.0),
            completed_at: Some(1_700_500_000),
            sequential: false,
            first_last_first: false,
            final_save_path: None,
            download_limit: 0,
            upload_limit: 0,
        };

        db.save_torrent_state(&state).unwrap();

        let single = db.get_torrent_state("deadbeef").unwrap().unwrap();
        assert_eq!(single.completed_at, Some(1_700_500_000));

        let bulk = db.load_torrent_states().unwrap();
        assert_eq!(bulk.len(), 1);
        assert_eq!(bulk[0].completed_at, Some(1_700_500_000));
    }

    #[test]
    fn test_torrent_state_list_all() {
        let (_dir, db) = create_test_db();

        for i in 0..5 {
            let state = TorrentState {
                info_hash: format!("hash_{}", i),
                name: format!("Torrent {}", i),
                save_path: PathBuf::from("/downloads"),
                torrent_file: None,
                added_at: 0,
                completed: false,
                downloaded: 0,
                uploaded: 0,
                category: None,
                tags: vec![],
                metadata: None,
                trackers: vec![],
                status: None,
                progress: None,
                completed_at: None,
                sequential: false,
                first_last_first: false,
                final_save_path: None,
                download_limit: 0,
                upload_limit: 0,
            };
            db.save_torrent_state(&state).unwrap();
        }

        let states = db.load_torrent_states().unwrap();
        assert_eq!(states.len(), 5);
    }

    #[test]
    fn test_torrent_state_remove() {
        let (_dir, db) = create_test_db();

        let state = TorrentState {
            info_hash: "to_remove".to_string(),
            name: "Remove Me".to_string(),
            save_path: PathBuf::from("/downloads"),
            torrent_file: None,
            added_at: 0,
            completed: false,
            downloaded: 0,
            uploaded: 0,
            category: None,
            tags: vec![],
            metadata: None,
            trackers: vec![],
            status: None,
            progress: None,
            completed_at: None,
            sequential: false,
            first_last_first: false,
            final_save_path: None,
            download_limit: 0,
            upload_limit: 0,
        };

        db.save_torrent_state(&state).unwrap();
        assert!(db.get_torrent_state("to_remove").unwrap().is_some());

        db.remove_torrent_state("to_remove").unwrap();
        assert!(db.get_torrent_state("to_remove").unwrap().is_none());
    }

    #[test]
    fn test_batch_save_torrent_states() {
        let (_dir, db) = create_test_db();

        let states: Vec<TorrentState> = (0..10)
            .map(|i| TorrentState {
                info_hash: format!("batch_{}", i),
                name: format!("Batch Torrent {}", i),
                save_path: PathBuf::from("/downloads"),
                torrent_file: None,
                added_at: 0,
                completed: false,
                downloaded: 0,
                uploaded: 0,
                category: None,
                tags: vec![],
                metadata: None,
                trackers: vec![],
                status: None,
                progress: None,
                completed_at: None,
                sequential: false,
                first_last_first: false,
                final_save_path: None,
                download_limit: 0,
                upload_limit: 0,
            })
            .collect();

        db.save_torrent_states(&states).unwrap();

        let loaded = db.load_torrent_states().unwrap();
        assert_eq!(loaded.len(), 10);
    }

    #[test]
    fn test_download_options_roundtrip_single_and_bulk() {
        let (_dir, db) = create_test_db();

        let with_opts = TorrentState {
            info_hash: "opts".to_string(),
            name: "Sequential Torrent".to_string(),
            save_path: PathBuf::from("/downloads"),
            torrent_file: None,
            added_at: 0,
            completed: false,
            downloaded: 0,
            uploaded: 0,
            category: None,
            tags: vec![],
            metadata: None,
            trackers: vec![],
            status: None,
            progress: None,
            completed_at: None,
            sequential: true,
            first_last_first: true,
            final_save_path: None,
            download_limit: 0,
            upload_limit: 0,
        };

        db.save_torrent_state(&with_opts).unwrap();
        let loaded = db.get_torrent_state("opts").unwrap().unwrap();
        assert!(loaded.sequential, "sequential survives single save/load");
        assert!(
            loaded.first_last_first,
            "first_last_first survives single save/load"
        );

        db.save_torrent_states(std::slice::from_ref(&with_opts))
            .unwrap();
        let bulk = db.load_torrent_states().unwrap();
        let restored = bulk.iter().find(|s| s.info_hash == "opts").unwrap();
        assert!(restored.sequential, "sequential survives bulk save/load");
        assert!(
            restored.first_last_first,
            "first_last_first survives bulk save/load"
        );

        // A `false` record must also round-trip as false (catches an
        // always-true decode bug the true-only case would miss).
        let no_opts = TorrentState {
            info_hash: "no-opts".to_string(),
            sequential: false,
            first_last_first: false,
            ..with_opts.clone()
        };
        db.save_torrent_state(&no_opts).unwrap();
        let loaded = db.get_torrent_state("no-opts").unwrap().unwrap();
        assert!(
            !loaded.sequential && !loaded.first_last_first,
            "false survives round-trip"
        );
    }

    #[test]
    fn test_get_nonexistent_torrent() {
        let (_dir, db) = create_test_db();
        let result = db.get_torrent_state("nonexistent").unwrap();
        assert!(result.is_none());
    }

    /// Regression: persisting a bulk-restored state (with stripped
    /// piece_hashes/files) must not clobber the heavy fields that
    /// were preserved on disk.  Without merge-on-write, every
    /// state-changing route call permanently destroyed the torrent's
    /// piece hashes.
    #[test]
    fn test_save_preserves_existing_metadata_when_incoming_is_stripped() {
        use crate::torrent::{FileInfo, FilePriority, TorrentMetadata};
        let (_dir, db) = create_test_db();

        let full_meta = TorrentMetadata {
            info_hash: "deadbeef".into(),
            name: "Big Torrent".into(),
            total_size: 8192,
            piece_length: 4096,
            num_pieces: 2,
            piece_hashes: Arc::new(vec![[1u8; 20], [2u8; 20]]),
            files: vec![FileInfo {
                path: PathBuf::from("video.mkv"),
                size: 8192,
                start_piece: 0,
                end_piece: 1,
                start_offset: 0,
                priority: FilePriority::Normal,
            }],
            is_single_file: true,
            announce: None,
            announce_list: vec![],
            comment: None,
            created_by: None,
            creation_date: None,
            is_private: false,
        };

        let initial = TorrentState {
            info_hash: "deadbeef".into(),
            name: "Big Torrent".into(),
            save_path: PathBuf::from("/downloads"),
            torrent_file: None,
            added_at: 0,
            completed: true,
            downloaded: 8192,
            uploaded: 0,
            category: None,
            tags: vec![],
            metadata: Some(full_meta.clone()),
            trackers: vec![],
            status: Some("Seeding".into()),
            progress: Some(1.0),
            completed_at: Some(1_700_500_000),
            sequential: false,
            first_last_first: false,
            final_save_path: None,
            download_limit: 0,
            upload_limit: 0,
        };
        db.save_torrent_state(&initial).unwrap();

        // Simulate the bulk-load + persist round-trip: in-memory copy
        // has piece_hashes and files stripped, but num_pieces and other
        // lightweight fields preserved.
        let stripped_meta = TorrentMetadata {
            piece_hashes: Arc::new(Vec::new()),
            files: Vec::new(),
            ..full_meta
        };
        let stripped = TorrentState {
            metadata: Some(stripped_meta),
            uploaded: 1024,
            ..initial.clone()
        };
        db.save_torrent_state(&stripped).unwrap();

        let loaded = db.get_torrent_state("deadbeef").unwrap().unwrap();
        let meta = loaded.metadata.expect("metadata round-tripped");
        assert_eq!(meta.piece_hashes.len(), 2, "piece_hashes preserved");
        assert_eq!(meta.piece_hashes[0], [1u8; 20]);
        assert_eq!(meta.files.len(), 1, "files preserved");
        assert_eq!(meta.files[0].path, PathBuf::from("video.mkv"));
        assert_eq!(loaded.uploaded, 1024, "lightweight fields still update");
    }

    #[test]
    fn test_immutable_heavy_preserved_scalars_update() {
        // Heavy fields (piece_hashes/files) are immutable per info_hash — a
        // different hash set would imply a different info_hash — so a re-save
        // updates the lightweight scalars but does NOT re-write (or clobber)
        // the stored heavy data. This is both the correctness contract and the
        // perf optimization (skip re-serializing an immutable multi-MB blob).
        let (_dir, db) = create_test_db();

        let mut s1 = full_state("abcd", 4);
        s1.name = "v1".into();
        s1.uploaded = 10;
        db.save_torrent_state(&s1).unwrap();

        // Re-save with the same (immutable) heavy data but changed scalars.
        let mut s2 = full_state("abcd", 4);
        s2.name = "v2".into();
        s2.uploaded = 999;
        db.save_torrent_state(&s2).unwrap();

        let loaded = db.get_torrent_state("abcd").unwrap().unwrap();
        assert_eq!(loaded.name, "v2", "scalar updated");
        assert_eq!(loaded.uploaded, 999, "scalar updated");
        let meta = loaded.metadata.unwrap();
        assert_eq!(meta.piece_hashes.len(), 4, "heavy preserved");
        assert_eq!(meta.files.len(), 1, "heavy preserved");
    }

    #[test]
    fn test_full_save_adds_hashes_to_previously_stripped_record() {
        // A stripped record (no meta) that is later saved with full metadata —
        // e.g. magnet enrichment / refresh — must WRITE the newly-available
        // hashes to the meta table (the legitimate add-when-missing path).
        let (_dir, db) = create_test_db();

        let mut stripped = full_state("ee", 8);
        if let Some(m) = stripped.metadata.as_mut() {
            m.piece_hashes = Arc::new(Vec::new());
            m.files = Vec::new();
        }
        db.save_torrent_state(&stripped).unwrap();
        {
            let r = db.db.begin_read().unwrap();
            assert!(
                r.open_table(TORRENT_META_TABLE)
                    .unwrap()
                    .get("ee")
                    .unwrap()
                    .is_none(),
                "no meta yet"
            );
        }

        // Now enrichment arrives with full metadata.
        db.save_torrent_state(&full_state("ee", 8)).unwrap();
        let loaded = db.load_torrent_state("ee").unwrap().unwrap();
        assert_eq!(
            loaded.metadata.unwrap().piece_hashes.len(),
            8,
            "hashes added"
        );
    }

    #[test]
    fn test_partial_field_save_does_not_clobber_stored_heavy() {
        // A save with only ONE heavy field populated must not wipe the other
        // field that a previous full save stored (the per-field-merge contract).
        let (_dir, db) = create_test_db();
        db.save_torrent_state(&full_state("pf", 20)).unwrap();

        // Incoming has files but empty piece_hashes.
        let mut files_only = full_state("pf", 20);
        if let Some(m) = files_only.metadata.as_mut() {
            m.piece_hashes = Arc::new(Vec::new());
        }
        db.save_torrent_state(&files_only).unwrap();
        assert_eq!(
            db.load_torrent_state("pf")
                .unwrap()
                .unwrap()
                .metadata
                .unwrap()
                .piece_hashes
                .len(),
            20,
            "piece_hashes not clobbered by files-only save"
        );

        // Incoming has piece_hashes but empty files.
        let mut hashes_only = full_state("pf", 20);
        if let Some(m) = hashes_only.metadata.as_mut() {
            m.files = Vec::new();
        }
        db.save_torrent_state(&hashes_only).unwrap();
        let loaded = db
            .load_torrent_state("pf")
            .unwrap()
            .unwrap()
            .metadata
            .unwrap();
        assert_eq!(
            loaded.files.len(),
            1,
            "files not clobbered by hashes-only save"
        );
        assert_eq!(loaded.piece_hashes.len(), 20);
    }

    #[test]
    fn test_file_priority_change_is_persisted() {
        // Unlike piece_hashes, `files` is not truly immutable: FileInfo::priority
        // can change after the torrent is first saved (e.g. the user toggles a
        // file to Skip). A re-save with an updated priority must overwrite the
        // stored meta row, not be treated as a no-op just because `files` was
        // already non-empty.
        use crate::torrent::FilePriority;

        let (_dir, db) = create_test_db();
        db.save_torrent_state(&full_state("pri", 4)).unwrap();
        assert_eq!(
            db.load_torrent_state("pri")
                .unwrap()
                .unwrap()
                .metadata
                .unwrap()
                .files[0]
                .priority,
            FilePriority::Normal
        );

        let mut updated = full_state("pri", 4);
        if let Some(m) = updated.metadata.as_mut() {
            m.files[0].priority = FilePriority::Skip;
        }
        db.save_torrent_state(&updated).unwrap();

        let loaded = db
            .load_torrent_state("pri")
            .unwrap()
            .unwrap()
            .metadata
            .unwrap();
        assert_eq!(
            loaded.files[0].priority,
            FilePriority::Skip,
            "priority change must be persisted, not dropped as a no-op"
        );
        assert_eq!(loaded.piece_hashes.len(), 4, "hashes still intact");
    }

    #[test]
    fn test_legacy_hex_inline_record_migrates_and_hydrates() {
        // A pre-split inline record whose piece_hashes are in the legacy hex
        // string form must migrate into the meta table (as byte arrays) and
        // hydrate back to the correct bytes.
        let (_dir, db) = create_test_db();
        // Build the raw JSON by hand with hex-string piece_hashes.
        let hex = "00112233445566778899aabbccddeeff00112233"; // 20 bytes
        let raw = format!(
            r#"{{"info_hash":"lg","name":"L","save_path":"/d","added_at":0,"completed":false,
               "downloaded":0,"uploaded":0,"tags":[],"metadata":{{"info_hash":"lg","name":"L","total_size":16384,
               "piece_length":16384,"num_pieces":1,"piece_hashes":["{hex}"],"files":[],
               "is_single_file":true,"announce":null,"announce_list":[],"comment":null,
               "created_by":null,"creation_date":null,"is_private":false}},"trackers":[]}}"#
        ).replace(['\n', ' '], "");
        {
            let w = db.db.begin_write().unwrap();
            {
                w.open_table(TORRENT_TABLE)
                    .unwrap()
                    .insert("lg", raw.as_bytes())
                    .unwrap();
            }
            w.commit().unwrap();
        }

        // Stripped save triggers migration.
        let mut stripped = full_state("lg", 1);
        if let Some(m) = stripped.metadata.as_mut() {
            m.piece_hashes = Arc::new(Vec::new());
            m.files = Vec::new();
        }
        // Sanity: the hand-built inline record parses and decodes the hex.
        let pre = db.load_torrent_state("lg").unwrap().unwrap();
        assert_eq!(
            pre.metadata.unwrap().piece_hashes.len(),
            1,
            "inline hex reads"
        );

        db.save_torrent_state(&stripped).unwrap();

        let loaded = db.load_torrent_state("lg").unwrap().unwrap();
        let ph = &loaded.metadata.unwrap().piece_hashes;
        assert_eq!(ph.len(), 1);
        assert_eq!(
            ph[0],
            hex::decode(hex).unwrap().as_slice(),
            "hex decoded to correct bytes"
        );
    }

    #[test]
    fn test_corrupt_meta_returns_unhydrated_not_error() {
        let (_dir, db) = create_test_db();
        db.save_torrent_state(&full_state("cm", 5)).unwrap();
        // Corrupt the meta blob.
        {
            let w = db.db.begin_write().unwrap();
            {
                w.open_table(TORRENT_META_TABLE)
                    .unwrap()
                    .insert("cm", b"not json".as_slice())
                    .unwrap();
            }
            w.commit().unwrap();
        }
        // Load must NOT error — returns the un-hydrated (stripped) state.
        let loaded = db.load_torrent_state("cm").unwrap().expect("some");
        assert!(
            loaded.metadata.unwrap().piece_hashes.is_empty(),
            "degrades gracefully"
        );
    }

    #[test]
    fn test_metadata_none_roundtrip_leaves_meta_untouched() {
        let (_dir, db) = create_test_db();
        let mut s = full_state("nn", 3);
        s.metadata = None;
        db.save_torrent_state(&s).unwrap();
        let loaded = db.load_torrent_state("nn").unwrap().unwrap();
        assert!(loaded.metadata.is_none());
        let r = db.db.begin_read().unwrap();
        assert!(
            r.open_table(TORRENT_META_TABLE)
                .unwrap()
                .get("nn")
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn test_record_has_files() {
        assert!(record_has_files(br#"{"files":[{"path":"a"}]}"#));
        assert!(!record_has_files(br#"{"files":[]}"#));
        assert!(!record_has_files(br#"{"piece_hashes":[[1]]}"#));
    }

    #[test]
    fn test_find_subslice() {
        assert_eq!(find_subslice(b"hello world", b"world"), Some(6));
        assert_eq!(find_subslice(b"abcabc", b"abc"), Some(0));
        assert_eq!(find_subslice(b"abc", b"c"), Some(2));
        assert_eq!(find_subslice(b"abc", b"xyz"), None);
        assert_eq!(
            find_subslice(b"ab", b"abcd"),
            None,
            "needle longer than haystack"
        );
        assert_eq!(find_subslice(b"abc", b""), None, "empty needle");
    }

    #[test]
    fn test_record_has_piece_hashes_all_formats() {
        // Current byte-array serialization, non-empty.
        assert!(record_has_piece_hashes(br#"{"piece_hashes":[[1,2,3]]}"#));
        // Empty array.
        assert!(!record_has_piece_hashes(br#"{"piece_hashes":[]}"#));
        // Legacy hex-string format (still supported by deserialize_piece_hashes).
        assert!(record_has_piece_hashes(br#"{"piece_hashes":["aabbcc"]}"#));
        // Field absent (e.g. metadata: null).
        assert!(!record_has_piece_hashes(br#"{"metadata":null}"#));
    }

    #[test]
    fn test_scan_piece_hash_presence_roundtrip() {
        use crate::torrent::TorrentMetadata;
        let (_dir, db) = create_test_db();

        let with_hashes = TorrentMetadata {
            info_hash: "aaaa".into(),
            name: "has".into(),
            total_size: 4096,
            piece_length: 4096,
            num_pieces: 1,
            piece_hashes: Arc::new(vec![[7u8; 20]]),
            files: vec![],
            is_single_file: true,
            announce: None,
            announce_list: vec![],
            comment: None,
            created_by: None,
            creation_date: None,
            is_private: false,
        };
        let mk = |hash: &str, meta: Option<TorrentMetadata>| TorrentState {
            info_hash: hash.into(),
            name: hash.into(),
            save_path: PathBuf::from("/d"),
            torrent_file: None,
            added_at: 0,
            completed: false,
            downloaded: 0,
            uploaded: 0,
            category: None,
            tags: vec![],
            metadata: meta,
            trackers: vec![],
            status: None,
            progress: None,
            completed_at: None,
            sequential: false,
            first_last_first: false,
            final_save_path: None,
            download_limit: 0,
            upload_limit: 0,
        };

        db.save_torrent_state(&mk("aaaa", Some(with_hashes)))
            .unwrap();
        db.save_torrent_state(&mk("bbbb", None)).unwrap(); // no metadata → no hashes

        let presence: std::collections::HashMap<String, bool> =
            db.scan_piece_hash_presence().unwrap().into_iter().collect();
        assert_eq!(presence.get("aaaa"), Some(&true), "record with hashes");
        assert_eq!(presence.get("bbbb"), Some(&false), "record without hashes");
    }

    // ── Split-table storage ───────────────────────────────────────

    fn full_state(info_hash: &str, num_hashes: usize) -> TorrentState {
        use crate::torrent::{FileInfo, FilePriority, TorrentMetadata};
        let hashes: Vec<[u8; 20]> = (0..num_hashes)
            .map(|i| {
                let mut h = [0u8; 20];
                h[0] = i as u8;
                h[1] = (i >> 8) as u8;
                h
            })
            .collect();
        let meta = TorrentMetadata {
            info_hash: info_hash.into(),
            name: format!("T-{info_hash}"),
            total_size: (num_hashes as u64) * 16384,
            piece_length: 16384,
            num_pieces: num_hashes,
            piece_hashes: Arc::new(hashes),
            files: vec![FileInfo {
                path: PathBuf::from("data.bin"),
                size: (num_hashes as u64) * 16384,
                start_piece: 0,
                end_piece: num_hashes.saturating_sub(1),
                start_offset: 0,
                priority: FilePriority::Normal,
            }],
            is_single_file: true,
            announce: None,
            announce_list: vec![],
            comment: None,
            created_by: None,
            creation_date: None,
            is_private: false,
        };
        TorrentState {
            info_hash: info_hash.into(),
            name: format!("T-{info_hash}"),
            save_path: PathBuf::from("/d"),
            torrent_file: None,
            added_at: 0,
            completed: true,
            downloaded: 0,
            uploaded: 0,
            category: None,
            tags: vec![],
            metadata: Some(meta),
            trackers: vec![],
            status: Some("Seeding".into()),
            progress: Some(1.0),
            completed_at: None,
            sequential: false,
            first_last_first: false,
            final_save_path: None,
            download_limit: 0,
            upload_limit: 0,
        }
    }

    #[test]
    fn split_stripped_save_preserves_hashes_and_lightens_main_record() {
        let (_dir, db) = create_test_db();
        let full = full_state("aa", 100);
        db.save_torrent_state(&full).unwrap();

        // Simulate bulk-load + scalar update: incoming has stripped metadata.
        let mut stripped = full.clone();
        if let Some(m) = stripped.metadata.as_mut() {
            m.piece_hashes = Arc::new(Vec::new());
            m.files = Vec::new();
        }
        stripped.uploaded = 999;
        db.save_torrent_state(&stripped).unwrap();

        // Load hydrates the hashes back.
        let loaded = db.load_torrent_state("aa").unwrap().unwrap();
        let lm = loaded.metadata.unwrap();
        assert_eq!(
            lm.piece_hashes.len(),
            100,
            "hashes preserved through stripped save"
        );
        assert_eq!(lm.piece_hashes[5][0], 5);
        assert_eq!(lm.files.len(), 1, "files preserved");
        assert_eq!(loaded.uploaded, 999, "scalar update applied");

        // The main-table record must be lightweight (hashes stripped there).
        let read = db.db.begin_read().unwrap();
        let raw = read
            .open_table(TORRENT_TABLE)
            .unwrap()
            .get("aa")
            .unwrap()
            .unwrap()
            .value()
            .to_vec();
        assert!(
            !record_has_piece_hashes(&raw),
            "main record no longer carries inline hashes"
        );
        assert!(
            read.open_table(TORRENT_META_TABLE)
                .unwrap()
                .get("aa")
                .unwrap()
                .is_some(),
            "meta stored"
        );
    }

    #[test]
    fn split_lazy_migrates_preexisting_inline_record() {
        let (_dir, db) = create_test_db();
        // Simulate a PRE-SPLIT record: full inline TorrentState in the main
        // table, with NO meta entry.
        let full = full_state("bb", 50);
        {
            let w = db.db.begin_write().unwrap();
            {
                let mut t = w.open_table(TORRENT_TABLE).unwrap();
                let bytes = serde_json::to_vec(&full).unwrap();
                t.insert("bb", bytes.as_slice()).unwrap();
            }
            w.commit().unwrap();
        }
        // Sanity: inline hashes present, no meta yet.
        {
            let r = db.db.begin_read().unwrap();
            assert!(record_has_piece_hashes(
                r.open_table(TORRENT_TABLE)
                    .unwrap()
                    .get("bb")
                    .unwrap()
                    .unwrap()
                    .value()
            ));
            assert!(
                r.open_table(TORRENT_META_TABLE)
                    .unwrap()
                    .get("bb")
                    .unwrap()
                    .is_none()
            );
        }

        // A stripped scalar save must migrate the inline hashes into the meta
        // table (not lose them).
        let mut stripped = full.clone();
        if let Some(m) = stripped.metadata.as_mut() {
            m.piece_hashes = Arc::new(Vec::new());
            m.files = Vec::new();
        }
        db.save_torrent_state(&stripped).unwrap();

        let loaded = db.load_torrent_state("bb").unwrap().unwrap();
        assert_eq!(
            loaded.metadata.unwrap().piece_hashes.len(),
            50,
            "migrated, not lost"
        );
        let r = db.db.begin_read().unwrap();
        assert!(
            r.open_table(TORRENT_META_TABLE)
                .unwrap()
                .get("bb")
                .unwrap()
                .is_some(),
            "migrated to meta"
        );
    }

    #[test]
    fn split_remove_clears_meta() {
        let (_dir, db) = create_test_db();
        db.save_torrent_state(&full_state("cc", 10)).unwrap();
        db.remove_torrent_state("cc").unwrap();
        let r = db.db.begin_read().unwrap();
        assert!(
            r.open_table(TORRENT_TABLE)
                .unwrap()
                .get("cc")
                .unwrap()
                .is_none()
        );
        assert!(
            r.open_table(TORRENT_META_TABLE)
                .unwrap()
                .get("cc")
                .unwrap()
                .is_none(),
            "meta also removed"
        );
    }

    #[test]
    fn split_bulk_load_stays_lightweight_and_scan_finds_hashes() {
        let (_dir, db) = create_test_db();
        db.save_torrent_state(&full_state("dd", 30)).unwrap();
        // Bulk load strips heavy fields regardless.
        let states = db.load_torrent_states().unwrap();
        let s = states.iter().find(|s| s.info_hash == "dd").unwrap();
        assert!(
            s.metadata.as_ref().unwrap().piece_hashes.is_empty(),
            "bulk load is lightweight"
        );
        // But scan_piece_hash_presence still reports it has hashes (in meta).
        let presence: std::collections::HashMap<_, _> =
            db.scan_piece_hash_presence().unwrap().into_iter().collect();
        assert_eq!(presence.get("dd"), Some(&true));
    }

    /// Measure the on-disk space reclaimed by the split + compaction on a real
    /// database copy. Ignored by default; run with `RUSTORRENT_VALIDATE_DB` set.
    #[test]
    #[ignore]
    fn measure_split_space_win() {
        let Some(src) = std::env::var_os("RUSTORRENT_VALIDATE_DB") else {
            eprintln!("RUSTORRENT_VALIDATE_DB not set; skipping");
            return;
        };
        let tmp = TempDir::new().unwrap();
        let work = tmp.path().join("work.redb");
        std::fs::copy(&src, &work).unwrap();
        let before = std::fs::metadata(&work).unwrap().len();

        // Migrate every torrent (stripped save moves hashes into the meta table).
        {
            let db = AppDatabase::open(&work).unwrap();
            let all = db.load_torrent_states().unwrap();
            db.save_torrent_states(&all).unwrap();
        }
        // Compact to reclaim the copy-on-write garbage.
        {
            let mut db = AppDatabase::open(&work).unwrap();
            let _ = db.compact();
        }
        let after = std::fs::metadata(&work).unwrap().len();
        eprintln!(
            "[space] file: before={} MB, after migrate+compact={} MB ({:.1}% smaller)",
            before / 1_048_576,
            after / 1_048_576,
            100.0 * (before.saturating_sub(after)) as f64 / before as f64,
        );

        // Isolate the ongoing per-save win (independent of one-time compaction):
        // the total bytes the main table holds now (stripped) vs what a full
        // save used to write (inline).
        let db = AppDatabase::open(&work).unwrap();
        let read = db.db.begin_read().unwrap();
        let main: u64 = read
            .open_table(TORRENT_TABLE)
            .unwrap()
            .iter()
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|(_, v)| v.value().len() as u64)
            .sum();
        let meta: u64 = read
            .open_table(TORRENT_META_TABLE)
            .unwrap()
            .iter()
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|(_, v)| v.value().len() as u64)
            .sum();
        eprintln!(
            "[space] main table (rewritten on every scalar save): {} MB stripped vs {} MB inline before \
             — heavy meta {} MB now written once",
            main / 1_048_576,
            (main + meta) / 1_048_576,
            meta / 1_048_576,
        );
    }

    /// End-to-end migration validation against a real production database.
    /// Ignored by default; run with:
    ///   RUSTORRENT_VALIDATE_DB=/path/to/copy.redb \
    ///     cargo test --bin rustorrent validate_split_against_production -- --ignored --nocapture
    ///
    /// Operates on the provided copy (never a live DB): records every torrent's
    /// piece-hash digest, drives the stripped-save migration for all of them,
    /// and asserts every digest is byte-identical afterward.
    #[test]
    #[ignore]
    fn validate_split_against_production() {
        use sha1::{Digest, Sha1};
        let Some(src) = std::env::var_os("RUSTORRENT_VALIDATE_DB") else {
            eprintln!("RUSTORRENT_VALIDATE_DB not set; skipping");
            return;
        };
        let src = PathBuf::from(src);
        // Work on a throwaway copy so the migration writes don't alter the input.
        let tmp = TempDir::new().unwrap();
        let work = tmp.path().join("work.redb");
        std::fs::copy(&src, &work).unwrap();

        let db = AppDatabase::open(&work).unwrap();

        // Baseline: digest of piece_hashes + files-count for every torrent.
        let hashes_of = |st: &TorrentState| -> (String, usize) {
            let m = st.metadata.as_ref();
            let mut h = Sha1::new();
            if let Some(m) = m {
                for ph in m.piece_hashes.iter() {
                    h.update(ph);
                }
            }
            let files = m.map(|m| m.files.len()).unwrap_or(0);
            (hex::encode(h.finalize()), files)
        };

        let all = db.load_torrent_states().unwrap();
        let info_hashes: Vec<String> = all.iter().map(|s| s.info_hash.clone()).collect();
        let total = info_hashes.len();
        let mut baseline = std::collections::HashMap::new();
        let mut with_hashes = 0usize;
        for ih in &info_hashes {
            let full = db.load_torrent_state(ih).unwrap().unwrap();
            let d = hashes_of(&full);
            if full
                .metadata
                .as_ref()
                .map(|m| !m.piece_hashes.is_empty())
                .unwrap_or(false)
            {
                with_hashes += 1;
            }
            baseline.insert(ih.clone(), d);
        }
        eprintln!("[validate] {total} torrents, {with_hashes} with piece hashes");

        // Drive the migration: bulk-load (stripped) + persist each, exactly as
        // the running app does, moving inline hashes into the meta table.
        let stripped_all = db.load_torrent_states().unwrap();
        db.save_torrent_states(&stripped_all).unwrap();

        // Re-verify: every torrent's hashes must be byte-identical.
        let mut mismatches = 0usize;
        for ih in &info_hashes {
            let after = db.load_torrent_state(ih).unwrap().unwrap();
            let d = hashes_of(&after);
            if baseline.get(ih) != Some(&d) {
                mismatches += 1;
                eprintln!(
                    "[validate] MISMATCH for {ih}: {:?} -> {:?}",
                    baseline.get(ih),
                    d
                );
            }
        }
        // Also confirm the main-table records are now lightweight and the scan
        // still reports hash presence for the migrated torrents.
        let presence: std::collections::HashMap<_, _> =
            db.scan_piece_hash_presence().unwrap().into_iter().collect();
        let scan_true = presence.values().filter(|v| **v).count();
        eprintln!(
            "[validate] after migration: {mismatches} mismatches, scan reports {scan_true} with hashes"
        );

        assert_eq!(
            mismatches, 0,
            "piece hashes must be preserved for every torrent"
        );
        assert_eq!(
            scan_true, with_hashes,
            "hash-presence count unchanged after migration"
        );
    }

    // ── Negative tests ───────────────────────────────────────────

    #[test]
    fn load_config_recovers_from_corrupt_blob_and_backs_it_up() {
        let (_dir, db) = create_test_db();
        {
            let w = db.db.begin_write().unwrap();
            {
                let mut t = w.open_table(CONFIG_TABLE).unwrap();
                t.insert(APP_CONFIG_KEY, b"{not json".as_slice())
                    .unwrap();
            }
            w.commit().unwrap();
        }

        let config = db.load_config().unwrap();
        assert_eq!(config.web_port, AppConfig::default().web_port, "falls back to defaults");

        let r = db.db.begin_read().unwrap();
        let t = r.open_table(CONFIG_TABLE).unwrap();
        let backed_up = t
            .get(APP_CONFIG_BACKUP_KEY)
            .unwrap()
            .expect("corrupt blob preserved under backup key")
            .value()
            .to_vec();
        assert_eq!(backed_up, b"{not json".to_vec());
    }

    #[test]
    fn load_torrent_state_errors_on_corrupt_record_but_missing_key_is_none() {
        let (_dir, db) = create_test_db();
        {
            let w = db.db.begin_write().unwrap();
            {
                let mut t = w.open_table(TORRENT_TABLE).unwrap();
                t.insert("corrupt", b"not json".as_slice()).unwrap();
            }
            w.commit().unwrap();
        }

        assert!(
            db.load_torrent_state("corrupt").is_err(),
            "corrupt record must surface as Err, not Ok(None)"
        );
        assert!(
            db.load_torrent_state("never_written").unwrap().is_none(),
            "a never-written key is Ok(None)"
        );
    }

    #[test]
    fn load_torrent_states_skips_corrupt_record_and_keeps_healthy_ones() {
        let (_dir, db) = create_test_db();
        db.save_torrent_state(&full_state("healthy", 3)).unwrap();
        {
            let w = db.db.begin_write().unwrap();
            {
                let mut t = w.open_table(TORRENT_TABLE).unwrap();
                t.insert("corrupt", b"not json".as_slice()).unwrap();
            }
            w.commit().unwrap();
        }

        let states = db.load_torrent_states().unwrap();
        assert_eq!(states.len(), 1, "corrupt record skipped, healthy one kept");
        assert_eq!(states[0].info_hash, "healthy");
    }

    #[test]
    fn open_errors_when_parent_is_a_regular_file() {
        let temp_dir = TempDir::new().unwrap();
        let blocker = temp_dir.path().join("blocker");
        std::fs::write(&blocker, b"not a directory").unwrap();
        let db_path = blocker.join("test.redb");

        assert!(AppDatabase::open(&db_path).is_err());
    }

    #[test]
    fn open_errors_when_path_is_an_existing_directory() {
        let temp_dir = TempDir::new().unwrap();
        let dir_path = temp_dir.path().join("a_directory");
        std::fs::create_dir_all(&dir_path).unwrap();

        assert!(AppDatabase::open(&dir_path).is_err());
    }
}
