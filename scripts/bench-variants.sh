#!/bin/sh
# Memory check of image variant making: runs the image in Docker with a
# 256 MiB memory limit (no swap), uploads a 40 megapixel JPEG through the
# API, waits until the background worker has made its WebP variants and
# reports the peak memory of the container.
#
#   docker build -t featherpost:bench .
#   sh scripts/bench-variants.sh --image featherpost:bench [--jpeg FILE]
#
# Without --jpeg the test picture (7744 x 5164, just under the 40 MP decode
# budget) is written by `cargo run --example bench_jpeg`.
#
# Three numbers are printed:
#   - peak RSS of the fpost process (VmHWM in /proc, read from a sidecar
#     container that shares its PID namespace): the main figure;
#   - the container cgroup's memory.peak (the whole container, page cache
#     included), when the kernel offers it;
#   - the highest `docker stats` sample (sampled about once a second, so it
#     can miss a short peak).
# The script fails if the container was killed for memory, if the variants
# do not appear within 5 minutes, or if the peak RSS reaches 256 MiB; it
# warns when the peak is over 200 MiB (the target that leaves room for
# requests, see docs/benchmarks.md).
#
# Needs on the host: docker, curl, python3 (JSON and the free port) and,
# without --jpeg, cargo. The sidecar reads use the alpine:3.22 image.

set -eu

# A fixed 64-hex test secret and password; never use them outside this script.
SECRET=0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef
USERNAME=bench
PASSWORD='bench password for variants'
LIMIT_MIB=256
WARN_MIB=200
# A small image with a shell and cat, for the sidecar reads.
SIDECAR=alpine:3.22

usage() {
    echo "usage: $0 --image IMAGE [--jpeg FILE]" >&2
    exit 2
}

IMAGE=
JPEG=
while [ $# -gt 0 ]; do
    case $1 in
        --image) [ $# -ge 2 ] || usage; IMAGE=$2; shift 2 ;;
        --jpeg) [ $# -ge 2 ] || usage; JPEG=$2; shift 2 ;;
        *) usage ;;
    esac
done
[ -n "$IMAGE" ] || usage

ROOT=$(cd "$(dirname "$0")/.." && pwd)
# Inside the repo, not the system temp dir (see smoke-modes.sh: Docker on
# macOS shares only the home folder with its VM).
mkdir -p "$ROOT/target"
WORK=$(mktemp -d "$ROOT/target/bench-variants.XXXXXX")
CONTAINER="fp-bench-variants-$$"
VOLUME="fp-bench-variants-$$"
STATS_PID=

cleanup() {
    if [ -n "$STATS_PID" ]; then
        kill "$STATS_PID" 2>/dev/null || true
        wait "$STATS_PID" 2>/dev/null || true
    fi
    docker rm -f "$CONTAINER" >/dev/null 2>&1 || true
    docker volume rm -f "$VOLUME" >/dev/null 2>&1 || true
    rm -rf "$WORK"
}
trap cleanup EXIT
trap 'exit 1' INT TERM

fail() {
    echo "FAIL $1" >&2
    docker logs "$CONTAINER" 2>&1 | tail -n 40 >&2 || true
    exit 1
}

if [ -z "$JPEG" ]; then
    JPEG="$WORK/40mp.jpg"
    (cd "$ROOT" && cargo run --quiet --locked --example bench_jpeg -- "$JPEG")
fi
echo "test picture: $JPEG ($(wc -c <"$JPEG" | tr -d ' ') bytes)"

PORT=$(python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
BASE="http://127.0.0.1:$PORT"

# A named volume: it starts as the image's /data, owned by the nonroot user.
docker volume create "$VOLUME" >/dev/null
printf '%s\n' "$PASSWORD" | docker run --rm -i -v "$VOLUME:/data" \
    -e "SESSION_SECRET=$SECRET" "$IMAGE" create-admin --username "$USERNAME" >/dev/null

docker run -d --name "$CONTAINER" --memory "${LIMIT_MIB}m" --memory-swap "${LIMIT_MIB}m" \
    -p "127.0.0.1:$PORT:3000" -v "$VOLUME:/data" \
    -e DEPLOY_MODE=local -e "SESSION_SECRET=$SECRET" "$IMAGE" >/dev/null

i=0
until curl -fsS -o /dev/null "$BASE/healthz" 2>/dev/null; do
    i=$((i + 1))
    [ "$i" -le 60 ] || fail "server did not become healthy"
    sleep 1
done

# proc_field NAME: a field of /proc/<fpost>/status, in KiB.
proc_field() {
    docker run --rm --pid "container:$CONTAINER" "$SIDECAR" \
        awk -v f="$1:" '$1 == f { print $2 }' /proc/1/status
}
echo "idle RSS: $(($(proc_field VmRSS) / 1024)) MiB"

# Sample `docker stats` in the background until the end.
: >"$WORK/stats.txt"
(
    while :; do
        docker stats --no-stream --format '{{.MemUsage}}' "$CONTAINER" >>"$WORK/stats.txt" 2>/dev/null || exit 0
    done
) &
STATS_PID=$!

# Sign in: the form's CSRF token is also in the cookie jar.
JAR="$WORK/cookies.txt"
curl -fsS -c "$JAR" -H "Host: localhost" "$BASE/admin/login" >/dev/null
csrf() { awk '$6 == "fp_csrf" { print $7 }' "$JAR" | tail -n 1; }
curl -fsS -o /dev/null -b "$JAR" -c "$JAR" -H "Host: localhost" -H "Origin: http://localhost" \
    --data-urlencode "_csrf=$(csrf)" --data-urlencode "username=$USERNAME" \
    --data-urlencode "password=$PASSWORD" "$BASE/admin/login"

START=$(date +%s)
status=$(curl -sS -o "$WORK/upload.json" -w '%{http_code}' -b "$JAR" \
    -H "Host: localhost" -H "Origin: http://localhost" -H "X-CSRF-Token: $(csrf)" \
    -F "file=@$JPEG;type=image/jpeg;filename=bench.jpg" "$BASE/api/v1/media")
[ "$status" = "201" ] || fail "upload answered $status: $(cat "$WORK/upload.json")"
ID=$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["id"])' "$WORK/upload.json")
echo "uploaded: media $ID"

# The item's thumb_url becomes the 640 px variant once the worker is done.
i=0
while :; do
    curl -fsS -o "$WORK/list.json" -b "$JAR" -H "Host: localhost" "$BASE/api/v1/media" \
        || fail "server stopped answering"
    ready=$(python3 -c '
import json, sys
items = {i["id"]: i for i in json.load(open(sys.argv[1]))["items"]}
item = items.get(int(sys.argv[2]))
print("yes" if item and item["thumb_url"] != item["url"] else "no")' "$WORK/list.json" "$ID")
    [ "$ready" = "yes" ] && break
    [ "$(docker inspect -f '{{.State.OOMKilled}}' "$CONTAINER")" = "false" ] \
        || fail "the container was killed for memory"
    i=$((i + 1))
    [ "$i" -le 300 ] || fail "no variants after 5 minutes"
    sleep 1
done
echo "variants made in about $(($(date +%s) - START)) s"

[ "$(docker inspect -f '{{.State.OOMKilled}}' "$CONTAINER")" = "false" ] \
    || fail "the container was killed for memory"

kill "$STATS_PID" 2>/dev/null || true
wait "$STATS_PID" 2>/dev/null || true
STATS_PID=

HWM_KIB=$(proc_field VmHWM)
echo "peak RSS (VmHWM): $((HWM_KIB / 1024)) MiB"

ID_FULL=$(docker inspect -f '{{.Id}}' "$CONTAINER")
PEAK=$(docker run --rm --cgroupns host -v /sys/fs/cgroup:/cg:ro "$SIDECAR" sh -c "
    for d in /cg/docker/$ID_FULL /cg/system.slice/docker-$ID_FULL.scope; do
        [ -r \$d/memory.peak ] && { cat \$d/memory.peak; exit 0; }
    done; echo none")
if [ "$PEAK" = "none" ]; then
    echo "cgroup memory.peak: not available"
else
    echo "cgroup memory.peak: $((PEAK / 1048576)) MiB"
fi

# `docker stats` prints e.g. "153.2MiB / 256MiB"; keep the largest first number.
python3 -c '
import re, sys
units = {"B": 1 / 1048576, "KiB": 1 / 1024, "MiB": 1, "GiB": 1024}
best = 0.0
for line in open(sys.argv[1]):
    m = re.match(r"\s*([\d.]+)(B|KiB|MiB|GiB)", line)
    if m:
        best = max(best, float(m.group(1)) * units[m.group(2)])
print("highest docker stats sample: %.1f MiB" % best)' "$WORK/stats.txt"

if [ "$HWM_KIB" -gt $((WARN_MIB * 1024)) ]; then
    echo "WARNING peak RSS is over the $WARN_MIB MiB target" >&2
fi
if [ "$HWM_KIB" -ge $((LIMIT_MIB * 1024)) ]; then
    echo "FAIL peak RSS is not under $LIMIT_MIB MiB" >&2
    exit 1
fi
echo "variant memory check OK (limit $LIMIT_MIB MiB)"
