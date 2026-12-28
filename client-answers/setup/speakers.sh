[[ $phase == ask ]] || return 0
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
