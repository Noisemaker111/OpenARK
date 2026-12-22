//! The middle wheel's fixed orders: which slices, in what order, labelled how. Pure.

use super::hold::Ring;

/// One middle-wheel choice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Order {
    Ping,
    Waypoint,
    Map,
    WeaponLight,
    NameTags,
    FollowAll,
    StayAll,
    MoveTo,
    Attack,
    Aggressive,
    Neutral,
    Passive,
}

impl Order {
    /// Right half, the dino side, top to bottom; then the left half, the player side, bottom to
    /// top (Waypoint sits right beside Ping at the top-left for quick hold-flick-release).
    pub const WHEEL: [Order; 12] = [
        Order::FollowAll,
        Order::StayAll,
        Order::MoveTo,
        Order::Attack,
        Order::Aggressive,
        Order::Neutral,
        Order::Passive,
        Order::NameTags,
        Order::WeaponLight,
        Order::Map,
        Order::Waypoint,
        Order::Ping,
    ];
    pub const RING: Ring = Ring::Halves { right: 7, left: 5 };

    pub fn label(self) -> &'static str {
        match self {
            Order::Ping => "Ping",
            Order::Waypoint => "Waypoint",
            Order::Map => "Map",
            Order::WeaponLight => "Weapon Light",
            Order::NameTags => "Name Tags",
            Order::FollowAll => "Follow Me",
            Order::StayAll => "Stop & Stay",
            Order::MoveTo => "Move Here",
            Order::Attack => "Attack Target",
            Order::Aggressive => "Aggressive",
            Order::Neutral => "Neutral",
            Order::Passive => "Passive",
        }
    }

    /// `TriggerPlayerAction` index, for the orders ARK's whistle radial already has.
    pub fn player_action(self) -> Option<i32> {
        match self {
            Order::FollowAll => Some(1),
            Order::StayAll => Some(3),
            Order::Aggressive => Some(5),
            Order::Neutral => Some(6),
            Order::Passive => Some(7),
            Order::Attack => Some(9),
            _ => None,
        }
    }
}
