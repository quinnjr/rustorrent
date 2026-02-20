import type { TorrentInfo, AppConfig, CategoryEntry } from "./types";
import { api } from "./api";
import { state } from "./state";
import { renderTorrents, renderCategoryTree } from "./render";

export async function fetchTorrents(): Promise<void> {
  try {
    state.torrents = await api<TorrentInfo[]>("/api/torrents");
    renderTorrents();
    fetchCategories();
  } catch (e) {
    console.error("Failed to fetch torrents:", e);
  }
}

export async function fetchConfig(): Promise<void> {
  try {
    state.config = await api<AppConfig>("/api/config");
  } catch (e) {
    console.error("Failed to fetch config:", e);
  }
}

export async function fetchCategories(): Promise<void> {
  try {
    state.categories = await api<CategoryEntry[]>("/api/categories");
    renderCategoryTree();
  } catch (e) {
    console.error("Failed to fetch categories:", e);
  }
}
