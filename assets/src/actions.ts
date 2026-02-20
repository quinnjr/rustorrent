import { api } from "./api";
import { state } from "./state";
import { renderTorrents, renderCategoryTree } from "./render";
import { fetchTorrents } from "./data";
import { formatSize, $ } from "./utils";

// ── Torrent Actions ─────────────────────────────────────────────────

export async function torrentAction(
  hash: string,
  action: string,
): Promise<void> {
  try {
    await api(`/api/torrents/${hash}/${action}`, { method: "POST" });
    fetchTorrents();
  } catch (e) {
    alert("Action failed: " + (e as Error).message);
  }
}

interface VerifyResponse {
  all_valid: boolean;
  valid_pieces: number;
  total_pieces: number;
  progress: number;
}

export async function verifyTorrent(hash: string): Promise<void> {
  try {
    const resp = await api<VerifyResponse>(`/api/torrents/${hash}/verify`, {
      method: "POST",
    });
    const msg = resp.all_valid
      ? `Verified: all ${resp.valid_pieces}/${resp.total_pieces} pieces valid — seeding`
      : `Incomplete: ${resp.valid_pieces}/${resp.total_pieces} pieces valid (${(resp.progress * 100).toFixed(1)}%)`;
    alert(msg);
    fetchTorrents();
  } catch (e) {
    alert("Verify failed: " + (e as Error).message);
  }
}

export async function removeTorrent(hash: string): Promise<void> {
  if (!confirm("Remove this torrent?")) return;
  try {
    await fetch(`/api/torrents/${hash}`, { method: "DELETE" });
    state.torrents = state.torrents.filter((t) => t.info_hash !== hash);
    if (state.selectedHash === hash) {
      state.selectedHash = null;
      $("detailPanel").classList.add("hidden");
    }
    renderTorrents();
  } catch (e) {
    alert("Remove failed: " + (e as Error).message);
  }
}

export async function bulkAction(action: string): Promise<void> {
  for (const t of state.torrents) {
    try {
      await api(`/api/torrents/${t.info_hash}/${action}`, { method: "POST" });
    } catch {
      // ignore individual failures
    }
  }
  fetchTorrents();
}

// ── Detail Panel ────────────────────────────────────────────────────

export function selectTorrent(hash: string): void {
  state.selectedHash = hash;
  const t = state.torrents.find((x) => x.info_hash === hash);
  if (!t) return;

  $("detailPanel").classList.remove("hidden");
  $("detName").textContent = t.name;
  $("detHash").textContent = t.info_hash;
  $("detSource").textContent = t.source;
  $("detPath").textContent = t.save_path;
  $("detSize").textContent = formatSize(t.total_size);
  $("detAdded").textContent = t.added_at
    ? new Date(t.added_at).toLocaleString()
    : "\u2014";
  $("detDownloaded").textContent = formatSize(t.downloaded);
  $("detUploaded").textContent = formatSize(t.uploaded);
  $("detRatio").textContent = t.ratio != null ? t.ratio.toFixed(2) : "0.00";
  $("detCategory").textContent = t.category || "\u2014";
  $("detTags").textContent = t.tags?.length ? t.tags.join(", ") : "\u2014";
  renderTorrents();
}

export function closeDetailPanel(): void {
  $("detailPanel").classList.add("hidden");
  state.selectedHash = null;
  renderTorrents();
}

// ── Category / Filter helpers ───────────────────────────────────────

export function filterByCategory(cat: string | null): void {
  state.currentCategory = cat;
  if (cat !== null) {
    state.currentFilter = "all";
    document.querySelectorAll<HTMLElement>(".filter-item").forEach((f) => {
      f.classList.remove("bg-blue-600/10", "text-blue-400");
      f.classList.add("text-gray-400");
    });
    const allFilter = document.querySelector<HTMLElement>(
      '[data-filter="all"]',
    );
    if (allFilter) {
      allFilter.classList.remove("text-gray-400");
      allFilter.classList.add("bg-blue-600/10", "text-blue-400");
    }
  }
  renderTorrents();
  renderCategoryTree();
}

export function toggleCategory(fullPath: string): void {
  if (state.collapsedCategories.has(fullPath)) {
    state.collapsedCategories.delete(fullPath);
  } else {
    state.collapsedCategories.add(fullPath);
  }
  renderCategoryTree();
}
