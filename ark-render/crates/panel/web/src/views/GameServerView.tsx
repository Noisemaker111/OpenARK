import { useCallback, useEffect, useRef, useState } from "react";
import {
  Archive,
  Check,
  ChevronRight,
  Copy,
  FileText,
  Folder,
  Play,
  Plus,
  RotateCw,
  Save,
  Send,
  Skull,
  Square,
  Trash2,
} from "lucide-react";
import type { GameWhitelistResp, HubFileEntry, HubServerDetail } from "../lib/types";
import { api, del, durSec, formatGb, post, put } from "../lib/api";
import { formatBytes } from "../lib/format";
import { notify, track } from "../lib/notify";
import { Button, Card, CardHeader, Empty, Input, Switch } from "../components/ui";

export type GameServerTab = "console" | "whitelist" | "settings" | "files" | "backups";

function stripAnsi(s: string): string {
  return s.replace(/\x1B\[[0-9;]*[A-Za-z]/g, "");
}

export function GameServerView({
  identifier,
  tab,
  owner,
  manage,
  onDeleted,
  onRefreshHub,
}: {
  identifier: string;
  tab: GameServerTab;
  owner: boolean;
  manage: boolean;
  onDeleted: () => void;
  onRefreshHub: () => Promise<void>;
}) {
  const [detail, setDetail] = useState<HubServerDetail | null>(null);
  const [loading, setLoading] = useState(true);
  const [lines, setLines] = useState<string[]>([]);
  const [wsState, setWsState] = useState<"connecting" | "open" | "closed">("connecting");
  const [liveState, setLiveState] = useState<string | null>(null);
  const [liveStats, setLiveStats] = useState<{ cpu: number; ram: number; disk: number; uptime: number } | null>(null);
  const [cmdText, setCmdText] = useState("");
  const [copied, setCopied] = useState(false);

  // Settings drafts
  const [varDrafts, setVarDrafts] = useState<Record<string, string>>({});

  // Files state
  const [dir, setDir] = useState("/");
  const [files, setFiles] = useState<HubFileEntry[]>([]);
  const [filesLoading, setFilesLoading] = useState(false);
  const [openFile, setOpenFile] = useState<string | null>(null);
  const [fileContent, setFileContent] = useState("");
  const [fileSaving, setFileSaving] = useState(false);

  // Backups & delete state
  const [backupName, setBackupName] = useState("");
  const [deleteConfirm, setDeleteConfirm] = useState("");

  // Per-game whitelist state
  const [wl, setWl] = useState<GameWhitelistResp | null>(null);
  const [wlLoading, setWlLoading] = useState(false);
  const [wlInput, setWlInput] = useState("");

  const logBoxRef = useRef<HTMLDivElement | null>(null);
  const wsRef = useRef<WebSocket | null>(null);

  const refreshDetail = useCallback(async () => {
    try {
      const d = await api<HubServerDetail>(`/api/hub/servers/${identifier}/detail`);
      setDetail(d);
      setLiveState(d.state);
      const drafts: Record<string, string> = {};
      for (const v of d.variables || []) {
        drafts[v.env_variable] = v.server_value ?? v.default_value ?? "";
      }
      setVarDrafts(drafts);
    } catch (e) {
      notify.err(e);
    } finally {
      setLoading(false);
    }
  }, [identifier]);

  useEffect(() => {
    setLoading(true);
    setLines([]);
    void refreshDetail();
  }, [refreshDetail]);

  // Direct live Wings WebSocket console & resource telemetry
  useEffect(() => {
    if (!owner) return;
    let closed = false;
    let ws: WebSocket | null = null;
    const connect = async () => {
      setWsState("connecting");
      try {
        const resp = await api<{ data?: { token: string; socket: string } }>(`/api/hub/servers/${identifier}/websocket`);
        const token = resp?.data?.token;
        const socket = resp?.data?.socket;
        if (!token || !socket || closed) {
          setWsState("closed");
          return;
        }
        ws = new WebSocket(socket);
        wsRef.current = ws;
        ws.onopen = () => {
          setWsState("open");
          ws?.send(JSON.stringify({ event: "auth", args: [token] }));
        };
        ws.onmessage = (ev) => {
          try {
            const msg = JSON.parse(String(ev.data)) as { event?: string; args?: string[] };
            if (msg.event === "auth success") {
              ws?.send(JSON.stringify({ event: "send logs", args: [null] }));
              ws?.send(JSON.stringify({ event: "send stats", args: [null] }));
            } else if (msg.event === "console output" && msg.args?.[0] !== undefined) {
              const clean = stripAnsi(msg.args[0]);
              setLines((prev) => {
                const next = [...prev, clean];
                return next.length > 400 ? next.slice(next.length - 400) : next;
              });
            } else if (msg.event === "status" && msg.args?.[0]) {
              setLiveState(msg.args[0]);
            } else if (msg.event === "stats" && msg.args?.[0]) {
              const s = JSON.parse(msg.args[0]) as {
                state?: string;
                cpu_absolute?: number;
                memory_bytes?: number;
                disk_bytes?: number;
                uptime?: number;
              };
              if (s.state) setLiveState(s.state);
              setLiveStats({
                cpu: s.cpu_absolute || 0,
                ram: s.memory_bytes || 0,
                disk: s.disk_bytes || 0,
                uptime: s.uptime || 0,
              });
            } else if (msg.event === "token expiring") {
              void api<{ data?: { token: string } }>(`/api/hub/servers/${identifier}/websocket`).then((r) => {
                if (r?.data?.token) ws?.send(JSON.stringify({ event: "auth", args: [r.data.token] }));
              });
            }
          } catch {}
        };
        ws.onclose = () => {
          if (!closed) setWsState("closed");
        };
      } catch {
        if (!closed) setWsState("closed");
      }
    };
    void connect();
    return () => {
      closed = true;
      ws?.close();
      wsRef.current = null;
    };
  }, [identifier]);

  useEffect(() => {
    if (logBoxRef.current) {
      logBoxRef.current.scrollTop = logBoxRef.current.scrollHeight;
    }
  }, [lines]);

  const loadFiles = useCallback(
    async (targetDir: string) => {
      setFilesLoading(true);
      try {
        const r = await api<{ directory: string; files: HubFileEntry[] }>(
          `/api/hub/servers/${identifier}/files?directory=${encodeURIComponent(targetDir)}`,
        );
        setDir(r.directory || targetDir);
        const sorted = [...(r.files || [])].sort((a, b) => {
          if (a.is_file !== b.is_file) return a.is_file ? 1 : -1;
          return a.name.localeCompare(b.name);
        });
        setFiles(sorted);
      } catch (e) {
        notify.err(e);
      } finally {
        setFilesLoading(false);
      }
    },
    [identifier],
  );

  useEffect(() => {
    if (tab === "files") void loadFiles(dir);
  }, [tab, dir, loadFiles]);

  const loadWhitelist = useCallback(async () => {
    setWlLoading(true);
    try {
      const r = await api<GameWhitelistResp>(`/api/hub/servers/${identifier}/whitelist`);
      setWl(r);
    } catch (e) {
      notify.err(e);
    } finally {
      setWlLoading(false);
    }
  }, [identifier]);

  useEffect(() => {
    if (tab === "whitelist") void loadWhitelist();
  }, [tab, loadWhitelist]);

  if (loading || !detail) {
    return <Empty>Loading game server…</Empty>;
  }

  const state = liveState || detail.state || "offline";
  const ramBytes = liveStats?.ram ?? detail.resources?.memory_bytes ?? 0;
  const cpuPct = liveStats?.cpu ?? detail.resources?.cpu_absolute ?? 0;
  const diskBytes = liveStats?.disk ?? detail.resources?.disk_bytes ?? 0;
  const uptimeMs = liveStats?.uptime ?? detail.resources?.uptime ?? 0;
  const isUp = state === "running" || state === "starting";

  const sendPower = (signal: "start" | "stop" | "restart" | "kill") => {
    void track(
      `${signal[0].toUpperCase()}${signal.slice(1)}ing ${detail.name}…`,
      async () => {
        await post(`/api/hub/servers/${identifier}/power`, { signal });
        await refreshDetail();
        await onRefreshHub();
      },
      `Sent ${signal} to ${detail.name}`,
    );
  };

  const sendCmd = async (e: React.FormEvent) => {
    e.preventDefault();
    const cmd = cmdText.trim();
    if (!cmd) return;
    setCmdText("");
    if (wsRef.current && wsRef.current.readyState === WebSocket.OPEN) {
      wsRef.current.send(JSON.stringify({ event: "send command", args: [cmd] }));
      return;
    }
    try {
      await post(`/api/hub/servers/${identifier}/command`, { command: cmd });
    } catch (err) {
      notify.err(err);
    }
  };

  const copyAddr = () => {
    void navigator.clipboard.writeText(detail.address);
    setCopied(true);
    notify.ok("Address copied", detail.address);
    setTimeout(() => setCopied(false), 1800);
  };

  const openFileForEdit = async (entry: HubFileEntry) => {
    const full = dir === "/" ? `/${entry.name}` : `${dir.replace(/\/$/, "")}/${entry.name}`;
    if (!entry.is_file) {
      setOpenFile(null);
      setDir(full);
      return;
    }
    try {
      const r = await api<{ content: string }>(
        `/api/hub/servers/${identifier}/files/content?file=${encodeURIComponent(full)}`,
      );
      setOpenFile(full);
      setFileContent(r.content || "");
    } catch (e) {
      notify.err(e);
    }
  };

  const saveOpenFile = async () => {
    if (!openFile) return;
    setFileSaving(true);
    try {
      await post(`/api/hub/servers/${identifier}/files/write`, { file: openFile, content: fileContent });
      notify.ok("File saved", openFile);
    } catch (e) {
      notify.err(e);
    } finally {
      setFileSaving(false);
    }
  };

  return (
    <div className="space-y-4">
      {/* Header summary strip */}
      <Card>
        <div className="p-4 flex flex-wrap items-center justify-between gap-3">
          <div className="min-w-0">
            <div className="flex flex-wrap items-center gap-2">
              <h2 className="text-base font-semibold text-fg">{detail.name}</h2>
              <span
                className={`text-xs font-medium ${
                  state === "running"
                    ? "text-emerald-400"
                    : state === "starting" || state === "stopping" || detail.is_installing
                      ? "text-amber-400"
                      : "text-subtle"
                }`}
              >
                {detail.is_installing ? "Installing" : state[0].toUpperCase() + state.slice(1)}
              </span>
            </div>
            <div className="mt-1 flex flex-wrap items-center gap-x-3 gap-y-1 text-xs text-muted">
              <button type="button" onClick={copyAddr} className="inline-flex items-center gap-1 font-mono hover:text-fg">
                {detail.address}
                {copied ? <Check className="w-3 h-3 text-emerald-400" /> : <Copy className="w-3 h-3" />}
              </button>
              <span>CPU {cpuPct.toFixed(0)}%</span>
              <span>
                RAM {formatBytes(ramBytes, 2)} / {formatGb(detail.limits.memory)}
              </span>
              <span>
                Disk {formatBytes(diskBytes, 2)} / {formatGb(detail.limits.disk)}
              </span>
              {uptimeMs > 0 && <span>Up {durSec(uptimeMs / 1000)}</span>}
            </div>
          </div>

          {manage && (
            <div className="flex flex-wrap items-center gap-1.5">
              <Button size="sm" variant="primary" disabled={state === "running" || state === "starting"} onClick={() => sendPower("start")}>
                <Play className="w-3.5 h-3.5" />
                Start
              </Button>
              <Button size="sm" variant="secondary" disabled={!isUp} onClick={() => sendPower("restart")}>
                <RotateCw className="w-3.5 h-3.5" />
                Restart
              </Button>
              <Button size="sm" variant="secondary" disabled={!isUp} onClick={() => sendPower("stop")}>
                <Square className="w-3.5 h-3.5" />
                Stop
              </Button>
              {isUp && (
                <Button size="sm" variant="danger" onClick={() => sendPower("kill")}>
                  <Skull className="w-3.5 h-3.5" />
                  Kill
                </Button>
              )}
            </div>
          )}
        </div>
      </Card>

      {tab === "console" && (
        <>
          {owner ? (
            <Card>
              <CardHeader
                title="Live console"
                description={wsState === "open" ? "Connected to Pelican Wings stream" : wsState === "connecting" ? "Connecting to stream…" : "Stream disconnected"}
              />
              <div
                ref={logBoxRef}
                className="h-[420px] overflow-y-auto bg-bg p-3 font-mono text-[11px] leading-relaxed text-fg-2 whitespace-pre-wrap break-words"
              >
                {lines.length === 0 ? (
                  <span className="text-subtle">Waiting for server console output…</span>
                ) : (
                  lines.join("\n")
                )}
              </div>
              <form onSubmit={sendCmd} className="p-2.5 border-t border-line flex items-center gap-2">
                <Input
                  value={cmdText}
                  onChange={(e) => setCmdText(e.target.value)}
                  placeholder="Type a server console command…"
                  className="font-mono"
                />
                <Button type="submit" variant="secondary">
                  <Send className="w-3.5 h-3.5" />
                  Send
                </Button>
              </form>
            </Card>
          ) : (
            <Card>
              <Empty>The live console is for Owners.</Empty>
            </Card>
          )}

          <Card>
            <CardHeader title="SFTP access" description="Upload worlds, plugins, or mods directly with FileZilla or WinSCP." />
            <div className="p-4 flex flex-wrap items-center justify-between gap-3 text-xs">
              <div className="font-mono text-fg-2">
                sftp://{detail.sftp.ip}:{detail.sftp.port}
              </div>
              <Button
                size="sm"
                variant="ghost"
                onClick={() => {
                  void navigator.clipboard.writeText(`sftp://${detail.sftp.ip}:${detail.sftp.port}`);
                  notify.ok("SFTP address copied");
                }}
              >
                <Copy className="w-3.5 h-3.5" />
                Copy SFTP
              </Button>
            </div>
          </Card>

          {owner && (
            <Card>
              <CardHeader
                title="Delete server"
                description="Permanently removes this container and its server files from the VPS."
              />
              <div className="p-4 flex flex-wrap items-center gap-2">
                <Input
                  value={deleteConfirm}
                  onChange={(e) => setDeleteConfirm(e.target.value)}
                  placeholder={`Type "${detail.name}" to confirm`}
                  className="max-w-xs"
                />
                <Button
                  variant="danger-solid"
                  disabled={deleteConfirm.trim() !== detail.name}
                  onClick={() =>
                    void track(
                      `Deleting ${detail.name}…`,
                      async () => {
                        await del(`/api/hub/servers/${detail.internal_id}`);
                        await onRefreshHub();
                        onDeleted();
                      },
                      `Deleted ${detail.name}`,
                    )
                  }
                >
                  <Trash2 className="w-3.5 h-3.5" />
                  Delete server
                </Button>
              </div>
            </Card>
          )}
        </>
      )}

      {tab === "whitelist" && (
        <Card>
          <CardHeader
            title="Player whitelist"
            description={wl?.note || "Control who can join this game server."}
            actions={
              manage &&
              wl &&
              wl.kind === "minecraft" && (
                <div className="flex items-center gap-2 text-xs text-muted">
                  <span>Whitelist only</span>
                  <Switch
                    checked={wl.enabled}
                    label="Toggle Minecraft whitelist"
                    onChange={(next) =>
                      void track(
                        next ? "Enabling whitelist…" : "Disabling whitelist…",
                        async () => {
                          const r = await post<GameWhitelistResp>(`/api/hub/servers/${identifier}/whitelist`, {
                            action: "toggle",
                            enabled: next,
                          });
                          setWl(r);
                        },
                        next ? "Whitelist enabled" : "Whitelist disabled",
                      )
                    }
                  />
                </div>
              )
            }
          />
          {wlLoading || !wl ? (
            <Empty>Loading whitelist…</Empty>
          ) : wl.kind === "generic" ? (
            <Empty>{wl.note}</Empty>
          ) : (
            <div className="p-4 space-y-4">
              {manage && (
                <form
                  onSubmit={(e) => {
                    e.preventDefault();
                    const p = wlInput.trim();
                    if (!p) return;
                    setWlInput("");
                    void track(
                      `Whitelisting ${p}…`,
                      async () => {
                        const r = await post<GameWhitelistResp>(`/api/hub/servers/${identifier}/whitelist`, {
                          action: "add",
                          player: p,
                        });
                        setWl(r);
                      },
                      `Whitelisted ${p}`,
                    );
                  }}
                  className="flex flex-wrap items-center gap-2"
                >
                  <Input
                    value={wlInput}
                    onChange={(e) => setWlInput(e.target.value)}
                    placeholder={wl.placeholder}
                    className="flex-1 min-w-[200px]"
                    required
                  />
                  <Button type="submit" variant="primary">
                    <Plus className="w-3.5 h-3.5" />
                    Add player
                  </Button>
                </form>
              )}

              {wl.entries.length === 0 ? (
                <Empty>No whitelisted players yet.</Empty>
              ) : (
                <div className="divide-y divide-line rounded-lg border border-line overflow-hidden">
                  {wl.entries.map((entry) => (
                    <div key={entry.id} className="px-3.5 py-2.5 flex items-center justify-between gap-3 text-xs">
                      <div className="min-w-0">
                        <span className="font-medium text-fg">{entry.name}</span>
                        {entry.meta && <span className="ml-2 font-mono text-[11px] text-subtle">{entry.meta}</span>}
                      </div>
                      {manage && (
                        <Button
                          size="sm"
                          variant="ghost"
                          onClick={() =>
                            void track(
                              `Removing ${entry.name}…`,
                              async () => {
                                const r = await post<GameWhitelistResp>(`/api/hub/servers/${identifier}/whitelist`, {
                                  action: "remove",
                                  player: entry.id,
                                });
                                setWl(r);
                              },
                              `Removed ${entry.name}`,
                            )
                          }
                          aria-label={`Remove ${entry.name}`}
                        >
                          <Trash2 className="w-3.5 h-3.5" />
                        </Button>
                      )}
                    </div>
                  ))}
                </div>
              )}
            </div>
          )}
        </Card>
      )}

      {tab === "settings" && (
        <Card>
          <CardHeader title="Startup settings" description="Game template variables managed by Pelican. Restart the server to apply changes." />
          {detail.variables.length === 0 ? (
            <Empty>This template has no configurable startup variables.</Empty>
          ) : (
            <div className="divide-y divide-line">
              {detail.variables.map((v) => {
                const current = varDrafts[v.env_variable] ?? "";
                const savedVal = v.server_value ?? v.default_value ?? "";
                const dirty = current !== savedVal;
                return (
                  <div key={v.env_variable} className="p-4 flex flex-col sm:flex-row sm:items-center justify-between gap-3">
                    <div className="min-w-0 flex-1">
                      <div className="text-xs font-medium text-fg">{v.name}</div>
                      {v.description && <p className="text-xs text-muted mt-0.5">{v.description}</p>}
                      <div className="text-[11px] font-mono text-subtle mt-0.5">{v.env_variable}</div>
                    </div>
                    <div className="flex items-center gap-2 sm:w-80">
                      <Input
                        value={current}
                        disabled={!owner || !v.is_editable}
                        onChange={(e) => setVarDrafts((d) => ({ ...d, [v.env_variable]: e.target.value }))}
                      />
                      {owner && v.is_editable && (
                        <Button
                          size="sm"
                          variant={dirty ? "primary" : "secondary"}
                          disabled={!dirty}
                          onClick={() =>
                            void track(
                              `Saving ${v.name}…`,
                              async () => {
                                await put(`/api/hub/servers/${identifier}/variable`, {
                                  key: v.env_variable,
                                  value: current,
                                });
                                await refreshDetail();
                              },
                              `Saved ${v.name}`,
                            )
                          }
                        >
                          <Save className="w-3.5 h-3.5" />
                          Save
                        </Button>
                      )}
                    </div>
                  </div>
                );
              })}
            </div>
          )}
        </Card>
      )}

      {tab === "files" && (
        <Card>
          <CardHeader
            title={openFile ? openFile : `Files · ${dir}`}
            actions={
              openFile ? (
                <>
                  <Button size="sm" variant="ghost" onClick={() => setOpenFile(null)}>
                    Back to folder
                  </Button>
                  {owner && (
                    <Button size="sm" variant="primary" disabled={fileSaving} onClick={() => void saveOpenFile()}>
                      <Save className="w-3.5 h-3.5" />
                      {fileSaving ? "Saving…" : "Save file"}
                    </Button>
                  )}
                </>
              ) : dir !== "/" ? (
                <Button
                  size="sm"
                  variant="secondary"
                  onClick={() => {
                    const parent = dir.replace(/\/[^/]+$/, "") || "/";
                    setDir(parent);
                  }}
                >
                  Up one folder
                </Button>
              ) : undefined
            }
          />
          {openFile ? (
            <div className="p-3">
              <textarea
                value={fileContent}
                readOnly={!owner}
                onChange={(e) => setFileContent(e.target.value)}
                rows={22}
                className="w-full rounded-md border border-line-strong bg-bg p-3 font-mono text-xs text-fg focus:border-accent/60 focus:outline-none"
              />
            </div>
          ) : filesLoading ? (
            <Empty>Loading files…</Empty>
          ) : files.length === 0 ? (
            <Empty>Folder is empty.</Empty>
          ) : (
            <div className="divide-y divide-line">
              {files.map((f) => (
                <button
                  key={f.name}
                  type="button"
                  onClick={() => void openFileForEdit(f)}
                  className="w-full px-4 py-2.5 flex items-center justify-between gap-3 text-left hover:bg-hover/50 transition-colors"
                >
                  <span className="inline-flex items-center gap-2 min-w-0 text-xs text-fg">
                    {f.is_file ? <FileText className="w-3.5 h-3.5 text-subtle shrink-0" /> : <Folder className="w-3.5 h-3.5 text-accent shrink-0" />}
                    <span className="truncate">{f.name}</span>
                  </span>
                  <span className="inline-flex items-center gap-2 text-xs text-subtle shrink-0">
                    {f.is_file && <span>{formatBytes(f.size, 2)}</span>}
                    <ChevronRight className="w-3.5 h-3.5" />
                  </span>
                </button>
              ))}
            </div>
          )}
        </Card>
      )}

      {tab === "backups" && (
        <Card>
          <CardHeader
            title="Backups"
            description="Snapshots managed by Pelican Wings."
            actions={
              manage && (
                <form
                  onSubmit={(e) => {
                    e.preventDefault();
                    const label = backupName.trim();
                    setBackupName("");
                    void track(
                      "Creating backup…",
                      async () => {
                        await post(`/api/hub/servers/${identifier}/backups`, { name: label || undefined });
                        await refreshDetail();
                      },
                      "Backup started",
                    );
                  }}
                  className="flex items-center gap-1.5"
                >
                  <Input
                    value={backupName}
                    onChange={(e) => setBackupName(e.target.value)}
                    placeholder="Optional label"
                    className="w-36"
                  />
                  <Button type="submit" size="sm" variant="primary">
                    <Archive className="w-3.5 h-3.5" />
                    Create backup
                  </Button>
                </form>
              )
            }
          />
          {detail.backups.length === 0 ? (
            <Empty>No backups yet.</Empty>
          ) : (
            <div className="divide-y divide-line">
              {detail.backups.map((b) => (
                <div key={b.uuid} className="px-4 py-3 flex items-center justify-between gap-3 text-xs">
                  <div className="min-w-0">
                    <div className="font-medium text-fg truncate">{b.name}</div>
                    <div className="text-subtle mt-0.5">
                      {formatBytes(b.bytes, 2)} · {b.is_successful ? "Completed" : "In progress"}
                    </div>
                  </div>
                  {owner && (
                    <Button
                      size="sm"
                      variant="ghost"
                      onClick={() =>
                        void track(
                          "Deleting backup…",
                          async () => {
                            await del(`/api/hub/servers/${identifier}/backups/${b.uuid}`);
                            await refreshDetail();
                          },
                          "Backup deleted",
                        )
                      }
                    >
                      <Trash2 className="w-3.5 h-3.5" />
                    </Button>
                  )}
                </div>
              ))}
            </div>
          )}
        </Card>
      )}
    </div>
  );
}
