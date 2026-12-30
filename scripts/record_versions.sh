#!/usr/bin/env bash
# Records installed tool versions into versions.txt.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
export PATH="$HOME/.blood/bin:$PATH"
cat > "$ROOT/versions.txt" <<EOF
captured_at=$(date -u +%Y-%m-%dT%H:%M:%SZ)
os=$(head -1 /etc/os-release | cut -d= -f2-)
kernel=$(uname -r)
cpu_threads=$(nproc)
rustc=$(rustc --version)
cargo=$(cargo --version)
rustfmt=$(rustfmt --version)
clippy=$(cargo clippy --version)
gcc=$(gcc --version | head -1)
gxx=$(g++ --version | head -1)
clang=$(clang --version | head -1)
cmake=$(cmake --version | head -1)
ninja=$(ninja --version)
blood=$(/root/.blood/bin/blood --version)
memory=$(free -h | awk '/Mem:/{print $2}')
EOF
cat "$ROOT/versions.txt"
