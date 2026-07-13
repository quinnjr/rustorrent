<script lang="ts">
  import { onMount } from "svelte";
  import Header from "./components/Header.svelte";
  import CategoryTree from "./components/CategoryTree.svelte";
  import TorrentTable from "./components/TorrentTable.svelte";
  import DetailPanel from "./components/DetailPanel.svelte";
  import AddTorrentsPopup from "./components/AddTorrentsPopup.svelte";
  // The modals below are code-split: each is dynamically imported only when
  // first opened (see the `{#await import(...)}` blocks in the template), so
  // their JS — including the client-side torrent parser pulled in by
  // AddTorrentModal — stays out of the initial bundle.
  import {
    currentFilter,
    currentCategory,
    searchQuery,
    filterCounts,
    authEnabled,
    pendingEntries,
  } from "./lib/stores";
  import { fetchTorrents, fetchConfig, fetchCategories } from "./lib/data";
  import { connectEvents } from "./lib/sse";
  import { bulkAction } from "./lib/actions";
  import type { StatusFilter, TorrentEntry } from "./lib/types";

  let addModalOpen = false;
  let importModalOpen = false;
  let settingsModalOpen = false;
  let editModalOpen = false;
  let rssModalOpen = false;
  let addPresetCategory = "";

  let currentView: "dashboard" | "bulk-add" = "dashboard";
  let bulkAddEntries: TorrentEntry[] = [];

  function handleShowModal(e: CustomEvent<string>) {
    const modal = e.detail;
    if (modal === "addModal") addModalOpen = true;
    else if (modal === "importModal") importModalOpen = true;
    else if (modal === "settingsModal") settingsModalOpen = true;
    else if (modal === "editModal") editModalOpen = true;
    else if (modal === "rssModal") rssModalOpen = true;
  }

  function handleShowAddModal(e: CustomEvent<string>) {
    addPresetCategory = e.detail;
    addModalOpen = true;
  }

  function handleNavigate(e: CustomEvent<string>) {
    if (e.detail === "bulk-add") {
      bulkAddEntries = $pendingEntries;
      pendingEntries.set([]);
      currentView = "bulk-add";
    }
  }

  function handleBulkAddClose() {
    currentView = "dashboard";
    bulkAddEntries = [];
  }

  type FilterDef = { key: StatusFilter; label: string; icon: string; color: string; countKey: keyof typeof $filterCounts };
  const filters: FilterDef[] = [
    { key: "all", label: "All Torrents", icon: "fa-list", color: "", countKey: "all" },
    { key: "Downloading", label: "Downloading", icon: "fa-arrow-down", color: "text-blue-400", countKey: "Downloading" },
    { key: "Seeding", label: "Seeding", icon: "fa-arrow-up", color: "text-green-400", countKey: "Seeding" },
    { key: "Completed", label: "Completed", icon: "fa-circle-check", color: "text-green-400", countKey: "Completed" },
    { key: "Paused", label: "Paused", icon: "fa-pause", color: "text-amber-400", countKey: "Paused" },
    { key: "Queued", label: "Queued", icon: "fa-clock", color: "text-purple-400", countKey: "Queued" },
    { key: "Error", label: "Error", icon: "fa-triangle-exclamation", color: "text-red-400", countKey: "Error" },
  ];

  function setFilter(f: StatusFilter) {
    currentFilter.set(f);
    currentCategory.set(null);
  }

  onMount(() => {
    fetchTorrents();
    fetchConfig();
    fetchCategories();
    connectEvents();

    fetch("/api/auth/status")
      .then((r) => r.json())
      .then((data: { auth_enabled: boolean }) => {
        if (data.auth_enabled) authEnabled.set(true);
      })
      .catch(() => {});
  });
</script>

<div class="h-full flex flex-col">
  <Header on:showmodal={handleShowModal} />

  {#if currentView === "bulk-add"}
    <div class="flex-1 overflow-hidden">
      <AddTorrentsPopup entries={bulkAddEntries} onclose={handleBulkAddClose} />
    </div>
  {:else}
    <div class="flex flex-1 overflow-hidden">
      <!-- Sidebar -->
      <aside class="w-52 bg-surface-800 border-r border-gray-700/50 flex flex-col shrink-0 overflow-y-auto">
        <div class="p-3">
          <h3 class="text-[10px] font-semibold uppercase tracking-wider text-gray-500 mb-2">Status</h3>
          <nav class="space-y-0.5">
            {#each filters as f}
              <button
                type="button"
                class="flex items-center gap-2 px-2.5 py-1.5 text-xs rounded-md w-full text-left transition
                  {$currentFilter === f.key && $currentCategory === null
                    ? 'bg-blue-600/10 text-blue-400'
                    : 'text-gray-400 hover:bg-surface-700 hover:text-gray-200'}"
                on:click={() => setFilter(f.key)}
              >
                <i class="fa-solid {f.icon} w-4 text-center text-[10px] {f.color}"></i>
                <span class="flex-1">{f.label}</span>
                <span class="tabular-nums text-[10px] text-gray-600">{$filterCounts[f.countKey]}</span>
              </button>
            {/each}
          </nav>
        </div>
        <hr class="border-gray-700/50 mx-3" />
        <div class="p-3 flex-1">
          <h3 class="text-[10px] font-semibold uppercase tracking-wider text-gray-500 mb-2">
            <i class="fa-solid fa-tags mr-1"></i>Categories
          </h3>
          <CategoryTree on:showaddmodal={handleShowAddModal} />
        </div>
      </aside>

      <!-- Main Panel -->
      <main class="flex-1 flex flex-col overflow-hidden">
        <!-- Search Bar -->
        <div class="px-4 py-2 bg-surface-800/50 border-b border-gray-700/30 flex items-center gap-3 shrink-0">
          <div class="relative flex-1 max-w-md">
            <i class="fa-solid fa-magnifying-glass text-gray-500 absolute left-2.5 top-1/2 -translate-y-1/2 text-[10px]"></i>
            <input
              type="text"
              placeholder="Search torrents..."
              class="w-full bg-surface-700 border border-gray-600/40 rounded-md pl-8 pr-3 py-1.5 text-xs text-gray-200 placeholder-gray-500 focus:outline-none focus:border-blue-500/50 focus:ring-1 focus:ring-blue-500/20 transition"
              on:input={(e) => searchQuery.set(e.currentTarget.value.toLowerCase())}
            />
          </div>
          <div class="flex items-center gap-1 ml-auto">
            <button
              type="button"
              title="Start All"
              class="p-1.5 text-gray-500 hover:text-green-400 rounded transition"
              on:click={() => bulkAction("start")}
            >
              <i class="fa-solid fa-play text-xs"></i>
            </button>
            <button
              type="button"
              title="Pause All"
              class="p-1.5 text-gray-500 hover:text-amber-400 rounded transition"
              on:click={() => bulkAction("pause")}
            >
              <i class="fa-solid fa-pause text-xs"></i>
            </button>
          </div>
        </div>

        <div class="flex-1 overflow-y-auto">
          <TorrentTable />
        </div>

        <DetailPanel on:showmodal={handleShowModal} />
      </main>
    </div>
  {/if}
</div>

{#if addModalOpen}
  {#await import("./components/AddTorrentModal.svelte") then M}
    {@const AddTorrentModal = M.default}
    <AddTorrentModal bind:open={addModalOpen} presetCategory={addPresetCategory} on:close={() => { addModalOpen = false; addPresetCategory = ""; }} on:navigate={handleNavigate} />
  {/await}
{/if}
{#if importModalOpen}
  {#await import("./components/ImportModal.svelte") then M}
    {@const ImportModal = M.default}
    <ImportModal bind:open={importModalOpen} on:close={() => (importModalOpen = false)} />
  {/await}
{/if}
{#if settingsModalOpen}
  {#await import("./components/SettingsModal.svelte") then M}
    {@const SettingsModal = M.default}
    <SettingsModal bind:open={settingsModalOpen} on:close={() => (settingsModalOpen = false)} />
  {/await}
{/if}
{#if editModalOpen}
  {#await import("./components/EditTorrentModal.svelte") then M}
    {@const EditTorrentModal = M.default}
    <EditTorrentModal bind:open={editModalOpen} on:close={() => (editModalOpen = false)} />
  {/await}
{/if}
{#if rssModalOpen}
  {#await import("./components/RssModal.svelte") then M}
    {@const RssModal = M.default}
    <RssModal bind:open={rssModalOpen} on:close={() => (rssModalOpen = false)} />
  {/await}
{/if}
