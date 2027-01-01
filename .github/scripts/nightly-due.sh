#!/usr/bin/env bash
# Prints whether a nightly of a commit is due: none has been published since the
# last 15:00 UTC, and the published one was built from another commit. "anytime"
# leaves out the first rule. A draft is one that wasn't published.
#
#   nightly-due.sh <commit> <daily|anytime>
set -euo pipefail

if ! release="$(gh release view nightly --json body,assets,isDraft 2>&1)"; then
  if [ "$release" != "release not found" ]; then
    echo "$release" >&2
    exit 1
  fi
  release='{"body":"","assets":[],"isDraft":false}'
fi

jq -r --arg commit "$1" --arg when "$2" --argjson now "${NOW:-$(date +%s)}" '
  (15 * 3600) as $start
  | (($now - $start) / 86400 | floor * 86400 + $start) as $today
  | ([.assets[].createdAt | fromdateiso8601] | max // 0) as $published
  | .isDraft or (.body | contains($commit) | not) and ($when == "anytime" or $published < $today)
' <<<"$release"
