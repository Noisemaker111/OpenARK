// Scenario (a): Dino collision — spawn a possessed player pawn + tamed Rex & Bronto, sweep
// the player pawn into core body vs tail using real UE4 PhysX capsule sweep
// (`AActor::K2_SetActorLocation(bSweep=true)`), proving the new `dino_collision` server lib
// blocks on core bodies and passes through tails.
import type { ObjRef, Vec3 } from "../rpc.ts";
import type { SimScenarioContext, SimScenarioResult } from "../runner.ts";

const PC_CLASS = "/Game/PrimalEarth/CoreBlueprints/PlayerControllerBlueprint.PlayerControllerBlueprint_C";
const PLAYER_PAWN_CLASS = "/Game/PrimalEarth/CoreBlueprints/PlayerPawnTest_Male.PlayerPawnTest_Male_C";
const REX_CLASS = "/Game/PrimalEarth/Dinos/Rex/Rex_Character_BP.Rex_Character_BP_C";
const BRONTO_CLASS = "/Game/PrimalEarth/Dinos/Sauropod/Sauropod_Character_BP.Sauropod_Character_BP_C";

const TEST_ORIGIN: Vec3 = [0, 0, 22_000];

function dist3(a: Vec3, b: Vec3): number {
  return Math.hypot(a[0] - b[0], a[1] - b[1], a[2] - b[2]);
}

function roundVec3(v: Vec3): Vec3 {
  return [Math.round(v[0] * 10) / 10, Math.round(v[1] * 10) / 10, Math.round(v[2] * 10) / 10];
}

interface DinoPushMetrics {
  species: string;
  actor: string;
  bodyBone: string;
  tailBone: string;
  bodyPos: Vec3;
  tailPos: Vec3;
  bodySweepBlocked: boolean;
  bodyShortfallCm: number;
  bodyStoppedAt: Vec3;
  tailSweepBlocked: boolean;
  tailShortfallCm: number;
  tailBodiesFlagged: number;
  coreBodiesFlagged: number;
}

async function pickBodyAndTailBones(
  ctx: SimScenarioContext,
  dinoPtr: string,
): Promise<{ bodyBone: string; tailBone: string; tailFlagged: number; coreFlagged: number }> {
  const len = Math.min(Number(await ctx.client.getProp(dinoPtr, "Mesh.SkeletalMesh.PhysicsAsset.BodySetup.length")), 64);
  const paths: string[] = [];
  for (let i = 0; i < len; i++) {
    paths.push(`Mesh.SkeletalMesh.PhysicsAsset.BodySetup[${i}].BoneName`);
    paths.push(`Mesh.SkeletalMesh.PhysicsAsset.BodySetup[${i}].bUsesSkelCustomIgnore`);
  }
  const vals = await ctx.client.getProps<Record<string, unknown>>(dinoPtr, paths);

  let tailFlagged = 0;
  let coreFlagged = 0;
  const tailCandidates: string[] = [];
  const bodyCandidates: string[] = [];

  for (let i = 0; i < len; i++) {
    const bone = String(vals[`Mesh.SkeletalMesh.PhysicsAsset.BodySetup[${i}].BoneName`] ?? "");
    const flagged = Boolean(vals[`Mesh.SkeletalMesh.PhysicsAsset.BodySetup[${i}].bUsesSkelCustomIgnore`]);
    const lower = bone.toLowerCase();
    const isTail = lower.includes("tail") && !lower.includes("detail");
    if (isTail) {
      tailCandidates.push(bone);
      if (flagged) tailFlagged++;
    } else if (/spine|chest|torso|rib|pelvis|hip/i.test(bone)) {
      bodyCandidates.push(bone);
      if (flagged) coreFlagged++;
    }
  }

  const spineFirst = bodyCandidates.find((b) => /spine|chest|torso|rib/i.test(b));
  const bodyBone = spineFirst ?? bodyCandidates[Math.floor(bodyCandidates.length / 2)] ?? "Cnt_Spine_002_JNT_SKL";
  const tailBone = tailCandidates[Math.floor(tailCandidates.length * 0.65)] ?? tailCandidates[0] ?? "Cnt_Tail_004_JNT_SKL";
  return { bodyBone, tailBone, tailFlagged, coreFlagged };
}

async function testDinoCollision(
  ctx: SimScenarioContext,
  pawnPtr: string,
  species: string,
  classPath: string,
  spawnAt: Vec3,
): Promise<DinoPushMetrics> {
  const dino = await ctx.step(`spawn_${species}`, async () => {
    const sp = await ctx.client.spawn(classPath, { location: spawnAt, rotation: [0, 0, 0] });
    ctx.cleanup(async () => {
      await ctx.client.destroy(sp.actor);
    });
    return sp;
  });

  await ctx.step(`tame_and_enable_mesh_physics_${species}`, async () => {
    await ctx.client.setProp(dino.actor, "TargetingTeam", 50_001);
    await ctx.client.setProp(dino.actor, "bPreventStasis", true);
    await ctx.client.setProp(dino.actor, "bForceAlwaysUpdateMeshAndCollision", true);
    await ctx.client.setProp(dino.actor, "CharacterMovement.GravityScale", 0);
    await ctx.client.setProp(dino.actor, "CharacterMovement.MovementMode", 5);
    await ctx.client.setProp(dino.actor, "CharacterMovement.MaxFlySpeed", 0);
    await ctx.client.setProp(dino.actor, "CharacterMovement.MaxWalkSpeed", 0);
    const mesh = await ctx.client.getProp<ObjRef>(dino.actor, "Mesh");
    await ctx.client.setProp(mesh.ptr, "bForceDisablePhysicsOnDediServer", false);
    await ctx.client.setProp(mesh.ptr, "bPhysicsRequiredOnDediServer", true);
    await ctx.client.setProp(mesh.ptr, "bEnablePhysicsOnDedicatedServer", true);
    await ctx.client.setProp(mesh.ptr, "bAlwaysForceUpdateKinematicsOnDedicatedServer", true);
    await ctx.client.setProp(mesh.ptr, "bAlwaysCreatePhysicsState", true);
    await ctx.client.setProp(mesh.ptr, "bOnlyTickWhenRenderedDontDisableOnDedicatedServer", true);
    await ctx.client.callUFunc(mesh.ptr, "SetCollisionEnabled", [1]); // stock DinoPawnMesh QueryOnly
    await ctx.client.callUFunc(mesh.ptr, "ReregisterComponent", []);
    await ctx.client.callUFunc(dino.actor, "ForceMeshRelevant", []);
    await ctx.client.callUFunc(dino.actor, "StartForceSkelUpdate", [5.0, false]);
    // Wait for livemods::dino_collision's 100ms sweep + skeletal PhysX kinematic pose update.
    await ctx.client.stepTicks({ seconds: 1.0 });
  });

  const { bodyBone, tailBone, tailFlagged, coreFlagged } = await ctx.step(`inspect_bones_${species}`, () =>
    pickBodyAndTailBones(ctx, dino.actor),
  );

  const [bodyPos, tailPos] = await ctx.step(`read_bone_positions_${species}`, async () => {
    const b = await ctx.client.boneWorld(dino.actor, bodyBone);
    const t = await ctx.client.boneWorld(dino.actor, tailBone);
    return [b, t] as [Vec3, Vec3];
  });

  // Sweep horizontally perpendicular to the dino's body->tail axis so the pawn crosses cleanly through each bone.
  const dx = bodyPos[0] - tailPos[0];
  const dy = bodyPos[1] - tailPos[1];
  const axisLen = Math.hypot(dx, dy) || 1;
  const px = -dy / axisLen;
  const py = dx / axisLen;

  const bodySweep = await ctx.step(`push_into_body_${species}`, async () => {
    const halfSpan = 800;
    const start: Vec3 = [bodyPos[0] + px * halfSpan, bodyPos[1] + py * halfSpan, bodyPos[2]];
    const goal: Vec3 = [bodyPos[0] - px * halfSpan, bodyPos[1] - py * halfSpan, bodyPos[2]];
    await ctx.client.teleport(pawnPtr, start);
    const res = await ctx.client.moveActor(pawnPtr, goal, { sweep: true });
    const after = res.after ?? start;
    const shortfall = dist3(after, goal);
    return { after, shortfall, blocked: shortfall > 100 };
  });

  const tailSweep = await ctx.step(`push_into_tail_${species}`, async () => {
    const halfSpan = 500;
    const start: Vec3 = [tailPos[0] + px * halfSpan, tailPos[1] + py * halfSpan, tailPos[2]];
    const goal: Vec3 = [tailPos[0] - px * halfSpan, tailPos[1] - py * halfSpan, tailPos[2]];
    await ctx.client.teleport(pawnPtr, start);
    const res = await ctx.client.moveActor(pawnPtr, goal, { sweep: true });
    const after = res.after ?? start;
    const shortfall = dist3(after, goal);
    return { after, shortfall, blocked: shortfall > 10 };
  });

  await ctx.client.destroy(dino.actor);

  return {
    species,
    actor: dino.name,
    bodyBone,
    tailBone,
    bodyPos: roundVec3(bodyPos),
    tailPos: roundVec3(tailPos),
    bodySweepBlocked: bodySweep.blocked,
    bodyShortfallCm: Math.round(bodySweep.shortfall * 10) / 10,
    bodyStoppedAt: roundVec3(bodySweep.after),
    tailSweepBlocked: tailSweep.blocked,
    tailShortfallCm: Math.round(tailSweep.shortfall * 10) / 10,
    tailBodiesFlagged: tailFlagged,
    coreBodiesFlagged: coreFlagged,
  };
}

export async function run(ctx: SimScenarioContext): Promise<SimScenarioResult> {
  const info = await ctx.step("check_dino_collision_lib", async () => {
    const p = await ctx.client.ping();
    if (!p.livemods_chain) {
      throw new Error(`livemods (dino_collision) not chained on server: ${p.livemods_chain_error ?? "none"}`);
    }
    const ignores = (await ctx.client.getProp<number[]>("gamedata", "SkeletalPhysCustomBodyAdditionalIgnores")) ?? [];
    return { chain: p.livemods_chain, ignores, hasPlayerPawnIgnore: ignores.includes(11) };
  });

  const pawn = await ctx.step("spawn_possessed_player_pawn", async () => {
    const pc = await ctx.client.spawn(PC_CLASS, { location: [TEST_ORIGIN[0], TEST_ORIGIN[1] + 1200, TEST_ORIGIN[2]] });
    ctx.cleanup(async () => {
      await ctx.client.destroy(pc.actor);
    });
    const sp = await ctx.client.spawn(PLAYER_PAWN_CLASS, { location: [TEST_ORIGIN[0], TEST_ORIGIN[1] + 1200, TEST_ORIGIN[2]] });
    ctx.cleanup(async () => {
      await ctx.client.destroy(sp.actor);
    });
    await ctx.client.callUFunc(pc.actor, "Possess", [sp.actor]);
    await ctx.client.setProp(sp.actor, "CharacterMovement.GravityScale", 0);
    await ctx.client.setProp(sp.actor, "CharacterMovement.MovementMode", 5);
    await ctx.client.stepTicks({ ticks: 2 });
    return sp;
  });

  const rex = await testDinoCollision(ctx, pawn.actor, "rex", REX_CLASS, TEST_ORIGIN);
  const bronto = await testDinoCollision(ctx, pawn.actor, "bronto", BRONTO_CLASS, [TEST_ORIGIN[0] + 3500, TEST_ORIGIN[1], TEST_ORIGIN[2]]);

  const pass =
    info.hasPlayerPawnIgnore &&
    rex.bodySweepBlocked &&
    !rex.tailSweepBlocked &&
    rex.tailBodiesFlagged > 0 &&
    bronto.bodySweepBlocked &&
    !bronto.tailSweepBlocked &&
    bronto.tailBodiesFlagged > 0;

  return {
    name: "collision (tamed Rex + Bronto body blocks, tail passes)",
    pass,
    metrics: {
      livemods_chain: info.chain,
      pgd_custom_ignores: info.ignores,
      rex,
      bronto,
    },
    notes: pass
      ? [
          `Rex (${rex.bodyBone} vs ${rex.tailBone}): body blocked (${rex.bodyShortfallCm} cm shortfall), tail passed (${rex.tailShortfallCm} cm shortfall, ${rex.tailBodiesFlagged} tail bodies flagged)`,
          `Bronto (${bronto.bodyBone} vs ${bronto.tailBone}): body blocked (${bronto.bodyShortfallCm} cm shortfall), tail passed (${bronto.tailShortfallCm} cm shortfall, ${bronto.tailBodiesFlagged} tail bodies flagged)`,
        ]
      : ["Expected body blocked and tail pass-through on both Rex and Bronto"],
  };
}
