import { useEffect, useState, type ReactNode } from "react";
import { ArrowUp, ArrowDown, Plus, Trash2, Search, ExternalLink } from "lucide-react";
import type { SettingsResp, WorkshopItem } from "../lib/types";
import { api, extractWorkshopId, post, putSettings } from "../lib/api";
import { CURATED_MODS } from "../lib/arkData";
import { notify, track } from "../lib/notify";
import { Button, Card, CardHeader, Empty, Input, Segmented } from "../components/ui";

interface Props {
  cfg: SettingsResp;
  owner: boolean;
  onRefreshSettings: () => Promise<void>;
}

export function ModsView({ cfg, owner, onRefreshSettings }: Props) {
  const [details, setDetails] = useState<Record<string, WorkshopItem>>({});
  const [query, setQuery] = useState("");
  const [results, setResults] = useState<WorkshopItem[] | null>(null);
  const [searching, setSearching] = useState(false);

  useEffect(() => {
    const ids = [...new Set([...cfg.mods, ...CURATED_MODS.map((m) => m.id)])].filter((id) => !details[id]);
    if (!ids.length) return;
    post<{ items: WorkshopItem[] }>("/api/workshop", ids)
      .then((r) =>
        setDetails((prev) => {
          const next = { ...prev };
          for (const it of r.items) next[it.id] = it;
          return next;
        }),
      )
      .catch(() => {});
  }, [cfg.mods.join(",")]);

  const saveMods = (mods: string[], msg: string) =>
    track(
      "Saving mod list…",
      async () => {
        await putSettings({ mods });
        await onRefreshSettings();
      },
      { title: msg, description: "Restart a map to load the change." },
    );

  const hasCustomLevels = cfg.mods.includes("2182894352");
  const gusExtra = cfg.extra_ini?.["GameUserSettings.ini"] || "";
  const curCurve: "high" | "rag" | "off" = /WantsHighLevels\s*=\s*True/i.test(gusExtra)
    ? "high"
    : /WantsRagLevels\s*=\s*True/i.test(gusExtra)
      ? "rag"
      : "off";

  const setCustomLevelsCurve = (mode: "high" | "rag" | "off") => {
    if (!owner) return notify.err("Only the owner can change this");
    const stripped = gusExtra.replace(/\[CustomLevelDistrib\][\s\S]*?(?=\n\[|$)/gi, "").trim();
    const block = mode === "high" ? "[CustomLevelDistrib]\nWantsHighLevels=True" : mode === "rag" ? "[CustomLevelDistrib]\nWantsRagLevels=True" : "";
    const nextGus = [stripped, block].filter(Boolean).join("\n\n") + (block || stripped ? "\n" : "");
    return track(
      "Saving spawn curve…",
      async () => {
        await putSettings({ extra_ini: { ...(cfg.extra_ini || {}), "GameUserSettings.ini": nextGus } });
        await onRefreshSettings();
      },
      `Spawn curve: ${mode === "high" ? "high levels" : mode === "rag" ? "Ragnarok" : "mod default"}`,
    );
  };

  const runSearch = async (e: React.FormEvent) => {
    e.preventDefault();
    const raw = query.trim();
    if (!raw) return;
    const directId = extractWorkshopId(raw);
    if (directId && /^\d+$/.test(raw.replace(/https?:\/\/\S+id=/, ""))) {
      if (!cfg.mods.includes(directId)) await saveMods([...cfg.mods, directId], `Added mod ${directId}`);
      setQuery("");
      return;
    }
    setSearching(true);
    try {
      const r = await api<{ items: WorkshopItem[] }>(`/api/workshop/search?q=${encodeURIComponent(raw)}`);
      setResults(r.items);
    } catch (err) {
      notify.err(err);
    } finally {
      setSearching(false);
    }
  };

  const renderRow = (id: string, note: string | undefined, actions: ReactNode) => {
    const d = details[id];
    return (
      <div key={id} className="flex items-center justify-between gap-3 px-4 py-2.5">
        <div className="flex min-w-0 items-center gap-3">
          {d?.preview ? (
            <img
              src={`${d.preview}?imw=96&imh=96&ima=fit&impolicy=Letterbox`}
              alt=""
              className="h-10 w-10 shrink-0 rounded border border-line bg-surface-2 object-cover"
            />
          ) : (
            <div className="h-10 w-10 shrink-0 rounded border border-line bg-surface-2" />
          )}
          <div className="min-w-0">
            <a
              href={`https://steamcommunity.com/sharedfiles/filedetails/?id=${id}`}
              target="_blank"
              rel="noopener noreferrer"
              className="group inline-flex max-w-full items-center gap-1.5 text-sm text-fg hover:underline"
            >
              <span className="truncate">{d?.title || id}</span>
              <ExternalLink className="h-3 w-3 shrink-0 text-subtle group-hover:text-fg" />
            </a>
            {note && <div className="mt-0.5 text-xs text-muted">{note}</div>}
            <div className="mt-0.5 text-xs text-subtle">
              {id}
              {d?.size_mb != null ? ` · ${d.size_mb} MB` : ""}
              {d?.subscribers ? ` · ${Number(d.subscribers).toLocaleString()} subscribers` : ""}
            </div>
          </div>
        </div>
        <div className="flex shrink-0 items-center gap-1">{actions}</div>
      </div>
    );
  };

  const addButton = (id: string, name: string) =>
    cfg.mods.includes(id) ? (
      <span className="text-xs text-muted">Added</span>
    ) : (
      <Button size="sm" onClick={() => void saveMods([...cfg.mods, id], `Added ${name}`)}>
        <Plus className="h-3.5 w-3.5" />
        Add
      </Button>
    );

  const move = (i: number, by: -1 | 1) => {
    const next = [...cfg.mods];
    [next[i], next[i + by]] = [next[i + by], next[i]];
    void saveMods(next, "Mod order saved");
  };

  return (
    <div className="space-y-4">
      <Card className="overflow-hidden">
        <CardHeader title="Load order" description={`${cfg.mods.length} mod${cfg.mods.length === 1 ? "" : "s"}. Maps load changes when they restart.`} />
        {cfg.mods.length === 0 ? (
          <Empty>No mods yet. Add one from the list below or search the Workshop.</Empty>
        ) : (
          <div className="divide-y divide-line">
            {cfg.mods.map((id, i) =>
              renderRow(
                id,
                CURATED_MODS.find((c) => c.id === id)?.note,
                <>
                  <Button variant="ghost" size="icon" aria-label="Move up" disabled={i === 0} onClick={() => move(i, -1)}>
                    <ArrowUp className="h-3.5 w-3.5" />
                  </Button>
                  <Button variant="ghost" size="icon" aria-label="Move down" disabled={i === cfg.mods.length - 1} onClick={() => move(i, 1)}>
                    <ArrowDown className="h-3.5 w-3.5" />
                  </Button>
                  <Button
                    variant="ghost"
                    size="icon"
                    aria-label="Remove"
                    className="hover:text-red-400"
                    onClick={() => void saveMods(cfg.mods.filter((x) => x !== id), `Removed ${details[id]?.title || id}`)}
                  >
                    <Trash2 className="h-3.5 w-3.5" />
                  </Button>
                </>,
              ),
            )}
          </div>
        )}

        {hasCustomLevels && owner && (
          <div className="flex flex-wrap items-center justify-between gap-2 border-t border-line px-4 py-3">
            <div>
              <div className="text-sm text-fg">Custom Dino Levels spawn curve</div>
              <div className="text-xs text-subtle">How often high-level wild dinos spawn</div>
            </div>
            <Segmented
              value={curCurve}
              onChange={(m) => void setCustomLevelsCurve(m)}
              options={[
                ["high", "High levels"],
                ["rag", "Ragnarok"],
                ["off", "Mod default"],
              ]}
            />
          </div>
        )}
      </Card>

      <form onSubmit={runSearch} className="flex gap-2">
        <div className="relative flex-1">
          <Search className="absolute left-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-subtle" />
          <Input value={query} onChange={(e) => setQuery(e.target.value)} placeholder="Search the Steam Workshop, or paste a mod ID or link" className="pl-8" />
        </div>
        <Button type="submit" variant="primary" disabled={searching}>
          {searching ? "Searching…" : "Search"}
        </Button>
      </form>

      {results && (
        <Card className="overflow-hidden">
          <CardHeader
            title="Workshop results"
            actions={
              <Button variant="ghost" size="sm" onClick={() => setResults(null)}>
                Clear
              </Button>
            }
          />
          {results.length === 0 ? (
            <Empty>No Workshop mods found.</Empty>
          ) : (
            <div className="divide-y divide-line">{results.map((it) => renderRow(it.id, undefined, addButton(it.id, it.title || it.id)))}</div>
          )}
        </Card>
      )}

      <Card className="overflow-hidden">
        <CardHeader title="Recommended mods" description="Well-known quality-of-life mods for small ASE servers." />
        <div className="divide-y divide-line">{CURATED_MODS.map((m) => renderRow(m.id, m.note, addButton(m.id, m.name)))}</div>
      </Card>
    </div>
  );
}
