import { describe, it, expect, beforeEach, afterEach, vi } from "vitest";
import { get } from "svelte/store";
import { buildPayload, resolveSavePath, nextCascadePos, submitDialog, addDialogs } from "./addDialogs";
import { config, categories } from "./stores";
import type { AddDialogState, AddSettings, FilePriorityLevel } from "./types";

function settings(overrides: Partial<AddSettings> = {}): AddSettings {
  return {
    savePath: "",
    category: "",
    rename: "",
    tags: "",
    contentLayout: "Original",
    startPaused: false,
    skipHashCheck: false,
    sequential: false,
    firstLastFirst: false,
    ...overrides,
  };
}

function dialog(overrides: Partial<AddDialogState> = {}): AddDialogState {
  return {
    id: 1,
    source: { kind: "magnet", name: "t", magnetUri: "magnet:?xt=urn:btih:abc" },
    settings: settings(),
    priorities: [],
    pos: { x: 0, y: 0 },
    z: 1,
    submitting: false,
    error: null,
    ...overrides,
  };
}

describe("buildPayload", () => {
  it("maps a magnet source and inverts startPaused → auto_start", async () => {
    const started = await buildPayload(dialog({ settings: settings({ startPaused: false }) }));
    expect(started.magnet).toBe("magnet:?xt=urn:btih:abc");
    expect(started.auto_start).toBe(true);
    expect(started.content_layout).toBe("Original");
    expect(started.file_priorities).toBeUndefined();

    const paused = await buildPayload(dialog({ settings: settings({ startPaused: true }) }));
    expect(paused.auto_start).toBe(false);
  });

  it("sets server_path for a directory source and trims optional strings", async () => {
    const item = await buildPayload(
      dialog({
        source: { kind: "directory", name: "d", serverPath: "/srv/x" },
        settings: settings({ savePath: "  /data  ", rename: "  Nice  ", category: "Movies" }),
      }),
    );
    expect(item.server_path).toBe("/srv/x");
    expect(item.save_path).toBe("/data");
    expect(item.rename).toBe("Nice");
    expect(item.category).toBe("Movies");
  });

  it("omits empty save_path / rename", async () => {
    const item = await buildPayload(dialog({ settings: settings({ savePath: "   ", rename: "" }) }));
    expect(item.save_path).toBeUndefined();
    expect(item.rename).toBeUndefined();
  });

  it("includes file_priorities only when a file deviates from Normal", async () => {
    const files = [
      { path: "a.bin", size: 1 },
      { path: "b.bin", size: 1 },
    ];
    const allNormal: FilePriorityLevel[] = ["Normal", "Normal"];
    const mixed: FilePriorityLevel[] = ["Skip", "High"];

    const none = await buildPayload(
      dialog({ source: { kind: "directory", name: "d", serverPath: "/x", files }, priorities: allNormal }),
    );
    expect(none.file_priorities).toBeUndefined();

    const some = await buildPayload(
      dialog({ source: { kind: "directory", name: "d", serverPath: "/x", files }, priorities: mixed }),
    );
    expect(some.file_priorities).toEqual([
      { index: 0, priority: "Skip" },
      { index: 1, priority: "High" },
    ]);
  });

  it("passes through the boolean toggles only when set", async () => {
    const item = await buildPayload(
      dialog({ settings: settings({ sequential: true, firstLastFirst: true, skipHashCheck: true }) }),
    );
    expect(item.sequential).toBe(true);
    expect(item.first_last_first).toBe(true);
    expect(item.skip_hash_check).toBe(true);
  });

  it("lazily encodes a file source to base64 torrent_data (no data: prefix)", async () => {
    const file = new File([new Uint8Array([1, 2, 3, 4])], "x.torrent");
    const item = await buildPayload(dialog({ source: { kind: "file", name: "x", file } }));
    expect(item.torrent_data).toBe("AQIDBA=="); // base64 of bytes 1,2,3,4
    expect(item.magnet).toBeUndefined();
    expect(item.server_path).toBeUndefined();
  });

  it("rejects with the fallback Error when the file cannot be read and reader.error is null", async () => {
    class FailingReader {
      error: unknown = null;
      onerror: (() => void) | null = null;
      onload: (() => void) | null = null;
      readAsDataURL() {
        queueMicrotask(() => this.onerror?.());
      }
    }
    vi.stubGlobal("FileReader", FailingReader);
    try {
      const file = new File([new Uint8Array([1])], "bad.torrent");
      await expect(
        buildPayload(dialog({ source: { kind: "file", name: "x", file } })),
      ).rejects.toThrow(/Failed to read bad\.torrent/);
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("rejects with the DOMException message when reader.error is set", async () => {
    class FailingReader {
      error: unknown = new DOMException("disk gone", "NotReadableError");
      onerror: (() => void) | null = null;
      onload: (() => void) | null = null;
      readAsDataURL() {
        queueMicrotask(() => this.onerror?.());
      }
    }
    vi.stubGlobal("FileReader", FailingReader);
    try {
      const file = new File([new Uint8Array([1])], "bad.torrent");
      await expect(
        buildPayload(dialog({ source: { kind: "file", name: "x", file } })),
      ).rejects.toThrow(/disk gone/);
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("produces no torrent_data/magnet/server_path for a file source with no File object (fail-soft)", async () => {
    // buildPayload's `source.kind === "file" && source.file` guard silently
    // skips encoding when `file` is missing — no error is thrown, the item
    // is just built without any content field. Documenting that behaviour.
    const item = await buildPayload(dialog({ source: { kind: "file", name: "x" } }));
    expect(item.torrent_data).toBeUndefined();
    expect(item.magnet).toBeUndefined();
    expect(item.server_path).toBeUndefined();
  });
});

describe("submitDialog", () => {
  beforeEach(() => {
    config.set({ default_save_path: "/g", remember_last_save_path: true, auto_start: true } as never);
    categories.set([]);
    addDialogs.set([]);
    const store = new Map<string, string>();
    vi.stubGlobal("localStorage", {
      getItem: (k: string) => store.get(k) ?? null,
      setItem: (k: string, v: string) => void store.set(k, v),
      removeItem: (k: string) => void store.delete(k),
      clear: () => store.clear(),
    });
  });
  afterEach(() => vi.unstubAllGlobals());

  function seed(): AddDialogState {
    const d = dialog({ id: 42, settings: settings({ savePath: "/chosen" }) });
    addDialogs.set([d]);
    return d;
  }

  it("removes the dialog and remembers the save path on success", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => ({ ok: true, status: 200, json: async () => ({ added: 1, merged: 0, failed: 0, errors: [] }) })),
    );
    const d = seed();
    expect(await submitDialog(d)).toBe(true);
    expect(get(addDialogs)).toHaveLength(0);
    expect(localStorage.getItem("rustorrent:lastSavePath")).toBe("/chosen");
  });

  it("keeps the dialog open and surfaces errors[0] when failed>0", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => ({ ok: true, status: 200, json: async () => ({ added: 0, merged: 0, failed: 1, errors: ["boom"] }) })),
    );
    const d = seed();
    expect(await submitDialog(d)).toBe(false);
    const still = get(addDialogs)[0];
    expect(still.error).toBe("boom");
    expect(still.submitting).toBe(false);
  });

  it("surfaces the response text on a non-ok response", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => ({ ok: false, status: 500, statusText: "err", text: async () => "nope" })),
    );
    const d = seed();
    expect(await submitDialog(d)).toBe(false);
    expect(get(addDialogs)[0].error).toBe("nope");
  });

  it("returns false immediately and never calls fetch when already submitting", async () => {
    const fetchMock = vi.fn();
    vi.stubGlobal("fetch", fetchMock);
    const d = dialog({ id: 42, submitting: true });
    addDialogs.set([d]);
    expect(await submitDialog(d)).toBe(false);
    expect(fetchMock).not.toHaveBeenCalled();
  });

  it("surfaces a rejected fetch (network error) as error and resets submitting", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => {
        throw new Error("network down");
      }),
    );
    const d = seed();
    expect(await submitDialog(d)).toBe(false);
    const still = get(addDialogs)[0];
    expect(still.error).toBe("network down");
    expect(still.submitting).toBe(false);
  });
});

describe("resolveSavePath", () => {
  beforeEach(() => {
    config.set(null);
    categories.set([]);
    // Node/happy-dom don't reliably expose a global localStorage here; provide
    // a simple in-memory one so both the code and tests can use it.
    const store = new Map<string, string>();
    vi.stubGlobal("localStorage", {
      getItem: (k: string) => store.get(k) ?? null,
      setItem: (k: string, v: string) => void store.set(k, v),
      removeItem: (k: string) => void store.delete(k),
      clear: () => store.clear(),
    });
  });
  afterEach(() => vi.unstubAllGlobals());

  it("prefers a category's default_save_path override over its resolved save_path", () => {
    config.set({ default_save_path: "/global", remember_last_save_path: false } as never);
    categories.set([{ name: "Movies", default_save_path: "/movies", save_path: "/global/Movies" }]);
    expect(resolveSavePath("Movies")).toBe("/movies");
  });

  it("uses the category's resolved save_path when it has no override", () => {
    config.set({ default_save_path: "/global", remember_last_save_path: false } as never);
    categories.set([{ name: "Movies", save_path: "/global/Movies" }]);
    expect(resolveSavePath("Movies")).toBe("/global/Movies");
    // No category selected → global default.
    expect(resolveSavePath("")).toBe("/global");
  });

  it("uses the remembered last save path when enabled and no category override", () => {
    config.set({ default_save_path: "/global", remember_last_save_path: true } as never);
    categories.set([{ name: "Movies" }]);
    localStorage.setItem("rustorrent:lastSavePath", "/last");
    expect(resolveSavePath("")).toBe("/last");
    categories.set([{ name: "Movies", default_save_path: "/movies" }]);
    expect(resolveSavePath("Movies")).toBe("/movies");
  });

  it("falls back to the global default when remembering is on but nothing is stored", () => {
    config.set({ default_save_path: "/global", remember_last_save_path: true } as never);
    expect(resolveSavePath("")).toBe("/global");
  });

  it("returns empty string when config is unset", () => {
    expect(resolveSavePath("")).toBe("");
  });
});

describe("nextCascadePos", () => {
  it("steps down-right by 28px and wraps with period 8", () => {
    const xs = Array.from({ length: 9 }, () => nextCascadePos().x);
    for (let i = 1; i < xs.length; i++) {
      const d = xs[i] - xs[i - 1];
      expect(d === 28 || d === -28 * 7).toBe(true);
    }
    expect(xs[8]).toBe(xs[0]);
  });
});
