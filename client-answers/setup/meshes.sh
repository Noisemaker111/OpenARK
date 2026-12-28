if [[ $phase == ask ]]; then
  [[ " ${*:-meshes} " != *" meshes "* ]] || { bash tools/mesh-files.sh && bash tools/world-files.sh --whole; }
  [[ " ${*:-player_meshes} " != *" player_meshes "* ]] || bash tools/player-files.sh
  [[ " ${*:-skinned_meshes} " != *" skinned_meshes "* ]] || { bash tools/player-files.sh && bash tools/world-files.sh --whole; }
else
  if [[ "UStaticMesh::Serialize FStaticMeshLODResources::Serialize USkeletalMesh::Serialize" == *"${1:-}"* ]]; then
    how=--release
    [[ UStaticMesh::Serialize != *"${1:-}"* ]] || bash tools/mesh-files.sh
    # Asked about these by name, a T3 box fetches the player's copy as well.
    [ -z "${1:-}" ] || [ -z "$(git config --get-urlmatch http.proxy https://github.com/ || true)" ] || bash tools/player-files.sh
    # The players' copies may not be on GitHub: there the numbers count that this checkout's code gave on a T3 box.
    export SHAPES_KEPT=$PWD/client-answers/mesh-shapes.tsv
    SHAPES_CODE=$(cat blood-ark-client/{ue4_mesh,ue4_skel,stock_answers_meshes,stock_answers_skinned}.blood | sha256sum | cut -c1-16)
    export SHAPES_CODE
  fi
fi
