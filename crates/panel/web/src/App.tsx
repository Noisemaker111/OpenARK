import { useCallback, useEffect, useRef, useState } from "react";
import { Toaster, toast } from "sonner";
import {
  Server,
  SlidersHorizontal,
  Boxes,
  Users,
  Settings,
  Search,
  LogOut,
  Diamond,
  BookOpen,
} from "lucide-react";
import type { AuthInfo, BackupItem, ClientInfo, LogsResp, SettingsResp, StatusResp } from "./lib/types";
import { AuthRequiredError, api, post, putSettings } from "./lib/api";
import { notify, track } from "./lib/notify";
import { Input, buttonClass } from "./components/ui";
import { PRESETS } from "./lib/arkData";
import { CommandPalette } from "./components/CommandPalette";
import { ClusterView } from "./views/ClusterView";
import { RatesView } from "./views/RatesView";
import { ModsView } from "./views/ModsView";
import { PlayersBackupsView } from "./views/PlayersBackupsView";
import { SystemView } from "./views/SystemView";
import { GuideView } from "./views/GuideView";

type TabId = "cluster" | "guide" | "rates" | "mods" | "players" | "system";

const TABS: Array<{ id: TabId; label: string; short: string; Icon: typeof Server; mobile?: boolean }> = [
  { id: "cluster", label: "Cluster", short: "Maps", Icon: Server, mobile: true },
  { id: "guide", label: "How to join", short: "Join", Icon: BookOpen, mobile: false },
  { id: "rates", label: "Rates & Rules", short: "Rates", Icon: SlidersHorizontal, mobile: true },
  { id: "mods", label: "Mods", short: "Mods", Icon: Boxes, mobile: true },
  { id: "players", label: "Players & Backups", short: "Players", Icon: Users, mobile: true },
  { id: "system", label: "Access & System", short: "System", Icon: Settings, mobile: true },
];

export function App() {
  const [auth, setAuth] = useState<AuthInfo | null>(null);
  const [signedOut, setSignedOut] = useState(false);
  const [status, setStatus] = useState<StatusResp | null>(null);
  const [cfg, setCfg] = useState<SettingsResp | null>(null);
  const [clientInfo, setClientInfo] = useState<ClientInfo | null>(null);
  const [backups, setBackups] = useState<BackupItem[]>([]);
  const [logs, setLogs] = useState<LogsResp | null>(null);
  const [tab, setTab] = useState<TabId>("cluster");
  const [expandedMap, setExpandedMap] = useState<string | null>("TheIsland");
  const [ratesScope, setRatesScope] = useState("cluster");
  const [ratesSearch, setRatesSearch] = useState("");
  const [cmdOpen, setCmdOpen] = useState(false);

  // Legacy password login fallback (hidden when disabled)
  const [loginName, setLoginName] = useState("");
  const [loginPw, setLoginPw] = useState("");

  // Background jobs (backups, updates, restarts) report when they finish, once.
  const runningJobs = useRef<Map<number, string> | null>(null);
  useEffect(() => {
    if (!status) return;
    const now = new Map(status.jobs.filter((j) => j.running).map((j) => [j.id, j.name] as const));
    const before = runningJobs.current;
    if (before) {
      for (const [id, name] of before) {
        if (now.has(id)) continue;
        const j = status.jobs.find((x) => x.id === id);
        if (j && !j.ok) toast.error(`${name} failed`, { description: j.log[j.log.length - 1] });
        else toast.success(`${name} finished`);
      }
    }
    runningJobs.current = now;
  }, [status]);

  const refreshStatus = useCallback(async () => {
    try {
      const s = await api<StatusResp>("/api/status");
      setStatus(s);
      setSignedOut(false);
    } catch (e) {
      if (e instanceof AuthRequiredError) {
        setSignedOut(true);
        const info = await fetch("/api/auth/info").then((r) => r.json()).catch(() => ({ cluster: "ARK", google: true, password: false }));
        setAuth(info);
      }
    }
  }, []);

  const refreshSettings = useCallback(async () => {
    try {
      const c = await api<SettingsResp>("/api/settings");
      setCfg(c);
    } catch {}
  }, []);

  const refreshBackups = useCallback(async () => {
    try {
      const b = await api<{ backups: BackupItem[] }>("/api/backups");
      setBackups(b.backups || []);
    } catch {}
  }, []);

  const refreshLogs = useCallback(async () => {
    try {
      const l = await api<LogsResp>("/api/logs");
      setLogs(l);
    } catch {}
  }, []);

  // Initial load
  useEffect(() => {
    refreshStatus();
    refreshSettings();
    api<ClientInfo>("/api/client/info").then(setClientInfo).catch(() => {});
    refreshBackups();
    refreshLogs();
  }, [refreshStatus, refreshSettings, refreshBackups, refreshLogs]);

  // Real-time Server-Sent Events (/api/events) with automatic reconnect & visibility pause.
  const tabRef = useRef<TabId>(tab);
  tabRef.current = tab;
  useEffect(() => {
    if (signedOut) return;
    let es: EventSource | null = null;
    let closed = false;
    const connect = () => {
      if (closed || document.hidden) return;
      es?.close();
      es = new EventSource("/api/events");
      es.addEventListener("status", () => {
        void refreshStatus();
        if (tabRef.current === "cluster" || tabRef.current === "system") void refreshLogs();
        if (tabRef.current === "players") void refreshBackups();
      });
      es.addEventListener("settings", () => {
        void refreshSettings();
        void refreshStatus();
      });
      es.addEventListener("tick", () => {
        if (document.hidden) return;
        void refreshStatus();
        if (tabRef.current === "cluster" || tabRef.current === "system") void refreshLogs();
      });
    };
    const onVis = () => {
      if (document.hidden) {
        es?.close();
        es = null;
      } else {
        void refreshStatus();
        connect();
      }
    };
    connect();
    document.addEventListener("visibilitychange", onVis);
    return () => {
      closed = true;
      document.removeEventListener("visibilitychange", onVis);
      es?.close();
    };
  }, [signedOut, refreshStatus, refreshSettings, refreshLogs, refreshBackups]);

  // Ctrl+K / Cmd+K shortcut
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "k") {
        e.preventDefault();
        setCmdOpen((v) => !v);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  // Sync URL hash lightly
  useEffect(() => {
    const h: string = window.location.hash.replace("#", "").split("/")[0];
    if (TABS.some((t) => t.id === h)) setTab(h as TabId);
    else if (h === "settings") setTab("rates");
    else if (h === "play") setTab("guide");
    else if (h === "maps") setTab("cluster");
    else if (h === "backups") setTab("players");
    else if (h === "activity") setTab("system");
  }, []);

  const switchTab = (next: TabId) => {
    setTab(next);
    window.history.replaceState(null, "", `#${next}`);
  };

  if (signedOut) {
    return (
      <div className="min-h-screen bg-bg flex items-center justify-center p-4">
        <Toaster theme="dark" position="bottom-right" richColors closeButton />
        <div className="w-full max-w-sm bg-surface border border-line rounded-xl p-6 space-y-5">
          <div className="flex items-center gap-3">
            <Diamond className="w-6 h-6 text-accent" />
            <div>
              <h1 className="text-base font-semibold text-fg">{auth?.cluster || "ARK"} cluster</h1>
              <p className="text-xs text-muted">Approved Google accounts only</p>
            </div>
          </div>

          {auth?.google !== false && (
            <a
              href="/auth/google"
              className={buttonClass("primary", "md", "w-full h-10 text-sm")}
            >
              <svg width="16" height="16" viewBox="0 0 48 48" aria-hidden="true">
                <path fill="#EA4335" d="M24 9.5c3.54 0 6.71 1.22 9.21 3.6l6.85-6.85C35.9 2.38 30.47 0 24 0 14.62 0 6.51 5.38 2.56 13.22l7.98 6.19C12.43 13.72 17.74 9.5 24 9.5z" />
                <path fill="#4285F4" d="M46.98 24.55c0-1.57-.15-3.09-.38-4.55H24v9.02h12.94c-.58 2.96-2.26 5.48-4.78 7.18l7.73 6c4.51-4.18 7.09-10.36 7.09-17.65z" />
                <path fill="#FBBC05" d="M10.53 28.59c-.48-1.45-.76-2.99-.76-4.59s.27-3.14.76-4.59l-7.98-6.19C.92 16.46 0 20.12 0 24c0 3.88.92 7.54 2.56 10.78l7.97-6.19z" />
                <path fill="#34A853" d="M24 48c6.48 0 11.93-2.13 15.89-5.81l-7.73-6c-2.15 1.45-4.92 2.3-8.16 2.3-6.26 0-11.57-4.22-13.47-9.91l-7.98 6.19C6.51 42.62 14.62 48 24 48z" />
              </svg>
              Continue with Google
            </a>
          )}

          {auth?.password && (
            <form
              onSubmit={async (e) => {
                e.preventDefault();
                try {
                  await post("/api/login", { name: loginName, password: loginPw });
                  setSignedOut(false);
                  await refreshStatus();
                  await refreshSettings();
                } catch (err) {
                  notify.err(err);
                }
              }}
              className="space-y-3 pt-3 border-t border-line"
            >
              <Input value={loginName} onChange={(e) => setLoginName(e.target.value)} placeholder="Your name" required />
              <Input type="password" value={loginPw} onChange={(e) => setLoginPw(e.target.value)} placeholder="Password" required />
              <button type="submit" className={buttonClass("secondary", "md", "w-full")}>
                Sign in
              </button>
            </form>
          )}
        </div>
      </div>
    );
  }

  const runningCount = status?.maps.filter((m) => m.state !== "stopped").length || 0;
  const playerCount = status?.maps.reduce((a, m) => a + m.players.length, 0) || 0;

  return (
    <div className="min-h-screen bg-bg text-fg flex flex-col md:flex-row">
      <Toaster
        theme="dark"
        position="bottom-right"
        richColors
        closeButton
        mobileOffset={{ bottom: 72 }}
        toastOptions={{ style: { fontSize: "13px" } }}
      />

      {/* Desktop left rail */}
      <aside className="hidden md:flex md:flex-col w-56 shrink-0 border-r border-line bg-surface-2 sticky top-0 h-screen p-3">
        <div className="flex items-center gap-2.5 px-2 py-1.5 mb-3">
          <Diamond className="w-4 h-4 text-accent shrink-0" />
          <div className="min-w-0">
            <div className="text-sm font-semibold text-fg truncate">{status?.join.name || "ARK"}</div>
            {status && (
              <div className="text-xs text-subtle truncate">
                {status.me.name} · {status.me.owner ? "owner" : "friend"}
              </div>
            )}
          </div>
        </div>

        <button
          type="button"
          onClick={() => setCmdOpen(true)}
          className="mb-3 h-8 px-2.5 rounded-md border border-line-strong bg-bg flex items-center justify-between text-xs text-subtle hover:text-fg-2"
        >
          <span className="inline-flex items-center gap-1.5">
            <Search className="w-3.5 h-3.5" />
            Search
          </span>
          <kbd className="font-mono text-[10px] px-1 rounded border border-line-strong">Ctrl K</kbd>
        </button>

        <nav className="space-y-0.5 flex-1">
          {TABS.map(({ id, label, Icon }) => {
            const active = tab === id;
            const badge =
              id === "cluster" && runningCount
                ? `${runningCount}`
                : id === "mods" && cfg?.mods.length
                  ? `${cfg.mods.length}`
                  : id === "players" && playerCount
                    ? `${playerCount}`
                    : "";
            return (
              <button
                key={id}
                type="button"
                onClick={() => switchTab(id)}
                aria-current={active ? "page" : undefined}
                className={`w-full h-8 px-2.5 rounded-md flex items-center justify-between text-[13px] transition-colors ${
                  active ? "bg-hover text-fg font-medium" : "text-muted hover:text-fg hover:bg-hover/60"
                }`}
              >
                <span className="inline-flex items-center gap-2">
                  <Icon className={`w-4 h-4 ${active ? "text-accent" : ""}`} />
                  {label}
                </span>
                {badge && <span className="text-xs text-subtle">{badge}</span>}
              </button>
            );
          })}
        </nav>

        <button
          type="button"
          onClick={async () => {
            await post("/api/logout").catch(() => {});
            setSignedOut(true);
          }}
          className="mt-auto h-8 px-2.5 rounded-md flex items-center gap-2 text-xs text-subtle hover:text-fg hover:bg-hover"
        >
          <LogOut className="w-3.5 h-3.5" />
          Sign out
        </button>
      </aside>

      {/* Mobile header */}
      <header className="md:hidden sticky top-0 z-30 bg-surface-2/95 backdrop-blur border-b border-line px-4 py-2.5 flex items-center justify-between gap-2">
        <div className="flex items-center gap-2 min-w-0">
          <Diamond className="w-4 h-4 text-accent shrink-0" />
          <span className="font-semibold text-sm text-fg truncate">{status?.join.name || "ARK"}</span>
        </div>
        <div className="flex items-center gap-1">
          <button
            type="button"
            onClick={() => switchTab("guide")}
            className={buttonClass(tab === "guide" ? "secondary" : "ghost", "sm")}
          >
            <BookOpen className="w-3.5 h-3.5" />
            How to join
          </button>
          <button
            type="button"
            onClick={() => setCmdOpen(true)}
            className={buttonClass("ghost", "icon", "h-8 w-8")}
            aria-label="Search"
          >
            <Search className="w-4 h-4" />
          </button>
        </div>
      </header>

      <main className="flex-1 min-w-0 px-4 py-4 md:px-8 md:py-6 pb-28 md:pb-20 max-w-5xl w-full mx-auto">
        {status && (
          <h1 className="hidden md:block text-lg font-semibold text-fg mb-4">{TABS.find((t) => t.id === tab)?.label}</h1>
        )}
        {!status ? (
          <div className="text-xs text-muted py-12 text-center">Connecting to the cluster…</div>
        ) : tab === "cluster" ? (
          <ClusterView
            status={status}
            cfg={cfg}
            clientInfo={clientInfo}
            logs={logs}
            onRefresh={refreshStatus}
            onRefreshSettings={refreshSettings}
            expandedMap={expandedMap}
            setExpandedMap={setExpandedMap}
            onJumpMapOverrides={(m) => {
              setRatesScope(m);
              switchTab("rates");
            }}
          />
        ) : tab === "guide" ? (
          <GuideView status={status} clientInfo={clientInfo} onJumpTab={(t) => switchTab(t)} />
        ) : tab === "rates" && cfg ? (
          <RatesView
            key={`${ratesScope}:${ratesSearch}`}
            cfg={cfg}
            owner={status.me.owner}
            initialScope={ratesScope}
            initialSearch={ratesSearch}
            onRefreshSettings={refreshSettings}
          />
        ) : tab === "mods" && cfg ? (
          <ModsView cfg={cfg} owner={status.me.owner} onRefreshSettings={refreshSettings} />
        ) : tab === "players" ? (
          <PlayersBackupsView status={status} backups={backups} onRefresh={refreshStatus} onRefreshBackups={refreshBackups} />
        ) : tab === "system" && cfg ? (
          <SystemView status={status} cfg={cfg} logs={logs} onRefresh={refreshStatus} onRefreshSettings={refreshSettings} />
        ) : null}
      </main>

      {/* Mobile bottom tab bar */}
      <nav className="md:hidden fixed bottom-0 left-0 right-0 z-30 bg-surface-2 border-t border-line grid grid-cols-5 pb-[env(safe-area-inset-bottom)]">
        {TABS.filter((t) => t.mobile).map(({ id, short, Icon }) => {
          const active = tab === id;
          return (
            <button
              key={id}
              type="button"
              onClick={() => switchTab(id)}
              className={`h-14 flex flex-col items-center justify-center gap-1 text-[11px] ${active ? "text-fg" : "text-subtle"}`}
            >
              <Icon className={`w-[18px] h-[18px] ${active ? "text-accent" : ""}`} />
              {short}
            </button>
          );
        })}
      </nav>

      <CommandPalette
        open={cmdOpen}
        onClose={() => setCmdOpen(false)}
        maps={status?.maps || []}
        catalog={cfg?.catalog || []}
        onJumpMap={(m) => {
          setExpandedMap(m);
          switchTab("cluster");
        }}
        onJumpSetting={(name) => {
          setRatesScope("cluster");
          setRatesSearch(name);
          switchTab("rates");
        }}
        onApplyPreset={(presetId) => {
          const p = PRESETS.find((x) => x.id === presetId);
          if (!p) return;
          void track(
            `Applying ${p.name}…`,
            async () => {
              const r = await putSettings<{ note: string }>({ settings: p.values });
              await refreshSettings();
              return r;
            },
            (r) => ({ title: `Applied ${p.name}`, description: r.note }),
          );
        }}
        onQuickCmd={(cmd) => void track(`Running ${cmd}…`, () => post("/api/console", { text: cmd }), `Ran ${cmd}`)}
      />
    </div>
  );
}
