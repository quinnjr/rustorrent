import { get, writable } from "svelte/store";
import { config, categories } from "./stores";
import { fetchTorrents } from "./data";
import { api } from "./api";
import type {
  AddDialogState,
  AddSettings,
  BulkAddResult,
  BulkV2Request,
  BulkV2TorrentItem,
  FilePriorityEntry,
  FilePriorityLevel,
  TorrentSource,
} from "./types";

/** Live stack of open add dialogs, front-most = highest `z`. */
export const addDialogs = writable<AddDialogState[]>([]);

const CASCADE_STEP = 28;
const CASCADE_ORIGIN = { x: 120, y: 84 };
/** Wrap the cascade so a long stack doesn't march off-screen. */
const CASCADE_WRAP = 8;
const LAST_SAVE_PATH_KEY = "rustorrent:lastSavePath";

let nextId = 1;
let topZ = 100;
let cascadeIndex = 0;

/** Next cascade offset, stepping down-right and wrapping every `CASCADE_WRAP`. */
export function nextCascadePos(): { x: number; y: number } {
  const step = cascadeIndex++ % CASCADE_WRAP;
  return {
    x: CASCADE_ORIGIN.x + step * CASCADE_STEP,
    y: CASCADE_ORIGIN.y + step * CASCADE_STEP,
  };
}

/**
 * Resolve the save path to prefill for a given category:
 * per-category override → last-used (if remembering) → global default.
 */
export function resolveSavePath(category: string): string {
  const cats = get(categories);
  const cfg = get(config);
  if (category) {
    const cat = cats.find((c) => c.name === category);
    // Prefer an absolute override, then the backend-resolved <root>/<subdir>
    // path. Without this a normal (override-less) category would fall through
    // to the global root and file torrents outside their subfolder.
    if (cat) return cat.default_save_path ?? cat.save_path ?? "";
  }
  if (cfg?.remember_last_save_path) {
    try {
      const last = localStorage.getItem(LAST_SAVE_PATH_KEY);
      if (last) return last;
    } catch {
      /* localStorage unavailable — fall through to global default */
    }
  }
  return cfg?.default_save_path ?? "";
}

function defaultSettings(): AddSettings {
  const cfg = get(config);
  return {
    savePath: "",
    category: "",
    rename: "",
    tags: "",
    contentLayout: "Original",
    startPaused: cfg ? !cfg.auto_start : false,
    skipHashCheck: false,
    sequential: false,
    firstLastFirst: false,
  };
}

/**
 * Open a new dialog for `source`, cascaded and brought to front.
 * `prefill` overrides individual settings (e.g. a preset category).
 * Returns the new dialog's id.
 */
export function pushDialog(
  source: TorrentSource,
  prefill: Partial<AddSettings> = {},
): number {
  const id = nextId++;
  const settings: AddSettings = { ...defaultSettings(), ...prefill };
  if (!settings.savePath) settings.savePath = resolveSavePath(settings.category);

  const priorities: FilePriorityLevel[] = (source.files ?? []).map(
    () => "Normal",
  );

  const dialog: AddDialogState = {
    id,
    source,
    settings,
    priorities,
    pos: nextCascadePos(),
    z: ++topZ,
    submitting: false,
    error: null,
  };
  addDialogs.update((d) => [...d, dialog]);
  return id;
}

export function removeDialog(id: number): void {
  addDialogs.update((d) => d.filter((x) => x.id !== id));
}

/** Raise `id` above every other dialog. */
export function bringToFront(id: number): void {
  addDialogs.update((d) =>
    d.map((x) => (x.id === id ? { ...x, z: ++topZ } : x)),
  );
}

/** Merge `partial` into every open dialog's settings (the "apply to all" shortcut). */
export function applyToAll(partial: Partial<AddSettings>): void {
  addDialogs.update((d) =>
    d.map((x) => ({ ...x, settings: { ...x.settings, ...partial } })),
  );
}

/** Persist the last-used save path when the user opts into remembering it. */
function rememberSavePath(path: string): void {
  const cfg = get(config);
  if (cfg?.remember_last_save_path && path) {
    try {
      localStorage.setItem(LAST_SAVE_PATH_KEY, path);
    } catch {
      /* ignore — persistence is best-effort */
    }
  }
}

/**
 * Merge `patch` into one dialog's top-level fields (e.g. `pos`, `priorities`,
 * `submitting`). This is the only supported way to mutate a dialog — the
 * store holds plain objects, so mutating `dialog.pos.x` or `dialog.priorities[i]`
 * in place (via a two-way `bind:`) never produces a new array/object reference
 * and Svelte's store subscription never notices the change.
 */
export function patchDialog(id: number, patch: Partial<AddDialogState>): void {
  addDialogs.update((d) => d.map((x) => (x.id === id ? { ...x, ...patch } : x)));
}

/** Merge `patch` into one dialog's `settings` (see {@link patchDialog}). */
export function patchDialogSettings(id: number, patch: Partial<AddSettings>): void {
  addDialogs.update((d) =>
    d.map((x) => (x.id === id ? { ...x, settings: { ...x.settings, ...patch } } : x)),
  );
}

/**
 * Submit one dialog to `/api/torrents/bulk-v2`. On success removes the dialog,
 * persists the save path, and refreshes the torrent/category lists. On failure
 * writes the error back onto the dialog and leaves it open. Returns whether it
 * succeeded. Pass `refresh=false` to skip the list refresh (the batch caller
 * refreshes once after the whole stack).
 */
export async function submitDialog(
  dialog: AddDialogState,
  refresh = true,
): Promise<boolean> {
  // In-flight guard: a stale snapshot (e.g. a double-click racing ahead of
  // the store update, or two callers submitting the same dialog) must not
  // fire the request twice.
  if (dialog.submitting) return false;
  patchDialog(dialog.id, { submitting: true, error: null });
  try {
    const item = await buildPayload(dialog);
    // Use the shared api() wrapper so a 401 redirects to /login (raw fetch
    // would just show a stray error on a stacked add after session expiry).
    // bulk-v2 returns 200 with the result body even when items fail, so the
    // failed-count check below still applies.
    const result = await api<BulkAddResult>("/api/torrents/bulk-v2", {
      method: "POST",
      body: JSON.stringify({ torrents: [item] } satisfies BulkV2Request),
    });
    if (result.failed > 0) {
      patchDialog(dialog.id, {
        submitting: false,
        error: result.errors[0] ?? "Failed to add torrent",
      });
      return false;
    }
    rememberSavePath(dialog.settings.savePath);
    removeDialog(dialog.id);
    // fetchTorrents already refreshes categories; skip when the caller batches.
    if (refresh) fetchTorrents();
    return true;
  } catch (e) {
    patchDialog(dialog.id, {
      submitting: false,
      error: e instanceof Error ? e.message : String(e),
    });
    return false;
  }
}

/**
 * Submit every open dialog (the stack "Add all" action). Submits concurrently
 * — each dialog keeps its own request so per-dialog error attribution and the
 * "failed dialogs stay open" behaviour are preserved — then refreshes the
 * torrent/category lists once instead of once per dialog.
 */
export async function submitAll(): Promise<void> {
  const snapshot = get(addDialogs);
  await Promise.all(snapshot.map((dialog) => submitDialog(dialog, false)));
  fetchTorrents();
}

/**
 * Submit only the dialogs in `ids` (e.g. the ones a quick-add just pushed).
 * Unlike {@link submitAll}, this never touches other dialogs already on the
 * stack — in particular it won't re-submit an older dialog that previously
 * failed and is still open waiting for the user to retry or cancel it.
 */
export async function submitDialogs(ids: number[]): Promise<void> {
  if (ids.length === 0) return;
  const wanted = new Set(ids);
  const snapshot = get(addDialogs).filter((d) => wanted.has(d.id));
  await Promise.all(snapshot.map((dialog) => submitDialog(dialog, false)));
  fetchTorrents();
}

/** Encode a File to raw base64 (no data-URL prefix). */
function fileToBase64(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve((reader.result as string).split(",")[1]);
    // Reject with a real Error (reader.error is a DOMException) so the dialog
    // shows a usable message instead of "[object ProgressEvent]".
    reader.onerror = () =>
      reject(reader.error ?? new Error(`Failed to read ${file.name}`));
    reader.readAsDataURL(file);
  });
}

/**
 * Build the `/api/torrents/bulk-v2` item for one dialog. Async because the
 * uploaded `.torrent` is base64-encoded lazily here (kept as a File until
 * submit so its bytes don't sit on the JS heap for every stacked dialog).
 */
export async function buildPayload(
  dialog: AddDialogState,
): Promise<BulkV2TorrentItem> {
  const { source, settings, priorities } = dialog;
  const item: BulkV2TorrentItem = {};

  if (source.kind === "file" && source.file) {
    item.torrent_data = await fileToBase64(source.file);
  } else if (source.kind === "magnet" && source.magnetUri) {
    item.magnet = source.magnetUri;
  } else if (source.kind === "directory" && source.serverPath) {
    item.server_path = source.serverPath;
  }

  if (settings.category) item.category = settings.category;

  const savePath = settings.savePath.trim();
  if (savePath) item.save_path = savePath;

  const rename = settings.rename.trim();
  if (rename) item.rename = rename;

  const tags = settings.tags
    .split(",")
    .map((t) => t.trim())
    .filter((t) => t.length > 0);
  if (tags.length > 0) item.tags = tags;

  item.auto_start = !settings.startPaused;
  item.content_layout = settings.contentLayout;
  if (settings.sequential) item.sequential = true;
  if (settings.firstLastFirst) item.first_last_first = true;
  if (settings.skipHashCheck) item.skip_hash_check = true;

  // Only send priorities when at least one file deviates from Normal; build
  // the array only in that case rather than allocating-then-discarding.
  if (
    source.files &&
    source.files.length > 0 &&
    priorities.some((p) => p !== "Normal")
  ) {
    const fp: FilePriorityEntry[] = priorities.map((priority, index) => ({
      index,
      priority,
    }));
    item.file_priorities = fp;
  }

  return item;
}
