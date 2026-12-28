if [[ $phase == ask ]]; then
  [[ " ${*:-meshes} " != *" meshes "* ]] || { bash tools/mesh-files.sh && bash tools/world-files.sh --whole; }
else
  if [[ "UStaticMesh::Serialize FStaticMeshLODResources::Serialize" == *"${1:-}"* ]]; then
    how=--release && bash tools/mesh-files.sh
    # The players' copies may not be on GitHub: there the numbers count that this checkout's code gave on a T3 box.
    export SHAPES_KEPT=$PWD/client-answers/mesh-shapes.tsv
    SHAPES_CODE=$(cat blood-ark-client/{ue4_mesh,stock_answers_meshes}.blood client-answers/answers/meshes.tsv | sha256sum | cut -c1-16)
    export SHAPES_CODE
  fi
fi
