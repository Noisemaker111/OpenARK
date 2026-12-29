# Shaders

```
bash tools/shader-answers.sh                      # every program of ARK's shader file, some ten minutes; keeps the answers
bash tools/shader-answers.sh FPostProcessTonemap  # those with this in their name, and keeps nothing
```

ARK's compiled shaders are bytecode (DXBC) for Direct3D 11. Ours are the same programs turned into WGSL (`dxbc_decode.blood`,
`dxbc_emit.blood`). The command takes every program out of ARK's own shader file, runs ARK's and ours on the same made-up inputs on
a graphics card made of software (Mesa's lavapipe, so no GPU, window or game), and compares every number that comes out: each target
a pixel shader paints and its depth, everything a vertex shader hands on for each corner, and every list and picture a compute
shader writes.

What ARK's bytecode does is told by Wine's `vkd3d-compiler`, an open reading of Direct3D's bytecode made by others, which has
nothing of ours in it (`client-answers/shader_reference.py`). `client-answers/shader_run.py` is the harness, `shader_answers.py`
hands out the work.

- Inputs: at least three rounds with constants, textures, lists and corners of different sizes and signs, the same for both. Constants ARK
  takes as whole numbers, followed through its registers, get small whole ones. A program that writes nothing on those is asked with others, up to 400 rounds or half a minute.
- Proven means: every output said something in at least two rounds, and no number was further apart than rounding (0.2 % of itself). A program that
  writes nothing to one of its outputs on all rounds stays unproven, however equal the two are.
- A program that says something we do not read is not translated at all (`DXBC_UNREAD`): there is no shader with a hole in it.
- Triangle programs (three `...GS`) have no counterpart in WGSL, so they are not asked.
- Threads that only fence their memory leave their order to the card. Both sides are run with the threads waiting there, one of the
  orders ARK's program allows and the only one WGSL can ask for.
- Not compared: what is read outside a list or picture, and ARK's shaders inside material and mesh files, which are not in this file.

ARK's file may not be on GitHub. So the command, on a T3 box, writes `client-answers/shader-verdicts.tsv`, which goes in git and
counts there for as long as the code it was made with is unchanged (`tools/shader-answers.sh --code`). After a change to
`dxbc_*.blood`, run it again, and `bash tools/client-answers.sh FFXSystem::SimulateGPUParticles` too, whose kept numbers hang on the
same code.

## Which shader a type is

`TShaderMap<FGlobalShaderType>::GetShader<T>` looks a shader up by its type. The client reads the whole map of the file as ARK does
(`shader_map.blood`) and knows by which name ARK's program registers each type (`shader_types.blood`, written by
`python3 tools/shader-types.py` from ARK's own start-up code). `bash tools/client-answers.sh GetShader` asks it all of ARK's lookups. The names
it found are kept in `client-answers/shader-map.tsv` for GitHub, on the same terms as above.

A native question that names the global shader cache uses the loaded map before the general member
reader. A comparison of selected sheets can read the stamped names. Only the full set of lookups
can replace them, so parallel comparisons cannot overwrite the list with one worker's subset.
