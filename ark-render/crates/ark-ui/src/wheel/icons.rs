//! The ARK icon on every wheel slice, so no slice is text only. Pure.
//!
//! All icons are ARK's own cooked UI textures (`crate::tex`, loaded from the player's game
//! files). Wheel orders have a fixed icon; a tame's stock commands (`GetMultiUseEntries`) carry
//! only a label, so their icon comes from the words in ARK's English label, with the tame icon
//! for anything unknown.

use super::order::Order;
use crate::tex::ArkUiTex;

pub fn order_icon(o: Order) -> ArkUiTex {
    match o {
        Order::Ping => ArkUiTex::IconMapMarker,
        Order::Waypoint => ArkUiTex::PoiLocation,
        Order::Map => ArkUiTex::IconExploration,
        Order::WeaponLight => ArkUiTex::IconCrosshair,
        Order::NameTags => ArkUiTex::IconRename,
        Order::FollowAll => ArkUiTex::HubTameGroup,
        Order::StayAll => ArkUiTex::PoiWait,
        Order::MoveTo => ArkUiTex::StatSpeed,
        Order::Attack => ArkUiTex::PoiKill,
        Order::Aggressive => ArkUiTex::StatMelee,
        Order::Neutral => ArkUiTex::StatFortitude,
        Order::Passive => ArkUiTex::StatTorpor,
    }
}

/// First match wins, so the more specific words come first ("stop following" is a stop).
const COMMAND_WORDS: &[(&[&str], ArkUiTex)] = &[
    (&["attack", "target"], ArkUiTex::PoiKill),
    (&["aggress"], ArkUiTex::StatMelee),
    (&["neutral"], ArkUiTex::StatFortitude),
    (&["passive"], ArkUiTex::StatTorpor),
    (&["stop", "stay", "wait"], ArkUiTex::PoiWait),
    (&["follow"], ArkUiTex::HubTameGroup),
    (&["wander"], ArkUiTex::StatSpeed),
    (&["ride", "mount"], ArkUiTex::HubTame),
    (&["inventory", "access"], ArkUiTex::HubInventory),
    (&["pet", "cuddle", "imprint", "hug"], ArkUiTex::StatHealth),
    (&["name"], ArkUiTex::IconRename),
    (&["turret"], ArkUiTex::IconCrosshair),
    (&["feed", "eat", "food"], ArkUiTex::StatFood),
    (&["drink", "water"], ArkUiTex::StatWater),
    (&["mate", "breed"], ArkUiTex::GenderFemale),
    (&["land", "dismount"], ArkUiTex::ArrowDown),
    (&["move", "go to", "come"], ArkUiTex::PoiLocation),
    (&["weight", "carry", "drop"], ArkUiTex::StatWeight),
    (&["tribe", "ally", "transfer", "owner", "rank"], ArkUiTex::IconTribeRank),
    (&["back", "exit", "close"], ArkUiTex::ExitIcon),
    (&["option", "behav", "setting", "more"], ArkUiTex::IconSettings),
];

/// Icon for a tame command from its label.
pub fn command_icon(label: &str) -> ArkUiTex {
    let l = label.to_ascii_lowercase();
    COMMAND_WORDS
        .iter()
        .find(|(words, _)| words.iter().any(|w| l.contains(w)))
        .map_or(ArkUiTex::HubTame, |(_, tex)| *tex)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_order_has_its_own_icon() {
        let mut seen = Vec::new();
        for o in Order::WHEEL {
            let t = order_icon(o);
            assert!(!seen.contains(&t), "{o:?} shares an icon");
            seen.push(t);
        }
    }

    #[test]
    fn stock_tame_labels_get_matching_icons() {
        assert_eq!(command_icon("Ride"), ArkUiTex::HubTame);
        assert_eq!(command_icon("Access Inventory"), ArkUiTex::HubInventory);
        assert_eq!(command_icon("Set Aggressive"), ArkUiTex::StatMelee);
        assert_eq!(command_icon("Passive"), ArkUiTex::StatTorpor);
        assert_eq!(command_icon("Stop Following"), ArkUiTex::PoiWait, "a stop, not a follow");
        assert_eq!(command_icon("Follow Me"), ArkUiTex::HubTameGroup);
        assert_eq!(command_icon("Enable Wandering"), ArkUiTex::StatSpeed);
        assert_eq!(command_icon("Attack My Target"), ArkUiTex::PoiKill);
        assert_eq!(command_icon("Rename"), ArkUiTex::IconRename);
        assert_eq!(command_icon("Pet"), ArkUiTex::StatHealth);
        assert_eq!(command_icon("Behaviours"), ArkUiTex::IconSettings);
        assert_eq!(command_icon("Something New"), ArkUiTex::HubTame, "unknown still gets an icon");
    }
}
