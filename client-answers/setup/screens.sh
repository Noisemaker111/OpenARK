if [[ $phase == ask ]]; then
  [[ " ${*:-screens} " != *" screens "* ]] || bash tools/screen-files.sh
elif grep -hoP '^# \K\S+' client-answers/answers/{screens,changes,mouse,keys}.tsv | grep -qF -- "${1:-}"; then
  bash tools/screen-files.sh
fi
