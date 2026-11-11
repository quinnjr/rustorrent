<script lang="ts">
  import { onDestroy, untrack } from "svelte";
  import { categories } from "../lib/stores";
  import { createCategory as createCategoryApi } from "../lib/data";
  import {
    submitDialog,
    removeDialog,
    bringToFront,
    resolveSavePath,
    patchDialog,
    patchDialogSettings,
  } from "../lib/addDialogs";
  import { formatSize } from "../lib/utils";
  import FilePriorityTree from "./FilePriorityTree.svelte";
  import type { AddDialogState, AddSettings, ContentLayout, FilePriorityLevel } from "../lib/types";

  // `dialog` is a snapshot from the `addDialogs` store, not a bindable prop:
  // every edit below goes through `patchDialog`/`patchDialogSettings` so the
  // store (a plain object, not `$state`) actually sees a new object/array and
  // re-renders. Mutating nested fields on a bound `dialog` in place (the
  // previous approach) never invalidated the store.
  interface Props {
    dialog: AddDialogState;
  }
  let { dialog }: Props = $props();

  const cats = $derived($categories);
  const isMagnet = $derived(dialog.source.kind === "magnet");
  const hasTree = $derived(
    !!dialog.source.files && dialog.source.files.length > 1,
  );

  const LAYOUTS: { value: ContentLayout; label: string }[] = [
    { value: "Original", label: "Original" },
    { value: "Subfolder", label: "Create subfolder" },
    { value: "NoSubfolder", label: "Don't create subfolder" },
  ];

  let creatingCategory = $state(false);
  let newCatName = $state("");
  let newCatError = $state("");

  const inputClass =
    "w-full bg-surface-700 border border-gray-600/40 rounded px-2 py-1 text-xs text-gray-200 placeholder-gray-600 focus:outline-none focus:border-blue-500/50 transition";
  const selectClass =
    "w-full bg-surface-700 border border-gray-600/40 rounded px-2 py-1 text-xs text-gray-200 focus:outline-none focus:border-blue-500/50 transition";

  // Tracks the last machine-resolved save path so a category change only
  // re-prefills a path the user hasn't hand-edited. Deliberately a one-time
  // snapshot of the initial value (not a derived/effect) — `untrack` marks
  // that intentional.
  let lastResolved = untrack(() => dialog.settings.savePath);

  // On category change, re-prefill the save path only when it is still a
  // resolved value (empty or equal to the last resolution) — never clobber a
  // path the user typed.
  function onCategoryChange(category: string) {
    const resolved = resolveSavePath(category);
    const patch: Partial<AddSettings> = { category };
    if (!dialog.settings.savePath || dialog.settings.savePath === lastResolved) {
      patch.savePath = resolved;
    }
    lastResolved = resolved;
    patchDialogSettings(dialog.id, patch);
  }

  async function createCategory() {
    const trimmed = newCatName.trim();
    if (!trimmed) return;
    newCatError = "";
    try {
      await createCategoryApi(trimmed);
      onCategoryChange(trimmed);
      creatingCategory = false;
      newCatName = "";
    } catch (e) {
      newCatError = e instanceof Error ? e.message : String(e);
    }
  }

  function cancel() {
    removeDialog(dialog.id);
  }

  function add() {
    submitDialog(dialog);
  }

  // ── Drag ───────────────────────────────────────────────────────
  let dragging = false;
  let dragDX = 0;
  let dragDY = 0;

  function onTitlePointerDown(e: PointerEvent) {
    if ((e.target as HTMLElement).closest("button")) return;
    dragging = true;
    dragDX = e.clientX - dialog.pos.x;
    dragDY = e.clientY - dialog.pos.y;
    bringToFront(dialog.id);
    window.addEventListener("pointermove", onPointerMove);
    window.addEventListener("pointerup", onPointerUp);
  }
  function onPointerMove(e: PointerEvent) {
    if (!dragging) return;
    patchDialog(dialog.id, {
      pos: {
        x: Math.max(0, e.clientX - dragDX),
        y: Math.max(0, e.clientY - dragDY),
      },
    });
  }
  function onPointerUp() {
    dragging = false;
    window.removeEventListener("pointermove", onPointerMove);
    window.removeEventListener("pointerup", onPointerUp);
  }

  // If the dialog is closed mid-drag (Escape / Cancel all), pointerup never
  // fires — remove the window listeners on teardown so they don't leak and
  // pin this dialog (and its torrent File) for the page lifetime.
  onDestroy(() => {
    window.removeEventListener("pointermove", onPointerMove);
    window.removeEventListener("pointerup", onPointerUp);
  });
</script>

<div
  class="fixed w-[26rem] max-w-[95vw] bg-surface-800 border border-gray-700/60 rounded-xl shadow-2xl flex flex-col"
  style="left: {dialog.pos.x}px; top: {dialog.pos.y}px; z-index: {dialog.z};"
  role="dialog"
  aria-label="Add torrent: {dialog.source.name}"
  tabindex="-1"
  onpointerdown={() => bringToFront(dialog.id)}
>
  <div
    class="flex items-center justify-between px-3 py-2 border-b border-gray-700/50 cursor-move select-none"
    onpointerdown={onTitlePointerDown}
  >
    <h3 class="text-xs font-medium text-gray-100 flex items-center gap-2 min-w-0">
      {#if isMagnet}
        <i class="fa-solid fa-magnet text-purple-400/80 shrink-0"></i>
      {:else if dialog.source.kind === "directory"}
        <i class="fa-solid fa-folder text-amber-400/80 shrink-0"></i>
      {:else}
        <i class="fa-solid fa-file text-blue-400/80 shrink-0"></i>
      {/if}
      <span class="truncate" title={dialog.source.name}>{dialog.source.name}</span>
    </h3>
    <button
      type="button"
      class="text-gray-500 hover:text-gray-200 p-1 rounded transition shrink-0"
      onclick={cancel}
      aria-label="Cancel"
    >
      <i class="fa-solid fa-xmark text-xs"></i>
    </button>
  </div>

  <div class="p-3 space-y-3 max-h-[70vh] overflow-y-auto">
    <div>
      <label class="block text-[10px] text-gray-400 mb-1">Rename</label>
      <input
        type="text"
        class={inputClass}
        placeholder={dialog.source.name}
        value={dialog.settings.rename}
        oninput={(e) => patchDialogSettings(dialog.id, { rename: e.currentTarget.value })}
      />
    </div>

    <div>
      <label class="block text-[10px] text-gray-400 mb-1">Save Path</label>
      <input
        type="text"
        class={inputClass}
        placeholder="Default"
        value={dialog.settings.savePath}
        oninput={(e) => patchDialogSettings(dialog.id, { savePath: e.currentTarget.value })}
      />
    </div>

    <div>
      <label class="block text-[10px] text-gray-400 mb-1"
        >Tags <span class="text-gray-600">(comma-separated)</span></label
      >
      <input
        type="text"
        class={inputClass}
        placeholder="movies, 1080p"
        value={dialog.settings.tags}
        oninput={(e) => patchDialogSettings(dialog.id, { tags: e.currentTarget.value })}
      />
    </div>

    <div>
      <label class="block text-[10px] text-gray-400 mb-1">Category</label>
      {#if creatingCategory}
        <div class="flex items-center gap-1">
          <input
            type="text"
            class={inputClass}
            placeholder="New category name"
            bind:value={newCatName}
            onkeydown={(e) => {
              if (e.key === "Enter") createCategory();
              if (e.key === "Escape") { e.stopPropagation(); creatingCategory = false; newCatName = ""; newCatError = ""; }
            }}
          />
          <button
            type="button"
            class="text-green-400 hover:text-green-300 px-1 disabled:opacity-40"
            title="Confirm"
            disabled={!newCatName.trim()}
            onclick={createCategory}
          >
            <i class="fa-solid fa-check text-xs"></i>
          </button>
          <button
            type="button"
            class="text-gray-500 hover:text-gray-300 px-1"
            title="Cancel"
            onclick={() => { creatingCategory = false; newCatName = ""; newCatError = ""; }}
          >
            <i class="fa-solid fa-xmark text-xs"></i>
          </button>
        </div>
        {#if newCatError}
          <span class="text-[10px] text-red-400">{newCatError}</span>
        {/if}
      {:else}
        <div class="flex items-center gap-1">
          <select
            class="{selectClass} flex-1"
            value={dialog.settings.category}
            onchange={(e) => onCategoryChange(e.currentTarget.value)}
          >
            <option value="">None</option>
            {#each cats as cat}
              <option value={cat.name}>{cat.name}</option>
            {/each}
          </select>
          <button
            type="button"
            class="text-gray-500 hover:text-blue-400 px-1 shrink-0"
            title="Create new category"
            onclick={() => { creatingCategory = true; newCatName = ""; newCatError = ""; }}
          >
            <i class="fa-solid fa-plus text-xs"></i>
          </button>
        </div>
      {/if}
    </div>

    <div>
      <label class="block text-[10px] text-gray-400 mb-1">Content Layout</label>
      <select
        class={selectClass}
        value={dialog.settings.contentLayout}
        onchange={(e) =>
          patchDialogSettings(dialog.id, {
            contentLayout: e.currentTarget.value as ContentLayout,
          })}
      >
        {#each LAYOUTS as l}
          <option value={l.value}>{l.label}</option>
        {/each}
      </select>
    </div>

    <div class="grid grid-cols-2 gap-x-3 gap-y-1.5">
      <label class="flex items-center gap-2 text-[11px] text-gray-300 cursor-pointer">
        <input
          type="checkbox"
          class="accent-blue-500 w-3 h-3"
          checked={dialog.settings.startPaused}
          onchange={(e) => patchDialogSettings(dialog.id, { startPaused: e.currentTarget.checked })}
        />
        Start paused
      </label>
      <label class="flex items-center gap-2 text-[11px] text-gray-300 cursor-pointer">
        <input
          type="checkbox"
          class="accent-blue-500 w-3 h-3"
          checked={dialog.settings.skipHashCheck}
          onchange={(e) => patchDialogSettings(dialog.id, { skipHashCheck: e.currentTarget.checked })}
        />
        Skip hash check
      </label>
      <label class="flex items-center gap-2 text-[11px] text-gray-300 cursor-pointer">
        <input
          type="checkbox"
          class="accent-blue-500 w-3 h-3"
          checked={dialog.settings.sequential}
          onchange={(e) => patchDialogSettings(dialog.id, { sequential: e.currentTarget.checked })}
        />
        Sequential download
      </label>
      <label class="flex items-center gap-2 text-[11px] text-gray-300 cursor-pointer">
        <input
          type="checkbox"
          class="accent-blue-500 w-3 h-3"
          checked={dialog.settings.firstLastFirst}
          onchange={(e) => patchDialogSettings(dialog.id, { firstLastFirst: e.currentTarget.checked })}
        />
        First &amp; last pieces first
      </label>
    </div>

    {#if isMagnet}
      <p class="text-[10px] text-gray-500 bg-surface-900/40 border border-gray-700/40 rounded px-2 py-1.5">
        <i class="fa-solid fa-circle-info mr-1"></i>
        File selection becomes available once metadata is fetched from peers.
      </p>
    {:else if hasTree && dialog.source.files}
      <div>
        <label class="block text-[10px] text-gray-400 mb-1">Files</label>
        <FilePriorityTree
          files={dialog.source.files}
          priorities={dialog.priorities}
          onchange={(next: FilePriorityLevel[]) => patchDialog(dialog.id, { priorities: next })}
        />
      </div>
    {:else if dialog.source.totalSize}
      <p class="text-[10px] text-gray-500">
        Total size: {formatSize(dialog.source.totalSize)}
      </p>
    {/if}

    {#if dialog.error}
      <div class="rounded px-2 py-1.5 text-[11px] bg-red-500/10 text-red-400">{dialog.error}</div>
    {/if}
  </div>

  <div class="flex justify-end gap-2 px-3 py-2 border-t border-gray-700/50">
    <button
      type="button"
      class="px-3 py-1 text-xs text-gray-400 hover:text-gray-200 rounded-md border border-gray-600/50 hover:bg-surface-700 transition"
      onclick={cancel}
    >
      Cancel
    </button>
    <button
      type="button"
      class="px-3 py-1 text-xs text-white bg-blue-600 hover:bg-blue-500 rounded-md font-medium transition disabled:opacity-50 disabled:cursor-not-allowed"
      disabled={dialog.submitting}
      onclick={add}
    >
      {#if dialog.submitting}
        <i class="fa-solid fa-spinner animate-spin mr-1"></i> Adding…
      {:else}
        <i class="fa-solid fa-plus mr-1"></i> Add
      {/if}
    </button>
  </div>
</div>
