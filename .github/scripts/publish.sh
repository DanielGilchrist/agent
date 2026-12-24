#!/usr/bin/env bash
# Publishes the release of a tag from the binaries in dist/ and the ones its
# draft already has. A version like 0.2.0-rc1 stays off the stable channel.
#
#   publish.sh <tag> <commit>
set -euo pipefail
tag="$1" commit="$2"
scripts="$(cd "$(dirname "$0")" && pwd)"

missing="$("$scripts/missing.sh" "$tag" "$commit" | jq -r '.[].name')"
mkdir -p dist
cd dist
names="$(jq -r '.[].name' "$scripts/../platforms.json")"
for name in $names; do
  if ! grep -qxF "$name" <<<"$missing"; then
    gh release download "$tag" --pattern "$name" --clobber
  fi
done
sha256sum $names > SHA256SUMS
case "$tag" in
  *-*) kind=--prerelease ;;
  *) kind=--latest ;;
esac
state="$("$scripts/state.sh" "$tag")"
case "$state" in
  none) gh release create "$tag" $names SHA256SUMS "$kind" --target "$commit" --verify-tag --generate-notes ;;
  draft)
    gh release upload "$tag" $missing SHA256SUMS --clobber
    gh release edit "$tag" --draft=false "$kind"
    ;;
  *) echo "$tag is already published" >&2; exit 1 ;;
esac
