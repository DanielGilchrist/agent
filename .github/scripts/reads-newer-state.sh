#!/usr/bin/env bash
# Checks that an older build lists, restarts and removes an agent a newer one
# made, and sees that it is working, since going from nightly to stable is usually a downgrade.
#
#   reads-newer-state.sh <older> <newer>
set -euo pipefail
home="$(mktemp -d /tmp/downgrade.XXXXXX)"
# Where a build keeps its state goes by its file's name.
mkdir "$home/older" "$home/newer"
older="$home/older/agent" newer="$home/newer/agent"
cp "$1" "$older"
cp "$2" "$newer"
export HOME="$home" XDG_STATE_HOME="$home/state" XDG_CONFIG_HOME="$home/config"
export AGENT_WORKTREES="$home/wt" AGENT_RUNTIME_DIR="$home/run" AGENT_CLAUDE="$home/harness"
unset AGENT_SESSION
trap '"$newer" rm --force fix >/dev/null 2>&1 || true; rm -rf "$home"' EXIT

cat > "$AGENT_CLAUDE" <<HARNESS
#!/bin/sh
echo '{"hook_event_name":"UserPromptSubmit","prompt":"go"}' | "$newer" event fix
touch "$home/reported"
exec sleep 60
HARNESS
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
for _ in $(seq 100); do
  [ -e "$home/reported" ] && break
  sleep 0.1
done

listed="$("$older" ls)"
echo "$listed"
echo "$listed" | grep -Eq 'fix +live +pinned'
if refused="$("$older" restart fix </dev/null 2>&1)"; then
  echo "the older build didn't see that fix is working" >&2
  exit 1
fi
echo "$refused"
echo "$refused" | grep -q "it is working"
"$older" restart fix --force
"$older" rm --force fix
