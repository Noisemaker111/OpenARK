import { useCallback, useEffect, useState, type ReactNode } from "react";
import { ArrowUp, ArrowDown, ChevronDown, Plus, Trash2, Search, ExternalLink, RotateCw } from "lucide-react";
import type { ModsStatus, SettingsResp, StatusResp, WorkshopItem } from "../lib/types";
import { api, extractWorkshopId, post, putSettings } from "../lib/api";
import { CURATED_MODS, type ModOption } from "../lib/arkData";
import { notify, track } from "../lib/notify";
import { Button, Card, CardHeader, Empty, Input, Segmented, Switch } from "../components/ui";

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

export function ModsView({ cfg, status, owner, onRefreshSettings }: Props) {
  const [details, setDetails] = useState<Record<string, WorkshopItem>>({});
  const [server, setServer] = useState<ModsStatus | null>(null);
  const [query, setQuery] = useState("");
  const [results, setResults] = useState<WorkshopItem[] | null>(null);
  const [searching, setSearching] = useState(false);
  const [openScope, setOpenScope] = useState<string | null>(null);

  const mapOnly = Object.entries(cfg.map_mods || {}).flatMap(([, ids]) => ids).filter((id, i, a) => !cfg.mods.includes(id) && a.indexOf(id) === i);
  const installed = [...cfg.mods, ...mapOnly];
  const titleOf = (m: string) => status.maps.find((x) => x.map === m)?.title || m;
  const nameOf = (id: string) => details[id]?.title || CURATED_MODS.find((c) => c.id === id)?.name || id;

  const refreshServer = useCallback(() => api<ModsStatus>("/api/mods/status").then(setServer).catch(() => {}), []);
  useEffect(() => {
    void refreshServer();
  }, [refreshServer, installed.join(","), status.maps.map((m) => m.state).join(",")]);

  const liveInstalling = (server?.maps || []).filter((m) =>
    m.live && ["server downloading", "players downloading", "mounting"].includes(m.live.phase),
  );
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

  const save = (mods: string[], map_mods: Record<string, string[]>, msg: string) =>
    track(
      "Saving mods…",
      async () => {
        await putSettings({ mods, map_mods });
        await onRefreshSettings();
        await refreshServer();
      },
      msg,
    );

  const withoutEverywhere = (id: string) =>
    Object.fromEntries(Object.entries(cfg.map_mods || {}).map(([m, ids]) => [m, ids.filter((x) => x !== id)]).filter(([, ids]) => ids.length));

  const add = (id: string) => (installed.includes(id) ? undefined : save([...cfg.mods, id], cfg.map_mods || {}, `Added ${nameOf(id)} to every map`));
  const remove = (id: string) => save(cfg.mods.filter((x) => x !== id), withoutEverywhere(id), `Removed ${nameOf(id)}`);
  const move = (i: number, by: -1 | 1) => {
    const next = [...cfg.mods];
    [next[i], next[i + by]] = [next[i + by], next[i]];
    void save(next, cfg.map_mods || {}, "Load order saved");
  };
  const setScope = (id: string, everywhere: boolean, maps: string[]) => {
    if (everywhere) return save(cfg.mods.includes(id) ? cfg.mods : [...cfg.mods, id], withoutEverywhere(id), `${nameOf(id)} is on every map`);
    if (!maps.length) return notify.err("Pick at least one map, or remove the mod");
    const mm = withoutEverywhere(id);
    for (const m of maps) mm[m] = [...(mm[m] || []), id];
    return save(cfg.mods.filter((x) => x !== id), mm, `${nameOf(id)} is on ${list(maps.map(titleOf))}`);
  };

  const restartNeeded = (server?.maps || []).filter((m) => m.restart);
  const restartAll = () =>
    track(
      `Restarting ${list(restartNeeded.map((m) => m.title))}…`,
      async () => {
        for (const m of restartNeeded) await post(`/api/map/${m.map}/restart`);
      },
      { title: "Restarting", description: "Each map is back in one to three minutes, with its new mods." },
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

  const serverLine = (id: string) => {
    const s = server?.mods.find((m) => m.id === id);
    const loadedOn = (server?.maps || []).filter((m) => m.loaded.includes(id)).map((m) => m.title);
    const running = loadedOn.length ? `Running on ${list(loadedOn)}. ` : "";
    if (!s) return "";
    if (!s.server_copy) return `${running}Not on the server yet: it downloads when a map starts, which makes that start slower.`;
    if (s.updated && s.updated > s.server_copy) return `${running}Steam has a newer version (${day(s.updated)}); the server gets it at the next start.`;
    return `${running}Server has the latest version (${day(s.updated || s.server_copy)}).`;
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

  const row = (id: string, lines: ReactNode, actions: ReactNode, below?: ReactNode) => (
    <div key={id} className="px-4 py-2.5">
      <div className="flex flex-col gap-2 sm:flex-row sm:items-center sm:justify-between sm:gap-3">
        <div className="flex min-w-0 items-center gap-3">
          {thumb(id)}
          <div className="min-w-0">
            <a
              href={`https://steamcommunity.com/sharedfiles/filedetails/?id=${id}`}
              target="_blank"
              rel="noopener noreferrer"
              className="group inline-flex max-w-full items-center gap-1.5 text-sm text-fg hover:underline"
            >
              <span className="truncate">{nameOf(id)}</span>
              <ExternalLink className="h-3 w-3 shrink-0 text-subtle group-hover:text-fg" />
            </a>
            {lines}
          </div>
        </div>
        <div className="flex shrink-0 items-center gap-1 pl-[52px] sm:pl-0">{actions}</div>
      </div>
      {below}
    </div>
  );

  const meta = (id: string) => (
    <div className="mt-0.5 text-xs text-subtle">
      {id}
      {details[id]?.size_mb != null ? ` · ${details[id].size_mb} MB` : ""}
      {details[id]?.subscribers ? ` · ${Number(details[id].subscribers).toLocaleString()} subscribers` : ""}
    </div>
  );

  const scopeText = (id: string) => (cfg.mods.includes(id) ? "Every map" : list(Object.entries(cfg.map_mods || {}).filter(([, ids]) => ids.includes(id)).map(([m]) => titleOf(m))));

  const scopeEditor = (id: string) => {
    const everywhere = cfg.mods.includes(id);
    const on = Object.entries(cfg.map_mods || {}).filter(([, ids]) => ids.includes(id)).map(([m]) => m);
    return (
      <div className="mt-2 ml-[52px] grid gap-1.5 rounded border border-line bg-surface-2 p-3 sm:grid-cols-2">
        <label className="flex items-center justify-between gap-3 text-xs text-fg sm:col-span-2">
          Every map
          <Switch checked={everywhere} onChange={(v) => void setScope(id, v, v ? [] : status.maps.map((m) => m.map))} label="Every map" />
        </label>
        {!everywhere &&
          status.maps.map((m) => (
            <label key={m.map} className="flex items-center justify-between gap-3 text-xs text-muted">
              {m.title}
              <Switch
                checked={on.includes(m.map)}
                onChange={(v) => void setScope(id, false, v ? [...on, m.map] : on.filter((x) => x !== m.map))}
                label={m.title}
              />
            </label>
          ))}
      </div>
    );
  };

  const optionsFor = (id: string) =>
    (CURATED_MODS.find((c) => c.id === id)?.options || []).map((o) => (
      <div key={o.section} className="mt-2 ml-[52px] flex flex-wrap items-center justify-between gap-2">
        <div>
          <div className="text-xs text-fg">{o.title}</div>
          <div className="text-xs text-subtle">{o.help}</div>
        </div>
        <Segmented value={optionValue(o)} onChange={(v) => void setOption(o, v)} options={o.choices.map(([v, label]) => [v, label] as [string, string])} />
      </div>
    ));

  const totalMb = installed.reduce((n, id) => n + (details[id]?.size_mb || 0), 0);

  return (
    <div className="space-y-4">
      {liveInstalling.length > 0 && (
        <Card className="px-4 py-3 text-sm text-fg">
          <div>Installing mods live on {list(liveInstalling.map((m) => m.title))} — no restart needed</div>
          <div className="mt-1 space-y-0.5 text-xs text-muted">
            {liveInstalling.map((m) => (
              <div key={m.map}>
                {m.title}: {m.live?.phase}
                {m.live?.players?.length ? ` (${m.live.players.map((p) => `${p.name}: ${p.status}`).join(", ")})` : ""}
              </div>
            ))}
          </div>
        </Card>
      )}

      {restartNeeded.length > 0 && (
        <Card className="flex flex-wrap items-center justify-between gap-3 px-4 py-3">
          <div className="min-w-0 text-sm text-fg">
            {list(restartNeeded.map((m) => m.title))} {restartNeeded.length === 1 ? "is" : "are"} running with old mods
            <div className="text-xs text-muted">
              {(() => {
                const why = [...new Set(restartNeeded.map((m) => m.restart))].join("; ");
                return why.charAt(0).toUpperCase() + why.slice(1);
              })()}
              . A restart loads the change
              {(() => {
                const n = status.maps.filter((m) => restartNeeded.some((r) => r.map === m.map)).reduce((a, m) => a + m.players.length, 0);
                return n ? ` and drops the ${n} player${n === 1 ? "" : "s"} on ${restartNeeded.length === 1 ? "it" : "them"} for a few minutes` : "";
              })()}
              .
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
          title="On the server"
          description={
            installed.length
              ? `${installed.length} mod${installed.length === 1 ? "" : "s"}${totalMb ? `, ${totalMb.toLocaleString()} MB` : ""}. The top of the list wins when two mods change the same thing.`
              : undefined
          }
        />
        {installed.length === 0 ? (
          <Empty>No mods. Search the Workshop below or add a popular one.</Empty>
        ) : (
          <div className="divide-y divide-line">
            {installed.map((id) => {
              const i = cfg.mods.indexOf(id);
              return row(
                id,
                <>
                  <div className="mt-0.5 text-xs text-muted">{serverLine(id)}</div>
                  {meta(id)}
                </>,
                <>
                  <Button variant="ghost" size="sm" onClick={() => setOpenScope(openScope === id ? null : id)}>
                    {scopeText(id)}
                    <ChevronDown className="h-3.5 w-3.5" />
                  </Button>
                  {i >= 0 && (
                    <>
                      <Button variant="ghost" size="icon" aria-label="Load earlier" disabled={i === 0} onClick={() => move(i, -1)}>
                        <ArrowUp className="h-3.5 w-3.5" />
                      </Button>
                      <Button variant="ghost" size="icon" aria-label="Load later" disabled={i === cfg.mods.length - 1} onClick={() => move(i, 1)}>
                        <ArrowDown className="h-3.5 w-3.5" />
                      </Button>
                    </>
                  )}
                  <Button variant="ghost" size="icon" aria-label="Remove" className="hover:text-red-400" onClick={() => void remove(id)}>
                    <Trash2 className="h-3.5 w-3.5" />
                  </Button>
                </>,
                <>
                  {openScope === id && scopeEditor(id)}
                  {optionsFor(id)}
                </>,
              );
            })}
          </div>
        )}
      </Card>

      {installed.length > 0 && (
        <Card className="overflow-hidden">
          <CardHeader
            title="Players get the same mods"
            description="Every player needs the exact mods a map runs, or ARK won't let them in."
          />
          <div className="space-y-2 px-4 py-3 text-xs text-muted">
            <p>
              <span className="text-fg">With the speedup pack:</span> pressing Join (the website button or the desktop shortcut) asks the map for its mod list,
              downloads anything missing or out of date through Steam, then connects. Nothing to do by hand.
            </p>
            <p>
              <span className="text-fg">Without it:</span> joining from ARK's own server list downloads them too. Joining through Steam or the{" "}
              <code className="text-fg">open</code> console command doesn't, so subscribe first:
            </p>
            <div className="flex flex-wrap gap-x-4 gap-y-1">
              {installed.map((id) => (
                <a
                  key={id}
                  href={`https://steamcommunity.com/sharedfiles/filedetails/?id=${id}`}
                  target="_blank"
                  rel="noopener noreferrer"
                  className="inline-flex items-center gap-1 text-fg hover:underline"
                >
                  {nameOf(id)}
                  <ExternalLink className="h-3 w-3 text-subtle" />
                </a>
              ))}
            </div>
          </div>
        </Card>
      )}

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
            <div className="divide-y divide-line">
              {results.map((it) => row(it.id, meta(it.id), addButton(it.id)))}
            </div>
          )}
        </Card>
      )}

      <Card className="overflow-hidden">
        <CardHeader title="Popular for small servers" />
        <div className="divide-y divide-line">
          {CURATED_MODS.filter((m) => !installed.includes(m.id)).map((m) =>
            row(
              m.id,
              <>
                <div className="mt-0.5 text-xs text-muted">{m.note}</div>
                {meta(m.id)}
              </>,
              addButton(m.id),
            ),
          )}
        </div>
      </Card>
    </div>
  );

  function addButton(id: string) {
    return installed.includes(id) ? (
      <span className="text-xs text-muted">Added</span>
    ) : (
      <Button size="sm" onClick={() => void add(id)}>
        <Plus className="h-3.5 w-3.5" />
        Add
      </Button>
    );
  }
}
