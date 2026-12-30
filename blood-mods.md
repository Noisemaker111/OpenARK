# Mods in Blood

A mod's code is one Blood package, built once per system as a library. Everything that runs the mod loads that library:
our Blood server, our Blood client, and, for players on stock ARK, the add-ons inside their game and server. There is no
second copy for a preview, so what works in Mod Studio's local world is the code players get.

| Who loads it | State |
|---|---|
| Our server (`--mod-library`, `--mod-folder`; `blood-ark-server/mod_host.blood`) | Runs Dino Books and the map |
| Our client (`--mod-library`; `blood-ark-client/mod_client.blood`) | Runs Dino Books' keys, clicks, messages and pages. It draws the pages where the book holds them, and says what is on them (`get:mod.shows`); the book itself, the hands and its sounds are not there yet. It runs the map the same way (`docs/map.md`). Several mods show at once, the first one's pages undermost; a key or a click goes to the first that takes it |
| The stock server's add-on (`ark-render/crates/livemods/src/blood_mods/`) | Runs Dino Books. Its `build.rs` builds the library into the add-on, so the two are one file and go live together. An event that goes wrong is stopped, said in the log, and the mod starts over; five in a row switch it off until the next build |
| The stock client's add-on (the payload) | Not yet: it still draws and clicks with the Rust Dino Books, and speaks the same lines |

Server and client load the same file. A mod tells them apart by what it is told: only a client sends `frame`.

## The library

`cd blood-mods/<mod> && blood build --emit cdylib -o <file>`. It exports `mod_v1` and four functions
(`blood-ark-client/mod-host/library.blood` loads them):

- `mod_open(kept) -> me`: starts it, with what the last build handed over.
- `mod_tell(me, ask, host, event)`: something happened. While it runs it may ask.
- `mod_keep(me, mut kept) -> size`: what the next build should know.
- `mod_close(me)`.

A saved change is a new build of the library: the host sees the newer file within 50 ms and goes on with it, in a running
world. Words between the two are a `u32` count, then for each a `u32` length and its bytes.

Events on the server: `tick`, and `say <player> <line>` for each line a survivor's game sends the mod (`arkmods ...` on
ARK's console call).

Events on a client: `frame <seconds>`, `hear <line>` for each line the server's half sends this survivor, `press <key>`
and `click left` or `click right`.

## What a mod may ask

By ARK's own names, so the same question works in the real game. `Game.read`, `Game.each`, `Game.ask` and `Game.tell`
in `blood-mods/mod/game.blood`. An answer is JSON; what the game does not have is `null`, never a made-up value, and our
server names it as not ARK yet.

| Question | Answer |
|---|---|
| `get <object> <name>...` | One value for each name |
| `each creatures` / `tames` / `players` / `items <object>` `<name>...` | For each: the object, then its values. `tames` is every creature of a survivor or a tribe: ask for those where they will do, for a full map has twenty thousand wild ones |
| `each bags @items @at @lasts` | The bags on the ground (our server only) |
| `set <object> <name> <json>` | |
| `clock`, `place`, `saved` | The times; the map, this run, its own folder, the cluster's; when the world was last saved |
| `tell <player> <text>` | A line to that survivor's half of the mod |
| `allied <team> <team>` | `true` or `false` |
| `item_bytes <item>`, `item_take <item>`, `item_give <object> <bytes> worn` or `carried` | |
| `drop_bag <object> <seconds>` | What it carries goes in a bag on the ground |
| `capture <creature>`, `destroy <creature>`, `spawn <class> <x,y,z> <yaw> <player> <bytes> <name> <name in map>` | |
| `saved_fields <creature>` | All a world save writes of it and of its own parts, four words each: the part (`""` for itself), the field, what it holds, what its class starts it as (`""` when the server does not know) |
| `put <creature> <part> <field> <value>` | Such a value back. A link to something that is not in this world is refused |
| `call <creature> <part> <function> <Name=value>...` | One of ARK's own functions, such as `SetFlight` or `RescaleAllStats` |
| `painting <creature>`, `picture <id>`, `paint <creature> <id> <revision> <picture>` | The number and revision of its paint, or nothing; the picture of that number as the map's last save wrote it, `""` for none; paints it, putting the picture among this map's when one is given |
| `engram <class> <level> <points> <item class> <item name>` | |

A saved value says what it is: `{"Bool":true}`, `Int`, `UInt`, `Real`, `Text`, `Moment` (a time on the map's clock), `Class`
(a path), `Dino` or `Survivor` (an id), `Placed` (`name` and `class` of something standing in the world), `List`, `Fields`
(`[name, value]` each), `"Nothing"`, or `Left` with why it cannot be kept.

Objects: `creature:<id>`, `player:<id>`, `item:<owner>:<id>`, `class:<path>`, `rules` (the server's rates).
`MyCharacterStatusComponent.` reaches into a creature's stats. In a class, `Name[2]` is one of a fixed list,
`Name.Field` reaches into a struct, `#` counts a list and `@parents` lists what it comes from. Names that start with `@`
are answers ARK keeps in no single property: `@id @class @path @at @yaw @team @worn @can_drop @built_on @weapon_damage`,
and of a survivor `@steam @admin @riding`.

On a client a mod asks other things:

| Question | Answer |
|---|---|
| `here` | The map as ARK names it, the survivor's feet, the way they look and their team |
| `hand` | The class of the item in the survivor's hand, or `nothing` |
| `aim <reach>` | What they look at: `ground <place> <up> <yaw>`, `creature <id> <feet> 0,0,1 <yaw>`, or `nothing <feet> 0,0,1 <yaw>` |
| `send <line>` | A line to the server's half |
| `show <mark>...` | What is on its pages from now on |
| `book open <tier>`, `book shut <tier>`, `sound <cue> <pitch>`, `took` | |

A page is 600 by 800 unless it says otherwise. Its marks, drawn in order, one per line: `page <corner> <corner> <corner> <corner> [<wide> <tall>]`
(where it is held: its corners as the reader sees them, top left first and clockwise, each `forward,right,up` of the eye in
centimetres; what follows is on it),
`wash x y w h rgb a rgb a down|across`, `picture x y w h u0 v0 u1 v1 rgb a <path>` (`icon:<class path>` is the species' own, as ARK's `GetDinoEntryIcon` finds it),
`ink` with the same words (the picture multiplied onto what is under it), `shape over|ink|light rgb a <path or -> x,y,u,v...` (any
outline that can be seen whole from its first point, cut out of a picture or of one colour, laid over, multiplied or added),
`text x y size rgb a left|middle|right title|label|value <words>` and `notice <text>`.

Try the server's on the running world: `bash tools/world.sh do "server:get|creature:{Raptor}|TamedName|@at"`.

## A mod in the local world

Its `mod.json` names the package (`"library": "blood-mods/dino-books"`); a mod that is only code needs none and is called by its
folder (`map`). Several run together with a + between: `bash tools/world.sh "dino books+map"`. The world builds it, starts the server with it
and gives it the settings in its `actions.json`. Started without steps it stays up: save a file of the
mod and the world runs it, about a second later (0.8 s of that is the build). A change that does not build is explained and
the last build goes on. What the mod held in memory goes over through `mod_keep`. `bash blood-mods/dino-books/world_test.sh` is the example: it stores and
places a dino as a survivor would and checks that nothing was lost.

## What it must not lose

`actions.json` beside the package says what the mod can be asked to do and what each of those does.
`bash tools/mod-check.sh` builds the library, does all of it in a small real world and compares everything there before and
after (`docs/mod-check.md`). A mod that loses, changes or copies something it does not say is not merged or packed.
