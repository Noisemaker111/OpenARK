import { mapArt, mapColour } from "../lib/maps";
// Rates & Rules: every server setting by page (rates, breeding, stats, creatures, building, world), by search or by filter, with what the numbers mean in game.
import { useMemo, useState, type ReactNode } from "react";
import { AlertTriangle, Bookmark, ChevronRight, History, Search, Undo2, X } from "lucide-react";
import type { CatalogItem, CreatureSpec, LiveApplyReport, SettingsResp } from "../lib/types";
import { durMin, post, putSettings } from "../lib/api";
import {
  BUILD_ANYWHERE_KEYS,
  CREATURES,
  PAGES,
  PAGE_NAMES,
  PRESETS,
  SECTION_IDS,
  SP,
  type PageId,
  type SectionId,
  type SettingGroup,
  type StatView,
  breedingStats,
  harvestYields,
  knockoutStats,
  levelCost,
  matchesSettingQuery,
  ratesOf,
  sameSetting,
  sectionOf,
  sectionsLabel,
  settingKey,
  settingSearchRank,
  solveRaise,
  tamingSettingsOf,
  tamingStats,
  templateNote,
  templateScope,
} from "../lib/arkData";
import { type RateUnit, fromLogPos, iniNumber, toLogPos } from "../lib/rates";
import { track } from "../lib/notify";
import { ArkIcon } from "../components/ArkIcon";
import { type ApplyPage, type PresetCardData, PresetDrawer } from "../components/PresetDrawer";
import { ControlRow, NumberField, SettingRow } from "../components/SettingRow";
import { SettingsAiBar } from "../components/SettingsAiBar";
import { SettingsHistoryDrawer } from "../components/SettingsHistoryDrawer";
import {
  BabyClockVisualizer,
  BaseRegrowVisualizer,
  CliffFallVisualizer,
  DamageCompareVisualizer,
  DayNightDialVisualizer,
  DecayTimerVisualizer,
  UnverifiedSettingNotice,
  WildCapVisualizer,
} from "../components/SettingVisualizers";
import { StatMatrix } from "../components/StatMatrix";
import { TamingPreview } from "../components/TamingPreview";
import { Button, Card, Empty, Input, Segmented, Select, Slider, Switch } from "../components/ui";

type NavId = PageId | "all";
type FilterMode = "all" | "changed" | "restart" | "pending";
interface GroupExtra {
  action?: ReactNode;
  lead?: ReactNode;
  tail?: ReactNode;
}

const NAV: ReadonlyArray<{ id: NavId; label: string; short: string }> = [
  ...PAGES.map(({ id, label, short }) => ({ id, label, short })),
  { id: "all", label: "All settings", short: "All" },
];
const RESETTABLE = new Set(PRESETS.flatMap((p) => Object.keys(p.values)));

const SORTED_CREATURES = [...CREATURES].sort((a, b) => a.name.localeCompare(b.name));
const BREEDABLE = SORTED_CREATURES.filter((c) => c.matureMin > 0);
// Early, mid and late tames, so the taming speed row shows its effect across the game at once.
const TAME_BENCH = (
  [
    ["Pteranodon", "Ptera"],
    ["Argentavis", "Argy"],
    ["Rex", "Rex"],
    ["Giganotosaurus", "Giga"],
  ] as const
).flatMap(([name, short]) => CREATURES.filter((c) => c.name === name).map((c) => ({ c, short })));
const IMPRINT_WATCH = ["Rex", "Giganotosaurus", "Argentavis", "Fire Wyvern", "Dodo"];

function loadUnit(): RateUnit {
  try {
    return localStorage.getItem("ark-rate-unit") === "pct" ? "pct" : "x";
  } catch {
    return "x";
  }
}

// The open page rides in the hash after the tab ("#rates/building"), so a phone that reloads the tab comes back to it.
function pageFromHash(): NavId | null {
  const sub = window.location.hash.replace("#", "").split("/")[1];
  return NAV.find((n) => n.id === sub)?.id ?? null;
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
  const [page, setPageState] = useState<NavId>(() => pageFromHash() ?? "rates");
  const [searchQ, setSearchQ] = useState(initialSearch);
  const [filterMode, setFilterMode] = useState<FilterMode>("all");
  const [unit, setUnitState] = useState<RateUnit>(loadUnit);
  const [pending, setPending] = useState<Record<string, string>>({});
  const [saving, setSaving] = useState(false);
  const [undoSnapshot, setUndoSnapshot] = useState<Record<string, string> | null>(null);
  const [creatureName, setCreatureName] = useState("Rex");
  const [statView, setStatView] = useState<StatView>("level");
  const [presetsOpen, setPresetsOpen] = useState(false);
  const [historyOpen, setHistoryOpen] = useState(false);
  const [applyPage, setApplyPage] = useState<ApplyPage>("all");
  const [unfolded, setUnfolded] = useState<ReadonlySet<string>>(new Set<string>());

  const setUnit = (u: RateUnit) => {
    setUnitState(u);
    try {
      localStorage.setItem("ark-rate-unit", u);
    } catch {}
  };
  const setPage = (p: NavId) => {
    setPageState(p);
    setSearchQ("");
    setFilterMode("all");
    const tab = window.location.hash.replace("#", "").split("/")[0] || "rates";
    window.history.replaceState(null, "", `${window.location.pathname}${window.location.search}#${tab}/${p}`);
    window.scrollTo({ top: 0 });
  };
  const toggleFold = (id: string) =>
    setUnfolded((prev) => {
      const next = new Set(prev);
      if (!next.delete(id)) next.add(id);
      return next;
    });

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

  const itemOf = (name: string): CatalogItem | undefined => catalogByName.get(name.toLowerCase());
  const itemsOf = (names: readonly string[]): CatalogItem[] => names.map(itemOf).filter((x): x is CatalogItem => Boolean(x));

  const savedValue = (k: string): string => {
    if (scope !== "cluster") {
      const ov = cfg.map_settings?.[scope]?.[k];
      if (ov !== undefined) return ov;
    }
    return cfg.settings[k] ?? "";
  };
  const currentValue = (k: string): string => (k in pending ? pending[k] : savedValue(k));
  const isChanged = (c: CatalogItem): boolean => {
    const v = currentValue(settingKey(c));
    return v !== "" && !sameSetting(v, c.default || "");
  };

  const setVal = (k: string, v: string) =>
    setPending((prev) => {
      const next = { ...prev };
      if (v === savedValue(k)) delete next[k];
      else next[k] = v;
      return next;
    });

  const savedNumByName = (name: string, def: number): number => {
    const item = itemOf(name);
    const raw = item ? savedValue(settingKey(item)) : "";
    const n = Number(raw);
    return raw === "" || !Number.isFinite(n) ? def : n;
  };
  const savedBoolByName = (name: string, def: boolean): boolean => {
    const item = itemOf(name);
    const raw = item ? savedValue(settingKey(item)) : "";
    return raw === "" ? def : /^true$/i.test(raw);
  };
  const numByName = (name: string, def: number): number => {
    const item = itemOf(name);
    const raw = item ? currentValue(settingKey(item)) : "";
    const n = Number(raw);
    return raw === "" || !Number.isFinite(n) ? def : n;
  };
  const boolByName = (name: string, def: boolean): boolean => {
    const item = itemOf(name);
    const raw = item ? currentValue(settingKey(item)) : "";
    return raw === "" ? def : /^true$/i.test(raw);
  };
  const setByName = (name: string, val: string) => {
    const item = itemOf(name);
    if (item) setVal(settingKey(item), val);
  };
  // Leaves a switch that already reads this way alone, so flipping a group on and off again isn't an edit.
  const setFlag = (name: string, on: boolean) => {
    const item = itemOf(name);
    if (!item) return;
    const k = settingKey(item);
    const saved = savedValue(k);
    const savedOn = /^true$/i.test(saved === "" ? item.default : saved);
    setVal(k, savedOn === on ? saved : on ? "True" : "False");
  };
  const anyDirty = (names: readonly string[]): boolean => itemsOf(names).some((it) => settingKey(it) in pending);

  // What the current values mean in game
  const rates = ratesOf(numByName, boolByName);
  const { sp, hatch, mature, cuddleInt, imprintAmt } = rates;
  const tameSettings = tamingSettingsOf(rates);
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
  const spoil = numByName("GlobalSpoilingTimeMultiplier", 1);
  const dayCycle = numByName("DayCycleSpeedScale", 1);
  const dayMin = 39.5 / Math.max(0.05, dayCycle * numByName("DayTimeSpeedScale", 1));
  const nightMin = 10.5 / Math.max(0.05, dayCycle * numByName("NightTimeSpeedScale", 1));
  const hasCustomLevelsMod = cfg.mods.includes("2182894352");
  const yields = harvestYields(rates);
  const argyLv = levelCost(rates, 62);
  const rexLv = levelCost(rates, 74);

  const creature: CreatureSpec = CREATURES.find((c) => c.name === creatureName) || CREATURES[0];
  const breedCreature: CreatureSpec = creature.matureMin > 0 ? creature : BREEDABLE.find((c) => c.name === "Rex") || BREEDABLE[0];
  const ko = knockoutStats(creature, maxWild);
  const tame = tamingStats(creature, maxWild, tameSettings);
  const selBreed = breedingStats(breedCreature, hatch, mature, cuddleInt, imprintAmt);
  const breedWatch = [breedCreature, ...CREATURES.filter((c) => IMPRINT_WATCH.includes(c.name) && c.matureMin > 0 && c.name !== breedCreature.name)].map(
    (c) => ({ creature: c, ...breedingStats(c, hatch, mature, cuddleInt, imprintAmt) }),
  );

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

  // Settings that quietly break something, shown on the page that fixes them.
  const guards: Array<{ page: PageId; bad: boolean; text: string; fixLabel: string; fix: () => void }> = [];
  if (sp) {
    guards.push({
      page: "rates",
      bad: true,
      text: "Singleplayer Settings is on: it quietly multiplies taming by 2.5 and maturing by 36.8.",
      fixLabel: "Turn off",
      fix: () => setByName("bUseSingleplayerSettings", "False"),
    });
  }
  if (harvest >= 5 && !optHarvest) {
    guards.push({
      page: "rates",
      bad: false,
      text: "Harvest is 5× or more without Optimized Harvesting Health, which causes server hitches.",
      fixLabel: "Turn on",
      fix: () => setByName("UseOptimizedHarvestingHealth", "True"),
    });
  }
  const brokenImprint = breedWatch.filter((b) => b.status === "broken");
  if (brokenImprint.length > 0) {
    guards.push({
      page: "breeding",
      bad: true,
      text: `100% imprint can't be reached on ${brokenImprint.map((b) => b.creature.name).join(", ")}: babies grow up before enough cuddles.`,
      fixLabel: `Fix for ${breedCreature.name}`,
      fix: () => setRaise(raiseMin, Math.max(1, selBreed.cuddles || 1)),
    });
  }
  if (overDiff <= 0) {
    guards.push({
      page: "dinos",
      bad: false,
      text: `Official difficulty isn't set, so The Island caps wild dinos at level ${maxWild} instead of 150.`,
      fixLabel: "Set level 150",
      fix: () => setWildCap(150),
    });
  }

  const pendingKeys = Object.keys(pending);
  const pendingRestart = pendingKeys.filter((k) => catalogByKey.get(k)?.apply_mode === "restart").length;
  const pendingLive = pendingKeys.length - pendingRestart;
  const overrideTitle = cfg.official_maps.find((m) => m.map === scope)?.title || scope;
  const scopeLabel = scope === "cluster" ? "every map" : `${overrideTitle} only`;

  const wipeWild = () =>
    track("Wiping wild dinos…", () => post("/api/console", { text: "DestroyWildDinos" }), {
      title: "Wild dinos wiped",
      description: "New spawns use the new levels.",
    });

  const commitToTargets = async (patch: Record<string, string>, targetMaps: string[] | "cluster", what: string) => {
    setSaving(true);
    const body =
      targetMaps === "cluster"
        ? { settings: patch }
        : { map_settings: Object.fromEntries(targetMaps.map((m) => [m, patch])) };
    await track(
      `Applying ${what}…`,
      async () => {
        const res = await putSettings<{ note: string; live?: LiveApplyReport }>(body);
        await onRefreshSettings();
        return res;
      },
      (res) => ({
        title: (res.live?.restart_reasons.length ?? 0) > 0 ? "Saved, restart needed" : "Applied live",
        description: res.note,
        warn: (res.live?.restart_reasons.length ?? 0) > 0,
      }),
    );
    setSaving(false);
  };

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
      // Edits the patch didn't touch stay unsaved instead of being thrown away.
      setPending((p) => Object.fromEntries(Object.entries(p).filter(([k]) => !(k in patch))));
      setUndoSnapshot(prev);
    }
    setSaving(false);
  };

  const cards: PresetCardData[] = [
    ...cfg.templates.map((t) => {
      const { covers, exact } = templateScope(t.note);
      return { id: `tpl:${t.id}`, name: t.name, tag: `Your template · ${sectionsLabel(covers)}`, values: t.settings, covers, exact, templateId: t.id };
    }),
    ...PRESETS.map((p) => ({
      id: p.id,
      name: p.name,
      tag: p.tag,
      sourceLabel: p.sourceLabel,
      sourceUrl: p.sourceUrl,
      values: p.values,
      covers: SECTION_IDS,
      exact: false,
    })),
  ];

  // What a card writes for the picked sections. A template that holds every set value of its sections restores them
  // exactly; a preset (or an older template) only clears what some preset sets and it doesn't.
  const planFor = (card: PresetCardData, targets: SectionId[]): Record<string, string> => {
    const patch: Record<string, string> = {};
    const clear = card.templateId && card.exact ? catalogByKey.keys() : RESETTABLE.values();
    for (const k of clear) if (catalogByKey.has(k) && targets.includes(sectionOf(k)) && !(k in card.values)) patch[k] = "";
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

  const saveTemplate = async (name: string, sections: SectionId[]): Promise<boolean> => {
    const settings: Record<string, string> = {};
    for (const c of cfg.catalog) {
      const k = settingKey(c);
      const v = currentValue(k);
      if (v !== "" && sections.includes(sectionOf(k))) settings[k] = v;
    }
    const ok = await track(
      "Saving template…",
      async () => {
        await post("/api/templates", { name, note: templateNote(sections), settings });
        await onRefreshSettings();
        return true;
      },
      `Saved template “${name}” (${sectionsLabel(sections)})`,
    );
    return ok === true;
  };

  // The in-game result of a setting, shown on its own row.
  const outcomes: Record<string, ReactNode> = {
    HarvestAmountMultiplier: (
      <>
        <Fact icon="metal_pick">{yields.pickMetal.toLocaleString()} metal per rich node</Fact>
        <Fact icon="anky">{yields.ankyMetal.toLocaleString()} by Anky</Fact>
        <Fact icon="stone_pick">
          {yields.stone.toLocaleString()} stone, {yields.flint.toLocaleString()} flint per rock
        </Fact>
      </>
    ),
    HarvestHealthMultiplier: (
      <Fact>
        A river rock lasts {yields.rockHits} hits, a rich metal node {yields.pickHits} swings
      </Fact>
    ),
    XPMultiplier: (
      <>
        <Fact icon="narcotic">{argyLv.narcotics.toLocaleString()} narcotics crafted to level 62 (Argy saddle)</Fact>
        <Fact icon="rex">
          {rexLv.rexKills.toLocaleString()} level {maxWild} Rex kills to level 74 (Rex saddle)
        </Fact>
      </>
    ),
    TamingSpeedMultiplier: (
      <>
        <span className="text-muted">Level {maxWild} on kibble</span>
        {TAME_BENCH.map(({ c, short }) => (
          <Fact key={c.name} icon={c.icon}>
            {short} {durMin(tamingStats(c, maxWild, tameSettings).kibbleMin)}
          </Fact>
        ))}
      </>
    ),
    ItemStackSizeMultiplier: <Fact icon="metal">Metal stacks to {Math.round(300 * stackMult).toLocaleString()}</Fact>,
    SupplyCrateLootQualityMultiplier: <Fact icon="beacon">Crates roll {((effDiff / 5) * loot).toFixed(2)}× official quality at your difficulty</Fact>,
    EggHatchSpeedMultiplier: (
      <Fact icon="egg">
        {breedCreature.name} hatch or gestation takes {durMin(selBreed.hatchM)}
      </Fact>
    ),
    BabyMatureSpeedMultiplier: (
      <Fact icon={breedCreature.icon}>
        {breedCreature.name} grows up in {durMin(selBreed.matureM)}
      </Fact>
    ),
    BabyCuddleIntervalMultiplier: <Fact icon="imprint">A cuddle every {durMin(selBreed.cuddleMin)}</Fact>,
    BabyImprintAmountMultiplier: (
      <Fact icon="imprint">
        {selBreed.pctPer}% per cuddle on a {breedCreature.name}
      </Fact>
    ),
    OverrideOfficialDifficulty: <Fact>Wild dinos up to level {maxWild}</Fact>,
    DayCycleSpeedScale: <Fact>A full day takes {durMin(dayMin + nightMin)}</Fact>,
    DayTimeSpeedScale: <Fact>Daylight lasts {durMin(dayMin)}</Fact>,
    NightTimeSpeedScale: <Fact>Night lasts {durMin(nightMin)}</Fact>,
    GlobalSpoilingTimeMultiplier: <Fact>Raw meat keeps {durMin(10 * spoil)} in your inventory</Fact>,
    bUseSingleplayerSettings: sp ? <Fact>On: taming ×2.5 and maturing ×36.8 on top of the numbers you set</Fact> : null,
  };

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
        outcome={showKey ? undefined : outcomes[item.name]}
        onChange={(v) => setVal(k, v)}
      />
    );
  };

  const group = (g: SettingGroup, extra: GroupExtra = {}) => {
    const items = itemsOf(g.names);
    const open = !g.folded || unfolded.has(g.id);
    const changed = items.filter(isChanged).length;
    return (
      <Card key={g.id} className="overflow-hidden">
        {g.folded ? (
          <button
            type="button"
            aria-expanded={open}
            onClick={() => toggleFold(g.id)}
            className="flex w-full items-center justify-between gap-3 px-4 py-2.5 text-left transition-colors hover:bg-hover/40"
          >
            <span className="inline-flex min-w-0 items-center gap-2">
              <ChevronRight className={`h-4 w-4 shrink-0 text-subtle transition-transform ${open ? "rotate-90" : ""}`} />
              <span className="text-sm font-semibold text-fg">{g.title}</span>
            </span>
            <span className="shrink-0 text-xs text-subtle">
              {items.length} settings{changed ? ` · ${changed} changed` : ""}
            </span>
          </button>
        ) : (
          <GroupHead title={g.title} note={g.note} action={extra.action} />
        )}
        {open && (
          <div className={`divide-y divide-line ${g.folded ? "border-t border-line" : ""}`}>
            {extra.lead}
            {items.map((it) => row(it))}
            {extra.tail}
          </div>
        )}
      </Card>
    );
  };

  const creaturePicker = (list: CreatureSpec[], value: string) => (
    <Select value={value} onChange={(e) => setCreatureName(e.target.value)} className="w-44 shrink-0" aria-label="Creature">
      {list.map((c) => (
        <option key={c.name} value={c.name}>
          {c.name}
        </option>
      ))}
    </Select>
  );

  const pageBody = (id: PageId): ReactNode => {
    const def = PAGES.find((p) => p.id === id);
    if (!def) return null;
    const extras: Record<string, GroupExtra> = {};
    let top: ReactNode = null;

    if (id === "rates") {
      extras.harvest = {
        tail: (
          <BaseRegrowVisualizer
            nowStructReplenish={savedNumByName("ResourceNoReplenishRadiusStructures", 1.0)}
            afterStructReplenish={numByName("ResourceNoReplenishRadiusStructures", 1.0)}
            nowStructPrevent={savedNumByName("StructurePreventResourceRadiusMultiplier", 1.0)}
            afterStructPrevent={numByName("StructurePreventResourceRadiusMultiplier", 1.0)}
            nowPlayerRadius={savedNumByName("ResourceNoReplenishRadiusPlayers", 1.0)}
            afterPlayerRadius={numByName("ResourceNoReplenishRadiusPlayers", 1.0)}
            nowRespawnPeriod={savedNumByName("ResourcesRespawnPeriodMultiplier", 1.0)}
            afterRespawnPeriod={numByName("ResourcesRespawnPeriodMultiplier", 1.0)}
            onPickPreset={(preset) => {
              for (const [k, v] of Object.entries(preset.changes)) setByName(k, v);
            }}
          />
        ),
      };
      extras.taming = {
        tail: <TamingPreview creature={creature} wildLvl={maxWild} tame={tame} ko={ko} picker={creaturePicker(SORTED_CREATURES, creature.name)} />,
      };
    } else if (id === "breeding") {
      extras.babies = {
        lead: (
          <BabyClockVisualizer
            species={breedCreature}
            nowHatch={savedNumByName("EggHatchSpeedMultiplier", 1.0)}
            nowMature={savedNumByName("BabyMatureSpeedMultiplier", 1.0)}
            nowCuddle={savedNumByName("BabyCuddleIntervalMultiplier", 1.0)}
            nowImprint={savedNumByName("BabyImprintAmountMultiplier", 1.0)}
            nowMating={savedNumByName("MatingIntervalMultiplier", 1.0)}
            nowSp={savedBoolByName("bUseSingleplayerSettings", false)}
            afterHatch={numByName("EggHatchSpeedMultiplier", 1.0)}
            afterMature={numByName("BabyMatureSpeedMultiplier", 1.0)}
            afterCuddle={numByName("BabyCuddleIntervalMultiplier", 1.0)}
            afterImprint={numByName("BabyImprintAmountMultiplier", 1.0)}
            afterMating={numByName("MatingIntervalMultiplier", 1.0)}
            afterSp={sp}
          />
        ),
      };
      top = (
        <Card className="overflow-hidden">
          <GroupHead
            title="Raise planner"
            note="Pick a creature and drag to the raise you want. It sets the mature speed and cuddle interval below."
            action={creaturePicker(BREEDABLE, breedCreature.name)}
          />
          <div className="divide-y divide-line">
            <ControlRow stack label={`${breedCreature.name} raise time`} note="Baby to adult" dirty={anyDirty(["BabyMatureSpeedMultiplier"])}>
              <Slider
                label="Raise time"
                min={0}
                max={1000}
                value={toLogPos(raiseMin, raiseRange.min, raiseRange.max)}
                onChange={(p) => setRaise(fromLogPos(p, raiseRange.min, raiseRange.max), Math.max(1, selBreed.cuddles))}
                className="min-w-0 flex-1"
              />
              <span className="w-24 shrink-0 text-right font-mono text-xs text-fg">{durMin(raiseMin)}</span>
            </ControlRow>
            <ControlRow
              stack
              label="Cuddles for 100% imprint"
              note={`One every ${durMin(selBreed.cuddleMin)}`}
              dirty={anyDirty(["BabyCuddleIntervalMultiplier"])}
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
              <span className="w-24 shrink-0 text-right font-mono text-xs text-fg">
                {selBreed.cuddles} cuddle{selBreed.cuddles === 1 ? "" : "s"}
              </span>
            </ControlRow>
            <div className="px-4 py-3">
              <div className="mb-2 text-xs text-muted">Can it reach 100% imprint?</div>
              <div className="grid gap-x-8 gap-y-2 @xl:grid-cols-2">
                {breedWatch.map((b) => (
                  <div key={b.creature.name} className="flex items-center justify-between gap-3 text-xs">
                    <span className="flex min-w-0 items-center gap-2">
                      <ArkIcon slug={b.creature.icon} size="sm" />
                      <span className="truncate text-fg">{b.creature.name}</span>
                      <span className="shrink-0 font-mono text-subtle">{durMin(b.matureM)}</span>
                    </span>
                    <span className={`shrink-0 ${b.status === "ok" ? "text-emerald-400" : b.status === "tight" ? "text-amber-400" : "text-red-400"}`}>
                      {b.status === "ok"
                        ? `100% in ${b.cuddles} cuddle${b.cuddles === 1 ? "" : "s"}`
                        : b.status === "tight"
                          ? "100%, tight timing"
                          : `${b.maxImprint}% at most`}
                    </span>
                  </div>
                ))}
              </div>
            </div>
          </div>
        </Card>
      );
    } else if (id === "stats") {
      extras["player-drain"] = {
        tail: (
          <>
            <CliffFallVisualizer
              nowFallMult={savedNumByName("MaxFallSpeedMultiplier", 1.0)}
              afterFallMult={numByName("MaxFallSpeedMultiplier", 1.0)}
              nowResist={savedNumByName("PlayerResistanceMultiplier", 1.0)}
              afterResist={numByName("PlayerResistanceMultiplier", 1.0)}
            />
            <DamageCompareVisualizer
              settingName="PlayerResistanceMultiplier"
              nowVal={savedNumByName("PlayerResistanceMultiplier", 1.0)}
              afterVal={numByName("PlayerResistanceMultiplier", 1.0)}
            />
          </>
        ),
      };
      top = (
        <Card className="overflow-hidden">
          <StatMatrix
            view={statView}
            onView={setStatView}
            unit={unit}
            item={itemOf}
            keyOf={settingKey}
            value={currentValue}
            isDirty={(k) => k in pending}
            onChange={setVal}
          />
        </Card>
      );
    } else if (id === "dinos") {
      extras["dino-combat"] = {
        tail: (
          <DamageCompareVisualizer
            settingName="DinoResistanceMultiplier"
            nowVal={savedNumByName("DinoResistanceMultiplier", 1.0)}
            afterVal={numByName("DinoResistanceMultiplier", 1.0)}
          />
        ),
      };
      extras.difficulty = {
        tail: (
          <WildCapVisualizer
            nowOverride={savedNumByName("OverrideOfficialDifficulty", 0)}
            nowOffset={savedNumByName("DifficultyOffset", 1.0)}
            afterOverride={overDiff}
            afterOffset={diffOff}
          />
        ),
        action: (
          <Button size="sm" onClick={() => void wipeWild()}>
            Wipe wild dinos
          </Button>
        ),
        lead: (
          <ControlRow
            stack
            label="Wild level cap"
            outcome={
              <>
                <Fact>Wild up to {maxWild}</Fact>
                <Fact>Tek {maxTek}</Fact>
                <Fact>Perfect tame {perfectTame}</Fact>
              </>
            }
            note={`Official is 150. Sets the two difficulty rows below; wipe wild dinos after saving.${hasCustomLevelsMod ? " Custom Dino Levels is on." : ""}`}
            dirty={anyDirty(["OverrideOfficialDifficulty", "DifficultyOffset"])}
          >
            <Slider label="Wild level cap" min={30} max={600} step={30} value={maxWild} onChange={setWildCap} className="min-w-0 flex-1" />
            <span className="hidden w-12 shrink-0 @xl:block" />
            <NumberField label="Wild level cap" value={maxWild} unit={null} int onChange={(n) => n !== null && setWildCap(n)} />
            <span className="hidden w-7 shrink-0 @xl:block" />
          </ControlRow>
        ),
      };
    } else if (id === "building") {
      extras["structure-damage"] = {
        tail: (
          <DamageCompareVisualizer
            settingName="StructureResistanceMultiplier"
            nowVal={savedNumByName("StructureResistanceMultiplier", 1.0)}
            afterVal={numByName("StructureResistanceMultiplier", 1.0)}
          />
        ),
      };
      extras["building-rules"] = {
        tail: (
          <DecayTimerVisualizer
            settingName="FuelConsumptionIntervalMultiplier"
            nowVal={savedNumByName("FuelConsumptionIntervalMultiplier", 1.0)}
            afterVal={numByName("FuelConsumptionIntervalMultiplier", 1.0)}
          />
        ),
      };
      const on = BUILD_ANYWHERE_KEYS.filter((n) => boolByName(n, false)).length;
      extras["build-anywhere"] = {
        action: (
          <div className="flex shrink-0 items-center gap-2 text-xs text-muted">
            <span>
              {on} of {BUILD_ANYWHERE_KEYS.length} on
            </span>
            <Switch
              checked={on === BUILD_ANYWHERE_KEYS.length}
              label="Build anywhere"
              onChange={(next) => {
                for (const n of BUILD_ANYWHERE_KEYS) setFlag(n, next);
              }}
            />
          </div>
        ),
      };
    } else if (id === "world") {
      extras.day = {
        lead: (
          <DayNightDialVisualizer
            nowCycle={savedNumByName("DayCycleSpeedScale", 1.0)}
            nowDay={savedNumByName("DayTimeSpeedScale", 1.0)}
            nowNight={savedNumByName("NightTimeSpeedScale", 1.0)}
            afterCycle={dayCycle}
            afterDay={numByName("DayTimeSpeedScale", 1.0)}
            afterNight={numByName("NightTimeSpeedScale", 1.0)}
          />
        ),
      };
      extras.spoil = {
        tail: (
          <DecayTimerVisualizer
            settingName="GlobalSpoilingTimeMultiplier"
            nowVal={savedNumByName("GlobalSpoilingTimeMultiplier", 1.0)}
            afterVal={spoil}
          />
        ),
      };
    }

    return (
      <>
        {top}
        {def.groups.map((g) => group(g, extras[g.id]))}
      </>
    );
  };

  // Search and the filter look across every setting, whatever page is open.
  const filter: FilterMode = filterMode === "pending" && pendingKeys.length === 0 ? "all" : filterMode;
  const query = searchQ.trim();
  const searching = query.length > 0;
  const narrowed = searching || filter !== "all";
  const browsing = narrowed || page === "all";
  const changedCount = cfg.catalog.filter(isChanged).length;
  const restartCount = cfg.catalog.filter((c) => c.apply_mode === "restart").length;
  const matches = !browsing
    ? []
    : cfg.catalog.filter((c) => {
        if (filter === "changed" && !isChanged(c)) return false;
        if (filter === "restart" && c.apply_mode !== "restart") return false;
        if (filter === "pending" && !(settingKey(c) in pending)) return false;
        return matchesSettingQuery(c, query);
      });
  const ranked = searching
    ? matches
        .map((c, i) => [settingSearchRank(c, query), i, c] as const)
        .sort((a, b) => a[0] - b[0] || a[1] - b[1])
        .map((x) => x[2])
    : matches;
  const topics = new Map<string, CatalogItem[]>();
  for (const c of matches) topics.set(c.topic, [...(topics.get(c.topic) ?? []), c]);
  const filterWords = filter === "changed" ? "changed from default" : filter === "restart" ? "that need a map restart" : filter === "pending" ? "with unsaved edits" : "";
  const browseTitle = searching
    ? `${matches.length} of ${cfg.catalog.length} settings match “${query}”${filterWords ? `, ${filterWords}` : ""}`
    : narrowed
      ? `${matches.length} setting${matches.length === 1 ? "" : "s"} ${filterWords}`
      : `All ${cfg.catalog.length} settings, by topic`;

  const searchVisual = (c: CatalogItem) => {
    if (!c.verified) return <UnverifiedSettingNotice name={c.name} />;
    switch (c.visual_group) {
      case "cliff-fall":
        return (
          <CliffFallVisualizer
            nowFallMult={savedNumByName("MaxFallSpeedMultiplier", 1.0)}
            afterFallMult={numByName("MaxFallSpeedMultiplier", 1.0)}
            nowResist={savedNumByName("PlayerResistanceMultiplier", 1.0)}
            afterResist={numByName("PlayerResistanceMultiplier", 1.0)}
          />
        );
      case "base-regrow":
        return (
          <BaseRegrowVisualizer
            nowStructReplenish={savedNumByName("ResourceNoReplenishRadiusStructures", 1.0)}
            afterStructReplenish={numByName("ResourceNoReplenishRadiusStructures", 1.0)}
            nowStructPrevent={savedNumByName("StructurePreventResourceRadiusMultiplier", 1.0)}
            afterStructPrevent={numByName("StructurePreventResourceRadiusMultiplier", 1.0)}
            nowPlayerRadius={savedNumByName("ResourceNoReplenishRadiusPlayers", 1.0)}
            afterPlayerRadius={numByName("ResourceNoReplenishRadiusPlayers", 1.0)}
            nowRespawnPeriod={savedNumByName("ResourcesRespawnPeriodMultiplier", 1.0)}
            afterRespawnPeriod={numByName("ResourcesRespawnPeriodMultiplier", 1.0)}
            onPickPreset={(preset) => {
              const patch: Record<string, string> = {};
              for (const [name, val] of Object.entries(preset.changes)) {
                const it = itemOf(name);
                if (it) patch[settingKey(it)] = String(val);
              }
              setPending((prev) => ({ ...prev, ...patch }));
            }}
          />
        );
      case "day-dial":
        return (
          <DayNightDialVisualizer
            nowCycle={savedNumByName("DayCycleSpeedScale", 1.0)}
            nowDay={savedNumByName("DayTimeSpeedScale", 1.0)}
            nowNight={savedNumByName("NightTimeSpeedScale", 1.0)}
            afterCycle={numByName("DayCycleSpeedScale", 1.0)}
            afterDay={numByName("DayTimeSpeedScale", 1.0)}
            afterNight={numByName("NightTimeSpeedScale", 1.0)}
          />
        );
      case "damage-compare":
        return (
          <DamageCompareVisualizer
            settingName={c.name}
            nowVal={savedNumByName(c.name, Number(c.default) || 1.0)}
            afterVal={numByName(c.name, Number(c.default) || 1.0)}
          />
        );
      case "decay-timer":
        return (
          <DecayTimerVisualizer
            settingName={c.name}
            nowVal={savedNumByName(c.name, Number(c.default) || 1.0)}
            afterVal={numByName(c.name, Number(c.default) || 1.0)}
          />
        );
      case "wild-level-cap":
        return (
          <WildCapVisualizer
            nowOffset={savedNumByName("DifficultyOffset", 1.0)}
            nowOverride={savedNumByName("OverrideOfficialDifficulty", 0)}
            afterOffset={numByName("DifficultyOffset", 1.0)}
            afterOverride={numByName("OverrideOfficialDifficulty", 0)}
          />
        );
      default:
        return null;
    }
  };

  const browseBody = (
    <Card className="overflow-hidden">
      <div className="flex items-center justify-between gap-3 border-b border-line px-4 py-2.5">
        <h2 className="min-w-0 text-sm font-semibold text-fg">{browseTitle}</h2>
        {narrowed && (
          <Button
            size="sm"
            variant="ghost"
            onClick={() => {
              setSearchQ("");
              setFilterMode("all");
            }}
          >
            Clear
          </Button>
        )}
      </div>
      {matches.length === 0 ? (
        <Empty>{searching ? `No settings match “${query}”. Try the INI name or a plainer word.` : "Nothing here."}</Empty>
      ) : searching ? (
        <div className="divide-y divide-line">
          {ranked.map((c, idx) => (
            <div key={settingKey(c)}>
              {row(c, true)}
              {idx < 3 && searchVisual(c)}
            </div>
          ))}
        </div>
      ) : (
        <div className="divide-y divide-line">
          {[...topics].map(([topic, items]) => {
            const open = narrowed || unfolded.has(`topic:${topic}`);
            const changed = items.filter(isChanged).length;
            return (
              <div key={topic}>
                <button
                  type="button"
                  aria-expanded={open}
                  disabled={narrowed}
                  onClick={() => toggleFold(`topic:${topic}`)}
                  className="flex w-full items-center justify-between gap-3 px-4 py-2.5 text-left transition-colors enabled:hover:bg-hover/40"
                >
                  <span className="inline-flex min-w-0 items-center gap-2">
                    {!narrowed && <ChevronRight className={`h-4 w-4 shrink-0 text-subtle transition-transform ${open ? "rotate-90" : ""}`} />}
                    <span className="text-sm font-medium text-fg">{topic}</span>
                  </span>
                  <span className="shrink-0 text-xs text-subtle">
                    {items.length}
                    {!narrowed && changed ? ` · ${changed} changed` : ""}
                  </span>
                </button>
                {open && <div className="divide-y divide-line border-t border-line">{items.map((c) => row(c, true))}</div>}
              </div>
            );
          })}
        </div>
      )}
      {page === "all" && !narrowed && cfg.extra_ini !== null && (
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
    </Card>
  );

  const pageGuards = browsing ? [] : guards.filter((g) => g.page === page);
  const warnPages = new Set(guards.map((g) => g.page));

  return (
    <>
      <div className="@container space-y-3">
        {/* Which maps these are for */}
        <header
          data-art={mapArt(scope === "cluster" ? "TheIsland" : scope)}
          className="flex h-44 flex-col justify-end bg-surface bg-cover bg-center"
          style={{ backgroundImage: `url(${mapArt(scope === "cluster" ? "TheIsland" : scope)})` }}
        >
          <div className="bg-gradient-to-t from-black/90 to-transparent px-4 pb-3 pt-10">
            <h1 className="text-3xl font-extrabold text-white">{scope === "cluster" ? "Settings for every map" : `Settings for ${overrideTitle}`}</h1>
          </div>
        </header>
        <div role="group" aria-label="Which maps these settings are for" className="no-scrollbar flex gap-1 overflow-x-auto">
          {[{ map: "cluster", title: "Every map", on: true }, ...cfg.official_maps.filter((m) => m.on)].map((m) => (
            <button
              key={m.map}
              type="button"
              aria-pressed={scope === m.map}
              onClick={() => {
                setScope(m.map);
                setPending({});
              }}
              className={`h-10 shrink-0 rounded-sm px-4 text-sm font-semibold ${scope === m.map ? "text-black" : "bg-surface text-muted hover:text-fg"}`}
              style={scope === m.map ? { background: mapColour(m.map) } : undefined}
            >
              {m.title}
            </button>
          ))}
        </div>

        {/* How multipliers read, presets */}
        <div className="flex-wrap flex items-center gap-2">
          <div className="hidden flex-1 @2xl:block" />
          {undoSnapshot && (
            <Button variant="ghost" disabled={saving} title="Undo the last save" aria-label="Undo the last save" onClick={() => void commitPatch(undoSnapshot, "undo")}>
              <Undo2 className="h-3.5 w-3.5" />
              <span className="hidden @2xl:inline">Undo last save</span>
            </Button>
          )}
          <Segmented
            value={unit}
            onChange={setUnit}
            options={[
              ["x", "1.5×"],
              ["pct", "150%"],
            ]}
          />
          <Button onClick={() => setHistoryOpen(true)}>
            <History className="h-3.5 w-3.5" />
            <span className="hidden @2xl:inline">History & undo</span>
          </Button>
          <Button onClick={() => setPresetsOpen(true)}>
            <Bookmark className="h-3.5 w-3.5" />
            <span className="@2xl:hidden">Presets</span>
            <span className="hidden @2xl:inline">Presets & templates</span>
          </Button>
        </div>

        <SettingsAiBar
          owner={owner}
          scope={scope}
          maps={cfg.official_maps}
          catalogByName={catalogByName}
          currentNum={savedNumByName}
          currentRaw={(name) => {
            const it = itemOf(name);
            return it ? savedValue(settingKey(it)) : "";
          }}
          onLoadIntoDraft={(patch) => setPending((prev) => ({ ...prev, ...patch }))}
          onApplyToMaps={commitToTargets}
        />
        {scope !== "cluster" && (
          <p className="text-xs text-muted">
            Editing <span className="text-fg">{overrideTitle}</span> only. A value set here replaces the every-map value on that map; reset the row to go back to it.
          </p>
        )}

        <div className="xl:grid xl:grid-cols-[11.5rem_minmax(0,1fr)] xl:items-start xl:gap-6">
          <nav aria-label="Settings pages" className="sticky top-4 hidden space-y-0.5 xl:block">
            {NAV.map((n) => {
              const active = !narrowed && page === n.id;
              const changed = n.id === "all" ? 0 : itemsOf(PAGE_NAMES[n.id]).filter(isChanged).length;
              return (
                <button
                  key={n.id}
                  type="button"
                  aria-current={active ? "page" : undefined}
                  onClick={() => setPage(n.id)}
                  className={`flex h-8 w-full items-center justify-between gap-2 rounded-md px-2.5 text-left text-[13px] transition-colors ${
                    active ? "bg-hover font-medium text-fg" : "text-muted hover:bg-hover/60 hover:text-fg"
                  }`}
                >
                  <span className="truncate">{n.label}</span>
                  {n.id === "all" ? (
                    <span className="text-xs text-subtle">{cfg.catalog.length}</span>
                  ) : warnPages.has(n.id) ? (
                    <AlertTriangle className="h-3.5 w-3.5 shrink-0 text-amber-400" aria-label="Has a warning" />
                  ) : changed > 0 ? (
                    <span className="text-xs text-subtle" title={`${changed} changed from default`}>
                      {changed}
                    </span>
                  ) : null}
                </button>
              );
            })}
            <p className="px-2.5 pt-2 text-[11px] leading-snug text-subtle">Numbers count settings changed from default.</p>
          </nav>

          <div className="@container min-w-0 space-y-3">
            {/* Stays in reach while scrolling; 52px clears the phone header. */}
            <div className="sticky top-[92px] z-20 space-y-2 bg-bg py-2 md:top-14">
              <div className="flex items-center gap-2">
                <div className="relative min-w-0 flex-1">
                  <Search className="pointer-events-none absolute left-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-subtle" />
                  <Input
                    value={searchQ}
                    onChange={(e) => setSearchQ(e.target.value)}
                    placeholder={`Search all ${cfg.catalog.length} settings: build anywhere, tamed weight, oxy…`}
                    aria-label="Search settings"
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
                <Select aria-label="Filter settings" value={filter} onChange={(e) => setFilterMode(e.target.value as FilterMode)} className="w-40 shrink-0">
                  <option value="all">Show all</option>
                  <option value="changed">Changed ({changedCount})</option>
                  <option value="restart">Needs restart ({restartCount})</option>
                  {pendingKeys.length > 0 && <option value="pending">Unsaved ({pendingKeys.length})</option>}
                </Select>
              </div>
              <div role="tablist" aria-label="Settings pages" className="no-scrollbar flex overflow-x-auto overflow-y-hidden border-b border-line xl:hidden">
                {NAV.map((n) => {
                  const active = !narrowed && page === n.id;
                  return (
                    <button
                      key={n.id}
                      role="tab"
                      type="button"
                      aria-selected={active}
                      onClick={() => setPage(n.id)}
                      className={`-mb-px min-w-fit flex-1 whitespace-nowrap border-b-2 px-1.5 py-2 text-xs font-medium transition-colors ${
                        active ? "border-accent text-fg" : "border-transparent text-muted hover:text-fg"
                      }`}
                    >
                      <span className="@2xl:hidden">{n.short}</span>
                      <span className="hidden @2xl:inline">{n.label}</span>
                    </button>
                  );
                })}
              </div>
            </div>

            {pageGuards.length > 0 && (
              <Card className="divide-y divide-line overflow-hidden">
                {pageGuards.map((g) => (
                  <div key={g.text} className="flex items-center justify-between gap-3 px-4 py-2.5 text-xs">
                    <span className={`inline-flex min-w-0 items-start gap-2 ${g.bad ? "text-red-300" : "text-amber-200"}`}>
                      <AlertTriangle className="mt-0.5 h-3.5 w-3.5 shrink-0" />
                      {g.text}
                    </span>
                    <Button size="sm" onClick={g.fix}>
                      {g.fixLabel}
                    </Button>
                  </div>
                ))}
              </Card>
            )}

            {page === "all" || browsing ? browseBody : pageBody(page)}
          </div>
        </div>
      </div>

      {/* Fixed pieces sit outside the @container blocks, which would otherwise become what they are positioned against. */}
      {pendingKeys.length > 0 && (
        <div className="pointer-events-none fixed inset-x-0 bottom-3 z-40 flex justify-center px-3 md:bottom-5 md:left-0">
          <div className="pointer-events-auto flex w-full max-w-xl items-center justify-between gap-3 rounded-lg border border-line-strong bg-surface px-4 py-2.5 shadow-2xl shadow-black/50">
            <div className="min-w-0 text-xs">
              <button
                type="button"
                title="Show the unsaved settings"
                onClick={() => {
                  setSearchQ("");
                  setFilterMode("pending");
                  window.scrollTo({ top: 0 });
                }}
                className="font-medium text-fg underline-offset-2 hover:underline"
              >
                {pendingKeys.length} unsaved change{pendingKeys.length > 1 ? "s" : ""}
              </button>
              <div className="text-muted">
                For {scopeLabel}
                {pendingLive > 0 && ` · ${pendingLive} appl${pendingLive > 1 ? "y" : "ies"} live`}
                {pendingRestart > 0 && ` · ${pendingRestart} need${pendingRestart > 1 ? "" : "s"} a map restart`}
              </div>
            </div>
            <div className="flex shrink-0 items-center gap-1.5">
              <Button variant="ghost" disabled={saving} onClick={() => setPending({})}>
                Discard
              </Button>
              <Button
                variant="primary"
                disabled={saving || !owner}
                title={owner ? undefined : "Only a Manager or Owner can apply changes"}
                onClick={() => void commitPatch(pending, `${pendingKeys.length} change${pendingKeys.length > 1 ? "s" : ""}`)}
              >
                {owner ? "Save" : "Managers only"}
              </Button>
            </div>
          </div>
        </div>
      )}

      <SettingsHistoryDrawer
        open={historyOpen}
        owner={owner}
        onClose={() => setHistoryOpen(false)}
        onUndone={onRefreshSettings}
      />

      <PresetDrawer
        open={presetsOpen}
        onClose={() => setPresetsOpen(false)}
        cards={cards}
        applyPage={applyPage}
        onApplyPage={setApplyPage}
        scopeLabel={scopeLabel}
        plan={planFor}
        current={currentValue}
        keyOf={(name) => {
          const it = itemOf(name);
          return it ? settingKey(it) : undefined;
        }}
        item={(k) => catalogByKey.get(k)}
        unit={unit}
        saving={saving}
        onApply={(card, targets) => {
          setPresetsOpen(false);
          const whole = SECTION_IDS.every((s) => targets.includes(s));
          void commitPatch(planFor(card, targets), whole ? card.name : `${sectionsLabel(targets)} from ${card.name}`);
        }}
        onDelete={(card) => void deleteTemplate(card)}
        onSaveTemplate={saveTemplate}
      />
    </>
  );
}

function GroupHead({ title, note, action }: { title: string; note?: string; action?: ReactNode }) {
  return (
    <div className="border-b border-line px-4 py-2.5">
      <div className="flex items-center justify-between gap-3">
        <h2 className="min-w-0 text-sm font-semibold text-fg">{title}</h2>
        {action}
      </div>
      {note && <p className="mt-1 text-xs text-muted">{note}</p>}
    </div>
  );
}

/** One in-game result, with the item's or creature's own icon when it has one. */
function Fact({ icon, children }: { icon?: string; children: ReactNode }) {
  return (
    <span className="inline-flex items-center gap-1.5">
      {icon && <ArkIcon slug={icon} size="sm" />}
      <span>{children}</span>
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
