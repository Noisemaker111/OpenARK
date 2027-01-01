# Scripts, proven in bulk

Use the [original implementation](translation.md) for each layer. BPVM executes the cooked script. When a script reaches a missing native function, locate its generated implementation and repair the binding or translator for the family. Never recreate the script as per-class Blood code.

`bash tools/script-answers.sh` runs every script of ARK's list (`ark-server-list/scripts.tsv`) twice: in ARK's own
interpreter, inside the emulator of [stock-answers](stock-answers.md), and in ours (`blood-ark-bpvm`). Both start from the
same object in the same state with the same inputs and the same dice. Nobody names a script to it: it walks the list.

File discovery sends up to 64 packages at a time to the compiled Blood Blueprint reader. It returns the libraries,
classes and enum packages referenced by the script alongside the original interpreter rows. The next pass uses those
same rows, keyed by the package name, file identity and reader source (`loader.blood`, `opcodes.blood`, `main.blood`,
`package.blood`, and `blood --version`). A failed or incomplete batch stops discovery before any of its rows are saved.
The ordinary command builds this reader automatically with `--dev` (unless the caller sets `BPVM`), starts the full
interpreter build in parallel with `prime` and `ask` (using `--dev` for targeted class filters and `--release` for full
runs, `"moving bodies"`, and batch modes), and combines all non-empty shards into one `script-answers` invocation so
world tables load once. `--plan`, `--part`, and `--shelve` skip building the interpreter, and `*_tests.blood` edits do
not invalidate it. Workspace `blood pkg fetch` runs only when a build fails.

## Which scripts the client starts

Put `/// @runs Class::Event` on the shipped client code that dispatches the event. This covers event
implementations in derived classes. Use `except Class` for an excluded branch or `/Game/Package::Function`
for a dispatch specific to one package. A class hook for generated events can name the particular
kind it dispatches, such as `UUserWidget::BndEvt__*_OnButtonClickedEvent__DelegateSignature`.
A mesh dispatch uses `AnimBlueprintGeneratedClass` on the receiving class. Only the fields read from a cooked
mesh can supply the animation class, and the method belongs to its implementing package after inheritance.
A graph input handler also needs the client's `EvaluateGraphExposedInputs` dispatch and a row in
`ark-client-list/script-graph-inputs.tsv` linking that attached graph, its reachable node property and
the implementing package and method. A handler on a graph with no attached mesh stays open.
There is no general wildcard. The client scans its own sources. Server hooks, test code,
interpreter comparisons and gameplay logs cannot start a chain for it.

Run `blood run ark-client-list -- script-targets <Content>...` with the same cooked roots as the lists to rebuild
`ark-server-list/script-targets.tsv` for both games. Each row gives the caller, target and how the receiver was
resolved. A final call names a function export or import. Virtual calls use self, a typed property, a cast,
a typed return or a class default object. Overrides and interface implementations follow the cooked class
tables. The extractor follows the entry offset of each event in a shared graph. An unresolved receiver supplies
no edge. The inventory deliberately includes more candidates than the scorer can prove.

Each side follows the calls only through its own list. The client also needs an exact interpreter result for
that package and function. A client-specific result replaces the shared one even if the two disagree.
The optional VM entry trace is a debugging aid and plays no part in scoring.

## What is asked

`stock-answers/script_questions.py` reads a script's bytecode (`script_code.py`), makes an object of its class as ARK's own
constructor and the class's cooked values leave it, and varies the parameters and the variables the script reads: by their
type, by the numbers and names the script itself mentions, and with objects of the classes it casts to. A run is kept when it
reaches a statement no run before it did. An event's code sits in its class's event graph, so what counts is what can be
reached there from that event, also what goes on after a delay.

Some branches no input opens: the made-up world has no tamed dinosaur to find, no trace that hits. Those are opened by an
answer given to both interpreters. First every call or cast that found nobody leaves an object instead (what ARK really gave
is compared before that); then the branch itself goes the other way the first time it is reached. What follows is compared
as always, so this proves the code behind the branch, not the native function whose answer was replaced: that one is
compared as it came, and is an entry of its own.

A level's script is asked in its map's file, with the actors standing in it that the script speaks of. An actor a script spawns
is made and put in its place; what its own scripts do as it starts is asked as theirs.

Two parts of our side come from ARK's own code, never from hand: `blood-ark-bpvm/plain_natives.blood` (engine functions
that only read or set a field) and `blood-ark-bpvm/struct_starts.blood` (what each struct's own constructor leaves in it).

Written down for each run: every statement in order, what each left in the variable it sets, what every call was handed, and
what came back.

## What is compared

`script_answers.blood` puts our interpreter in the same state and compares step by step, to the last bit. A script is

- `exact`: every statement that can be reached was, every value could be read, and nothing differed;
- `partly`: nothing differed, but some statement was not reached or some value of ARK's could not be read;
- `differs`: with the first difference, and the native function at it;
- `missing`: it calls a native function ours has not;
- `unasked`: ARK's own code stopped in the emulator, with the native function it was in and what that needed.

A native function counts here by what it gives a script and leaves in its variables. What else it does to the world is judged
as an entry of its own (`stock-answers`).

The first line gives the count. The rest lists what holds the most scripts back, largest first. A name selects classes
with that name in their path. `--ours` replays the saved questions after checking the packages they reference.
It fetches missing packages into the managed cache. With `ARK_CONTENT` set, it leaves that content directory alone
and reports missing packages before writing any verdicts. Per-class stock Unicorn traces are
automatically cached under `/var/tmp/stock-answers/script-stock-cache/` keyed by the Python asker sources, Blueprint reader source,
target and cooked dependency file metadata, and `ShooterGameServer.exe` identity, so repeat runs only re-run our Blood BPVM half
(pass `--refresh-stock` or set `STOCK_ANSWERS_REFRESH=1` to force re-emulation).

## Moving bodies

The blueprints of moving bodies (612 animation blueprints) run in the player's own game too, so they are asked by what each one carries
and not by the server's list: every event, and the small scripts that say what a node of its graph is given. Branches only a player's
game takes count as well. The animation object sits on a body and the body on somebody, of the first class its scripts take its owner
for, and `GIsUpdatingFastPathAnimations` is up, as ARK has it while a body moves on. `bash tools/script-answers.sh "moving bodies"` runs
them alone, in a minute.

An animation such a blueprint speaks of is loaded with one value, how long it lasts: on ARK's side from the cooked file, on ours from the
same file by our own reader. A script that reads anything else of it is not asked, and says so.

Beside the verdict of each script stands one line for each such blueprint: how many scripts it has, whose it inherits, and which of its
nodes bend bones to what is around it. The client's list (`ark-client-list/content.blood`) counts a blueprint's scripts as proven when
its own and its parents' are all exact, and asks for ground and wheels only where a node meets them.

## Where the result goes

`.github/workflows/scripts.yml` runs when a merge changes any of its input paths since the last completed run
(a failed attempt counts too, so an unrelated commit does not repeat the identical build), on its nightly schedule,
and when dispatched or retried by hand. It keeps the verdicts on the branch `script-verdicts` (`verdicts.tsv` for
server scripts and moving bodies, and `client-verdicts.tsv` for client-only scripts from `ark-client-list/scripts.tsv`). `stock-answers/kept_answers.py`
caches ARK's half of every script in sixteen shelves keyed by the hashes of the script's class chain, server binary,
and Workshop mod versions and the asker, so ARK's own interpreter is asked again only for scripts that are new or
changed, or for all scripts when the asker changed. Publishing is atomic: `keep` only runs when every `ask` part
succeeds (or none were needed), and `kept_answers.py` requires fresh verdicts for every requested script or package,
failing without publishing when any are missing. Our interpreter runs over all scripts when the interpreter, core,
CLI, workspace, compiler or dependency pins changed since the last run, over only the packages re-asked otherwise,
and over all of them once a night. `ark-server-list` and `ark-client-list` mark scripts exact by them: by package and name,
and only when present (something of ours starts it and it lacks no native function). `server-list.yml` requires the fetched `script-verdicts` evidence and its `score.json` commit, stages exactly those files for the matcher, records that commit as `scriptCommit` in both list `score.json` files, and fails without publishing if the evidence is missing, invalid or empty.

A script's work is bounded deterministically, and a run is followed for 3,000 steps. One that was not asked with every input by then says so as its own reason, and every class that takes over 30 seconds is named as it ends.

## Client actor dispatch

The gameplay window and the local world use the same Blueprint host for the lifetime of a connection.
A replicated actor's opening bunch supplies its mounted package, position, rotation and velocity.
The client loads the class and its parents, function libraries and script types. It runs construction and component
initialization, applies decoded actor fields, then begins play. An actor coming back from dormancy keeps its
object. A closed channel that ends the actor sends destruction and end play. The frame drives enabled ticks,
timers and latent continuations with the client flags.

Incoming actor calls use each cooked class's network fields. In each class the properties and
new calls share a case-insensitive ordering after the parent class. A method override retains
its slot. The client decodes the full block before delivering any calls. It skips server requests
and leaves unsupported slots in place. Calls referencing objects the connection cannot resolve
appear in the local world's gaps. The local player controller also delivers simple and parameterized
Blueprint commands to their named actors, with the controller as the sender.

`blood run blood-ark-client -- script-calls <packages> <Content>...` emits the implementing package,
field number, field count and script name for each decodable actor method. It reports missing types
separately. The command reads the same layouts as the actor channel. It never plays the scripts.

The world clock advances once before the actors tick. Characters with an enabled non-dedicated timer
set the next deadline before calling their script. A buff passes the elapsed time to its client script
and then schedules its next tick, using the remote interval when another player controls the wearer.
The wearer receives the buff before its setup event. A client deactivation message removes it.
Replicated riders trigger the creature and its active buffs after all fields in the bunch are written.
If a rider or wearer arrives later, the latest unresolved reference waits for that actor's own channel.
Both timers wait until the deadline has passed and work on classes with no ordinary tick script.
`blood run blood-ark-client -- script-actor-events <packages> <Content>...` reads the enable flags and prints
each enabled class, flag and fully qualified handler. A timer enabled only during play can run but has
no evidence from the class defaults.

When the server sends a movement mode, the client unpacks its custom byte and asks the character
and active buffs whether to accept the change. A change of just the custom byte also counts.
The character, its delegate and enabled buff handlers see the previous mode after the update is in place.
This handles replicated mode changes. Local physics and special swimming restrictions remain separate.

Replicated sleep and death flags take effect after the whole update. Sleep broadcasts on the
character before its sleep or wake script. Only the server tells buffs about sleep. Death detaches
the controller, stops the character's montages and tells its script once, even when the first update
already describes a dead character. A separate generic, point or radial death message supplies the
base damage event, attacking pawn and damage causer. The client records unresolved references as
gaps. It never infers the blow from the death flag.

Projectile explosion messages give the hit to an override when present. The native path checks the
target's team and targetability, then sends the hit to the explosion listener. A destruction message
alone does not cause an explosion. These paths run the scripts and update movement and lifetime.
They leave damage to the server. Ragdoll simulation and drawing the effects are separate.

The controlled character gets the configured Jump press and release on the same input component as its
script actions and axes. A higher component can consume the key. A menu or change of mount cancels the
pending release. The shared jump handler checks the mount first, then its flight setting, character
and buff switches. This dispatches the script events. It does not implement flight or water-jump prediction.

Fire and Targeting use the controller's mapped keys. Each release goes only to the pawn that saw
the press. A mounted primary attack goes through the same buff and creature handlers as the server.
The secondary button selects the third attack when the second requires walking and the mount is
not walking. The creature can consume the request or change its index. Attack and charge requests
use the mount's open channel and the field count of its cooked class. Rider permission and damage
remain server decisions. Holding the button does not yet predict repeated attacks or update aim.

Before sending a mount, dismount, tribe invitation or acceptance, door or container toggle, or demolition,
the client asks the target and its active buffs for their script entries. The controller and target
are the objects of this connection. An actor entry with the selected index can disable the request
or handle it locally. An entry for a component cannot replace one for an actor. The ordered channel
queue delivers ClientDoMultiUse replies to the named actor, including when the controller has no
animation graph. Both paths require the actor's Blueprint use flag. BPTryMultiUse stays on the server.
The Use key also asks the nearest visible, enabled scripted actor in the window’s forward cone within
4.5 metres. A class can supply its menu even when it has no piece in the building palette. The tap
can take a single immediate client-only choice. It cannot guess among entries or select a server
action. Mod Studio’s local world accepts `choices` and `choose:<actor guid>=<use index>` for explicit
selection. The client checks the target and its current offer again before acting. It reports a sent
request separately from a local action. The cone uses actor origins, so it can differ from the
game’s collision trace. The full radial menu, timed activation and component replies remain open.

On a remote container, `NetSetContainerActive` updates the fuel class, colour and time before
the activation or deactivation script runs. A repeated state only updates those fields. An unknown
fuel class leaves the message unapplied and appears in `gaps`. Replicating the active bit alone
does not run either event. Structures receive colour and variant refreshes over the actor channel.
A replicated change runs its callback after the other fields in the update have been applied.
Inherited flags control each event. This covers the main structure, leaving attached cosmetic meshes,
fuel consumption, power simulation and rendering outside these callbacks.

Mod Studio's local world accepts `placement:<item>=<forward>,<right>`. It finds a single matching
item class in the survivor's inventory and checks the terrain at those offsets in Unreal units.
The item's inherited StructureToBuild names the piece to construct. The client asks its ordinary
or extended placement script, reports the reason it returned and removes the preview actor. This
doesn't spend the item or request a build. The window also consults the script when confirming
a piece in its building palette. A nonpositive reply leaves the preview in place.

Both checks start from an accepted ground position. The server still checks collisions, ownership
and range. The local command uses an unsnapped position. The window supplies its snap flag but
doesn't yet identify a parent actor or snap point to the script. Item skins that change the piece
and scripts that move the preview through output parameters remain open.

The local world's `gaps` command reports script faults and outgoing script calls with no encoder.
A call aimed at the server cannot run the server body in the client. A network actor opening does not
start level scripts, and an unloaded class cannot dispatch an event.

### Evidence for enabled actor events

The client list joins `script-actor-events.tsv` to the shipped dispatch by package, native ancestry,
enable flag and implementing event. Each timer also needs the frame hook. An inherited handler counts
once, even when many classes enable it. A missing flag, interval alone, unrelated class or absent hook
supplies no start. A targeted use request requires a character, buff or recognized structure with the
matching client hook. A fourth column of `aimed` requires the independent actor menu lookup, a
non-character, non-buff actor, and the cooked flag on the class whose ancestry defines the handler.
A use reply requires both the controller receiver and the actor dispatch. Neither path
starts the server selection handler.

Placement bindings name the proposed structure, `StructureToBuild`, the package-qualified handler
and the held item. To rebuild them, `script-actor-events` accepts lines beginning with `item` and
a tab followed by the cooked item package. The item must name that structure through its cooked
defaults. The structure's `bUseBPIsAllowedToBuildEx` flag chooses which event to resolve up its parents.
The list requires a reachable item and structure in the cooked inventory, the defining event on that
native ancestry and the client placement hook. A child with no scripts of its own can reach its parent's
handler. Multiple items leading to the same handler count once.

Jump bindings require a default control the window can send and the pawn input dispatch. The generator
checks riding permission on dinosaurs and omits the inner press when the rider toggles flight.
A movement or jump listener on a buff requires both the wearer connection and its event flag.
Calls from a started handler follow the same typed graph as other scripts.

## HUD and inventory script objects

The connection opens the player HUD and inventory script objects only when the window mounts those
screens. It follows each nested widget's imported class and matches its scope in the live document.
Each instance gets the local controller, its own named controls and references to its children.
Children construct before their parents. A click reaches the named component's bound handler on
release inside the same button. Closing a screen releases its instances and their timers.

`blood run blood-ark-client -- script-widgets <Content>...` lists the scopes and implementing
constructors for the HUD, inventory and mounted panels. It reads cooked packages without opening
a window. It does not claim that all other menus open or that every visual property has been applied.

## Replicated properties

A cooked class extends its native wire layout in parent-first order. Each property can name a function
in `RepNotifyFunc`. After the update has written all its fields, the client calls each changed property's
listener once, with the previous value available as its argument. The client stops reading new handles
where it cannot establish a property's width. The local world's `gaps` command names that field.

`blood run blood-ark-client -- script-fields <packages> <Content>...` prints the package, property
and callback from the same decoder. Give it one mounted package per line. It executes no script.

Replicated creature passenger seats (`PassengerPerSeat`), carried characters (`CarriedCharacter`),
flight toggles (`bIsFlying`), and baby-to-adult age transitions (`BabyAge`, `bIsBaby`) dispatch their
matching creature notifications (`BPNotifyAddPassenger`, `BPNotifyClearPassenger`,
`BPDidClearCarriedCharacter`, `BPOnSetFlight`, `BPBecomeAdult`, `BPBecomeBaby`) after all fields
in the update are written. Active `ADayCycleManager` actors adjust ambient temperature via
`BPAdjustTemperature`, remote `AMissionType` actors deliver `MultiMissionPhaseStarted` to
`OnMissionPhaseStarted`, and `ALevelScriptActor` runs its level lifecycle on map open and close.
Actors with cooked `ComponentDelegateBinding` overlap delegates track world bounds on spawn,
replicated movement, and removal to dispatch `OnComponentBeginOverlap` and `OnComponentEndOverlap`.
Mounted UMG screens bind `OnClicked`, `OnValueChanged`, `OnSelectionChanged`, and
`OnCheckStateChanged` from `ComponentDelegateBinding`, tick via `UUserWidget::Tick`, notify
`UPrimalUI::RemovedFromViewport` on close, and inventory tiles query
`UPrimalItem::BPGetCustomInventoryWidgetText` and `BPGetCustomInventoryWidgetTextColor`.
Structure snap checks validate `IsValidSnapPointFrom` and `IsValidSnapPointTo`, failed builds
query `BPOverrideCantBuildReasonString`, movement axes consult `APrimalBuff::BPCheckPreventInput`,
`APrimalDinoCharacter::BP_InterceptMoveForward`, and `BP_InterceptMoveRight`, jumps notify
`ACharacter::OnJumped`, ridden Use presses consult `BPHandleUseButtonPress`, renamed containers
notify `OnContainerRenamed`, carried grabs notify `BPDidSetCarriedCharacter`, actor overlaps
notify `ReceiveActorBeginOverlap` and `ReceiveActorEndOverlap`, and per-frame pawn sync evaluates
`AllowPostProcessEffect`, `GetBuffPostprocessIntensity`, `DrawBuffFloatingHUD`, `GetBuffDescription`,
`BPGetGravityZScale`, `BP_GetCustomModifier_MaxSpeed`, `BP_GetCustomModifier_RotationRate`,
`BlueprintOverrideWantsToRun`, `BPDrawToRiderHUD`, `BPGetHealthBarColor`,
`BPDinoTooltipCustomTamingProgressBar`, `BPOnSetMountedDino`, and `BPOnClearMountedDino`.
Weapon fire, secondary action, and unequip drive `BPWeaponCanFire`, `BPTryFireWeapon`,
`StartSecondaryActionEvent`, `StartUnequipEvent`, and `BPAddedAttachmentsForItem`; seating
releases dispatch `BPReleasedPlayer`; blocking hits and Matinee/companion updates dispatch
`ReceiveHit`, `OnComponentHit`, `RecieveMatineeUpdated`, `OnMatineeUpdated`,
`Tick_UpdateCompanionTransform`, and `OnLaunched`; editable text boxes bind `OnTextChanged` and
`OnTextCommitted`; mounted screens forward `OnKeyDown` and HUD visibility toggles to
`BPNotifyToggleHUD`; cryo multicasts deliver `Multi_OnCryo` to `BP_OnCryo`; reload input triggers
`AShooterWeapon::BP_OnReloadNotify`; active buffs and pawns evaluate `BPPreventflight`,
`BPOnInputEvent`, `BPGetDebugInfoString`, `BP_OverrideCharacterSwimmingVelocity`,
`BPGetHUDOverrideBuffProgressBarPercent`, `BPGetCrosshairAlpha`, and `AllowGrappling`; and items
handle `BPInitIconMaterial`, `BPClientHandleItemNetExecCommand`, `BPSupportUseOntoItem`,
`ApplyingSkinOntoItem`, `RemovedSkinFromItem`, and `BPPreventRiding`.
Actors with cooked `TimelineTemplate` exports step their timelines each client frame to dispatch
`*__UpdateFunc`, `*__EventFunc`, and `*__FinishedFunc`, while persistent `ALevelScriptActor`
instances bind cooked `ActorDelegateBinding` PostProcessVolume enter/leave handlers and step
playing `AMatineeActor` tracks to dispatch `K2Node_MatineeController_*` callbacks.
Per-frame client HUD, movement, and mission updates also evaluate `HideBuffFromHUD`,
`PreventActorTargeting`, `PreventJump`, `BPModifyFOV`, `OnLanded`, `BPIsHidden`,
`BPNotifyLevelUp`, `GetSocketForMeleeTraceForHitBlockers`, `BPGetDebugInfoString`,
`CanJumpInternal`, `GetPerPlayerWorldIndicators`, `GetCurrentWorldIndicators`,
`BPGetMissionTimerText`, `OnMissionPhaseEnded`, `HandleMissionGetPerPlayerIndicators`,
`GetModuleRequirementsMessage`, `BPFormatLeaderboardRow`, `BPFiredWeapon`,
`BPAccessedInventory`, `BPUsedOntoItem`, `BPGetAddForwardVelocityOnJump`,
`BPDinoARKDownloadedEnd`, `BP_InterceptTurnInput`, `HasSelfBuried`, `OnGameStateReady`,
`GetAllMissionTriggerKeys`, `GetHUDProgressBarPercent`, `BPBPGetCameraShakeScalar`,
`BP_OverrideMoveForwardInput`, `CanBeViewed`, `GetPointCustomData`,
`BP_OverrideCharacterFlyingVelocity`, `BPShouldLimitRightDirection`,
`BPModifyRightDirectionInput`, `BPDinoTooltipCustomTorpidityProgressBar`,
`BPLocalUnpossessed`, `BP_OnBasedPawnRemovedNotify`, `PreventsTargeting`,
`GetDinoLevelUpAnimation`, `BPAttachedRootComponent`, `BPGetCustomIconMaterialParent`,
`SelectedCustomContextMenuItem`, `IsRainingAtLocation`, `ShooterCharacterPossessed`,
`SetFadingStaticMesh`, `BP_OverrideCharacterWalkingVelocity`,
`GetOverrideWaterJumpVelocity`, `BP_OverrideMoveRightInput`, `GetBuffType`,
`InterceptInstigatorPlayerEmoteAnim`, `BPOnPreventedFiringDisabledWeapon`,
`NotifyBumpedPawn`, `NotifyBumpedByPawn`, `BP_OnRiderChangeWeapons`,
`BPNotifyBabyAgeIncrement`, `BPNotifyCarriedDinoBabyAgeIncrement`,
`BP_OnBasedPawnAddedNotify`, `BP_OnZoomIn`, `BP_OnZoomOut`, `BP_OnUncryo`,
`BP_OnStartCarried`, `ModifyHudMultiUseLoc`, `BPAllowMovementSound`,
`BPCameraBaseOrientation`, `BPNotifyPowerChanged`, and `BPUpdateItemVisuals`,
and the client input stack delivers
`InputKeyDelegateBinding` and active `APrimalBuff` input delegates.

## Client animation events

When a replicated actor opens, its skeletal meshes read the animation class and rate from the nearest
component definition in the cooked parent chain. Each mesh gets its own animation instance. Initialization
runs once, updates follow the client frame, and closing the actor releases all its instances. The client
keeps the marks and meshes that the dedicated server skips.

The client reads play, stop and creature attack requests on the actor channel. A montage comes from
the network object reference or the creature's own attack list. The same interpreter host that handles
server montages advances the play, applies its weights and sends the marks it passes to the actor,
animation instance or notify object. Missing animation files appear in the local world's gaps.

`blood run blood-ark-client -- script-meshes <packages> <Content>...` reads the component bindings without
starting an actor. Each row names the actor package, component, animation package and method with its
defining package. Initialization, frame updates and named primary-mesh montage listeners use four columns.
For a character's montage checks and custom notify events, a fifth column names the enabling flag
on the class default object. The actor must receive the play request, the primary mesh must have a
loaded animation class and a nonzero rate, and the handler must resolve on that actor. A survivor's
custom state marks go to equipped items, so they are absent from its character rows.

The animation graph keeps its own state per mesh. After BlueprintUpdateAnimation and before montage
notifies, a visited node runs the handler in its cooked EvaluateGraphExposedInputs.BoundFunction.
The handler writes the instance's node property. Its values select children and transitions during that
same update. A cached pose updates once and the transition search stops on the first usable exit.

`blood run blood-ark-client -- script-graph-inputs ark-client-list/script-meshes.tsv <Content>...`
follows links from each attached graph's root through the possible states and pose choices. Each row
names the graph, the node property and the handler's implementing package and method. The script
update uses the graph links and state machines. The renderer's sequence sampling, visible pose and
notifies from those sampled sequences are separate.

## Client input

The window passes key changes and axes to the connection's Blueprint host. The controller's input
stack contains its controlled pawn (including a mount), the controller, and actors that enabled input
for that controller. A higher component can consume a key. Opening chat, inventory or pause suppresses
gameplay input until the held controls have been released.

The client reads `DynamicBindingObjects` from the class and its parents, including the press or release,
callback, consumption and parent override. It reads action and axis mappings from the installed
`ShooterGame/Config/DefaultInput.ini` and the player's saved input settings. Modified chords,
gamepad controls and keys that the window cannot distinguish individually remain open.
`blood run blood-ark-client -- script-inputs <packages> <Content>...` lists the default mappings
for the supported bindings without starting scripts or reading the player's settings.
