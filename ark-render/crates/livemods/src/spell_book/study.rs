//! What a living dino says about itself that its save does not: how it tames and at what cost, what
//! knocks it out, how it breeds and how far its stats can go, at this server's rates. Read when the
//! dino is learned and kept with what was learned (`ark_contracts::dino_books::Study`).
//!
//! Food and affinity follow `APrimalDinoCharacter::ConsumeInventoryFoodItem`: a bite restores the
//! item's food times the entry's food multiplier, and gives the item's food times the entry's
//! affinity multiplier (or its override) times the item's own taming multiplier.
//! `ServerSleepingTick` scales that by `TamingSpeedMultiplier * 4`.

use crate::map_inspect::{ITEM_STAT_WEAPON_DAMAGE, live::{read_fixed_array, read_item_stat_infos}, compute_item_stat};
use ark_contracts::dino_books::{Bite, Eater, Study, TRANQ_WEAPONS, best_tame};
use ark_server_abi::offsets::WORLD_AUTH_GAME_MODE;
use ark_server_abi::reflect;
use ark_server_abi::ue::{is_valid_uobj, read_tarray};
use ark_server_abi::world::{active_primal_game_data, class_cdo, game_world};
use game_toolkit::ptr::GamePtr;

/// `EPrimalCharacterStatusValue`.
const HEALTH: usize = 0;
const STAMINA: usize = 1;
const TORPOR: usize = 2;
const WEIGHT: usize = 7;
const MELEE: usize = 8;
const FOOD: u8 = 4;

/// The tranquilliser arrow's damage type and everything it is a kind of.
const TRANQ_ARROW_DAMAGE: [&str; 5] =
    ["DmgType_ProjectileWithImpactFX_Tranq_C", "DmgType_ProjectileWithImpactFX_C", "DmgType_Projectile_C", "ShooterDamageType", "DamageType"];

/// The `T` at `off` of the game memory at `base`, when that is memory.
fn at<T: Copy>(base: usize, off: usize) -> Option<T> {
    GamePtr::<u8>::new(base).and_then(|p| p.read_at(off))
}

fn number(obj: usize, field: &'static str) -> Option<f32> {
    reflect::get::<f32>(obj, field).filter(|v| v.is_finite())
}

/// One of the game mode's rates, 1 as the game has it when the server does not set it.
fn rate(mode: usize, field: &'static str) -> f32 {
    number(mode, field).filter(|&v| v > 0.0).unwrap_or(1.0)
}

fn nth(obj: usize, field: &'static str, i: usize) -> f32 {
    read_fixed_array::<f32, 12>(obj, field).map_or(0.0, |a| a[i])
}

/// The address of every element of the struct array `field`, and the struct they are.
fn elements(obj: usize, field: &'static str) -> (Vec<usize>, usize) {
    let Some((off, size, ustruct)) = reflect::struct_array_info(obj, field) else { return (Vec::new(), 0) };
    let (data, num) = unsafe { read_tarray(obj + off) };
    if data.is_null() {
        return (Vec::new(), ustruct);
    }
    ((0..num.min(512)).map(|i| data as usize + i * size).collect(), ustruct)
}

fn game_mode() -> usize {
    let world = game_world();
    at(world, WORLD_AUTH_GAME_MODE).unwrap_or(0)
}

/// One row of a species' food table.
struct Food {
    class: usize,
    food: f32,
    affinity: f32,
    fixed: f32,
}

fn food_table(settings: usize, field: &'static str) -> Vec<Food> {
    let (rows, ustruct) = elements(settings, field);
    let field = |name| reflect::struct_field_offset(ustruct, name);
    let (Some(class), Some(food), Some(affinity), Some(fixed)) =
        (field("FoodItemParent"), field("FoodEffectivenessMultiplier"), field("AffinityEffectivenessMultiplier"), field("AffinityOverride"))
    else {
        return Vec::new();
    };
    rows.iter()
        .filter_map(|&row| Some(Food { class: at(row, class)?, food: at(row, food)?, affinity: at(row, affinity)?, fixed: at(row, fixed)? }))
        .filter(|f| unsafe { is_valid_uobj(f.class) })
        .collect()
}

/// The food value an item gives when eaten.
fn food_of(item: usize) -> f32 {
    let (rows, ustruct) = elements(item, "UseItemAddCharacterStatusValues");
    let field = |name| reflect::struct_field_offset(ustruct, name);
    let (Some(kind), Some(amount)) = (field("StatusValueType"), field("BaseAmountToAdd")) else { return 0.0 };
    rows.iter().find(|&&row| at::<u8>(row, kind) == Some(FOOD)).and_then(|&row| at(row, amount)).unwrap_or(0.0)
}

/// Every food in the species' tables, as one bite of it goes down.
fn bites(dino: usize, taming_speed: f32) -> Vec<Bite> {
    let Some(class) = reflect::get::<usize>(dino, "DinoSettingsClass").filter(|&c| unsafe { is_valid_uobj(c) }) else { return Vec::new() };
    let settings = class_cdo(class);
    let (table, extra) = (food_table(settings, "FoodEffectivenessMultipliers"), food_table(settings, "ExtraFoodEffectivenessMultipliers"));
    table
        .iter()
        .chain(&extra)
        .filter_map(|wanted| {
            let item = class_cdo(wanted.class);
            let chain = reflect::class_chain(wanted.class);
            // The row for the item's own class, else for the nearest class it comes from.
            let row = |rows: &[Food]| chain.iter().find_map(|&c| rows.iter().position(|f| f.class == c));
            let base = row(&table).map(|i| &table[i])?;
            let more = row(&extra).map(|i| &extra[i]);
            let value = food_of(item);
            let own = number(item, "GlobalTameAffinityMultiplier").unwrap_or(1.0);
            let mut food = value * base.food;
            let mut affinity = if base.fixed != 0.0 { base.fixed } else { value * base.affinity } * own;
            if let Some(more) = more {
                food *= more.food;
                affinity = if more.fixed != 0.0 { more.fixed * own } else { affinity * more.affinity * own };
            }
            let name = reflect::get_fstring(item, "DescriptiveNameBase").filter(|n| !n.trim().is_empty())?;
            Some(Bite { name, food, affinity: affinity * taming_speed * 4.0 })
        })
        .collect()
}

/// How much of a tranquilliser arrow this species takes.
fn arrow_share(dino: usize) -> f32 {
    elements(dino, "DamageTypeAdjusters")
        .0
        .iter()
        // `FDamageTypeAdjuster`: the damage class, then its multiplier (`APrimalCharacter::TakeDamage`).
        .filter_map(|&row| {
            let class = at::<usize>(row, 0).filter(|&c| unsafe { is_valid_uobj(c) })?;
            TRANQ_ARROW_DAMAGE.contains(&reflect::obj_name(class).as_str()).then(|| at::<f32>(row, 8))?
        })
        .product()
}

/// How many levels a player can still give this dino (`UPrimalCharacterStatusComponent::IsAtMaxLevel`).
fn levels_left(status: usize) -> u16 {
    let ramp = usize::from(reflect::get::<u8>(status, "LevelExperienceRampType").unwrap_or(0));
    let (ramps, ustruct) = elements(active_primal_game_data(), "LevelExperienceRamps");
    let cap = reflect::struct_field_offset(ustruct, "ExperiencePointsForLevel")
        .zip(ramps.get(ramp))
        .map_or(0, |(off, &row)| unsafe { read_tarray(row + off) }.1);
    u16::try_from(cap).unwrap_or(u16::MAX).saturating_sub(reflect::get::<u16>(status, "ExtraCharacterLevel").unwrap_or(0))
}

/// Health, stamina, weight and melee with every level still to give put into that one, after the
/// tame at `effectiveness` for a wild one (`UPrimalCharacterStatusComponent::RescaleMaxStat`).
fn stat_max(status: usize, mode: usize, wild: bool, effectiveness: f32) -> Option<[f32; 4]> {
    let left = f32::from(levels_left(status));
    if left <= 0.0 {
        return None;
    }
    let percent = read_fixed_array::<u8, 12>(status, "MaxGainedPerLevelUpValueIsPercent").unwrap_or([0; 12]);
    let spent = read_fixed_array::<u8, 12>(status, "NumberOfLevelUpPointsAppliedTamed").unwrap_or([0; 12]);
    let most = |i: usize| {
        let mut max = nth(status, "MaxStatusValues", i);
        if wild {
            if i == HEALTH {
                max *= number(status, "TamedBaseHealthMultiplier").unwrap_or(1.0);
            }
            let add = nth(status, "TamingMaxStatAdditions", i);
            let server = |field| read_fixed_array::<f32, 12>(mode, field).map(|a| a[i]).filter(|&v| v > 0.0).unwrap_or(1.0);
            max += add * if add > 0.0 { server("PerLevelStatsMultiplier_DinoTamed_Add") } else { 1.0 };
            let by_affinity = nth(status, "TamingMaxStatMultipliers", i);
            if by_affinity > 0.0 {
                max *= 1.0 + by_affinity * effectiveness * server("PerLevelStatsMultiplier_DinoTamed_Affinity");
            }
        }
        let server = read_fixed_array::<f32, 12>(mode, "PerLevelStatsMultiplier_DinoTamed").map(|a| a[i]).filter(|&v| v > 0.0);
        let extra = if i == HEALTH { number(status, "ExtraTamedHealthMultiplier").unwrap_or(1.0) } else { 1.0 };
        let gain = nth(status, "AmountMaxGainedPerLevelUpValueTamed", i) * server.unwrap_or(1.0) * extra;
        if percent[i] != 0 {
            let before = max / (1.0 + gain * f32::from(spent[i]));
            max + left * gain * before
        } else {
            max + left * gain
        }
    };
    Some([most(HEALTH), most(STAMINA), most(WEIGHT), most(MELEE) * 100.0])
}

fn breeding(dino: usize) -> Option<String> {
    if !reflect::get_bool(dino, "bCanHaveBaby").unwrap_or(false) {
        return None;
    }
    if reflect::get_bool(dino, "bUseBabyGestation").unwrap_or(false) {
        return Some("Gives birth".into());
    }
    let eggs = reflect::object_array(dino, "FertilizedEggItemsToSpawn", 16)?;
    let egg = class_cdo(eggs.into_iter().find(|&c| unsafe { is_valid_uobj(c) })?);
    let (cold, warm) = (number(egg, "EggMinTemperature")?, number(egg, "EggMaxTemperature")?);
    Some(format!("Egg at {cold:.0} to {warm:.0} C"))
}

/// Reads `dino`, whose status component is `status`.
pub fn study(dino: usize, status: usize, wild: bool) -> Study {
    let mode = game_mode();
    let class = reflect::class_name(dino);
    let aggressive = crate::census::aggression::measured_player_desire(&class)
        .unwrap_or_else(|| crate::census::aggression::inspect_ai(dino).sight_targets);
    let flag = |field| reflect::get_bool(dino, field).unwrap_or(false);
    let tameable = flag("bCanBeTamed") && !flag("bPreventSleepingTame") && !flag("bForceDisableTaming");
    let torpor_max = nth(status, "MaxStatusValues", TORPOR);

    let taming = (tameable && mode != 0).then(|| {
        let level = reflect::get::<i32>(status, "BaseCharacterLevel").unwrap_or(1).max(1) as f32;
        let base_torpor = number(status, "OriginalMaxTorpor").unwrap_or_else(|| nth(class_cdo(reflect::obj_class(status)), "MaxStatusValues", TORPOR));
        let drain = number(status, "BaseFoodConsumptionRate")?.abs();
        let eater = Eater {
            required: number(dino, "RequiredTameAffinity")? + number(dino, "RequiredTameAffinityPerBaseLevel")? * level,
            ineffectiveness: number(dino, "TameIneffectivenessByAffinity")?,
            eat_interval_s: number(dino, "TamingFoodConsumeInterval")?,
            food_drain: drain
                * number(status, "ProneWaterFoodConsumptionMultiplier").unwrap_or(1.0)
                * number(status, "ExtraFoodConsumptionMultiplier").unwrap_or(1.0)
                * number(status, "FoodConsumptionMultiplier").unwrap_or(1.0)
                * rate(mode, "DinoCharacterFoodDrainMultiplier")
                * rate(mode, "WildDinoCharacterFoodDrainMultiplier"),
            torpor_max,
            // `GetStatusValueRecoveryRate`: a wild one sheds torpor faster the more it holds.
            torpor_drain: nth(status, "RecoveryRateStatusValue", TORPOR).abs()
                * number(status, "KnockedOutTorpidityRecoveryRateMultiplier")?
                * (torpor_max / base_torpor.max(1.0)).powf(0.525)
                * rate(mode, "WildDinoTorporDrainMultiplier"),
        };
        best_tame(&eater, &bites(dino, rate(mode, "TamingSpeedMultiplier")))
    });
    let taming = taming.flatten();
    let share = arrow_share(dino);
    Study {
        temper: if aggressive { "Aggressive" } else { "Passive" }.into(),
        knock: (tameable && torpor_max > 0.0 && share > 0.0).then(|| torpor_max / share),
        breeding: breeding(dino),
        stat_max: stat_max(status, mode, wild, taming.as_ref().map_or(1.0, |t| t.effectiveness)),
        taming,
    }
}

/// The most torpor one shot from a tranquilliser weapon `body` carries would give.
pub fn best_shot(body: usize) -> Option<f32> {
    let inventory = reflect::get::<usize>(body, "MyInventoryComponent").filter(|&i| unsafe { is_valid_uobj(i) })?;
    ["ItemSlots", "InventoryItems", "EquippedItems"]
        .iter()
        .flat_map(|&field| reflect::object_array(inventory, field, 2048).unwrap_or_default())
        .filter(|&item| unsafe { is_valid_uobj(item) })
        .filter_map(|item| {
            let name = reflect::class_name(item);
            let torpor = TRANQ_WEAPONS.iter().find(|(class, _)| *class == name)?.1;
            let values = read_fixed_array::<u16, 8>(item, "ItemStatValues")?;
            let damage = compute_item_stat(&read_item_stat_infos(item)[ITEM_STAT_WEAPON_DAMAGE], values[ITEM_STAT_WEAPON_DAMAGE]);
            Some(torpor * damage.filter(|&d| d > 0.0).unwrap_or(1.0))
        })
        .max_by(f32::total_cmp)
}
