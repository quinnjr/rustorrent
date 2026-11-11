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
  /** Per-torrent download speed limit, bytes/sec (0 = inherit/unlimited). */
  download_limit: number;
  /** Per-torrent upload speed limit, bytes/sec (0 = inherit/unlimited). */
  upload_limit: number;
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
  | "Queued"
  | "Fetching Metadata";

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

export type SmtpSecurity = "none" | "starttls" | "tls";

export interface SmtpConfig {
  enabled: boolean;
  host: string;
  port: number;
  security: SmtpSecurity;
  username: string;
  password: string;
  from: string;
  to: string[];
  notify_on_complete: boolean;
  timeout_secs: number;
}

export interface AppConfig {
  bind_address: string;
  web_port: number;
  default_save_path: string;
  incomplete_path: string | null;
  auto_start: boolean;
  /** Show the per-torrent add dialog; false = quick-add with defaults. */
  show_add_dialog: boolean;
  /** Remember the last-used save path and prefill new add dialogs with it. */
  remember_last_save_path: boolean;
  download: DownloadConfig;
  smtp?: SmtpConfig;
}

export interface CategoryEntry {
  name: string;
  save_subpath?: string | null;
  /** Absolute save-path override for this category, if configured. */
  default_save_path?: string | null;
  save_path?: string;
  torrent_count?: number;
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

export interface FilePriorityEntry {
  index: number;
  priority: FilePriorityLevel;
}

export interface BulkV2TorrentItem {
  torrent_data?: string;
  magnet?: string;
  server_path?: string;
  category?: string;
  save_path?: string;
  tags?: string[];
  file_priorities?: FilePriorityEntry[];
  /** Display-name override (snake_case to match the backend payload). */
  rename?: string;
  /** Start the torrent immediately; false leaves it paused. */
  auto_start?: boolean;
  sequential?: boolean;
  first_last_first?: boolean;
  content_layout?: ContentLayout;
  skip_hash_check?: boolean;
}

/** Per-file priority tiers, matching the backend `FilePriority` enum (case-sensitive). */
export type FilePriorityLevel = "Skip" | "Low" | "Normal" | "High" | "Maximum";

/** Content-layout choice; staged on the backend (stored, not yet enforced). */
export type ContentLayout = "Original" | "Subfolder" | "NoSubfolder";

/** Where a to-be-added torrent came from, plus its parsed metadata. */
export interface TorrentSource {
  kind: "file" | "magnet" | "directory";
  name: string;
  /** The uploaded .torrent, kept as a File so its bytes stay off the JS heap
   *  until the dialog is submitted (encoded to base64 lazily in buildPayload). */
  file?: File;
  magnetUri?: string;
  serverPath?: string;
  totalSize?: number;
  /** Present for parsed multi-file torrents; drives the priority tree. */
  files?: TorrentFileEntry[];
}

/** The per-torrent settings a user edits in an add dialog. */
export interface AddSettings {
  savePath: string;
  category: string;
  rename: string;
  /** Comma-separated tags, as typed in the add dialog's Tags field. */
  tags: string;
  contentLayout: ContentLayout;
  startPaused: boolean;
  skipHashCheck: boolean;
  sequential: boolean;
  firstLastFirst: boolean;
}

/** One stacked add dialog: its source, live settings, and window placement. */
export interface AddDialogState {
  id: number;
  source: TorrentSource;
  settings: AddSettings;
  /** Per-file priority, index-aligned with `source.files`. */
  priorities: FilePriorityLevel[];
  pos: { x: number; y: number };
  z: number;
  submitting: boolean;
  error: string | null;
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
