export interface FileInfoResponse {
  index: number;
  path: string;
  size: number;
  priority: string;
}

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
  completed_at: string | null;
  eta: number | null;
  category: string | null;
  tags: string[];
  source: string;
  ratio: number;
  /** Populated when status === "Error"; explains why the engine stopped. */
  error_message?: string;
}

export interface TorrentDetailInfo extends TorrentInfo {
  files: FileInfoResponse[];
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
  | "added_at"
  | "completed_at"
>;

export type SortDirection = 1 | -1 | 0;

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

export interface StatsUpdatePayload {
  download_speed: number;
  upload_speed: number;
  active_torrents: number;
  total_peers: number;
  torrents: TorrentUpdate[];
}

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

export interface FilterCounts {
  all: number;
  Downloading: number;
  Seeding: number;
  Completed: number;
  Paused: number;
  Queued: number;
  Error: number;
}

export type StatusFilter = "all" | TorrentStatus;

export interface RssFeedConfig {
  label: string;
  url: string;
  search: string;
  category: string;
  enabled: boolean;
  search_description: boolean;
  /** Skip batch/season releases, preferring individual episodes. */
  exclude_batch?: boolean;
}

export interface RssConfigResponse {
  poll_interval: number;
  feeds: RssFeedConfig[];
  config_path: string;
}

export interface BulkAddResult {
  added: number;
  merged: number;
  failed: number;
  errors: string[];
}

export interface TorrentFileEntry {
  path: string;
  size: number;
}

export interface TorrentEntry {
  id: string;
  name: string;
  source: "file" | "magnet" | "directory";
  category: string;
  savePath: string;
  tags: string;
  base64?: string;
  magnetUri?: string;
  serverPath?: string;
  totalSize?: number;
  files?: TorrentFileEntry[];
  /** Indices of files that are deselected (priority=Skip). */
  skippedFiles?: Set<number>;
}

export interface FilePriorityEntry {
  index: number;
  priority: string;
}

export interface BulkV2TorrentItem {
  torrent_data?: string;
  magnet?: string;
  server_path?: string;
  category?: string;
  save_path?: string;
  tags?: string[];
  file_priorities?: FilePriorityEntry[];
}

export interface BulkV2Request {
  torrents: BulkV2TorrentItem[];
}

export interface ScanPreviewItem {
  name: string;
  info_hash: string;
  total_size: number;
  path: string;
}

export interface ScanPreviewResponse {
  torrents: ScanPreviewItem[];
  errors: string[];
}

export interface ImportResult {
  imported: number;
  errors: string[];
}

export interface VerifyResponse {
  all_valid: boolean;
  valid_pieces: number;
  total_pieces: number;
  progress: number;
}
