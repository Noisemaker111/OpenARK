//! Words and facts the screens show that are not about this PC: what OpenARK
//! adds in game, and the hosting entry. Only claim what the released build does.

use crate::model::Hosting;

/// The hosting entry. Fill `url` (and `plans`, exactly as sold) once there is
/// somewhere to buy; set `hidden` to remove every mention from the app.
/// ARK is the first game of a wider server service that does not exist yet.
pub fn hosting() -> Hosting {
    Hosting { hidden: false, url: String::new(), plans: Vec::new() }
}

/// One thing OpenARK adds to the game, as a card.
pub struct Feature {
    pub id: &'static str,
    pub name: &'static str,
    /// What it does for the player, in one line.
    pub line: &'static str,
    /// Shown when the card is opened.
    pub detail: &'static str,
    /// Needs a server running OpenARK; the others work on any server.
    pub needs_server: bool,
}

/// Only what is on the main branch and working; unfinished features stay out.
pub const FEATURES: &[Feature] = &[
    Feature {
        id: "ammo",
        name: "Ammo wheel",
        line: "Hold reload and pick the ammo in your weapon.",
        detail: "Every ammo you carry for the weapon in your hands, with what's loaded marked. Swap in the middle of a tame without opening your inventory.",
        needs_server: false,
    },
    Feature {
        id: "knockout",
        name: "Knockout card",
        line: "Ping a wild dino and see how many shots drop it.",
        detail: "Shots left for your bow, crossbow and longneck, counted from the torpor it already has. Health, level and which traps and nets hold it are on the same card.",
        needs_server: false,
    },
    Feature {
        id: "orders",
        name: "Order wheel",
        line: "Click to ping. Hold to order your tames.",
        detail: "A quick middle click drops a ping. Holding it opens one wheel for your tames' orders on one side and your own tools on the other, with Waypoint.",
        needs_server: false,
    },
    Feature {
        id: "phone",
        name: "Tame phone",
        line: "Press Up, pick a tame, and it lands beside you.",
        detail: "Your tribe's tames in a list, or right-click one on the map. It needs a powered generator or Tek transmitter at your base, and there is a two-minute cooldown.",
        needs_server: true,
    },
    Feature {
        id: "shrink",
        name: "Shrink Gate",
        line: "Walk through and come out ten times smaller.",
        detail: "A metal gateway you learn at level 75. Survivors and tames shrink walking through it, and grow back walking the other way.",
        needs_server: true,
    },
    Feature {
        id: "mods",
        name: "Mods while you join",
        line: "Missing mods download first, then you drop in.",
        detail: "Press Join on a modded server and the app fetches what you don't have from Steam Workshop, with a progress bar, before the game connects.",
        needs_server: false,
    },
    Feature {
        id: "engrams",
        name: "Auto engrams",
        line: "Engrams unlock by themselves as you level.",
        detail: "Everything you're high enough for, from the game and from every mod on the server, without spending points. Tek and boss engrams stay earned.",
        needs_server: true,
    },
    Feature {
        id: "craft",
        name: "Craft from the box",
        line: "Your inventory and the open box count together.",
        detail: "At a station or with a box open, crafting pulls what's missing from the other side. Craft all really makes all of them.",
        needs_server: true,
    },
    Feature {
        id: "updates",
        name: "Live updates",
        line: "Fixes arrive while you play, and it tells you what changed.",
        detail: "OpenARK updates without closing ARK. A card in the corner lists what is new.",
        needs_server: false,
    },
];

/// The cards' pictures: OpenARK's own in-game UI, drawn by `openark mod ui card-*`
/// with ARK's textures over ARK screenshots. "mods" shows the server's mod art.
pub const BUILTIN_ART: &[(&str, &[u8])] = &[
    ("card-ammo", include_bytes!("../assets/cards/ammo.jpg")),
    ("card-knockout", include_bytes!("../assets/cards/knockout.jpg")),
    ("card-orders", include_bytes!("../assets/cards/orders.jpg")),
    ("card-phone", include_bytes!("../assets/cards/phone.jpg")),
    ("card-shrink", include_bytes!("../assets/cards/shrink.jpg")),
    ("card-engrams", include_bytes!("../assets/cards/engrams.jpg")),
    ("card-craft", include_bytes!("../assets/cards/craft.jpg")),
    ("card-updates", include_bytes!("../assets/cards/updates.jpg")),
];

/// What a server running OpenARK can do that a stock server can't.
pub const SERVER_PERKS: &[(&str, &str)] = &[
    ("Change rates while people play", "Gather, taming and baby timers update without a restart."),
    ("Add mods to a running map", "The map switches over to the new mod by itself."),
    ("Craft from the box you have open", "Your inventory and the storage count together."),
    ("Call your tames", "See your tribe's tames on the map, and call one to your side from the phone."),
    ("Your shots count", "An arrow that hits on your screen hits on the server too."),
];
