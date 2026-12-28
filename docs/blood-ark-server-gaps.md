# blood-ark-server gap list (2026-12-24)

Static scan of `ShooterGameServer.pdb` v361.7: every `Server*_Implementation` against the RPC names the
Blood server compares in its dispatch. **338 stock server RPCs, 200 dispatched, 138 not.**
"Dispatched" means the name is handled, not that the behaviour matches stock. 76 of the missing ones are
admin, spectator, voice, mission and Genesis ship calls, left out of the waves.

Rank is a judgement of how much each blocks normal play, not a measurement.

## Server-driven systems (no RPC; rank these first)

1. **Wild dino spawning** (`wild_spawner.blood`): on a `--map-dir` boot of TheIsland the cooked
   zone managers (860 of the map's 888, about 17,700 wild dinos wanted; the disabled and
   single-player-only ones stay off and water-only zones hold water creatures) fill from their spawn
   tables: at once while the world is under two minutes old, else one group per zone every 45 s, one zone looked at each tick. Wild dinos outside the
   24,000-unit waking box of every survivor are in stasis (no AI, hunger or physics). Spawned dinos save in the `.ark` and a restart counts them.
   Each dino rolls its level from the
   cooked weighted ranges and puts one point per level into a random stat its status component
   levels, which raises that stat by the cooked percentage (`level_stats.blood`); eggs, saves and
   cluster uploads carry all seven point counts.
   As it spawns, a creature may turn into another (`creature_swaps.blood`): the map's own table makes Alphas, the season's
   file and the game's table make holiday and Tek creatures, and `NPCReplacements` in `Game.ini` has the last word.
   A creature sends only the fields its class's settings allow (`class_sent_fields.blood`).
   A creature whose Blueprint sets itself up (`BPDinoPostBeginPlay`, a Gacha's) runs that script when a survivor first sees it
   and its `ReceiveTick` while awake (`creature_scripts.blood`), every eighth server tick with the time that went by. Its class
   also hears blows, its bites, kills, death, strolls, new targets, flight, growing up, its rider's ticks,
   its orders, its taming and the end of its charge, and says whether it must run, may rest and whom it calls on (`creature_events.blood`); a structure's class hears blows and its fall. Animation notifies do not run, so a Gacha never drops a crystal.
   The difficulty value is 1 unless a
   `--dynamic-config` file sets `OverrideOfficialDifficulty` (5 gives official levels up to 150) or
   `DifficultyOffset`.
   The world save folder's own `Config/LinuxServer/` (or `WindowsServer/`) `GameUserSettings.ini` and
   `Game.ini` are read at start for `ServerPVE` (off unless set, as stock), difficulty, day and night speed, stack size and
   the XP, taming, harvest, dino damage, player damage and spoiling (`GlobalSpoilingTimeMultiplier`)
   multipliers, and those of breeding, baby growth and hunger, and imprinting. Others may still be
   ignored: `blood run ark-server-list -- match --missing setting` names them.
   The clock runs at the level's own day matinee speed (`day_clock.blood`; The Island only, on other maps
   the time of day stands still), and the day and time load from and go into the world save.
   Missing: other maps, spawner level multipliers, spawn-point overrides, the extent test (a dino can appear inside a rock), thinning of overfull zones, and reuse of
   decomposed dinos' rows. All 113 classes in the Island's spawn tables load, the untameable ants,
   leeches and ammonites included; no stock client has seen those.
2. **Species coverage.** Any dino class in the save, a cluster download or `Summon` loads its stats,
   taming rules, behaviour, shape and spawn class from its cooked Blueprint (`dino_registry.blood`);
   a class with no cooked Blueprint stays in the save and is not shown.

Tame names and ownership, container names, activation and destruction time travel as properties on the first update. Later name, ownership and activation changes use their own network calls. The weapon accessory switch uses handle 24. Pausing and reversing a matinee use separate handles in the order ARK reads them. The dropped item layout can send the tribe restriction, tribe ID and drop sound time. Supplying those values from the inventory ejection arguments and sound settings remains open.

Structures sleep on the network as stock's do: about a second after its spawn arrives a structure's channel closes as dormant, a change wakes it, and each 2,500 units the player walks the sleeping ones out of range are deleted and the ones in range opened (`structure_relevancy.blood`). The Blood client cannot read a dormant close yet, so its structures stay on open channels.

Actor relevancy: dinos and structures whose cooked `StasisComponent` sphere touches the 22,000-unit view box, and other survivors inside it, are
replicated, nearest first, and dropped after stock's 5 s relevancy timeout (`relevancy.blood`,
`player_replication.blood`). Missing: stock's byte budget (8 new actors a tick while fewer than 64
bunches wait stands in), per-actor net priority beyond distance, and viewers other than the pawn.
3. **Dino behaviour beyond the controller numbers**: sight, wander, follow and alert distances, reach,
   speed, flee-or-fight and hunted teams come from each cooked Blueprint (`dino_ai.blood`). Damage
   builds stock aggro that packmates share by distance and that fades after the cooked grace period,
   dinos turn on whoever angered them most, a hurt survivor's tribe dinos within 22 m take that anger
   too (neutral and aggressive ones come to defend; unchecked against the real game), and they pick among their damaging `AttackInfos` by
   cooked weight, range, interval and tamed/untamed limits (`dino_aggro.blood`). Wild flyers roll to
   take off and land at their own tree's intervals and chances, fly legs of their cooked length and
   height, and drop when killed or knocked out in the air (`wild_flight.blood`; they still flee and
   attack from wherever they are, without taking off for it, and turn at once). Hunters no longer find sleeping creatures or ones far above or below, and one whose controller does not search
   (`bUseOverlapTargetCheck`) only turns on what angers it. Missing: the prey choice Troodon and Hesperornis make in
   their own Blueprint (`BPGetTargetingDesire`), so Troodons ignore Dodos and Hesperornis attack them. Also missing: the
   behaviour trees themselves (only calm wild wandering and land tames following run by one), roars and other zero-damage abilities, attack state effects (pounce,
   grab, roll), per-target targeting desire
   under the aggro (taken as equal), allied tribes' tames defending a survivor, the six-entry aggro cap,
   pack and Blueprint overrides.
   Idle wild walkers pick their next place, walk and pause as ARK's do (`wandering.blood`). A walking creature steps
   over a low edge, slides along what it cannot pass, and is told of at the speed it really moved (`creature_walls.blood`). The scorer
   counts which creatures a random walk brought into view, so a change to walking moves a few features by chance.
4. **Survival stats and crafting**: survivors take fall damage (cooked `MaxFallSpeed`,
   `FallDamageMultiplier`), lose breath under water and drown (`survivor_environment.blood`).
   Mortar and Pestle, Smithy and Fabricator craft from their cooked inventory lists through the
   same container and fuel pipeline as the Forge (`station_crafting.blood`; their item and
   structure rows come from `bun blood-ark-server/gen-gear.ts`). Every craft is queued and takes its
   cooked `BlueprintTimeToCraft`; ingredients are consumed on completion and the queue survives an
   `.ark` reload (`craft_queue.blood`). Air temperature comes from The Island's cooked day cycle
   and biome volumes; worn armor, fortitude, campfires and air conditioners insulate; hypothermia and
   hyperthermia cost health; water over the head quenches thirst
   (`environment_temperature.blood`). The Island's rain, fog, heat waves and cold fronts start, last and
   repeat as its cooked level script and matinees say, and move the air temperature (`weather.blood`).
   Stock clients are always sent the level's script actor, its replicated `MatineeActor`s where the save
   left them, and `DayCycleManager.bIsRaining`, proven with recorded sessions, not with a real client.
   Missing: weather and climate on other maps, wall and ceiling shelter insulation (The Island's cooked items give it only on
   Tek pieces, which cannot be placed yet),
   biome volume shapes past their box,
   craft progress and queue counts on the client, crafting speed bonuses,
   other breathing buffs (a worn SCUBA tank gives air, and the wearer's client is given the mask,
   flippers and tank buff actors for sight and swim speed; no stock client has loaded one, the server
   does not enforce the flippers' slower walk, and other players do not see the buffs),
   what a buff's script does to movement (falling, pushes), creatures' buffs shown on clients, and what a buff's script calls on them (its clock starting over included). Falling follows the client's movement mode.
   Pressing use while standing in water fills the survivor up and plays the cooked drinking montage
   (`environment_temperature.blood`); unchecked on a stock client.
   Eating, drinking and medicine (`consumables.blood`): any item with cooked
   `UseItemAddCharacterStatusValues` can be used, on yourself or on a creature's inventory, and its
   health, stamina, torpor, oxygen, food and water arrive at the cooked rates, one use of each value
   at a time, stopping when full. Medical Brew, Stimulant and most foods could not be used before.
   Cooking and station recipes: the item catalog holds everything each placed station's cooked
   inventory lists and what those recipes ask for, so the Industrial Cooking Pot makes the kibbles
   and soups, and a requirement not marked exact takes any subclass (any small egg). The small
   Cooking Pot's cooked list has no kibble. Missing: the Industrial Cooking Pot's water-pipe supply.
   Any buff class runs on survivors and creatures by its own script and settings, on ARK's own order of
   events (`blood-ark-bpvm/buff_life.blood`, wired by `script_buffs.blood`): who may have it, stacking,
   time, changes to health, stamina, food, water, breath, torpor, melee and speed, areas that spread it,
   and what follows when it ends. Its scripts change blows, hear of sleep, death and experience, stop running and flight,
   hide its wearer from hunters and weigh prey (`script_strikes.blood`); not yet for tek turrets and mounted attacks. Foods give theirs, and the buff actor goes to a survivor's client. Missing: a buff's speed and crafting-speed raise and recoil on
   the server side, special effects (water walking, shields, shock immunity, repelling creatures),
   buffs through a restart, the minimum time between uses, and no stock client.
   A survivor's body (`survivor_status.blood`) runs on ARK's own numbers and order: health, stamina,
   breath, food, water and torpor change as `UPrimalCharacterStatusComponent::TickStatus` has them, each
   change with what it costs the others, and clients are told all eight states. Missing: a chair's rest,
   a sleeper nobody plays drowning, and what a buff's script does to the body's own changes.
   Weight (`survivor_stamina.blood`) slows walking by `1 - (load / limit)^5` until it stops. A swing costs the
   weapon's cooked stamina and what is missing becomes torpor; a swing that connects wears the tool by
   its cooked amount (harvesting by the node rule's share), and a broken one leaves the hand until
   repaired (`swings.blood`). A slowed, winded or
   overloaded survivor's `ServerMove` is cut to that speed; an unhindered one is not speed-checked.
  A move counts once and in order (`client_moves.blood`), including one made standing on a building
  or a creature; a position given relative to a moving base (a raft, a platform saddle) is still read as absolute.
   Spending stamina and getting it back both cost food and water at the cooked rates.
   Missing: stamina spent on crafting, the food that healing costs,
   starvation's effect on recovery, the status icons, and slowdown while swimming or falling.
   Electricity (`power_grid.blood`, `container_switch.blood`): the generator burns gasoline, cables and junctions connect by
   their cooked snap points, and air conditioners, fridges and auto/heavy turrets run off the nearest
   junction within 10 m, or off a charged battery inside them. A generator told to starts itself when its line goes dark. Turrets take their ammo, damage, fire interval and ranges from cooked data, obey
   the range, AI and warning settings, copy them to every friendly turret within 100 m, and keep them across
   a reload. Missing: turret aim and fire
   are not drawn on clients, turrets do not pull ammo from nearby boxes, no dino class filters,
   no solar; snapping beyond the client's own uses a 1.5 m server reach.
   Water and farming (`water_farming.blood`): stone and metal intakes, pipes and taps snap like
   cables; an intake under water feeds them; a tap gives a drink and, switched on, fills
   waterskins, canteens and jars left in it. Small, medium and large crop plots plant a seed from
   their inventory, take fertilizer and water from a tap within their cooked reach, grow through the
   cooked phases, bear the cooked fruit up to the cap, wither without supply and keep it all across
   a reload. Rain waters plots that see the sky. Greenhouse walls, ceilings, roofs, sloped
   walls, windows, doorframes and doors, and every tier's roof, sloped walls, window wall and
   window, can be learned, crafted and placed; plots near them grow up to their cooked greenhouse multiplier (`shelter.blood`).
   Indoor detection follows stock's floor, roof and eight-way sweeps and warms eggs. Shelter sweeps
   see placed pieces as boxes. Roofs and sloped walls are boxed as flat ceilings and whole walls, an open window
   does not let shelter sweeps through, and the thatch, wood, stone and metal roofs share one grid
   box. Missing: the client's greenhouse percentage, watering a plot by hand, water tanks, Plant Species X,
   crop phase and water amount on the client.
   Fertilizer (`ground_items.blood`): wild dinos that are awake drop their cooked dung on their cooked
   timers, and a Compost Bin turns 50 thatch and 3 dung of any size into fertilizer over the cooked
   3000 s. Tames drop dung as their food goes through, and a creature with a cooked alternative (the
   Dodo's egg) sometimes leaves that instead (`laying.blood`). Missing: the dung a survivor drops
   without asking.
5. **Breeding** (`breeding.blood`): any class with cooked breeding data mates, then lays an egg or
   carries its young (live birth). Eggs hatch in their cooked time inside their cooked temperatures,
   shifted by campfires and air conditioners, and lose health outside them; babies eat many times
   as fast from their own inventory, starve when it is empty and grow up in their cooked time, each
   sped up or slowed by the server's settings; tames
   eat accepted food from their inventory. A baby hatches claimed by nobody; whoever claims it
   imprints it, and every 8 hours (or as the server sets) it asks to be petted, fed a food from the last hot bar slot or
   walked 21 m (`imprinting.blood`), each answer raising health, torpor, food, weight, melee and
   speed up to 20%. A grown tame lays its cooked unfertilized egg (females only when a male of its
   kind is near) on the ground, where it can be picked up and eaten; nearby egg limits apply. A mated
   egg lies as an item (`eggs.blood`): picked up it stops warming and chilling, thrown down it goes on,
   and its young (stats, colours, mutations, family, progress) goes with the world save and with the
   item to the ARK or another cluster server. A tame ridden by its imprinter deals up to 30% more
   damage and takes up to 30% less, by its imprint (unchecked against the real game). Missing: imprints on
   cluster transfer, the server's imprint and cuddle multipliers, mutations beyond the existing roll,
   the egg's level and colours in its item tooltip, baby size and food-rate tapering with age, the
   client's incubation and growth bars. No stock client has imprinted a baby or picked up an egg.
6. **Supply and artifact crates** (`supply_crates.blood`, TheIsland): the cooked
   `SupplyCrateSpawningVolume`s drop crates on their cooked timers, spawn points, distance and reuse
   rules; overland crates ride the cooked spawn-in matinee down (143 s, open at 148 s), can be opened from
   their cooked level once landed, roll their cooked loot sets and wear out after about 10 minutes or
   when emptied. Cave crates sit until emptied. Loot rolls quality as `UPrimalItem::InitNewItem`
   does (`item_quality.blood`): each entry's cooked quality range times the crate's multipliers and
   the game difficulty, a random value per cooked item stat, the rating and colour tier. The stats
   show on the client, are saved and cross servers, and change armor, insulation, weapon and tool
   damage and durability. A looted blueprint crafts items of its own quality, needing no engram and
   costing more by its rating (`calcResourceQuantityRequired`); craft time does not scale with it.
   Missing: harvested and tamed-saddle items have no quality roll, weight and clip-size stats do nothing, and no stock
   client has been shown a quality item. Crates go out on the stock layout
   (`crate_replication.blood`): overland ones to every player at any range, with where they will land, then the
   landing (`NetSetContainerActive`) and each cooked loss of health (`ReplicatedHealth`: 10% at 200 s, then
   every 45 s). Not scored yet: the replay server is too young for a crate to lose health. A stock client gets the crate's matinee (`crate_matinee.blood`) and
   plays the fall itself; the Blood client still drops the crate when it lands. Missing: additional item
   sets, random points inside a volume, dinos guarding cave crates, event crates, other maps, and a check
   that a stock client draws them.

7. **Obelisks and boss arenas** (`boss_arena.blood`, `death_loot.blood`, TheIsland): the three obelisk
   terminals are the map's own, listing the nine tribute portals its world settings add. A portal
   takes its cooked artifacts and apex trophies from the terminal, needs level 30, 50 or 70, waits
   31 s, then sends the tribe's survivors and tames within 14 m (10 and 20 at most, refused classes
   left behind) to the level's arena points, where the boss class of that difficulty appears. Winning
   gives the boss's engrams and flag, leaves its Element in the body and returns everyone after 60 s;
   the arena then rests 600 s, and at 900 s the survivors die. Any wild creature's body now holds its
   cooked death inventory (apex trophies). The Broodmother runs her cooked attack states
   (`boss_attacks.blood`): web and acid sprays flown as real projectiles (web leaves `Buff_Webbed`,
   -58% speed for 10 s; acid adds torpor) and twelve level-100 spiders per egg lay, up to 24 alive.
   Megapithecus throws its cooked rock and calls twelve Mesopithecus or Gigantopithecus down from
   above. The Dragon (`dragon_flight.blood`) takes off as it appears, flies two of its arena's three
   cooked splines at 4000 with up to three lead fireballs each (slowing to 2000 to aim), stops after
   the first to call its missing Dimorphodons and Pteranodons up to ten into the arena's spawn areas,
   then lands; it flies again 90 s later unless under 15% health. On the ground it bites and breathes
   flame: a fireball every 0.1 s of the attack
   that passes through whom it hits and leaves `Buff_OnFire` (2% of full health a second for 10 s).
   Flame goes at the target, not along the animated head. Shots leave bind-pose sockets, the lead and drop of a shot are our reading of the
   disassembly, the rock is only picked within melee reach (it cooks no start distance), a webbed
   tame is slowed but its speed is not told to a riding client, and called creatures outlive the
   fight. The red terminal also lists the Tek cave's three entrances (`tek_cave.blood`): each takes its
   cooked apex trophies and level, the cave's manager fills that difficulty's manual spawn zones, and
   the cave closes and kills everything inside after an hour, or once it is empty past the first
   300 s. Missing: the portal and boss bar on the client, the Dragon's scream and its own wander-on-land walk (it lands where it first stood), flight by its called Dimorphodons and Pteranodons, the arena's kill of structures and loose items, the Tek cave's door, level events, time warnings and player and tame limits, terminal contents
   over a restart, and cluster transfer at an obelisk terminal. When every survivor is dead the tames
   are sent back (stock's arena reset was not read). No stock client has opened a terminal, seen
   these attacks or entered the Tek cave.

8. **Cryopods** (`cryopod.blood`, from the cooked pod item, weapon and projectile): holding the
   trigger on your own tame for 5 s freezes it (saddle goes in, the rest drops in a bag), firing a
   filled pod throws it and lets the creature out where it lands, with its name, level, stats,
   imprint and mating cooldown. 30 days of charge, refilled in a powered Cryofridge; an empty pod
   loses the creature. Deploying gives the 300 s Cryo Cooldown, and on PvP a redeploy inside it
   sickens the creature. Filled pods are saved with the world and cross the cluster.
   Missing: the room-to-fit and tame-limit checks, attached explosives, sickness lowering damage
   (the creature only stands still and cannot be mounted), colour names in the pod's data, the pod
   list on the ARK data screen (shows empty), the ice box and Tek bed charge rates, and a check
   against a stock client.

## Reported from live stock-client runs, not reproduced here

- Two craft requests intermittently produced nothing (also seen with a campfire). One cause found in
  code and fixed: a call the server cannot decode took every other call in its bunch with it, and
  only the first call of a block ran. Not reproduced with a stock client, so it is unconfirmed as
  the cause seen. A campfire asked for before its engram is learned is still refused without a
  word to the client (logged as `refused ... engram not learned`).
- Most staged wild dinos on a fresh world die within about 40 minutes. Cause: `serve` seeded 1,000
  synthetic dinos, predators among prey, inside a 200 m square at the origin; 808 of them were dead
  after 3 simulated minutes. Fixed: `serve` starts with none and the map's zones fill the world
  (`--actors N` still seeds the herd for load tests). Hunger does no damage to wild dinos. With the
  map's zones, no dino died in 3 simulated minutes around one survivor; not run for 40.

## RPC waves, in order

### 1. Dino orders and riding (5 RPCs)

Whistles work on foot and from the saddle (`dino_orders.blood`): follow, stay, move, attack my
target, neutral, passive, passive flee, aggressive, follow-distance cycle (stock's five levels) and
land, for all tames in earshot or one. An attack-target tame turns on what its survivor hits, and a
passive-flee tame runs from what hits it. Dino order groups (`dino_order_groups.blood`) add and
remove classes and single tames, rename, clear and select, refresh the client, and limit radius
whistles to the selected group. The ten groups and the selected one are saved in the survivor's
`.arkprofile` under stock's property names (`order_group_save.blood`) and sent when a client asks for them. A client saddles (`ServerEquipToRemoteInventory`), rides, takes off
and lands (`ServerRequestToggleFlight`; the server names the spot under the flyer, the rider's client
flies there and reports back, or calls it off) and attacks (`ServerRequestAttack`, weapon fire) over the
stock RPCs (`mount_rpcs.blood`). Every mount reads one cooked profile (`ride_facts.blood`): speeds,
capsule, jump, stamina, the rider's `RiderSocket` in the mesh reference pose, and the damage, reach,
stamina and rider interval of its first two `AttackInfos`. Any cooked saddle goes on the dino whose
`CustomTag` it names (`saddle_items.blood`, rebuilt with `bun blood-ark-server/gen-saddles.ts`). A
mount carrying more than its weight stat does not move.
Creature swings are now shown: every wild, tame and ridden attack sends the stock attack-animation
call with one of the attack's cooked montages (`attack_anims.blood`); no stock client has watched one.
A body's animations also run where its scripts can hear them (`script_animations.blood`, `blood-ark-bpvm/animation_life.blood`):
an animation an attack or a script plays lasts as long as its cooked file says, reaches its parts and ends as in ARK, and the
class hears each mark as it is reached. Missing: the animation of a skeleton that is not the body's is not refused, how much the
animation graph lets a slot show is not worked out, worn armour and structures do not hear marks, marks named after a native
function (footsteps, dung, throwing a rider off) do nothing, and a held weapon's own mesh is not followed.
A creature that spots something or is hit plays its cooked startled montage, at most once a minute, and
a flyer its take-off and landing; a wild grazer feeds when one of the plants it eats is in reach
(`dino_anims.blood`). A plant counts from its foot, not its whole outline, and carcasses are not grazed.
- A creature's own Blueprint values reach the client as the world save has them (`script_values.blood`): wanted
  taming food, harvest skills, last meal, and the size of its pack. Missing: values its script works out while
  running (pack leader, climbing, pouncing, plate mode changes), changes after it comes into view, the values
  of a creature born after the save, and byte, object and struct values.
A rider can charge a dino whose Blueprint allows it (`charging.blood`): it pays the cooked stamina,
runs at the cooked charge speed and hurts the creatures and structures it runs into; there is no
knock-back, a sharp turn or a wall does not stop it, and no stock client has charged.
A rider can put their weapon away from the saddle.
Missing: a sprint asked for on a Troodon, Hesperornis, Ichthyornis or another dino whose Blueprint adds
seven or more networked fields is misread (every dino is taken to have the common 243);
order groups have not been shown on a stock client, nor read back by a stock server; the
tribe rank pet orders, neuter, baby care and turret mode on a dino's radial menu (ride, dismount,
mating, follow distance, targeting range, wandering, the other toggles, copy, unclaim and claim
answer it, `dino_settings.blood`; ignore ally look, collect items and targeting range change nothing
yet);
pounce root motion, attacks past the second, ridden projectiles, partial encumbrance slowdown
and platform saddle building. A ridden creature swims in water (cooked swim speed, rocks and the
surface stop it, water creatures stay in, getting off leaves you swimming); no stock client has
swum one. A swimming mount can hop out onto a ledge, and a creature cooked for it (the manta) leaps from the
surface for its cooked stamina (`water_jumps.blood`); the leap animation is not shown to others,
attacks are not barred while swimming, and no stock client has jumped. The landing spot is the ground straight below, and no stock client has
flown one of these landings.

- `APrimalDinoCharacter`: RequestBraking, SetRiderMountedWeaponRotation, UpdateAttackTargets
- `AShooterCharacter`: LaunchMountedDino, PrepareMountedDinoForLaunch

### 2. Inventory, items and repair (16 RPCs)

An unlocked box with no PIN opens for anyone, unless its cooked inventory is for its tribe only
(`bRemoteInventoryOnlyAllowTribe`). Its tribe can lock and unlock it and take its PIN off; both locks are saved and shown. Its panel gets the items, folders, craft queue and
item count stock sends; a stack moved whole keeps its id, and one taken back returns to its remembered hotbar slot
(`remote_inventory.blood`). A mod's `Remap_Items` classes are what the client is told an item is, with that class's
spoil time, stack size and weight (`mod_item_classes.blood`). A fired arrow sticks where it hit and goes to
the nearest conscious survivor within its cooked radius, unless it broke (`stuck_arrows.blood`); in the one recorded
shot the real server gave five back for one, cause unknown, and ours gives one. An item's creation time is sent only for classes that cook
it or can spoil. A save leaves out whatever equals the class default, so a saved stack without a quantity holds its class's
cooked `ItemQuantity` (15 wood) and an item without `SavedDurability` is broken. An item the catalog does not know (a mod's, or a stock one it leaves out)
keeps its own class: it is read from the content folder when a save or profile names it, shown to the client as itself with its saved
description, custom id, rating and custom data, and written back by class name (`loaded_items.blood`). The recipes saved in a survivor or a
station keep their ids. A stack over its class's limit is cut to it on load, as stock does. Missing: taking or adding uploads on a server without a cluster (they are listed); `UploadEarliestValidTime` on items;
using, wearing or placing an item the catalog does not know; one whose files the server lacks is left out of the world, and so
of the next save (logged as `item-class-unread`); the Longneck Rifle and Simple Pistol use 40 durability instead of their cooked 70 and 60.
Throwing a stack out of your own inventory and unloading a gun you carry work. Transfer all (both ways, with the name filter and the 2 s cooldown), drop all (own or a creature's,
into an item cache), swap, repair and structure PIN codes work (`inventory_rpcs.blood`). Repairs queue
in the inventory, take the cooked share of the full repair time and pay
`RepairResourceRequirementMultiplier` of the missing share when done; metal gear repairs only at the
station the item names. Cancelling a craft queue works (stock keeps the unit in hand).
Dyes work (`paint.blood`): dragging one onto a paintbrush, armour or weapon loads that colour in the
region the item allows (the brush refills), and the loaded paintbrush paints a region of your tribe's
tame or building over the stock paint call, wearing the brush by its cooked amount. Tames take the
colour set stock derives from the game's dye list; colours save with the world and travel between
cluster servers, and creatures loaded from a stock save now show their colours. Missing: other players
do not see dyed armour, painted pictures and canvas uploads (`Paint`, painting streams), the spray
painter, taking a coat off, natural colours on newly spawned creatures, painting from a brush left in
a box, and no stock client.
A structure-placement check gets the placing item sent again.
A piece placed without snapping keeps the height the client traced, plus its class's `PlacementHitLocOffset` (40 for floors), when a surface is within 3 m.
The Industrial Grinder works (`grinder.blood`) over the commands its menu really sends
(`ServerProcessNetExecCommand` `Grind` / `GrindStack` / `GrindAllItems`), with the yields, caps and
chitin/polymer swaps its Blueprint cooks. `ServerGrindItemInRemoteInventory` stays undispatched: the
server binary only runs it for inventories with `bUseBPCanGrindItems`, which no stock cooked asset
sets. Grinding is refused (and logged) when a recipe gives back a resource outside the item catalog;
grinder XP and sound are not sent.
Dropping one item from a box, and picking a dropped item up, work (`ground_items.blood`): it lies on
the ground for its cooked lifespan or stock's 120 s. Dropped items are not saved across a restart,
and their replication layout has not been checked against a stock client.
The hotbar's default items are saved in the survivor's profile, the holster key leaves bare hands,
aiming is shown to other players (it does not yet slow movement), and a repeated radial pick works
(`player_prefs.blood`). Custom folders (create, fill, move between, delete) are saved with the inventory in the `.ark`, listed
when an inventory is opened, and limit transfer all and drop all (`custom_folders.blood`,
`custom_folder_save.blood`). The text box also names a tame of your tribe within reach (24
characters). Missing: folders on the Ark data screen's inventory, text on items and signs, the bad
word filter, use-on-item, structure repair of items at stations derived from the named one, the 5 s transfer-all
cooldown variant, and whether a PIN also locks out tribe members (here it does not; unproven).

- `AShooterPlayerController`: CharacterUploadWithItems_CharaterPayload, CharacterUploadWithItems_FinishAndCreateCharacter, CharacterUploadWithItems_Start, CharacterUploadWithItems_UploadItem, GrindItemInRemoteInventory, Paint, ProcessItemNetExecCommandUnreliableBP, RequestInventoryUseItemWithTransform, SelectedCustomItemAction
- `UPaintingStreamingComponent`: CancelPaintingStream, RequestPaintingStream, SendNextChunk
- `UPrimalInventoryComponent`: MakeRecipeItem

### 3. Weapons, ammo and projectiles (22 RPCs)

Weapon attachments and item skins work (`item_attach.blood`): dragging a scope, holo scope,
flashlight, laser or silencer onto a gun it is cooked for swaps the held weapon for that variant,
dragging a skin onto its item dresses it, both come off again over the stock calls, and the
accessory switch turns lights and scopes on and off. An attachment and special ammunition share the
item's one custom class, so choosing tranquilizer darts takes a scope off, as the stock binary does.
Skins and attachments save with the world and travel between cluster servers. Missing: other players
do not see them, skin looks and per-skin weapon variants, silencers do not change who hears a shot,
skins are only obtainable by admin give, and no stock client.

Bows, thrown spears, instant-hit guns and projectile launchers (Tek rifle, rocket launcher, the
Longneck loaded with a tranquilizer dart) fire over the stock weapon RPCs (`ranged_weapons.blood`):
clip, reload, ammunition, durability, server-flown projectiles, checked hit reports, torpor, and
explosions on creatures, survivors and structures that fade towards their edge (`shot_rules.blood`). Guns, launchers, ammunition and armor come from
`gear_items.blood` (rebuilt with `bun blood-ark-server/gen-gear.ts`). Ammunition goes on a weapon by
the ammunition Blueprint's own item list.

A creature whose class has scripts for what becomes of it is told (`creature_moments.blood`, `blood-ark-bpvm/creature_life.blood`):
ridden and let go of, tamed, asleep and awake, moving another way, out of everyone's sight and back, making an attack, dead,
gone; its own timer rings; and it is asked before someone rides it, puts it in a cryopod or makes it attack from the saddle.
Missing: `ReceiveTick` for a class that sends no values of its own, a saddle a script gives (`GiveSaddle`), the mind a script
gives back (`SpawnDefaultController`), passengers, orders, carried characters and what a script changes in a blow or a harvest.
A structure whose class has scripts for its use menu gets a script object the first time someone uses one of its own picks
(`structure_bodies.blood`): the scripts offer the pick or not, and what they make of the structure's own values goes to everyone who
has it open and to the save. What a script did crosses to the world afterwards, all of it or, when it stopped or did something
that cannot cross yet, none, and the log says why. Missing: picks that move items, take the structure down or change one of its
engine values other than its lock; actors a script spawns and messages it shows; commands a mod's own window sends back; and
the script hearing of a pick the engine handles itself (switching on, locking).

While a piece is being built its class and those of the pieces around it have their say (`structure_placing.blood`,
`blood-ark-bpvm/placing_life.blood`), in ARK's order: the piece is made where it was asked for and starts, both sides turn snap
points down, both may move the snap, and the piece's class has the last word, over a refusal of ARK's own rules too. One refused
is gone again. Missing: ARK's refusals our rules do not know yet (deep water, no-build zones, no foundation near, limits).

An item whose class has scripts is asked and told (`item_scripts.blood`, `blood-ark-bpvm/item_life.blood`): whether it may be used,
what using it does, what putting it on and taking it off does, and what stands in the way of making it. Its scripts see what the
survivor or creature carries, and what they take, give or wear down there is done to the real inventory. Mutagen raises a tame
once (`mutagen.blood`). Missing: items that make a creature or a vehicle (`CanSpawnCustomDino`, `SpawnCustomDino`,
`SetDinoSetupPointsPerStat`: the Mek, the Exosuit, the hover sail and skiff), looking at what the user aims at (`GetAimedActor`:
the Sanguine Elixir), Miracle-Gro's regrowth, the question when a structure rather than a person makes the thing, what an item's
script sends to or hears from its owner's game, and being made, spoiled or used on another item. Blueprints and recipes are not
in the bag a script sees.

A held weapon whose class has scripts gets a script object while it is in hand (`script_weapons.blood`,
`blood-ark-bpvm/weapon_life.blood`): its scripts let it fire or not, set the rounds a shot takes, swing it, settle whom it hurts
and how much, act on its second button, aiming, reload and flashlight, wear and load it, and put it away. Missing: calls its
script makes to and from players' games (the Tek bow's choice of arrow, the glow stick's), another projectile chosen by script,
what a script spawns, script damage to structures, fists' scripts, and weapons
outside the item catalog (`gear_items.blood`), which do not fire yet (the Tek sniper).

A container whose class listens is told what comes into it, what goes, what grows and what trades places (`bag_news.blood`),
once a tick rather than in the middle of the change. Missing: the same news for the scripts of the inventory itself
(`BPNotifyItemAdded`, `BPInventoryRefresh`), and what a structure's script moves in or out of its own inventory.

What a creature's, survivor's, structure's or buff's script calls on players' games goes out on that actor's own channel
(`script_tells.blood`), numbered from its cooked class: a multicast event to everyone who has the actor, a client event to its
owner. Missing: calls by held weapons, projectiles and clouds, calls about an actor the player is only shown later, and what a
player's game asks of a creature's or structure's script in return.

A projectile flies by its class's own gravity, drag, top speed, bounce and chase (`shot_flight.blood`), and one whose class has
scripts gets a script object that flies with it (`script_shots.blood`, `blood-ark-bpvm/shot_life.blood`): its scripts start it,
turn it, let it pass, bounce, explode and end it. Missing: what those scripts spawn (oil slicks, clusters' fragments) is not in
the world yet, the struck structure is not named to them, its timelines do not run, and each part other than its movement
(its sphere, sounds and lights) is nothing to them.

Ballista, catapult, minigun and rocket turrets work (`manned_turrets.blood`): a tribe member takes
the seat from the "use" menu, fires what the turret's own inventory holds, switches ammunition and
gets off; projectiles and damage come from each turret's cooked data. Missing: the reload wait
between ballista and catapult shots (only the fire interval is kept), the bola's immobilising, ammo
from nearby boxes, the loaded state on the model, releasing the seat of a gunner who disconnects and
never returns, the view of other players (sent, not tested), and any stock client.

Every cooked hand tool can be held (`held_items.blood`): the hand shows the item's own
`WeaponTemplate` weapon and a swing does its cooked `MeleeDamageAmount`; the GPS and compass answer
the stock view calls and others see them raised. Before this, 40 catalog tools, metal pick, pike,
sword, GPS and compass among them, could not be equipped at all. Missing: club and tool torpor, each tool's special action
(climbing, fishing, painting, whips), and any stock client.

The chainsaw and flamethrower work (`fuel_weapons.blood`): gasoline or flamethrower ammunition fills
them, each swing or burst burns one unit and durability, the chainsaw hits creatures and structures
for its cooked damage or cuts the resource in reach with its cooked 3x harvest, and the flame hits
everything in its cooked sweep; others are sent the flame effect. Missing: setting targets on fire, a check that both can be learned on
The Island (they are Scorched Earth engrams; only given items are proven), and any stock client.

Worn armor (`armor.blood`) uses the cooked rating, the damage type's armor effectiveness, the four
`PrimalGameData` multipliers and, for gun hits, the physics body of the reported bone; it wears by
what it absorbed. `BoneDamageAdjusters` of the hit class multiply gun hits (headshots).

Missing: bone hits for arrows and other server-flown projectiles and for melee (they use total
armor), spread, arrow-speed damage factors, shotgun pellets past the first, ballistic-limit checks on
the client's launch direction, melee weapons past the hand-written ones, thrown
Tek and ballista turrets past the hand-written Tek one, climbing pick, grapple and shields.
Grenades bounce and explode on their cooked fuse, C4 is placed and set off from its remote, and every
client in range gets an actor for each projectile in flight and for other survivors' held weapons
(`explosives.blood`, `observer_replication.blood`). Missing: explosion, muzzle and fire effects for
observers, C4 stuck to dinos or following a wall's surface, grenade fuse cooking. Dino saddles keep the older `100 / (100 + 4 * armor)`
formula. No stock client has fired or worn these yet.

- `APrimalStructureTurretBallista`: SetTargeting, SwitchAmmoType
- `APrimalWeaponElectronicBinoculars`: SetActivateNightVision
- `AShooterCharacter`: DetachGrapHookCable, NetEndClimbingLadder, ReleaseGrapHookCable, StartSurfaceCameraForPassenger, StopFireBallista
- `AShooterWeapon`: SetColorizeRegion, StartSecondaryAction, StopSecondaryAction
- `AShooterWeapon_Activated`: ActivateWeapon, CancelActivation, PreFire
- `AShooterWeapon_ChainSaw`: StopFireAnim (animation only)
- `AShooterWeapon_Climb`: PerformTurn, ReleaseClimbingAnchor, RequestClimbMove, SetClimbingLeftArm
- `AShooterWeapon_InstantCharging`: SetCharging
- `AShooterWeapon_PlacerTransGPS`: AttachToSelf, SetFrequency

### 4. Structures (4 RPCs)

Thatch, wood, stone, metal and Tek foundations, walls, ceilings, doorframes and doors place, with
roofs, sloped walls, windows, pillars, ramps, ladders, fence foundations, railings, gates and
gateframes, hatchframes and trapdoors, metal and Tek catwalks, signs, standing and wall torches,
greenhouse pieces, pipes, the stations, stairs and triangle foundations, ceilings and roofs.
Also the Chemistry Bench, Industrial Forge, Grill and Cooker, Beer Barrel, fireplace, feeding
trough, bookshelf, large storage box, tree tap, trophy bases, lamps, double doors and doorframes,
giant trapdoors, wood cage, large walls, fence supports, spike walls, flags, table, gravestone,
painting canvas, war map and tree platforms; every engram item and ingredient is in the catalog.
Bear traps close on whoever steps in, hold them and wear out (`bear_traps.blood`).
Tames eat from their tribe's or an ally's feeding trough (babies from a tenth grown).
Missing: elevators, seats, war drums, Modern and Tek beds, sea mine, cannon, water
tanks, flex pipes and wires; spikes do no damage, the tree tap
and beer barrel make nothing, trophies and paintings show nothing, and tree platforms only stand.
A survivor stands on every placed piece but doors at the height of the collision its own mesh cooks
(`structure_floors.blood`), and is moved back past 3 cm like the real server. Walls, doors, boxes and
mounts still use typed-in sizes. The server checks where a client says it walked rather than walking
it from its input, so it misses the corrections the real one sends while a player rubs along an edge.
A survivor keeps the health, speed and other maxima of the save it came from; stock works them out from
the points spent and `Game.ini`, and does not save them.
Ramps and stairs are not walkable surfaces to the server (it trusts the client there). A shut door,
gate, trapdoor or window blocks movement and shelter across its cooked collision box, turned about
the hinge. A tribe member can write a sign (160 or 200 characters, kept over restarts) and
name a bed or container (32); item names are not kept, and no stock client has read a sign back. Snapping uses each piece's cooked `SnapPoints` as
`GetSnapToLocation` does: flags, match groups, `bAllowSnapRotation`, the 400 cm range, the
snap-point cycle, mesh-socket points (stairs stacking) and the point and class include and exclude
lists (`structure_snaps.blood`); pipes and cables keep their own wiring rules. Missing from stock's placement check: snap tags,
terrain and piece encroachment. A stock client has placed a metal foundation, walls, a doorframe,
a door and a ceiling on them. Demolish refunds half the cooked cost and drops what rested on the piece
(one support per piece; stock keeps every link). Cooked health, weapon damage multipliers, repair and
the decay period work (`structure_damage.blood`); once decayed any tribe may demolish. Missing: dino
swings against structures, the "recently damaged" repair lockout, the stock trigger
that restarts the decay clock (stood in by the cooked net cull range), damage-type Blueprint
overrides, pickup checks, elevators, pipes, wires.

- `APrimalStructureElevatorPlatform`: Activate
- `AShooterCharacter`: SeatingStructureAction
- `AShooterPlayerController`: PermaAttachConfirmationResult, RequestStructuresPlacedOnFloor

A harvested resource node waits the replenish time of its own cooked harvesting component, stays away
while a survivor or structure is inside the cooked distance, and the wait survives a restart
(`resource_respawn.blood`). Clients hide it and show it again (`foliage_net.blood`).
An emptied tree or rock stops blocking until it grows back (`foliage_solids.blood`), and a real save's
harvested ones load emptied, with half the usual wait as the real server gives them
(`saved_foliage.blood`). Each kind shares one mesh.
A swing strikes the tree or rock the player looks at, whichever one it is; how much one takes before it
is empty is its class's health at the size the map gives it, and whoever empties it sees it burst
(`swings.blood`, `harvest_effects.blood`).
Missing: walking bodies still meet only the first 128 of a kind in one map component, and a harvested
kind the server does not count as a resource still blocks.

A returning survivor holds the weapon their save says they held, with its own rounds, and a reload takes
the weapon's real time (`held_weapon.blood`). The ammunition a real save has loaded in a weapon loads too.
Survivors who are away lie turned as their saved ragdoll lay, with their weapon beside them
(`sleeper_rest.blood`). Missing: the weapon of someone who logs out while the server runs (it shows after
a restart), a held weapon still appears at its holder's middle instead of in the hand, and a sleeper whose
mesh or idle animation is not in the content folder lies where they were saved, without a weapon.

What a node gives is the cooked game's (`harvest_cooked.blood`): its harvesting component's health,
items, weights and quantities, and the striking weapon's damage, damage type and harvest multiplier,
for bare hands (which hurt on wood), every held tool, the chainsaw, the sickle's reaping of bushes,
picking bushes and ground stones by hand, and a ridden creature's own bite. A creature's corpse
yields from its species' death harvest table the same way. The random rolls are
this server's, so single swings differ from stock. Levelled and buffed
melee damage scales every swing at nodes, corpses and structures, and a levelled mount's bite
(unchecked against the real game). Missing: per-resource server multipliers, corpse size and level scaling, and
foliage with no harvesting component still uses the built-in table and timer.

### 5. Tribes, alliances and social (0 RPCs)

A lone survivor's team comes from their saved player id, or their Steam ID when they have none. Joining a tribe brings their structures and tames, leaving keeps them with the tribe, and
membership survives a restart (`tribe_ownership.blood`). The last one out ends the tribe, deletes its file and
keeps what it owned. Every member hears who joined or left, and the name over a survivor's head follows their tribe
and rank group (`tribe_notices.blood`). The log is stamped with the world's day and sent only when it has a new line. Stock invite, accept, remove and promote
from the radial menu on another survivor, the tribe manager's remove / promote / demote / rename /
transfer calls, and the tribe log work over the stock protocol (`tribe_rpcs.blood`). Rank groups (add,
edit, remove, assign), government settings, alliances (found, invite, join, promote, remove, leave) and
tribe wars (declare, accept, reject) follow stock's limits and permission rules and are saved in the
`.arktribe` file (`tribe_governance.blood`, `tribe_data.blood`). Rank groups gate inviting, removing
and demolishing. Each member's `PlayerState` carries the replicated `MyTribeData`, including ranks,
government, alliances and wars. The online member list is answered at most once every 5 s, as stock
does. No stock client has used any of the governance calls yet.
Missing: merging, what a government setting or an alliance changes in the world
(ownership rules, turrets sparing allies), PvE damage opening up during a war, the per-structure and
per-dino rank settings (so rank groups do not yet limit inventory access, riding or orders), and log
entries for kills, tames and demolishes.

### 6. Respawn, travel, transfer and taming list (6 RPCs)

A dead survivor is told so and gets the spawn screen when the client asks to be unfrozen
(`player_death.blood`); whether stock asks after a death, not only on map entry, is unproven with a
real client. Respawn gives the player a new pawn and leaves the old one as a lootable corpse for its
cooked lifespan, then it goes with all it holds. Cut to pieces before that, it gives raw meat and drops
the items as `DeathItemCache_PlayerDeath`, which lasts as long as the body had left and which only its
owner's game marks with a beam; both survive a save and restart (`player_remains.blood`). Missing: a
creature's bite on a survivor's corpse, its ragdoll, and weapons or armour shown on it.
Simple Beds and Hide Sleeping Bags are listed on the respawn screen, wait their cooked cooldown
(300 s / 180 s) and the bag is used up (`player_beds.blood`). Missing: tamed-dino beds, the respawn
interval after PvP deaths, bed renaming and ownership transfer.

Fast travel between two of the tribe's beds works (`player_remains.blood`): what you carry is left in
an item cache, vitals, level and engrams come along, and the destination cools down or the bag is used
up. No stock client has sent it yet. 
On a cluster the ARK data screen lists the account's uploads and limits (50 items, 20 tames), moves
item stacks up and back, and uploads and downloads tames with their menu settings (`ark_data.blood`).
A character goes up with what it carries (refused items drop in a cache), leaves no body, and comes
down at a spawn point on any server of the cluster with level, engrams and stats; an account that
arrives with a character on the ARK gets the creation screen, where it can also start a new one
(`ark_survivor.blood`). Blueprints stay
blueprints; engrams, items cooked as not uploadable (Element) and items whose upload rule is
Blueprint code (the empty cryopod) are refused. Missing: the
chosen look of a survivor and explorer notes do not travel with the character; servers without a
cluster, where the client keeps the list itself; upload expiry (nothing
expires here; stock's default is a day); of a tame's stats only health, stamina, food and melee are
listed. "Drop all not ready for upload" throws the
refused items into an item cache. No stock client has used any of it.
Explorer notes are The Island's own (`explorer_notes.blood`): the note list, the two XP buffs and
the note chests are read from the cooked files, a note opens when the survivor (or the creature they
ride) is at its chest, and it pays the cooked XP and XP buff, kept in the survivor profile. Missing:
other maps, the chest and buff visuals, and notes on a cluster transfer. No stock client has opened
one.
The taming list shows the tribe's creatures being tamed with their progress, and one can be taken off
it until it is fed again (`taming_list.blood`). Missing: the species icon, and finished tames are not
kept on the list.

The ancestors screen works (`ancestry.blood`): mating records both parents on the baby (16 matings a
line), the baby takes each colour region from one parent, and lines survive eggs, world saves and
cluster transfers. Missing: mutations (counts are sent as zero), and no stock client.

- `AShooterPlayerController`: DownloadTransferredPlayer, RequestDinoCharStats, SendArkDataPayloadBegin, SendArkDataPayloadEnd, TransferredPlayerConfirmationResult

### 7. Everything else (10 RPCs)

Character verbs and movement extras. Dragging a knocked-out creature, a body or a logged-off sleeper
works (`drag.blood`): cooked drag weight against the survivor's carry weight, PvE team rules with the
war exception, and it drops when either can no longer keep hold. A survivor can relieve themselves
once enough food has gone through since the last time (cooked 30 to 60), leaving the cooked item on the
ground (`survivor_poop.blood`; no animation). Missing: the survivor's view does not
choose the target (the nearest in reach is taken), and the dragged ragdoll has not been seen on a stock
client.

A new survivor keeps the body colours and bone sliders picked on the creation screen: worn, saved in
the profile, and the hair colour is told back before a haircut (`survivor_look.blood`). Missing: the
female body, hair and beard styles, showing looks on other players' screens has no stock-client proof.

Server administration works over the stock calls (`admin.blood`): `enablecheats` with the admin
password, `cheat <command>` (the commands RCON runs), kick, ban and unban, the list of players who may
join a full server, the message of the day, direct messages and the player list. The ban list, join
list and message are kept beside the world save, and RCON has the same commands. Missing: stock's
full console command set (only the RCON commands), the list of steam ids allowed to cheat without a password, admin logging,
and no stock client.

- `APrimalBuff`: RequestRelatedMissionData
- `APrimalBuff_Grappled`: _SetGrappleState, _SuggestTetherLength, _SuggestTetherLengths, _SyncOwnerInputs
- `APrimalCharacter`: CaptureDermis
- `APrimalWheeledVehicleCharacter`: Honk
- `AShooterPlayerController`: DataSetRPC, RemovePassenger
- `UWheeledVehicleMovementComponent`: UpdateState

## Regenerate

`/srv/ark/bin/pdbscan server find _Implementation`, keep the `::Server*` names, and subtract the names the
`blood-ark-server` dispatch compares (`function_name == "Server..."`, the list in `inventory_rpcs.blood`, the `ServerCall*` names in `dino_orders.blood` and the order
group names in `dino_order_groups.blood`, the tribe governance names in `tribe_governance.blood` and the folder
names in `custom_folders.blood`). A name two classes share counts only for the class whose call is
handled.

## What comes into a part a script listens on

Structures, buffs, the map's own actors and those scripts spawn hear who comes into their balls, boxes and capsules
(`touches.blood`, `blood-ark-bpvm/touch_parts.blood`): bindings, shapes, places and which bodies count are read from the
cooked class and, for the map's actors, from the level. Not there yet: parts shaped by a mesh or a brush (each is named in the
log as `touch:`), parts of creatures and projectiles, things other than survivors and creatures coming in, answers a script
changes while it runs, and the tilt of a structure set on a slope. Who is where is looked at every fourth tick; ARK looks at
every move.
