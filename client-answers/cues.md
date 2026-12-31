# Cues

`bash tools/sound-files.sh` reads what every cue, wave and sound class of the game says into `~/.cache/openark/sounds`
(three minutes, once; `ask cues` needs it). The game has 5,872 cues but only 493 different trees of sound nodes: ARK plays
each of those for some seconds, with its own numbers, from another distance each time, with waves that end and a second
start, and answers with every wave that is heard. The 21,183 waves are asked the same way, each played by itself: those that
say the same of loudness, pitch, repeating, class and distance share an answer. That proves how a wave is played, not the
samples of its recording, which the free server's files do not hold (families `recordings` and `player_recordings` ask our decoder), nor its subtitles or
how it is streamed. A `%=` line of `answers/cues.tsv` names the sounds one answer is about: a cue is
exact by it, a wave only compared in part. An answer is asked with the cue's numbers in it; that our client also reads the
files right is asked with the files themselves:

```
client cue-files <Content folder> client-answers/answers/cues.tsv
```

The kinds no cue uses (`Switch`, `Mature`, `GroupControl`, `SoundClass`, `WaveParam`, `DialoguePlayer`) are not played: a
mod's cue with one is an error with its name.
