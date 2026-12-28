#!/usr/bin/env bash
# `bash tools/mod-check.sh`: everything OpenARK's own mods can be asked to do, done in a small real world and compared with
# how it was before (docs/mod-check.md). Fails when a mod loses, changes or copies something it does not say, or when an
# action could not be checked. checks.yml runs it on a push that reaches a mod; packing a mod and `openark mod check` run it too.
# `--library <file>` checks one already built.
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.blood/bin:$HOME/.cargo/bin:$PATH"
if [ "${1:-}" = --library ]; then
  library=$2
else
  cargo build --quiet --manifest-path ark-render/Cargo.toml -p livemods
  library=${CARGO_TARGET_DIR:-target}/debug/liblivemods.so
fi
mkdir -p target
(blood pkg fetch && cd openark-mod-check && blood build --release -o ../target/openark-mod-check) >target/openark-mod-check.log 2>&1 ||
  { cat target/openark-mod-check.log; exit 1; }
target/openark-mod-check mod "$library" . ark-render/crates/livemods/actions.json openark-mod-check
