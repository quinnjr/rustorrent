/** Convert a bytes/sec rate to decimal MB/s (1 MB = 1,000,000 B). 0 → 0. */
export function bytesPerSecToMbps(bytesPerSec: number): number {
  if (!bytesPerSec) return 0;
  return bytesPerSec / 1_000_000;
}

/** Convert a decimal MB/s rate to bytes/sec (rounded). 0 → 0. */
export function mbpsToBytesPerSec(mbps: number): number {
  if (!mbps || mbps <= 0) return 0;
  return Math.round(mbps * 1_000_000);
}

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

export function formatDate(iso: string | null): string {
  if (!iso) return "\u2014";
  const d = new Date(iso);
  return d.toLocaleDateString(undefined, { month: "short", day: "numeric", year: "numeric" });
}

export function getStatusClass(s: string): string {
  switch (s) {
    case "Downloading":
      return "bg-blue-500/20 text-blue-400";
    case "Fetching Metadata":
      return "bg-cyan-500/20 text-cyan-400";
    case "Seeding":
      return "bg-green-500/20 text-green-400";
    case "Completed":
    case "Already Complete":
      return "bg-green-500/20 text-green-400";
    case "Paused":
      return "bg-gray-500/20 text-gray-400";
    case "Error":
      return "bg-red-500/20 text-red-400";
    case "Checking":
      return "bg-amber-500/20 text-amber-400";
    case "Queued":
      return "bg-purple-500/20 text-purple-400";
    default:
      return "bg-gray-500/20 text-gray-400";
  }
}
