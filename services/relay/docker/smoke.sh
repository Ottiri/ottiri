#!/usr/bin/env bash
# Docker test: build the image, run it on a fresh named volume, run the Relay contract suite
# (every scenario that needs one default-configured Relay) against the container, then restart
# the container and check a Ring survived.
#   relay/docker/smoke.sh        (from anywhere; needs docker and cargo)
set -euo pipefail
relay="$(cd "$(dirname "$0")/.." && pwd)"
image="ottiri-relay:smoke"
name="ottiri-relay-smoke-$$"
volume="ottiri-relay-smoke-$$"
port="${SMOKE_PORT:-18080}"
cleanup() {
  docker rm -f "$name" >/dev/null 2>&1 || true
  docker volume rm "$volume" >/dev/null 2>&1 || true
}
trap cleanup EXIT

docker build -t "$image" -f "$relay/docker/Dockerfile" "$relay"
docker volume create "$volume" >/dev/null
# Every request reaches the container without a client address, so all pairing opens share one
# rate-limit bucket and one address prefix: raise both limits out of the contract suite's way.
docker run -d --name "$name" -p "127.0.0.1:$port:8080" -v "$volume:/data" \
  -e PAIR_OPENS_PER_MINUTE=10000 -e PAIR_MAX_SLOTS_PER_PREFIX=1000 "$image" >/dev/null

wait_up() {
  for _ in $(seq 100); do
    if curl -fsS "http://127.0.0.1:$port/healthz" >/dev/null 2>&1; then return 0; fi
    sleep 0.2
  done
  docker logs "$name"
  echo "the relay did not come up" >&2
  return 1
}
contract() {
  RELAY_TARGET_URL="ws://127.0.0.1:$port" cargo test --locked --manifest-path "$relay/contract/Cargo.toml" -- "$@"
}

wait_up
contract
contract --ignored --exact smoke_seed
docker restart "$name" >/dev/null
wait_up
contract --ignored --exact smoke_persisted
echo "docker test passed"
