//! A held Dino Book is a book: its weapon is stock's compass, so the GPS body, compass and map are
//! swapped for the tier's cooked book meshes (`tools/mod/spell-book/art/cook.ts`). The first-person
//! mesh carries the arm bones the survivor's arms follow, with the book under the right wrist, so
//! stock's compass animations move both. While it is in the holder's hands the bone hook poses that
//! mesh through `dino_motion::spell_book`: woken and held open to be read, turning a page, or
//! learning, storing and placing a dino.

use super::world_fx::find_or_load_object;
use crate::game::field::{
    USceneComponent_ComponentToWorld,
    APrimalWeaponGPS_CompassMesh1P, APrimalWeaponGPS_CompassMesh3P, APrimalWeaponGPS_MapMesh3P, AShooterCharacter_CurrentWeapon,
    AShooterCharacter_LinkedPlayerDataID, AShooterCharacter_Mesh1P, AShooterWeapon_AssociatedPrimalItem, AShooterWeapon_Mesh1P, AShooterWeapon_Mesh3P,
    USkinnedMeshComponent_SkeletalMesh,
};
use crate::ue::{TArray, player_character, sym};
use ark_contracts::spell_book::BOOK_ITEM_CLASSES;
use core::ffi::c_void;
use game_toolkit::call::GameFn;
use dino_motion::math::{Quat, Vec3};
use dino_motion::spell_book::BookAct;
use game_toolkit::ptr::GamePtr;
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// How long a page takes to turn.
const TURN_S: f32 = 0.45;
const SYM_CHARACTER_CLASS: &str = "?StaticClass@AShooterCharacter@@SAPEAVUClass@@XZ";
const SYM_ALL_ACTORS: &str =
    "?GetAllActorsOfClass@UGameplayStatics@@SAXPEAVUObject@@V?$TSubclassOf@VAActor@@@@AEAV?$TArray@PEAVAActor@@V?$TSizedDefaultAllocator@$0CA@@@@@@Z";
const SYM_FREE: &str = "?Free@FMemory@@SAXPEAX@Z";
/// How often other survivors' hands are looked at while one of them holds a book.
const OTHERS_EVERY: Duration = Duration::from_millis(250);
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

/// When the holder took the book in hand, and last turned a page.
#[derive(Clone, Copy)]
struct Hand {
    since: Instant,
    turned: Option<Instant>,
}

static HAND: Mutex<Option<Hand>> = Mutex::new(None);

fn hand_now() -> std::sync::MutexGuard<'static, Option<Hand>> {
    HAND.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether a book is in the holder's hand this frame; it wakes each time it is taken up.
pub fn in_hand(held: bool) {
    let mut hand = hand_now();
    if !held {
        *hand = None;
    } else if hand.is_none() {
        *hand = Some(Hand { since: Instant::now(), turned: None });
    }
}

/// Turns the page of the book in hand.
pub fn turn_page() {
    if let Some(hand) = hand_now().as_mut() {
        hand.turned = Some(Instant::now());
    }
}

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
    current_act()
}

/// What the held book is doing: the holder's running act, else being read. `None` with no book up.
pub fn current_act() -> Option<BookAct> {
    running_act().or_else(|| {
        let hand = (*hand_now())?;
        let turn = hand.turned.map_or(1.0, |t| (t.elapsed().as_secs_f32() / TURN_S).min(1.0));
        Some(BookAct::Read { held_s: hand.since.elapsed().as_secs_f32(), turn })
    })
}

fn running_act() -> Option<BookAct> {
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
    /// The first-person book's `ComponentToWorld` this frame: rotation, translation, scale.
    placed: Option<[[f32; 4]; 3]>,
}

impl Worn {
    /// Where a point of the posed book (camera forward, right, up) is in the world.
    pub fn world_of(&self, view: [f32; 3]) -> Option<[f32; 3]> {
        let [q, t, s] = self.placed?;
        // The rig looks down its +Y with right at -X.
        let at = Vec3::new(-view[1] * s[0], view[0] * s[1], view[2] * s[2]);
        let turned = Quat::from_arr(q).rotate(at);
        Some([turned.x + t[0], turned.y + t[1], turned.z + t[2]])
    }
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
    worn.placed = mesh
        .and_then(|m| GamePtr::<u8>::from_ptr(m.cast()))
        .and_then(|m| m.read_at::<[[f32; 4]; 3]>(USceneComponent_ComponentToWorld));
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

/// Other survivors' third-person books.
#[derive(Default)]
pub struct Others {
    looked: Option<Instant>,
    /// Worn mesh by weapon, so a weapon already showing its book is left alone.
    worn: HashMap<usize, usize>,
}

impl Others {
    /// Puts the book in the hand of every survivor the server says holds one (`holding`, by player id).
    pub fn apply(&mut self, pc: *mut c_void, holding: &HashMap<u64, u8>) {
        if holding.is_empty() || self.looked.is_some_and(|t| t.elapsed() < OTHERS_EVERY) {
            return;
        }
        self.looked = Some(Instant::now());
        type Class = unsafe extern "system" fn() -> *mut c_void;
        type AllActors = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut TArray<*mut c_void>);
        type Free = unsafe extern "system" fn(*mut c_void);
        let (Some(class), Some(all), Some(free)) = (
            sym(SYM_CHARACTER_CLASS).and_then(GameFn::<Class>::from_addr),
            sym(SYM_ALL_ACTORS).and_then(GameFn::<AllActors>::from_addr),
            sym(SYM_FREE).and_then(GameFn::<Free>::from_addr),
        ) else {
            return;
        };
        let mut actors = TArray::<*mut c_void>::empty();
        unsafe { (all.as_fn())(pc, (class.as_fn())(), &mut actors) };
        let count = usize::try_from(actors.num).unwrap_or(0).min(256);
        let mut seen = HashMap::new();
        for i in 0..count {
            let actor = unsafe { *actors.data.add(i) };
            let Some(id) = GamePtr::<u8>::from_ptr(actor.cast()).and_then(|a| a.read_at::<u64>(AShooterCharacter_LinkedPlayerDataID)) else { continue };
            let Some(&tier) = holding.get(&id) else { continue };
            // Their item is not replicated to us; the server's word says the compass in that hand is a book.
            let Some(weapon) = object_at(actor, AShooterCharacter_CurrentWeapon) else { continue };
            if !crate::agent::ui::class_name(weapon as usize).starts_with("WeapCompass") {
                continue;
            }
            let [_, third, material] = ASSETS[usize::from(tier.clamp(1, 3)) - 1];
            let mut worn = self.worn.get(&(weapon as usize)).copied().unwrap_or(0);
            if let Some(mesh) = object_at(weapon, AShooterWeapon_Mesh3P) {
                wear(mesh, third, material, &mut worn);
            }
            for offset in [APrimalWeaponGPS_CompassMesh3P, APrimalWeaponGPS_MapMesh3P] {
                hide(object_at(weapon, offset));
            }
            seen.insert(weapon as usize, worn);
        }
        self.worn = seen;
        if !actors.data.is_null() {
            unsafe { (free.as_fn())(actors.data.cast()) };
        }
    }
}
