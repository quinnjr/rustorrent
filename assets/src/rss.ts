import type { RssFeedConfig, RssConfigResponse } from "./types";
import { api } from "./api";
import { state } from "./state";
import { $, $input, esc } from "./utils";

// ── Data Fetching ───────────────────────────────────────────────────

export async function fetchRssConfig(): Promise<void> {
  try {
    const data = await api<RssConfigResponse>("/api/rss");
    state.rssFeeds = data.feeds;
    state.rssPollInterval = data.poll_interval;
    state.rssConfigPath = data.config_path;
  } catch (e) {
    console.error("Failed to fetch RSS config:", e);
  }
}

// ── Modal Show ──────────────────────────────────────────────────────

export function showRssModal(): void {
  fetchRssConfig().then(() => {
    $input("rssPollInterval").value = String(state.rssPollInterval);
    const pathInfo = document.getElementById("rssConfigPathInfo");
    if (pathInfo) {
      pathInfo.textContent = `Config file: ${state.rssConfigPath}`;
    }
    renderRssFeedList();
    hideRssForm();
  });
  $("rssModal").classList.remove("hidden");
}

// ── Render Feed List ────────────────────────────────────────────────

function renderRssFeedList(): void {
  const container = $("rssFeedList");
  if (state.rssFeeds.length === 0) {
    container.innerHTML =
      '<p class="text-xs text-gray-600 px-3 py-4 text-center">No RSS feeds configured</p>';
    return;
  }

  container.innerHTML = state.rssFeeds
    .map(
      (f) => `
    <div class="bg-surface-700/50 border border-gray-700/30 rounded-lg px-3 py-2.5 group">
      <div class="flex items-center gap-2">
        <div class="flex-1 min-w-0">
          <div class="flex items-center gap-2">
            <span class="text-xs font-medium text-gray-200 truncate">${esc(f.label)}</span>
            <span class="text-[10px] px-1.5 py-0.5 rounded-full ${
              f.enabled
                ? "bg-green-500/10 text-green-400"
                : "bg-gray-600/30 text-gray-500"
            }">${f.enabled ? "Active" : "Disabled"}</span>
            <span class="text-[10px] px-1.5 py-0.5 rounded-full bg-blue-500/10 text-blue-400">${esc(f.category)}</span>
          </div>
          <div class="text-[10px] text-gray-500 truncate mt-0.5">${esc(f.url)}</div>
          <div class="text-[10px] text-gray-600 mt-0.5"><span class="text-gray-500">Pattern:</span> <code class="font-mono text-amber-400/70">${esc(f.search)}</code>${
        f.search_description
          ? ' <span class="text-gray-600">(+ description)</span>'
          : ""
      }</div>
        </div>
        <div class="flex items-center gap-1 opacity-60 group-hover:opacity-100 transition shrink-0">
          <button data-action="rss-toggle" data-label="${esc(f.label)}" class="p-1.5 text-gray-400 hover:text-amber-400 rounded transition" title="${f.enabled ? "Disable" : "Enable"}">
            <i class="fa-solid ${f.enabled ? "fa-toggle-on text-green-400" : "fa-toggle-off"} text-sm"></i>
          </button>
          <button data-action="rss-edit" data-label="${esc(f.label)}" class="p-1.5 text-gray-400 hover:text-blue-400 rounded transition" title="Edit">
            <i class="fa-solid fa-pen-to-square text-xs"></i>
          </button>
          <button data-action="rss-delete" data-label="${esc(f.label)}" class="p-1.5 text-gray-400 hover:text-red-400 rounded transition" title="Delete">
            <i class="fa-solid fa-trash text-xs"></i>
          </button>
        </div>
      </div>
    </div>`,
    )
    .join("");
}

// ── Add / Edit Form ─────────────────────────────────────────────────

export function showRssAddForm(): void {
  $input("rssEditLabel").value = "";
  $input("rssLabel").value = "";
  $input("rssLabel").disabled = false;
  $input("rssUrl").value = "";
  $input("rssSearch").value = "";
  $input("rssCategory").value = "";
  $input("rssEnabled").checked = true;
  $input("rssSearchDesc").checked = false;
  $("rssFormTitle").innerHTML =
    '<i class="fa-solid fa-plus-circle mr-1"></i>Add Feed';
  $("rssFormSubmitText").textContent = "Add Feed";
  $("rssFormError").classList.add("hidden");
  $("rssFormSection").classList.remove("hidden");
}

export function showRssEditForm(label: string): void {
  const feed = state.rssFeeds.find((f) => f.label === label);
  if (!feed) return;

  $input("rssEditLabel").value = feed.label;
  $input("rssLabel").value = feed.label;
  $input("rssLabel").disabled = true;
  $input("rssUrl").value = feed.url;
  $input("rssSearch").value = feed.search;
  $input("rssCategory").value = feed.category;
  $input("rssEnabled").checked = feed.enabled;
  $input("rssSearchDesc").checked = feed.search_description;
  $("rssFormTitle").innerHTML =
    '<i class="fa-solid fa-pen-to-square mr-1"></i>Edit Feed';
  $("rssFormSubmitText").textContent = "Save Changes";
  $("rssFormError").classList.add("hidden");
  $("rssFormSection").classList.remove("hidden");
}

export function hideRssForm(): void {
  $("rssFormSection").classList.add("hidden");
}

// ── Actions ─────────────────────────────────────────────────────────

export async function handleRssFeedSubmit(e: Event): Promise<void> {
  e.preventDefault();
  const errorEl = $("rssFormError");
  errorEl.classList.add("hidden");

  const editLabel = $input("rssEditLabel").value;
  const isEdit = editLabel !== "";

  const feed: RssFeedConfig = {
    label: $input("rssLabel").value.trim(),
    url: $input("rssUrl").value.trim(),
    search: $input("rssSearch").value.trim(),
    category: $input("rssCategory").value.trim(),
    enabled: $input("rssEnabled").checked,
    search_description: $input("rssSearchDesc").checked,
  };

  if (!feed.label || !feed.url || !feed.search || !feed.category) {
    errorEl.textContent = "All fields are required";
    errorEl.classList.remove("hidden");
    return;
  }

  try {
    if (isEdit) {
      await api(`/api/rss/feeds/${encodeURIComponent(editLabel)}`, {
        method: "PUT",
        body: JSON.stringify(feed),
      });
    } else {
      await api("/api/rss/feeds", {
        method: "POST",
        body: JSON.stringify(feed),
      });
    }
    await fetchRssConfig();
    renderRssFeedList();
    hideRssForm();
  } catch (err) {
    errorEl.textContent = (err as Error).message;
    errorEl.classList.remove("hidden");
  }
}

export async function toggleRssFeed(label: string): Promise<void> {
  try {
    await api(`/api/rss/feeds/${encodeURIComponent(label)}/toggle`, {
      method: "POST",
    });
    await fetchRssConfig();
    renderRssFeedList();
  } catch (err) {
    alert("Toggle failed: " + (err as Error).message);
  }
}

export async function deleteRssFeed(label: string): Promise<void> {
  if (!confirm(`Remove RSS feed "${label}"?`)) return;
  try {
    await api(`/api/rss/feeds/${encodeURIComponent(label)}`, {
      method: "DELETE",
    });
    await fetchRssConfig();
    renderRssFeedList();
  } catch (err) {
    alert("Delete failed: " + (err as Error).message);
  }
}

export async function saveRssSettings(): Promise<void> {
  const interval = parseInt($input("rssPollInterval").value, 10);
  if (!interval || interval < 10) {
    alert("Poll interval must be at least 10 seconds");
    return;
  }

  try {
    await api("/api/rss", {
      method: "PUT",
      body: JSON.stringify({ poll_interval: interval }),
    });
    state.rssPollInterval = interval;
  } catch (err) {
    alert("Save failed: " + (err as Error).message);
  }
}
