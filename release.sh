#!/usr/bin/env bash
# Releases the version in Cargo.toml from the commit main is on. Builds this
# machine's binary here and uploads it to a draft, then pushes the tag, and
# GitHub builds the other platforms and publishes.
#
#   ./release.sh
set -euo pipefail
cd "$(dirname "$0")"
fail() {
  echo "$0: $1" >&2
  exit 1
}

git fetch --quiet origin main
commit="$(git rev-parse origin/main)"
[ "$(git rev-parse HEAD)" = "$commit" ] || fail "this checkout isn't on the commit origin/main is on"
changes="$(git status --porcelain --untracked-files=no)"
[ -z "$changes" ] || fail "this checkout has changes"
tag="v$(.github/scripts/version.sh < Cargo.toml)"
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
platform="$(jq -c --arg uname "$(uname -sm)" '.[] | select(.uname == $uname)' .github/platforms.json)"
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
  ./ghostty.sh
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
