#!/usr/bin/env bash
# Deploy rustorrent source changes to the Synology NAS and rebuild the
# container image in-place.
#
# Usage:
#   scripts/deploy-to-nas.sh [--restart] [--dry-run]
#
# Flags:
#   --restart   After a successful build, recreate the rustorrent
#               container so the new image is actually used.
#   --dry-run   Show what would be copied; don't touch the NAS.
#
# The script intentionally uses `ssh + cat` rather than rsync because
# the Synology rsync daemon rejects publickey auth for this account.
# It also sets PATH explicitly because the non-interactive SSH shell
# on Synology does not inherit /usr/local/bin.
#
# Configure the target by editing HOST/REMOTE_DIR below or by setting
# NAS_HOST / NAS_REMOTE_DIR in the environment.

set -euo pipefail

HOST="${NAS_HOST:-nas}"
REMOTE_DIR="${NAS_REMOTE_DIR:-rustorrent}"
RESTART=0
DRY_RUN=0

for arg in "$@"; do
    case "$arg" in
        --restart) RESTART=1 ;;
        --dry-run) DRY_RUN=1 ;;
        -h|--help)
            sed -n '2,19p' "$0" | sed 's/^# \{0,1\}//'
            exit 0
            ;;
        *)
            echo "unknown flag: $arg" >&2
            exit 2
            ;;
    esac
done

# Resolve repo root (script lives in scripts/, repo root is one level up).
cd "$(dirname "$0")/.."
REPO_ROOT="$(pwd)"

# Files that matter for a deploy: Rust source, Cargo manifests, frontend
# source, Dockerfile, docker-compose.  Skip target/, node_modules/,
# .worktrees/, and other build outputs.
#
# The remote is expected to already have a full checkout — we only copy
# what has changed locally versus the remote.
SYNC_INCLUDES=(
    "Cargo.toml"
    "Cargo.lock"
    "Dockerfile"
    "docker-compose.yml"
    "src"
    "benches"
    "crates"
    "frontend/src"
    "frontend/public"
    "frontend/package.json"
    "frontend/pnpm-lock.yaml"
    "frontend/svelte.config.js"
    "frontend/tsconfig.app.json"
    "frontend/tsconfig.json"
    "frontend/vite.config.ts"
    "frontend/index.html"
    "frontend/login.html"
)

# ── Remote helpers ────────────────────────────────────────────────────

# Synology's non-login SSH shell has a minimal PATH.  Every docker
# invocation must prepend /usr/local/bin.
remote() {
    ssh -o ConnectTimeout=10 "$HOST" "export PATH=\$PATH:/usr/local/bin; $*"
}

# Push a single file via cat — rsync is unavailable.
push_file() {
    local src="$1"
    local dst="$2"
    if (( DRY_RUN )); then
        printf '  (dry-run) %s → %s:%s\n' "$src" "$HOST" "$dst"
        return
    fi
    # Ensure the parent dir exists remotely, then stream.
    ssh "$HOST" "mkdir -p \"$(dirname "$dst")\" && cat > \"$dst\"" < "$src"
}

# md5sum helper that works on both Linux and macOS.
md5_of() {
    if command -v md5sum >/dev/null 2>&1; then
        md5sum "$1" | awk '{print $1}'
    else
        md5 -q "$1"
    fi
}

# ── Preflight ─────────────────────────────────────────────────────────

echo "==> Deploying from $REPO_ROOT to $HOST:$REMOTE_DIR"

echo "==> Checking SSH connectivity"
if ! remote 'true' >/dev/null 2>&1; then
    echo "ssh $HOST failed — check ~/.ssh/config and network" >&2
    exit 1
fi

echo "==> Checking Docker on remote"
if ! remote 'docker --version' >/dev/null 2>&1; then
    echo "docker not found on $HOST — Synology ContainerManager may be stopped" >&2
    exit 1
fi

# ── Compare checksums and push only changed files ────────────────────

echo "==> Collecting local file list"
LOCAL_FILES=()
while IFS= read -r -d '' local_file; do
    LOCAL_FILES+=("$local_file")
done < <(
    # Build the find command covering the SYNC_INCLUDES whitelist.
    for p in "${SYNC_INCLUDES[@]}"; do
        if [[ -f "$REPO_ROOT/$p" ]]; then
            printf '%s\0' "$REPO_ROOT/$p"
        elif [[ -d "$REPO_ROOT/$p" ]]; then
            # Skip build artefacts inside the included trees.
            # Anchor the .worktrees exclusion to $REPO_ROOT so it only
            # filters secondary worktrees nested inside the main
            # checkout — not the script's own ancestor directories
            # when deploy is run from inside a worktree.
            find "$REPO_ROOT/$p" -type f \
                -not -path '*/target/*' \
                -not -path '*/node_modules/*' \
                -not -path '*/dist/*' \
                -not -path "$REPO_ROOT/.worktrees/*" \
                -print0
        fi
    done
)

echo "==> Computing local checksums (${#LOCAL_FILES[@]} files)"
declare -A LOCAL_MD5
for local_file in "${LOCAL_FILES[@]}"; do
    LOCAL_MD5["$local_file"]="$(md5_of "$local_file")"
done

echo "==> Fetching remote checksums in one round-trip"
# Build the list of remote paths to md5, then run a single remote md5sum
# call.  Much faster than one SSH invocation per file.
REMOTE_PATHS=()
for local_file in "${LOCAL_FILES[@]}"; do
    rel="${local_file#"$REPO_ROOT/"}"
    REMOTE_PATHS+=("$REMOTE_DIR/$rel")
done

declare -A REMOTE_MD5
# `md5sum -- file1 file2 ...` handles missing files gracefully if we add
# 2>/dev/null.  The output format is "<hash>  <path>".
remote_output="$(remote "md5sum -- $(printf '%q ' "${REMOTE_PATHS[@]}") 2>/dev/null" || true)"
while IFS= read -r line; do
    [[ -z "$line" ]] && continue
    hash="${line%% *}"
    # Path starts after the hash and 2 spaces.
    path="${line#*  }"
    REMOTE_MD5["$path"]="$hash"
done <<< "$remote_output"

echo "==> Diffing"
CHANGED=()
for local_file in "${LOCAL_FILES[@]}"; do
    rel="${local_file#"$REPO_ROOT/"}"
    remote_path="$REMOTE_DIR/$rel"
    if [[ "${LOCAL_MD5[$local_file]}" != "${REMOTE_MD5[$remote_path]:-}" ]]; then
        CHANGED+=("$rel")
    fi
done

if [[ ${#CHANGED[@]} -eq 0 ]]; then
    echo "==> No file changes — skipping upload"
else
    echo "==> Pushing ${#CHANGED[@]} changed file(s):"
    for rel in "${CHANGED[@]}"; do
        echo "  $rel"
        push_file "$REPO_ROOT/$rel" "$REMOTE_DIR/$rel"
    done
fi

if (( DRY_RUN )); then
    echo "==> Dry run complete (no build, no restart)"
    exit 0
fi

# ── Rebuild image ─────────────────────────────────────────────────────

echo "==> Building rustorrent image on $HOST (this takes ~15 min)"
remote "cd \"$REMOTE_DIR\" && docker-compose build rustorrent"

# ── Optional: recreate the running container ──────────────────────────

if (( RESTART )); then
    echo "==> Recreating rustorrent container"
    # docker stop on a busy rustorrent can take 30–60 s because it
    # flushes 2 000+ torrent states to the DB.  Use a generous
    # timeout.  Once it's down, `up -d` pulls the image we just built.
    remote "cd \"$REMOTE_DIR\" && docker-compose stop -t 90 rustorrent && docker-compose up -d rustorrent"

    echo "==> Waiting for container to come up"
    for _ in $(seq 1 30); do
        if remote "curl -s -o /dev/null -w '%{http_code}' http://localhost:8085/login | grep -q '^200\\|^303'"; then
            echo "==> rustorrent is responding on :8085"
            exit 0
        fi
        sleep 2
    done
    echo "WARN: container started but web UI isn't responding yet — check docker logs" >&2
    exit 1
fi

echo "==> Done.  Re-run with --restart to swap the running container."
