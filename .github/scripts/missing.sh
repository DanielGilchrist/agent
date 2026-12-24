#!/usr/bin/env bash
# Prints the platforms a release still needs building for, as a JSON array.
# Fails when the release is published, or its draft isn't one `release.sh` made
# for this commit. Only a token that can write contents sees a draft.
#
#   missing.sh <tag> <commit>
set -euo pipefail
tag="$1" commit="$2"
platforms="$(dirname "$0")/../platforms.json"

releases="$(gh api --paginate "repos/{owner}/{repo}/releases" \
  --jq ".[] | select(.tag_name == \"$tag\") | {draft, from: .target_commitish, names: [.assets[].name], uploaded: [.assets[] | select(.state == \"uploaded\").name]}")"
wrong="$(jq -rs --arg commit "$commit" --slurpfile platforms "$platforms" '
  if length > 1 then "has more than one release"
  elif any(.[]; .draft | not) then "is already published"
  elif any(.[]; .from != $commit) then "has a draft built from \(.[0].from), not \($commit)"
  else ([.[].names[]] - [$platforms[0][].name, "SHA256SUMS"]) as $unknown
    | if $unknown == [] then empty else "has files nothing here builds: \($unknown | join(", "))" end
  end' <<<"$releases")"
if [ -n "$wrong" ]; then
  echo "$tag $wrong" >&2
  exit 1
fi
jq -cs --slurpfile platforms "$platforms" '[.[].uploaded[]] as $uploaded
  | $platforms[0] | map(select(.name as $name | $uploaded | index($name) | not))' <<<"$releases"
