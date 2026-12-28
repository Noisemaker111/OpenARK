# Drawn

Family `drawn` has ARK draw each of those effects after ticks 3, 8 and 22, and one that shows nothing at any of them after every
tick until it does, up to tick 120. ARK's own `FParticleSystemSceneProxy::GetDynamicMeshElements` and `GatherSimpleLights` run on
the playing effect, seen from one place (`particle_draw.py`), and a sum is taken over all they hand the card: every corner of
every sprite in the order they are drawn, the place, turn and pictures of every mesh, what the shaders are told of the emitter,
where the card finds the particles it moves, and every light. Ours is `particle_draw.blood` and `particle_draw_mesh.blood`. Two
things are given, not asked: every material lets light through (ARK sorts only those), and every mesh has one part. The pixels
themselves are not in it.

```
bash tools/client-answers.sh UParticleSystemComponent::TickComponent   # every effect, 16 seconds
bash tools/client-answers.sh FFXSystem::SimulateGPUParticles           # those on the card, moved by it, 30 seconds
bash tools/client-answers.sh FParticleSystemSceneProxy                 # every effect drawn, and its lights, 6 seconds
bash tools/client-answers.sh ask drawn                                 # asks ARK to draw them again, 4 minutes on 4 cores
bash tools/client-answers.sh ask effects                               # asks ARK again, 4 and a half minutes on 4 cores
```

`client-answers/particle_defaults.py <folder of effects>` writes `particle_defaults.blood`: what ARK's constructors leave in
every particle class. Run it when a class of ARK's is newly read.
