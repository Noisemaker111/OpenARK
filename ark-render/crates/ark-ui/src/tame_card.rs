//! The card beside a pinged dino: name, level, sex, status and distance on top; below it the tranq
//! shots left to knock it out (one icon per weapon) and what can hold it (bola, net, bear traps).
//! The left edge is its torpor gauge and the bottom edge its health gauge.
//!
//! Plain data in, `DrawList` out: the payload (`ark-render/src/pings.rs`) reads the dino, the
//! hotbar and the camera into a `Card` and calls `draw`; `openark mod ui tame-card` renders it.

use crate::color::{Color, palette};
use crate::draw_cmd::{DrawList, TextAlign, TextStyle};
use crate::geom::FontKind;
use crate::tex::ArkUiTex;

/// Torpor one tranq shot deals at 100% weapon damage (Dododex's values; `crates/panel/src/bob.rs`
/// shows the same ones). A weapon's damage stat scales it: `AShooterWeapon::GetWeaponDamageMultiplier`
/// is `UPrimalItem::GetItemStatModifier(EPrimalItemStat::WeaponDamagePercent)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TranqWeapon {
    /// Bow with tranq arrows.
    Bow,
    /// Crossbow with tranq arrows.
    Crossbow,
    /// Longneck rifle with tranq darts.
    Longneck,
}

impl TranqWeapon {
    pub const ALL: [Self; 3] = [Self::Bow, Self::Crossbow, Self::Longneck];

    /// Torpor per shot at 100% weapon damage.
    pub const fn base_torpor(self) -> f32 {
        match self {
            Self::Bow => 90.0,
            Self::Crossbow => 157.5,
            Self::Longneck => 221.0,
        }
    }

    /// The weapon item's own cooked `ItemIcon`.
    pub const fn icon(self) -> ArkUiTex {
        match self {
            Self::Bow => ArkUiTex::ItemBow,
            Self::Crossbow => ArkUiTex::ItemCrossbow,
            Self::Longneck => ArkUiTex::ItemLongneck,
        }
    }

    /// The stock item class (`UObject` name of the item's `UClass`), or None for any other item.
    pub fn from_item_class(class_name: &str) -> Option<Self> {
        match class_name {
            "PrimalItem_WeaponBow_C" => Some(Self::Bow),
            "PrimalItem_WeaponCrossbow_C" => Some(Self::Crossbow),
            "PrimalItem_WeaponOneShotRifle_C" => Some(Self::Longneck),
            _ => None,
        }
    }
}

/// A tranq weapon in a hotbar slot: its damage multiplier (1.0 = 100%) and quality index (0
/// Primitive .. 5 Ascendant, `UPrimalItem::ItemQualityIndex`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HotbarWeapon {
    pub weapon: TranqWeapon,
    pub damage_mult: f32,
    pub quality: u8,
}

/// Shots of one weapon to finish the knockout, and the hotbar weapon the count is for (None: a
/// plain 100% weapon, nothing of that kind on the hotbar).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WeaponShots {
    pub weapon: TranqWeapon,
    pub shots: u32,
    pub from_hotbar: Option<HotbarWeapon>,
}

/// The strongest hotbar weapon of `weapon`'s kind (ties: the first slot).
pub fn best_on_hotbar(hotbar: &[HotbarWeapon], weapon: TranqWeapon) -> Option<HotbarWeapon> {
    hotbar
        .iter()
        .filter(|h| h.weapon == weapon && h.damage_mult.is_finite() && h.damage_mult > 0.0)
        .fold(None, |best: Option<HotbarWeapon>, h| match best {
            Some(b) if b.damage_mult >= h.damage_mult => Some(b),
            _ => Some(*h),
        })
}

/// Shots of `torpor_per_shot` that take the torpor gauge from `cur` to `max`: what is left of the
/// gauge, not the whole of it. 0 once it is full or when `max` is unknown.
pub fn shots_to_knock_out(cur: f32, max: f32, torpor_per_shot: f32) -> u32 {
    if !max.is_finite() || max <= 0.0 || !torpor_per_shot.is_finite() || torpor_per_shot <= 0.0 {
        return 0;
    }
    let left = max - if cur.is_finite() { cur.max(0.0) } else { 0.0 };
    if left <= 0.0 { 0 } else { ((left / torpor_per_shot).ceil() as u32).max(1) }
}

/// The tranq row: per weapon kind, shots left from the current torpor with the best hotbar weapon
/// of that kind (or a 100% one).
pub fn tranq_shots(cur: f32, max: f32, hotbar: &[HotbarWeapon]) -> [WeaponShots; 3] {
    TranqWeapon::ALL.map(|weapon| {
        let from_hotbar = best_on_hotbar(hotbar, weapon);
        let mult = from_hotbar.map_or(1.0, |h| h.damage_mult);
        WeaponShots { weapon, shots: shots_to_knock_out(cur, max, weapon.base_torpor() * mult), from_hotbar }
    })
}

/// Something that holds a dino in place.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Capture {
    Bola,
    Net,
    BearTrap,
    LargeBearTrap,
}

impl Capture {
    pub const ALL: [Self; 4] = [Self::Bola, Self::Net, Self::BearTrap, Self::LargeBearTrap];

    pub const fn icon(self) -> ArkUiTex {
        match self {
            Self::Bola => ArkUiTex::ItemBola,
            Self::Net => ArkUiTex::ItemNet,
            Self::BearTrap => ArkUiTex::ItemBearTrap,
            Self::LargeBearTrap => ArkUiTex::ItemLargeBearTrap,
        }
    }
}

/// What decides whether a bola, net or trap holds a dino, read off the dino.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CaptureFacts {
    /// `APrimalCharacter::DragWeight`.
    pub drag_weight: f32,
    /// `UCharacterMovementComponent::Mass` of its `ACharacter::CharacterMovement`.
    pub movement_mass: f32,
    /// `APrimalDinoCharacter::bIsBossDino`.
    pub is_boss: bool,
    /// `APrimalCharacter::bPreventAllBuffs`: no buff lands, so neither bola nor net.
    pub prevents_all_buffs: bool,
    /// `bIgnoreAllImmobilizationTraps` or `bPreventImmobilization`
    /// (`APrimalCharacter::CanIgnoreImmobilizationTrap` returns true on either).
    pub ignores_traps: bool,
}

/// Cooked values the rules compare against.
/// `Buff_Bola_C.MaxBolaDragWeight` (its `BPCustomAllowAddBuff` reads the victim's `DragWeight`).
pub const BOLA_MAX_DRAG_WEIGHT: f32 = 150.0;
/// `DmgType_Projectile_Net_C.DinoMaxDragWeight` (Genesis 2 net projectile).
pub const NET_MAX_DRAG_WEIGHT: f32 = 500.0;
/// `BaseBearTrap_C.TrapMaxPawnMass` (the Bear Trap leaves `TrapMinPawnMass` at 0).
pub const BEAR_TRAP_MAX_MASS: f32 = 201.0;
/// `BearTrapLarge_C.TrapMinPawnMass` (its `TrapMaxPawnMass` is 0: no upper limit).
pub const LARGE_BEAR_TRAP_MIN_MASS: f32 = 150.0;

/// What holds this dino, by the stock rules:
/// - bola: `APrimalBuff::AddBuff` refuses every buff on `bPreventAllBuffs`; `Buff_Bola`'s own check
///   allows a victim whose `DragWeight` is at most `MaxBolaDragWeight`.
/// - net: same `AddBuff` gate, `Buff_Netted_Material` sets `bPreventOnBossDino`, and the net damage
///   type caps `DragWeight` at `DinoMaxDragWeight`.
/// - traps: `APrimalStructureBearTrap::TriggerTouched` skips a dino that
///   `CanIgnoreImmobilizationTrap`, whose movement mass is at or under `TrapMinPawnMass` (when set),
///   or at or over `TrapMaxPawnMass` (when set).
pub fn captures(f: &CaptureFacts) -> Vec<Capture> {
    let drag = f.drag_weight;
    let mass = f.movement_mass;
    Capture::ALL
        .into_iter()
        .filter(|c| match c {
            Capture::Bola => !f.prevents_all_buffs && drag <= BOLA_MAX_DRAG_WEIGHT,
            Capture::Net => !f.prevents_all_buffs && !f.is_boss && drag <= NET_MAX_DRAG_WEIGHT,
            Capture::BearTrap => !f.ignores_traps && mass < BEAR_TRAP_MAX_MASS,
            Capture::LargeBearTrap => !f.ignores_traps && mass > LARGE_BEAR_TRAP_MIN_MASS,
        })
        .collect()
}

/// The text colour of a shot count: the weapon's quality colour when the count is for a hotbar
/// weapon, else the card's usual tranq amber.
pub fn shots_color(s: &WeaponShots) -> Color {
    s.from_hotbar.map_or(Color::hex(TRANQ_AMBER, 1.0), |h| palette::quality(h.quality))
}

/// The second line.
#[derive(Clone, Debug, PartialEq)]
pub enum Row {
    /// Shots left per weapon, and what can hold it.
    Tranq { shots: [WeaponShots; 3], captures: Vec<Capture> },
    /// Already knocked out: its torpor as text.
    Unconscious(String),
    /// Cannot be knocked out and tamed; it can still be held.
    Untameable { captures: Vec<Capture> },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Card {
    /// `"Tapejara  Lv 125"`.
    pub title: String,
    /// Sex badge letter and colour.
    pub sex: Option<(&'static str, Color)>,
    /// Status word (`PASSIVE`, `HOSTILE`, ...) in `accent`.
    pub chip: &'static str,
    pub accent: Color,
    pub dist: String,
    pub row: Option<Row>,
    /// Current / max health (0..1), None when not known.
    pub health: Option<f32>,
    /// Current / max torpor (0..1), None when not known.
    pub torpor: Option<f32>,
}

const TRANQ_AMBER: u32 = 0xFFE0A3;
const TORPOR_PURPLE: u32 = 0xB56BFF;
const HEALTH_GREEN: u32 = 0x58D66E;

struct Metrics {
    s: f32,
    pad_x: f32,
    icon: f32,
    gauge_l: f32,
    gauge_b: f32,
}

impl Metrics {
    fn new(scale: f32) -> Self {
        let s = scale;
        Self { s, pad_x: 10.0 * s, icon: 16.0 * s, gauge_l: 3.5 * s, gauge_b: 3.0 * s }
    }
}

fn row1_width(list: &DrawList, c: &Card, m: &Metrics) -> f32 {
    let s = m.s;
    let (title_w, _) = list.measure_text(&c.title, FontKind::Small, 0.78 * s);
    let sex_w = if c.sex.is_some() { 20.0 * s } else { 0.0 };
    let (chip_w, _) = list.measure_text(c.chip, FontKind::Small, 0.70 * s);
    let (dist_w, _) = list.measure_text(&c.dist, FontKind::Small, 0.70 * s);
    title_w + sex_w + (chip_w + dist_w) * 1.15 + 34.0 * s
}

fn captures_width(n: usize, m: &Metrics) -> f32 {
    if n == 0 { 0.0 } else { n as f32 * (m.icon + 3.0 * m.s) }
}

fn row2_width(list: &DrawList, row: &Row, m: &Metrics) -> f32 {
    let s = m.s;
    match row {
        Row::Tranq { shots, captures } => {
            let counts: f32 = shots.iter().map(|w| m.icon + 3.0 * s + list.measure_text(&w.shots.to_string(), FontKind::Small, 0.78 * s).0 + 9.0 * s).sum();
            counts + if captures.is_empty() { 0.0 } else { 9.0 * s + captures_width(captures.len(), m) }
        }
        Row::Unconscious(t) => list.measure_text(t, FontKind::Small, 0.74 * s).0 + 8.0 * s,
        Row::Untameable { captures } => {
            list.measure_text("Untameable", FontKind::Small, 0.74 * s).0 + 8.0 * s + if captures.is_empty() { 0.0 } else { 9.0 * s + captures_width(captures.len(), m) }
        }
    }
}

/// Width and height of `c` at `scale` (`clip_x` caps the width).
pub fn size(list: &DrawList, c: &Card, scale: f32) -> (f32, f32) {
    let m = Metrics::new(scale);
    let w1 = row1_width(list, c, &m);
    let w2 = c.row.as_ref().map_or(0.0, |r| row2_width(list, r, &m));
    let w = (w1.max(w2) + m.pad_x * 2.0 + m.gauge_l).clamp(138.0 * scale, (list.clip_x * 0.42).max(160.0));
    let h = if c.row.is_some() { 46.0 } else { 27.0 } * scale;
    (w, h)
}

fn draw_captures(list: &mut DrawList, captures: &[Capture], x: f32, y: f32, m: &Metrics, fade: f32) -> f32 {
    let mut cx = x;
    for c in captures {
        list.draw_ui_icon(cx, y - m.icon * 0.5, m.icon, m.icon, Color::rgba(1.0, 1.0, 1.0, 0.96 * fade), c.icon());
        cx += m.icon + 3.0 * m.s;
    }
    cx
}

fn divider(list: &mut DrawList, x: f32, y: f32, m: &Metrics, fade: f32) {
    list.fill_rect(x, y - 6.0 * m.s, 1.0, 12.0 * m.s, palette::ARK_RIM.with_alpha(0.55 * fade));
}

/// Draws `c` with its top-left at (`x`, `y`), `w`x`h` from `size`.
pub fn draw(list: &mut DrawList, c: &Card, x: f32, y: f32, w: f32, h: f32, fade: f32, scale: f32) {
    let m = Metrics::new(scale);
    let s = scale;

    // Panel: dark glass, ARK rim.
    list.fill_rect(x, y, w, h, Color::hex(0x031822, 0.84 * fade));
    list.stroke_rect(x, y, w, h, 1.0, palette::ARK_RIM.with_alpha(0.62 * fade));

    // Left edge: torpor gauge, filling upward.
    let track_h = h - m.gauge_b;
    list.fill_rect(x, y, m.gauge_l, track_h, Color::hex(0x1E1033, 0.85 * fade));
    if let Some(t) = c.torpor {
        let fill = (track_h * t.clamp(0.0, 1.0)).round();
        list.fill_rect(x, y + track_h - fill, m.gauge_l, fill, Color::hex(TORPOR_PURPLE, 0.95 * fade));
    }
    // Bottom edge: health gauge, filling rightward.
    list.fill_rect(x, y + h - m.gauge_b, w, m.gauge_b, Color::hex(0x0C2414, 0.85 * fade));
    if let Some(hp) = c.health {
        list.fill_rect(x, y + h - m.gauge_b, (w * hp.clamp(0.0, 1.0)).round(), m.gauge_b, Color::hex(HEALTH_GREEN, 0.95 * fade));
    }

    // Row 1: title, sex badge, status, distance.
    let row1_y = y + 12.0 * s;
    let mut cx = x + m.gauge_l + m.pad_x;
    let (title_w, _) = list.measure_text(&c.title, FontKind::Small, 0.78 * s);
    list.draw_styled_text(cx, row1_y, &c.title, TextStyle::UiSemiBold, FontKind::Small, 0.78 * s, palette::ARK_UI_TEXT.with_alpha(0.98 * fade), TextAlign::Left, true);
    cx += title_w + 6.0 * s;
    if let Some((letter, col)) = c.sex {
        let (bw, bh) = (15.0 * s, 14.0 * s);
        list.fill_rect(cx, row1_y - bh * 0.5, bw, bh, col.with_alpha(0.18 * fade));
        list.stroke_rect(cx, row1_y - bh * 0.5, bw, bh, 1.0, col.with_alpha(0.75 * fade));
        list.draw_styled_text(cx + bw * 0.5, row1_y, letter, TextStyle::UiSemiBold, FontKind::Small, 0.72 * s, col.with_alpha(0.98 * fade), TextAlign::Center, true);
        cx += bw + 6.0 * s;
    }
    list.draw_styled_text(cx, row1_y, c.chip, TextStyle::UiSemiBold, FontKind::Small, 0.70 * s, c.accent.with_alpha(0.96 * fade), TextAlign::Left, true);
    // Distance sits on the right edge, clear of the status word (the width estimate runs short
    // of ARK's cooked fonts, which overlapped them when the distance followed the status).
    list.draw_styled_text(x + w - m.pad_x, row1_y, &c.dist, TextStyle::HudShadowed, FontKind::Small, 0.70 * s, palette::TEXT_MUTED.with_alpha(0.90 * fade), TextAlign::Right, true);

    // Row 2.
    let Some(row) = &c.row else { return };
    let row2_y = y + 30.0 * s;
    let mut cx = x + m.gauge_l + m.pad_x;
    match row {
        Row::Tranq { shots, captures } => {
            for w in shots {
                list.draw_ui_icon(cx, row2_y - m.icon * 0.5, m.icon, m.icon, Color::rgba(1.0, 1.0, 1.0, 0.96 * fade), w.weapon.icon());
                cx += m.icon + 3.0 * s;
                let n = w.shots.to_string();
                list.draw_styled_text(cx, row2_y, &n, TextStyle::StatValue, FontKind::Small, 0.78 * s, shots_color(w).with_alpha(0.98 * fade), TextAlign::Left, true);
                cx += list.measure_text(&n, FontKind::Small, 0.78 * s).0 + 9.0 * s;
            }
            if !captures.is_empty() {
                divider(list, cx - 4.0 * s, row2_y, &m, fade);
                draw_captures(list, captures, cx + 5.0 * s, row2_y, &m, fade);
            }
        }
        Row::Unconscious(t) => {
            list.draw_styled_text(cx, row2_y, t, TextStyle::StatValue, FontKind::Small, 0.74 * s, Color::hex(0xD8A8FF, 0.96 * fade), TextAlign::Left, true);
        }
        Row::Untameable { captures } => {
            list.draw_styled_text(cx, row2_y, "Untameable", TextStyle::StatValue, FontKind::Small, 0.74 * s, palette::TEXT_MUTED.with_alpha(0.86 * fade), TextAlign::Left, true);
            cx += list.measure_text("Untameable", FontKind::Small, 0.74 * s).0 + 8.0 * s;
            if !captures.is_empty() {
                divider(list, cx - 4.0 * s, row2_y, &m, fade);
                draw_captures(list, captures, cx + 5.0 * s, row2_y, &m, fade);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::draw_cmd::DrawCmd;

    fn bow(mult: f32, quality: u8) -> HotbarWeapon {
        HotbarWeapon { weapon: TranqWeapon::Bow, damage_mult: mult, quality }
    }
    fn xbow(mult: f32, quality: u8) -> HotbarWeapon {
        HotbarWeapon { weapon: TranqWeapon::Crossbow, damage_mult: mult, quality }
    }

    #[test]
    fn knockout_counts_follow_the_torpor_gauge() {
        // Fresh Tapejara (3850 torpor to fill): 3850/90 = 42.8 -> 43, /157.5 = 24.4 -> 25, /221 = 17.4 -> 18.
        let fresh = tranq_shots(0.0, 3850.0, &[]);
        assert_eq!(fresh.map(|w| w.shots), [43, 25, 18]);
        assert!(fresh.iter().all(|w| w.from_hotbar.is_none()));
        // Partly knocked out (2100 of 3850): only the 1750 left counts. 1750/90 = 19.4 -> 20,
        // /157.5 = 11.1 -> 12, /221 = 7.9 -> 8.
        assert_eq!(tranq_shots(2100.0, 3850.0, &[]).map(|w| w.shots), [20, 12, 8]);
        // A sliver left is still one shot; a full gauge (or past it) is none.
        assert_eq!(shots_to_knock_out(3849.5, 3850.0, 90.0), 1);
        assert_eq!(shots_to_knock_out(3850.0, 3850.0, 90.0), 0);
        assert_eq!(shots_to_knock_out(5000.0, 3850.0, 90.0), 0);
        // Unknown max torpor: no count. Unreadable current torpor counts from empty.
        assert_eq!(shots_to_knock_out(0.0, 0.0, 90.0), 0);
        assert_eq!(shots_to_knock_out(0.0, f32::NAN, 90.0), 0);
        assert_eq!(shots_to_knock_out(f32::NAN, 3850.0, 90.0), 43);
    }

    #[test]
    fn hotbar_weapon_scales_the_count_and_colours_it() {
        // Ascendant crossbow at 298.5% damage: 157.5 * 2.985 = 470.1 torpor a shot.
        // Fresh: 3850 / 470.1 = 8.2 -> 9. Partly out (1750 left): 3.7 -> 4.
        let asc = xbow(2.985, 5);
        let fresh = tranq_shots(0.0, 3850.0, &[asc]);
        assert_eq!(fresh[1], WeaponShots { weapon: TranqWeapon::Crossbow, shots: 9, from_hotbar: Some(asc) });
        assert_eq!(tranq_shots(2100.0, 3850.0, &[asc])[1].shots, 4);
        // Other kinds keep the 100% count and colour.
        assert_eq!(fresh[0].shots, 43);
        assert_eq!(shots_color(&fresh[0]), Color::hex(TRANQ_AMBER, 1.0));
        // Ascendant draws teal (ItemQualityDefinitions[5]).
        assert_eq!(shots_color(&fresh[1]).to_fcolor_u32() & 0x00FF_FFFF, 0x0000_FFFF);
        // Bow "40" with a 400% bow on the hotbar: 3600 / (90 * 4) = 10.
        assert_eq!(tranq_shots(0.0, 3600.0, &[bow(4.0, 3)])[0].shots, 10);
    }

    #[test]
    fn several_hotbar_weapons_use_the_strongest() {
        let weak = xbow(1.2, 1);
        let strong = xbow(2.985, 5);
        let mid = xbow(2.0, 4);
        assert_eq!(best_on_hotbar(&[weak, strong, mid], TranqWeapon::Crossbow), Some(strong));
        assert_eq!(best_on_hotbar(&[weak, strong, mid], TranqWeapon::Bow), None);
        // Broken stat reads are ignored rather than dividing by zero.
        assert_eq!(best_on_hotbar(&[xbow(0.0, 5), xbow(f32::NAN, 5), weak], TranqWeapon::Crossbow), Some(weak));
    }

    #[test]
    fn item_classes_map_to_weapons() {
        assert_eq!(TranqWeapon::from_item_class("PrimalItem_WeaponBow_C"), Some(TranqWeapon::Bow));
        assert_eq!(TranqWeapon::from_item_class("PrimalItem_WeaponCrossbow_C"), Some(TranqWeapon::Crossbow));
        assert_eq!(TranqWeapon::from_item_class("PrimalItem_WeaponOneShotRifle_C"), Some(TranqWeapon::Longneck));
        assert_eq!(TranqWeapon::from_item_class("PrimalItem_WeaponCompoundBow_C"), None);
    }

    #[test]
    fn capture_rules_match_the_cooked_limits() {
        let dino = |drag: f32, mass: f32| CaptureFacts { drag_weight: drag, movement_mass: mass, ..Default::default() };
        // Small (raptor-sized): bola, net, bear trap; too light for the large trap.
        assert_eq!(captures(&dino(80.0, 100.0)), vec![Capture::Bola, Capture::Net, Capture::BearTrap]);
        // Mass 150..201: both traps.
        assert_eq!(captures(&dino(160.0, 175.0)), vec![Capture::Net, Capture::BearTrap, Capture::LargeBearTrap]);
        // Big: large trap only.
        assert_eq!(captures(&dino(800.0, 1000.0)), vec![Capture::LargeBearTrap]);
        // Limits: bola up to 150 drag, net up to 500; bear trap under 201 mass, large trap over 150.
        assert!(captures(&dino(150.0, 0.0)).contains(&Capture::Bola));
        assert!(!captures(&dino(150.1, 0.0)).contains(&Capture::Bola));
        assert!(captures(&dino(500.0, 0.0)).contains(&Capture::Net));
        assert!(!captures(&dino(500.1, 0.0)).contains(&Capture::Net));
        assert!(!captures(&dino(0.0, 201.0)).contains(&Capture::BearTrap));
        assert!(!captures(&dino(0.0, 150.0)).contains(&Capture::LargeBearTrap));
        // Bosses shrug off nets; immune-to-buffs and trap-ignoring dinos lose those.
        assert!(!captures(&CaptureFacts { is_boss: true, ..dino(80.0, 100.0) }).contains(&Capture::Net));
        assert_eq!(captures(&CaptureFacts { prevents_all_buffs: true, ..dino(80.0, 100.0) }), vec![Capture::BearTrap]);
        assert_eq!(captures(&CaptureFacts { ignores_traps: true, ..dino(80.0, 100.0) }), vec![Capture::Bola, Capture::Net]);
    }

    fn sample(cur_torpor: f32, hotbar: &[HotbarWeapon]) -> Card {
        Card {
            title: "Tapejara  Lv 125".into(),
            sex: Some(("F", Color::hex(0xFF8FC7, 0.98))),
            chip: "PASSIVE",
            accent: Color::hex(0xF2B84B, 1.0),
            dist: "23 m".into(),
            row: Some(Row::Tranq { shots: tranq_shots(cur_torpor, 3850.0, hotbar), captures: vec![Capture::Net, Capture::BearTrap, Capture::LargeBearTrap] }),
            health: Some(0.45),
            torpor: Some(cur_torpor / 3850.0),
        }
    }

    #[test]
    fn card_draws_icons_counts_and_both_gauges() {
        let mut list = DrawList::new(1920.0, 1080.0);
        let card = sample(2100.0, &[xbow(2.985, 5)]);
        let (w, h) = size(&list, &card, 1.0);
        draw(&mut list, &card, 100.0, 100.0, w, h, 1.0, 1.0);
        let icons: Vec<ArkUiTex> = list.cmds.iter().filter_map(|c| if let DrawCmd::TexturedQuad { tex, .. } = c { tex.ark_tex() } else { None }).collect();
        assert_eq!(icons, vec![ArkUiTex::ItemBow, ArkUiTex::ItemCrossbow, ArkUiTex::ItemLongneck, ArkUiTex::ItemNet, ArkUiTex::ItemBearTrap, ArkUiTex::ItemLargeBearTrap]);
        let texts: Vec<&str> = list.cmds.iter().filter_map(|c| if let DrawCmd::Text { text, .. } = c { Some(text.as_str()) } else { None }).collect();
        assert!(!texts.iter().any(|t| t.contains("Bow") || t.contains("Xbow") || t.contains("Dart")), "weapon names are icons now: {texts:?}");
        let teal = list.cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, color, .. } if text == "4" && color.to_fcolor_u32() & 0x00FF_FFFF == 0x0000_FFFF));
        assert!(teal, "the Ascendant crossbow count is teal");
        // Torpor gauge: purple fill on the left edge, 2100/3850 of its height, anchored at the bottom.
        let purple = list.cmds.iter().find_map(|c| match c {
            DrawCmd::Rect { x, y, w: rw, h: rh, color, .. } if color.to_fcolor_u32() & 0x00FF_FFFF == TORPOR_PURPLE => Some((*x, *y, *rw, *rh)),
            _ => None,
        });
        let (px, py, _, ph) = purple.expect("torpor fill");
        let track = h - 3.0;
        assert_eq!(px, 100.0);
        assert!((ph - (track * 2100.0 / 3850.0).round()).abs() < 0.01 && (py + ph - (100.0 + track)).abs() < 0.01);
        // Health gauge: green fill along the bottom edge, 45% of the width.
        let green = list.cmds.iter().find_map(|c| match c {
            DrawCmd::Rect { y, w: rw, color, .. } if color.to_fcolor_u32() & 0x00FF_FFFF == HEALTH_GREEN => Some((*y, *rw)),
            _ => None,
        });
        let (gy, gw) = green.expect("health fill");
        assert!((gy - (100.0 + h - 3.0)).abs() < 0.01 && (gw - (w * 0.45).round()).abs() < 0.01);
        // No yellow status strip down the left edge any more.
        assert!(!list.cmds.iter().any(|c| matches!(c, DrawCmd::Rect { color, .. } if color.to_fcolor_u32() & 0x00FF_FFFF == 0x00F2_B84B)));
    }
}
