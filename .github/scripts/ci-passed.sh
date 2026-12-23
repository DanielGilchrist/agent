#!/usr/bin/env bash
# Waits for CI on a commit of main and fails unless it passed, so publishing
# doesn't run it all again. CI skips a push that only changes docs, so a run
# on any commit since the last change to anything else counts. Needs the
# history.
#
#   ci-passed.sh <commit>
set -euo pipefail

# The same paths as `paths-ignore` in ci.yml.
tested="$(git log -1 --format=%H "$1" -- . ':(exclude,glob)**/*.md' ':(exclude)docs' ':(exclude)LICENSE')"
commits="$(git rev-list "$tested^..$1" 2>/dev/null || git rev-list "$1")"

while true; do
  state=missing
  for commit in $commits; do
    run="$(gh run list --workflow ci.yml --event push --commit "$commit" --limit 1 \
      --json status,conclusion,url --jq '.[] | "\(.status) \(.conclusion) \(.url)"')"
    [ -n "$run" ] || continue
    read -r status conclusion url <<<"$run"
    if [ "$status" != completed ]; then
      state=running
    elif [ "$conclusion" = success ]; then
      echo "CI passed on $commit: $url"
      exit 0
    elif [ "$state" = missing ]; then
      state="$conclusion $url"
    fi
  done
  case "$state" in
    missing | running) echo "waiting for CI on $1 ($state)" ;;
    *)
      echo "CI on $1: $state" >&2
      echo "rerun it, then rerun this once it passes" >&2
      exit 1
      ;;
  esac
  sleep 20
done
