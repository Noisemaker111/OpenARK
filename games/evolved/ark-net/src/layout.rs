//! The server's net layouts for a session (`ark_contracts::net_layout`, dumped by arkfix while the
//! rig player is connected), indexed the way the payload readers look them up: a class's net cache
//! with its supers (`FClassNetCache::GetFromIndex`), a class's or RPC's rep layout (keyed by the
//! owner's path), and what each NetGUID names. NetGUIDs the dump no longer has (an actor destroyed
//! before it was taken) come from the session's own export blocks.
use ark_contracts::net_layout::{ClassCache, Dump, Field, Layout};
use std::collections::HashMap;

#[derive(Default)]
pub struct Index {
    pub classes: HashMap<String, ClassCache>,
    pub layouts: HashMap<String, Layout>,
    /// NetGUID -> (object path, its class's path); `-` when the dump's object was gone.
    pub guids: HashMap<u32, (String, String)>,
}

impl Index {
    pub fn new(d: Dump) -> Self {
        Self {
            guids: d.guids.into_iter().map(|g| (g.guid, (g.path, g.class))).collect(),
            classes: d.classes.into_iter().map(|c| (c.class.clone(), c)).collect(),
            layouts: d.layouts.into_iter().map(|l| (l.owner.clone(), l)).collect(),
        }
    }

    /// The field at `rep_index` for an object of `class` and the path of the class that declares it.
    pub fn field(&self, class: &str, rep_index: i32) -> Option<(String, &Field)> {
        let mut c = self.classes.get(class)?;
        for _ in 0..64 {
            if (c.fields_base..c.max_index()).contains(&rep_index) {
                return c.fields.iter().find(|f| f.index == rep_index).map(|f| (c.class.clone(), f));
            }
            c = self.classes.get(&c.super_class)?;
        }
        None
    }

    /// `FClassNetCache::GetMaxIndex` of `class`.
    pub fn max_index(&self, class: &str) -> Option<i32> {
        self.classes.get(class).map(ClassCache::max_index)
    }

    /// The path a NetGUID names, from the dump.
    pub fn path(&self, guid: u32) -> Option<&str> {
        self.guids.get(&guid).map(|g| g.0.as_str()).filter(|p| *p != "-")
    }

    /// The class of the object a NetGUID names, from the dump.
    pub fn class(&self, guid: u32) -> Option<&str> {
        self.guids.get(&guid).map(|g| g.1.as_str()).filter(|p| *p != "-")
    }
}

/// The class an archetype path stands for: a class default object `<outer>.Default__<Class>` is
/// `<outer>.<Class>`.
pub fn class_of_default(path: &str) -> Option<String> {
    let (outer, name) = path.rsplit_once('.')?;
    name.strip_prefix("Default__").map(|c| format!("{outer}.{c}"))
}

/// The class of a stably-named default subobject, by its name (the last path segment): the
/// character's movement, status, and inventory components the engine attaches by default.
/// Their NetGUIDs name the subobject, not its class, so payloads on them need this table.
pub fn class_of_default_subobject(path: &str) -> Option<String> {
    let class = match path.rsplit('.').next()? {
        "CharMoveComp" => "/Script/Engine.CharacterMovementComponent",
        "PlayerCharacterStatus" | "MyCharacterStatusComponent" => "/Script/ShooterGame.PrimalCharacterStatusComponent",
        "PrimalInventory1" | "MyInventoryComponent" => "/Script/ShooterGame.PrimalInventoryComponent",
        _ => return None,
    };
    Some(class.to_string())
}

/// `FMath::CeilLogTwo`: the bits a byte property with an enum of `names` names uses
/// (`UByteProperty::NetSerializeItem`: `CeilLogTwo(Enum->Names.Num() - 1)`).
pub fn enum_bits(names: u32) -> u8 {
    let x = names.saturating_sub(1);
    if x <= 1 {
        return 0;
    }
    (32 - (x - 1).leading_zeros()) as u8
}
