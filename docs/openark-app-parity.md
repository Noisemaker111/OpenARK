# Desktop app: what stands between it and release v0.1.20

The Blood app (`openark-blood-ui/`) replaces `OpenARK.exe` v0.1.20 once every row here is closed. Publishing is Jon's call and is not on the list.
The list comes from reading `git show v0.1.20:installer/src/` against trunk. Remove a row in the pull request that closes it.

## Missing from the old app

| Gap | What the player loses |
|---|---|
| App crash message box; Tiny setup as a join stage | A crash is announced at the next start; a join shows nothing about Tiny setup. |
| Workshop mod download and install, join-time fetch, copy into Tiny | Mods can be browsed, not installed. |
| Commands, `mcp`, legacy flags | `join`, `servers`, `mods`, `game *` and the rest are gone; `--game ase` exits without a window. |
| Close-ARK guard on Install, Repair and Uninstall | Uninstall can fail on a locked DLL after removing some files. |
| "Restart Steam once before launching" | Launch options written while Steam runs are not picked up. |
| Join while ARK is already running | The old app sent the join into the running game. |
| `-arkoffline` on an offline launch | Offline play does not start offline. |
| "Updated to vX" after the self-restart | No confirmation that an update happened. |
| Sync status on the home page (Synced, behind, needs repair) with a Sync button | Only Settings shows it. |
| Ctrl+V in server search, Ctrl+A in the password box | Paste and select-all do nothing. |
| List keys (arrows, PageUp/Down, Home/End, wheel, `/` and Tab to search), double-click to join | The server list is mouse and page buttons only. |
| "Played <date>" on server rows | Rows only say "Recent". |
| Blank password submit when server status is unknown | The prompt refuses it. |
| Remove Tiny wording (size, Steam game and saves untouched), Tiny walkthrough end notes | The player is not told what stays. |
| Steam library hero art background | Plain background. |
| Crash pop-up as the app dies (announced at next start only), Tiny setup as a join step | Less is shown at the moment it happens. |

## Fix in the new app

| Gap | What the player sees |
|---|---|
| Esc on a main page quits without asking, and stops a server being hosted | A stray key closes everything. |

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
