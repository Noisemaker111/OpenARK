// The Mods page: add a mod by search or Workshop link, pick its maps with one tap each, see per map whether it is loaded.
import { useCallback, useEffect, useState, type ReactNode } from "react";
import { ArrowUp, ArrowDown, Check, Clock, Loader2, Plus, Trash2, Search, ExternalLink, RotateCw, X } from "lucide-react";
import type { ModsStatus, SettingsResp, StatusResp, WorkshopItem } from "../lib/types";
import { api, extractWorkshopId, post, putSettings } from "../lib/api";
import { CURATED_MODS, type ModOption } from "../lib/arkData";
import { notify, track } from "../lib/notify";
import { Button, Card, CardHeader, Empty, Input, Segmented } from "../components/ui";

interface Props {
  cfg: SettingsResp;
  status: StatusResp;
  owner: boolean;
  onRefreshSettings: () => Promise<void>;
}

const day = (secs: number | null | undefined) =>
  secs ? new Date(secs * 1000).toLocaleDateString("en-US", { month: "short", day: "numeric", timeZone: "America/Detroit" }) : "";

const list = (names: string[]) =>
  names.length <= 2 ? names.join(" and ") : `${names.slice(0, -1).join(", ")} and ${names[names.length - 1]}`;

const short = (n: number) => (n >= 1e6 ? `${(n / 1e6).toFixed(1)}M` : n >= 1e3 ? `${Math.round(n / 1e3)}k` : String(n));

const LIVE_PHASE: Record<string, string> = {
  "server downloading": "downloading to the server",
  "players downloading": "players downloading",
  mounting: "loading into the map",
};

// What the server says a map needs, in the owner's words.
const restartWhy = (why: string) =>
  why === "its mod list changed"
    ? "Started before live mod loading, so one restart is needed; after it, new mods load without one."
    : why.startsWith("mod ") && why.endsWith(" would be removed")
      ? "A mod was taken off, and only a restart unloads it."
      : why === "loaded mods would change order"
        ? "The load order changed, which takes a restart."
        : why === "live mod install failed"
          ? "The live install failed; a restart loads the mod."
          : `${why.charAt(0).toUpperCase()}${why.slice(1)}.`;

type Cell = "on" | "loading" | "waiting" | "stopped" | "off";

export function ModsView({ cfg, status, owner, onRefreshSettings }: Props) {
  const [details, setDetails] = useState<Record<string, WorkshopItem>>({});
  const [server, setServer] = useState<ModsStatus | null>(null);
  const [query, setQuery] = useState("");
  const [results, setResults] = useState<WorkshopItem[] | null>(null);
  const [searching, setSearching] = useState(false);
  // Each change is built from the saved settings, so the next tap waits until this save is back.
  const [saving, setSaving] = useState(false);

  const maps = status.maps;
  const mapMods = cfg.map_mods || {};
  const mapOnly = Object.values(mapMods).flat().filter((id, i, a) => !cfg.mods.includes(id) && a.indexOf(id) === i);
  const installed = [...cfg.mods, ...mapOnly];
  const titleOf = (m: string) => maps.find((x) => x.map === m)?.title || m;
  const shortTitle = (m: string) => titleOf(m).replace(" Part ", " ");
  const nameOf = (id: string) => details[id]?.title || CURATED_MODS.find((c) => c.id === id)?.name || id;
  const mapsOf = (id: string) => (cfg.mods.includes(id) ? maps.map((m) => m.map) : maps.map((m) => m.map).filter((m) => mapMods[m]?.includes(id)));

  const refreshServer = useCallback(() => api<ModsStatus>("/api/mods/status").then(setServer).catch(() => {}), []);
  useEffect(() => {
    void refreshServer();
  }, [refreshServer, installed.join(","), maps.map((m) => m.state).join(",")]);

  const liveInstalling = (server?.maps || []).filter((m) => m.live && m.live.phase in LIVE_PHASE);
  useEffect(() => {
    if (!liveInstalling.length) return;
    const t = setInterval(() => void refreshServer(), 1500);
    return () => clearInterval(t);
  }, [liveInstalling.length, refreshServer]);

  useEffect(() => {
    const ids = [...new Set([...installed, ...CURATED_MODS.map((m) => m.id)])].filter((id) => !details[id]);
    if (!ids.length) return;
    post<{ items: WorkshopItem[] }>("/api/workshop", ids)
      .then((r) => setDetails((prev) => Object.fromEntries([...Object.entries(prev), ...r.items.map((it) => [it.id, it])])))
      .catch(() => {});
  }, [installed.join(",")]);

  // A mod on every map lives only in `mods`; `map_mods` holds the rest, never a copy of an every-map mod.
  // The server merges `map_mods` per map and drops a map only when sent [], so every map is sent.
  const save = (mods: string[], map_mods: Record<string, string[]>, msg: string) => {
    const clean = Object.fromEntries(
      [...new Set([...Object.keys(mapMods), ...Object.keys(map_mods)])].map((m) => {
        const ids = map_mods[m] || [];
        return [m, ids.filter((id, i) => !mods.includes(id) && ids.indexOf(id) === i)];
      }),
    );
    setSaving(true);
    return track(
      "Saving mods…",
      async () => {
        await putSettings({ mods, map_mods: clean });
        await onRefreshSettings();
        await refreshServer();
      },
      msg,
    ).finally(() => setSaving(false));
  };

  const without = (id: string) => Object.fromEntries(Object.entries(mapMods).map(([m, ids]) => [m, ids.filter((x) => x !== id)]));

  const add = (id: string) => (installed.includes(id) ? undefined : save([...cfg.mods, id], mapMods, `Added ${nameOf(id)} to every map`));
  const remove = (id: string) => save(cfg.mods.filter((x) => x !== id), without(id), `Removed ${nameOf(id)}`);
  const move = (i: number, by: -1 | 1) => {
    const next = [...cfg.mods];
    [next[i], next[i + by]] = [next[i + by], next[i]];
    void save(next, mapMods, "Load order saved");
  };
  const toggleMap = (id: string, map: string) => {
    const cur = mapsOf(id);
    const next = cur.includes(map) ? cur.filter((m) => m !== map) : [...cur, map];
    if (!next.length) return remove(id);
    if (next.length === maps.length) return save(cfg.mods.includes(id) ? cfg.mods : [...cfg.mods, id], without(id), `${nameOf(id)} is on every map`);
    const mm = without(id);
    for (const m of next) mm[m] = [...(mm[m] || []), id];
    const verb = cur.includes(map) ? `Took ${nameOf(id)} off ${titleOf(map)}` : `Added ${nameOf(id)} to ${titleOf(map)}`;
    return save(
      cfg.mods.filter((x) => x !== id),
      mm,
      verb,
    );
  };

  const restartNeeded = (server?.maps || []).filter((m) => m.restart);
  const restartAll = () =>
    track(
      `Restarting ${list(restartNeeded.map((m) => m.title))}…`,
      async () => {
        for (const m of restartNeeded) await post(`/api/map/${m.map}/restart`);
      },
      { title: "Restarting", description: "Each map is back in one to three minutes, with its mods." },
    );

  const optionValue = (o: ModOption) => {
    const text = cfg.extra_ini?.[o.file] || "";
    const sec = text.match(new RegExp(`\\[${o.section}\\]([\\s\\S]*?)(?=\\n\\[|$)`, "i"))?.[1] || "";
    return o.choices.find(([, , lines]) => lines && lines.split("\n").every((l) => sec.toLowerCase().includes(l.toLowerCase())))?.[0] ?? o.choices.find(([, , l]) => !l)?.[0] ?? o.choices[0][0];
  };
  const setOption = (o: ModOption, value: string) => {
    if (!owner) return notify.err("Only the owner can change this");
    const lines = o.choices.find(([v]) => v === value)?.[2] || "";
    const stripped = (cfg.extra_ini?.[o.file] || "").replace(new RegExp(`\\[${o.section}\\][\\s\\S]*?(?=\\n\\[|$)`, "gi"), "").trim();
    const block = lines ? `[${o.section}]\n${lines}` : "";
    const next = [stripped, block].filter(Boolean).join("\n\n");
    return track(
      `Saving ${o.title.toLowerCase()}…`,
      async () => {
        await putSettings({ extra_ini: { ...(cfg.extra_ini || {}), [o.file]: next ? `${next}\n` : "" } });
        await onRefreshSettings();
      },
      `${o.title}: ${o.choices.find(([v]) => v === value)?.[1]}`,
    );
  };

  const cell = (id: string, map: string): Cell => {
    if (!mapsOf(id).includes(map)) return "off";
    const s = server?.maps.find((m) => m.map === map);
    if (!s || !s.running) return "stopped";
    if (s.loaded.includes(id)) return "on";
    if (s.live && s.live.phase in LIVE_PHASE && s.live.wanted.includes(id)) return "loading";
    return "waiting";
  };

  // One line per mod: the map buttons under it say which maps, this says how many and what they wait on.
  const statusLine = (id: string): ReactNode => {
    const wanted = mapsOf(id);
    const cells = wanted.map((m) => [m, cell(id, m)] as const);
    const of = (k: Cell) => cells.filter(([, c]) => c === k).map(([m]) => m);
    const n = (k: string[]) => (k.length === 1 ? shortTitle(k[0]) : `${k.length} maps`);
    const on = of("on"), loading = of("loading"), waiting = of("waiting");
    const s = server?.mods.find((m) => m.id === id);
    const parts: ReactNode[] = [];
    if (!server) return <span className="text-subtle">Checking the maps…</span>;
    if (loading.length) parts.push(<span key="l" className="text-amber-300">Loading live on {n(loading)}, no restart needed</span>);
    if (waiting.length) parts.push(<span key="w" className="text-amber-300">Waiting for a restart on {n(waiting)}</span>);
    if (!loading.length && !waiting.length)
      parts.push(
        on.length ? (
          <span key="o" className="text-emerald-400">{on.length === maps.length ? "Running on every map" : `Running on ${n(on)}`}</span>
        ) : (
          <span key="o" className="text-muted">Loads when {wanted.length === 1 ? "its map starts" : "its maps start"}</span>
        ),
      );
    if (s && !s.server_copy && !loading.length) parts.push(<span key="d" className="text-muted">not downloaded yet</span>);
    else if (s?.updated && s.server_copy && s.updated > s.server_copy) parts.push(<span key="u" className="text-muted">Steam update from {day(s.updated)} loads at the next restart</span>);
    return parts.flatMap((p, i) => (i ? [<span key={`s${i}`} className="text-subtle"> · </span>, p] : [p]));
  };

  const CELL: Record<Cell, { icon: ReactNode; cls: string; word: string }> = {
    on: { icon: <Check className="h-3.5 w-3.5 text-emerald-400" />, cls: "text-fg-2", word: "running" },
    loading: { icon: <Loader2 className="h-3.5 w-3.5 animate-spin" />, cls: "text-amber-300", word: "loading live" },
    waiting: { icon: <Clock className="h-3.5 w-3.5" />, cls: "text-amber-300", word: "waiting for a restart" },
    stopped: { icon: <Check className="h-3.5 w-3.5" />, cls: "text-fg-2", word: "on, map stopped" },
    off: { icon: <X className="h-3.5 w-3.5" />, cls: "text-subtle", word: "off" },
  };

  const mapToggles = (id: string) => (
    <div className="mt-1.5 flex flex-wrap gap-x-1 gap-y-0.5">
      {maps.map((m) => {
        const c = cell(id, m.map);
        const v = CELL[c];
        return (
          <button
            key={m.map}
            type="button"
            aria-pressed={c !== "off"}
            title={`${m.title}: ${v.word}. Tap to ${c === "off" ? "add it here" : "take it off"}.`}
            disabled={saving}
            onClick={() => void toggleMap(id, m.map)}
            className={`-ml-1 inline-flex h-7 items-center gap-1 rounded px-1.5 text-xs transition-colors hover:bg-hover disabled:opacity-50 ${v.cls}`}
          >
            {v.icon}
            {shortTitle(m.map)}
          </button>
        );
      })}
    </div>
  );

  const runSearch = async (e: React.FormEvent) => {
    e.preventDefault();
    const raw = query.trim();
    if (!raw) return;
    const directId = extractWorkshopId(raw);
    if (directId && /^\d+$/.test(raw.replace(/https?:\/\/\S+id=/, ""))) {
      await add(directId);
      setQuery("");
      return;
    }
    setSearching(true);
    try {
      const items = (await api<{ items: WorkshopItem[] }>(`/api/workshop/search?q=${encodeURIComponent(raw)}`)).items;
      setDetails((prev) => ({ ...Object.fromEntries(items.map((it) => [it.id, it])), ...prev }));
      setResults(items);
    } catch (err) {
      notify.err(err);
    } finally {
      setSearching(false);
    }
  };

  const thumb = (id: string) =>
    details[id]?.preview ? (
      <img src={`${details[id].preview}?imw=96&imh=96&ima=fit&impolicy=Letterbox`} alt="" className="h-10 w-10 shrink-0 rounded border border-line bg-surface-2 object-cover" />
    ) : (
      <div className="h-10 w-10 shrink-0 rounded border border-line bg-surface-2" />
    );

  const nameLink = (id: string) => (
    <a
      href={`https://steamcommunity.com/sharedfiles/filedetails/?id=${id}`}
      target="_blank"
      rel="noopener noreferrer"
      className="group inline-flex max-w-full items-center gap-1.5 text-sm text-fg hover:underline"
    >
      <span className="truncate">{nameOf(id)}</span>
      <ExternalLink className="h-3 w-3 shrink-0 text-subtle group-hover:text-fg" />
    </a>
  );

  // Search results and popular mods: picture, name, one line, Add on the right at every width.
  const pickRow = (id: string, note?: string) => {
    const d = details[id];
    const facts = [d?.subscribers ? `${short(Number(d.subscribers))} subscribers` : "", d?.size_mb != null ? `${d.size_mb} MB` : ""].filter(Boolean).join(" · ");
    return (
      <div key={id} className="flex items-center gap-3 px-4 py-2.5">
        {thumb(id)}
        <div className="min-w-0 flex-1">
          {nameLink(id)}
          {note && <div className="text-xs text-muted">{note}</div>}
          {facts && <div className="text-xs text-subtle">{facts}</div>}
        </div>
        {installed.includes(id) ? (
          <span className="text-xs text-muted">Added</span>
        ) : (
          <Button size="sm" disabled={saving} onClick={() => void add(id)} aria-label={`Add ${nameOf(id)}`}>
            <Plus className="h-3.5 w-3.5" />
            Add
          </Button>
        )}
      </div>
    );
  };

  const optionsFor = (id: string) =>
    (CURATED_MODS.find((c) => c.id === id)?.options || []).map((o) => (
      <div key={o.section} className="mt-2 flex flex-wrap items-center justify-between gap-2">
        <div>
          <div className="text-xs text-fg">{o.title}</div>
          <div className="text-xs text-subtle">{o.help}</div>
        </div>
        <Segmented value={optionValue(o)} onChange={(v) => void setOption(o, v)} options={o.choices.map(([v, label]) => [v, label] as [string, string])} />
      </div>
    ));

  const totalMb = installed.reduce((n, id) => n + (details[id]?.size_mb || 0), 0);
  const playersOn = status.maps.filter((m) => restartNeeded.some((r) => r.map === m.map)).reduce((a, m) => a + m.players.length, 0);

  return (
    <div className="space-y-4">
      <form onSubmit={runSearch} className="flex gap-2">
        <div className="relative flex-1">
          <Search className="absolute left-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-subtle" />
          <Input value={query} onChange={(e) => setQuery(e.target.value)} placeholder="Add a mod: search, or paste a Workshop link" aria-label="Search the Workshop or paste a mod link" className="pl-8" />
        </div>
        <Button type="submit" variant="primary" disabled={searching} aria-label="Search the Workshop">
          {searching ? "Searching…" : extractWorkshopId(query) && /^\d+$/.test(query.trim().replace(/https?:\/\/\S+id=/, "")) ? "Add" : "Search"}
        </Button>
      </form>

      {results && (
        <Card className="overflow-hidden">
          <CardHeader
            title={`Workshop results for “${query.trim() || "…"}”`}
            actions={
              <Button variant="ghost" size="sm" onClick={() => setResults(null)}>
                Close
              </Button>
            }
          />
          {results.length === 0 ? <Empty>No Workshop mods found.</Empty> : <div className="divide-y divide-line">{results.map((it) => pickRow(it.id))}</div>}
        </Card>
      )}

      {liveInstalling.length > 0 && (
        <Card className="px-4 py-3 text-sm text-fg">
          <div className="flex items-center gap-2">
            <Loader2 className="h-3.5 w-3.5 animate-spin text-amber-300" />
            Loading mods live, no restart needed
          </div>
          <div className="mt-1 space-y-0.5 text-xs text-muted">
            {liveInstalling.map((m) => (
              <div key={m.map}>
                {m.title}: {LIVE_PHASE[m.live!.phase]}
                {m.live?.players?.length ? ` (${m.live.players.map((p) => `${p.name}: ${p.status}`).join(", ")})` : ""}
              </div>
            ))}
          </div>
        </Card>
      )}

      {restartNeeded.length > 0 && (
        <Card className="flex flex-wrap items-center justify-between gap-3 px-4 py-3">
          <div className="min-w-0 text-sm text-fg">
            {list(restartNeeded.map((m) => m.title.replace(" Part ", " ")))} {restartNeeded.length === 1 ? "is" : "are"} missing mods
            <div className="mt-0.5 text-xs text-muted">
              {[...new Set(restartNeeded.map((m) => restartWhy(m.restart || "")))].join(" ")}
              {playersOn ? ` ${playersOn} player${playersOn === 1 ? " is" : "s are"} on; they get a 5-second warning.` : " Nobody is on them now."}
            </div>
          </div>
          <Button variant="primary" onClick={() => void restartAll()}>
            <RotateCw className="h-3.5 w-3.5" />
            Restart {restartNeeded.length === 1 ? restartNeeded[0].title : `${restartNeeded.length} maps`}
          </Button>
        </Card>
      )}

      <Card className="overflow-hidden">
        <CardHeader
          title="Your mods"
          description={
            installed.length
              ? `${installed.length} mod${installed.length === 1 ? "" : "s"}${totalMb ? `, ${totalMb.toLocaleString()} MB` : ""}. Tap a map to add or take a mod off it. Higher in the list wins when two mods change the same thing.`
              : undefined
          }
        />
        {installed.length === 0 ? (
          <Empty>No mods yet. Search above or add a popular one below.</Empty>
        ) : (
          <div className="divide-y divide-line">
            {installed.map((id) => {
              const i = cfg.mods.indexOf(id);
              return (
                <div key={id} className="px-4 py-3">
                  <div className="flex items-start gap-3">
                    {thumb(id)}
                    <div className="min-w-0 flex-1">
                      <div className="flex items-start justify-between gap-2">
                        <div className="min-w-0">
                          {nameLink(id)}
                          <div className="text-xs">{statusLine(id)}</div>
                        </div>
                        <div className="-mr-1.5 flex shrink-0 items-center">
                          {i >= 0 && cfg.mods.length > 1 && (
                            <>
                              <Button variant="ghost" size="icon" aria-label={`Load ${nameOf(id)} earlier`} disabled={saving || i === 0} onClick={() => move(i, -1)}>
                                <ArrowUp className="h-3.5 w-3.5" />
                              </Button>
                              <Button variant="ghost" size="icon" aria-label={`Load ${nameOf(id)} later`} disabled={saving || i === cfg.mods.length - 1} onClick={() => move(i, 1)}>
                                <ArrowDown className="h-3.5 w-3.5" />
                              </Button>
                            </>
                          )}
                          <Button variant="ghost" size="icon" aria-label={`Remove ${nameOf(id)}`} className="hover:text-red-400" disabled={saving} onClick={() => void remove(id)}>
                            <Trash2 className="h-3.5 w-3.5" />
                          </Button>
                        </div>
                      </div>
                      {mapToggles(id)}
                      {optionsFor(id)}
                    </div>
                  </div>
                </div>
              );
            })}
          </div>
        )}
      </Card>

      <Card className="overflow-hidden">
        <CardHeader title="Popular for small servers" />
        <div className="divide-y divide-line">{CURATED_MODS.filter((m) => !installed.includes(m.id)).map((m) => pickRow(m.id, m.note))}</div>
      </Card>

      {installed.length > 0 && (
        <p className="px-1 text-xs text-muted">
          Players need the same mods. Join with the speedup pack, or from ARK's own server list, and they download by themselves. Joining through Steam
          or the <code className="text-fg">open</code> command doesn't, so subscribe first:{" "}
          {installed.map((id, i) => (
            <span key={id}>
              {i ? ", " : ""}
              <a href={`https://steamcommunity.com/sharedfiles/filedetails/?id=${id}`} target="_blank" rel="noopener noreferrer" className="text-fg hover:underline">
                {nameOf(id)}
              </a>
            </span>
          ))}
          .
        </p>
      )}
    </div>
  );
}
