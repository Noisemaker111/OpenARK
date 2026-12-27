#!/usr/bin/env bash
# `bash tools/rust-warm.sh save|use`, run in the queue's checkout (~/.queue/OpenARK): keeps trunk's compiled Rust between
# GitHub runners. `save` (warm.yml) builds every live crate's tests and notes the commit; `use` (queue.yml) makes cargo
# trust what came back. Cargo rebuilds what is newer than its build, and a fresh checkout dates every file today: so every
# file is dated long ago, and then the ones that differ from the built commit today.
set -euo pipefail
case "${1:-}" in
  save)
    bun tools/queue-needs.ts build .
    git rev-parse HEAD > target/built-at ;;
  use)
    [ -f target/built-at ] || exit 0
    # Only what cargo reads: the Blood files keep the dates their own cache goes by.
    git ls-files -z -- ark-render helpers games installer truth/openark-server tools/frame-replay Cargo.toml Cargo.lock .cargo rust-toolchain.toml |
      xargs -0 touch -h -d @1000000000
    git diff --name-only -z --diff-filter=d "$(cat target/built-at)" HEAD | xargs -0 -r touch ;;
  *) echo "usage: bash tools/rust-warm.sh save|use"; exit 2 ;;
esac
