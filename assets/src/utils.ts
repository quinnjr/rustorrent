/** Format a byte count as a human-readable size string. */
export function formatSize(bytes: number): string {
  if (bytes === 0) return "0 B";
  const units = ["B", "KB", "MB", "GB", "TB"];
  let i = 0;
  let b = bytes;
  while (b >= 1024 && i < units.length - 1) {
    b /= 1024;
    i++;
  }
  return `${b.toFixed(i > 0 ? 1 : 0)} ${units[i]}`;
}

/** Format bytes/sec as a human-readable speed string. */
export function formatSpeed(bytesPerSec: number): string {
  if (bytesPerSec === 0) return "0 B/s";
  const units = ["B/s", "KB/s", "MB/s", "GB/s"];
  let i = 0;
  let b = bytesPerSec;
  while (b >= 1024 && i < units.length - 1) {
    b /= 1024;
    i++;
  }
  return `${b.toFixed(i > 0 ? 1 : 0)} ${units[i]}`;
}

/** Format seconds as a compact human-readable ETA. */
export function formatEta(seconds: number | null | undefined): string {
  if (!seconds || seconds <= 0) return "\u2014";
  if (seconds < 60) return `${seconds}s`;
  if (seconds < 3600) return `${Math.floor(seconds / 60)}m`;
  if (seconds < 86400) {
    const h = Math.floor(seconds / 3600);
    const m = Math.floor((seconds % 3600) / 60);
    return `${h}h ${m}m`;
  }
  return `${Math.floor(seconds / 86400)}d`;
}

/** HTML-escape a string. */
export function esc(s: string): string {
  const d = document.createElement("div");
  d.textContent = s;
  return d.innerHTML;
}

/** Shorthand for getElementById with a non-null assertion. */
export function $(id: string): HTMLElement {
  return document.getElementById(id)!;
}

/** Typed shorthand for getElementById. */
export function $input(id: string): HTMLInputElement {
  return document.getElementById(id) as HTMLInputElement;
}
