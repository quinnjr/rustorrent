<script lang="ts">
  import { createEventDispatcher } from "svelte";
  import { selectedHash, torrents } from "../lib/stores";
  import { api } from "../lib/api";
  import { fetchTorrents } from "../lib/data";
  import { bytesPerSecToMbps, mbpsToBytesPerSec } from "../lib/utils";

  export let open = false;

  const dispatch = createEventDispatcher<{ close: void }>();

  let downloadMbps = 0;
  let uploadMbps = 0;
  let resultText = "";
  let resultSuccess = false;
  let showResult = false;
  let submitting = false;

  const inputClass =
    "w-full bg-surface-700 border border-gray-600/40 rounded-md px-3 py-1.5 text-xs text-gray-200 placeholder-gray-600 focus:outline-none focus:border-blue-500/50 transition";

  $: selectedTorrent =
    $selectedHash && $torrents
      ? $torrents.find((t) => t.info_hash === $selectedHash)
      : null;

  $: if (open && selectedTorrent) {
    downloadMbps = bytesPerSecToMbps(selectedTorrent.download_limit ?? 0);
    uploadMbps = bytesPerSecToMbps(selectedTorrent.upload_limit ?? 0);
    showResult = false;
  }

  function truncate(str: string, max = 60): string {
    if (str.length <= max) return str;
    return str.slice(0, max) + "…";
  }

  function handleClose() {
    dispatch("close");
  }

  async function handleSubmit(e: Event) {
    e.preventDefault();
    if (!selectedTorrent || submitting) return;

    submitting = true;
    showResult = false;

    try {
      await api<{ download_limit: number; upload_limit: number }>(
        `/api/torrents/${selectedTorrent.info_hash}/limits`,
        {
          method: "POST",
          body: JSON.stringify({
            download_limit: mbpsToBytesPerSec(Number(downloadMbps) || 0),
            upload_limit: mbpsToBytesPerSec(Number(uploadMbps) || 0),
          }),
        },
      );
      showResult = true;
      resultSuccess = true;
      resultText = "Saved successfully.";
      fetchTorrents();
      setTimeout(() => {
        handleClose();
      }, 600);
    } catch (err) {
      showResult = true;
      resultSuccess = false;
      resultText = "Failed: " + (err as Error).message;
    } finally {
      submitting = false;
    }
  }
</script>

{#if open}
  <div
    class="fixed inset-0 z-50 flex items-center justify-center bg-black/60 backdrop-blur-sm"
    role="dialog"
    aria-modal="true"
    aria-labelledby="speed-limits-modal-title"
  >
    <div
      class="bg-surface-800 border border-gray-700/50 rounded-xl shadow-2xl w-full max-w-md mx-4"
      onclick={(e) => e.stopPropagation()}
    >
      <!-- Header -->
      <div class="flex items-center justify-between px-5 py-3.5 border-b border-gray-700/50">
        <h2
          id="speed-limits-modal-title"
          class="text-sm font-semibold flex items-center gap-2"
        >
          <i class="fa-solid fa-gauge-high text-amber-400"></i>
          Speed Limits
        </h2>
        <button
          type="button"
          class="text-gray-500 hover:text-gray-300 transition"
          onclick={handleClose}
          aria-label="Close"
        >
          <i class="fa-solid fa-xmark"></i>
        </button>
      </div>

      {#if selectedTorrent}
        <form onsubmit={handleSubmit} class="p-5 space-y-4">
          <div>
            <label class="block text-xs text-gray-400 mb-1">Name</label>
            <div
              class="text-xs text-gray-300 bg-surface-700/50 border border-gray-700/30 rounded-md px-3 py-2 truncate select-all"
              title={selectedTorrent.name}
            >
              {truncate(selectedTorrent.name)}
            </div>
          </div>

          <div class="grid grid-cols-2 gap-3">
            <div>
              <label class="block text-xs text-gray-400 mb-1"
                >Download (MB/s, 0 = inherit)</label
              >
              <input
                type="number"
                min="0"
                step="0.1"
                bind:value={downloadMbps}
                class={inputClass}
              />
            </div>
            <div>
              <label class="block text-xs text-gray-400 mb-1"
                >Upload (MB/s, 0 = inherit)</label
              >
              <input
                type="number"
                min="0"
                step="0.1"
                bind:value={uploadMbps}
                class={inputClass}
              />
            </div>
          </div>

          <p class="text-xs text-gray-500">
            0 means this torrent has no limit of its own — only the global cap
            applies.
          </p>

          {#if showResult}
            <div
              class="rounded-md px-3 py-2 text-xs {resultSuccess
                ? 'bg-green-500/10 text-green-400'
                : 'bg-red-500/10 text-red-400'}"
            >
              {resultText}
            </div>
          {/if}

          <div class="flex justify-end gap-2 pt-2">
            <button
              type="button"
              class="px-4 py-1.5 text-xs text-gray-400 hover:text-gray-200 rounded-md border border-gray-600/50 hover:bg-surface-700 transition"
              onclick={handleClose}
            >
              Cancel
            </button>
            <button
              type="submit"
              class="px-4 py-1.5 text-xs text-white bg-blue-600 hover:bg-blue-500 rounded-md font-medium transition disabled:opacity-50"
              disabled={submitting}
            >
              <i class="fa-solid fa-floppy-disk mr-1.5"></i>
              {submitting ? "Saving..." : "Save Limits"}
            </button>
          </div>
        </form>
      {:else}
        <div class="p-5 text-xs text-gray-500">No torrent selected.</div>
        <div class="flex justify-end gap-2 px-5 pb-5">
          <button
            type="button"
            class="px-4 py-1.5 text-xs text-gray-400 hover:text-gray-200 rounded-md border border-gray-600/50 hover:bg-surface-700 transition"
            onclick={handleClose}
          >
            Close
          </button>
        </div>
      {/if}
    </div>
  </div>
{/if}
