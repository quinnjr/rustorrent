import { describe, it, expect, beforeEach, afterEach, vi } from "vitest";
import { buildPayload, resolveSavePath, nextCascadePos } from "./addDialogs";
import { config, categories } from "./stores";
import type { AddDialogState, AddSettings, FilePriorityLevel } from "./types";

function settings(overrides: Partial<AddSettings> = {}): AddSettings {
  return {
    savePath: "",
    category: "",
    rename: "",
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

  it("rejects with an Error (not a ProgressEvent) when the file cannot be read", async () => {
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

  it("prefers a category's default_save_path", () => {
    config.set({ default_save_path: "/global", remember_last_save_path: false } as never);
    categories.set([{ name: "Movies", default_save_path: "/movies" }]);
    expect(resolveSavePath("Movies")).toBe("/movies");
  });

  it("falls back to the global default when no category override", () => {
    config.set({ default_save_path: "/global", remember_last_save_path: false } as never);
    categories.set([{ name: "Movies" }]);
    expect(resolveSavePath("Movies")).toBe("/global");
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
