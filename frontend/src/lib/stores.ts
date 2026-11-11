import { writable, derived } from "svelte/store";
import type {
  TorrentInfo,
  AppConfig,
  CategoryEntry,
  SortColumn,
  SortDirection,
  StatusFilter,
  RssFeedConfig,
  CategoryTreeNode,
  FilterCounts,
} from "./types";

export const torrents = writable<TorrentInfo[]>([]);
export const selectedHash = writable<string | null>(null);
export const currentFilter = writable<StatusFilter>("all");
export const currentCategory = writable<string | null>(null);
export const searchQuery = writable("");
export const config = writable<AppConfig | null>(null);
export const categories = writable<CategoryEntry[]>([]);
export const collapsedCategories = writable<Set<string>>(new Set());
export const sortColumn = writable<SortColumn | null>(null);
export const sortDir = writable<SortDirection>(0);

export const rssFeeds = writable<RssFeedConfig[]>([]);
export const rssPollInterval = writable(300);
export const rssConfigPath = writable("");

export const globalStats = writable({
  download_speed: 0,
  upload_speed: 0,
  active_torrents: 0,
  total_peers: 0,
});

export const authEnabled = writable(false);

export const UNCATEGORIZED = "\0uncategorized";

const STRING_COLS: ReadonlySet<SortColumn> = new Set<SortColumn>(["name", "status", "added_at", "completed_at"]);

function sortList(
  list: TorrentInfo[],
  col: SortColumn | null,
  dir: SortDirection,
): TorrentInfo[] {
  if (!col || dir === 0) return list;
  const isStr = STRING_COLS.has(col);
  return [...list].sort((a, b) => {
    let va: string | number = a[col] as string | number;
    let vb: string | number = b[col] as string | number;
    if (va == null) va = isStr ? "" : 0;
    if (vb == null) vb = isStr ? "" : 0;
    let cmp: number;
    if (isStr) {
      cmp = String(va).localeCompare(String(vb), undefined, {
        sensitivity: "base",
      });
    } else {
      cmp = (Number(va) || 0) - (Number(vb) || 0);
    }
    return cmp * dir;
  });
}

export const filterCounts = derived(
  torrents,
  ($torrents): FilterCounts => {
    const counts: FilterCounts = {
      all: $torrents.length,
      Downloading: 0,
      Seeding: 0,
      Completed: 0,
      Paused: 0,
      Queued: 0,
      Error: 0,
    };
    for (const t of $torrents) {
      if (t.status === "Downloading" || t.status === "Fetching Metadata")
        counts.Downloading++;
      else if (t.status === "Seeding") counts.Seeding++;
      else if (
        t.status === "Completed" ||
        t.status === "Already Complete"
      )
        counts.Completed++;
      else if (t.status === "Paused") counts.Paused++;
      else if (t.status === "Queued") counts.Queued++;
      else if (t.status === "Error") counts.Error++;
    }
    return counts;
  },
);

export const filteredTorrents = derived(
  [torrents, currentFilter, currentCategory, searchQuery, sortColumn, sortDir],
  ([
    $torrents,
    $filter,
    $category,
    $search,
    $sortCol,
    $sortDir,
  ]) => {
    let list = $torrents;

    if ($filter !== "all") {
      list = list.filter(
        (t) =>
          t.status === $filter ||
          (t.status === "Already Complete" && $filter === "Completed") ||
          (t.status === "Fetching Metadata" && $filter === "Downloading"),
      );
    }

    if ($category !== null) {
      if ($category === UNCATEGORIZED) {
        list = list.filter((t) => !t.category);
      } else {
        list = list.filter((t) => {
          if (!t.category) return false;
          return (
            t.category === $category ||
            t.category.startsWith($category + "/")
          );
        });
      }
    }

    if ($search) {
      const q = $search.toLowerCase();
      list = list.filter((t) => t.name.toLowerCase().includes(q));
    }

    return sortList(list, $sortCol, $sortDir);
  },
);

export const categoryTree = derived(
  [torrents, categories],
  ([$torrents, $categories]): CategoryTreeNode => {
    const torrentCounts: Record<string, number> = {};
    for (const t of $torrents) {
      if (t.category)
        torrentCounts[t.category] =
          (torrentCounts[t.category] || 0) + 1;
    }

    const allNames = new Set($categories.map((c) => c.name));
    for (const name of Object.keys(torrentCounts)) allNames.add(name);

    const root: CategoryTreeNode = {
      name: "",
      fullPath: "",
      directCount: 0,
      totalCount: 0,
      children: {},
    };

    for (const fullName of allNames) {
      const parts = fullName.split("/");
      let node = root;
      let pathSoFar = "";
      for (let i = 0; i < parts.length; i++) {
        pathSoFar += (i > 0 ? "/" : "") + parts[i];
        if (!node.children[parts[i]]) {
          node.children[parts[i]] = {
            name: parts[i],
            fullPath: pathSoFar,
            directCount: 0,
            totalCount: 0,
            children: {},
          };
        }
        node = node.children[parts[i]];
      }
    }

    function assignCounts(n: CategoryTreeNode): void {
      for (const child of Object.values(n.children)) {
        child.directCount = torrentCounts[child.fullPath] || 0;
        assignCounts(child);
      }
    }
    assignCounts(root);

    function computeTotal(n: CategoryTreeNode): number {
      let sum = n.directCount || 0;
      for (const child of Object.values(n.children)) {
        sum += computeTotal(child);
      }
      n.totalCount = sum;
      return sum;
    }
    computeTotal(root);

    return root;
  },
);

export const uncategorizedCount = derived(torrents, ($torrents) =>
  $torrents.filter((t) => !t.category).length,
);
