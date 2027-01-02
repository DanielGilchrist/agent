#!/usr/bin/env sh
# Downloads the compiled Ghostty library that Cargo links, to the path in
# .cargo/config.toml. Ghostty publishes none for Linux, so that one comes from
# conda-forge. It is built without libc, so it links with glibc and musl alike.
set -eu

cd "$(dirname "$0")"
dir="$(sed -n 's/^GHOSTTY_DIR = { value = "\([^"]*\)".*/\1/p' .cargo/config.toml)"
version="${dir##*/ghostty-vt-}"
version="${version%%-*}"
library="$dir/lib/libghostty-vt.a"
if [ -f "$library" ]; then
  exit
fi

official="https://release.files.ghostty.org/libghostty-vt/$version"
conda=https://conda.anaconda.org/conda-forge
case "$(uname -sm)" in
  Darwin*)
    url="$official/ghostty-vt-$version.xcframework.zip"
    sum=b5f38b438b152a9814ecb17b97b8303e61a56533613034f4486af4395def236a
    ;;
  "Linux x86_64")
    url="$conda/linux-64/libghostty-vt-$version-h862dfd4_0.conda"
    sum=e888b65034c0bb79df75f35429f88aa84387f53ee08aa95b6b5f3da5bc6399a0
    ;;
  "Linux aarch64")
    url="$conda/linux-aarch64/libghostty-vt-$version-h551d7ce_0.conda"
    sum=894ead44717898de3f8768538f26a90271b1e5bba895d7f88804ca5cb07b16b3
    ;;
  *) echo "$0: there is no Ghostty library to download for $(uname -sm)" >&2; exit 1 ;;
esac
needs="curl unzip"
case "$url" in *.conda) needs="$needs zstd rustup" ;; esac
for tool in $needs; do
  command -v "$tool" >/dev/null || { echo "$0: install $tool first" >&2; exit 1; }
done

mkdir -p target
fresh="$(mktemp -d target/.ghostty.XXXXXX)"
trap 'rm -rf "$fresh"' EXIT
curl -fsSL "$url" -o "$fresh/download"
if command -v sha256sum >/dev/null; then
  got="$(sha256sum "$fresh/download")"
else
  got="$(shasum -a 256 "$fresh/download")"
fi
if [ "${got%% *}" != "$sum" ]; then
  echo "$0: $url isn't the file expected" >&2
  exit 1
fi

unzip -q "$fresh/download" -d "$fresh/unpacked"
mkdir -p "$fresh/ready/lib"
case "$url" in
  *.conda)
    zstd -dqc "$fresh"/unpacked/pkg-*.tar.zst | tar -xf - -C "$fresh/unpacked"
    mv "$fresh/unpacked/include" "$fresh/ready/include"
    # Without libc it has a calloc that always fails and a free that does
    # nothing, which would replace the real ones in all of the program. GNU's
    # objcopy can't read this archive, so this is the one that comes with Rust.
    rustup component add llvm-tools
    objcopy="$(find "$(rustc --print sysroot)/lib/rustlib" -name llvm-objcopy)"
    "$objcopy" --localize-symbol=calloc --localize-symbol=free \
      "$fresh/unpacked/lib/libghostty-vt.a" "$fresh/ready/lib/libghostty-vt.a"
    ;;
  *)
    macos="$fresh/unpacked/ghostty-vt.xcframework/macos-arm64_x86_64"
    mv "$macos/Headers" "$fresh/ready/include"
    mv "$macos/libghostty-vt.a" "$fresh/ready/lib/"
    ;;
esac
# CI's cache keeps the folders and drops what is in them. Another run may have
# finished since, and be building with its own.
if [ ! -f "$library" ]; then
  rm -rf "$dir"
  mv "$fresh/ready" "$dir"
fi
