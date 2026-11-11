import { describe, it, expect, beforeEach, afterEach, vi } from "vitest";
import { api } from "./api";

describe("api", () => {
  let originalLocation: Location;

  beforeEach(() => {
    originalLocation = window.location;
    // happy-dom throws "Not implemented: navigation" on a real
    // `window.location.href = ...` assignment; replace the whole object with
    // a plain writable stand-in via defineProperty (vi.stubGlobal on
    // `window` itself doesn't intercept this — the code under test reads the
    // real global `window`).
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

  it("redirects to /login and throws Session expired on a 401", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => ({ status: 401, ok: false })),
    );
    await expect(api("/api/whatever")).rejects.toThrow(/Session expired/);
    expect(window.location.href).toBe("/login");
  });

  it("falls back to statusText when a non-ok response has an empty body", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => ({
        status: 500,
        ok: false,
        statusText: "Internal Server Error",
        text: async () => "",
      })),
    );
    await expect(api("/api/whatever")).rejects.toThrow(/Internal Server Error/);
  });
});
