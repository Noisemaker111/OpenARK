//! Blueprint RPC & `MultiUse` radial-wheel bridge into `ark-bpvm` + `ark-bp-thunks`
//! (Stage 88.41 Track 1).
//!
//! Stock semantics matched from the `ShooterGameServer` decompile
//! (`C:/Users/you/Projects/openark-engine/decompile/server`):
//! - `AShooterPlayerController::ServerMultiUse_Implementation` (idx 283, params
//!   `ForObject:ObjectProperty, UseIndex:IntProperty`) traces the target, builds its
//!   `FMultiUseEntry` list, dispatches the selected entry, then notifies the caller
//!   with `ClientDoMultiUse` (idx 132).
//! - `AActor::GetMultiUseEntries` gathers component entries first, then — when
//!   `bBlueprintMultiUseEntries` — calls the Blueprint event
//!   `BPGetMultiUseEntries(ForPC, MultiUseEntries&)` and assigns its returned array,
//!   filters per-player entries, and sorts with `FSortMultiUse`.
//! - `AActor::BPTryMultiUse(ForPC, UseIndex) -> bool` is the BlueprintImplementable
//!   event a mod/class uses to handle a selected radial entry itself.
//! - `APlayerController::ServerProcessNetExecCommand` (idx 96) forwards to
//!   `AActor::BPServerHandleNetExecCommand(FromPC, CommandName, FBPNetExecParams) -> bool`,
//!   the exact entry point S+ pull menus, teleporters, and mod UIs use. An actor with
//!   no Blueprint override returns `false` (the native stub zero-initializes the
//!   return flag), which this bridge preserves.
//! - `FBPNetExecParams` fields (ctor `0x140837c50`): `IntParam1..3`, `FloatParam1..3`,
//!   `ObjParam1..3`, `StringParam1`.
//! - `FMultiUseEntry` fields (ctor `0x14029e490`): `ForComponent`, `UseString`,
//!   `UseIndex`, `Priority`, the `b*` display flags, `WheelCategory`,
//!   `DisableUseColor` (default `(175,175,175,255)`), `UseTextColor` (white),
//!   `EntryActivationTimer`/`DefaultEntryActivationTimer`, `ActivationSound`,
//!   `UseInventoryButtonStyleOverrideIndex`/`AdditionalButtonsIndex` (-1),
//!   `BPDrawEntryTargetRef`.

use ark_bp_thunks::ArkNativeHost;
use ark_bpvm::{
    CallResult, FunctionTarget, ObjectId as VmObjectId, Value as VmValue, Vm, VmError, VmHost,
};
use ark_world::{ObjectId as WorldObjectId, World};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

/// One radial-wheel entry (wire/BP struct `FMultiUseEntry`, display-relevant subset
/// plus the activation timers the server consumes).
#[derive(Clone, Debug, PartialEq)]
pub struct MultiUseEntry {
    pub use_index: i32,
    pub use_string: String,
    /// `(R, G, B, A)` text color (`UseTextColor`, white by default).
    pub use_text_color: [u8; 4],
    /// `(R, G, B, A)` disabled color (`DisableUseColor`, `(175,175,175,255)` default).
    pub disable_use_color: [u8; 4],
    pub priority: i32,
    pub disable_use: bool,
    pub hide_from_ui: bool,
    /// `DefaultEntryActivationTimer` seconds (0 = immediate).
    pub activation_time: f32,
    pub wheel_category: i32,
    pub for_component: Option<VmObjectId>,
}

impl MultiUseEntry {
    pub fn new(use_index: i32, use_string: impl Into<String>) -> Self {
        Self {
            use_index,
            use_string: use_string.into(),
            use_text_color: [255, 255, 255, 255],
            disable_use_color: [175, 175, 175, 255],
            priority: 0,
            disable_use: false,
            hide_from_ui: false,
            activation_time: 0.0,
            wheel_category: 0,
            for_component: None,
        }
    }

    /// Builds the `ark-bpvm` struct value with every `FMultiUseEntry` field present
    /// (UE 4.5 `EX_StructConst` positional binding needs the full field list).
    pub fn to_bpvm_value(&self) -> VmValue {
        let mut fields: BTreeMap<String, VmValue> = BTreeMap::new();
        let mut put = |k: &str, v: VmValue| {
            fields.insert(k.to_string(), v);
        };
        put("ForComponent", VmValue::Object(self.for_component));
        put("UseString", VmValue::Str(self.use_string.clone()));
        put("UseIndex", VmValue::Int(self.use_index));
        put("Priority", VmValue::Int(self.priority));
        put("bHideFromUI", VmValue::Bool(self.hide_from_ui));
        put("bDisableUse", VmValue::Bool(self.disable_use));
        put("bHideActivationKey", VmValue::Bool(false));
        put("bRepeatMultiUse", VmValue::Bool(false));
        put("bDisplayOnInventoryUI", VmValue::Bool(false));
        put("bDisplayOnInventoryUISecondary", VmValue::Bool(false));
        put("bHarvestable", VmValue::Bool(false));
        put("bIsSecondaryUse", VmValue::Bool(false));
        put("bPersistWheelOnActivation", VmValue::Bool(false));
        put("bOverrideUseTextColor", VmValue::Bool(false));
        put("bDisplayOnInventoryUITertiary", VmValue::Bool(false));
        put("bUseBPDrawEntry", VmValue::Bool(false));
        put("bClientSideOnly", VmValue::Bool(false));
        put("bPersistWheelRequiresDirectActivation", VmValue::Bool(false));
        put("bDrawTooltip", VmValue::Bool(false));
        put("WheelCategory", VmValue::Int(self.wheel_category));
        put("DisableUseColor", color_value(self.disable_use_color));
        put("UseTextColor", color_value(self.use_text_color));
        put("EntryActivationTimer", VmValue::Float(self.activation_time));
        put("DefaultEntryActivationTimer", VmValue::Float(self.activation_time));
        put("ActivationSound", VmValue::Object(None));
        put("UseInventoryButtonStyleOverrideIndex", VmValue::Int(-1));
        put("AdditionalButtonsIndex", VmValue::Int(-1));
        put("BPDrawEntryTargetRef", VmValue::Object(None));
        VmValue::Struct { type_name: "FMultiUseEntry".to_string(), fields }
    }

    /// Parses one Blueprint-returned `FMultiUseEntry` struct value.
    pub fn from_bpvm_value(v: &VmValue) -> Option<Self> {
        let VmValue::Struct { .. } = v else { return None };
        let get = |k: &str| v.get_struct_field(k);
        let activation_time = match get("DefaultEntryActivationTimer") {
            VmValue::Float(f) if f != 0.0 => f,
            _ => match get("EntryActivationTimer") {
                VmValue::Float(f) => f,
                other => other.as_f32(),
            },
        };
        Some(Self {
            use_index: get("UseIndex").as_i32(),
            use_string: get("UseString").as_str_value(),
            use_text_color: color_from_value(&get("UseTextColor")).unwrap_or([255, 255, 255, 255]),
            disable_use_color: color_from_value(&get("DisableUseColor"))
                .unwrap_or([175, 175, 175, 255]),
            priority: get("Priority").as_i32(),
            disable_use: get("bDisableUse").as_bool(),
            hide_from_ui: get("bHideFromUI").as_bool(),
            activation_time,
            wheel_category: get("WheelCategory").as_i32(),
            for_component: get("ForComponent").as_object(),
        })
    }
}

fn color_value(rgba: [u8; 4]) -> VmValue {
    // UE 4.5 `FColor` field order is B,G,R,A (MemoryHost registers `Color` that way).
    let mut fields: BTreeMap<String, VmValue> = BTreeMap::new();
    fields.insert("B".to_string(), VmValue::Byte(rgba[2]));
    fields.insert("G".to_string(), VmValue::Byte(rgba[1]));
    fields.insert("R".to_string(), VmValue::Byte(rgba[0]));
    fields.insert("A".to_string(), VmValue::Byte(rgba[3]));
    VmValue::Struct { type_name: "Color".to_string(), fields }
}

fn color_from_value(v: &VmValue) -> Option<[u8; 4]> {
    let VmValue::Struct { .. } = v else { return None };
    let byte = |k: &str| match v.get_struct_field(k) {
        VmValue::Byte(b) => b,
        other => other.as_u8(),
    };
    Some([byte("R"), byte("G"), byte("B"), byte("A")])
}

/// `FBPNetExecParams` — the struct every Blueprint net-exec command receives
/// (S+ pull menus/teleporters pass command payloads in these fields).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BpNetExecParams {
    pub int_param1: i32,
    pub int_param2: i32,
    pub int_param3: i32,
    pub float_param1: f32,
    pub float_param2: f32,
    pub float_param3: f32,
    pub obj_param1: Option<VmObjectId>,
    pub obj_param2: Option<VmObjectId>,
    pub obj_param3: Option<VmObjectId>,
    pub string_param1: String,
}

impl BpNetExecParams {
    pub fn to_bpvm_value(&self) -> VmValue {
        let mut fields: BTreeMap<String, VmValue> = BTreeMap::new();
        let mut put = |k: &str, v: VmValue| {
            fields.insert(k.to_string(), v);
        };
        put("IntParam1", VmValue::Int(self.int_param1));
        put("IntParam2", VmValue::Int(self.int_param2));
        put("IntParam3", VmValue::Int(self.int_param3));
        put("FloatParam1", VmValue::Float(self.float_param1));
        put("FloatParam2", VmValue::Float(self.float_param2));
        put("FloatParam3", VmValue::Float(self.float_param3));
        put("ObjParam1", VmValue::Object(self.obj_param1));
        put("ObjParam2", VmValue::Object(self.obj_param2));
        put("ObjParam3", VmValue::Object(self.obj_param3));
        put("StringParam1", VmValue::Str(self.string_param1.clone()));
        VmValue::Struct { type_name: "FBPNetExecParams".to_string(), fields }
    }

    pub fn from_bpvm_value(v: &VmValue) -> Option<Self> {
        let VmValue::Struct { .. } = v else { return None };
        let get = |k: &str| v.get_struct_field(k);
        Some(Self {
            int_param1: get("IntParam1").as_i32(),
            int_param2: get("IntParam2").as_i32(),
            int_param3: get("IntParam3").as_i32(),
            float_param1: get("FloatParam1").as_f32(),
            float_param2: get("FloatParam2").as_f32(),
            float_param3: get("FloatParam3").as_f32(),
            obj_param1: get("ObjParam1").as_object(),
            obj_param2: get("ObjParam2").as_object(),
            obj_param3: get("ObjParam3").as_object(),
            string_param1: get("StringParam1").as_str_value(),
        })
    }
}

/// Outcome of [`BpRpcBridge::execute_multi_use`].
#[derive(Clone, Debug, PartialEq)]
pub enum MultiUseOutcome {
    /// The target's Blueprint `BPTryMultiUse` returned `true`.
    BlueprintHandled { use_index: i32 },
    /// No Blueprint handler claimed it; the named native action was dispatched.
    NativeHandled { use_index: i32, action: String },
    /// The entry exists but `bDisableUse` is set.
    Disabled { use_index: i32 },
    /// No entry with this index exists on the target.
    NoSuchEntry { use_index: i32 },
    /// Entry exists but neither Blueprint nor the native fallback table handles it.
    NotHandled { use_index: i32 },
}

/// Result of a `ServerMultiUse` dispatch, including the `ClientDoMultiUse`
/// notification strings the stock server sends back to the requesting client.
#[derive(Clone, Debug, PartialEq)]
pub struct MultiUseResult {
    pub outcome: MultiUseOutcome,
    pub notifications: Vec<String>,
}

/// Registers the two struct layouts the bridge marshals (positional `EX_StructConst`
/// binding requires the exact field order) on the host's memory store.
pub fn register_bp_structs(bp_host: &mut ArkNativeHost) {
    let field = |name: &str| ark_bpvm::StructFieldDef { name: name.to_string(), is_array: false };
    bp_host.memory.register_struct(
        "FMultiUseEntry",
        [
            "ForComponent", "UseString", "UseIndex", "Priority", "bHideFromUI", "bDisableUse",
            "bHideActivationKey", "bRepeatMultiUse", "bDisplayOnInventoryUI",
            "bDisplayOnInventoryUISecondary", "bHarvestable", "bIsSecondaryUse",
            "bPersistWheelOnActivation", "bOverrideUseTextColor", "bDisplayOnInventoryUITertiary",
            "bUseBPDrawEntry", "bClientSideOnly", "bPersistWheelRequiresDirectActivation",
            "bDrawTooltip", "WheelCategory", "DisableUseColor", "UseTextColor",
            "EntryActivationTimer", "DefaultEntryActivationTimer", "ActivationSound",
            "UseInventoryButtonStyleOverrideIndex", "AdditionalButtonsIndex", "BPDrawEntryTargetRef",
        ]
        .iter()
        .map(|n| field(n))
        .collect(),
    );
    bp_host.memory.register_struct(
        "FBPNetExecParams",
        [
            "IntParam1", "IntParam2", "IntParam3", "FloatParam1", "FloatParam2", "FloatParam3",
            "ObjParam1", "ObjParam2", "ObjParam3", "StringParam1",
        ]
        .iter()
        .map(|n| field(n))
        .collect(),
    );
}

/// Native (non-Blueprint) radial entries for stock class families. This is the
/// component-level fallback table: per-component C++ entry builders that need live
/// gameplay state stay in `gameplay_world`/`net_bridge` (out of this track's scope),
/// so Blueprint classes get their entries from `BPGetMultiUseEntries` instead.
pub fn native_multi_use_entries(class_name: &str) -> Vec<MultiUseEntry> {
    let entry = |use_index: i32, text: &str, priority: i32| {
        let mut e = MultiUseEntry::new(use_index, text);
        e.priority = priority;
        e
    };
    if crate::cdo_compiler::name_has_any_token(class_name, &["droppeditem"]) {
        vec![entry(0, "Pickup Item", 5)]
    } else if crate::cdo_compiler::name_has_any_token(
        class_name,
        &["dino", "primalcharacter", "_character_bp"],
    ) {
        // Stock `APrimalDinoCharacter::GetMultiUseEntries` uses 100 (0x64) for Ride;
        // keep 0/1 alongside for synthetic/unit callers.
        vec![
            entry(100, "Ride", 100),
            entry(0, "Ride", 10),
            entry(1, "Access Inventory", 5),
            entry(200, "Access Inventory", 5),
        ]
    } else if crate::cdo_compiler::is_structure_class_name(class_name) {
        // Exact stock UE 4.5 `TryMultiUse` UseIndex constants from `APrimalStructure*`
        // decompiles: 500 = Door Open/Close, 600 = Container ToggleActivate,
        // 200/0 = Access Inventory, 203 = Pickup, 201 = Demolish.
        vec![
            entry(0, "Access Inventory", 5),
            entry(200, "Access Inventory", 5),
            entry(1, "Toggle Activate", 0),
            entry(500, "Toggle Activate", 10),
            entry(600, "Toggle Activate", 0),
            entry(203, "Pickup Item", 0),
        ]
    } else {
        Vec::new()
    }
}

fn world_class_name(world: &World, id: WorldObjectId) -> String {
    match world.objects().class_of(id) {
        Some(class_ref) => {
            let resolved = world.names().resolve(class_ref);
            let short = resolved.rsplit(['.', '/']).next().unwrap_or(&resolved);
            short.trim_end_matches('_').to_string()
        }
        None => String::new(),
    }
}

/// Resolves (spawning if needed) the `ark-bpvm` object mirroring a world object.
/// A pre-existing mapping whose VM class does not match the world object's class is
/// replaced: caller worlds and `ArkNativeHost`'s internal world mint the same small
/// `ObjectId` indices, so a stale singleton mapping must never shadow this object.
fn ensure_vm_object(bp_host: &mut ArkNativeHost, world_id: WorldObjectId, class_name: &str) -> VmObjectId {
    let cls = if class_name.trim().is_empty() { "Actor" } else { class_name.trim() };
    if let Some(&vm_id) = bp_host.world_to_vm.get(&world_id)
        && bp_host
            .memory
            .get_class_name(vm_id)
            .is_some_and(|c| c.eq_ignore_ascii_case(cls))
    {
        return vm_id;
    }
    let name = format!("{}_{}", cls.trim_end_matches('_'), world_id.index);
    let vm_id = bp_host.memory.spawn_object(name, cls.to_string());
    bp_host.vm_to_world.insert(vm_id, world_id);
    bp_host.world_to_vm.insert(world_id, vm_id);
    vm_id
}

/// True when `func_name` resolves to a cooked Blueprint implementation on the target
/// (not a native thunk stub). The three BP events this bridge dispatches are
/// BlueprintImplementableEvents: with no override the stock native stub returns the
/// zero default (`false` / empty array), so only a Blueprint target counts as handled.
fn resolve_blueprint(bp_host: &ArkNativeHost, vm_target: VmObjectId, func_name: &str) -> bool {
    matches!(
        bp_host.resolve_function(Some(vm_target), None, func_name),
        Some(FunctionTarget::Blueprint(_))
    )
}

/// Telemetry for Blueprint/mod RPC dispatch attempts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BpRpcTelemetry {
    pub attempts: u64,
    pub blueprint_hits: u64,
    pub fallback_no_script: u64,
    pub call_errors: u64,
    pub last_rpc: Option<String>,
    pub last_function: Option<String>,
}

/// Result of resolving/invoking one Blueprint/mod `Server*` RPC on a target actor.
#[derive(Clone, Debug, PartialEq)]
pub enum BpRpcDispatchOutcome {
    /// A compiled Blueprint implementation existed and was invoked successfully.
    Handled { function: String, return_value: VmValue },
    /// No Blueprint implementation is loaded for this RPC on the target actor:
    /// caller should gracefully fall back to the native contract handler.
    NoBlueprintScript { rpc_name: String },
    /// No valid world target actor was supplied.
    NoTargetActor { rpc_name: String },
    /// A Blueprint implementation existed but the VM call failed.
    CallFailed { function: String, error: String },
}

/// Server-side Blueprint RPC bridge (stateless apart from the VM driver config and
/// interior-mutable dispatch telemetry so `&self` callers stay compatible).
#[derive(Clone, Debug, Default)]
pub struct BpRpcBridge {
    pub vm: Vm,
    attempts: Cell<u64>,
    blueprint_hits: Cell<u64>,
    fallback_no_script: Cell<u64>,
    call_errors: Cell<u64>,
    last_rpc: RefCell<Option<String>>,
    last_function: RefCell<Option<String>>,
}

impl BpRpcBridge {
    pub fn new() -> Self {
        Self {
            vm: Vm::new(),
            attempts: Cell::new(0),
            blueprint_hits: Cell::new(0),
            fallback_no_script: Cell::new(0),
            call_errors: Cell::new(0),
            last_rpc: RefCell::new(None),
            last_function: RefCell::new(None),
        }
    }

    /// Snapshot of Blueprint/mod RPC dispatch telemetry.
    pub fn telemetry(&self) -> BpRpcTelemetry {
        BpRpcTelemetry {
            attempts: self.attempts.get(),
            blueprint_hits: self.blueprint_hits.get(),
            fallback_no_script: self.fallback_no_script.get(),
            call_errors: self.call_errors.get(),
            last_rpc: self.last_rpc.borrow().clone(),
            last_function: self.last_function.borrow().clone(),
        }
    }

    /// Resolves the matching compiled Kismet function for a Blueprint/mod `Server*`
    /// RPC on `target_actor` and invokes it through `ark-bpvm`. Tries the exact
    /// RPC name, `_Implementation`, and the stock Blueprint net-exec entry points;
    /// when no Blueprint script is loaded returns `NoBlueprintScript` so callers
    /// can fall back to native routing without erroring or panicking.
    #[allow(clippy::too_many_arguments)]
    pub fn dispatch_server_rpc(
        &self,
        world: &World,
        bp_host: &mut ArkNativeHost,
        player: WorldObjectId,
        target_actor: Option<WorldObjectId>,
        rpc_name: &str,
        args: &[VmValue],
        fn_name_override: Option<&str>,
        args_override: Option<&[VmValue]>,
    ) -> BpRpcDispatchOutcome {
        self.attempts.set(self.attempts.get().saturating_add(1));
        *self.last_rpc.borrow_mut() = Some(rpc_name.to_string());
        let Some(target_actor) = target_actor else {
            self.fallback_no_script.set(self.fallback_no_script.get().saturating_add(1));
            return BpRpcDispatchOutcome::NoTargetActor { rpc_name: rpc_name.to_string() };
        };
        register_bp_structs(bp_host);
        let target_class = world_class_name(world, target_actor);
        let vm_target = ensure_vm_object(bp_host, target_actor, &target_class);
        let player_class = world_class_name(world, player);
        let _ = ensure_vm_object(
            bp_host,
            player,
            if player_class.trim().is_empty() { "ShooterPlayerController" } else { &player_class },
        );
        let mut candidates: Vec<String> = Vec::new();
        if let Some(name) = fn_name_override {
            candidates.push(name.to_string());
        }
        if rpc_name == "ServerProcessNetExecCommand" || rpc_name == "ServerProcessNetExecCommandUnreliable" {
            candidates.push("BPServerHandleNetExecCommand".to_string());
        }
        candidates.push(rpc_name.to_string());
        candidates.push(format!("{rpc_name}_Implementation"));
        let mut tried: Vec<String> = Vec::new();
        for cand in candidates {
            if tried.contains(&cand) {
                continue;
            }
            tried.push(cand.clone());
            if !resolve_blueprint(bp_host, vm_target, &cand) {
                continue;
            }
            let mut call_args: Vec<VmValue> = match args_override {
                Some(over) => over.to_vec(),
                None => args.to_vec(),
            };
            match self.vm.call_by_name(bp_host, vm_target, &cand, &mut call_args) {
                Ok(result) => {
                    self.blueprint_hits.set(self.blueprint_hits.get().saturating_add(1));
                    *self.last_function.borrow_mut() = Some(cand.clone());
                    bp_host
                        .notifications
                        .push(format!("BPServerRpcHandled:{rpc_name}"));
                    return BpRpcDispatchOutcome::Handled {
                        function: cand,
                        return_value: result.return_value,
                    };
                }
                Err(VmError::FunctionNotFound { .. }) => continue,
                Err(e) => {
                    self.call_errors.set(self.call_errors.get().saturating_add(1));
                    *self.last_function.borrow_mut() = Some(cand.clone());
                    return BpRpcDispatchOutcome::CallFailed { function: cand, error: e.to_string() };
                }
            }
        }
        self.fallback_no_script.set(self.fallback_no_script.get().saturating_add(1));
        BpRpcDispatchOutcome::NoBlueprintScript { rpc_name: rpc_name.to_string() }
    }

    /// `ServerRequestMultiUseEntries` equivalent: native entries for the target's
    /// class family, refined through the cooked `BPGetMultiUseEntries(ForPC,
    /// MultiUseEntries&)` Blueprint event when the target class defines one
    /// (stock `AActor::GetMultiUseEntries` order: components -> BP -> sort).
    /// A Blueprint implementation that returns entries replaces the native list;
    /// an empty return (or no override) keeps the native list.
    pub fn request_multi_use_entries(
        &self,
        world: &World,
        bp_host: &mut ArkNativeHost,
        player: WorldObjectId,
        target_actor: WorldObjectId,
    ) -> Vec<MultiUseEntry> {
        register_bp_structs(bp_host);
        let target_class = world_class_name(world, target_actor);
        let player_class = world_class_name(world, player);
        let mut entries = native_multi_use_entries(&target_class);
        if entries.is_empty()
            && world.objects().kind_of(target_actor) == Some(ark_world::store::ObjectKind::Structure)
        {
            entries = native_multi_use_entries("PrimalStructure");
        }

        let vm_target = ensure_vm_object(bp_host, target_actor, &target_class);
        let vm_player = ensure_vm_object(
            bp_host,
            player,
            if player_class.trim().is_empty() { "ShooterPlayerController" } else { &player_class },
        );
        let mut args = vec![
            VmValue::Object(Some(vm_player)),
            VmValue::Array(entries.iter().map(MultiUseEntry::to_bpvm_value).collect()),
        ];
        if resolve_blueprint(bp_host, vm_target, "BPGetMultiUseEntries")
            && let Ok(result) =
                self.vm.call_by_name(bp_host, vm_target, "BPGetMultiUseEntries", &mut args)
        {
            let from_bp: Vec<MultiUseEntry> = match &result.return_value {
                VmValue::Array(items) => items.iter().filter_map(MultiUseEntry::from_bpvm_value).collect(),
                _ => match result.out_params.get("MultiUseEntries") {
                    Some(VmValue::Array(items)) => {
                        items.iter().filter_map(MultiUseEntry::from_bpvm_value).collect()
                    }
                    _ => match &args[1] {
                        VmValue::Array(items) => {
                            items.iter().filter_map(MultiUseEntry::from_bpvm_value).collect()
                        }
                        _ => Vec::new(),
                    },
                },
            };
            if !from_bp.is_empty() {
                entries = from_bp;
            }
        }
        // `FSortMultiUse`: highest priority first (stable for equal priorities).
        entries.sort_by_key(|a| std::cmp::Reverse(a.priority));
        entries
    }

    /// `ServerMultiUse(ForObject, UseIndex)` equivalent: gathers entries, dispatches
    /// `BPTryMultiUse(ForPC, UseIndex)` in the Blueprint VM first, and falls back to
    /// the native action table when Blueprint does not claim the entry.
    pub fn execute_multi_use(
        &self,
        world: &World,
        bp_host: &mut ArkNativeHost,
        player: WorldObjectId,
        target_actor: WorldObjectId,
        use_index: i32,
    ) -> MultiUseResult {
        let entries = self.request_multi_use_entries(world, bp_host, player, target_actor);
        let notifications =
            vec![format!("ClientDoMultiUse:target={}:use_index={}", target_actor.index, use_index)];
        let Some(entry) = entries.iter().find(|e| e.use_index == use_index) else {
            return MultiUseResult { outcome: MultiUseOutcome::NoSuchEntry { use_index }, notifications };
        };
        if entry.disable_use {
            return MultiUseResult { outcome: MultiUseOutcome::Disabled { use_index }, notifications };
        }

        let target_class = world_class_name(world, target_actor);
        let vm_target = ensure_vm_object(bp_host, target_actor, &target_class);
        let player_class = world_class_name(world, player);
        let vm_player = ensure_vm_object(
            bp_host,
            player,
            if player_class.trim().is_empty() { "ShooterPlayerController" } else { &player_class },
        );
        let mut args = vec![VmValue::Object(Some(vm_player)), VmValue::Int(use_index)];
        if resolve_blueprint(bp_host, vm_target, "BPTryMultiUse")
            && let Ok(result) = self.vm.call_by_name(bp_host, vm_target, "BPTryMultiUse", &mut args)
            && result.return_value.as_bool()
        {
            bp_host
                .notifications
                .push(format!("ClientDoMultiUse:target={}:use_index={}", target_actor.index, use_index));
            return MultiUseResult {
                outcome: MultiUseOutcome::BlueprintHandled { use_index },
                notifications,
            };
        }

        let action = match entry.use_string.as_str() {
            "Access Inventory" => Some("OpenInventory"),
            "Ride" => Some("RideDino"),
            "Toggle Activate" => Some("ToggleActivate"),
            "Pickup Item" => Some("Pickup"),
            _ => None,
        };
        let outcome = match action {
            Some(action) => MultiUseOutcome::NativeHandled { use_index, action: action.to_string() },
            None => MultiUseOutcome::NotHandled { use_index },
        };
        MultiUseResult { outcome, notifications }
    }

    /// `ServerProcessNetExecCommand` -> `BPServerHandleNetExecCommand(FromPC,
    /// CommandName, ExecParams)` dispatch. Returns the Blueprint handler's bool;
    /// a target with no override yields `Ok(false)` exactly like the native stub.
    pub fn handle_net_exec_command(
        &self,
        world: &World,
        bp_host: &mut ArkNativeHost,
        player: WorldObjectId,
        target_actor: WorldObjectId,
        command_name: &str,
        params: &BpNetExecParams,
    ) -> Result<bool, String> {
        self.attempts.set(self.attempts.get().saturating_add(1));
        *self.last_rpc.borrow_mut() = Some("ServerProcessNetExecCommand".to_string());
        register_bp_structs(bp_host);
        let target_class = world_class_name(world, target_actor);
        let vm_target = ensure_vm_object(bp_host, target_actor, &target_class);
        let player_class = world_class_name(world, player);
        let vm_player = ensure_vm_object(
            bp_host,
            player,
            if player_class.trim().is_empty() { "ShooterPlayerController" } else { &player_class },
        );
        let mut args = vec![
            VmValue::Object(Some(vm_player)),
            VmValue::Name(command_name.to_string()),
            params.to_bpvm_value(),
        ];
        if !resolve_blueprint(bp_host, vm_target, "BPServerHandleNetExecCommand") {
            self.fallback_no_script.set(self.fallback_no_script.get().saturating_add(1));
            return Ok(false);
        }
        match self.vm.call_by_name(bp_host, vm_target, "BPServerHandleNetExecCommand", &mut args) {
            Ok(result) => {
                let handled = result.return_value.as_bool();
                if handled {
                    self.blueprint_hits.set(self.blueprint_hits.get().saturating_add(1));
                    *self.last_function.borrow_mut() = Some("BPServerHandleNetExecCommand".to_string());
                    bp_host
                        .notifications
                        .push(format!("BPServerHandleNetExecCommand:{command_name}"));
                }
                Ok(handled)
            }
            Err(VmError::FunctionNotFound { .. }) => {
                self.fallback_no_script.set(self.fallback_no_script.get().saturating_add(1));
                Ok(false)
            }
            Err(e) => {
                self.call_errors.set(self.call_errors.get().saturating_add(1));
                Err(e.to_string())
            }
        }
    }

    /// Executes any cooked `FUNC_NetServer` Blueprint event/function on the target
    /// actor through `ark-bpvm` (dynamic Blueprint-class RPC dispatch).
    pub fn dispatch_blueprint_rpc(
        &self,
        world: &World,
        bp_host: &mut ArkNativeHost,
        player: WorldObjectId,
        target_actor: WorldObjectId,
        func_name: &str,
        args: &[VmValue],
    ) -> Result<CallResult, String> {
        register_bp_structs(bp_host);
        let target_class = world_class_name(world, target_actor);
        let vm_target = ensure_vm_object(bp_host, target_actor, &target_class);
        // Touch the player object so caller->target VM linkage exists for thunks
        // that walk `GetPlayerController`-style references during the call.
        let player_class = world_class_name(world, player);
        let _ = ensure_vm_object(
            bp_host,
            player,
            if player_class.trim().is_empty() { "ShooterPlayerController" } else { &player_class },
        );
        self.vm
            .call_by_name(bp_host, vm_target, func_name, &mut args.to_vec())
            .map_err(|e| e.to_string())
    }

    /// Dispatches a cooked Blueprint custom event (any Blueprint function reached by
    /// name, e.g. a mod's `CustomEvent`/timer callback entry point) on a world actor.
    /// Unlike [`Self::dispatch_blueprint_rpc`] a native thunk with the same name does
    /// not count as handled: the event must resolve to compiled Blueprint bytecode.
    pub fn dispatch_custom_event(
        &self,
        world: &World,
        bp_host: &mut ArkNativeHost,
        target_actor: WorldObjectId,
        event_name: &str,
        args: &[VmValue],
    ) -> Result<CallResult, String> {
        register_bp_structs(bp_host);
        let target_class = world_class_name(world, target_actor);
        let vm_target = ensure_vm_object(bp_host, target_actor, &target_class);
        if !resolve_blueprint(bp_host, vm_target, event_name) {
            return Err(format!("no Blueprint custom event {event_name} on {target_class}"));
        }
        let bounded = self.bounded_vm_with_limit(self.vm.step_limit);
        bounded
            .call_by_name(bp_host, vm_target, event_name, &mut args.to_vec())
            .map_err(|e| e.to_string())
    }

    /// Executes `ReceiveBeginPlay` (then `BeginPlay`, then `BPServerInitialize`) for
    /// every live world actor whose loaded Blueprint class implements one of those
    /// events, binding a VM object for the actor first. Each actor runs under its own
    /// step-limit gas cap and the whole sweep stops at `config.total_step_budget`, so
    /// one broken mod Blueprint can never stall boot or the tick loop.
    pub fn run_live_begin_play(
        &self,
        world: &World,
        bp_host: &mut ArkNativeHost,
        config: &BpTickConfig,
    ) -> BpBootStats {
        register_bp_structs(bp_host);
        let missing_before = bp_host.missing_thunks().unique_count();
        let mut stats = BpBootStats::default();
        for (world_id, class_name) in live_world_actors(world) {
            stats.actors_scanned += 1;
            if stats.steps_used >= config.total_step_budget {
                stats.budget_exhausted = true;
                break;
            }
            if stats.attempted >= config.max_actors_per_tick as u64 && config.max_actors_per_tick > 0 {
                stats.budget_exhausted = true;
                break;
            }
            let vm_target = ensure_vm_object(bp_host, world_id, &class_name);
            let Some(func) = find_blueprint_function(bp_host, vm_target, &BEGIN_PLAY_EVENTS) else {
                continue;
            };
            let mut call_args = default_bp_args(&func);
            let remaining = config.total_step_budget.saturating_sub(stats.steps_used);
            let vm = self.bounded_vm_with_limit(config.per_actor_step_limit.min(remaining.max(1)));
            bp_host.set_active_caller(Some(&format!("{class_name}::{}", func.name)), None);
            let result = vm.exec_function(bp_host, vm_target, &func, &mut call_args);
            bp_host.set_active_caller(None, None);
            stats.attempted += 1;
            match result {
                Ok(r) => {
                    stats.bp_boot_ok += 1;
                    stats.steps_used = stats.steps_used.saturating_add(r.steps);
                }
                Err(VmError::StepLimitExceeded { .. }) => {
                    stats.bp_boot_err += 1;
                    stats.gas_exhausted += 1;
                    stats.steps_used = stats.steps_used.saturating_add(config.per_actor_step_limit);
                }
                Err(_) => {
                    stats.bp_boot_err += 1;
                    stats.steps_used = stats.steps_used.saturating_add(1);
                }
            }
        }
        stats.missing_thunks = bp_host.missing_thunks().unique_count().saturating_sub(missing_before);
        stats
    }

    /// Ticks every live world actor whose loaded Blueprint class implements
    /// `ReceiveTick`, honouring per-actor `min_interval_seconds` throttling (tracked
    /// on the VM object, so the cadence survives across calls) plus a per-actor gas
    /// cap and a total step budget for the sweep. A runaway Blueprint loop is cut by
    /// the gas cap and reported in `gas_exhausted`; it never hangs the server loop.
    pub fn tick_live_bp_actors(
        &self,
        world: &World,
        bp_host: &mut ArkNativeHost,
        now_seconds: f64,
        delta_seconds: f32,
        config: &BpTickConfig,
    ) -> BpTickStats {
        register_bp_structs(bp_host);
        bp_host.last_delta_seconds = delta_seconds;
        let missing_before = bp_host.missing_thunks().unique_count();
        let mut stats = BpTickStats::default();
        for (world_id, class_name) in live_world_actors(world) {
            stats.actors_scanned += 1;
            if stats.steps_used >= config.total_step_budget {
                stats.budget_exhausted = true;
                break;
            }
            if config.max_actors_per_tick > 0 && stats.attempted >= config.max_actors_per_tick as u64 {
                stats.budget_exhausted = true;
                break;
            }
            let vm_target = ensure_vm_object(bp_host, world_id, &class_name);
            let Some(func) = find_blueprint_function(bp_host, vm_target, &["ReceiveTick"]) else {
                stats.skipped_no_tick += 1;
                continue;
            };
            if config.min_interval_seconds > 0.0 {
                let last = bp_host
                    .memory
                    .get_property(vm_target, BP_LAST_TICK_PROP)
                    .map(|v| v.as_f64())
                    .unwrap_or(f64::NEG_INFINITY);
                if now_seconds - last < config.min_interval_seconds {
                    stats.skipped_throttled += 1;
                    continue;
                }
            }
            let mut call_args = default_bp_args(&func);
            if let Some(first) = call_args.first_mut() {
                let first_is_delta = func
                    .params
                    .iter()
                    .find(|p| p.is_parm() && !p.is_return())
                    .is_some_and(|p| p.prop_class.eq_ignore_ascii_case("FloatProperty"));
                if first_is_delta {
                    *first = VmValue::Float(delta_seconds);
                }
            } else {
                call_args.push(VmValue::Float(delta_seconds));
            }
            let remaining = config.total_step_budget.saturating_sub(stats.steps_used);
            let vm = self.bounded_vm_with_limit(config.per_actor_step_limit.min(remaining.max(1)));
            bp_host.set_active_caller(Some(&format!("{class_name}::{}", func.name)), None);
            let result = vm.exec_function(bp_host, vm_target, &func, &mut call_args);
            bp_host.set_active_caller(None, None);
            let _ = bp_host
                .memory
                .set_property(vm_target, BP_LAST_TICK_PROP, VmValue::Double(now_seconds));
            stats.attempted += 1;
            match result {
                Ok(r) => {
                    stats.bp_tick_ok += 1;
                    stats.steps_used = stats.steps_used.saturating_add(r.steps);
                }
                Err(VmError::StepLimitExceeded { .. }) => {
                    stats.bp_tick_err += 1;
                    stats.gas_exhausted += 1;
                    stats.steps_used = stats.steps_used.saturating_add(config.per_actor_step_limit);
                }
                Err(_) => {
                    stats.bp_tick_err += 1;
                    stats.steps_used = stats.steps_used.saturating_add(1);
                }
            }
        }
        let flushed = bp_host.flush_pending_kill();
        stats.pending_kill_flushed = flushed as u64;
        stats.missing_thunks = bp_host.missing_thunks().unique_count().saturating_sub(missing_before);
        stats
    }

    fn bounded_vm_with_limit(&self, limit: u64) -> Vm {
        Vm { step_limit: limit.max(1), call_depth_limit: self.vm.call_depth_limit }
    }
}

/// Boot-time Blueprint lifecycle events, in stock dispatch order.
const BEGIN_PLAY_EVENTS: [&str; 3] = ["ReceiveBeginPlay", "BeginPlay", "BPServerInitialize"];
/// VM-object property holding the last live-tick timestamp (seconds) for throttling.
const BP_LAST_TICK_PROP: &str = "__BpLiveLastTickAt";

/// Gas/budget configuration for live Blueprint BeginPlay/Tick sweeps.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BpTickConfig {
    /// Max bytecode steps one actor's Blueprint may execute per sweep (gas cap).
    pub per_actor_step_limit: u64,
    /// Max total bytecode steps across the whole sweep.
    pub total_step_budget: u64,
    /// Max actors actually executed per sweep (0 = unlimited).
    pub max_actors_per_tick: usize,
    /// Minimum seconds between ticks of the same actor (0 = every call).
    pub min_interval_seconds: f64,
}

impl Default for BpTickConfig {
    fn default() -> Self {
        Self {
            per_actor_step_limit: 100_000,
            total_step_budget: 500_000,
            max_actors_per_tick: 0,
            min_interval_seconds: 0.0,
        }
    }
}

/// Outcome counters for one [`BpRpcBridge::run_live_begin_play`] sweep.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BpBootStats {
    pub actors_scanned: usize,
    pub attempted: u64,
    pub bp_boot_ok: u64,
    pub bp_boot_err: u64,
    pub gas_exhausted: u64,
    pub steps_used: u64,
    pub budget_exhausted: bool,
    pub missing_thunks: usize,
}

/// Outcome counters for one [`BpRpcBridge::tick_live_bp_actors`] sweep.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BpTickStats {
    pub actors_scanned: usize,
    pub attempted: u64,
    pub bp_tick_ok: u64,
    pub bp_tick_err: u64,
    pub gas_exhausted: u64,
    pub skipped_throttled: u64,
    pub skipped_no_tick: u64,
    pub steps_used: u64,
    pub budget_exhausted: bool,
    pub pending_kill_flushed: u64,
    /// Distinct missing native thunks recorded during this sweep.
    pub missing_thunks: usize,
}

/// Free-function form of [`BpRpcBridge::tick_live_bp_actors`] for callers that do not
/// hold a bridge instance. Throttle state lives on each actor's VM object, so mixing
/// the free function and the method form still honours the interval.
pub fn tick_live_bp_actors(
    world: &World,
    bp_host: &mut ArkNativeHost,
    now_seconds: f64,
    delta_seconds: f32,
    config: &BpTickConfig,
) -> BpTickStats {
    BpRpcBridge::new().tick_live_bp_actors(world, bp_host, now_seconds, delta_seconds, config)
}

fn live_world_actors(world: &World) -> Vec<(WorldObjectId, String)> {
    let mut out = Vec::new();
    for id in world.objects().iter_ids() {
        if world.objects().is_alive(id) {
            out.push((id, world_class_name(world, id)));
        }
    }
    out
}

/// Finds the first compiled Blueprint function for `candidates` on the VM object's
/// class chain (exactly like `gameplay_world::find_bp_class_function`, but local so
/// the bridge stays usable with a bare `ArkNativeHost`).
fn find_blueprint_function(
    bp_host: &ArkNativeHost,
    vm_target: VmObjectId,
    candidates: &[&str],
) -> Option<std::rc::Rc<ark_bpvm::CompiledFunction>> {
    let class_name = bp_host.memory.get_class_name(vm_target)?;
    let mut cur = Some(class_name.to_ascii_lowercase());
    for _ in 0..64 {
        let cls_key = cur?;
        let def = bp_host.memory.classes.get(&cls_key)?;
        for cand in candidates {
            if let Some(f) = def.functions.get(&cand.to_ascii_lowercase()) {
                return Some(std::rc::Rc::clone(f));
            }
        }
        cur = def.super_class.as_ref().map(|s| s.to_ascii_lowercase());
    }
    None
}

fn default_bp_args(func: &ark_bpvm::CompiledFunction) -> Vec<VmValue> {
    func.params
        .iter()
        .filter(|p| p.is_parm() && !p.is_return())
        .map(|p| match p.prop_class.as_str() {
            "BoolProperty" => VmValue::Bool(false),
            "ByteProperty" => VmValue::Byte(0),
            "IntProperty" | "Int8Property" | "Int16Property" | "UInt16Property" | "UInt32Property" => {
                VmValue::Int(0)
            }
            "Int64Property" | "UInt64Property" => VmValue::Int64(0),
            "FloatProperty" => VmValue::Float(0.0),
            "DoubleProperty" => VmValue::Double(0.0),
            "StrProperty" => VmValue::Str(String::new()),
            "NameProperty" => VmValue::Name("None".into()),
            "ArrayProperty" => VmValue::Array(Vec::new()),
            "ObjectProperty" | "WeakObjectProperty" => VmValue::Object(None),
            "ClassProperty" => VmValue::Class(None),
            _ => VmValue::None,
        })
        .collect()
}
