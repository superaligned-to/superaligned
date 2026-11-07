#!/usr/bin/env bash
set -u
: "${MEMORY_URL:?}" "${MEMORY_DATA:?}" "${MEMORY_HOOK:?}" "${MEMORY_REGISTRY:?}"

say() { printf '\033[1;36m# %s\033[0m\n' "$1"; sleep "${2:-1.6}"; }
run() {
  printf '\033[1;32m$\033[0m '
  local s="$1" i
  for ((i = 0; i < ${#s}; i++)); do printf '%s' "${s:i:1}"; sleep 0.012; done
  printf '\n'
  sleep 0.4
  eval "$s"
  sleep "${2:-1.4}"
}

clear
say "memory handoff demo. Synthetic data, no LLM key, no live agent." 2.2
say "Session A: facts about a fake project are written through the HTTP write path."
run "curl -s -H \"content-type: application/json\" \$MEMORY_URL/v1/memories -d '{\"content\":\"notes-app-demo: the notes service listens on port 3000.\",\"category\":\"fact\",\"entityRef\":\"notes-app-demo\",\"structuredAttributes\":{\"setting\":\"service-port\"}}' | jq -c ." 1
run "curl -s -H \"content-type: application/json\" \$MEMORY_URL/v1/memories -d '{\"content\":\"notes-app-demo: rejected the dotenv-flow config loader, it hides which file set a value. Keep one explicit config.json.\",\"category\":\"decision\",\"entityRef\":\"notes-app-demo-config\"}' | jq -c ." 1
run "curl -s -H \"content-type: application/json\" \$MEMORY_URL/v1/memories -d '{\"content\":\"notes-app-demo naming rule: route handlers are named handle<Verb><Noun>, for example handleCreateNote.\",\"category\":\"principle\",\"entityRef\":\"notes-app-demo-naming\"}' | jq -c ." 1.6
sleep 1.2
T0=$(date -u +%Y-%m-%dT%H:%M:%SZ)
sleep 1.2
say "The port changes. The correction is a new write about the same entity and setting."
run "curl -s -H \"content-type: application/json\" \$MEMORY_URL/v1/memories -d '{\"content\":\"notes-app-demo: the notes service port moved from 3000 to 4100 because 3000 collided with the web dev server.\",\"category\":\"decision\",\"entityRef\":\"notes-app-demo\",\"structuredAttributes\":{\"setting\":\"service-port\"}}' | jq -c ." 1.6
say "The old fact is closed, not deleted. Both are markdown files in the data dir."
run "grep -H -E '^(status|supersededBy|supersededAt):' \$MEMORY_DATA/default/memories/*/*.md | sed 's|.*/||' | sort" 3.2
clear
say "Session B: a fresh session. No transcript carried over."
say "The hook payload below is fed by hand; no live agent is running." 2
run "echo '{\"hook_event_name\":\"UserPromptSubmit\",\"session_id\":\"session-b\",\"cwd\":\"/work/notes-app-demo\",\"prompt\":\"what port does the notes service use and why did it change?\"}' | node \$MEMORY_HOOK --harness claude-code --config \$MEMORY_REGISTRY --timeout-ms 10000 | jq -r .hookSpecificOutput.additionalContext" 5
say "As-of read: what was believed before the correction?"
run "curl -s -H \"content-type: application/json\" \$MEMORY_URL/v1/recalls -d '{\"prompt\":\"what port does the notes service use?\",\"asOf\":\"$T0\"}' | jq -r .context" 3.5
say "Current read: the closed fact is gone, the new one carries the reason."
run "curl -s -H \"content-type: application/json\" \$MEMORY_URL/v1/recalls -d '{\"prompt\":\"what port does the notes service use?\"}' | jq -r .context" 3.5
