# An evening on The Island

The question is whether a stock player can join a Blood server and play through a restart.
The tables below are leads from the 28 December 2026 review. They earn no passes.

- [Evening](evening.tsv) lists 250 candidates found by following up to three direct calls from the stock functions for ordinary play. A mention can belong to a different object or a branch the player never takes. Indirect calls can be missing.
- [Fields](fields.tsv) orders 162 properties by how many more objects would have all their property names accounted for. Only comparing what those properties do can prove behavior.
- [Gaps](gaps.tsv) groups the missing entries of the two whole lists at the time of the review. A partially checked entry is included in built and unproven.
- [Starts](starts.tsv) counts player starts by the map's region names. The server and the comparison must get their points from the map.

The evening counts a step only when a headless client sends the real protocol through the small world and the complete result agrees with ARK's own functions. A step with missing inputs, unanswered calls or only a partial comparison stays open. A recording cannot supply an answer.

## Scoring

Run `bash tools/playable.sh` from a checkout. The [published score](https://github.com/Noisemaker111/OpenARK/blob/playable/score.json) comes from `bash tools/playable.sh --publish` on clean main. Only step names, statuses, counts and the source revision go there.

Start the publisher at the current tip of main and leave the checkout clean through both sessions. If other work merges meanwhile, the result names the exact revision that was tested. That revision must still be on main and must be at least as recent as the last published result.

[The ordered list](../../playable/evening.py) names the observations needed for each action. Two fresh sessions must agree with stock. When either run stops, later steps cannot pass. The first step that has no live comparison is unasked. A step whose driver returns only some of the requested observations cannot pass. A result for spawning must cover all twelve regions. The driver must get its expected cases from ARK and its observed results from the headless client in the same session. Unit tests of the tally never feed the published result.

## Joining

An ordinary Join sends zero in the transferring survivor ID field. A nonzero value asks ARK to transfer that survivor. On a loaded map a fresh stock-protocol account gets the HUD before the creation screen and has no pawn. Its controller gets a spectator view until possession and receives its voice account name at the end of login. The server waits for the player to make a survivor before it saves a profile. An uploaded survivor can still be downloaded, and an existing profile without a body gets the respawn screen. The loopback test in [protocol_tests.blood](../../blood-ark-server/protocol_tests.blood) checks the creation message on the wire. It does not establish agreement for the rest of the join.

[The login comparison](../../playable/stock_login.py) feeds the client's Hello, Login and Netspeed payloads to ARK's control handler in the emulator. It uses the real project and URL settings, the cooked default game mode, and the stock seasonal event calculation for today's UTC date. The clock may produce any eight-digit hexadecimal challenge. The local world has no online service. The comparison checks the sequence and content of challenge, event and welcome, then keeps the same connection for Join. These messages alone cannot pass the step.

[The join driver](../../playable/step_01.py) starts the named headless client test for a fresh run and feeds the same Join bytes to [the server image](../../playable/stock_join.py). It checks control bytes, the controller and state classes, player and account identities, ownership, roles, the initial survivor fields and all ordered controller calls through the creation screen. An unexpected call or a missing region leaves Join open. Each distinct opening exchange is asked once within the run. All twelve real replies are compared.

Run with the Python environment from [stock answers](../stock-answers.md), `ARK_DIR` pointing at the server image and symbols and `ARK_CONTENT` at the cooked content. The world uses the Island map, project and engine configuration, game data, game mode, player controller, camera, HUD and structure placer classes. The stock reader needs the same cooked files as the Blood client. There is no external voice or account connection.

## Spawn points

The server reads each PlayerStart's region and root transform while loading the map. A bounded world only keeps starts inside its patch. Character creation, downloads and respawns without a bed use those points. A missing region cannot silently send a player to a different beach.

The server test in [player_starts_tests.blood](../../blood-ark-server/player_starts_tests.blood) walks every draw on the empty Island. It does not prove the evening step. Occupied starts, the history of earlier starts, and the positions a client receives need separate checks.

[The local client](../../blood-ark-server/island_evening.blood) requests creation over UDP and reads the new pawn and possession from the server's replies. [The stock chooser](../../playable/stock_starts.py) draws every first start in the unoccupied world, then runs ARK's position and facing codecs. Compare the decoded float bits. The stock reader multiplies by a rounded reciprocal, so dividing by the scale can miss even when the encoded integer was right.

For local comparison the client reports each control reply and the creation request with their exact bit lengths. At creation it reads all ten dino order groups on the player state before the pawn arrives. It also reads the account and first-spawn flag from the player state, bandwidth and voice from the controller, and both camera turns following possession. Only the score goes on the published branch. The raw messages stay local.

The login account exists before character creation. Until the player submits a valid choice, the player state has no survivor ID or personal team. The character name still has the default from the stock constructor. On creation the server sends the identity fields together, stores the name, sex and region on the new profile, and gives the client its pawn. The first-spawn notice names that pawn before the tribe request clears and possession begins. The player state still has its previous spawn history at this point. The headless client reports both sides of that transition. It starts from the client copy of each actor and reports roles in server order.

[Character creation](../../playable/stock_creation.py) reads the branch and length of each live player-state request with the stock bit reader. The stock configuration converter and game mode validate the fields, including the selected region. This is the input to the spawn comparison. A valid request alone earns no pass.

The stock profile writer uses the game's own tagged serialization. The comparison lays out the cooked player data class before trying any region. Otherwise restoring the first trial can undo the class size while leaving the layout cached. [The profile environment](../../playable/stock_profile.py) supplies the fields the mod checker found in registration code, their offsets from the Windows symbols, and an in-memory destination for the write tasks. Property names must use the built-in numbers from the symbol file or ARK omits part of the tag. A successful write alone does not prove possession or a restart.

[The stock spawn driver](../../playable/stock_pawn.py) continues the same controller and state through the creation request, profile write, start selection, inventory initialization and possession. It reads the component templates for both player classes and runs the gameplay registrations without starting rendering or physics threads. The real item classes, their parents, inventory limits and game data overrides must be present, even when an override only applies to a different map. Missing data or an unexpected client call stops the comparison. Running this driver alone cannot pass the step.

A new character draws a permanent ID with the stock bounded PCG draw. The fresh server seeds the stream from the clock and the first account instead of process addresses. An ID belonging to a profile, a tribe member or a sleeping survivor forces another draw. The character keeps the result on its profile and uses it as its personal team. An account with an existing profile keeps its previous number.

The creation request exercises all 22 sliders and leaves the three selectable colours for the game to choose. ARK checks the squared red, green and blue channels of each colour. For an almost black choice, it uses the number of entries in the corresponding body, hair or eye list, then reads that index from the body list. The fourth colour passes through. The client reads all 38 values back from the new pawn.
