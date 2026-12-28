# Release v0.4.14: what goes live

Nothing here is live yet. **Jon says "release" and it all goes out at once.** Today players have v0.1.26 in ARK and v0.1.20 of the app. This page is about build v0.4.14 and nothing merged after it.

**Eggs:** hatching goes to 120x. You had 40x and asked for three times faster; 120x is what is saved now.

## What players will notice

### The map

- Opening the map raises an old sheet of ARK's own paper in both hands, with ARK's map sounds; closing lowers it. No glass, no row of buttons on top. In third person or riding it comes up without hands.
- Each resource has its own mark and colour, and marks do not lie on top of each other.
- It shows where the real wild dinos are right now, by species, instead of guessed spawn zones.
- Explorer notes they already have are faded. Things under ground or in caves are grey.
- The minimap and the quick look (hold M) are the same paper.

| | Before | After |
|---|---|---|
| Resources | ![](https://raw.githubusercontent.com/Noisemaker111/OpenARK/a37d8d54d4a385e7d65b0bf0cda9f526e3a62787/docs/pr-pictures/before-map-resources.jpg) | ![](https://raw.githubusercontent.com/Noisemaker111/OpenARK/5c2b713f9faf3ffc6048e1f9fb1e9dad7d76b14e/docs/pr-pictures/held-map-resources.jpg) |
| Wild dinos | ![](https://raw.githubusercontent.com/Noisemaker111/OpenARK/a37d8d54d4a385e7d65b0bf0cda9f526e3a62787/docs/pr-pictures/before-map-all-dinos.jpg) | ![](https://raw.githubusercontent.com/Noisemaker111/OpenARK/5c2b713f9faf3ffc6048e1f9fb1e9dad7d76b14e/docs/pr-pictures/held-map-all-dinos.jpg) |
| Settings | ![](https://raw.githubusercontent.com/Noisemaker111/OpenARK/a37d8d54d4a385e7d65b0bf0cda9f526e3a62787/docs/pr-pictures/before-map-settings.jpg) | ![](https://raw.githubusercontent.com/Noisemaker111/OpenARK/5c2b713f9faf3ffc6048e1f9fb1e9dad7d76b14e/docs/pr-pictures/held-map-settings.jpg) |

Minimap, before and after:

![](https://raw.githubusercontent.com/Noisemaker111/OpenARK/a37d8d54d4a385e7d65b0bf0cda9f526e3a62787/docs/pr-pictures/before-after-minimap.jpg)

- Players who pick "Terrain" as the map picture get The Island drawn from the game's own land, sharp when zoomed in. The other maps keep their old pictures.

| | Before | After |
|---|---|---|
| The Island | ![](https://raw.githubusercontent.com/Noisemaker111/OpenARK/0e8f7aa7a2885eaea0fca26168407a769713b563/docs/pr-pictures/before-island-picture.jpg) | ![](https://raw.githubusercontent.com/Noisemaker111/OpenARK/0e8f7aa7a2885eaea0fca26168407a769713b563/docs/pr-pictures/after-island-picture.jpg) |
| Zoomed in | none | ![](https://raw.githubusercontent.com/Noisemaker111/OpenARK/0e8f7aa7a2885eaea0fca26168407a769713b563/docs/pr-pictures/after-island-zoomed.jpg) |

### Dino Books

- The item is a real book in both hands, one look per tier, with new icons. Before, it was ARK's GPS. Selecting it opens it.
- The pages are old paper: the dino on the left, its stats as bars on the right, and a box for every dino the book carries.

| | Before | After |
|---|---|---|
| First book | ![](https://raw.githubusercontent.com/Noisemaker111/OpenARK/283edaeb75e602e887497aef785515470389dff4/docs/pr-pictures/book-metal-before.png) | ![](https://raw.githubusercontent.com/Noisemaker111/OpenARK/283edaeb75e602e887497aef785515470389dff4/docs/pr-pictures/book-metal-after.png) |
| Second book | ![](https://raw.githubusercontent.com/Noisemaker111/OpenARK/283edaeb75e602e887497aef785515470389dff4/docs/pr-pictures/book-fab-before.png) | ![](https://raw.githubusercontent.com/Noisemaker111/OpenARK/283edaeb75e602e887497aef785515470389dff4/docs/pr-pictures/book-fab-after.png) |
| Tek book | ![](https://raw.githubusercontent.com/Noisemaker111/OpenARK/283edaeb75e602e887497aef785515470389dff4/docs/pr-pictures/book-tek-before.png) | ![](https://raw.githubusercontent.com/Noisemaker111/OpenARK/283edaeb75e602e887497aef785515470389dff4/docs/pr-pictures/book-tek-after.png) |
| Panel beside a pinged dino | ![](https://raw.githubusercontent.com/Noisemaker111/OpenARK/283edaeb75e602e887497aef785515470389dff4/docs/pr-pictures/card-before.png) | ![](https://raw.githubusercontent.com/Noisemaker111/OpenARK/283edaeb75e602e887497aef785515470389dff4/docs/pr-pictures/card-after.png) |

- Learning a dino is drawn with that dino's own symbol, moving the way that dino lives: flyers beat like wings, water creatures swim.

| | Before | After |
|---|---|---|
| Learning | ![](https://raw.githubusercontent.com/Noisemaker111/OpenARK/362123e909bda729ea0210e9ae6423fc95b1b1d0/docs/pr-pictures/learning-before.png) | ![](https://raw.githubusercontent.com/Noisemaker111/OpenARK/362123e909bda729ea0210e9ae6423fc95b1b1d0/docs/pr-pictures/learning-after.png) |
| How symbols move | ![](https://raw.githubusercontent.com/Noisemaker111/OpenARK/04583f6297f44528c618acfe2fae0f66c6212677/docs/pr-pictures/moves-before.png) | ![](https://raw.githubusercontent.com/Noisemaker111/OpenARK/04583f6297f44528c618acfe2fae0f66c6212677/docs/pr-pictures/moves-after.png) |

- The dino's own model stands on the left page, in its own colours. *(No picture: only ARK can draw it.)*
- A tame is learned with one click. Only a kind never seen needs discovering, and that is much faster. The tribe shares what it learns. *(Nothing to picture.)*
- A stored dino keeps its saddle, and the rest of its inventory drops in a bag. Before, both were lost. Dinos stored before this release stay without theirs. *(No picture.)*
- A placed dino that was ready to mate is still ready. Before, it waited 18 hours or more. *(Nothing to picture.)*
- **A dino comes out of the book as it went in.** A pregnant one is still pregnant, with the same egg. Its orders come back: wandering, mating, turret mode, follow distance, targeting range and the like. So do the tribe's permissions for riding, ordering and inventory. A baby asks for the same cuddle. *(Nothing to picture.)*
- It follows whom it followed before, and dinos that followed it follow it again. *(Nothing to picture.)*
- A painted dino keeps its paint, also when it is placed on another map. *(No picture: only ARK can draw it.)*
- A dino that was flying is placed flying, unless it is a baby. *(Nothing to picture.)*
- A pregnancy goes on inside the book, so a mother kept past her time gives birth when placed.
- Placing a dino carves a glowing rune into the ground, with dust and light. *(No picture was kept.)*

**What the book on your server loses today**

- The book your server runs now has this same loss. By the code of v0.1.26, the last release given to it, every dino stored and placed loses its pregnancy, orders, tribe permissions, cuddle ask, paint and whom it followed. This was read in the code, not on the server. It goes on until this release.
- A pregnancy already lost inside a stored dino cannot come back. It starts over from nothing.
- Other dinos already in a book get back the orders their record holds: wandering, mating, turret mode, follow distance, targeting range, whistles, special attacks and the inventory rank. The riding and ordering ranks were never written down.
- For dinos already in a book, their paint and whom they followed cannot come back either: the old book never wrote them down.

### The OpenARK app

- A new app replaces v0.1.20, which offers it as its update. One window: press Play. Servers, Mods, Host and Settings are in the sidebar.
- It downloads Workshop mods before a join, and has Mod Studio inside.

| | Before | After |
|---|---|---|
| Play | ![](https://raw.githubusercontent.com/Noisemaker111/OpenARK/7e8eb88396cb80599971aa500af4907aa77ce568/docs/pr-pictures/before-play-public.png) | ![](https://raw.githubusercontent.com/Noisemaker111/OpenARK/7e8eb88396cb80599971aa500af4907aa77ce568/docs/pr-pictures/after-play.png) |
| Servers | ![](https://raw.githubusercontent.com/Noisemaker111/OpenARK/7e8eb88396cb80599971aa500af4907aa77ce568/docs/pr-pictures/before-servers-browser.png) | ![](https://raw.githubusercontent.com/Noisemaker111/OpenARK/7e8eb88396cb80599971aa500af4907aa77ce568/docs/pr-pictures/after-servers.png) |
| Mods | ![](https://raw.githubusercontent.com/Noisemaker111/OpenARK/7e8eb88396cb80599971aa500af4907aa77ce568/docs/pr-pictures/before-mods-universal.png) | ![](https://raw.githubusercontent.com/Noisemaker111/OpenARK/7e8eb88396cb80599971aa500af4907aa77ce568/docs/pr-pictures/after-mods.png) |
| Settings | ![](https://raw.githubusercontent.com/Noisemaker111/OpenARK/7e8eb88396cb80599971aa500af4907aa77ce568/docs/pr-pictures/before-settings-public.png) | ![](https://raw.githubusercontent.com/Noisemaker111/OpenARK/7e8eb88396cb80599971aa500af4907aa77ce568/docs/pr-pictures/after-settings.png) |
| Host | ![](https://raw.githubusercontent.com/Noisemaker111/OpenARK/7e8eb88396cb80599971aa500af4907aa77ce568/docs/pr-pictures/before-host-public.png) | ![](https://raw.githubusercontent.com/Noisemaker111/OpenARK/7e8eb88396cb80599971aa500af4907aa77ce568/docs/pr-pictures/after-host.png) |

- When something fails it says what happened and what to do, and starting it twice brings the open window forward. *(These "before" pictures are of the new app before that fix, which no player ever had.)*

| | Before | After |
|---|---|---|
| Started twice | ![](https://raw.githubusercontent.com/Noisemaker111/OpenARK/4472a49734384a3859faf749312adc52f9f4c0c0/pictures-app/two-before.png) | ![](https://raw.githubusercontent.com/Noisemaker111/OpenARK/4472a49734384a3859faf749312adc52f9f4c0c0/pictures-app/two-after.png) |
| Full disk | ![](https://raw.githubusercontent.com/Noisemaker111/OpenARK/4472a49734384a3859faf749312adc52f9f4c0c0/pictures-app/full-before.png) | ![](https://raw.githubusercontent.com/Noisemaker111/OpenARK/4472a49734384a3859faf749312adc52f9f4c0c0/pictures-app/full-after.png) |

### Rates and settings

- Taming, harvest, XP and breeding stay at your numbers. ARK's official weekend rates can no longer replace them when you save a setting.
- A change reaches players who are already on; before, an egg timer stayed old until they rejoined.

### Items and skins

- A skin someone dyed or named stays with them. Before, the skin wardrobe gave it back plain. *(Nothing to picture.)*
- When you make stacks smaller, a full inventory keeps everything. Before, what no longer fitted was lost. *(Nothing to picture.)*

### For you only

- Saving a setting tells you whether the running game really took it, and names any that did not. *(No picture.)*
- One lost creature can be brought back from a save, exactly as it was, without rolling anything else back, and its food stays fresh as long as it had left. *(A command; no picture.)*
- The settings page shows ARK's own starting values for tamed dinos' health and damage. Yours stay as they are, so no tame changes.

## Never tried in the real game

**Nothing above has run in real ARK with a player.** The pictures were drawn by our own code without the game, partly with stand-in dinos and numbers. The biggest unknowns:

- **The release itself on your live map**: swapping the server's code and the book's files while people play. Tried only on a dummy server with no map running.
- **A real player's ARK** taking the new files while playing.
- **The new paper map** on a player's screen: the arms holding it, thumbs on the paper, walking with it, its cost per frame, and the server working out what is under ground.
- **The book**: pages staying on the paper while moving, reading at night, the dino model on the page, saddle and bag, the mating wait, and what learning tames costs a busy map.
- **The repaired book**: storing and placing a pregnant dino, a baby, or one with orders, paint, someone to follow or in turret mode. All but turret mode passed in a small test world that runs ARK's own functions; that a placed turret dino stands still was tried nowhere.
- **Skins and smaller stacks**: a dyed skin on joining, and a stack change with a full inventory.
- **The app**: a real join into ARK, a join into an ARK that is already open, and a real Workshop download. v0.1.20 updating itself was tried on a Windows test machine, not on a player's PC.
- **Bringing a lost creature back** into a running map.

## How long the Island is down

**Planned: not at all.** Once, before the first release, the server must be set up to take releases. That restarts only the website, and no map is touched. Until it is done, a release refuses and changes nothing. Run on the server:

```
curl -fsSLO https://raw.githubusercontent.com/Noisemaker111/OpenARK/main/ark-render/crates/panel/deploy/take-releases.sh
sudo bash take-releases.sh v0.4.14
```

After that:

Players stay on. The website is away for about a second. If the new server code crashed the map, its players would be thrown off until it came back by itself on the old code. How long that takes was never measured.

## How it is undone

- **By itself:** if any part fails, or the map crashes afterwards, the server goes back to what it runs now, settings included, and is not tried again. If players cannot get their files, everything is taken back. On the dummy server a release that failed halfway was back in 42 seconds, 30 of them waiting for the website.
- **By you:** say "take the release back", at any time. The server returns to what it runs today, eggs included, and players are offered what they have today. Players who already took the new files keep them. This was tested in code only. Players with the new files on a server that went back were never tried. Dinos stored after the release stay in the book, but the old book loses their saddle, pregnancy, orders, paint and whom they followed when it places them.

## Settings: what the release sets, next to the Island now

The running values can only be read signed in on the server, and this was written from outside it. So the right column says "not read" wherever nobody has told me. Taming, harvest, XP, breeding and growth are the ones ARK's weekend rates may have replaced since 04:58 UTC on Dec 28. Anything you changed on the website that is not in this list stays as you set it, and so does any value below.

| Setting | Release sets | Island now |
|---|---|---|
| Egg Hatch Speed | 120x | 120x saved (it was your 40x until Dec 28); running: weekend rates likely |
| Baby Cuddle Interval | 0.02x | not read; weekend rates likely |
| Baby Imprint Amount | 2x | not read; weekend rates likely |
| Baby Mature Speed | 50x | not read; weekend rates likely |
| Crop Growth Speed | 3x | not read; weekend rates likely |
| Mating Interval | 0.03x | not read; weekend rates likely |
| Mating Speed | 6x | not read; weekend rates likely |
| Harvest Amount | 3x | not read; weekend rates likely |
| Taming Speed | 15x | not read; weekend rates likely |
| XPMultiplier | 3x | not read; weekend rates likely |
| Global Spoiling Time | 2.5x | not read |
| Max Fall Speed | 1.4x | not read |
| Tamed dino, weight per level | 4x | not read |
| Tamed dino, speed per level | 1.5x | not read |
| Tamed dino, health and damage per level | 1x | 1x, by the code it runs |
| Tamed dino, health and damage bonus for taming, and for taming well | 1x | 1x, by the code it runs |
| Player, health per level | 3x | not read |
| Player, fortitude per level | 3x | not read |
| Player, stamina per level | 5x | not read |
| Player, weight per level | 3x | not read |
| Player, melee per level | 3x | not read |
| Player, speed per level | 5x | not read |
| Supply Crate Loot Quality | 1.5x | not read |
| Wild Dino Character Food Drain | 1.3x | not read |
| Wild Dino Torpor Drain | 0.8x | not read |
| Allow Flyer Speed Leveling | on | not read |
| Allow Unlimited Respecs | on | not read |
| Disable Structure Placement Collision | on | not read |
| Single player settings | off | not read |
| Allow Anyone Baby Imprint Cuddle | on | not read |
| Allow Cave Building Pv E | on | not read |
| Allow Flyer Carry Pv E | on | not read |
| Allow Tek Suit Powers In Genesis | on | not read |
| Always Allow Structure Pickup | on | not read |
| Cross ARKAllow Foreign Dino Downloads | on | not read |
| Day Cycle Speed Scale | 1x | not read |
| Day Time Speed Scale | 0.7x | not read |
| Difficulty Offset | 1 | not read |
| Disable Dino Decay Pv E | on | not read |
| Disable Structure Decay Pv E | on | not read |
| Harvest Health | 1x | not read |
| Item Stack Size | 3x | not read |
| Night Time Speed Scale | 2x | not read |
| Override Official Difficulty | 5 | not read |
| Oxygen Swim Speed Stat | 3x | not read |
| Player Character Food Drain | 0.5x | not read |
| Player Character Water Drain | 1.5x | not read |
| Show Floating Damage Text | on | not read |
| Show Map Player Location | on | not read |
| Flyer Platform Allow Unaligned Dino Basing | off | not read |
| PvE | on | not read |

Maps: The Island runs, the other five stay stopped. Mods: Awesome SpyGlass!, Lethals Reusables, Meat Spoiler, Ultra Stacks, Bright Torches, Structures Plus (S+), Shiny! Dinos, Wireless Power Generator.
