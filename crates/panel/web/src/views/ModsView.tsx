import { useEffect, useState } from "react";
import { ArrowUp, ArrowDown, Plus, Trash2, Search, ExternalLink } from "lucide-react";
import type { SettingsResp, WorkshopItem } from "../lib/types";
import { api, extractWorkshopId, post, putSettings } from "../lib/api";
import { CURATED_MODS } from "../lib/arkData";

interface Props {
  cfg: SettingsResp;
  owner: boolean;
  onRefreshSettings: () => Promise<void>;
  onToast: (msg: string, bad?: boolean) => void;
}

export function ModsView({ cfg, owner, onRefreshSettings, onToast }: Props) {
  const [details, setDetails] = useState<Record<string, WorkshopItem>>({});
  const [query, setQuery] = useState("");
  const [results, setResults] = useState<WorkshopItem[] | null>(null);
  const [searching, setSearching] = useState(false);

  useEffect(() => {
    const ids = [...new Set([...cfg.mods, ...CURATED_MODS.map((m) => m.id)])].filter((id) => !details[id]);
    if (!ids.length) return;
    post<{ items: WorkshopItem[] }>("/api/workshop", ids)
      .then((r) => {
        setDetails((prev) => {
          const next = { ...prev };
          for (const it of r.items) next[it.id] = it;
          return next;
        });
      })
      .catch(() => {});
  }, [cfg.mods.join(",")]);

  const saveMods = async (mods: string[], msg: string) => {
    try {
      await putSettings({ mods });
      await onRefreshSettings();
      onToast(msg);
    } catch (e: any) {
      onToast(e.message, true);
    }
  };

  // Typed config for Custom Dino Levels (2182894352)
  const hasCustomLevels = cfg.mods.includes("2182894352");
  const gusExtra = cfg.extra_ini?.["GameUserSettings.ini"] || "";
  const curCurve: "high" | "rag" | "off" = /WantsHighLevels\s*=\s*True/i.test(gusExtra)
    ? "high"
    : /WantsRagLevels\s*=\s*True/i.test(gusExtra)
      ? "rag"
      : "off";

  const setCustomLevelsCurve = async (mode: "high" | "rag" | "off") => {
    if (!owner) return onToast("Owner only", true);
    // Strip existing [CustomLevelDistrib] block cleanly
    const stripped = gusExtra
      .replace(/\[CustomLevelDistrib\][\s\S]*?(?=\n\[|$)/gi, "")
      .trim();
    const block =
      mode === "high"
        ? "[CustomLevelDistrib]\nWantsHighLevels=True"
        : mode === "rag"
          ? "[CustomLevelDistrib]\nWantsRagLevels=True"
          : "";
    const nextGus = [stripped, block].filter(Boolean).join("\n\n") + (block || stripped ? "\n" : "");
    try {
      await putSettings({
        extra_ini: { ...(cfg.extra_ini || {}), "GameUserSettings.ini": nextGus },
      });
      await onRefreshSettings();
      onToast(`Custom Dino Levels curve: ${mode === "high" ? "High-level bias" : mode === "rag" ? "Ragnarok curve" : "Default"}`);
    } catch (e: any) {
      onToast(e.message, true);
    }
  };

  const runSearch = async (e: React.FormEvent) => {
    e.preventDefault();
    const raw = query.trim();
    if (!raw) return;
    const directId = extractWorkshopId(raw);
    if (directId && /^\d+$/.test(raw.replace(/https?:\/\/\S+id=/, ""))) {
      if (!cfg.mods.includes(directId)) {
        await saveMods([...cfg.mods, directId], `Added mod ${directId}`);
      }
      setQuery("");
      return;
    }
    setSearching(true);
    try {
      const r = await api<{ items: WorkshopItem[] }>(`/api/workshop/search?q=${encodeURIComponent(raw)}`);
      setResults(r.items);
    } catch (err: any) {
      onToast(err.message, true);
    } finally {
      setSearching(false);
    }
  };

  const renderRow = (id: string, note: string | undefined, actions: React.ReactNode) => {
    const d = details[id];
    return (
      <div key={id} className="px-3.5 py-2.5 flex items-center justify-between gap-3">
        <div className="flex items-center gap-3 min-w-0">
          {d?.preview ? (
            <img
              src={`${d.preview}?imw=96&imh=96&ima=fit&impolicy=Letterbox`}
              alt=""
              className="w-11 h-11 rounded object-cover bg-[#141b24] border border-[#232d39] shrink-0"
            />
          ) : (
            <div className="w-11 h-11 rounded bg-[#141b24] border border-[#232d39] shrink-0" />
          )}
          <div className="min-w-0">
            <div className="flex items-center gap-1.5">
              <span className="text-sm font-medium text-[#e6edf3] truncate">{d?.title || id}</span>
              <a
                href={`https://steamcommunity.com/sharedfiles/filedetails/?id=${id}`}
                target="_blank"
                rel="noopener noreferrer"
                className="text-[#5e6d80] hover:text-cyan-300 shrink-0"
              >
                <ExternalLink className="w-3 h-3" />
              </a>
            </div>
            {note && <div className="text-xs text-[#8b99ab] mt-0.5">{note}</div>}
            <div className="text-[11px] font-mono text-[#5e6d80] mt-0.5">
              {id}
              {d?.size_mb != null ? ` · ${d.size_mb} MB` : ""}
              {d?.subscribers ? ` · ${Number(d.subscribers).toLocaleString()} subs` : ""}
            </div>
          </div>
        </div>
        <div className="flex items-center gap-1.5 shrink-0">{actions}</div>
      </div>
    );
  };

  return (
    <div className="space-y-4">
      {/* Active Mods Load Order */}
      <div className="bg-[#10151c] border border-[#212b38] rounded-lg overflow-hidden">
        <div className="px-3.5 py-2.5 border-b border-[#1c2531] flex items-center justify-between">
          <span className="text-xs font-mono uppercase tracking-wider text-[#6d7e93]">
            Active Load Order ({cfg.mods.length})
          </span>
          <span className="text-[11px] font-mono text-[#5e6d80]">Restart map to apply mod changes</span>
        </div>
        {cfg.mods.length === 0 ? (
          <div className="px-4 py-6 text-center text-xs text-[#6d7e93]">
            No active mods (100% vanilla). Add QoL picks below or search Steam Workshop.
          </div>
        ) : (
          <div className="divide-y divide-[#1a222d]">
            {cfg.mods.map((id, i) =>
              renderRow(
                id,
                CURATED_MODS.find((c) => c.id === id)?.note,
                <>
                  <button
                    type="button"
                    disabled={i === 0}
                    onClick={() => {
                      const next = [...cfg.mods];
                      [next[i], next[i - 1]] = [next[i - 1], next[i]];
                      saveMods(next, "Updated mod order");
                    }}
                    className="p-1.5 rounded border border-[#263242] text-[#8b99ab] hover:text-[#e6edf3] disabled:opacity-30"
                  >
                    <ArrowUp className="w-3.5 h-3.5" />
                  </button>
                  <button
                    type="button"
                    disabled={i === cfg.mods.length - 1}
                    onClick={() => {
                      const next = [...cfg.mods];
                      [next[i], next[i + 1]] = [next[i + 1], next[i]];
                      saveMods(next, "Updated mod order");
                    }}
                    className="p-1.5 rounded border border-[#263242] text-[#8b99ab] hover:text-[#e6edf3] disabled:opacity-30"
                  >
                    <ArrowDown className="w-3.5 h-3.5" />
                  </button>
                  <button
                    type="button"
                    onClick={() => saveMods(cfg.mods.filter((x) => x !== id), `Removed ${details[id]?.title || id}`)}
                    className="p-1.5 rounded border border-red-500/30 text-red-400 hover:bg-red-500/10"
                  >
                    <Trash2 className="w-3.5 h-3.5" />
                  </button>
                </>,
              ),
            )}
          </div>
        )}

        {/* Typed Custom Dino Levels Curve Selector */}
        {hasCustomLevels && owner && (
          <div className="px-3.5 py-2.5 bg-[#0c1016] border-t border-[#1c2531] flex flex-wrap items-center justify-between gap-2 text-xs">
            <span className="text-[#cdd7e3]">
              Custom Dino Levels spawn curve (<span className="font-mono text-cyan-300">[CustomLevelDistrib]</span>)
            </span>
            <div className="flex items-center gap-1.5">
              {(
                [
                  ["high", "High-Level Bias"],
                  ["rag", "Ragnarok Curve"],
                  ["off", "Mod Default"],
                ] as const
              ).map(([m, lbl]) => (
                <button
                  key={m}
                  type="button"
                  onClick={() => setCustomLevelsCurve(m)}
                  className={`px-2.5 py-1 rounded text-xs font-medium border ${
                    curCurve === m
                      ? "bg-cyan-400 text-[#090c10] border-cyan-400 font-semibold"
                      : "border-[#263242] text-[#8b99ab] hover:text-[#e6edf3]"
                  }`}
                >
                  {lbl}
                </button>
              ))}
            </div>
          </div>
        )}
      </div>

      {/* Steam Workshop Search / Direct ID */}
      <form onSubmit={runSearch} className="flex gap-2">
        <div className="relative flex-1">
          <Search className="w-3.5 h-3.5 text-[#5e6d80] absolute left-3 top-2.5" />
          <input
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            placeholder="Search Steam Workshop or paste a Workshop ID / URL…"
            className="w-full bg-[#10151c] border border-[#263242] rounded-md pl-9 pr-3 py-2 text-xs text-[#e6edf3] placeholder-[#5e6d80] focus:border-cyan-400 focus:outline-none"
          />
        </div>
        <button
          type="submit"
          disabled={searching}
          className="px-3.5 py-2 rounded-md bg-cyan-400 text-[#090c10] font-semibold text-xs hover:bg-cyan-300 disabled:opacity-50"
        >
          {searching ? "Searching…" : "Search / Add"}
        </button>
      </form>

      {results && (
        <div className="bg-[#10151c] border border-[#212b38] rounded-lg divide-y divide-[#1a222d] overflow-hidden">
          {results.length === 0 ? (
            <div className="px-4 py-5 text-center text-xs text-[#6d7e93]">No Workshop mods found</div>
          ) : (
            results.map((it) => {
              const active = cfg.mods.includes(it.id);
              return renderRow(
                it.id,
                undefined,
                active ? (
                  <span className="text-xs font-mono text-emerald-400">Active</span>
                ) : (
                  <button
                    type="button"
                    onClick={() => saveMods([...cfg.mods, it.id], `Added ${it.title || it.id}`)}
                    className="inline-flex items-center gap-1 px-2.5 py-1 rounded border border-[#263242] bg-[#141b24] text-xs text-cyan-300 hover:border-cyan-400/60"
                  >
                    <Plus className="w-3.5 h-3.5" />
                    Add
                  </button>
                ),
              );
            })
          )}
        </div>
      )}

      {/* Curated ASE QoL Picks */}
      <div className="bg-[#10151c] border border-[#212b38] rounded-lg overflow-hidden">
        <div className="px-3.5 py-2.5 border-b border-[#1c2531] text-xs font-mono uppercase tracking-wider text-[#6d7e93]">
          Curated ASE Essentials
        </div>
        <div className="divide-y divide-[#1a222d]">
          {CURATED_MODS.map((m) => {
            const active = cfg.mods.includes(m.id);
            return renderRow(
              m.id,
              m.note,
              active ? (
                <span className="text-xs font-mono text-emerald-400">Active</span>
              ) : (
                <button
                  type="button"
                  onClick={() => saveMods([...cfg.mods, m.id], `Added ${m.name}`)}
                  className="inline-flex items-center gap-1 px-2.5 py-1 rounded border border-[#263242] bg-[#141b24] text-xs text-[#cdd7e3] hover:border-cyan-400/60 hover:text-cyan-300"
                >
                  <Plus className="w-3.5 h-3.5" />
                  Add
                </button>
              ),
            );
          })}
        </div>
      </div>
    </div>
  );
}
