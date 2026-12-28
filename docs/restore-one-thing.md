# One lost thing back from a save

`ark restore creature <name or ID> [map] [--from <save>] [--list]` puts one creature from a world save back on
the running map, beside its owner, without rolling anything else back. `--list` only shows the matches: species,
level, age, stats, colours and the save's time.

## What comes back

Every property the save holds for the creature, its status, its inventory and each item in it. There is no list of
chosen properties. A property, struct, clock or ending the reader does not know stops the restore and is named.

Three things differ from the save on purpose:

- World-clock times move forward by the time since the save, so ages, timers and cooldowns carry on where they were.
- A baby comes back with full food. The answer says so.
- It stands beside its owner, not where it was saved.

## When it refuses

- A living creature on the map has the same ID, or an item with a recorded item ID still exists.
- The newest save or the cluster folder holds the creature in a cryopod or a dino book.
- No living member of its tribe is online to receive it.
- It is a platform saddle with buildings on it.
- After loading, any property differs from the record. The new creature is removed again and the property is named.

## How it works

| Step | Where |
|---|---|
| Find the creature and write its record from the save | `blood-ark-server/restore_{creature,record,main}.blood`, built as `ark-restore` |
| Hand it to the map: `live-restore.req`, answer in `live-restore.res` | `helpers/ark-contracts/src/paths.rs` |
| Pick the owner and the spot, fill a baby's food, answer | `ark-render/crates/livemods/src/restore.rs` |
| Load and compare | `games/evolved/ark-server-abi/src/saved_object.rs` |
| Put a record into a save instead, so the Blood server can load it with no running map | `blood-ark-server/restore_load.blood` |

The map loads the record with the engine's own `UObjectSerializer::DeSerializeObject` in save-game mode, in the
order `UWorld::LoadFromFile` uses. A cryopod's `FARKDinoData` is written in another mode that skips save-game-only
properties, inventories among them, so it cannot be used for this.

## Not covered

Single items, structures and whole inventories have no command yet. Gear cannot be returned to a creature that is
still alive.
