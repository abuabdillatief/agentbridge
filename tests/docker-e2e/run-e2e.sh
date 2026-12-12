#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/../.." && pwd)"
export PATH="$HOME/.cargo/bin:$PATH"

CONTAINER_NAME="agentbridge-e2e-ubuntu"
IMAGE_NAME="agentbridge-e2e:latest"
HOST_PORT="48791"
TMP_HOME="$(mktemp -d /tmp/agentbridge-e2e-XXXXXX)"
MOUNT_RW="$TMP_HOME/mounts/ubuntu-e2e/demo"
MOUNT_RO="$TMP_HOME/mounts/ubuntu-e2e/readonly-docs"
MOUNT_RW_PID=""
MOUNT_RO_PID=""

cleanup() {
  echo "[e2e] Cleaning up..."
  if [[ -n "$MOUNT_RW_PID" ]]; then
    kill -INT "$MOUNT_RW_PID" 2>/dev/null || true
    wait "$MOUNT_RW_PID" 2>/dev/null || true
  fi
  if [[ -n "$MOUNT_RO_PID" ]]; then
    kill -INT "$MOUNT_RO_PID" 2>/dev/null || true
    wait "$MOUNT_RO_PID" 2>/dev/null || true
  fi
  if [[ "$(uname -s)" == "Darwin" ]]; then
    /sbin/umount "$MOUNT_RW" 2>/dev/null || true
    /sbin/umount "$MOUNT_RO" 2>/dev/null || true
  fi
  docker rm -f "$CONTAINER_NAME" >/dev/null 2>&1 || true
  rm -rf "$TMP_HOME"
}
trap cleanup EXIT

export AGENTBRIDGE_HOME="$TMP_HOME/controller"
export AGENTBRIDGE_SECRET_BACKEND="file"

echo "[e2e] 1. Building macOS/host agentbridge CLI..."
cargo build -p agentbridge-cli --manifest-path "$ROOT_DIR/Cargo.toml"
CLI="$ROOT_DIR/target/debug/agentbridge"

echo "[e2e] 2. Building Linux static agentbridge-companion (aarch64-unknown-linux-musl)..."
if [[ "$(uname -s)" == "Darwin" ]]; then
  ZIG_BIN="/tmp/zig-cross/zig-macos-aarch64-0.13.0/zig"
  if [[ ! -x "$ZIG_BIN" ]]; then
    echo "FAIL: Zig cross-compiler not found at $ZIG_BIN"
    exit 1
  fi
  WRAP_CC="$TMP_HOME/zig-cc-aarch64-musl.sh"
  cat > "$WRAP_CC" <<EOF
#!/usr/bin/env bash
args=()
for a in "\$@"; do
  case "\$a" in
    --target=*|-Wl,--fix-cortex-a53-843419|--fix-cortex-a53-843419) ;;
    *) args+=("\$a") ;;
  esac
done
exec "$ZIG_BIN" cc -target aarch64-linux-musl "\${args[@]}"
EOF
  chmod +x "$WRAP_CC"
  WRAP_AR="$TMP_HOME/zig-ar.sh"
  cat > "$WRAP_AR" <<EOF
#!/usr/bin/env bash
exec "$ZIG_BIN" ar "\$@"
EOF
  chmod +x "$WRAP_AR"

  RUSTFLAGS="-C link-self-contained=no" \
  CC_aarch64_unknown_linux_musl="$WRAP_CC" \
  AR_aarch64_unknown_linux_musl="$WRAP_AR" \
  CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER="$WRAP_CC" \
    cargo build --target aarch64-unknown-linux-musl -p agentbridge-companion --manifest-path "$ROOT_DIR/Cargo.toml"
  COMPANION_BIN="$ROOT_DIR/target/aarch64-unknown-linux-musl/debug/agentbridge-companion"
else
  cargo build -p agentbridge-companion --manifest-path "$ROOT_DIR/Cargo.toml"
  COMPANION_BIN="$ROOT_DIR/target/debug/agentbridge-companion"
fi

echo "[e2e] 3. Building Ubuntu 24.04 runtime image..."
DOCKER_ENDPOINT="$(docker context inspect --format '{{.Endpoints.docker.Host}}' 2>/dev/null || echo 'unix:///var/run/docker.sock')"
mkdir -p "$TMP_HOME/docker-cfg"
echo '{}' > "$TMP_HOME/docker-cfg/config.json"
DOCKER_HOST="$DOCKER_ENDPOINT" DOCKER_CONFIG="$TMP_HOME/docker-cfg" \
  docker build -f "$ROOT_DIR/tests/docker-e2e/Dockerfile" -t "$IMAGE_NAME" "$ROOT_DIR"

echo "[e2e] 4. Starting isolated Ubuntu 24.04 companion container on 127.0.0.1:$HOST_PORT..."
docker rm -f "$CONTAINER_NAME" >/dev/null 2>&1 || true
docker run -d --name "$CONTAINER_NAME" \
  -p "127.0.0.1:${HOST_PORT}:48721" \
  -v "$COMPANION_BIN:/usr/local/bin/agentbridge-companion:ro" \
  "$IMAGE_NAME" >/dev/null

for _ in $(seq 1 30); do
  if docker logs "$CONTAINER_NAME" 2>&1 | grep -q "listening on"; then
    break
  fi
  sleep 0.5
done
docker logs "$CONTAINER_NAME" 2>&1 | tail -n 5

echo "[e2e] 5. Issuing single-use pairing token inside Ubuntu container..."
TOKEN="$(docker exec "$CONTAINER_NAME" agentbridge-companion pair-token --raw)"
echo "[e2e]    Token received (redacted prefix: ${TOKEN:0:8}...)"

echo "[e2e] 6. Pairing from macOS host controller over mTLS..."
"$CLI" pair 127.0.0.1 --port "$HOST_PORT" --name ubuntu-e2e --token "$TOKEN"

echo "[e2e] 7. Querying live MachineInfo over mTLS..."
"$CLI" info ubuntu-e2e

echo "[e2e] 8. Mounting remote 'demo' workspace kextlessly at $MOUNT_RW..."
"$CLI" mount ubuntu-e2e demo --mount-point "$MOUNT_RW" >"$TMP_HOME/mount-rw.log" 2>&1 &
MOUNT_RW_PID=$!

for _ in $(seq 1 30); do
  if [[ -f "$MOUNT_RW/hello.txt" ]]; then
    break
  fi
  sleep 0.5
done

if [[ ! -f "$MOUNT_RW/hello.txt" ]]; then
  echo "FAIL: mount did not become ready. Log:"
  cat "$TMP_HOME/mount-rw.log"
  exit 1
fi

echo "[e2e]    Verifying live read from mounted workspace..."
CONTENT="$(cat "$MOUNT_RW/hello.txt")"
[[ "$CONTENT" == "hello from ubuntu container" ]] || { echo "FAIL: unexpected content: $CONTENT"; exit 1; }
echo "[e2e]    Read OK: '$CONTENT'"

echo "[e2e]    Verifying live create + edit + rename + delete from macOS -> Ubuntu container..."
echo "created from macOS over AgentBridge" > "$MOUNT_RW/from-host.txt"
REMOTE_CHECK="$(docker exec "$CONTAINER_NAME" cat /home/devuser/workspace-rw/from-host.txt)"
[[ "$REMOTE_CHECK" == "created from macOS over AgentBridge" ]] || { echo "FAIL: remote create mismatch"; exit 1; }
echo "[e2e]    Create verified live inside Ubuntu container!"

echo "edited line 2" >> "$MOUNT_RW/from-host.txt"
REMOTE_LINES="$(docker exec "$CONTAINER_NAME" sh -c 'wc -l < /home/devuser/workspace-rw/from-host.txt' | tr -d ' ')"
[[ "$REMOTE_LINES" == "2" ]] || { echo "FAIL: expected 2 lines, got $REMOTE_LINES"; exit 1; }
echo "[e2e]    Edit verified live inside Ubuntu container!"

mkdir -p "$MOUNT_RW/nested"
mv "$MOUNT_RW/from-host.txt" "$MOUNT_RW/nested/moved.txt"
docker exec "$CONTAINER_NAME" test -f /home/devuser/workspace-rw/nested/moved.txt
rm "$MOUNT_RW/nested/moved.txt"
rmdir "$MOUNT_RW/nested"
echo "[e2e]    Mkdir + rename + delete verified live inside Ubuntu container!"

echo "[e2e] 9. Mounting read-only 'readonly-docs' workspace and verifying write rejection..."
"$CLI" mount ubuntu-e2e readonly-docs --mount-point "$MOUNT_RO" >"$TMP_HOME/mount-ro.log" 2>&1 &
MOUNT_RO_PID=$!
for _ in $(seq 1 30); do
  if [[ -f "$MOUNT_RO/spec.md" ]]; then
    break
  fi
  sleep 0.5
done
RO_CONTENT="$(cat "$MOUNT_RO/spec.md")"
[[ "$RO_CONTENT" == "immutable reference doc" ]] || { echo "FAIL: RO read mismatch"; exit 1; }
if (echo "should fail" > "$MOUNT_RO/hack.txt") 2>/dev/null; then
  echo "FAIL: write to read-only mount unexpectedly succeeded!"
  exit 1
fi
echo "[e2e]    Read-only enforcement verified!"

echo "[e2e] 10. Verifying Remote Execution (Slice 4) inside Ubuntu container..."
EXEC_UNAME="$("$CLI" exec ubuntu-e2e -w demo -- uname -s)"
echo "[e2e]    Remote uname: $EXEC_UNAME"
[[ "$EXEC_UNAME" == "Linux" ]] || { echo "FAIL: expected Linux, got $EXEC_UNAME"; exit 1; }

"$CLI" exec ubuntu-e2e -w demo -- git status --short

set +e
"$CLI" exec ubuntu-e2e -w demo -- /bin/sh -c "exit 42"
NZ_CODE=$?
set -e
[[ "$NZ_CODE" == "42" ]] || { echo "FAIL: expected exit 42, got $NZ_CODE"; exit 1; }
echo "[e2e]    Non-zero exit code (42) propagated cleanly!"

set +e
"$CLI" exec ubuntu-e2e -w demo --timeout 1 -- sleep 5
TO_CODE=$?
set -e
[[ "$TO_CODE" == "124" ]] || { echo "FAIL: expected timeout exit 124, got $TO_CODE"; exit 1; }
echo "[e2e]    Timeout + process-group kill (124) verified!"

echo "[e2e] ALL LIVE DOCKER UBUNTU E2E CHECKS PASSED!"
