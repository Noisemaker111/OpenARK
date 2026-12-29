# Recordings

Family `recordings` asks for every sample of a recording: `FVorbisAudioInfo::ExpandFile` with the three Ogg Vorbis libraries
the game ships, which `ask` fetches, on streams made for it: every rate and number of channels the game's have, coarse to
fine (`blood-ark-client/vorbis.blood`). It runs anywhere.

Family `player_recordings` asks for the game's own. The free server's files come without them; what T3's private folder has of a
player's copy (`player-copy.tar`) holds 5,280 of the 12,952 the list needs, 759 million samples. ARK's whole step for a sound,
`FAsyncAudioDecompressWorker::DoWork`, runs on each, then our decoder, and what both say is compared: which stream, its rate,
channels and size, and 128 bits of a SHA-256 over every sample.

```
bash tools/prove-player-copy.sh      # fetches the copy, asks ARK, compares ours: under two minutes
```

The same command proves a fuller copy once it lies there. Commit the two files it names.

- **Not in the emulator:** that takes a recording's length to decode it. `client-answers/direct.py` lays ARK's program and libraries out in
  this process as the emulator has them and runs them on the processor itself, all 5,280 in 20 seconds. The shortest of each
  rate and number of channels goes through the emulator as well, and the run stops when the two differ.
- **On GitHub:** the players' files may not be there, nor a sample of them. `client-answers/recording-samples.tsv` has our numbers, which count for
  as long as our decoder and ARK's answers are what they were. After a change of the decoder run the command again.
- **Not ARK's:** `sin`, `cos` and the like come from this machine's C library, in both ways of running it, not from Microsoft's.

For a large private archive, [index the player copy in batches](meshes.md#index-a-large-private-player-copy-once).
Each batch checks its own shortest stream per sample rate and channel count against the emulator.
The final cache stamp includes the combined recording answer sheet. Replay without the archive
must give the same decoded checksums and verdicts for each batch.

The 868 long streaming SoundWaves (`bStreaming=true`, `AudioFormat=OPUS` — music, ambient loops, and Explorer Note
voiceovers) use UE4's `FStreamedAudioPlatformData` chunks decoded by `FOpusAudioInfo::StreamCompressedData` (statically
linked libopus in `ShooterGame.exe`). `client-answers/opus_questions.py` streams `player-copy.tar` without unpacking it
to disk, verifies each `(SampleRate, NumChannels)` bit-for-bit against Unicorn emulation, and writes
`client-answers/answers/player_opus_recordings.tsv` in the same SHA-256 sum format.
