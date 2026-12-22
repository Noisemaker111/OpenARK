import { useState } from "react";
import { Copy, Play, RotateCw, Square } from "lucide-react";
import type { HubServerSummary, MapStatus, StatusResp } from "../lib/types";
import { post } from "../lib/api";
import { arkJoinLink, readHasSpeedupPack, steamLink } from "../lib/format";
import { notify, track } from "../lib/notify";
import { canManage } from "../lib/roles";
import { Button, Card, Empty, LinkButton } from "./ui";

type Power = "start" | "stop" | "restart";
type State = "on" | "starting" | "off";

interface Row {
  key: string;
  name: string;
  game: string;
  state: State;
  note: string;
  players: string;
  address: string;
  join?: string;
  canPower: boolean;
  canStart: boolean;
  here: number;
  power: (what: Power) => Promise<unknown>;
  open: () => void;
}

const DOT: Record<State, string> = { on: "bg-emerald-400", starting: "bg-amber-400", off: "bg-line-strong" };
const COLUMNS = "md:grid md:grid-cols-[minmax(0,1fr)_4rem_15.5rem_19.5rem] md:items-center md:gap-3";

/** Every server on one list: what it is, whether it is on, who is there, and its buttons. */
export function ServerList({
  status,
  others,
  maxPlayers,
  onRefresh,
  onRefreshHub,
  onOpenMap,
  onOpenServer,
}: {
  status: StatusResp;
  others: HubServerSummary[];
  maxPlayers?: number;
  onRefresh: () => Promise<void>;
  onRefreshHub: () => Promise<void>;
  onOpenMap: (map: string) => void;
  onOpenServer: (identifier: string) => void;
}) {
  const [confirm, setConfirm] = useState<string | null>(null);
  const pw = status.join.password || "";
  const joinLink = (m: MapStatus) => (readHasSpeedupPack() ? arkJoinLink(m, pw) : steamLink(m, pw));

  const maps: Row[] = (status.me.ark === false ? [] : status.maps).map((m) => ({
    key: m.map,
    name: m.title,
    game: "ARK: Survival Evolved",
    state: m.state === "online" ? "on" : m.state === "starting" ? "starting" : "off",
    note: m.state === "online" ? "Online" : m.state === "starting" ? "Starting" : "Off",
    players: m.state === "stopped" ? "–" : maxPlayers ? `${m.players.length} / ${maxPlayers}` : String(m.players.length),
    address: m.address,
    join: m.state === "online" ? joinLink(m) : undefined,
    canPower: status.me.manage,
    canStart: status.installed && !status.jobs.some((j) => j.running),
    here: m.players.length,
    power: async (what) => {
      await post(`/api/map/${m.map}/${what}`);
      await onRefresh();
    },
    open: () => onOpenMap(m.map),
  }));

  const games: Row[] = others.map((s) => {
    const state: State = s.state === "running" ? "on" : s.state === "offline" ? "off" : "starting";
    return {
      key: s.uuid,
      name: s.name,
      game: s.egg_name,
      state: s.is_installing ? "starting" : state,
      note: s.is_installing ? "Installing" : state === "on" ? "Online" : state === "off" ? "Off" : s.state === "stopping" ? "Stopping" : "Starting",
      players: "–",
      address: s.address,
      canPower: canManage(status.me, s.identifier),
      canStart: !s.is_installing,
      here: 0,
      power: async (signal) => {
        await post(`/api/hub/servers/${s.identifier}/power`, { signal });
        await onRefreshHub();
      },
      open: () => onOpenServer(s.identifier),
    };
  });

  const rows = [...maps, ...games];

  const press = (row: Row, what: Power) => {
    const key = `${row.key}:${what}`;
    if (what !== "start" && row.here > 0 && confirm !== key) return setConfirm(key);
    setConfirm(null);
    const doing = what === "start" ? "Starting" : what === "stop" ? "Stopping" : "Restarting";
    void track(`${doing} ${row.name}…`, () => row.power(what), `${doing} ${row.name}`);
  };

  const copy = (address: string) => void navigator.clipboard.writeText(address).then(() => notify.ok("Address copied", address));

  return (
    <Card className="overflow-hidden">
      <div className={`hidden border-b border-line px-4 py-2 text-[11px] font-medium text-subtle ${COLUMNS}`}>
        <span>Server</span>
        <span>Players</span>
        <span>Address</span>
        <span />
      </div>
      {rows.length === 0 && <Empty>You have not been given any servers yet.</Empty>}
      <ul className="divide-y divide-line">
        {rows.map((row) => (
          <li key={row.key} className={`px-4 py-3 ${COLUMNS}`}>
            <button type="button" onClick={row.open} className="flex min-w-0 items-center gap-3 text-left group">
              <span className={`h-2 w-2 shrink-0 rounded-full ${DOT[row.state]}`} />
              <span className="min-w-0">
                <span className="block truncate text-sm font-medium text-fg group-hover:underline">{row.name}</span>
                <span className="block truncate text-xs text-muted">
                  {row.note} · {row.game}
                </span>
              </span>
            </button>
            <span className="hidden text-xs tabular-nums text-fg-2 md:block">{row.players}</span>
            <div className="mt-1.5 flex flex-wrap items-center gap-x-3 gap-y-1 pl-5 text-xs text-muted md:mt-0 md:pl-0">
              {row.players !== "–" && <span className="shrink-0 whitespace-nowrap tabular-nums md:hidden">{row.players} players</span>}
              <button type="button" onClick={() => copy(row.address)} className="inline-flex min-w-0 items-center gap-1.5 font-mono text-[11px] hover:text-fg" aria-label={`Copy the address of ${row.name}`}>
                <span className="truncate">{row.address}</span>
                <Copy className="h-3 w-3 shrink-0" />
              </button>
            </div>
            <div className="mt-2 flex flex-wrap items-center gap-1.5 pl-5 md:mt-0 md:justify-end md:pl-0">
              {row.join && (
                <LinkButton size="sm" variant="primary" href={row.join}>
                  Join
                </LinkButton>
              )}
              {row.canPower &&
                (row.state === "off" ? (
                  <Button size="sm" disabled={!row.canStart} onClick={() => press(row, "start")}>
                    <Play className="h-3 w-3" />
                    Start
                  </Button>
                ) : (
                  <>
                    <Button size="sm" onClick={() => press(row, "restart")}>
                      <RotateCw className="h-3 w-3" />
                      {confirm === `${row.key}:restart` ? `Kick ${row.here} and restart` : "Restart"}
                    </Button>
                    <Button size="sm" variant={confirm === `${row.key}:stop` ? "danger-solid" : "danger"} onClick={() => press(row, "stop")}>
                      <Square className="h-3 w-3" />
                      {confirm === `${row.key}:stop` ? `Kick ${row.here} and stop` : "Stop"}
                    </Button>
                  </>
                ))}
              <Button size="sm" variant="ghost" onClick={row.open}>
                Manage
              </Button>
            </div>
          </li>
        ))}
      </ul>
    </Card>
  );
}
