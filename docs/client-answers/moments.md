# Moments

`bash tools/animation-files.sh` reads what every sequence and montage of the game says into `~/.cache/openark/animations`
(five minutes, once; `ask moments montages` needs it): how long it is, what happens when, and how a montage is put
together. ARK plays one of each different sort with its own numbers, a whole `UAnimInstance::UpdateAnimation` a frame over
ARK's own nodes, and says where everything is, how much of it is seen, who was told what, and each moment that came, in
order. Family `moments` has the sequences alone, `montages` the montages: whole ones from beginning to end, and sessions
in which up to three at once are started, stopped, told to jump, to go on elsewhere and to turn round. A `%=` line names
the animations one answer proves: when things happen in them, not how their bones move or what a moment then does. Ours
are `blood-ark-client/anim_moments.blood`, `anim_montage.blood` and `anim_body.blood`; that the client reads the files
right (`anim_files.blood`) is asked with the files themselves:

```
client animation-files <Content folder> client-answers/answers/moments.tsv client-answers/answers/montages.tsv
```
