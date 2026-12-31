# The scores, the lists and the recordings

One sentence a line, so that two changes rarely meet.

The primary measure of progress is each **by its own code** list (`ark-server-list` proven by `stock-answers`, and `ark-client-list` proven by `client-answers`).
The replayed recordings (`truth/score.ts` and `truth-pack/score.ts`) are only a regression alarm that a merge broke something, never the goal or the work queue.
Both accept `--help`/`-h` to print their options without reading recordings, building anything or creating caches; an unknown option or missing value exits 2 before any work starts.

## The server against the real one

How much of the real server the Blood server matches: `bun truth/score.ts` plays a recording or two of what your change touches, in under half a minute, and says what that lost against the score the merge queue keeps of trunk;
`--json` or `--base <commit>` is the full score, which replays 30 sessions of the real game on the real server (taming, building, crafting, storage, tribes, a boss, a mod's station and crafting at it, a four-minute stay, leaving and coming back, and coming back after the server saved and started again; played by our own rig from a script, as one survivor from saved worlds, all without our livemods add-on).
The second half of a session that comes back (`<scene>-take1-after`, whose `after.txt` names the first) is played on the same server, or on a new one started from what this server saved.
A player who closed their connection in the recording closes it here at the same moment, so the world goes on without them.
As many worlds and sessions play at once as the machine has cores and memory for.
`bun truth/record.ts stage <scene> ...` swaps a scene for its new recordings.
A replayed player joins a world that has been up as long as the recorded one had, and takes as long to load the map. Creatures roam by chance, so they shoot at a creature where it is, and walk up to one that is out of reach from the recorded spot; the places of those bent moves are not judged.
It answers each packet as late as the recorded player answered one sent then.
A session that loses packets on the scoring machine is played again (the score line says how many were); after three tries there is no score, only the reason.
The replay goes into this checkout's server and compares every message by feature: what the world shows, what it says about itself from first to last, where the player is at every move, and every value of every answer, decimals and items included.
Both sides are read by the field layouts the real server itself had in that recording (`net-layout.txt`), mods included, and what that recording never met by those of every recording ever made (`layouts.txt`).
What stock does the same way in every take has to match; where its takes differ, a build has to stay in the range they show.
A creature that stock itself sends off a floor and back again in one recording may end on any floor stock stands it on, not in the air: which one is last is only when the recording stopped.
How many of a thing there are is only asked where stock's takes of every scene agree on it.
Nothing extra is free: strangers, unreadable packets and calls stock never makes are features too, and a build that answers nothing right earns none of them.
`stage` refuses a pack that a fake server gets past (silent, junk-filled, wrong numbers, wrong files, standing still;
`truth/openark-server/src/fakes.rs`) or that stock answering sooner does not win outright.
A placed structure is matched by its class and where it stands, since the real server renumbers structures on every start.
`--why <text>` says what a feature still gets wrong, and `--json` prints every feature by family for HQ. It takes about 95 s on a GitHub runner once the source is built, more than the 15 s it should: the longest recordings set the time.
A score already kept is read back without waiting for whoever is scoring.
While you work on one family, `bun truth/score.ts --family <tribe|storage|building|state|...> [--server <your build>]` plays only its recordings beside anyone else's run and lists what differs (it is no score; most of its time is the server starting and playing).
`TRUTH_KEEP=1` keeps everything the server said, one message a line.
It checks every byte of the game files as it plays (each pack has its own folder, `OpenARK-accept/game-files/<id>`).
The recordings have every listed name and address taken out before they leave the PC and are kept in our private store (`tools/pack-store.ts`);
`truth/pack.json` holds only their hashes and the name they are stored as.
A new recording is judged against the other takes of its own scene (`tribe-take1`, `tribe-take2`), so adding one never drops an older check.
The recorded server's own `Game.ini` and `GameUserSettings.ini` are put in the scored server's save folder under `Config/LinuxServer/`, where ARK keeps them.
Pull requests run it on every server change and refuse one that loses a feature trunk matches.
The scorer is built from the checkout, from `truth/openark-server/` and the crates it reads the wire with (`games/evolved/ark-server-net/` and those below it).
All of that and `truth/` is locked in `door.json`: it changes only in a pull request of its own, titled `Scorer change`, which the queue plays and nobody has to sign.
The recorder also keeps recordings no builder is shown: `bun truth/record.ts held` says how many of those match and nothing else.
`openark-server-truth show <stock.jsonl> [<net-layout.txt>]` (built into `OpenARK-accept/truth/bin/`) prints a recording in full, one message a line
In a T3 box run `bash tools/server-box.sh` instead, with the same arguments: the first run fetches the recordings and the game files, and one after the recordings changed only what is missing or different (`boxReads` in `package.json` lets it read the recordings), and it holds itself to the memory the box has. It asks `truth/score.ts`'s own parser first, so `--help`/`-h` and invalid arguments exit before Rust setup, pack lookup, downloads or temp cleanup.

## Everything the real server does

Everything the real server does, and which of it the Blood server has: `blood run ark-server-list -- match [--missing] [--families] [--starts]`, from this checkout's source in under a second (it caches `blood lint --dead` spans under `/var/tmp/ark-server-list-dead` keyed by BLAKE3 of `blood --version` and all shipped server/bpvm/core/functions/mod-host files, so test-only edits skip the dead-code scan). `--starts` ranks the events nothing raises yet by how many scripts already proven equal to ARK's each would start, then by how many in all.
`bash tools/ark-server-list.sh` makes the list anew in under a minute from ARK's own program, decompiled code and cooked content (the first run fetches 17 GB).
Behaviour tree node classes are `tree node` entries, with how many creatures run each in `ark-server-list/tree-nodes.tsv`; a `/// @node BTTask_Wait UBTTask_Wait::ExecuteTask ...` line says our server runs a native class and which of ARK's functions prove it (`@node Blueprint` for the Blueprint ones).
[The tree report](server-list.md) lists what each class lacks, most creatures first. A creature behaviour or mind also needs every listed script in its package to run and match ARK.
A program makes it, never a hand: calls both ways by the flags they are registered with, values kept in step with clients (`GetLifetimeReplicatedProps`), timed updates (ticks and the function each timer fires), every creature, item, structure, buff, engram and so on with the values it sets that the server's code reads, each such value once (`setting`), and every Blueprint function the server runs; mods the same way, under `mods:`.
What no player can reach is left out by a rule read from the code (`content.blood`, `list.blood`), printed with its count and reason. A script that only scripts running in the player's own game reach is left out too, by the cooked call graph from `content.blood`; server and network events, bound and native events, and anything a kept script reaches stay. What only a player's own game ever runs is found by walking ARK's server program from where it starts (`reach.blood`): `stock-answers/server_calls.py` says what each function calls, with the class of the object at every call through a table as the symbol file keeps it, and leaves out the ways a dedicated server always turns away from. A script lacks a function only when it runs it: by a call, a delegate it binds or a timer it sets, and only one ARK registers or a script that counts.
After changing such a rule, `blood run ark-server-list -- relist <decompiled server folder> <server-types.txt> [<Content folder>]` puts the kept list under it in seconds, without ARK's 17 GB; it can only take away, so a rule that was too wide needs the list made anew. A rule about what a class's parents do leaves alone every class whose parents are not in the content folder it is given.
An entry is *missing*, *present but unproven*, or *exact*. A call or value is present when our code compares, sends or fills that name; a timed update when a `@derived` line cites the stock function; a creature or item when we read every value it sets; a script when a `/// @runs Class::Event` line where our server starts it says so (`@runs mods ...` when only a mod's, `... except AClass` for a class our server never puts in the world or starts on a line of its own), or a started server script reaches it through class- or interface-qualified cooked calls in `ark-server-list/script-targets.tsv` (ignoring broad C++ `/Script/` receivers and never walking through excluded scripts), and we have each native function it calls.
Write that line when you start another event.
Only the answers of ARK's own functions make an entry exact (`verdicts.tsv` for a call or timed update, `verdicts-by-value.tsv` for a thing and a setting, `replication-verdicts.tsv` for a replicated value, all written by `bash tools/stock-answers.sh`; the rule is in `docs/stock-answers.md`).
Present is never done.
`match --families` says which kinds the missing entries are of; it is not a way to share out work, since one cause (a start, a native call, a step the reader cannot read) holds up entries in many kinds at once;
`functions.tsv` orders ARK's functions by how many entries each decides.
After every merge `server-list.yml` adds the totals to the `whole-list` branch, which HQ shows on a line of its own. Before marking either list it fetches the `script-verdicts` branch, requires its `score.json`, `verdicts.tsv` and (for the client) `client-verdicts.tsv` evidence to be present, valid and non-empty, stages exactly that fetched evidence at the paths the matcher reads, and records the exact script source commit as `scriptCommit` in both list `score.json` files beside the list `commit`. A failed fetch or missing, invalid or empty required evidence fails the run without publishing.

## The client against the real one

How much of the real client the Blood client matches: `bun truth-pack/score.ts` builds our client, asks it for its numbers (`truth-probe`) and compares them with what stock handed its graphics card in the recording with what ARK's own functions give, and, for all of ARK's screens (`truth-pack/screens.txt`), with every element and value in ARK's own files.
Where every element of every screen goes was asked of ARK's own client program (`truth-pack/placed/record.ts`, about three minutes, no game started): its own constructors, `SlatePrepass` and `ArrangeChildren` run in the emulator of `stock-answers/`, on a glass of 1920 by 1080, with every text 100 by 20 (how large a text really is, is asked by itself: `client-answers/text_questions.py`). `placed.<screen>.<panel>` compares what one kind of panel does with what it holds, from the panel's own corner.
`functions.<ARK function>` asks our client what ARK's own function was asked (`client-answers/answers/`), with ARK's answers blanked out, and compares here: every answer has to be the same, a sum to a millionth. With `--base` both sides are judged by the base's answers.
No game, window, graphics card or picture.
It fetches the files it reads (`tools/client-score-files.txt`) from ARK's free dedicated server, and takes about a minute the first time in a T3 box.
`--why <word>` shows both values, `--json` is for programs, and every score ends with what is not judged yet

## Everything the real client does

Run `blood run ark-client-list -- match [--missing [family]]` to see what the Blood client has on the whole list.
`bash tools/ark-client-list.sh` makes the list anew in half a minute from ARK's own program, code and content; the first run reads all of ARK's content (16 GB, free with its server) and takes about a quarter of an hour, in steps it carries on from when stopped.
A family (`families.blood`) is what the functions the engine starts every frame lead to in the machine code: camera, sky, clouds (trueSKY's own library), animation, particles, sound, HUD, widgets, screens, movement, player, network, reading files, drawing, and the shaders they ask for; calls and values on the wire come from their registrations.
A function is left out too when no code a player's game can run calls it. `stock-answers/client_reach.py` walks ARK's client from its start, with the class at each call through a table, and stops at what only the editor, phones or developers use; `ark-client-list/unreached.tsv` holds what it never came to. A doubt counts as reached. It judges functions, never the messages between server and player. About 120 it does not reach were proven already: those stay on the list and count.

The content families (`ark-client-list/kinds/`, their parts in `ark-client-list/parts/`) are every material, particle system, sound, animation, mesh and cooked screen, with the kinds of parts each is made of. One is left out when no map, no game data and nothing in the program leads to it.
What only phones, headsets, the editor or a developer's view uses is left out, with its reason.

The `script` family includes both shared events and scripts specific to a player. Run `bash tools/ark-client-list.sh scripts` to rebuild just that family, optionally followed by the cooked Content directories. The server and client share the cooked reader, package inventory and compact names and calls format. The client runs ShooterGame.exe's registrations and checks its own code and symbols for event senders. It follows bindings, animation, replication, input, timelines, the view and calls from reachable scripts. For virtual calls resolved only by name it keeps all possible targets. Calls in a shared event body count for each event that runs the body.

`blood run ark-client-list -- audit-scripts` checks both lists and the individual reasons in `ark-client-list/script-omissions.tsv`. Every mark runs this check too. The totals include empty graphs and shared bodies and must agree separately for ARK and each mod. A server-only script that vanishes from the server list fails the check.

`blood run ark-client-list -- match --missing script` prints package and function together. A client script stays missing until the shipped client starts that exact function. The scorer reads `@runs Class::Event` or `@runs /Game/Package::Event` at dispatch sites in the shipped client. For `AActor::RepNotifyFunc` the client decoder must also identify the property and callback on that exact package in `ark-client-list/script-bindings.tsv`. A name starting with `OnRep_` proves nothing by itself. Network events need the actor channel dispatch and a decodable client or multicast slot on the implementing package in `ark-client-list/script-calls.tsv`. Server requests cannot supply a start. Animation starts need a dispatch and a row in `ark-client-list/script-meshes.tsv` linking a client actor, its component, the animation package and the implementing method. Only a character’s primary mesh can start the named montage callbacks through this route. A flagged montage callback also needs the corresponding dispatch, a matching flag from the cooked defaults and an implementation in the character’s class hierarchy. State marks that a survivor sends to equipment cannot count for the survivor. Input also needs a default control that the window can deliver to the controlled pawn in `ark-client-list/script-inputs.tsv`. A widget needs an actual HUD or inventory mount and the implementation the class uses in `ark-client-list/script-widgets.tsv`. Multiple mounts of the same constructor count once. The scorer follows only cooked calls resolved by class or interface in `ark-server-list/script-targets.tsv`, and only through entries on the client's list. An exact comparison for the same package and function in `script-verdicts` proves a reached script. A row in `client-verdicts.tsv` supersedes the shared row in `verdicts.tsv`, including a difference or an unfinished run. Unreached scripts stay missing even if their comparisons were exact. The older animation package checks remain separate.

An entry is present when a comment of shipped client code cites the stock function (`@derived Class::Function`) or shader, or the code names the call or value: cite what you port. A piece of content is present when the client's code names every kind of part in it.
Present is never proven: an entry is exact only when every answer ARK's own function gave equals ours (`bash tools/client-answers.sh`, then `match`).
`bash tools/client-list.sh` does both and names only the entries your change moved against trunk: newly there, newly exact or lost.
The newest trunk is marked at most every ten minutes (`server-list.yml`): the totals and the marks are on the `client-list` branch. That publication also carries `coverage.json`, a separate summary of exact non-script client-list keys joined to `client-answers/verdicts.tsv` on the inputs that were asked. It counts functions whose reached count is below total separately for `basicBlocks` and for native frame `entryPlusEdges`, never sums unlike units, excludes conflicting or missing figures, and reports those as unknown. Partial coverage means not every path was reached, not that the function is wrong.
`build` names every function our code cites that the list lacks: then the list is too short.

## Recording the real game

Only the recorder starts the real ARK: `bun truth/record.ts stock open <scene>`, `join`, `play`, `close` records the real server and game, hidden, on a throwaway copy of the pack's world or of the one the scene names (`truth/scenes/` holds what is played, a `prepare-<world>` scene and `keep <world>` make another world to start from;
`again` has the player leave and come back, `take <scene>...` does all of it for each scene in turn, and `quit` closes the game after the last one), and refuses while Jon has a game open;
`client up|restart|ab|capture` starts the hidden rig game;
`cut` puts a session in the pack;
`stage` takes the people out, checks it and names it in `truth/pack.json`, and `bun tools/pack-store.ts push` stores it.
`stage scorer` checks a changed scorer on the recordings as they are, in any box, and stores nothing

## One server feature, between scores

Look into one server feature between scores from a kept recording of the Blood server: `bun tools/accept/replay.ts run <corpus> [<feature>...] --bin <server> [--until <tick>] [--grep <regex>]` (no game; a short feature takes ~20 s, 15 s of it loading TheIsland; four run at once).
Run the build before your change with `--bless` first: every later run then says which channels send the client something different (two runs of one build send the same bytes).
A recording also keeps what the live server sent and each tick's clock, so every replay says whether it sends exactly what the live run sent.
`replay.ts query <corpus> <regex>` answers from the last run with no server, in under a second.
It checks what the server decides and sends, not what the client draws.
The server's cooked content is copied once into `%LOCALAPPDATA%\OpenARK-accept\server-content`; a recording holds player names, so it stays out of Git.
A feature with no recording is added as a scene for `truth/record.ts`

## Rig slots

Rig slots are thin overlays of the Tiny folder (hardlinks; junctions when the rig is on another drive), in `OPENARK_ACCEPT_RIG`, else `V:\OpenARK-accept` if that folder exists, else `%LOCALAPPDATA%\OpenARK-accept`.
`prepare`/`install` prune day-old dumps and logs and fail a slot holding over 2 GiB of its own files; the shared stream cache starts empty and is dropped past 8 GiB
