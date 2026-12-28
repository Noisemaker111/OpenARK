# Sounds

`bash tools/sound-files.sh` reads what every cue, wave and sound class of the game says into `~/.cache/openark/sounds`
(three minutes, once; `ask cues` needs it). The game has 5,872 cues but only 493 different trees of sound nodes: ARK plays
each of those for some seconds, with its own numbers, from another distance each time, with waves that end and a second
start, and answers with every wave that is heard. The 21,183 waves are asked the same way, each played by itself: those that
say the same of loudness, pitch, repeating, class and distance share an answer. That proves how a wave is played, not the
samples of its recording, which the free server's files do not hold (family `recordings` asks our decoder), nor its subtitles or
how it is streamed. A `%=` line of `answers/cues.tsv` names the sounds one answer is about: a cue is
exact by it, a wave only compared in part. An answer is asked with the cue's numbers in it; that our client also reads the
files right is asked with the files themselves:

```
client cue-files <Content folder> client-answers/answers/cues.tsv
```

Family `mixes` asks how loud, how high and how filtered every sound class is, and the equaliser, after each step of a
session in which mixes are pushed, popped, faded and called up by the sounds that play (`blood-ark-client/sound_mixes.blood`):
the game's own classes and mixes, and made-up ones for what those never do.

Family `player` asks all of it together: `FAudioDevice::Update` over sessions in which the game's own cues start, are
stopped, are held while the game is paused and push each other off a sound card with few voices
(`blood-ark-client/sound_player.blood`). After each frame both sides say which voice plays which wave of which sound. ARK's
own code decides everything; only the sound card is made up: a voice ends after so many frames.

Family `calls` asks what the game does with sounds (`blood-ark-client/sound_calls.blood`): the functions of `UAudioComponent`,
`PlaySoundAtLocation` and `PlaySoundAttached`, each in sessions of its own, called in every order on the game's own cues.
After each frame both sides say which sounds are held and which play, and all a voice is told.

Family `rooms` asks what the places of a map do to its sounds (`blood-ark-client/sound_rooms.blood`): who listens walks
through rooms with a loudness and an echo of their own while scripts switch echoes on and off, and both sides say what is left
of a sound and what the sound card is told of the echo. Whether a place is inside a room is given, not asked: that is the map's
geometry. The echo itself is made by a library of Microsoft's.

Family `recordings` asks for every sample of a recording: `FVorbisAudioInfo::ExpandFile` with the three Ogg Vorbis libraries
the game ships, which `ask` fetches, on streams made for it: every rate and number of channels the game's have, coarse to
fine (`blood-ark-client/vorbis.blood`). The game's own recordings are not public and not in the free server's files.

Family `speakers` asks how loud each speaker plays each channel of a heard wave, with its pitch and low-pass filter, for
every set of speakers ARK knows (`blood-ark-client/sound_speakers.blood`). The game leaves where a sound lies between two
speakers to `X3DAudio1_7.dll`, a library of Microsoft's; `ask` fetches that and runs it beside the game.

The kinds no cue uses (`Switch`, `Mature`, `GroupControl`, `SoundClass`, `WaveParam`, `DialoguePlayer`) are not played: a
mod's cue with one is an error with its name.
