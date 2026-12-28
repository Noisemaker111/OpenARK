# Blood ARK Client — What Works and What Doesn't

`blood-ark-client/` is the standalone ARK: Survival Evolved (UE 4.5) client in **Blood**, replacing the paused Rust client rewrite (`ark-render/`). It reads the local Steam ARK install read-only. It is **not** a drop-in replacement for stock `ShooterGame.exe`. Controls, RPC list, Windows playtest and current limits are in [blood-ark-client.md](blood-ark-client.md); this page is the summary and the gap list.

Package `blood_ark_client` `0.2.0`: 78 `.blood` files (tests included) with `0` custom C renderer/transpiler lines (only thin C11 FFI bridges for `wgpu-native`, Win32 window, and vendored `stb_vorbis` audio).

## What Works Today

- **Cooked asset decoding** (`ue4_mesh.blood`, `ue4_skel.blood`, `ue4_anim.blood`, `ue4_audio.blood`): `.uasset` packages, static and skeletal meshes, animations, BC/BGRA textures, landscape heightmaps and cooked sounds.
- **Real `.umap` world** (`umap_world.blood`): TheIsland landscape tiles read from `landscapesublevel.umap`, plus placed meshes and instanced foliage from SeekFree sublevels. The default `island` view is a region of the south-east coastline, not the whole map.
- **3D renderer** (`renderer.blood`, `gpu_renderer.blood`, `gpu_encode.blood` over thin `c/wgpu_ffi.c` → `wgpu-native`): zero-alloc `@derive(std.SoA)` actors, obelisk and sky, underwater life, structures and first-person viewmodels.
- **UI from cooked UMG** (`umg_ui.blood`, `inventory_ui.blood`, `hud.blood`): `UWidgetBlueprint` trees and `UFont` SDF text, with Slate layout, clipping and batching ported from decompiled UE 4.5 functions (cited by address in the source). The `PanelBackgroundAnimation` UI material shader is transcribed from its cooked DXBC.
- **Inventory, Crafting and Hotbar:** synced over live RPCs (`ServerCraftItem`, `ServerEquipPawnItem`, `ServerRequestInventoryUseItem`), with a 3D survivor preview in the inventory screen.
- **Survival loop:** first-person cooked tools with swing and recoil, live dino and player vitals, and automatic respawn.
- **Live UDP connection to `blood-ark-server`** (`net_client.blood`): handshake, `ServerMove`, actor replication, weapon fire and harvest, crafting, chat and disconnect. This is exercised against a test `blood-ark-server` on loopback, not the live cluster.

## Commands

| Command | Does |
|---|---|
| `island [out.png]` | Renders the TheIsland scene; `--inventory-ui`, `--connect <ip:port>`, `--window` |
| `render-umg <screen>` | Renders a cooked UMG screen (inventory, crafting, HUD) |
| `showcase <out.png>` | Renders chosen cooked meshes |
| `join <ip:port>` / `live-rpc-check <ip:port>` / `live-gameplay-audit <ip:port>` | UDP join and end-to-end checks against a running server |
| `inspect <file.uasset>` / `list-maps` / `audio-check` / `self-check` | Asset and install checks |

Run tests with `blood test` in `blood-ark-client/`, and the score with `bash tools/client-box.sh`.

## What Is Still Missing

- **Full material translation:** only selected cooked shaders are reproduced; most materials do not execute their real DXBC.
- **`AnimBlueprint` state machines**, IK and mounted pose logic.
- **Whole-map world composition and streaming** while moving.
- **Interactive window off Windows:** `--window` is Win32 only; Linux renders to PNG.
- **Stock and official servers:** no recorded proof of joining one. BattlEye-enabled servers block third-party clients, and Steam auth tickets are not implemented.
- **Parity proof:** `bun truth-pack/score.ts` scores `blood-ark-client` offline against locked pure-stock `ShooterGame.exe` RenderDoc captures (`serial=12` verified; live score in [README.md](../README.md)). Interactive Windows GPU frame-rate benchmarks are tracked separately.

The original Slice 1 proof and its benchmarks against `ark-render/` are in this file's git history.
