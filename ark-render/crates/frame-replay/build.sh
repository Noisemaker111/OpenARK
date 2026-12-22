#!/usr/bin/env bash
# Builds the replay tools for Windows on a Linux box (GNU toolchain, no Windows SDK needed), leaving them in bin/.
set -euo pipefail
cd "$(dirname "$0")"
command -v x86_64-w64-mingw32-gcc >/dev/null || sudo apt-get install -y -q gcc-mingw-w64-x86-64 >/dev/null
rustup target add x86_64-pc-windows-gnu >/dev/null 2>&1 || true
cargo build --release --features windows-tools --target x86_64-pc-windows-gnu
mkdir -p bin && cp "${CARGO_TARGET_DIR:-target}"/x86_64-pc-windows-gnu/release/*.exe bin/
