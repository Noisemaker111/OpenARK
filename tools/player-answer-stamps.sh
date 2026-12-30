# Bind player-copy numbers to the same readers in the private batch and the file-free comparison.
mesh_reader_stamp() {
  cat blood-ark-client/{ue4_mesh,ue4_skel,stock_answers_meshes,stock_answers_skinned}.blood | sha256sum | cut -c1-16
}
recording_reader_stamp() {
  cat blood-ark-client/{vorbis,ue4_audio,ue4_opus,celt_decoder,celt_synth,stock_answers_recordings}.blood \
      "${1:-client-answers/answers/player_recordings.tsv}" \
      "${2:-client-answers/answers/player_opus_recordings.tsv}" | sha256sum | cut -c1-16
}
