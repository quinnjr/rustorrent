import { get } from "svelte/store";
import type { VerifyResponse } from "./types";
import { api } from "./api";
import { torrents, selectedHash } from "./stores";
import { fetchTorrents } from "./data";

export async function torrentAction(hash: string, action: string): Promise<void> {
  try {
    await api(`/api/torrents/${hash}/${action}`, { method: "POST" });
    fetchTorrents();
  } catch (e) {
    alert("Action failed: " + (e as Error).message);
  }
}

export async function verifyTorrent(hash: string): Promise<void> {
  try {
    const resp = await api<VerifyResponse>(`/api/torrents/${hash}/verify`, { method: "POST" });
    const msg = resp.all_valid
      ? `Verified: all ${resp.valid_pieces}/${resp.total_pieces} pieces valid`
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
    torrents.update((list) => list.filter((t) => t.info_hash !== hash));
    const sel = get(selectedHash);
    if (sel === hash) selectedHash.set(null);
  } catch (e) {
    alert("Remove failed: " + (e as Error).message);
  }
}

export async function bulkAction(action: string): Promise<void> {
  const list = get(torrents);
  for (const t of list) {
    try {
      await api(`/api/torrents/${t.info_hash}/${action}`, { method: "POST" });
    } catch {
      // ignore individual failures
    }
  }
  fetchTorrents();
}
