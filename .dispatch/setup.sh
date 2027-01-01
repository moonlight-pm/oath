#!/usr/bin/env bash
set -euo pipefail

export DEBIAN_FRONTEND=noninteractive
apt-get update -qq
apt-get install -y -qq --no-install-recommends \
  git ca-certificates curl build-essential pkg-config rustc cargo openssh-client xz-utils
rm -rf /var/lib/apt/lists/*

node -v
npm -v
rustc --version
cargo --version
git --version
ssh-keygen -V 2>&1 || true
