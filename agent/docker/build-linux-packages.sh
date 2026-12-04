#!/usr/bin/env bash
# Builds the static musl agent and its .deb/.rpm inside Docker.
#
#   CA_CERT_FILE=/path/ca.pem SERVER_ADDRESS=host SERVER_PORT=443 \
#   MOXIDIZE_ENROLL_TOKEN=... agent/docker/build-linux-packages.sh [out_dir] [-- extra xtask args]
#
# Output: <out_dir>/ (default dist/linux) with moxidize-agent*.deb and moxidize-agent*.rpm
set -euo pipefail

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
out="${1:-$repo/dist/linux}"
[ $# -gt 0 ] && shift
[ "${1:-}" = "--" ] && shift

: "${CA_CERT_FILE:?CA_CERT_FILE must point to the CA pem baked into the agent}"
: "${SERVER_ADDRESS:?SERVER_ADDRESS is required}"
: "${SERVER_PORT:=443}"
: "${MOXIDIZE_ENROLL_TOKEN:=}"
image="${BUILDER_IMAGE:-moxidize-build-musl}"
arch="${ARCH:-x64}"

mkdir -p "$out"
docker build -q -t "$image" -f "$repo/agent/docker/Dockerfile.build-musl" "$repo/agent/docker" >/dev/null

# CA_CERT is read with include_bytes!/env at compile time, so it must exist at this path in the container.
docker run --rm \
    -v "$repo":/work \
    -v "$(realpath "$CA_CERT_FILE")":/ca/ca.pem:ro \
    -v "$(realpath "$out")":/out \
    -v moxidize-musl-target:/target \
    -v moxidize-musl-registry:/usr/local/cargo/registry \
    -e CA_CERT=/ca/ca.pem \
    -e SERVER_ADDRESS="$SERVER_ADDRESS" \
    -e SERVER_PORT="$SERVER_PORT" \
    -e MOXIDIZE_ENROLL_TOKEN="$MOXIDIZE_ENROLL_TOKEN" \
    -e CARGO_TARGET_DIR=/target \
    "$image" \
    bash -euo pipefail -c '
        cargo run -q -p xtask -- build-agent-installer --target-os linux --musl --architecture '"$arch"' --target-dir /target "$@"
        find /target -path "*/debian/moxidize-agent_*.deb" -o -path "*/generate-rpm/moxidize-agent-*.rpm" \
            | xargs -I{} cp {} /out/
        chown '"$(id -u):$(id -g)"' /out/*
    ' _ "$@"

ls -l "$out"
