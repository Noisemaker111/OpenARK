if [[ $phase == compare ]]; then
  # The game's own shader file may not be on GitHub: there the answers count that this checkout's code gave on a T3 box.
  export SHADERS_KEPT=$PWD/client-answers/shader-verdicts.tsv
  SHADERS_CODE=$(bash tools/shader-answers.sh --code)
  export SHADERS_CODE
fi
