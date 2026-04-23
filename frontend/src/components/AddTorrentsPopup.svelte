<script lang="ts">
  import { onMount } from "svelte";
  import { formatSize } from "../lib/utils";
  import { categories } from "../lib/stores";
  import { fetchTorrents, fetchCategories } from "../lib/data";
  import type {
    TorrentEntry,
    BulkV2Request,
    BulkV2TorrentItem,
    BulkAddResult,
    CategoryEntry,
    FilePriorityEntry,
  } from "../lib/types";

  interface Props {
    entries: TorrentEntry[];
    onclose: () => void;
  }
  let { entries: initialEntries, onclose }: Props = $props();

  let entries: TorrentEntry[] = $state([]);
  let cats: CategoryEntry[] = $state([]);
  let submitting = $state(false);
  let result: BulkAddResult | null = $state(null);
  let error: string | null = $state(null);
  let expandedId: string | null = $state(null);
  let creatingCategoryFor: string | null = $state(null);
  let newCatName = $state("");
  let newCatError = $state("");

  const inputClass =
    "bg-surface-700 border border-gray-600/40 rounded px-2 py-1 text-xs text-gray-200 placeholder-gray-600 focus:outline-none focus:border-blue-500/50 transition w-full";
  const selectClass =
    "bg-surface-700 border border-gray-600/40 rounded px-2 py-1 text-xs text-gray-200 focus:outline-none focus:border-blue-500/50 transition w-full";

  onMount(() => {
    entries = initialEntries.map((e) => ({ ...e }));
    cats = $categories;

    fetch("/api/categories")
      .then((r) => r.json())
      .then((data: CategoryEntry[]) => {
        cats = data.sort((a, b) => a.name.localeCompare(b.name));
      })
      .catch(() => {});
  });

  function removeEntry(id: string) {
    entries = entries.filter((e) => e.id !== id);
  }

  function toggleExpand(id: string) {
    expandedId = expandedId === id ? null : id;
  }

  function toggleFileSkip(entry: TorrentEntry, fileIdx: number) {
    if (!entry.skippedFiles) entry.skippedFiles = new Set();
    if (entry.skippedFiles.has(fileIdx)) {
      entry.skippedFiles.delete(fileIdx);
    } else {
      entry.skippedFiles.add(fileIdx);
    }
    entries = entries;
  }

  async function handleSubmit() {
    if (submitting || entries.length === 0) return;
    submitting = true;
    error = null;
    result = null;

    const torrents: BulkV2TorrentItem[] = entries.map((e) => {
      const item: BulkV2TorrentItem = {};
      if (e.source === "file" && e.base64) {
        item.torrent_data = e.base64;
      } else if (e.source === "magnet" && e.magnetUri) {
        item.magnet = e.magnetUri;
      } else if (e.source === "directory" && e.serverPath) {
        item.server_path = e.serverPath;
      }
      if (e.category) item.category = e.category;
      if (e.savePath) item.save_path = e.savePath;
      if (e.tags) {
        item.tags = e.tags
          .split(",")
          .map((t) => t.trim())
          .filter(Boolean);
      }
      if (e.skippedFiles && e.skippedFiles.size > 0 && e.files) {
        item.file_priorities = e.files.map((_, idx) => ({
          index: idx,
          priority: e.skippedFiles!.has(idx) ? "Skip" : "Normal",
        }));
      }
      return item;
    });

    try {
      const res = await fetch("/api/torrents/bulk-v2", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ torrents } satisfies BulkV2Request),
      });
      if (!res.ok) throw new Error(await res.text());
      result = await res.json();
      fetchTorrents();
      fetchCategories();
    } catch (err) {
      error = (err as Error).message;
    }
    submitting = false;
  }

  async function createCategory(entry: TorrentEntry, name: string) {
    const trimmed = name.trim();
    if (!trimmed) return;
    newCatError = "";
    try {
      const res = await fetch("/api/categories", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ name: trimmed }),
      });
      // 409 = already exists — treat as success
      if (!res.ok && res.status !== 409) {
        const msg = await res.text();
        newCatError = msg || "Failed to create category";
        return;
      }
      // Add to local list if not already present
      if (!cats.some((c) => c.name === trimmed)) {
        cats = [...cats, { name: trimmed, save_path: "" }].sort((a, b) => a.name.localeCompare(b.name));
      }
      // Assign to this row and exit creation mode
      entry.category = trimmed;
      // Don't reassign entries array - it causes other dropdowns to reset
      creatingCategoryFor = null;
      newCatName = "";
    } catch (e) {
      newCatError = (e as Error).message;
    }
  }

  function allCategory(val: string) {
    entries = entries.map((e) => ({ ...e, category: val }));
  }

  let allCatValue = $state("");
</script>

<div class="flex flex-col h-full">
  <!-- Header -->
  <div class="flex items-center justify-between px-5 py-3 border-b border-gray-700/50 bg-surface-800 shrink-0">
    <h1 class="text-sm font-medium text-gray-100 flex items-center gap-2">
      <i class="fa-solid fa-plus-circle text-blue-400"></i>
      Configure Torrents
      <span class="text-xs text-gray-500">({entries.length} item{entries.length !== 1 ? "s" : ""})</span>
    </h1>
    <div class="flex items-center gap-2">
      {#if entries.length > 1}
        <label class="text-xs text-gray-500 mr-1">Set all category:</label>
        <select
          class="bg-surface-700 border border-gray-600/40 rounded px-2 py-1 text-xs text-gray-200 focus:outline-none focus:border-blue-500/50"
          bind:value={allCatValue}
          onchange={() => { allCategory(allCatValue); }}
        >
          <option value="">None</option>
          {#each cats as cat}
            <option value={cat.name}>{cat.name}</option>
          {/each}
        </select>
      {/if}
    </div>
  </div>

  <!-- Table -->
  <div class="flex-1 overflow-auto">
    {#if entries.length === 0}
      <div class="flex items-center justify-center h-full text-gray-500 text-sm">
        No torrents to add.
      </div>
    {:else}
      <table class="w-full text-xs">
        <thead class="sticky top-0 bg-surface-800 z-10">
          <tr class="border-b border-gray-700/50 text-gray-400 text-left">
            <th class="px-3 py-2 font-medium w-8">#</th>
            <th class="px-3 py-2 font-medium">Name</th>
            <th class="px-3 py-2 font-medium w-20">Size</th>
            <th class="px-3 py-2 font-medium w-16">Source</th>
            <th class="px-3 py-2 font-medium w-40">Category</th>
            <th class="px-3 py-2 font-medium w-48">Save Path</th>
            <th class="px-3 py-2 font-medium w-36">Tags</th>
            <th class="px-3 py-2 font-medium w-8"></th>
          </tr>
        </thead>
        <tbody>
          {#each entries as entry, i (entry.id)}
            <tr class="border-b border-gray-700/30 hover:bg-surface-700/30 transition-colors">
              <td class="px-3 py-1.5 text-gray-500">{i + 1}</td>
              <td class="px-3 py-1.5 text-gray-200 truncate max-w-xs" title={entry.name}>
                <span class="flex items-center gap-1">
                  {#if entry.files && entry.files.length > 1}
                    <button
                      type="button"
                      class="text-gray-500 hover:text-gray-300 transition w-4 text-center shrink-0"
                      title="Show files"
                      onclick={() => toggleExpand(entry.id)}
                    >
                      <i class="fa-solid fa-chevron-{expandedId === entry.id ? 'down' : 'right'} text-[10px]"></i>
                    </button>
                  {/if}
                  <span class="truncate">{entry.name}</span>
                  {#if entry.skippedFiles && entry.skippedFiles.size > 0}
                    <span class="text-[10px] text-amber-400 shrink-0">({entry.skippedFiles.size} skipped)</span>
                  {/if}
                </span>
              </td>
              <td class="px-3 py-1.5 text-gray-400 whitespace-nowrap">
                {entry.totalSize ? formatSize(entry.totalSize) : "—"}
              </td>
              <td class="px-3 py-1.5">
                <span class="inline-flex items-center gap-1 text-gray-500">
                  {#if entry.source === "file"}
                    <i class="fa-solid fa-file text-blue-400/60"></i> file
                  {:else if entry.source === "magnet"}
                    <i class="fa-solid fa-magnet text-purple-400/60"></i> magnet
                  {:else}
                    <i class="fa-solid fa-folder text-amber-400/60"></i> dir
                  {/if}
                </span>
              </td>
              <td class="px-3 py-1.5">
                {#if creatingCategoryFor === entry.id}
                  <div class="flex flex-col gap-0.5">
                    <div class="flex items-center gap-1">
                      <input
                        type="text"
                        class={inputClass}
                        placeholder="New category name"
                        bind:value={newCatName}
                        autofocus
                        onkeydown={(e) => {
                          if (e.key === "Enter") createCategory(entry, newCatName);
                          if (e.key === "Escape") { creatingCategoryFor = null; newCatName = ""; newCatError = ""; }
                        }}
                      />
                      <button
                        type="button"
                        class="text-green-400 hover:text-green-300 transition px-1 disabled:opacity-40"
                        title="Confirm"
                        disabled={!newCatName.trim()}
                        onclick={() => createCategory(entry, newCatName)}
                      >
                        <i class="fa-solid fa-check text-xs"></i>
                      </button>
                      <button
                        type="button"
                        class="text-gray-500 hover:text-gray-300 transition px-1"
                        title="Cancel"
                        onclick={() => { creatingCategoryFor = null; newCatName = ""; newCatError = ""; }}
                      >
                        <i class="fa-solid fa-xmark text-xs"></i>
                      </button>
                    </div>
                    {#if newCatError}
                      <span class="text-[10px] text-red-400">{newCatError}</span>
                    {/if}
                  </div>
                {:else}
                  <div class="flex items-center gap-1">
                    <select class="{selectClass} flex-1" bind:value={entry.category}>
                      <option value="">None</option>
                      {#each cats as cat}
                        <option value={cat.name}>{cat.name}</option>
                      {/each}
                    </select>
                    <button
                      type="button"
                      class="text-gray-500 hover:text-blue-400 transition shrink-0 px-1"
                      title="Create new category"
                      onclick={() => { creatingCategoryFor = entry.id; newCatName = ""; newCatError = ""; }}
                    >
                      <i class="fa-solid fa-plus text-xs"></i>
                    </button>
                  </div>
                {/if}
              </td>
              <td class="px-3 py-1.5">
                <input
                  type="text"
                  class={inputClass}
                  placeholder="Default"
                  bind:value={entry.savePath}
                />
              </td>
              <td class="px-3 py-1.5">
                <input
                  type="text"
                  class={inputClass}
                  placeholder="comma-separated"
                  bind:value={entry.tags}
                />
              </td>
              <td class="px-3 py-1.5 text-center">
                <button
                  type="button"
                  class="text-gray-500 hover:text-red-400 transition p-1"
                  title="Remove"
                  onclick={() => removeEntry(entry.id)}
                >
                  <i class="fa-solid fa-xmark"></i>
                </button>
              </td>
            </tr>
            {#if expandedId === entry.id && entry.files && entry.files.length > 1}
              <tr class="bg-surface-900/50">
                <td colspan="8" class="px-6 py-2">
                  <div class="max-h-32 overflow-auto">
                    {#each entry.files as file, fi}
                      <label
                        class="flex items-center gap-2 py-0.5 text-[11px] cursor-pointer hover:bg-surface-700/30 px-1 rounded"
                      >
                        <input
                          type="checkbox"
                          checked={!entry.skippedFiles?.has(fi)}
                          class="accent-blue-500 w-3 h-3"
                          onchange={() => toggleFileSkip(entry, fi)}
                        />
                        <span class="flex-1 truncate {entry.skippedFiles?.has(fi) ? 'text-gray-600 line-through' : 'text-gray-300'}">
                          {file.path}
                        </span>
                        <span class="text-gray-500 whitespace-nowrap">{formatSize(file.size)}</span>
                      </label>
                    {/each}
                  </div>
                </td>
              </tr>
            {/if}
          {/each}
        </tbody>
      </table>
    {/if}
  </div>

  <!-- Footer -->
  <div class="shrink-0 border-t border-gray-700/50 bg-surface-800 px-5 py-3">
    {#if result}
      <div class="mb-2 rounded-md px-3 py-2 text-xs {result.failed === 0 ? 'bg-green-500/10 text-green-400' : 'bg-amber-500/10 text-amber-400'}">
        {result.added} added{result.merged > 0 ? `, ${result.merged} merged` : ""}{result.failed > 0 ? `, ${result.failed} failed` : ""}
        {#if result.errors.length > 0}
          — {result.errors.slice(0, 3).join("; ")}{result.errors.length > 3 ? ` (+${result.errors.length - 3} more)` : ""}
        {/if}
      </div>
    {/if}
    {#if error}
      <div class="mb-2 rounded-md px-3 py-2 text-xs bg-red-500/10 text-red-400">
        {error}
      </div>
    {/if}
    <div class="flex justify-between items-center">
      <span class="text-xs text-gray-500">
        {entries.length} torrent{entries.length !== 1 ? "s" : ""} ready
      </span>
      <div class="flex gap-2">
        <button
          type="button"
          class="px-4 py-1.5 text-xs text-gray-400 hover:text-gray-200 rounded-md border border-gray-600/50 hover:bg-surface-700 transition"
          onclick={onclose}
        >
          {result ? "Done" : "Cancel"}
        </button>
        {#if !result}
          <button
            type="button"
            class="px-4 py-1.5 text-xs text-white bg-blue-600 hover:bg-blue-500 rounded-md font-medium transition disabled:opacity-50 disabled:cursor-not-allowed"
            disabled={submitting || entries.length === 0}
            onclick={handleSubmit}
          >
            {#if submitting}
              <i class="fa-solid fa-spinner animate-spin mr-1"></i> Adding...
            {:else}
              <i class="fa-solid fa-plus mr-1"></i> Add {entries.length} Torrent{entries.length !== 1 ? "s" : ""}
            {/if}
          </button>
        {/if}
      </div>
    </div>
  </div>
</div>
