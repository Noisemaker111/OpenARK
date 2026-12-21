//! The ammo wheel's list: which inventory stacks can load into the equipped weapon. Pure.
//!
//! ASE switches ammo by dragging an ammo item onto the weapon item: the ammo item lists the
//! weapon item classes it drops onto (`UPrimalItem::SupportDragOntoItemClasses`) and the weapon
//! it turns the gun into (`AmmoSupportDragOntoWeaponItemWeaponTemplate(s)`); the weapon item's
//! `InitializeItem` then spawns that weapon (pdbscan, 2026-12-13). The ammo in the gun is the
//! equipped weapon's `AShooterWeapon::WeaponAmmoItemTemplate`.
//!
//! The wheel is the player's options, each ammo type once, and the one in the gun says EQUIPPED
//! on its own slot. There is never a separate slot for what is in the gun (Jon, 2026-12-20: "the
//! options with one of them also saying equipped on it, not a separate one for equipped or
//! loaded"). Two things used to add one: running out of the type in the gun (a `x0` slot), and a
//! stacking mod (Ultra Stacks `Remap_Items`, `livemods::item_remap`) giving the bag's arrows
//! another class than the gun's template, so the same arrow showed twice. Types are therefore one
//! slot per class and per name. Out of the type in the gun with tranqs in the bag (Jon's taming
//! loadout, 2026-12-14) the wheel still opens, on the tranqs alone.

/// One inventory stack, as read from game memory.
#[derive(Clone, Debug, PartialEq)]
pub struct StackFacts {
    /// The `UPrimalItem*` itself (used to switch).
    pub item: usize,
    /// Its `UClass*` (stacks of one ammo type share it).
    pub class: usize,
    pub name: String,
    pub quantity: i32,
    /// `FTexture*` of its icon, 0 when not loaded.
    pub icon_res: usize,
    /// `SupportDragOntoItemClasses` contains the equipped weapon item's class.
    pub drops_onto_weapon: bool,
    /// It names a weapon to become (`AmmoSupportDragOntoWeaponItemWeaponTemplate(s)`).
    pub has_ammo_weapon: bool,
}

/// The equipped weapon's loaded ammo type, read from its class defaults (it may have no stack).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LoadedAmmo {
    /// `WeaponAmmoItemTemplate` (`UClass*`), 0 for none.
    pub class: usize,
    /// The class default object's `DescriptiveNameBase`.
    pub name: String,
    /// `FTexture*` of the class default icon, 0 when not loaded.
    pub icon_res: usize,
}

/// One slice of the ammo wheel: every stack of one ammo type added together.
#[derive(Clone, Debug, PartialEq)]
pub struct AmmoOption {
    pub class: usize,
    /// First stack of this type; the switch drags this one onto the weapon.
    pub item: usize,
    pub name: String,
    pub count: i32,
    pub icon_res: usize,
    /// The type in the gun right now (the slot says EQUIPPED; picking it does nothing).
    pub equipped: bool,
}

/// Ammo types in the bag the weapon can take, in inventory order, each once, with the one in the
/// gun marked `equipped`. Empty unless there is at least one other type to switch to.
pub fn build_options(stacks: &[StackFacts], loaded: &LoadedAmmo) -> Vec<AmmoOption> {
    let loaded_name = display_name(&loaded.name);
    let is_in_gun = |class: usize, name: &str| {
        (loaded.class != 0 && class == loaded.class) || (!loaded.name.trim().is_empty() && same_name(name, &loaded_name))
    };
    let mut out: Vec<AmmoOption> = Vec::new();
    for s in stacks {
        if s.class == 0 || s.item == 0 || s.quantity <= 0 {
            continue;
        }
        let name = display_name(&s.name);
        let in_gun = is_in_gun(s.class, &name);
        if !(s.drops_onto_weapon && s.has_ammo_weapon) && !in_gun {
            continue;
        }
        let named = !s.name.trim().is_empty();
        if let Some(o) = out.iter_mut().find(|o| o.class == s.class || (named && same_name(&o.name, &name))) {
            o.count = o.count.saturating_add(s.quantity);
            o.equipped |= in_gun;
            if o.icon_res == 0 {
                o.icon_res = s.icon_res;
            }
            continue;
        }
        out.push(AmmoOption { class: s.class, item: s.item, name, count: s.quantity, icon_res: s.icon_res, equipped: in_gun });
    }
    if out.iter().any(|o| !o.equipped) { out } else { Vec::new() }
}

fn same_name(a: &str, b: &str) -> bool {
    a.trim().eq_ignore_ascii_case(b.trim())
}

fn display_name(name: &str) -> String {
    if name.trim().is_empty() { "Ammo".into() } else { name.trim().to_string() }
}

/// `1234` -> `"x1,234"`, as ARK shows stack counts.
pub fn format_count(n: i32) -> String {
    let digits = n.max(0).to_string();
    let mut out = String::with_capacity(digits.len() + 4);
    out.push('x');
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stack(item: usize, class: usize, name: &str, qty: i32, drops: bool) -> StackFacts {
        StackFacts {
            item,
            class,
            name: name.into(),
            quantity: qty,
            icon_res: 0,
            drops_onto_weapon: drops,
            has_ammo_weapon: drops,
        }
    }

    fn loaded(class: usize, name: &str) -> LoadedAmmo {
        LoadedAmmo { class, name: name.into(), icon_res: 0 }
    }

    /// Jon's rule (2026-12-20): every type once, exactly one says EQUIPPED when the gun's type is
    /// in the bag, none when it is not. Fails on a second slot for the same type or a lost mark.
    pub(crate) fn assert_each_type_once(o: &[AmmoOption], in_gun: Option<&str>) {
        for (i, a) in o.iter().enumerate() {
            let twin = o.iter().skip(i + 1).find(|b| b.class == a.class || b.name.eq_ignore_ascii_case(&a.name));
            assert!(twin.is_none(), "{} appears twice: {o:?}", a.name);
        }
        let marked: Vec<&str> = o.iter().filter(|a| a.equipped).map(|a| a.name.as_str()).collect();
        assert_eq!(marked, in_gun.into_iter().collect::<Vec<_>>(), "equipped mark: {o:?}");
        assert!(o.iter().all(|a| a.item != 0 && a.count > 0), "every slot is a real stack in the bag: {o:?}");
    }

    #[test]
    fn crossbow_lists_each_arrow_type_once_with_summed_counts() {
        let stacks = vec![
            stack(1, 10, "Stone Arrow", 40, true),
            stack(2, 20, "Tranquilizer Arrow", 12, true),
            stack(3, 99, "Thatch", 100, false),
            stack(4, 10, "Stone Arrow", 60, true),
            stack(5, 30, "Flame Arrow", 0, true),
        ];
        let o = build_options(&stacks, &loaded(10, "Stone Arrow"));
        assert_each_type_once(&o, Some("Stone Arrow"));
        assert_eq!(o.len(), 2);
        assert_eq!((o[0].name.as_str(), o[0].count, o[0].item, o[0].equipped), ("Stone Arrow", 100, 1, true));
        assert_eq!((o[1].name.as_str(), o[1].count, o[1].equipped), ("Tranquilizer Arrow", 12, false));
    }

    /// Ultra Stacks remaps the bag's arrows to its own classes while the crossbow's template stays
    /// the stock class: the stock-class "Stone Arrow" in the gun and the mod-class "Stone Arrow"
    /// x100 in the bag are one option, marked EQUIPPED, not two slots.
    #[test]
    fn a_stacking_mod_class_of_the_arrow_in_the_gun_is_the_same_slot() {
        let stacks = vec![
            stack(1, 0x7A99, "Stone Arrow", 100, true),
            stack(2, 0x7A10, "Tranquilizer Arrow", 40, true),
            stack(3, 0x7A98, "Tranquilizer Arrow", 5, true),
        ];
        let o = build_options(&stacks, &loaded(0x7A00, "Stone Arrow"));
        assert_each_type_once(&o, Some("Stone Arrow"));
        let names: Vec<(&str, i32, bool)> = o.iter().map(|x| (x.name.as_str(), x.count, x.equipped)).collect();
        assert_eq!(names, vec![("Stone Arrow", 100, true), ("Tranquilizer Arrow", 45, false)]);
    }

    #[test]
    fn a_single_ammo_type_gives_no_wheel() {
        let stacks = vec![stack(1, 10, "Simple Bullet", 50, false), stack(2, 99, "Stone", 3, false)];
        assert!(build_options(&stacks, &loaded(10, "Simple Bullet")).is_empty(), "only the type in the gun: R stays plain reload");
        assert!(build_options(&[], &loaded(10, "Simple Bullet")).is_empty(), "nothing at all to load");
    }

    /// Jon's game, 2026-12-14 (`wheel:status`): `in hand: Crossbow | loaded: (none in inventory) |
    /// clip 0`. The crossbow is on stone arrows, the bag holds only tranq arrows (a taming
    /// loadout): the wheel opens on the tranqs, with no `Stone Arrow x0` slot beside them.
    #[test]
    fn empty_crossbow_with_only_tranq_arrows_offers_the_tranqs_alone() {
        let stacks = vec![
            stack(1, 0x7A10, "Tranquilizer Arrow", 37, true),
            stack(2, 0x9900, "Raw Meat", 4, false),
            stack(3, 0x7A10, "Tranquilizer Arrow", 100, true),
        ];
        let o = build_options(&stacks, &loaded(0x7A00, "Stone Arrow"));
        assert_each_type_once(&o, None);
        assert_eq!(o.len(), 1, "{o:?}");
        assert_eq!((o[0].name.as_str(), o[0].count, o[0].equipped, o[0].item), ("Tranquilizer Arrow", 137, false, 1));
    }

    /// The longneck on simple rifle ammo with only tranq darts in the bag: the same case.
    #[test]
    fn empty_longneck_with_only_tranq_darts_offers_the_darts() {
        let stacks = vec![stack(7, 0x5D20, "Tranquilizer Dart", 25, true)];
        let o = build_options(&stacks, &loaded(0x5D10, "Simple Rifle Ammo"));
        let names: Vec<(&str, i32, bool)> = o.iter().map(|x| (x.name.as_str(), x.count, x.equipped)).collect();
        assert_eq!(names, vec![("Tranquilizer Dart", 25, false)]);
    }

    #[test]
    fn the_type_in_the_gun_shows_even_when_it_cannot_be_dragged() {
        let stacks = vec![stack(1, 10, "Stone Arrow", 7, false), stack(2, 20, "Tranq Arrow", 3, true)];
        let o = build_options(&stacks, &loaded(10, "Stone Arrow"));
        assert_each_type_once(&o, Some("Stone Arrow"));
        assert_eq!(o.len(), 2);
        // Out of the type in the gun with two other types: just those two.
        let stacks = vec![stack(2, 20, "Tranq Arrow", 3, true), stack(3, 30, "Metal Arrow", 9, true)];
        let o = build_options(&stacks, &loaded(10, "Stone Arrow"));
        assert_each_type_once(&o, None);
        let names: Vec<&str> = o.iter().map(|x| x.name.as_str()).collect();
        assert_eq!(names, vec!["Tranq Arrow", "Metal Arrow"]);
    }

    #[test]
    fn blank_names_and_null_pointers_are_handled() {
        let stacks = vec![stack(0, 10, "x", 1, true), stack(1, 0, "x", 1, true), stack(2, 10, "  ", 1, true), stack(3, 20, "B", 1, true)];
        let o = build_options(&stacks, &LoadedAmmo::default());
        assert_eq!(o.len(), 2);
        assert_eq!(o[0].name, "Ammo");
        assert!(o.iter().all(|a| !a.equipped), "unknown type in the gun marks nothing");
        let o = build_options(&[stack(3, 20, "Ammo", 1, true), stack(4, 30, " ", 1, true)], &loaded(10, " "));
        assert_eq!(o.len(), 2, "a blank name never merges two classes: {o:?}");
        assert!(o.iter().all(|a| !a.equipped), "a blank name in the gun marks nothing");
    }

    #[test]
    fn counts_format_like_ark() {
        assert_eq!(format_count(7), "x7");
        assert_eq!(format_count(100), "x100");
        assert_eq!(format_count(1234), "x1,234");
        assert_eq!(format_count(1_000_000), "x1,000,000");
        assert_eq!(format_count(-5), "x0");
    }
}
