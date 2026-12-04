# ark-render

A Rust renderer for your own installed copy of ARK: Survival Evolved, so it stops running at 10 fps.

It is a mod, not a copy of the game. It ships as a `d3d11.dll` you drop next to
`ShooterGame.exe`; the game, its world and its art all stay in your Steam install, and
nothing from the game is ever committed here.

## How it gets in

The game draws everything through one object, `GDynamicRHI`, with two method tables:
`FDynamicRHI` (171 slots: create buffers, textures, shaders) and `IRHICommandContext`
(266 slots: set state, draw). ARK ships `ShooterGame.pdb`, which names every slot.

1. Windows loads `d3d11.dll` from the exe's folder first, so ours loads into the game.
2. On the engine's first real device call it reads the PDB (0.17 s) and finds `GDynamicRHI`.
3. It copies both tables and points the object at the copies. Every slot starts as the
   game's own D3D11 method; Rust methods replace slots one at a time, so the game
   always runs and each step can be measured.

## Use

```
cargo build --release
copy target\release\d3d11.dll "<Steam>\steamapps\common\ARK\ShooterGame\Binaries\Win64\"
```

Start `ShooterGame.exe` directly (single-player or a server without BattlEye). BattlEye
servers may kick or ban for an extra DLL. Delete the file to go back. The log is
`ark-render.log` next to the exe.

## Tools

`tools/pdbscan`: reads the PDB. `modules`, `find <text>`, and `vtable <exe> <symbol>`
(prints every slot of a method table with the method behind it).
