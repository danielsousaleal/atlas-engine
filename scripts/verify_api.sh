#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BIN="$ROOT/core/target/release/atlas"
DATA="$(mktemp -d /tmp/atlas_api_smoke.XXXXXX)"
LOG="$DATA/serve.log"
"$BIN" serve --data-dir "$DATA/data" --addr 127.0.0.1:9080 >"$LOG" 2>&1 &
PID=$!
cleanup() {
    kill "$PID" 2>/dev/null || true
    wait "$PID" 2>/dev/null || true
    rm -rf "$DATA"
}
trap cleanup EXIT
ready=0
for _ in $(seq 1 100); do
    if curl -fsS http://127.0.0.1:9080/health >/dev/null 2>&1; then
        ready=1
        break
    fi
    sleep 0.05
done
if [ "$ready" -ne 1 ]; then
    echo "API server did not become ready" >&2
    cat "$LOG" >&2 || true
    exit 1
fi
python3 "$ROOT/tests/api_smoke.py" http://127.0.0.1:9080
echo "api smoke: ok"
