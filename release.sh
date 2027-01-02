#!/usr/bin/env bash
# Releases the commit a local tag is on, which can be any on main. Builds this
# machine's binary here and uploads it to a draft, then pushes the tag, and
# GitHub builds the other platforms and publishes.
#
#   git tag v1.2.3 <commit> && ./release.sh v1.2.3
set -euo pipefail
cd "$(dirname "$0")"
fail() {
  echo "$0: $1" >&2
  exit 1
}

tag="${1:-}"
[ -n "$tag" ] || fail "say which tag to release, such as v1.2.3"
commit="$(git rev-parse --verify --quiet "refs/tags/$tag^{commit}")" ||
  fail "there is no tag $tag here. Make it with: git tag $tag <commit>"
# With fetch.pruneTags on, a fetch deletes a tag that wasn't pushed.
git -c fetch.pruneTags=false fetch --quiet origin main
git merge-base --is-ancestor "$commit" origin/main || fail "$tag isn't on origin's main"
version="$(git show "$commit:Cargo.toml" | .github/scripts/version.sh)"
[ "$tag" = "v$version" ] || fail "$tag is on a commit whose Cargo.toml says $version"
untagged() {
  local tagged
  tagged="$(git ls-remote origin "refs/tags/$tag")" || fail "couldn't ask origin for $tag"
  [ -z "$tagged" ] || fail "$tag is already tagged, so raise the version in Cargo.toml"
}
# Git refuses to fetch a tag that moved, so a tag that was ever pushed for
# another commit stays that commit's, also once it is deleted.
unused() {
  local pushed
  pushed="$(gh run list --workflow release.yml --branch "$tag" --limit 100 --json headSha --jq '.[].headSha')" ||
    fail "couldn't ask GitHub for the releases of $tag"
  [ -z "$(grep -vxF "$commit" <<<"$pushed" | tr -d '[:space:]')" ] ||
    fail "$tag was pushed for another commit, so raise the version in Cargo.toml"
}
untagged
unused
platform="$(jq -c --arg uname "$(uname -sm)" '.[] | select(.uname == $uname)' <<<"$(git show "$commit:.github/platforms.json")")"
[ -n "$platform" ] || fail "nothing is released for $(uname -sm). Push the tag $tag and GitHub builds every platform"
target="$(jq -r .target <<<"$platform")"
name="$(jq -r .name <<<"$platform")"

.github/scripts/ci-passed.sh "$commit"

fresh="$(mktemp -d)"
trap 'rm -rf "$fresh"' EXIT
git clone --quiet --no-checkout . "$fresh/agent"
git -C "$fresh/agent" checkout --quiet --detach "$commit"
(
  cd "$fresh/agent"
  rustup target add "$target"
  # Versions up to 0.4.0 have none.
  if [ -e ghostty.sh ]; then ./ghostty.sh; fi
  env -u CARGO_TARGET_DIR cargo test --workspace --locked --no-fail-fast
  env -u CARGO_TARGET_DIR .github/scripts/build.sh stable "$target" "$name"
)

untagged
state="$(.github/scripts/state.sh "$tag")"
case "$state" in
  none) ;;
  draft) gh release delete "$tag" --yes ;;
  *) fail "$tag is already published" ;;
esac
gh release create "$tag" "$fresh/agent/dist/$name" --draft --target "$commit" --title "$tag" --generate-notes
git push origin "$commit:refs/tags/$tag"
