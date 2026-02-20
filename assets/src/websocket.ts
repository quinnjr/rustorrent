import type { WsMessage, TorrentUpdate, TorrentInfo } from "./types";
import { state } from "./state";
import { renderTorrents } from "./render";
import { fetchTorrents } from "./data";
import { formatSpeed, $ } from "./utils";

/**
 * Establish a WebSocket connection to the server for live stats.
 * Automatically reconnects on close.
 */
export function connectWebSocket(): void {
  const proto = location.protocol === "https:" ? "wss:" : "ws:";
  const ws = new WebSocket(`${proto}//${location.host}/ws`);
  state.ws = ws;

  ws.onmessage = (e: MessageEvent<string>) => {
    try {
      const msg: WsMessage = JSON.parse(e.data);

      if (msg.type === "stats_update") {
        $("globalDown").textContent = formatSpeed(msg.download_speed);
        $("globalUp").textContent = formatSpeed(msg.upload_speed);
        $("activeTorrents").textContent = String(msg.active_torrents);
        $("totalPeers").textContent = String(msg.total_peers);

        if (msg.torrents) {
          for (const update of msg.torrents) {
            const t = state.torrents.find(
              (x) => x.info_hash === update.info_hash,
            );
            if (t) {
              applyTorrentUpdate(t, update);
            }
          }
          renderTorrents();
        }
      } else if (
        msg.type === "event" &&
        msg.event_type === "torrent_added"
      ) {
        fetchTorrents();
      }
    } catch (err) {
      console.error("WS parse error:", err);
    }
  };

  ws.onclose = () => {
    setTimeout(connectWebSocket, 3000);
  };

  ws.onerror = () => {
    ws.close();
  };
}

function applyTorrentUpdate(
  t: TorrentInfo,
  update: TorrentUpdate,
): void {
  t.progress = update.progress;
  t.status = update.status;
  t.download_speed = update.download_speed;
  t.upload_speed = update.upload_speed;
  t.peers = update.peers;
  t.seeds = update.seeds;
  t.downloaded = update.downloaded;
  t.uploaded = update.uploaded;
}
