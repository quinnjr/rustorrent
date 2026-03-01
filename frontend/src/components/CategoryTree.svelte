<script lang="ts">
  import { createEventDispatcher } from "svelte";
  import {
    categoryTree,
    currentCategory,
    currentFilter,
    collapsedCategories,
    torrents,
    uncategorizedCount,
    UNCATEGORIZED,
  } from "../lib/stores";
  import type { CategoryTreeNode } from "../lib/types";

  const dispatch = createEventDispatcher<{
    showaddmodal: string;
  }>();

  function flattenTree(
    node: CategoryTreeNode,
    depth: number,
    collapsed: Set<string>,
  ): Array<{ node: CategoryTreeNode; depth: number }> {
    const result: Array<{ node: CategoryTreeNode; depth: number }> = [];
    const children = Object.values(node.children).sort((a, b) =>
      a.name.localeCompare(b.name, undefined, { sensitivity: "base" }),
    );
    for (const child of children) {
      result.push({ node: child, depth });
      if (!collapsed.has(child.fullPath)) {
        result.push(...flattenTree(child, depth + 1, collapsed));
      }
    }
    return result;
  }
</script>

<nav class="flex flex-col py-1">
  <!-- All Categories -->
  <button
    type="button"
    class="flex items-center gap-2 w-full text-left px-2 py-1.5 rounded-md text-xs transition group {($currentCategory === null &&
      $currentFilter === "all")
      ? "bg-blue-600/10 text-blue-400"
      : "text-gray-400 hover:bg-surface-700 hover:text-gray-200"}"
    onclick={() => {
      currentCategory.set(null);
      currentFilter.set("all");
    }}
  >
    <span class="flex-1 min-w-0 truncate">All Categories</span>
    <span class="text-[10px] text-gray-500 shrink-0">{$torrents.length}</span>
  </button>

  <!-- Uncategorized -->
  <button
    type="button"
    class="flex items-center gap-2 w-full text-left px-2 py-1.5 rounded-md text-xs transition {($currentCategory ===
      UNCATEGORIZED)
      ? "bg-blue-600/10 text-blue-400"
      : "text-gray-400 hover:bg-surface-700 hover:text-gray-200"}"
    onclick={() => {
      currentCategory.set(UNCATEGORIZED);
      currentFilter.set("all");
    }}
  >
    <span class="flex-1 min-w-0 truncate">Uncategorized</span>
    <span class="text-[10px] text-gray-500 shrink-0">{$uncategorizedCount}</span>
  </button>

  <!-- Tree nodes -->
  {#each flattenTree($categoryTree, 0, $collapsedCategories) as { node, depth }}
    {@const hasChildren = Object.keys(node.children).length > 0}
    {@const isCollapsed = $collapsedCategories.has(node.fullPath)}
    {@const isActive = $currentCategory === node.fullPath}
    <div
      class="group/cat flex items-center gap-1 w-full text-left rounded-md text-xs transition {isActive
        ? "bg-blue-600/10 text-blue-400"
        : "text-gray-400 hover:bg-surface-700 hover:text-gray-200"}"
      style="padding-left: {8 + depth * 12}px"
    >
      <button
        type="button"
        class="p-0.5 shrink-0 w-4 h-4 flex items-center justify-center text-[8px] text-gray-500 hover:text-gray-300 rounded"
        onclick={(e) => {
          e.stopPropagation();
          collapsedCategories.update((s) => {
            const next = new Set(s);
            if (next.has(node.fullPath)) next.delete(node.fullPath);
            else next.add(node.fullPath);
            return next;
          });
        }}
        disabled={!hasChildren}
        aria-label={isCollapsed ? "Expand" : "Collapse"}
      >
        {#if hasChildren}
          <i
            class="fa-solid {isCollapsed ? "fa-chevron-right" : "fa-chevron-down"}"
          ></i>
        {:else}
          <span class="w-2"></span>
        {/if}
      </button>
      <div
        role="button"
        tabindex="0"
        class="flex-1 min-w-0 flex items-center gap-2 py-1.5 pr-1 rounded cursor-pointer"
        onclick={() => {
          currentCategory.set(node.fullPath);
          currentFilter.set("all");
        }}
        onkeydown={(e) => {
          if (e.key === "Enter" || e.key === " ") {
            e.preventDefault();
            currentCategory.set(node.fullPath);
            currentFilter.set("all");
          }
        }}
      >
        <span class="truncate">{node.name}</span>
        <span class="text-[10px] text-gray-500 shrink-0">{node.totalCount}</span>
        <button
          type="button"
          class="opacity-0 group-hover/cat:opacity-100 p-0.5 shrink-0 text-[10px] text-gray-400 hover:text-blue-400 transition"
          onclick={(e) => {
            e.stopPropagation();
            dispatch("showaddmodal", node.fullPath);
          }}
          title="Add torrents to category"
          aria-label="Add to category"
        >
          <i class="fa-solid fa-upload"></i>
        </button>
      </div>
    </div>
  {/each}
</nav>
