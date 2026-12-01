#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."
export BINBIN_IMAGE="${1:-binbin:local}"
arch="${2:-}"
export COMPOSE_PROJECT_NAME="binbin-smoke-$$"
export BINBIN_HOST_ADDRESS=127.0.0.1
export BINBIN_HOST_PORT="${BINBIN_SMOKE_PORT:-$(python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')}"
export BINBIN_PUBLIC_URL="http://127.0.0.1:$BINBIN_HOST_PORT"
export BINBIN_MAX_ENTRIES=1000
export BINBIN_MAX_FILE_BYTES=1073741824
export BINBIN_MAX_PASTE_BYTES=1048576

cleanup() { docker compose down --volumes --remove-orphans >/dev/null; }
trap cleanup EXIT

if [[ -n "$arch" ]]; then
    export DOCKER_DEFAULT_PLATFORM="linux/$arch"
    actual="$(docker image inspect --format '{{.Os}}/{{.Architecture}}' "$BINBIN_IMAGE")"
    [[ "$actual" == "linux/$arch" ]]
fi
python3 scripts/smoke.py
