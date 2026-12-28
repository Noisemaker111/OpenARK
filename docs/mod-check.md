# Mod check

Catches a mod that loses, changes or copies something it does not say. It runs the mod itself, unchanged, in a small
real world, and compares everything in that world before and after each thing the mod can do. No ARK, no server, no
list of fields to look at: whatever the game has a field for is compared.

```sh
cargo build --manifest-path ark-render/Cargo.toml -p livemods
cd openark-mod-check && blood build --release -o /var/tmp/omc
/var/tmp/omc mod ../ark-render/target/debug/liblivemods.so .. ../ark-render/crates/livemods/actions.json .
```

It ends with 0 only when every action is accounted for. A run takes under a second.

| Part | What it is |
|---|---|
| `actions.json` beside a mod | What the mod can be asked to do, and what it says each of those does (`mod_actions.blood` has the words). |
| `scene.txt` | The small world: three tamed dinos, two survivors and what they carry, cut from a recorded save with the names taken out (`cut`). |
| `game_fields.txt` | Every field of every class the check needs, with its place in the Linux server's memory, read out of the Windows program and its debug data (`fields`). |
| `game_defaults.txt` | What each native class's fields start as, read by following its constructor (`defaults`). A `#` line names a constructor step that was not followed. |
| `game_habits.json` | What the game's own functions always do to a thing, whoever calls them. Anything a player would mind does not belong here. |
| `stage.blood`, `engine_answers.blood` | The library's calls into the game, each answered as the stock function does it. |
| `blood-ark-core/change_check.blood` | The comparison and the judgement. |

**A call this has no answer for makes the action "could not be checked"**, and the mod is held back the same as for a
loss. Port the stock function (`openark pdb server src <Class::Method>`) into `engine_answers.blood`; never answer
with a guess.

After a game update, list the program's symbols with `openark pdb server search` and its layouts with
`openark pdb server fields`, then run `fields` and `defaults` again. `layout_tests.blood` holds the places to the ones
read out of the Linux server.
