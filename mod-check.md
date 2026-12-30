# Mod check

Catches a mod that loses, changes or copies something it does not say. It runs the mod itself, unchanged, in a small
real world, and compares everything in that world before and after each thing the mod can do. No ARK, no server, no
list of fields to look at: whatever the game has a field for is compared.

```sh
bash tools/mod-check.sh                      # builds what changed and checks our mods
bash tools/mod-check.sh --library <file>     # one already built, of any version
bash tools/mod-check.sh --mod <folder>       # any mod, by its folder
```

It ends with 0 only when every action is accounted for. The list of actions cannot fall behind the mod: every
`arkmods` word in its sources, every function of the game it takes over as it runs and every file it watches for in the
map's folder (a setting, a request from the panel) must be asked for by a case, or stand under `not_asked` with the
reason, which is printed each time. An action that changes nothing shows that it ran by what the server `answers` or
the file it `leaves`. The check itself takes a few seconds. Nobody has to ask for
it: every push that reaches a mod runs it (`checks.yml`, so a failing mod never gets to main, and only main is
released), `openark mod check` ends with it, and Mod Studio says its result by itself each time a mod is saved
(`openark mod pack watch`), built, cooked, tested, inspected (`validate-mod`) or packed (`openark-cli mod-pack`). None
of those makes a mod while it fails.

What there is to check is read from the mod's folder (`blood-ark-core/what_a_mod_runs.blood`), not asked of its maker:

- **Only values, looks and sounds:** nothing in it acts, so it can be packed.
- **`code` or `library` in its `mod.json`:** the actions of that crate, or of that Blood package (`docs/blood-mods.md`),
  are run and compared. A mod with both is checked as both: players on stock ARK get the one, our server runs the other.
- **A package in `blood-mods/` that no `mod.json` names:** checked the same way.
- **Blueprint functions with a body, a library in the package that names neither, a package that cannot be read:** held back, with their
  names. Mod Studio cannot run a mod's own Blueprints in the small world yet, so nobody knows what they lose.

| Part | What it is |
|---|---|
| `actions.json` beside a mod | What the mod can be asked to do, and what it says each of those does (`mod_actions.blood` has the words). |
| `code`, `library` in a mod's `mod.json` | The crate and the Blood package its actions run in, each with its `actions.json`. |
| `scene.txt` | The small world: three tamed dinos, two survivors and what they carry, cut from a recorded save with the names taken out (`cut`). |
| `lost_dino.req` | One of those dinos as `openark restore` carries it out of the same save (`record`), for the case that brings it back. |
| `game_fields.txt` | Every field of every class the check needs, with its place in the Linux server's memory, read out of the Windows program and its debug data (`fields`). |
| `creature_kinds.txt` | Every creature the server has and what its class sets, read out of the free server's content (`kinds`). |
| `every_creature.blood` | A case with `every_creature` in `actions.json`: one of every kind, each saved field filled with a value of its own, goes away and comes back, and its whole save record must be the same. A field that may differ is listed there with the reason, and printed each time. |
| `game_defaults.txt` | What each native class's fields start as, read by following its constructor (`defaults`, from what `every-field` prints: every actor, part and item, not only those the check needs). Each says what differs from the class it extends. A `#` line names a constructor step that was not followed. |
| `game_habits.json` | What the game's own functions always do to a thing, whoever calls them. Anything a player would mind does not belong here. |
| `stage.blood`, `engine_answers.blood` | The library's calls into the game, each answered as the stock function does it. |
| `blood_mod_answers.blood` | What a mod in Blood asks, answered out of the small world by ARK's own field names: any field works, and one it does not have is "could not be checked". |
| `saved_fields.blood` | All a save writes of a creature, as a mod in Blood asks for it, and back. |
| `stat_answers.blood` | Health, weight and the rest, worked out from a creature's levels as the game does: a save holds the levels, never the most. |
| `blood-ark-core/change_check.blood` | The comparison and the judgement. |

What is moved, split or turned into another kind is said with one name in `even`: as many must appear as go, so a
mod that turns 7,000 berries into 6,400 is caught.

**A call this has no answer for makes the action "could not be checked"**, and the mod is held back the same as for a
loss. Port the stock function (`openark pdb server src <Class::Method>`) into `engine_answers.blood`; never answer
with a guess.

After a game update, list the program's symbols with `openark pdb server search` and its layouts with
`openark pdb server fields`, then run `fields`, `every-field`, `defaults` and `kinds` again, and `bun tools/gen-native-defaults.ts`. `layout_tests.blood` holds the places to the ones
read out of the Linux server.
