<script lang="ts">
  import TorrentAddDialog from "./TorrentAddDialog.svelte";
  import {
    addDialogs,
    applyToAll,
    submitAll,
    removeDialog,
  } from "../lib/addDialogs";
  import type { AddSettings } from "../lib/types";

  const count = $derived($addDialogs.length);
  const frontMost = $derived(
    $addDialogs.reduce(
      (top, d) => (top === null || d.z > top.z ? d : top),
      null as (typeof $addDialogs)[number] | null,
    ),
  );

  let submittingAll = $state(false);

  async function addAll() {
    if (submittingAll) return;
    submittingAll = true;
    await submitAll();
    submittingAll = false;
  }

  function cancelAll() {
    addDialogs.set([]);
  }

  /** Copy the front dialog's shared settings (not its rename) onto every dialog. */
  function applyFrontToAll() {
    if (!frontMost) return;
    const { rename: _rename, ...shared } = frontMost.settings;
    applyToAll(shared as Partial<AddSettings>);
  }

  function onKeydown(e: KeyboardEvent) {
    if (e.key !== "Escape" || !frontMost) return;
    // Don't close the dialog when Escape is meant for an in-field editor
    // (e.g. cancelling the inline new-category input) — let the field handle it.
    const t = e.target as HTMLElement | null;
    if (t && (t.tagName === "INPUT" || t.tagName === "TEXTAREA" || t.tagName === "SELECT")) {
      return;
    }
    e.preventDefault();
    removeDialog(frontMost.id);
  }
</script>

<svelte:window on:keydown={onKeydown} />

{#each $addDialogs as dialog, i (dialog.id)}
  <TorrentAddDialog bind:dialog={$addDialogs[i]} />
{/each}

{#if count > 1}
  <div
    class="fixed bottom-4 left-1/2 -translate-x-1/2 z-[9999] flex items-center gap-2 bg-surface-900/95 border border-gray-700/60 rounded-full shadow-2xl px-3 py-1.5"
  >
    <span class="text-[11px] text-gray-400 pl-1">{count} torrents</span>
    <button
      type="button"
      class="px-2.5 py-1 text-[11px] text-gray-300 hover:text-gray-100 rounded-full hover:bg-surface-700 transition"
      title="Copy the front dialog's save path, category, layout, and toggles to all"
      onclick={applyFrontToAll}
    >
      <i class="fa-solid fa-clone mr-1"></i> Apply to all
    </button>
    <button
      type="button"
      class="px-2.5 py-1 text-[11px] text-gray-400 hover:text-gray-200 rounded-full hover:bg-surface-700 transition"
      onclick={cancelAll}
    >
      Cancel all
    </button>
    <button
      type="button"
      class="px-3 py-1 text-[11px] text-white bg-blue-600 hover:bg-blue-500 rounded-full font-medium transition disabled:opacity-50"
      disabled={submittingAll}
      onclick={addAll}
    >
      {#if submittingAll}
        <i class="fa-solid fa-spinner animate-spin mr-1"></i> Adding…
      {:else}
        <i class="fa-solid fa-plus mr-1"></i> Add all
      {/if}
    </button>
  </div>
{/if}
