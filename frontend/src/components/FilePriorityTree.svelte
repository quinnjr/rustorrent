<script lang="ts">
  import { formatSize } from "../lib/utils";
  import {
    buildTree,
    computeFolderStates,
    fileIndicesUnder,
    type TreeNode,
  } from "../lib/fileTree";
  import type { TorrentFileEntry, FilePriorityLevel } from "../lib/types";

  interface Props {
    files: TorrentFileEntry[];
    priorities: FilePriorityLevel[];
    /** Called with the full next `priorities` array on any change. Plain
     *  (non-bindable) prop by design: the caller (an add-dialog store entry)
     *  owns the array and must route every change through its own
     *  store-level patch, or the store never notices the mutation. */
    onchange: (priorities: FilePriorityLevel[]) => void;
  }
  let { files, priorities, onchange }: Props = $props();

  const PRIORITY_OPTIONS: FilePriorityLevel[] = ["Skip", "Normal", "High", "Maximum"];

  const tree = $derived(buildTree(files));
  let collapsed = $state<Set<string>>(new Set());

  interface Row {
    node: TreeNode;
    depth: number;
  }
  const rows = $derived.by<Row[]>(() => {
    const out: Row[] = [];
    const walk = (node: TreeNode, depth: number) => {
      for (const child of node.children) {
        out.push({ node: child, depth });
        if (!child.isFile && !collapsed.has(child.path)) walk(child, depth + 1);
      }
    };
    walk(tree, 0);
    return out;
  });

  // Aggregate every folder's checkbox state once per tree/priorities change
  // (pure helper in fileTree.ts), rather than re-walking each folder's subtree
  // on every render.
  const folderState = $derived(computeFolderStates(tree, priorities));

  const selectedSize = $derived(
    files.reduce((sum, f, i) => (priorities[i] !== "Skip" ? sum + f.size : sum), 0),
  );
  const totalSize = $derived(files.reduce((sum, f) => sum + f.size, 0));
  const selectedCount = $derived(priorities.filter((p) => p !== "Skip").length);

  function toggleCollapse(path: string) {
    const next = new Set(collapsed);
    if (next.has(path)) next.delete(path);
    else next.add(path);
    collapsed = next;
  }

  function setFilePriority(fileIndex: number, priority: FilePriorityLevel) {
    const next = [...priorities];
    next[fileIndex] = priority;
    onchange(next);
  }

  function toggleFile(fileIndex: number) {
    setFilePriority(fileIndex, priorities[fileIndex] === "Skip" ? "Normal" : "Skip");
  }

  /** Apply a priority to every file under a folder. */
  function setFolderPriority(node: TreeNode, priority: FilePriorityLevel) {
    const next = [...priorities];
    for (const idx of fileIndicesUnder(node)) next[idx] = priority;
    onchange(next);
  }

  function toggleFolder(node: TreeNode) {
    const checked = folderState.get(node.path)?.checked ?? false;
    setFolderPriority(node, checked ? "Skip" : "Normal");
  }

  function setAll(priority: FilePriorityLevel) {
    onchange(files.map(() => priority));
  }

  const selectClass =
    "bg-surface-700 border border-gray-600/40 rounded px-1.5 py-0.5 text-[10px] text-gray-200 focus:outline-none focus:border-blue-500/50 transition";
</script>

<div class="flex flex-col border border-gray-700/50 rounded-md overflow-hidden">
  <div class="flex items-center justify-between px-2 py-1 bg-surface-900/40 border-b border-gray-700/50 text-[10px] text-gray-400">
    <span>{files.length} file{files.length !== 1 ? "s" : ""}</span>
    <div class="flex items-center gap-2">
      <button type="button" class="hover:text-gray-200 transition" onclick={() => setAll("Normal")}>Select all</button>
      <span class="text-gray-700">|</span>
      <button type="button" class="hover:text-gray-200 transition" onclick={() => setAll("Skip")}>Select none</button>
    </div>
  </div>

  <div class="max-h-56 overflow-auto text-xs">
    {#each rows as row (row.node.key)}
      {@const node = row.node}
      <div
        class="flex items-center gap-1.5 px-2 py-0.5 hover:bg-surface-700/30"
        style="padding-left: {row.depth * 14 + 8}px"
      >
        {#if node.isFile}
          <span class="w-3 shrink-0"></span>
          <input
            type="checkbox"
            class="accent-blue-500 w-3 h-3 shrink-0"
            checked={priorities[node.fileIndex] !== "Skip"}
            onchange={() => toggleFile(node.fileIndex)}
          />
          <i class="fa-solid fa-file text-gray-600 text-[10px] shrink-0"></i>
          <span
            class="flex-1 truncate {priorities[node.fileIndex] === 'Skip' ? 'text-gray-600 line-through' : 'text-gray-300'}"
            title={node.name}
          >
            {node.name}
          </span>
          <span class="text-gray-500 tabular-nums whitespace-nowrap">{formatSize(node.size)}</span>
          <select
            class={selectClass}
            value={priorities[node.fileIndex]}
            onchange={(e) => setFilePriority(node.fileIndex, e.currentTarget.value as FilePriorityLevel)}
          >
            {#each PRIORITY_OPTIONS as opt}
              <option value={opt}>{opt}</option>
            {/each}
          </select>
        {:else}
          {@const fs = folderState.get(node.path)}
          <button
            type="button"
            class="w-3 shrink-0 text-gray-500 hover:text-gray-300 transition text-center"
            title={collapsed.has(node.path) ? "Expand" : "Collapse"}
            onclick={() => toggleCollapse(node.path)}
          >
            <i class="fa-solid fa-chevron-{collapsed.has(node.path) ? 'right' : 'down'} text-[9px]"></i>
          </button>
          <input
            type="checkbox"
            class="accent-blue-500 w-3 h-3 shrink-0"
            checked={fs?.checked ?? false}
            indeterminate={fs?.indeterminate ?? false}
            onchange={() => toggleFolder(node)}
          />
          <i class="fa-solid fa-folder text-amber-400/60 text-[10px] shrink-0"></i>
          <span class="flex-1 truncate text-gray-300" title={node.name}>{node.name}</span>
          <span class="text-gray-500 tabular-nums whitespace-nowrap">{formatSize(node.size)}</span>
          <select
            class={selectClass}
            value=""
            onchange={(e) => {
              const v = e.currentTarget.value;
              if (v) setFolderPriority(node, v as FilePriorityLevel);
              e.currentTarget.value = "";
            }}
          >
            <option value="">Set…</option>
            {#each PRIORITY_OPTIONS as opt}
              <option value={opt}>{opt}</option>
            {/each}
          </select>
        {/if}
      </div>
    {/each}
  </div>

  <div class="px-2 py-1 bg-surface-900/40 border-t border-gray-700/50 text-[10px] text-gray-500 flex justify-between">
    <span>{selectedCount} of {files.length} selected</span>
    <span class="tabular-nums">{formatSize(selectedSize)} / {formatSize(totalSize)}</span>
  </div>
</div>
