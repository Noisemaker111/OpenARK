#!/usr/bin/env bun
// sim.ts — OpenARK Tier-0 Game Simulator CLI: cooked .uasset property inspector, binary-verified taming
// simulator, supply crate Monte Carlo simulator, parameter sweeps, and live-server calibration checker.
import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import { resolveCdoChain } from "./uasset-props.ts";
import {
  DEFAULT_STOCK_SETTINGS,
  type DinoTamingSpec,
  type FoodItemSpec,
  LIVE_ISLAND_SETTINGS,
  type ServerTamingSettings,
  calibrateAgainstLiveLog,
  extractDinoSpec,
  extractFoodSpec,
  loadSettingsFile,
  parseLiveTameLog,
  resolveDinoAlias,
  resolveFoodAlias,
  simulateTaming,
} from "./taming.ts";
import { loadCookedExtract, runGenCreatures } from "./gen-creatures.ts";
import {
  extractSupplyCrateSpec,
  resolveCrateAlias,
  simulateSupplyCrate,
} from "./supply-crates.ts";
import { cmdSimRpc } from "./rpc.ts";
import { cmdSimEval, cmdSimRun } from "./runner.ts";
import { cmdSimPlayer } from "./player.ts";
import { stageHarness } from "./harness.ts";
import { cmdSimKo } from "./ko.ts";
import { stripMsysPrefix } from "../../ark-render/tools/lib/ssh.ts";

function getFlag(args: string[], name: string): string | undefined {
  for (let i = 0; i < args.length; i++) {
    const a = args[i]!;
    if (a === name && i + 1 < args.length) return args[i + 1];
    if (a.startsWith(`${name}=`)) return a.slice(name.length + 1);
  }
  return undefined;
}

function hasFlag(args: string[], name: string): boolean {
  return args.includes(name);
}

function tryResolveContentDir(explicit?: string): string | null {
  if (explicit) {
    if (!existsSync(explicit)) throw new Error(`content directory not found: ${explicit}`);
    return explicit;
  }
  const candidates = [
    process.env.ARK_CONTENT_DIR,
    process.env.ARK_DIR ? path.join(process.env.ARK_DIR, "ShooterGame", "Content") : undefined,
    "/srv/ark/server/ShooterGame/Content",
    "C:\\Program Files (x86)\\Steam\\steamapps\\common\\ARK\\ShooterGame\\Content",
    "D:\\SteamLibrary\\steamapps\\common\\ARK\\ShooterGame\\Content",
  ];
  for (const c of candidates) {
    if (c && existsSync(path.join(c, "PrimalEarth", "Dinos", "Para", "Para_Character_BP.uasset"))) {
      return c;
    }
  }
  return null;
}

function resolveContentDir(explicit?: string): string {
  const dir = tryResolveContentDir(explicit);
  if (dir) return dir;
  throw new Error(
    "ARK ShooterGame/Content directory not found (pass --content <dir> or run on the VPS with /srv/ark/server/ShooterGame/Content)",
  );
}

function loadDinoAndFood(
  dinoArg: string,
  foodArg: string,
  explicitContent?: string,
): { dino: DinoTamingSpec; food: FoodItemSpec } {
  const contentDir = tryResolveContentDir(explicitContent);
  const dinoPath = resolveDinoAlias(dinoArg);
  const foodPath = resolveFoodAlias(foodArg);
  if (contentDir) {
    return {
      dino: extractDinoSpec(dinoPath, contentDir),
      food: extractFoodSpec(foodPath, contentDir),
    };
  }
  const extract = loadCookedExtract();
  const dNorm = dinoArg.trim().toLowerCase();
  const dPathNorm = dinoPath.trim().toLowerCase();
  const dinoEntry = extract.creatures.find(
    (c) =>
      c.name.toLowerCase() === dNorm
      || c.spec.name.toLowerCase() === dNorm
      || c.spec.blueprintPath.toLowerCase() === dPathNorm,
  );
  if (!dinoEntry) throw new Error(`dino '${dinoArg}' not found in cooked extract (and no local Content dir)`);

  const fNorm = foodArg.trim().toLowerCase();
  const fPathNorm = foodPath.trim().toLowerCase();
  const foodEntry = extract.foods.find(
    (f) =>
      f.name.toLowerCase() === fNorm
      || (f.label ?? "").toLowerCase() === fNorm
      || f.blueprintPath.toLowerCase() === fPathNorm,
  );
  if (!foodEntry) throw new Error(`food '${foodArg}' not found in cooked extract (and no local Content dir)`);
  return { dino: dinoEntry.spec, food: foodEntry };
}

function parseSettingsArgs(args: string[]): ServerTamingSettings {
  const preset = getFlag(args, "--preset")?.toLowerCase();
  const file = getFlag(args, "--settings");
  const base: ServerTamingSettings = file
    ? loadSettingsFile(file)
    : preset === "stock"
      ? { ...DEFAULT_STOCK_SETTINGS }
      : { ...LIVE_ISLAND_SETTINGS };

  const num = (flag: string, cur: number) => {
    const v = getFlag(args, flag);
    if (v === undefined) return cur;
    const n = Number(v);
    if (!Number.isFinite(n) || n <= 0) throw new Error(`invalid ${flag}=${v}`);
    return n;
  };
  return {
    tamingSpeedMultiplier: num("--taming-mult", base.tamingSpeedMultiplier),
    dinoFoodDrainMultiplier: num("--food-mult", base.dinoFoodDrainMultiplier),
    wildDinoFoodDrainMultiplier: num("--wild-food-mult", base.wildDinoFoodDrainMultiplier),
    wildDinoTorporDrainMultiplier: num("--wild-torpor-mult", base.wildDinoTorporDrainMultiplier),
  };
}

function fmtSec(s: number): string {
  if (s < 120) return `${s.toFixed(1)}s`;
  return `${(s / 60).toFixed(2)}m (${s.toFixed(0)}s)`;
}

function usage(): string {
  return `openark sim — Tier-0 cooked-asset & formula simulator (no game launch)

Commands:
  openark sim inspect <uasset-or-unreal-path> [--content <dir>] [--json]
  openark sim tame --dino <name|path> --level <N> --food <name|path>
                   [--preset live|stock] [--settings <live-settings.kv>]
                   [--taming-mult N] [--food-mult N] [--wild-food-mult N] [--wild-torpor-mult N]
                   [--starved N] [--content <dir>] [--json]
  openark sim sweep --dinos para,raptor,argent,rex --level 150 --mults 1,5,15,30 [--content <dir>] [--json]
  openark sim crates --crate <white|green|blue|purple|yellow|red|red_double|path>
                     [--rolls 20000] [--quality-mult 1.5] [--top 20] [--seed 1] [--content <dir>] [--json]
  openark sim calibrate --log <tame-log.txt> --dino <name|path> --food <name|path>
                        [--level <N>] [--preset stock|live] [--tolerance 2.0] [--content <dir>] [--json]
  openark sim gen-panel [--content <dir> | --vps | --check]

Live testmap (stages this checkout's sim harness when the testmap has no sim.sock; --no-stage refuses):
  openark sim rpc (--testmap <name> | --socket <path>) <method> ['{"key":"val"}']
  openark sim run <scenario|script.ts> --testmap <name> [--only <step>[,<step>]] [--steps] [--json] [--out <file>] [-- <scenario args>]
      each step prints its result to stderr as it ends; --out holds clean JSON (rewritten after every step)
  openark sim eval --testmap <name> '<js>'      one-off probe: c = SimClient, player = player.ts, await works
  openark sim place <item-class-path> at <x,y,z> [x<N>] --testmap <name>
  openark sim craft <station-actor> <item-class-path> x<N> --testmap <name> [--wait <world-s>] [--no-give]
  openark sim use <actor> <index|pickup|demolish> --testmap <name>
  openark sim ko <species> --testmap <name> [--spawn /Game/...BP --at x,y,z] [--secs N] [--arrows N] [--netrate] [--reuse]
      a stand-in shooter knocks a wild dino out; a spawned one is fresh unless --reuse
  openark sim harness --testmap <name>           stage this checkout's modharness + livemods now`;
}

export async function main(argv: string[]): Promise<number> {
  // `/Game/...` and `/srv/ark/...` arrive as `C:/Program Files/Git/Game/...` from Git Bash.
  const [sub, ...args] = argv.map(stripMsysPrefix);
  if (!sub || sub === "--help" || sub === "-h" || sub === "help") {
    console.log(usage());
    return 0;
  }
  const asJson = hasFlag(args, "--json");

  try {
    switch (sub) {
      case "gen-panel":
        return await runGenCreatures(args);

      case "inspect": {
        const target = args.find((a) => !a.startsWith("--"));
        if (!target) throw new Error("usage: openark sim inspect <uasset-or-unreal-path> [--content <dir>]");
        const contentDir = existsSync(target) ? getFlag(args, "--content") : resolveContentDir(getFlag(args, "--content"));
        const t0 = performance.now();
        const res = resolveCdoChain(target, contentDir);
        const out = {
          chain: res.chain,
          elapsedMs: Math.round((performance.now() - t0) * 10) / 10,
          properties: res.properties,
          subobjects: Object.keys(res.subobjects),
        };
        console.log(JSON.stringify(out, null, 2));
        return 0;
      }

      case "tame": {
        const dinoArg = getFlag(args, "--dino") ?? "para";
        const foodArg = getFlag(args, "--food") ?? "mejoberry";
        const level = Number(getFlag(args, "--level") ?? "150");
        const starved = Number(getFlag(args, "--starved") ?? "0");
        const settings = parseSettingsArgs(args);

        const t0 = performance.now();
        const { dino, food } = loadDinoAndFood(dinoArg, foodArg, getFlag(args, "--content"));
        const res = simulateTaming({ dino, food, level, settings, initialFoodMissing: starved });
        const elapsedMs = Math.round((performance.now() - t0) * 10) / 10;

        if (asJson) {
          console.log(JSON.stringify({ elapsedMs, settings, result: res }, null, 2));
          return 0;
        }
        console.log(
          `${res.dino} Lv${res.level} + ${res.food} (tame=${settings.tamingSpeedMultiplier}x, food=${settings.dinoFoodDrainMultiplier}x, wildFood=${settings.wildDinoFoodDrainMultiplier}x, wildTorp=${settings.wildDinoTorporDrainMultiplier}x) [${elapsedMs} ms]`,
        );
        console.log(
          `  time: ${fmtSec(res.tameTimeSec)} (tick-sim: ${fmtSec(res.tickSimulatedTimeSec)}, bottleneck: ${res.bottleneck}) | bites: ${res.bitesNeeded} (${res.foodPerBite.toFixed(1)} food, ${res.affinityPerBite.toFixed(1)} aff each, req ${res.requiredAffinity.toFixed(0)})`,
        );
        console.log(
          `  drain: food=${res.foodDrainPerSec.toFixed(4)}/s, torpor=${res.torporDrainPerSec.toFixed(4)}/s (max ${res.torporMax.toFixed(1)}, window ${fmtSec(res.torporWindowSec)}, narcotics=${res.minNarcotics}) | TE ${(res.effectiveness * 100).toFixed(1)}% (+${res.bonusLevels} -> Lv${res.finalLevel})`,
        );
        return 0;
      }

      case "sweep": {
        const explicitContent = getFlag(args, "--content");
        const dinoList = (getFlag(args, "--dinos") ?? "para,raptor,argent,rex").split(",").map((s) => s.trim()).filter(Boolean);
        const multList = (getFlag(args, "--mults") ?? "1,5,15,30").split(",").map(Number).filter((n) => n > 0);
        const level = Number(getFlag(args, "--level") ?? "150");
        const baseSettings = parseSettingsArgs(args);

        const t0 = performance.now();
        const rows = [];
        for (const d of dinoList) {
          const probe = loadDinoAndFood(d, getFlag(args, "--food") ?? "rawmeat", explicitContent);
          const defaultFood = probe.dino.foods.some((f) => /RawMeat/i.test(f.foodClass) && f.foodMult > 0) ? "rawmeat" : "mejoberry";
          const { dino, food } = loadDinoAndFood(d, getFlag(args, "--food") ?? defaultFood, explicitContent);
          for (const mult of multList) {
            const r = simulateTaming({
              dino,
              food,
              level,
              settings: { ...baseSettings, tamingSpeedMultiplier: mult },
            });
            rows.push({ mult, ...r });
          }
        }
        const elapsedMs = Math.round((performance.now() - t0) * 10) / 10;
        if (asJson) {
          console.log(JSON.stringify({ elapsedMs, level, rows }, null, 2));
          return 0;
        }
        console.log(`Taming sweep Lv${level} (${rows.length} cases in ${elapsedMs} ms):`);
        for (const r of rows) {
          console.log(
            `  ${r.dino.padEnd(10)} ${String(r.mult + "x").padStart(4)}  ${r.food.padEnd(18)}  ${String(r.bitesNeeded + "x").padStart(4)}  time=${fmtSec(r.tameTimeSec).padEnd(16)}  torpWin=${fmtSec(r.torporWindowSec).padEnd(15)}  narc=${String(r.minNarcotics).padStart(3)}  (${r.bottleneck})`,
          );
        }
        return 0;
      }

      case "crates": {
        const contentDir = resolveContentDir(getFlag(args, "--content"));
        const crateArg = getFlag(args, "--crate") ?? "red";
        const rolls = Number(getFlag(args, "--rolls") ?? "20000");
        const qualityMult = Number(getFlag(args, "--quality-mult") ?? "1.5");
        const seed = Number(getFlag(args, "--seed") ?? "1");
        const top = Number(getFlag(args, "--top") ?? "20");

        const t0 = performance.now();
        const spec = extractSupplyCrateSpec(resolveCrateAlias(crateArg), contentDir);
        const res = simulateSupplyCrate(spec, { rolls, lootQualityMult: qualityMult, seed });
        const totalMs = Math.round((performance.now() - t0) * 10) / 10;

        if (asJson) {
          console.log(JSON.stringify({ totalMs, spec: { ...spec, itemSets: spec.itemSets.length }, result: { ...res, items: res.items.slice(0, top) } }, null, 2));
          return 0;
        }
        console.log(
          `${res.crate}: ${res.rolls} rolls at quality=${qualityMult}x (${spec.itemSets.length} sets, avg ${res.avgItemsPerCrate.toFixed(2)} items/crate, ${res.uniqueItemsSeen} unique items) in ${totalMs} ms`,
        );
        for (const it of res.items.slice(0, top)) {
          console.log(
            `  ${it.dropRatePct.toFixed(2).padStart(6)}%  bp=${it.blueprintRatePct.toFixed(0).padStart(3)}%  qty=${it.avgQuantity.toFixed(1).padStart(5)}  qual=${it.avgQuality.toFixed(2)} (p90 ${it.p90Quality.toFixed(2)})  ${it.item}`,
          );
        }
        return 0;
      }

      case "calibrate": {
        const logPath = getFlag(args, "--log");
        if (!logPath || !existsSync(logPath)) throw new Error(`--log file not found: ${logPath ?? "(missing)"}`);
        const dinoArg = getFlag(args, "--dino") ?? "para";
        const foodArg = getFlag(args, "--food") ?? "mejoberry";
        const tolerance = Number(getFlag(args, "--tolerance") ?? "2.0");
        const settings = parseSettingsArgs(args);

        const t0 = performance.now();
        const samples = parseLiveTameLog(readFileSync(logPath, "utf8"));
        const level = Number(getFlag(args, "--level") ?? String(samples[0]?.level || 10));
        const { dino, food } = loadDinoAndFood(dinoArg, foodArg, getFlag(args, "--content"));
        const sim = simulateTaming({ dino, food, level, settings });
        const report = calibrateAgainstLiveLog(sim, samples, tolerance);
        const elapsedMs = Math.round((performance.now() - t0) * 10) / 10;

        if (asJson) {
          console.log(JSON.stringify({ elapsedMs, level, settings, report }, null, 2));
          return report.pass ? 0 : 1;
        }
        console.log(`Calibration (${report.pass ? "PASS" : "FAIL"}, tol=${tolerance}%, ${elapsedMs} ms, ${report.samples} samples over ${report.spanSec.toFixed(1)}s):`);
        if (report.measuredFoodDrainPerSec !== null) {
          console.log(`  food_drain/s:  live=${report.measuredFoodDrainPerSec.toFixed(4)}  sim=${report.predictedFoodDrainPerSec.toFixed(4)}  err=${report.foodDrainRelErrorPct!.toFixed(2)}%`);
        }
        if (report.measuredTorporDrainPerSec !== null) {
          console.log(`  torpor_drain/s: live=${report.measuredTorporDrainPerSec.toFixed(4)}  sim=${report.predictedTorporDrainPerSec.toFixed(4)}  err=${report.torporDrainRelErrorPct!.toFixed(2)}%`);
        }
        if (report.measuredTorporMax !== null) {
          console.log(`  torpor_max:    live=${report.measuredTorporMax.toFixed(1)}  sim=${report.predictedTorporMax.toFixed(1)}`);
        }
        if (report.measuredRequiredAffinity !== null) {
          console.log(`  req_affinity:  live=${report.measuredRequiredAffinity.toFixed(1)}  sim=${report.predictedRequiredAffinity.toFixed(1)}`);
        }
        if (report.measuredAffinityPerBite !== null) {
          console.log(`  aff/bite:      live=${report.measuredAffinityPerBite.toFixed(1)}  sim=${report.predictedAffinityPerBite.toFixed(1)}`);
        }
        return report.pass ? 0 : 1;
      }

      case "rpc":
        return await cmdSimRpc(args);

      case "run":
        return await cmdSimRun(args);

      case "eval":
        return await cmdSimEval(args);

      case "place":
      case "craft":
      case "use":
        return await cmdSimPlayer(sub, args);

      case "ko":
        return await cmdSimKo(args);

      case "harness": {
        const tm = getFlag(args, "--testmap");
        if (!tm) throw new Error("usage: openark sim harness --testmap <name>");
        await stageHarness(tm);
        return 0;
      }

      default:
        throw new Error(`unknown sim subcommand '${sub}'\n\n${usage()}`);
    }
  } catch (err) {
    console.error(`sim error: ${(err as Error).message}`);
    return 1;
  }
}

if (import.meta.main) {
  process.exit(await main(process.argv.slice(2)));
}
