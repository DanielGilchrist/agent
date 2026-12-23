#!/usr/bin/env bash
# Waits for CI on a commit of main and fails unless it passed, so publishing
# doesn't run it all again.
#
#   ci-passed.sh <commit>
set -euo pipefail
commit="$1"

while true; do
  run="$(gh run list --workflow ci.yml --event push --commit "$commit" --limit 1 \
    --json status,conclusion,url --jq '.[] | "\(.status) \(.conclusion) \(.url)"')"
  read -r status conclusion url <<<"${run:-missing - -}"
  if [ "$status" = completed ]; then
    break
  fi
  echo "waiting for CI on $commit ($status)"
  sleep 20
done

echo "CI on $commit: $conclusion $url"
if [ "$conclusion" != success ]; then
  echo "rerun it, then rerun this once it passes" >&2
  exit 1
fi
