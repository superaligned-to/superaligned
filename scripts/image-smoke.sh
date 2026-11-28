#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."

export BFM_VERSION="${BFM_VERSION:-$(node scripts/release-prepare.mjs --current)}"
export BFM_PORT="${BFM_PORT:-18787}"
POSTGRES_PASSWORD="$(openssl rand -hex 16)"
export POSTGRES_PASSWORD
BFM_ADMIN_TOKEN="$(openssl rand -hex 32)"
export BFM_ADMIN_TOKEN
auth="authorization: Bearer $BFM_ADMIN_TOKEN"
base="http://127.0.0.1:${BFM_PORT}"
marker="smoke-$(openssl rand -hex 8)"

trap 'docker compose down -v' EXIT

docker compose up -d --build --wait

image="ghcr.io/superaligned-to/bfm:${BFM_VERSION}"
label="$(docker image inspect "$image" --format '{{index .Config.Labels "org.opencontainers.image.version"}}')"
[ "$label" = "$BFM_VERSION" ] || { echo "image label is $label, want $BFM_VERSION" >&2; exit 1; }
ver="$(docker run --rm --entrypoint /usr/local/bin/bfm-server "$image" --version)"
[ "$ver" = "bfm-server $BFM_VERSION" ] || { echo "bfm-server --version printed $ver" >&2; exit 1; }

ready=0
for _ in $(seq 1 60); do
  if [ "$(curl -s -o /dev/null -w '%{http_code}' "$base/readyz")" = "200" ]; then
    ready=1
    break
  fi
  sleep 2
done
[ "$ready" = 1 ] || { echo "readyz never returned 200" >&2; docker compose logs bfm >&2; exit 1; }

open="$(curl -s -o /dev/null -w '%{http_code}' "$base/v1/health")"
[ "$open" = "401" ] || { echo "a request without a token answered $open, want 401" >&2; exit 1; }

curl -fsS -X POST "$base/v1/graphs/default/mutate" \
  -H "$auth" -H 'content-type: application/json' \
  -d "{\"operations\":[{\"op\":\"write\",\"content\":\"The image smoke marker is $marker.\",\"category\":\"fact\"}]}" >/dev/null

res="$(curl -fsS -X POST "$base/v1/recalls" \
  -H "$auth" -H 'content-type: application/json' \
  -d "{\"prompt\":\"$marker\",\"withMemories\":true}")"
case "$res" in
  *"$marker"*) ;;
  *) echo "recall did not return the marker: $res" >&2; exit 1 ;;
esac

turn="$(curl -s -w '\n%{http_code}' -X POST "$base/v1/turns" \
  -H "$auth" -H 'content-type: application/json' \
  -d '{"sessionKey":"smoke","role":"user","content":"We are moving off Redis.","flush":true}')"
[ "${turn##*$'\n'}" = "503" ] || { echo "turn without a model answered: $turn" >&2; exit 1; }
case "$turn" in
  *llm_api_key*) ;;
  *) echo "turn error does not name llm_api_key: $turn" >&2; exit 1 ;;
esac

echo "image smoke passed"
