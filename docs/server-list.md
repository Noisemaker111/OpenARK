# Behaviour trees on the server list

Run `blood run ark-server-list -- match --trees` from the checkout root. Each node gets one line, ordered by how many creature classes use it. The table joins the [whole list](scores.md#everything-the-real-server-does) to the [script comparisons](script-answers.md) and [native answers](stock-answers.md) in this checkout.

- A Blueprint line names its native base and package. The fraction counts the package's listed scripts that matched ARK's interpreter, including helpers. A script may match on its own and still need the server to start it. A zero denominator means the package has no listed scripts.
- A native line names the class and lists outstanding functions from the server's `@node` declaration. Without a declaration the class is missing.
- `run` means the list found no dispatch or a function the script needs is missing. `read` means the server has no reader for a setting. `prove` means a comparison differs, is incomplete or is absent. Without local verdicts the report leaves that proof open.

A creature behaviour or creature mind requires all its listed scripts as well as all its settings. An unstarted script keeps the class missing. A running script without an exact verdict keeps it unproven. A Blueprint node also requires the server's Blueprint dispatch. These are individual class checks. They do not compare the order of a whole tree's steps.

## Inputs for comparing trees

Run `blood run ark-server-list -- tree-inputs <Content folder> /var/tmp/tree-inputs.tsv` with the private cooked server content. The input table stays local. It includes each listed ARK creature and mind, plus the inherited controllers the creatures use. It follows an explicit subtree asset first, then a controller property by name. A shared tree gets its own run with each controller.

The tab-separated rows have these fields after the first column.

| Row | Fields |
| --- | --- |
| body | Creature package, controller package |
| mind | Controller package, root tree package |
| node | Controller package, tree package, one-based export number, node class, resolved subtree package |

An empty root means the controller has no tree. A property explicitly cleared in a child overrides the parent. Only a missing property inherits. Missing listed classes, bodies, controllers or referenced trees stop the command. Each tree is visited once per controller, even if reached by several tasks. The export number identifies a placement within its package, not execution order.

With `ARK_DIR` set to the folder containing `ShooterGame`, run `blood run stock-answers -- tree-inputs /var/tmp/tree-inputs.tsv`. The server loads each controller's tree and checks the creature, controller, root, node class and chosen subtree against the independent list. Repeated subtrees must match on every visit. A difference names the controller, tree and export when available and fails the check.

The last table ranks classes the loader reports as unimplemented by distinct creatures, tree packages and controllers. It cannot detect a partial implementation. This check awards no execution credit. It checks which trees would run, leaving the order of calls, results and changes to the blackboard for execution comparison.

The node score counts classes reached from creatures. The input table also visits controllers the game can assign later. This includes the Genesis bot override controller and its task for finding a spot near the target. Inclusion in this table earns no credit.

## Blueprint node names

Run `bash tools/stock-answers.sh UBTNode::GetNodeName` with the cooked content. The server loads each Blueprint and its parents, then calls the same name lookup as FindService. The answer sheet contains a SHA-256 digest of the returned text in sixteen exact 16-bit words. The read trace comes from the emulator's memory hook. A matching name only proves the class setting. Placement overrides and the order of service searches need their own checks.

To regenerate on Linux, use the interpreter and virtual environment from the [native questions](stock-answers.md#native-tree-calls). The offline Blood program calls the existing emulator through CPython's public object API. Only the questioner needs that runtime. With the private server executable and symbols under `ARK_DIR`, and the private cooked Content directory in `ARK_CONTENT`, run these commands from the repository root. Use the library and site-packages directory of the same Python installation.

```sh
(cd stock-answers/tree-questions && blood build --dev -o /var/tmp/tree-questions)
home=$(dirname "$(dirname "$(command -v python3)")")
PYTHONHOME="$home" PYTHONPATH="$PWD/stock-answers:/var/tmp/stock-answers/venv/lib/python3.12/site-packages" \
    /var/tmp/tree-questions "$home/lib/libpython3.12.so" ark-server-list/content.tsv > /var/tmp/tree-names.tsv
cmp /var/tmp/tree-names.tsv stock-answers/answers/tree-names.tsv
```

The questioner uses the list's Blueprint classes and native parents. It constructs them in the same world as the script questions and calls the server binary's GetNodeName on each. A missing subject or failed call stops generation before the sheet is written. The coverage line describes the code the questions reached. For example, a class that sets a name does not exercise the empty-name branch.

## Inputs for comparing settings

After running the stock answers, run `blood run ark-server-list -- match --setting-inputs /var/tmp/setting-inputs.tsv` from the repository root. The table lists every cooked package that sets each open setting. It includes packages that already matched so a new reader can ask the same question of all classes. A script that names a setting does not set it.

The first column is the setting's owner and name. The second says whether the list found a reader in the Blood server. The next two identify the package and its native class when known. A component's setting can belong to a different class than the package. The last column describes the evidence for that package.

| Evidence | What the list found |
| --- | --- |
| matched | ARK read the setting and every recorded comparison for it passed. |
| failed | A comparison differed, was incomplete or had no successful question. This takes precedence over a match. |
| switched | The checked switch rules show why ARK passes over this setting on the package. |
| unasked | Neither a comparison nor a checked switch covers this pair. |

Missing local verdicts leave comparisons open. Exporting this table changes no scores.

### Native class dispatch

The class loader walks the cooked parents once, keeping the declared property order within each class.
It reads the native superclass from the last Blueprint, then applies the inherited defaults before the
child's own values. A cached class can serve several receivers. Each receiver owns the values it changes.

The generated methods follow the native class of the cooked receiver. An override can read fewer settings than the parent. Only the members read by that body are bound. The world and game mode both refer to the Shooter game state installed at level setup. A path that requires an unsupported allocation stays open.

Class methods take names, asset paths, class references and array lengths from the receiver. A method that reads the storage or an element cannot use a length alone. A class reference retains its Blueprint package in the call trace. Parent tests start at the native class found by following that package’s cooked parents. An unresolved class reference leaves the call unanswered. When loading a saved sleeper the weapon's own attachment override takes precedence, then the pawn's generated `GetWeaponAttachPoint` supplies the socket.

The call comparison distinguishes an unused register from a zero argument. A frame can supply the incoming value of a mutable program scalar as `.global.<symbol>` when the symbol and full width agree with the write. The answer includes only changes to that value. Run `blood test class_effects_tests.blood native_functions_tests.blood` in the server package. A generated method also needs a server dispatch path and a complete comparison to count.

## Saved values on creature and structure channels

In the offline server environment, run `python stock-answers/saved_replication.py` to rebuild the native save bindings. The generator reads the server’s property registrations and checks offsets, widths and bit masks against the PDB. A binding requires both the save and network flags. The shared table covers booleans, integers, floating-point fields and dynamic Boolean arrays. Each saved Boolean element takes one byte. A network update writes one bit for each changed element. The loader rejects a truncated array or a different element type. References, enums, other arrays and composite values need their own codecs.

On world load the server matches the save’s names and tags to the native class hierarchy and the actual channel layout. It applies restored values before live state, Blueprint updates and the species exclusions. Connection conditions and send order still come from the layout. Run `blood test saved_replication_tests.blood` in the server package to check reload, exclusions, inherited fields and a second update with no changes.

### Native subclasses of creatures

Rafts, ships, Stingers and bots inherit the creature layout. Their native fields come before any
Blueprint fields. To regenerate the Blood declarations with the private server image and symbols,
run `stock-answers/creature_layouts.py` and `stock-answers/saved_replication.py` with the
[native question environment](stock-answers.md#native-tree-calls). The first reads the actual parent
commands, handles, conditions and constructor defaults. A registered field the class never sends
still reserves its handle. The second checks the save and network flags, including inherited fields.

The sender compares script writes with the previous values, including individual members of fuel
information. A null object clears a reference. An object without a network identity stays pending.
The ship inherits the raft's saved creation time and sends it on opening only. Run
`blood test species_replication_tests.blood` from the server package with the cooked files.
The sender comparison checks the wire updates. It cannot establish that the game has simulated the
motion, steering or fuel use that produces each update.

## Component updates on join

Every creature status component has the same lifetime conditions, including for a mount, a tame or an unconscious creature. A new viewer receives maximum stats, base maximums and imprint quality on the initial update. Current stats can still change on later updates. Level and imprint changes use the existing `NetSyncMaxStatusValues` and `UpdateImprintingQuality` calls.

A foliage actor opens before its component batches are sent. The first batches for both saved and loaded foliage carry the initial flag so the client gets the visibility words. Later changes use the hide and show calls. Run `blood test stock_layouts_tests.blood` in the server package to check first sends, later changes and a second viewer. The replication comparison uses these same layouts.

## Game settings on join

Run `python stock-answers/game_state_rules.py` in the stock answers environment to regenerate the direct transfers in `game_rules.blood`. The generator joins the registered Game config properties with replicated properties on the game state, checks both layouts against the symbols, and runs the dedicated server’s `AShooterGameMode::InitGameState` at the constructor defaults and with each source changed in isolation. A different destination value stops generation. The voice distance from DefaultGame.ini, spoil rate and item stack multiplier keep their separate loaders.

The server reads those rows from the game mode’s Game.ini section. Class lists keep repeated lines in file order. The active event follows the tame restrictions. A player joining gets the resulting properties through the ordinary game-state layout, against the client’s own defaults. Run `blood test game_state_facts_tests.blood reflected_settings_tests.blood` in the server package. The value score still requires the independent replication comparison for each field.

Run `python tools/gen-game-state-arrays.py` in the same environment to regenerate the game state's struct arrays. It reads the registered parent, handles, element types, nested command boundaries and lifetime conditions directly. A packed element uses the existing native parameter schema under one handle. Other structs have a handle for each field. A new empty inner array consumes a position but emits no handle.

Repeated `LevelExperienceRampOverrides` lines in the game mode's Game.ini section supply the experience thresholds for successive ramp types. The server uses those thresholds for leveling and sends the configured rows on join. An empty row leaves that ramp's cooked curve in use. Both indexed fields and a parenthesized list of numbers are accepted. Run `blood test replication_arrays_tests.blood game_state_facts_tests.blood` in the server package. A matching serializer alone gives no credit to a field without a gameplay writer.

## Mission events

Run `blood run ark-server-list -- match --starts` with the current script verdicts. Filter the event column for `AMissionType` (including its modular subclass), `UNewMissionModuleBase` and `APrimalRift`. Each row asks what starting that event alone would add. Several events can call the same helper, so measure the change in proven scripts with the script total from `match` on both revisions using the same verdicts.

The server loads a mission's cooked class and its parents, checks the class defaults, then creates the mission and adds its starting player. Its scripts can change phase or end it during setup. A modular mission schedules its next module on the world clock. The module receives its owner before its start script runs. Submodules share that owner and leave the current module in place.

Only an authenticated in-game controller can run `ForceStartMission`, `Mission`, `LeaveMission` or `DeactivateMission`. The caller’s survivor starts the mission and serves as its dispatcher. Run `blood test -k 'missions: admin'` with the server files to check this over local UDP with two survivors.

With the dedicated server files under `ARK_DIR`, run `blood test -k 'missions: one'` in the server package to exercise the startup, clock and cleanup paths. The test advances the interpreter with no running game. It does not exercise client networking or the whole map. The mission class count depends separately on the native comparisons for each setting, including endings, creature damage, rewards, time and text. Run `bash tools/stock-answers.sh AMissionType` for the mission functions and `bash tools/stock-answers.sh APrimalDinoCharacter::AdjustDamage` for damage.

### Mission checkpoints

Run `blood test -k 'missions: crossing'` in the server package with the dedicated server files. This loads the Bog gameplay level, starts a cooked retrieval mission, then moves a survivor from a different trigger into a matching checkpoint and back. The test checks the character's collision capsule, the absence of an early event and both overlap scripts.

Mission triggers listen on the native box even when there are no Blueprint component bindings. The game mode broadcasts the trigger and key with the other actor, component and body index. A mission subscribes at BeginPlay when its class requests trigger events and unsubscribes at destruction. Only a matching key forwards the overlap to the mission and its current module.

## Blackboard decisions

Run `bash tools/stock-answers.sh Blackboard` to compare the six key types that the cooked creature boards use. To regenerate the questions, use the same environment and executable as for node names, replacing `ark-server-list/content.tsv` with `--keys`. Compare the resulting sheet to `stock-answers/answers/tree-keys.tsv`.

The questioner constructs each key, a data asset with an array of entries, a component and a decorator in the emulator. ARK's InitializeBlackboard allocates and initializes the board. Each input goes to both the key's own operation and the decorator looking up the key by ID. Object inputs distinguish an empty reference from a registered object. The vector cases change one more coordinate at a time to the value returned by ARK's initializer. The numeric cases include values below, at and above thresholds and the operation outside the six arithmetic comparisons.

The sheet keeps the key's words as hexadecimal bits, its operation and comparison operands, and each boolean result. The coverage lines show the blocks reached. These comparisons exercise the decision on a selected key. They leave changes to observed keys, execution requests and the order of tree steps open.

## Native timers

Run `bash tools/stock-answers.sh UBTTask_Wait` and `bash tools/stock-answers.sh UBTService::TickNode`. Regenerate the sheet from the private tree input table using the same environment as for node names.

```sh
blood run ark-server-list -- tree-timers /var/tmp/tree-inputs.tsv "$ARK_CONTENT" /var/tmp/tree-timers.tsv
PYTHONHOME="$home" PYTHONPATH="$PWD/stock-answers:/var/tmp/stock-answers/venv/lib/python3.12/site-packages" \
    /var/tmp/tree-questions "$home/lib/libpython3.12.so" --ticks /var/tmp/tree-timers.tsv > /var/tmp/tree-ticks.tsv
cmp /var/tmp/tree-ticks.tsv stock-answers/answers/tree-ticks.tsv
```

The list opens each asset once. The questioner collects each distinct wait time and each service interval and deviation pair, including class defaults and placement overrides. The emulator constructs a controller in the world and attaches a tree component. ARK supplies the memory sizes. The questioner follows Wait from ExecuteTask until OnTaskFinished, checking that FindTemplateNode resolves the task first. At step 1024 a wait still running gets exactly its remaining time. Some cooked waits are so long that a frame does not change their float.

Each wait row names the duration index and step. The input is the previous timer and frame delta. The output is the two 16-bit halves of the new timer and the task result. A service row names the interval pair and draw index. ARK consumes the given draw and writes the next interval into the auxiliary memory before the node. Comparing the two halves detects even a one-bit difference. The sheet tests native scheduling, leaving each service's own actions and the controller's choice of branch for separate comparisons.

## Aggro updates

Run `bash tools/stock-answers.sh UpdateAggro`. To regenerate, use the same environment and executable as for node names and both local tables from the tree loader and timer checks.

```sh
PYTHONHOME="$home" PYTHONPATH="$PWD/stock-answers:/var/tmp/stock-answers/venv/lib/python3.12/site-packages" \
    /var/tmp/tree-questions "$home/lib/libpython3.12.so" --aggro /var/tmp/tree-inputs.tsv /var/tmp/tree-timers.tsv > /var/tmp/tree-aggro.tsv
cmp /var/tmp/tree-aggro.tsv stock-answers/answers/tree-aggro.tsv
```

The caller constructs each controller in the emulator, reads its aggro settings and joins them to the service interval and deviation on each placement. Each distinct combination runs through both the controller and the tree service. Five registered attackers carry positive, negative and zero factors. The cases test the grace boundary, removal of all entries, stable order, the time when the list last held an entry and the next interval from the supplied draw. The caller checks that ARK updates the list before scheduling the service. The output uses the original attacker indices and both 16-bit halves of each factor and timer.

This covers the controller with an attached tree component. It leaves the missing-component branch, target selection, lists beyond the server’s six slots and whole-tree execution open.

## Component stack and child order

Use the private tree inputs and the same emulator environment as for node names. Keep both tables on the box.

```sh
blood run ark-server-list -- tree-links /var/tmp/tree-inputs.tsv "$ARK_CONTENT" /var/tmp/tree-links.tsv
PYTHONHOME="$home" PYTHONPATH="$PWD/stock-answers:/var/tmp/stock-answers/venv/lib/python3.12/site-packages" \
    /var/tmp/tree-questions "$home/lib/libpython3.12.so" --component /var/tmp/tree-inputs.tsv /var/tmp/tree-links.tsv > /var/tmp/tree-frames.tsv
blood run stock-answers -- tree-inputs /var/tmp/tree-inputs.tsv /var/tmp/tree-frames.tsv
```

The questioner constructs each controller and its tree component. It checks child slots with ARK’s GetChildIndex and instance ownership with FindInstanceContainingNode. The server compares its loaded parents, child slots, service and decorator order and nested frames against that walk. Recursive references are reported at the first repeated ancestor. This checks structure only and gives no execution credit.

## Native call evidence

Regenerate `ark-server-list/call-parts.tsv` with `/var/tmp/stock-answers/venv/bin/python stock-answers/call_parts.py` after rebuilding the server list or changing the native questioner's selection of call bodies. This uses the server symbols and the same function selection as the questions. Each open call names its implementation, any separate validation function and, for an outgoing call, the sender when it has a separate symbol.

The match requires a complete native effect for every named part, including the ordered calls and writes. A body with no question, a difference, a missing answer or incomplete branch coverage keeps the call open. A gameplay comparison for one output of the same method cannot take the place of a full native effect. Without a row in the table the call remains unproven.

### Outgoing events

The reader follows the executable's virtual copy for by-value struct arguments. It resolves the struct, its parent, declared fields and native operations through the registration table. A field copy can visit inherited properties individually, leaving padding alone. A void event passes its registered return sentinel relative to the argument block. The call trace labels that slot `@no result;` even when the event has arguments.

The server runs a generated sender once when it has one. This includes the decision to run the local implementation. The channel supplies the server and remote roles before the client swaps them. The world, clock, connection and inventory owner are inputs for that dispatch only. When the call goes to a peer, the reader follows the virtual `CallRemoteFunction` body before local invocation. Its owner and world lookups are part of the ordered comparison. The existing network sender builds and queues the bunch once. Where the reader has only an implementation, the server can run that body but the sender comparison remains open.

Run `blood test native_functions_tests.blood` in the server package. The tests cover a multicast rank update, the same update after the creature is marked for removal, and a controller call whose write belongs to the connected client. The action comparison checks calls in order, including any stack check in the executable between returning from a native event and destroying its frame. Neither check establishes delivery to a client.

### Settings in methods with side effects

The server's class loader can also run a method that changes fields, calls other functions or needs state from an actor. Regenerate these methods with the same pure-Blood `native-lifter translate` command as the [native calls](stock-answers.md#reading-those-functions-as-blood). It scans the whole settings list for direct loads and checks the translated fields against their receiver layouts. The generated table gives the required class, argument count and typed settings for each method. These methods are separate from the RPC and timer lookup.

`ClassSettings.method_effect` takes a method name and a native frame containing its arguments and actor state. The loaded class supplies the listed settings. Supplying one again through the frame, passing the wrong number of arguments, or using an unrelated class fails the call. The result contains the return value, changed fields and calls in execution order. Run `blood test class_effects_tests.blood` in the server package to check the class bindings. This path binds scalars, names, assets, class references and array lengths. A length alone suffices only for a method that never accesses array storage, capacity or elements. A Blueprint import names a package and a generated class separately. The loader preserves the package path for file access and compares the exported class name without regard to ASCII case. It rejects an unrelated export even if the package is known. The referenced Blueprint’s own parents determine native class tests. A generated binding does not count as a proven setting.

For an inline struct the reader checks ARK’s property registration against the declaring class in the symbols. Each direct member read must have the same offset and width. A write into the struct, an unresolved read or a fixed array keeps the struct in actor state. Blood loads bound members by name, using the stored order for binary vectors and rotations. An older frame can contain the entire struct. The server discards that copy and supplies each bound member from class settings.

A weapon’s initial clip, reload settings and generated methods read the same inherited weapon data. The profile also reads the damage, range and aim limits for instant shots from the reflected settings. Constructor defaults apply to omitted members. An explicit zero written by a Blueprint still wins.

For a native class with no sparse constructor row, the loader follows the parent named by the program and can use the reflected defaults already declared for the class. The method binding resolves a cooked enum label through the enum declared for that field. An unknown label has no answer. Populated arrays preserve their capacity and storage as well as their contents. A transaction array keeps its extra level under `Items`, and each nested list has its own index.

When a method uses the receiver’s virtual table, interface or event map, the reader also translates it on the native subclasses listed for its settings. It verifies that the declaring type is a base at offset zero, then follows the same entry point with the subclass’s own layout. The class loader selects that body by the actual native class. Event lookup checks the class’s own map, then its interfaces in registration order, before proceeding to its parent. The reader takes the separate result addresses for class and interface lookups from the executable. An override can read extra settings. Their loaded values must agree with any duplicate actor state in the base frame. If a listed specialization cannot be read, it stays unanswered. This comparison does not establish the behavior of a Blueprint override.

For calls with several symbols at one address, the reader examines the first instruction block for a full-width read of a pointer argument. It can omit that argument only if every path discards it. A constant function reached through a null receiver uses the shared symbol name. A whole body that only saves incoming registers to their own stack slots and returns also keeps its shared name, with no consumed arguments. Calls and their arguments are part of the result, so different calls remain a difference even when both methods return the same number.

Blood computes math library calls itself. When a frame includes math annotations, the server checks the function names, operands and order against its own calls. It never takes the recorded numeric results as input.

## Runtime evidence

The matcher asks Blood for the declarations reachable from the dedicated server entry point. It runs `blood lint --dead --entry blood_ark_server.main --json blood-ark-server blood-ark-bpvm blood-ark-core` from the checkout. The first run can take a minute. The compiler reuses the report while the source stays unchanged. A failed or incomplete report stops the count.

The matcher removes both unused and test-only declarations, including their documentation, before reading event tags, references to cooked properties, call names and replication writers. It also ignores inline tests and test files. A rule reader called only from its tests therefore supplies no evidence. This checks reachability. The native and script comparisons still decide whether the behavior matches.

The pull request hygiene check audits the implementation arms in every `thunks_ark_ext*.blood` file. It lists existing names with empty or constant results for review and rejects new ones, including new alternatives grouped under an old result. A block that writes state before returning nothing needs an effect comparison. The syntax check alone cannot prove the write correct.
