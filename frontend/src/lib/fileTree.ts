import type { TorrentFileEntry, FilePriorityLevel } from "./types";

/** A node in the file/folder tree built from torrent file paths. */
export interface TreeNode {
  name: string;
  /** Full slash-joined path from the torrent root. Two file nodes MAY share
   *  this (a torrent can legitimately list the same path twice) — use `key`,
   *  not `path`, wherever a node needs a unique identity (e.g. Svelte's
   *  `{#each ... (key)}`). */
  path: string;
  isFile: boolean;
  /** Index into the flat `files[]` array; only set on file nodes. */
  fileIndex: number;
  /** Aggregate byte size (own size for files, subtree sum for folders). */
  size: number;
  children: TreeNode[];
  /** Globally unique node identity. Folders are unique by path; files also
   *  fold in their `fileIndex` so duplicate paths don't collapse into (and
   *  overwrite) a single node. */
  key: string;
}

function makeNode(name: string, path: string, isFile: boolean, key: string): TreeNode {
  return { name, path, isFile, fileIndex: -1, size: 0, children: [], key };
}

/**
 * Build a folder tree from a flat list of torrent files (pure).
 *
 * Paths are split on `/`; intermediate segments become folder nodes and the
 * final segment a file node carrying its original index. Folder sizes are the
 * sum of their descendants. Children are sorted folders-first, then by name.
 */
export function buildTree(files: TorrentFileEntry[]): TreeNode {
  const root = makeNode("", "", false, "d\0");
  // Path (+ file/folder flag) → node, so child lookup is O(1) instead of a
  // linear scan of each folder's children (which made a wide directory O(n²)).
  const index = new Map<string, TreeNode>();

  files.forEach((file, fileIndex) => {
    const parts = file.path.split("/").filter(Boolean);
    let node = root;
    let pathSoFar = "";
    parts.forEach((part, depth) => {
      pathSoFar = pathSoFar ? `${pathSoFar}/${part}` : part;
      const isFile = depth === parts.length - 1;
      // Folders with the same path are the same folder — dedupe on path
      // alone. Files are different: a torrent can list the same path twice
      // (a malformed or hand-crafted .torrent), and each entry is still a
      // distinct file with its own index/size, so fold `fileIndex` into the
      // key too rather than letting the second one silently overwrite the
      // first's `fileIndex`.
      const key = isFile ? `f\0${pathSoFar}\0${fileIndex}` : `d\0${pathSoFar}`;
      let child = index.get(key);
      if (!child) {
        child = makeNode(part, pathSoFar, isFile, key);
        node.children.push(child);
        index.set(key, child);
      }
      if (isFile) {
        child.fileIndex = fileIndex;
        child.size = file.size;
      }
      node = child;
    });
  });

  // Roll folder sizes up and sort children folders-first.
  function finalize(n: TreeNode): number {
    if (n.isFile) return n.size;
    let sum = 0;
    for (const child of n.children) sum += finalize(child);
    n.size = sum;
    n.children.sort((a, b) => {
      if (a.isFile !== b.isFile) return a.isFile ? 1 : -1;
      return a.name.localeCompare(b.name);
    });
    return sum;
  }
  finalize(root);

  return root;
}

/** Per-folder checkbox tri-state. */
export interface FolderState {
  checked: boolean;
  indeterminate: boolean;
}

/**
 * Compute every folder's checkbox state in a single bottom-up pass keyed by
 * path (pure). `checked` when any descendant file is kept (priority !== Skip);
 * `indeterminate` when some but not all are kept. O(nodes) — replaces
 * re-walking each folder's subtree per render.
 */
export function computeFolderStates(
  tree: TreeNode,
  priorities: FilePriorityLevel[],
): Map<string, FolderState> {
  const map = new Map<string, FolderState>();
  // Returns [kept, total] leaf counts for the subtree.
  const walk = (node: TreeNode): [number, number] => {
    if (node.isFile) return [priorities[node.fileIndex] !== "Skip" ? 1 : 0, 1];
    let kept = 0;
    let total = 0;
    for (const child of node.children) {
      const [k, t] = walk(child);
      kept += k;
      total += t;
    }
    map.set(node.path, { checked: kept > 0, indeterminate: kept > 0 && kept < total });
    return [kept, total];
  };
  walk(tree);
  return map;
}

/** Collect every file index at or beneath `node` (single shared accumulator). */
export function fileIndicesUnder(node: TreeNode): number[] {
  const out: number[] = [];
  const collect = (n: TreeNode): void => {
    if (n.isFile) out.push(n.fileIndex);
    else for (const child of n.children) collect(child);
  };
  collect(node);
  return out;
}
