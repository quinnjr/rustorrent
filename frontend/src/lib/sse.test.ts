import { describe, it, expect, beforeEach, afterEach, vi } from "vitest";
import { get } from "svelte/store";
import { connectEvents } from "./sse";
import { globalStats, torrents } from "./stores";

/**
 * Minimal fake EventSource. Records the constructed URL, keeps an
 * addEventListener registry, and exposes a `dispatch(type, data)` helper so
 * tests can fire events synchronously without a real network connection.
 * `readyState`/`CLOSED` mirror the bits `sse.ts`'s onerror handler inspects.
 */
class FakeEventSource {
  static readonly CONNECTING = 0;
  static readonly OPEN = 1;
  static readonly CLOSED = 2;
  static instances: FakeEventSource[] = [];

  url: string;
  readyState = FakeEventSource.OPEN;
  onerror: ((ev: unknown) => void) | null = null;
  private listeners = new Map<string, ((ev: { data: string }) => void)[]>();

  constructor(url: string) {
    this.url = url;
    FakeEventSource.instances.push(this);
  }

  addEventListener(type: string, handler: (ev: { data: string }) => void): void {
    const arr = this.listeners.get(type) ?? [];
    arr.push(handler);
    this.listeners.set(type, arr);
  }

  dispatch(type: string, data: string): void {
    for (const handler of this.listeners.get(type) ?? []) handler({ data });
  }
}

describe("connectEvents (SSE)", () => {
  let originalLocation: Location;

  beforeEach(() => {
    FakeEventSource.instances = [];
    vi.stubGlobal("EventSource", FakeEventSource);
    globalStats.set({ download_speed: 0, upload_speed: 0, active_torrents: 0, total_peers: 0 });
    torrents.set([]);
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

  it("swallows non-JSON stats_update data without throwing and leaves stores unchanged", () => {
    expect(() => connectEvents()).not.toThrow();
    const source = FakeEventSource.instances[0];
    const statsBefore = get(globalStats);
    const torrentsBefore = get(torrents);

    expect(() => source.dispatch("stats_update", "not valid json{")).not.toThrow();

    expect(get(globalStats)).toEqual(statsBefore);
    expect(get(torrents)).toEqual(torrentsBefore);
  });

  it("redirects to /login when onerror fires with readyState CLOSED", () => {
    connectEvents();
    const source = FakeEventSource.instances[0];
    source.readyState = FakeEventSource.CLOSED;
    source.onerror?.({});
    expect(window.location.href).toBe("/login");
  });
});
