#!/usr/bin/env bash
# Reproduces the toolchain installation performed for ATLAS.
set -euo pipefail

if ! command -v clang >/dev/null 2>&1 || ! command -v cmake >/dev/null 2>&1 || ! command -v ninja >/dev/null 2>&1; then
    apt-get update -qq
    apt-get install -y -qq clang cmake ninja-build jq
fi

if ! command -v rustup >/dev/null 2>&1; then
    curl -fsSL https://sh.rustup.rs | sh -s -- -y --default-toolchain stable --component rustfmt --component clippy
    export PATH="$HOME/.cargo/bin:$PATH"
fi
rustup component add rustfmt clippy >/dev/null 2>&1 || true

if [ ! -x "$HOME/.blood/bin/blood" ]; then
    tmp="$(mktemp -d)"
    trap 'rm -rf "$tmp"' EXIT
    curl -fsSL https://raw.githubusercontent.com/anomalyco/blood/HEAD/tools/install/install.sh -o "$tmp/install.sh"
    sh "$tmp/install.sh"
fi
export PATH="$HOME/.blood/bin:$PATH"
blood --version

echo "Toolchain ready:"
rustc --version
gcc --version | head -1
g++ --version | head -1
clang --version | head -1
cmake --version | head -1
ninja --version
blood --version
