//! A held Dino Book is a book: its weapon is stock's compass, so the GPS body, compass and map are
//! swapped for the tier's cooked book meshes (`tools/mod/spell-book/art/cook.ts`). The first-person
//! mesh carries the arm bones the survivor's arms follow, with the book under the right wrist, so
//! stock's compass animations move both. While the holder learns, stores or places a dino, the bone
//! hook poses that mesh through `dino_motion::spell_book`.

use super::world_fx::find_or_load_object;
use crate::game::field::{
    APrimalWeaponGPS_CompassMesh1P, APrimalWeaponGPS_CompassMesh3P, APrimalWeaponGPS_MapMesh3P, AShooterCharacter_CurrentWeapon,
    AShooterCharacter_Mesh1P, AShooterWeapon_AssociatedPrimalItem, AShooterWeapon_Mesh1P, AShooterWeapon_Mesh3P,
    USkinnedMeshComponent_SkeletalMesh,
};
use crate::ue::{player_character, sym};
use ark_contracts::spell_book::BOOK_ITEM_CLASSES;
use core::ffi::c_void;
use game_toolkit::call::GameFn;
use dino_motion::spell_book::BookAct;
use game_toolkit::ptr::GamePtr;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

const SYM_SET_SKELETAL_MESH: &str = "?SetSkeletalMesh@USkeletalMeshComponent@@UEAAXPEAVUSkeletalMesh@@@Z";
const SYM_SET_MATERIAL: &str = "?SetMaterial@UMeshComponent@@UEAAXHPEAVUMaterialInterface@@@Z";
const SYM_SET_HIDDEN_IN_GAME: &str = "?SetHiddenInGame@USceneComponent@@UEAAX_N0@Z";
const SYM_SET_MASTER_POSE: &str = "?SetMasterPoseComponent@USkinnedMeshComponent@@QEAAXPEAV1@@Z";

/// The cooked names per tier: first-person mesh, third-person mesh, material.
const ASSETS: [[&str; 3]; 3] = [
    ["SK_DinoBook_Metal", "SK_DinoBook_Metal_TP", "MIC_DinoBook_Metal"],
    ["SK_DinoBook_Fab", "SK_DinoBook_Fab_TP", "MIC_DinoBook_Fab"],
    ["SK_DinoBook_Tek", "SK_DinoBook_Tek_TP", "MIC_DinoBook_Tek"],
];

fn object_at(base: *mut c_void, offset: usize) -> Option<*mut c_void> {
    let at = GamePtr::<u8>::from_ptr(base.cast())?.read_at::<usize>(offset)?;
    GamePtr::<c_void>::new(at).map(|p| p.as_ptr().cast_mut())
}

fn load(name: &str) -> *mut c_void {
    find_or_load_object(core::ptr::null_mut(), &format!("/Game/Mods/OpenARKSpellBook/{name}.{name}"))
}

fn hide(component: Option<*mut c_void>) {
    type SetHidden = unsafe extern "system" fn(*mut c_void, bool, bool);
    if let (Some(c), Some(f)) = (component, sym(SYM_SET_HIDDEN_IN_GAME).and_then(GameFn::<SetHidden>::from_addr)) {
        unsafe { (f.as_fn())(c, true, true) };
    }
}

/// Puts the book on `component` once; true when it had to.
fn wear(component: *mut c_void, mesh: &str, material: &str, worn: &mut usize) -> bool {
    let current = object_at(component, USkinnedMeshComponent_SkeletalMesh).map_or(0, |p| p as usize);
    if *worn != 0 && current == *worn {
        return false;
    }
    type SetMesh = unsafe extern "system" fn(*mut c_void, *mut c_void);
    type SetMaterial = unsafe extern "system" fn(*mut c_void, i32, *mut c_void);
    let (Some(set_mesh), Some(set_material)) = (
        sym(SYM_SET_SKELETAL_MESH).and_then(GameFn::<SetMesh>::from_addr),
        sym(SYM_SET_MATERIAL).and_then(GameFn::<SetMaterial>::from_addr),
    ) else {
        return false;
    };
    let (book, skin) = (load(mesh), load(material));
    if book.is_null() || skin.is_null() {
        crate::log(&format!("spellbook: {mesh} or {material} did not load"));
        return false;
    }
    unsafe {
        (set_mesh.as_fn())(component, book);
        (set_material.as_fn())(component, 0, skin);
    }
    *worn = book as usize;
    true
}

/// The first-person book mesh component, for the bone hook's one-load test.
static FIRST_PERSON: AtomicUsize = AtomicUsize::new(0);
static ACT: Mutex<Option<Act>> = Mutex::new(None);

/// Which of the holder's acts is running.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActKind {
    Learn,
    Finish,
    Store,
    Place,
}

#[derive(Clone, Copy)]
struct Act {
    kind: ActKind,
    started: Instant,
    seconds: f32,
    progress: f32,
}

fn act_now() -> std::sync::MutexGuard<'static, Option<Act>> {
    ACT.lock().unwrap_or_else(|e| e.into_inner())
}

/// Starts the holder's own act, timed by the server's cast; `None` puts the book back.
pub fn perform(act: Option<(ActKind, u32)>) {
    *act_now() = act.map(|(kind, duration_ms)| {
        let cast = duration_ms as f32 * 0.001;
        let seconds = match kind {
            // Learning lasts as long as the server says; the other gestures need time to read.
            ActKind::Learn => cast,
            ActKind::Finish => 0.9,
            ActKind::Store => cast.clamp(1.1, 1.6),
            ActKind::Place => cast.clamp(1.5, 2.2),
        };
        Act { kind, started: Instant::now(), seconds: seconds.max(0.1), progress: 0.0 }
    });
}

/// The server's discovery clock.
pub fn learned(progress: f32) {
    if let Some(act) = act_now().as_mut() {
        act.progress = progress;
    }
}

/// What the bone hook should pose `component` as, if it is the held book in the middle of an act.
pub fn act_for(component: *mut c_void) -> Option<BookAct> {
    if component.addr() != FIRST_PERSON.load(Ordering::Relaxed) {
        return None;
    }
    let mut slot = act_now();
    let act = (*slot)?;
    let elapsed_s = act.started.elapsed().as_secs_f32();
    let t = elapsed_s / act.seconds;
    // A learn whose end never arrived closes a while after its clock ran out.
    if t >= if act.kind == ActKind::Learn { 4.0 } else { 1.0 } {
        *slot = None;
        return None;
    }
    Some(match act.kind {
        ActKind::Learn => BookAct::Learn { progress: act.progress, elapsed_s },
        ActKind::Finish => BookAct::Finish { t },
        ActKind::Store => BookAct::Store { t },
        ActKind::Place => BookAct::Place { t },
    })
}

/// The book meshes now on the held weapon, so a weapon already wearing them is left alone.
#[derive(Default)]
pub struct Worn {
    weapon: usize,
    first: usize,
    third: usize,
}

/// Runs every HUD frame on the game thread while a book is in hand.
pub fn apply(pc: *mut c_void, worn: &mut Worn) {
    let Some(ch) = player_character(pc).map(|c| c.ptr().cast::<c_void>()) else { return };
    let Some(weapon) = object_at(ch, AShooterCharacter_CurrentWeapon) else { return };
    let Some(item) = object_at(weapon, AShooterWeapon_AssociatedPrimalItem) else { return };
    let class = crate::agent::ui::class_name(item as usize);
    let Some(tier) = BOOK_ITEM_CLASSES.iter().position(|&c| c == class) else { return };
    if worn.weapon != weapon as usize {
        *worn = Worn { weapon: weapon as usize, ..Worn::default() };
    }
    let [first, third, material] = ASSETS[tier];
    let mesh = object_at(weapon, AShooterWeapon_Mesh1P);
    FIRST_PERSON.store(mesh.map_or(0, |m| m.addr()), Ordering::Relaxed);
    if let Some(mesh) = mesh
        && wear(mesh, first, material, &mut worn.first)
    {
        // The arms copy bones by the index they had on the old mesh, so they are told to look again.
        type SetMaster = unsafe extern "system" fn(*mut c_void, *mut c_void);
        if let (Some(arms), Some(f)) = (object_at(ch, AShooterCharacter_Mesh1P), sym(SYM_SET_MASTER_POSE).and_then(GameFn::<SetMaster>::from_addr)) {
            unsafe { (f.as_fn())(arms, mesh) };
        }
    }
    if let Some(mesh) = object_at(weapon, AShooterWeapon_Mesh3P) {
        wear(mesh, third, material, &mut worn.third);
    }
    // Stock's GPS logic shows these again as it pleases, so they are hidden every frame.
    for offset in [APrimalWeaponGPS_CompassMesh1P, APrimalWeaponGPS_CompassMesh3P, APrimalWeaponGPS_MapMesh3P] {
        hide(object_at(weapon, offset));
    }
}
