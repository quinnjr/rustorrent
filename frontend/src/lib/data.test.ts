import { describe, it, expect, beforeEach, afterEach, vi } from "vitest";
import { get } from "svelte/store";
import { createCategory, fetchCategories } from "./data";
import { categories } from "./stores";

describe("createCategory", () => {
  let originalLocation: Location;

  beforeEach(() => {
    originalLocation = window.location;
    Object.defineProperty(window, "location", {
      value: { href: "" },
      writable: true,
      configurable: true,
    });
  });

  afterEach(() => {
    Object.defineProperty(window, "location", {
      value: originalLocation,
      writable: true,
      configurable: true,
    });
    vi.unstubAllGlobals();
  });

  it("redirects to /login and throws on a 401", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => ({ status: 401, ok: false })),
    );
    await expect(createCategory("Movies")).rejects.toThrow(/Session expired/);
    expect(window.location.href).toBe("/login");
  });

  it("throws the response text on a non-409 failure", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => ({ status: 500, ok: false, text: async () => "boom" })),
    );
    await expect(createCategory("Movies")).rejects.toThrow(/boom/);
  });

  it("falls back to 'Failed to create category' when the body is empty", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => ({ status: 500, ok: false, text: async () => "" })),
    );
    await expect(createCategory("Movies")).rejects.toThrow(/Failed to create category/);
  });

  it("treats a 409 as success and refreshes the category list", async () => {
    const fetchMock = vi.fn(async (_url: string, opts: RequestInit = {}) => {
      if (opts.method === "POST") {
        return { status: 409, ok: false };
      }
      // fetchCategories() → api() GET /api/categories
      return { ok: true, status: 200, json: async () => [] };
    });
    vi.stubGlobal("fetch", fetchMock);
    await expect(createCategory("Movies")).resolves.toBeUndefined();
    expect(fetchMock).toHaveBeenCalledTimes(2);
  });
});

describe("fetchCategories", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it("sorts categories alphabetically, case-insensitively", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => ({
        ok: true,
        status: 200,
        json: async () => [
          { name: "movies", save_path: "" },
          { name: "Books", save_path: "" },
          { name: "Anime", save_path: "" },
        ],
      })),
    );

    await fetchCategories();

    expect(get(categories).map((c) => c.name)).toEqual([
      "Anime",
      "Books",
      "movies",
    ]);
  });
});
