# Dino Books

A survivor carries tamed dinos in a book and deploys them onto a rune on the ground. Off by default
(`enabled` in `spell-book.json`); turning it on for a live server is Jon's call. Code still says
`spell_book` in names and wire verbs.

## Rules

- Three books (metal, fabricator/electronic, Tek) carry 3, 5 or 7 dinos at once.
- Only a tamed dino of the survivor's tribe, or their own, goes in (`own_dinos_only` narrows it).
- The first left click on a dino starts its discovery: 10 to 60 seconds, longer for a higher level
  and a bigger body. Walking away pauses it; a hit holds it for 3 seconds. Then it is remembered as
  discovered, and moves into a free slot, or the book says "Clear a slot in your dino book".
- A discovered dino is reclaimed with one click. Deploying it frees the slot at once.
- The rune on the ground has five stages by level (cut-offs 50/100/200/300), a design of its own
  for shiny dinos, a small twist per variant, and a black "?" while a dino is being discovered.

## Nothing lost, nothing duplicated

A carried dino is one record per dino ID beside the engine's own save bytes (the cryopod's
`FARKDinoData`), in `spell-book-vault/` in the cluster directory. A record stays marked with the map
and process that changed the world until that map's world file is saved; a later process settles it
against the world it loaded. `livemods/src/spell_book/sim.rs` crashes the real file code between
every write and world change and checks each dino is in exactly one place. It does not prove the
engine's bytes carry a whole dino: that needs one in-game store and deploy.

## Where it is

| Piece | Path |
|---|---|
| Rules, discovery clock | `ark-render/crates/livemods/src/spell_book/mod.rs` |
| Files and crash rules | `.../spell_book/vault.rs`, `sim.rs` |
| Game calls | `.../spell_book/live.rs`, `games/evolved/ark-server-abi/src/dino_data.rs` |
| Settings and wire | `helpers/ark-contracts/src/spell_book.rs` (every setting, with its default) |
| Runes, pages, offline pictures | `ark-render/crates/ark-ui/src/spell_book/`, `preview/book.rs` |
| Real creatures drawn offline | `ark-render/crates/ark-mesh-preview` |
| Client | `ark-render/crates/ark-render/src/spell_book/` |

`mod ui spellbook-index` draws the book, `mod ui dinobook-runes` the rune stages.

## Not built yet

- The three held books and their recipes. Today one `PrimalItem_SpellBook` note item counts as the
  metal book, and F7 opens the pages.
- Left and right click with the book in hand, and the held right click that picks a slot.
- The rune in the world: under the holder's aim, for everyone nearby, with its stage and shiny.
- Slots and the Discovered tab as their own parts of the page.
- Hand animations, discover scenes and sound (`dino_motion`, a separate piece of work).
- A first store and deploy in the real game.
