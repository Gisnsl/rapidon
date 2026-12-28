#!/usr/bin/env bash
# Start a local test server, run the C++ test and the C smoke test
# against it, then stop the server. Prefers the standalone C++ test
# server built by CMake (rapidon_test_server, no Python needed) and
# falls back to tests/testserver/server.py.
#
# Usage: tests/run_tests.sh [build-dir]   (default: cpp/build)
# Build first:  cmake -S cpp -B cpp/build && cmake --build cpp/build
set -euo pipefail

CPP_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BUILD_DIR="${1:-$CPP_DIR/build}"
PORT="${RAPIDON_TEST_PORT:-8937}"
BASE="http://127.0.0.1:$PORT"

for exe in rapidon_cpp_test rapidon_c_smoke; do
  if [ ! -x "$BUILD_DIR/$exe" ]; then
    echo "missing $BUILD_DIR/$exe — build first:" >&2
    echo "  cmake -S \"$CPP_DIR\" -B \"$BUILD_DIR\" && cmake --build \"$BUILD_DIR\"" >&2
    exit 2
  fi
done

if [ -x "$BUILD_DIR/rapidon_test_server" ]; then
  "$BUILD_DIR/rapidon_test_server" "$PORT" &
else
  python3 "$CPP_DIR/../tests/testserver/server.py" --host 127.0.0.1 --port "$PORT" &
fi
SERVER_PID=$!
trap 'kill "$SERVER_PID" 2>/dev/null || true' EXIT

# Wait until the port accepts connections (max ~5s).
for _ in $(seq 1 50); do
  if (exec 3<>"/dev/tcp/127.0.0.1/$PORT") 2>/dev/null; then
    exec 3>&- 3<&-
    break
  fi
  sleep 0.1
done

export LD_LIBRARY_PATH="$CPP_DIR/../crates/rapidon-ffi/target/release:${LD_LIBRARY_PATH:-}"
echo "== rapidon_cpp_test =="
"$BUILD_DIR/rapidon_cpp_test" "$BASE"
echo "== rapidon_c_smoke =="
"$BUILD_DIR/rapidon_c_smoke" "$BASE"
echo "run_tests.sh: OK"
