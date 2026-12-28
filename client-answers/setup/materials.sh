if [[ $phase == ask ]]; then
  [[ " ${*:-materials} " != *" materials "* ]] || bash tools/material-files.sh
else
  if [[ "UMaterialInstance::GetScalarParameterValue" == *"${1:-}"* ]]; then how=--release && bash tools/material-files.sh; fi
fi
