# Desktop app: what stands between it and release v0.1.20

The Blood app (`openark-blood-ui/`) replaces `OpenARK.exe` v0.1.20 once every row here is closed. Publishing is Jon's call and is not on the list.
The list comes from reading `git show v0.1.20:installer/src/` against trunk. Remove a row in the pull request that closes it.

## Mod Studio

| Gap | Needs |
|---|---|
| Dropped assets: layered materials are approximate, dino colour sets are not applied, pieces that hide every mesh until script runs are refused | `blood-ark-client` drop path |
| Only The Island opens | `blood-ark-client`: map loading and a camera per map, mod and DLC maps |
| Live window has no asset drop, HUD or inventory | `blood-ark-client` |
| A held weapon only draws when connected to a server | `blood-ark-client` |
| A place never drawn before still takes long once (11 s for one patch, about a minute for the full view); after that a start takes about 10 s on the processor alone. Client and server together hold 944 MB through the Dino Books test and 1.3 GB once pictures are taken (`MEMORY` at the end of a run), against targets of under 10 s and 1 GB. About 260 MB of a run with pictures is the software renderer itself; next to shrink are the creatures, uploaded whole for each of their parts, and the server | `blood-ark-client` |
| `blood-ark-client` locks Blood 0.0.19, which has no Windows build; packaging rewrites the pins in a scratch copy | `blood-ark-client` lock moved to 0.0.21 |

## Never tried in the real game

What only a real ARK can show: a join with the game status screen, a join into a running ARK, and a live swap into a running game.

The rest was driven in the real window on Windows: updating from v0.1.20 and to a next version, the client download, the folder picker, downloads that are cut, damaged or missing, no internet, a full disk, folders it may not write, closing and reopening at a bad moment, two copies. What had been broken stays in the build's gate (`openark-blood-ui/player-check.ps1`).
