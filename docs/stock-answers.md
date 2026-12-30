# Stock answers

The launcher combines the Steam patterns in `stock-answers/files/*.txt` for comparisons and `stock-answers/ask-files/*.txt` for recording.

Our server checked against ARK's own functions. The real function is run on an input, its answer is written down, and
the Blood function that does the same job is given the same input. No game, no server and no recording is involved.

```
bash tools/stock-answers.sh                                     # every function
bash tools/stock-answers.sh APrimalCharacter::DoFindGoodSpot    # one, by its name or a part of it
```

It prints the inputs where ours differs from ARK, with both answers, and names the file with all of them. Most of it
needs no game files. The first run builds it (about 20 s); after that only what you changed is built. The full default
run overlaps fetching cooked content with building, builds with `--release`, shards answer files by size across
`$(nproc)` cores in parallel with `replication`, and merges the three verdict tables in sorted filename order.
`--cached` likewise overlaps `replication` with answer shards and parses shard plans in one Python call.

Without a name it also writes these tables for other programs, next to `answers/` and not in git:

- `stock-answers/verdicts.tsv`: `function, column, same, differ, not_asked, reason, blocks_reached, blocks_total`. One
  line for each number a function gives. `same` includes "same but for rounding". `not_asked` counts the subjects ARK's code could not be asked about here, and
  `reason` says why. The blocks are how much of ARK's function the questions went through: with some missing, no
  difference means exact on what was asked, and not that the function is right.
- `stock-answers/verdicts-by-subject.tsv`: `subject, function, same, differ, not_asked`, one line for each creature.
- `stock-answers/verdicts-by-value.tsv`: `subject, value, function, same, differ, not_asked`, one line per property owner,
  value and comparison subject in each family. A three-column `&` row records a read on the subject itself.
  For a read on another object the fourth column names the subject of the call. For example, the AI controller
  owns the targeting settings and the creature is the subject of the comparison. Repeated reads by that creature
  count once. A second creature using the same controller has to pass independently. A missing comparison, a skipped
  subject or any difference keeps the setting open.

- `stock-answers/replication-verdicts.tsv` records how each replicated value compared on each server layout, including each element of fixed arrays. A difference on any of them keeps that value open.

## Replicated values

Run `bash tools/stock-answers.sh replication` to check the server's replication layouts and sender. The full check runs this too. A value needs a writer on the server list and a matching update from a layout the server uses. A setting of the same name cannot prove it.

The questioner walks every class named by a value on the server list. In the emulator it registers the class, runs its constructor, then runs `FRepLayout::InitFromObjectClass`, which calls the class default's `GetLifetimeReplicatedProps`. It asks `RebuildConditionalProperties` about all 16 combinations of owner, initial update, simulation and physics, with each parent active. `CompareProperties` selects changes and `SendProperties` writes the bits. The check sets and clears each supported property and repeats both updates. The changed number is one. Strings and names use the property name. Vectors and rotations use distinct coordinates. Each connection starts from the same memory because ARK can round a rotation in place while sending it.

A field can be declared on a parent and registered separately by two children. Each comparison follows the actual class hierarchy from the tested layout to the reflected property owner. Only a unique registration on that path can receive the result. A sibling class has to send its own update. ARK interns names without regard to case, so the recorder keeps the list's spelling and rejects two possible registrations even when only the case differs.

A struct can span consecutive handles. The type column lists its fields in command order as `{member:type,...}`. The recorder checks every changed handle and the Blood comparison requires the entire group in order, for each index of a fixed array. Movement has its own native serializer. The trial sets location, both velocities, rotation and the physics bit together.

For dynamic arrays the sender grows an empty array to two elements, repeats it, clears it and repeats the empty update. Numeric elements use one and two. Arrays of structs restart the field sequence for each element. Each nested array gets its own pair of elements and handle sequence. Embedded fields are identified by their reflected owner and offset. Parentheses such as `(field=type|field=type)` mark an element whose fields share one native serializer and one handle. Each receiver starts with a fresh copy of the array payload because the stock serializer can change a rotation while writing it. The combined send includes the entire change list for every array, including its inner handles and terminator.

For object, weak object and class references the questioner follows the reflected property class or metaclass. Actors are constructed on the offline level. Other object properties point at their native class defaults. The questioner runs the server's network ID assignment and checks that looking up the reference returns the same ID. The number after `#` in the type column is this input to the Blood sender. Both sides use a recipient that knows the object already. This checks the reference bits and clearing a reference, leaving first-time export and resolution of unknown IDs open.

The questioner also sends the changes together in parent order. The questioner checks that the combined reply is exactly the individual updates with one shared header and terminator.

The Blood comparison uses the server's own `RepLayout.send_properties`. It checks every bit, including the handle, and expects no update on a repeat or for a recipient ARK skipped. It checks the order of fields that matched individually in a combined update. An unsupported layout earns no result. This covers active native properties. Inactive parents, extra Blueprint properties, resends after packet loss, partial array edits and unsupported nested or custom serializers remain open. The writer check measures replication of a supplied change. The gameplay that produces it needs its own questions.

For creatures whose native base is `APrimalDinoCharacter`, the questioner also runs `GetLifetimeReplicatedProps` on the settings of every listed class. A memory hook finds the receiver fields it reads. The questioner applies inherited overrides and repeats until a new branch reads no further inputs. It chooses real packages covering each additional property index and condition. Each selected package gets a fresh layout and a full sender comparison. A package path in the layout column asks Blood to load that creature and check its actual class filter before sending. Missing packages or suppressed updates count as failures.

For structures, the questioner runs the lifetime function on every listed cooked class. Classes can share a sender trial only if their native type, registered indices and conditions all agree. A row beginning with `@ ` names the packages in one such group. Blood resolves the built-in catalog and then looks up other classes through the save loader, including Workshop packages mapped by their own mod.info. A same-named class from a different package cannot supply a layout. Supply crates use their cooked descent time to select the crate channel layout. The check includes turret, seat and script extensions. A difference on any tested package fails that value. Unresolved packages remain untested. The cached check waits for the cooked files before running replication. The dropped egg uses its separate channel layout.

The server builds the native structure layout once when loading each class, including classes from saves and mods. Run `/var/tmp/stock-answers/venv/bin/python tools/gen-piece-layouts.py` to regenerate its Blood table from the private class registrations and cooked packages. The generator reads the native property descriptors, commands and lifetime conditions independently of the bit replies. The catalog also keeps each package's native parent for use before loading the world. The table includes fields enabled on any observed descendant. It does not prove the gameplay change that supplies each value or suppression on inactive classes. Underwater portholes use the Boolean array codec. For additional container handles the generator changes each flag read by the native lifetime function on an enabled class. It checks the resulting condition against the native and cooked registrations, including inherited classes, before writing the table.

To regenerate the replies with the private server image, symbols and cooked classes from `bash tools/stock-answers.sh files`, run this at the repository root with the [native questions](#native-tree-calls) virtual environment. Compare the output before replacing the checked-in sheet. No game files belong in git.

```sh
/var/tmp/stock-answers/venv/bin/python stock-answers/replicated_values.py > /var/tmp/replicated.tsv
cmp /var/tmp/replicated.tsv stock-answers/replicated.tsv
```

### Native values written by scripts

The server reads live Blueprint objects when it builds the native fields for creatures, survivors, player controllers, player states, structures, equipped weapons, buffs, ground items, world settings, game state, and additional native actors and components (`blood-ark-server/extra_rep_layouts.blood`, generated by `tools/gen-extra-rep-layouts.py`). The creature subclasses add their own fields after the base layout. An opening channel reads the latest subclass values even between script ticks. The existing species filter and each channel’s lifetime conditions still decide what the recipient gets. The simulation supplies authoritative fields such as health and movement after the script inputs.

Run these commands with the private server image and symbols available for the generator.

```sh
/var/tmp/stock-answers/venv/bin/python tools/gen-extra-rep-layouts.py
/var/tmp/stock-answers/venv/bin/python stock-answers/script_replication.py
(cd blood-ark-server && blood test native_script_values_tests.blood)
(cd blood-ark-server && blood test native_script_wire_tests.blood --show-output)
bash tools/stock-answers.sh replication
```

The generator runs ARK’s native layout registration and follows each parent’s command range. It writes the table below the marker in `blood-ark-server/native_script_commands.blood`. It resolves embedded struct members by their reflected owner and byte offset, including cases where the wire name omits an intermediate struct. The script reader checks the property name and handle against the receiving layout. Fixed arrays and unsupported custom serializers stay outside this binding. Dynamic arrays require every element, including every member of nested records. An explicitly cleared reference has the invalid network ID. A non-null reference needs a known actor or registered asset ID.

The wire test starts with a script property, builds the live values and compares set, repeat, clear and repeat packets against the scalar and simple array rows in `replicated.tsv` under all 16 connection conditions. Separate tests exercise a movement tether set by the VM, changes on an open controller, member paths, nested arrays, unresolved objects and class defaults. With ARK_DIR pointing at the cooked installation, the tests also check dropped items and active buffs. Run `blood test species_replication_tests.blood` in the same package to check ship changes before and after the next script comparison. This checks how a supplied write reaches the wire. It does not establish which gameplay events produce each write.

### Class settings that change a replication layout

Run `/var/tmp/stock-answers/venv/bin/python stock-answers/lifetime_questions.py` to rebuild the switch questions. Use `bash tools/stock-answers.sh GetLifetimeReplicatedProps` to compare them. Both steps need the cooked content.

The questioner flips each listed boolean in a word that the native function reads on a creature class. A word can contain unrelated flags. Only a change in the registered properties is evidence for that flag. For every switch with at least one observed effect, the sheet retains the other tested classes too, including changes that did nothing.

The same base function runs on the native receiver of each creature subclass, including rafts and bots. Only the base portion of the layout is under test. If a second cooked override closes the branch, an additional `isolated` trial keeps only the original tagged flag on that native class. It appears alongside the complete cooked trial when it exposes a change.

Both sides independently find the full set of handles added or removed by the flip. For that set, each returns the active handles in wire order under the native defaults, the cooked settings and the changed settings. A dash means none. Array elements inside a dynamic array have their own numbering and only their parent handle belongs to the class. Each element of a fixed array has its own handle. Blood reads the class from disk, checks the original bit, changes the most derived override and runs the server's class filter. The comparison checks activation. The separate sender questions check recipients and bits.

## Tick inputs

The offline level constructs both the timer manager and the world's latent action manager before a tick. A fresh manager can be described as empty only while every byte matches the constructor result. A tick that adds actions still needs their contents. Weak object lookups must use the emulator's registered chunk and an intact object and serial number for a known object.

A tilde in a nested call can mean the caller supplied no such register argument. In a straight line from the caller's entry to its first direct call, the questioner checks the caller's signature and all writes to the integer and vector argument registers. Both scratch runs must still agree on the inputs, effects and execution path.

## Server network calls and timed updates

Run the following from the repository root with the private server executable and symbols. Keep the full working sheet private.

```sh
bash tools/native-answers.sh server /var/tmp/server-actions.tsv --listed \
  --family 'client call' --family 'server call' --family timed
```

The server list names each call by its public name. The questioner resolves the corresponding `_Implementation` and any separate `_Validate` body from the server symbols. For calls sent by the server it also asks the sending function where the compiler kept one. An inlined sender still needs comparison where it runs. The same function can also be a timer callback. Either family can select it, and a combined run asks it once.

The native questions use the registered types, typed pointers, sampled values and boundaries in the function's own code. Keep distinct argument frames for calls even if the effect repeats. Each frame records the result, changes to arguments and observed fields, and the calls made in order. For ticks the questions also retain zero, a 30 Hz step, the rate limits and empty-server interval from `UGameEngine::GetMaxTickRate`, and uneven steps of 17.3 and 41.7 milliseconds.

A `%!` line names a body the emulator could not ask and why. A `%?` line gives the paths that stayed closed. These failures describe the offline run. They cannot show that a player can never reach the entry. A returned frame by itself earns no credit. The server still has to reproduce its effects, and the sender, validator and receiver are separate questions.

### Reading those functions as Blood

Run the shared reader against the private server executable and PDB. The target list comes from the server list and symbols, independent of which questions succeeded. The shared reader automatically fetches and caches the `native-flow/` and `native-inputs/` Blood packages from [`Noisemaker111/blood-re`](https://github.com/Noisemaker111/blood-re) (pinned at `BLOOD_RE_REV` in `stock-answers/ark_image.py`), and automatically builds and caches the in-repo `stock-answers/native-lifter/` Blood cdylib (`ark_parse_type`, `ark_template_keys`, `ark_layout_keys`) for fast PDB type parsing and alias indexing. `server_blood.py`, `server_class_methods.py` (`extend`, `dispatch`, and `self_dispatch`), and `setting_readers.py` all automatically parallelize reading across up to 4 dynamically scheduled forked workers (`gc.freeze()` before fork, `gc.disable()` inside workers, periodic `reader.bodies.clear()` every 150 items) and reuse the content-addressed `MeaningCache` inside `parallel_meanings()` (`image.KEEP/meanings-<fp>-state.pkl`, keyed by `reader_fingerprint()` and `(name, receiver, self_arg)`), then emit results in exact original order; `server_class_methods.extend()` skips `Unread.find()` double-reads and client `emitted_names()` scans while still reusing and appending refusals to the shared unread cache under `flock`. `server_blood.py --write` also skips rewriting unchanged generated files so Blood keeps its source index. To compare, first generate the private server questions above and use the same executable for both steps. The reader uses LLVM’s `llvm-undname` for C++ signatures when installed, and otherwise automatically builds and caches `stock-answers/undname` (`msvc-demangler`, matching `llvm-undname` flags) in `~/.cache/openark/openark-undname` — no `apt-get install llvm` required. Set `ARK_DIR` to the directory containing `ShooterGame` when the image is outside the default installation. The registration reader imports `registry` from `client-answers`. Set `PYTHONPATH` as shown here for the reader and the setting tools below.

```sh
export PYTHONPATH="$PWD/stock-answers:$PWD/client-answers"
# For the server image fetched by tools/stock-answers.sh ask
export ARK_DIR=/var/tmp/stock-answers/server
/var/tmp/stock-answers/venv/bin/python stock-answers/server_blood.py --why /var/tmp/server-stops.tsv --frames /var/tmp/server-actions.tsv
/var/tmp/stock-answers/venv/bin/python stock-answers/server_blood.py --write
```

For server RPCs the emulator tries the placed instance and the class default. It keeps distinct inputs from both and unions the conditional edges they reached. Conflicting effects for the same input prevent that batch from being published. The event map uses the interfaces registered by the executable in their original order. Each class pointer is resolved again in the question heap. Unused capacity and padding remain unreadable. A native function has a null parent only when registration supplies one.

To update the server questions in a recorder change, append `--action-sheet stock-answers/answers/native-actions.tsv` to the `--frames` command. It keeps every trial for translated calls and timers where ARK answered every overload and reached every conditional edge. Selection is independent of the Blood result. A disagreement stays on the sheet and a run that would discard a previously asked name stops before writing. Keep the full working sheet private. Generate production functions separately.

With `--write` this writes the generated typed Blood package `blood-ark-server/functions/` (`blood_ark_server_functions`), wired into `ArkServer`'s live RPC validation, dispatch, outbound RPC execution, and native timer paths (`blood-ark-server/native_functions.blood`) and compared against `stock-answers/answers/native-actions.tsv` via `blood-ark-server/stock_native_frames.blood`. Functions not on a wired server path stay unanswered.

The server generates its frame reader from the shared client source. Array changes are applied to an existing frame before the server records newly written fields on live actors. A change to the shared frame must preserve both. Check with `blood test native_functions_tests.blood` in the server package.

The same write runs the server's class registration and name initialization. It groups 792 network functions by their 281 parameter signatures and records the reflected fields of nested structs. The live server uses these declarations to pass decoded arguments to the generated validators and implementations. It preserves numbered names, escaped strings, object identities and array order. A generated validator must return true. An unknown argument shape, a missing field or a wrong type cannot be substituted with zero. Custom movement and unique ID encodings still need adapters. The argument table alone earns no credit.

The shared reader resolves secondary virtual tables by matching a base subobject’s offset with the decorated table symbol for that receiver. A second possible offset or table leaves the address unresolved. The generated function uses the actual adjusted receiver. It can also read and write named global object references and names when the input frame supplies them and their widths and declarations agree with the PDB.

Temporary heap storage is private to a native invocation. Direct `FMemory` and virtual `FMalloc` calls retain their separate arguments in the call trace. Resizing preserves the initialized prefix up to the new extent. A branch join retains only bytes written on both paths. Unproven bounds, resizing a caller’s live storage to a nonzero extent and escaping temporary addresses remain unsupported. A method that reaches a later stop still earns no credit.

The reader can combine identical ordered call sequences behind a single conditional test. It tries this when a method is too large. The server also checks smaller class methods because an inherited method can repeat the same trace throughout the hierarchy. It uses the shorter body only when the generated adapter and array types stay identical. It keeps both the order and the number of calls on each path. It does not move list writes or loops. Compare all prior setting effects and native actions after regenerating, including methods that were already translated. A larger count can hide a lost method.

Without `--frames` this reports how many names the reader translates completely and what stopped it. A name with overloads needs every signature. The first total covers both directions of calls and the timers. The second also includes each value class's lifetime registration and the shared layout functions. A property name itself is never treated as a function.

With `--frames` the tool builds a temporary Blood package from the same generator and frame code as the client. Blood receives only the function name and inputs. The comparison checks the entire returned effect, including changes and calls in order. A missing question, incomplete path coverage or any difference leaves the function open. The value tests above still check each individual property. This private run awards no server list credit. A matching implementation alone cannot prove an entire call or that the server dispatches it.

### First-use names and receiver arguments

A server method can initialize a local static `FName` on its first call. The reader follows the flag test and the initializer when it can identify a single guard and a single name by their PDB data records. Both values belong to the frame. Compare their writes as well as the returned value and calls. A missing stack argument can appear as unseen in the trace only if the callee never consumes the missing bytes.

A virtual call on a pointer argument can reach an override when that argument is the receiver itself. The generator identifies the argument from the virtual table load, checks the primary base chain, and translates the method again with that identity. Only an exact `@this;` in that argument position selects this version. A field or an observed call that mentions the receiver cannot select it. A failed translation for that receiver leaves the effect unanswered.

When multiple methods emit the same consecutive calls, the server generator can put them in a shared Blood helper. The helper takes only the call log. A branch, write or local input ends the sequence. To verify that a generator change preserves every effect, compare the per-file verdicts, subjects and values before and after.

From `blood-ark-server/`, run `ARK_DIR=/var/tmp/stock-answers/content blood test class_effects_tests.blood` after fetching the cooked files. This command needs the content installation root. The Python reader uses the separate program root above. Compare all three setting sheets and native actions after regeneration. Check the old per-subject results for losses, including previously answered calls that now have no result.

## Native tree calls

`bash tools/native-answers.sh server /var/tmp/tree-native.tsv --program --filter UBT` asks the server image for the behaviour tree functions in its symbols. Keep that full working file private. Each function has a header, coverage and a contiguous batch of calls. The numbered cells carry the exact bytes of each argument or effect, two per cell. The shared decoder reads these without rounding.

`bash tools/stock-answers.sh UBT` checks the tree sheets, including the complete batches in `tree-native.tsv` for starting a wait, forcing success and allowing a subtree on a parallel branch. Each effect includes the result, changed memory and calls in order. A difference prints both effects. An unreadable frame, missing Blood answer or incomplete branch coverage leaves the batch unproven. Starting a wait does not prove its tick, and the parallel branch check alone does not prove the composite.

## What makes a thing of the content count

`ark-server-list` counts a creature, item, engram and so on as exact when each value it sets that decides something was
read by an ARK function whose every answer about that thing is ours too. A setting (`Class::Value`) is exact when it is
for everything that sets it. A question notes what was read with `rows.reading` (`content_questions.py`), which also
takes its subjects from the list itself (`listed`), so nobody keeps a list of names. An array counts as read when its
length was: what is in it is only as proven as the questions are varied.

Some values ARK never looks at, because a switch of the same thing keeps it from getting there: a creature that never
earns experience has no use for its multipliers. `ark-server-list/switches.tsv` names the values, the function, how the
switches stand, and the text in that function that asks them first. A question notes how each such switch stood
(`bNeverAllowXP=1`). The value then counts for a thing when its own switch always stood so while ARK was asked, nothing
that function answered about it differed, and every other function that reads the value has a line as well. `relist` fails
when ARK's code no longer holds the text or another function names the value.

Our side of those questions (`blood-ark-server/stock_content_answers.blood`) loads the thing from its cooked file with
the loader the server uses. `bash tools/stock-answers.sh files` fetches those files (from the free server on
Steam). It fetches the Workshop mods our server runs too, as `listed(..., mods=True)` asks about their things as well. Without them these functions are not compared and prove nothing; everything else still needs no game files.

A creature's settings class (`UPrimalDinoSettings`, families `diets` and `hides`) is given to one and the same creature: what
it gets from an item of every kind the settings tell apart, in which order it takes them out of its own bag, what is left of
its trust when it goes hungry, and what each kind of damage does to it. Not asked: food from a trough, and items only a
creature's own class allows (`ForceAllowFoodAsConsumableList`).

A creature's entry (`UPrimalDinoEntry`, family `entries`) is put alone in ARK's map by ARK's own map code and looked up for
a creature with its name tag. Of two entries with one tag the later counts, as that map replaces, but no question has two.

An engram (`UPrimalEngramEntry`, family `engrams`) is asked whether a survivor may have it, what asking for it does, and
what it costs when it is simply given. A mod's is asked about with that mod alone, since of two mods that replace the same
engram only the first has its way. `bIsSPlusEngram` stays open: the only ARK code found by its name that reads it is a list on
the screen (`UDataListPanel::RefreshEngramList`). An engram no game data lists cannot be learned, and is not asked about.

A loader that starts to open another kind of file needs it in `content` in `tools/stock-answers.sh`, or the queue's marks
lose what depends on it. To see it as the queue does, fetch into an empty folder (`STOCK_ANSWERS_CACHE=<folder>`), compare
with `ARK_CONTENT=<folder>/content/ShooterGame/Content`, and expect the same number of differences.

A spawn list (`ANPCZoneManager::SpawnFromEntries`) is asked for the entry it picks and every creature of the group: who,
where, at what level, in which colours. The place is given to both sides, so how a zone looks for room is not covered, nor
is the table that swaps creatures on every map.

A buff (`APrimalBuff::BeginPlay`, family `buff_starts`) is put on a survivor and on a creature and asked for all it starts: how
long it lasts, its two clocks at their shortest and longest wait, who moves it on, every change of a value in ARK's order, what
it multiplies, and what it stops or ends. Its scripts do not run: only whether they are called is compared. Not asked: too many
of one kind near each other, sounds, and what waits for a hit on the wearer's capsule or a key. Family `buff_gives`
(`APrimalBuff::AddBuff`) asks who gets it, wild, tame, big, boss, robot, without a controller or of a class it names, and what a
second one does; `buff_ends` (`APrimalBuff::Deactivate`) what it takes back, hands on and how long it still lies there. Not asked
there: a wearer too heavy for it, a server without diseases, who gave it, and the most of a value. `buff_ticks`
(`APrimalBuff::Tick`) moves each on by half a second, on land, under water, on a creature, with nobody driving, on the dead, on a
mission and with its item carried, loose or worn as a skin: paces, all twelve values and their most, experience, and what ends.
Not asked there: whom its area reaches, slowed falls, diseases where the server has none, and wear on its item.

What a creature is by its class (family `creature_is`) is asked of every one: its name with and without a level, the mind it
gets, what killing it is worth, its drag weight, how far away it is still sent, its capsule, whether it may be tamed asleep and
awake, and whether torpor touches it. A name its script changes is not asked.

Who is told of an actor, from how far, how its moves are written and what it is looked up by (`AActor::IsNetRelevantFor` and its
start, family `told`) is asked for every actor class, the way each class really asks it: a pawn and a structure have rules of their
own. On our side `ToldRules` (`blood-ark-server/who_is_told.blood`) is the one reader: what sends an actor to players asks it.

Whom a creature goes for (`GetTargetingDesire`, families `targets`, `angry_targets` and `hunted`) and which attack it may use
(`GetWiegthedAttack`, family `attacks`) say only who stands where and what scripts said; what the class says of either, our side
reads with `load_dino_ai`. `hunted` asks each creature as the one looked at (`by_Raptor`, `by_Rex`). Not asked: swimmers as the
hunter, as no water is laid. Whether the attack it settled on may start from where it stands
(`IsWithinAttackRangeAndCalculateBestAttack`) is asked of each attack (`in_reach`) and of each creature as the one gone for
(`reached`); one ARK aims at by a socket of its body (the Quetz) is not answered. Whether a flyer may set down (`CanLand`, `lands`)
is asked over dry ground only, and whether a buff keeps its wearer down (`HasBuffPreventingFlight`, `kept_down`) of every buff.
The reverse comparison still has differences for some targets. The runtime can call `BPGetTargetingDesirability`, but
this comparison reads the target’s class settings without running that event.

What a dead creature is harvested as and how much of it there is (`APrimalCharacter::Die`, family `remains`) is asked of every
one at several sizes, ages and healths; how it falls and what it drops are not told there.

Whether a creature sleeps once nobody is near, stays awake, or is gone for good (`APrimalDinoCharacter::Stasis`, family `asleep`) is
asked of every one, wild and a player's; what its script or a linked crate says is not.

Where parts stand (`USceneComponent::UpdateComponentToWorldWithParent`, family `parts`) is asked for every part that the files of
every actor class of the list say something of: the actor is put somewhere and turned every way, and each part hangs on what C++
or its Blueprint hangs it on. `Cooked.parts` is the one reader of a class's parts, and on our side `ClassParts`; ask what else a
part does through them. A part on a socket is asked as if on the mesh itself, and which socket is compared. Where the bones are
is not asked.

Loot (`UPrimalInventoryComponent::GenerateCrateItems`) is asked for everything a crate that holds one set, or one list of
sets, puts in itself. What a new item then rolls for itself is another function's answer. Every inventory of the list that has
sets of its own is asked the same (family `bags`), with 0 for how many sets: as many, how and from which its class says. Which
inventory a creature leaves when it dies, and how good what is in it may be, is asked of the part of
`APrimalDinoCharacter::PlayDying` that decides it (family `deaths`, `Ark.stretch`), as the whole of it needs a world. A hexagon offer
(`AShooterCharacter::ServerRequestHexagonTrade_Implementation`) is asked for what the survivor is left with and given; one
that decides by its own script is not compared, and stays open.

Every structure (`structure_questions.py`, ours in `blood-ark-server/structure_class.blood`) is asked for its health, name, first look and
paintable parts, when it has decayed, whether it may be taken back and as what, what tearing it down gives, and what is left where it breaks.
Who may open one or wake in one is given to both sides, and what its own scripts answer too. On a dedicated server
`PlayDying` stops before the broken mesh, so `DestroyedMesh` is off the list (`passed_by` in `ark-server-list/content.blood`).

Every item is let go of (family `item_dropped`): whether it lands or is gone, as which actor, what everyone is told it looks like, which
mesh it falls with at what size, and how long it lies, with the owner's setting at one and at two. Not asked: how it tumbles, a map that
gives an item another actor, and what a death or a broken container drops.

What a kind of damage leaves on whom it hits (family `blows`) is asked of the part of `APrimalCharacter::TakeDamage` that decides it:
the buff it gives and what it goes on doing, on a survivor, a wild creature and a tamed one. The 13 whose own script picks the buff are
not asked, and stay open.

What is left of a hit of each kind of damage (family `kinds_of_hit`, beside `hurt` and `struck`, which ask about every creature and
structure) is asked on a dodo, a raft, a survivor who wears nothing and a wall: wild and tamed, ridden and riding, with turrets hurting
creatures more, soon after a blow of a kind that needs a rest, and from their own tribe. Not asked: armor and shields.

Every item is used on what its class names and on a stone (family `item_used_onto`): whether one is spent, whose colours
show, whether the weapon's rounds come out, what it is loaded with from then on, and whether the old attachment comes back.
And every item is loaded out of a save (family `item_kept`), old, new, a blueprint, on the hotbar and worn, to see which ones
ARK throws away. Not asked: official servers, an event that brings items back, and custom recipes.

What an item is called (family `item_says`: three of one, a fine one, its blueprint, its engram and a coloured one, by the long
and the short name), whether it may be used where it lies, and whom taking an egg angers are asked for every item too. Not
asked: a name with what the weapon is loaded with in it, and whether an item is broken.

Harvesting (`FAttachedInstancedHarvestingElement::ReceiveComponentDamage`, family `harvest`) is asked for what is given, how
much, at what quality and for how much experience, and what is left of the node, when each component is hit by a fist, a
creature, a tool, an arrow and every kind of damage it names, lightly and past its end. Both sides roll the same dice. A
component's own scripts are answered as leaving things as they are, and what a creature heals by eating is not asked.

What a tree, rock or bush holds at its size, how long it stays away once emptied and how tired it gets, and when it comes back
(family `nodes`) is asked of three functions of the same class. What is near is told by the question, so how ARK finds
players and structures is not covered; the server's multipliers for respawn and distance stay 1.

What a tame takes from the body of what it killed is asked twice: whether it reaches the body and the kind of blow allows it
(family `left_with_body`, part of `APrimalCharacter::PlayDying`, every kind of damage), and which stacks it takes until it carries half
of what it can (family `collected`, every creature). On our server a killer's size is its capsule's, not its full bounds. What is worn
stays in the body. Not asked: the note a survivor carries, which ARK hands over whatever it weighs.

## To close a function

1. Run the command with its name.
2. Change the Blood function `answer_like_ark` (`blood-ark-server/stock_answers.blood`) calls for it.
3. Run it again until no answers differ.

`answers/` is what ARK said: never edit it. An input of eight digits is one of ARK's floats, bit for bit; any other is a
word or a whole number. A line that starts with `@` is something many questions share, such as a creature's cooked damage
rows: `answer_like_ark` gets it by its name.

## To add a function

`ask.py` loads the server program into an x64 emulator, builds the objects the function reads from the symbol file and
the cooked values, and calls it. Add a `@family` in a `*_questions.py` file (a new one is found by itself, and what cooked
files it needs goes in a `files/*.txt` of its own), run
`bash tools/stock-answers.sh ask <family>`, and add the function to `answer_like_ark`. What the function asks of the
engine is answered by a named handler (`engine_calls.py`, `ground.py`); a call or a value nobody filled in is an error
with its name, never a guess. The first `ask` on a T3 box fetches the server program with its symbols and the cooked files
the questions read; elsewhere `ARK_DIR` and `ARK_CONTENT` say where they are. Those files never go in git.

When an object needs its primary virtual table, the emulator looks for a table named for a base class at
offset zero in the PDB. A class can also have an unnamed table for an interface at a later offset.
Constructed objects use the table their constructor actually installed.

When a missing global or class default makes the emulator retry a call, the writes it undoes include initialized
globals in the server image. Without that, one Join could advance the player number once per retry.
With `observe`, `Ark.call` hands the successful result to a reader and then undoes the attempt as well. Copy the values needed for comparison before it returns. A final ordinary call keeps the live state. Character creation also asks for a fresh stack on each attempt because the wire configuration omits the hair indices.

Every question starts from the same state (`between_questions`): a script may change the creature it runs on, and the next
answer must not depend on that.

## What the answers stand on

The ground is a plane given to both sides, so a difference is in what is done with the ground, not in the ground. Like
ARK's landscape it is a surface: under it there is nothing. "Same but for rounding" is within a millionth of the largest
place or size in the question, or of the answer itself. There is no water, so swimmers are not asked. Trees and buildings
are not asked about yet; other creatures and survivors are, where the question places them (`nearby.py` finds who is near).

A creature's Blueprint has its say in an answer: its cooked script runs in ARK's own interpreter, inside the emulator
(`blueprints.py`). For that, asking also builds the cooked file reader in `blood-ark-bpvm`. Attacks and damage carry what
the scripts said as inputs (`Scripts` in `questions.py`), so what differs there is ARK's own code; whether our interpreter
says the same is for `script_answers_tests.blood`. Of the others, one that differs only for creatures whose Blueprint
decides is right in its C++ part and lacks the script.

## Finding readers of open settings

Export the setting inputs with `blood run ark-server-list -- match --setting-inputs /var/tmp/setting-inputs.tsv`. Use the private server image and symbols with the same Python environment as the native questions.

```sh
/var/tmp/stock-answers/venv/bin/python stock-answers/setting_readers.py /var/tmp/setting-inputs.tsv --why /var/tmp/stops.tsv > /var/tmp/readers.tsv
```

The command asks the shared Blood reader about the functions in the server list's influence table and methods of the classes that own open settings. Use one or more `--owner` arguments to repeat a batch for specific native classes. Each overload has its own row. The last column gives the settings found on the receiver or its base classes. Each must be read from the input and used by the emitted function. A read of a packed byte on its own cannot identify the switches a function uses.

Rows are ordered by the number of settings with a server reader and no failed comparison, then by all open settings they touch and the number of distinct packages setting them. These are candidates. A method on one subclass may cover only some packages, and the relevant branch may stay closed. The separate stops table identifies functions the reader could not translate. Missing rows cannot establish that a setting goes unused. Neither table changes the score.

Use `--queries` on the ranking command for the methods that take only a receiver and return a boolean, integer or float. The reader rejects methods that write, call another function, need extra inputs or depend on an assumption about execution. This scope follows the symbols and the translated body across all owners. It does not depend on previous answers.

### Ranking setting reads before translation

For a first pass over all the owning classes and their subclasses, use the same exported inputs. These commands need the private image and symbols.

```sh
/var/tmp/stock-answers/venv/bin/python stock-answers/setting_sites.py /var/tmp/setting-inputs.tsv --callers --why /var/tmp/site-stops.tsv > /var/tmp/sites.tsv
/var/tmp/stock-answers/venv/bin/python stock-answers/setting_readers.py /var/tmp/setting-inputs.tsv --sites /var/tmp/sites.tsv --why /var/tmp/stops.tsv > /var/tmp/readers.tsv
```

The first command ranks candidates even when the full translator stops inside them. It follows the receiver through register copies and stack spills, checks loads against the PDB layout, and requires a bit test or mask for packed flags. With `--callers` it also follows calls and tail jumps that pass the original receiver. The scan resolves primary virtual calls from declared slots in the class’s own table. It follows a shared function address only through the receiver’s class and its primary bases. It counts a setting once per function, including in call cycles. Omit `--callers` to rank just the direct loads.

The production generator uses the caller scan and translates every candidate before binding settings. A call on a different object cannot by itself supply an input on this receiver. The second command takes only the function names from that ranking. It asks the shared reader to translate each body and determines the inputs again from the resulting Blood.

The first pass follows one path to an instruction. It can miss other paths, indirect reads, computed indices and reads through arguments. A load can also be discarded by later code. Use the second table for comparisons. Neither a candidate nor its absence proves anything about a setting.

### Comparing the readers on cooked classes

Run the following command with those two tables and the private cooked server content available to `cooked.py`.

```sh
/var/tmp/stock-answers/venv/bin/python stock-answers/setting_questions.py /var/tmp/setting-inputs.tsv /var/tmp/readers.tsv /var/tmp/setting-results.tsv
```

Each group asks the server binary with the native constructor defaults, the class's cooked inputs and then one changed number or flag. The receiver can be the class itself, a default subobject or a native component that a Blueprint adds. For components added in the construction script, the node selects the template. The comparison uses the export name to read it from disk. Components with Blueprint classes need their own inherited defaults and remain outside this pass. Parent settings apply first. The changed member must occur in the cooked data, agree with the symbol layout, reach memory with its cooked value and be read on the cooked path. Packed flags change one bit at a time. The trial uses the same initial arguments throughout. The questioner keeps one native object per concrete class and restores its constructor bytes, subobjects and record of which bytes were initialized between trials, including failed ones.

Both setting recorders follow the cooked parent chain of referenced classes and name existing objects reached through pointers. A reference to a component that the constructor already made must agree with its allocation type, class, outer object and export name. An unnamed eight-byte load at a secondary base can be a virtual table only if the symbols give the base a unique offset and a single matching table address, the pointer holds that address and no write overlaps it. Reads of the object's other fields still need named inputs.

A temporary build of the shared reader's Blood receives only the input frames. The report names the package, component and member. A difference in any return, write or ordered call names the trial that differed. `same` requires all three to match and the change to affect ARK's answer. `no effect` leaves the setting open, as do unread branches, unsupported types and missing receivers. These are private comparisons of generated functions. They neither prove the server loads those inputs nor award list credit. A setting still needs the product's own class loader and every listed class checked.

### Native property names, INI sections and defaults

Run the following command with the settings input table above and the private cooked server files.

```sh
/var/tmp/stock-answers/venv/bin/python stock-answers/setting_properties.py /var/tmp/setting-inputs.tsv /var/tmp/fields.tsv
```

The table includes each open setting and every additional property eligible for loading by `UObject::LoadConfig`. The package count refers to the open settings list. An INI property can have zero packages. The registered name uses ARK's own spelling. The symbol column gives the C++ member after checking its offset, array extent or flag mask. A difference in case can be normal for an FName.

The INI columns describe the config category and section for the declaring class's defaults. A global property keeps that section when inherited. Other properties can have a different section on subclasses or individual objects. The table does not cover separate options read by game code. The server's property registration has no general minimum or maximum field. Limits applied by individual readers need comparison in those readers.

The default is the native constructor's result before any Blueprint or owner overrides. The format is the same as the [script inputs](script-answers.md), including exact floating point bits. An empty default has a reason in the last column. Missing reflection, unresolved constructors and partial values stay open. Keep this table private. It supplies inputs and earns no comparison credit.

### Class queries in the Blood server

Run `/var/tmp/stock-answers/venv/bin/python stock-answers/server_queries.py` with the private server program and symbols to regenerate `blood-ark-server/class_queries.blood`. The shared reader translates methods that have no writes, calls or execution assumptions. Each method must read at least one listed setting. The generator verifies the complete offset and width of each nested input against the server symbols. It supports booleans, signed and unsigned integers, floats, enum names from the PDB and vector components. The product accepts a vector in either the named constructor form or the three-number cooked form. An unknown enum name or a malformed vector leaves a query unanswered. Where the body reads only an array count, the generator verifies the count offset in the native array and the server uses the length of the loaded list without copying it. Access to the elements or allocation needs separate support. Arguments can be scalars or pointer identities. Dereferencing a pointer needs additional state and is outside this pass. The generator uses the full list so an exact verdict cannot remove a function from the product.

The class loader follows the native hierarchy before applying cooked overrides. Where its existing constructor table lacks a class or has an empty row, the generator runs that class's constructor for the scalar inputs, checking member offsets and initialized storage. A constructor it cannot run is reported and supplies no extra row. This covers only fields needed by these queries.

Gameplay can call a typed method on `ClassSettings`. The name-based `query` method selects a specific native body and checks that its owner occurs in the class's ancestry. For a method with arguments, `query_with` checks the argument count and types before dispatch. It answers for the state loaded into that class, before changes on an individual actor. Generating a method carries no comparison credit.

### Comparing class queries through the server loader

With the private server program, symbols and cooked content in place, run the following commands from the checkout root.

```sh
bash tools/stock-answers.sh files
/var/tmp/stock-answers/venv/bin/python stock-answers/class_query_sheet.py
bash tools/stock-answers.sh class.
```

The questioner starts from every listed package for each setting, including packages with earlier verdicts. It asks the server program for each supported class method at its native default, with the package's cooked properties, and after changing one field. A row names the part (a dash means the class itself), native class, property, type, new value and any arguments. Each group holds the arguments fixed. Booleans run both ways. Float arguments include zero, both signs and samples at and to either side of the cooked inputs. An unused pointer argument is null. The product receives each argument with its native type. When the cooked case shows no effect, the questioner varies each independent input and then pairs of them. A baby’s size can affect drag weight only when the creature is a baby and its age is below full growth. Extra fields follow the arguments as distinct `name=value` words and stay fixed for the cooked and changed trials. The original cooked trial stays on the sheet. A change can earn credit only if the binary read that field. Results preserve every float bit. Only a changed result earns an `&` line naming the property. An unresolved receiver or a field unread across every argument and state gets a `!` line within that method's batch.

For a nested field the input column gives the full path, such as `BoxExtent.X`. A read of one component can only prove the containing property on that package when changing it affects the result. When the other coordinates mask an effect, the trial sets one or two siblings to known values on both sides. The untouched trial remains on the sheet. The recorder checks that the package wrote the tested member and that its bits reached the native receiver. A struct that overrides other members alone gets no credit for that read. A byte enum uses the server's own names and numbers, including each non-sentinel state used to open a dependent branch.

For array lengths, both sides clear a populated list. An empty list receives the same property from another cooked class named in the change column. The donor must have the same array type and native field layout. The binary must read only the count within the array header and leave the header untouched. The server loads the donor independently.

Blood loads the class and part from disk and runs the product's method for all three states. A missing property, wrong type or unchanged input leaves the trial unanswered. Run the comparison without a filter to write the verdicts used by the whole list. A matching method on one class cannot cover a missing trial on another class.

### Registered properties in the server

Run `/var/tmp/stock-answers/venv/bin/python stock-answers/server_properties.py` with the private server image and content to rebuild the Blood property table. You can supply a complete private property table as its argument. A table filtered to just the unproven settings is rejected.

The table holds 4,356 verified constructor defaults across 249 declaring classes. Each slot maps the case-insensitive property name to its native spelling and a shared row containing the type, config file, section and default. A Blueprint can write `maxWalkSpeed` over the constructor’s `MaxWalkSpeed`. The server looks up that same slot through the class hierarchy before decoding a default. Fixed arrays have one slot per index. The unindexed native member and index zero address the same class value. The generator translates structs, arrays, text, names and native class references into the class loader's existing format. It rejects a partial constructor or an unsupported member. A nested cooked override replaces only the fields it writes. An empty list or zero written by a child still overrides its parent.

The server imports Game and GameUserSettings scalars including strings, bytes and unsigned integers. It checks integer widths and keeps all 32 bits of unsigned values in the class loader's integer storage. Runtime overrides take priority. Other config categories, per-object sections, compound INI values and options read separately from ServerSettings stay outside this lookup. Individual gameplay functions apply their own limits. A table entry alone earns no proof.

### Inherited constructor overrides

Run `/var/tmp/stock-answers/venv/bin/python stock-answers/server_overrides.py` to rebuild the inherited settings used by the class loader. The generator runs each available parent and child constructor from the server executable. It compares only members with the same declaring class, type, index and checked layout. It omits unreadable fields and changes already represented in the native table. Floats are compared at the server's single precision.

The loader applies these overrides at each step in the native hierarchy before applying the cooked class chain. A child can clear a flag inside a struct even when its other fields are identical to the parent's. A later child can set the flag again. To check the full set of three-state comparisons, run `bash tools/stock-answers.sh class.`.

### Settings in methods with calls and writes

Run `/var/tmp/stock-answers/venv/bin/python stock-answers/setting_effect_sheet.py` with the private server executable, symbols and cooked packages. The recorder uses the same [receiver and helper scan](#ranking-setting-reads-before-translation) as the server generator. A helper can expose an input only if the translated caller uses its value on the same receiver. It asks the server program at constructor defaults, on the cooked class or component, and after changing one observed member. The same arguments are used for all three executions of a trial. If the original arguments and branch controls do not expose the setting, the recorder tries typed objects from the native questioner and alternative Boolean and registered enum arguments. It tries the branch controls read on those paths as well. When only one path reads an object argument, the recorder supplies its observed fields on all three paths. A method that cannot be prepared is reported by name. A package the program cannot answer has a reason in the sheet. When a reader change omits an entire earlier batch, the recorder reports its name and keeps its original questions outside the fresh trial count.

After a generator change, a separate recorder PR can use `setting_effect_sheet.py --new` to append the method and field pairs absent from the existing sheet. Combine it with `--links` or `--members` for the other two sheets. Selection reads only the old headers. Earlier questions, attributions and required parent files stay in place. A pair with an existing header, even one with only unanswered packages, requires a full refresh to revisit it. If none of the new pairs produces a trial, the command reports the reasons and leaves the sheet alone.

Run `bash tools/stock-answers.sh class.effect.` with the cooked files available to compare. Each row holds three input frames with every bound scalar removed. The server loads those members from the named receiver and changes just the indicated member for the last call. A frame written as `=` repeats the first input. Spaces and percent signs are escaped as `%20` and `%25`. The three outputs retain the entire effect including the return bits, writes, call order and arguments. The recorder also counts a conditional tail jump when execution reaches a different named function. Falling through or jumping back to the current entry does not add a call.

An attribution line requires the cooked branch to have read the setting and the changed call to have a different effect. Missing answers and disagreements remain in the comparison. Identical outputs alone prove nothing about the setting. Run `python3 stock-answers/test_setting_effect_sheet.py` to check the rows and their attribution without game files.

For an inherited entry point the recorder reads the method again with the cooked class’s native virtual table. Any additional scalar inputs used by the override come from that class. They are absent from all three frames. The comparison resolves the same receiver before checking the input names and types.

When the cooked call leaves a setting unused or produces the same effect, the recorder tries one other observed input at a time. It starts with runtime flags and declared enum cases. For a branch controlled by a second class property it can also try zero, one and integer thresholds from the executable. The extra trial follows the unchanged trial. An optional final `name=value` input gives this second setting a typed value for the cooked and changed calls only. It must differ in name from the setting being judged. Both trials retain the same native default and arguments. Only the changed effect of the subject can earn credit.

Run the same recorder with `--links` to build `setting_links.tsv` for class references, assets, names and array lengths. Each field must match the declaring class, type, offset and size in ARK’s property registration and symbols. A mod field called `Name` cannot stand in for the internal object name. The recorder follows each referenced Blueprint’s cooked parents for native class tests. It identifies an asset by package and export. Reading an unknown member of the asset still leaves a question open.

The changed call clears a populated reference, sets a name to `None` or empties an array. For a null asset the recorder uses a real assignment to that same property on another compatible receiver. The count alone suffices only when the function reads just the length and leaves the array header intact. For a runtime index it also tries the first and last positions and the boundary just past the end. Blood loads these settings from the cooked receiver independently. The same comparison and attribution checks cover both sheets.

Run `setting_effect_sheet.py --members` to ask about individual numbers, flags and asset references inside registered structs. Each trial names the member, for example `WeaponConfig.AmmoPerClip`. The frames omit the entire struct. Blood loads the class or component independently and changes only the named member. The attribution identifies the containing setting, and only a read that changes the effect can earn it. A missing member, an unapplied change or a mismatch stays open.

A method can use several flags to select one of several assets. The recorder tries additional combinations of the Boolean settings the method reads when a single control cannot expose the asset. Each trial keeps the same arguments and native default. The cooked and changed calls share the same controls. A repeated control or a control that supplies the setting under test invalidates the trial. The sheet audit also checks that each controlled trial has its original trial.
