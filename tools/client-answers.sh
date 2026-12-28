#!/usr/bin/env bash
# Compares our client with ARK's own functions, on inputs where ARK's own function gave the answer:
#   bash tools/client-answers.sh                                   every function
#   bash tools/client-answers.sh FConvexVolume::IntersectSphere    one, by its name or a part of it
# It prints the inputs where ours differs, with both answers. The effects are played from the game's own
# files, fetched the first time (tools/effect-files.sh), and so are the poses (tools/pose-files.sh). No game starts.
#   bash tools/client-answers.sh ask [sky|clouds] [family ...]            asks ARK, or its sky and cloud libraries, again (docs/client-answers.md)
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.blood/bin:$PATH"
if [ "${1:-}" = ask ]; then
  shift
  venv=${STOCK_ANSWERS_CACHE:-/var/tmp/stock-answers}/venv
  [ -x "$venv/bin/python" ] || { python3 -m venv "$venv" && "$venv/bin/pip" install -q unicorn==2.1.4 capstone==5.0.7; }
  "$venv/bin/python" -c "import numpy" 2>/dev/null || "$venv/bin/pip" install -q numpy==2.5.5
  # The sky sequences the sky library is asked with, from ARK's free server: 30 MB.
  skies=$HOME/.cache/openark/sky/sequences
  if [[ "${1:-}" =~ ^(sky|clouds)$ ]] && [ ! -e "$skies" ]; then
    want=$(mktemp)
    echo 'regex:^ShooterGame/Content/.*/(Sky|TrueSky|SkyTest)/[^/]*\.uasset$' >"$want"
    ARK_SERVER_DIR=$skies ARK_FILES=$want ARK_MODS=" " bash tools/runner-content.sh
    rm -f "$want"
  fi
  # Microsoft's library that shares a sound among the speakers, which the game calls: from their own free package, 100 MB.
  placing=$HOME/.cache/openark/directx
  if [[ " ${*:-speakers} " == *" speakers "* ]] && [ ! -e "$placing/files/X3DAudio1_7.dll" ]; then
    command -v cabextract >/dev/null || sudo apt-get install -y -q cabextract
    mkdir -p "$placing/package"
    curl -fsSL -o "$placing/package/redist.exe" https://download.microsoft.com/download/8/4/A/84A35BF1-DAFE-4AE8-82AF-AD2AE20B6B14/directx_Jun2010_redist.exe
    echo "053f76dcbb28802e23341b6a787e3b0791c0fa5c8d4d011b1044172dbf89c73b  $placing/package/redist.exe" | sha256sum -c --quiet
    cabextract -q -d "$placing/cabs" -F Feb2010_X3DAudio_x64.cab "$placing/package/redist.exe"
    cabextract -q -d "$placing/files" "$placing/cabs/Feb2010_X3DAudio_x64.cab" 2>/dev/null
  fi
  [[ ! " ${*:-effects} " =~ " "(effects|drawn)" " ]] || bash tools/effect-files.sh
  [[ ! " ${*:-poses} " =~ " "(poses|slots|spaces|graphs|graph_nodes)" " ]] || bash tools/pose-files.sh
  [[ " ${*:-meshes} " != *" meshes "* ]] || { bash tools/mesh-files.sh && bash tools/world-files.sh --whole; }
  # The libraries the game reads its recordings with, from the free server's package, and a maker of recordings to ask with.
  voices=$HOME/.cache/openark/vorbis
  if [[ " ${*:-recordings} " == *" recordings "* ]]; then
    command -v oggenc >/dev/null || sudo apt-get install -y -q vorbis-tools
    if [ ! -e "$voices/files/Engine" ]; then
      want=$(mktemp)
      echo 'regex:^Engine/Binaries/ThirdParty/(Ogg|Vorbis)/Win64/.*\.dll$' >"$want"
      ARK_OS=windows ARK_SERVER_DIR=$voices/files ARK_FILES=$want ARK_MODS=" " bash tools/runner-content.sh
      rm -f "$want"
    fi
  fi
  exec "$venv/bin/python" client-answers/ask.py "$@"
fi
out=${TMPDIR:-/var/tmp}/client-answers-lists
mkdir -p "$out"
# With the effects among the questions ours is built to be fast.
how=--dev
if [[ "UParticleSystemComponent::TickComponent FFXSystem::SimulateGPUParticles FParticleSystemSceneProxy::GetDynamicMeshElements FParticleSystemSceneProxy::GatherSimpleLights" == *"${1:-}"* ]]; then
  how=--release && bash tools/effect-files.sh
  # The card's particles are moved by the shaders in the game's own file, which GitHub may not have: there the numbers count that
  # this checkout's code gave on a T3 box, and none once that code is another.
  export CARD_KEPT=$PWD/client-answers/card-moves.tsv
  CARD_CODE=$(cd blood-ark-client && ls particle_*.blood gpu_particles.blood dxbc*.blood wgpu*.blood stock_answers_effects.blood | grep -v _tests | xargs cat ../client-answers/answers/effects.tsv | sha256sum | cut -c1-16)
  export CARD_CODE
fi
if [[ "UAnimSequence::GetAnimationPose UAnimInstance::SlotEvaluatePose FAnimationRuntime::GetPoseFromBlendSpace UAnimInstance::UpdateAnimation UAnimInstance::EvaluateAnimation" == *"${1:-}"* || "${1:-}" =~ ^(UBlendSpaceBase|UAnimInstance|FAnim|FA2CSPose|FPoseLink|FComponentSpacePoseLink) ]]; then bash tools/pose-files.sh; fi
if [[ "UStaticMesh::Serialize FStaticMeshLODResources::Serialize" == *"${1:-}"* ]]; then
  how=--release && bash tools/mesh-files.sh
  # The players' copies may not be on GitHub: there the numbers count that this checkout's code gave on a T3 box.
  export SHAPES_KEPT=$PWD/client-answers/mesh-shapes.tsv
  SHAPES_CODE=$(cat blood-ark-client/{ue4_mesh,stock_answers_meshes}.blood client-answers/answers/meshes.tsv | sha256sum | cut -c1-16)
  export SHAPES_CODE
fi
cd blood-ark-client
blood pkg fetch >/dev/null 2>&1 || true
blood build $how -o "$out/client" >"$out/build.log" 2>&1 || { cat "$out/build.log" >&2; exit 1; }
"$out/client" stock-answers ../client-answers/answers "$out" "$@"
