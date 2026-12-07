import { useEffect, useMemo, useState } from "react";
import {
  ArrowRight,
  Check,
  Copy,
  Download,
  ExternalLink,
  Plus,
  RotateCw,
  Search,
  Server,
  Square,
  Play,
  X,
} from "lucide-react";
import type {
  EggCatalogItem,
  HubEgg,
  HubOverviewResp,
  HubServerSummary,
  StatusResp,
} from "../lib/types";
import { api, formatGb, post } from "../lib/api";
import { notify, track } from "../lib/notify";
import { Button, Card, CardHeader, Empty, Input, Select, Tabs } from "../components/ui";

function formatBytes(b: number): string {
  if (!b || b <= 0) return "0 MB";
  const gb = b / (1024 * 1024 * 1024);
  if (gb >= 1) return `${gb.toFixed(1)} GB`;
  return `${Math.round(b / (1024 * 1024))} MB`;
}

function stateLabel(state: string, installing?: boolean): { text: string; cls: string } {
  if (installing || state === "installing") return { text: "Installing", cls: "text-amber-400" };
  if (state === "running" || state === "online") return { text: "Online", cls: "text-emerald-400" };
  if (state === "starting") return { text: "Starting", cls: "text-amber-400" };
  if (state === "stopping") return { text: "Stopping", cls: "text-amber-400" };
  return { text: "Offline", cls: "text-subtle" };
}

const OPEN_SOURCE_CREDITS = [
  {
    name: "Pelican Panel & Wings",
    license: "AGPL-3.0 / MIT",
    role: "Docker game runtime, Wings daemon, live WebSocket console, SFTP, backups, and container isolation.",
    url: "https://pelican.dev",
  },
  {
    name: "Pterodactyl",
    license: "MIT",
    role: "Foundational open-source game server architecture and daemon protocol.",
    url: "https://pterodactyl.io",
  },
  {
    name: "Pelican Eggs",
    license: "MIT",
    role: "400+ community-maintained game server install templates (Minecraft, Palworld, Valheim, Terraria, Factorio, and more).",
    url: "https://github.com/pelican-eggs",
  },
  {
    name: "Beacon",
    license: "Inspiration",
    role: "Topic-organized ARK configuration model and reverse breeding calculator design.",
    url: "https://usebeacon.app",
  },
  {
    name: "Project Obelisk / Purlovia",
    license: "MIT",
    role: "Open-source ARK creature stats, taming affinity, and breeding baseline data.",
    url: "https://github.com/arkutils/Purlovia",
  },
];

export function HubHomeView({
  status,
  hub,
  onRefreshHub,
  onOpenArk,
  onOpenServer,
}: {
  status: StatusResp;
  hub: HubOverviewResp | null;
  onRefreshHub: () => Promise<void>;
  onOpenArk: () => void;
  onOpenServer: (identifier: string) => void;
}) {
  const [copiedAddr, setCopiedAddr] = useState<string | null>(null);
  const [createOpen, setCreateOpen] = useState(false);

  const arkRunning = status.maps.filter((m) => m.state === "online").length;
  const arkStarting = status.maps.filter((m) => m.state === "starting").length;
  const arkPlayers = status.maps.reduce((a, m) => a + m.players.length, 0);
  const arkRamMb = status.maps.reduce((a, m) => a + (m.stats?.ram_mb || 0), 0);
  const primaryArk = status.maps.find((m) => m.state === "online") || status.maps[0];
  const arkAddress = primaryArk?.query_address || primaryArk?.address || "play.ark.noisemakerjon.com:27015";
  const arkState =
    arkRunning > 0
      ? { text: `${arkRunning}/${status.maps.length} maps online`, cls: "text-emerald-400" }
      : arkStarting > 0
        ? { text: `${arkStarting} starting`, cls: "text-amber-400" }
        : { text: "Stopped", cls: "text-subtle" };

  const copyAddr = (addr: string) => {
    void navigator.clipboard.writeText(addr);
    setCopiedAddr(addr);
    notify.ok("Address copied", addr);
    setTimeout(() => setCopiedAddr((cur) => (cur === addr ? null : cur)), 1800);
  };

  const quickPower = (srv: HubServerSummary, signal: "start" | "stop" | "restart") => {
    const verb = signal === "start" ? "Starting" : signal === "restart" ? "Restarting" : "Stopping";
    void track(
      `${verb} ${srv.name}…`,
      async () => {
        await post(`/api/hub/servers/${srv.identifier}/power`, { signal });
        await onRefreshHub();
      },
      `${srv.name} ${signal} sent`,
    );
  };

  const otherServers = hub?.servers || [];
  const totalOnline = (arkRunning > 0 ? 1 : 0) + otherServers.filter((s) => s.state === "running").length;

  return (
    <div className="space-y-6">
      <div className="flex flex-wrap items-end justify-between gap-3">
        <div>
          <h1 className="text-lg font-semibold text-fg">Game Servers</h1>
          <p className="text-xs text-muted mt-0.5">
            {totalOnline} of {1 + otherServers.length} active on {hub?.node?.name || "this server"}
            {hub?.node ? ` · ${hub.node.free_ports.length} free game ports ready` : ""}
          </p>
        </div>
        {status.me.owner && hub?.enabled && (
          <Button variant="primary" onClick={() => setCreateOpen(true)}>
            <Plus className="w-3.5 h-3.5" />
            New server
          </Button>
        )}
      </div>

      {/* Main server list: ARK Cluster + all Pelican/Wings servers in one unified list */}
      <Card>
        <div className="divide-y divide-line">
          {/* ARK: Survival Evolved Cluster */}
          <div className="p-4 flex flex-col sm:flex-row sm:items-center justify-between gap-3 hover:bg-hover/40 transition-colors">
            <button
              type="button"
              onClick={onOpenArk}
              className="flex-1 min-w-0 text-left flex items-start gap-3 group"
            >
              <div className="mt-0.5 h-9 w-9 shrink-0 rounded-lg border border-line-strong bg-surface-2 flex items-center justify-center text-accent">
                <Server className="w-4 h-4" />
              </div>
              <div className="min-w-0 flex-1">
                <div className="flex flex-wrap items-center gap-x-2 gap-y-0.5">
                  <span className="text-sm font-semibold text-fg group-hover:text-accent transition-colors">
                    {status.join.name || "ARK Cluster"}
                  </span>
                  <span className="text-[11px] px-1.5 py-0.5 rounded bg-surface-2 border border-line text-muted">
                    ARK: Survival Evolved
                  </span>
                  <span className={`text-xs font-medium ${arkState.cls}`}>{arkState.text}</span>
                </div>
                <div className="mt-1 flex flex-wrap items-center gap-x-3 gap-y-1 text-xs text-muted">
                  <span>{arkPlayers} online</span>
                  {arkRamMb > 0 && <span>{formatGb(arkRamMb)} RAM</span>}
                  <span className="font-mono text-[11px] text-subtle">{arkAddress}</span>
                </div>
              </div>
            </button>

            <div className="flex items-center gap-1.5 sm:shrink-0 pl-12 sm:pl-0">
              <Button size="sm" variant="ghost" onClick={() => copyAddr(arkAddress)}>
                {copiedAddr === arkAddress ? <Check className="w-3.5 h-3.5 text-emerald-400" /> : <Copy className="w-3.5 h-3.5" />}
                Copy IP
              </Button>
              <Button size="sm" variant="secondary" onClick={onOpenArk}>
                Open
                <ArrowRight className="w-3.5 h-3.5" />
              </Button>
            </div>
          </div>

          {/* Pelican + Wings Servers */}
          {otherServers.map((srv) => {
            const st = stateLabel(srv.state, srv.is_installing);
            const isUp = srv.state === "running" || srv.state === "starting";
            return (
              <div
                key={srv.uuid}
                className="p-4 flex flex-col sm:flex-row sm:items-center justify-between gap-3 hover:bg-hover/40 transition-colors"
              >
                <button
                  type="button"
                  onClick={() => onOpenServer(srv.identifier)}
                  className="flex-1 min-w-0 text-left flex items-start gap-3 group"
                >
                  <div className="mt-0.5 h-9 w-9 shrink-0 rounded-lg border border-line-strong bg-surface-2 flex items-center justify-center text-muted group-hover:text-fg">
                    <Server className="w-4 h-4" />
                  </div>
                  <div className="min-w-0 flex-1">
                    <div className="flex flex-wrap items-center gap-x-2 gap-y-0.5">
                      <span className="text-sm font-semibold text-fg group-hover:text-accent transition-colors">
                        {srv.name}
                      </span>
                      <span className="text-[11px] px-1.5 py-0.5 rounded bg-surface-2 border border-line text-muted">
                        {srv.egg_name}
                      </span>
                      <span className={`text-xs font-medium ${st.cls}`}>{st.text}</span>
                    </div>
                    <div className="mt-1 flex flex-wrap items-center gap-x-3 gap-y-1 text-xs text-muted">
                      {isUp && (
                        <>
                          <span>{srv.cpu_pct.toFixed(0)}% CPU</span>
                          <span>
                            {formatBytes(srv.ram_bytes)} / {formatGb(srv.ram_limit_mb)}
                          </span>
                        </>
                      )}
                      {!isUp && <span>Limit {formatGb(srv.ram_limit_mb)} RAM</span>}
                      <span className="font-mono text-[11px] text-subtle">{srv.address}</span>
                    </div>
                  </div>
                </button>

                <div className="flex items-center gap-1.5 sm:shrink-0 pl-12 sm:pl-0">
                  <Button size="sm" variant="ghost" onClick={() => copyAddr(srv.address)}>
                    {copiedAddr === srv.address ? <Check className="w-3.5 h-3.5 text-emerald-400" /> : <Copy className="w-3.5 h-3.5" />}
                    Copy IP
                  </Button>
                  {isUp ? (
                    <>
                      <Button size="sm" variant="ghost" onClick={() => quickPower(srv, "restart")} aria-label={`Restart ${srv.name}`}>
                        <RotateCw className="w-3.5 h-3.5" />
                      </Button>
                      <Button size="sm" variant="ghost" onClick={() => quickPower(srv, "stop")} aria-label={`Stop ${srv.name}`}>
                        <Square className="w-3.5 h-3.5" />
                      </Button>
                    </>
                  ) : (
                    <Button size="sm" variant="ghost" onClick={() => quickPower(srv, "start")} aria-label={`Start ${srv.name}`}>
                      <Play className="w-3.5 h-3.5" />
                    </Button>
                  )}
                  <Button size="sm" variant="secondary" onClick={() => onOpenServer(srv.identifier)}>
                    Open
                    <ArrowRight className="w-3.5 h-3.5" />
                  </Button>
                </div>
              </div>
            );
          })}
        </div>

        {hub?.enabled && otherServers.length === 0 && (
          <div className="border-t border-line px-4 py-4 flex flex-wrap items-center justify-between gap-3 bg-surface-2/40">
            <p className="text-xs text-muted">
              Ready to add Minecraft, Palworld, Valheim, Terraria, Factorio, Satisfactory, or any of 400+ Pelican community game servers.
            </p>
            {status.me.owner && (
              <Button size="sm" variant="secondary" onClick={() => setCreateOpen(true)}>
                <Plus className="w-3.5 h-3.5" />
                Add a game server
              </Button>
            )}
          </div>
        )}

        {hub?.error && (
          <div className="border-t border-line px-4 py-3 text-xs text-amber-400">
            Multi-game engine notice: {hub.error}
          </div>
        )}
      </Card>

      {/* Open-Source Credits */}
      <Card>
        <CardHeader
          title="Built on open source"
          description="This unified panel runs on battle-tested open-source server tooling and community data."
        />
        <div className="divide-y divide-line">
          {OPEN_SOURCE_CREDITS.map((c) => (
            <div key={c.name} className="px-4 py-3 flex flex-col sm:flex-row sm:items-center justify-between gap-2">
              <div className="min-w-0">
                <div className="flex items-center gap-2">
                  <span className="text-xs font-semibold text-fg">{c.name}</span>
                  <span className="text-[10px] font-mono text-subtle px-1.5 py-0.5 rounded bg-surface-2 border border-line">
                    {c.license}
                  </span>
                </div>
                <p className="text-xs text-muted mt-0.5">{c.role}</p>
              </div>
              <a
                href={c.url}
                target="_blank"
                rel="noreferrer"
                className="inline-flex items-center gap-1 text-xs text-muted hover:text-fg shrink-0"
              >
                {c.url.replace("https://", "")}
                <ExternalLink className="w-3 h-3" />
              </a>
            </div>
          ))}
        </div>
      </Card>

      {createOpen && (
        <NewServerModal
          freePorts={hub?.node?.free_ports || []}
          onClose={() => setCreateOpen(false)}
          onCreated={async (identifier) => {
            setCreateOpen(false);
            await onRefreshHub();
            if (identifier) onOpenServer(identifier);
          }}
        />
      )}
    </div>
  );
}

function NewServerModal({
  freePorts,
  onClose,
  onCreated,
}: {
  freePorts: number[];
  onClose: () => void;
  onCreated: (identifier?: string) => Promise<void>;
}) {
  const [mode, setMode] = useState<"ready" | "catalog">("ready");
  const [eggs, setEggs] = useState<HubEgg[]>([]);
  const [loadingEggs, setLoadingEggs] = useState(true);
  const [selectedId, setSelectedId] = useState<number | null>(null);
  const [name, setName] = useState("");
  const [memoryMb, setMemoryMb] = useState(3072);
  const [diskMb, setDiskMb] = useState(10240);
  const [port, setPort] = useState<string>("");
  const [creating, setCreating] = useState(false);

  // 400+ official Pelican Egg catalog
  const [catalog, setCatalog] = useState<EggCatalogItem[]>([]);
  const [catalogLoading, setCatalogLoading] = useState(false);
  const [catalogQuery, setCatalogQuery] = useState("");
  const [importingUrl, setImportingUrl] = useState<string | null>(null);

  const loadEggs = async () => {
    setLoadingEggs(true);
    try {
      const r = await api<{ eggs: HubEgg[] }>("/api/hub/eggs");
      setEggs(r.eggs || []);
      if (r.eggs?.length && !selectedId) {
        const preferred = r.eggs.find((e) => e.name === "Paper") || r.eggs[0];
        setSelectedId(preferred.id);
        setMemoryMb(preferred.suggested_memory_mb);
        const matchPort = freePorts.includes(preferred.default_port) ? preferred.default_port : freePorts[0];
        if (matchPort) setPort(String(matchPort));
      }
    } catch (e) {
      notify.err(e);
    } finally {
      setLoadingEggs(false);
    }
  };

  useEffect(() => {
    void loadEggs();
  }, []);

  useEffect(() => {
    if (mode !== "catalog" || catalog.length > 0) return;
    setCatalogLoading(true);
    api<{ items: EggCatalogItem[] }>("/api/hub/egg-index")
      .then((r) => setCatalog(r.items || []))
      .catch((e) => notify.err(e))
      .finally(() => setCatalogLoading(false));
  }, [mode, catalog.length]);

  const selectedEgg = eggs.find((e) => e.id === selectedId) || null;

  const pickEgg = (egg: HubEgg) => {
    setSelectedId(egg.id);
    setMemoryMb(egg.suggested_memory_mb);
    const matchPort = freePorts.includes(egg.default_port) ? egg.default_port : freePorts[0];
    if (matchPort) setPort(String(matchPort));
  };

  const filteredCatalog = useMemo(() => {
    const q = catalogQuery.trim().toLowerCase();
    if (!q) return catalog.slice(0, 60);
    return catalog
      .filter((i) => i.name.toLowerCase().includes(q) || i.nest.toLowerCase().includes(q))
      .slice(0, 80);
  }, [catalog, catalogQuery]);

  const installedNames = useMemo(() => new Set(eggs.map((e) => e.name.toLowerCase())), [eggs]);

  const handleImport = async (item: EggCatalogItem) => {
    setImportingUrl(item.download_url);
    try {
      await post("/api/hub/eggs/import", { url: item.download_url });
      notify.ok(`Added ${item.name}`, "Ready to launch under Ready games.");
      await loadEggs();
      setMode("ready");
    } catch (e) {
      notify.err(e);
    } finally {
      setImportingUrl(null);
    }
  };

  const handleCreate = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!selectedEgg) return;
    const trimmed = name.trim() || `${selectedEgg.name} Server`;
    setCreating(true);
    try {
      const resp = await post<{ attributes?: { identifier?: string } }>("/api/hub/servers", {
        name: trimmed,
        egg_id: selectedEgg.id,
        memory_mb: Number(memoryMb) || selectedEgg.suggested_memory_mb,
        disk_mb: Number(diskMb) || 10240,
        port: port ? Number(port) : undefined,
      });
      notify.ok(`Created ${trimmed}`, "Wings is installing the server now.");
      await onCreated(resp?.attributes?.identifier);
    } catch (err) {
      notify.err(err);
    } finally {
      setCreating(false);
    }
  };

  return (
    <div
      className="fixed inset-0 z-50 bg-bg/80 backdrop-blur-sm flex items-center justify-center p-4"
      onClick={onClose}
    >
      <div
        className="w-full max-w-2xl max-h-[88vh] flex flex-col rounded-xl border border-line-strong bg-surface overflow-hidden"
        onClick={(e) => e.stopPropagation()}
      >
        <div className="flex items-center justify-between px-4 py-3 border-b border-line">
          <div>
            <h2 className="text-sm font-semibold text-fg">Create game server</h2>
            <p className="text-xs text-muted">Runs in Docker via Pelican Wings on this VPS</p>
          </div>
          <Button size="icon" variant="ghost" onClick={onClose} aria-label="Close">
            <X className="w-4 h-4" />
          </Button>
        </div>

        <Tabs
          value={mode}
          onChange={setMode}
          tabs={[
            ["ready", `Ready games (${eggs.length})`],
            ["catalog", "Browse 400+ Pelican Eggs"],
          ]}
        />

        {mode === "ready" ? (
          <form onSubmit={handleCreate} className="flex-1 overflow-y-auto p-4 space-y-4">
            {loadingEggs ? (
              <Empty>Loading installed game templates…</Empty>
            ) : (
              <>
                <div className="grid grid-cols-2 sm:grid-cols-3 gap-2">
                  {eggs.map((egg) => {
                    const active = egg.id === selectedId;
                    return (
                      <button
                        key={egg.id}
                        type="button"
                        onClick={() => pickEgg(egg)}
                        className={`text-left rounded-lg border px-3 py-2.5 transition-colors ${
                          active
                            ? "border-accent bg-hover text-fg"
                            : "border-line bg-surface-2 text-fg-2 hover:border-line-strong hover:bg-hover/60"
                        }`}
                      >
                        <div className="text-xs font-semibold truncate">{egg.name}</div>
                        <div className="text-[11px] text-subtle mt-0.5">
                          Port {egg.default_port} · {(egg.suggested_memory_mb / 1024).toFixed(0)} GB
                        </div>
                      </button>
                    );
                  })}
                </div>

                {selectedEgg && (
                  <div className="space-y-3 pt-2 border-t border-line">
                    <div className="grid sm:grid-cols-2 gap-3">
                      <label className="space-y-1 block">
                        <span className="text-xs text-muted">Server name</span>
                        <Input
                          value={name}
                          onChange={(e) => setName(e.target.value)}
                          placeholder={`e.g. Jon's ${selectedEgg.name}`}
                          required
                        />
                      </label>
                      <label className="space-y-1 block">
                        <span className="text-xs text-muted">Join address & port</span>
                        <Select value={port} onChange={(e) => setPort(e.target.value)}>
                          {freePorts.map((p) => {
                            const lower = selectedEgg.name.toLowerCase();
                            const slug =
                              lower.includes("minecraft") || lower.includes("paper") || lower.includes("fabric") || lower.includes("modrinth")
                                ? "mc"
                                : lower.includes("palworld")
                                  ? "palworld"
                                  : lower.includes("valheim")
                                    ? "valheim"
                                    : lower.includes("factorio")
                                      ? "factorio"
                                      : lower.includes("terraria") || lower.includes("tmodloader")
                                        ? "terraria"
                                        : lower.includes("satisfactory")
                                          ? "satisfactory"
                                          : lower.includes("zomboid")
                                            ? "zomboid"
                                            : lower.replace(/[^a-z0-9]/g, "").slice(0, 14) || "game";
                            const addr = slug === "mc" && p === 25565 ? `${slug}.play.noisemakerjon.com` : `${slug}.play.noisemakerjon.com:${p}`;
                            return (
                              <option key={p} value={String(p)}>
                                {addr}
                              </option>
                            );
                          })}
                        </Select>
                      </label>
                    </div>

                    <div className="grid grid-cols-2 gap-3">
                      <label className="space-y-1 block">
                        <span className="text-xs text-muted">Memory limit (MB)</span>
                        <Input
                          type="number"
                          min={512}
                          max={16384}
                          step={512}
                          value={memoryMb}
                          onChange={(e) => setMemoryMb(Number(e.target.value))}
                        />
                      </label>
                      <label className="space-y-1 block">
                        <span className="text-xs text-muted">Disk limit (MB)</span>
                        <Input
                          type="number"
                          min={1024}
                          max={65536}
                          step={1024}
                          value={diskMb}
                          onChange={(e) => setDiskMb(Number(e.target.value))}
                        />
                      </label>
                    </div>

                    <div className="flex items-center justify-end gap-2 pt-2">
                      <Button variant="ghost" onClick={onClose}>
                        Cancel
                      </Button>
                      <Button type="submit" variant="primary" disabled={creating || freePorts.length === 0}>
                        {creating ? "Creating…" : `Create ${selectedEgg.name} server`}
                      </Button>
                    </div>
                  </div>
                )}
              </>
            )}
          </form>
        ) : (
          <div className="flex-1 overflow-y-auto p-4 space-y-3">
            <div className="relative">
              <Search className="w-3.5 h-3.5 text-subtle absolute left-2.5 top-1/2 -translate-y-1/2" />
              <Input
                value={catalogQuery}
                onChange={(e) => setCatalogQuery(e.target.value)}
                placeholder="Search 400+ official Pelican Eggs (Rust, CS2, Conan, 7 Days, Subnautica…)"
                className="pl-8"
              />
            </div>

            {catalogLoading ? (
              <Empty>Loading official Pelican Egg catalog…</Empty>
            ) : filteredCatalog.length === 0 ? (
              <Empty>No matching templates found.</Empty>
            ) : (
              <div className="divide-y divide-line rounded-lg border border-line overflow-hidden">
                {filteredCatalog.map((item) => {
                  const already = installedNames.has(item.name.toLowerCase());
                  return (
                    <div key={`${item.nest}:${item.download_url}`} className="px-3 py-2.5 flex items-center justify-between gap-3 bg-surface-2/40">
                      <div className="min-w-0">
                        <div className="text-xs font-medium text-fg truncate">{item.name}</div>
                        <div className="text-[11px] text-subtle">{item.nest}</div>
                      </div>
                      {already ? (
                        <span className="text-xs text-emerald-400 shrink-0">Installed</span>
                      ) : (
                        <Button
                          size="sm"
                          variant="secondary"
                          disabled={importingUrl === item.download_url}
                          onClick={() => void handleImport(item)}
                        >
                          <Download className="w-3 h-3" />
                          {importingUrl === item.download_url ? "Adding…" : "Add template"}
                        </Button>
                      )}
                    </div>
                  );
                })}
              </div>
            )}
          </div>
        )}
      </div>
    </div>
  );
}
