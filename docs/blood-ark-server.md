# What the Blood server does

One sentence a line, so that two changes rarely meet. What is still missing, ranked: [the gap list](blood-ark-server-gaps.md).

## What a client is shown

A client is shown every creature and structure in a box reaching 22,000 units from its survivor on each axis, less for a class that cooks `NetworkAndStasisRangeMultiplier`, as the real server does.
Structures come from the world save by class: one the built-in table does not hold, such as a mod's piece or an artifact crate, is loaded from its cooked Blueprint, and an object the save lists twice under one name is spawned once.
A mod container's own start-up script is run once per class (`station_scripts.blood`), so an S+ station has the slot count and crafting speed the owner's `[StructuresPlus]` settings give it, and clients are told what the Blueprint adds.
Mod classes go by the package name in `mod.info`, not the workshop folder.
Survivors whose player is away lie asleep where they were left, in their own body class (`sleeping_survivors.blood`) and the pose the save holds, with their tribe's name (`sleeper_bodies.blood`), and the actors a mod keeps in the world are there too: the ones its game data names and those its own start-up script spawns (`mod_actors.blood`).
A buff that script puts on each survivor who spawns, such as S+'s, is worked out by running the script and given to every player.
A player who comes back stands up from where they slept as the real server does it: the ground under the sleeping body, then the walking code's own gap above it.

## Storage

The Blood server's stock structure replication reports occupied stacks separately from slot capacity.
It reads `MaxInventoryItems` from each structure's cooked inventory template and its Blueprint parents.
The headless server tests use read-only cooked assets via `ARK_DIR`.

## Fuel, cooking and smelting

Fuel containers read fuel priorities, burn times, byproducts, and default blueprints from cooked structure and inventory classes.
The same processor cooks supported Campfire and Cooking Pot recipes, smelts supported Refining Forge recipes, updates open stock inventories, and checkpoints active fuel and recipe timers.
Cooking Pot recipes can match filled water-container subclasses and exchange them for their cooked empty counterparts.
Recipes that depend on unported ingredients, connected pipes, or Blueprint hooks still need support.

## Fast travel and weather

A survivor can fast travel between two of the tribe's beds; what they carry stays behind in an item cache.
On The Island, rain, heat waves and cold fronts run from the cooked level script and matinees.
Rain waters crop plots under open sky, greenhouse walls and roofs speed their growth, and eggs indoors keep warmer.
Stock clients are told when it rains (checked with the headless stock-protocol client, not yet with `ShooterGame.exe`).

## Food, stacks and taming

Food spoils on cooked timers (`SpoilingTime`, `SpoilingItem`) with each inventory's cooked multipliers and the owner's `GlobalSpoilingTimeMultiplier` from `Game.ini`; the Preserving Bin lights itself on sparkpowder and keeps food ten times longer.
Survivors can split and merge stacks, timers travel with a transferred stack and persist in `.ark`, and loading a save resumes its world clock.
A save keeps every survivor's and creature's current status and levels, and those win over the older ones the real server left in the same file.
Spoil deadlines travel with cluster uploads, so food keeps spoiling while uploaded.
A cluster download the server refuses (an archive it cannot read or check, a dino species it cannot load) stays uploaded for later.
Knocked-out dinos tame by the cooked rules of their own Blueprint chain (food table, affinity and level scaling, effectiveness, torpor recovery, hunger while asleep); waking wild loses the tame.
Hungry tames eat from their tribe's or an ally's Feeding Trough within about 30 m, before their own inventory when both hold the same food.
Not yet: encumbrance does not slow movement.

## Melee and walking

Survivor melee checks the forward view ray, then a swept sphere, against cooked dino capsules and the loaded world collision.
Walking wild and tamed dinos use cooked capsule dimensions and movement settings to resolve obstacles in the loaded static collision BVH. The headless tests check the melee geometry and sweep real cooked rock collision.

## Creatures, orders and tribes

Each dino's sight, wander, follow and herd-alert distances, reach, speed, flee-or-fight choice and hunted teams come from its own cooked Blueprint, AI controller and the game's named teams.
Survivors' whistles (follow, stay, move, attack, stance, follow distance, land) order their own tames on foot or from the saddle, neutral and aggressive tames come to defend a hurt tribe mate, using water fills you up (neither checked against the real game), and dino order groups narrow them to chosen classes and tames (saved in the survivor's profile, as are hotbar defaults).
Inventories take custom folders and a tame can be named.
A tribe can demolish its structures for half the cooked cost, and what rested on a piece comes down with it.
Selectors and sequences use the same child search on entry and after a child ends. The whole list checks both against ARK with `bash tools/stock-answers.sh UBTComposite`.
A Simple Parallel accepts a subtree only on its background branch. Each parallel keeps its own main task's wait timer while the background branch runs, even when another parallel starts inside it.
Each time limit reads its float key on entry and keeps the countdown for that branch. A service reset uses the next random draw during the script and preserves the time accumulated since the last tick. Native tasks and scripts draw from the same stream. A walker stops taking draws as soon as it finds a destination.
The controller's blackboard starts from its cooked key types, including inherited keys. Booleans, objects and locations use set checks. Integers, enums and floats use the comparison and threshold on the decorator. Clearing a key restores its initial value. An explicit notification wakes observers even when the value stays the same.
When an edge has a cooked decorator expression, search and abort checks use its ordered AND, OR, NOT and indexed tests. A decided group skips its remaining direct tests. With no expression the decorators are required in order up to the first refusal. An invalid expression or a missing decorator prevents loading that tree.
The script VM resolves each Blueprint node by package, including in subtrees. A placement keeps its own settings over the defaults of its class. The exported object name no longer overwrites the name that scripts look up.
Scripts can find a service before it first ticks. The active tree searches each composite's services in order before its children, ignoring case. An unnamed service uses its class name. Returning from a subtree restores the parent's services.
Tasks, decorators and services dispatch their Blueprint events through the server VM with the controller as owner. On search, a service with a search event receives it. Otherwise a ticking service runs with zero elapsed time before the branch checks its conditions. Leaving a service cancels its delays before deactivation. A class can pass its individual script and setting checks while a native node elsewhere still blocks its tree.
A RunBehavior task uses the tree assigned on the task first, then the property on its controller. An empty choice fails that task. Repeated placements keep their original package and export number, and recursive references are reported.
A task that finishes during a delay keeps its result until the component consumes it. An abort cancels old delays and message observers before calling the task. A Blueprint with an abort event can finish immediately or later with FinishAbort. The component keeps its subtree until all aborting tasks have finished, including parallel tasks. A message observer matches its controller, message name and optional request ID. Decorators receive the result in order, and aborted branches skip completion events.
For calm wild land creatures and following land tames, the server enters the controller’s cooked `BehaviourTree`. Its root services update aggro and choose targets. An aggro entry begins to decay after its grace period, by a quarter of the configured speed per service call. Finding a target writes the selected object key. An unsupported placement suspends the run and reports the tree, export number and class. Combat and flight still need tree dispatch, and the older movement code still handles flight, swimming, fighting and fleeing.
Tribe invites, accepts, member actions, the tribe log, rank groups, government settings, alliances and tribe wars use the stock protocol and are saved in the tribe file (what alliances, wars and government change in the world is not built yet; no stock client has used them), and a tamed dino can be saddled, ridden, swum and flown with its cooked numbers, SCUBA gear can be worn and its tank gives air, every cooked food, drink and medicine (Medical Brew, Narcotic, Stimulant and the rest) acts at its cooked rate, tames lay eggs and drop dung and eat from feeding troughs, swings cost stamina and wear tools until they break, the Chemistry Bench, Industrial Forge, Grill and Cooker work and more of The Island's building pieces place.
The bow, thrown spear, Simple Pistol and Longneck shoot with their cooked ammunition, wear, torpor and structure damage.

## Live cooked Blueprints

**Live cooked Blueprints** `[HEADLESS]` (no `[LIVE-REPLAY]` or stock-client check yet): the server runs `BPAdjustDamage` of every dino that has one, official or mod, with the damage type, who struck it and where (a Stegosaurus takes half from a rifle), and `BPGetFuelConsumptionMultiplier` for placed Tek Generators.
A Blueprint that fails to load or run is logged by class name and the hit lands unchanged.
RCON `BpAotStats` counts errors.
Not yet: Workshop structures (the server cannot place them) and every other Blueprint event.

## Survivor level-ups

**Survivor level-ups** `[HEADLESS]` add the amounts cooked in `PlayerCharacterStatusComponent_BP` and are refused when it cannot be read.
Not yet: `PerLevelStatsMultiplier_Player` settings and the crafting-speed stat.
