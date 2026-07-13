import { get } from "svelte/store";
import type { TorrentUpdate, TorrentInfo } from "./types";
import { torrents, globalStats } from "./stores";
import { fetchTorrents } from "./data";

function applyTorrentUpdate(t: TorrentInfo, u: TorrentUpdate): void {
  t.progress = u.progress;
  t.status = u.status;
  t.download_speed = u.download_speed;
  t.upload_speed = u.upload_speed;
  t.peers = u.peers;
  t.seeds = u.seeds;
  t.downloaded = u.downloaded;
  t.uploaded = u.uploaded;
  t.ratio =
    t.downloaded > 0
      ? t.uploaded / t.downloaded
      : t.uploaded > 0
        ? Infinity
        : 0;

  if (
    t.status === "Downloading" &&
    t.download_speed > 0 &&
    t.total_size > 0
  ) {
    const remaining = t.total_size * (1 - t.progress);
    t.eta = Math.round(remaining / t.download_speed);
  } else {
    t.eta = null;
  }
}

export function connectEvents(): void {
  const source = new EventSource("/events");

  source.addEventListener("stats_update", (e: MessageEvent) => {
    try {
      const msg = JSON.parse(e.data) as {
        download_speed: number;
        upload_speed: number;
        active_torrents: number;
        total_peers: number;
        torrents: TorrentUpdate[];
      };

      globalStats.set({
        download_speed: msg.download_speed,
        upload_speed: msg.upload_speed,
        active_torrents: msg.active_torrents,
        total_peers: msg.total_peers,
      });

      if (msg.torrents) {
        let hasUnknown = false;
        const current = get(torrents);
        // Index by info_hash once (O(n)) instead of a linear find per update
        // (O(n²)); this runs on every 2 s full-fleet snapshot.
        const byHash = new Map(current.map((x) => [x.info_hash, x]));
        for (const update of msg.torrents) {
          const t = byHash.get(update.info_hash);
          if (t) {
            applyTorrentUpdate(t, update);
          } else {
            hasUnknown = true;
          }
        }
        torrents.set([...current]);
        if (hasUnknown) fetchTorrents();
      }
    } catch (err) {
      console.error("SSE stats_update parse error:", err);
    }
  });

  const refetchEvents = [
    "torrent_added",
    "download_completed",
    "download_started",
    "hash_check_completed",
    "seed_ratio_met",
  ];
  for (const name of refetchEvents) {
    source.addEventListener(name, () => fetchTorrents());
  }

  source.onerror = () => {
    if (source.readyState === EventSource.CLOSED) {
      window.location.href = "/login";
      return;
    }
    console.warn("SSE connection lost - browser will auto-reconnect");
  };
}
