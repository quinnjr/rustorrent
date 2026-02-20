#!/usr/bin/env python3
"""
Bulk-load completed .torrent files into Rustorrent.

For each .torrent file in the completed directory:
  1. Parse the bencode to extract the torrent name
  2. Search category directories for matching content on disk
  3. Upload to the Rustorrent API with the correct category & save_path
  4. Optionally trigger full hash verification

Usage:
  python3 bulk_load_completed.py [--verify] [--dry-run] [--limit N]
"""

import os
import sys
import json
import time
import hashlib
import argparse
from pathlib import Path
from urllib.request import Request, urlopen
from urllib.error import HTTPError, URLError
from urllib.parse import quote

# ── Configuration ────────────────────────────────────────────────
API_BASE = "http://localhost:8085"
DOWNLOADS_ROOT = "/volume1/homes/rath/Downloads"
TORRENT_DIR = os.path.join(DOWNLOADS_ROOT, "torrents", "completed")

# Category directories to search (order matters for priority)
CATEGORIES = [
    "Anime", "Hentai", "JAV", "Books", "Comics", "Applications",
    "Music", "TV", "Games", "Movies", "Porn", "Software", "Linux",
]

# ── Bencode decoder ──────────────────────────────────────────────

class BencodeError(Exception):
    pass

def bdecode(data, idx=0):
    """Decode a bencoded value starting at idx. Returns (value, next_idx)."""
    if idx >= len(data):
        raise BencodeError("Unexpected end of data")

    ch = data[idx:idx+1]

    if ch == b'i':  # integer
        end = data.index(b'e', idx + 1)
        return int(data[idx+1:end]), end + 1

    elif ch == b'l':  # list
        result = []
        idx += 1
        while data[idx:idx+1] != b'e':
            val, idx = bdecode(data, idx)
            result.append(val)
        return result, idx + 1

    elif ch == b'd':  # dictionary
        result = {}
        idx += 1
        while data[idx:idx+1] != b'e':
            key, idx = bdecode(data, idx)
            if isinstance(key, bytes):
                key = key.decode('utf-8', errors='replace')
            val, idx = bdecode(data, idx)
            result[key] = val
        return result, idx + 1

    elif ch.isdigit() or ch == b'0':  # string
        colon = data.index(b':', idx)
        length = int(data[idx:colon])
        start = colon + 1
        return data[start:start + length], start + length

    else:
        raise BencodeError(f"Invalid bencode at position {idx}: {ch!r}")


def bencode_value(val):
    """Encode a single value to bencode bytes (for info_hash computation)."""
    if isinstance(val, int):
        return b'i' + str(val).encode() + b'e'
    elif isinstance(val, bytes):
        return str(len(val)).encode() + b':' + val
    elif isinstance(val, str):
        encoded = val.encode('utf-8')
        return str(len(encoded)).encode() + b':' + encoded
    elif isinstance(val, list):
        return b'l' + b''.join(bencode_value(v) for v in val) + b'e'
    elif isinstance(val, dict):
        items = sorted(val.items(), key=lambda x: x[0].encode('utf-8') if isinstance(x[0], str) else x[0])
        result = b'd'
        for k, v in items:
            result += bencode_value(k if isinstance(k, bytes) else k.encode('utf-8'))
            result += bencode_value(v)
        result += b'e'
        return result
    else:
        raise BencodeError(f"Cannot bencode type {type(val)}")


def extract_raw_info(data):
    """Extract the raw bytes of the info dict for SHA1 hashing."""
    decoded, _ = bdecode(data)
    if not isinstance(decoded, dict) or 'info' not in decoded:
        return None, None

    # Find the info dict boundaries in the raw data
    # Search for the key "info" in the bencoded data
    info_key = b'4:info'
    pos = data.find(info_key)
    if pos < 0:
        return decoded, None

    info_start = pos + len(info_key)
    # Parse from info_start to find the end
    _, info_end = bdecode(data, info_start)
    raw_info = data[info_start:info_end]

    info_hash = hashlib.sha1(raw_info).hexdigest()
    return decoded, info_hash


def parse_torrent(filepath):
    """Parse a .torrent file and return (name, info_hash, decoded_dict)."""
    try:
        with open(filepath, 'rb') as f:
            data = f.read()

        decoded, info_hash = extract_raw_info(data)
        if decoded is None or 'info' not in decoded:
            return None, None, None

        info = decoded['info']
        name = info.get('name', b'')
        if isinstance(name, bytes):
            name = name.decode('utf-8', errors='replace')

        return name, info_hash, decoded
    except Exception as e:
        return None, None, None


def find_content_location(name):
    """
    Search category directories for content matching the torrent name.
    Returns (category, full_path) or (None, None).
    """
    for cat in CATEGORIES:
        cat_dir = os.path.join(DOWNLOADS_ROOT, cat)
        candidate = os.path.join(cat_dir, name)
        if os.path.exists(candidate):
            return cat, cat_dir
    
    # Also check the root Downloads dir (uncategorized)
    candidate = os.path.join(DOWNLOADS_ROOT, name)
    if os.path.exists(candidate):
        return None, DOWNLOADS_ROOT
    
    return None, None


def get_loaded_hashes():
    """Fetch info hashes of already-loaded torrents from the API."""
    try:
        req = Request(f"{API_BASE}/api/torrents")
        resp = urlopen(req, timeout=10)
        torrents = json.loads(resp.read())
        return set(t['info_hash'] for t in torrents)
    except Exception as e:
        print(f"  WARNING: Could not fetch loaded torrents: {e}")
        return set()


def upload_torrent(torrent_path, category=None, save_path=None):
    """Upload a .torrent file to the API. Returns (success, info_hash, message)."""
    import mimetypes
    boundary = '----PythonBulkLoad' + str(int(time.time()))

    body = b''

    # Add torrent file
    with open(torrent_path, 'rb') as f:
        file_data = f.read()

    body += f'--{boundary}\r\n'.encode()
    body += f'Content-Disposition: form-data; name="torrent"; filename="{os.path.basename(torrent_path)}"\r\n'.encode()
    body += b'Content-Type: application/x-bittorrent\r\n\r\n'
    body += file_data
    body += b'\r\n'

    # Add category
    if category:
        body += f'--{boundary}\r\n'.encode()
        body += b'Content-Disposition: form-data; name="category"\r\n\r\n'
        body += category.encode()
        body += b'\r\n'

    # Add save_path override
    if save_path:
        body += f'--{boundary}\r\n'.encode()
        body += b'Content-Disposition: form-data; name="save_path"\r\n\r\n'
        body += save_path.encode()
        body += b'\r\n'

    body += f'--{boundary}--\r\n'.encode()

    req = Request(
        f"{API_BASE}/api/torrents",
        data=body,
        method='POST',
    )
    req.add_header('Content-Type', f'multipart/form-data; boundary={boundary}')

    try:
        resp = urlopen(req, timeout=30)
        result = json.loads(resp.read())
        return True, result.get('info_hash', ''), result.get('message', 'OK')
    except HTTPError as e:
        err_body = e.read().decode('utf-8', errors='replace')
        return False, '', err_body
    except Exception as e:
        return False, '', str(e)


def verify_torrent(info_hash):
    """Trigger full hash verification for a torrent."""
    try:
        req = Request(
            f"{API_BASE}/api/torrents/{info_hash}/verify",
            method='POST',
            data=b'',
        )
        resp = urlopen(req, timeout=300)
        result = json.loads(resp.read())
        return result
    except HTTPError as e:
        return {"error": e.read().decode('utf-8', errors='replace')}
    except Exception as e:
        return {"error": str(e)}


def recheck_torrent(info_hash):
    """Quick recheck for a torrent."""
    try:
        req = Request(
            f"{API_BASE}/api/torrents/{info_hash}/recheck",
            method='POST',
            data=b'',
        )
        resp = urlopen(req, timeout=30)
        result = json.loads(resp.read())
        return result
    except HTTPError as e:
        return {"error": e.read().decode('utf-8', errors='replace')}
    except Exception as e:
        return {"error": str(e)}


def main():
    parser = argparse.ArgumentParser(description="Bulk-load completed torrents")
    parser.add_argument('--verify', action='store_true',
                        help='Run full hash verification after loading')
    parser.add_argument('--dry-run', action='store_true',
                        help='Only show what would be done')
    parser.add_argument('--limit', type=int, default=0,
                        help='Limit number of torrents to process (0=all)')
    parser.add_argument('--skip-existing', action='store_true', default=True,
                        help='Skip torrents already loaded (default: true)')
    args = parser.parse_args()

    print(f"=== Rustorrent Bulk Loader ===")
    print(f"Torrent dir: {TORRENT_DIR}")
    print(f"Downloads root: {DOWNLOADS_ROOT}")
    print(f"Categories: {', '.join(CATEGORIES)}")
    print()

    # Get list of .torrent files
    torrent_files = sorted([
        f for f in os.listdir(TORRENT_DIR)
        if f.endswith('.torrent')
    ])
    print(f"Found {len(torrent_files)} .torrent files")

    # Get already loaded hashes
    loaded_hashes = get_loaded_hashes()
    print(f"Already loaded: {len(loaded_hashes)} torrents")
    print()

    stats = {
        'total': 0,
        'found_on_disk': 0,
        'not_found': 0,
        'already_loaded': 0,
        'uploaded': 0,
        'upload_failed': 0,
        'verified': 0,
        'verify_failed': 0,
        'parse_failed': 0,
    }

    uploaded_hashes = []

    limit = args.limit if args.limit > 0 else len(torrent_files)

    for i, tf in enumerate(torrent_files[:limit]):
        stats['total'] += 1
        torrent_path = os.path.join(TORRENT_DIR, tf)

        # Parse torrent
        name, info_hash, decoded = parse_torrent(torrent_path)
        if not name or not info_hash:
            stats['parse_failed'] += 1
            continue

        # Skip if already loaded
        if args.skip_existing and info_hash in loaded_hashes:
            stats['already_loaded'] += 1
            continue

        # Find content on disk
        category, save_dir = find_content_location(name)
        if save_dir is None:
            stats['not_found'] += 1
            continue

        stats['found_on_disk'] += 1

        # Map host path to container path (/volume1/homes/rath/Downloads -> /downloads)
        container_save_path = save_dir.replace(DOWNLOADS_ROOT, "/downloads")

        cat_display = category or "(root)"
        if args.dry_run:
            print(f"  [{i+1}/{limit}] WOULD LOAD: {name[:60]}  →  {cat_display} ({container_save_path})")
            continue

        # Upload
        ok, uploaded_hash, msg = upload_torrent(
            torrent_path,
            category=category,
            save_path=container_save_path,
        )

        if ok:
            stats['uploaded'] += 1
            uploaded_hashes.append(uploaded_hash)
            loaded_hashes.add(info_hash)  # avoid re-upload
            if (stats['uploaded'] % 25) == 0 or stats['uploaded'] <= 5:
                print(f"  [{stats['uploaded']}] Loaded: {name[:55]}  →  {cat_display}")
        else:
            if 'already added' in msg.lower() or 'already' in msg.lower():
                stats['already_loaded'] += 1
            else:
                stats['upload_failed'] += 1
                if stats['upload_failed'] <= 10:
                    print(f"  FAIL: {name[:55]} — {msg[:60]}")

        # Small delay to avoid hammering
        if stats['uploaded'] % 50 == 0 and stats['uploaded'] > 0:
            time.sleep(0.5)

    print()
    print(f"=== Upload Summary ===")
    print(f"  Total processed:  {stats['total']}")
    print(f"  Found on disk:    {stats['found_on_disk']}")
    print(f"  Not on disk:      {stats['not_found']}")
    print(f"  Already loaded:   {stats['already_loaded']}")
    print(f"  Parse failures:   {stats['parse_failed']}")
    print(f"  Uploaded:         {stats['uploaded']}")
    print(f"  Upload failures:  {stats['upload_failed']}")

    # Verification phase
    if args.verify and uploaded_hashes and not args.dry_run:
        print()
        print(f"=== Verifying {len(uploaded_hashes)} torrents ===")
        for i, h in enumerate(uploaded_hashes):
            result = recheck_torrent(h)
            if 'error' not in result:
                stats['verified'] += 1
            else:
                stats['verify_failed'] += 1
            if (i + 1) % 50 == 0:
                print(f"  Rechecked {i+1}/{len(uploaded_hashes)}...")

        print(f"  Verified: {stats['verified']}, Failed: {stats['verify_failed']}")

    print()
    print("Done!")


if __name__ == '__main__':
    main()
