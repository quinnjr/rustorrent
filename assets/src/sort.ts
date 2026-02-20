import type { TorrentInfo, SortColumn } from "./types";
import { state } from "./state";

/** Columns whose values are compared as locale strings. */
const STRING_COLS: ReadonlySet<SortColumn> = new Set<SortColumn>([
  "name",
  "status",
]);

/**
 * Return a sorted copy of `list` according to the current sort state.
 * If no sort is active, returns the original array reference.
 */
export function sortTorrents(list: TorrentInfo[]): TorrentInfo[] {
  const { sortColumn, sortDir } = state;
  if (!sortColumn || sortDir === 0) return list;

  const isStr = STRING_COLS.has(sortColumn);
  const key = sortColumn;
  return [...list].sort((a, b) => {
    let va: string | number = a[key] as string | number;
    let vb: string | number = b[key] as string | number;
    if (va == null) va = isStr ? "" : 0;
    if (vb == null) vb = isStr ? "" : 0;

    let cmp: number;
    if (isStr) {
      cmp = String(va).localeCompare(String(vb), undefined, {
        sensitivity: "base",
      });
    } else {
      cmp = (Number(va) || 0) - (Number(vb) || 0);
    }
    return cmp * sortDir;
  });
}
