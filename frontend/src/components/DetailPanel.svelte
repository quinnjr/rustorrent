<script lang="ts">
  import { createEventDispatcher } from "svelte";
  import { selectedHash, torrents } from "../lib/stores";
  import { formatSize } from "../lib/utils";
  import { torrentAction, verifyTorrent } from "../lib/actions";
  import { fetchTorrentDetail, setFilePriorities } from "../lib/data";
  import type { FileInfoResponse } from "../lib/types";

  const dispatch = createEventDispatcher<{ showmodal: string }>();

  let activeTab = "general";
  let files: FileInfoResponse[] = [];
  let filesLoading = false;
  let filesError: string | null = null;
  let lastFetchedHash: string | null = null;

  $: torrent = $torrents.find((t) => t.info_hash === $selectedHash);

  // Fetch file list when the Files tab is selected or the hash changes.
  $: if (activeTab === "files" && $selectedHash && $selectedHash !== lastFetchedHash) {
    loadFiles($selectedHash);
  }

  // Reset when selection changes.
  $: if ($selectedHash !== lastFetchedHash) {
    files = [];
    filesError = null;
  }

  async function loadFiles(hash: string) {
    filesLoading = true;
    filesError = null;
    try {
      const detail = await fetchTorrentDetail(hash);
      files = detail.files;
      lastFetchedHash = hash;
    } catch (e) {
      filesError = (e as Error).message;
    }
    filesLoading = false;
  }

  async function toggleFile(file: FileInfoResponse) {
    if (!$selectedHash) return;
    const newPriority = file.priority === "Skip" ? "Normal" : "Skip";
    try {
      await setFilePriorities($selectedHash, [{ index: file.index, priority: newPriority }]);
      file.priority = newPriority;
      files = files;
    } catch (e) {
      console.error("Failed to set file priority:", e);
    }
  }

  async function selectAll() {
    if (!$selectedHash || files.length === 0) return;
    const priorities = files.map((f) => ({ index: f.index, priority: "Normal" }));
    try {
      await setFilePriorities($selectedHash, priorities);
      files = files.map((f) => ({ ...f, priority: "Normal" }));
    } catch (e) {
      console.error("Failed to set file priorities:", e);
    }
  }

  async function selectNone() {
    if (!$selectedHash || files.length === 0) return;
    const priorities = files.map((f) => ({ index: f.index, priority: "Skip" }));
    try {
      await setFilePriorities($selectedHash, priorities);
      files = files.map((f) => ({ ...f, priority: "Skip" }));
    } catch (e) {
      console.error("Failed to set file priorities:", e);
    }
  }

  function formatDate(iso: string): string {
    try {
      return new Date(iso).toLocaleString();
    } catch {
      return iso || "—";
    }
  }

  function formatRatio(ratio: number): string {
    return ratio === Infinity || ratio >= 1e10 ? "∞" : ratio.toFixed(2);
  }

  function fileName(path: string): string {
    const parts = path.split("/");
    return parts[parts.length - 1] || path;
  }
</script>

{#if $selectedHash}
  <div
    class="border-t border-gray-700/50 bg-surface-800 shrink-0 flex flex-col overflow-hidden"
    style="height: 220px"
  >
    <div class="flex items-center border-b border-gray-700/50 shrink-0">
      <div class="flex gap-0">
        <button
          type="button"
          class="px-4 py-2.5 flex items-center gap-2 transition {activeTab === 'general'
            ? 'text-blue-400 border-b-2 border-blue-400 font-medium'
            : 'text-gray-500 hover:text-gray-300 border-b-2 border-transparent'}"
          onclick={() => (activeTab = "general")}
        >
          <i class="fa-solid fa-circle-info"></i>
          General
        </button>
        <button
          type="button"
          class="px-4 py-2.5 flex items-center gap-2 transition {activeTab === 'files'
            ? 'text-blue-400 border-b-2 border-blue-400 font-medium'
            : 'text-gray-500 hover:text-gray-300 border-b-2 border-transparent'}"
          onclick={() => (activeTab = "files")}
        >
          <i class="fa-solid fa-file"></i>
          Files
        </button>
        <button
          type="button"
          class="px-4 py-2.5 flex items-center gap-2 transition {activeTab === 'trackers'
            ? 'text-blue-400 border-b-2 border-blue-400 font-medium'
            : 'text-gray-500 hover:text-gray-300 border-b-2 border-transparent'}"
          onclick={() => (activeTab = "trackers")}
        >
          <i class="fa-solid fa-server"></i>
          Trackers
        </button>
      </div>
      <button
        type="button"
        class="ml-auto px-4 py-2.5 text-gray-500 hover:text-gray-300 transition"
        title="Close"
        onclick={() => selectedHash.set(null)}
      >
        <i class="fa-solid fa-xmark"></i>
      </button>
    </div>

    <div class="flex-1 overflow-auto p-4">
      {#if torrent}
        {#if activeTab === "general"}
          <div class="text-xs grid grid-cols-3 gap-x-6 gap-y-2">
            <div class="text-gray-500">Name</div>
            <div class="col-span-2 text-gray-200 truncate">{torrent.name}</div>

            <div class="text-gray-500">Info Hash</div>
            <div class="col-span-2 font-mono text-[10px] text-gray-400 truncate">
              {torrent.info_hash}
            </div>

            <div class="text-gray-500">Source</div>
            <div class="col-span-2 text-gray-200 truncate">{torrent.source || "—"}</div>

            <div class="text-gray-500">Save Path</div>
            <div class="col-span-2 text-gray-200 truncate">{torrent.save_path}</div>

            <div class="text-gray-500">Total Size</div>
            <div class="col-span-2 text-gray-200">{formatSize(torrent.total_size)}</div>

            <div class="text-gray-500">Added</div>
            <div class="col-span-2 text-gray-200">{formatDate(torrent.added_at)}</div>

            <div class="text-gray-500">Downloaded</div>
            <div class="col-span-2 text-gray-200">{formatSize(torrent.downloaded)}</div>

            <div class="text-gray-500">Uploaded</div>
            <div class="col-span-2 text-gray-200">{formatSize(torrent.uploaded)}</div>

            <div class="text-gray-500">Ratio</div>
            <div class="col-span-2 text-gray-200">{formatRatio(torrent.ratio)}</div>

            <div class="text-gray-500">Category</div>
            <div class="col-span-2 text-gray-200">{torrent.category || "—"}</div>

            <div class="text-gray-500">Tags</div>
            <div class="col-span-2 text-gray-200">
              {torrent.tags?.length ? torrent.tags.join(", ") : "—"}
            </div>

            {#if torrent.status === "Error" && torrent.error_message}
              <div class="col-span-3 mt-2 rounded border border-red-900/60 bg-red-950/40 px-3 py-2 text-[11px] text-red-200">
                <div class="font-medium text-red-300 mb-0.5">Error</div>
                <div class="break-words">{torrent.error_message}</div>
              </div>
            {/if}

            <div class="col-span-3 mt-3 flex gap-2">
              <button
                type="button"
                class="px-3 py-1.5 rounded text-amber-400 hover:bg-amber-500/20 transition text-xs font-medium"
                onclick={() => dispatch("showmodal", "editModal")}
              >
                Edit
              </button>
              <button
                type="button"
                class="px-3 py-1.5 rounded text-amber-400 hover:bg-amber-500/20 transition text-xs font-medium"
                onclick={() => dispatch("showmodal", "speedLimitsModal")}
              >
                Speed Limits
              </button>
              <button
                type="button"
                class="px-3 py-1.5 rounded text-xs font-medium transition {torrent.status === 'Fetching Metadata'
                  ? 'text-gray-600 cursor-not-allowed'
                  : 'text-blue-400 hover:bg-blue-500/20'}"
                title={torrent.status === "Fetching Metadata" ? "Unavailable until metadata is fetched" : undefined}
                disabled={torrent.status === "Fetching Metadata"}
                onclick={() => verifyTorrent($selectedHash!)}
              >
                Verify
              </button>
              <button
                type="button"
                class="px-3 py-1.5 rounded text-xs font-medium transition {torrent.status === 'Fetching Metadata'
                  ? 'text-gray-600 cursor-not-allowed'
                  : 'text-gray-400 hover:bg-gray-500/20'}"
                title={torrent.status === "Fetching Metadata" ? "Unavailable until metadata is fetched" : undefined}
                disabled={torrent.status === "Fetching Metadata"}
                onclick={() => torrentAction($selectedHash!, "recheck")}
              >
                Quick Recheck
              </button>
            </div>
          </div>
        {:else if activeTab === "files"}
          {#if filesLoading}
            <p class="text-gray-500 text-xs">Loading files...</p>
          {:else if filesError}
            <p class="text-red-400 text-xs">{filesError}</p>
          {:else if files.length === 0}
            <p class="text-gray-500 text-xs">No file information available for this torrent.</p>
          {:else}
            <div class="flex gap-2 mb-2">
              <button
                type="button"
                class="text-[10px] text-blue-400 hover:text-blue-300 transition"
                onclick={selectAll}
              >Select All</button>
              <button
                type="button"
                class="text-[10px] text-blue-400 hover:text-blue-300 transition"
                onclick={selectNone}
              >Select None</button>
            </div>
            <table class="w-full text-xs">
              <thead>
                <tr class="text-gray-500 text-left border-b border-gray-700/50">
                  <th class="pb-1 w-6"></th>
                  <th class="pb-1">Path</th>
                  <th class="pb-1 w-20 text-right">Size</th>
                </tr>
              </thead>
              <tbody>
                {#each files as file (file.index)}
                  <tr
                    class="border-b border-gray-700/20 hover:bg-surface-700/30 transition-colors cursor-pointer"
                    onclick={() => toggleFile(file)}
                  >
                    <td class="py-0.5">
                      <input
                        type="checkbox"
                        checked={file.priority !== "Skip"}
                        class="accent-blue-500 w-3 h-3"
                        onclick={(e) => { e.stopPropagation(); toggleFile(file); }}
                      />
                    </td>
                    <td
                      class="py-0.5 truncate max-w-[400px] {file.priority === 'Skip' ? 'text-gray-600 line-through' : 'text-gray-300'}"
                      title={file.path}
                    >
                      {file.path}
                    </td>
                    <td class="py-0.5 text-right text-gray-400 whitespace-nowrap">
                      {formatSize(file.size)}
                    </td>
                  </tr>
                {/each}
              </tbody>
            </table>
          {/if}
        {:else if activeTab === "trackers"}
          <p class="text-gray-500 text-xs">Tracker information not available for this torrent.</p>
        {/if}
      {/if}
    </div>
  </div>
{/if}
