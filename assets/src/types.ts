// ── Torrent Data ────────────────────────────────────────────────────

export interface TorrentInfo {
  info_hash: string;
  name: string;
  status: TorrentStatus;
  progress: number;
  total_size: number;
  downloaded: number;
  uploaded: number;
  download_speed: number;
  upload_speed: number;
  peers: number;
  seeds: number;
  save_path: string;
  added_at: string;
  eta: number | null;
  category: string | null;
  tags: string[];
  source: string;
  ratio: number;
}

export type TorrentStatus =
  | "Downloading"
  | "Seeding"
  | "Completed"
  | "Already Complete"
  | "Paused"
  | "Error"
  | "Checking"
  | "Queued";

export type SortColumn = keyof Pick<
  TorrentInfo,
  | "name"
  | "total_size"
  | "progress"
  | "status"
  | "seeds"
  | "peers"
  | "download_speed"
  | "upload_speed"
  | "ratio"
  | "eta"
>;

/** 1 = ascending, -1 = descending, 0 = unsorted */
export type SortDirection = 1 | -1 | 0;

// ── WebSocket Messages ──────────────────────────────────────────────

export interface TorrentUpdate {
  info_hash: string;
  progress: number;
  status: TorrentStatus;
  download_speed: number;
  upload_speed: number;
  peers: number;
  seeds: number;
  downloaded: number;
  uploaded: number;
}

export interface WsStatsUpdate {
  type: "stats_update";
  download_speed: number;
  upload_speed: number;
  active_torrents: number;
  total_peers: number;
  torrents: TorrentUpdate[];
}

export interface WsEvent {
  type: "event";
  event_type: string;
  info_hash: string | null;
  message: string | null;
  progress: number | null;
  speed: number | null;
  peers: number | null;
}

export type WsMessage = WsStatsUpdate | WsEvent;

// ── Configuration ───────────────────────────────────────────────────

export interface DownloadConfig {
  max_downloads: number;
  max_peers_per_torrent: number;
  max_total_connections: number;
  download_limit: number;
  upload_limit: number;
  port_range: [number, number];
  enable_dht: boolean;
  enable_pex: boolean;
  enable_lpd: boolean;
  preallocate: boolean;
  verify_on_complete: boolean;
  seed_ratio_limit: number;
}

export interface AppConfig {
  bind_address: string;
  web_port: number;
  default_save_path: string;
  incomplete_path: string | null;
  auto_start: boolean;
  download: DownloadConfig;
}

// ── Categories ──────────────────────────────────────────────────────

export interface CategoryEntry {
  name: string;
  save_path?: string;
}

export interface CategoryTreeNode {
  name: string;
  fullPath: string;
  directCount: number;
  totalCount: number;
  children: Record<string, CategoryTreeNode>;
}

// ── Filter Counts ───────────────────────────────────────────────────

export interface FilterCounts {
  all: number;
  Downloading: number;
  Seeding: number;
  Completed: number;
  Paused: number;
  Error: number;
}

export type StatusFilter = "all" | TorrentStatus;

// ── RSS Feed Configuration ──────────────────────────────────────────

export interface RssFeedConfig {
  label: string;
  url: string;
  search: string;
  category: string;
  enabled: boolean;
  search_description: boolean;
}

export interface RssConfigResponse {
  poll_interval: number;
  feeds: RssFeedConfig[];
  config_path: string;
}
