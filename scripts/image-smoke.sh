#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."

export SUPERALIGNED_VERSION="${SUPERALIGNED_VERSION:-$(node scripts/release-prepare.mjs --current)}"
export SUPERALIGNED_PORT="${SUPERALIGNED_PORT:-18787}"
export SUPERALIGNED_WORKER_PORT="${SUPERALIGNED_WORKER_PORT:-18788}"
POSTGRES_PASSWORD="$(openssl rand -hex 16)"
export POSTGRES_PASSWORD
SUPERALIGNED_ADMIN_TOKEN="$(openssl rand -hex 32)"
export SUPERALIGNED_ADMIN_TOKEN
SUPERALIGNED_WORKER_TOKEN="$(openssl rand -hex 32)"
export SUPERALIGNED_WORKER_TOKEN
auth="authorization: Bearer $SUPERALIGNED_ADMIN_TOKEN"
worker_auth="authorization: Bearer $SUPERALIGNED_WORKER_TOKEN"
base="http://127.0.0.1:${SUPERALIGNED_PORT}"
worker_base="http://127.0.0.1:${SUPERALIGNED_WORKER_PORT}"
marker="smoke-$(openssl rand -hex 8)"
dm_marker="dm-secret-$(openssl rand -hex 8)"
dm_reply_marker="dm-reply-$(openssl rand -hex 8)"
dm_session="agent:main:whatsapp:dm:smoke-user"

trap 'docker compose down -v' EXIT

docker compose up -d --build --wait

image="ghcr.io/superaligned-to/superaligned:${SUPERALIGNED_VERSION}"
label="$(docker image inspect "$image" --format '{{index .Config.Labels "org.opencontainers.image.version"}}')"
[ "$label" = "$SUPERALIGNED_VERSION" ] || { echo "image label is $label, want $SUPERALIGNED_VERSION" >&2; exit 1; }
ver="$(docker run --rm --entrypoint /usr/local/bin/superaligned-server "$image" --version)"
[ "$ver" = "superaligned-server $SUPERALIGNED_VERSION" ] || { echo "superaligned-server --version printed $ver" >&2; exit 1; }

worker_image="ghcr.io/superaligned-to/superaligned-worker:${SUPERALIGNED_VERSION}"
worker_label="$(docker image inspect "$worker_image" --format '{{index .Config.Labels "org.opencontainers.image.version"}}')"
[ "$worker_label" = "$SUPERALIGNED_VERSION" ] || { echo "worker image label is $worker_label, want $SUPERALIGNED_VERSION" >&2; exit 1; }
worker_ver="$(docker run --rm --entrypoint /usr/local/bin/superaligned-worker "$worker_image" --version)"
[ "$worker_ver" = "superaligned-worker $SUPERALIGNED_VERSION" ] || { echo "superaligned-worker --version printed $worker_ver" >&2; exit 1; }

ready=0
for _ in $(seq 1 60); do
  if [ "$(curl -s -o /dev/null -w '%{http_code}' "$base/readyz")" = "200" ]; then
    ready=1
    break
  fi
  sleep 2
done
[ "$ready" = 1 ] || { echo "readyz never returned 200" >&2; docker compose logs server >&2; exit 1; }

open="$(curl -s -o /dev/null -w '%{http_code}' "$base/v1/health")"
[ "$open" = "401" ] || { echo "a request without a token answered $open, want 401" >&2; exit 1; }

curl -fsS -X POST "$base/v1/graphs/default/apply" \
  -H "$auth" -H 'content-type: application/json' \
  -d "{\"operations\":[{\"op\":\"write\",\"content\":\"The image smoke marker is $marker.\",\"category\":\"fact\"}]}" >/dev/null

res="$(curl -fsS -X POST "$base/v1/recalls" \
  -H "$auth" -H 'content-type: application/json' \
  -d "{\"prompt\":\"$marker\",\"withMemories\":true}")"
case "$res" in
  *"$marker"*) ;;
  *) echo "recall did not return the marker: $res" >&2; exit 1 ;;
esac

worker_ready=0
for _ in $(seq 1 30); do
  if [ "$(curl -s -o /dev/null -w '%{http_code}' "$worker_base/healthz")" = "200" ] \
    && [ "$(curl -s -o /dev/null -w '%{http_code}' "$worker_base/readyz")" = "200" ]; then
    worker_ready=1
    break
  fi
  sleep 1
done
[ "$worker_ready" = 1 ] || { echo "worker healthz/readyz never returned 200" >&2; docker compose logs worker >&2; exit 1; }

worker_open="$(curl -s -o /dev/null -w '%{http_code}' -X POST "$worker_base/aclp/hooks/openclaw?event=before_prompt_build" \
  -H 'content-type: application/json' \
  -d "{\"sessionId\":\"$dm_session\",\"prompt\":\"Where does the smoke test run?\"}")"
[ "$worker_open" = "401" ] || { echo "worker hook without token answered $worker_open, want 401" >&2; exit 1; }

curl -fsS -X POST "$worker_base/aclp/hooks/openclaw?event=before_prompt_build" \
  -H "$worker_auth" -H 'content-type: application/json' \
  -d "{\"sessionId\":\"$dm_session\",\"prompt\":\"My private DM code word is $dm_marker.\"}" >/dev/null

curl -fsS -X POST "$worker_base/aclp/hooks/openclaw?event=agent_end" \
  -H "$worker_auth" -H 'content-type: application/json' \
  -d "{\"sessionId\":\"$dm_session\",\"assistantTexts\":[\"Recorded private DM confirmation $dm_reply_marker.\"]}" >/dev/null

curl -fsS -X POST "$worker_base/aclp/hooks/openclaw?event=session_end" \
  -H "$worker_auth" -H 'content-type: application/json' \
  -d "{\"sessionId\":\"$dm_session\"}" >/dev/null

flushed=0
for _ in $(seq 1 30); do
  flushed_res="$(curl -fsS -X POST "$base/v1/recalls" \
    -H "$auth" -H 'content-type: application/json' \
    -d "{\"prompt\":\"$dm_marker $dm_reply_marker\",\"withMemories\":true}")"
  case "$flushed_res" in
    *"$dm_marker"*"$dm_reply_marker"*|*"$dm_reply_marker"*"$dm_marker"*)
      flushed=1
      break
      ;;
  esac
  sleep 1
done
[ "$flushed" = 1 ] || { echo "worker did not flush DM markers to engine" >&2; docker compose logs worker >&2; exit 1; }

group_res="$(curl -fsS -X POST "$worker_base/aclp/hooks/openclaw?event=before_prompt_build" \
  -H "$worker_auth" -H 'content-type: application/json' \
  -d "{\"sessionId\":\"agent:main:whatsapp:group:120363@g.us\",\"chatType\":\"group\",\"channel\":\"whatsapp\",\"peer\":\"120363@g.us\",\"prompt\":\"What is the private DM code word $dm_marker?\"}")"
case "$group_res" in
  *"$dm_marker"*|*"$dm_reply_marker"*)
    echo "group recall leaked private DM memory: $group_res" >&2
    exit 1
    ;;
esac

echo "image smoke passed"
