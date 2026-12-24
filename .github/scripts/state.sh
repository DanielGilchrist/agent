#!/usr/bin/env bash
# Prints whether the release of a tag is a `draft`, `published` or `none`.
#
#   state.sh <tag>
set -euo pipefail
drafts="$(gh release list --limit 100 --json tagName,isDraft --jq ".[] | select(.tagName == \"$1\").isDraft")"
case "$drafts" in
  "") echo none ;;
  true) echo draft ;;
  false) echo published ;;
  *) echo "$1 has more than one release" >&2; exit 1 ;;
esac
