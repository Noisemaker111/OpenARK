// Plain-words settings proposal bar: describe what you want in normal English, see the exact
// catalog changes, live formula drawings, and side effects before tapping Apply.
import { useMemo, useState } from "react";
import { AlertTriangle, ArrowRight, Check, Info, Send, SlidersHorizontal, X } from "lucide-react";
import type { BaseFootprint, CatalogItem, OfficialMap, ProposedSettingChange, SettingsProposalResp } from "../lib/types";
import { post } from "../lib/api";
import { friendlyLabel } from "../lib/arkData";
import { RESOURCE_REGROW_PRESETS, type StrengthPreset, detectSideEffects } from "../lib/settingsMath";
import {
  BabyClockVisualizer,
  BaseRegrowVisualizer,
  CliffFallVisualizer,
  DamageCompareVisualizer,
  DayNightDialVisualizer,
  DecayTimerVisualizer,
  WildCapVisualizer,
} from "./SettingVisualizers";
import { Button, Input } from "./ui";

const QUICK_ASKS = [
  { label: "More trees & rocks closer to base", prompt: "Increase resource spawn rate and let trees and rocks regrow closer to my base" },
  { label: "Safer fall damage", prompt: "Make fall damage much more forgiving so small cliffs don't hurt" },
  { label: "Longer days, shorter nights", prompt: "Make daytime longer and nighttime much shorter" },
  { label: "Faster breeding & imprints", prompt: "Faster baby growth with easy 100% imprints" },
];

export function SettingsAiBar({
  owner,
  scope,
  maps,
  catalogByName,
  currentNum,
  currentRaw,
  footprint,
  onLoadIntoDraft,
  onApplyToMaps,
}: {
  owner: boolean;
  scope: string;
  maps: OfficialMap[];
  catalogByName: Map<string, CatalogItem>;
  currentNum: (name: string, def: number) => number;
  currentRaw: (name: string) => string;
  footprint?: BaseFootprint;
  onLoadIntoDraft: (changes: Record<string, string>) => void;
  onApplyToMaps: (changes: Record<string, string>, targetMaps: string[] | "cluster", label: string) => Promise<void>;
}) {
  const [query, setQuery] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [proposal, setProposal] = useState<SettingsProposalResp | null>(null);
  const [targetAll, setTargetAll] = useState(scope === "cluster");
  const [pickedMaps, setPickedMaps] = useState<string[]>(() =>
    scope === "cluster" ? maps.filter((m) => m.on).map((m) => m.map) : [scope],
  );
  const [applying, setApplying] = useState(false);

  const activeMaps = useMemo(() => maps.filter((m) => m.on), [maps]);

  const ask = async (text: string) => {
    const trimmed = text.trim();
    if (!trimmed) return;
    setQuery(trimmed);
    setBusy(true);
    setError(null);
    try {
      const res = await post<SettingsProposalResp>("/api/settings/propose", {
        request: trimmed,
        map: scope === "cluster" ? undefined : scope,
      });
      setProposal(res);
    } catch (e) {
      setError(e instanceof Error ? e.message : "Could not reach proposal helper — sliders still work below.");
    } finally {
      setBusy(false);
    }
  };

  // Builds a local verified proposal from one of the 3 resource strength presets (zero LLM needed).
  const previewResourcePreset = (preset: StrengthPreset) => {
    const changes: ProposedSettingChange[] = [];
    for (const [name, val] of Object.entries(preset.changes)) {
      const item = catalogByName.get(name.toLowerCase());
      if (!item) continue;
      changes.push({
        key: `${item.file}|${item.section}|${item.name}`,
        name: item.name,
        from: currentRaw(item.name) || item.default,
        to: val,
        default: item.default,
        apply_mode: item.apply_mode,
        verified: Boolean(item.verified),
        visual_group: item.visual_group || "base-regrow",
        reason: preset.tagline,
      });
    }
    setProposal({
      ok: true,
      ai_available: true,
      kind: "propose",
      reply: `${preset.label}: ${preset.tagline}. ${preset.tradeoff}`,
      changes,
      notes: [],
      remaining_today: proposal?.remaining_today ?? 50,
      daily_limit: proposal?.daily_limit ?? 50,
    });
  };

  const proposedMap = useMemo(() => {
    const out: Record<string, string> = {};
    for (const c of proposal?.changes ?? []) out[c.name] = c.to;
    return out;
  }, [proposal]);

  const currentMap = useMemo(() => {
    const out: Record<string, string> = {};
    for (const c of proposal?.changes ?? []) out[c.name] = c.from;
    return out;
  }, [proposal]);

  const warnings = useMemo(
    () => (proposal?.kind === "propose" ? detectSideEffects(proposedMap, currentMap) : []),
    [proposal, proposedMap, currentMap],
  );

  const visualGroups = useMemo(() => {
    const set = new Set<string>();
    for (const c of proposal?.changes ?? []) {
      const cat = catalogByName.get(c.name);
      const isVerified = c.verified ?? Boolean(cat?.verified);
      const vg = c.visual_group || cat?.visual_group;
      if (isVerified && vg && vg !== "none") set.add(vg);
    }
    return Array.from(set);
  }, [proposal, catalogByName]);

  const afterNum = (name: string, def: number): number => {
    if (name in proposedMap) {
      const n = Number(proposedMap[name]);
      if (Number.isFinite(n)) return n;
    }
    return currentNum(name, def);
  };

  const toggleMap = (map: string) => {
    setTargetAll(false);
    setPickedMaps((prev) => (prev.includes(map) ? prev.filter((m) => m !== map) : [...prev, map]));
  };

  const handleApply = async () => {
    if (!proposal || proposal.changes.length === 0 || !owner) return;
    const patch: Record<string, string> = {};
    for (const c of proposal.changes) patch[c.key] = c.to;
    setApplying(true);
    try {
      await onApplyToMaps(patch, targetAll ? "cluster" : pickedMaps, proposal.changes.map((c) => friendlyLabel(c.name)).join(", "));
      setProposal(null);
    } finally {
      setApplying(false);
    }
  };

  const handleLoadSliders = () => {
    if (!proposal) return;
    const patch: Record<string, string> = {};
    for (const c of proposal.changes) patch[c.key] = c.to;
    onLoadIntoDraft(patch);
    setProposal(null);
  };

  return (
    <div className="space-y-3 rounded-xl border border-line bg-surface p-4">
      <div className="flex flex-wrap items-baseline justify-between gap-2">
        <div>
          <h2 className="text-sm font-semibold text-fg">Ask in plain words</h2>
          <p className="text-xs text-muted">
            Say what you want to change — preview real distances, times, and damage before anything touches a running map.
          </p>
        </div>
        {proposal && proposal.daily_limit > 0 && (
          <span className="font-mono text-[11px] text-subtle">
            {proposal.remaining_today}/{proposal.daily_limit} AI asks left today
          </span>
        )}
      </div>

      <form
        onSubmit={(e) => {
          e.preventDefault();
          void ask(query);
        }}
        className="flex flex-col gap-2 sm:flex-row"
      >
        <Input
          value={query}
          onChange={(e) => setQuery(e.target.value)}
          placeholder='e.g. "more rocks and trees growing back closer to my base" or "less fall damage"'
          aria-label="Describe a server setting change"
          className="h-10 flex-1 text-sm"
        />
        <Button type="submit" variant="primary" size="md" disabled={busy || !query.trim() || !owner} className="h-10 shrink-0">
          <Send className="h-3.5 w-3.5" />
          {busy ? "Checking…" : "Preview change"}
        </Button>
      </form>

      {!owner && (
        <div className="text-xs text-muted">
          You&apos;re signed in as a friend: you can inspect settings and sliders, while only server owners can ask AI or apply changes.
        </div>
      )}

      {/* Quick starter chips + Jon's 3 ready-to-preview resource options */}
      <div className="flex flex-wrap items-center gap-1.5">
        {QUICK_ASKS.map((q) => (
          <button
            key={q.label}
            type="button"
            disabled={busy}
            onClick={() => {
              if (q.label.startsWith("More trees")) {
                previewResourcePreset(RESOURCE_REGROW_PRESETS[1]!);
                setQuery(q.prompt);
              } else if (owner) {
                void ask(q.prompt);
              }
            }}
            className="rounded-full border border-line bg-surface-2 px-3 py-1 text-xs text-fg-2 transition hover:border-line-strong hover:text-fg"
          >
            {q.label}
          </button>
        ))}
      </div>

      {error && (
        <div className="flex items-start gap-2 rounded-lg border border-amber-500/40 bg-amber-500/10 p-3 text-xs text-amber-200">
          <AlertTriangle className="mt-0.5 h-4 w-4 shrink-0 text-amber-400" />
          <span>{error}</span>
        </div>
      )}

      {/* Proposal preview card */}
      {proposal && (
        <div className="overflow-hidden rounded-lg border border-line-strong bg-surface-2">
          <div className="flex items-start justify-between gap-3 border-b border-line px-4 py-3">
            <div className="space-y-0.5">
              <div className="text-sm font-semibold text-fg">
                {proposal.kind === "propose"
                  ? "Proposed change (not applied yet)"
                  : proposal.kind === "refuse"
                    ? "Can't do that with server settings"
                    : proposal.kind === "answer"
                      ? "Answer"
                      : "AI helper unavailable"}
              </div>
              <p className="text-xs text-fg-2">{proposal.reply}</p>
            </div>
            <button
              type="button"
              onClick={() => setProposal(null)}
              aria-label="Close proposal"
              className="rounded p-1 text-muted hover:bg-hover hover:text-fg"
            >
              <X className="h-4 w-4" />
            </button>
          </div>

          {proposal.changes.length > 0 && (
            <>
              {/* Exact old -> new table */}
              <div className="divide-y divide-line/60 px-4 py-1">
                {proposal.changes.map((c) => (
                  <div key={c.key} className="flex flex-wrap items-center justify-between gap-2 py-2 text-xs">
                    <div className="min-w-0">
                      <div className="font-medium text-fg">{friendlyLabel(c.name)}</div>
                      <div className="text-[11px] text-subtle">
                        {c.name}
                        {c.apply_mode === "restart" ? " · Needs restart" : c.apply_mode === "dino_wipe" ? " · Wipe wild dinos" : " · Applies live"}
                      </div>
                    </div>
                    <div className="flex items-center gap-2 font-mono text-xs">
                      <span className="text-muted">{c.from || c.default}</span>
                      <ArrowRight className="h-3.5 w-3.5 text-subtle" />
                      <span className="rounded bg-accent/15 px-2 py-0.5 font-semibold text-accent">{c.to}</span>
                    </div>
                  </div>
                ))}
              </div>

              {/* Formula-driven visualizers for every affected group */}
              {visualGroups.includes("cliff-fall") && (
                <CliffFallVisualizer
                  nowFallMult={currentNum("MaxFallSpeedMultiplier", 1.0)}
                  afterFallMult={afterNum("MaxFallSpeedMultiplier", 1.0)}
                  nowResist={currentNum("PlayerResistanceMultiplier", 1.0)}
                  afterResist={afterNum("PlayerResistanceMultiplier", 1.0)}
                />
              )}
              {visualGroups.includes("base-regrow") && (
                <BaseRegrowVisualizer
                  nowStructReplenish={currentNum("ResourceNoReplenishRadiusStructures", 1.0)}
                  afterStructReplenish={afterNum("ResourceNoReplenishRadiusStructures", 1.0)}
                  nowStructPrevent={currentNum("StructurePreventResourceRadiusMultiplier", 1.0)}
                  afterStructPrevent={afterNum("StructurePreventResourceRadiusMultiplier", 1.0)}
                  nowPlayerRadius={currentNum("ResourceNoReplenishRadiusPlayers", 1.0)}
                  afterPlayerRadius={afterNum("ResourceNoReplenishRadiusPlayers", 1.0)}
                  nowRespawnPeriod={currentNum("ResourcesRespawnPeriodMultiplier", 1.0)}
                  afterRespawnPeriod={afterNum("ResourcesRespawnPeriodMultiplier", 1.0)}
                  footprint={footprint}
                  onPickPreset={previewResourcePreset}
                />
              )}
              {visualGroups.includes("day-dial") && (
                <DayNightDialVisualizer
                  nowCycle={currentNum("DayCycleSpeedScale", 1.0)}
                  nowDay={currentNum("DayTimeSpeedScale", 1.0)}
                  nowNight={currentNum("NightTimeSpeedScale", 1.0)}
                  afterCycle={afterNum("DayCycleSpeedScale", 1.0)}
                  afterDay={afterNum("DayTimeSpeedScale", 1.0)}
                  afterNight={afterNum("NightTimeSpeedScale", 1.0)}
                />
              )}
              {visualGroups.includes("baby-clock") && (
                <BabyClockVisualizer
                  species={{ name: "Rex", hatchMin: 300, matureMin: 5550 }}
                  nowHatch={currentNum("EggHatchSpeedMultiplier", 1.0)}
                  nowMature={currentNum("BabyMatureSpeedMultiplier", 1.0)}
                  nowCuddle={currentNum("BabyCuddleIntervalMultiplier", 1.0)}
                  nowImprint={currentNum("BabyImprintAmountMultiplier", 1.0)}
                  nowMating={currentNum("MatingIntervalMultiplier", 1.0)}
                  nowSp={/^true$/i.test(currentRaw("bUseSingleplayerSettings"))}
                  afterHatch={afterNum("EggHatchSpeedMultiplier", 1.0)}
                  afterMature={afterNum("BabyMatureSpeedMultiplier", 1.0)}
                  afterCuddle={afterNum("BabyCuddleIntervalMultiplier", 1.0)}
                  afterImprint={afterNum("BabyImprintAmountMultiplier", 1.0)}
                  afterMating={afterNum("MatingIntervalMultiplier", 1.0)}
                  afterSp={/^true$/i.test(proposedMap.bUseSingleplayerSettings ?? currentRaw("bUseSingleplayerSettings"))}
                />
              )}
              {visualGroups.includes("damage-compare") &&
                proposal.changes
                  .filter((c) => c.visual_group === "damage-compare")
                  .slice(0, 2)
                  .map((c) => (
                    <DamageCompareVisualizer
                      key={c.key}
                      settingName={c.name}
                      nowVal={Number(c.from || c.default) || 1}
                      afterVal={Number(c.to) || 1}
                    />
                  ))}
              {visualGroups.includes("decay-timer") &&
                proposal.changes
                  .filter((c) => c.visual_group === "decay-timer")
                  .slice(0, 2)
                  .map((c) => (
                    <DecayTimerVisualizer
                      key={c.key}
                      settingName={c.name}
                      nowVal={Number(c.from || c.default) || 1}
                      afterVal={Number(c.to) || 1}
                    />
                  ))}
              {visualGroups.includes("wild-level-cap") && (
                <WildCapVisualizer
                  nowOverride={currentNum("OverrideOfficialDifficulty", 0)}
                  nowOffset={currentNum("DifficultyOffset", 1.0)}
                  afterOverride={afterNum("OverrideOfficialDifficulty", 0)}
                  afterOffset={afterNum("DifficultyOffset", 1.0)}
                />
              )}

              {/* Deterministic side-effect warnings */}
              {(warnings.length > 0 || proposal.notes.length > 0) && (
                <div className="divide-y divide-line/60 border-t border-line px-4 py-2 text-xs">
                  {warnings.map((w, idx) => (
                    <div
                      key={idx}
                      className={`flex items-start gap-2 border-l-2 py-2 pl-2.5 ${
                        w.severity === "danger"
                          ? "border-red-400 text-red-200"
                          : w.severity === "warn"
                            ? "border-amber-400 text-amber-200"
                            : "border-accent text-fg-2"
                      }`}
                    >
                      {w.severity === "info" ? (
                        <Info className="mt-0.5 h-3.5 w-3.5 shrink-0 text-accent" />
                      ) : (
                        <AlertTriangle className="mt-0.5 h-3.5 w-3.5 shrink-0 text-amber-400" />
                      )}
                      <div>
                        <div className="font-semibold">{w.title}</div>
                        <div className="text-[11px] opacity-90">{w.detail}</div>
                      </div>
                    </div>
                  ))}
                  {proposal.notes.map((n, idx) => (
                    <div key={`n-${idx}`} className="py-1.5 text-[11px] text-muted">
                      {n}
                    </div>
                  ))}
                </div>
              )}

              {/* Target maps + Apply / Edit actions */}
              <div className="flex flex-wrap items-center justify-between gap-3 border-t border-line bg-surface px-4 py-3">
                <div className="flex flex-wrap items-center gap-1.5 text-xs">
                  <span className="text-muted">Apply to:</span>
                  <button
                    type="button"
                    onClick={() => setTargetAll(true)}
                    className={`rounded-md border px-2 py-1 text-[11px] font-medium ${
                      targetAll ? "border-accent bg-accent/15 text-fg" : "border-line bg-surface-2 text-muted"
                    }`}
                  >
                    Every map
                  </button>
                  {activeMaps.map((m) => {
                    const selected = !targetAll && pickedMaps.includes(m.map);
                    return (
                      <button
                        key={m.map}
                        type="button"
                        onClick={() => toggleMap(m.map)}
                        className={`rounded-md border px-2 py-1 text-[11px] font-medium ${
                          selected ? "border-accent bg-accent/15 text-fg" : "border-line bg-surface-2 text-muted hover:text-fg"
                        }`}
                      >
                        {m.title}
                      </button>
                    );
                  })}
                </div>
                <div className="flex items-center gap-2">
                  <Button variant="ghost" size="sm" onClick={handleLoadSliders}>
                    <SlidersHorizontal className="h-3.5 w-3.5" />
                    Tweak in sliders
                  </Button>
                  <Button
                    variant="primary"
                    size="sm"
                    disabled={!owner || applying || (!targetAll && pickedMaps.length === 0)}
                    onClick={() => void handleApply()}
                  >
                    <Check className="h-3.5 w-3.5" />
                    {applying ? "Applying live…" : "Apply live"}
                  </Button>
                </div>
              </div>
            </>
          )}
        </div>
      )}
    </div>
  );
}
