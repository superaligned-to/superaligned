#!/usr/bin/env bash
set -euo pipefail

real_home=$HOME
root=$(cd "$(dirname "$0")/.." && pwd)
out=${1:-$root/docs/media}
bin=${MEMORY_BIN:-${CARGO_TARGET_DIR:-$root/target}/release/memory}
port=${MEMORY_PORT:-18941}
tmp=$(mktemp -d)
mkdir -p "$out"

[ -x "$bin" ] || cargo build --release --locked -p memory-cli --manifest-path "$root/Cargo.toml"
[ -f "$root/apps/ui/dist/index.html" ] || { pnpm install --frozen-lockfile && pnpm --filter memory-ui build; }

mkdir -p "$tmp/home"
cat > "$tmp/memory.json" <<CFG
{"dataDir":"$tmp/data","tokenStorePath":"$tmp/tokens.json","listenAddress":"127.0.0.1","listenPort":$port,"embeddingDriver":"none","embeddingApiKey":"unused","llmApiKey":"unused","defaultNamespace":"default"}
CFG
chmod 600 "$tmp/memory.json"

HOME="$tmp/home" "$bin" serve --config "$tmp/memory.json" --ui-dir "$root/apps/ui/dist" > "$tmp/serve.log" 2>&1 < /dev/null &
srv=$!
trap 'kill $srv 2>/dev/null || true; rm -rf "$tmp"' EXIT
until curl -fs "http://127.0.0.1:$port/healthz" > /dev/null; do sleep 0.2; done

HOME="$tmp/home" "$bin" install claude-code --url "http://127.0.0.1:$port" > /dev/null

export HOME="$tmp/home" MEMORY_URL="http://127.0.0.1:$port" MEMORY_DATA="$tmp/data" MEMORY_HOOK="$tmp/home/.config/aclp/bin/aclp-hook.mjs" MEMORY_REGISTRY="$tmp/home/.config/aclp/servers.json" TERM=xterm-256color

rm -f "$out/handoff.cast"
(cd "$root" && asciinema rec --overwrite --cols 110 --rows 32 --idle-time-limit 3 -c "$root/scripts/demo-steps.sh" "$out/handoff.cast")

agg --theme dracula --font-size 22 --fps-cap 15 --speed 1 "$out/handoff.cast" "$out/handoff.gif"
ffmpeg -y -loglevel error -i "$out/handoff.gif" -movflags +faststart -pix_fmt yuv420p -vf "scale=trunc(iw/2)*2:trunc(ih/2)*2" -c:v libx264 -crf 24 "$out/handoff.mp4"

if [ "${SHOTS:-1}" = 1 ]; then
  w() { curl -s -H "content-type: application/json" "http://127.0.0.1:$port/v1/write" -d "$1" > /dev/null; }
  w '{"content":"notes-app-demo: the API is an Express service with a SQLite file store.","category":"fact","entityRef":"notes-app-demo-api","structuredAttributes":{"setting":"api-stack"}}'
  w '{"content":"notes-app-demo: notes are stored in notes.db, one table per workspace.","category":"fact","entityRef":"notes-app-demo-db","structuredAttributes":{"setting":"storage"}}'
  w '{"content":"notes-app-demo: CI runs lint, unit tests and the config.json schema check on every push.","category":"procedure","entityRef":"notes-app-demo-ci"}'
  w '{"content":"notes-app-demo: the web client calls the notes service on port 4100 through the dev proxy.","category":"fact","entityRef":"notes-app-demo-web","structuredAttributes":{"setting":"proxy-target"}}'
  w '{"content":"notes-app-demo: handleCreateNote validates the title length before writing to notes.db.","category":"fact","entityRef":"notes-app-demo-api"}'
  w '{"content":"notes-app-demo: releases are tagged vMAJOR.MINOR.PATCH by the maintainer.","category":"procedure","entityRef":"notes-app-demo-release"}'
  chrome=${CHROME:-"/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"}
  for v in graph memories overview; do
    HOME="$real_home" perl -e 'alarm 90; exec @ARGV' "$chrome" --headless=new --disable-gpu --hide-scrollbars --window-size=1440,900 --virtual-time-budget=15000 \
      --user-data-dir="$tmp/chrome" --screenshot="$out/ui-$v.png" "http://127.0.0.1:$port/$v" > /dev/null 2>&1 < /dev/null || true
  done
fi
