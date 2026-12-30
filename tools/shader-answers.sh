#!/usr/bin/env bash
# Runs every compiled shader of ARK's own shader file and ours of it on the same inputs, on a graphics card made of software, and
# keeps what came of it for the whole list (docs/client-answers/shaders.md). Only on a T3 box: GitHub may not have ARK's file.
#   bash tools/shader-answers.sh                      all of them
#   bash tools/shader-answers.sh FPostProcessTonemap  those with this in their name; keeps nothing
#   bash tools/shader-answers.sh --code               the hash of the code the kept answers hold for
set -euo pipefail
cd "$(dirname "$0")/.."
source tools/client-assets.sh
code=$(cat blood-ark-client/{dxbc_decode,dxbc_emit,shader_texts}.blood client-answers/shader_{answers,reference,run}.py | sha256sum | cut -c1-16)
[ "${1:-}" != --code ] || { echo "$code"; exit; }
export PATH="$HOME/.blood/bin:$PATH"
shaders=${HOME:?}/.cache/openark/globalshadercache-pcd3d_sm5.bin
if ! ark_link_shader; then
  if [ -z "$(git config --get-urlmatch http.proxy https://github.com/ || true)" ]; then
    echo "GlobalShaderCache-PCD3D_SM5.bin missing from local/shared cache and no T3 gateway is available; set ARK_DIR/ARK_CONTENT or populate ~/.cache/openark/client-box" >&2
    exit 1
  fi
  ark_fetch_shader_single
  ark_link_shader
fi
if ! command -v vkd3d-compiler >/dev/null || ! command -v spirv-as >/dev/null || [ ! -e /usr/share/vulkan/icd.d/lvp_icd.json ]; then
  sudo apt-get update -q >/dev/null && sudo apt-get install -yq vkd3d-compiler spirv-tools mesa-vulkan-drivers >/dev/null
fi
venv=${STOCK_ANSWERS_CACHE:-/var/tmp/stock-answers}/shader-venv
[ -x "$venv/bin/python" ] || python3 -m venv "$venv"
"$venv/bin/python" -c "import wgpu, numpy" 2>/dev/null || "$venv/bin/pip" install -q wgpu==0.33.0 numpy==2.5.5
out=${TMPDIR:-/var/tmp}/client-answers-lists
mkdir -p "$out"
(
  cd blood-ark-client
  blood pkg fetch >/dev/null 2>&1 || true
  blood build --release -o "$out/client" >"$out/build.log" 2>&1 || { cat "$out/build.log" >&2; exit 1; }
)
"$venv/bin/python" client-answers/shader_answers.py "$out/client" "$shaders" "$code" "$@"
