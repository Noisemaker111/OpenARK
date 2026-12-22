//! `OpenARK.exe game action wheel:<what>`: the agent pipe drives the same wheel state a held key
//! does, so rig proofs (and screenshots of an open wheel) need no real mouse. Game thread.
//!
//! `wheel:commands`, `wheel:ammo`, `wheel:tame` open that wheel and keep it open (sticky, as a
//! tame sub-menu is); `wheel:hover:<n>` puts the cursor on slice n; `wheel:pick` confirms the
//! hovered slice; `wheel:<kind>:<n>` does all three; `wheel:close` cancels. Every answer lists the
//! open wheel's slices so the caller sees what it picks. `wheel:status` reports the weapon in
//! hand, its loaded ammo and clip, and an ammo switch in progress; `wheel:equip:<name>` uses the
//! first inventory item named like that (ARK's own item use, as its hotbar key does).

use core::ffi::c_void;

use super::{Kind, Order, State, game, open_middle_wheel, run_pending, with_state};
use crate::wheel::ammo::build_options;

fn kind_of(word: &str) -> Option<Kind> {
    match word {
        "commands" | "orders" => Some(Kind::Orders),
        "ammo" => Some(Kind::Ammo),
        "tame" => Some(Kind::Tame),
        _ => None,
    }
}

/// The open wheel's slices, `n=label` (the hovered one starred).
pub(super) fn describe(st: &State) -> String {
    let Some(w) = st.open else {
        return "no wheel open".into();
    };
    let labels: Vec<String> = match w.kind {
        Kind::Orders => Order::WHEEL.iter().map(|o| o.label().to_string()).collect(),
        Kind::Ammo => st.ammo.iter().map(|a| format!("{}{}", a.name, if a.equipped { " (equipped)" } else { "" })).collect(),
        Kind::Tame => st.tame.as_ref().map(|t| t.shown.iter().map(|c| format!("{}#{}", c.label.trim(), c.use_index)).collect()).unwrap_or_default(),
    };
    let list: Vec<String> =
        labels.iter().enumerate().map(|(i, l)| format!("{i}{}={l}", if w.hovered == Some(i) { "*" } else { "" })).collect();
    format!("{} wheel: {}", super::kind_name(w.kind), list.join(", "))
}

fn open(pc: *mut c_void, kind: Kind) -> Result<(), String> {
    with_state(|st| st.cancel("agent reopens"));
    match kind {
        Kind::Orders => {
            with_state(|st| st.open_wheel(Kind::Orders));
        }
        Kind::Ammo => {
            let scan = game::scan_ammo(pc).ok_or("no weapon with ammo in hand")?;
            let n = with_state(|st| {
                st.ammo = build_options(&scan.stacks, &scan.loaded);
                st.weapon_item = scan.weapon_item;
                if st.ammo.len() >= 2 {
                    st.open_wheel(Kind::Ammo);
                }
                st.ammo.len()
            })
            .unwrap_or(0);
            if n < 2 {
                return Err(format!("the weapon in hand has {n} ammo type(s) in the inventory; the ammo wheel needs 2"));
            }
        }
        Kind::Tame => {
            open_middle_wheel(pc);
            if with_state(|st| st.open.map(|w| w.kind)).flatten() != Some(Kind::Tame) {
                with_state(|st| st.cancel("agent: not a tame"));
                return Err("the crosshair is not on one of your tames with commands (look at it first)".into());
            }
        }
    }
    with_state(|st| {
        if let Some(w) = st.open.as_mut() {
            w.sticky = true;
        }
    });
    Ok(())
}

fn hover(n: usize) -> Result<(), String> {
    with_state(|st| {
        let w = st.open.ok_or("no wheel open")?;
        let ring = st.ring(w.kind);
        if n >= ring.count() {
            return Err(format!("slice {n} out of range (0..{})", ring.count()));
        }
        let (angle, _) = ring.slice(n);
        let r = (st.layout.r_inner + st.layout.r_outer) * 0.5;
        if let Some(w) = st.open.as_mut() {
            w.cursor = [r * angle.sin(), -r * angle.cos()];
        }
        st.update_hover();
        Ok(())
    })
    .unwrap_or(Err("wheel state busy".into()))
}

fn pick(pc: *mut c_void) -> Result<String, String> {
    let (pending, before) = with_state(|st| {
        let before = describe(st);
        st.confirm();
        (st.pending.take(), before)
    })
    .ok_or("wheel state busy")?;
    let p = pending.ok_or_else(|| format!("nothing picked ({before})"))?;
    let what = format!("{p:?}");
    run_pending(pc, p, &crate::map::settings::snapshot().ping, crate::livemods::speaks());
    Ok(format!("picked {what} from {before}"))
}

/// Weapon in hand, loaded ammo, clip, and the re-equip watcher.
fn status(pc: *mut c_void) -> String {
    let watching = with_state(|st| st.reequip.is_some()).unwrap_or(false);
    let Some(scan) = game::scan_ammo(pc) else {
        return format!("no weapon with ammo in hand (ammo switch in progress: {watching})");
    };
    let seen = game::weapon_seen(pc, scan.weapon_item);
    let opts = build_options(&scan.stacks, &scan.loaded);
    let in_bag: i32 = scan.stacks.iter().filter(|s| s.class == scan.loaded.class).map(|s| s.quantity.max(0)).sum();
    let types: Vec<String> = opts.iter().map(|o| format!("{} x{}{}", o.name, o.count, if o.equipped { " (equipped)" } else { "" })).collect();
    // Every stack the scan matched, with why, so a missing type is visible from one command.
    let stacks: Vec<String> = scan
        .stacks
        .iter()
        .map(|s| format!("{} x{} drops={} names_weapon={}", s.name.trim(), s.quantity, s.drops_onto_weapon, s.has_ammo_weapon))
        .collect();
    format!(
        "in hand: {} | loaded: {} (x{in_bag} in inventory) | clip {} | reloading {} | ammo types: [{}] | stacks: [{}] | ammo switch in progress: {watching}",
        game::item_name(scan.weapon_item),
        scan.loaded.name.trim(),
        seen.clip,
        seen.reloading,
        types.join(", "),
        stacks.join(", ")
    )
}

pub fn agent_action(pc: *mut c_void, arg: &str) -> Result<String, String> {
    with_state(|st| st.agent_driving = true);
    let out = run(pc, arg);
    with_state(|st| st.agent_driving = false);
    out
}

fn run(pc: *mut c_void, arg: &str) -> Result<String, String> {
    if !super::enabled() {
        return Err("the wheel opt is off or its game calls did not resolve".into());
    }
    let parts: Vec<&str> = arg.split(':').collect();
    match parts.as_slice() {
        ["close"] => {
            with_state(|st| st.cancel("agent close"));
            return Ok("closed".into());
        }
        ["pick"] => return pick(pc),
        ["status"] => return Ok(status(pc)),
        ["equip", name] => {
            let (item, label) = game::find_items(pc, name).into_iter().next().ok_or_else(|| format!("no inventory item named like {name:?}"))?;
            let ok = game::equip_item(pc, item);
            return Ok(format!("use {label} ({})", if ok { "sent" } else { "failed" }));
        }
        ["hover", n] => hover(n.parse().map_err(|_| format!("bad slice {n:?}"))?)?,
        [kind] => open(pc, kind_of(kind).ok_or_else(|| format!("unknown wheel {kind:?}"))?)?,
        [kind, n] => {
            let n: usize = n.parse().map_err(|_| format!("bad slice {n:?}"))?;
            open(pc, kind_of(kind).ok_or_else(|| format!("unknown wheel {kind:?}"))?)?;
            hover(n)?;
            return pick(pc);
        }
        _ => return Err("use wheel:<commands|ammo|tame>[:<slice>], wheel:hover:<n>, wheel:pick or wheel:close".into()),
    }
    Ok(with_state(|st| describe(st)).unwrap_or_default())
}
