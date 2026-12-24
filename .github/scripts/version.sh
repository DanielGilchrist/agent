#!/usr/bin/env bash
# Prints the version in the root Cargo.toml given on stdin.
set -euo pipefail
sed -n 's/^version = "\(.*\)"$/\1/p' | head -1
