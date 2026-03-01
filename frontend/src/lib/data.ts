import type { TorrentInfo, AppConfig, CategoryEntry } from "./types";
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
    categories.set(await api<CategoryEntry[]>("/api/categories"));
  } catch (e) {
    console.error("Failed to fetch categories:", e);
  }
}
