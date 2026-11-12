import type { TorrentInfo, TorrentDetailInfo, AppConfig, CategoryEntry } from "./types";
import { api } from "./api";
import { torrents, config, categories } from "./stores";

export async function fetchTorrents(): Promise<void> {
  try {
    const data = await api<TorrentInfo[]>("/api/torrents");
    torrents.set(data);
    fetchCategories();
  } catch (e) {
    console.error("Failed to fetch torrents:", e);
  }
}

export async function fetchConfig(): Promise<void> {
  try {
    config.set(await api<AppConfig>("/api/config"));
  } catch (e) {
    console.error("Failed to fetch config:", e);
  }
}

export async function fetchCategories(): Promise<void> {
  try {
    const raw = await api<CategoryEntry[]>("/api/categories");
    categories.set(
      [...raw].sort((a, b) =>
        a.name.localeCompare(b.name, undefined, { sensitivity: "base" }),
      ),
    );
  } catch (e) {
    console.error("Failed to fetch categories:", e);
  }
}

export async function fetchTorrentDetail(hash: string): Promise<TorrentDetailInfo> {
  return api<TorrentDetailInfo>(`/api/torrents/${hash}`);
}

/**
 * Create a category, treating 409 (already exists) as success, then refresh
 * the category list. Throws on a real failure. Uses a raw fetch rather than
 * `api()` because 409 must not be treated as an error here.
 */
export async function createCategory(name: string): Promise<void> {
  const res = await fetch("/api/categories", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ name }),
  });
  // Match api()/sse.ts: an expired session must redirect to /login rather
  // than surface as a stray "failed to create category" error.
  if (res.status === 401) {
    window.location.href = "/login";
    throw new Error("Session expired");
  }
  if (!res.ok && res.status !== 409) {
    throw new Error((await res.text()) || "Failed to create category");
  }
  await fetchCategories();
}

export async function setFilePriorities(
  hash: string,
  priorities: { index: number; priority: string }[],
): Promise<void> {
  await api(`/api/torrents/${hash}/files`, {
    method: "POST",
    body: JSON.stringify({ priorities }),
  });
}
