// The Mods page: add a mod by search or Workshop link; every mod runs on every map (one list, no per-map choice); see per map whether it is loaded.
import { useCallback, useEffect, useState, type ReactNode } from "react";
import { ArrowUp, ArrowDown, Loader2, Plus, Trash2, Search, ExternalLink, RotateCw } from "lucide-react";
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
  disabling: "removing from the map",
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

type Cell = "on" | "loading" | "waiting" | "stopped";

export function ModsView({ cfg, status, owner, onRefreshSettings }: Props) {
  const [details, setDetails] = useState<Record<string, WorkshopItem>>({});
  const [server, setServer] = useState<ModsStatus | null>(null);
  const [query, setQuery] = useState("");
  const [results, setResults] = useState<WorkshopItem[] | null>(null);
  const [searching, setSearching] = useState(false);
  // Each change is built from the saved settings, so the next tap waits until this save is back.
  const [saving, setSaving] = useState(false);

  const maps = status.maps;
  const installed = cfg.mods;
  const titleOf = (m: string) => maps.find((x) => x.map === m)?.title || m;
  const shortTitle = (m: string) => titleOf(m).replace(" Part ", " ");
  const nameOf = (id: string) => details[id]?.title || CURATED_MODS.find((c) => c.id === id)?.name || id;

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

  const save = (mods: string[], msg: string) => {
    setSaving(true);
    return track(
      "Saving mods…",
      async () => {
        await putSettings({ mods });
        await onRefreshSettings();
        await refreshServer();
      },
      msg,
    ).finally(() => setSaving(false));
  };

  const add = (id: string) => (installed.includes(id) ? undefined : save([...cfg.mods, id], `Added ${nameOf(id)} to every map`));
  const remove = (id: string) => save(cfg.mods.filter((x) => x !== id), `Removed ${nameOf(id)} from every map`);
  const move = (i: number, by: -1 | 1) => {
    const next = [...cfg.mods];
    [next[i], next[i + by]] = [next[i + by], next[i]];
    void save(next, "Load order saved");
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
    const s = server?.maps.find((m) => m.map === map);
    if (!s || !s.running) return "stopped";
    if (s.loaded.includes(id)) return "on";
    if (s.live && s.live.phase in LIVE_PHASE && s.live.wanted.includes(id)) return "loading";
    return "waiting";
  };

  // One line per mod: how many maps run it and what the rest wait on.
  const statusLine = (id: string): ReactNode => {
    const wanted = maps.map((m) => m.map);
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

  const setHideVanillaReusables = (hide: boolean) =>
    track(
      "Saving engram rule…",
      async () => {
        await putSettings({ hide_vanilla_reusable_engrams: hide });
        await onRefreshSettings();
      },
      hide ? "Hiding vanilla non-reusable engrams in Game.ini" : "Keeping vanilla non-reusable engrams visible",
    );

  const optionsFor = (id: string) => {
    const base = (CURATED_MODS.find((c) => c.id === id)?.options || []).map((o) => (
      <div key={o.section} className="mt-2 flex flex-wrap items-center justify-between gap-2">
        <div>
          <div className="text-xs text-fg">{o.title}</div>
          <div className="text-xs text-subtle">{o.help}</div>
        </div>
        <Segmented value={optionValue(o)} onChange={(v) => void setOption(o, v)} options={o.choices.map(([v, label]) => [v, label] as [string, string])} />
      </div>
    ));
    if (id === "1967741708") {
      const hidden = cfg.hide_vanilla_reusable_engrams !== false;
      base.push(
        <div key="hide-vanilla-reusables" className="mt-2 flex flex-wrap items-center justify-between gap-2">
          <div>
            <div className="text-xs text-fg">Vanilla non-reusable engrams</div>
            <div className="text-xs text-subtle">Hide duplicate vanilla Bola, Parachute, Grappling Hook, Torch, Scuba, Hazard Suit, etc.</div>
          </div>
          <Segmented
            value={hidden ? "hide" : "keep"}
            onChange={(v) => void setHideVanillaReusables(v === "hide")}
            options={[
              ["hide", "Hide vanilla"],
              ["keep", "Keep both"],
            ]}
          />
        </div>,
      );
    }
    return base;
  };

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
              ? `${installed.length} mod${installed.length === 1 ? "" : "s"}${totalMb ? `, ${totalMb.toLocaleString()} MB` : ""}. Every mod runs on every map. Higher in the list wins when two mods change the same thing.`
              : undefined
          }
        />
        {installed.length === 0 ? (
          <Empty>No mods yet. Search above or add a popular one below.</Empty>
        ) : (
          <div className="divide-y divide-line">
            {installed.map((id, i) => {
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
                          {cfg.mods.length > 1 && (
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
