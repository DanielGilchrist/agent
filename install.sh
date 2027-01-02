#!/usr/bin/env sh
# Builds `agent` and installs it to ~/.local/bin, replacing any previous
# build. Sessions record the path it's installed at, so keep it stable:
# never point them at a target/ build.
#
#   ./install.sh              installs `agent`
#   ./install.sh --as intern  installs it as `intern`, and it calls itself that
set -eu

name=agent
case "${1-}" in
  "") ;;
  --as) name="${2:?--as needs a name}" ;;
  *) echo "usage: $0 [--as <name>]" >&2; exit 2 ;;
esac
case "$name" in
  [!a-zA-Z]* | *[!a-zA-Z0-9_-]*)
    echo "$0: a name is letters, digits, - and _, starting with a letter: $name" >&2
    exit 2
    ;;
esac

cd "$(dirname "$0")"
commit="$(git rev-parse --short HEAD 2>/dev/null || true)"
if [ -n "$commit" ] && [ -n "$(git status --porcelain 2>/dev/null)" ]; then
  commit="$commit+changes"
fi
if [ -n "$commit" ]; then
  export AGENT_BUILD_COMMIT="$commit"
fi
ZIG="$(./zig.sh)"
export ZIG
cargo build --release --locked --package agent

bin="$HOME/.local/bin"
mkdir -p "$bin"
built="${CARGO_TARGET_DIR:-target}/release/agent"
fresh="$(mktemp "$bin/.$name.XXXXXX")"
trap 'rm -f "$fresh"' EXIT
cp "$built" "$fresh"
chmod 755 "$fresh"
mv -f "$fresh" "$bin/$name"
trap - EXIT
echo "installed $("$bin/$name" --version) to $bin/$name"
