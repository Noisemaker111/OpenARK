// Exact server-binary-verified formulas for ARK server settings.
// Every formula here matches ShooterGameServer's decompiled C++ code and cooked .uasset defaults,
// and mirrors ark-render/crates/ark-ui/src/settings_math.rs (verified by shared golden vectors).

// === Constants from ShooterGameServer.pdb + cooked .uasset files ===
export const FALL_BASE_MAX_SAFE_SPEED_CM_S = 1130.0; // PlayerPawnTest.uasset (overrides APrimalCharacter C++ 1200.0)
export const FALL_DAMAGE_MULTIPLIER = 170.0; // PlayerPawnTest.uasset (overrides APrimalCharacter C++ 165.0)
export const GRAVITY_CM_S2 = 980.0; // UPhysicsSettings::DefaultGravityZ = -980.0
export const TERMINAL_VELOCITY_CM_S = 4000.0; // DefaultEngine.ini: DefaultTerminalVelocity=4000.0
export const WALL_HEIGHT_M = 3.0; // 1 ARK wall = 300 cm = 3.0 m
export const FOUNDATION_SIZE_M = 3.0; // 1 ARK foundation = 300 cm = 3.0 m

// Terminal velocity height = 4000^2 / (2 * 980 * 100) = 81.6327 m
export const TERMINAL_VELOCITY_HEIGHT_M = (TERMINAL_VELOCITY_CM_S * TERMINAL_VELOCITY_CM_S) / (2 * GRAVITY_CM_S2 * 100);
// Safe threshold >= terminal velocity => 0 fall damage from any height
export const FALL_ZERO_DAMAGE_MULT = TERMINAL_VELOCITY_CM_S / FALL_BASE_MAX_SAFE_SPEED_CM_S; // ~3.5398

// Resource replenish defaults from cooked HarvestComponents + UPrimalHarvestingComponent ctor:
// FAttachedInstancedHarvestingElement::Deplete multiplies BaseMin/BaseMax by 0.5 * ResourcesRespawnPeriodMultiplier.
export interface ResourceNodeSpec {
  id: "tree" | "rock" | "metal" | "bush";
  label: string;
  coreRadiusM: number; // MinStructureDistanceReplenishing (cm / 100)
  nonCoreRadiusM: number; // MinNonCoreStructureDistanceReplenishing (540 cm = 5.4 m)
  playerRadiusM: number; // MinPlayerDistanceReplenishing (cm / 100)
  respawnMinMinutes: number; // 0.5 * BaseMinTimeAfterDepletionReplenishing / 60
  respawnMaxMinutes: number; // 0.5 * BaseMaxTimeAfterDepletionReplenishing / 60
}

export const RESOURCE_NODE_SPECS: readonly ResourceNodeSpec[] = [
  {
    id: "tree",
    label: "Trees",
    coreRadiusM: 50.0, // AttackHarvestComponent_Base: 5000 cm
    nonCoreRadiusM: 5.4, // UPrimalHarvestingComponent: 540 cm
    playerRadiusM: 90.0, // AttackHarvestComponent_Base: 9000 cm
    respawnMinMinutes: (8000 * 0.5) / 60, // 66.67 min (WoodHarvestComponent)
    respawnMaxMinutes: (14000 * 0.5) / 60, // 116.67 min
  },
  {
    id: "rock",
    label: "Rocks & Stone",
    coreRadiusM: 50.0, // AttackHarvestComponent_Base: 5000 cm
    nonCoreRadiusM: 5.4,
    playerRadiusM: 90.0,
    respawnMinMinutes: (9000 * 0.5) / 60, // 75.0 min (StoneHarvestComponent)
    respawnMaxMinutes: (18000 * 0.5) / 60, // 150.0 min
  },
  {
    id: "metal",
    label: "Metal & Crystal",
    coreRadiusM: 30.0, // MetalHarvestComponent: 3000 cm
    nonCoreRadiusM: 5.4,
    playerRadiusM: 40.0, // MetalHarvestComponent: 4000 cm
    respawnMinMinutes: (18000 * 0.5) / 60, // 150.0 min (AttackHarvestComponent_Base)
    respawnMaxMinutes: (36000 * 0.5) / 60, // 300.0 min
  },
  {
    id: "bush",
    label: "Bushes & Fiber",
    coreRadiusM: 30.0, // SeedHarvestComponent: 3000 cm
    nonCoreRadiusM: 5.4,
    playerRadiusM: 100.0, // SeedHarvestComponent: 10000 cm
    respawnMinMinutes: (240 * 0.5) / 60, // 2.0 min (UseHarvestComponent_Base)
    respawnMaxMinutes: (340 * 0.5) / 60, // 2.83 min
  },
];

// SingleplayerSetupValues exact binary multipliers (AShooterGameMode.c:36289 / 0x00cc46f0)
export const SP_BINARY_MULTS = {
  taming: 2.5,
  mating: 0.15,
  hatch: 9.0,
  mature: 35.0,
  cuddle: 0.17,
  crop: 4.0,
} as const;

// === 1. FALL DAMAGE (APrimalCharacter::TakeFallingDamage @ 0x1404faf90) ===

export interface FallProfile {
  fallSpeedMult: number;
  resistanceMult: number;
  playerHp: number;
  safeSpeedCmS: number;
  safeHeightM: number;
  safeHeightWalls: number;
  halfHpHeightM: number | null; // null = impossible to lose half HP even from orbit
  halfHpHeightWalls: number | null;
  fatalHeightM: number | null; // null = impossible to die from any fall at full HP
  fatalHeightWalls: number | null;
  maxPossibleDamage: number;
  zeroFallDamage: boolean;
  invalidZeroMult: boolean;
}

export function impactSpeedCmS(heightM: number): number {
  if (!Number.isFinite(heightM) || heightM <= 0) return 0;
  return Math.min(Math.sqrt(2 * GRAVITY_CM_S2 * (heightM * 100)), TERMINAL_VELOCITY_CM_S);
}

export function fallDamageAtHeight(heightM: number, fallSpeedMult: number, resistanceMult = 1.0): number {
  if (!Number.isFinite(heightM) || heightM <= 0) return 0;
  if (!Number.isFinite(fallSpeedMult) || fallSpeedMult <= 0) return Number.POSITIVE_INFINITY;
  const r = Math.max(0, Number.isFinite(resistanceMult) ? resistanceMult : 1.0);
  const vSafe = FALL_BASE_MAX_SAFE_SPEED_CM_S * fallSpeedMult;
  const v = impactSpeedCmS(heightM);
  if (v <= vSafe) return 0;
  return FALL_DAMAGE_MULTIPLIER * ((v - vSafe) / vSafe) * r;
}

export function heightForDamageM(targetDamage: number, fallSpeedMult: number, resistanceMult = 1.0): number | null {
  if (targetDamage <= 0) return 0;
  if (!Number.isFinite(fallSpeedMult) || fallSpeedMult <= 0) return 0;
  const r = Math.max(0, Number.isFinite(resistanceMult) ? resistanceMult : 1.0);
  if (r <= 0) return null;
  const vSafe = FALL_BASE_MAX_SAFE_SPEED_CM_S * fallSpeedMult;
  if (vSafe >= TERMINAL_VELOCITY_CM_S) return null;
  const vNeed = vSafe * (1 + targetDamage / (FALL_DAMAGE_MULTIPLIER * r));
  if (vNeed > TERMINAL_VELOCITY_CM_S) return null;
  return (vNeed * vNeed) / (2 * GRAVITY_CM_S2 * 100);
}

export function fallProfile(fallSpeedMult: number, playerHp = 100, resistanceMult = 1.0): FallProfile {
  const hp = Math.max(1, Number.isFinite(playerHp) ? playerHp : 100);
  const r = Math.max(0, Number.isFinite(resistanceMult) ? resistanceMult : 1.0);
  const invalidZeroMult = !Number.isFinite(fallSpeedMult) || fallSpeedMult <= 0;
  if (invalidZeroMult) {
    return {
      fallSpeedMult: 0,
      resistanceMult: r,
      playerHp: hp,
      safeSpeedCmS: 0,
      safeHeightM: 0,
      safeHeightWalls: 0,
      halfHpHeightM: 0,
      halfHpHeightWalls: 0,
      fatalHeightM: 0,
      fatalHeightWalls: 0,
      maxPossibleDamage: Number.POSITIVE_INFINITY,
      zeroFallDamage: false,
      invalidZeroMult: true,
    };
  }
  const safeSpeedCmS = FALL_BASE_MAX_SAFE_SPEED_CM_S * fallSpeedMult;
  const zeroFallDamage = safeSpeedCmS >= TERMINAL_VELOCITY_CM_S || r <= 0;
  const safeHeightM = zeroFallDamage ? Infinity : (safeSpeedCmS * safeSpeedCmS) / (2 * GRAVITY_CM_S2 * 100);
  const maxPossibleDamage = fallDamageAtHeight(TERMINAL_VELOCITY_HEIGHT_M + 10, fallSpeedMult, r);
  const halfHpHeightM = zeroFallDamage ? null : heightForDamageM(hp * 0.5, fallSpeedMult, r);
  const fatalHeightM = zeroFallDamage ? null : heightForDamageM(hp, fallSpeedMult, r);
  return {
    fallSpeedMult,
    resistanceMult: r,
    playerHp: hp,
    safeSpeedCmS,
    safeHeightM,
    safeHeightWalls: safeHeightM / WALL_HEIGHT_M,
    halfHpHeightM,
    halfHpHeightWalls: halfHpHeightM === null ? null : halfHpHeightM / WALL_HEIGHT_M,
    fatalHeightM,
    fatalHeightWalls: fatalHeightM === null ? null : fatalHeightM / WALL_HEIGHT_M,
    maxPossibleDamage,
    zeroFallDamage,
    invalidZeroMult: false,
  };
}

// === 2. RESOURCES NEAR STRUCTURES & REGROWTH (CheckForRepopulation @ 0x140746610) ===

export interface RegrowNodeResult {
  id: ResourceNodeSpec["id"];
  label: string;
  coreRadiusM: number;
  coreFoundations: number;
  nonCoreRadiusM: number;
  playerRadiusM: number;
  respawnMinMinutes: number;
  respawnMaxMinutes: number;
  respawnAvgMinutes: number;
}

export interface RegrowProfile {
  effectiveStructMult: number;
  structReplenishMult: number;
  structPreventMult: number;
  playerRadiusMult: number;
  respawnPeriodMult: number;
  nodes: Record<ResourceNodeSpec["id"], RegrowNodeResult>;
  treesInsideBaseRisk: boolean;
  highServerLoadRisk: boolean;
  playerBlocksCloserThanStruct: boolean;
}

export function regrowProfile(
  structReplenishMult = 1.0,
  structPreventMult = 1.0,
  playerRadiusMult = 1.0,
  respawnPeriodMult = 1.0,
): RegrowProfile {
  const s1 = Math.max(0, Number.isFinite(structReplenishMult) ? structReplenishMult : 1.0);
  const s2 = Math.max(0, Number.isFinite(structPreventMult) ? structPreventMult : 1.0);
  const p = Math.max(0, Number.isFinite(playerRadiusMult) ? playerRadiusMult : 1.0);
  const t = Math.max(0.01, Number.isFinite(respawnPeriodMult) ? respawnPeriodMult : 1.0);
  const effStruct = s1 * s2;

  const nodes = {} as Record<ResourceNodeSpec["id"], RegrowNodeResult>;
  for (const spec of RESOURCE_NODE_SPECS) {
    const coreRadiusM = spec.coreRadiusM * effStruct;
    const nonCoreRadiusM = spec.nonCoreRadiusM * effStruct;
    const playerRadiusM = spec.playerRadiusM * p;
    const respawnMinMinutes = spec.respawnMinMinutes * t;
    const respawnMaxMinutes = spec.respawnMaxMinutes * t;
    nodes[spec.id] = {
      id: spec.id,
      label: spec.label,
      coreRadiusM,
      coreFoundations: coreRadiusM / FOUNDATION_SIZE_M,
      nonCoreRadiusM,
      playerRadiusM,
      respawnMinMinutes,
      respawnMaxMinutes,
      respawnAvgMinutes: (respawnMinMinutes + respawnMaxMinutes) / 2,
    };
  }

  return {
    effectiveStructMult: effStruct,
    structReplenishMult: s1,
    structPreventMult: s2,
    playerRadiusMult: p,
    respawnPeriodMult: t,
    nodes,
    treesInsideBaseRisk: nodes.tree.coreRadiusM < 4.5, // < 1.5 foundations: foliage clips into walls/floors
    highServerLoadRisk: t <= 0.15,
    playerBlocksCloserThanStruct: nodes.tree.playerRadiusM > nodes.tree.coreRadiusM * 1.5 && nodes.tree.playerRadiusM > 20,
  };
}

/** Exact server octree check (FBoxCenterAndExtent axis-aligned half-extent cube) in 2D plan view. */
export function isNodeBlockedByBase(
  node: { x: number; y: number; kind: ResourceNodeSpec["id"] },
  structures: ReadonlyArray<{ x: number; y: number; isCore: boolean }>,
  profile: RegrowProfile,
): { blocked: boolean; byCore: boolean; insideFootprint: boolean } {
  const spec = profile.nodes[node.kind];
  let blocked = false;
  let byCore = false;
  let insideFootprint = false;
  for (const s of structures) {
    const dx = Math.abs(node.x - s.x);
    const dy = Math.abs(node.y - s.y);
    if (dx <= 1.8 && dy <= 1.8) insideFootprint = true;
    const r = s.isCore ? spec.coreRadiusM : spec.nonCoreRadiusM;
    if (r > 0 && dx <= r && dy <= r) {
      blocked = true;
      if (s.isCore) byCore = true;
    }
  }
  return { blocked, byCore, insideFootprint };
}

// === 3. DAY & NIGHT DIAL (AShooterGameState::GetMatineePlayRate) ===

export interface DayCycleProfile {
  dayMinutes: number;
  nightMinutes: number;
  totalMinutes: number;
  dayFraction: number;
  nightFraction: number;
}

export function dayCycleProfile(dayCycleScale = 1.0, dayTimeScale = 1.0, nightTimeScale = 1.0): DayCycleProfile {
  const dc = Math.max(0.05, Number.isFinite(dayCycleScale) ? dayCycleScale : 1.0);
  const dt = Math.max(0.05, Number.isFinite(dayTimeScale) ? dayTimeScale : 1.0);
  const nt = Math.max(0.05, Number.isFinite(nightTimeScale) ? nightTimeScale : 1.0);
  const dayMinutes = 39.5 / (dc * dt);
  const nightMinutes = 10.5 / (dc * nt);
  const totalMinutes = dayMinutes + nightMinutes;
  return {
    dayMinutes,
    nightMinutes,
    totalMinutes,
    dayFraction: dayMinutes / totalMinutes,
    nightFraction: nightMinutes / totalMinutes,
  };
}

// === 4. BABY CLOCK (APrimalDinoCharacter + SingleplayerSetupValues) ===

export interface BabyClockProfile {
  species: string;
  hatchMinutes: number;
  matureMinutes: number;
  cuddleIntervalMinutes: number;
  cuddleCount: number;
  imprintPerCuddlePct: number;
  maxImprintPct: number;
  reachable100: boolean;
  matingCooldownMinHours: number;
  matingCooldownMaxHours: number;
  cuddleTimestampsMin: number[];
}

export function babyClockProfile(
  species: { name: string; hatchMin: number; matureMin: number },
  hatchMult = 1.0,
  matureMult = 1.0,
  cuddleIntervalMult = 1.0,
  imprintAmtMult = 1.0,
  matingIntervalMult = 1.0,
  singleplayer = false,
): BabyClockProfile {
  const effHatch = Math.max(0.01, hatchMult) * (singleplayer ? SP_BINARY_MULTS.hatch : 1);
  const effMature = Math.max(0.01, matureMult) * (singleplayer ? SP_BINARY_MULTS.mature : 1);
  const effCuddle = Math.max(0.001, cuddleIntervalMult) * (singleplayer ? SP_BINARY_MULTS.cuddle : 1);
  const effMating = Math.max(0.001, matingIntervalMult) * (singleplayer ? SP_BINARY_MULTS.mating : 1);
  const effImprint = Math.max(0.01, imprintAmtMult);

  const hatchMinutes = species.hatchMin / effHatch;
  const matureMinutes = species.matureMin / effMature;
  const cuddleIntervalMinutes = 480.0 * effCuddle; // 28800 s / 60
  const cuddleCount = Math.floor(matureMinutes / cuddleIntervalMinutes);
  const imprintPerCuddlePct = cuddleCount > 0 ? Math.min(100, (100 / cuddleCount) * effImprint) : 0;
  const maxImprintPct = Math.min(100, Math.round(cuddleCount * imprintPerCuddlePct));
  const cuddleTimestampsMin: number[] = [];
  for (let i = 1; i <= Math.min(cuddleCount, 12); i++) {
    cuddleTimestampsMin.push(i * cuddleIntervalMinutes);
  }
  return {
    species: species.name,
    hatchMinutes,
    matureMinutes,
    cuddleIntervalMinutes,
    cuddleCount,
    imprintPerCuddlePct,
    maxImprintPct,
    reachable100: maxImprintPct >= 100,
    matingCooldownMinHours: 18 * effMating,
    matingCooldownMaxHours: 48 * effMating,
    cuddleTimestampsMin,
  };
}

// === 5. DAMAGE & RESISTANCE COMPARISON ===

export interface DamageCompareProfile {
  label: string;
  baseHit: number;
  actualHit: number;
  pctOfOfficial: number;
  isIncoming: boolean;
}

export function damageCompareProfile(
  settingName: string,
  value: number,
  baseHit = 100,
): DamageCompareProfile {
  const v = Math.max(0, Number.isFinite(value) ? value : 1.0);
  const isIncoming = /Resistance/i.test(settingName);
  return {
    label: isIncoming ? "Damage taken per 100-dmg hit" : "Damage dealt per 100-dmg hit",
    baseHit,
    actualHit: baseHit * v,
    pctOfOfficial: v * 100,
    isIncoming,
  };
}

// === 6. DECAY / SPOIL / FUEL TIMER ===

export interface DecayTimerSample {
  item: string;
  officialMinutes: number;
  actualMinutes: number;
}

export function decayTimerSamples(settingName: string, value: number): DecayTimerSample[] {
  const v = Math.max(0.01, Number.isFinite(value) ? value : 1.0);
  switch (settingName) {
    case "GlobalSpoilingTimeMultiplier":
      return [
        { item: "Raw Prime Meat (pocket)", officialMinutes: 2, actualMinutes: 2 * v },
        { item: "Raw Meat (pocket)", officialMinutes: 10, actualMinutes: 10 * v },
        { item: "Cooked Meat (pocket)", officialMinutes: 20, actualMinutes: 20 * v },
        { item: "Raw Meat (Preserving Bin)", officialMinutes: 100, actualMinutes: 100 * v },
      ];
    case "FuelConsumptionIntervalMultiplier":
      return [
        { item: "1 Wood (Campfire)", officialMinutes: 0.5, actualMinutes: 0.5 * v },
        { item: "1 Sparkpowder (Preserving Bin)", officialMinutes: 30, actualMinutes: 30 * v },
        { item: "1 Gasoline (Generator)", officialMinutes: 60, actualMinutes: 60 * v },
        { item: "1 Gasoline (Fabricator)", officialMinutes: 15, actualMinutes: 15 * v },
      ];
    case "GlobalItemDecompositionTimeMultiplier":
      return [
        { item: "Dropped item", officialMinutes: 2, actualMinutes: 2 * v },
        { item: "Dropped cache / bag", officialMinutes: 30, actualMinutes: 30 * v },
      ];
    case "GlobalCorpseDecompositionTimeMultiplier":
      return [
        { item: "Player body", officialMinutes: 30, actualMinutes: 30 * v },
        { item: "Wild dino corpse", officialMinutes: 15, actualMinutes: 15 * v },
      ];
    case "PvEStructureDecayPeriodMultiplier":
      return [
        { item: "Thatch (days)", officialMinutes: 4 * 1440, actualMinutes: 4 * 1440 * v },
        { item: "Wood (days)", officialMinutes: 8 * 1440, actualMinutes: 8 * 1440 * v },
        { item: "Stone (days)", officialMinutes: 12 * 1440, actualMinutes: 12 * 1440 * v },
        { item: "Metal (days)", officialMinutes: 16 * 1440, actualMinutes: 16 * 1440 * v },
      ];
    case "CropGrowthSpeedMultiplier":
      return [
        { item: "Seeded → Seedling", officialMinutes: 60, actualMinutes: 60 / v },
        { item: "Seed → Fruitling (full crop)", officialMinutes: 420, actualMinutes: 420 / v },
      ];
    case "AutoSavePeriodMinutes":
      return [{ item: "World save interval", officialMinutes: 15, actualMinutes: v }];
    default:
      return [{ item: "Base timer", officialMinutes: 60, actualMinutes: 60 * v }];
  }
}

// === 7. WILD LEVEL CAP ===

export interface WildCapProfile {
  effectiveDifficulty: number;
  maxWildLevel: number;
  maxTekLevel: number;
  maxWyvernLevel: number;
  perfectTameLevel: number;
}

export function wildCapProfile(overrideOfficialDifficulty = 0, difficultyOffset = 1.0): WildCapProfile {
  const over = Number.isFinite(overrideOfficialDifficulty) ? overrideOfficialDifficulty : 0;
  const off = Math.min(1.0, Math.max(0.01, Number.isFinite(difficultyOffset) ? difficultyOffset : 1.0));
  const eff = over > 0 ? over : Math.max(0.2, off * 4.0);
  const maxWildLevel = Math.max(30, Math.round(eff * 30));
  const maxTekLevel = Math.round(maxWildLevel * 1.2);
  const maxWyvernLevel = Math.round(maxWildLevel * (190 / 150));
  const perfectTameLevel = maxWildLevel + Math.floor(maxWildLevel * 0.5) - (maxWildLevel % 2 === 0 ? 1 : 0);
  return { effectiveDifficulty: eff, maxWildLevel, maxTekLevel, maxWyvernLevel, perfectTameLevel };
}

// === 8. SIDE-EFFECT DETECTOR (DETERMINISTIC, NEVER FROM LLM) ===

export interface SideEffectWarning {
  severity: "warn" | "danger" | "info";
  title: string;
  detail: string;
}

export function detectSideEffects(proposed: Record<string, string>, current: Record<string, string>): SideEffectWarning[] {
  const warnings: SideEffectWarning[] = [];
  const merged = { ...current, ...proposed };
  const num = (name: string, def: number): number => {
    const raw = merged[name];
    const n = raw !== undefined && raw !== "" ? Number(raw) : def;
    return Number.isFinite(n) ? n : def;
  };

  // Fall damage checks
  if ("MaxFallSpeedMultiplier" in proposed) {
    const v = num("MaxFallSpeedMultiplier", 1.0);
    if (v <= 0) {
      warnings.push({
        severity: "danger",
        title: "0 or negative fall speed breaks fall damage",
        detail: "The server divides by MaxFallSpeedMultiplier — 0 makes any drop fatal or NaN. Keep at least 0.2.",
      });
    } else if (v >= FALL_ZERO_DAMAGE_MULT) {
      warnings.push({
        severity: "info",
        title: "Fall damage is completely disabled above 3.54×",
        detail: "Safe landing speed exceeds UE4's 4,000 cm/s terminal velocity, so drops from any height deal 0 damage.",
      });
    } else if (v < 0.7) {
      const fp = fallProfile(v, 100, num("PlayerResistanceMultiplier", 1.0));
      warnings.push({
        severity: "warn",
        title: "Lowering MaxFallSpeedMultiplier INCREASES fall damage",
        detail: `At ${v}×, fall damage starts at just ${fp.safeHeightM.toFixed(1)} m (${fp.safeHeightWalls.toFixed(1)} walls) and kills a 100 HP survivor at ${fp.fatalHeightM?.toFixed(1) ?? "—"} m.`,
      });
    }
  }

  // Resource regrowth & structure radius checks
  if (
    "ResourceNoReplenishRadiusStructures" in proposed ||
    "StructurePreventResourceRadiusMultiplier" in proposed ||
    "ResourceNoReplenishRadiusPlayers" in proposed ||
    "ResourcesRespawnPeriodMultiplier" in proposed
  ) {
    const rp = regrowProfile(
      num("ResourceNoReplenishRadiusStructures", 1.0),
      num("StructurePreventResourceRadiusMultiplier", 1.0),
      num("ResourceNoReplenishRadiusPlayers", 1.0),
      num("ResourcesRespawnPeriodMultiplier", 1.0),
    );
    if (rp.treesInsideBaseRisk) {
      warnings.push({
        severity: "warn",
        title: "Trees and rocks may grow inside your base",
        detail: `Structure block distance is only ${rp.nodes.tree.coreRadiusM.toFixed(1)} m (${rp.nodes.tree.coreFoundations.toFixed(1)} foundations). Trees and boulders can clip through floors and walls.`,
      });
    }
    if (rp.highServerLoadRisk) {
      warnings.push({
        severity: "warn",
        title: "Very fast regrowth adds server load",
        detail: `At ${rp.respawnPeriodMult}× respawn period, trees return in ${Math.round(rp.nodes.tree.respawnMinMinutes)}–${Math.round(rp.nodes.tree.respawnMaxMinutes)} min and the server checks depleted foliage much more often.`,
      });
    }
    if (rp.playerBlocksCloserThanStruct && !("ResourceNoReplenishRadiusPlayers" in proposed)) {
      warnings.push({
        severity: "info",
        title: "Standing in your base still blocks regrowth at 90 m",
        detail: `ResourceNoReplenishRadiusPlayers is still ${rp.playerRadiusMult}× (${Math.round(rp.nodes.tree.playerRadiusM)} m). Lower it too if you want trees/rocks to pop back while you're at base.`,
      });
    }
    if ("StructurePreventResourceRadiusMultiplier" in proposed) {
      warnings.push({
        severity: "info",
        title: "StructurePreventResourceRadiusMultiplier needs a restart",
        detail: "It multiplies with ResourceNoReplenishRadiusStructures, which applies live immediately with zero restart.",
      });
    }
  }

  // Harvest without optimized health
  if (num("HarvestAmountMultiplier", 1.0) >= 5 && !/^true$/i.test(merged.UseOptimizedHarvestingHealth ?? "False")) {
    warnings.push({
      severity: "warn",
      title: "High harvest rate without Optimized Harvesting Health",
      detail: "Harvest ≥ 5× can cause server hitches when a Bronto or Anky hits dense nodes unless UseOptimizedHarvestingHealth is True.",
    });
  }

  // PlayerResistanceMultiplier direction trap
  if ("PlayerResistanceMultiplier" in proposed) {
    const v = num("PlayerResistanceMultiplier", 1.0);
    if (v > 1.0) {
      warnings.push({
        severity: "info",
        title: "Higher PlayerResistanceMultiplier = MORE damage taken",
        detail: `At ${v}×, players take ${Math.round(v * 100)}% of normal damage (lower is tankier).`,
      });
    }
  }

  return warnings;
}

// === FIRST REAL USE: JON'S 3 RESOURCE REGROWTH OPTIONS (READ-ONLY PRESETS) ===

export interface StrengthPreset {
  id: string;
  label: string;
  tagline: string;
  changes: Record<string, string>;
  tradeoff: string;
}

export const RESOURCE_REGROW_PRESETS: readonly StrengthPreset[] = [
  {
    id: "gentle",
    label: "Gentle",
    tagline: "Half the dead zone (25 m), 2× faster regrowth",
    changes: {
      ResourceNoReplenishRadiusStructures: "0.5",
      ResourceNoReplenishRadiusPlayers: "0.5",
      ResourcesRespawnPeriodMultiplier: "0.5",
    },
    tradeoff: "Zero risk of trees poking into floors; trees come back in 33–58 min, rocks in 38–75 min.",
  },
  {
    id: "balanced",
    label: "Balanced (Recommended)",
    tagline: "Right outside the fence (12.5 m / ~4 foundations), 4× faster",
    changes: {
      ResourceNoReplenishRadiusStructures: "0.25",
      ResourceNoReplenishRadiusPlayers: "0.3",
      ResourcesRespawnPeriodMultiplier: "0.25",
    },
    tradeoff: "Keeps a clean 4-foundation yard around your base while trees return in 17–29 min and rocks in 19–38 min.",
  },
  {
    id: "lush-close",
    label: "Lush & Right Next Door",
    tagline: "Tight 5 m edge (~1.7 foundations), 7× faster regrowth + richer nodes",
    changes: {
      ResourceNoReplenishRadiusStructures: "0.1",
      ResourceNoReplenishRadiusPlayers: "0.2",
      ResourcesRespawnPeriodMultiplier: "0.15",
      HarvestHealthMultiplier: "1.5",
    },
    tradeoff: "Trees return in 10–18 min right up to the outer walls; wide branches may brush porches and respawn checks run more often.",
  },
];

export function fmtMeters(m: number): string {
  if (!Number.isFinite(m)) return "Never";
  return m < 20 ? `${Number(m.toFixed(1))} m` : `${Math.round(m)} m`;
}

export function fmtWalls(w: number): string {
  if (!Number.isFinite(w)) return "∞";
  return w < 10 ? `${w.toFixed(1)} walls` : `${Math.round(w)} walls`;
}

export function fmtMinutes(min: number): string {
  if (!Number.isFinite(min)) return "—";
  if (min < 1) return `${Math.round(min * 60)}s`;
  if (min < 60) return `${Math.round(min)}m`;
  const h = Math.floor(min / 60);
  const rem = Math.round(min % 60);
  if (h < 48) return rem === 0 ? `${h}h` : `${h}h ${rem}m`;
  const d = Math.floor(h / 24);
  const rh = h % 24;
  return rh === 0 ? `${d}d` : `${d}d ${rh}h`;
}
