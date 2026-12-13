//! The ammo wheel's list: which inventory stacks can load into the equipped weapon. Pure.
//!
//! ASE switches ammo by dragging an ammo item onto the weapon item: the ammo item lists the
//! weapon item classes it drops onto (`UPrimalItem::SupportDragOntoItemClasses`) and the weapon
//! it turns the gun into (`AmmoSupportDragOntoWeaponItemWeaponTemplate(s)`); the weapon item's
//! `InitializeItem` then spawns that weapon (pdbscan, 2026-12-13). The loaded ammo is the equipped
//! weapon's `AShooterWeapon::WeaponAmmoItemTemplate`.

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

/// One slice of the ammo wheel: every stack of one ammo type added together.
#[derive(Clone, Debug, PartialEq)]
pub struct AmmoOption {
    pub class: usize,
    /// First stack of this type; the switch drags this one onto the weapon.
    pub item: usize,
    pub name: String,
    pub count: i32,
    pub icon_res: usize,
    /// Loaded right now.
    pub loaded: bool,
}

/// Ammo types the weapon can switch to, in inventory order, with the loaded one marked.
/// The loaded type is listed even when its own stack cannot be dragged (so the wheel shows what
/// is in the gun). Empty unless there are at least two types to choose between.
pub fn build_options(stacks: &[StackFacts], loaded_class: usize) -> Vec<AmmoOption> {
    let mut out: Vec<AmmoOption> = Vec::new();
    for s in stacks {
        if s.class == 0 || s.item == 0 || s.quantity <= 0 {
            continue;
        }
        let switchable = s.drops_onto_weapon && s.has_ammo_weapon;
        let loaded = s.class == loaded_class;
        if !switchable && !loaded {
            continue;
        }
        if let Some(o) = out.iter_mut().find(|o| o.class == s.class) {
            o.count = o.count.saturating_add(s.quantity);
            if o.icon_res == 0 {
                o.icon_res = s.icon_res;
            }
            continue;
        }
        out.push(AmmoOption {
            class: s.class,
            item: s.item,
            name: if s.name.trim().is_empty() { "Ammo".into() } else { s.name.trim().to_string() },
            count: s.quantity,
            icon_res: s.icon_res,
            loaded,
        });
    }
    if out.len() < 2 { Vec::new() } else { out }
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

    #[test]
    fn crossbow_lists_each_arrow_type_once_with_summed_counts() {
        let stacks = vec![
            stack(1, 10, "Stone Arrow", 40, true),
            stack(2, 20, "Tranquilizer Arrow", 12, true),
            stack(3, 99, "Thatch", 100, false),
            stack(4, 10, "Stone Arrow", 60, true),
            stack(5, 30, "Flame Arrow", 0, true),
        ];
        let o = build_options(&stacks, 10);
        assert_eq!(o.len(), 2);
        assert_eq!((o[0].name.as_str(), o[0].count, o[0].item, o[0].loaded), ("Stone Arrow", 100, 1, true));
        assert_eq!((o[1].name.as_str(), o[1].count, o[1].loaded), ("Tranquilizer Arrow", 12, false));
    }

    #[test]
    fn a_single_ammo_type_gives_no_wheel() {
        let stacks = vec![stack(1, 10, "Simple Bullet", 50, false), stack(2, 99, "Stone", 3, false)];
        assert!(build_options(&stacks, 10).is_empty(), "only the loaded type: R stays plain reload");
        assert!(build_options(&[], 10).is_empty());
        let one_alt = vec![stack(1, 20, "Tranq", 5, true)];
        assert!(build_options(&one_alt, 0).is_empty());
    }

    #[test]
    fn loaded_type_shows_even_when_it_cannot_be_dragged() {
        let stacks = vec![stack(1, 10, "Stone Arrow", 7, false), stack(2, 20, "Tranq Arrow", 3, true)];
        let o = build_options(&stacks, 10);
        assert_eq!(o.len(), 2);
        assert!(o[0].loaded && !o[1].loaded);
        // Out of the loaded type: two other switchable types still make a wheel.
        let stacks = vec![stack(2, 20, "Tranq Arrow", 3, true), stack(3, 30, "Metal Arrow", 9, true)];
        let o = build_options(&stacks, 10);
        assert_eq!(o.iter().filter(|x| x.loaded).count(), 0);
        assert_eq!(o.len(), 2);
    }

    #[test]
    fn blank_names_and_null_pointers_are_handled() {
        let stacks = vec![stack(0, 10, "x", 1, true), stack(1, 0, "x", 1, true), stack(2, 10, "  ", 1, true), stack(3, 20, "B", 1, true)];
        let o = build_options(&stacks, 0);
        assert_eq!(o.len(), 2);
        assert_eq!(o[0].name, "Ammo");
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
