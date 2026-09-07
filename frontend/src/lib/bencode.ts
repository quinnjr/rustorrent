type BValue = number | Uint8Array | BValue[] | BDict;
type BDict = Map<string, BValue>;

// Module-level singletons — constructing a TextDecoder/Encoder per call adds
// up when decoding a torrent with thousands of file-path segments.
const DECODER = new TextDecoder();
const ENCODER = new TextEncoder();

function decode(buf: Uint8Array, offset: number): [BValue, number] {
  // Every branch below eventually indexes `buf` or slices it; on truncated
  // or malformed input those can return -1/NaN/undefined, which — left
  // unchecked — either loops forever (`pos` never reaches `buf[pos] === 0x65`
  // because `pos` is NaN) or recurses on a bogus offset. Fail fast with a
  // descriptive error instead.
  if (!Number.isInteger(offset) || offset < 0 || offset >= buf.length) {
    throw new Error("Malformed bencode: unexpected end of data");
  }
  const ch = buf[offset];

  if (ch === 0x69) {
    // 'i' — integer
    const end = buf.indexOf(0x65, offset + 1); // 'e'
    if (end === -1) {
      throw new Error("Malformed bencode: unterminated integer");
    }
    const str = DECODER.decode(buf.slice(offset + 1, end));
    const value = parseInt(str, 10);
    if (!Number.isFinite(value)) {
      throw new Error(`Malformed bencode: invalid integer "${str}"`);
    }
    return [value, end + 1];
  }

  if (ch === 0x6c) {
    // 'l' — list
    const list: BValue[] = [];
    let pos = offset + 1;
    while (pos < buf.length && buf[pos] !== 0x65) {
      const [val, next] = decode(buf, pos);
      if (!Number.isInteger(next) || next <= pos) {
        throw new Error("Malformed bencode: list entry failed to advance");
      }
      list.push(val);
      pos = next;
    }
    if (pos >= buf.length) {
      throw new Error("Malformed bencode: unterminated list");
    }
    return [list, pos + 1];
  }

  if (ch === 0x64) {
    // 'd' — dictionary
    const dict: BDict = new Map();
    let pos = offset + 1;
    while (pos < buf.length && buf[pos] !== 0x65) {
      const [key, kNext] = decode(buf, pos);
      if (!(key instanceof Uint8Array)) {
        throw new Error("Malformed bencode: dictionary key must be a byte string");
      }
      const [val, vNext] = decode(buf, kNext);
      if (!Number.isInteger(vNext) || vNext <= pos) {
        throw new Error("Malformed bencode: dictionary entry failed to advance");
      }
      dict.set(DECODER.decode(key), val);
      pos = vNext;
    }
    if (pos >= buf.length) {
      throw new Error("Malformed bencode: unterminated dictionary");
    }
    return [dict, pos + 1];
  }

  // byte string: <length>:<data>
  if (ch < 0x30 || ch > 0x39) {
    throw new Error(
      `Malformed bencode: unexpected byte 0x${ch.toString(16)} at offset ${offset}`,
    );
  }
  const colonIdx = buf.indexOf(0x3a, offset);
  if (colonIdx === -1) {
    throw new Error("Malformed bencode: unterminated byte string length");
  }
  const lenStr = DECODER.decode(buf.slice(offset, colonIdx));
  const len = parseInt(lenStr, 10);
  if (!Number.isFinite(len) || len < 0) {
    throw new Error(`Malformed bencode: invalid byte string length "${lenStr}"`);
  }
  const start = colonIdx + 1;
  const end = start + len;
  if (end > buf.length) {
    throw new Error("Malformed bencode: byte string exceeds buffer length");
  }
  return [buf.slice(start, end), end];
}

function findInfoSpan(buf: Uint8Array): [number, number] | null {
  const marker = ENCODER.encode("4:info");
  for (let i = 0; i < buf.length - marker.length; i++) {
    let match = true;
    for (let j = 0; j < marker.length; j++) {
      if (buf[i + j] !== marker[j]) { match = false; break; }
    }
    if (match) {
      const start = i + marker.length;
      const [, end] = decode(buf, start);
      return [start, end];
    }
  }
  return null;
}

async function sha1Hex(data: Uint8Array): Promise<string> {
  // crypto.subtle.digest requires BufferSource backed by ArrayBuffer,
  // not the wider ArrayBufferLike (which includes SharedArrayBuffer).
  // Pass the underlying buffer slice explicitly.
  const hashBuf = await crypto.subtle.digest(
    "SHA-1",
    data.buffer.slice(data.byteOffset, data.byteOffset + data.byteLength) as ArrayBuffer,
  );
  return Array.from(new Uint8Array(hashBuf))
    .map((b) => b.toString(16).padStart(2, "0"))
    .join("");
}

export interface TorrentFileEntry {
  path: string;
  size: number;
}

export interface TorrentPreviewInfo {
  name: string;
  infoHash: string;
  totalSize: number;
  files: TorrentFileEntry[];
}

export async function parseTorrentFile(file: File): Promise<TorrentPreviewInfo> {
  const buf = new Uint8Array(await file.arrayBuffer());
  const [root] = decode(buf, 0);
  const dict = root as BDict;

  const info = dict.get("info") as BDict | undefined;
  if (!info) throw new Error("Missing info dictionary");

  const nameBytes = info.get("name") as Uint8Array | undefined;
  const name = nameBytes
    ? DECODER.decode(nameBytes)
    : file.name.replace(/\.torrent$/i, "");

  let totalSize = 0;
  const fileEntries: TorrentFileEntry[] = [];
  const files = info.get("files") as BValue[] | undefined;
  if (files) {
    for (const f of files) {
      const fd = f as BDict;
      const length = (fd.get("length") as number) ?? 0;
      totalSize += length;
      const pathList = fd.get("path") as BValue[] | undefined;
      const path = pathList
        ? pathList.map((p) => DECODER.decode(p as Uint8Array)).join("/")
        : `file_${fileEntries.length}`;
      fileEntries.push({ path, size: length });
    }
  } else {
    totalSize = (info.get("length") as number) ?? 0;
    fileEntries.push({ path: name, size: totalSize });
  }

  const span = findInfoSpan(buf);
  if (!span) throw new Error("Cannot locate info dictionary for hashing");
  const infoHash = await sha1Hex(buf.slice(span[0], span[1]));

  return { name, infoHash, totalSize, files: fileEntries };
}

export function parseMagnetName(uri: string): string {
  try {
    const params = new URLSearchParams(uri.split("?")[1] ?? "");
    const dn = params.get("dn");
    if (dn) return dn;
  } catch { /* ignore */ }
  if (uri.length > 60) return uri.slice(0, 57) + "...";
  return uri;
}
