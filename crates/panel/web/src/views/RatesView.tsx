import { useMemo, useState } from "react";
import {
  ExternalLink,
  Search,
  RotateCcw,
  Check,
  AlertTriangle,
  Zap,
  Sparkles,
  BookmarkPlus,
  Trash2,
} from "lucide-react";
import type { CatalogItem, LiveApplyReport, SettingsResp } from "../lib/types";
import { durMin, post, putSettings } from "../lib/api";
import {
  CREATURES,
  GM,
  GUS,
  PRESETS,
  breedingStats,
  friendlyLabel,
  knockoutStats,
  settingKey,
  solveBreedingTarget,
  tamingStats,
} from "../lib/arkData";
import { ArkIcon } from "../components/ArkIcon";

type SimTab = "harvest" | "highlvl" | "taming" | "breeding";
type DomainTab = "rates" | "dinos" | "breeding" | "stats" | "world" | "all";

interface Props {
  cfg: SettingsResp;
  owner: boolean;
  initialScope?: string; // "cluster" or map name
  initialSearch?: string;
  onRefreshSettings: () => Promise<void>;
  onToast: (msg: string, bad?: boolean) => void;
}

export function RatesView({
  cfg,
  owner,
  initialScope = "cluster",
  initialSearch = "",
  onRefreshSettings,
  onToast,
}: Props) {
  const [scope, setScope] = useState<string>(initialScope);
  const [simTab, setSimTab] = useState<SimTab>("harvest");
  const [domainTab, setDomainTab] = useState<DomainTab>(initialSearch ? "all" : "rates");
  const [creatureQuery, setCreatureQuery] = useState("");
  const [selectedCreatureName, setSelectedCreatureName] = useState("Rex");
  const [pending, setPending] = useState<Record<string, string>>({});
  const [saving, setSaving] = useState(false);
  const [lastLive, setLastLive] = useState<LiveApplyReport | null>(null);
  const [undoSnapshot, setUndoSnapshot] = useState<Record<string, string> | null>(null);

  // All-settings search
  const [searchQ, setSearchQ] = useState(initialSearch);
  const [filterMode, setFilterMode] = useState<"all" | "changed" | "live" | "restart">("all");

  // Save custom template form
  const [showTplForm, setShowTplForm] = useState(false);
  const [tplName, setTplName] = useState("");
  const [selectedPresetId, setSelectedPresetId] = useState(PRESETS[0].id);

  // Beacon-style reverse breeding tuner state
  const [targetRexMin, setTargetRexMin] = useState(180); // 3h default
  const [targetImprints, setTargetImprints] = useState(3);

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

  const setVal = (k: string, v: string) => {
    setPending((prev) => {
      const next = { ...prev };
      const base = scope === "cluster" ? cfg.settings[k] ?? "" : cfg.map_settings?.[scope]?.[k] ?? "";
      if (v === base) delete next[k];
      else next[k] = v;
      return next;
    });
  };

  const numByName = (name: string, def: number): number => {
    const item = catalogByName.get(name.toLowerCase());
    if (!item) return def;
    const raw = currentValue(settingKey(item));
    if (raw === "") return def;
    const n = Number(raw);
    return Number.isFinite(n) ? n : def;
  };

  const boolByName = (name: string, def: boolean): boolean => {
    const item = catalogByName.get(name.toLowerCase());
    if (!item) return def;
    const raw = currentValue(settingKey(item));
    if (raw === "") return def;
    return /^true$/i.test(raw);
  };

  const setByName = (name: string, val: string) => {
    const item = catalogByName.get(name.toLowerCase());
    if (item) setVal(settingKey(item), val);
  };

  // Effective live outcome metrics
  const sp = boolByName("bUseSingleplayerSettings", false);
  const harvest = numByName("HarvestAmountMultiplier", 1);
  const hHealth = numByName("HarvestHealthMultiplier", 1);
  const optHarvest = boolByName("UseOptimizedHarvestingHealth", false);
  const xp = numByName("XPMultiplier", 1) * (sp ? 2 : 1);
  const taming = numByName("TamingSpeedMultiplier", 1) * (sp ? 2.5 : 1);
  const dinoFood = numByName("DinoCharacterFoodDrainMultiplier", 1);
  const hatch = numByName("EggHatchSpeedMultiplier", 1) * (sp ? 10 : 1);
  const mature = numByName("BabyMatureSpeedMultiplier", 1) * (sp ? 36.799 : 1);
  const cuddleInt = numByName("BabyCuddleIntervalMultiplier", 1) * (sp ? 0.167 : 1);
  const imprintAmt = numByName("BabyImprintAmountMultiplier", 1);
  const overDiff = numByName("OverrideOfficialDifficulty", 0);
  const diffOff = numByName("DifficultyOffset", 1);
  const effDiff = overDiff > 0 ? overDiff : Math.max(0.2, diffOff * 4);
  const maxWild = Math.max(30, Math.round(effDiff * 30));
  const maxTek = Math.round(maxWild * 1.2);
  const perfectTame = maxWild + Math.floor(maxWild * 0.5) - (maxWild % 2 === 0 ? 1 : 0);
  const maxPostXp = perfectTame + 88;
  const levelStep = Math.max(1, Math.round(maxWild / 30));
  const loot = numByName("SupplyCrateLootQualityMultiplier", 1);
  const stackMult = numByName("ItemStackSizeMultiplier", 1);
  const dayCycle = numByName("DayCycleSpeedScale", 1);
  const daySpeed = numByName("DayTimeSpeedScale", 1);
  const nightSpeed = numByName("NightTimeSpeedScale", 1);
  const dayMin = 39.5 / Math.max(0.05, dayCycle * daySpeed);
  const nightMin = 10.5 / Math.max(0.05, dayCycle * nightSpeed);
  const hasCustomLevelsMod = cfg.mods.includes("2182894352");

  // Harvesting math (ASE base averages)
  const stonePickHits = Math.max(1, Math.round(5 * hHealth));
  const stonePickFlint = Math.round(5 * harvest);
  const stonePickStone = Math.round(2 * harvest);
  const metalPickHits = Math.max(1, Math.round(8 * hHealth));
  const metalPickNode = Math.round(7.5 * harvest * metalPickHits);
  const ankyHits = Math.max(1, Math.round(3 * hHealth));
  const ankyNode = Math.round(38 * harvest * ankyHits);
  const nodesPick = Math.max(1, Math.ceil(2800 / Math.max(1, metalPickNode)));
  const nodesAnky = Math.max(1, Math.ceil(2800 / Math.max(1, ankyNode)));

  const selectedCreature = useMemo(
    () => CREATURES.find((c) => c.name === selectedCreatureName) || CREATURES[0],
    [selectedCreatureName],
  );

  const filteredCreatures = useMemo(() => {
    const q = creatureQuery.trim().toLowerCase();
    if (!q) return CREATURES.slice(0, 12);
    return CREATURES.filter((c) => c.name.toLowerCase().includes(q)).slice(0, 14);
  }, [creatureQuery]);

  const koSelected = useMemo(() => knockoutStats(selectedCreature, maxWild), [selectedCreature, maxWild]);
  const tameSelected = useMemo(
    () => tamingStats(selectedCreature, maxWild, taming, dinoFood),
    [selectedCreature, maxWild, taming, dinoFood],
  );
  const breedWatch = useMemo(() => {
    const pick = ["Rex", "Fire Wyvern", "Giganotosaurus", "Argentavis", "Dodo"];
    const list = pick
      .map((n) => CREATURES.find((c) => c.name === n))
      .filter((c): c is (typeof CREATURES)[number] => Boolean(c && c.matureMin > 0));
    if (!list.some((c) => c.name === selectedCreature.name) && selectedCreature.matureMin > 0) {
      list.unshift(selectedCreature);
    }
    return list.map((c) => ({ creature: c, ...breedingStats(c, hatch, mature, cuddleInt, imprintAmt) }));
  }, [selectedCreature, hatch, mature, cuddleInt, imprintAmt]);

  // Automated guardrails
  const guards = useMemo(() => {
    const out: Array<{ bad: boolean; text: string; fixLabel: string; fix: () => void }> = [];
    if (sp) {
      out.push({
        bad: true,
        text: "Singleplayer Settings is ON — secretly multiplies taming 2.5× & mature 36.8×.",
        fixLabel: "Turn off",
        fix: () => setByName("bUseSingleplayerSettings", "False"),
      });
    }
    if (overDiff <= 0) {
      out.push({
        bad: false,
        text: `OverrideOfficialDifficulty unset — The Island caps wilds at Lv ${maxWild} instead of Lv 150.`,
        fixLabel: "Set 5.0 (Lv 150)",
        fix: () => {
          setByName("DifficultyOffset", "1.0");
          setByName("OverrideOfficialDifficulty", "5.0");
        },
      });
    }
    const broken = breedWatch.filter((b) => b.status === "broken");
    if (broken.length > 0) {
      const argy = breedWatch.find((b) => b.creature.name === "Argentavis") || breedWatch[0];
      const idealInt = Math.max(0.002, +((argy.matureM * 0.72) / 480).toFixed(3));
      out.push({
        bad: true,
        text: `100% imprint unreachable on ${broken.map((b) => b.creature.name).join(", ")} (cuddle ${durMin(argy.cuddleMin)} > mature).`,
        fixLabel: `Set cuddle ${idealInt}`,
        fix: () => setByName("BabyCuddleIntervalMultiplier", String(idealInt)),
      });
    }
    if (harvest >= 5 && !optHarvest) {
      out.push({
        bad: false,
        text: "Harvest ≥ 5× without Optimized Harvesting Health — enable to avoid server hitches.",
        fixLabel: "Enable",
        fix: () => setByName("UseOptimizedHarvestingHealth", "True"),
      });
    }
    return out;
  }, [sp, overDiff, maxWild, breedWatch, harvest, optHarvest]);

  const pendingKeys = Object.keys(pending);
  const pendingNeedsRestart = pendingKeys.some((k) => catalogByKey.get(k)?.apply_mode === "restart");

  const commitPatch = async (patch: Record<string, string>, label?: string) => {
    setSaving(true);
    try {
      const prevSnap: Record<string, string> = {};
      for (const k of Object.keys(patch)) prevSnap[k] = savedValue(k);
      const body =
        scope === "cluster"
          ? { settings: patch }
          : { map_settings: { [scope]: patch } };
      const r = await putSettings<{ note: string; live?: LiveApplyReport }>(body);
      setPending({});
      setUndoSnapshot(prevSnap);
      setLastLive(r.live || null);
      await onRefreshSettings();
      onToast(label ? `${label} — ${r.note}` : r.note);
    } catch (e: any) {
      onToast(e.message, true);
    } finally {
      setSaving(false);
    }
  };

  // One-click preset apply (with instant Undo)
  const applyPresetNow = async (values: Record<string, string>, name: string) => {
    const patch: Record<string, string> = {};
    const resettable = new Set(PRESETS.flatMap((p) => Object.keys(p.values)));
    for (const k of resettable) {
      if (catalogByKey.has(k) && !(k in values)) patch[k] = "";
    }
    for (const [k, v] of Object.entries(values)) {
      if (catalogByKey.has(k)) patch[k] = v;
    }
    await commitPatch(patch, `Applied ${name}`);
  };

  const saveCustomTemplate = async (e: React.FormEvent) => {
    e.preventDefault();
    const name = tplName.trim();
    if (!name) return;
    const settings: Record<string, string> = {};
    for (const c of cfg.catalog) {
      const k = settingKey(c);
      const v = currentValue(k);
      if (v !== "") settings[k] = v;
    }
    try {
      await post("/api/templates", { name, note: "", settings });
      setTplName("");
      setShowTplForm(false);
      await onRefreshSettings();
      onToast(`Saved template “${name}”`);
    } catch (err: any) {
      onToast(err.message, true);
    }
  };

  // Render a single clean control row
  const renderSettingRow = (item: CatalogItem) => {
    const k = settingKey(item);
    const val = currentValue(k);
    const dirty = k in pending;
    const isOverridden = scope !== "cluster" && cfg.map_settings?.[scope]?.[k] !== undefined;
    const isChanged = val !== "" && val.toLowerCase() !== (item.default || "").toLowerCase();

    const badgeCls =
      item.apply_mode === "live"
        ? "text-emerald-400 bg-emerald-500/10"
        : item.apply_mode === "dino_wipe"
          ? "text-cyan-300 bg-cyan-400/10"
          : "text-amber-400 bg-amber-500/10";
    const badgeTxt =
      item.apply_mode === "live" ? "live" : item.apply_mode === "dino_wipe" ? "live + wipe" : "restart";

    const isMult =
      item.kind === "number" &&
      /Multiplier|Scale|Speed|Difficulty/.test(item.name) &&
      Number(item.default || 1) >= 0;
    const maxVal = /Mature|Hatch/.test(item.name) ? 100 : /Difficulty/.test(item.name) ? 20 : 30;
    const minVal = /Cuddle|MatingInterval/.test(item.name) ? 0.005 : 0.1;
    const toSlider = (x: string) => {
      const n = Math.max(minVal, Math.min(maxVal, Number(x) || Number(item.default) || 1));
      return Math.round(((Math.log10(n) - Math.log10(minVal)) / (Math.log10(maxVal) - Math.log10(minVal))) * 1000);
    };
    const fromSlider = (t: number) => {
      const n = 10 ** (Math.log10(minVal) + (t / 1000) * (Math.log10(maxVal) - Math.log10(minVal)));
      return n < 0.1 ? +n.toFixed(3) : n < 1 ? +n.toFixed(2) : n < 5 ? +n.toFixed(1) : Math.round(n * 2) / 2;
    };

    const boolOn = val === "" ? /^true$/i.test(item.default) : /^true$/i.test(val);

    return (
      <div
        key={k}
        className={`px-3.5 py-2.5 flex flex-col sm:flex-row sm:items-center justify-between gap-2.5 ${
          dirty ? "bg-cyan-400/[0.06]" : ""
        }`}
      >
        <div className="min-w-0">
          <div className="flex items-center gap-2 flex-wrap">
            <span className="text-sm text-[#e6edf3] font-medium">{friendlyLabel(item.name)}</span>
            {isChanged && <span className="w-1.5 h-1.5 rounded-full bg-cyan-400" />}
            {isOverridden && (
              <span className="text-[10px] font-mono px-1.5 py-0.5 rounded bg-cyan-400/15 text-cyan-300">
                {scope}
              </span>
            )}
            <span className={`text-[10px] font-mono px-1.5 py-0.5 rounded ${badgeCls}`}>{badgeTxt}</span>
            {item.inverse && (
              <span className="text-[10px] font-mono text-[#6d7e93]">lower = faster</span>
            )}
          </div>
          <div className="flex items-center gap-2 mt-0.5 text-[11px] font-mono text-[#5e6d80]">
            <span className="truncate">{item.name}</span>
            <span>def {item.default || "—"}</span>
            {val !== "" && (
              <button
                type="button"
                onClick={() => setVal(k, "")}
                className="text-[#8b99ab] hover:text-cyan-300 underline"
              >
                reset
              </button>
            )}
          </div>
        </div>

        <div className="flex items-center gap-2.5 sm:w-64 shrink-0 justify-end">
          {item.kind === "bool" ? (
            <button
              type="button"
              role="switch"
              aria-checked={boolOn}
              onClick={() => setVal(k, boolOn ? "False" : "True")}
              className="inline-flex items-center gap-2"
            >
              <span className="text-xs font-mono text-[#8b99ab]">{boolOn ? "On" : "Off"}</span>
              <span
                className={`w-9 h-5 rounded-full p-0.5 transition-colors flex items-center ${
                  boolOn ? "bg-cyan-400 justify-end" : "bg-[#232d39] justify-start"
                }`}
              >
                <span className="w-4 h-4 rounded-full bg-[#090c10]" />
              </span>
            </button>
          ) : (
            <>
              {isMult && (
                <input
                  type="range"
                  min={0}
                  max={1000}
                  value={toSlider(val)}
                  onChange={(e) => setVal(k, String(fromSlider(Number(e.target.value))))}
                  className="flex-1 min-w-0"
                />
              )}
              <input
                type="text"
                inputMode={item.kind === "number" || item.kind === "int" ? "decimal" : "text"}
                value={val}
                placeholder={item.default || "default"}
                onChange={(e) => setVal(k, e.target.value)}
                className={`${
                  item.kind === "number" || item.kind === "int" ? "w-20 text-right font-mono" : "w-full"
                } bg-[#0b0e12] border border-[#263242] rounded px-2 py-1 text-xs text-[#e6edf3] placeholder-[#4f5d6f] focus:border-cyan-400 focus:outline-none`}
              />
            </>
          )}
        </div>
      </div>
    );
  };

  const pickItems = (names: string[]) =>
    names
      .map((n) => catalogByName.get(n.toLowerCase()))
      .filter((x): x is CatalogItem => Boolean(x));

  const allFiltered = useMemo(() => {
    const q = searchQ.trim().toLowerCase();
    return cfg.catalog.filter((c) => {
      if (filterMode === "changed") {
        const v = currentValue(settingKey(c));
        if (!v || v.toLowerCase() === (c.default || "").toLowerCase()) return false;
      } else if (filterMode === "live" && c.apply_mode !== "live" && c.apply_mode !== "dino_wipe") {
        return false;
      } else if (filterMode === "restart" && c.apply_mode !== "restart") {
        return false;
      }
      if (!q) return true;
      return c.name.toLowerCase().includes(q) || friendlyLabel(c.name).toLowerCase().includes(q) || c.topic.toLowerCase().includes(q);
    });
  }, [cfg.catalog, searchQ, filterMode, pending, scope]);

  const solvedBreed = useMemo(() => solveBreedingTarget(targetRexMin, targetImprints), [targetRexMin, targetImprints]);

  return (
    <div className="space-y-4">
      {/* Scope & Live Receipt Bar */}
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex items-center gap-2 flex-wrap">
          <span className="text-xs font-mono uppercase tracking-wider text-[#6d7e93]">Scope</span>
          <select
            value={scope}
            onChange={(e) => {
              setScope(e.target.value);
              setPending({});
            }}
            className="bg-[#10151c] border border-[#263242] rounded-md px-2.5 py-1 text-xs font-medium text-[#e6edf3] focus:border-cyan-400 focus:outline-none"
          >
            <option value="cluster">All maps (Cluster base)</option>
            {cfg.official_maps
              .filter((m) => m.on)
              .map((m) => (
                <option key={m.map} value={m.map}>
                  Per-map override: {m.title}
                </option>
              ))}
          </select>
          <button
            type="button"
            onClick={() => setShowTplForm((v) => !v)}
            className="inline-flex items-center gap-1 px-2.5 py-1 rounded-md border border-[#263242] bg-[#10151c] text-xs text-[#cdd7e3] hover:border-[#37475c]"
          >
            <BookmarkPlus className="w-3.5 h-3.5 text-cyan-400" />
            Save template
          </button>
        </div>

        {undoSnapshot && (
          <button
            type="button"
            disabled={saving}
            onClick={() => commitPatch(undoSnapshot, "Reverted previous change")}
            className="inline-flex items-center gap-1 px-2.5 py-1 rounded-md border border-[#263242] bg-[#10151c] text-xs text-[#cdd7e3] hover:border-cyan-400/50"
          >
            <RotateCcw className="w-3 h-3" />
            Undo last apply
          </button>
        )}
      </div>

      {showTplForm && (
        <form onSubmit={saveCustomTemplate} className="bg-[#10151c] border border-[#263242] rounded-lg p-3 flex items-center gap-2">
          <input
            value={tplName}
            onChange={(e) => setTplName(e.target.value)}
            placeholder="Custom template name (e.g. Our Island Duo)"
            className="flex-1 bg-[#0b0e12] border border-[#263242] rounded-md px-3 py-1.5 text-xs text-[#e6edf3] focus:border-cyan-400 focus:outline-none"
          />
          <button type="submit" className="px-3 py-1.5 rounded-md bg-cyan-400 text-[#090c10] font-semibold text-xs">
            Save
          </button>
        </form>
      )}

      {/* Live Hot-Reload Receipt */}
      {lastLive && (
        <div className="bg-[#10151c] border border-emerald-500/40 rounded-lg px-3.5 py-2.5 flex items-center justify-between gap-3 flex-wrap text-xs">
          <div className="flex items-center gap-2 text-emerald-300">
            <Zap className="w-3.5 h-3.5 shrink-0" />
            <span>
              {lastLive.restart_reasons.length > 0
                ? `Saved — restart needed for: ${lastLive.restart_reasons.join(", ")}`
                : `Live on ${lastLive.maps.map((m) => m.title).join(", ") || "cluster"} — zero restarts, nobody kicked.`}
            </span>
          </div>
          <div className="flex items-center gap-2">
            {lastLive.difficulty_changed && (
              <button
                type="button"
                onClick={async () => {
                  try {
                    await post("/api/console", { text: "DestroyWildDinos" });
                    onToast("Wiped wild dinos — new max-level spawns active");
                  } catch (e: any) {
                    onToast(e.message, true);
                  }
                }}
                className="px-2.5 py-1 rounded bg-amber-400 text-[#090c10] font-semibold"
              >
                Wipe wild dinos
              </button>
            )}
            <button type="button" onClick={() => setLastLive(null)} className="text-[#6d7e93] hover:text-[#e6edf3]">
              Dismiss
            </button>
          </div>
        </div>
      )}

      {/* Compact Single-Row Preset Bar (Zero Card Grid — Keeps Simulator & Sliders Above the Fold) */}
      {(() => {
        const activeCustom = cfg.templates.find((t) => `tpl:${t.id}` === selectedPresetId);
        const activePreset = PRESETS.find((p) => p.id === selectedPresetId) || PRESETS[0];
        return (
          <div className="bg-[#10151c] border border-[#212b38] rounded-lg px-3.5 py-2.5 flex flex-wrap items-center justify-between gap-2.5">
            <div className="flex items-center gap-2 flex-wrap min-w-0 flex-1">
              <span className="text-[11px] font-mono uppercase tracking-wider text-[#6d7e93] shrink-0">Preset</span>
              <select
                value={selectedPresetId}
                onChange={(e) => setSelectedPresetId(e.target.value)}
                className="bg-[#0b0e12] border border-[#263242] rounded-md px-2.5 py-1.5 text-xs font-medium text-[#e6edf3] focus:border-cyan-400 focus:outline-none max-w-full sm:max-w-xs"
              >
                {cfg.templates.length > 0 && (
                  <optgroup label="Your Custom Templates">
                    {cfg.templates.map((t) => (
                      <option key={t.id} value={`tpl:${t.id}`}>
                        ★ {t.name}
                      </option>
                    ))}
                  </optgroup>
                )}
                <optgroup label={`Researched Presets (${PRESETS.length})`}>
                  {PRESETS.map((p) => (
                    <option key={p.id} value={p.id}>
                      {p.name} — {p.tag}
                    </option>
                  ))}
                </optgroup>
              </select>
              {!activeCustom && (
                <a
                  href={activePreset.sourceUrl}
                  target="_blank"
                  rel="noopener noreferrer"
                  className="inline-flex items-center gap-1 text-[11px] font-mono text-cyan-400 hover:underline shrink-0"
                >
                  {activePreset.sourceLabel}
                  <ExternalLink className="w-3 h-3" />
                </a>
              )}
            </div>

            <div className="flex items-center gap-1.5 flex-wrap shrink-0">
              <button
                type="button"
                disabled={saving}
                onClick={() =>
                  activeCustom
                    ? applyPresetNow(activeCustom.settings, activeCustom.name)
                    : applyPresetNow(activePreset.values, activePreset.name)
                }
                className="px-3 py-1.5 rounded-md bg-cyan-400 text-[#090c10] font-semibold text-xs hover:bg-cyan-300 disabled:opacity-50"
              >
                Apply live
              </button>
              {activeCustom && (
                <button
                  type="button"
                  onClick={async () => {
                    await post(`/api/templates/${activeCustom.id}/delete`);
                    setSelectedPresetId(PRESETS[0].id);
                    await onRefreshSettings();
                    onToast("Deleted template");
                  }}
                  className="p-1.5 rounded-md border border-red-500/30 text-red-400 hover:bg-red-500/10"
                  title="Delete custom template"
                >
                  <Trash2 className="w-3.5 h-3.5" />
                </button>
              )}
              <div className="hidden lg:flex items-center gap-1 pl-1.5 ml-1 border-l border-[#1f2936]">
                {["duo-syntac", "high-180", "high-300", "weekend-5x"].map((id) => {
                  const p = PRESETS.find((x) => x.id === id)!;
                  const short = id === "duo-syntac" ? "Duo" : id === "high-180" ? "Lv 180" : id === "high-300" ? "Lv 300" : "5×";
                  return (
                    <button
                      key={id}
                      type="button"
                      disabled={saving}
                      onClick={() => {
                        setSelectedPresetId(id);
                        applyPresetNow(p.values, p.name);
                      }}
                      className={`px-2 py-1 rounded text-[11px] font-mono border transition-colors ${
                        selectedPresetId === id
                          ? "border-cyan-400/50 bg-cyan-400/10 text-cyan-300"
                          : "border-[#232d39] bg-[#0c1016] text-[#8b99ab] hover:text-[#e6edf3]"
                      }`}
                    >
                      {short}
                    </button>
                  );
                })}
              </div>
            </div>
          </div>
        );
      })()}

      {/* Sticky Obelisk-Powered Live Outcome Simulator */}
      <div className="bg-[#10151c] border border-[#212b38] rounded-lg overflow-hidden">
        <div className="px-3.5 py-2.5 border-b border-[#1c2531] flex flex-wrap items-center justify-between gap-2">
          <div className="flex items-center gap-1.5 flex-wrap">
            {(
              [
                ["harvest", "Mining & Base"],
                ["highlvl", "High-Level Dinos"],
                ["taming", "Taming"],
                ["breeding", "Breeding"],
              ] as const
            ).map(([id, label]) => (
              <button
                key={id}
                type="button"
                onClick={() => setSimTab(id)}
                className={`px-2.5 py-1 rounded text-xs font-medium transition-colors ${
                  simTab === id
                    ? "bg-cyan-400 text-[#090c10] font-semibold"
                    : "text-[#8b99ab] hover:text-[#e6edf3] hover:bg-[#17202c]"
                }`}
              >
                {label}
              </button>
            ))}
          </div>

          {simTab !== "harvest" && (
            <div className="flex items-center gap-1.5">
              <div className="relative">
                <input
                  value={creatureQuery}
                  onChange={(e) => setCreatureQuery(e.target.value)}
                  placeholder={`Creature (${CREATURES.length} ASE)…`}
                  className="w-40 bg-[#0b0e12] border border-[#263242] rounded px-2 py-1 text-xs text-[#e6edf3] placeholder-[#5e6d80] focus:border-cyan-400 focus:outline-none"
                />
                {creatureQuery.trim() && (
                  <div className="absolute right-0 mt-1 w-56 max-h-56 overflow-y-auto bg-[#10151c] border border-[#2a3748] rounded-md shadow-xl z-20 divide-y divide-[#1a222d]">
                    {filteredCreatures.map((c) => (
                      <button
                        key={c.name}
                        type="button"
                        onClick={() => {
                          setSelectedCreatureName(c.name);
                          setCreatureQuery("");
                        }}
                        className="w-full px-2.5 py-1.5 text-left text-xs text-[#e6edf3] hover:bg-[#17202c] flex items-center justify-between"
                      >
                        <span>{c.name}</span>
                        <span className="font-mono text-[10px] text-[#6d7e93]">{c.hp} HP</span>
                      </button>
                    ))}
                  </div>
                )}
              </div>
              <select
                value={selectedCreature.name}
                onChange={(e) => setSelectedCreatureName(e.target.value)}
                className="bg-[#0b0e12] border border-[#263242] rounded px-2 py-1 text-xs text-cyan-300 font-medium focus:border-cyan-400 focus:outline-none"
              >
                {CREATURES.slice(0, 30).map((c) => (
                  <option key={c.name} value={c.name}>
                    {c.name}
                  </option>
                ))}
                {!CREATURES.slice(0, 30).some((c) => c.name === selectedCreature.name) && (
                  <option value={selectedCreature.name}>{selectedCreature.name}</option>
                )}
              </select>
            </div>
          )}
        </div>

        {/* Simulator Rows */}
        <div className="divide-y divide-[#1a222d] text-xs">
          {simTab === "harvest" && (
            <>
              <div className="px-3.5 py-2.5 flex flex-wrap items-center justify-between gap-2">
                <div className="flex items-center gap-2.5">
                  <ArkIcon slug="stone_pick" size="lg" />
                  <div>
                    <div className="font-medium text-[#e6edf3]">Stone Pick vs River Rock</div>
                    <div className="font-mono text-[11px] text-[#6d7e93]">{stonePickHits} hits ({hHealth}× rock HP)</div>
                  </div>
                </div>
                <div className="flex items-center gap-3 font-mono">
                  <span className="inline-flex items-center gap-1.5 text-[#e6edf3]">
                    <ArkIcon slug="flint" size="sm" /> {stonePickFlint}/hit
                  </span>
                  <span className="inline-flex items-center gap-1.5 text-[#e6edf3]">
                    <ArkIcon slug="stone" size="sm" /> {stonePickStone}/hit
                  </span>
                  <span className="text-[#7c8c9e]">
                    {stonePickFlint * stonePickHits} Flint / rock
                  </span>
                </div>
              </div>
              <div className="px-3.5 py-2.5 flex flex-wrap items-center justify-between gap-2">
                <div className="flex items-center gap-2.5">
                  <ArkIcon slug="metal_pick" size="lg" />
                  <div>
                    <div className="font-medium text-[#e6edf3]">Metal Pick vs Rich Metal Node</div>
                    <div className="font-mono text-[11px] text-[#6d7e93]">{metalPickHits} swings / node</div>
                  </div>
                </div>
                <div className="flex items-center gap-3 font-mono">
                  <span className="inline-flex items-center gap-1.5 text-[#e6edf3]">
                    <ArkIcon slug="metal" size="sm" /> {metalPickNode} Raw
                  </span>
                  <span className="inline-flex items-center gap-1.5 text-cyan-300">
                    <ArkIcon slug="metal_ingot" size="sm" /> {Math.floor(metalPickNode / 2)} Ingots
                  </span>
                </div>
              </div>
              <div className="px-3.5 py-2.5 flex flex-wrap items-center justify-between gap-2">
                <div className="flex items-center gap-2.5">
                  <ArkIcon slug="anky" size="lg" />
                  <div>
                    <div className="font-medium text-[#e6edf3]">Ankylosaurus (300% Melee) vs Metal</div>
                    <div className="font-mono text-[11px] text-[#6d7e93]">{ankyHits} tail swings / node</div>
                  </div>
                </div>
                <div className="flex items-center gap-3 font-mono">
                  <span className="inline-flex items-center gap-1.5 text-[#e6edf3]">
                    <ArkIcon slug="metal" size="sm" /> {ankyNode} Raw
                  </span>
                  <span className="inline-flex items-center gap-1.5 text-cyan-300">
                    <ArkIcon slug="metal_ingot" size="sm" /> {Math.floor(ankyNode / 2)} Ingots
                  </span>
                </div>
              </div>
              <div className="px-3.5 py-2.5 flex flex-wrap items-center justify-between gap-2">
                <div className="flex items-center gap-2.5">
                  <ArkIcon slug="metal_wall" size="lg" />
                  <div>
                    <div className="font-medium text-[#e6edf3]">3×3×2 Metal Starter Base (1,400 Ingots)</div>
                    <div className="font-mono text-[11px] text-[#6d7e93]">Metal stack: {Math.round(300 * stackMult)} · XP {xp}×</div>
                  </div>
                </div>
                <div className="flex items-center gap-3 font-mono">
                  <span className="inline-flex items-center gap-1.5 text-[#e6edf3]">
                    <ArkIcon slug="metal_pick" size="sm" /> {nodesPick} nodes hand
                  </span>
                  <span className="inline-flex items-center gap-1.5 text-emerald-400">
                    <ArkIcon slug="anky" size="sm" /> {nodesAnky} nodes Anky
                  </span>
                </div>
              </div>
            </>
          )}

          {simTab === "highlvl" && (
            <>
              <div className="px-3.5 py-2.5 flex flex-wrap items-center gap-1.5">
                <span className="font-mono text-[11px] text-[#6d7e93] mr-1">Wild cap:</span>
                {[
                  [4.0, "Lv 120"],
                  [5.0, "Lv 150 (Official)"],
                  [6.0, "Lv 180"],
                  [7.0, "Lv 210"],
                  [10.0, "Lv 300"],
                  [15.0, "Lv 450"],
                ].map(([d, lbl]) => {
                  const active = Math.abs(effDiff - Number(d)) < 0.05;
                  return (
                    <button
                      key={String(d)}
                      type="button"
                      onClick={() => {
                        setByName("DifficultyOffset", "1.0");
                        setByName("OverrideOfficialDifficulty", Number(d) === 4.0 ? "" : Number(d).toFixed(1));
                      }}
                      className={`px-2 py-1 rounded text-[11px] font-mono border transition-colors ${
                        active
                          ? "bg-cyan-400 text-[#090c10] border-cyan-400 font-semibold"
                          : "border-[#263242] bg-[#0c1016] text-[#cdd7e3] hover:border-cyan-400/50"
                      }`}
                    >
                      {lbl}
                    </button>
                  );
                })}
              </div>
              <div className="px-3.5 py-2.5 flex flex-wrap items-center justify-between gap-2">
                <div className="flex items-center gap-2.5">
                  <ArkIcon slug={selectedCreature.icon} size="lg" />
                  <div>
                    <div className="font-medium text-[#e6edf3]">
                      Diff {effDiff.toFixed(1)} · Step {levelStep} (30 tiers)
                    </div>
                    <div className="text-[11px] text-[#6d7e93]">
                      <a href="https://ark.wiki.gg/wiki/Difficulty" target="_blank" rel="noopener noreferrer" className="text-cyan-400 hover:underline">
                        ARK Wiki: Difficulty ↗
                      </a>{" "}
                      · Island vanilla top-tier spawns ~2.5% vs ~25–50% with{" "}
                      <a href="https://steamcommunity.com/sharedfiles/filedetails/?id=2182894352" target="_blank" rel="noopener noreferrer" className="text-cyan-400 hover:underline">
                        Custom Dino Levels ↗
                      </a>
                    </div>
                  </div>
                </div>
                <div className="flex items-center gap-2.5 font-mono">
                  <span className="text-[#e6edf3]">Wild {maxWild}</span>
                  <span className="text-cyan-300">Tek {maxTek}</span>
                  <span className="text-emerald-400">Tame {perfectTame}</span>
                  <span className="text-[#7c8c9e]">Max {maxPostXp}</span>
                </div>
              </div>
              <div className="px-3.5 py-2.5 flex flex-wrap items-center justify-between gap-2">
                <div className="flex items-center gap-2.5">
                  <ArkIcon slug={selectedCreature.icon} size="lg" />
                  <div>
                    <div className="font-medium text-[#e6edf3]">
                      Lv {maxWild} {selectedCreature.name} Knockout
                    </div>
                    <div className="font-mono text-[11px] text-[#6d7e93]">
                      {koSelected.torpor.toLocaleString()} torpor · ~{koSelected.avgHp.toLocaleString()} avg HP
                      {selectedCreature.headMult > 1 ? ` · ${selectedCreature.headMult}× headshot` : ""}
                    </div>
                  </div>
                </div>
                <div className="flex items-center gap-3 font-mono flex-wrap">
                  <span className="inline-flex items-center gap-1.5 text-[#e6edf3]">
                    <ArkIcon slug="tranq_dart" size="sm" /> {koSelected.darts} darts
                  </span>
                  <span className="inline-flex items-center gap-1.5 text-cyan-300">
                    <ArkIcon slug="shocking_dart" size="sm" /> {koSelected.shock} shock
                  </span>
                  <span className={`inline-flex items-center gap-1.5 ${koSelected.killRisk ? "text-red-400" : "text-[#8b99ab]"}`}>
                    <ArkIcon slug="tranq_arrow" size="sm" /> {koSelected.arrows} arrows{koSelected.killRisk ? " (kill risk)" : ""}
                  </span>
                </div>
              </div>
              <div className="px-3.5 py-2.5 flex flex-wrap items-center justify-between gap-2">
                <div className="flex items-center gap-2.5">
                  <ArkIcon slug="beacon" size="lg" />
                  <div>
                    <div className="font-medium text-[#e6edf3]">Bosses Fixed · Supply Crates Scale</div>
                    <div className="text-[11px] text-[#6d7e93]">
                      Boss HP stays fixed at Lv 300; crates scale with difficulty ({((effDiff / 5) * loot).toFixed(2)}× vs Official).
                    </div>
                  </div>
                </div>
                <div className="font-mono text-[11px]">
                  {hasCustomLevelsMod ? (
                    <span className="text-emerald-400">Custom Dino Levels active</span>
                  ) : effDiff >= 8 && loot > 1 ? (
                    <span className="text-amber-400">Lower loot mult to ~0.75×</span>
                  ) : (
                    <span className="text-[#7c8c9e]">Balanced</span>
                  )}
                </div>
              </div>
            </>
          )}

          {simTab === "taming" && (
            <div className="px-3.5 py-3 flex flex-wrap items-center justify-between gap-3">
              <div className="flex items-center gap-2.5">
                <ArkIcon slug={selectedCreature.icon} size="lg" />
                <div>
                  <div className="font-medium text-[#e6edf3]">
                    Lv {maxWild} {selectedCreature.name} ({taming.toFixed(1)}× taming)
                  </div>
                  <div className="font-mono text-[11px] text-[#6d7e93]">
                    {selectedCreature.diet} · Obelisk UE4 data ·{" "}
                    <a href="https://www.dododex.com/" target="_blank" rel="noopener noreferrer" className="text-cyan-400 hover:underline">
                      Dododex ↗
                    </a>
                  </div>
                </div>
              </div>
              <div className="flex items-center gap-3 font-mono flex-wrap">
                <span className="inline-flex items-center gap-1.5 text-emerald-400">
                  <ArkIcon slug="kibble" size="sm" /> {tameSelected.kibbleCnt} ({durMin(tameSelected.kibbleMin)})
                </span>
                <span className="inline-flex items-center gap-1.5 text-[#e6edf3]">
                  <ArkIcon slug="raw_prime_meat" size="sm" /> {tameSelected.primeCnt} ({durMin(tameSelected.primeMin)})
                </span>
                <span className="inline-flex items-center gap-1.5 text-[#8b99ab]">
                  <ArkIcon slug="raw_meat" size="sm" /> {tameSelected.rawCnt} ({durMin(tameSelected.rawMin)})
                </span>
                <span className="inline-flex items-center gap-1.5 text-amber-300">
                  <ArkIcon slug="narcotic" size="sm" /> {tameSelected.kibbleNarc}–{tameSelected.rawNarc}
                </span>
              </div>
            </div>
          )}

          {simTab === "breeding" &&
            breedWatch.map((b) => (
              <div key={b.creature.name} className="px-3.5 py-2.5 flex flex-wrap items-center justify-between gap-2">
                <div className="flex items-center gap-2.5">
                  <ArkIcon slug={b.creature.icon} size="lg" />
                  <div>
                    <div className="font-medium text-[#e6edf3]">{b.creature.name}</div>
                    <div className="font-mono text-[11px] text-[#6d7e93]">Cuddle every {durMin(b.cuddleMin)}</div>
                  </div>
                </div>
                <div className="flex items-center gap-3 font-mono flex-wrap">
                  <span className="inline-flex items-center gap-1.5 text-[#cdd7e3]">
                    <ArkIcon slug="egg" size="sm" /> {durMin(b.hatchM)}
                  </span>
                  <span className="inline-flex items-center gap-1.5 text-[#e6edf3]">
                    <ArkIcon slug="imprint" size="sm" /> {durMin(b.matureM)}
                  </span>
                  <span
                    className={
                      b.status === "ok"
                        ? "text-emerald-400"
                        : b.status === "tight"
                          ? "text-amber-400"
                          : "text-red-400"
                    }
                  >
                    {b.status === "ok"
                      ? `100% (${b.cuddles}× ${b.pctPer}%)`
                      : b.status === "tight"
                        ? `Tight (${b.cuddles} cuddle)`
                        : `Broken (${b.maxImprint}%)`}
                  </span>
                </div>
              </div>
            ))}
        </div>

        {/* Automated Edge-Case Guardrails */}
        {guards.length > 0 && (
          <div className="p-2.5 bg-[#0c1016] border-t border-[#1c2531] space-y-1.5">
            {guards.map((g, i) => (
              <div
                key={i}
                className={`px-3 py-2 rounded border text-xs flex items-center justify-between gap-2 flex-wrap ${
                  g.bad
                    ? "border-red-500/40 bg-red-500/10 text-red-200"
                    : "border-amber-500/40 bg-amber-500/10 text-amber-200"
                }`}
              >
                <span className="inline-flex items-center gap-2">
                  <AlertTriangle className="w-3.5 h-3.5 shrink-0" />
                  {g.text}
                </span>
                <button
                  type="button"
                  onClick={g.fix}
                  className="px-2.5 py-1 rounded bg-[#090c10] border border-[#2d3a4b] text-[#e6edf3] font-medium hover:border-cyan-400"
                >
                  {g.fixLabel}
                </button>
              </div>
            ))}
          </div>
        )}
      </div>

      {/* Beacon-Style Domain Editor Tabs (Zero Nested Sidebar) */}
      <div className="bg-[#10151c] border border-[#212b38] rounded-lg overflow-hidden">
        <div className="px-2.5 pt-2 border-b border-[#1c2531] flex items-center gap-1 overflow-x-auto">
          {(
            [
              ["rates", "Rates & Harvest"],
              ["dinos", "Difficulty & Dinos"],
              ["breeding", "Breeding Tuner"],
              ["stats", "Player & Dino Stats"],
              ["world", "World & Rules"],
              ["all", `All Settings (${cfg.catalog.length})`],
            ] as const
          ).map(([id, label]) => (
            <button
              key={id}
              type="button"
              onClick={() => setDomainTab(id)}
              className={`px-3 py-2 text-xs font-medium whitespace-nowrap border-b-2 transition-colors ${
                domainTab === id
                  ? "border-cyan-400 text-cyan-300"
                  : "border-transparent text-[#8b99ab] hover:text-[#e6edf3]"
              }`}
            >
              {label}
            </button>
          ))}
        </div>

        {/* Domain Editor Bodies */}
        {domainTab === "rates" && (
          <div className="divide-y divide-[#1a222d]">
            {pickItems([
              "XPMultiplier",
              "HarvestAmountMultiplier",
              "HarvestHealthMultiplier",
              "UseOptimizedHarvestingHealth",
              "ClampResourceHarvestDamage",
              "TamingSpeedMultiplier",
              "DinoCharacterFoodDrainMultiplier",
              "SupplyCrateLootQualityMultiplier",
              "FishingLootQualityMultiplier",
              "ItemStackSizeMultiplier",
              "ResourcesRespawnPeriodMultiplier",
              "CropGrowthSpeedMultiplier",
            ]).map(renderSettingRow)}
          </div>
        )}

        {domainTab === "dinos" && (
          <div className="divide-y divide-[#1a222d]">
            <div className="px-3.5 py-2.5 bg-[#0c1016] flex flex-wrap items-center justify-between gap-2 text-xs">
              <span className="text-[#8b99ab]">
                Wild level cap = <span className="font-mono text-cyan-300">OverrideOfficialDifficulty × 30</span>. After changing difficulty, wipe wild dinos so new spawns appear.
              </span>
              <button
                type="button"
                onClick={async () => {
                  try {
                    await post("/api/console", { text: "DestroyWildDinos" });
                    onToast("Ran DestroyWildDinos across running maps");
                  } catch (e: any) {
                    onToast(e.message, true);
                  }
                }}
                className="inline-flex items-center gap-1.5 px-2.5 py-1 rounded bg-amber-400/15 border border-amber-400/40 text-amber-300 font-medium hover:bg-amber-400/25"
              >
                <Sparkles className="w-3.5 h-3.5" />
                DestroyWildDinos
              </button>
            </div>
            {pickItems([
              "OverrideOfficialDifficulty",
              "DifficultyOffset",
              "DinoCountMultiplier",
              "DinoDamageMultiplier",
              "DinoResistanceMultiplier",
              "TamedDinoDamageMultiplier",
              "TamedDinoResistanceMultiplier",
              "AllowFlyerCarryPvE",
              "MaxTamedDinos",
              "EnableCryoSicknessPVE",
            ]).map(renderSettingRow)}
          </div>
        )}

        {domainTab === "breeding" && (
          <div>
            {/* Beacon-Style Reverse Breeding Solver */}
            <div className="p-3.5 bg-[#0c1016] border-b border-[#1c2531] space-y-3">
              <div className="flex items-center justify-between gap-2 flex-wrap">
                <div>
                  <div className="text-xs font-semibold text-cyan-300">Reverse Breeding Tuner (Beacon-style)</div>
                  <div className="text-[11px] text-[#6d7e93]">
                    Pick how long a Rex should take to raise and how many imprints — computes exact multipliers automatically.
                  </div>
                </div>
                <button
                  type="button"
                  onClick={() => {
                    setByName("BabyMatureSpeedMultiplier", String(solvedBreed.matureMult));
                    setByName("EggHatchSpeedMultiplier", String(solvedBreed.hatchMult));
                    setByName("BabyCuddleIntervalMultiplier", String(solvedBreed.cuddleInt));
                    setByName("BabyImprintAmountMultiplier", String(solvedBreed.imprintAmt));
                    setSimTab("breeding");
                    onToast(`Staged ${durMin(targetRexMin)} Rex raise (${targetImprints} imprints)`);
                  }}
                  className="px-3 py-1.5 rounded-md bg-cyan-400 text-[#090c10] font-semibold text-xs hover:bg-cyan-300"
                >
                  Apply to sliders
                </button>
              </div>
              <div className="grid grid-cols-1 sm:grid-cols-2 gap-3 text-xs">
                <label className="space-y-1">
                  <div className="flex justify-between font-mono">
                    <span className="text-[#8b99ab]">Target Rex raise time</span>
                    <span className="text-cyan-300">{durMin(targetRexMin)}</span>
                  </div>
                  <input
                    type="range"
                    min={30}
                    max={720}
                    step={15}
                    value={targetRexMin}
                    onChange={(e) => setTargetRexMin(Number(e.target.value))}
                    className="w-full"
                  />
                </label>
                <label className="space-y-1">
                  <div className="flex justify-between font-mono">
                    <span className="text-[#8b99ab]">Target imprints for 100%</span>
                    <span className="text-cyan-300">{targetImprints} cuddle{targetImprints > 1 ? "s" : ""}</span>
                  </div>
                  <input
                    type="range"
                    min={1}
                    max={8}
                    step={1}
                    value={targetImprints}
                    onChange={(e) => setTargetImprints(Number(e.target.value))}
                    className="w-full"
                  />
                </label>
              </div>
              <div className="flex flex-wrap gap-3 text-[11px] font-mono text-[#8b99ab]">
                <span>Mature <strong className="text-[#e6edf3]">{solvedBreed.matureMult}×</strong></span>
                <span>Hatch <strong className="text-[#e6edf3]">{solvedBreed.hatchMult}×</strong></span>
                <span>Cuddle <strong className="text-[#e6edf3]">{solvedBreed.cuddleInt}</strong></span>
                <span>Imprint Amt <strong className="text-[#e6edf3]">{solvedBreed.imprintAmt}×</strong></span>
              </div>
            </div>

            <div className="divide-y divide-[#1a222d]">
              {pickItems([
                "BabyMatureSpeedMultiplier",
                "EggHatchSpeedMultiplier",
                "BabyCuddleIntervalMultiplier",
                "BabyImprintAmountMultiplier",
                "MatingIntervalMultiplier",
                "MatingSpeedMultiplier",
                "AllowAnyoneBabyImprintCuddle",
                "BabyFoodConsumptionSpeedMultiplier",
                "LayEggIntervalMultiplier",
              ]).map(renderSettingRow)}
            </div>
          </div>
        )}

        {domainTab === "stats" && (
          <div className="divide-y divide-[#1a222d]">
            {pickItems([
              "PerLevelStatsMultiplier_Player[7]",
              "PerLevelStatsMultiplier_Player[0]",
              "PerLevelStatsMultiplier_Player[1]",
              "PerLevelStatsMultiplier_Player[8]",
              "PerLevelStatsMultiplier_Player[9]",
              "PerLevelStatsMultiplier_Player[10]",
              "PerLevelStatsMultiplier_DinoTamed[7]",
              "PerLevelStatsMultiplier_DinoTamed[1]",
              "PlayerDamageMultiplier",
              "PlayerResistanceMultiplier",
              "bAllowUnlimitedRespecs",
            ]).map(renderSettingRow)}
          </div>
        )}

        {domainTab === "world" && (
          <div>
            {/* Visual Day/Night Cycle Bar */}
            <div className="px-3.5 py-3 bg-[#0c1016] border-b border-[#1c2531] space-y-1.5">
              <div className="flex justify-between text-xs font-mono">
                <span className="text-[#8b99ab]">Full day cycle: {durMin(dayMin + nightMin)}</span>
                <span>
                  <span className="text-amber-300">Day {durMin(dayMin)}</span> ·{" "}
                  <span className="text-cyan-300">Night {durMin(nightMin)}</span>
                </span>
              </div>
              <div className="h-2 rounded-full overflow-hidden flex bg-[#19222d]">
                <div
                  className="bg-amber-400/80"
                  style={{ width: `${(dayMin / Math.max(1, dayMin + nightMin)) * 100}%` }}
                />
                <div
                  className="bg-indigo-400/75"
                  style={{ width: `${(nightMin / Math.max(1, dayMin + nightMin)) * 100}%` }}
                />
              </div>
            </div>
            <div className="divide-y divide-[#1a222d]">
              {pickItems([
                "serverPVE",
                "AlwaysAllowStructurePickup",
                "AllowCaveBuildingPvE",
                "bDisableStructurePlacementCollision",
                "DayCycleSpeedScale",
                "DayTimeSpeedScale",
                "NightTimeSpeedScale",
                "GlobalSpoilingTimeMultiplier",
                "DisableStructureDecayPvE",
                "DisableDinoDecayPvE",
                "ShowFloatingDamageText",
                "ShowMapPlayerLocation",
                "ServerCrosshair",
                "CrossARKAllowForeignDinoDownloads",
                "bUseSingleplayerSettings",
              ]).map(renderSettingRow)}
            </div>
          </div>
        )}

        {domainTab === "all" && (
          <div>
            <div className="p-3 border-b border-[#1c2531] flex flex-wrap items-center gap-2">
              <div className="relative flex-1 min-w-[200px]">
                <Search className="w-3.5 h-3.5 text-[#5e6d80] absolute left-2.5 top-2" />
                <input
                  value={searchQ}
                  onChange={(e) => setSearchQ(e.target.value)}
                  placeholder={`Search all ${cfg.catalog.length} verified ASE settings…`}
                  className="w-full bg-[#0b0e12] border border-[#263242] rounded-md pl-8 pr-3 py-1.5 text-xs text-[#e6edf3] placeholder-[#5e6d80] focus:border-cyan-400 focus:outline-none"
                />
              </div>
              <div className="flex items-center gap-1">
                {(
                  [
                    ["all", "All"],
                    ["changed", "Changed"],
                    ["live", "Live"],
                    ["restart", "Restart"],
                  ] as const
                ).map(([m, lbl]) => (
                  <button
                    key={m}
                    type="button"
                    onClick={() => setFilterMode(m)}
                    className={`px-2 py-1 rounded text-xs ${
                      filterMode === m
                        ? "bg-cyan-400/15 text-cyan-300 font-medium"
                        : "text-[#7c8c9e] hover:text-[#e6edf3]"
                    }`}
                  >
                    {lbl}
                  </button>
                ))}
              </div>
            </div>
            <div className="divide-y divide-[#1a222d] max-h-[540px] overflow-y-auto">
              {allFiltered.length === 0 ? (
                <div className="px-4 py-8 text-center text-xs text-[#6d7e93]">No matching ASE settings</div>
              ) : (
                allFiltered.map(renderSettingRow)
              )}
            </div>
            {owner && (
              <RawIniBox
                extra={cfg.extra_ini || {}}
                onSave={async (extra) => {
                  try {
                    const r = await putSettings<{ note: string }>({ extra_ini: extra });
                    await onRefreshSettings();
                    onToast(r.note);
                  } catch (e: any) {
                    onToast(e.message, true);
                  }
                }}
              />
            )}
          </div>
        )}
      </div>

      {/* Slim Floating Apply Bar (only when slider edits are staged) */}
      {pendingKeys.length > 0 && (
        <div className="fixed left-0 right-0 bottom-16 md:bottom-4 z-40 px-3 flex justify-center pointer-events-none">
          <div className="pointer-events-auto w-full max-w-xl bg-[#131a24] border border-cyan-400/50 rounded-lg px-3.5 py-2.5 shadow-2xl flex items-center justify-between gap-3">
            <div className="text-xs">
              <span className="font-semibold text-[#e6edf3]">
                {pendingKeys.length} change{pendingKeys.length > 1 ? "s" : ""}
              </span>
              <span className="text-[#8b99ab] ml-1.5">
                · {pendingNeedsRestart ? "includes restart-only key" : "applies live without restart"}
              </span>
            </div>
            <div className="flex items-center gap-2 shrink-0">
              <button
                type="button"
                onClick={() => setPending({})}
                className="px-2.5 py-1 rounded border border-[#2d3a4b] text-xs text-[#cdd7e3] hover:bg-[#1a2330]"
              >
                Discard
              </button>
              <button
                type="button"
                disabled={saving}
                onClick={() => commitPatch(pending)}
                className="inline-flex items-center gap-1 px-3 py-1 rounded bg-cyan-400 text-[#090c10] font-semibold text-xs hover:bg-cyan-300 disabled:opacity-50"
              >
                <Check className="w-3.5 h-3.5" />
                {pendingNeedsRestart ? "Save" : "Apply live"}
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}

function RawIniBox({
  extra,
  onSave,
}: {
  extra: Record<string, string>;
  onSave: (next: Record<string, string>) => Promise<void>;
}) {
  const [gus, setGus] = useState(extra["GameUserSettings.ini"] || "");
  const [game, setGame] = useState(extra["Game.ini"] || "");
  return (
    <details className="border-t border-[#1c2531] bg-[#0c1016]">
      <summary className="px-3.5 py-2.5 cursor-pointer text-xs font-mono text-[#7c8c9e] hover:text-[#e6edf3]">
        Owner Raw INI Lines (GameUserSettings.ini / Game.ini)
      </summary>
      <div className="px-3.5 pb-3.5 space-y-2.5">
        <div>
          <div className="text-[11px] font-mono text-[#6d7e93] mb-1">GameUserSettings.ini</div>
          <textarea
            value={gus}
            onChange={(e) => setGus(e.target.value)}
            rows={4}
            className="w-full bg-[#080b0f] border border-[#263242] rounded p-2 font-mono text-xs text-[#e6edf3] focus:border-cyan-400 focus:outline-none"
          />
        </div>
        <div>
          <div className="text-[11px] font-mono text-[#6d7e93] mb-1">Game.ini</div>
          <textarea
            value={game}
            onChange={(e) => setGame(e.target.value)}
            rows={4}
            className="w-full bg-[#080b0f] border border-[#263242] rounded p-2 font-mono text-xs text-[#e6edf3] focus:border-cyan-400 focus:outline-none"
          />
        </div>
        <button
          type="button"
          onClick={() => onSave({ "GameUserSettings.ini": gus, "Game.ini": game })}
          className="px-3 py-1.5 rounded bg-cyan-400 text-[#090c10] font-semibold text-xs"
        >
          Save Raw INI
        </button>
      </div>
    </details>
  );
}
