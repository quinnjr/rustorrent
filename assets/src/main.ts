import type { SortColumn, StatusFilter } from "./types";
import { state } from "./state";
import { fetchTorrents, fetchConfig, fetchCategories } from "./data";
import { connectWebSocket } from "./websocket";
import { renderTorrents, updateSortIndicators } from "./render";
import {
  showAddModal,
  showImportModal,
  showSettingsModal,
  showEditModal,
  closeModal,
  handleAddTorrent,
  handleImport,
  handleSaveSettings,
  handleEditTorrent,
} from "./modals";
import {
  torrentAction,
  verifyTorrent,
  removeTorrent,
  bulkAction,
  selectTorrent,
  closeDetailPanel,
  filterByCategory,
  toggleCategory,
} from "./actions";
import {
  showRssModal,
  showRssAddForm,
  showRssEditForm,
  hideRssForm,
  handleRssFeedSubmit,
  toggleRssFeed,
  deleteRssFeed,
  saveRssSettings,
} from "./rss";
import { $ } from "./utils";

// ── Action name → handler type ──────────────────────────────────────

type ActionHandler = (el: HTMLElement, e: Event) => void;

/**
 * Central action registry.
 *
 * Every `data-action="xxx"` in the DOM is dispatched through this map.
 * Handlers receive the element that carries the `data-action` attribute
 * and the original DOM event.
 */
const actions: Record<string, ActionHandler> = {
  // ── Modals ──────────────────────────────────────────────────────
  "show-modal": (el) => {
    const id = el.dataset["modal"];
    if (!id) return;
    if (id === "addModal") showAddModal();
    else if (id === "importModal") showImportModal();
    else if (id === "settingsModal") showSettingsModal();
    else if (id === "rssModal") showRssModal();
  },

  "close-modal": (el) => {
    const id = el.dataset["modal"];
    if (id) closeModal(id);
  },

  import: () => {
    handleImport();
  },

  // ── Bulk ────────────────────────────────────────────────────────
  bulk: (el) => {
    const action = el.dataset["bulk"];
    if (action) bulkAction(action);
  },

  // ── Torrent row actions ─────────────────────────────────────────
  select: (el) => {
    const hash = el.dataset["hash"];
    if (hash) selectTorrent(hash);
  },

  "torrent-start": (el, e) => {
    e.stopPropagation();
    const hash = el.dataset["hash"];
    if (hash) torrentAction(hash, "start");
  },

  "torrent-pause": (el, e) => {
    e.stopPropagation();
    const hash = el.dataset["hash"];
    if (hash) torrentAction(hash, "pause");
  },

  "torrent-verify": (el, e) => {
    e.stopPropagation();
    const hash = el.dataset["hash"];
    if (hash) verifyTorrent(hash);
  },

  "torrent-remove": (el, e) => {
    e.stopPropagation();
    const hash = el.dataset["hash"];
    if (hash) removeTorrent(hash);
  },

  // ── Detail panel ────────────────────────────────────────────────
  "close-detail": () => {
    closeDetailPanel();
  },

  "verify-selected": () => {
    if (state.selectedHash) verifyTorrent(state.selectedHash);
  },

  "recheck-selected": () => {
    if (state.selectedHash) torrentAction(state.selectedHash, "recheck");
  },

  "edit-selected": () => {
    showEditModal();
  },

  // ── Category tree ───────────────────────────────────────────────
  "filter-category": (el, e) => {
    e.preventDefault();
    const cat = el.dataset["category"];
    // data-category absent → null (All Categories); present but empty → null
    filterByCategory(cat !== undefined && cat !== "" ? cat : null);
  },

  "toggle-category": (el, e) => {
    e.preventDefault();
    e.stopPropagation();
    const cat = el.dataset["category"];
    if (cat !== undefined) toggleCategory(cat);
  },

  // ── RSS Feed management ────────────────────────────────────────
  "rss-show-add": () => {
    showRssAddForm();
  },

  "rss-cancel-form": () => {
    hideRssForm();
  },

  "rss-edit": (el) => {
    const label = el.dataset["label"];
    if (label) showRssEditForm(label);
  },

  "rss-delete": (el) => {
    const label = el.dataset["label"];
    if (label) deleteRssFeed(label);
  },

  "rss-toggle": (el) => {
    const label = el.dataset["label"];
    if (label) toggleRssFeed(label);
  },

  "rss-save-settings": () => {
    saveRssSettings();
  },
};

// ── Global Click Delegation ─────────────────────────────────────────

function setupActionDelegation(): void {
  document.addEventListener("click", (e: Event) => {
    const target = e.target as HTMLElement;
    // Walk up from the click target to find the nearest [data-action]
    const el = target.closest<HTMLElement>("[data-action]");
    if (!el) return;

    const actionName = el.dataset["action"];
    if (!actionName) return;

    const handler = actions[actionName];
    if (handler) {
      handler(el, e);
    } else {
      console.warn(`Unknown data-action: "${actionName}"`);
    }
  });
}

// ── Form Submit Delegation ──────────────────────────────────────────

function setupFormDelegation(): void {
  document.addEventListener("submit", (e: Event) => {
    const form = e.target as HTMLFormElement;
    const submitAction = form.dataset["submit"];
    if (!submitAction) return;

    e.preventDefault();

    if (submitAction === "add-torrent") {
      handleAddTorrent(e);
    } else if (submitAction === "save-settings") {
      handleSaveSettings(e);
    } else if (submitAction === "edit-torrent") {
      handleEditTorrent(e);
    } else if (submitAction === "rss-feed") {
      handleRssFeedSubmit(e);
    }
  });
}

// ── Sort Header Setup ───────────────────────────────────────────────

function setupSortHeaders(): void {
  $("sortHeader").addEventListener("click", (e: Event) => {
    const target = e.target as HTMLElement;
    const th = target.closest<HTMLTableCellElement>("th[data-sort]");
    if (!th) return;
    const col = th.dataset["sort"] as SortColumn;

    if (state.sortColumn === col) {
      // Cycle: asc → desc → none
      state.sortDir = state.sortDir === 1 ? -1 : state.sortDir === -1 ? 0 : 1;
      if (state.sortDir === 0) state.sortColumn = null;
    } else {
      state.sortColumn = col;
      state.sortDir = 1;
    }
    updateSortIndicators();
    renderTorrents();
  });
}

// ── Filter Navigation Setup ─────────────────────────────────────────

function setupFilterNav(): void {
  document.querySelectorAll<HTMLElement>(".filter-item").forEach((el) => {
    el.addEventListener("click", (e: Event) => {
      e.preventDefault();
      state.currentFilter = (el.dataset["filter"] ?? "all") as StatusFilter;
      state.currentCategory = null;
      document.querySelectorAll<HTMLElement>(".filter-item").forEach((f) => {
        f.classList.remove("bg-blue-600/10", "text-blue-400");
        f.classList.add("text-gray-400");
      });
      el.classList.remove("text-gray-400");
      el.classList.add("bg-blue-600/10", "text-blue-400");
      renderTorrents();
    });
  });

  // Detail panel tabs
  document.querySelectorAll<HTMLElement>(".detail-tab").forEach((btn) => {
    btn.addEventListener("click", () => {
      document.querySelectorAll<HTMLElement>(".detail-tab").forEach((b) => {
        b.classList.remove("text-blue-400", "border-blue-400", "font-medium");
        b.classList.add("text-gray-500", "border-transparent");
      });
      btn.classList.remove("text-gray-500", "border-transparent");
      btn.classList.add("text-blue-400", "border-blue-400", "font-medium");

      document
        .querySelectorAll<HTMLElement>("#detailContent > div")
        .forEach((d) => d.classList.add("hidden"));
      const tabName = btn.dataset["tab"] ?? "general";
      const panelId =
        "tab" + tabName.charAt(0).toUpperCase() + tabName.slice(1);
      $(panelId).classList.remove("hidden");
    });
  });
}

// ── Auth Detection ──────────────────────────────────────────────────

function checkAuth(): void {
  // The JWT cookie is HttpOnly, so we can't inspect it from JS.
  // Instead, hit a lightweight protected endpoint — if it tells us
  // auth is enabled and we got here, we're authenticated.
  fetch("/api/auth/status")
    .then((r) => r.json())
    .then((data: { auth_enabled: boolean }) => {
      if (data.auth_enabled) {
        const btn = document.getElementById("logoutBtn");
        if (btn) btn.style.display = "";
      }
    })
    .catch(() => {});
}

// ── Bootstrap ───────────────────────────────────────────────────────

document.addEventListener("DOMContentLoaded", () => {
  // Wire up central delegation — handles ALL data-action clicks and
  // data-submit forms, including dynamically rendered content.
  setupActionDelegation();
  setupFormDelegation();

  // Static element listeners
  setupFilterNav();
  setupSortHeaders();
  checkAuth();

  $("searchInput").addEventListener("input", (e: Event) => {
    state.searchQuery = (e.target as HTMLInputElement).value.toLowerCase();
    renderTorrents();
  });

  // Kick off data fetching & live updates
  fetchTorrents();
  fetchConfig();
  fetchCategories();
  connectWebSocket();
});
