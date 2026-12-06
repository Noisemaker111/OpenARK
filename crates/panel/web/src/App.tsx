import { useCallback, useEffect, useState } from "react";
import {
  Server,
  SlidersHorizontal,
  Boxes,
  Users,
  Settings,
  Search,
  LogOut,
  Diamond,
} from "lucide-react";
import type { AuthInfo, BackupItem, ClientInfo, LogsResp, SettingsResp, StatusResp } from "./lib/types";
import { AuthRequiredError, api, post, putSettings } from "./lib/api";
import { PRESETS } from "./lib/arkData";
import { CommandPalette } from "./components/CommandPalette";
import { ClusterView } from "./views/ClusterView";
import { RatesView } from "./views/RatesView";
import { ModsView } from "./views/ModsView";
import { PlayersBackupsView } from "./views/PlayersBackupsView";
import { SystemView } from "./views/SystemView";

type TabId = "cluster" | "rates" | "mods" | "players" | "system";

const TABS: Array<{ id: TabId; label: string; short: string; Icon: typeof Server }> = [
  { id: "cluster", label: "Cluster", short: "Maps", Icon: Server },
  { id: "rates", label: "Rates & Rules", short: "Rates", Icon: SlidersHorizontal },
  { id: "mods", label: "Mods", short: "Mods", Icon: Boxes },
  { id: "players", label: "Players & Backups", short: "Players", Icon: Users },
  { id: "system", label: "Access & System", short: "System", Icon: Settings },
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
  const [toast, setToast] = useState<{ text: string; bad?: boolean } | null>(null);

  // Legacy password login fallback (hidden when disabled)
  const [loginName, setLoginName] = useState("");
  const [loginPw, setLoginPw] = useState("");

  const showToast = useCallback((text: string, bad?: boolean) => {
    setToast({ text, bad });
  }, []);

  useEffect(() => {
    if (!toast) return;
    const id = setTimeout(() => setToast(null), toast.bad ? 6000 : 3500);
    return () => clearTimeout(id);
  }, [toast]);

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

  // Lightweight background refresh (React diffs only changed nodes, never wipes focus/inputs)
  useEffect(() => {
    if (signedOut) return;
    const id = setInterval(() => {
      if (document.hidden) return;
      refreshStatus();
      if (tab === "cluster" || tab === "system") refreshLogs();
      if (tab === "players") refreshBackups();
    }, 4000);
    return () => clearInterval(id);
  }, [signedOut, tab, refreshStatus, refreshLogs, refreshBackups]);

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
    else if (h === "maps" || h === "play") setTab("cluster");
    else if (h === "backups") setTab("players");
    else if (h === "activity") setTab("system");
  }, []);

  const switchTab = (next: TabId) => {
    setTab(next);
    window.history.replaceState(null, "", `#${next}`);
  };

  if (signedOut) {
    return (
      <div className="min-h-screen bg-[#090c10] flex items-center justify-center p-4">
        <div className="w-full max-w-sm bg-[#10151c] border border-[#212b38] rounded-xl p-6 space-y-5">
          <div className="flex items-center gap-3">
            <div className="w-10 h-10 rounded-lg bg-cyan-400/10 border border-cyan-400/40 flex items-center justify-center">
              <Diamond className="w-5 h-5 text-cyan-400" />
            </div>
            <div>
              <h1 className="text-base font-semibold text-[#e6edf3]">{auth?.cluster || "ARK"} Cluster</h1>
              <p className="text-xs text-[#6d7e93]">Approved Google accounts only</p>
            </div>
          </div>

          {auth?.google !== false && (
            <a
              href="/auth/google"
              className="w-full flex items-center justify-center gap-2.5 px-4 py-2.5 rounded-lg bg-[#e6edf3] text-[#090c10] font-semibold text-sm hover:bg-white transition-colors"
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
                } catch (err: any) {
                  showToast(err.message, true);
                }
              }}
              className="space-y-3 pt-3 border-t border-[#1c2531]"
            >
              <input
                value={loginName}
                onChange={(e) => setLoginName(e.target.value)}
                placeholder="Your name"
                className="w-full bg-[#090c10] border border-[#263242] rounded-md px-3 py-2 text-xs text-[#e6edf3]"
                required
              />
              <input
                type="password"
                value={loginPw}
                onChange={(e) => setLoginPw(e.target.value)}
                placeholder="Password"
                className="w-full bg-[#090c10] border border-[#263242] rounded-md px-3 py-2 text-xs text-[#e6edf3]"
                required
              />
              <button type="submit" className="w-full py-2 rounded-md bg-cyan-400 text-[#090c10] font-semibold text-xs">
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
    <div className="min-h-screen bg-[#090c10] text-[#e6edf3] flex flex-col md:flex-row">
      {/* Toast */}
      {toast && (
        <div
          role="status"
          className={`fixed top-3 left-1/2 -translate-x-1/2 z-50 px-3.5 py-2 rounded-md border text-xs font-medium shadow-2xl max-w-[92vw] ${
            toast.bad
              ? "bg-red-950/95 border-red-500/60 text-red-100"
              : "bg-[#131a24] border-cyan-400/50 text-[#e6edf3]"
          }`}
        >
          {toast.text}
        </div>
      )}

      {/* Compact Pyrodactyl Left Rail (Desktop) */}
      <aside className="hidden md:flex md:flex-col w-56 shrink-0 border-r border-[#1a222d] bg-[#0b0f14] sticky top-0 h-screen p-3">
        <div className="flex items-center gap-2.5 px-2 py-1.5 mb-2">
          <div className="w-7 h-7 rounded-md bg-cyan-400/10 border border-cyan-400/40 flex items-center justify-center shrink-0">
            <Diamond className="w-3.5 h-3.5 text-cyan-400" />
          </div>
          <div className="min-w-0">
            <div className="text-sm font-semibold text-[#e6edf3] truncate">{status?.join.name || "ARK"}</div>
            {status && (
              <div className="text-[11px] text-[#6d7e93] truncate">
                {status.me.name} · {status.me.owner ? "owner" : "friend"}
              </div>
            )}
          </div>
        </div>

        <button
          type="button"
          onClick={() => setCmdOpen(true)}
          className="mb-3 px-2.5 py-1.5 rounded-md border border-[#1f2936] bg-[#10151c] flex items-center justify-between text-xs text-[#6d7e93] hover:text-[#cdd7e3] hover:border-[#2e3b4d]"
        >
          <span className="inline-flex items-center gap-1.5">
            <Search className="w-3.5 h-3.5" />
            Quick jump…
          </span>
          <kbd className="font-mono text-[10px] px-1 py-0.5 rounded bg-[#090c10] border border-[#232d39]">⌘K</kbd>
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
                className={`w-full px-2.5 py-2 rounded-md flex items-center justify-between text-xs font-medium transition-colors ${
                  active
                    ? "bg-cyan-400/12 text-cyan-300 border border-cyan-400/30"
                    : "text-[#8b99ab] hover:text-[#e6edf3] hover:bg-[#131a23] border border-transparent"
                }`}
              >
                <span className="inline-flex items-center gap-2">
                  <Icon className="w-4 h-4" />
                  {label}
                </span>
                {badge && <span className="font-mono text-[11px] opacity-80">{badge}</span>}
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
          className="mt-auto px-2.5 py-2 rounded-md flex items-center gap-2 text-xs text-[#6d7e93] hover:text-[#e6edf3] hover:bg-[#131a23]"
        >
          <LogOut className="w-3.5 h-3.5" />
          Sign out
        </button>
      </aside>

      {/* Mobile Top Header */}
      <header className="md:hidden sticky top-0 z-30 bg-[#0b0f14]/95 backdrop-blur border-b border-[#1a222d] px-3.5 py-2.5 flex items-center justify-between gap-2">
        <div className="flex items-center gap-2 min-w-0">
          <div className="w-6 h-6 rounded bg-cyan-400/10 border border-cyan-400/40 flex items-center justify-center shrink-0">
            <Diamond className="w-3 h-3 text-cyan-400" />
          </div>
          <span className="font-semibold text-sm text-[#e6edf3] truncate">{status?.join.name || "ARK"}</span>
          {status && (
            <span className="text-[11px] font-mono text-[#6d7e93] truncate">· {status.me.name}</span>
          )}
        </div>
        <button
          type="button"
          onClick={() => setCmdOpen(true)}
          className="p-1.5 rounded-md border border-[#1f2936] bg-[#10151c] text-[#8b99ab]"
          aria-label="Quick search"
        >
          <Search className="w-4 h-4" />
        </button>
      </header>

      {/* Main Content */}
      <main className="flex-1 min-w-0 px-3.5 py-4 md:px-6 md:py-5 pb-24 md:pb-16 max-w-5xl w-full mx-auto">
        {!status ? (
          <div className="text-xs font-mono text-[#6d7e93] py-12 text-center">Connecting to cluster…</div>
        ) : tab === "cluster" ? (
          <ClusterView
            status={status}
            cfg={cfg}
            clientInfo={clientInfo}
            logs={logs}
            onRefresh={refreshStatus}
            onRefreshSettings={refreshSettings}
            onToast={showToast}
            expandedMap={expandedMap}
            setExpandedMap={setExpandedMap}
            onJumpMapOverrides={(m) => {
              setRatesScope(m);
              switchTab("rates");
            }}
          />
        ) : tab === "rates" && cfg ? (
          <RatesView
            key={`${ratesScope}:${ratesSearch}`}
            cfg={cfg}
            owner={status.me.owner}
            initialScope={ratesScope}
            initialSearch={ratesSearch}
            onRefreshSettings={refreshSettings}
            onToast={showToast}
          />
        ) : tab === "mods" && cfg ? (
          <ModsView
            cfg={cfg}
            owner={status.me.owner}
            onRefreshSettings={refreshSettings}
            onToast={showToast}
          />
        ) : tab === "players" ? (
          <PlayersBackupsView
            status={status}
            backups={backups}
            onRefresh={refreshStatus}
            onRefreshBackups={refreshBackups}
            onToast={showToast}
          />
        ) : tab === "system" && cfg ? (
          <SystemView
            status={status}
            cfg={cfg}
            logs={logs}
            onRefresh={refreshStatus}
            onRefreshSettings={refreshSettings}
            onToast={showToast}
          />
        ) : null}
      </main>

      {/* Mobile Bottom 5-Tab Bar */}
      <nav className="md:hidden fixed bottom-0 left-0 right-0 z-30 bg-[#0b0f14] border-t border-[#1a222d] grid grid-cols-5">
        {TABS.map(({ id, short, Icon }) => {
          const active = tab === id;
          return (
            <button
              key={id}
              type="button"
              onClick={() => switchTab(id)}
              className={`py-2 flex flex-col items-center gap-0.5 text-[10px] font-medium ${
                active ? "text-cyan-300" : "text-[#6d7e93]"
              }`}
            >
              <Icon className="w-4 h-4" />
              {short}
            </button>
          );
        })}
      </nav>

      {/* Ctrl+K Command Palette */}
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
        onApplyPreset={async (presetId) => {
          const p = PRESETS.find((x) => x.id === presetId);
          if (!p) return;
          try {
            const r = await putSettings<{ note: string }>({ settings: p.values });
            await refreshSettings();
            showToast(`Applied ${p.name} — ${r.note}`);
          } catch (e: any) {
            showToast(e.message, true);
          }
        }}
        onQuickCmd={async (cmd) => {
          try {
            await post("/api/console", { text: cmd });
            showToast(`Ran ${cmd}`);
          } catch (e: any) {
            showToast(e.message, true);
          }
        }}
      />
    </div>
  );
}
