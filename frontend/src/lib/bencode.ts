type BValue = number | Uint8Array | BValue[] | BDict;
type BDict = Map<string, BValue>;

// Module-level singletons — constructing a TextDecoder/Encoder per call adds
// up when decoding a torrent with thousands of file-path segments.
const DECODER = new TextDecoder();
const ENCODER = new TextEncoder();

function decode(buf: Uint8Array, offset: number): [BValue, number] {
  const ch = buf[offset];

  if (ch === 0x69) {
    // 'i' — integer
    const end = buf.indexOf(0x65, offset + 1); // 'e'
    const str = DECODER.decode(buf.slice(offset + 1, end));
    return [parseInt(str, 10), end + 1];
  }

  if (ch === 0x6c) {
    // 'l' — list
    const list: BValue[] = [];
    let pos = offset + 1;
    while (buf[pos] !== 0x65) {
      const [val, next] = decode(buf, pos);
      list.push(val);
      pos = next;
    }
    return [list, pos + 1];
  }

  if (ch === 0x64) {
    // 'd' — dictionary
    const dict: BDict = new Map();
    let pos = offset + 1;
    while (buf[pos] !== 0x65) {
      const [key, kNext] = decode(buf, pos);
      const [val, vNext] = decode(buf, kNext);
      dict.set(DECODER.decode(key as Uint8Array), val);
      pos = vNext;
    }
    return [dict, pos + 1];
  }

  // byte string: <length>:<data>
  const colonIdx = buf.indexOf(0x3a, offset);
  const lenStr = DECODER.decode(buf.slice(offset, colonIdx));
  const len = parseInt(lenStr, 10);
  const start = colonIdx + 1;
  return [buf.slice(start, start + len), start + len];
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
