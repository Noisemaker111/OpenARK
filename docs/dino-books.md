# Dino Books

> **Scope:** Frozen live-mod shims (`ark-render` / `livemods`) for stock `ShooterGame.exe` / `ShooterGameServer`. Active Mod Studio preview/packing work lives in `openark-blood-studio/`. It is also written in Blood, in `blood-mods/dino-books/`, and runs in Mod Studio's local world: the server's half (`library.blood`) and, on the client, its keys, clicks and pages (`reader.blood`, `sheets.blood`), with drawing the book, learning and pings still to come; stock ARK still runs the Rust until it loads that library too (`docs/blood-mods.md`).

A survivor carries tamed dinos in a book and deploys them onto a rune on the ground. Off by default
(`enabled` in `spell-book.json`); turning it on for a live server is Jon's call. Code still says
`spell_book` in names and wire verbs.

## The design

Jon's words, Dec 28:

> its a box in my hotbar and such but when im selected on it the book should open and be opened in my hands facing
> me at a slight angle, and i press r to cycle through the dinos on the book, left page is dino right page is stats
> and other stuff blah blah. all look like ark stuff no weird different ui, so its a animation of waking up, and make
> sure hte animatiosn and sounds are good from the dino books. i want it to be that pattern or almost rune or glpyh
> or whatever like going around it as its researching rather then a lame small progres abar on the ground, the
> intensivy of the learning the dino. and honestly i want to pivote the slightest, i want the dino book to be out
> ping thing, almost. the only part i want is when you ping a dino with nothing it will just highlight it for other
> tribemates. but when you have the dino book in your hand and you ping the dino, a smaller different animation
> learns that dino and shows them in the book on that page, and it can be in a page of learned dinos, this way we can
> gate more and more stats off to the later stuff. because i like the super spy glass but i only want one thing, so
> the lesser book will show some basic stuff and some basic stats and some roundabout taming,breeding, and knockout
> things, and somewhat what you need to food and maybe a might need narcotic for the tame, and then with the better
> version it shows alot more info, like how many crossbar (not your crossbar a general 100% one) deeper taming and
> such info and actual stats of like weight and all that, and then the only stuff the tek dino book will have thats
> different, (outside of 2 more tames) it will show the max each stat can be adn show your weapoon damage buff,
> learn alot quicker, and some other things like his ping will go farther. and oh yeh if a tribe mate learned that
> dino you should be able to (or you) then ping it and have a thing like we have now (but it changed per what book
> you have and so we can still gate featres and such and the ui will look different per person)

What that means:

1. **In the hand.** A closed book in the hotbar. Selecting it plays a wake-up: it opens and stays open in both
   hands, facing the reader at a slight angle. The pages are drawn on the book itself, never a floating window.
   Left page the dino, right page its stats. R turns to the next dino with a page turn. Carried and learned dinos
   are both in it.
2. **Learning.** Glyphs circle the dino itself and grow in number, speed and light as learning goes on, ending in a
   clear finish. No progress bar, nothing small on the ground.
3. **Ping.** With no book in hand a ping only highlights the dino for tribemates. With a book in hand, pinging a
   dino learns it with a smaller, different animation; then it has its own page and is among the learned.
4. A dino learned by you or a tribemate shows an information panel when pinged. Each viewer sees what their own book
   allows, so two people see different panels for one dino.
5. **Three levels**, one table in one data file so a feature can move between books:
   - First book: basic facts and stats, rough taming, breeding and knockout guidance, about which food, and "might
     need narcotics".
   - Second: real stat numbers (health, weight and the rest), exact taming, and how many arrows from an ordinary
     100% crossbow knock it out.
   - Tek: also the highest each stat can be, the count with your own weapon's damage, much faster learning, a longer
     ping, and two more dinos carried (7 against 5).

   What a book does not show is never sent to that player's client.
6. **One thing instead of several.** The ping's old information and any spyglass view of ours are folded into this
   and deleted. Another mod's spyglass is left alone.
7. **Ancient, and from ARK.** The book is an old object of the island, not a screen: worn leather and stained, uneven
   paper, ink and hand drawing, as in ARK's own creature dossiers and explorer notes. Never the dark blue glass and
   glowing lines of ARK's menus, on any of the three books, and nothing clean, thick-lined, bright or toy-like. The
   tiers differ by binding, metal and wear. Paper, lettering and drawings start from ARK's cooked files. Numbers for
   taming, food, torpor and stats come from ARK's functions and data for that exact creature at this server's rates,
   never from a written list.

Jon on the first pictures, Dec 28:

> i want to see stats in bars almsot always and i want to see the actual dino in that dino book and its standing
> upright alittle bit with its symbol under it , the 3/5 instead it should be a picture/model of each dino so 5 slots
> and selected the middle one all boxes down there, and the Right Click to Place, and bigger right there, and then
> right there it should be a r above the slot with a arrow pointed to the right (when you press r it cycles next dino)
> itll be nice and intuitive. and i want it more akr old paper vibe not deepblue backround and techy vibe, and also in
> the book in the top left i need tabs (those tabs are another feature but where here) and thats gonna go to other
> stuff. our book is way too cartoony or kidish and it needs ot feel natve and ancient. the dino glpys around has to be
> its symbol and that animation needs to be unique and coo lfor all different dinos, and alittle different per level too

What that means:

- **Left page:** the real dino, its own model in its own colours, standing up off the page a little, its symbol on the
  paper beneath it.
- **Right page:** every stat as a bar, numbers on the bar.
- **Along the bottom:** one box for each dino the book carries (5, or 7 in the Tek book), each with that dino's
  picture. The selected one is the middle box; an empty slot is an empty box. This replaces "3 / 5 carried". Above the
  boxes an R with an arrow to the right: pressing it moves the row on by one. "Right Click to Place" is large, there too.
- **Top left:** tabs, like markers stuck in the book. What they open comes later; until then only the dinos tab shows.
- **Learning:** what circles the dino is its own symbol, never general runes. Each species moves in its own way, and
  the level changes it a little. Both come from the species' data, so every creature has one, modded ones included.

Built, none of it seen in the real game: parts 1 to 6, the numbers of part 7, and on the pages the old paper (cut
from `ExplorerNote_Helena_15`), the stat bars, the box per carried dino with R and "Right Click to Place", and the
dinos tab; learning made of the dino's own symbol (see Learning); and the dino's model standing off the left page
(`spell_book/stand.rs`, the preview ARK's inventory draws, `UPreviewImage`). A dino out in the world is copied as it
is. One carried in the book has no body to copy, so its species' model is copied and painted in the dino's colours,
as `RefreshColorization` paints a living one (`Color0` to `Color5`, from `GetColorForDefinition`). The model is drawn only by the game: offline
pictures show the inked species icon in its place.

## Rules

- Three books (metal, fabricator/electronic, Tek) carry 3, 5 or 7 dinos at once.
- Only a tamed dino of the survivor's tribe, or their own, goes in (`own_dinos_only` narrows it).
- Taming a dino learns it: a left click on your own or your tribe's tame takes it in at once. Every tame's kind is
  remembered for its tribe (gone over once a minute). With no free slot it says, with no background:
  "Clear a slot in your dino book".
- Only a kind never seen is discovered, by pinging it with a book in hand: 2 to 12 seconds with the metal book,
  longer for a higher level and a bigger body, and the `discover_time` share of that with the better books
  (`dino_books.tsv`). A hit holds it for 0.6 seconds. Another dino of a known kind is learned in a second when
  pinged (`learn_by_kind: false` in the rules makes every dino its own discovery).
- A discovered dino is reclaimed with one click (760 ms cast sync with `dino_motion`). Deploying it
  (820 ms cast sync) frees the slot at once.
- Book in hand: left click takes in the aimed tribe/own tame, right click sets down the dino the
  pages show (if the book carries it) onto the aimed ground rune, R turns to the next dino.
- The rune on the ground is cut into the real terrain and lit from inside: a seal ring of five stages by level
  (cut-offs 50/100/200/300), one of twelve sigils in its middle picked by species, coloured by the species'
  element (gold when Shiny). A dino not yet learned gets no seal. Nearby players see both active casts and the
  holder's throttled aim rune.
- When `spell-book.json` enables Dino Books, Ask 114's `dino_motion` (procedural hands, safe
  camera, stereo magic audio, real ARK species `USoundCue`s, and `fx_timeline` ground emitters)
  turns on automatically (Ask 124 set `DinoMotionSettings::default().enabled = true`). While
  `spell-book.json` is off or no show is active, both modules exit on a single atomic load.

## Nothing lost, nothing duplicated

A carried dino is one record per dino ID beside the engine's own save bytes (the cryopod's
`FARKDinoData`), in `spell-book-vault/` in the cluster directory. A record stays marked with the map
and process that changed the world until that map's world file is saved; a later process settles it
against the world it loaded.

- Offline crash rules: `blood-mods/dino-books/vault_tests.blood`.
- A book the Rust add-on wrote before this library took its place is read whole, and what the library writes that add-on
  read back: `records_tests.blood`.
- Real server capture & deploy proof: `tools/sim/scenarios/dino-books.ts` ran on isolated
  `testmap:dinobooks` (`TheIsland`, `-NoDinos`), discovering and storing a tamed Rex (`BIN=3331`
  bytes of `FARKDinoData`, `REC=OK`, `KNOWN=OK`), deploying it back after `DEPLOY_APPEAR_MS` with
  `TamedName`, `TargetingTeam`, and `ColorSetIndices` intact, reclaiming in 1094 ms without
  re-discovery, and redeploying again.

### The saddle and the inventory

`FARKDinoData` (`APrimalDinoCharacter::GetDinoData`) is the dino actor and its own subobjects. It does
not hold inventory items, so destroying a dino after it destroys the saddle and everything carried.
The book did exactly that until this was fixed: **a dino stored before then came out of the world
without its saddle and items, and its record names what it wore but cannot recreate it.** Anything
else that takes a dino out of a world and puts it back needs the same calls
(`ark_server_abi::dino_items`, order in `blood-mods/dino-books/pack.blood`):

| Step | ARK's function | Notes |
|---|---|---|
| Read what it wears | `EquippedItems`, then `UPrimalItem::GetItemBytes` | The whole `FItemNetInfo`: quality, stats, durability, skin, colours. Stock's cryopod does this for the saddle. |
| Take it off | `UPrimalInventoryComponent::RemoveItem` | Must come before the bag. |
| Bag the rest | `UPrimalInventoryComponent::BPDropInventoryDeposit(DestroyAtTime, -1)` | With worn items still on, it removes them too. It returns nothing: check what left. `UPrimalItem::CanDrop` false items stay, so keep their bytes. |
| Bag lifetime | `DestroyAtTime` = world time + 1800 s × the game mode's `UseCorpseLifeSpanMultiplier` | What `ServerUploadDino` passes. |
| Give it back | `UPrimalItem::CreateFromBytes`, `UPrimalInventoryComponent::AddItemObjectEx(item, bEquipItem)` | A fresh spawn has the species' default items: remove those of a saved class first. |
| Platform saddle | every `APrimalStructure` on it names the dino in `SaddleDino` | `SaddledStructures` is not reflected. A dino with anything built on it is not taken. |

Placing runs `InitDownloadedTamedDino`, which starts a new mating wait and rewrites `UploadedFromServerName`; the book
keeps both and puts them back (`put_back` in `server.blood`).

### What the save bytes leave out

`GetDinoData` writes only the fields marked for it (`UProperty::ShouldSerializeValue`, flag `CPF_SaveData`). A world
save writes more (`CPF_SaveGame`): the pregnancy and its egg, the orders, the tribe's ranks, whom it follows, its
paint, the kind of cuddle a baby asks for. `kept.blood` reads every field either of them writes, off the dino's own class and its own parts, whatever the species or mod, and
puts back what the game does not hold once it has made the dino again. What it leaves out is listed there by name with
the reason.

- **Whom it follows, and who follows it**, is found again by dino or survivor id. When the leader is still in a book,
  the follower waits and falls in as the leader is placed.
- **Paint** is a picture in the map's `ServerPaintingsCache`, not a field. The vault keeps a copy (`d/<id>.pnt`), so it
  comes along to another map.
- **Times** run on the map's clock. A mating wait and a pregnancy go on in the book, so a mother kept past her time gives
  birth when placed. A baby does not grow there, and what `STANDS_STILL` lists waits with it. On another map every time
  is moved to that map's clock.
- **Links to things that stay behind** come back only on the same map, and how it clung to a wall never does.
- Records written before this hold some orders and no pregnancy: those orders are put back, and that pregnancy starts over.
- `bash tools/mod-check.sh` stores and places one of every creature the server has with every saved field filled in,
  compares its whole save record, and prints each field that differs with the reason.

The book takes no dino with a rider, a passenger, a carried creature, or while it is carried. If the
bag cannot be made, or a saved saddle will not go back on, the dino stays where it was (world or book)
and the player is told. A store that fails leaves its record as `refused/<dino id>.json`.

## New files go live in place

New art, recipes, levels, weights or names in `dist/` reach a running map and the players on it with
no restart and no reconnect. Loading the package again would do nothing: the engine
(`ULinkerLoad::CreateExport`) finds the loaded object by name and keeps it. So
`helpers/game-toolkit/src/mod_reload.rs` loads the new files from a folder of their own and copies
each changed default onto the loaded classes and items, which keeps saves, learned engrams and
network IDs valid. The server runs it on `live-mod-reload.req` (`livemods/src/mod_reload.rs`) and
tells clients `modshown`; the client payload carries the same files (`modsync/builtin_reload.rs`).

A class whose shape changed (variables, functions, parent class, components) cannot be changed under
live objects: the whole update is refused, nothing is touched, and the answer names the class.

## Where it is

| Piece | Path |
|---|---|
| The server's half, on stock ARK and on ours | `blood-mods/dino-books/` (docs/blood-mods.md) |
| Rules, discovery clock | `rules.blood` |
| Files and crash rules | `vault.blood`, `records.blood`, `vault_tests.blood` |
| Saddle and inventory in and out | `pack.blood` |
| Timed shows, aim relay | `server.blood` |
| Stock ARK's answers to what it asks | `ark-render/crates/livemods/src/blood_mods/`, `games/evolved/ark-server-abi/src/dino_items.rs`, `dino_data.rs` |
| Settings, wire, Shiny/variant helpers | `helpers/ark-contracts/src/spell_book.rs` |
| The two pages, the runes | `ark-render/crates/ark-ui/src/spell_book/` (`pages.rs`, `rune.rs`) |
| Waking, page turns, the hands, where the pages are | `ark-render/crates/dino-motion/src/spell_book/` |
| Real creatures drawn offline | `ark-render/crates/ark-mesh-preview` |
| Three held book items + engrams + recipes | `ark-render/tools/mod/spell-book/mod.json` + deterministic bundle in `dist/` (id `999000095`, `WeapCompass_C`) |
| Held book models, textures, icons | `ark-render/tools/mod/spell-book/art/` (`books.py` builds, `cook.ts` cooks) |
| Auto-staged built-in mod (`999000095.mod`) | `ark-render/crates/ark-render/src/modsync/builtin_mods.rs` (Tiny + full-Steam `FSteamWorkshop` hooks), `installer/src/builtin_mods.rs` |
| New files shown in place, server and client | `helpers/game-toolkit/src/mod_reload.rs`, `ark-render/crates/livemods/src/mod_reload.rs`, `ark-render/crates/ark-render/src/modsync/builtin_reload.rs`, `blood/panel/follow.blood` |
| Client clicks, held book, aim rune, ground rune, `dino_motion` bridge | `ark-render/crates/ark-render/src/spell_book/` (`mod.rs`, `held_mesh.rs`, `stand.rs`, `seals.rs`, `world_fx.rs`) |
| Real-server proof scenario | `tools/sim/scenarios/dino-books.ts` |

`openark mod ui dinobook` renders the held book offline: the cooked mesh posed by the game's own pose code, with its
pages on it, for each tier, full, empty, waking and turning. It has no arms. It needs ARK's files for the paper and
the fonts, and pictures the sample dinos with ARK's saddle-slot heads (`UI/Empty_*Head_Icon`), because the species
icons the game reads are not in the free server's files.

## Crafting and inventory art

| Book | Unlock | Craft at | Icon |
|---|---|---|---|
| Metal | Level 25, 12 points | Smithy | Brown leather tome, iron corners, amber runes |
| Fabricator | Level 55, 24 points | Fabricator | Steel codex with green circuitry |
| Tek | Level 85, 40 points | Tek Replicator | Obsidian grimoire, gold corners, blue Tek light |

The earlier bundle registered all three engrams in `AdditionalEngramBlueprintClasses` but supplied no
`AdditionalStructureEngrams`. Stock ARK looks up the owning structure class when it fills a station's
crafting inventory. The bundle now adds each item's class to its corresponding structure.
The Tek Replicator remains gated by its stock Tekgram. The book uses a level-and-points engram.

The three icons in `ark-render/tools/mod/spell-book/icons/` are renders of the books and cook into separate
Texture2D packages. Hygiene and panel preflight check the cooked recipe links, station entries, and icon pixels.

## The held book

Each tier is a real skinned book. `art/books.py` (Blender) models and bakes it; `art/cook.ts` writes the mesh,
material and textures into `dist/`. The book items use stock's compass weapon, and the client
(`spell_book/held_mesh.rs`) swaps its GPS body for the book and hides the compass and map. The first-person mesh
carries stock's arm bones with the book under the right wrist, so stock's animations move hand and book together.

From the moment it is in hand `dino-motion/src/spell_book/` takes over both arms and the book. It wakes over 1.1 s:
up from the hip, shut, then open and tilted at the reader, with ARK's explorer-note sound. There it stays, a hand
under each cover, and every act starts and ends there. The pages are HUD triangles laid onto the paper's four
corners each frame, placed by the book mesh's own world transform: ARK's explorer-note page on the metal book, its
dark glass on the other two. R turns a leaf (0.45 s). The pages are hidden under menus, and the book stays open.

While learning its pages turn, claps shut when done, is offered to a dino being taken
back, and is drawn in and thrown open with the free hand casting when one is placed. The hands stay behind
the open pages; a test holds every finger joint and tip off them, and another keeps both hands in the
picture at every beat. The right hand grips the outer edge. The left is raised beside the pages drawing from
them, slaps down on the cover as it shuts, and is flung out palm first to cast, each with a turning seal of
script at the hand. These wrists may roll and bend further than the older cast scenes' (`max_roll`,
`max_bend`).

```bash
python art/books.py /tmp/books      # from ark-render/tools/mod/spell-book; needs bpy 4.5 and numpy
bun art/cook.ts /tmp/books && (cd .. && bun mod.ts build spell-book)
```

Not yet seen in the real game: the engine loading these meshes, their place on screen, whether the pages stay on
the paper while the survivor moves, how they read at night, the feel of waking and turning, and the third-person
book's angle. Others see a holder's book because the server says once a second who holds which tier.

## Learning

A dino is learned from its own symbol, ARK's species icon (`GetDinoEntryIcon`, so modded species have one), each
on a scrap of old paper in lamp light (`motes.rs` `circling`). How the species lives, from ARK's own
class flags, picks how it moves: flyers (`bIsFlyerDino`) beat at its sides like wings, water creatures
(`bIsWaterDino`) roll like a swimmer's back, meat eaters (`bIsCarnivore`) pounce in at the skin or coil up the body,
and the rest stamp down or turn as tilted rings. Its seed sets which of the two, its pace and its direction; each symbol leaves the line it came by. The level (stages 1 to 5) adds symbols and longer
lines, a small ring over the head from stage 4, and a larger symbol inking in above it. Progress brings more,
faster and brighter. At the end they draw together into one above the dino, which flashes and lifts away
(`learned`); a ping's quick reading is one band of five sweeping up. A pause dims it and says "Discovery paused".
Nothing is put on the ground and there is no progress figure. `openark mod ui dinobook-learning` shows six
species, `dinobook-learning-steps` one of them from start to finish.

## Pinging and the three books

A ping of a dino marks it for the tribe: brackets, who pinged and how far, nothing about the creature. With a book
in hand it also learns it (see Rules; a known kind is a band of its symbol sweeping up, a new one the full
reading) and writes it on its own page. A dino learned by anyone in the tribe (a survivor with no tribe keeps
their own), and any of the tribe's tames, shows a panel beside it when pinged by someone carrying a book. The Tek
book's ping reaches twice as far.

Which book shows what is one table, `helpers/ark-contracts/src/dino_books.tsv`. The server writes each viewer's
lines for their own book, so nothing a book does not show is sent to its player. `openark mod ui dinobook-card`
renders the panel as each book fills it.

## Where the numbers come from

`study.blood` reads them off the living dino when it is learned, with the server's own rates, and
keeps them in the vault's `study/` folder, so the pages can tell them when the dino is far away. Ping it again to
read it afresh.

- Taming: the species' food tables as `ConsumeInventoryFoodItem` uses them; the food named is the one that finishes
  soonest. Narcotics are what keeps it asleep that long.
- Arrows: its torpor over a crossbow's tranquilliser shot (157.5), less what the species resists. The Tek book adds
  the count for the best bow, crossbow or longneck you carry, at that weapon's damage. Body shots.
- Most health, stamina, weight and melee: every level still to give put into that one stat, after a tame at the
  effectiveness above for a wild one. The random bonus levels of a tame are not counted.

## Motes, landing and weight

`ark-ui/src/spell_book/motes.rs` draws the wisps, embers and sparks in stages: a path of motes from the
book to the aimed seal; wisps gathering over a placing
seal; as the dino lands (820 ms), a shock front racing along the ground, sparks and stock's large
ground-impact dust, a flare from the seal, cracks broken into the terrain (the `Impact` decal) and a jolt of
the camera; on the holder's own book, script rising off the pages, what is being read drawn in from the dino,
light gathering in the casting hand and a burst as the covers clap shut; and sparks streaming into the book when one is taken back. They are drawn on
the HUD after the game's own bloom, so each light carries a halo of its own; a trace from the eye hides what
a wall, the ground or a creature stands in front of (the holder's own hands are not traced). Each cast also
throws its colour over the ground (the `Pool` decal), hardest at the instant of landing.

## The ground seals

`art/runes.ts` draws each ring and sigil as strokes and cooks three textures from them: the cut stone with its
coverage, normals from the groove's depth, and the light in the bottom of the cut. The client
(`spell_book/seals.rs`) puts them on the terrain as deferred decals, instances of stock's Tek-ruin rune decal
(stone) and hunt-track decal (light), so they follow slopes and steps.

```bash
bun art/runes.ts && (cd .. && bun mod.ts build spell-book)   # from ark-render/tools/mod/spell-book
```

Not yet seen in the real game: how strong the light reads by day and night, and what the decals do to a dino
standing on them.

## Verified in real Windows `ShooterGame.exe` (`rig-2` vs isolated `dinobooks` testmap)

- `999000095.mod` validates and mounts cleanly via `-ForceModLoading` on Tiny with zero Steam Workshop errors (`local_fill=true -> v2 9E8A16BF5E9D24B48B9BAD6221DD08B0`).
- All three item and engram classes loaded in the original stock test pass.
- Held viewmodels use `WeapCompass_C`; stock's `WeapMap_C` covered ~45% of the screen with a blank Island map.
- Ground `?` aim rune fixed upright facing the player (`WorldGlyphProjector::project` negated `ly` to match `FlatProjector`), snapped to real terrain slope via downward `ECC_WEAPON` trace (`BookAimHit::Dino` carries `normal` + `yaw_deg`), smoothed (`14→28` segs, `0.105→0.072` width to remove miter seams), and client requests `spellbook list` automatically when `cfg enabled=1` arrives.
- `dino_motion` hooks (`RefreshBoneTransforms`, `UpdateCamera`) install cleanly on `cfg enabled=1`.
- **Automatic `999000095.mod` distribution (full Steam + Tiny):** Built the deterministic `999000095` bundle (`ark-render/tools/mod/spell-book/dist/`, timestamp `0n`, pinned by `uasset.test.ts`), embedded it in both `ark-render` (`modsync/builtin_mods.rs`, staged once on a background thread at boot and marked ready before any Steam/SteamCMD/CDN lookup) and `OpenARK.exe` (`installer/src/builtin_mods.rs`, staged on Perf/Stream installs and `copy_mods_to_tiny`/`install_missing`). Full Steam installs keep `-ForceModLoading` OFF; two targeted hooks on `FSteamWorkshop::IsSubscribedInSteam` and `FSteamWorkshop::UGC_GetItemInstallInfo` (verified in `ShooterGame.exe`) answer only for built-in ID `999000095` so stock Steam Workshop mods stay untouched.
- **Release builds green:** `liblivemods.so --release` built cleanly off-box (`24 MB`, `GLIBC_2.35`), Windows `ark_payload.dll` (`9.4 MB`) + `d3d11.dll` (`463 KB`) built cleanly in release mode, `dev-check` passed all 7 checks (API, perf, hygiene, tsc, bun-test, win-client, linux-server), `ark-ui` `spell_book` (12 passed), `ark-render` `spell_book` (4 passed) + `builtin_mods` (1 passed), and `installer` `builtin_mods` (1 passed).

## Still needed before pushing live to the 6 maps

- **Live focused-window / `rig-2` screenshot pass:** `rig-1` was leased by another active session (`t3/38bc663a`) holding the RTX 3070 `gpu-broker` FIFO during this run, so the live `ShooterGame.exe` capture pass for the upright rune yaw, the held pages and their dino icon, LMB/RMB/R, and `dino_motion` bones/audio/emitters was not executed yet (`exe_dir()/spellbook-test.cmd` is now wired for instant hidden-desktop replay once the GPU broker is free).
- **Live server rollout (approved by Jon, not finished).** All 6 maps run a `liblivemods.so` with Dino Books, and
  client payload v0.1.23 (which stages `999000095`) is published. Before `999000095` goes into the cluster mod list,
  the server needs the panel and `liblivemods.so` that keep `999000095` out of ARK's mod installer (which otherwise
  deletes `999000095.mod`) and read the world save from `SavedArks`. Then prove one handover keeps the `.mod`.
  A player without that client, including anyone on plain stock ARK, cannot join a map that lists the mod.
  Turn it on with `mods add 999000095` and `ark settings set DinoBooksEnabled on` (`ark settings undo` turns it
  off); the panel refuses both while the published client is older than v1023. Built-in mods are declared in
  `blood/panel/builtin_mods.blood`, and `openark hygiene-check` (`tools/mod-infra.ts`) fails on a Workshop path
  that does not leave them out, a guessed world save folder, or a feature switch `ark settings` cannot reach.
