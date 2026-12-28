//! What a dino wears and carries, going into a book and coming out. Destroying a dino destroys its
//! items, so before one is stored what it wears is written into its record and the rest is dropped in
//! a bag. Nothing is destroyed that is not in the record or the bag.

use ark_contracts::spell_book::{ItemSlotKind, StoredItem};
use base64::{Engine, engine::general_purpose::STANDARD};

/// One creature's inventory, as the engine or a test holds it.
pub trait Pack {
    type Item: Copy + PartialEq;
    fn worn(&self) -> Vec<Self::Item>;
    fn carried(&self) -> Vec<Self::Item>;
    fn can_drop(&self, item: Self::Item) -> Result<bool, String>;
    /// The item's record, without its bytes.
    fn describe(&self, item: Self::Item, worn: bool) -> StoredItem;
    fn bytes(&self, item: Self::Item) -> Result<Vec<u8>, String>;
    fn take(&mut self, item: Self::Item) -> bool;
    /// Moves what it can into a bag on the ground.
    fn drop_bag(&mut self) -> Result<(), String>;
    fn give(&mut self, data: &[u8], worn: bool) -> Result<(), String>;
}

/// What storing this dino will do, worked out before anything is touched.
pub struct Plan<I> {
    /// Goes into the record: everything worn, and whatever cannot be dropped.
    pub keep: Vec<StoredItem>,
    worn: Vec<(I, Vec<u8>)>,
    bag: Vec<I>,
}

impl<I> Plan<I> {
    pub fn makes_bag(&self) -> bool {
        !self.bag.is_empty()
    }
}

pub fn plan<P: Pack>(pack: &P) -> Result<Plan<P::Item>, String> {
    let mut plan = Plan { keep: Vec::new(), worn: Vec::new(), bag: Vec::new() };
    let record = |item, worn| -> Result<(StoredItem, Vec<u8>), String> {
        let data = pack.bytes(item).map_err(|e| format!("could not read one of its items: {e}"))?;
        Ok((StoredItem { raw_b64: STANDARD.encode(&data), ..pack.describe(item, worn) }, data))
    };
    let worn = pack.worn();
    for &item in &worn {
        let (stored, data) = record(item, true)?;
        plan.keep.push(stored);
        plan.worn.push((item, data));
    }
    for item in pack.carried() {
        if worn.contains(&item) {
            continue;
        }
        if pack.can_drop(item)? {
            plan.bag.push(item);
        } else {
            plan.keep.push(record(item, false)?.0);
        }
    }
    Ok(plan)
}

/// Takes the worn items off and bags the rest. On an error the worn items are back on and the dino
/// must not be destroyed; whatever did reach a bag is on the ground.
pub fn strip<P: Pack>(pack: &mut P, plan: &Plan<P::Item>) -> Result<(), String> {
    let mut off: Vec<&[u8]> = Vec::new();
    let mut work = || {
        for (item, data) in &plan.worn {
            if !pack.take(*item) {
                return Err("could not take its saddle off".to_string());
            }
            off.push(data);
        }
        if plan.makes_bag() {
            pack.drop_bag()?;
            let left = pack.carried();
            if plan.bag.iter().any(|item| left.contains(item)) {
                return Err("its inventory would not go into a bag; take the items out first".into());
            }
        }
        Ok(())
    };
    let done = work();
    if done.is_err() {
        for data in off {
            if let Err(e) = pack.give(data, true) {
                eprintln!("spellbook: could not put a worn item back: {e}");
            }
        }
    }
    done
}

/// Puts the recorded items onto a freshly spawned dino. Whatever of the same class it spawned with is
/// replaced, so a species' own default items are not doubled. Records from before items were saved
/// have no bytes and nothing to give.
pub fn dress<P: Pack>(pack: &mut P, stored: &[StoredItem]) -> Result<(), String> {
    let saved: Vec<(&StoredItem, Vec<u8>)> = stored
        .iter()
        .filter(|s| !s.raw_b64.is_empty())
        .map(|s| Ok((s, STANDARD.decode(&s.raw_b64).map_err(|e| format!("a saved item is unreadable: {e}"))?)))
        .collect::<Result<_, String>>()?;
    let mut fresh = pack.worn();
    for item in pack.carried() {
        if !fresh.contains(&item) {
            fresh.push(item);
        }
    }
    for item in fresh {
        let class = pack.describe(item, false).class_path;
        if saved.iter().any(|(s, _)| s.class_path == class) && !pack.take(item) {
            return Err("could not clear the way for its saved items".into());
        }
    }
    for (stored, data) in saved {
        pack.give(&data, stored.slot_kind != ItemSlotKind::Inventory)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Debug, PartialEq)]
    struct Thing {
        id: u32,
        /// The bytes carry all of it: class, then quality.
        class: &'static str,
        quality: u8,
        droppable: bool,
    }

    #[derive(Default)]
    struct Fake {
        worn: Vec<Thing>,
        carried: Vec<Thing>,
        bag: Vec<Thing>,
        ids: u32,
        no_bag: bool,
        no_equip: bool,
    }

    fn thing(id: u32, class: &'static str, quality: u8) -> Thing {
        Thing { id, class, quality, droppable: true }
    }

    impl Fake {
        fn find(&self, id: u32) -> &Thing {
            self.worn.iter().chain(&self.carried).find(|t| t.id == id).unwrap()
        }
    }

    impl Pack for Fake {
        type Item = u32;
        fn worn(&self) -> Vec<u32> {
            self.worn.iter().map(|t| t.id).collect()
        }
        fn carried(&self) -> Vec<u32> {
            self.carried.iter().map(|t| t.id).collect()
        }
        fn can_drop(&self, item: u32) -> Result<bool, String> {
            Ok(self.find(item).droppable)
        }
        fn describe(&self, item: u32, worn: bool) -> StoredItem {
            let t = self.find(item);
            StoredItem {
                class_path: t.class.into(),
                custom_name: String::new(),
                quantity: 1,
                quality: t.quality,
                durability: 0.0,
                armor: 0.0,
                damage: 0.0,
                slot_kind: if worn { ItemSlotKind::Saddle } else { ItemSlotKind::Inventory },
                skin_class: None,
                color_ids: [0; 6],
                raw_b64: String::new(),
            }
        }
        fn bytes(&self, item: u32) -> Result<Vec<u8>, String> {
            let t = self.find(item);
            Ok(format!("{} {}", t.class, t.quality).into_bytes())
        }
        fn take(&mut self, item: u32) -> bool {
            self.worn.retain(|t| t.id != item);
            self.carried.retain(|t| t.id != item);
            true
        }
        fn drop_bag(&mut self) -> Result<(), String> {
            if !self.no_bag {
                let (out, stay) = std::mem::take(&mut self.carried).into_iter().partition(|t| t.droppable);
                self.bag = out;
                self.carried = stay;
            }
            Ok(())
        }
        fn give(&mut self, data: &[u8], worn: bool) -> Result<(), String> {
            if worn && self.no_equip {
                return Err("it would not go back on".into());
            }
            let text = std::str::from_utf8(data).unwrap();
            let (class, quality) = text.split_once(' ').unwrap();
            let class = ["saddle", "meat", "gem"].into_iter().find(|c| *c == class).unwrap();
            self.ids += 1;
            let t = thing(100 + self.ids, class, quality.parse().unwrap());
            if worn { self.worn.push(t) } else { self.carried.push(t) }
            Ok(())
        }
    }

    fn loaded() -> Fake {
        let mut gem = thing(2, "gem", 3);
        gem.droppable = false;
        let meat = (10..310).map(|id| thing(id, "meat", 0));
        Fake { worn: vec![thing(1, "saddle", 5)], carried: meat.chain([gem]).collect(), ..Fake::default() }
    }

    fn classes(things: &[Thing]) -> Vec<(&str, u8)> {
        things.iter().map(|t| (t.class, t.quality)).collect()
    }

    /// The saddle goes into the record and comes back worn; a full inventory goes into the bag.
    #[test]
    fn saddle_stays_and_the_rest_is_bagged() {
        let mut dino = loaded();
        let plan = plan(&dino).unwrap();
        assert!(plan.makes_bag());
        strip(&mut dino, &plan).unwrap();
        assert_eq!((dino.worn.len(), dino.bag.len()), (0, 300));
        assert_eq!(plan.keep.len(), 2, "the saddle and the item that cannot be dropped");

        // The species spawns with its own copy of the undroppable item.
        let mut back = Fake { carried: vec![thing(7, "gem", 0)], ..Fake::default() };
        dress(&mut back, &plan.keep).unwrap();
        assert_eq!(classes(&back.worn), [("saddle", 5)]);
        assert_eq!(classes(&back.carried), [("gem", 3)]);
    }

    #[test]
    fn no_bag_means_nothing_changes() {
        let mut dino = loaded();
        dino.no_bag = true;
        let plan = plan(&dino).unwrap();
        assert!(strip(&mut dino, &plan).is_err());
        assert_eq!(classes(&dino.worn), [("saddle", 5)]);
        assert_eq!((dino.carried.len(), dino.bag.len()), (301, 0));
    }

    #[test]
    fn a_saddle_that_will_not_go_on_fails_the_summon() {
        let plan = plan(&loaded()).unwrap();
        let mut back = Fake { no_equip: true, ..Fake::default() };
        assert!(dress(&mut back, &plan.keep).is_err());
    }

    /// Books written before items were saved name them without their bytes.
    #[test]
    fn an_old_record_opens_with_nothing_to_give() {
        let mut old = plan(&loaded()).unwrap().keep;
        for item in &mut old {
            item.raw_b64.clear();
        }
        let mut back = Fake::default();
        dress(&mut back, &old).unwrap();
        assert!(back.worn.is_empty() && back.carried.is_empty());
    }
}
