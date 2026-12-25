import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import type { EffectiveRpc, RepCmd } from "./wire-pdb-lint.ts";
import {
  buildClassifyContext,
  buildLedger,
  buildLedgerFromInputs,
  classifyRpc,
  classifyServerRpcName,
  extractCategoryArms,
  extractPendingRpcLiveNames,
  extractPreDispatchNames,
  extractRegistrations,
  extractRuntimeSpecials,
  extractWorldToolsHandlers,
  extractWorldToolsRuntime,
  formatScoreboard,
  moduleTreeSource,
  parseExplicitOther,
  parseGenFields,
  readRsDir,
  scanAttachSites,
  scanPropWrites,
  type SourceFile,
} from "./server-ledger.ts";

const REPO = resolve(import.meta.dir, "..");
test("a boolean predicate followed by a conditional rejection is not an unconditional RPC drop",()=>{
  const src = `
    let shooting = rpc_name == "ServerFireProjectile" || rpc_name == "ServerFireProjectileEx";
    if switching && shooting { return Ok(()); }
    if rpc_name == "ServerFoo" && paused { return Ok(()); }
    if rpc_name == "ServerBar" || rpc_name == "ServerBaz" { return Ok(()); }
  `;
  expect([...extractRuntimeSpecials(src).noop]).toEqual(["ServerBar","ServerBaz"]);
});
// The ledger reads the same declared module tree, so the test cannot drift from it after a split.
const NET_BRIDGE = moduleTreeSource(readRsDir(join(REPO, "games", "evolved", "ark-server", "src")), "games/evolved/ark-server/src/net_bridge.rs");

// Synthetic net_bridge exercising every classification branch.
const SYNTH_NET_BRIDGE = `
pub fn classify_server_rpc(name: &str) -> ServerRpcCategory {
    if name.contains("MultiUse") { return ServerRpcCategory::Bp; }
    if name.contains("Craft") { return ServerRpcCategory::Inventory; }
    if name.contains("Weapon") { return ServerRpcCategory::Combat; }
    ServerRpcCategory::Other
}
pub fn is_explicit_other_server_rpc(name: &str) -> bool {
    name.starts_with("ServerMove")
        || matches!(name, "ServerShortTimeout" | "ServerUpdateCamera")
        || name.contains("Spectat")
}
impl LiveDispatchers {
    fn handle_stock_rpc(&mut self, connection_id: u32, rpc_name: &str, args: &[PropValue], now: f64) -> u64 {
        if rpc_name == "ServerRequestMySpawnPoints" {
            let id = arg_i32_at(args, 0);
            self.outbound.push_back((connection_id, ev));
            return 1;
        }
        let events = match classify_server_rpc(rpc_name) {
            ServerRpcCategory::Inventory => {
                let rpc = if rpc_name.contains("SplitItem") {
                    match arg_item_id_at(args, 0) { Some(i) => Some(R::Split { item_id: i }), None => None }
                } else if rpc_name.contains("CraftItem") {
                    match arg_item_id_at(args, 1) { Some(i) => Some(R::Craft { item_id: i }), None => None }
                } else { None };
                match rpc {
                    Some(r) => { let evs = self.inventory.dispatch(r); for e in evs { self.outbound.push_back((connection_id, e)); } evs.len() as u64 }
                    None => 0,
                }
            }
            ServerRpcCategory::Combat => {
                let rpc = if rpc_name.contains("StartWeapon") {
                    match arg_u32_at(args, 0) { Some(_w) => Some(R::StartFire { player }), None => None }
                } else { None };
                match rpc {
                    Some(r) => { let evs = self.combat.dispatch(r, now); for e in evs { self.outbound.push_back((connection_id, e)); } evs.len() as u64 }
                    None => 0,
                }
            }
            ServerRpcCategory::Other => 0,
        };
        events
    }
}
fn bind(udp: &mut Udp) {
    udp.net.rpc_router.register("ShooterPlayerController", "ServerShortTimeout", move |ctx, _args| {
        st.lock().entry(ctx.connection_id).or_default().short_timeouts += 1;
        Ok(())
    });
    udp.net.rpc_router.register("ShooterPlayerController", "ServerUpdateLevelVisibility", |_ctx, _args| Ok(()));
    for pc_noop_rpc in ["ServerCheckClientPossession", "ServerRestartPlayer"] {
        udp.net.rpc_router.register("ShooterPlayerController", pc_noop_rpc, |_ctx, _args| Ok(()));
    }
    udp.net.rpc_router.register("ShooterCharacter", "ServerSetRunning", move |ctx, args| {
        let running = matches!(args.first(), Some(PropValue::Bool(true)));
        q.lock().push_back(PendingRpc::ServerSetRunning { running });
        Ok(())
    });
    udp.net.rpc_router.register("ShooterPlayerController", "ServerWidgetChat", move |ctx, args| {
        let text = match args.first() { Some(PropValue::Str(s)) => s.clone(), _ => String::new() };
        q.lock().push_back(PendingRpc::ServerWidgetChat { connection_id: ctx.connection_id, text });
        Ok(())
    });
    for dino_class in ["PrimalDinoCharacter"] {
        udp.net.rpc_router.register(dino_class, "ServerSetRunning", move |_ctx, _args| Ok(()));
    }
}
`;

const SYNTH_RUNTIME = `
fn handle(rpc_name: String) {
    if rpc_name == "ServerGiveDefaultWeapon" { return Ok(()); }
    if rpc_name == "ServerSetViewingInventory" {
        net.udp.net.set_actor_property(g, "bIsViewingInventory", PropValue::Bool(viewing));
    }
    match rpc {
        PendingRpc::ServerWidgetChat { connection_id, text } => {
            let _ = net.send_stock_client_rpc(connection_id, pc, "ShooterPlayerController", "ClientMessage", &[PropValue::Str(text)]);
        }
        _ => {}
    }
}
`;

const SYNTH_WORLD_TOOLS = `
impl WorldToolsDispatcher {
    pub fn dispatch(&mut self, rpc_name: &str, connection_id: u32, args: &WorldToolsArgs) -> Vec<WorldToolsClientEvent> {
        match rpc_name {
            "ServerWidgetHonk" => {
                let st = self.gear.entry(connection_id).or_default();
                st.honks += 1;
                st.mode = args.int_value;
                vec![WorldToolsClientEvent::Honked { count: st.honks }]
            }
            "ServerWidgetSilent" => {
                let _observed = args.flag;
                Vec::new()
            }
            _ => Vec::new(),
        }
    }
}
`;

const SYNTH_RUNTIME_WT = SYNTH_RUNTIME + `
fn handle_world_tools_rpc(net: &mut NetworkRuntime, connection_id: u32, rpc_name: &str, args: &[PropValue]) -> bool {
    if !matches!(rpc_name, "ServerWidgetHonk" | "ServerWidgetSilent") { return false; }
    let flag = matches!(args.first(), Some(PropValue::Bool(true)));
    let int_value = match args.get(1) { Some(PropValue::Int32(v)) => *v, _ => 0 };
    let _ = (flag, int_value);
    let _ = net.send_stock_client_rpc(connection_id, pc, "ShooterPlayerController", "ClientMessage", &[]);
    true
}
`;

function rpc(cls: string, name: string): EffectiveRpc {
  return { cls, name, idx: 0, flags: 0, params: [], src: "gen" };
}

function synthCtx(extraLayoutNames: string[] = [], worldToolsSrc = "", runtimeSrc: string = SYNTH_RUNTIME) {
  const layoutNames = [
    "ServerSplitItemStack",
    "ServerCraftItem",
    "ServerStartWeaponFire",
    "ServerRequestAttack",
    "ServerShortTimeout",
    "ServerUpdateLevelVisibility",
    "ServerCheckClientPossession",
    "ServerMove",
    "ServerMoveDual",
    "ServerSpectateToPlayerByID",
    "ServerRequestMySpawnPoints",
    "ServerSetRunning",
    "ServerMultiUse",
    "ServerGiveDefaultWeapon",
    "ServerSetViewingInventory",
    ...extraLayoutNames,
  ];
  return buildClassifyContext({
    effectiveRpcs: layoutNames.map((n) => rpc("ShooterPlayerController", n)),
    netBridgeSrc: SYNTH_NET_BRIDGE,
    runtimeSrc,
    worldToolsSrc,
    allServerSource: "pub fn craft_item_by_class() { let recipe = survival_recipe_for(target)?; }",
  });
}

describe("server-ledger synthetic classification", () => {
  const ctx = synthCtx();

  test("classifyServerRpcName mirrors the Rust spot checks", () => {
    expect(classifyServerRpcName("ServerMultiUse")).toBe("Bp");
    expect(classifyServerRpcName("ServerCraftItem")).toBe("Inventory");
    expect(classifyServerRpcName("ServerRequestSetPin")).toBe("Structure");
    expect(classifyServerRpcName("ServerSuicide")).toBe("Combat");
    expect(classifyServerRpcName("ServerCallFollow")).toBe("DinoCluster");
    expect(classifyServerRpcName("ServerMove")).toBe("Other");
  });

  test("MISSING_FROM_LAYOUT: PDB RPC absent from layouts", () => {
    const v = classifyRpc("ShooterWeapon", "ServerStartFire", ctx);
    expect(v.classification).toBe("MISSING_FROM_LAYOUT");
  });

  test("NOOP_OR_DROPPED: empty closures, loop noops, runtime early-return, Other=>0, unmatched arm", () => {
    expect(classifyRpc("ShooterPlayerController", "ServerUpdateLevelVisibility", ctx).classification).toBe("NOOP_OR_DROPPED");
    expect(classifyRpc("ShooterPlayerController", "ServerCheckClientPossession", ctx).classification).toBe("NOOP_OR_DROPPED");
    expect(classifyRpc("ShooterPlayerController", "ServerGiveDefaultWeapon", ctx).classification).toBe("NOOP_OR_DROPPED");
  });

  test("NOOP: explicit-other without typed route still drops", () => {
    const v = classifyRpc("ShooterPlayerController", "ServerSpectateToPlayerByID", ctx);
    // explicit (contains Spectat) but registrations.real does not contain it -> Other => 0 arm
    expect(v.classification).toBe("NOOP_OR_DROPPED");
  });

  test("STATE_ONLY: explicit-other typed route records state without traced outbound; shadow-noop does not override real route", () => {
    expect(classifyRpc("ShooterPlayerController", "ServerShortTimeout", ctx).classification).toBe("STATE_ONLY");
    // ServerSetRunning: real ShooterCharacter route wins over dino noop shadow.
    // Category is Other (no dispatcher substring), explicit? starts_with ServerMove? no; typed real but not explicit -> Other=>0? Real router intercepts before StockServerRpc, so verdict must not be NOOP.
    const v = classifyRpc("ShooterCharacter", "ServerSetRunning", ctx);
    expect(v.classification).not.toBe("NOOP_OR_DROPPED");
  });

  test("LIVE_WIRED: matched arm with arg extraction + outbound push; pre-dispatch; Bp runtime branch", () => {
    expect(classifyRpc("ShooterPlayerController", "ServerSplitItemStack", ctx).classification).toBe("LIVE_WIRED");
    expect(classifyRpc("ShooterPlayerState", "ServerRequestMySpawnPoints", ctx).classification).toBe("LIVE_WIRED");
    expect(classifyRpc("ShooterPlayerController", "ServerMultiUse", ctx).classification).toBe("LIVE_WIRED");
    expect(classifyRpc("ShooterPlayerController", "ServerStartWeaponFire", ctx).classification).toBe("LIVE_WIRED");
  });

  test("LIVE_WIRED via PendingRpc evidence: registration reads args, runtime arm sends outbound", () => {
    expect(ctx.pendingRpcLive.has("ServerWidgetChat")).toBe(true);
    const v = classifyRpc("ShooterPlayerController", "ServerWidgetChat", synthCtx(["ServerWidgetChat"]));
    expect(v.classification).toBe("LIVE_WIRED");
    expect(v.evidence[0]).toContain("PendingRpc");
    expect(extractPendingRpcLiveNames("", SYNTH_RUNTIME).size).toBe(0);
  });

  test("deferred replies need the live batch, pending value and actual send", () => {
    const src = `
      self.process_rpc_batch(pending_rpcs, now)?;
      PendingRpc::ServerWidgetChat { text } => { p.prediction.pending_adjustment = Some(text); }
      fn process_rpc_batch() {
        self.dispatch_rpc_batch(rpcs, now)?;
        self.send_movement_replies();
      }
      fn dispatch_rpc_batch() { self.dispatch_pending_rpc(rpc, now)?; }
      fn send_movement_replies() {
        send_client_adjustment(net, cid, actor, component, &mut player.prediction);
      }
      fn send_client_adjustment() {
        if !(0.0 < data.pending_adjustment.time_stamp) { return; }
        net.send_subobject_client_rpc(actor, component);
        data.pending_adjustment.time_stamp = 0.0;
      }`;
    const traced = (s:string) => extractPendingRpcLiveNames(SYNTH_NET_BRIDGE, s).has("ServerWidgetChat");
    expect(traced(src)).toBe(true);
    for (const token of ["self.process_rpc_batch", "self.dispatch_rpc_batch", "self.dispatch_pending_rpc",
        "self.send_movement_replies", "Some(text)", "send_client_adjustment(net", "&mut player.prediction",
        "0.0 < data", "send_subobject_client_rpc", "time_stamp = 0.0"])
      expect(traced(src.replace(token, "removed"))).toBe(false);
    expect(traced(src.replace("self.send_movement_replies();", "")
      .replace("self.dispatch_rpc_batch", "self.send_movement_replies(); self.dispatch_rpc_batch"))).toBe(false);
  });

  test("LIVE_WIRED via world-tools evidence only when arm mutates+emits and runtime helper sends; silent arm stays dropped", () => {
    const wtCtx = synthCtx(["ServerWidgetHonk", "ServerWidgetSilent"], SYNTH_WORLD_TOOLS, SYNTH_RUNTIME_WT);
    const handlers = extractWorldToolsHandlers(SYNTH_WORLD_TOOLS);
    expect(handlers.get("ServerWidgetHonk")?.mutates).toBe(true);
    expect(handlers.get("ServerWidgetHonk")?.emitsEvent).toBe(true);
    expect(handlers.get("ServerWidgetHonk")?.usesArgs).toBe(true);
    expect(handlers.get("ServerWidgetSilent")?.emitsEvent).toBe(false);
    const rt = extractWorldToolsRuntime(SYNTH_RUNTIME_WT);
    expect(rt.names.has("ServerWidgetHonk")).toBe(true);
    expect(rt.usesArgs).toBe(true);
    expect(rt.outbound).toBe(true);

    const live = classifyRpc("ShooterPlayerController", "ServerWidgetHonk", wtCtx);
    expect(live.classification).toBe("LIVE_WIRED");
    expect(live.evidence[0]).toContain("rpc_world_tools.rs");
    expect(classifyRpc("ShooterPlayerController", "ServerWidgetSilent", wtCtx).classification).toBe("NOOP_OR_DROPPED");

    // Without the runtime helper emission the same arm degrades to STATE_ONLY.
    const noRt = synthCtx(["ServerWidgetHonk"], SYNTH_WORLD_TOOLS, SYNTH_RUNTIME);
    expect(classifyRpc("ShooterPlayerController", "ServerWidgetHonk", noRt).classification).toBe("STATE_ONLY");
  });

  test("HARDCODED_STUB: CraftItem via survival_recipe_for", () => {
    const v = classifyRpc("ShooterPlayerController", "ServerCraftItem", ctx);
    expect(v.classification).toBe("HARDCODED_STUB");
    expect(v.evidence[0]).toContain("survival_recipe_for");
  });

  test("registrations: loop-array noops extracted, real wins over shadow noop", () => {
    const regs = extractRegistrations(SYNTH_NET_BRIDGE);
    expect(regs.noop.has("ServerUpdateLevelVisibility")).toBe(true);
    expect(regs.noop.has("ServerCheckClientPossession")).toBe(true);
    expect(regs.noop.has("ServerRestartPlayer")).toBe(true);
    expect(regs.real.has("ServerSetRunning")).toBe(true);
    expect(regs.noop.has("ServerSetRunning")).toBe(false);
    expect(regs.real.has("ServerShortTimeout")).toBe(true);
  });

  test("tuple and simple route loops keep their names scoped to the registration", () => {
    const regs = extractRegistrations([
      'for (name, paired) in [("ServerA", true), ("ServerB", false)] {',
      '  router.register("Pawn", name, |ctx, args| { log("ServerUnrelated"); Ok(()) }); }',
      'for name in ["ServerC"] { router.register("Pawn", name, |_ctx, _args| Ok(())); }',
    ].join("\n"));
    expect([...regs.real]).toEqual(["ServerA", "ServerB"]);
    expect([...regs.noop]).toEqual(["ServerC"]);
  });

  test("explicit-other parsing: names, prefixes, contains", () => {
    const ex = parseExplicitOther(SYNTH_NET_BRIDGE);
    expect(ex.names.has("ServerShortTimeout")).toBe(true);
    expect(ex.prefixes).toContain("ServerMove");
    expect(ex.contains).toContain("Spectat");
  });

  test("category arms: tokens/usesArgs/pushesOutbound extracted; pre-dispatch names", () => {
    const arms = extractCategoryArms(SYNTH_NET_BRIDGE);
    expect(arms.get("Inventory")?.tokens).toContain("SplitItem");
    expect(arms.get("Inventory")?.usesArgs).toBe(true);
    expect(arms.get("Inventory")?.pushesOutbound).toBe(true);
    expect(arms.get("Other")?.body.trim().startsWith("0,")).toBe(true);
    expect(extractPreDispatchNames(SYNTH_NET_BRIDGE).has("ServerRequestMySpawnPoints")).toBe(true);
  });

  test("external test module declarations do not hide later production writes", () => {
    const writes = scanPropWrites([{file:"bridge.rs",text:[
      "#[cfg(test)]", "mod separate_tests;",
      'net.set_actor_property(g, "Health", hp);',
      "#[cfg(test)]", 'mod tests { net.set_actor_property(g, "Fake", hp); }',
    ].join("\n")}]);
    expect(writes.get("Health")?.dynamic).toBe(1);
    expect(writes.has("Fake")).toBe(false);
  });

  test("prop writes: dynamic vs constant-only, test-module sites excluded", () => {
    const files: SourceFile[] = [
      {
        file: "games/evolved/ark-server/src/a.rs",
        text: [
          `self.set_actor_property(g, "Health", PropValue::Float(cur_hp));`,
          `self.set_actor_property(g, "Torpor", PropValue::Float(0.0));`,
          `self.set_subobject_property(g, s, "bIsActive", PropValue::Bool(true));`,
          `#[cfg(test)]`,
          `mod tests { fn t() { self.set_actor_property(g, "Health", PropValue::Float(0.0)); } }`,
        ].join("\n"),
      },
    ];
    const writes = scanPropWrites(files);
    expect(writes.get("Health")?.dynamic).toBe(1);
    expect(writes.get("Health")?.constantSites.length).toBe(0);
    expect(writes.get("Torpor")?.dynamic).toBe(0);
    expect(writes.get("Torpor")?.constantSites.length).toBe(1);
  });

  test("inline property tuple loops require a write through the loop variable", () => {
    const writes = scanPropWrites([{file:"bridge.rs",text:[
      'for (field, value) in [("Health", hp), ("Weight", carried)] { net.set_actor_property(pawn, field, value); }',
      'for (field, value) in [("Ignored", hp)] { net.set_actor_property(pawn, "Other", value); }',
    ].join("\n")}]);
    expect(writes.get("Health")?.dynamic).toBe(1);
    expect(writes.get("Weight")?.dynamic).toBe(1);
    expect(writes.has("Ignored")).toBe(false);
  });

  test("prop writes: const name-array tables and format! dynamic names credited", () => {
    const files: SourceFile[] = [
      {
        file: "games/evolved/ark-server/src/b.rs",
        text: [
          `const GLOBAL_CUR_NAMES: [&str; 3] = ["ReplicatedGlobalCurrentStatusValues", "ReplicatedGlobalCurrentStatusValues[1]", "ReplicatedGlobalCurrentStatusValues[2]"];`,
          `for idx in 0..3 { self.set_subobject_property(g, s, GLOBAL_CUR_NAMES[idx], PropValue::Float(v)); }`,
          `for idx in 0..12 { let suffix = if idx == 0 { String::new() } else { format!("[{idx}]") }; self.set_subobject_property(g, s, &format!("MaxStatusValues{suffix}"), PropValue::Float(m)); }`,
        ].join("\n"),
      },
    ];
    const writes = scanPropWrites(files);
    expect(writes.get("ReplicatedGlobalCurrentStatusValues")?.dynamic).toBe(1);
    expect(writes.get("ReplicatedGlobalCurrentStatusValues[1]")?.dynamic).toBe(1);
    expect(writes.get("ReplicatedGlobalCurrentStatusValues[2]")?.dynamic).toBe(1);
    expect(writes.get("MaxStatusValues")?.dynamic).toBe(1);
  });

  test("prop writes: helper-tuple loop into set_actor_property credited", () => {
    const files: SourceFile[] = [
      {
        file: "games/evolved/ark-server/src/helper.rs",
        text: `pub fn init_props(rules: &Rules) -> Vec<(&'static str, PropValue)> { let mut out = Vec::new(); out.push(("DayCycleSpeedScale", PropValue::Float(rules.x))); out.push(("bServerHardcore", PropValue::Bool(rules.y))); out }`,
      },
      {
        file: "games/evolved/ark-server/src/bridge.rs",
        text: `for (name, value) in crate::helper::init_props(rules) { self.udp.net.set_actor_property(g, name, value); }`,
      },
    ];
    const writes = scanPropWrites(files);
    expect(writes.get("DayCycleSpeedScale")?.dynamic).toBe(1);
    expect(writes.get("bServerHardcore")?.dynamic).toBe(1);
  });

  test("attach sites: test files and cfg(test) modules excluded", () => {
    const files: SourceFile[] = [
      {
        file: "games/evolved/ark-server/src/a.rs",
        text: `self.udp.net.attach_subobject(g, "CharacterMovementComponent", cls, "CharMoveComp", true);`,
      },
      {
        file: "games/evolved/ark-server/src/tests.rs",
        text: `world.spawn_component(d, "DinoCharacterStatusComponent_BP_Dodo_C", "MyCharacterStatusComponent");`,
      },
      {
        file: "games/evolved/ark-server/src/b.rs",
        text: [
          `self.udp.net.attach_subobject(g, "PrimalInventoryComponent", cls, "PrimalInventory1", true);`,
          `#[cfg(test)]`,
          `mod tests { fn t() { x.attach_subobject(g, "MyCharacterStatusComponent", c, "n", true); } }`,
        ].join("\n"),
      },
    ];
    const sites = scanAttachSites(files);
    expect(sites.some((s) => s.argsText.includes("MyCharacterStatusComponent"))).toBe(false);
    expect(sites.some((s) => s.argsText.includes("CharMoveComp"))).toBe(true);
  });
});

describe("server-ledger real source mirrors", () => {
  test("classifyServerRpcName keywords all appear in real classify_server_rpc", () => {
    const body = NET_BRIDGE.slice(NET_BRIDGE.indexOf("pub fn classify_server_rpc"), NET_BRIDGE.indexOf("pub fn stock_server_rpc_names"));
    for (const kw of ["MultiUse", "NetExec", "DataSetRPC", "Tribe", "Alliance", "CheckCheatsPassword", "ServerExec", "Dino", "Whistle", "ServerCall", "Cryopod", "Inventory", "Craft", "Equip", "TransferAll", "Structure", "Ballista", "RequestSetPin", "Weapon", "StartFire", "Suicide", "Respawn", "LevelUp", "Grapple"]) {
      expect(body).toContain(kw);
    }
  });

  test("real net_bridge has zero empty-closure noop registrations", () => {
    expect(NET_BRIDGE).toContain("ServerRpcCategory::Other => 0");
    const regs = extractRegistrations(NET_BRIDGE);
    expect(regs.noop.size).toBe(0);
    expect(regs.real.has("ServerMove")).toBe(true);
  });
});

describe("server-ledger real-repo smoke", () => {
  test("builds a ledger with honest gaps (layouts denominator, PDB-independent)", () => {
    const ledger = buildLedger({ usePdb: false });
    expect(ledger.denominatorSource).toBe("layouts");
    expect(ledger.totalServerRpcs).toBeGreaterThanOrEqual(246);
    const sum = Object.values(ledger.counts).reduce((a, b) => a + b, 0);
    expect(sum).toBe(ledger.totalServerRpcs);

    const byName = new Map(ledger.rpcs.map((r) => [r.name, r]));
    // Convert-Once Wave 2 Track C: the former Other=>0 world-tools families
    // are dispatched through rpc_world_tools.rs + runtime.rs stock dispatch.
    expect(byName.get("ServerToggleAILogging")?.classification).toBe("LIVE_WIRED");
    expect(byName.get("ServerActivate")?.classification).toBe("LIVE_WIRED");
    expect(byName.get("ServerSendNextChunk")?.classification).toBe("LIVE_WIRED");
    expect(byName.get("ServerCharacterUploadWithItems_FinishAndCreateCharacter")?.classification).toBe("LIVE_WIRED");
    expect(byName.get("ServerRequestHexagonTrade")?.classification).toBe("LIVE_WIRED");
    expect(byName.get("Server_FireAbilityA")?.classification).toBe("LIVE_WIRED");
    expect(byName.get("ServerRequestCreateNewPlayer")?.classification).toBe("LIVE_WIRED");
    expect(byName.get("ServerSetSupressAdminIcon")?.classification).toBe("LIVE_WIRED");
    // Layouts-only denominator carries only a handful of non-PDB aliases; PDB
    // denominator (338) hits 0 NOOP_OR_DROPPED.
    for (const name of ["ServerMove", "ServerMoveDual", "ServerMoveWithRotation", "ServerMoveDualWithRotation"]) {
      expect(byName.get(name)?.classification).toBe("LIVE_WIRED");
    }
    expect(ledger.counts.NOOP_OR_DROPPED).toBeLessThanOrEqual(5);
    expect(byName.get("ServerUpdateLevelVisibility")?.classification).toBe("LIVE_WIRED");
    expect(byName.get("ServerStopWeaponFire")?.classification).toBe("LIVE_WIRED");
    // Live routes are not inflated to 100%.
    expect(ledger.counts.LIVE_WIRED).toBeGreaterThan(0);
    expect(ledger.counts.LIVE_WIRED).toBeLessThan(ledger.totalServerRpcs);

    // Replicated: DayCycleManager's class-specific field (bIsRaining) is wired since Stage 149-D.
    const dcm = ledger.replicated.classes.find((c) => c.cls === "DayCycleManager");
    expect(dcm).toBeDefined();
    expect(dcm!.specificFields).toBeGreaterThanOrEqual(1);
    expect(dcm!.specificWritten).toBeGreaterThanOrEqual(1);
    expect(dcm!.unwrittenSpecific).not.toContain("bIsRaining");

    // Critical gaps closed in Stage 149-D stay closed (no regressions).
    const crit = ledger.replicated.neverAttachedCritical.map((c) => `${c.cls}::${c.token}`);
    expect(crit).not.toContain("PrimalDinoCharacter::MyCharacterStatusComponent");
    expect(crit).not.toContain("ShooterPlayerState::EngramItemBlueprints");
    expect(crit).not.toContain("DayCycleManager::bIsRaining");

    const board = formatScoreboard(ledger, {});
    expect(board).toContain("MISSING_FROM_LAYOUT");
    expect(board).toContain("LIVE_WIRED");

    // Every unwritten specific field carries a decompile/capture-backed
    // classification; a new layout field without one fails here (and in main()).
    const fc = ledger.replicated.fieldClassification;
    expect(fc.unclassified).toEqual([]);
    const unwrittenTotal = ledger.replicated.classes.reduce((a, c) => a + c.unwrittenSpecific.length, 0);
    const classifiedTotal = Object.values(fc.byClass).reduce((a, b) => a + b, 0);
    expect(classifiedTotal).toBe(unwrittenTotal);
    expect(fc.realMissing.length).toBe(fc.byClass.REAL_MISSING);
    expect(board).toContain("field classification");
    expect(board).toContain("REAL_MISSING by owner");
  });

  test("PDB denominator when available tracks real PDB classes and ShooterWeapon::ServerStartFire in layouts", () => {
    const withPdb = buildLedger({ usePdb: true });
    if (withPdb.denominatorSource !== "pdb") {
      // Linux CI without ShooterGame.pdb: layouts fallback already asserted above.
      expect(withPdb.denominatorSource).toBe("layouts");
      return;
    }
    expect(withPdb.totalServerRpcs).toBeGreaterThan(300);
    // Stage 149-C added ShooterWeapon RPCs into layouts so ServerStartFire is no longer MISSING_FROM_LAYOUT.
    const startFire = withPdb.rpcs.find((r) => r.name === "ServerStartFire" && r.cls === "ShooterWeapon");
    expect(startFire).toBeDefined();
    expect(startFire!.classification).not.toBe("MISSING_FROM_LAYOUT");
    expect(withPdb.pdbClientMulticastRpcs).toBeGreaterThan(200);
    expect(withPdb.replicated.pdbReplicatedClasses.length).toBeGreaterThan(50);
  }, 30000);

  test("gen_replicated_classes.rs closes every PDB replicated class missing from layouts", () => {
    const genSrc = readFileSync(join(REPO, "games", "evolved", "ark-server-net", "src", "gen_layouts.rs"), "utf8");
    const replicatedSrc = readFileSync(
      join(REPO, "games", "evolved", "ark-server-net", "src", "gen_replicated_classes.rs"),
      "utf8",
    );
    const genFields = parseGenFields(genSrc, replicatedSrc);
    for (const cls of [
      "PrimalStructureDoor",
      "PrimalStructureWaterPipe",
      "PrimalStructureSign",
      "PrimalStructureBearTrap",
      "PrimalStructureItemContainer_CropPlot",
      "ShooterProjectile",
      "StructurePaintingComponent",
    ]) {
      expect(genFields.has(cls)).toBe(true);
    }
    expect(genFields.get("PrimalStructureDoor")).toContain("DoorOpenState");
    expect(genFields.get("StructurePaintingComponent")).toContain("UniquePaintingId");

    const withPdb = buildLedger({ usePdb: true });
    if (withPdb.denominatorSource !== "pdb") return;
    expect(withPdb.replicated.pdbReplicatedClasses.length).toBeGreaterThanOrEqual(84); // a floor: more symbols is fine
    expect(withPdb.replicated.pdbClassesMissingFromLayouts).toEqual([]);
  }, 30000);

  test("buildLedgerFromInputs: synthetic denominator drives MISSING_FROM_LAYOUT", () => {
    const repCmds: RepCmd[] = [
      { cls: "DayCycleManager", handle: 17, name: "bIsRaining", prop_class: "BoolProperty", detail: "-", array_inner_class: "-", array_inner_detail: "-" },
    ];
    const ledger = buildLedgerFromInputs({
      effectiveRpcs: [rpc("ShooterPlayerController", "ServerSplitItemStack")],
      repCmds,
      genFields: new Map(),
      denominator: [
        { cls: "ShooterWeapon", name: "ServerStartFire" },
        { cls: "ShooterPlayerController", name: "ServerSplitItemStack" },
      ],
      clientMulticastCount: 12,
      rpcClasses: 2,
      pdbReplicatedClasses: ["DayCycleManager", "DroppedItem"],
      netBridgeSrc: SYNTH_NET_BRIDGE,
      runtimeSrc: SYNTH_RUNTIME,
      serverFiles: [{ file: "games/evolved/ark-server/src/net_bridge.rs", text: SYNTH_NET_BRIDGE }],
      netFiles: [],
    });
    expect(ledger.denominatorSource).toBe("pdb");
    expect(ledger.counts.MISSING_FROM_LAYOUT).toBe(1);
    expect(ledger.replicated.pdbClassesMissingFromLayouts).toContain("DroppedItem");
  });
});

describe("moduleTreeSource", () => {
  test("follows declared submodules at any depth, including pub ones, and skips test modules", () => {
    const files: SourceFile[] = [
      { file: "src/a.rs", text: "mod b;\npub(crate) mod c;\n#[cfg(test)]\nmod t;\nfn a() {}" },
      { file: "src/a/b.rs", text: "pub mod d;\nfn b() {}" },
      { file: "src/a/b/d.rs", text: "fn d() {}" },
      { file: "src/a/c/mod.rs", text: "fn c() {}" },
      { file: "src/a/t.rs", text: "fn t() {}" },
      { file: "src/other.rs", text: "fn other() {}" },
    ];
    const src = moduleTreeSource(files, "src/a.rs");
    for (const name of ["fn a", "fn b", "fn d", "fn c"]) expect(src).toContain(name);
    expect(src).not.toContain("fn t");
    expect(src).not.toContain("fn other");
  });
});
