# Blood server stock RPC climb, 2026-12-25

**185 of 338 stock server calls are dispatched** (was recorded as 110). All on `main`.

## Not done, not proven

- **No stock client has used anything below.** Every proof is a headless client speaking the stock
  protocol to the Blood server.
- **Structure radial menus and cryopods were not touched.** Auto and heavy turret settings already
  worked before this climb.
- **The new saved data has never been read by a stock server.** Order groups, hotbar defaults and
  custom folders use the property names and layouts in the stock debug symbols; no real save holding
  them was available to compare.
- Alliances, wars and government settings are kept and shown but change nothing in the world. Rank
  groups gate only inviting, removing members and demolishing.
- Aiming is shown to other players but does not slow movement on the server.
- Text on items and signs, the bad-word filter and folders on the Ark data screen are not built.
- The ARK data screen only works on a cluster.

## What works now

- Tribes: rank groups, government settings, alliances and wars, saved in the tribe file.
- Dino order groups and hotbar defaults survive a server restart (survivor profile).
- Custom inventory folders (saved in the world file), folder-limited transfer all and drop all.
- Naming a tame from the text box, holstering to bare hands, repeated radial picks, aiming.

## Explorer notes

The six made-up notes are gone. The server reads The Island's note chests, the note list and both XP
buffs from the cooked files and answers the stock unlock call. Not done: other maps, chest visuals.

## Attachments and skins

Guns take their cooked attachments, items take skins, and both come off again. Other players do not
see them and no stock client has used any of it.

## Dyes and paint

Load a dye onto a paintbrush and paint your tribe's creatures and buildings; armour and weapons take
dyes too. Colours save and travel. Painted pictures (canvas uploads) are not built, other players do
not see dyed armour, and no stock client has used it.

## Charging

Riders of creatures that can charge (Pachy, Doedicurus and the rest of the cooked list) start and stop
it, spend stamina and ram what is in the way. No knock-back; no stock client has used it.

## Family lines

Bred creatures remember their parents and grandparents for the ancestors screen, and take their
colours from them. Lines read back from our own saves; a stock server has never read them.

## Survivor looks

Body colours and body sliders from the creation screen are kept and saved. Female characters are still
shown with the male body, and hair and beard styles are not kept.

## Wild levels

Wild dinos used to have level-1 health, stamina and weight whatever their level said, with made-up
point counts behind them. They now roll the level from `DinoBaseLevelWeightEntries` and spend one
point per level as `UPrimalCharacterStatusComponent::SetBaseLevel` does (`level_stats.blood`).
Hatching uses the same arithmetic, which also fixes a hatchling of a loaded species getting 0.2
health per inherited point instead of 20 percent. Dinos already in a save keep the stats they were
saved with. Wild speed points raise nothing, as cooked.

## Flyers and small verbs

Landing a flyer now works the stock way: the server names the spot, the rider's client flies down and
reports back. Before this it simply dropped. No stock client has flown one. A survivor can also relieve
themselves.

The chainsaw and flamethrower burn fuel and do damage. Whether they can be learned on The Island was
not checked.

## Manned turrets

Ballista, catapult, minigun and rocket turrets can be placed, crewed and fired. Reload timing between
shots is only the fire interval, so a ballista shoots faster than stock would let it, and how a stock
client behaves in the seat is unproven.

## Menu picks (not counted: they arrive on one call the server already handled)

- A tame's menu: follow distance, targeting range, wandering, mating, ignore whistles, ignore ally
  look, attack conscious only, collect items, disable harvesting, copy to others of the class within
  100 m, unclaim and claim. Saved with the dino and pushed to stock clients.
- Ignore ally look, collect items and targeting range are kept and shown but change nothing yet. Tribe
  rank pet orders, neuter, baby care and turret mode picks are not handled.
- "Copy settings to all turrets" works; the PIN-filtered variants and the result message do not.
- Turret settings and other one-byte values in a stock save were read as their defaults. Fixed.

## Dragging

A survivor can drag a knocked-out creature, a body or a logged-off sleeper (cooked weights, PvE and war
rules). The target is the nearest in reach, not the one looked at, and no stock client has seen it.

## ARK data screen

Items and tames go up, are listed with the limits, and come back, over the stock calls. Uploads never
expire here. A blueprint used to come back from any cluster transfer as the real item; fixed.

Also: "drop all not ready for upload", and the tribe manager's list of creatures being tamed (without
the species icon).

Characters go up and come down too, leaving no body. Uploading a character with our older command
used to leave the levelled survivor to rejoin with, so it existed twice; fixed.

## The count

- 59 calls are new: 5 GPS and compass views, 1 creature attack animation, 8 manned turrets and their seat, 5 chainsaw and flamethrower, 2 flyer landing, 1 relieving yourself, 1 spawn points after travel, 6 character transfer, 2 taming list, 1 drop-not-uploadable, 6 ARK data (a seventh, tame download, was already counted though only our own
  command reached it), 1 drag, 12 tribe governance, 4 folder and text box, 4 small survivor calls.
- 5 already worked and had been left out of the old count (two weapon calls, tribe ownership
  transfer, and a 2-call arithmetic slip).
- `docs/blood-ark-server-gaps.md` lists the 73 still missing that matter for play; 91 more are
  admin, spectator, voice, mission and ship calls.

## Fixed on the way

- The order group refresh request took an argument stock does not send, so a real request would not
  have decoded.
- A cleared tame name was not written to the world save.

## Proof

One wire test per family (`tribe_wire_tests`, `mount_wire_tests` with a restart,
`inventory_wire_tests` with a world reload), `blood check`, and the stock layout fingerprints, all
passing at each landing.

## Next

Paint, skins and item use, then structures and the rider verbs.
