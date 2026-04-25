<script lang="ts">
  import { createEventDispatcher } from "svelte";
  import { config } from "../lib/stores";
  import { api } from "../lib/api";
  import type { AppConfig } from "../lib/types";

  export let open = false;

  const dispatch = createEventDispatcher<{ close: void }>();

  let bindAddress = "";
  let webPort = 8080;
  let defaultSavePath = "";
  let incompletePath = "";
  let maxDownloads = 100;
  let maxPeersPerTorrent = 50;
  let downloadLimit = 0;
  let uploadLimit = 0;
  let autoStart = true;
  let enableDht = true;
  let enablePex = true;
  let seedRatioLimit = 0;

  let saving = false;

  const legendClass =
    "text-[10px] font-semibold uppercase tracking-wider text-gray-500 mb-3";
  const inputClass =
    "w-full bg-surface-700 border border-gray-600/40 rounded-md px-3 py-1.5 text-xs text-gray-200 focus:outline-none focus:border-blue-500/50 transition";
  const checkboxClass =
    "rounded border-gray-600 bg-surface-700 text-blue-600 focus:ring-blue-500/20";

  $: if (open && $config) {
    bindAddress = $config.bind_address;
    webPort = $config.web_port;
    defaultSavePath =
      typeof $config.default_save_path === "string"
        ? $config.default_save_path
        : String($config.default_save_path ?? "");
    incompletePath = $config.incomplete_path ?? "";
    maxDownloads = $config.download?.max_downloads ?? 100;
    maxPeersPerTorrent = $config.download?.max_peers_per_torrent ?? 50;
    downloadLimit = $config.download?.download_limit ?? 0;
    uploadLimit = $config.download?.upload_limit ?? 0;
    autoStart = $config.auto_start ?? true;
    enableDht = $config.download?.enable_dht ?? true;
    enablePex = $config.download?.enable_pex ?? true;
    seedRatioLimit = $config.download?.seed_ratio_limit ?? 0;
  }

  function handleClose() {
    dispatch("close");
  }

  async function handleSave(e: Event) {
    e.preventDefault();
    if (!$config || saving) return;

    const updated: AppConfig = JSON.parse(JSON.stringify($config));
    updated.bind_address = bindAddress;
    updated.web_port = Number(webPort) || 8080;
    updated.default_save_path = defaultSavePath;
    updated.incomplete_path = incompletePath.trim() || null;
    updated.auto_start = autoStart;
    if (updated.download) {
      updated.download.max_downloads = Number(maxDownloads) || 0;
      updated.download.max_peers_per_torrent =
        Number(maxPeersPerTorrent) || 0;
      updated.download.download_limit = Number(downloadLimit) || 0;
      updated.download.upload_limit = Number(uploadLimit) || 0;
      updated.download.enable_dht = enableDht;
      updated.download.enable_pex = enablePex;
      updated.download.seed_ratio_limit = Number(seedRatioLimit) || 0;
    }

    saving = true;
    try {
      await api<{ message: string }>("/api/config", {
        method: "PUT",
        body: JSON.stringify(updated),
      });
      config.set(updated);
      handleClose();
    } catch (err) {
      alert("Save failed: " + (err as Error).message);
    } finally {
      saving = false;
    }
  }
</script>

{#if open}
  <div
    class="fixed inset-0 z-50 flex items-center justify-center bg-black/60 backdrop-blur-sm"
    role="dialog"
    aria-modal="true"
    aria-labelledby="settings-modal-title"
  >
    <div
      class="bg-surface-800 border border-gray-700/50 rounded-xl shadow-2xl w-full max-w-lg mx-4"
      onclick={(e) => e.stopPropagation()}
    >
      <!-- Header -->
      <div class="flex items-center justify-between px-5 py-3.5 border-b border-gray-700/50">
        <h2
          id="settings-modal-title"
          class="text-sm font-semibold flex items-center gap-2"
        >
          <i class="fa-solid fa-gear text-blue-400"></i>
          Settings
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

      <!-- Form -->
      <form
        onsubmit={handleSave}
        class="max-h-[70vh] overflow-y-auto p-5 space-y-4"
      >
        <fieldset>
          <legend class={legendClass}>
            <i class="fa-solid fa-network-wired mr-1"></i>Web Server
          </legend>
          <div class="grid grid-cols-2 gap-3">
            <div>
              <label class="block text-xs text-gray-400 mb-1">Bind Address</label>
              <input
                type="text"
                bind:value={bindAddress}
                class={inputClass}
              />
            </div>
            <div>
              <label class="block text-xs text-gray-400 mb-1">Port</label>
              <input
                type="number"
                bind:value={webPort}
                class={inputClass}
              />
            </div>
          </div>
        </fieldset>

        <fieldset>
          <legend class={legendClass}>
            <i class="fa-solid fa-download mr-1"></i>Downloads
          </legend>
          <div class="space-y-3">
            <div>
              <label class="block text-xs text-gray-400 mb-1"
                >Default Save Path</label
              >
              <input
                type="text"
                bind:value={defaultSavePath}
                class={inputClass}
              />
            </div>
            <div>
              <label class="block text-xs text-gray-400 mb-1"
                >Incomplete Downloads Path
                <span class="text-gray-600"
                  >(blank = download directly to save path)</span
                ></label
              >
              <input
                type="text"
                bind:value={incompletePath}
                class={inputClass}
                placeholder="/mnt/nas/Downloads/incomplete"
              />
            </div>
            <div class="grid grid-cols-2 gap-3">
              <div>
                <label class="block text-xs text-gray-400 mb-1"
                  >Max Concurrent Downloads</label
                >
                <input
                  type="number"
                  bind:value={maxDownloads}
                  class={inputClass}
                />
              </div>
              <div>
                <label class="block text-xs text-gray-400 mb-1"
                  >Max Peers Per Torrent</label
                >
                <input
                  type="number"
                  bind:value={maxPeersPerTorrent}
                  class={inputClass}
                />
              </div>
            </div>
            <div class="grid grid-cols-2 gap-3">
              <div>
                <label class="block text-xs text-gray-400 mb-1"
                  >Download Limit (B/s, 0=unlimited)</label
                >
                <input
                  type="number"
                  bind:value={downloadLimit}
                  class={inputClass}
                />
              </div>
              <div>
                <label class="block text-xs text-gray-400 mb-1"
                  >Upload Limit (B/s, 0=unlimited)</label
                >
                <input
                  type="number"
                  bind:value={uploadLimit}
                  class={inputClass}
                />
              </div>
            </div>
            <label
              class="flex items-center gap-2 text-xs text-gray-300 cursor-pointer"
            >
              <input
                type="checkbox"
                bind:checked={autoStart}
                class={checkboxClass}
              />
              Auto-start
            </label>
            <label
              class="flex items-center gap-2 text-xs text-gray-300 cursor-pointer"
            >
              <input
                type="checkbox"
                bind:checked={enableDht}
                class={checkboxClass}
              />
              Enable DHT
            </label>
            <label
              class="flex items-center gap-2 text-xs text-gray-300 cursor-pointer"
            >
              <input
                type="checkbox"
                bind:checked={enablePex}
                class={checkboxClass}
              />
              Enable Peer Exchange
            </label>
          </div>
        </fieldset>

        <fieldset>
          <legend class={legendClass}>
            <i class="fa-solid fa-arrow-up-from-bracket mr-1"></i>Seeding
          </legend>
          <div class="space-y-2">
            <div>
              <label class="block text-xs text-gray-400 mb-1"
                >Seed Ratio Limit
                <span class="text-gray-600">(0 = seed forever)</span></label
              >
              <input
                type="number"
                bind:value={seedRatioLimit}
                step="0.1"
                min="0"
                class={inputClass}
                placeholder="e.g. 1.5"
              />
            </div>
            <p class="text-[10px] text-gray-600">
              Stop seeding a torrent once its share ratio (uploaded / downloaded)
              reaches this value. For example, 2.0 means stop after uploading
              2x the download size.
            </p>
          </div>
        </fieldset>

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
            disabled={saving}
          >
            <i class="fa-solid fa-floppy-disk mr-1.5"></i>
            {saving ? "Saving..." : "Save"}
          </button>
        </div>
      </form>
    </div>
  </div>
{/if}
