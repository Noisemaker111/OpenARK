//! Gameplay event taps forwarding damage, deaths, tames, engrams, levels, crafts, builds, harvests,
//! and every actor removal (DestroyActor, FellOutOfWorld, SetLifeSpan; livemods' removal witness) to livemods.
use crate::hook::Prologue;
use crate::hotswap::{attach_hook, attach_hook_tap};
use ark_server_abi::abi::{
    Regs, TAP_CRAFTED, TAP_DAMAGE, TAP_DESTROY, TAP_DIE, TAP_ENGRAM, TAP_FELL_OUT, TAP_HARVEST, TAP_LEVEL_UP,
    TAP_LIFESPAN, TAP_PENETRATION, TAP_PLACE, TAP_TAME,
};
use ark_server_abi::offsets::DESTROY_ACTOR;
use ark_server_abi::removal;
use std::sync::atomic::{AtomicUsize, Ordering};

#[inline]
fn livemods_tap_fn() -> usize {
    unsafe { (*crate::hotswap::host().livemods_tap).load(Ordering::Acquire) }
}

extern "C" fn tap(regs: *const Regs, kind: u32) {
    if kind == TAP_PENETRATION {
        crate::stock_cadence::on_penetration(unsafe { (*regs).rdi });
    }
    let f = livemods_tap_fn();
    if f != 0 {
        let f: unsafe extern "C" fn(u32, *const Regs) = unsafe { std::mem::transmute(f) };
        unsafe { f(kind, regs) };
    } else if kind == TAP_DESTROY {
        early_removal(unsafe { &*regs });
    }
}

static EARLY_REMOVALS: AtomicUsize = AtomicUsize::new(0);

/// Wild dinos destroyed before livemods (and its removal witness) attaches at the first game-mode
/// tick: world load and `BeginPlay` run stock despawn rules too, so boot-time removals print here.
fn early_removal(r: &Regs) {
    use ark_server_abi::{offsets::WILD_TEAM_MAX, reflect, symbols};
    let a = r.rsi;
    if !reflect::is_a(a, "PrimalDinoCharacter") || reflect::get::<i32>(a, "TargetingTeam").is_none_or(|t| t >= WILD_TEAM_MAX) {
        return;
    }
    let n = EARLY_REMOVALS.fetch_add(1, Ordering::Relaxed) + 1;
    if n <= 200 || n.is_power_of_two() {
        let via: Vec<String> = removal::tap_callers(r, 6).into_iter().map(|a| symbols::name(a.saturating_sub(1))).collect();
        let ids = (reflect::get::<u32>(a, "DinoID1").unwrap_or(0), reflect::get::<u32>(a, "DinoID2").unwrap_or(0));
        eprintln!("arkfix: boot removal #{n}: wild {} {}:{} via {}", reflect::class_name(a), ids.0, ids.1, via.join(" < "));
    }
}

static TAKE_DAMAGE_ORIG: AtomicUsize = AtomicUsize::new(0);

/// `APrimalCharacter::TakeDamage`: tapped post-call so analytics receive the applied damage in `xmm[0][0]`.
extern "C" fn take_damage(this: usize, damage: f32, event: usize, instigator: usize, causer: usize) -> f32 {
    let orig: extern "C" fn(usize, f32, usize, usize, usize) -> f32 =
        unsafe { std::mem::transmute(TAKE_DAMAGE_ORIG.load(Ordering::Relaxed)) };
    let applied = orig(this, damage, event, instigator, causer);
    if livemods_tap_fn() != 0 {
        let mut r: Regs = unsafe { std::mem::zeroed() };
        r.rdi = this;
        r.rsi = event;
        r.rdx = instigator;
        r.rcx = causer;
        r.xmm[0][0] = applied;
        tap(&r, TAP_DAMAGE);
    }
    applied
}

struct Tap {
    name: &'static str,
    addr: usize,
    prologue: Prologue,
    kind: u32,
}

macro_rules! frame {
    ($($sub:expr),*) => { Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, $($sub),*]) };
}

fn taps() -> [Tap; 11] {
    [
        Tap { name: "APrimalCharacter::Die", addr: 0xa07860, prologue: frame!(0x48, 0x81, 0xec, 0xc8, 0x01, 0, 0), kind: TAP_DIE },
        Tap { name: "APrimalDinoCharacter::TameDino", addr: 0xac62a0, prologue: frame!(0x48, 0x81, 0xec, 0x68, 0x02, 0, 0), kind: TAP_TAME },
        Tap { name: "AShooterPlayerState::ServerUnlockEngram", addr: 0xfc9740, prologue: frame!(0x48, 0x83, 0xec, 0x18), kind: TAP_ENGRAM },
        Tap {
            name: "AShooterPlayerController::ServerRequestLevelUp_Implementation",
            addr: 0xf6cc30,
            prologue: Prologue(&[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x53, 0x50, 0x41, 0x89, 0xd6]),
            kind: TAP_LEVEL_UP,
        },
        Tap { name: "UPrimalItem::FinishCraftingBlueprint", addr: 0xba7df0, prologue: frame!(0x48, 0x81, 0xec, 0x38, 0x04, 0, 0), kind: TAP_CRAFTED },
        Tap {
            name: "AShooterPlayerController::ServerRequestPlaceStructure_Implementation",
            addr: 0xf55860,
            prologue: frame!(0x48, 0x81, 0xec, 0x98, 0, 0, 0),
            kind: TAP_PLACE,
        },
        Tap { name: "UPrimalHarvestingComponent::GiveHarvestResource", addr: 0xb3c4d0, prologue: frame!(0x48, 0x81, 0xec, 0xd8, 0x02, 0, 0), kind: TAP_HARVEST },
        Tap { name: "UWorld::DestroyActor", addr: DESTROY_ACTOR, prologue: Prologue(removal::DESTROY_ACTOR_PROLOGUE), kind: TAP_DESTROY },
        Tap {
            name: "APrimalCharacter::FellOutOfWorld",
            addr: removal::FELL_OUT_OF_WORLD,
            prologue: Prologue(removal::FELL_OUT_OF_WORLD_PROLOGUE),
            kind: TAP_FELL_OUT,
        },
        Tap { name: "AActor::SetLifeSpan", addr: removal::SET_LIFE_SPAN, prologue: Prologue(removal::SET_LIFE_SPAN_PROLOGUE), kind: TAP_LIFESPAN },
        Tap {
            name: "UShooterCharacterMovement::ResolvePenetrationImpl",
            addr: removal::RESOLVE_PENETRATION,
            prologue: Prologue(removal::RESOLVE_PENETRATION_PROLOGUE),
            kind: TAP_PENETRATION,
        },
    ]
}

const TAP_STEAM_APPROVE: u32 = 0x5701;
const TAP_STEAM_DENY: u32 = 0x5702;
const TAP_NET_CLOSE: u32 = 0x5703;

/// Logs every server-side `UNetConnection::Close` with the exact timeout/caller that fired,
/// elapsed time since last packet, client login/connection state, and live net stats.
extern "C" fn net_close_tap(regs: *const Regs, _kind: u32) {
    let r = unsafe { &*regs };
    crate::friends_gate::on_conn_close(r.rdi);
    let Some(snap) = ark_server_abi::net_drop::snapshot_connection(r.rdi, r) else {
        return;
    };
    eprintln!("{}", ark_server_abi::net_drop::format_drop_line(&snap));
    if let Some(dir) = ark_contracts::paths::resolve_state_dir()
        && let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join(ark_server_abi::net_drop::NET_DROPS_JSONL))
    {
        use std::io::Write;
        let _ = f.write_all(ark_server_abi::net_drop::format_drop_json(&snap).as_bytes());
    }
}

/// Logs Steam's answer to every joining player's ticket: a refusal reaches the player only as
/// "Invalid authentication token", while Steam names the reason here.
extern "C" fn steam_auth_tap(regs: *const Regs, kind: u32) {
    let msg = unsafe { (*regs).rsi };
    let steam_id = ark_server_abi::steam::read_client_auth_steam_id(msg);
    if kind == TAP_STEAM_DENY {
        crate::friends_gate::on_steam_deny(steam_id);
        eprintln!("arkfix: Steam refused a joining player's ticket: {}", ark_server_abi::steam::describe_client_deny(msg));
    } else {
        crate::friends_gate::on_steam_approve(steam_id);
        eprintln!("arkfix: Steam accepted a joining player's ticket: {}", ark_server_abi::steam::describe_client_approve(msg));
    }
}

pub fn install() -> u32 {
    let mut count = 0u32;
    {
        use ark_server_abi::steam::{ON_CLIENT_APPROVE, ON_CLIENT_AUTH_PROLOGUE, ON_CLIENT_DENY};
        for (name, addr, kind) in [("OnClientApprove", ON_CLIENT_APPROVE, TAP_STEAM_APPROVE), ("OnClientDeny", ON_CLIENT_DENY, TAP_STEAM_DENY)] {
            match unsafe { attach_hook_tap(addr, &Prologue(ON_CLIENT_AUTH_PROLOGUE), kind, steam_auth_tap) } {
                Ok(()) => {
                    count += 1;
                    eprintln!("arkfix: tap FOnlineSessionSteam::{name}");
                }
                Err(e) => eprintln!("arkfix: skipped tap FOnlineSessionSteam::{name}: {e}"),
            }
        }
        use ark_server_abi::steam::{INLINE_CHECK_AUTH_TOKEN, INLINE_CHECK_AUTH_TOKEN_PROLOGUE, ORIG_INLINE_CHECK_AUTH_TOKEN, inline_check_auth_token_hook};
        let hook = inline_check_auth_token_hook as extern "C" fn(usize, usize, usize, *mut bool, *mut bool) as usize;
        match unsafe { attach_hook(INLINE_CHECK_AUTH_TOKEN, &Prologue(INLINE_CHECK_AUTH_TOKEN_PROLOGUE), hook, &ORIG_INLINE_CHECK_AUTH_TOKEN) } {
            Ok(()) => {
                count += 1;
                eprintln!("arkfix: tap FOnlineSessionSteam::InlineCheckAuthToken");
            }
            Err(e) => eprintln!("arkfix: skipped tap FOnlineSessionSteam::InlineCheckAuthToken: {e}"),
        }
        use ark_server_abi::net_drop::{NET_CONNECTION_CLOSE, NET_CONNECTION_CLOSE_PROLOGUE};
        match unsafe { attach_hook_tap(NET_CONNECTION_CLOSE, &Prologue(NET_CONNECTION_CLOSE_PROLOGUE), TAP_NET_CLOSE, net_close_tap) } {
            Ok(()) => {
                count += 1;
                eprintln!("arkfix: tap UNetConnection::Close");
            }
            Err(e) => eprintln!("arkfix: skipped tap UNetConnection::Close: {e}"),
        }
    }
    match unsafe { attach_hook(0xa03cd0, &frame!(0x48, 0x81, 0xec, 0x48, 0x05, 0, 0), take_damage as *const () as usize, &TAKE_DAMAGE_ORIG) } {
        Ok(()) => {
            count += 1;
            eprintln!("arkfix: tap APrimalCharacter::TakeDamage");
        }
        Err(e) => eprintln!("arkfix: skipped tap APrimalCharacter::TakeDamage: {e}"),
    }
    for t in taps() {
        match unsafe { attach_hook_tap(t.addr, &t.prologue, t.kind, tap) } {
            Ok(()) => {
                count += 1;
                eprintln!("arkfix: tap {}", t.name);
            }
            Err(e) => eprintln!("arkfix: skipped tap {}: {e}", t.name),
        }
    }
    count
}
