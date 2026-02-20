#!/usr/bin/env python3
"""
Fix torrents whose save_path points to the wrong location.

For every Queued / Downloading / Paused torrent whose content exists on disk
but save_path is wrong:
  1. Pause it
  2. Search the Downloads tree for a directory or file matching the torrent name
  3. If found, update the torrent's category + save_path via the API
  4. Recheck the torrent so it sees the existing files
"""

import os
import sys
import json
import time
from urllib.request import Request, urlopen
from urllib.error import HTTPError

API = "http://localhost:8085"
DL_ROOT = "/volume1/homes/rath/Downloads"       # host path
DL_CONTAINER = "/downloads"                       # container path
CATEGORIES = [
    "Anime", "Hentai", "JAV", "Books", "Comics", "Applications",
    "Music", "TV", "Games", "Movies", "Porn", "Software", "Linux",
]


def api_get(path):
    r = urlopen(Request(API + path), timeout=15)
    return json.loads(r.read())


def api_post(path, data=None):
    body = json.dumps(data).encode() if data else b""
    req = Request(API + path, data=body, method="POST")
    if data:
        req.add_header("Content-Type", "application/json")
    try:
        r = urlopen(req, timeout=60)
        return json.loads(r.read())
    except HTTPError as e:
        return {"error": e.read().decode("utf-8", errors="replace")}


def api_put(path, data):
    body = json.dumps(data).encode()
    req = Request(API + path, data=body, method="PUT")
    req.add_header("Content-Type", "application/json")
    try:
        r = urlopen(req, timeout=15)
        return json.loads(r.read())
    except HTTPError as e:
        return {"error": e.read().decode("utf-8", errors="replace")}


def find_content(name):
    """
    Search the Downloads tree for a file or directory matching `name`.
    Returns (category, host_dir, container_dir) or (None, None, None).
    """
    # 1. Check each category directory
    for cat in CATEGORIES:
        cat_dir = os.path.join(DL_ROOT, cat)
        candidate = os.path.join(cat_dir, name)
        if os.path.exists(candidate):
            container = DL_CONTAINER + "/" + cat
            return cat, cat_dir, container

    # 2. Check root Downloads (uncategorized)
    candidate = os.path.join(DL_ROOT, name)
    if os.path.exists(candidate):
        return None, DL_ROOT, DL_CONTAINER

    # 3. Fuzzy: check inside category subdirectories (nested categories)
    for cat in CATEGORIES:
        cat_dir = os.path.join(DL_ROOT, cat)
        if not os.path.isdir(cat_dir):
            continue
        for sub in os.listdir(cat_dir):
            sub_path = os.path.join(cat_dir, sub)
            if os.path.isdir(sub_path):
                candidate = os.path.join(sub_path, name)
                if os.path.exists(candidate):
                    subcat = cat + "/" + sub
                    container = DL_CONTAINER + "/" + cat + "/" + sub
                    return subcat, sub_path, container

    return None, None, None


def main():
    dry_run = "--dry-run" in sys.argv

    print("=== Fetching torrents ===")
    torrents = api_get("/api/torrents")

    # Target ALL non-seeding, non-complete torrents
    active = [t for t in torrents
              if t["status"] in ("Queued", "Downloading", "Paused")]
    print(str(len(active)) + " torrents to fix (" + str(len(torrents)) + " total)")
    print()

    # --- Phase 1: Pause all active ones ---
    if not dry_run:
        print("=== Phase 1: Pausing all target torrents ===")
        paused = 0
        for t in active:
            if t["status"] != "Paused":
                result = api_post("/api/torrents/" + t["info_hash"] + "/pause")
                if "error" not in result:
                    paused += 1
        print("  Paused: " + str(paused))
        print()

    # --- Phase 2: Find content and fix paths ---
    print("=== Phase 2: Finding content and fixing save paths ===")

    stats = {"found": 0, "not_found": 0, "fixed": 0, "already_ok": 0,
             "fix_failed": 0}
    fixed_hashes = []

    for i, t in enumerate(active):
        name = t["name"]
        info_hash = t["info_hash"]
        current_path = t["save_path"]

        cat, host_dir, container_dir = find_content(name)

        if container_dir is None:
            stats["not_found"] += 1
            if stats["not_found"] <= 20:
                print("  NOT FOUND: " + name[:70])
            continue

        stats["found"] += 1

        # Check if already pointing to the right place
        if current_path == container_dir:
            stats["already_ok"] += 1
            fixed_hashes.append(info_hash)  # still recheck
            continue

        cat_display = cat if cat else "(root)"
        if dry_run:
            print("  WOULD FIX: " + name[:55] + "  " + current_path +
                  "  ->  " + container_dir)
            stats["fixed"] += 1
            continue

        # Update category + save_path
        payload = {"category": cat}
        result = api_put("/api/torrents/" + info_hash + "/category", payload)

        if "error" in result:
            stats["fix_failed"] += 1
            if stats["fix_failed"] <= 10:
                print("  FAIL: " + name[:55] + " — " + str(result.get("error",""))[:60])
        else:
            stats["fixed"] += 1
            fixed_hashes.append(info_hash)
            if stats["fixed"] <= 5 or stats["fixed"] % 50 == 0:
                print("  [" + str(stats["fixed"]) + "] Fixed: " +
                      name[:55] + "  ->  " + cat_display)

    print()
    print("=== Phase 2 Summary ===")
    print("  Found on disk:  " + str(stats["found"]))
    print("  Not found:      " + str(stats["not_found"]))
    print("  Fixed path:     " + str(stats["fixed"]))
    print("  Already OK:     " + str(stats["already_ok"]))
    print("  Fix failed:     " + str(stats["fix_failed"]))

    # --- Phase 3: Recheck all fixed torrents ---
    if fixed_hashes and not dry_run:
        print()
        print("=== Phase 3: Rechecking " + str(len(fixed_hashes)) +
              " fixed torrents ===")
        rechecked = 0
        recheck_fail = 0
        for i, h in enumerate(fixed_hashes):
            result = api_post("/api/torrents/" + h + "/recheck")
            if "error" not in result:
                rechecked += 1
            else:
                recheck_fail += 1
            if (i + 1) % 50 == 0:
                print("  Rechecked " + str(i + 1) + "/" +
                      str(len(fixed_hashes)) + "...")

        print("  Rechecked: " + str(rechecked) +
              ", Failed: " + str(recheck_fail))

    # --- Final status ---
    if not dry_run:
        print()
        print("=== Final Status ===")
        torrents = api_get("/api/torrents")
        statuses = {}
        for t in torrents:
            s = t["status"]
            statuses[s] = statuses.get(s, 0) + 1
        for s, n in sorted(statuses.items(), key=lambda x: -x[1]):
            print("  " + s + ": " + str(n))

    print()
    print("Done!")


if __name__ == "__main__":
    main()
