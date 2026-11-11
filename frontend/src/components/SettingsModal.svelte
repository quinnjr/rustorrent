<script lang="ts">
  import { createEventDispatcher } from "svelte";
  import { config, categories } from "../lib/stores";
  import { api } from "../lib/api";
  import { fetchCategories, fetchConfig } from "../lib/data";
  import { bytesPerSecToMbps, mbpsToBytesPerSec } from "../lib/utils";
  import type { AppConfig, CategoryEntry, SmtpConfig, SmtpSecurity } from "../lib/types";

  export let open = false;

  const dispatch = createEventDispatcher<{ close: void }>();

  let bindAddress = "";
  let webPort = 8080;
  let defaultSavePath = "";
  let incompletePath = "";
  let maxDownloads = 100;
  let maxPeersPerTorrent = 50;
  let downloadLimit = 0;
  let uploadLimit = 0;
  let autoStart = true;
  let enableDht = true;
  let enablePex = true;
  let seedRatioLimit = 0;
  let showAddDialog = true;
  let rememberLastSavePath = true;

  // SMTP email notifications
  let smtpEnabled = false;
  let smtpHost = "";
  let smtpPort = 587;
  let smtpSecurity: SmtpSecurity = "starttls";
  let smtpUsername = "";
  let smtpPassword = "";
  let smtpFrom = "";
  let smtpTo = "";
  let smtpNotifyOnComplete = true;
  let smtpTesting = false;
  let smtpTestMsg = "";
  let smtpTestOk = false;

  function buildSmtp(): SmtpConfig {
    return {
      enabled: smtpEnabled,
      host: smtpHost.trim(),
      port: Number(smtpPort) || 587,
      security: smtpSecurity,
      username: smtpUsername.trim(),
      password: smtpPassword,
      from: smtpFrom.trim(),
      to: smtpTo
        .split(/[,;\n]/)
        .map((t) => t.trim())
        .filter((t) => t.length > 0),
      notify_on_complete: smtpNotifyOnComplete,
      timeout_secs: $config?.smtp?.timeout_secs ?? 15,
    };
  }

  async function sendTestEmail() {
    smtpTesting = true;
    smtpTestMsg = "";
    try {
      const r = await api<{ message: string }>("/api/smtp/test", {
        method: "POST",
        body: JSON.stringify(buildSmtp()),
      });
      smtpTestOk = true;
      smtpTestMsg = r.message;
    } catch (e) {
      smtpTestOk = false;
      smtpTestMsg = e instanceof Error ? e.message : String(e);
    } finally {
      smtpTesting = false;
    }
  }

  // Per-category default-save-path edits, keyed by category name.
  let catPaths: Record<string, string> = {};
  let catSaving: string | null = null;
  let catError = "";

  $: cats = $categories as CategoryEntry[];

  function initCatPaths(list: CategoryEntry[]) {
    const next: Record<string, string> = {};
    for (const c of list) next[c.name] = c.default_save_path ?? "";
    catPaths = next;
  }

  // Add an edit-buffer row for any category that doesn't have one yet, without
  // touching rows already seeded (which may hold in-progress edits). Without
  // this, a category that appears *after* the initial seed (e.g. created from
  // an add-torrent dialog while Settings is open) has no entry in `catPaths`;
  // clicking its never-touched "Save" button would then send
  // `undefined?.trim() || null` and blow away that category's real
  // default_save_path with null.
  function seedMissingCatPaths(list: CategoryEntry[]) {
    let changed = false;
    const next = { ...catPaths };
    for (const c of list) {
      if (!(c.name in next)) {
        next[c.name] = c.default_save_path ?? "";
        changed = true;
      }
    }
    if (changed) catPaths = next;
  }

  // Seed the edit buffer only when the modal opens — NOT on every $categories
  // change, or an SSE-driven category refresh would clobber in-progress edits.
  // (New categories that show up later are still picked up via
  // seedMissingCatPaths, which never touches existing rows.)
  let catPathsSeeded = false;
  $: if (open && !catPathsSeeded) {
    initCatPaths($categories);
    catPathsSeeded = true;
  } else if (!open) {
    catPathsSeeded = false;
  } else {
    seedMissingCatPaths($categories);
  }

  async function saveCategoryPath(name: string) {
    catSaving = name;
    catError = "";
    try {
      // Fall back to the category's current value rather than sending a bare
      // `null` if this row was somehow never seeded.
      const current = cats.find((c) => c.name === name)?.default_save_path ?? "";
      const value = (catPaths[name] ?? current).trim();
      await api(`/api/categories/${encodeURIComponent(name)}`, {
        method: "PUT",
        body: JSON.stringify({ default_save_path: value || null }),
      });
      await fetchCategories();
    } catch (e) {
      catError = `${name}: ${e instanceof Error ? e.message : String(e)}`;
    } finally {
      catSaving = null;
    }
  }

  let saving = false;

  // ── Save-path reconcile sweep ──────────────────────────────────
  type ReconcileAction = {
    info_hash: string;
    name: string;
    category: string | null;
    current: string;
    expected: string;
    status:
      | "already_correct"
      | "moved"
      | "would_move"
      | "metadata_corrected"
      | "would_correct_metadata"
      | "missing"
      | "error";
    error: string | null;
  };
  type ReconcileReport = {
    dry_run: boolean;
    total_completed: number;
    already_correct: number;
    moved: number;
    would_move: number;
    metadata_corrected: number;
    would_correct_metadata: number;
    missing: number;
    errors: number;
    actions: ReconcileAction[];
  };

  let reconcileReport: ReconcileReport | null = null;
  let reconcileError = "";
  let reconcileBusy = false;

  async function runReconcile(dryRun: boolean) {
    reconcileBusy = true;
    reconcileError = "";
    try {
      reconcileReport = await api<ReconcileReport>(
        `/api/admin/reconcile-save-paths?dry_run=${dryRun}`,
        { method: "POST" },
      );
    } catch (e) {
      reconcileError = e instanceof Error ? e.message : String(e);
    } finally {
      reconcileBusy = false;
    }
  }

  function reconcilePending(r: ReconcileReport): number {
    return r.would_move + r.would_correct_metadata;
  }

  const legendClass =
    "text-[10px] font-semibold uppercase tracking-wider text-gray-500 mb-3";
  const inputClass =
    "w-full bg-surface-700 border border-gray-600/40 rounded-md px-3 py-1.5 text-xs text-gray-200 focus:outline-none focus:border-blue-500/50 transition";
  const checkboxClass =
    "rounded border-gray-600 bg-surface-700 text-blue-600 focus:ring-blue-500/20";

  // Re-fetch config when the modal opens: other parts of the app (e.g. an
  // add-torrent dialog creating a category, or an RSS feed edit) can update
  // the backend config while this modal is closed, and the in-memory
  // `$config` store snapshot from page load would otherwise be stale the
  // moment this modal reads from it below.
  let configFetchedForOpen = false;
  $: if (open && !configFetchedForOpen) {
    configFetchedForOpen = true;
    fetchConfig();
  } else if (!open) {
    configFetchedForOpen = false;
  }

  $: if (open && $config) {
    bindAddress = $config.bind_address;
    webPort = $config.web_port;
    defaultSavePath =
      typeof $config.default_save_path === "string"
        ? $config.default_save_path
        : String($config.default_save_path ?? "");
    incompletePath = $config.incomplete_path ?? "";
    maxDownloads = $config.download?.max_downloads ?? 100;
    maxPeersPerTorrent = $config.download?.max_peers_per_torrent ?? 50;
    downloadLimit = bytesPerSecToMbps($config.download?.download_limit ?? 0);
    uploadLimit = bytesPerSecToMbps($config.download?.upload_limit ?? 0);
    autoStart = $config.auto_start ?? true;
    enableDht = $config.download?.enable_dht ?? true;
    enablePex = $config.download?.enable_pex ?? true;
    seedRatioLimit = $config.download?.seed_ratio_limit ?? 0;
    showAddDialog = $config.show_add_dialog ?? true;
    rememberLastSavePath = $config.remember_last_save_path ?? true;
    const smtp = $config.smtp;
    smtpEnabled = smtp?.enabled ?? false;
    smtpHost = smtp?.host ?? "";
    smtpPort = smtp?.port ?? 587;
    smtpSecurity = smtp?.security ?? "starttls";
    smtpUsername = smtp?.username ?? "";
    smtpPassword = smtp?.password ?? "";
    smtpFrom = smtp?.from ?? "";
    smtpTo = (smtp?.to ?? []).join(", ");
    smtpNotifyOnComplete = smtp?.notify_on_complete ?? true;
    smtpTestMsg = "";
  }

  function handleClose() {
    dispatch("close");
  }

  /**
   * Apply this modal's edited fields onto `base` and return the result. `base`
   * should always be a config just fetched from the server — never `$config`
   * captured earlier — so fields this modal never shows (categories, RSS,
   * anything another part of the app changed since) round-trip untouched
   * instead of being silently reverted to a stale snapshot.
   */
  function applyEdits(base: AppConfig): AppConfig {
    const updated: AppConfig = JSON.parse(JSON.stringify(base));
    updated.bind_address = bindAddress;
    updated.web_port = Number(webPort) || 8080;
    updated.default_save_path = defaultSavePath;
    updated.incomplete_path = incompletePath.trim() || null;
    updated.auto_start = autoStart;
    updated.show_add_dialog = showAddDialog;
    updated.remember_last_save_path = rememberLastSavePath;
    updated.smtp = buildSmtp();
    if (updated.download) {
      updated.download.max_downloads = Number(maxDownloads) || 0;
      updated.download.max_peers_per_torrent =
        Number(maxPeersPerTorrent) || 0;
      updated.download.download_limit = mbpsToBytesPerSec(Number(downloadLimit) || 0);
      updated.download.upload_limit = mbpsToBytesPerSec(Number(uploadLimit) || 0);
      updated.download.enable_dht = enableDht;
      updated.download.enable_pex = enablePex;
      updated.download.seed_ratio_limit = Number(seedRatioLimit) || 0;
    }
    return updated;
  }

  async function handleSave(e: Event) {
    e.preventDefault();
    if (saving) return;

    saving = true;
    try {
      // Re-fetch immediately before saving too: this catches anything that
      // changed in the time between opening the modal and clicking Save
      // (e.g. a per-category save path saved a moment ago via the button
      // above), so this PUT can't clobber it with the open-time snapshot.
      const fresh = await api<AppConfig>("/api/config");
      const updated = applyEdits(fresh);
      await api<{ message: string }>("/api/config", {
        method: "PUT",
        body: JSON.stringify(updated),
      });
      config.set(updated);
      handleClose();
    } catch (err) {
      alert("Save failed: " + (err as Error).message);
    } finally {
      saving = false;
    }
  }
</script>

{#if open}
  <div
    class="fixed inset-0 z-50 flex items-center justify-center bg-black/60 backdrop-blur-sm"
    role="dialog"
    aria-modal="true"
    aria-labelledby="settings-modal-title"
  >
    <div
      class="bg-surface-800 border border-gray-700/50 rounded-xl shadow-2xl w-full max-w-lg mx-4"
      onclick={(e) => e.stopPropagation()}
    >
      <!-- Header -->
      <div class="flex items-center justify-between px-5 py-3.5 border-b border-gray-700/50">
        <h2
          id="settings-modal-title"
          class="text-sm font-semibold flex items-center gap-2"
        >
          <i class="fa-solid fa-gear text-blue-400"></i>
          Settings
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

      <!-- Form -->
      <form
        onsubmit={handleSave}
        class="max-h-[70vh] overflow-y-auto p-5 space-y-4"
      >
        <fieldset>
          <legend class={legendClass}>
            <i class="fa-solid fa-network-wired mr-1"></i>Web Server
          </legend>
          <div class="grid grid-cols-2 gap-3">
            <div>
              <label class="block text-xs text-gray-400 mb-1">Bind Address</label>
              <input
                type="text"
                bind:value={bindAddress}
                class={inputClass}
              />
            </div>
            <div>
              <label class="block text-xs text-gray-400 mb-1">Port</label>
              <input
                type="number"
                bind:value={webPort}
                class={inputClass}
              />
            </div>
          </div>
        </fieldset>

        <fieldset>
          <legend class={legendClass}>
            <i class="fa-solid fa-download mr-1"></i>Downloads
          </legend>
          <div class="space-y-3">
            <div>
              <label class="block text-xs text-gray-400 mb-1"
                >Default Save Path</label
              >
              <input
                type="text"
                bind:value={defaultSavePath}
                class={inputClass}
              />
            </div>
            <div>
              <label class="block text-xs text-gray-400 mb-1"
                >Incomplete Downloads Path
                <span class="text-gray-600"
                  >(blank = download directly to save path)</span
                ></label
              >
              <input
                type="text"
                bind:value={incompletePath}
                class={inputClass}
                placeholder="/mnt/nas/Downloads/incomplete"
              />
            </div>
            <div class="grid grid-cols-2 gap-3">
              <div>
                <label class="block text-xs text-gray-400 mb-1"
                  >Max Concurrent Downloads</label
                >
                <input
                  type="number"
                  bind:value={maxDownloads}
                  class={inputClass}
                />
              </div>
              <div>
                <label class="block text-xs text-gray-400 mb-1"
                  >Max Peers Per Torrent</label
                >
                <input
                  type="number"
                  bind:value={maxPeersPerTorrent}
                  class={inputClass}
                />
              </div>
            </div>
            <div class="grid grid-cols-2 gap-3">
              <div>
                <label class="block text-xs text-gray-400 mb-1"
                  >Download Limit (MB/s, 0=unlimited)</label
                >
                <input
                  type="number"
                  min="0"
                  step="0.1"
                  bind:value={downloadLimit}
                  class={inputClass}
                />
              </div>
              <div>
                <label class="block text-xs text-gray-400 mb-1"
                  >Upload Limit (MB/s, 0=unlimited)</label
                >
                <input
                  type="number"
                  min="0"
                  step="0.1"
                  bind:value={uploadLimit}
                  class={inputClass}
                />
              </div>
            </div>
            <label
              class="flex items-center gap-2 text-xs text-gray-300 cursor-pointer"
            >
              <input
                type="checkbox"
                bind:checked={autoStart}
                class={checkboxClass}
              />
              Auto-start
            </label>
            <label
              class="flex items-center gap-2 text-xs text-gray-300 cursor-pointer"
            >
              <input
                type="checkbox"
                bind:checked={enableDht}
                class={checkboxClass}
              />
              Enable DHT
            </label>
            <label
              class="flex items-center gap-2 text-xs text-gray-300 cursor-pointer"
            >
              <input
                type="checkbox"
                bind:checked={enablePex}
                class={checkboxClass}
              />
              Enable Peer Exchange
            </label>
          </div>
        </fieldset>

        <fieldset>
          <legend class={legendClass}>
            <i class="fa-solid fa-plus mr-1"></i>Adding Torrents
          </legend>
          <div class="space-y-3">
            <label class="flex items-center gap-2 text-xs text-gray-300 cursor-pointer">
              <input type="checkbox" bind:checked={showAddDialog} class={checkboxClass} />
              Show add dialog for each torrent
              <span class="text-gray-600">(off = quick-add with defaults)</span>
            </label>
            <label class="flex items-center gap-2 text-xs text-gray-300 cursor-pointer">
              <input type="checkbox" bind:checked={rememberLastSavePath} class={checkboxClass} />
              Remember last save path
            </label>

            {#if cats.length > 0}
              <div>
                <div class="text-[10px] text-gray-500 mb-1.5">
                  Per-category default save path
                  <span class="text-gray-600">(blank = use category subfolder)</span>
                </div>
                <div class="space-y-1.5">
                  {#each cats as cat (cat.name)}
                    <div class="flex items-center gap-2">
                      <span class="text-xs text-gray-400 w-28 truncate shrink-0" title={cat.name}>{cat.name}</span>
                      <input
                        type="text"
                        class={inputClass}
                        placeholder={cat.save_path ?? "Default"}
                        bind:value={catPaths[cat.name]}
                      />
                      <button
                        type="button"
                        class="px-2 py-1 text-[11px] text-gray-300 rounded border border-gray-600/50 hover:bg-surface-700 transition shrink-0 disabled:opacity-40"
                        disabled={catSaving === cat.name}
                        onclick={() => saveCategoryPath(cat.name)}
                      >
                        {catSaving === cat.name ? "…" : "Save"}
                      </button>
                    </div>
                  {/each}
                </div>
                {#if catError}
                  <div class="text-[10px] text-red-400 mt-1">{catError}</div>
                {/if}
              </div>
            {/if}
          </div>
        </fieldset>

        <fieldset>
          <legend class={legendClass}>
            <i class="fa-solid fa-arrow-up-from-bracket mr-1"></i>Seeding
          </legend>
          <div class="space-y-2">
            <div>
              <label class="block text-xs text-gray-400 mb-1"
                >Seed Ratio Limit
                <span class="text-gray-600">(0 = seed forever)</span></label
              >
              <input
                type="number"
                bind:value={seedRatioLimit}
                step="0.1"
                min="0"
                class={inputClass}
                placeholder="e.g. 1.5"
              />
            </div>
            <p class="text-[10px] text-gray-600">
              Stop seeding a torrent once its share ratio (uploaded / downloaded)
              reaches this value. For example, 2.0 means stop after uploading
              2x the download size.
            </p>
          </div>
        </fieldset>

        <fieldset>
          <legend class={legendClass}>
            <i class="fa-solid fa-envelope mr-1"></i>Email Notifications
          </legend>
          <div class="space-y-3">
            <label class="flex items-center gap-2 text-xs text-gray-300 cursor-pointer">
              <input type="checkbox" bind:checked={smtpEnabled} class={checkboxClass} />
              Enable email notifications
            </label>
            <div class="grid grid-cols-3 gap-3">
              <div class="col-span-2">
                <label class="block text-xs text-gray-400 mb-1">SMTP Host</label>
                <input type="text" bind:value={smtpHost} class={inputClass} placeholder="smtp.example.com" />
              </div>
              <div>
                <label class="block text-xs text-gray-400 mb-1">Port</label>
                <input type="number" bind:value={smtpPort} class={inputClass} min="1" max="65535" />
              </div>
            </div>
            <div>
              <label class="block text-xs text-gray-400 mb-1">Encryption</label>
              <select bind:value={smtpSecurity} class={inputClass}>
                <option value="starttls">STARTTLS (port 587)</option>
                <option value="tls">TLS / SSL (port 465)</option>
                <option value="none">None (local relay only)</option>
              </select>
            </div>
            <div class="grid grid-cols-2 gap-3">
              <div>
                <label class="block text-xs text-gray-400 mb-1">Username <span class="text-gray-600">(blank = no auth)</span></label>
                <input type="text" bind:value={smtpUsername} class={inputClass} autocomplete="off" />
              </div>
              <div>
                <label class="block text-xs text-gray-400 mb-1">Password</label>
                <input type="password" bind:value={smtpPassword} class={inputClass} autocomplete="new-password" />
              </div>
            </div>
            <div>
              <label class="block text-xs text-gray-400 mb-1">From</label>
              <input type="text" bind:value={smtpFrom} class={inputClass} placeholder="Rustorrent <rustorrent@example.com>" />
            </div>
            <div>
              <label class="block text-xs text-gray-400 mb-1">To <span class="text-gray-600">(comma-separated)</span></label>
              <input type="text" bind:value={smtpTo} class={inputClass} placeholder="you@example.com, other@example.com" />
            </div>
            <label class="flex items-center gap-2 text-xs text-gray-300 cursor-pointer">
              <input type="checkbox" bind:checked={smtpNotifyOnComplete} class={checkboxClass} />
              Email when a download completes
            </label>
            <div class="flex items-center gap-3">
              <button
                type="button"
                class="px-3 py-1.5 text-xs text-gray-200 rounded-md border border-gray-600/50 hover:bg-surface-700 transition disabled:opacity-50"
                onclick={sendTestEmail}
                disabled={smtpTesting}
              >
                <i class="fa-solid fa-paper-plane mr-1.5"></i>
                {smtpTesting ? "Sending..." : "Send test email"}
              </button>
              {#if smtpTestMsg}
                <span class="text-[11px] {smtpTestOk ? 'text-emerald-400' : 'text-red-400'}">{smtpTestMsg}</span>
              {/if}
            </div>
          </div>
        </fieldset>

        <fieldset>
          <legend class={legendClass}>
            <i class="fa-solid fa-folder-tree mr-1"></i>Maintenance
          </legend>
          <div class="space-y-2">
            <p class="text-[10px] text-gray-500">
              Walk every completed torrent and verify it lives under
              its category's expected directory. Dry-run first; review
              the preview before applying.
            </p>
            <div class="flex gap-2">
              <button
                type="button"
                class="px-3 py-1.5 text-xs text-gray-200 rounded-md border border-gray-600/50 hover:bg-surface-700 transition disabled:opacity-50"
                onclick={() => runReconcile(true)}
                disabled={reconcileBusy}
              >
                <i class="fa-solid fa-magnifying-glass mr-1.5"></i>
                {reconcileBusy && reconcileReport === null
                  ? "Scanning..."
                  : "Preview (dry run)"}
              </button>
              {#if reconcileReport && reconcileReport.dry_run && reconcilePending(reconcileReport) > 0}
                <button
                  type="button"
                  class="px-3 py-1.5 text-xs text-white bg-amber-600 hover:bg-amber-500 rounded-md font-medium transition disabled:opacity-50"
                  onclick={() => runReconcile(false)}
                  disabled={reconcileBusy}
                >
                  <i class="fa-solid fa-play mr-1.5"></i>
                  Apply {reconcilePending(reconcileReport)} change{reconcilePending(reconcileReport) === 1 ? "" : "s"}
                </button>
              {/if}
            </div>

            {#if reconcileError}
              <div class="text-[11px] text-red-400 bg-red-900/20 border border-red-700/40 rounded-md px-3 py-2">
                {reconcileError}
              </div>
            {/if}

            {#if reconcileReport}
              <div class="text-[11px] text-gray-300 bg-surface-700/50 border border-gray-700/40 rounded-md p-3 space-y-1">
                <div class="font-semibold text-gray-200">
                  {reconcileReport.dry_run ? "Preview" : "Result"}: {reconcileReport.total_completed} completed torrent{reconcileReport.total_completed === 1 ? "" : "s"}
                </div>
                <ul class="ml-1 space-y-0.5 text-gray-400">
                  <li><span class="text-emerald-400">●</span> already correct: {reconcileReport.already_correct}</li>
                  {#if reconcileReport.dry_run}
                    {#if reconcileReport.would_move > 0}
                      <li><span class="text-amber-400">●</span> would move: {reconcileReport.would_move}</li>
                    {/if}
                    {#if reconcileReport.would_correct_metadata > 0}
                      <li><span class="text-blue-400">●</span> would correct metadata only: {reconcileReport.would_correct_metadata}</li>
                    {/if}
                  {:else}
                    {#if reconcileReport.moved > 0}
                      <li><span class="text-amber-400">●</span> moved: {reconcileReport.moved}</li>
                    {/if}
                    {#if reconcileReport.metadata_corrected > 0}
                      <li><span class="text-blue-400">●</span> metadata corrected: {reconcileReport.metadata_corrected}</li>
                    {/if}
                  {/if}
                  {#if reconcileReport.missing > 0}
                    <li><span class="text-gray-500">●</span> files missing: {reconcileReport.missing}</li>
                  {/if}
                  {#if reconcileReport.errors > 0}
                    <li><span class="text-red-400">●</span> errors: {reconcileReport.errors}</li>
                  {/if}
                </ul>
                {#if reconcileReport.actions.some((a) => a.status !== "already_correct")}
                  <details class="pt-1">
                    <summary class="cursor-pointer text-gray-400 hover:text-gray-200">Affected torrents</summary>
                    <div class="max-h-48 overflow-y-auto mt-2 space-y-1 font-mono text-[10px]">
                      {#each reconcileReport.actions.filter((a) => a.status !== "already_correct") as a (a.info_hash)}
                        <div class="border-l-2 border-gray-600 pl-2">
                          <div class="text-gray-300">
                            <span class="text-gray-500">[{a.status}]</span> {a.name}
                          </div>
                          <div class="text-gray-500 ml-2">
                            {a.current} → {a.expected}
                          </div>
                          {#if a.error}
                            <div class="text-red-400 ml-2">{a.error}</div>
                          {/if}
                        </div>
                      {/each}
                    </div>
                  </details>
                {/if}
              </div>
            {/if}
          </div>
        </fieldset>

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
            disabled={saving}
          >
            <i class="fa-solid fa-floppy-disk mr-1.5"></i>
            {saving ? "Saving..." : "Save"}
          </button>
        </div>
      </form>
    </div>
  </div>
{/if}
