import { useEffect, useMemo, useState } from "react";
import {
  Download,
  ExternalLink,
  Plus,
  Search,
  X,
} from "lucide-react";
import type {
  EggCatalogItem,
  HubEgg,
  HubOverviewResp,
  StatusResp,
} from "../lib/types";
import { api, formatGb, post } from "../lib/api";
import { ServerList } from "../components/ServerList";
import { notify, track } from "../lib/notify";
import { Button, Card, CardHeader, Empty, Input, Select, Tabs } from "../components/ui";

export function HubHomeView({
  status,
  hub,
  maxPlayers,
  onRefresh,
  onRefreshHub,
  onOpenMap,
  onOpenServer,
}: {
  status: StatusResp;
  hub: HubOverviewResp | null;
  onRefreshHub: () => Promise<void>;
  maxPlayers?: number;
  onRefresh: () => Promise<void>;
  onOpenMap: (map: string) => void;
  onOpenServer: (identifier: string) => void;
}) {
  const [createOpen, setCreateOpen] = useState(false);

  const otherServers = hub?.servers || [];

  return (
    <div className="space-y-6">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <h1 className="text-lg font-semibold text-fg">Servers</h1>
        {status.me.own && hub?.enabled && (
          <Button variant="primary" onClick={() => setCreateOpen(true)}>
            <Plus className="w-3.5 h-3.5" />
            New server
          </Button>
        )}
      </div>

      <ServerList
        status={status}
        others={otherServers}
        maxPlayers={maxPlayers}
        onRefresh={onRefresh}
        onRefreshHub={onRefreshHub}
        onOpenMap={onOpenMap}
        onOpenServer={onOpenServer}
      />
      {hub?.error && <p className="text-xs text-amber-400">Other games could not be loaded: {hub.error}</p>}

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
                            const addr =
                              selectedEgg.play_slug === "mc" && p === 25565
                                ? selectedEgg.play_domain
                                : `${selectedEgg.play_domain}:${p}`;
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
