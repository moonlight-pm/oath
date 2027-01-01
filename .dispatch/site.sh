#!/usr/bin/env bash
set -euo pipefail

check_only=0
if [ "${1:-}" = "--check" ]; then
  check_only=1
fi

export CF_SEND_TELEMETRY=false
export SITE_DOMAIN=oath.moonlight.pm

npm ci
cargo test --locked
cargo run --release --locked
npx --no-install cf build

if [ "$check_only" -eq 1 ]; then
  npx --no-install cf deploy --prebuilt --dry-run
fi
