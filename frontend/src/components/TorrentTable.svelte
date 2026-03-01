<script lang="ts">
  import { get } from "svelte/store";
  import TorrentRow from "./TorrentRow.svelte";
  import { filteredTorrents, sortColumn, sortDir, selectedHash, currentFilter } from "../lib/stores";
  import type { SortColumn } from "../lib/types";

  function handleSortClick(col: SortColumn): void {
    const $sortCol = get(sortColumn);
    const $sortDir = get(sortDir);
    if ($sortCol === col) {
      const nextDir = $sortDir === 1 ? -1 : $sortDir === -1 ? 0 : 1;
      sortDir.set(nextDir);
      if (nextDir === 0) sortColumn.set(null);
    } else {
      sortColumn.set(col);
      sortDir.set(1);
    }
  }
</script>

<div class="overflow-x-auto">
  <table class="w-full border-collapse">
    <thead class="sticky top-0 z-10 bg-surface-800 border-b border-gray-700/50">
      <tr>
        <th
          data-sort="name"
          class="text-left px-4 py-2 font-medium w-[40%] cursor-pointer select-none transition"
          class:text-blue-400={$sortColumn === "name" && $sortDir !== 0}
          class:text-gray-400={$sortColumn !== "name" || $sortDir === 0}
          on:click={() => handleSortClick("name")}
        >
          Name
          {#if $sortColumn === "name" && $sortDir !== 0}
            <span class="ml-0.5">
              <i class="fa-solid fa-caret-{$sortDir === 1 ? 'up' : 'down'} text-[9px]"></i>
            </span>
          {/if}
        </th>
        <th
          data-sort="total_size"
          class="text-right px-3 py-2 font-medium w-20 cursor-pointer select-none transition"
          class:text-blue-400={$sortColumn === "total_size" && $sortDir !== 0}
          class:text-gray-400={$sortColumn !== "total_size" || $sortDir === 0}
          on:click={() => handleSortClick("total_size")}
        >
          Size
          {#if $sortColumn === "total_size" && $sortDir !== 0}
            <span class="ml-0.5">
              <i class="fa-solid fa-caret-{$sortDir === 1 ? 'up' : 'down'} text-[9px]"></i>
            </span>
          {/if}
        </th>
        <th
          data-sort="progress"
          class="text-left px-3 py-2 font-medium w-36 cursor-pointer select-none transition"
          class:text-blue-400={$sortColumn === "progress" && $sortDir !== 0}
          class:text-gray-400={$sortColumn !== "progress" || $sortDir === 0}
          on:click={() => handleSortClick("progress")}
        >
          Progress
          {#if $sortColumn === "progress" && $sortDir !== 0}
            <span class="ml-0.5">
              <i class="fa-solid fa-caret-{$sortDir === 1 ? 'up' : 'down'} text-[9px]"></i>
            </span>
          {/if}
        </th>
        <th
          data-sort="status"
          class="text-center px-3 py-2 font-medium w-24 cursor-pointer select-none transition"
          class:text-blue-400={$sortColumn === "status" && $sortDir !== 0}
          class:text-gray-400={$sortColumn !== "status" || $sortDir === 0}
          on:click={() => handleSortClick("status")}
        >
          Status
          {#if $sortColumn === "status" && $sortDir !== 0}
            <span class="ml-0.5">
              <i class="fa-solid fa-caret-{$sortDir === 1 ? 'up' : 'down'} text-[9px]"></i>
            </span>
          {/if}
        </th>
        <th
          data-sort="seeds"
          class="text-center px-3 py-2 font-medium w-14 cursor-pointer select-none transition"
          class:text-blue-400={$sortColumn === "seeds" && $sortDir !== 0}
          class:text-gray-400={$sortColumn !== "seeds" || $sortDir === 0}
          on:click={() => handleSortClick("seeds")}
        >
          Seeds
          {#if $sortColumn === "seeds" && $sortDir !== 0}
            <span class="ml-0.5">
              <i class="fa-solid fa-caret-{$sortDir === 1 ? 'up' : 'down'} text-[9px]"></i>
            </span>
          {/if}
        </th>
        <th
          data-sort="peers"
          class="text-center px-3 py-2 font-medium w-14 cursor-pointer select-none transition"
          class:text-blue-400={$sortColumn === "peers" && $sortDir !== 0}
          class:text-gray-400={$sortColumn !== "peers" || $sortDir === 0}
          on:click={() => handleSortClick("peers")}
        >
          Peers
          {#if $sortColumn === "peers" && $sortDir !== 0}
            <span class="ml-0.5">
              <i class="fa-solid fa-caret-{$sortDir === 1 ? 'up' : 'down'} text-[9px]"></i>
            </span>
          {/if}
        </th>
        <th
          data-sort="download_speed"
          class="text-right px-3 py-2 font-medium w-20 cursor-pointer select-none transition"
          class:text-blue-400={$sortColumn === "download_speed" && $sortDir !== 0}
          class:text-gray-400={$sortColumn !== "download_speed" || $sortDir === 0}
          on:click={() => handleSortClick("download_speed")}
        >
          Down
          {#if $sortColumn === "download_speed" && $sortDir !== 0}
            <span class="ml-0.5">
              <i class="fa-solid fa-caret-{$sortDir === 1 ? 'up' : 'down'} text-[9px]"></i>
            </span>
          {/if}
        </th>
        <th
          data-sort="upload_speed"
          class="text-right px-3 py-2 font-medium w-20 cursor-pointer select-none transition"
          class:text-blue-400={$sortColumn === "upload_speed" && $sortDir !== 0}
          class:text-gray-400={$sortColumn !== "upload_speed" || $sortDir === 0}
          on:click={() => handleSortClick("upload_speed")}
        >
          Up
          {#if $sortColumn === "upload_speed" && $sortDir !== 0}
            <span class="ml-0.5">
              <i class="fa-solid fa-caret-{$sortDir === 1 ? 'up' : 'down'} text-[9px]"></i>
            </span>
          {/if}
        </th>
        <th
          data-sort="ratio"
          class="text-right px-3 py-2 font-medium w-14 cursor-pointer select-none transition"
          class:text-blue-400={$sortColumn === "ratio" && $sortDir !== 0}
          class:text-gray-400={$sortColumn !== "ratio" || $sortDir === 0}
          on:click={() => handleSortClick("ratio")}
        >
          Ratio
          {#if $sortColumn === "ratio" && $sortDir !== 0}
            <span class="ml-0.5">
              <i class="fa-solid fa-caret-{$sortDir === 1 ? 'up' : 'down'} text-[9px]"></i>
            </span>
          {/if}
        </th>
        <th
          data-sort="eta"
          class="text-right px-3 py-2 font-medium w-16 cursor-pointer select-none transition"
          class:text-blue-400={$sortColumn === "eta" && $sortDir !== 0}
          class:text-gray-400={$sortColumn !== "eta" || $sortDir === 0}
          on:click={() => handleSortClick("eta")}
        >
          ETA
          {#if $sortColumn === "eta" && $sortDir !== 0}
            <span class="ml-0.5">
              <i class="fa-solid fa-caret-{$sortDir === 1 ? 'up' : 'down'} text-[9px]"></i>
            </span>
          {/if}
        </th>
        <th
          data-sort="added_at"
          class="text-right px-3 py-2 font-medium w-24 cursor-pointer select-none transition"
          class:text-blue-400={$sortColumn === "added_at" && $sortDir !== 0}
          class:text-gray-400={$sortColumn !== "added_at" || $sortDir === 0}
          on:click={() => handleSortClick("added_at")}
        >
          Added
          {#if $sortColumn === "added_at" && $sortDir !== 0}
            <span class="ml-0.5">
              <i class="fa-solid fa-caret-{$sortDir === 1 ? 'up' : 'down'} text-[9px]"></i>
            </span>
          {/if}
        </th>
        <th
          data-sort="completed_at"
          class="text-right px-3 py-2 font-medium w-24 cursor-pointer select-none transition"
          class:text-blue-400={$sortColumn === "completed_at" && $sortDir !== 0}
          class:text-gray-400={$sortColumn !== "completed_at" || $sortDir === 0}
          on:click={() => handleSortClick("completed_at")}
        >
          Completed
          {#if $sortColumn === "completed_at" && $sortDir !== 0}
            <span class="ml-0.5">
              <i class="fa-solid fa-caret-{$sortDir === 1 ? 'up' : 'down'} text-[9px]"></i>
            </span>
          {/if}
        </th>
        <th class="px-3 py-2 font-medium w-16 text-gray-400">Actions</th>
      </tr>
    </thead>
    <tbody>
      {#if $filteredTorrents.length === 0}
        <tr>
          <td colspan="13" class="px-4 py-16 text-center text-gray-500">
            <div class="flex flex-col items-center gap-2">
              <i class="fa-solid fa-cloud-arrow-up text-4xl text-gray-600"></i>
              <span>No torrents yet</span>
            </div>
          </td>
        </tr>
      {:else}
        {#each $filteredTorrents as torrent (torrent.info_hash)}
          <TorrentRow
            {torrent}
            selected={$selectedHash === torrent.info_hash}
          />
        {/each}
      {/if}
    </tbody>
  </table>
</div>
