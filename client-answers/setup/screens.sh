if [[ $phase == ask ]]; then
  [[ " ${*:-screens} " != *" screens "* ]] || bash tools/screen-files.sh
else
  if [[ "SWidget::Paint" == *"${1:-}"* ]]; then bash tools/screen-files.sh; fi
fi
