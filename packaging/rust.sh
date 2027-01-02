#!/usr/bin/env bash
# Installs Rust on the machines of GitHub. A download there breaks off now and then, so it tries three times.
set -euo pipefail
for wait in ${RUST_WAITS-20 60}; do
  if rustup toolchain install --profile minimal "$@"; then exit; fi
  echo "Again in $wait seconds"
  sleep "$wait"
done
rustup toolchain install --profile minimal "$@"
