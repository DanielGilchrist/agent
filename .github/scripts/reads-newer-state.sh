#!/usr/bin/env bash
# Checks that an older build lists, restarts and removes an agent a newer one
# made, and sees that it is working, since going from nightly to stable is usually a downgrade.
#
#   reads-newer-state.sh <older> <newer>
set -euo pipefail
older="$(realpath "$1")" newer="$(realpath "$2")"

home="$(mktemp -d /tmp/downgrade.XXXXXX)"
export HOME="$home" XDG_STATE_HOME="$home/state" XDG_CONFIG_HOME="$home/config"
export AGENT_WORKTREES="$home/wt" AGENT_RUNTIME_DIR="$home/run" AGENT_CLAUDE="$home/harness"
unset AGENT_SESSION
trap '"$newer" rm --force fix >/dev/null 2>&1 || true; rm -rf "$home"' EXIT

printf '#!/bin/sh\nexec sleep 60\n' > "$AGENT_CLAUDE"
chmod +x "$AGENT_CLAUDE"
git init -q "$home/project"
cd "$home/project"
git -c user.name=ci -c user.email=ci@example.com commit -q --allow-empty -m start
git clone -q --bare . "$home/origin.git"
git remote add origin "$home/origin.git"
git fetch -q
git remote set-head origin --auto >/dev/null

"$newer" attach fix --no-prompt </dev/null
"$newer" pin fix
printf '{"hook_event_name":"UserPromptSubmit","prompt":"go"}' | "$newer" event fix

listed="$("$older" ls)"
echo "$listed"
echo "$listed" | grep -Eq 'fix +live +pinned'
if refused="$("$older" restart fix </dev/null 2>&1)"; then
  echo "the older build didn't see that fix is working" >&2
  exit 1
fi
echo "$refused" | grep -q working
"$older" restart fix --force
"$older" rm --force fix
