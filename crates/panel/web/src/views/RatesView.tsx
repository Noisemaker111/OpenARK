import { useMemo, useState, type ReactNode } from "react";
import { AlertTriangle, BookmarkPlus, RotateCcw, Search, X } from "lucide-react";
import type { CatalogItem, CreatureSpec, LiveApplyReport, SettingsResp } from "../lib/types";
import { durMin, post, putSettings } from "../lib/api";
import {
  BUILD_ANYWHERE_KEYS,
  BUILDING_GROUPS,
  CREATURES,
  HEADLINES,
  MILESTONES,
  PRESETS,
  SECTIONS,
  SECTION_IDS,
  SP,
  STATS_ADVANCED_GROUPS,
  STATS_GROUPS,
  type SectionId,
  type SettingGroup,
  breedingStats,
  harvestYields,
  knockoutStats,
  levelCost,
  matchesSettingQuery,
  ratesOf,
  sectionOf,
  settingKey,
  solveRaise,
  tamingStats,
} from "../lib/arkData";
import { type RateUnit, fromLogPos, iniNumber, toLogPos } from "../lib/rates";
import { track } from "../lib/notify";
import { ArkIcon } from "../components/ArkIcon";
import { type PresetCardData, PresetCards, SectionToggles, sectionsLabel } from "../components/PresetCards";
import { ControlRow, NumberField, SettingRow } from "../components/SettingRow";
import { Button, Card, Input, Segmented, Select, Slider, Tabs, Empty } from "../components/ui";

type DomainTab = SectionId | "all";

const TAB_KEYS = Object.fromEntries(SECTIONS.map((sec) => [sec.id, sec.names])) as Record<SectionId, string[]>;
const RESETTABLE = new Set(PRESETS.flatMap((p) => Object.keys(p.values)));
const TPL_NOTE = /^sections: ([a-z,]+)$/;

const SORTED_CREATURES = [...CREATURES].sort((a, b) => a.name.localeCompare(b.name));
const BREEDABLE = SORTED_CREATURES.filter((c) => c.matureMin > 0);
// Early, mid and late tames, so the taming slider shows its effect across the game at once.
const TAME_BENCH = (
  [
    ["Pteranodon", "Ptera"],
    ["Argentavis", "Argy"],
    ["Rex", "Rex"],
    ["Giganotosaurus", "Giga"],
  ] as const
).flatMap(([name, short]) => CREATURES.filter((c) => c.name === name).map((c) => ({ c, short })));

function loadUnit(): RateUnit {
  try {
    return localStorage.getItem("ark-rate-unit") === "pct" ? "pct" : "x";
  } catch {
    return "x";
  }
}

interface Props {
  cfg: SettingsResp;
  owner: boolean;
  initialScope?: string; // "cluster" or map name
  initialSearch?: string;
  onRefreshSettings: () => Promise<void>;
}

export function RatesView({ cfg, owner, initialScope = "cluster", initialSearch = "", onRefreshSettings }: Props) {
  const [scope, setScope] = useState<string>(initialScope);
  const [tab, setTabState] = useState<DomainTab>(initialSearch ? "all" : "harvest");
  // Cards apply to the section on screen unless other sections are picked.
  const [applyTo, setApplyTo] = useState<SectionId[]>(initialSearch ? SECTION_IDS : ["harvest"]);
  const setTab = (t: DomainTab) => {
    setTabState(t);
    setApplyTo(t === "all" ? SECTION_IDS : [t]);
    if (t !== "all") {
      setSearchQ("");
      setFilterMode("all");
    }
  };
  const [tplSections, setTplSections] = useState<SectionId[]>(SECTION_IDS);
  const [creatureName, setCreatureName] = useState("Rex");
  const [pending, setPending] = useState<Record<string, string>>({});
  const [saving, setSaving] = useState(false);
  const [undoSnapshot, setUndoSnapshot] = useState<Record<string, string> | null>(null);
  const [unit, setUnitState] = useState<RateUnit>(loadUnit);
  const [searchQ, setSearchQ] = useState(initialSearch);
  const [filterMode, setFilterMode] = useState<"all" | "changed" | "restart">("all");
  const [showTplForm, setShowTplForm] = useState(false);
  const [tplName, setTplName] = useState("");

  const setUnit = (u: RateUnit) => {
    setUnitState(u);
    try {
      localStorage.setItem("ark-rate-unit", u);
    } catch {}
  };

  const catalogByKey = useMemo(() => {
    const m = new Map<string, CatalogItem>();
    for (const c of cfg.catalog) m.set(settingKey(c), c);
    return m;
  }, [cfg.catalog]);

  const catalogByName = useMemo(() => {
    const m = new Map<string, CatalogItem>();
    for (const c of cfg.catalog) m.set(c.name.toLowerCase(), c);
    return m;
  }, [cfg.catalog]);

  const savedValue = (k: string): string => {
    if (scope !== "cluster") {
      const ov = cfg.map_settings?.[scope]?.[k];
      if (ov !== undefined) return ov;
    }
    return cfg.settings[k] ?? "";
  };
  const currentValue = (k: string): string => (k in pending ? pending[k] : savedValue(k));

  const setVal = (k: string, v: string) =>
    setPending((prev) => {
      const next = { ...prev };
      if (v === savedValue(k)) delete next[k];
      else next[k] = v;
      return next;
    });

  const numByName = (name: string, def: number): number => {
    const item = catalogByName.get(name.toLowerCase());
    const raw = item ? currentValue(settingKey(item)) : "";
    const n = Number(raw);
    return raw === "" || !Number.isFinite(n) ? def : n;
  };
  const boolByName = (name: string, def: boolean): boolean => {
    const item = catalogByName.get(name.toLowerCase());
    const raw = item ? currentValue(settingKey(item)) : "";
    return raw === "" ? def : /^true$/i.test(raw);
  };
  const setByName = (name: string, val: string) => {
    const item = catalogByName.get(name.toLowerCase());
    if (item) setVal(settingKey(item), val);
  };

  // What the current values mean in game
  const rates = ratesOf(numByName, boolByName);
  const { sp, xp, taming, dinoFood, hatch, mature, cuddleInt, imprintAmt } = rates;
  const spMature = sp ? SP.mature : 1;
  const spCuddle = sp ? SP.cuddle : 1;
  const harvest = rates.harvest;
  const optHarvest = boolByName("UseOptimizedHarvestingHealth", false);
  const overDiff = numByName("OverrideOfficialDifficulty", 0);
  const diffOff = numByName("DifficultyOffset", 1);
  const effDiff = overDiff > 0 ? overDiff : Math.max(0.2, diffOff * 4);
  const maxWild = rates.wild;
  const maxTek = Math.round(maxWild * 1.2);
  const perfectTame = maxWild + Math.floor(maxWild * 0.5) - (maxWild % 2 === 0 ? 1 : 0);
  const loot = numByName("SupplyCrateLootQualityMultiplier", 1);
  const stackMult = numByName("ItemStackSizeMultiplier", 1);
  const dayCycle = numByName("DayCycleSpeedScale", 1);
  const dayMin = 39.5 / Math.max(0.05, dayCycle * numByName("DayTimeSpeedScale", 1));
  const nightMin = 10.5 / Math.max(0.05, dayCycle * numByName("NightTimeSpeedScale", 1));
  const hasCustomLevelsMod = cfg.mods.includes("2182894352");

  const yields = harvestYields(rates);
  const stonePickHits = yields.rockHits;
  const stonePickFlint = yields.flint;
  const stonePickStone = yields.stone;
  const metalPickNode = yields.pickMetal;
  const ankyNode = yields.ankyMetal;
  const nodesPick = Math.max(1, Math.ceil(2800 / Math.max(1, metalPickNode)));
  const nodesAnky = Math.max(1, Math.ceil(2800 / Math.max(1, ankyNode)));

  const creature: CreatureSpec = CREATURES.find((c) => c.name === creatureName) || CREATURES[0];
  const breedCreature: CreatureSpec = creature.matureMin > 0 ? creature : BREEDABLE.find((c) => c.name === "Rex") || BREEDABLE[0];

  const ko = knockoutStats(creature, maxWild);
  const tame = tamingStats(creature, maxWild, taming, dinoFood);
  const breedWatch = useMemo(() => {
    const names = ["Rex", "Giganotosaurus", "Argentavis", "Fire Wyvern", "Dodo"];
    const list = names.map((n) => CREATURES.find((c) => c.name === n)).filter((c): c is CreatureSpec => Boolean(c && c.matureMin > 0));
    if (!list.some((c) => c.name === breedCreature.name)) list.unshift(breedCreature);
    return list.map((c) => ({ creature: c, ...breedingStats(c, hatch, mature, cuddleInt, imprintAmt) }));
  }, [breedCreature, hatch, mature, cuddleInt, imprintAmt]);
  const selBreed = breedingStats(breedCreature, hatch, mature, cuddleInt, imprintAmt);

  // Raise time and imprint count are read from the multipliers and write straight back to them.
  const raiseMin = breedCreature.matureMin / Math.max(0.01, mature);
  const raiseRange = { min: 10, max: Math.max(60, breedCreature.matureMin * 2) };
  const setRaise = (minutes: number, imprints: number) => {
    const s = solveRaise(breedCreature, minutes, imprints);
    setByName("BabyMatureSpeedMultiplier", iniNumber(s.matureMult / spMature));
    setByName("BabyCuddleIntervalMultiplier", iniNumber(+(s.cuddleInt / spCuddle).toFixed(4)));
  };
  const setWildCap = (level: number) => {
    setByName("DifficultyOffset", "1.0");
    setByName("OverrideOfficialDifficulty", iniNumber(+(Math.max(30, level) / 30).toFixed(2)));
  };

  const guards = useMemo(() => {
    const out: Array<{ bad: boolean; text: string; fixLabel: string; fix: () => void }> = [];
    if (sp) {
      out.push({
        bad: true,
        text: "Singleplayer Settings is on: it quietly multiplies taming by 2.5 and maturing by 36.8.",
        fixLabel: "Turn off",
        fix: () => setByName("bUseSingleplayerSettings", "False"),
      });
    }
    if (overDiff <= 0) {
      out.push({
        bad: false,
        text: `Official difficulty isn't set, so The Island caps wild dinos at level ${maxWild} instead of 150.`,
        fixLabel: "Set level 150",
        fix: () => setWildCap(150),
      });
    }
    const broken = breedWatch.filter((b) => b.status === "broken");
    if (broken.length > 0) {
      out.push({
        bad: true,
        text: `100% imprint can't be reached on ${broken.map((b) => b.creature.name).join(", ")}: babies grow up before enough cuddles.`,
        fixLabel: `Fix for ${breedCreature.name}`,
        fix: () => setRaise(raiseMin, Math.max(1, selBreed.cuddles || 1)),
      });
    }
    if (harvest >= 5 && !optHarvest) {
      out.push({
        bad: false,
        text: "Harvest is 5× or more without Optimized Harvesting Health, which causes server hitches.",
        fixLabel: "Turn on",
        fix: () => setByName("UseOptimizedHarvestingHealth", "True"),
      });
    }
    return out;
  }, [sp, overDiff, maxWild, breedWatch, harvest, optHarvest, pending, scope]);

  const pendingKeys = Object.keys(pending);
  const pendingRestart = pendingKeys.filter((k) => catalogByKey.get(k)?.apply_mode === "restart").length;

  const wipeWild = () =>
    track("Wiping wild dinos…", () => post("/api/console", { text: "DestroyWildDinos" }), {
      title: "Wild dinos wiped",
      description: "New spawns use the new levels.",
    });

  const commitPatch = async (patch: Record<string, string>, what: string) => {
    const prev: Record<string, string> = {};
    for (const k of Object.keys(patch)) prev[k] = savedValue(k);
    setSaving(true);
    const r = await track(
      `Saving ${what}…`,
      async () => {
        const body = scope === "cluster" ? { settings: patch } : { map_settings: { [scope]: patch } };
        const res = await putSettings<{ note: string; live?: LiveApplyReport }>(body);
        await onRefreshSettings();
        return res;
      },
      (res) => {
        const live = res.live;
        const restart = (live?.restart_reasons.length ?? 0) > 0;
        return {
          title: !live?.maps.length ? "Saved" : restart ? "Saved, restart needed" : "Saved and applied live",
          description: res.note,
          warn: restart,
          action: live?.difficulty_changed
            ? { label: "Wipe wild dinos", onClick: () => void wipeWild() }
            : { label: "Undo", onClick: () => void commitPatch(prev, "undo") },
        };
      },
    );
    if (r) {
      // Edits in other sections stay unsaved instead of being thrown away.
      setPending((p) => Object.fromEntries(Object.entries(p).filter(([k]) => !(k in patch))));
      setUndoSnapshot(prev);
    }
    setSaving(false);
  };

  const cards = useMemo<PresetCardData[]>(
    () => [
      ...cfg.templates.map((t) => {
        const m = TPL_NOTE.exec(t.note);
        const covers = m ? SECTION_IDS.filter((id) => m[1].split(",").includes(id)) : SECTION_IDS;
        return {
          id: `tpl:${t.id}`,
          name: t.name,
          tag: `Your template · ${covers.length === SECTION_IDS.length ? "every section" : covers.map((id) => SECTIONS.find((s) => s.id === id)!.label).join(", ")}`,
          values: t.settings,
          covers,
          templateId: t.id,
        };
      }),
      ...PRESETS.map((p) => ({ id: p.id, name: p.name, tag: p.tag, sourceLabel: p.sourceLabel, sourceUrl: p.sourceUrl, values: p.values, covers: SECTION_IDS })),
    ],
    [cfg.templates],
  );

  // What a card writes for the picked sections. Presets clear what other presets set and they don't;
  // a template restores its sections exactly, since it holds every set value in them (panel-only keys never saved).
  const planFor = (card: PresetCardData): Record<string, string> => {
    const targets = applyTo.filter((s) => card.covers.includes(s));
    const patch: Record<string, string> = {};
    const clear = card.templateId ? catalogByKey.keys() : RESETTABLE.values();
    for (const k of clear) if (catalogByKey.get(k)?.topic !== "Panel" && catalogByKey.has(k) && targets.includes(sectionOf(k)) && !(k in card.values)) patch[k] = "";
    for (const [k, v] of Object.entries(card.values)) if (catalogByKey.has(k) && targets.includes(sectionOf(k))) patch[k] = v;
    return patch;
  };

  const deleteTemplate = (card: PresetCardData) =>
    track(
      `Deleting ${card.name}…`,
      async () => {
        await post(`/api/templates/${card.templateId}/delete`);
        await onRefreshSettings();
        return true;
      },
      `Deleted template “${card.name}”`,
    );

  const saveTemplate = async (e: React.FormEvent) => {
    e.preventDefault();
    const name = tplName.trim();
    if (!name || tplSections.length === 0) return;
    const settings: Record<string, string> = {};
    for (const c of cfg.catalog) {
      const k = settingKey(c);
      const v = currentValue(k);
      if (v !== "" && tplSections.includes(sectionOf(k))) settings[k] = v;
    }
    const whole = tplSections.length === SECTION_IDS.length;
    const ok = await track(
      "Saving template…",
      async () => {
        await post("/api/templates", { name, note: whole ? "" : `sections: ${tplSections.join(",")}`, settings });
        await onRefreshSettings();
        return true;
      },
      `Saved template “${name}” (${sectionsLabel(tplSections)})`,
    );
    if (ok !== undefined) {
      setTplName("");
      setShowTplForm(false);
    }
  };

  const overrideTitle = cfg.official_maps.find((m) => m.map === scope)?.title || scope;
  const row = (item: CatalogItem, showKey = false) => {
    const k = settingKey(item);
    return (
      <SettingRow
        key={k}
        item={item}
        value={currentValue(k)}
        dirty={k in pending}
        unit={unit}
        showKey={showKey}
        overrideOn={scope !== "cluster" && cfg.map_settings?.[scope]?.[k] !== undefined ? overrideTitle : undefined}
        onChange={(v) => setVal(k, v)}
      />
    );
  };
  const rows = (names: readonly string[]) =>
    names
      .map((n) => catalogByName.get(n.toLowerCase()))
      .filter((x): x is CatalogItem => Boolean(x))
      .map((x) => row(x));

  const renderGroups = (groups: ReadonlyArray<SettingGroup>) => (
    <div>
      {groups.map((g) => (
        <div key={g.id} className="border-b border-line last:border-b-0">
          <div className="border-b border-line bg-surface-2/60 px-4 py-2">
            <div className="text-xs font-medium text-fg">{g.title}</div>
            {g.note && <div className="mt-0.5 text-xs text-subtle">{g.note}</div>}
          </div>
          <div className="divide-y divide-line">{rows(g.names)}</div>
        </div>
      ))}
    </div>
  );

  const buildAnywhereOnCount = BUILD_ANYWHERE_KEYS.filter((n) => boolByName(n, false)).length;
  const allBuildAnywhereOn = buildAnywhereOnCount === BUILD_ANYWHERE_KEYS.length;
  const enableBuildAnywhere = () => {
    for (const name of BUILD_ANYWHERE_KEYS) setByName(name, "True");
  };

  const searching = searchQ.trim().length > 0;
  const allFiltered = useMemo(() => {
    return cfg.catalog.filter((c) => {
      if (filterMode === "changed") {
        const v = currentValue(settingKey(c));
        if (!v || v.toLowerCase() === (c.default || "").toLowerCase()) return false;
      } else if (filterMode === "restart" && c.apply_mode !== "restart") return false;
      return matchesSettingQuery(c, searchQ);
    });
  }, [cfg.catalog, cfg.settings, cfg.map_settings, searchQ, filterMode, pending, scope]);

  const creaturePicker = (list: CreatureSpec[], value: string) => (
    <Select value={value} onChange={(e) => setCreatureName(e.target.value)} className="w-44" aria-label="Creature">
      {list.map((c) => (
        <option key={c.name} value={c.name}>
          {c.name}
        </option>
      ))}
    </Select>
  );

  let outcome: ReactNode = null;
  let outcomeActions: ReactNode = null;
  if (tab === "harvest") {
    const [ptera, argy, rexLv, maxLv] = MILESTONES.map((m) => levelCost(rates, m.level));
    outcome = (
      <>
        <Outcome icon="stone_pick" title="Stone pick on a river rock" sub={`${stonePickHits} hits`}>
          <Stat icon="flint">{stonePickFlint} flint</Stat>
          <Stat icon="stone">{stonePickStone} stone</Stat>
        </Outcome>
        <Outcome icon="metal_pick" title="Metal pick on a rich metal node" sub={`${yields.pickHits} swings`}>
          <Stat icon="metal">{metalPickNode} raw</Stat>
          <Stat icon="metal_ingot">{Math.floor(metalPickNode / 2)} ingots</Stat>
        </Outcome>
        <Outcome icon="anky" title="Ankylosaurus on metal" sub={`${yields.ankyHits} swings at 300% melee`}>
          <Stat icon="metal">{ankyNode} raw</Stat>
          <Stat icon="metal_ingot">{Math.floor(ankyNode / 2)} ingots</Stat>
        </Outcome>
        <Outcome icon="metal_wall" title="Small metal base (1,400 ingots)" sub={`Metal stacks to ${Math.round(300 * stackMult)}`}>
          <Stat icon="metal_pick">{nodesPick} nodes by hand</Stat>
          <Stat icon="anky">{nodesAnky} by Anky</Stat>
        </Outcome>
        <Outcome
          icon="argy"
          title="Crafting to the Ptera and Argy saddles"
          sub={`Level 38 (${ptera.xp.toLocaleString()} XP) and level 62 (${argy.xp.toLocaleString()} XP) · ${+xp.toFixed(2)}× XP`}
        >
          <Stat icon="wood">
            {ptera.rafts.toLocaleString()} · {argy.rafts.toLocaleString()} rafts
          </Stat>
          <Stat icon="narcotic">
            {ptera.narcotics.toLocaleString()} · {argy.narcotics.toLocaleString()} narcotics
          </Stat>
        </Outcome>
        <Outcome icon="rex" title="Hunting to the Rex saddle" sub={`Level 74 (${rexLv.xp.toLocaleString()} XP) · wild level ${maxWild} kills`}>
          <Stat icon="rex">{rexLv.rexKills.toLocaleString()} Rex</Stat>
          <Stat icon="raptor">{rexLv.alphaRaptorKills.toLocaleString()} Alpha Raptors</Stat>
          <span className="text-muted">Level 105: {maxLv.rexKills.toLocaleString()} Rex</span>
        </Outcome>
      </>
    );
  } else if (tab === "taming") {
    outcomeActions = creaturePicker(SORTED_CREATURES, creature.name);
    outcome = (
      <>
        <Outcome
          icon={creature.icon}
          title={`Taming a level ${maxWild} ${creature.name}`}
          sub={[creature.passive ? "Passive tame" : "Knockout tame", creature.diet !== "other" && creature.diet, `${+taming.toFixed(2)}× taming`].filter(Boolean).join(" · ")}
        >
          <Stat icon="kibble">
            {tame.kibbleCnt} · {durMin(tame.kibbleMin)}
          </Stat>
          <Stat icon="raw_prime_meat">
            {tame.primeCnt} · {durMin(tame.primeMin)}
          </Stat>
          <Stat icon="narcotic">
            {tame.kibbleNarc}–{tame.rawNarc}
          </Stat>
        </Outcome>
        <Outcome
          icon={creature.icon}
          title={`Knocking out a level ${maxWild} ${creature.name}`}
          sub={`${ko.torpor.toLocaleString()} torpor · about ${ko.avgHp.toLocaleString()} HP${creature.headMult > 1 ? ` · ${creature.headMult}× headshots` : ""}`}
        >
          <Stat icon="tranq_dart">{ko.darts} darts</Stat>
          <Stat icon="shocking_dart">{ko.shock} shocking</Stat>
          <Stat icon="tranq_arrow">
            <span className={ko.killRisk ? "text-red-400" : ""}>
              {ko.arrows} arrows{ko.killRisk ? ", may kill" : ""}
            </span>
          </Stat>
        </Outcome>
        <div className="grid grid-cols-2 gap-x-4 gap-y-2.5 px-4 py-2.5 text-xs sm:grid-cols-4">
          {TAME_BENCH.map(({ c, short }) => {
            const t = tamingStats(c, maxWild, taming, dinoFood);
            return (
              <div key={c.name} className="flex min-w-0 items-center gap-2" title={`${c.name}, level ${maxWild}`}>
                <ArkIcon slug={c.icon} size="md" />
                <div className="min-w-0">
                  <div className="truncate font-medium text-fg">
                    {short} {maxWild}
                  </div>
                  <div className="flex flex-wrap gap-x-2.5 font-mono text-fg-2">
                    <Stat icon="kibble">{durMin(t.kibbleMin)}</Stat>
                    <Stat icon="raw_prime_meat">{durMin(t.primeMin)}</Stat>
                  </div>
                </div>
              </div>
            );
          })}
        </div>
      </>
    );
  } else if (tab === "dinos") {
    outcomeActions = (
      <Button size="md" onClick={() => void wipeWild()}>
        Wipe wild dinos
      </Button>
    );
    outcome = (
      <>
        <Outcome icon={creature.icon} title={`Levels at difficulty ${+effDiff.toFixed(2)}`} sub={`Steps of ${Math.max(1, Math.round(maxWild / 30))} levels`}>
          <span>Wild {maxWild}</span>
          <span className="text-muted">Tek {maxTek}</span>
          <span className="text-muted">Tamed up to {perfectTame}</span>
        </Outcome>

        <Outcome
          icon="beacon"
          title="Bosses and supply crates"
          sub={`Bosses stay level 300; crates scale with difficulty (${((effDiff / 5) * loot).toFixed(2)}× official)`}
        >
          {hasCustomLevelsMod ? (
            <span className="text-emerald-400">Custom Dino Levels is on</span>
          ) : effDiff >= 8 && loot > 1 ? (
            <span className="text-amber-400">Lower crate quality to about 0.75×</span>
          ) : (
            <span className="text-muted">Balanced</span>
          )}
        </Outcome>
      </>
    );
  } else if (tab === "breeding") {
    outcomeActions = creaturePicker(BREEDABLE, breedCreature.name);
    outcome = breedWatch.map((b) => (
      <Outcome key={b.creature.name} icon={b.creature.icon} title={b.creature.name} sub={`Cuddle every ${durMin(b.cuddleMin)}`}>
        <Stat icon="egg">{durMin(b.hatchM)}</Stat>
        <Stat icon="imprint">{durMin(b.matureM)}</Stat>
        <span className={b.status === "ok" ? "text-emerald-400" : b.status === "tight" ? "text-amber-400" : "text-red-400"}>
          {b.status === "ok"
            ? `100% in ${b.cuddles} cuddle${b.cuddles === 1 ? "" : "s"}`
            : b.status === "tight"
              ? "100%, tight timing"
              : `${b.maxImprint}% max`}
        </span>
      </Outcome>
    ));
  } else if (tab === "building") {
    outcomeActions = (
      <Button size="md" variant={allBuildAnywhereOn ? "ghost" : "primary"} disabled={allBuildAnywhereOn} onClick={enableBuildAnywhere}>
        {allBuildAnywhereOn ? "Build Anywhere is on" : "Enable Build Anywhere"}
      </Button>
    );
    outcome = (
      <Outcome
        icon="metal_wall"
        title={`Build anywhere: ${buildAnywhereOnCount} of ${BUILD_ANYWHERE_KEYS.length} rules on`}
        sub={
          allBuildAnywhereOn
            ? "Terrain no-clip, prevention zones, supply drops, caves, crates on structures, and platform saddles are all open."
            : "Turns on terrain no-clip, prevention zones, supply drops, caves, crates on structures, and platform turrets in one click."
        }
      >
        <span className={allBuildAnywhereOn ? "text-emerald-400" : "text-muted"}>
          {boolByName("AlwaysAllowStructurePickup", false)
            ? "Always pickup on"
            : `${numByName("StructurePickupTimeAfterPlacement", 30)}s pickup`}
        </span>
        <span className="text-muted">Platform {numByName("PerPlatformMaxStructuresMultiplier", 1)}×</span>
      </Outcome>
    );
  } else if (tab === "world") {
    outcome = (
      <div className="space-y-2 px-4 py-3">
        <div className="flex justify-between text-xs">
          <span className="text-muted">Full day {durMin(dayMin + nightMin)}</span>
          <span className="font-mono">
            <span className="text-amber-300">Day {durMin(dayMin)}</span>
            <span className="text-subtle"> · </span>
            <span className="text-indigo-300">Night {durMin(nightMin)}</span>
          </span>
        </div>
        <div className="flex h-1.5 overflow-hidden rounded-full bg-line-strong">
          <div className="bg-amber-400/80" style={{ width: `${(dayMin / (dayMin + nightMin)) * 100}%` }} />
          <div className="bg-indigo-400/70" style={{ width: `${(nightMin / (dayMin + nightMin)) * 100}%` }} />
        </div>
      </div>
    );
  }

  return (
    <div className="space-y-4">
      {/* Scope, display unit, templates */}
      <div className="flex flex-wrap items-center gap-2">
        <Select
          aria-label="Scope"
          value={scope}
          onChange={(e) => {
            setScope(e.target.value);
            setPending({});
          }}
          className="w-full sm:w-52"
        >
          <option value="cluster">Every map</option>
          {cfg.official_maps
            .filter((m) => m.on)
            .map((m) => (
              <option key={m.map} value={m.map}>
                Only {m.title}
              </option>
            ))}
        </Select>
        <div className="hidden flex-1 sm:block" />
        <div className="flex w-full flex-wrap items-center gap-2 sm:w-auto">
          <Segmented
            value={unit}
            onChange={setUnit}
            options={[
              ["x", "1.5×"],
              ["pct", "150%"],
            ]}
          />
          <Button size="md" onClick={() => setShowTplForm((v) => !v)}>
            <BookmarkPlus className="h-3.5 w-3.5" />
            Save as template
          </Button>
          {undoSnapshot && (
            <Button variant="ghost" disabled={saving} onClick={() => void commitPatch(undoSnapshot, "undo")}>
              <RotateCcw className="h-3.5 w-3.5" />
              Undo
            </Button>
          )}
        </div>
      </div>

      {showTplForm && (
        <form onSubmit={saveTemplate} className="space-y-2 rounded-lg border border-line bg-surface px-4 py-3">
          <div className="flex flex-wrap items-center gap-2">
            <span className="text-xs text-muted">Save</span>
            <SectionToggles value={tplSections} onChange={setTplSections} />
          </div>
          <div className="flex items-center gap-2">
            <Input autoFocus value={tplName} onChange={(e) => setTplName(e.target.value)} placeholder="Template name, e.g. Our Island duo" />
            <Button type="submit" variant="primary" disabled={!tplName.trim() || tplSections.length === 0}>
              Save {tplSections.length === SECTION_IDS.length ? "template" : sectionsLabel(tplSections)}
            </Button>
            <Button variant="ghost" onClick={() => setShowTplForm(false)}>
              Cancel
            </Button>
          </div>
        </form>
      )}

      <PresetCards
        cards={cards}
        headlines={applyTo.length === SECTION_IDS.length ? HEADLINES.all : applyTo.flatMap((id) => HEADLINES[id])}
        applyTo={applyTo}
        onApplyTo={setApplyTo}
        plan={planFor}
        current={currentValue}
        keyOf={(name) => {
          const it = catalogByName.get(name.toLowerCase());
          return it ? settingKey(it) : undefined;
        }}
        item={(k) => catalogByKey.get(k)}
        unit={unit}
        saving={saving}
        onApply={(card, patch) => {
          const targets = applyTo.filter((s) => card.covers.includes(s));
          void commitPatch(patch, targets.length === SECTION_IDS.length ? card.name : `${sectionsLabel(targets)} from ${card.name}`);
        }}
        onDelete={(card) => void deleteTemplate(card)}
      />

      <Card className="overflow-hidden">
        <Tabs
          value={tab}
          onChange={setTab}
          tabs={[
            ...SECTIONS.map((sec) => [sec.id, sec.label] as const),
            ["all", `All settings`],
          ]}
        />

        <div className="flex flex-wrap items-center gap-2 border-b border-line px-4 py-2.5">
          <div className="relative min-w-[200px] flex-1">
            <Search className="pointer-events-none absolute left-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-subtle" />
            <Input
              value={searchQ}
              onChange={(e) => setSearchQ(e.target.value)}
              placeholder={`Search all ${cfg.catalog.length} settings (build anywhere, tamed health, water, oxy, melee…)`}
              className={searching ? "pl-8 pr-8" : "pl-8"}
            />
            {searching && (
              <button
                type="button"
                aria-label="Clear search"
                onClick={() => setSearchQ("")}
                className="absolute right-2 top-1/2 -translate-y-1/2 rounded p-0.5 text-subtle hover:text-fg"
              >
                <X className="h-3.5 w-3.5" />
              </button>
            )}
          </div>
          {(searching || tab === "all") && (
            <Segmented
              value={filterMode}
              onChange={setFilterMode}
              options={[
                ["all", "All"],
                ["changed", "Changed"],
                ["restart", "Needs restart"],
              ]}
            />
          )}
          {searching && (
            <span className="text-xs text-muted">
              {allFiltered.length} match{allFiltered.length === 1 ? "" : "es"}
            </span>
          )}
        </div>

        {searching || tab === "all" ? (
          <div>
            <div className="max-h-[560px] divide-y divide-line overflow-y-auto">
              {allFiltered.length === 0 ? (
                <Empty>{searching ? `No settings match “${searchQ.trim()}”.` : "No settings match."}</Empty>
              ) : (
                allFiltered.map((c) => row(c, true))
              )}
            </div>
            {tab === "all" && owner && (
              <RawIniBox
                extra={cfg.extra_ini || {}}
                onSave={(extra) =>
                  track(
                    "Saving raw ini lines…",
                    async () => {
                      const r = await putSettings<{ note: string }>({ extra_ini: extra });
                      await onRefreshSettings();
                      return r;
                    },
                    (r) => ({ title: "Saved", description: r.note }),
                  ).then(() => undefined)
                }
              />
            )}
          </div>
        ) : (
          <>
            {guards.length > 0 && (
              <div className="divide-y divide-line border-b border-line">
                {guards.map((g, i) => (
                  <div key={i} className="flex flex-wrap items-center justify-between gap-2 px-4 py-2 text-xs">
                    <span className={`inline-flex items-start gap-2 ${g.bad ? "text-red-300" : "text-amber-200"}`}>
                      <AlertTriangle className="mt-0.5 h-3.5 w-3.5 shrink-0" />
                      {g.text}
                    </span>
                    <Button size="sm" onClick={g.fix}>
                      {g.fixLabel}
                    </Button>
                  </div>
                ))}
              </div>
            )}

            {outcome && (
              <div className="border-b border-line bg-surface-2">
                {outcomeActions && (
                  <div className="flex flex-wrap items-center justify-between gap-2 px-4 pt-3">
                    <span className="text-xs font-medium text-muted">In game with these settings</span>
                    <div className="flex items-center gap-2">{outcomeActions}</div>
                  </div>
                )}
                <div className="divide-y divide-line/60">{outcome}</div>
              </div>
            )}

            {tab === "dinos" && (
              <div className="divide-y divide-line">
                <ControlRow
                  label="Wild level cap"
                  note="Official is 150. Sets the difficulty for you; wipe wild dinos after saving."
                  dirty={["OverrideOfficialDifficulty", "DifficultyOffset"].some((n) => {
                    const it = catalogByName.get(n.toLowerCase());
                    return it ? settingKey(it) in pending : false;
                  })}
                >
                  <Slider label="Wild level cap" min={30} max={600} step={30} value={maxWild} onChange={setWildCap} className="min-w-0 flex-1" />
                  <span className="w-12 shrink-0" />
                  <NumberField label="Wild level cap" value={maxWild} unit={null} int onChange={(n) => n !== null && setWildCap(n)} />
                  <span className="w-7" />
                </ControlRow>
                {rows(TAB_KEYS.dinos)}
              </div>
            )}

            {tab === "breeding" && (
              <div className="divide-y divide-line">
                <ControlRow
                  label={`${breedCreature.name} raise time`}
                  note="Baby to adult. Sets the mature speed and keeps the imprint count."
                  dirty={["BabyMatureSpeedMultiplier"].some((n) => {
                    const it = catalogByName.get(n.toLowerCase());
                    return it ? settingKey(it) in pending : false;
                  })}
                >
                  <Slider
                    label="Raise time"
                    min={0}
                    max={1000}
                    value={toLogPos(raiseMin, raiseRange.min, raiseRange.max)}
                    onChange={(p) => setRaise(fromLogPos(p, raiseRange.min, raiseRange.max), Math.max(1, selBreed.cuddles))}
                    className="min-w-0 flex-1"
                  />
                  <span className="w-12 shrink-0" />
                  <span className="w-24 shrink-0 pr-6 text-right font-mono text-xs text-fg">{durMin(raiseMin)}</span>
                  <span className="w-7" />
                </ControlRow>
                <ControlRow
                  label="Cuddles for 100% imprint"
                  note="Sets the cuddle interval to fit the raise time."
                  dirty={["BabyCuddleIntervalMultiplier"].some((n) => {
                    const it = catalogByName.get(n.toLowerCase());
                    return it ? settingKey(it) in pending : false;
                  })}
                >
                  <Slider
                    label="Cuddles for 100% imprint"
                    min={1}
                    max={12}
                    step={1}
                    value={Math.max(1, Math.min(12, selBreed.cuddles))}
                    onChange={(n) => setRaise(raiseMin, n)}
                    className="min-w-0 flex-1"
                  />
                  <span className="w-12 shrink-0" />
                  <span className="w-24 shrink-0 pr-6 text-right font-mono text-xs text-fg">
                    {selBreed.cuddles} cuddle{selBreed.cuddles === 1 ? "" : "s"}
                  </span>
                  <span className="w-7" />
                </ControlRow>
                {rows(TAB_KEYS.breeding)}
              </div>
            )}

            {tab === "building" && renderGroups(BUILDING_GROUPS)}

            {tab === "stats" && (
              <div>
                {renderGroups(STATS_GROUPS)}
                <details className="border-t border-line">
                  <summary className="cursor-pointer px-4 py-3 text-xs font-medium text-muted hover:text-fg">
                    Advanced dino &amp; base stat scaling (tame bonus add, taming affinity, wild dino stats, player base stats)
                  </summary>
                  <div className="border-t border-line">{renderGroups(STATS_ADVANCED_GROUPS)}</div>
                </details>
              </div>
            )}

            {(tab === "harvest" || tab === "taming" || tab === "world") && (
              <div className="divide-y divide-line">{rows(TAB_KEYS[tab])}</div>
            )}
          </>
        )}
      </Card>

      {pendingKeys.length > 0 && (
        <div className="pointer-events-none fixed inset-x-0 bottom-16 z-40 flex justify-center px-3 md:bottom-5">
          <div className="pointer-events-auto flex w-full max-w-lg items-center justify-between gap-3 rounded-lg border border-line-strong bg-surface px-4 py-2.5 shadow-2xl shadow-black/50">
            <div className="text-xs">
              <span className="font-medium text-fg">
                {pendingKeys.length} unsaved change{pendingKeys.length > 1 ? "s" : ""}
              </span>
              <span className="text-muted">
                {pendingRestart ? ` · ${pendingRestart} need${pendingRestart > 1 ? "" : "s"} a restart` : " · applies live"}
              </span>
            </div>
            <div className="flex items-center gap-1.5">
              <Button variant="ghost" onClick={() => setPending({})}>
                Discard
              </Button>
              <Button
                variant="primary"
                disabled={saving}
                onClick={() => void commitPatch(pending, `${pendingKeys.length} change${pendingKeys.length > 1 ? "s" : ""}`)}
              >
                Save
              </Button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}

function Outcome({ icon, title, sub, children }: { icon: string; title: string; sub?: string; children: ReactNode }) {
  return (
    <div className="flex flex-wrap items-center justify-between gap-x-4 gap-y-1.5 px-4 py-2.5 text-xs">
      <div className="flex min-w-0 items-center gap-2.5">
        <ArkIcon slug={icon} size="md" />
        <div className="min-w-0">
          <div className="font-medium text-fg">{title}</div>
          {sub && <div className="text-subtle">{sub}</div>}
        </div>
      </div>
      <div className="flex flex-wrap items-center gap-3 pl-[38px] font-mono text-fg-2 sm:pl-0">{children}</div>
    </div>
  );
}

function Stat({ icon, children }: { icon: string; children: ReactNode }) {
  return (
    <span className="inline-flex items-center gap-1.5">
      <ArkIcon slug={icon} size="sm" />
      {children}
    </span>
  );
}

function RawIniBox({ extra, onSave }: { extra: Record<string, string>; onSave: (next: Record<string, string>) => Promise<void> }) {
  const [gus, setGus] = useState(extra["GameUserSettings.ini"] || "");
  const [game, setGame] = useState(extra["Game.ini"] || "");
  const area =
    "w-full rounded-md border border-line-strong bg-bg p-2.5 font-mono text-xs text-fg focus:border-accent/60 focus:outline-none focus:ring-2 focus:ring-accent/15";
  return (
    <details className="border-t border-line">
      <summary className="cursor-pointer px-4 py-3 text-xs text-muted hover:text-fg">Raw ini lines (owner)</summary>
      <div className="space-y-3 px-4 pb-4">
        <label className="block space-y-1">
          <span className="text-xs text-muted">GameUserSettings.ini</span>
          <textarea value={gus} onChange={(e) => setGus(e.target.value)} rows={4} className={area} />
        </label>
        <label className="block space-y-1">
          <span className="text-xs text-muted">Game.ini</span>
          <textarea value={game} onChange={(e) => setGame(e.target.value)} rows={4} className={area} />
        </label>
        <Button variant="primary" onClick={() => void onSave({ "GameUserSettings.ini": gus, "Game.ini": game })}>
          Save raw lines
        </Button>
      </div>
    </details>
  );
}

