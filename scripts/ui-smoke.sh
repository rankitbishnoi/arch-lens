#!/usr/bin/env bash
# Checks that a release arch-lens serves the UI from inside the binary. It runs a copy of the
# binary from a new repository with ui/dist moved away, and compares what it serves with the
# files in ui/dist, so an empty or stale embed fails.
#
# Usage: scripts/ui-smoke.sh <path to a release arch-lens>
# TARGET_DIR (default: target) is where ui/dist is parked while the check runs.
set -euo pipefail

binary=${1:?usage: scripts/ui-smoke.sh <path to a release arch-lens>}
root=$(cd "$(dirname "$0")/.." && pwd)
dist="$root/ui/dist"
target_dir=${TARGET_DIR:-target}
case $target_dir in
  /*) ;;
  *) target_dir="$root/$target_dir" ;;
esac
aside="$target_dir/ui-dist-aside"

fail() {
  echo "FAIL: $*"
  exit 1
}

# A run killed before its cleanup leaves ui/dist parked: put it back first.
if [ -d "$aside" ] && [ ! -e "$dist" ]; then
  mv "$aside" "$dist"
fi
[ -e "$aside" ] && fail "$aside exists beside ui/dist; remove one of them"
[ -f "$dist/index.html" ] || fail "$dist/index.html is missing: run make first"
[ -x "$binary" ] || fail "$binary is not an executable"
# The canvas mockups (ui/mockups.html) are a dev-only page: neither the page nor any script or
# stylesheet that carries its marker may be built into ui/dist. grep exits 1 when nothing matches; a match (0) or
# an error (2) fails.
[ ! -e "$dist/mockups.html" ] || fail "ui/dist/mockups.html exists: the mockups must not be built"
grep -rl 'arch-lens-mockup' "$dist" && fail "ui/dist carries the mockup marker"; [ $? -eq 1 ] \
  || fail "could not search ui/dist for the mockup marker"

work=$(mktemp -d)
server=""
cleanup() {
  if [ -n "$server" ]; then
    kill "$server" 2>/dev/null || true
    wait "$server" 2>/dev/null || true
  fi
  if [ -d "$aside" ] && [ ! -e "$dist" ]; then
    mv "$aside" "$dist"
  fi
  rm -rf "$work"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

script=$(grep -o 'src="/assets/[^"]*\.js"' "$dist/index.html" | head -n 1 | sed 's/^src="//; s/"$//' || true)
style=$(grep -o 'href="/assets/[^"]*\.css"' "$dist/index.html" | head -n 1 | sed 's/^href="//; s/"$//' || true)
[ -n "$script" ] || fail "ui/dist/index.html names no script"
[ -n "$style" ] || fail "ui/dist/index.html names no stylesheet"

mkdir "$work/expected" "$work/run"
cp "$dist/index.html" "$work/expected/index.html"
cp "$dist$script" "$work/expected/script"
cp "$dist$style" "$work/expected/style"
cp "$binary" "$work/arch-lens"
git init -q "$work/run"

mkdir -p "$target_dir"
mv "$dist" "$aside"

(cd "$work/run" && exec ../arch-lens ui --port 0 --no-open >"$work/stdout" 2>"$work/stderr") &
server=$!

url=""
for _ in $(seq 1 100); do
  url=$(head -n 1 "$work/stdout" 2>/dev/null || true)
  case $url in
    http://*/) break ;;
  esac
  kill -0 "$server" 2>/dev/null || break
  sleep 0.1
done
case $url in
  http://127.0.0.1:*/) echo "ok: listening on $url" ;;
  *) fail "no 127.0.0.1 URL within 10 s (got '$url'; stderr: $(cat "$work/stderr"))" ;;
esac

# expect <path> <status> <content type or ''> <file with the expected body or ''> [curl options]
expect() {
  local path=$1 status=$2 type=$3 body=$4
  shift 4
  local got
  got=$(curl -sS --max-time 5 --noproxy '*' "$@" -o "$work/body" -D "$work/headers" -w '%{http_code}' "${url%/}$path")
  [ "$got" = "$status" ] || fail "$path: status $got, expected $status"
  if [ -n "$type" ]; then
    local got_type
    got_type=$(grep -i '^content-type:' "$work/headers" | head -n 1 | cut -d: -f2- | tr -d ' \r' || true)
    [ "$got_type" = "$type" ] || fail "$path: content type '$got_type', expected '$type'"
  fi
  if [ -n "$body" ]; then
    cmp -s "$work/body" "$body" || fail "$path: body differs from the file in ui/dist"
  fi
  echo "ok: $path -> $status${type:+ $type}${body:+, same bytes as ui/dist}"
}

expect / 200 text/html "$work/expected/index.html"
expect "$script" 200 text/javascript "$work/expected/script"
expect "$style" 200 text/css "$work/expected/style"
expect /missing 404 "" ""
expect /mockups.html 404 "" ""
expect /../Cargo.toml 404 "" "" --path-as-is
expect /..%2fCargo.toml 404 "" "" --path-as-is
expect //etc/hosts 404 "" "" --path-as-is
expect /some/page 200 text/html "$work/expected/index.html" -H 'Accept: text/html'
expect /api/refs 200 application/json ""
expect /api/refs 403 application/json "" -H 'Sec-Fetch-Site: cross-site'
kill -INT "$server"
for _ in $(seq 1 100); do
  kill -0 "$server" 2>/dev/null || break
  sleep 0.1
done
kill -0 "$server" 2>/dev/null && fail "Ctrl-C did not end it within 10 s"
wait "$server" || fail "Ctrl-C ended it with status $?"
server=""
echo "ok: Ctrl-C ends it"
echo "smoke passed: $binary served ui/dist from inside the binary"
