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
mkdir -p "$out/bin"
client_dev_key=$({
  blood --version
  printf 'profile=dev entry=default cc=%s tc=%s\n' "${BLOOD_CC:-}" "${BLOOD_TOOLCHAIN:-}"
  find -L blood-ark-client blood-ark-bpvm blood-ark-core blood-ark-frame workspace.blood package.lock \
    -name .blood -prune -o -type f \( -name '*.blood' -o -name '*.c' -o -name '*.h' -o -name 'package.lock' \) \
    ! -name '*_tests.blood' -print 2>/dev/null | LC_ALL=C sort -u | xargs sha256sum
} | sha256sum | cut -c1-16)
shared_dir=${OPENARK_TOOLS_CACHE:-/insta_volume/box-cache/openark-tools}
client_bin=$out/bin/client-dev-$client_dev_key
shared_bin=$shared_dir/client-dev-$client_dev_key
if [ ! -x "$client_bin" ] && [ -x "$shared_bin" ]; then
  client_bin=$shared_bin
elif [ ! -x "$client_bin" ]; then
  (
    flock 9
    if [ -x "$client_bin" ] || [ -x "$shared_bin" ]; then exit 0; fi
    jobs=${BLOOD_JOBS:-}
    if [ -z "$jobs" ] && [ -r /proc/meminfo ]; then
      mem_kb=$(awk '/^MemTotal:/ {print $2; exit}' /proc/meminfo)
      if [ "${mem_kb:-0}" -gt 0 ] && [ "$mem_kb" -le 12582912 ]; then jobs=1; fi
    fi
    tmp=$client_bin.$$.part
    if ! (cd blood-ark-client && env ${jobs:+"BLOOD_JOBS=$jobs"} blood build --dev -o "$tmp" >"$out/build.log" 2>&1); then
      (cd blood-ark-client && blood pkg fetch >>"$out/build.log" 2>&1 || true)
      if ! (cd blood-ark-client && env ${jobs:+"BLOOD_JOBS=$jobs"} blood build --dev -o "$tmp" >>"$out/build.log" 2>&1); then
        rm -f "$tmp"
        cat "$out/build.log" >&2
        exit 1
      fi
    fi
    mv -f "$tmp" "$client_bin"
    if [ -d "$shared_dir" ] && [ -w "$shared_dir" ]; then
      ln -f "$client_bin" "$shared_bin.$$.part" 2>/dev/null || cp -f "$client_bin" "$shared_bin.$$.part" 2>/dev/null || true
      [ ! -e "$shared_bin.$$.part" ] || mv -f "$shared_bin.$$.part" "$shared_bin" 2>/dev/null || rm -f "$shared_bin.$$.part"
    fi
  ) 9>"$client_bin.lock"
  if [ ! -x "$client_bin" ] && [ -x "$shared_bin" ]; then client_bin=$shared_bin; fi
fi
"$venv/bin/python" client-answers/shader_answers.py "$client_bin" "$shaders" "$code" "$@"
