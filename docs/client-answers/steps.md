# Steps inside an effect

Family `steps` asks what each of ARK's functions inside a running effect leaves behind: every module's `Spawn`, `SpawnEx`,
`Update` and `FinalUpdate`, and every step an emitter takes in a tick. Nobody writes a case for one: they come from the list, the
effects are played as in family `effects`, and `Ark.hear` lets each function run as it is and listens. When one ends, all it could
have changed goes into a sum: the particle it was given, or every particle of the emitter and its clock. An answer is how often the
function was called and that sum, so ours must take the same steps in the same order.

A module is asked in up to five effects that have it, those with least else in them; an emitter's step in ten spread over all
effects. Ours tells the same at the same places (`blood-ark-client/particle_heard.blood`); a game that is played does not listen.
A new step of ours must call `heard.step` with ARK's name for it.

```
bash tools/client-answers.sh UParticleModule    # every module, seconds
bash tools/client-answers.sh ask steps          # asks ARK again, 3 minutes
```

A module that only occurs beside a part ours has not built (beams, bone sockets, other emitters' particles) differs until that is.
