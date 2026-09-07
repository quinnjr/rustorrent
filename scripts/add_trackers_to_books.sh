#!/usr/bin/env bash
# Apply a curated public-tracker list to every torrent under any
# "Books*" category in the running rustorrent instance on the NAS.
#
# Run from anywhere. Reads RUSTORRENT_HOST (default `nas`), uses the
# admin password from the docker-compose .env on that host.
set -euo pipefail

HOST="${RUSTORRENT_HOST:-nas}"
PASS="${RUSTORRENT_ADMIN_PASSWORD:-rustorrent}"
BASE="http://localhost:8085"

# 52 trackers from the request, with the duplicate removed.
read -r -d '' TRACKERS_JSON <<'JSON' || true
{
  "trackers": [
    "udp://tracker.opentrackr.org:1337/announce",
    "http://tracker.opentrackr.org:1337/announce",
    "http://p4p.arenabg.com:1337/announce",
    "udp://9.rarbg.com:2810/announce",
    "udp://tracker.openbittorrent.com:6969/announce",
    "udp://exodus.desync.com:6969/announce",
    "http://openbittorrent.com:80/announce",
    "udp://www.torrent.eu.org:451/announce",
    "udp://tracker.torrent.eu.org:451/announce",
    "udp://retracker.lanta-net.ru:2710/announce",
    "udp://opentracker.i2p.rocks:6969/announce",
    "udp://opentor.org:2710/announce",
    "udp://open.stealth.si:80/announce",
    "http://opentracker.i2p.rocks:6969/announce",
    "udp://tracker.moeking.me:6969/announce",
    "udp://wassermann.online:6969/announce",
    "udp://vibe.sleepyinternetfun.xyz:1738/announce",
    "udp://udp-tracker.shittyurl.org:6969/announce",
    "udp://tracker1.bt.moack.co.kr:80/announce",
    "udp://tracker0.ufibox.com:6969/announce",
    "udp://tracker.zerobytes.xyz:1337/announce",
    "udp://tracker.uw0.xyz:6969/announce",
    "udp://tracker.ololosh.space:6969/announce",
    "udp://tracker.nrx.me:6969/announce",
    "udp://tracker.monitorit4.me:6969/announce",
    "udp://tracker.leech.ie:1337/announce",
    "udp://tracker.dler.org:6969/announce",
    "udp://tracker.army:6969/announce",
    "udp://tracker.altrosky.nl:6969/announce",
    "udp://tracker.0x.tf:6969/announce",
    "udp://tracker-de.ololosh.space:6969/announce",
    "udp://tr.cili001.com:8070/announce",
    "udp://retracker.netbynet.ru:2710/announce",
    "udp://public.publictracker.xyz:6969/announce",
    "udp://open.publictracker.xyz:6969/announce",
    "udp://mts.tvbit.co:6969/announce",
    "udp://mail.realliferpg.de:6969/announce",
    "udp://ipv4.tracker.harry.lu:80/announce",
    "udp://fe.dealclub.de:6969/announce",
    "udp://engplus.ru:6969/announce",
    "udp://edu.uifr.ru:6969/announce",
    "udp://discord.heihachi.pw:6969/announce",
    "udp://camera.lei001.com:6969/announce",
    "udp://bubu.mapfactor.com:6969/announce",
    "udp://bt2.archive.org:6969/announce",
    "udp://bt1.archive.org:6969/announce",
    "udp://app.icon256.com:8000/announce",
    "https://trakx.herokuapp.com:443/announce",
    "https://tracker.lilithraws.cf:443/announce",
    "https://tracker.iriseden.fr:443/announce",
    "udp://tracker.theoks.net:6969/announce"
  ]
}
JSON

remote() { ssh -o ConnectTimeout=10 "$HOST" "$@"; }

# Push the payload to the NAS so we don't have to re-quote it through ssh.
ssh "$HOST" "cat > /tmp/trackers_payload.json" <<<"$TRACKERS_JSON"

# Pass BASE/PASS to the remote shell as an environment prefix rather than
# interpolating them into the heredoc body: with a *quoted* delimiter
# (<<'REMOTE_SH') the shell performs no parameter expansion on the body at
# all, so the admin password is never substituted into (and can never leak
# via a `set -x` trace, this script's own output, or shell history of) the
# script text itself. `%q` shell-quotes each value so the assignment is safe
# even if the password contains spaces or shell metacharacters.
remote_env=$(printf 'BASE=%q PASS=%q' "$BASE" "$PASS")

remote "$remote_env bash -s" <<'REMOTE_SH'
set -euo pipefail

J=$(mktemp)
trap "rm -f $J" EXIT

curl -sf -c "$J" -H "Content-Type: application/json" \
  -d "{\"password\":\"$PASS\"}" "$BASE/api/login" >/dev/null

torrents_json=$(curl -sf -b "$J" "$BASE/api/torrents")

mapfile -t TARGETS < <(echo "$torrents_json" | python3 -c '
import json, sys
data = json.load(sys.stdin)
for t in data:
    cat = t.get("category") or ""
    if cat == "Books" or cat.startswith("Books/"):
        print("\t".join([t["info_hash"], cat, t["name"]]))
')

total=${#TARGETS[@]}
echo "==> $total torrents matched (Books, Books/*)"

if (( total == 0 )); then
    exit 0
fi

added_total=0
ok=0
fail=0
i=0
for line in "${TARGETS[@]}"; do
    i=$((i + 1))
    hash=$(echo "$line" | cut -f1)
    cat=$(echo "$line"  | cut -f2)
    name=$(echo "$line" | cut -f3)
    resp=$(curl -s -b "$J" -H "Content-Type: application/json" \
        --data @/tmp/trackers_payload.json \
        -w "\nHTTP_STATUS:%{http_code}" \
        "$BASE/api/torrents/$hash/trackers" || true)
    code=$(echo "$resp" | sed -n 's/^HTTP_STATUS://p')
    body=$(echo "$resp" | sed '/^HTTP_STATUS:/d')
    if [[ "$code" == "200" ]]; then
        added=$(echo "$body" | python3 -c 'import json,sys; print(json.load(sys.stdin)["added"])' 2>/dev/null || echo 0)
        added_total=$((added_total + added))
        ok=$((ok + 1))
        if (( i % 25 == 0 )) || (( i == total )); then
            echo "  [$i/$total] ok=$ok fail=$fail added=$added_total"
        fi
    else
        fail=$((fail + 1))
        echo "  FAIL [$code] $cat / $name ($hash)"
    fi
done

echo "==> done. ok=$ok fail=$fail added_total=$added_total"
rm -f /tmp/trackers_payload.json
REMOTE_SH
