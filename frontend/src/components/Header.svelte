<script lang="ts">
  import { createEventDispatcher } from "svelte";
  import { globalStats, authEnabled } from "../lib/stores";
  import { formatSpeed } from "../lib/utils";

  const dispatch = createEventDispatcher<{
    showmodal: string;
  }>();
</script>

<header
  class="bg-surface-800 border-b border-gray-700/50 px-4 py-2.5 flex items-center gap-4 shrink-0"
>
  <!-- Logo -->
  <div class="flex items-center gap-2 shrink-0">
    <i class="fa-solid fa-bolt text-blue-500"></i>
    <span class="text-gray-100 font-semibold">Rustorrent</span>
  </div>

  <!-- Toolbar buttons -->
  <div class="flex items-center gap-2">
    <button
      type="button"
      class="bg-blue-600 hover:bg-blue-500 text-white text-xs font-medium px-3 py-1.5 rounded-md transition"
      on:click={() => dispatch("showmodal", "addModal")}
    >
      <i class="fa-solid fa-plus mr-1.5"></i>
      Add Torrent
    </button>
    <button
      type="button"
      class="bg-surface-600 hover:bg-surface-700 text-gray-200 text-xs font-medium px-3 py-1.5 rounded-md border border-gray-600/50 transition"
      on:click={() => dispatch("showmodal", "importModal")}
    >
      <i class="fa-solid fa-file-import mr-1.5"></i>
      Import qBittorrent
    </button>
  </div>

  <!-- Global stats -->
  <div class="flex items-center gap-4 text-xs flex-1 min-w-0">
    <span class="text-green-400 flex items-center gap-1.5 shrink-0">
      <i class="fa-solid fa-arrow-down"></i>
      <span class="font-mono">{formatSpeed($globalStats.download_speed)}</span>
    </span>
    <span class="text-purple-400 flex items-center gap-1.5 shrink-0">
      <i class="fa-solid fa-arrow-up"></i>
      <span class="font-mono">{formatSpeed($globalStats.upload_speed)}</span>
    </span>
    <span class="text-gray-400 flex items-center gap-1.5 shrink-0">
      <i class="fa-solid fa-circle-play"></i>
      <span class="font-mono">{$globalStats.active_torrents}</span>
    </span>
    <span class="text-gray-400 flex items-center gap-1.5 shrink-0">
      <i class="fa-solid fa-users"></i>
      <span class="font-mono">{$globalStats.total_peers}</span>
    </span>
  </div>

  <!-- Right-side actions -->
  <div class="flex items-center gap-1 shrink-0">
    <button
      type="button"
      class="text-gray-400 hover:text-gray-200 p-1.5 rounded transition"
      on:click={() => dispatch("showmodal", "rssModal")}
      title="RSS"
    >
      <i class="fa-solid fa-rss"></i>
    </button>
    <button
      type="button"
      class="text-gray-400 hover:text-gray-200 p-1.5 rounded transition"
      on:click={() => dispatch("showmodal", "settingsModal")}
      title="Settings"
    >
      <i class="fa-solid fa-gear"></i>
    </button>
    {#if $authEnabled}
      <a
        href="/logout"
        class="text-gray-400 hover:text-gray-200 p-1.5 rounded transition"
        title="Logout"
      >
        <i class="fa-solid fa-right-from-bracket"></i>
      </a>
    {/if}
  </div>
</header>
