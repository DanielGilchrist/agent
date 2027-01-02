#!/usr/bin/env sh
# Prints the path of a Zig that can build libghostty: $ZIG, else the one on
# the PATH when its version fits, else one downloaded into target/.
set -eu

version=0.17.1
if [ -n "${ZIG-}" ]; then
  echo "$ZIG"
  exit
fi
case "$(zig version 2>/dev/null || true)" in
  "${version%.*}".*) command -v zig; exit ;;
esac

case "$(uname -sm)" in
  "Darwin arm64")  platform=aarch64-macos sum=75f1bc7a1e9852f17ec9a0c1895f767c4ec56d46bc8a834920eece1d0359dd8d ;;
  "Darwin x86_64") platform=x86_64-macos  sum=9af07b20319fbd0c92ee46ad23e81d6a782b1aaea2cfb8dcbff35f1d2c7ddbb7 ;;
  "Linux x86_64")  platform=x86_64-linux  sum=3581863e3cbcfd0fce0efc682ce7e9e93da96668a977791d356a26d2a7e9b17a ;;
  "Linux aarch64") platform=aarch64-linux sum=a1546d5646eb184437918d6635ca6b762a0e889eac09cef720ee7a1ed3fe7795 ;;
  *) echo "$0: put Zig ${version%.*} on the PATH, there is none to download for $(uname -sm)" >&2; exit 1 ;;
esac

cd "$(dirname "$0")"
mkdir -p "${CARGO_TARGET_DIR:-target}"
target="$(cd "${CARGO_TARGET_DIR:-target}" && pwd)"
name="zig-$platform-$version"
if [ ! -d "$target/$name" ]; then
  fresh="$(mktemp -d "$target/.zig.XXXXXX")"
  trap 'rm -rf "$fresh"' EXIT
  echo "downloading Zig $version" >&2
  curl -fsSL "https://ziglang.org/download/$version/$name.tar.xz" -o "$fresh/zig.tar.xz"
  if command -v sha256sum >/dev/null; then
    got="$(sha256sum "$fresh/zig.tar.xz")"
  else
    got="$(shasum -a 256 "$fresh/zig.tar.xz")"
  fi
  if [ "${got%% *}" != "$sum" ]; then
    echo "$0: the Zig that was downloaded isn't the one expected" >&2
    exit 1
  fi
  tar -xJf "$fresh/zig.tar.xz" -C "$fresh"
  # Another run may have put it there since, and be building with it.
  [ -d "$target/$name" ] || mv "$fresh/$name" "$target/$name"
fi
echo "$target/$name/zig"
