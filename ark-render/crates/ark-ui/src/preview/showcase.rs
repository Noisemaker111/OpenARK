//! The pictures on OpenARK's app cards (`installer/crates/openark-ui/assets/cards/`): each feature
//! drawn with the game's own draw functions and textures, sized as a card. Render one over an ARK
//! screenshot with `openark mod ui card-<name> --backdrop <png>`.

use crate::color::{Color, palette};
use crate::draw_cmd::{DrawList, TextAlign, TextStyle, TextureRef};
use crate::geom::FontKind;
use crate::tex::{ArkUiTex, tex_ref};
use crate::widgets::{draw_ark_panel, draw_ark_tooltip_frame};
use crate::wheel::draw::{Sides, SliceView, WheelLayout, WheelView, draw_wheel};
use crate::wheel::hold::Ring;
use crate::wheel::icons::order_icon;
use crate::wheel::order::Order;

use super::scenes::Scene;

macro_rules! icons {
    ($($name:ident = $path:literal;)*) => {
        $(const $name: &str = stringify!($name);)*
        /// Item icons the cards draw: the key a `TextureRef::ItemIcon` carries, and its cooked path.
        pub const ITEM_ICONS: &[(&str, &str)] = &[$((stringify!($name), $path)),*];
    };
}

icons! {
    STONE_ARROW = "/Game/PrimalEarth/CoreBlueprints/Weapons/Icons/Arrow_Icon.Arrow_Icon";
    TRANQ_ARROW = "/Game/PrimalEarth/CoreBlueprints/Weapons/Icons/TranqArrow_Icon.TranqArrow_Icon";
    GRAPPLE = "/Game/PrimalEarth/CoreBlueprints/Items/Armor/Icons/GrappleHook_Icon.GrappleHook_Icon";
    GATE = "/Game/PrimalEarth/CoreBlueprints/Items/Structures/Metal/Icons/MetalGateFrame_Icon.MetalGateFrame_Icon";
    WOOD = "/Game/PrimalEarth/CoreBlueprints/Resources/Icons/Wood_Icon.Wood_Icon";
    FIBER = "/Game/PrimalEarth/CoreBlueprints/Resources/Icons/Fiber_Icon.Fiber_Icon";
    INGOT = "/Game/PrimalEarth/CoreBlueprints/Resources/Icons/MetalIngot_Icon.MetalIngot_Icon";
    HIDE = "/Game/PrimalEarth/CoreBlueprints/Resources/Icons/Hide_Icon.Hide_Icon";
    SADDLE = "/Game/PrimalEarth/CoreBlueprints/Items/Armor/Saddles/RexSaddle_Icon.RexSaddle_Icon";
    FORGE = "/Game/PrimalEarth/CoreBlueprints/Items/Structures/Icons/IndustrialForge_Icon.IndustrialForge_Icon";
    TURRET = "/Game/PrimalEarth/CoreBlueprints/Items/Structures/Icons/MountedRocketTurret_Icon.MountedRocketTurret_Icon";
    RIFLE = "/Game/PrimalEarth/CoreBlueprints/Weapons/Icons/AssaultRifle_Icon.AssaultRifle_Icon";
    TEK_RIFLE = "/Game/PrimalEarth/CoreBlueprints/Weapons/Icons/TekRifle_Icon.TekRifle_Icon";
    LAUNCHER = "/Game/PrimalEarth/CoreBlueprints/Weapons/Icons/RocketLauncher_Icon.RocketLauncher_Icon";
    BOW = "/Game/PrimalEarth/CoreBlueprints/Weapons/Icons/MachinedBow_Icon.MachinedBow_Icon";
    CROSSBOW = "/Game/PrimalEarth/CoreBlueprints/Weapons/Icons/ForgedCrossbow_Icon.ForgedCrossbow_Icon";
    SPYGLASS = "/Game/PrimalEarth/CoreBlueprints/Weapons/Icons/Spyglass_Icon.Spyglass_Icon";
    GPS = "/Game/PrimalEarth/CoreBlueprints/Weapons/Icons/GPS_Icon.GPS_Icon";
}

const W: f32 = 960.0;
const H: f32 = 600.0;

pub const CARDS: &[Scene] = &[
    Scene { name: "card-orders", about: "app card: the commands wheel", w: W, h: H, build: orders },
    Scene { name: "card-ammo", about: "app card: the ammo wheel on a crossbow", w: W, h: H, build: ammo },
    Scene { name: "card-knockout", about: "app card: knockout shots on a pinged wild dino", w: W, h: H, build: knockout },
    Scene { name: "card-updates", about: "app card: the what-changed card after a reload", w: W, h: H, build: updates },
    Scene { name: "card-shrink", about: "app card: the Shrink Gate engram", w: W, h: H, build: shrink },
    Scene { name: "card-craft", about: "app card: crafting from the box you have open", w: W, h: H, build: craft },
    Scene { name: "card-engrams", about: "app card: engrams unlocking themselves", w: W, h: H, build: engrams },
];

/// Shades the screenshot behind so the game UI reads, as it does over the darker parts of a map.
fn shade(list: &mut DrawList, a: f32) {
    list.fill_rect(0.0, 0.0, list.clip_x, list.clip_y, Color::hex(0x02090D, a));
}

fn item(list: &mut DrawList, key: &'static str, x: f32, y: f32, size: f32) {
    let white = Color::rgba(1.0, 1.0, 1.0, 1.0);
    list.draw_textured_rect(x, y, size, size, 0.5, 0.5, 0.5, 0.5, 0.0, white, TextureRef::ItemIcon { key, native_res: 0 });
}

fn text(list: &mut DrawList, x: f32, y: f32, s: &str, scale: f32, color: Color, align: TextAlign) {
    list.draw_styled_text(x, y, s, TextStyle::UiSemiBold, FontKind::Small, scale, color, align, true);
}

/// An inventory slot: ARK's item box with an icon and, when given, its count.
fn slot(list: &mut DrawList, key: &'static str, x: f32, y: f32, size: f32, count: &str) {
    list.fill_rect(x, y, size, size, Color::hex(0x04202C, 0.92));
    list.draw_nine_slice(x, y, size, size, 6.0, Color::rgba(1.0, 1.0, 1.0, 1.0), tex_ref(ArkUiTex::ItemNormalBox));
    list.stroke_rect(x, y, size, size, 2.0, palette::ARK_RIM.with_alpha(0.7));
    item(list, key, x + size * 0.1, y + size * 0.1, size * 0.8);
    if !count.is_empty() {
        text(list, x + size - 8.0, y + size - 16.0, count, size / 96.0, palette::ARK_UI_TEXT, TextAlign::Right);
    }
}

fn heading(list: &mut DrawList, y: f32, s: &str) {
    text(list, list.clip_x * 0.5, y, s, 2.2, palette::ARK_HEADER_TEXT, TextAlign::Center);
}

/// The wheel as the game draws it, `scale` times its 1080p size so its labels read on a card.
fn wheel(list: &mut DrawList, title: &str, ring: Ring, sides: Option<Sides>, slices: Vec<SliceView>, hovered: usize, scale: f32) {
    let l = WheelLayout { cx: list.clip_x * 0.5, cy: list.clip_y * 0.5 + 10.0, r_inner: 92.0 * scale, r_outer: 250.0 * scale, scale };
    let (angle, _) = ring.slice(hovered);
    let view = WheelView {
        title: title.into(),
        ring,
        sides,
        centre_icon: TextureRef::White,
        slices,
        hovered: Some(hovered),
        cursor: [angle.sin() * l.r_outer * 0.62, -angle.cos() * l.r_outer * 0.62],
        alpha: 1.0,
    };
    draw_wheel(list, &view, &l);
}

fn orders(list: &mut DrawList) {
    shade(list, 0.25);
    let slices = Order::WHEEL.iter().map(|o| SliceView { label: o.label().into(), sub: String::new(), icon: tex_ref(order_icon(*o)), marked: false, disabled: false }).collect();
    wheel(list, "COMMANDS", Order::RING, Some(Sides { right: "DINOS", left: "YOU" }), slices, 0, 1.05);
}

fn ammo(list: &mut DrawList) {
    shade(list, 0.3);
    let slice = |label: &str, sub: &str, key, marked| SliceView { label: label.into(), sub: sub.into(), icon: TextureRef::ItemIcon { key, native_res: 0 }, marked, disabled: false };
    let slices = vec![
        slice("Stone Arrow", "EQUIPPED  x64", STONE_ARROW, true),
        slice("Tranquilizer Arrow", "x38", TRANQ_ARROW, false),
        slice("Grappling Hook", "x5", GRAPPLE, false),
    ];
    wheel(list, "AMMO", Ring::Full(slices.len()), None, slices, 1, 1.12);
}

fn knockout(list: &mut DrawList) {
    use crate::tame_card::{Capture, Card, HotbarWeapon, Row, TranqWeapon, draw, size, tranq_shots};
    shade(list, 0.2);
    let crossbow = HotbarWeapon { weapon: TranqWeapon::Crossbow, damage_mult: 2.985, quality: 5 };
    let card = Card {
        title: "Argentavis  Lv 145".into(),
        sex: Some(("F", Color::hex(0xFF8FC7, 0.98))),
        chip: "PASSIVE",
        accent: Color::hex(0xF2B84B, 1.0),
        dist: "23 m".into(),
        row: Some(Row::Tranq { shots: tranq_shots(900.0, 3850.0, &[crossbow]), captures: vec![Capture::Net, Capture::LargeBearTrap] }),
        health: Some(0.82),
        torpor: Some(900.0 / 3850.0),
    };
    // The card caps its width at 42% of the screen, so it is sized on a wide one.
    let wide = DrawList::new(list.clip_x * 2.4, list.clip_y);
    let scale = 3.6;
    let (w, h) = size(&wide, &card, scale);
    draw(list, &card, (list.clip_x - w) * 0.5, (list.clip_y - h) * 0.5, w, h, 1.0, scale);
}

fn updates(list: &mut DrawList) {
    use crate::reload_card::{Card, Line, LineState, draw, size};
    shade(list, 0.35);
    let line = |what: &str| Line { what: what.into(), state: LineState::Live };
    let card = Card {
        lines: vec![
            line("Press Up to call a tame to you"),
            line("Hold reload to swap ammo"),
            line("Walk through a Shrink Gate to get small"),
            line("Craft with what is in the open box"),
        ],
        more: 0,
    };
    // Sized on a wider screen: the card caps itself to a share of the width.
    let wide = DrawList::new(list.clip_x * 2.0, list.clip_y * 2.0);
    let scale = 2.7;
    let (w, h) = size(&wide, &card, scale);
    draw(list, &card, (list.clip_x - w) * 0.5, (list.clip_y - h) * 0.5, scale, 1.0);
}

fn shrink(list: &mut DrawList) {
    shade(list, 0.3);
    let (w, h) = (560.0, 470.0);
    let (x, y) = ((W - w) * 0.5, (H - h) * 0.5);
    draw_ark_panel(list, x, y, w, h, 0.94, true);
    heading(list, y + 48.0, "SHRINK GATE");
    slot(list, GATE, (W - 260.0) * 0.5, y + 96.0, 260.0, "");
    draw_ark_tooltip_frame(list, x + 40.0, y + 376.0, w - 80.0, 64.0);
    text(list, W * 0.5, y + 408.0, "Engram  ·  Level 75  ·  35 points", 1.5, palette::ARK_UI_TEXT, TextAlign::Center);
}

fn craft(list: &mut DrawList) {
    shade(list, 0.3);
    let (w, h) = (820.0, 420.0);
    let (x, y) = ((W - w) * 0.5, (H - h) * 0.5);
    draw_ark_panel(list, x, y, w, h, 0.94, true);
    text(list, x + 60.0, y + 46.0, "OPEN BOX", 1.4, palette::ARK_HEADER_TEXT, TextAlign::Left);
    for (i, (key, count)) in [(WOOD, "x400"), (HIDE, "x380"), (FIBER, "x250"), (INGOT, "x80")].into_iter().enumerate() {
        slot(list, key, x + 60.0 + (i % 2) as f32 * 130.0, y + 80.0 + (i / 2) as f32 * 130.0, 118.0, count);
    }
    text(list, x + 395.0, y + 208.0, "→", 3.4, palette::ARK_HEADER_TEXT, TextAlign::Center);
    text(list, x + 500.0, y + 46.0, "YOU GET", 1.4, palette::ARK_HEADER_TEXT, TextAlign::Left);
    slot(list, SADDLE, x + 500.0, y + 80.0, 248.0, "x5");
}

fn engrams(list: &mut DrawList) {
    shade(list, 0.3);
    let icons = [SADDLE, CROSSBOW, RIFLE, FORGE, SPYGLASS, BOW, LAUNCHER, TURRET, GPS, TEK_RIFLE];
    let size = 148.0;
    let gap = 14.0;
    let (w, h) = (5.0 * size + 4.0 * gap + 60.0, 2.0 * size + gap + 130.0);
    let (x, y) = ((W - w) * 0.5, (H - h) * 0.5);
    draw_ark_panel(list, x, y, w, h, 0.94, true);
    heading(list, y + 48.0, "ENGRAMS");
    for (i, key) in icons.into_iter().enumerate() {
        slot(list, key, x + 30.0 + (i % 5) as f32 * (size + gap), y + 100.0 + (i / 5) as f32 * (size + gap), size, "");
    }
}
