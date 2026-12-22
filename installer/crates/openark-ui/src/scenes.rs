//! One scene per screen and player state, for tests and `--scene <name>`.
//! The names and numbers are made up; real captures are drawn by
//! `examples/render.rs`.

use crate::model::{
    Directory, Fix, ModItem, ModList, Page, PlayState, Progress, Removal, Server, Toggle, UiModel, Update,
};

const NOW: u64 = 1_798_000_000;

fn featured(map: &str, port: u16, players: u32) -> Server {
    Server {
        key: format!("play.example.net:{port}|{}", port + 20_000),
        name: "Featured Cluster [PvE x3] - (v361.7)".into(),
        map: map.into(),
        players: Some((players, 10)),
        ping_ms: Some(30 + u32::from(port % 7)),
        online: Some(true),
        pve: Some(true),
        day: Some(300 + u32::from(port % 50)),
        password: Some(true),
        battleye: Some(false),
        openark: true,
        mods: vec![101, 102, 103],
        featured: true,
        ..Server::default()
    }
}

fn public(i: u32, map: &str, name: &str) -> Server {
    Server {
        key: format!("203.0.113.{}:7777|{}", i % 250, 27015 + i),
        name: name.into(),
        map: map.into(),
        players: Some(((i * 7) % 71, 70)),
        ping_ms: Some(20 + (i * 13) % 180),
        online: Some(true),
        pve: Some(i % 3 != 0),
        day: Some(1 + (i * 97) % 4000),
        password: Some(i % 5 == 0),
        battleye: Some(i % 4 != 0),
        mods: if i % 2 == 0 { vec![101] } else { Vec::new() },
        ..Server::default()
    }
}

fn sample_mods() -> Vec<ModItem> {
    let item = |id, name: &str, bytes, subscribers, installed, needs_update, summary: &str| ModItem {
        id,
        name: name.into(),
        bytes,
        subscribers,
        summary: summary.into(),
        installed,
        needs_update,
    };
    vec![
        item(101, "Structures Plus (S+)", 142_000_000, 4_200_000, true, false, "Building pieces that snap cleanly, plus crafting stations that pull from nearby storage."),
        item(102, "Super Spyglass", 12_000_000, 2_100_000, false, false, "Point at any creature to see its level, stats and taming food."),
        item(103, "Dino Storage v2", 68_000_000, 890_000, true, true, "Keep tames in soul balls inside a terminal instead of leaving them out."),
    ]
}

/// A returning player with ARK ready.
pub fn base_ready(s: &mut UiModel) {
    *s = crate::new_model();
    s.now = NOW;
    s.version = "0.1.21".into();
    s.directory = Directory::Partial;
    for (map, port, players) in [
        ("TheIsland", 7777, 4),
        ("Ragnarok", 7783, 1),
        ("Aberration_P", 7785, 0),
        ("Extinction", 7787, 0),
        ("Genesis", 7791, 2),
        ("Gen2", 7795, 0),
    ] {
        s.servers.push(featured(map, port, players));
    }
    let names = [
        ("Fjordur", "LearnARK [PvE] SS - AwesomeSpyglass [Fjordur] - (v358.24)"),
        ("TheCenter", "Teammates - (v361.7)"),
        ("Valguero_P", "The Lost Tribes x10 Tame/Gather | Kits | PvP - (v361.7)"),
        ("ScorchedEarth_P", "Sandbox"),
        ("CrystalIsles", "NA-PVP-CrystalIsles-Official-812 - (v361.7)"),
        ("LostIsland", "Weekend Warriors 5x"),
    ];
    for (i, (map, name)) in names.into_iter().enumerate() {
        s.servers.push(public(i as u32 + 1, map, name));
    }
    s.servers[0].last_played = NOW - 7_200;
    s.servers[6].last_played = NOW - 200_000;
    s.servers[7].favorite = true;
    s.mods = sample_mods().into_iter().map(|m| (m.id, m)).collect();
    s.popular_mods = vec![101, 102, 103];
    s.settings = [
        ("Better FPS", "Fixes stutter and frame drops."),
        ("Faster loading", "Shorter waits when joining."),
        ("Skip intro videos", "Straight to the menu."),
        ("Mod download progress", "Shows what is downloading while joining."),
    ]
    .into_iter()
    .map(|(label, hint)| Toggle { label: label.into(), hint: hint.into(), on: true })
    .collect();
    s.removable = vec![Removal::Patch];
    s.game_folder = r"C:\Program Files (x86)\Steam\steamapps\common\ARK".into();
}

fn progress() -> Progress {
    Progress {
        title: "Joining The Island".into(),
        detail: "Downloading Structures Plus (S+), mod 2 of 3".into(),
        done: 90_000_000,
        total: 222_000_000,
        bytes_per_sec: 14_000_000,
        eta_secs: Some(10),
        cancellable: true,
    }
}

pub type Scene = (&'static str, fn(&mut UiModel));

pub const SCENES: &[Scene] = &[
    ("play", base_ready),
    ("servers", |s| {
        base_ready(s);
        s.page = Page::Servers;
    }),
    ("servers-hundreds", |s| {
        base_ready(s);
        s.page = Page::Servers;
        for i in 10..600 {
            let map = crate::maps::MAPS[i as usize % crate::maps::MAPS.len()].id;
            s.servers.push(public(i, map, &format!("Community server number {i} with a very long name that keeps going past every column | x{} | Discord | Wipe Friday", 1 + i % 20)));
        }
    }),
    ("servers-none-match", |s| {
        base_ready(s);
        s.page = Page::Servers;
        s.filter.search.text = "zzzz".into();
    }),
    ("servers-add", |s| {
        base_ready(s);
        s.page = Page::Servers;
        s.adding = Some(rune::TextEdit::default());
    }),
    ("mods", |s| {
        base_ready(s);
        s.page = Page::Mods;
    }),
    ("mods-popular", |s| {
        base_ready(s);
        s.page = Page::Mods;
        s.mod_list = ModList::Popular;
    }),
    ("mods-unknown", |s| {
        base_ready(s);
        s.page = Page::Mods;
        s.mods.clear();
        s.popular_mods.clear();
    }),
    ("hosting", |s| {
        base_ready(s);
        s.page = Page::Host;
    }),
    ("hosting-open", |s| {
        base_ready(s);
        s.page = Page::Host;
        s.hosting.url = "https://example.net/hosting".into();
        s.hosting.plans = vec![("One map".into(), "price".into()), ("Six maps".into(), "price".into())];
    }),
    ("settings", |s| {
        base_ready(s);
        s.page = Page::Settings;
    }),
    ("settings-remove", |s| {
        base_ready(s);
        s.page = Page::Settings;
        s.confirm_remove = Some(Removal::Patch);
    }),
    ("first-run-owner", |s| {
        base_ready(s);
        s.play = PlayState::NoArk { owns_hint: true };
        for server in &mut s.servers {
            server.last_played = 0;
            server.favorite = false;
        }
    }),
    ("first-run-no-ark", |s| {
        base_ready(s);
        s.play = PlayState::NoArk { owns_hint: false };
        for server in &mut s.servers {
            server.last_played = 0;
            server.favorite = false;
        }
    }),
    ("joining", |s| {
        base_ready(s);
        s.play = PlayState::Working(progress());
    }),
    ("steam-step", |s| {
        base_ready(s);
        s.play = PlayState::Step {
            title: "Press Stop in Steam".into(),
            body: "Steam started downloading all of ARK. Press Stop on that download; OpenARK then fetches only the small install.".into(),
            button: Some("Open Steam downloads".into()),
            waiting: true,
            dismiss: "Cancel".into(),
        };
    }),
    ("small-disk", |s| {
        base_ready(s);
        s.play = PlayState::Problem {
            title: "Not enough room on C:".into(),
            body: "420 MB free. The small install needs 1.5 GB. Pick another drive or free some space.".into(),
            fix: Fix::PickDrive,
            fix_label: "Choose another drive".into(),
        };
    }),
    ("steam-closed", |s| {
        base_ready(s);
        s.play = PlayState::Problem {
            title: "Steam isn't running".into(),
            body: "ARK needs Steam open to start.".into(),
            fix: Fix::OpenSteam,
            fix_label: "Start Steam".into(),
        };
    }),
    ("offline", |s| {
        base_ready(s);
        s.offline = true;
        s.directory = Directory::Unavailable;
        s.art.0.retain(|key, _| key.starts_with("card-"));
        for server in &mut s.servers {
            server.online = None;
            server.players = None;
            server.ping_ms = None;
        }
    }),
    ("slow-network", |s| {
        base_ready(s);
        s.directory = Directory::Loading;
        s.art.0.retain(|key, _| key.starts_with("card-"));
        s.servers.clear();
        s.mods.clear();
    }),
    ("password", |s| {
        base_ready(s);
        s.password.open = true;
        s.password.server = "The Island".into();
    }),
    ("update", |s| {
        base_ready(s);
        s.update = Some(Update { version: "0.1.22".into(), size: "14 MB".into(), installing: false });
    }),
    ("notice", |s| {
        base_ready(s);
        s.notice = Some("Invite copied. Paste it to your friend.".into());
    }),
];
