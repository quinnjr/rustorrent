import { describe, it, expect } from "vitest";
import { parseTorrentFile, parseMagnetName } from "./bencode";

function fileOf(bytes: number[] | Uint8Array, name = "test.torrent"): File {
  return new File([new Uint8Array(bytes)], name);
}

function bytesOf(str: string): number[] {
  return Array.from(str, (c) => c.charCodeAt(0));
}

describe("parseTorrentFile", () => {
  it("rejects a bencoded dict with no info key", async () => {
    // d4:name3:abce
    await expect(parseTorrentFile(fileOf(bytesOf("d4:name3:abce")))).rejects.toThrow(
      /Missing info dictionary/,
    );
  });

  it("rejects an empty file with unexpected end of data", async () => {
    await expect(parseTorrentFile(fileOf([]))).rejects.toThrow(/unexpected end of data/);
  });

  it("rejects a malformed integer literal", async () => {
    // "iXe" — integer body is not numeric.
    await expect(parseTorrentFile(fileOf(bytesOf("iXe")))).rejects.toThrow(/invalid integer/);
  });

  it("rejects a dictionary key that is not a byte string", async () => {
    // "di1e3:abce" — key encoded as an integer instead of a byte string.
    await expect(parseTorrentFile(fileOf(bytesOf("di1e3:abce")))).rejects.toThrow(
      /dictionary key must be a byte string/,
    );
  });

  it("rejects a byte-string length exceeding the buffer", async () => {
    // "5:ab" claims a 5-byte string but only 2 bytes follow.
    await expect(parseTorrentFile(fileOf(bytesOf("5:ab")))).rejects.toThrow(
      /exceeds buffer length/,
    );
  });

  it("rejects an unterminated list", async () => {
    // "l4:spam" — a list containing one byte string, but never closed with 'e'.
    // Verified against the real decode(): the byte-string entry decodes fine
    // (consuming exactly the remaining bytes), so the loop falls out because
    // `pos` reaches buf.length, not because it finds a 'e' terminator — which
    // is exactly the "unterminated list" branch.
    await expect(parseTorrentFile(fileOf(bytesOf("l4:spam")))).rejects.toThrow(
      /unterminated list/,
    );
  });

  it("falls back to file_0 when a multi-file entry has no path key", async () => {
    // Full valid torrent: info.files = [{ length: 10 }] (no "path" key).
    const pieces = "A".repeat(20);
    const info =
      "d5:filesld6:lengthi10eee4:name4:test12:piece lengthi16384e6:pieces20:" + pieces + "e";
    const full = "d4:info" + info + "e";
    const result = await parseTorrentFile(fileOf(bytesOf(full)));
    expect(result.files).toHaveLength(1);
    expect(result.files[0]).toEqual({ path: "file_0", size: 10 });
  });
});

describe("parseMagnetName", () => {
  it("truncates a long magnet URI with no dn param to slice(0,57) + '...'", () => {
    const uri = "magnet:?xt=urn:btih:" + "a".repeat(60);
    expect(uri.length).toBeGreaterThan(60);
    expect(parseMagnetName(uri)).toBe(uri.slice(0, 57) + "...");
  });
});
