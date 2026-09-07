<script lang="ts">
  import type { TorrentInfo } from "../lib/types";
  import { formatSize, formatSpeed, formatEta, formatDate, getStatusClass } from "../lib/utils";
  import { torrentAction, verifyTorrent, removeTorrent } from "../lib/actions";
  import { selectedHash } from "../lib/stores";

  export let torrent: TorrentInfo;
  export let selected: boolean;

  const isPaused = () => torrent.status === "Paused";
  // No pieces exist yet while metadata is still being fetched, so a hash
  // verification pass has nothing to check.
  const isFetchingMetadata = () => torrent.status === "Fetching Metadata";
</script>

<tr
  class="torrent-row cursor-pointer {selected ? 'selected' : ''}"
  role="button"
  tabindex="0"
  on:click={() => selectedHash.set(torrent.info_hash)}
  on:keydown={(e) => e.key === "Enter" && selectedHash.set(torrent.info_hash)}
>
  <td class="px-4 py-2.5 min-w-0">
    <div class="truncate text-gray-200">{torrent.name}</div>
    {#if torrent.category}
      <div class="text-[10px] text-gray-500 truncate">{torrent.category}</div>
    {/if}
  </td>
  <td class="px-4 py-2.5 text-right text-gray-400 tabular-nums">
    {formatSize(torrent.total_size)}
  </td>
  <td class="px-4 py-2.5">
    <div class="flex items-center gap-2">
      <div
        class="h-1.5 flex-1 min-w-[4rem] rounded-full overflow-hidden {torrent.progress >= 1
          ? 'bg-green-500/30'
          : 'bg-gray-600'}"
      >
        <div
          class="h-full rounded-full transition-all {torrent.progress >= 1
            ? 'bg-green-500'
            : 'bg-blue-500'}"
          style="width: {Math.min(100, torrent.progress * 100)}%"
        ></div>
      </div>
      <span class="text-[10px] text-gray-400 tabular-nums shrink-0">
        {(torrent.progress * 100).toFixed(1)}%
      </span>
    </div>
  </td>
  <td class="px-4 py-2.5 text-center">
    <span
      class="inline-block rounded-full px-2 py-0.5 text-[10px] font-medium {getStatusClass(
        torrent.status
      )}"
    >
      {torrent.status}
    </span>
  </td>
  <td class="px-4 py-2.5 text-center text-gray-400 tabular-nums">
    {torrent.seeds}
  </td>
  <td class="px-4 py-2.5 text-center text-gray-400 tabular-nums">
    {torrent.peers}
  </td>
  <td class="px-4 py-2.5 text-right tabular-nums">
    {#if torrent.download_speed > 0}
      <span class="text-green-400">{formatSpeed(torrent.download_speed)}</span>
    {:else}
      <span class="text-gray-500">—</span>
    {/if}
  </td>
  <td class="px-4 py-2.5 text-right tabular-nums">
    {#if torrent.upload_speed > 0}
      <span class="text-purple-400">{formatSpeed(torrent.upload_speed)}</span>
    {:else}
      <span class="text-gray-500">—</span>
    {/if}
  </td>
  <td class="px-4 py-2.5 text-right tabular-nums text-gray-400">
    {torrent.ratio === Infinity || torrent.ratio >= 1e10
      ? "∞"
      : torrent.ratio.toFixed(2)}
  </td>
  <td class="px-4 py-2.5 text-right text-gray-400 tabular-nums">
    {formatEta(torrent.eta)}
  </td>
  <td class="px-4 py-2.5 text-right text-gray-400 tabular-nums">
    {formatDate(torrent.added_at)}
  </td>
  <td class="px-4 py-2.5 text-right text-gray-400 tabular-nums">
    {formatDate(torrent.completed_at)}
  </td>
  <td class="px-4 py-2.5">
    <div class="flex items-center gap-1" role="group">
      <button
        type="button"
        class="p-1.5 rounded transition {isPaused()
          ? 'text-gray-400 hover:text-green-400'
          : 'text-gray-400 hover:text-amber-400'}"
        title={isPaused() ? "Start" : "Pause"}
        on:click|stopPropagation={() =>
          torrentAction(torrent.info_hash, isPaused() ? "start" : "pause")}
      >
        <i class="fa-solid {isPaused() ? 'fa-play' : 'fa-pause'}"></i>
      </button>
      <button
        type="button"
        class="p-1.5 rounded transition {isFetchingMetadata()
          ? 'text-gray-600 cursor-not-allowed'
          : 'text-gray-400 hover:text-gray-200'}"
        title={isFetchingMetadata() ? "Verify (unavailable until metadata is fetched)" : "Verify"}
        disabled={isFetchingMetadata()}
        on:click|stopPropagation={() => verifyTorrent(torrent.info_hash)}
      >
        <i class="fa-solid fa-magnifying-glass"></i>
      </button>
      <button
        type="button"
        class="p-1.5 rounded text-gray-400 hover:text-red-400 transition"
        title="Remove"
        on:click|stopPropagation={() => removeTorrent(torrent.info_hash)}
      >
        <i class="fa-solid fa-trash"></i>
      </button>
    </div>
  </td>
</tr>
