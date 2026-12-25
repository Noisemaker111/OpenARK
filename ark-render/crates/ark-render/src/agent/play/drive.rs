//! What a test needs to play like a player: a real key press (`key:`), dragging an item onto
//! the hotbar (`hotbar-assign:`), aiming at a dino or container (`look-at:`), what ARK says is
//! aimed at (`target`), and everything on screen and in both inventories at once (`tree`).
//! Nothing here edits inventories or the world: keys go through
//! `APlayerController::InputKey`, the hotbar through the client's own
//! `UPrimalInventoryComponent::ServerAddItemToSlot` RPC.
use super::transfer::{ItemSelector, ItemSnapshot, item_matches, read_inventory_items, read_inventory_items_where, remote_container_meta};
use super::*;
use serde_json::{Value, json};

/// `APlayerController::InputKey(FKey, EInputEvent, float, bool)`; the 24-byte `FKey` goes by
/// pointer and the callee destroys it (its `KeyDetails` starts null).
type InputKeyFn = unsafe extern "system" fn(*mut c_void, *mut [u64; 3], u8, f32, bool) -> bool;
/// `FName::FName(const wchar_t*, int32 Number, EFindName)`.
type FNameNewFn = unsafe extern "system" fn(*mut u64, *const u16, i32, i32) -> *mut u64;
type AddToSlotFn = unsafe extern "system" fn(*mut c_void, u64, i32);
type ViewPointFn = unsafe extern "system" fn(*const c_void, *mut [f32; 3], *mut [f32; 3]);
type GetWorldFn = unsafe extern "system" fn(*const c_void) -> *mut c_void;
type StaticClassFn = unsafe extern "system" fn() -> *mut c_void;
type AllActorsFn = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut crate::ue::TArray<*mut c_void>);

const SYM_INPUT_KEY: &str = "?InputKey@APlayerController@@UEAA_NUFKey@@W4EInputEvent@@M_N@Z";
const SYM_FNAME_NEW: &str = "??0FName@@QEAA@PEB_WHW4EFindName@@@Z";
const SYM_ADD_TO_SLOT: &str = "?ServerAddItemToSlot@UPrimalInventoryComponent@@QEAAXUFItemNetID@@H@Z";
const SYM_VIEW_POINT: &str = "?GetPlayerViewPoint@AShooterPlayerController@@UEBAXAEAVFVector@@AEAVFRotator@@@Z";
const SYM_ACTOR_WORLD: &str = "?GetWorld@AActor@@UEBAPEAVUWorld@@XZ";
const SYM_DINO_CLASS: &str = "?StaticClass@APrimalDinoCharacter@@SAPEAVUClass@@XZ";
const SYM_STRUCTURE_CLASS: &str = "?StaticClass@APrimalStructure@@SAPEAVUClass@@XZ";
const SYM_ALL_ACTORS: &str = "?GetAllActorsOfClass@UGameplayStatics@@SAXPEAVUObject@@V?$TSubclassOf@VAActor@@@@AEAV?$TArray@PEAVAActor@@V?$TSizedDefaultAllocator@$0CA@@@@@@Z";

/// How far `tree` lists dinos and containers (cm).
const NEARBY_CM: f32 = 20000.0;
const NEARBY_MAX: usize = 12;

fn game_fn<F: Copy>(name: &str) -> Option<F> {
    crate::ue::sym(name).and_then(GameFn::<F>::from_addr).map(GameFn::as_fn)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Press {
    Tap,
    Down,
    Up,
}

/// `key:<FKey name>[:press|release]` (`F`, `I`, `E`, `One`, `SpaceBar`, `LeftMouseButton`, ...).
pub(super) fn parse_key(rest: &str) -> Result<(String, Press), String> {
    let (name, press) = match rest.split_once(':') {
        None => (rest, Press::Tap),
        Some((n, p)) if p.eq_ignore_ascii_case("press") => (n, Press::Down),
        Some((n, p)) if p.eq_ignore_ascii_case("release") => (n, Press::Up),
        Some((_, p)) => return Err(format!("key: unknown event {p:?} (press or release; none taps)")),
    };
    let name = name.trim();
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Err(format!("key: {name:?} is not a UE key name (F, I, E, One, SpaceBar, LeftMouseButton, ...)"));
    }
    Ok((name.to_string(), press))
}

/// `hotbar-assign:id=<a>:<b>|item=<name>,slot=<0-9>`; slot 0 is the `1` key.
pub(super) fn parse_assign(rest: &str) -> Result<(ItemSelector, i32), String> {
    let (mut selector, mut slot) = (None, None);
    for part in rest.split(',').map(str::trim) {
        let Some((k, v)) = part.split_once('=') else {
            return Err(format!("hotbar-assign: expected key=value, got {part:?}"));
        };
        match k.trim() {
            "id" => {
                let ids = v.split_once(':').and_then(|(a, b)| Some((a.trim().parse().ok()?, b.trim().parse().ok()?)));
                let Some((a, b)) = ids else { return Err(format!("hotbar-assign: id must be <id1>:<id2>, got {v:?}")) };
                selector = Some(ItemSelector::Id(a, b));
            }
            "item" => selector = Some(ItemSelector::Name(v.trim().to_string())),
            "slot" => {
                slot = Some(v.trim().parse::<i32>().ok().filter(|n| (0..=9).contains(n)).ok_or_else(|| format!("hotbar-assign: slot must be 0..9, got {v:?}"))?);
            }
            other => return Err(format!("hotbar-assign: unknown parameter {other:?} (id, item, slot)")),
        }
    }
    match (selector, slot) {
        (Some(s), Some(n)) => Ok((s, n)),
        _ => Err("hotbar-assign needs id=<id1>:<id2> or item=<name>, and slot=<0-9>".into()),
    }
}

/// `use:item=<name>` or `use:id=<a>:<b>`.
pub(super) fn parse_use(rest: &str) -> Result<ItemSelector, String> {
    let selector = rest.split_once('=').and_then(|(k, v)| match k.trim() {
        "item" if !v.trim().is_empty() => Some(ItemSelector::Name(v.trim().to_string())),
        "id" => v.split_once(':').and_then(|(a, b)| Some(ItemSelector::Id(a.trim().parse().ok()?, b.trim().parse().ok()?))),
        _ => None,
    });
    selector.ok_or_else(|| "use needs item=<name> or id=<id1>:<id2>".into())
}

/// ARK's own use of an item (`ServerRequestInventoryUseItem`): in the open container when it holds a match, else in yours.
pub(super) fn use_item(f: &Fns, pc: *mut c_void, selector: &ItemSelector) -> AgentResponse {
    let own = match own_inventory_of(pc) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let Some(call) = f.use_item else {
        return AgentResponse::err("ServerRequestInventoryUseItem not in this build's symbols");
    };
    for inv in remote_container_meta(f, pc).map(|(inv, _)| inv).into_iter().chain([own]) {
        let items = match read_inventory_items(f, inv) {
            Ok(v) => v,
            Err(e) => return AgentResponse::err(format!("inventory unreadable: {e}")),
        };
        if let Some(item) = items.iter().find(|it| !it.is_engram && item_matches(it, selector)) {
            unsafe { call(pc, inv, item.packed_id()) };
            let mut r = AgentResponse::ok();
            r.text = Some(format!("used {} id={} in {}", item.display_name, item.id_str(), if inv == own { "your inventory" } else { "the open container" }));
            return r;
        }
    }
    AgentResponse::err("use: no such item here (`action tree` lists ids)")
}

/// (yaw, pitch) in degrees looking from `eye` at `at` (UE: yaw around +Z from +X, pitch up).
pub(super) fn aim_angles(eye: [f32; 3], at: [f32; 3]) -> (f32, f32) {
    let (dx, dy, dz) = (at[0] - eye[0], at[1] - eye[1], at[2] - eye[2]);
    (dy.atan2(dx).to_degrees(), dz.atan2(dx.hypot(dy)).to_degrees())
}

pub(super) fn key(pc: *mut c_void, name: &str, press: Press) -> AgentResponse {
    let (Some(input), Some(new_name)) = (game_fn::<InputKeyFn>(SYM_INPUT_KEY), game_fn::<FNameNewFn>(SYM_FNAME_NEW)) else {
        return AgentResponse::err("InputKey or FName not in this build's symbols");
    };
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    let mut fname = 0u64;
    // FNAME_Find: a name the game never registered stays None instead of being added.
    unsafe { new_name(&mut fname, wide.as_ptr(), 0, 0) };
    if fname == 0 {
        return AgentResponse::err(format!("no key named {name:?} (UE names: F, I, E, One, SpaceBar, LeftMouseButton, ...)"));
    }
    // IE_Pressed = 0, IE_Released = 1.
    let events: &[u8] = match press {
        Press::Tap => &[0, 1],
        Press::Down => &[0],
        Press::Up => &[1],
    };
    for &event in events {
        let mut fkey = [fname, 0, 0];
        unsafe { input(pc, &mut fkey, event, 1.0, false) };
    }
    let mut r = AgentResponse::ok();
    r.text = Some(format!("key {name} {press:?} sent to the player's input; bound actions run this tick"));
    r
}

fn own_inventory_of(pc: *mut c_void) -> Result<*mut c_void, AgentResponse> {
    let Some(survivor) = crate::ue::player_character(pc) else { return Err(no_pawn()) };
    let inv: *mut c_void = read_or(survivor.ptr().cast_const(), AShooterCharacter_MyInventoryComponent);
    if valid(inv.cast_const()) { Ok(inv) } else { Err(AgentResponse::err("survivor inventory component not ready yet; try again in the world")) }
}

/// What the survivor has on: the client keeps worn items apart from the bag.
fn worn_classes(inv: *mut c_void) -> Vec<String> {
    let arr = arr_at(inv.cast_const(), UPrimalInventoryComponent_EquippedItems);
    let count = sane_count(arr.num).filter(|_| !arr.data.is_null()).unwrap_or(0);
    (0..count as usize)
        .filter_map(|i| {
            let item = unsafe { *arr.data.add(i) };
            valid(item.cast_const()).then(|| crate::agent::ui::class_name(item.addr()))
        })
        .collect()
}

/// Item pointers by `FItemNetID`, for the fields `ItemSnapshot` does not carry.
fn slot_indices(inv: *mut c_void) -> std::collections::HashMap<u64, i32> {
    let arr = arr_at(inv.cast_const(), UPrimalInventoryComponent_InventoryItems);
    let count = sane_count(arr.num).filter(|_| !arr.data.is_null()).unwrap_or(0);
    (0..count as usize)
        .filter_map(|i| {
            let item = unsafe { *arr.data.add(i) };
            if !valid(item.cast_const()) {
                return None;
            }
            let id: u64 = read_or(item.cast_const(), UPrimalItem_ItemID);
            let slot: i32 = at(item.cast_const(), UPrimalItem_SlotIndex)?;
            Some((id, slot))
        })
        .collect()
}

/// The hotbar slot (`0..=9`) `item_id` sits in, if any.
pub(super) fn hotbar_slot(inv: *mut c_void, item_id: u64) -> Option<usize> {
    slot_indices(inv).get(&item_id).and_then(|s| usize::try_from(*s).ok()).filter(|s| *s < 10)
}

pub(super) fn assign(f: &Fns, pc: *mut c_void, selector: &ItemSelector, slot: i32) -> AgentResponse {
    let inv = match own_inventory_of(pc) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let items = match read_inventory_items(f, inv) {
        Ok(v) => v,
        Err(e) => return AgentResponse::err(format!("own inventory unreadable: {e}")),
    };
    let matched: Vec<&ItemSnapshot> = items.iter().filter(|it| !it.is_engram && item_matches(it, selector)).collect();
    let item = match matched.as_slice() {
        [one] => *one,
        [] => return AgentResponse::err("hotbar-assign: no such item in your inventory (`action tree` lists ids)"),
        many => {
            let ids = many.iter().map(|it| it.id_str()).collect::<Vec<_>>().join(", ");
            return AgentResponse::err(format!("hotbar-assign: {} stacks match; use id= ({ids})", many.len()));
        }
    };
    let Some(add) = game_fn::<AddToSlotFn>(SYM_ADD_TO_SLOT) else {
        return AgentResponse::err("ServerAddItemToSlot not in this build's symbols");
    };
    unsafe { add(inv, item.packed_id(), slot) };
    let mut r = AgentResponse::ok();
    r.text = Some(format!(
        "hotbar-assign sent via ServerAddItemToSlot: {} id={} -> slot {slot}; the server confirms in `action tree` (hotbar), then hotbar:{slot} uses it",
        item.display_name,
        item.id_str()
    ));
    r
}

/// What ARK's own use target is: the actor E and F act on, with its use menu.
fn aim(pc: *mut c_void) -> Option<Value> {
    let actor = crate::wheel::game::aimed_use_actor(pc)?;
    let entries: Vec<Value> = crate::wheel::game::tame_commands(pc, actor)
        .into_iter()
        .map(|c| json!({ "label": c.label, "use_index": c.use_index, "hidden": c.hidden, "disabled": c.disabled }))
        .collect();
    let mut v = actor_row(actor, player_eye(pc).map(|(eye, _)| eye));
    v["use_menu"] = Value::Array(entries);
    // The foliage actor sits at the level origin, so its "distance" is the distance to the origin, not to what is hit.
    if v["class"] == "InstancedFoliageActor" {
        if let Some(o) = v.as_object_mut() {
            o.remove("distance_cm");
        }
    }
    Some(v)
}

fn player_eye(pc: *mut c_void) -> Option<([f32; 3], [f32; 3])> {
    let view = game_fn::<ViewPointFn>(SYM_VIEW_POINT)?;
    let (mut at, mut rot) = ([0.0; 3], [0.0; 3]);
    unsafe { view(pc, &mut at, &mut rot) };
    Some((at, rot))
}

fn actor_row(actor: usize, from: Option<[f32; 3]>) -> Value {
    let ptr = std::ptr::without_provenance::<c_void>(actor);
    let at = crate::ue::actor_location(ptr);
    let distance = from.zip(at).map(|(a, b)| ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt().round());
    json!({ "class": crate::agent::ui::class_name(actor), "distance_cm": distance })
}

/// An actor's position (cm) and heading (degrees) from its root component's transform.
fn place_of(actor: usize) -> (Option<[f32; 3]>, Option<f32>) {
    let ptr = std::ptr::without_provenance::<c_void>(actor);
    let root: *const c_void = read_or(ptr, AActor_RootComponent);
    let yaw = at::<[f32; 4]>(root, USceneComponent_ComponentToWorld)
        .map(|[x, y, z, w]| (2.0 * (w * z + x * y)).atan2(1.0 - 2.0 * (y * y + z * z)).to_degrees().round());
    (crate::ue::actor_location(ptr).map(|p| p.map(f32::round)), yaw)
}

/// Every dino and structure in the world, nearest first.
fn actors_near(pc: *mut c_void, eye: [f32; 3]) -> Vec<(f32, usize, bool)> {
    let p = pawn(pc);
    let (Some(world_of), Some(all)) = (game_fn::<GetWorldFn>(SYM_ACTOR_WORLD), game_fn::<AllActorsFn>(SYM_ALL_ACTORS)) else {
        return Vec::new();
    };
    if !valid(p.cast_const()) {
        return Vec::new();
    }
    let world = unsafe { world_of(p) };
    let free = fns().and_then(|f| f.free);
    let mut out = Vec::new();
    for (sym, is_dino) in [(SYM_DINO_CLASS, true), (SYM_STRUCTURE_CLASS, false)] {
        let Some(class) = game_fn::<StaticClassFn>(sym).map(|get| unsafe { get() }) else { continue };
        let mut arr = crate::ue::TArray::<*mut c_void>::empty();
        unsafe { all(world, class, &mut arr) };
        for i in 0..usize::try_from(arr.num).unwrap_or(0).min(100_000) {
            let actor = unsafe { *arr.data.add(i) };
            if let Some(a) = crate::ue::actor_location(actor) {
                let d = ((a[0] - eye[0]).powi(2) + (a[1] - eye[1]).powi(2) + (a[2] - eye[2]).powi(2)).sqrt();
                out.push((d, actor.addr(), is_dino));
            }
        }
        if let (Some(free), false) = (free, arr.data.is_null()) {
            unsafe { free(arr.data.cast()) };
        }
    }
    out.sort_by(|a, b| a.0.total_cmp(&b.0));
    out
}

/// The middle of what is drawn (`FBoxSphereBounds::Origin` of a dino's mesh): a knocked-out
/// body ragdolls to the ground while the actor's position stays where it stood.
fn aim_point(actor: usize, is_dino: bool) -> Option<[f32; 3]> {
    let ptr = std::ptr::without_provenance::<c_void>(actor);
    let part: *const c_void = if is_dino { read_or(ptr, ACharacter_Mesh) } else { read_or(ptr, AActor_RootComponent) };
    at::<[f32; 3]>(part, USceneComponent_Bounds).filter(|p| p.iter().all(|v| v.is_finite()) && *p != [0.0; 3]).or_else(|| crate::ue::actor_location(ptr))
}

/// A creature's level as the player sees it.
fn level_of(status: *mut c_void) -> i32 {
    let base: i32 = read_or(status.cast_const(), UPrimalCharacterStatusComponent_BaseCharacterLevel);
    let extra: u16 = read_or(status.cast_const(), UPrimalCharacterStatusComponent_ExtraCharacterLevel);
    base + i32::from(extra)
}

/// `look-at:<class substring>[:<level>]`: turn to the nearest matching dino or structure.
pub(super) fn look_at(pc: *mut c_void, query: &str) -> AgentResponse {
    let Some((eye, _)) = player_eye(pc) else { return AgentResponse::err("GetPlayerViewPoint not in this build's symbols") };
    let q = query.trim().to_ascii_lowercase();
    let (q, level) = match q.rsplit_once(':').and_then(|(c, n)| Some((c, n.parse::<i32>().ok()?))) {
        Some((class, n)) => (class, Some(n)),
        None => (q.as_str(), None),
    };
    let near = actors_near(pc, eye);
    let of_level = |actor: usize, is_dino: bool| {
        level.is_none_or(|n| {
            let status = status_of(std::ptr::without_provenance_mut(actor));
            is_dino && valid(status.cast_const()) && level_of(status) == n
        })
    };
    let Some((d, actor, is_dino)) = near.iter().find(|(_, a, dino)| crate::agent::ui::class_name(*a).to_ascii_lowercase().contains(q) && of_level(*a, *dino)) else {
        let mut seen: Vec<String> = near.iter().take(NEARBY_MAX).map(|(_, a, _)| crate::agent::ui::class_name(*a)).collect();
        seen.dedup();
        return AgentResponse::err(format!("no dino or structure matching {query:?}; nearest: {}", seen.join(", ")));
    };
    let Some(at) = aim_point(*actor, *is_dino) else {
        return AgentResponse::err("the actor has no position");
    };
    let (yaw, pitch) = aim_angles(eye, at);
    look_absolute(pc, yaw, pitch);
    let mut r = AgentResponse::ok();
    r.text = Some(format!(
        "looking at {} {:.0} cm away (yaw {yaw:.1}, pitch {pitch:.1}); the camera follows next tick",
        crate::agent::ui::class_name(*actor),
        d
    ));
    r
}

/// `target`: what is under the crosshair and why F would or would not open it.
pub(super) fn target(pc: *mut c_void) -> AgentResponse {
    let mut r = AgentResponse::ok();
    r.text = Some(aim(pc).map_or_else(|| "null".into(), |v| v.to_string()));
    r
}

/// `menu:<label>`: pick one entry of the aimed target's use menu, sent the way ARK's radial sends
/// it. `menu:[Behavior]::Enable Wandering` opens each submenu on the way in the same frame (ARK
/// drops the category again when no radial is up), then restores the category. (`>` and `|` would
/// be eaten by a shell between here and the rig.)
pub(super) fn menu(pc: *mut c_void, path: &str) -> AgentResponse {
    let Some(actor) = crate::wheel::game::aimed_use_actor(pc) else { return AgentResponse::err(aim_text(pc)) };
    let saved = crate::wheel::game::wheel_category(pc);
    let picked: Result<Vec<String>, String> = path.split("::").map(|label| pick(pc, actor, label)).collect();
    if path.contains("::") {
        crate::wheel::game::set_wheel_category(pc, saved);
    }
    match picked {
        Ok(picked) => {
            let mut r = AgentResponse::ok();
            r.text = Some(format!("picked {}", picked.join(", then ")));
            r
        }
        Err(e) => AgentResponse::err(e),
    }
}

/// The category `APrimalDinoCharacter::ClientMultiUse` opens for a submenu entry (0x15aea is
/// back; then behavior, ordering groups, options, harvest and their own submenus).
/// `APrimalStructureTurret::ClientMultiUse` opens range, targeting, warning and copy settings.
fn submenu_category(use_index: i32, turret: bool) -> Option<i32> {
    if turret {
        return [(0x15aea, 0), (0x15aec, 0x66), (0x15aed, 0x67), (0x15aee, 0x65), (0x15aef, 0x71)].into_iter().find_map(|(i, c)| (i == use_index).then_some(c));
    }
    const OPENS: [i32; 16] = [0, 101, 100, 102, 103, 104, 105, 106, 107, 108, 109, 110, 1111, 112, 112, 113];
    usize::try_from(use_index - 0x15aea).ok().and_then(|i| OPENS.get(i).copied())
}

/// Picks one entry of the menu as it stands: an exact label wins, otherwise the one entry
/// containing the text.
fn pick(pc: *mut c_void, actor: usize, label: &str) -> Result<String, String> {
    let commands: Vec<_> = crate::wheel::game::tame_commands(pc, actor).into_iter().filter(|c| !c.hidden && !c.disabled).collect();
    let want = label.trim().to_ascii_lowercase();
    let mut found: Vec<_> = commands.iter().filter(|c| c.label.to_ascii_lowercase() == want).collect();
    if found.is_empty() {
        found = commands.iter().filter(|c| c.label.to_ascii_lowercase().contains(&want)).collect();
    }
    let [one] = found.as_slice() else {
        let labels: Vec<&str> = commands.iter().map(|c| c.label.as_str()).collect();
        return Err(format!("menu: {} entries match {label:?}; offered: [{}]", found.len(), labels.join(" | ")));
    };
    if !crate::wheel::game::run_command(pc, actor, one) {
        return Err("menu: ServerMultiUse is not in this build's symbols".into());
    }
    // A submenu opener: stock `ClientMultiUse` switches the category only while the radial
    // widget holds a target, so with no radial up set it here.
    let turret = actor_row(actor, None)["class"].as_str().is_some_and(|c| c.contains("Turret"));
    if let Some(category) = submenu_category(one.use_index, turret) {
        crate::wheel::game::set_wheel_category(pc, category);
    }
    Ok(format!("{:?} (use index {})", one.label, one.use_index))
}

/// The one-line reason shown when the access-inventory key finds nothing to open.
pub(super) fn aim_text(pc: *mut c_void) -> String {
    match aim(pc) {
        None => "nothing is under the crosshair (turn with look-at:<class>, or move closer)".into(),
        Some(v) => {
            let labels: Vec<&str> = v["use_menu"].as_array().map(|a| a.iter().filter_map(|e| e["label"].as_str()).collect()).unwrap_or_default();
            let away = v["distance_cm"].as_f64().map_or_else(|| " (a bush, rock or tree in the way)".to_string(), |d| format!(" {d} cm away"));
            format!("aimed at {}{away}, whose use menu is [{}]", v["class"].as_str().unwrap_or("?"), labels.join(", "))
        }
    }
}

fn item_rows(items: &[ItemSnapshot], slots: &std::collections::HashMap<u64, i32>) -> Vec<Value> {
    items
        .iter()
        .filter(|it| !it.is_engram)
        .map(|it| {
            let slot = slots.get(&it.packed_id()).copied().filter(|s| (0..10).contains(s));
            json!({ "id": it.id_str(), "name": it.display_name, "class": it.class_name, "qty": it.quantity, "slot": slot, "equipped": it.is_equipped, "blueprint": it.is_blueprint })
        })
        .collect()
}

/// `tree`: screen, own and open remote inventory, hotbar, aim and nearby actors, as JSON.
pub(super) fn tree(f: &Fns, pc: *mut c_void) -> AgentResponse {
    let started = std::time::Instant::now();
    let (map, mode, loading, has_pawn, has_controller) = crate::bench::agent_hooks::agent_view();
    let phase = crate::agent::phase_of(&map, mode, loading, has_pawn, has_controller);
    let ui = crate::agent::ui::snapshot(phase, pc.addr());

    let mut own = Value::Null;
    let mut hotbar = vec![Value::Null; 10];
    if let Ok(inv) = own_inventory_of(pc) {
        let learned = learned_blueprints(pc);
        if let Ok(items) = read_inventory_items_where(f, inv, |class, engram| !engram || learned.contains(&class)) {
            let slots = slot_indices(inv);
            let rows = item_rows(&items, &slots);
            for row in &rows {
                if let Some(s) = row["slot"].as_u64() {
                    hotbar[s as usize] = row["name"].clone();
                }
            }
            let engrams: Vec<&str> = items.iter().filter(|it| it.is_engram).map(|it| it.display_name.as_str()).collect();
            own = json!({ "items": rows, "worn": worn_classes(inv), "engrams": engrams });
        }
    }
    let remote = remote_container_meta(f, pc).and_then(|(inv, meta)| {
        let items = read_inventory_items(f, inv).ok()?;
        Some(json!({ "actor": meta.actor_name, "class": meta.actor_class, "items": item_rows(&items, &slot_indices(inv)) }))
    });
    let nearby: Vec<Value> = player_eye(pc).map_or_else(Vec::new, |(eye, _)| {
        actors_near(pc, eye)
            .into_iter()
            .take_while(|(d, _, _)| *d <= NEARBY_CM)
            .take(NEARBY_MAX)
            .map(|(_, actor, is_dino)| {
                let mut row = actor_row(actor, Some(eye));
                if is_dino {
                    let status = status_of(std::ptr::without_provenance_mut(actor));
                    if valid(status.cast_const()) {
                        let now = pick_current(
                            &read12(status.cast_const(), UPrimalCharacterStatusComponent_ReplicatedCurrentStatusValues),
                            &read12(status.cast_const(), UPrimalCharacterStatusComponent_CurrentStatusValues),
                        );
                        row["health"] = json!(now[0]);
                        row["torpidity"] = json!(now[2]);
                        row["level"] = json!(level_of(status));
                        row["max_health"] = json!(read12(status.cast_const(), UPrimalCharacterStatusComponent_MaxStatusValues)[0]);
                    }
                } else {
                    // Where the client drew the piece, so a snapped one can be checked against its parent.
                    let (at, yaw) = place_of(actor);
                    row["at"] = json!(at);
                    row["yaw"] = json!(yaw);
                }
                row
            })
            .collect()
    });
    let mut v = json!({
        "screen": ui.screen,
        "top": ui.top,
        "buttons": ui.buttons,
        "fields": ui.fields,
        "inventory": own,
        "remote": remote,
        "hotbar": hotbar,
        "aim": aim(pc),
        "nearby": nearby,
    });
    v["handled_us"] = json!(started.elapsed().as_micros() as u64);
    let mut r = AgentResponse::ok();
    r.text = Some(v.to_string());
    r
}
