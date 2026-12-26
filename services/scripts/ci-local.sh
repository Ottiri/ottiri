#!/usr/bin/env bash
# Local product checks. Workers run on local workerd, never the Hosted Relay.
#   scripts/ci-local.sh                 # push, relay
#   scripts/ci-local.sh --docker        # plus relay/docker/smoke.sh (needs Docker)
#   scripts/ci-local.sh --only relay    # one part: push, relay, docker
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
unset RELAY_TARGET_URL  # Always let the contract runner start its own workerd instances.
export WRANGLER_SEND_METRICS=false
parts=(push relay)
only=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --docker) parts+=(docker) ;;
    --only) only=$2; shift ;;
    *) echo "unknown argument $1" >&2; exit 2 ;;
  esac
  shift
done
[[ -n $only ]] && parts=("$only")

step() { printf '\n== %s\n' "$*"; }
failed=()
run() { # run <name> <command...>: record a failure and go on, so one run shows everything
  local name=$1; shift
  step "$name"
  if ! "$@"; then failed+=("$name"); fi
}

push_() {
  # The push tests import the Mobile subscription client, which needs the app's packages.
  local app=$root/../apps/mobile/app
  [[ -f $app/package.json ]] || { echo "no Mobile app at $app"; return 1; }
  if [[ ! -d "$app/node_modules" ]]; then
    (cd "$app" && npm ci --no-audit --no-fund >/dev/null) || return 1
  fi
  cd "$root/push"
  npm ci --no-audit --no-fund >/dev/null && npm run typecheck && npm test
}

relay() {
  cd "$root/relay"
  # test/unit/membership-workerd.test.ts runs the built Worker (dist/) on workerd: build first.
  npm ci --no-audit --no-fund >/dev/null && npm run check:gateway-copy && npm run typecheck \
    && npm run build >/dev/null && npm run test:unit && npm run test:contract
}

docker_() { cd "$root/relay" && docker/smoke.sh; }

for p in "${parts[@]}"; do
  case "$p" in
    push) run push push_ ;;
    relay) run relay relay ;;
    docker) run docker docker_ ;;
    *) echo "unknown part $p" >&2; exit 2 ;;
  esac
done

echo
if [[ ${#failed[@]} -gt 0 ]]; then
  echo "FAILED: ${failed[*]}"
  exit 1
fi
echo "ok: ${parts[*]}"
