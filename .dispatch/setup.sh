#!/usr/bin/env bash
set -euo pipefail

export DEBIAN_FRONTEND=noninteractive
apt-get update -qq
apt-get install -y -qq --no-install-recommends \
  git ca-certificates curl build-essential pkg-config openssh-client xz-utils
rm -rf /var/lib/apt/lists/*

curl -fsSL https://sh.rustup.rs | sh -s -- -y --no-modify-path --profile minimal --default-toolchain 1.99.1
ln -sf "${HOME}/.cargo/bin/rustc" /usr/local/bin/rustc
ln -sf "${HOME}/.cargo/bin/cargo" /usr/local/bin/cargo
ln -sf "${HOME}/.cargo/bin/rustup" /usr/local/bin/rustup

node -v
npm -v
rustc --version
cargo --version
git --version
