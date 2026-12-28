if [[ $phase == compare ]]; then
  # The game's own shader file may not be on GitHub: there the answers count that this checkout's code gave on a T3 box.
  export SHADERS_KEPT=$PWD/client-answers/shader-verdicts.tsv
  SHADERS_CODE=$(bash tools/shader-answers.sh --code)
  export SHADERS_CODE
  # So do the names found in it, where ARK looks a shader up by its type.
  export SHADER_MAP_KEPT=$PWD/client-answers/shader-map.tsv
  SHADER_MAP_CODE=$(cat blood-ark-client/{shader_map,shader_types,stock_answers_shaders}.blood | sha256sum | cut -c1-16)
  export SHADER_MAP_CODE
fi
