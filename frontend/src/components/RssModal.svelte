<script lang="ts">
  import { createEventDispatcher } from "svelte";
  import { rssFeeds, rssPollInterval, rssConfigPath } from "../lib/stores";
  import { api } from "../lib/api";
  import type { RssFeedConfig, RssConfigResponse } from "../lib/types";

  export let open = false;

  const dispatch = createEventDispatcher<{ close: void }>();

  let pollIntervalLocal = 300;
  let showForm = false;
  let editingLabel: string | null = null;
  let formLabel = "";
  let formCategory = "";
  let formUrl = "";
  let formSearch = "";
  let formEnabled = true;
  let formSearchDescription = false;
  // Preserved across edits (defaults to true) so editing a feed doesn't reset
  // the batch-skip setting; there is no UI control for it yet.
  let formExcludeBatch = true;
  let formError = "";
  let savingSettings = false;
  let submittingForm = false;
  let togglingLabel: string | null = null;

  const inputClass =
    "w-full bg-surface-700 border border-gray-600/40 rounded-md px-3 py-1.5 text-xs text-gray-200 placeholder-gray-600 focus:outline-none focus:border-blue-500/50 transition";
  const cancelBtnClass =
    "px-4 py-1.5 text-xs text-gray-400 hover:text-gray-200 rounded-md border border-gray-600/50 hover:bg-surface-700 transition";
  const submitBtnClass =
    "px-4 py-1.5 text-xs text-white bg-blue-600 hover:bg-blue-500 rounded-md font-medium transition";

  async function fetchConfig() {
    const data = await api<RssConfigResponse>("/api/rss");
    rssFeeds.set(data.feeds);
    rssPollInterval.set(data.poll_interval);
    rssConfigPath.set(data.config_path);
    pollIntervalLocal = data.poll_interval;
  }

  let wasOpen = false;
  $: {
    if (open && !wasOpen) {
      pollIntervalLocal = $rssPollInterval;
      fetchConfig();
    }
    wasOpen = open;
  }

  function handleClose() {
    dispatch("close");
  }

  async function saveSettings() {
    if (savingSettings) return;
    const val = Math.max(30, Math.round(pollIntervalLocal / 30) * 30);
    pollIntervalLocal = val;

    savingSettings = true;
    try {
      await api("/api/rss", {
        method: "PUT",
        body: JSON.stringify({ poll_interval: val }),
      });
      rssPollInterval.set(val);
      await fetchConfig();
    } catch (err) {
      formError = "Save failed: " + (err as Error).message;
    }
    savingSettings = false;
  }

  function openAddForm() {
    editingLabel = null;
    formLabel = "";
    formCategory = "";
    formUrl = "";
    formSearch = "";
    formEnabled = true;
    formSearchDescription = false;
    formExcludeBatch = true;
    formError = "";
    showForm = true;
  }

  function openEditForm(feed: RssFeedConfig) {
    editingLabel = feed.label;
    formLabel = feed.label;
    formCategory = feed.category;
    formUrl = feed.url;
    formSearch = feed.search;
    formEnabled = feed.enabled;
    formSearchDescription = feed.search_description;
    formExcludeBatch = feed.exclude_batch ?? true;
    formError = "";
    showForm = true;
  }

  function cancelForm() {
    showForm = false;
    editingLabel = null;
    formError = "";
  }

  async function submitForm() {
    if (submittingForm) return;
    formError = "";

    const label = formLabel.trim();
    const category = formCategory.trim();
    const url = formUrl.trim();
    const search = formSearch.trim();

    if (!label || !category || !url || !search) {
      formError = "All fields are required";
      return;
    }

    submittingForm = true;
    try {
      const body: RssFeedConfig = {
        label,
        url,
        search,
        category,
        enabled: formEnabled,
        search_description: formSearchDescription,
        exclude_batch: formExcludeBatch,
      };

      if (editingLabel) {
        await api(`/api/rss/feeds/${encodeURIComponent(editingLabel)}`, {
          method: "PUT",
          body: JSON.stringify(body),
        });
      } else {
        await api("/api/rss/feeds", {
          method: "POST",
          body: JSON.stringify(body),
        });
      }
      await fetchConfig();
      cancelForm();
    } catch (err) {
      formError = (err as Error).message;
    }
    submittingForm = false;
  }

  async function toggleFeed(label: string) {
    if (togglingLabel) return;
    togglingLabel = label;
    try {
      await api(`/api/rss/feeds/${encodeURIComponent(label)}/toggle`, {
        method: "POST",
      });
      await fetchConfig();
    } catch (err) {
      formError = "Toggle failed: " + (err as Error).message;
    }
    togglingLabel = null;
  }

  async function deleteFeed(label: string) {
    if (!confirm(`Remove RSS feed "${label}"?`)) return;
    try {
      await api(`/api/rss/feeds/${encodeURIComponent(label)}`, {
        method: "DELETE",
      });
      await fetchConfig();
      if (editingLabel === label) cancelForm();
    } catch (err) {
      formError = "Delete failed: " + (err as Error).message;
    }
  }

  function truncateUrl(url: string, maxLen = 50) {
    return url.length > maxLen ? url.slice(0, maxLen) + "…" : url;
  }
</script>

{#if open}
  <div
    class="fixed inset-0 z-50 flex items-center justify-center bg-black/60 backdrop-blur-sm"
    role="dialog"
    aria-modal="true"
    aria-labelledby="rss-modal-title"
  >
    <!-- svelte-ignore a11y_click_events_have_key_events a11y_no_static_element_interactions -->
    <div
      class="bg-surface-800 border border-gray-700/50 rounded-xl shadow-2xl w-full max-w-2xl mx-4"
      onclick={(e) => e.stopPropagation()}
    >
      <!-- Header -->
      <div class="flex items-center justify-between px-5 py-4 border-b border-gray-700/50">
        <h2 id="rss-modal-title" class="text-base font-medium text-gray-100 flex items-center gap-2">
          <i class="fa-solid fa-rss text-orange-400"></i>
          RSS Feed Scanner
        </h2>
        <button
          type="button"
          class="text-gray-400 hover:text-gray-200 p-1.5 rounded transition"
          onclick={handleClose}
          aria-label="Close"
        >
          <i class="fa-solid fa-xmark"></i>
        </button>
      </div>

      <!-- Content -->
      <div class="p-5 space-y-4 max-h-[75vh] overflow-y-auto">
        <!-- 1. Scanner Settings -->
        <fieldset class="space-y-3">
          <legend class="text-xs font-medium text-gray-400">Scanner Settings</legend>
          <div class="flex items-center gap-2">
            <input
              type="number"
              bind:value={pollIntervalLocal}
              min={30}
              step={30}
              class="{inputClass} w-24"
            />
            <span class="text-xs text-gray-500">seconds</span>
            <button
              type="button"
              class={submitBtnClass}
              disabled={savingSettings}
              onclick={saveSettings}
            >
              {savingSettings ? "Saving..." : "Save"}
            </button>
          </div>
          <p class="text-xs text-gray-500">Config file: {$rssConfigPath}</p>
        </fieldset>

        <hr class="border-gray-700/50" />

        <!-- 2. Configured Feeds -->
        <div class="space-y-3">
          <div class="flex items-center justify-between">
            <h3 class="text-xs font-medium text-gray-400">Configured Feeds</h3>
            <button
              type="button"
              class="text-xs text-blue-400 hover:text-blue-300 transition"
              onclick={openAddForm}
            >
              Add Feed
            </button>
          </div>

          {#if $rssFeeds.length === 0}
            <p class="text-xs text-gray-600 px-3 py-4 text-center">No RSS feeds configured</p>
          {:else}
            <div class="space-y-2">
              {#each $rssFeeds as feed}
                <div
                  class="bg-surface-700/50 border border-gray-700/30 rounded-lg px-3 py-2.5 group"
                >
                  <div class="flex items-center gap-2">
                    <div class="flex-1 min-w-0">
                      <div class="flex items-center gap-2 flex-wrap">
                        <span class="text-xs font-medium text-gray-200 truncate">{feed.label}</span>
                        <span
                          class="text-[10px] px-1.5 py-0.5 rounded-full {feed.enabled
                            ? 'bg-green-500/10 text-green-400'
                            : 'bg-gray-600/30 text-gray-500'}"
                        >
                          {feed.enabled ? "Active" : "Disabled"}
                        </span>
                        <span
                          class="text-[10px] px-1.5 py-0.5 rounded-full bg-blue-500/10 text-blue-400"
                        >
                          {feed.category}
                        </span>
                      </div>
                      <div class="text-[10px] text-gray-500 truncate mt-0.5" title={feed.url}>
                        {truncateUrl(feed.url)}
                      </div>
                      <div class="text-[10px] text-gray-600 mt-0.5">
                        <span class="text-gray-500">Pattern:</span>
                        <code class="font-mono text-amber-400/70">{feed.search}</code>
                        {#if feed.search_description}
                          <span class="text-gray-600">(+ description)</span>
                        {/if}
                      </div>
                    </div>
                    <div
                      class="flex items-center gap-1 opacity-60 group-hover:opacity-100 transition shrink-0"
                    >
                      <button
                        type="button"
                        class="p-1.5 text-gray-400 hover:text-amber-400 rounded transition"
                        title={feed.enabled ? "Disable" : "Enable"}
                        disabled={togglingLabel !== null}
                        onclick={() => toggleFeed(feed.label)}
                      >
                        <i
                          class="fa-solid {feed.enabled
                            ? 'fa-toggle-on text-green-400'
                            : 'fa-toggle-off'} text-sm"
                        ></i>
                      </button>
                      <button
                        type="button"
                        class="p-1.5 text-gray-400 hover:text-blue-400 rounded transition"
                        title="Edit"
                        onclick={() => openEditForm(feed)}
                      >
                        <i class="fa-solid fa-pen-to-square text-xs"></i>
                      </button>
                      <button
                        type="button"
                        class="p-1.5 text-gray-400 hover:text-red-400 rounded transition"
                        title="Delete"
                        onclick={() => deleteFeed(feed.label)}
                      >
                        <i class="fa-solid fa-trash text-xs"></i>
                      </button>
                    </div>
                  </div>
                </div>
              {/each}
            </div>
          {/if}
        </div>

        <hr class="border-gray-700/50" />

        <!-- 3. Add/Edit Feed Form -->
        {#if showForm}
          <div class="space-y-3 pt-2">
            <h3 class="text-xs font-medium text-gray-400">
              {editingLabel ? "Edit Feed" : "Add Feed"}
            </h3>

            <div>
              <label for="rss-form-label" class="block text-xs text-gray-400 mb-1.5">Label</label>
              <input
                id="rss-form-label"
                type="text"
                bind:value={formLabel}
                placeholder="Feed identifier"
                class={inputClass}
                disabled={!!editingLabel}
              />
            </div>

            <div>
              <label for="rss-form-category" class="block text-xs text-gray-400 mb-1.5">Category</label>
              <input
                id="rss-form-category"
                type="text"
                bind:value={formCategory}
                placeholder="e.g. TV"
                class={inputClass}
              />
            </div>

            <div>
              <label for="rss-form-url" class="block text-xs text-gray-400 mb-1.5">Feed URL</label>
              <input
                id="rss-form-url"
                type="text"
                bind:value={formUrl}
                placeholder="https://..."
                class={inputClass}
              />
            </div>

            <div>
              <label for="rss-form-search" class="block text-xs text-gray-400 mb-1.5">Search Pattern</label>
              <input
                id="rss-form-search"
                type="text"
                bind:value={formSearch}
                placeholder="Regex or plain text"
                class="{inputClass} font-mono"
              />
            </div>

            <div class="flex items-center gap-4">
              <label for="rss-form-enabled" class="flex items-center gap-2 text-xs text-gray-400 cursor-pointer">
                <input id="rss-form-enabled" type="checkbox" bind:checked={formEnabled} class="rounded" />
                Enabled
              </label>
              <label for="rss-form-search-desc" class="flex items-center gap-2 text-xs text-gray-400 cursor-pointer">
                <input id="rss-form-search-desc" type="checkbox" bind:checked={formSearchDescription} class="rounded" />
                Also search description
              </label>
            </div>

            {#if formError}
              <div class="rounded-md px-3 py-2 text-xs bg-red-500/10 text-red-400">
                {formError}
              </div>
            {/if}

            <div class="flex justify-end gap-2 pt-2">
              <button type="button" class={cancelBtnClass} onclick={cancelForm}>
                Cancel
              </button>
              <button
                type="button"
                class={submitBtnClass}
                disabled={submittingForm}
                onclick={submitForm}
              >
                {submittingForm ? "Saving..." : editingLabel ? "Save Changes" : "Add Feed"}
              </button>
            </div>
          </div>
        {/if}
      </div>
    </div>
  </div>
{/if}
