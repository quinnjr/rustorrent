<script lang="ts">
  import { createEventDispatcher } from "svelte";
  import { selectedHash, torrents } from "../lib/stores";
  import { formatSize } from "../lib/utils";
  import { torrentAction, verifyTorrent } from "../lib/actions";

  const dispatch = createEventDispatcher<{ showmodal: string }>();

  let activeTab = "general";

  $: torrent = $torrents.find((t) => t.info_hash === $selectedHash);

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
                class="px-3 py-1.5 rounded text-blue-400 hover:bg-blue-500/20 transition text-xs font-medium"
                onclick={() => verifyTorrent($selectedHash!)}
              >
                Verify & Seed
              </button>
              <button
                type="button"
                class="px-3 py-1.5 rounded text-gray-400 hover:bg-gray-500/20 transition text-xs font-medium"
                onclick={() => torrentAction($selectedHash!, "recheck")}
              >
                Quick Recheck
              </button>
            </div>
          </div>
        {:else if activeTab === "files"}
          <p class="text-gray-500 text-xs">File information not available for this torrent.</p>
        {:else if activeTab === "trackers"}
          <p class="text-gray-500 text-xs">Tracker information not available for this torrent.</p>
        {/if}
      {/if}
    </div>
  </div>
{/if}
