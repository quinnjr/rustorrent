import type {
  TorrentInfo,
  AppConfig,
  CategoryEntry,
  SortColumn,
  SortDirection,
  StatusFilter,
  RssFeedConfig,
} from "./types";

/**
 * Centralised, mutable application state.
 *
 * Every module imports the same singleton — mutations are visible
 * everywhere without manual propagation.
 */
export const state = {
  torrents: [] as TorrentInfo[],
  selectedHash: null as string | null,
  currentFilter: "all" as StatusFilter,
  currentCategory: null as string | null,
  searchQuery: "",
  ws: null as WebSocket | null,
  config: null as AppConfig | null,
  categories: [] as CategoryEntry[],
  collapsedCategories: new Set<string>(),
  sortColumn: null as SortColumn | null,
  sortDir: 0 as SortDirection,
  // RSS state
  rssFeeds: [] as RssFeedConfig[],
  rssPollInterval: 300,
  rssConfigPath: "",
};
