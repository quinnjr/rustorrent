import type {
  TorrentInfo,
  TorrentStatus,
  FilterCounts,
  CategoryTreeNode,
  SortColumn,
} from "./types";
import { state } from "./state";
import { sortTorrents } from "./sort";
import { formatSize, formatSpeed, formatEta, esc, $ } from "./utils";

// ── Sort Indicators ─────────────────────────────────────────────────

export function updateSortIndicators(): void {
  const header = $("sortHeader");
  header.querySelectorAll<HTMLTableCellElement>("th[data-sort]").forEach((th) => {
    const icon = th.querySelector<HTMLElement>(".sort-icon");
    if (!icon) return;
    const col = th.dataset["sort"] as SortColumn;
    if (col === state.sortColumn && state.sortDir !== 0) {
      icon.className = `sort-icon text-[9px] ml-0.5 opacity-100 fa-solid ${
        state.sortDir === 1 ? "fa-caret-up" : "fa-caret-down"
      }`;
      th.classList.add("text-blue-400");
      th.classList.remove("text-gray-400");
    } else {
      icon.className = "sort-icon text-[9px] ml-0.5 opacity-0";
      th.classList.remove("text-blue-400");
      th.classList.add("text-gray-400");
    }
  });
}

// ── Status Badge ────────────────────────────────────────────────────

function getStatusClass(s: TorrentStatus | string): string {
  switch (s) {
    case "Downloading":
      return "bg-blue-500/20 text-blue-400";
    case "Seeding":
      return "bg-green-500/20 text-green-400";
    case "Completed":
    case "Already Complete":
      return "bg-green-500/20 text-green-400";
    case "Paused":
      return "bg-gray-500/20 text-gray-400";
    case "Error":
      return "bg-red-500/20 text-red-400";
    case "Checking":
      return "bg-amber-500/20 text-amber-400";
    case "Queued":
      return "bg-gray-500/20 text-gray-400";
    default:
      return "bg-gray-500/20 text-gray-400";
  }
}

// ── Filter Counts ───────────────────────────────────────────────────

function computeFilterCounts(): FilterCounts {
  const counts: FilterCounts = {
    all: state.torrents.length,
    Downloading: 0,
    Seeding: 0,
    Completed: 0,
    Paused: 0,
    Error: 0,
  };
  for (const t of state.torrents) {
    if (t.status === "Downloading") counts.Downloading++;
    else if (t.status === "Seeding") counts.Seeding++;
    else if (t.status === "Completed" || t.status === "Already Complete")
      counts.Completed++;
    else if (t.status === "Paused") counts.Paused++;
    else if (t.status === "Error") counts.Error++;
  }
  return counts;
}

function updateFilterCounts(): void {
  const counts = computeFilterCounts();
  $("countAll").textContent = String(counts.all);
  $("countDownloading").textContent = String(counts.Downloading);
  $("countSeeding").textContent = String(counts.Seeding);
  $("countCompleted").textContent = String(counts.Completed);
  $("countPaused").textContent = String(counts.Paused);
  $("countError").textContent = String(counts.Error);

  renderCategoryTree();
}

// ── Category Tree ───────────────────────────────────────────────────

function buildCategoryTree(): CategoryTreeNode {
  const torrentCounts: Record<string, number> = {};
  for (const t of state.torrents) {
    if (t.category)
      torrentCounts[t.category] = (torrentCounts[t.category] || 0) + 1;
  }

  const allNames = new Set(state.categories.map((c) => c.name));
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

  function assignCounts(node: CategoryTreeNode): void {
    for (const child of Object.values(node.children)) {
      child.directCount = torrentCounts[child.fullPath] || 0;
      assignCounts(child);
    }
  }
  assignCounts(root);

  function totalCount(node: CategoryTreeNode): number {
    let sum = node.directCount || 0;
    for (const child of Object.values(node.children)) {
      sum += totalCount(child);
    }
    node.totalCount = sum;
    return sum;
  }
  totalCount(root);

  return root;
}

/** Sentinel value used for the "Uncategorized" virtual category. */
export const UNCATEGORIZED = "\0uncategorized";

function buildUncategorizedEntry(): string {
  const count = state.torrents.filter((t) => !t.category).length;
  const active = state.currentCategory === UNCATEGORIZED;
  const cls = active
    ? "bg-blue-600/10 text-blue-400"
    : "text-gray-400 hover:bg-surface-700 hover:text-gray-200";
  const iconCls = active ? "text-blue-400" : "text-gray-500";
  const badgeCls = active ? "bg-blue-600/20 text-blue-300" : "text-gray-600";
  return [
    `<a href="#" data-action="filter-category" data-category="${esc(UNCATEGORIZED)}" class="cat-item flex items-center gap-2 px-2.5 py-1.5 text-xs rounded-md transition ${cls}">`,
    `<i class="fa-solid fa-folder w-4 text-center text-[10px] ${iconCls}"></i>`,
    `<span class="flex-1">Uncategorized</span>`,
    `<span class="text-[10px] ${badgeCls} px-1.5 py-0.5 rounded-full">${count}</span>`,
    `</a>`,
  ].join("");
}

export function renderCategoryTree(): void {
  const catList = $("categoryList");
  const tree = buildCategoryTree();

  const children = Object.values(tree.children);
  if (children.length === 0) {
    catList.innerHTML =
      '<p class="text-xs text-gray-600 px-2.5 py-1">No categories</p>';
    return;
  }

  children.sort((a, b) => a.name.localeCompare(b.name));

  let html = "";

  // "All Categories" link
  const allActive =
    state.currentCategory === null && state.currentFilter === "all";
  html += `<a href="#" data-action="filter-category" class="cat-item flex items-center gap-2 px-2.5 py-1.5 text-xs rounded-md transition ${
    allActive
      ? "bg-blue-600/10 text-blue-400"
      : "text-gray-400 hover:bg-surface-700 hover:text-gray-200"
  }">
        <i class="fa-solid fa-folder-open w-4 text-center text-[10px]"></i>
        <span class="flex-1">All Categories</span>
        <span class="text-[10px] ${
          allActive ? "bg-blue-600/20 text-blue-300" : "text-gray-600"
        } px-1.5 py-0.5 rounded-full">${state.torrents.length}</span>
    </a>`;

  // Uncategorized entry
  html += buildUncategorizedEntry();

  function renderNode(node: CategoryTreeNode, depth: number): void {
    const hasChildren = Object.keys(node.children).length > 0;
    const isCollapsed = state.collapsedCategories.has(node.fullPath);
    const isActive = state.currentCategory === node.fullPath;
    const indent = depth * 12;
    const sortedChildren = Object.values(node.children).sort((a, b) =>
      a.name.localeCompare(b.name),
    );

    html += `<div class="flex items-center gap-1 px-1 py-0.5 text-xs rounded-md transition ${
      isActive
        ? "bg-blue-600/10 text-blue-400"
        : "text-gray-400 hover:bg-surface-700 hover:text-gray-200"
    }" style="padding-left:${8 + indent}px">`;

    if (hasChildren) {
      html += `<button data-action="toggle-category" data-category="${esc(node.fullPath)}" class="p-0.5 text-gray-500 hover:text-gray-300 transition w-4 text-center" title="${isCollapsed ? "Expand" : "Collapse"}">
                <i class="fa-solid ${isCollapsed ? "fa-chevron-right" : "fa-chevron-down"} text-[8px]"></i>
            </button>`;
    } else {
      html += '<span class="w-4"></span>';
    }

    html += `<a href="#" data-action="filter-category" data-category="${esc(node.fullPath)}" class="flex-1 flex items-center gap-1.5 py-1 truncate" title="${esc(node.fullPath)}">
            <i class="fa-solid ${hasChildren ? "fa-folder" : "fa-folder-open"} w-3.5 text-center text-[10px] ${isActive ? "text-blue-400" : "text-gray-500"}"></i>
            <span class="truncate">${esc(node.name)}</span>
        </a>`;

    const displayCount = hasChildren ? node.totalCount : node.directCount;
    html += `<span class="text-[10px] ${
      isActive ? "bg-blue-600/20 text-blue-300" : "text-gray-600"
    } px-1.5 py-0.5 rounded-full shrink-0">${displayCount}</span>`;
    html += "</div>";

    if (hasChildren && !isCollapsed) {
      for (const child of sortedChildren) {
        renderNode(child, depth + 1);
      }
    }
  }

  for (const child of children) {
    renderNode(child, 0);
  }

  catList.innerHTML = html;
}

// ── Torrent Row Rendering ───────────────────────────────────────────

function renderTorrentRow(t: TorrentInfo): string {
  const pct = (t.progress * 100).toFixed(1);
  const statusClass = getStatusClass(t.status);
  const isSelected = t.info_hash === state.selectedHash;

  const toggleAction =
    t.status === "Paused" ? "torrent-start" : "torrent-pause";
  const toggleIcon =
    t.status === "Paused" ? "fa-play" : "fa-pause";
  const toggleColor =
    t.status === "Paused"
      ? "hover:text-green-400"
      : "hover:text-amber-400";
  const toggleTitle = t.status === "Paused" ? "Start" : "Pause";

  return `<tr class="torrent-row cursor-pointer${isSelected ? " selected" : ""}" data-action="select" data-hash="${t.info_hash}">
        <td class="px-4 py-2.5"><div class="font-medium text-gray-200 truncate max-w-xs" title="${esc(t.name)}">${esc(t.name)}</div>${t.category ? `<span class="text-[10px] text-gray-500">${esc(t.category)}</span>` : ""}</td>
        <td class="px-3 py-2.5 text-right text-gray-400 tabular-nums">${formatSize(t.total_size)}</td>
        <td class="px-3 py-2.5"><div class="flex items-center gap-2"><div class="flex-1 h-1.5 bg-surface-600 rounded-full overflow-hidden"><div class="h-full rounded-full ${t.progress >= 1 ? "bg-green-500" : "bg-blue-500"}" style="width:${pct}%"></div></div><span class="text-[10px] tabular-nums text-gray-400 w-10 text-right">${pct}%</span></div></td>
        <td class="px-3 py-2.5 text-center"><span class="inline-block px-2 py-0.5 rounded-full text-[10px] font-medium ${statusClass}">${t.status}</span></td>
        <td class="px-3 py-2.5 text-center tabular-nums text-gray-400">${t.seeds}</td>
        <td class="px-3 py-2.5 text-center tabular-nums text-gray-400">${t.peers}</td>
        <td class="px-3 py-2.5 text-right tabular-nums text-green-400">${t.download_speed > 0 ? formatSpeed(t.download_speed) : "\u2014"}</td>
        <td class="px-3 py-2.5 text-right tabular-nums text-purple-400">${t.upload_speed > 0 ? formatSpeed(t.upload_speed) : "\u2014"}</td>
        <td class="px-3 py-2.5 text-right tabular-nums text-gray-400">${t.ratio != null ? t.ratio.toFixed(2) : "\u2014"}</td>
        <td class="px-3 py-2.5 text-right tabular-nums text-gray-400">${t.eta ? formatEta(t.eta) : "\u2014"}</td>
        <td class="px-3 py-2.5">
            <div class="flex items-center gap-0.5">
                <button data-action="${toggleAction}" data-hash="${t.info_hash}" class="p-1 text-gray-500 ${toggleColor} rounded transition" title="${toggleTitle}"><i class="fa-solid ${toggleIcon} text-[10px]"></i></button>
                <button data-action="torrent-verify" data-hash="${t.info_hash}" class="p-1 text-gray-500 hover:text-blue-400 rounded transition" title="Verify (hash check)"><i class="fa-solid fa-magnifying-glass-chart text-[10px]"></i></button>
                <button data-action="torrent-remove" data-hash="${t.info_hash}" class="p-1 text-gray-500 hover:text-red-400 rounded transition" title="Remove"><i class="fa-solid fa-trash-can text-[10px]"></i></button>
            </div>
        </td>
    </tr>`;
}

// ── Main Torrent List Render ────────────────────────────────────────

export function renderTorrents(): void {
  const tbody = $("torrentList");
  let filtered: TorrentInfo[] = state.torrents;

  // Status filter
  if (state.currentFilter !== "all") {
    filtered = filtered.filter(
      (t) =>
        t.status === state.currentFilter ||
        (t.status === "Already Complete" &&
          state.currentFilter === "Completed"),
    );
  }

  // Category filter (prefix match, or uncategorized sentinel)
  if (state.currentCategory !== null) {
    if (state.currentCategory === UNCATEGORIZED) {
      filtered = filtered.filter((t) => !t.category);
    } else {
      const prefix = state.currentCategory;
      filtered = filtered.filter((t) => {
        if (!t.category) return false;
        return t.category === prefix || t.category.startsWith(prefix + "/");
      });
    }
  }

  // Search
  if (state.searchQuery) {
    const q = state.searchQuery;
    filtered = filtered.filter((t) => t.name.toLowerCase().includes(q));
  }

  // Sort
  filtered = sortTorrents(filtered);

  // Sidebar counts
  updateFilterCounts();

  if (filtered.length === 0) {
    tbody.innerHTML = `<tr><td colspan="11" class="text-center py-16 text-gray-600">
            <div class="flex flex-col items-center gap-3">
                <i class="fa-solid fa-cloud-arrow-up text-4xl text-gray-700"></i>
                <p>${state.currentFilter !== "all" ? "No torrents match this filter" : "No torrents yet"}</p>
            </div>
        </td></tr>`;
    return;
  }

  tbody.innerHTML = filtered.map(renderTorrentRow).join("");
}
