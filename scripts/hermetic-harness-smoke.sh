#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."

run_id="sa-hermetic-$$-$(date +%s)"
net_name="${run_id}-net"
pg_name="${run_id}-pg"
runner_image="superaligned-hermetic:${run_id}"
pg_pass="$(openssl rand -hex 16)"

cleanup() {
  docker rm -f "$pg_name" >/dev/null 2>&1 || true
  docker network rm "$net_name" >/dev/null 2>&1 || true
  docker image rm -f "$runner_image" >/dev/null 2>&1 || true
}
trap cleanup EXIT

docker network create "$net_name" >/dev/null

docker run -d \
  --name "$pg_name" \
  --network "$net_name" \
  -e POSTGRES_USER=bfm \
  -e POSTGRES_DB=bfm \
  -e "POSTGRES_PASSWORD=$pg_pass" \
  postgres:18-alpine >/dev/null

pg_ready=0
for _ in $(seq 1 60); do
  if docker exec "$pg_name" pg_isready -h 127.0.0.1 -U bfm -d bfm >/dev/null 2>&1; then
    pg_ready=1
    break
  fi
  sleep 1
done
[ "$pg_ready" = 1 ] || { echo "postgres:18-alpine did not become ready" >&2; docker logs "$pg_name" >&2; exit 1; }

build_args=()
if [ -n "${CARGO_BUILD_JOBS:-}" ]; then
  build_args+=(--build-arg "CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS}")
fi

DOCKER_BUILDKIT=1 docker build \
  "${build_args[@]}" \
  -t "$runner_image" \
  -f - . <<'DOCKERFILE'
FROM rust:1.98.0-alpine@sha256:a10e64dd139b7387337c7fbe8aca31b959b57b2fd4c8ae20a02cf1d6ea424dce AS builder
ARG CARGO_BUILD_JOBS
RUN apk add --no-cache musl-dev
WORKDIR /src
COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
COPY crates crates
COPY sdks/rust sdks/rust
COPY workers/bfm-worker workers/bfm-worker
COPY docs/openapi.json docs/openapi.json
RUN --mount=type=cache,id=sa-hermetic-cargo-reg,target=/usr/local/cargo/registry \
    --mount=type=cache,id=sa-hermetic-target-cli,target=/src/target \
    cargo build --release --locked -p superaligned-cli --bin superaligned --bin bfm-server \
    && install -D -m 0755 target/release/superaligned /out/superaligned \
    && install -D -m 0755 target/release/bfm-server /out/bfm-server
RUN --mount=type=cache,id=sa-hermetic-cargo-reg,target=/usr/local/cargo/registry \
    --mount=type=cache,id=sa-hermetic-target-worker,target=/src/workers/bfm-worker/target \
    cargo build --release --locked --manifest-path workers/bfm-worker/Cargo.toml --bin bfm-worker \
    && install -D -m 0755 workers/bfm-worker/target/release/bfm-worker /out/bfm-worker

FROM alpine:3.21
COPY --from=builder /out/superaligned /usr/local/bin/superaligned
COPY --from=builder /out/bfm-server /usr/local/bin/bfm-server
COPY --from=builder /out/bfm-worker /usr/local/bin/bfm-worker
DOCKERFILE

docker run --rm \
  --network "$net_name" \
  -e HOME=/tmp/hermetic-home \
  -e XDG_CONFIG_HOME=/tmp/hermetic-home/.config \
  -e SUPERALIGNED_NO_PROMPT=1 \
  -e SUPERALIGNED_NO_UPDATE_CHECK=1 \
  -e "PG_DSN=postgres://bfm:${pg_pass}@${pg_name}:5432/bfm" \
  -v "$(pwd)/docs/ontologies/coding.yaml:/work/coding.yaml:ro" \
  -v "$(pwd)/docs/ontologies/personal.yaml:/work/personal.yaml:ro" \
  -v "$(pwd)/docs/ontologies/team.yaml:/work/team.yaml:ro" \
  "$runner_image" \
  sh -eu -c '
if command -v node >/dev/null 2>&1; then
  echo "expected zero Node.js in hermetic alpine container" >&2
  exit 1
fi

mkdir -p "$HOME" "$XDG_CONFIG_HOME"

sa_ver="$(superaligned --version)"
case "$sa_ver" in
  "superaligned "*) ;;
  *) echo "unexpected superaligned --version: $sa_ver" >&2; exit 1 ;;
esac

srv_ver="$(bfm-server --version)"
case "$srv_ver" in
  "bfm-server "*) ;;
  *) echo "unexpected bfm-server --version: $srv_ver" >&2; exit 1 ;;
esac

wk_ver="$(bfm-worker --version)"
case "$wk_ver" in
  "bfm-worker "*) ;;
  *) echo "unexpected bfm-worker --version: $wk_ver" >&2; exit 1 ;;
esac

superaligned init --yes --database-url "$PG_DSN"

server_pid=""
worker_pid=""
stop_bg() {
  [ -n "$worker_pid" ] && kill "$worker_pid" 2>/dev/null || true
  [ -n "$server_pid" ] && kill "$server_pid" 2>/dev/null || true
}
trap stop_bg EXIT

superaligned serve >"$HOME/server.log" 2>&1 &
server_pid=$!

srv_ready=0
for _ in $(seq 1 60); do
  if wget -q -O /dev/null http://127.0.0.1:8787/readyz 2>/dev/null; then
    srv_ready=1
    break
  fi
  sleep 1
done
[ "$srv_ready" = 1 ] || { echo "superaligned serve /readyz failed" >&2; cat "$HOME/server.log" >&2; exit 1; }

bfm-worker --aclp-listen-address 127.0.0.1 --aclp-port 8788 --idle-flush-ms 500 >"$HOME/worker.log" 2>&1 &
worker_pid=$!

wk_ready=0
for _ in $(seq 1 30); do
  if wget -q -O /dev/null http://127.0.0.1:8788/readyz 2>/dev/null; then
    wk_ready=1
    break
  fi
  sleep 1
done
[ "$wk_ready" = 1 ] || { echo "bfm-worker /readyz failed" >&2; cat "$HOME/worker.log" >&2; exit 1; }

mkdir -p \
  "$HOME/.claude" \
  "$HOME/.codex" \
  "$XDG_CONFIG_HOME/opencode" \
  "$HOME/.pi/agent" \
  "$HOME/.omp" \
  "$HOME/.openclaw" \
  "$HOME/.hermes" \
  "$HOME/.cursor" \
  "$HOME/.gemini" \
  "$HOME/.gemini/config" \
  "$HOME/.copilot" \
  "$HOME/.kiro" \
  "$XDG_CONFIG_HOME/amp" \
  "$HOME/.cline" \
  "$XDG_CONFIG_HOME/devin" \
  "$HOME/.qwen" \
  "$HOME/.factory" \
  "$HOME/.openhands" \
  "$HOME/.moltis" \
  "$HOME/.continue" \
  "$HOME/.augment" \
  "$XDG_CONFIG_HOME/goose" \
  "$HOME/.codeium/windsurf" \
  "$XDG_CONFIG_HOME/crush" \
  "$XDG_CONFIG_HOME/Claude" \
  "$HOME/Library/Application Support/com.openai.chat" \
  "$XDG_CONFIG_HOME/zed"

printf "{\"mcpServers\":{\"userTool\":{\"command\":\"/bin/true\",\"args\":[]}}}\n" > "$HOME/.claude.json"
printf "model = \"o3\"\n" > "$HOME/.codex/config.toml"
printf "{\"theme\":\"dark\"}\n" > "$XDG_CONFIG_HOME/opencode/opencode.json"
printf "{\"gateway\":{\"mode\":\"local\"},\"agents\":{\"defaults\":{\"workspace\":\"~/.openclaw/workspace\"}}}\n" > "$HOME/.openclaw/openclaw.json"
printf "model: gpt-4.1-mini\nplugins:\n  enabled:\n    - existing_plugin\n" > "$HOME/.hermes/config.yaml"
printf "{\n  %s zed user comment\n  \"theme\": \"One Dark\",\n}\n" "//" > "$XDG_CONFIG_HOME/zed/settings.json"

superaligned connect --all

list_json="$(superaligned connect --list --json)"
for h in \
  claude-code codex opencode pi omp openclaw hermes cursor gemini-cli \
  copilot-cli kiro-cli amp cline-cli devin-cli qwen-code droid antigravity \
  openhands moltis continue auggie goose windsurf crush \
  claude-desktop chatgpt-desktop zed; do
  if ! printf "%s\n" "$list_json" | awk -v id="$h" '\''
    $0 ~ "\"id\": \"" id "\"" { found=1; next }
    found && $0 ~ "\"connected\": true" { ok=1; exit 0 }
    found && $0 ~ "\\}" { found=0 }
    END { exit (ok ? 0 : 1) }
  '\''; then
    echo "harness $h not reported connected in connect --list --json" >&2
    exit 1
  fi
done

grep -q "\"aclp\"" "$HOME/.openclaw/openclaw.json" || { echo "openclaw.json missing aclp plugin entry" >&2; cat "$HOME/.openclaw/openclaw.json" >&2; exit 1; }
grep -q "\"enabled\": true" "$HOME/.openclaw/openclaw.json" || { echo "openclaw.json missing enabled=true" >&2; cat "$HOME/.openclaw/openclaw.json" >&2; exit 1; }
grep -q "aclp" "$HOME/.hermes/config.yaml" || { echo "hermes config.yaml missing aclp" >&2; cat "$HOME/.hermes/config.yaml" >&2; exit 1; }
[ -f "$XDG_CONFIG_HOME/zed/settings.json.memory-bak" ] || { echo "zed JSONC backup missing" >&2; exit 1; }
grep -q "One Dark" "$XDG_CONFIG_HOME/zed/settings.json" || { echo "zed user theme lost" >&2; exit 1; }

doctor_out="$(superaligned doctor)"
printf "%s\n" "$doctor_out" | grep -q "mcp server (" || { echo "doctor missing mcp server" >&2; printf "%s\n" "$doctor_out" >&2; exit 1; }
printf "%s\n" "$doctor_out" | grep -q "aclp hook (" || { echo "doctor missing aclp hook" >&2; printf "%s\n" "$doctor_out" >&2; exit 1; }
printf "%s\n" "$doctor_out" | grep -q "aclp registry (bfm):" || { echo "doctor missing aclp registry" >&2; printf "%s\n" "$doctor_out" >&2; exit 1; }
printf "%s\n" "$doctor_out" | grep -q "worker: healthy" || { echo "doctor missing worker healthy" >&2; printf "%s\n" "$doctor_out" >&2; exit 1; }

worker_status="$(superaligned worker status --json)"
printf "%s\n" "$worker_status" | grep -q "\"daemon\": \"running\"" || { echo "worker status not running" >&2; printf "%s\n" "$worker_status" >&2; exit 1; }
printf "%s\n" "$worker_status" | grep -q "\"ok\": true" || { echo "worker status health not ok" >&2; printf "%s\n" "$worker_status" >&2; exit 1; }

seed_marker="hermetic-recall-seed-991"
bg_ops="["
for idx in $(seq 1 50); do
  [ "$idx" -gt 1 ] && bg_ops="${bg_ops},"
  bg_ops="${bg_ops}{\"op\":\"write\",\"content\":\"Operational runbook item number ${idx} covering billing telemetry shard-${idx} cache-${idx} rotation schedule.\",\"category\":\"fact\"}"
done
bg_ops="${bg_ops}]"
superaligned graph apply --graph default --operations "$bg_ops" >/dev/null

seed_fact="Hermetic Alpine verification blueprint ${seed_marker}: musl static binary deployment protocol runs PostgreSQL isolation without Node runtime using ACLP lifecycle adapters."
printf "{\"session_id\":\"seed-1\"}\n" | superaligned hook claude-code SessionStart >/dev/null
printf "{\"session_id\":\"seed-1\",\"prompt\":\"%s\"}\n" "$seed_fact" | superaligned hook claude-code UserPromptSubmit >/dev/null
printf "{\"session_id\":\"seed-1\"}\n" | superaligned hook claude-code Stop >/dev/null
printf "{\"session_id\":\"seed-1\"}\n" | superaligned hook claude-code SessionEnd >/dev/null

seed_flushed=0
for _ in $(seq 1 30); do
  recall_out="$(superaligned recall "$seed_marker" 2>/dev/null || true)"
  case "$recall_out" in
    *"$seed_marker"*)
      seed_flushed=1
      break
      ;;
  esac
  sleep 1
done
[ "$seed_flushed" = 1 ] || { echo "seed memory did not flush to PostgreSQL 18" >&2; cat "$HOME/worker.log" >&2; exit 1; }

seed_query="Explain the hermetic Alpine verification blueprint ${seed_marker} for musl static binary deployment protocol PostgreSQL isolation ACLP lifecycle adapters"

check_lifecycle_prompt() {
  harness="$1"
  prompt_ev="$2"
  prompt_json="$3"
  out="$(printf "%s\n" "$prompt_json" | superaligned hook "$harness" "$prompt_ev")"
  case "$out" in
    *"$seed_marker"*) ;;
    *)
      echo "lifecycle hook $harness $prompt_ev did not inject recalled context: $out" >&2
      exit 1
      ;;
  esac
}

check_lifecycle_prompt claude-code UserPromptSubmit "{\"session_id\":\"h-cc\",\"prompt\":\"$seed_query hermetic-cc-ok\"}"
check_lifecycle_prompt codex UserPromptSubmit "{\"session_id\":\"h-codex\",\"prompt\":\"$seed_query hermetic-codex-ok\"}"
check_lifecycle_prompt gemini-cli BeforeAgent "{\"session_id\":\"h-gemini\",\"prompt\":\"$seed_query hermetic-gemini-ok\"}"
check_lifecycle_prompt openclaw before_prompt_build "{\"sessionId\":\"h-openclaw\",\"prompt\":\"$seed_query hermetic-openclaw-ok\"}"
check_lifecycle_prompt hermes pre_llm_call "{\"session_id\":\"h-hermes\",\"prompt\":\"$seed_query hermetic-hermes-ok\"}"
check_lifecycle_prompt antigravity PreInvocation "{\"conversationId\":\"h-agy\",\"lastUserInput\":\"$seed_query hermetic-agy-ok\"}"
check_lifecycle_prompt copilot-cli userPromptTransformed "{\"sessionId\":\"h-copilot\",\"prompt\":\"$seed_query hermetic-copilot-ok\"}"
check_lifecycle_prompt kiro-cli PromptSubmit "{\"session_id\":\"h-kiro\",\"prompt\":\"$seed_query hermetic-kiro-ok\"}"
check_lifecycle_prompt cline-cli prompt "{\"sessionId\":\"h-cline\",\"prompt\":\"$seed_query hermetic-cline-ok\"}"
check_lifecycle_prompt amp agent.start "{\"threadId\":\"h-amp\",\"message\":\"$seed_query hermetic-amp-ok\"}"
check_lifecycle_prompt pi input "{\"sessionId\":\"h-pi\",\"text\":\"$seed_query hermetic-pi-ok\"}"
check_lifecycle_prompt omp input "{\"sessionId\":\"h-omp\",\"text\":\"$seed_query hermetic-omp-ok\"}"
check_lifecycle_prompt opencode prompt "{\"sessionID\":\"h-opencode\",\"text\":\"$seed_query hermetic-opencode-ok\"}"
check_lifecycle_prompt openhands UserPromptSubmit "{\"session_id\":\"h-oh\",\"prompt\":\"$seed_query hermetic-oh-ok\"}"
check_lifecycle_prompt continue UserPromptSubmit "{\"session_id\":\"h-cont\",\"prompt\":\"$seed_query hermetic-cont-ok\"}"
check_lifecycle_prompt devin-cli UserPromptSubmit "{\"session_id\":\"h-devin\",\"prompt\":\"$seed_query hermetic-devin-ok\"}"
check_lifecycle_prompt qwen-code UserPromptSubmit "{\"session_id\":\"h-qwen\",\"prompt\":\"$seed_query hermetic-qwen-ok\"}"
check_lifecycle_prompt droid UserPromptSubmit "{\"session_id\":\"h-droid\",\"prompt\":\"$seed_query hermetic-droid-ok\"}"
check_lifecycle_prompt moltis BeforeLLMCall "{\"session_key\":\"h-moltis\",\"prompt\":\"$seed_query hermetic-moltis-ok\"}"

printf "{\"session_id\":\"h-cc\"}\n" | superaligned hook claude-code SessionEnd >/dev/null
printf "{\"session_id\":\"h-codex\"}\n" | superaligned hook codex SessionEnd >/dev/null
printf "{\"session_id\":\"h-gemini\"}\n" | superaligned hook gemini-cli SessionEnd >/dev/null
printf "{\"sessionId\":\"h-openclaw\"}\n" | superaligned hook openclaw session_end >/dev/null
printf "{\"session_id\":\"h-hermes\"}\n" | superaligned hook hermes on_session_end >/dev/null
printf "{\"conversationId\":\"h-agy\"}\n" | superaligned hook antigravity Stop >/dev/null
printf "{\"sessionId\":\"h-copilot\"}\n" | superaligned hook copilot-cli sessionEnd >/dev/null
printf "{\"session_id\":\"h-kiro\"}\n" | superaligned hook kiro-cli SessionEnd >/dev/null
printf "{\"sessionId\":\"h-cline\"}\n" | superaligned hook cline-cli session.end >/dev/null
printf "{\"threadId\":\"h-amp\"}\n" | superaligned hook amp session.end >/dev/null
printf "{\"sessionId\":\"h-pi\"}\n" | superaligned hook pi session_shutdown >/dev/null
printf "{\"sessionId\":\"h-omp\"}\n" | superaligned hook omp session_shutdown >/dev/null
printf "{\"sessionID\":\"h-opencode\"}\n" | superaligned hook opencode session.deleted >/dev/null
printf "{\"session_id\":\"h-oh\"}\n" | superaligned hook openhands SessionEnd >/dev/null
printf "{\"session_id\":\"h-cont\"}\n" | superaligned hook continue SessionEnd >/dev/null
printf "{\"session_id\":\"h-devin\"}\n" | superaligned hook devin-cli SessionEnd >/dev/null
printf "{\"session_id\":\"h-qwen\"}\n" | superaligned hook qwen-code SessionEnd >/dev/null
printf "{\"session_id\":\"h-droid\"}\n" | superaligned hook droid SessionEnd >/dev/null
printf "{\"session_key\":\"h-moltis\"}\n" | superaligned hook moltis AfterAgentEnd >/dev/null

printf "{\"conversation_id\":\"h-cursor\",\"prompt\":\"Observe marker hermetic-cursor-ok\"}\n" | superaligned hook cursor beforeSubmitPrompt >/dev/null
printf "{\"conversation_id\":\"h-cursor\"}\n" | superaligned hook cursor sessionEnd >/dev/null
printf "{\"trajectory_id\":\"h-windsurf\",\"tool_info\":{\"user_prompt\":\"Observe marker hermetic-windsurf-ok\"}}\n" | superaligned hook windsurf pre_user_prompt >/dev/null
printf "{\"trajectory_id\":\"h-windsurf\"}\n" | superaligned hook windsurf post_cascade_response >/dev/null
printf "{\"session_id\":\"h-auggie\",\"user_prompt\":\"Observe marker hermetic-auggie-ok\"}\n" | superaligned hook auggie PromptSubmit >/dev/null
printf "{\"session_id\":\"h-auggie\"}\n" | superaligned hook auggie SessionEnd >/dev/null
printf "{\"session_id\":\"h-goose\",\"prompt\":\"Observe marker hermetic-goose-ok\"}\n" | superaligned hook goose UserPromptSubmit >/dev/null
printf "{\"session_id\":\"h-goose\"}\n" | superaligned hook goose SessionEnd >/dev/null
printf "{\"session_id\":\"h-crush\"}\n" | superaligned hook crush SessionStart >/dev/null
printf "{\"session_id\":\"h-crush\"}\n" | superaligned hook crush SessionEnd >/dev/null

hook_flushed=0
for _ in $(seq 1 30); do
  r_oc="$(superaligned recall "hermetic-openclaw-ok" 2>/dev/null || true)"
  r_he="$(superaligned recall "hermetic-hermes-ok" 2>/dev/null || true)"
  case "$r_oc|$r_he" in
    *"hermetic-openclaw-ok"*"hermetic-hermes-ok"*)
      hook_flushed=1
      break
      ;;
  esac
  sleep 1
done
[ "$hook_flushed" = 1 ] || { echo "flushed hook memories missing in PostgreSQL 18" >&2; cat "$HOME/worker.log" >&2; exit 1; }

mcp_out="$(printf "%s\n%s\n%s\n" \
  "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2025-03-26\",\"capabilities\":{},\"clientInfo\":{\"name\":\"hermetic\",\"version\":\"1.0\"}}}" \
  "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}" \
  "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\",\"params\":{}}" \
  | superaligned mcp claude-desktop)"
mcp_lines="$(printf "%s\n" "$mcp_out" | wc -l | tr -d " ")"
[ "$mcp_lines" = "2" ] || { echo "expected 2 JSON-RPC lines from superaligned mcp, got $mcp_lines: $mcp_out" >&2; exit 1; }
printf "%s\n" "$mcp_out" | grep -q "\"superaligned\"" || { echo "mcp initialize missing superaligned: $mcp_out" >&2; exit 1; }
printf "%s\n" "$mcp_out" | grep -q "\"recall_run\"" || { echo "mcp tools/list missing recall_run: $mcp_out" >&2; exit 1; }

default_onto="$(superaligned graph ontology get --graph default)"
printf "%s\n" "$default_onto" | grep -q "node_types:" || { echo "default ontology output is not YAML: $default_onto" >&2; exit 1; }
printf "%s\n" "$default_onto" > "$HOME/default-ontology.yaml"
superaligned graph ontology create hermetic_profile --file "$HOME/default-ontology.yaml"
superaligned graph create hermetic_work --schema /work/coding.yaml --use
cur_graph="$(superaligned graph current)"
[ "$cur_graph" = "hermetic_work" ] || { echo "expected active graph hermetic_work, got $cur_graph" >&2; exit 1; }
superaligned graph use default

mkdir -p "$HOME/.openclaw/workspace" "$HOME/.openclaw/agents/main/sessions"
printf "OpenClaw workspace memory token is openclaw-mem-alpha-77.\n" > "$HOME/.openclaw/workspace/MEMORY.md"
printf "{\"sessionKey\":\"agent:main:whatsapp:dm:alice\",\"role\":\"user\",\"content\":\"Private DM token is openclaw-dm-beta-88.\"}\n{\"sessionKey\":\"agent:main:whatsapp:dm:alice\",\"role\":\"assistant\",\"content\":\"Recorded openclaw-dm-beta-88.\"}\n" > "$HOME/.openclaw/agents/main/sessions/dm.jsonl"
printf "{\"sessionKey\":\"agent:main:whatsapp:group:12345@g.us\",\"chatType\":\"group\",\"role\":\"user\",\"content\":\"Group token openclaw-group-gamma-99 skipped by default.\"}\n" > "$HOME/.openclaw/agents/main/sessions/group.jsonl"

imp1="$(superaligned import openclaw --graph default)"
printf "%s\n" "$imp1" | grep -q "imported docs: 1" || { echo "first import docs mismatch: $imp1" >&2; exit 1; }
printf "%s\n" "$imp1" | grep -q "imported sessions: 1" || { echo "first import sessions mismatch: $imp1" >&2; exit 1; }
printf "%s\n" "$imp1" | grep -q "skipped (group chats): 1" || { echo "first import group skip mismatch: $imp1" >&2; exit 1; }

imp2="$(superaligned import openclaw --graph default)"
printf "%s\n" "$imp2" | grep -q "imported docs: 0" || { echo "second import should skip docs: $imp2" >&2; exit 1; }
printf "%s\n" "$imp2" | grep -q "imported sessions: 0" || { echo "second import should skip sessions: $imp2" >&2; exit 1; }
printf "%s\n" "$imp2" | grep -q "skipped (already imported): 2" || { echo "second import checkpoint skip mismatch: $imp2" >&2; exit 1; }

imp_recall="$(superaligned recall "openclaw-mem-alpha-77" --graph default)"
case "$imp_recall" in
  *"openclaw-mem-alpha-77"*) ;;
  *) echo "imported OpenClaw memory not recallable: $imp_recall" >&2; exit 1 ;;
esac

superaligned disconnect --all

list_after="$(superaligned connect --list --json)"
if printf "%s\n" "$list_after" | grep -q "\"connected\": true"; then
  echo "some harness remained connected after disconnect --all" >&2
  printf "%s\n" "$list_after" >&2
  exit 1
fi

grep -q "\"userTool\"" "$HOME/.claude.json" || { echo "userTool lost from .claude.json" >&2; exit 1; }
grep -q "model = \"o3\"" "$HOME/.codex/config.toml" || { echo "codex user config lost" >&2; exit 1; }
grep -q "\"dark\"" "$XDG_CONFIG_HOME/opencode/opencode.json" || { echo "opencode user config lost" >&2; exit 1; }
grep -q "\"gateway\"" "$HOME/.openclaw/openclaw.json" || { echo "openclaw user config lost" >&2; exit 1; }
grep -q "existing_plugin" "$HOME/.hermes/config.yaml" || { echo "hermes user config lost" >&2; exit 1; }
grep -q "One Dark" "$XDG_CONFIG_HOME/zed/settings.json" || { echo "zed user config lost" >&2; exit 1; }

echo "hermetic alpine harness smoke passed"
'
