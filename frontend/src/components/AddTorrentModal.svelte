<script lang="ts">
  import { createEventDispatcher } from "svelte";
  import { categories } from "../lib/stores";
  import { fetchTorrents, fetchCategories } from "../lib/data";
  import { parseTorrentFile, parseMagnetName } from "../lib/bencode";
  import type { TorrentEntry, ScanPreviewResponse } from "../lib/types";

  export let open = false;
  export let presetCategory = "";

  const dispatch = createEventDispatcher<{ close: void }>();

  let processing = false;
  let fileCount = 0;
  let magnets = "";
  let directory = "";
  let errorText = "";

  const inputClass =
    "w-full bg-surface-700 border border-gray-600/40 rounded-md px-3 py-2 text-xs text-gray-200 placeholder-gray-600 focus:outline-none focus:border-blue-500/50 transition";
  const cancelBtnClass =
    "px-4 py-1.5 text-xs text-gray-400 hover:text-gray-200 rounded-md border border-gray-600/50 hover:bg-surface-700 transition";
  const submitBtnClass =
    "px-4 py-1.5 text-xs text-white bg-blue-600 hover:bg-blue-500 rounded-md font-medium transition disabled:opacity-50 disabled:cursor-not-allowed";

  function handleClose() {
    dispatch("close");
  }

  function onFileChange(e: Event) {
    const input = e.target as HTMLInputElement;
    fileCount = input.files?.length ?? 0;
  }

  function fileToBase64(file: File): Promise<string> {
    return new Promise((resolve, reject) => {
      const reader = new FileReader();
      reader.onload = () => {
        const dataUrl = reader.result as string;
        resolve(dataUrl.split(",")[1]);
      };
      reader.onerror = reject;
      reader.readAsDataURL(file);
    });
  }

  async function handleSubmit(e: Event) {
    e.preventDefault();
    if (processing) return;

    const form = e.target as HTMLFormElement;
    const files = (form.querySelector('input[name="torrent"]') as HTMLInputElement)?.files;
    const magnetLines = magnets
      .split("\n")
      .map((s) => s.trim())
      .filter(Boolean);
    const directoryVal = directory.trim();

    const hasFiles = files && files.length > 0;
    const hasMagnets = magnetLines.length > 0;
    const hasDirectory = directoryVal.length > 0;

    if (!hasFiles && !hasMagnets && !hasDirectory) {
      errorText = "Provide at least one .torrent file, magnet link, or directory path";
      return;
    }

    processing = true;
    errorText = "";

    const entries: TorrentEntry[] = [];
    let nextId = 0;

    if (hasFiles) {
      for (let i = 0; i < files!.length; i++) {
        const file = files![i];
        try {
          const info = await parseTorrentFile(file);
          const b64 = await fileToBase64(file);
          entries.push({
            id: String(nextId++),
            name: info.name,
            source: "file",
            category: presetCategory,
            savePath: "",
            tags: "",
            file,
            base64: b64,
            totalSize: info.totalSize,
          });
        } catch {
          entries.push({
            id: String(nextId++),
            name: file.name.replace(/\.torrent$/i, ""),
            source: "file",
            category: presetCategory,
            savePath: "",
            tags: "",
            file,
            base64: await fileToBase64(file),
          });
        }
      }
    }

    for (const uri of magnetLines) {
      entries.push({
        id: String(nextId++),
        name: parseMagnetName(uri),
        source: "magnet",
        category: presetCategory,
        savePath: "",
        tags: "",
        magnetUri: uri,
      });
    }

    if (hasDirectory) {
      try {
        const res = await fetch("/api/torrents/scan-preview", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ directory: directoryVal }),
        });
        if (!res.ok) throw new Error(await res.text());
        const data: ScanPreviewResponse = await res.json();
        for (const t of data.torrents) {
          entries.push({
            id: String(nextId++),
            name: t.name,
            source: "directory",
            category: presetCategory,
            savePath: "",
            tags: "",
            serverPath: t.path,
            totalSize: t.total_size,
          });
        }
        if (data.errors.length > 0) {
          errorText = `Directory scan: ${data.errors.length} error(s) — ${data.errors[0]}`;
        }
      } catch (err) {
        errorText = `Directory scan failed: ${(err as Error).message}`;
        processing = false;
        return;
      }
    }

    if (entries.length === 0) {
      errorText = "No valid torrents found";
      processing = false;
      return;
    }

    const bc = new BroadcastChannel("rustorrent-add-torrents");

    const onMessage = (ev: MessageEvent) => {
      if (ev.data?.type === "popup-ready") {
        bc.postMessage({
          type: "torrent-entries",
          entries: entries.map((e) => ({
            ...e,
            file: undefined,
          })),
          categories: $categories,
        });
      }
      if (ev.data?.type === "add-complete") {
        fetchTorrents();
        fetchCategories();
        bc.removeEventListener("message", onMessage);
        bc.close();
        handleClose();
        magnets = "";
        directory = "";
        fileCount = 0;
        errorText = "";
        form.reset();
      }
    };
    bc.addEventListener("message", onMessage);

    const w = 1100;
    const h = 650;
    const left = (screen.width - w) / 2;
    const top = (screen.height - h) / 2;
    const popup = window.open(
      "/add-torrents",
      "rustorrent-add",
      `width=${w},height=${h},left=${left},top=${top},resizable=yes,scrollbars=yes`,
    );

    if (!popup) {
      errorText = "Popup blocked by browser. Please allow popups for this site.";
      bc.removeEventListener("message", onMessage);
      bc.close();
    } else {
      handleClose();
    }

    processing = false;
  }
</script>

{#if open}
  <div
    class="fixed inset-0 z-50 flex items-center justify-center bg-black/60 backdrop-blur-sm"
    role="dialog"
    aria-modal="true"
    aria-labelledby="add-modal-title"
    tabindex="-1"
    onclick={handleClose}
  >
    <div
      class="bg-surface-800 border border-gray-700/50 rounded-xl shadow-2xl w-full max-w-lg mx-4"
      role="document"
      onclick={(e) => e.stopPropagation()}
      onkeydown={(e) => {
        if (e.key === "Escape") handleClose();
        else e.stopPropagation();
      }}
    >
      <!-- Header -->
      <div class="flex items-center justify-between px-5 py-4 border-b border-gray-700/50">
        <h2 id="add-modal-title" class="text-base font-medium text-gray-100 flex items-center gap-2">
          <i class="fa-solid fa-plus-circle text-blue-400"></i>
          Add Torrents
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

      <!-- Form -->
      <form onsubmit={handleSubmit} class="max-h-[75vh] overflow-y-auto p-5 space-y-4">
        <!-- Torrent Files -->
        <div>
          <label for="add-torrent-files" class="block text-xs text-gray-400 mb-1.5">Torrent Files</label>
          <input
            id="add-torrent-files"
            type="file"
            name="torrent"
            accept=".torrent"
            multiple
            class={inputClass}
            onchange={onFileChange}
          />
          {#if fileCount > 0}
            <p class="text-xs text-gray-500 mt-1">{fileCount} file(s) selected</p>
          {/if}
        </div>

        <div class="text-center text-xs text-gray-500">and / or</div>

        <!-- Magnet Links -->
        <div>
          <label for="add-magnets" class="block text-xs text-gray-400 mb-1.5">Magnet Links</label>
          <textarea
            id="add-magnets"
            bind:value={magnets}
            rows="3"
            placeholder="One per line"
            class={inputClass}
          ></textarea>
        </div>

        <div class="text-center text-xs text-gray-500">and / or</div>

        <!-- Scan Directory -->
        <div>
          <label for="add-directory" class="block text-xs text-gray-400 mb-1.5">Scan Directory</label>
          <input
            id="add-directory"
            type="text"
            bind:value={directory}
            placeholder="/path/to/torrents"
            class={inputClass}
          />
        </div>

        <!-- Error -->
        {#if errorText}
          <div class="rounded-md px-3 py-2 text-xs bg-red-500/10 text-red-400">
            {errorText}
          </div>
        {/if}

        <!-- Buttons -->
        <div class="flex justify-end gap-2 pt-2">
          <button type="button" class={cancelBtnClass} onclick={handleClose}>
            Cancel
          </button>
          <button type="submit" class={submitBtnClass} disabled={processing}>
            {#if processing}
              <i class="fa-solid fa-spinner animate-spin mr-1"></i> Processing...
            {:else}
              Next <i class="fa-solid fa-arrow-right ml-1"></i>
            {/if}
          </button>
        </div>

        <p class="text-center text-[10px] text-gray-600">
          A new window will open to configure category, path, and tags for each torrent.
        </p>
      </form>
    </div>
  </div>
{/if}
