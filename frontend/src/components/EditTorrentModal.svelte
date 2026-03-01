<script lang="ts">
  import { createEventDispatcher } from "svelte";
  import { selectedHash, torrents, categories } from "../lib/stores";
  import { api } from "../lib/api";
  import { fetchTorrents, fetchCategories } from "../lib/data";

  export let open = false;

  const dispatch = createEventDispatcher<{ close: void }>();

  let categorySelect = "";
  let newCategoryName = "";
  let savePath = "";
  let resultText = "";
  let resultSuccess = false;
  let resultError = false;
  let showResult = false;
  let submitting = false;

  const inputClass =
    "w-full bg-surface-700 border border-gray-600/40 rounded-md px-3 py-1.5 text-xs text-gray-200 placeholder-gray-600 focus:outline-none focus:border-blue-500/50 transition";

  $: selectedTorrent =
    $selectedHash && $torrents
      ? $torrents.find((t) => t.info_hash === $selectedHash)
      : null;

  $: showNewCategoryInput = categorySelect === "__new__";

  $: categoryOptions =
    selectedTorrent?.category &&
    !$categories.some((c) => c.name === selectedTorrent!.category)
      ? [
          ...$categories.map((c) => c.name),
          selectedTorrent!.category!,
        ]
      : $categories.map((c) => c.name);

  $: if (open && selectedTorrent) {
    categorySelect = selectedTorrent.category ?? "";
    newCategoryName = "";
    savePath = selectedTorrent.save_path ?? "";
    showResult = false;
  }

  function truncate(str: string, max = 60): string {
    if (str.length <= max) return str;
    return str.slice(0, max) + "…";
  }

  function handleClose() {
    dispatch("close");
  }

  async function handleSubmit(e: Event) {
    e.preventDefault();
    if (!selectedTorrent || submitting) return;

    const categoryVal =
      categorySelect === "__new__" ? newCategoryName.trim() : categorySelect;
    const categoryPayload = categoryVal === "" ? null : categoryVal;

    const categoryChanged =
      (categoryPayload ?? "") !== (selectedTorrent.category ?? "");
    const userEditedPath = savePath.trim() !== (selectedTorrent.save_path ?? "");
    // When the category changed but the user didn't manually edit the path,
    // send null so the server computes the correct category sub-directory.
    const savePathPayload =
      categoryChanged && !userEditedPath ? null : savePath.trim() || null;

    submitting = true;
    showResult = false;

    try {
      await api<{ message: string }>(
        `/api/torrents/${selectedTorrent.info_hash}/edit`,
        {
          method: "PUT",
          body: JSON.stringify({
            category: categoryPayload,
            save_path: savePathPayload,
          }),
        },
      );
      showResult = true;
      resultSuccess = true;
      resultError = false;
      resultText = "Saved successfully.";
      fetchTorrents();
      fetchCategories();
      setTimeout(() => {
        handleClose();
      }, 600);
    } catch (err) {
      showResult = true;
      resultSuccess = false;
      resultError = true;
      resultText = "Failed: " + (err as Error).message;
    } finally {
      submitting = false;
    }
  }
</script>

{#if open}
  <div
    class="fixed inset-0 z-50 flex items-center justify-center bg-black/60 backdrop-blur-sm"
    role="dialog"
    aria-modal="true"
    aria-labelledby="edit-modal-title"
  >
    <div
      class="bg-surface-800 border border-gray-700/50 rounded-xl shadow-2xl w-full max-w-md mx-4"
      onclick={(e) => e.stopPropagation()}
    >
      <!-- Header -->
      <div class="flex items-center justify-between px-5 py-3.5 border-b border-gray-700/50">
        <h2
          id="edit-modal-title"
          class="text-sm font-semibold flex items-center gap-2"
        >
          <i class="fa-solid fa-pen-to-square text-blue-400"></i>
          Edit Torrent
        </h2>
        <button
          type="button"
          class="text-gray-500 hover:text-gray-300 transition"
          onclick={handleClose}
          aria-label="Close"
        >
          <i class="fa-solid fa-xmark"></i>
        </button>
      </div>

      {#if selectedTorrent}
        <form onsubmit={handleSubmit} class="p-5 space-y-4">
          <div>
            <label class="block text-xs text-gray-400 mb-1">Name</label>
            <div
              class="text-xs text-gray-300 bg-surface-700/50 border border-gray-700/30 rounded-md px-3 py-2 truncate select-all"
              title={selectedTorrent.name}
            >
              {truncate(selectedTorrent.name)}
            </div>
          </div>

          <div>
            <label class="block text-xs text-gray-400 mb-1.5">Category</label>
            <select bind:value={categorySelect} class={inputClass}>
              <option value="">None</option>
              <option value="__new__">+ New category...</option>
              {#each categoryOptions as name}
                <option value={name}>{name}</option>
              {/each}
            </select>
            {#if showNewCategoryInput}
              <input
                type="text"
                bind:value={newCategoryName}
                placeholder="Enter new category name"
                class="{inputClass} mt-1.5"
              />
            {/if}
          </div>

          <div>
            <label class="block text-xs text-gray-400 mb-1.5">Save Path</label>
            <input
              type="text"
              bind:value={savePath}
              class={inputClass}
              placeholder="/downloads/complete"
            />
          </div>

          {#if showResult}
            <div
              class="rounded-md px-3 py-2 text-xs {resultSuccess
                ? 'bg-green-500/10 text-green-400'
                : 'bg-red-500/10 text-red-400'}"
            >
              {resultText}
            </div>
          {/if}

          <div class="flex justify-end gap-2 pt-2">
            <button
              type="button"
              class="px-4 py-1.5 text-xs text-gray-400 hover:text-gray-200 rounded-md border border-gray-600/50 hover:bg-surface-700 transition"
              onclick={handleClose}
            >
              Cancel
            </button>
            <button
              type="submit"
              class="px-4 py-1.5 text-xs text-white bg-blue-600 hover:bg-blue-500 rounded-md font-medium transition disabled:opacity-50"
              disabled={submitting}
            >
              <i class="fa-solid fa-floppy-disk mr-1.5"></i>
              {submitting ? "Saving..." : "Save Changes"}
            </button>
          </div>
        </form>
      {:else}
        <div class="p-5 text-xs text-gray-500">
          No torrent selected.
        </div>
        <div class="flex justify-end gap-2 px-5 pb-5">
          <button
            type="button"
            class="px-4 py-1.5 text-xs text-gray-400 hover:text-gray-200 rounded-md border border-gray-600/50 hover:bg-surface-700 transition"
            onclick={handleClose}
          >
            Close
          </button>
        </div>
      {/if}
    </div>
  </div>
{/if}
