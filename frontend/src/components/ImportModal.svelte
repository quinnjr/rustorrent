<script lang="ts">
  import { createEventDispatcher } from "svelte";
  import { api } from "../lib/api";
  import { fetchTorrents } from "../lib/data";
  import type { ImportResult } from "../lib/types";

  export let open = false;

  const dispatch = createEventDispatcher<{ close: void }>();

  let pathValue = "";
  let importing = false;
  let resultText = "";
  let resultSuccess = false;
  let showResult = false;

  const inputClass =
    "w-full bg-surface-700 border border-gray-600/40 rounded-md px-3 py-2 text-xs text-gray-200 placeholder-gray-600 focus:outline-none focus:border-blue-500/50 transition";
  const cancelBtnClass =
    "px-4 py-1.5 text-xs text-gray-400 hover:text-gray-200 rounded-md border border-gray-600/50 hover:bg-surface-700 transition";
  const submitBtnClass =
    "px-4 py-1.5 text-xs text-white bg-blue-600 hover:bg-blue-500 rounded-md font-medium transition";

  function handleClose() {
    dispatch("close");
  }

  async function handleImport() {
    if (importing) return;

    importing = true;
    showResult = false;

    try {
      const data = await api<ImportResult>("/api/import/qbittorrent", {
        method: "POST",
        body: JSON.stringify({ path: pathValue.trim() || null }),
      });
      showResult = true;
      resultSuccess = true;
      resultText =
        `Imported ${data.imported} torrent(s).` +
        (data.errors.length ? ` ${data.errors.length} error(s) occurred.` : "");
      fetchTorrents();
    } catch (err) {
      showResult = true;
      resultSuccess = false;
      resultText = "Import failed: " + (err as Error).message;
    }

    importing = false;
  }
</script>

{#if open}
  <div
    class="fixed inset-0 z-50 flex items-center justify-center bg-black/60 backdrop-blur-sm"
    role="dialog"
    aria-modal="true"
    aria-labelledby="import-modal-title"
    tabindex="-1"
    onclick={handleClose}
    onkeydown={(e) => e.key === "Escape" && handleClose()}
  >
    <div
      class="bg-surface-800 border border-gray-700/50 rounded-xl shadow-2xl w-full max-w-md mx-4"
      role="document"
      onclick={(e) => e.stopPropagation()}
      onkeydown={(e) => {
        if (e.key === "Escape") handleClose();
        else e.stopPropagation();
      }}
    >
      <!-- Header -->
      <div class="flex items-center justify-between px-5 py-4 border-b border-gray-700/50">
        <h2 id="import-modal-title" class="text-base font-medium text-gray-100 flex items-center gap-2">
          <i class="fa-solid fa-file-import text-blue-400"></i>
          Import from qBittorrent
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
      <div class="p-5 space-y-4">
        <p class="text-xs text-gray-400">
          Import torrents from an existing qBittorrent installation. Leave the path empty to use the
          default qBittorrent config location.
        </p>

        <div>
          <label for="import-qbt-path" class="block text-xs text-gray-400 mb-1.5">qBittorrent Data Path</label>
          <input
            id="import-qbt-path"
            type="text"
            bind:value={pathValue}
            placeholder="e.g. ~/.local/share/qBittorrent"
            class={inputClass}
          />
          <p class="text-xs text-gray-500 mt-1">
            Path to the qBittorrent data directory (contains BT_backup, etc.)
          </p>
        </div>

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
          <button type="button" class={cancelBtnClass} onclick={handleClose}>
            Cancel
          </button>
          <button
            type="button"
            class={submitBtnClass}
            disabled={importing}
            onclick={handleImport}
          >
            {importing ? "Importing..." : "Import"}
          </button>
        </div>
      </div>
    </div>
  </div>
{/if}
