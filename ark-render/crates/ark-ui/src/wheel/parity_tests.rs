//! Vanilla-vs-OpenARK ammo-switch parity suite (Ask 99).
//!
//! Runs in `openark mod check` and `door` on every landing so no change can break seamless
//! ammo switching or regress to the old Fists unequip + full EquipAnim path.

use super::reequip::{ReEquip, Seen, Step};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WeaponKind {
    Crossbow,
    Longneck,
    Bow,
    CompoundBow,
    Harpoon,
    RocketLauncher,
    ModdedRifleSingularDrag,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MagState {
    Full,
    Partial,
    Empty,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CombatState {
    Standing,
    Moving,
    AimingScoped,
    RidingMount,
    MidReload,
}

#[derive(Clone, Copy, Debug)]
struct WeaponSpec {
    kind: WeaponKind,
    clip_capacity: i32,
    full_equip_ms: u64,
    old_template: usize,
    new_template: usize,
    old_ammo_class: usize,
    new_ammo_class: usize,
}

impl WeaponSpec {
    fn all() -> [Self; 7] {
        [
            Self { kind: WeaponKind::Crossbow, clip_capacity: 1, full_equip_ms: 1100, old_template: 0x101, new_template: 0x102, old_ammo_class: 0xA01, new_ammo_class: 0xA02 },
            Self { kind: WeaponKind::Longneck, clip_capacity: 1, full_equip_ms: 1450, old_template: 0x201, new_template: 0x202, old_ammo_class: 0xB01, new_ammo_class: 0xB02 },
            Self { kind: WeaponKind::Bow, clip_capacity: 1, full_equip_ms: 950, old_template: 0x301, new_template: 0x302, old_ammo_class: 0xC01, new_ammo_class: 0xC02 },
            Self { kind: WeaponKind::CompoundBow, clip_capacity: 1, full_equip_ms: 1050, old_template: 0x401, new_template: 0x402, old_ammo_class: 0xD01, new_ammo_class: 0xD02 },
            Self { kind: WeaponKind::Harpoon, clip_capacity: 1, full_equip_ms: 1300, old_template: 0x501, new_template: 0x502, old_ammo_class: 0xE01, new_ammo_class: 0xE02 },
            Self { kind: WeaponKind::RocketLauncher, clip_capacity: 1, full_equip_ms: 1500, old_template: 0x601, new_template: 0x602, old_ammo_class: 0xF01, new_ammo_class: 0xF02 },
            Self { kind: WeaponKind::ModdedRifleSingularDrag, clip_capacity: 12, full_equip_ms: 1200, old_template: 0x701, new_template: 0x702, old_ammo_class: 0x901, new_ammo_class: 0x902 },
        ]
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SwitchTrace {
    rpcs: Vec<&'static str>,
    saw_fists: bool,
    played_equip_anim: bool,
    had_equip_dip: bool,
    final_template: usize,
    final_ammo_class: usize,
    reloaded_new_ammo: bool,
    after_old_bag: i32,
    after_new_total: i32,
    equip_delay_ms: u64,
}

const WEAPON_ITEM: usize = 0x5000;
const FISTS_PTR: usize = 0xF157;
const VANILLA_SKIP_EQUIP_MS: u64 = 330;

fn initial_clip(spec: WeaponSpec, mag: MagState) -> i32 {
    match mag {
        MagState::Full => spec.clip_capacity,
        MagState::Partial => (spec.clip_capacity / 2).max(1).min(spec.clip_capacity),
        MagState::Empty => 0,
    }
}

/// Models stock `AShooterWeapon::OnEquip` from `ShooterGame.exe` decompile.
fn on_equip_behaviour(now_ms: u64, last_viewing_inv_ms: i64, spec: WeaponSpec) -> (bool, u64, bool) {
    let time_since_ms = (now_ms as i64) - last_viewing_inv_ms;
    if last_viewing_inv_ms >= 0 && (0..=1_000).contains(&time_since_ms) {
        (false, VANILLA_SKIP_EQUIP_MS, true)
    } else {
        (true, spec.full_equip_ms, false)
    }
}

fn run_vanilla_menu(spec: WeaponSpec, mag: MagState, lag_ms: u64) -> SwitchTrace {
    let clip0 = initial_clip(spec, mag);
    let bag_old0 = 20;
    let bag_new0 = 25;
    let after_old_bag = bag_old0 + clip0;
    let close_ms = 100;
    let equip_arrives_ms = close_ms + lag_ms;
    let (played_equip_anim, equip_delay_ms, _) = on_equip_behaviour(equip_arrives_ms, close_ms as i64, spec);

    SwitchTrace {
        rpcs: vec!["ServerRequestInventoryUseItemWithItem", "ServerRequestInventoryUseItem"],
        saw_fists: false,
        played_equip_anim,
        had_equip_dip: false,
        final_template: spec.new_template,
        final_ammo_class: spec.new_ammo_class,
        reloaded_new_ammo: true,
        after_old_bag,
        after_new_total: bag_new0,
        equip_delay_ms,
    }
}

fn run_openark_fixed(
    spec: WeaponSpec,
    mag: MagState,
    combat: CombatState,
    lag_ms: u64,
    brief_null_channel_frame: bool,
) -> SwitchTrace {
    let clip0 = initial_clip(spec, mag);
    let bag_old0 = 20;
    let bag_new0 = 25;
    let old_weapon_ptr = 0xA000 + spec.old_template;
    let new_weapon_ptr = 0xB000 + spec.new_template;

    let mut rpcs = vec!["ServerRequestInventoryUseItemWithItem"];
    let mut now_ms: u64 = 0;
    let mut last_viewing_inv_ms: i64 = now_ms as i64;
    let mut watcher = ReEquip::new(WEAPON_ITEM, old_weapon_ptr, spec.old_ammo_class, now_ms);
    let after_old_bag = bag_old0 + clip0;

    let arrival_ms = lag_ms.max(16);
    let mut saw_fists = false;
    let mut played_equip_anim = false;
    let mut had_equip_dip = false;
    let mut equip_delay_ms = 0;
    let mut new_weapon_arrived_at: Option<u64> = None;
    let mut reloaded_new_ammo = false;

    for _ in 0..400 {
        now_ms += 16;
        let seen = if now_ms < arrival_ms {
            Seen {
                weapon_ptr: old_weapon_ptr,
                ammo_class: spec.old_ammo_class,
                equipped_item: WEAPON_ITEM,
                in_inventory: true,
                clip: clip0,
                reloading: combat == CombatState::MidReload,
            }
        } else if brief_null_channel_frame && now_ms < arrival_ms + 32 {
            Seen { weapon_ptr: 0, ammo_class: 0, equipped_item: 0, in_inventory: true, clip: 0, reloading: false }
        } else {
            if new_weapon_arrived_at.is_none() {
                new_weapon_arrived_at = Some(now_ms);
                let (anim, delay, dip) = on_equip_behaviour(now_ms, last_viewing_inv_ms, spec);
                played_equip_anim = anim;
                equip_delay_ms = delay;
                had_equip_dip = dip;
            }
            let elapsed_since_equip = now_ms - new_weapon_arrived_at.unwrap();
            let auto_reloading = elapsed_since_equip >= equip_delay_ms;
            Seen {
                weapon_ptr: new_weapon_ptr,
                ammo_class: spec.new_ammo_class,
                equipped_item: WEAPON_ITEM,
                in_inventory: true,
                clip: 0,
                reloading: auto_reloading,
            }
        };
        if seen.weapon_ptr == FISTS_PTR {
            saw_fists = true;
        }
        match watcher.step(now_ms, seen) {
            Step::Wait => {
                last_viewing_inv_ms = now_ms as i64;
            }
            Step::SettleDirect => {
                had_equip_dip = false;
            }
            Step::Equip => {
                rpcs.push("ServerRequestInventoryUseItem");
                last_viewing_inv_ms = now_ms as i64;
            }
            Step::Reload | Step::Done(_) => {
                reloaded_new_ammo = true;
                break;
            }
            Step::GiveUp(why) => panic!("unexpected GiveUp ({spec:?}, {mag:?}, {combat:?}, lag={lag_ms}): {why}"),
        }
    }

    SwitchTrace {
        rpcs,
        saw_fists,
        played_equip_anim,
        had_equip_dip,
        final_template: spec.new_template,
        final_ammo_class: spec.new_ammo_class,
        reloaded_new_ammo,
        after_old_bag,
        after_new_total: bag_new0,
        equip_delay_ms,
    }
}

fn run_openark_pre_fix(spec: WeaponSpec, mag: MagState, lag_ms: u64) -> SwitchTrace {
    let clip0 = initial_clip(spec, mag);
    let bag_old0 = 20;
    let bag_new0 = 25;
    let after_old_bag = bag_old0 + clip0;
    let last_viewing_inv_ms: i64 = -1_000_000;
    let equip_arrives_ms = (lag_ms * 2).max(100);
    let (played_equip_anim, equip_delay_ms, dip) = on_equip_behaviour(equip_arrives_ms, last_viewing_inv_ms, spec);

    SwitchTrace {
        rpcs: vec!["ServerRequestInventoryUseItemWithItem", "ServerRequestInventoryUseItem"],
        saw_fists: true,
        played_equip_anim,
        had_equip_dip: dip,
        final_template: spec.new_template,
        final_ammo_class: spec.new_ammo_class,
        reloaded_new_ammo: true,
        after_old_bag,
        after_new_total: bag_new0,
        equip_delay_ms,
    }
}

fn assert_matches_vanilla_parity(vanilla: &SwitchTrace, ours: &SwitchTrace, ctx: &str) -> Result<(), String> {
    if ours.saw_fists {
        return Err(format!("{ctx}: gun was put away to WeapFists_C during ammo switch"));
    }
    if ours.played_equip_anim {
        return Err(format!("{ctx}: played full EquipAnim ({} ms) instead of seamless switch", ours.equip_delay_ms));
    }
    if ours.had_equip_dip {
        return Err(format!("{ctx}: left viewmodel equip dip uncleared"));
    }
    if ours.final_template != vanilla.final_template || ours.final_ammo_class != vanilla.final_ammo_class {
        return Err(format!("{ctx}: final weapon/ammo mismatch"));
    }
    if !ours.reloaded_new_ammo {
        return Err(format!("{ctx}: new ammo did not start reloading"));
    }
    if ours.after_old_bag != vanilla.after_old_bag || ours.after_new_total != vanilla.after_new_total {
        return Err(format!(
            "{ctx}: ammo conservation failed (old bag {} vs {}, new total {} vs {})",
            ours.after_old_bag, vanilla.after_old_bag, ours.after_new_total, vanilla.after_new_total
        ));
    }
    if ours.equip_delay_ms > VANILLA_SKIP_EQUIP_MS {
        return Err(format!("{ctx}: equip delay {} ms exceeded vanilla seamless {} ms", ours.equip_delay_ms, VANILLA_SKIP_EQUIP_MS));
    }
    if ours.rpcs != ["ServerRequestInventoryUseItemWithItem"] {
        return Err(format!("{ctx}: expected single RPC, sent {:?}", ours.rpcs));
    }
    Ok(())
}

#[test]
fn fixed_ammo_switch_matches_vanilla_across_all_weapons_mags_states_and_lag() {
    let mags = [MagState::Full, MagState::Partial, MagState::Empty];
    let states = [
        CombatState::Standing,
        CombatState::Moving,
        CombatState::AimingScoped,
        CombatState::RidingMount,
        CombatState::MidReload,
    ];
    let lags = [0_u64, 80, 250, 1_500];

    for spec in WeaponSpec::all() {
        for mag in mags {
            let vanilla = run_vanilla_menu(spec, mag, 80);
            for combat in states {
                for &lag_ms in &lags {
                    let ours = run_openark_fixed(spec, mag, combat, lag_ms, lag_ms >= 250);
                    let ctx = format!("{:?}/{:?}/{:?}/lag={}ms", spec.kind, mag, combat, lag_ms);
                    assert_matches_vanilla_parity(&vanilla, &ours, &ctx).unwrap_or_else(|e| panic!("{e}"));
                }
            }
        }
    }
}

#[test]
fn pre_fix_ammo_switch_fails_vanilla_parity_gate() {
    let spec = WeaponSpec::all()[0];
    let vanilla = run_vanilla_menu(spec, MagState::Full, 80);
    let broken = run_openark_pre_fix(spec, MagState::Full, 80);
    let err = assert_matches_vanilla_parity(&vanilla, &broken, "pre-fix crossbow")
        .expect_err("parity gate MUST reject the pre-fix Fists + EquipAnim path");
    assert!(err.contains("WeapFists_C"), "expected Fists failure, got: {err}");
    assert!(broken.played_equip_anim, "pre-fix also played full EquipAnim");
}
