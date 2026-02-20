import type { AppConfig } from "./types";
import { api } from "./api";
import { state } from "./state";
import { $, $input } from "./utils";
import { fetchTorrents, fetchCategories } from "./data";

// ── Category select helpers ─────────────────────────────────────────

/**
 * Populate a category `<select>` with the known categories, keeping
 * the fixed "None" and "+ New category..." options, and wire the
 * toggle so selecting "New category" reveals the companion text input.
 */
function populateCategorySelect(selectId: string, newInputId: string): void {
  const sel = $(selectId) as HTMLSelectElement;
  // Remove everything except the first two fixed options (None + New)
  while (sel.options.length > 2) sel.remove(2);
  for (const cat of state.categories) {
    const opt = document.createElement("option");
    opt.value = cat.name;
    opt.textContent = cat.name;
    sel.appendChild(opt);
  }
  // Reset companion input
  const inp = $input(newInputId);
  inp.classList.add("hidden");
  inp.value = "";

  // Toggle visibility when "New category" is selected
  sel.onchange = () => {
    if (sel.value === "__new__") {
      inp.classList.remove("hidden");
      inp.focus();
    } else {
      inp.classList.add("hidden");
      inp.value = "";
    }
  };
}

/** Read the effective category value from a select + new-input pair. */
function readCategory(selectId: string, newInputId: string): string {
  const sel = $(selectId) as HTMLSelectElement;
  if (sel.value === "__new__") {
    return $input(newInputId).value.trim();
  }
  return sel.value;
}

// ── Show / Close ────────────────────────────────────────────────────

export function showAddModal(): void {
  populateCategorySelect("addCategory", "addNewCategory");
  $("addModal").classList.remove("hidden");
}

export function showImportModal(): void {
  $("importModal").classList.remove("hidden");
  $("importResult").classList.add("hidden");
}

export function showSettingsModal(): void {
  if (state.config) {
    $input("cfgBindAddr").value = state.config.bind_address;
    $input("cfgPort").value = String(state.config.web_port);
    $input("cfgSavePath").value = state.config.default_save_path;
    $input("cfgIncompletePath").value = state.config.incomplete_path || "";
    $input("cfgMaxDl").value = String(state.config.download.max_downloads);
    $input("cfgMaxPeers").value = String(
      state.config.download.max_peers_per_torrent,
    );
    $input("cfgDlLimit").value = String(state.config.download.download_limit);
    $input("cfgUlLimit").value = String(state.config.download.upload_limit);
    $input("cfgAutoStart").checked = state.config.auto_start;
    $input("cfgDht").checked = state.config.download.enable_dht;
    $input("cfgPex").checked = state.config.download.enable_pex;
    $input("cfgSeedRatio").value = String(
      state.config.download.seed_ratio_limit || 0,
    );
  }
  $("settingsModal").classList.remove("hidden");
}

export function closeModal(id: string): void {
  $(id).classList.add("hidden");
}

// ── Add Torrent ─────────────────────────────────────────────────────

export async function handleAddTorrent(e: Event): Promise<boolean> {
  e.preventDefault();
  const fd = new FormData();
  const fileInput = $input("torrentFile");
  const file = fileInput.files?.[0];
  const magnet = $input("magnetInput").value.trim();
  const savePath = $input("savePath").value.trim();
  const category = readCategory("addCategory", "addNewCategory");

  if (file) fd.append("torrent", file);
  else if (magnet) fd.append("magnet", magnet);
  else {
    alert("Provide a .torrent file or magnet link");
    return false;
  }
  if (savePath) fd.append("save_path", savePath);
  if (category) fd.append("category", category);

  try {
    const res = await fetch("/api/torrents", { method: "POST", body: fd });
    if (!res.ok) throw new Error(await res.text());
    closeModal("addModal");
    ($("addForm") as HTMLFormElement).reset();
    fetchTorrents();
  } catch (err) {
    alert("Failed: " + (err as Error).message);
  }
  return false;
}

// ── Import qBittorrent ──────────────────────────────────────────────

interface ImportResult {
  imported: number;
  errors: string[];
}

export async function handleImport(): Promise<void> {
  const btn = $("importBtn") as HTMLButtonElement;
  const result = $("importResult");
  btn.disabled = true;
  btn.textContent = "Importing...";

  try {
    const path = $input("qbtPath").value.trim();
    const data = await api<ImportResult>("/api/import/qbittorrent", {
      method: "POST",
      body: JSON.stringify({ path: path || null }),
    });
    result.classList.remove("hidden", "bg-red-500/10", "text-red-400");
    result.classList.add("bg-green-500/10", "text-green-400");
    result.innerHTML = `Imported ${data.imported} torrent(s).${
      data.errors.length
        ? `<br><span class="text-amber-400">${data.errors.length} error(s)</span>`
        : ""
    }`;
    fetchTorrents();
  } catch (err) {
    result.classList.remove("hidden", "bg-green-500/10", "text-green-400");
    result.classList.add("bg-red-500/10", "text-red-400");
    result.textContent = "Import failed: " + (err as Error).message;
  }

  btn.disabled = false;
  btn.textContent = "Import";
}

// ── Edit Torrent ────────────────────────────────────────────────────

export function showEditModal(): void {
  if (!state.selectedHash) return;
  const t = state.torrents.find((x) => x.info_hash === state.selectedHash);
  if (!t) return;

  populateCategorySelect("editCategory", "editNewCategory");

  // Pre-fill with current values
  $input("editHash").value = t.info_hash;
  $("editName").textContent = t.name;
  ($("editCategory") as HTMLSelectElement).value = t.category || "";
  $input("editSavePath").value = t.save_path || "";

  // Reset status message
  const result = $("editResult");
  result.classList.add("hidden");
  result.textContent = "";

  $("editModal").classList.remove("hidden");
}

export async function handleEditTorrent(e: Event): Promise<boolean> {
  e.preventDefault();
  const hash = $input("editHash").value;
  if (!hash) return false;

  const category = readCategory("editCategory", "editNewCategory") || null;
  const savePath = $input("editSavePath").value.trim() || null;
  const result = $("editResult");

  try {
    await api(`/api/torrents/${hash}/edit`, {
      method: "PUT",
      body: JSON.stringify({ category, save_path: savePath }),
    });
    result.classList.remove("hidden", "bg-red-500/10", "text-red-400");
    result.classList.add("bg-green-500/10", "text-green-400");
    result.textContent = "Changes saved successfully.";
    fetchTorrents();
    fetchCategories();
    setTimeout(() => closeModal("editModal"), 600);
  } catch (err) {
    result.classList.remove("hidden", "bg-green-500/10", "text-green-400");
    result.classList.add("bg-red-500/10", "text-red-400");
    result.textContent = "Failed: " + (err as Error).message;
  }
  return false;
}

// ── Save Settings ───────────────────────────────────────────────────

export async function handleSaveSettings(e: Event): Promise<boolean> {
  e.preventDefault();
  if (!state.config) return false;
  const cfg = state.config;
  cfg.bind_address = $input("cfgBindAddr").value;
  cfg.web_port = parseInt($input("cfgPort").value, 10);
  cfg.default_save_path = $input("cfgSavePath").value;
  const incPath = $input("cfgIncompletePath").value.trim();
  cfg.incomplete_path = incPath || null;
  cfg.download.max_downloads = parseInt($input("cfgMaxDl").value, 10);
  cfg.download.max_peers_per_torrent = parseInt(
    $input("cfgMaxPeers").value,
    10,
  );
  cfg.download.download_limit = parseInt($input("cfgDlLimit").value, 10);
  cfg.download.upload_limit = parseInt($input("cfgUlLimit").value, 10);
  cfg.auto_start = $input("cfgAutoStart").checked;
  cfg.download.enable_dht = $input("cfgDht").checked;
  cfg.download.enable_pex = $input("cfgPex").checked;
  cfg.download.seed_ratio_limit =
    parseFloat($input("cfgSeedRatio").value) || 0;

  try {
    await api<AppConfig>("/api/config", {
      method: "PUT",
      body: JSON.stringify(cfg),
    });
    closeModal("settingsModal");
  } catch (err) {
    alert("Save failed: " + (err as Error).message);
  }
  return false;
}
