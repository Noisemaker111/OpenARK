#!/usr/bin/env bash
# What draws a frame without a GPU: Vulkan in software and the library the client draws through. The client's start test
# (blood-ark-client/start_tests.blood) needs it.
set -euo pipefail
need="mesa-vulkan-drivers libvulkan1 unzip"
apt="sudo apt-get -o DPkg::Lock::Timeout=60 -qq"
# shellcheck disable=SC2086
$apt install -y $need >/dev/null 2>&1 || { $apt update; $apt install -y $need >/dev/null; }
wgpu=~/.cache/wgpu-native
if [ ! -f $wgpu/lib/libwgpu_native.so ]; then
  zip=$(mktemp)
  curl -fsSL --retry 6 --retry-all-errors https://github.com/gfx-rs/wgpu-native/releases/download/v29.0.1.1/wgpu-linux-x86_64-release.zip -o "$zip"
  mkdir -p $wgpu; unzip -q -o "$zip" -d $wgpu; rm "$zip"
fi
echo "be0d8270dd9d78e1039eeb413ee21be8a89776a752e56d6b0f57eefbbc2d749c  $wgpu/lib/libwgpu_native.so" | sha256sum -c
