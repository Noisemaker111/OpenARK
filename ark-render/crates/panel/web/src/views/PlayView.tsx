import { useCallback, useEffect, useState } from "react";
import { Copy, Play, Plus, RotateCw, Save, Settings2, Square, Terminal } from "lucide-react";
import type { FriendsResp, HubOverviewResp, LogsResp, MapStatus, SettingsResp, StatusResp } from "../lib/types";
import { api, durSec, post } from "../lib/api";
import { arkJoinLink, readHasSpeedupPack, steamLink } from "../lib/format";
import { mapArt, mapColour, mapThumbArt } from "../lib/maps";
import { notify, track } from "../lib/notify";
import { canManage } from "../lib/roles";
import { Button, Input } from "../components/ui";
import { NewServerModal } from "./NewServerModal";

const DOT = { online: "bg-emerald-400", starting: "bg-amber-400", stopped: "bg-fg/25" } as const;
const WORD = { online: "Online", starting: "Starting", stopped: "Off" } as const;
/** Controls that sit on the art need their own ground to stay readable. */
const ON_ART = "!h-11 !px-4 !text-sm !bg-black/55 !border-white/20 !text-fg hover:!bg-black/75";

/** The home page: the map you're on, big, with Play, its controls, who's on, and the other maps by their art. */
export function PlayView({
  status,
  cfg,
  hub,
  logs,
  selected,
  onSelect,
  onRefresh,
  onRefreshHub,
  onOpenServer,
  onOpenSettings,
  onOpenPeople,
}: {
  status: StatusResp;
  cfg: SettingsResp | null;
  hub: HubOverviewResp | null;
  logs: LogsResp | null;
  selected: string | null;
  onSelect: (map: string) => void;
  onRefresh: () => Promise<void>;
  onRefreshHub: () => Promise<void>;
  onOpenServer: (identifier: string) => void;
  onOpenSettings: (map: string) => void;
  onOpenPeople: () => void;
}) {
  const maps = status.me.ark === false ? [] : status.maps;
  const map: MapStatus | undefined = maps.find((m) => m.map === selected) ?? maps.find((m) => m.players.length > 0) ?? maps[0];
  const others = hub?.servers ?? [];
  const [confirm, setConfirm] = useState<string | null>(null);
  const [consoleOpen, setConsoleOpen] = useState(false);
  const [command, setCommand] = useState("");
  const [replies, setReplies] = useState<Record<string, string[]>>({});
  const [friends, setFriends] = useState<FriendsResp | null>(null);
  const [creating, setCreating] = useState(false);

  useEffect(() => {
    if (!status.me.owner) return;
    api<FriendsResp>("/api/friends").then(setFriends).catch(notify.err);
  }, [status.me.owner]);
  useEffect(() => setConfirm(null), [map?.map]);

  const pw = status.join.password || "";
  const join = useCallback((m: MapStatus) => (readHasSpeedupPack() ? arkJoinLink(m, pw) : steamLink(m, pw)), [pw]);
  const copy = (address: string) => void navigator.clipboard.writeText(address).then(() => notify.ok("Address copied", address));
  const busy = status.jobs.some((j) => j.running);

  const act = (m: MapStatus, what: "start" | "stop" | "restart" | "save") => {
    if ((what === "stop" || what === "restart") && m.players.length > 0 && confirm !== what) return setConfirm(what);
    setConfirm(null);
    const doing = { start: "Starting", stop: "Stopping", restart: "Restarting", save: "Saving" }[what];
    void track(
      `${doing} ${m.title}…`,
      async () => {
        await post(`/api/map/${m.map}/${what}`);
        await onRefresh();
      },
      `${doing} ${m.title}`,
    );
  };

  const run = async (e: React.FormEvent) => {
    e.preventDefault();
    const text = command.trim();
    if (!text || !map) return;
    setCommand("");
    const add = (lines: string[]) => setReplies((all) => ({ ...all, [map.map]: [...(all[map.map] ?? []), ...lines].slice(-100) }));
    add([`› ${text}`]);
    try {
      const r = await post<{ replies: Array<{ reply: string }> }>("/api/console", { text, map: map.map });
      add(r.replies.map((x) => (x.reply || "(ok)").trim()));
    } catch (err) {
      add([`! ${(err as Error).message}`]);
    }
  };

  const online = maps.flatMap((m) => m.players.map((p) => ({ ...p, mapTitle: m.title })));
  const away = (friends?.entries ?? []).filter((f) => f.status === "allowed" && !online.some((p) => p.id === f.steam_id));
  const log = map ? [...(logs?.server.find((x) => x.map === map.title)?.lines ?? []), ...(replies[map.map] ?? [])] : [];
  const art = map ? mapArt(map.map) : undefined;

  return (
    <div className="lg:grid lg:grid-cols-[minmax(0,1fr)_18rem]">
      {map && (
        <section
          data-art={art}
          className="relative flex flex-col bg-surface bg-cover bg-center lg:col-start-1 lg:row-start-1 lg:h-[calc(100dvh-3.5rem-8.5rem)] lg:min-h-[30rem]"
          style={art ? { backgroundImage: `url(${art})` } : undefined}
        >
          <div className="flex min-w-0 flex-1 flex-col justify-end bg-gradient-to-t from-black/90 via-black/35 to-transparent px-4 pb-5 pt-40 md:px-10 md:pb-8 lg:pt-10">
            <h1 className="text-5xl font-extrabold leading-none text-white md:text-7xl">{map.title}</h1>
            <div className="mt-3 flex flex-wrap items-center gap-x-4 gap-y-1 text-sm text-white/90 md:text-base">
              <span className="inline-flex items-center gap-2 font-semibold">
                <span className={`h-2.5 w-2.5 rounded-full ${DOT[map.state]}`} />
                {WORD[map.state]}
              </span>
              {map.state !== "stopped" && (
                <span>
                  {map.players.length === 0 ? "Nobody on yet" : `${map.players.length} playing`}
                  {cfg ? ` · room for ${cfg.game.max_players}` : ""}
                </span>
              )}
              {map.stats && <span className="text-white/70">up {durSec(map.stats.uptime_s)}</span>}
              <button type="button" onClick={() => copy(map.address)} className="inline-flex items-center gap-1.5 text-white/70 hover:text-white">
                {map.address}
                <Copy className="h-3.5 w-3.5" />
              </button>
            </div>

            <div className="mt-5 flex flex-wrap items-center gap-2.5">
              {map.state === "online" ? (
                <a
                  href={join(map)}
                  className="inline-flex h-16 w-full items-center justify-center gap-3 rounded-sm text-2xl font-extrabold text-black hover:brightness-110 sm:w-64"
                  style={{ background: mapColour(map.map) }}
                >
                  <Play className="h-6 w-6 fill-current" />
                  Play
                </a>
              ) : map.state === "stopped" && status.me.manage ? (
                <button
                  type="button"
                  disabled={busy || !status.installed}
                  onClick={() => act(map, "start")}
                  className="inline-flex h-16 w-full items-center justify-center gap-3 rounded-sm text-2xl font-extrabold text-black hover:brightness-110 disabled:opacity-40 sm:w-64"
                  style={{ background: mapColour(map.map) }}
                >
                  Start the map
                </button>
              ) : null}
              {status.me.manage && map.state !== "stopped" && (
                <>
                  <Button className={ON_ART} onClick={() => act(map, "restart")}>
                    <RotateCw className="h-4 w-4" />
                    {confirm === "restart" ? `Kick ${map.players.length} and restart` : "Restart"}
                  </Button>
                  <Button className={ON_ART} onClick={() => act(map, "stop")}>
                    <Square className="h-4 w-4" />
                    {confirm === "stop" ? `Kick ${map.players.length} and stop` : "Stop"}
                  </Button>
                  <Button className={ON_ART} onClick={() => act(map, "save")}>
                    <Save className="h-4 w-4" />
                    Save world
                  </Button>
                </>
              )}
              <Button className={ON_ART} onClick={() => onOpenSettings(map.map)}>
                <Settings2 className="h-4 w-4" />
                Settings
              </Button>
              <Button className={ON_ART} aria-expanded={consoleOpen} onClick={() => setConsoleOpen((v) => !v)}>
                <Terminal className="h-4 w-4" />
                {status.me.console ? "Console" : "Log"}
              </Button>
            </div>
          </div>

        </section>
      )}

      <nav aria-label="Maps" className="no-scrollbar flex gap-1 overflow-x-auto bg-bg p-1 lg:col-span-2 lg:row-start-2">
        {maps.map((m) => {
          const current = m.map === map?.map;
          const thumb = mapThumbArt(m.map);
          return (
            <button key={m.map} type="button" aria-current={current ? "true" : undefined} onClick={() => onSelect(m.map)} className="group w-40 shrink-0 text-left lg:w-0 lg:min-w-40 lg:flex-1">
              <span
                data-art={thumb}
                className={`block h-24 bg-surface bg-cover bg-center transition ${current ? "" : "opacity-55 group-hover:opacity-90"}`}
                style={{ backgroundImage: thumb ? `url(${thumb})` : undefined, boxShadow: current ? `inset 0 -5px 0 ${mapColour(m.map)}` : undefined }}
              />
              <span className="flex items-center gap-2 px-1 py-1.5 text-sm">
                <span className={`h-2 w-2 shrink-0 rounded-full ${DOT[m.state]}`} />
                <span className={`truncate ${current ? "font-bold text-fg" : "text-muted"}`}>{m.title}</span>
                {m.players.length > 0 && <span className="ml-auto shrink-0 text-xs text-fg">{m.players.length} on</span>}
              </span>
            </button>
          );
        })}
        {others.map((s) => (
          <button key={s.uuid} type="button" onClick={() => onOpenServer(s.identifier)} className="w-40 shrink-0 text-left">
            <span className="flex h-24 items-center justify-center bg-surface px-2 text-center text-sm font-bold text-muted">{s.egg_name}</span>
            <span className="flex items-center gap-2 px-1 py-1.5 text-sm">
              <span className={`h-2 w-2 shrink-0 rounded-full ${s.state === "running" ? "bg-emerald-400" : "bg-fg/25"}`} />
              <span className="truncate text-muted">{s.name}</span>
              {canManage(status.me, s.identifier) && <span className="ml-auto text-xs text-subtle">Manage</span>}
            </span>
          </button>
        ))}
        {status.me.own && hub?.enabled && (
          <button type="button" onClick={() => setCreating(true)} className="flex h-24 w-32 shrink-0 flex-col items-center justify-center gap-1 text-sm text-muted hover:text-fg">
            <Plus className="h-5 w-5" />
            New server
          </button>
        )}
      </nav>
      {map && (
        <aside className="overflow-y-auto bg-bg px-5 py-5 lg:col-start-2 lg:row-start-1 lg:h-0 lg:min-h-full">
          <h2 className="text-base font-bold text-fg">Playing now</h2>
          {online.length === 0 ? (
            <p className="mt-1 text-sm text-muted">Nobody, on any map.</p>
          ) : (
            <ul className="mt-2 space-y-2">
              {online.map((p) => (
                <li key={p.id} className="flex items-center gap-2.5 text-sm">
                  <span className="h-2 w-2 shrink-0 rounded-full bg-emerald-400" />
                  <span className="min-w-0 flex-1 truncate font-semibold text-fg">{p.name}</span>
                  <span className="shrink-0 text-xs text-muted">{p.mapTitle}</span>
                </li>
              ))}
            </ul>
          )}
          {status.me.owner && (
            <>
              <div className="mt-6 flex items-baseline justify-between">
                <h2 className="text-base font-bold text-fg">Friends</h2>
                <button type="button" onClick={onOpenPeople} className="text-sm font-semibold text-accent hover:underline">
                  Add someone
                </button>
              </div>
              {away.length === 0 ? (
                <p className="mt-1 text-sm text-muted">Friends show up here once they've joined.</p>
              ) : (
                <ul className="mt-2 space-y-2">
                  {away.map((f) => (
                    <li key={f.steam_id} className="flex items-center gap-2.5 text-sm text-muted">
                      <span className="h-2 w-2 shrink-0 rounded-full bg-fg/20" />
                      <span className="truncate">{f.name}</span>
                    </li>
                  ))}
                </ul>
              )}
            </>
          )}
        </aside>
      )}
      {maps.length === 0 && others.length === 0 && <p className="lg:col-span-2 px-6 py-12 text-center text-muted">You have not been given any servers yet.</p>}

      {consoleOpen && map && (
        <section className="lg:col-span-2 border-t border-line px-4 py-4 md:px-10">
          <h2 className="mb-2 text-base font-bold text-fg">
            {map.title} {status.me.console ? "console" : "log"}
          </h2>
          <pre className="max-h-72 overflow-auto whitespace-pre-wrap bg-black/40 p-3 font-mono text-xs leading-relaxed text-fg-2">{log.join("\n") || "Nothing in the log yet."}</pre>
          {status.me.console && (
            <form onSubmit={run} className="mt-2 flex gap-2">
              <Input value={command} onChange={(e) => setCommand(e.target.value)} placeholder="Admin command, e.g. ListPlayers" aria-label="Admin command" className="font-mono" />
              <Button type="submit" variant="primary">
                Run
              </Button>
            </form>
          )}
        </section>
      )}

      {creating && (
        <NewServerModal
          freePorts={hub?.node?.free_ports || []}
          onClose={() => setCreating(false)}
          onCreated={async (identifier) => {
            setCreating(false);
            await onRefreshHub();
            if (identifier) onOpenServer(identifier);
          }}
        />
      )}
    </div>
  );
}
