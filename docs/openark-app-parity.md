# Desktop app: what stands between it and release v0.1.20

The Blood app (`openark-blood-ui/`) replaces `OpenARK.exe` v0.1.20 once every row here is closed. Publishing is Jon's call and is not on the list.
The list comes from reading `git show v0.1.20:installer/src/` against trunk. Remove a row in the pull request that closes it.

## Missing from the old app

| Gap | What the player loses |
|---|---|
| Commands, `mcp`, legacy flags | `join`, `servers`, `game *` and the rest are gone; `--game ase` exits without a window. |
| Join while ARK is already running | The old app sent the join into the running game. |

## Mod Studio

| Gap | Needs |
|---|---|
| Dropped assets: layered materials are approximate, dino colour sets are not applied, pieces that hide every mesh until script runs are refused | `blood-ark-client` drop path |
| Only The Island opens | `blood-ark-client`: map loading and a camera per map, mod and DLC maps |
| Live window has no asset drop, HUD or inventory | `blood-ark-client` |
| A held weapon only draws when connected to a server | `blood-ark-client` |
| First render takes 54 s and 4.8 GB | `blood-ark-client` |
| `blood-ark-client` locks Blood 0.0.19, which has no Windows build; packaging rewrites the pins in a scratch copy | `blood-ark-client` lock moved to 0.0.21 |

## Built but never tried as a player would

No real ARK join with the game status screen, no join into a running ARK, no live swap into a running game, no upgrade from an installed v0.1.20, no client download from a release, and the folder picker was never opened.
