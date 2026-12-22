#!/usr/bin/env bash
# Builds ark-studio.exe for Windows on a Linux box (GNU/mingw toolchain, no Windows SDK needed),
# leaving it in bin/ so `compute --out` brings it straight back to Jon's PC for RTX 3070 rendering.
set -euo pipefail
cd "$(dirname "$0")"
command -v x86_64-w64-mingw32-gcc >/dev/null || sudo apt-get install -y -q gcc-mingw-w64-x86-64 >/dev/null
rustup target add x86_64-pc-windows-gnu >/dev/null 2>&1 || true
cargo build --release --target x86_64-pc-windows-gnu
mkdir -p bin && cp "${CARGO_TARGET_DIR:-target}"/x86_64-pc-windows-gnu/release/ark-studio.exe bin/
