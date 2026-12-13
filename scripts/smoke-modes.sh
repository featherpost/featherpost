#!/bin/sh
# Smoke test of the three deployment modes (local, split, single), then
# `fpost theme check` on the starter theme (passes) and on a copy with
# a script added (refused).
#
#   sh scripts/smoke-modes.sh --image featherpost:ci            (docker run; CI)
#   sh scripts/smoke-modes.sh --binary target/debug/fpost  (no docker; local)
#
# Each mode is started with a fresh, empty data directory and the same checks
# run for both targets. Requests go to 127.0.0.1 with a `Host:` header, so no
# DNS is needed. The script stops at the first mismatch and exits non-zero.
#
# Before first-run setup there is no administrator, and the sign-in page
# still answers 200 in every mode where it is routed: it does not redirect.

set -eu

# A fixed 64-hex test secret; never use it outside this script.
SECRET=0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef

usage() {
    echo "usage: $0 --image IMAGE | --binary PATH" >&2
    exit 2
}

[ $# -eq 2 ] || usage
TARGET=$1
VALUE=$2
case $TARGET in
    --image | --binary) ;;
    *) usage ;;
esac

PORT=
PID=
CONTAINER=
DATA=
THEME_TMP=
WORK=$(mktemp -d)

stop_server() {
    if [ -n "$PID" ]; then
        kill "$PID" 2>/dev/null || true
        wait "$PID" 2>/dev/null || true
        PID=
    fi
    if [ -n "$CONTAINER" ]; then
        docker stop "$CONTAINER" >/dev/null 2>&1 || true
        docker rm -f "$CONTAINER" >/dev/null 2>&1 || true
        CONTAINER=
    fi
}

cleanup() {
    stop_server
    rm -rf "$WORK"
    if [ -n "$THEME_TMP" ]; then
        rm -rf "$THEME_TMP"
    fi
}
trap cleanup EXIT
trap 'exit 1' INT TERM

free_port() {
    python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])'
}

# start_server MODE [VAR=value ...]: run one server with the given environment.
start_server() {
    mode=$1
    shift
    PORT=$(free_port)
    DATA="$WORK/data-$mode"
    mkdir -p "$DATA"
    if [ "$TARGET" = "--image" ]; then
        CONTAINER="fp-smoke-$mode-$$"
        # Turn each VAR=value into a `-e VAR=value` pair for docker.
        count=$#
        while [ "$count" -gt 0 ]; do
            var=$1
            shift
            set -- "$@" -e "$var"
            count=$((count - 1))
        done
        # As the compose files run it: read-only root, a small /tmp in
        # memory, no capability, no privilege gain.
        docker run -d --name "$CONTAINER" -p "127.0.0.1:$PORT:3000" \
            --read-only --tmpfs /tmp:size=16m --cap-drop ALL \
            --security-opt no-new-privileges:true \
            -e "DEPLOY_MODE=$mode" -e "SESSION_SECRET=$SECRET" "$@" \
            "$VALUE" >/dev/null
    else
        env DEPLOY_MODE="$mode" SESSION_SECRET="$SECRET" DATA_DIR="$DATA" \
            BIND_ADDR="127.0.0.1:$PORT" LOG_FORMAT=json "$@" \
            "$VALUE" serve >"$WORK/$mode.log" 2>&1 &
        PID=$!
    fi
    i=0
    until curl -fsS -o /dev/null "http://127.0.0.1:$PORT/healthz" 2>/dev/null; do
        # Stop waiting as soon as the server is gone: its log says why.
        if ! server_running; then
            fail_with_logs "$mode" "server exited during startup"
        fi
        i=$((i + 1))
        if [ "$i" -gt 60 ]; then
            fail_with_logs "$mode" "server did not become healthy"
        fi
        sleep 1
    done
}

# server_running: true while the started binary or container is alive.
server_running() {
    if [ -n "$PID" ]; then
        kill -0 "$PID" 2>/dev/null
    else
        [ "$(docker inspect -f '{{.State.Running}}' "$CONTAINER" 2>/dev/null)" = "true" ]
    fi
}

# fail_with_logs MODE MESSAGE: print the server's log and stop the script.
fail_with_logs() {
    echo "FAIL [$1] $2" >&2
    if [ -n "$CONTAINER" ]; then
        docker logs "$CONTAINER" >&2 || true
    elif [ -f "$WORK/$1.log" ]; then
        cat "$WORK/$1.log" >&2
    fi
    exit 1
}

# check MODE HOST PATH STATUS [LOCATION_PATH]
check() {
    mode=$1 host=$2 path=$3 want=$4 want_location=${5:-}
    out=$(curl -sS -o /dev/null -w '%{http_code} %{redirect_url}' \
        -H "Host: $host" "http://127.0.0.1:$PORT$path")
    got=${out%% *}
    location=${out#* }
    if [ "$got" != "$want" ]; then
        echo "FAIL [$mode] $host$path: expected $want, got $got" >&2
        exit 1
    fi
    if [ -n "$want_location" ]; then
        case $location in
            *"$want_location") ;;
            *)
                echo "FAIL [$mode] $host$path: expected redirect to $want_location, got '$location'" >&2
                exit 1
                ;;
        esac
    fi
    echo "ok   [$mode] $host$path -> $got"
}

echo "== split =="
start_server split PUBLIC_HOST=blog.test ADMIN_HOST=admin.test PAGES_HOST=pages.test
check split blog.test / 200
check split blog.test /admin/login 404
check split admin.test / 303 /admin
check split admin.test /admin/login 200
check split other.test / 421
check split blog.test /healthz 200
stop_server

echo "== single =="
start_server single PUBLIC_HOST=blog.test
check single blog.test / 200
check single blog.test /admin/login 200
check single blog.test /feed.xml 200
check single blog.test /healthz 200
stop_server

echo "== local =="
start_server local
check local localhost / 200
check local localhost /admin/login 200
check local localhost /healthz 200
# An image must carry the real editor bundle, never the stub a build
# without Node embeds (a binary built locally may have the stub).
if [ "$TARGET" = "--image" ]; then
    for asset in admin.js editor.js editor.css import.js; do
        body=$(curl -fsS -H 'Host: localhost' "http://127.0.0.1:$PORT/admin/assets/$asset") ||
            fail_with_logs "local" "cannot fetch /admin/assets/$asset"
        if [ "${#body}" -lt 1000 ] || printf '%s' "$body" | grep -q 'bundle not built'; then
            fail_with_logs "local" "/admin/assets/$asset is the stub, not the built bundle"
        fi
    done
fi
stop_server

echo "all deployment modes OK"

# theme_check DIR WANT: run `theme check` on a theme folder, expect exit WANT.
theme_check() {
    dir=$1 want=$2
    set +e
    if [ "$TARGET" = "--image" ]; then
        docker run --rm -v "$dir:/theme:ro" "$VALUE" theme check /theme >"$THEME_TMP/out.txt" 2>&1
    else
        "$VALUE" theme check "$dir" >"$THEME_TMP/out.txt" 2>&1
    fi
    got=$?
    set -e
    if [ "$got" != "$want" ]; then
        echo "FAIL [theme] check $(basename "$dir"): expected exit $want, got $got" >&2
        cat "$THEME_TMP/out.txt" >&2
        exit 1
    fi
    echo "ok   [theme] check $(basename "$dir") -> exit $got"
}

echo "== theme check =="
ROOT=$(cd "$(dirname "$0")/.." && pwd)
# Inside the repo, not the system temp dir: Docker on macOS (Colima, Docker
# Desktop) shares only the home folder with its VM, so a bind mount of
# /var/folders/... would show the container an empty folder.
mkdir -p "$ROOT/target"
THEME_TMP=$(mktemp -d "$ROOT/target/smoke-theme.XXXXXX")
cp -R "$ROOT/crates/fp-theme-kit/starter" "$THEME_TMP/starter"
theme_check "$THEME_TMP/starter" 0
# Themes run no JavaScript: the upload, and so the check, refuses a script.
echo '<script></script>' >>"$THEME_TMP/starter/templates/base.html"
theme_check "$THEME_TMP/starter" 1
rm -rf "$THEME_TMP"
THEME_TMP=

echo "theme check OK"

# The documented restore commands (`docker compose run … featherpost restore …`)
# pass the subcommand straight to the image's `fpost` entrypoint.
echo "== restore cli =="
if [ "$TARGET" = "--image" ]; then
    docker run --rm "$VALUE" restore --help >/dev/null
else
    "$VALUE" restore --help >/dev/null
fi
echo "ok   [restore] restore --help"
