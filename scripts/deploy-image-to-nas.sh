#!/usr/bin/env bash
# Deploy the rustorrent image GitHub built (see .github/workflows/docker.yml)
# to the Synology NAS: pull it, then recreate both containers on it.
#
# Usage:
#   scripts/deploy-image-to-nas.sh [TAG]
#
#   TAG   Image tag to run (default: develop). Any tag the workflow
#         publishes works: develop, main, latest, 0.3.2, sha-2dc4748.
#
# Nothing is copied from this machine. The NAS checkout only supplies
# docker-compose.yml, which is refreshed from the matching GitHub ref so
# it never carries this machine's line endings; .env, the override file
# and other untracked NAS files are left alone.
#
# The image is private: the NAS needs a one-time
#   docker login ghcr.io -u <github user>
# with a token that has the read:packages scope.
#
# Configure the target with NAS_HOST / NAS_REMOTE_DIR, as for
# deploy-to-nas.sh.

set -euo pipefail

HOST="${NAS_HOST:-nas}"
REMOTE_DIR="${NAS_REMOTE_DIR:-rustorrent}"
TAG="${1:-develop}"
IMAGE="ghcr.io/quinnjr/rustorrent:$TAG"

case "$TAG" in
    -h|--help)
        sed -n '2,22p' "$0" | sed 's/^# \{0,1\}//'
        exit 0
        ;;
esac

# Synology's non-login SSH shell has a minimal PATH.
remote() {
    ssh -o ConnectTimeout=10 "$HOST" "export PATH=\$PATH:/usr/local/bin; cd \"$REMOTE_DIR\" && $*"
}

echo "==> Deploying $IMAGE to $HOST:$REMOTE_DIR"

if ! remote 'docker --version' >/dev/null 2>&1; then
    echo "ssh $HOST or docker on it failed — check ~/.ssh/config, the network and ContainerManager" >&2
    exit 1
fi

# The compose file from the ref the image came from. A version or sha tag
# has no matching branch, so those use develop's compose file.
case "$TAG" in
    main|latest) REF=main ;;
    *) REF=develop ;;
esac
echo "==> Refreshing docker-compose.yml from origin/$REF"
remote "git fetch -q origin && git checkout origin/$REF -- docker-compose.yml"

# Record the image in .env so a manual docker-compose on the NAS runs the
# same one instead of falling back to a local rustorrent:latest.
echo "==> Pinning RUSTORRENT_IMAGE=$IMAGE in .env"
remote "touch .env && grep -v '^RUSTORRENT_IMAGE=' .env > .env.tmp; echo 'RUSTORRENT_IMAGE=$IMAGE' >> .env.tmp && mv .env.tmp .env && chmod 600 .env"

echo "==> Pulling $IMAGE"
if ! remote "docker-compose pull rustorrent rustorrent-rss"; then
    echo "pull failed — is the NAS logged in to ghcr.io? (see the header of this script)" >&2
    exit 1
fi

# A busy rustorrent takes 30–60 s to flush torrent state on stop, past
# compose's default 10 s, so stop with a generous timeout before recreating.
echo "==> Recreating rustorrent and rustorrent-rss"
remote "docker-compose stop -t 90 rustorrent-rss rustorrent && docker-compose up -d --no-build rustorrent rustorrent-rss"

echo "==> Waiting for the web UI"
for _ in $(seq 1 30); do
    if remote "curl -s -o /dev/null -w '%{http_code}' http://localhost:8085/login | grep -q '^200\\|^303'"; then
        echo "==> rustorrent is responding on :8085"
        remote "docker ps --filter name=rustorrent --format '{{.Names}}  {{.Image}}  {{.Status}}'"
        exit 0
    fi
    sleep 2
done
echo "WARN: containers started but the web UI isn't responding yet — check docker logs" >&2
exit 1
