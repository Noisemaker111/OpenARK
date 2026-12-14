// Agent actions that use the player's own items or console: eat, drink, suicide.
use super::*;

const FOOD_HINTS: &[&str] = &["berry", "meat", "fish", "vegetable", "fruit", "mushroom", "jerky", "egg", "cooked", "ration"];
const DRINK_HINTS: &[&str] = &["waterskin", "canteen", "waterjar", "waterbottle", "water_bottle"];

pub(super) fn use_consumable(f: &Fns, pc: *mut c_void, p: *mut c_void, food: bool) -> AgentResponse {
    let what = if food { "food" } else { "drink" };
    if !valid(p.cast_const()) {
        return no_pawn();
    }
    let Some(call) = f.use_item else {
        return AgentResponse::err("ServerRequestInventoryUseItem not in this build's symbols");
    };
    let inv: *mut c_void = read_or(p.cast_const(), APrimalCharacter_MyInventoryComponent);
    if !valid(inv.cast_const()) {
        return AgentResponse::err("inventory component not ready yet; try again in the world");
    }
    let items = arr_at(inv.cast_const(), UPrimalInventoryComponent_InventoryItems);
    if items.data.is_null() || items.num <= 0 {
        return AgentResponse::err(format!("no {what} item in inventory"));
    }
    let hints = if food { FOOD_HINTS } else { DRINK_HINTS };
    for i in 0..(items.num as usize).min(10_000) {
        let item = unsafe { *items.data.add(i) };
        if !valid(item.cast_const()) {
            continue;
        }
        let obj_name = fname_text(f, item.cast_const()).to_ascii_lowercase();
        if hints.iter().any(|h| obj_name.contains(h)) {
            let id: u64 = read_or(item.cast_const(), UPrimalItem_ItemID);
            unsafe { call(pc, inv, id) };
            let mut r = AgentResponse::ok();
            r.text = Some(format!("using {what} item {obj_name}"));
            return r;
        }
    }
    AgentResponse::err(format!("no {what} item in inventory"))
}

pub(super) fn suicide(f: &Fns, pc: *mut c_void) -> AgentResponse {
    let wide: Vec<u16> = "suicide\0".encode_utf16().collect();
    let arg = FString::borrowed(&wide);
    let mut ret = FString::empty();
    let Some(cmd) = (unsafe { vcall::<ConsoleCommand>(pc, slot::APlayerController_ConsoleCommand) }) else {
        return AgentResponse::err("ConsoleCommand vtable slot unavailable on this controller");
    };
    unsafe { cmd(pc, &mut ret, &arg, true) };
    if !ret.data.is_null() {
        if let Some(free) = f.free {
            unsafe { free(ret.data.cast()) };
        }
    }
    let mut r = AgentResponse::ok();
    r.text = Some("suicide console command sent".into());
    r
}
