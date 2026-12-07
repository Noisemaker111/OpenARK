# Player analytics

What the players do on the cluster, when they play, what they never touch, and how the
game ran for them, on the website's **Analytics** tab (`/ark#analytics`). Three sources
feed it, and each one is cheap enough not to show in a tick or a frame.

## Server: what players do (livemods + arkfix)

`crates/arkfix/src/taps.rs` taps eight of the server's own functions. Each tap saves the
argument registers, calls `livemods_tap_v1` in the loaded livemods library, and runs the
function unchanged (`hook_tap` in `crates/arkhook/src/lib.rs`); TakeDamage is tapped after
the call so the damage is what was applied. With no livemods loaded a tap does nothing.

| Function (Linux address) | Becomes |
| --- | --- |
| `APrimalCharacter::TakeDamage` (0xa03cd0) | damage dealt and taken, by weapon or ridden creature, per target or source |
| `APrimalCharacter::Die` (0xa07860) | player deaths (killer, weapon, place), kills, tames lost |
| `APrimalDinoCharacter::TameDino` (0xac62a0) | tames (creature, level) |
| `AShooterPlayerState::ServerUnlockEngram` (0xfc9740) | engrams learned |
| `AShooterPlayerController::ServerRequestLevelUp_Implementation` (0xf6cc30) | stat points spent, on self or a creature |
| `UPrimalItem::FinishCraftingBlueprint` (0xba7df0) | items crafted, by player or station |
| `AShooterPlayerController::ServerRequestPlaceStructure_Implementation` (0xf55860) | structures built |
| `UPrimalHarvestingComponent::GiveHarvestResource` (0xb3c4d0) | what they gather from |

Addresses come from `pdbscan server linux <fn>` (vtable, string or exact-map evidence);
each prologue includes the function's frame size, so another server build is refused.

`crates/livemods/src/analytics.rs` also looks at the connected players once a second:
join, leave, level, the creature they ride, and every 10 s where they are. Everything is
written to `maps/<map>/analytics/<UTC day>.jsonl`, one JSON line per event
(`join leave pos lvl ride death kill tame tamedeath engram levelup`; damage, crafting,
building and harvesting as per-minute sums `dmg_out dmg_in dmg_tame craft build harvest`;
and a `cost` line per minute: microseconds this code spent on the game thread, and the
number of tap calls). Wild creatures fighting each other are not recorded. On a testmap,
an `analytics-probe` file in the map folder records those too (`probe_*` lines).

Measured on a testmap (The Island save, release build): 0.5–1.0 ms per minute with
nobody on, i.e. about 0.002% of one core.

## Client: how the game ran (ark-render DLL)

`crates/ark-render/src/timeline.rs`: with `ark-telemetry.txt` next to the DLL (the
speedup pack writes it), every 10 s of play becomes one stretch: fps, p50/p95/p99/max frame
ms, average game/render/GPU ms, which of the three held most frames back, freezes, MB read
from disk, memory, the player's name and world position, and the three hottest game- and
render-thread functions. Map loads are recorded with their time and disk reads. The diag
thread builds the stretches; a separate thread posts them in one-minute batches to
`/api/client-timeline` (same token as the end-of-session report); what is unsent at close
is queued in `ark-reports/` for the next launch.

The function names come from the sampler, which runs at 10 Hz whenever the timeline is on
(50 Hz with `-arkprofile`; `profile=0` in `ark-telemetry.txt` turns it off). Every stretch
carries its cost, `prof_us_per_s`: the time the two sampled threads spent suspended.

## Panel

`crates/panel/src/analytics.rs` folds the map files and client sessions into one answer
(`GET /api/analytics?days=30`, `&testmap=<name>` reads a testmap instead):
sessions per player and map, hour-by-day calendar, per-player activity, deaths, map heat
(2° squares), a recent feed, the tracking cost, and "what you don't do": maps never
visited, creatures never tamed or killed, engrams never learned and stats never levelled
(against the panel's own creature and recipe lists), and how much of each map was seen.

## Proof status

- Taps: installed and confirmed patched in a testmap's memory; analytics lines and cost
  written. On a testmap with nobody connected no creature takes damage (0 TakeDamage calls
  in minutes, counted with bpftrace), so the damage/death/tame/craft lines still need one
  real play session to be checked.
- Live maps: the server change waits for `ark stage` (it needs a client connected to the
  staging copy) and `ark promote`.
- Client: type-checked for Windows on the VPS against the server PDB; not yet run in game.
