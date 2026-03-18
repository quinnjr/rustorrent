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
    categories.set(raw.sort((a, b) => b.name.localeCompare(a.name)));
  } catch (e) {
    console.error("Failed to fetch categories:", e);
  }
}

export async function fetchTorrentDetail(hash: string): Promise<TorrentDetailInfo> {
  return api<TorrentDetailInfo>(`/api/torrents/${hash}`);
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
