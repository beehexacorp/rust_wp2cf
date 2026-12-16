#!/usr/bin/env bash
# Check full crawl query aliases, recursive CSS assets and the non-WordPress exit code.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/wp2cf-full-smoke.XXXXXXXX")
port=${WP2CF_FIXTURE_PORT:-8918}
static_port=$((port+1))
python3 "$root/tests/fixture.py" "$port" --pagination > "$work/origin.log" 2>&1 &
server=$!
python3 "$root/tests/fixture.py" "$static_port" --non-wordpress > "$work/static.log" 2>&1 &
static_server=$!
trap 'kill "$server" "$static_server" 2>/dev/null || true' EXIT
for _ in {1..50}; do
  curl -fsS "http://127.0.0.1:$port/" > /dev/null 2>&1 &&
  curl -fsS "http://127.0.0.1:$static_port/" > /dev/null 2>&1 && break
  sleep .1
done
kill -0 "$server" "$static_server"
export WP2CF_CONFIG=/dev/null WP2CF_NO_DEPLOY=1 WP2CF_NO_COMPARE=1
cli="$root/bin/wp2cf"
"$cli" migrate "http://127.0.0.1:$port" "$work/wp" --full --concurrency=2 > "$work/full.log"
"$cli" verify --out "$work/wp" --strict-links > "$work/verify.log"
test -s "$work/wp/dist/category/news/page/2/index.html"
test -s "$work/wp/dist/wp-content/themes/example/palette.css"
grep -q 'wp2cf-query-alias' "$work/wp/dist/category/news/index.html"
rc=0
"$cli" migrate "http://127.0.0.1:$static_port" "$work/static" > "$work/reject.log" || rc=$?
[[ $rc == 3 && ! -e "$work/static/content" ]]
printf 'PASS: full crawl, query aliases, recursive assets and non-WordPress rejection in %s\n' "$work"
