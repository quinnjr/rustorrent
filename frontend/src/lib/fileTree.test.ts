import { describe, it, expect } from "vitest";
import { buildTree, computeFolderStates, fileIndicesUnder } from "./fileTree";
import type { FilePriorityLevel } from "./types";

describe("buildTree", () => {
  it("nests paths into folders and rolls up sizes", () => {
    const root = buildTree([
      { path: "Show/S01/ep1.mkv", size: 100 },
      { path: "Show/S01/ep2.mkv", size: 200 },
      { path: "Show/poster.jpg", size: 10 },
    ]);

    expect(root.size).toBe(310);
    const show = root.children[0];
    expect(show.name).toBe("Show");
    expect(show.isFile).toBe(false);
    expect(show.size).toBe(310);

    expect(show.children[0].name).toBe("S01");
    expect(show.children[0].isFile).toBe(false);
    expect(show.children[1].name).toBe("poster.jpg");
    expect(show.children[1].isFile).toBe(true);

    const s01 = show.children[0];
    expect(s01.size).toBe(300);
    expect(s01.children.map((c) => c.name)).toEqual(["ep1.mkv", "ep2.mkv"]);
  });

  it("handles a single top-level file", () => {
    const root = buildTree([{ path: "movie.mkv", size: 42 }]);
    expect(root.children).toHaveLength(1);
    expect(root.children[0].isFile).toBe(true);
    expect(root.children[0].fileIndex).toBe(0);
    expect(root.size).toBe(42);
  });

  it("does not create duplicate folder nodes for a shared prefix", () => {
    const root = buildTree([
      { path: "a/b/1.bin", size: 1 },
      { path: "a/b/2.bin", size: 1 },
      { path: "a/c/3.bin", size: 1 },
    ]);
    const a = root.children[0];
    expect(a.name).toBe("a");
    expect(a.children.map((c) => c.name)).toEqual(["b", "c"]);
  });
});

describe("computeFolderStates", () => {
  const flat = buildTree([
    { path: "d/a.bin", size: 1 },
    { path: "d/b.bin", size: 1 },
  ]);

  it("marks a folder unchecked when all descendants are Skip", () => {
    const s = computeFolderStates(flat, ["Skip", "Skip"] as FilePriorityLevel[]);
    expect(s.get("d")).toEqual({ checked: false, indeterminate: false });
  });

  it("marks a folder fully checked when all descendants are kept", () => {
    const s = computeFolderStates(flat, ["Normal", "High"] as FilePriorityLevel[]);
    expect(s.get("d")).toEqual({ checked: true, indeterminate: false });
  });

  it("marks a folder indeterminate on a mix of Skip and kept", () => {
    const s = computeFolderStates(flat, ["Skip", "Normal"] as FilePriorityLevel[]);
    expect(s.get("d")).toEqual({ checked: true, indeterminate: true });
  });

  it("rolls state up through nested folders", () => {
    const nested = buildTree([
      { path: "a/b/1.bin", size: 1 },
      { path: "a/c/2.bin", size: 1 },
    ]);
    const s = computeFolderStates(nested, ["Normal", "Skip"] as FilePriorityLevel[]);
    expect(s.get("a/b")).toEqual({ checked: true, indeterminate: false });
    expect(s.get("a/c")).toEqual({ checked: false, indeterminate: false });
    expect(s.get("a")).toEqual({ checked: true, indeterminate: true });
  });
});

describe("computeFolderStates edge cases", () => {
  it("treats a missing priorities index as kept rather than throwing", () => {
    const tree = buildTree([
      { path: "d/a.bin", size: 1 },
      { path: "d/b.bin", size: 1 },
    ]);
    // Only one entry for two files — priorities[1] is undefined, and
    // `undefined !== "Skip"` is true, so computeFolderStates counts it as kept.
    expect(() => computeFolderStates(tree, ["Skip"] as FilePriorityLevel[])).not.toThrow();
    const s = computeFolderStates(tree, ["Skip"] as FilePriorityLevel[]);
    expect(s.get("d")).toEqual({ checked: true, indeterminate: true });
  });
});

describe("buildTree edge cases", () => {
  it("drops an entry whose path has no non-empty segments", () => {
    const root = buildTree([{ path: "//", size: 5 }]);
    expect(root.children).toHaveLength(0);
    expect(root.size).toBe(0);
  });
});

describe("fileIndicesUnder", () => {
  it("collects every leaf index beneath a folder", () => {
    const root = buildTree([
      { path: "d/x.bin", size: 1 },
      { path: "d/y.bin", size: 1 },
      { path: "e/z.bin", size: 1 },
    ]);
    const d = root.children.find((c) => c.name === "d")!;
    expect(fileIndicesUnder(d).sort()).toEqual([0, 1]);
    const file = d.children[0];
    expect(fileIndicesUnder(file)).toEqual([file.fileIndex]);
  });
});
