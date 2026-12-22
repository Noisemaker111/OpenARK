import { useCallback, useEffect, useRef, useState } from "react";
import { Toaster, toast } from "sonner";
import type {
  AuthInfo,
  BackupItem,
  ClientInfo,
  HubOverviewResp,
  LogsResp,
  MeResp,
  SettingsResp,
  StatusResp,
} from "./lib/types";
import { AuthRequiredError, api, post, putSettings } from "./lib/api";
import { pickPrimaryMap } from "./lib/format";
import { notify, track } from "./lib/notify";
import { SITE_NAME } from "./lib/brand";
import { canManage, isOwner } from "./lib/roles";
import { ARK_TABS, SERVER_TABS, parseLocation, type ArkTabId, type Scope } from "./lib/routes";
import { Input, Select, buttonClass } from "./components/ui";
import { PRESETS } from "./lib/arkData";
import { CommandPalette } from "./components/CommandPalette";
import { ClusterView } from "./views/ClusterView";
import { DinosView } from "./views/DinosView";
import { RatesView } from "./views/RatesView";
import { ModsView } from "./views/ModsView";
import { PlayersBackupsView } from "./views/PlayersBackupsView";
import { SystemView } from "./views/SystemView";
import { GuideView } from "./views/GuideView";
import { PerformanceView } from "./views/PerformanceView";
import { AnalyticsView } from "./views/AnalyticsView";
import { LiveTruthView } from "./views/LiveTruthView";
import { PlayView } from "./views/PlayView";
import { HubAccessView } from "./views/HubAccessView";
import { GamesView } from "./views/GamesView";
import { ServerRequests } from "./components/ServerRequests";
import { GAMES, type Rent } from "./lib/rent";
import { GameServerView, type GameServerTab } from "./views/GameServerView";

export function App() {
  const initial = parseLocation();
  const [scope, setScope] = useState<Scope>(initial.scope);
  const [tab, setTab] = useState<ArkTabId>(initial.arkTab);
  const [serverTab, setServerTab] = useState<GameServerTab>(initial.serverTab);

  const [auth, setAuth] = useState<AuthInfo | null>(null);
  const [signedOut, setSignedOut] = useState(false);
  // Present only while sign-ups are open. A visitor is someone with an account and no server.
  const [rent, setRent] = useState<Rent | null>(null);
  const [status, setStatus] = useState<StatusResp | null>(null);
  const [hub, setHub] = useState<HubOverviewResp | null>(null);
  const [cfg, setCfg] = useState<SettingsResp | null>(null);
  const [clientInfo, setClientInfo] = useState<ClientInfo | null>(null);
  const [backups, setBackups] = useState<BackupItem[]>([]);
  const [logs, setLogs] = useState<LogsResp | null>(null);
  const [expandedMap, setExpandedMap] = useState<string | null>(null);
  const expandedInit = useRef(false);
  const [ratesScope, setRatesScope] = useState("cluster");
  const [ratesSearch, setRatesSearch] = useState("");
  const [cmdOpen, setCmdOpen] = useState(false);
  const [liveTruthTick, setLiveTruthTick] = useState(0);

  // Legacy password login fallback (hidden when disabled)
  const [loginName, setLoginName] = useState("");
  const [loginPw, setLoginPw] = useState("");

  // Sync browser back/forward navigation
  useEffect(() => {
    const onPop = () => {
      const next = parseLocation();
      setScope(next.scope);
      setTab(next.arkTab);
      setServerTab(next.serverTab);
    };
    window.addEventListener("popstate", onPop);
    return () => window.removeEventListener("popstate", onPop);
  }, []);

  const goHub = () => {
    setScope({ kind: "hub" });
    window.history.pushState(null, "", "/");
  };

  const goAccess = () => {
    setScope({ kind: "access" });
    void refreshRent();
    window.history.pushState(null, "", "/access");
  };

  const goGames = () => {
    setScope({ kind: "games" });
    window.history.pushState(null, "", "/games");
  };

  const goArk = (nextTab: ArkTabId = "cluster") => {
    setScope({ kind: "ark" });
    setTab(nextTab);
    window.history.pushState(null, "", `/ark#${nextTab}`);
  };

  const goServer = (id: string, nextTab: GameServerTab = "console") => {
    setScope({ kind: "server", id });
    setServerTab(nextTab);
    window.history.pushState(null, "", `/server/${id}#${nextTab}`);
  };

  const switchArkTab = (next: ArkTabId) => {
    setTab(next);
    window.history.replaceState(null, "", `/ark#${next}`);
  };

  const switchServerTab = (next: GameServerTab) => {
    if (scope.kind !== "server") return;
    setServerTab(next);
    window.history.replaceState(null, "", `/server/${scope.id}#${next}`);
  };

  // Initialize default expanded map once status arrives (without fighting manual collapse).
  useEffect(() => {
    if (!status || expandedInit.current) return;
    expandedInit.current = true;
    setExpandedMap((cur) => cur ?? pickPrimaryMap(status.maps)?.map ?? null);
  }, [status]);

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

  const refreshRent = useCallback(async () => {
    setRent(await api<Rent>("/api/rent").catch(() => null));
  }, []);

  const signOut = async () => {
    await post("/api/logout").catch(() => {});
    setRent(null);
    setSignedOut(true);
    setAuth(await api<AuthInfo>("/api/auth/info").catch(() => null));
  };

  const refreshStatus = useCallback(async () => {
    try {
      const s = await api<StatusResp>("/api/status");
      setStatus(s);
      setSignedOut(false);
    } catch (e) {
      if (!(e instanceof AuthRequiredError)) {
        const me = await api<MeResp>("/api/me").catch(() => null);
        if (me && !me.ark) {
          setStatus({
            me: { name: me.name, owner: false, console: false, role: me.role, grants: me.grants, manage: false, own: me.own, ark: false },
            installed: false,
            join: { name: "", password: "", host: "", query_port: 0 },
            maps: [],
            jobs: [],
          } as unknown as StatusResp);
        }
      } else {
        setSignedOut(true);
        const info = await fetch("/api/auth/info")
          .then((r) => r.json())
          .catch(() => ({ cluster: SITE_NAME, google: true, password: false }));
        setAuth(info);
      }
    }
  }, []);

  const refreshHub = useCallback(async () => {
    try {
      const h = await api<HubOverviewResp>("/api/hub/overview");
      setHub(h);
    } catch {}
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

  const refreshClientInfo = useCallback(async () => {
    try {
      const ci = await api<ClientInfo>("/api/client/info");
      setClientInfo(ci);
    } catch {}
  }, []);

  // Initial load
  useEffect(() => {
    void refreshStatus();
    void refreshRent();
    void refreshHub();
    void refreshSettings();
    void refreshClientInfo();
    void refreshBackups();
    void refreshLogs();
  }, [refreshStatus, refreshRent, refreshHub, refreshSettings, refreshClientInfo, refreshBackups, refreshLogs]);

  // Real-time Server-Sent Events (/api/events) with automatic reconnect & visibility pause.
  const tabRef = useRef<ArkTabId>(tab);
  tabRef.current = tab;
  const scopeRef = useRef<Scope>(scope);
  scopeRef.current = scope;

  const visitor = rent?.visitor === true;
  useEffect(() => {
    if (signedOut || visitor) return;
    let es: EventSource | null = null;
    let closed = false;
    const connect = () => {
      if (closed || document.hidden) return;
      es?.close();
      es = new EventSource("/api/events");
      es.addEventListener("status", () => {
        void refreshStatus();
        if (scopeRef.current.kind === "hub") void refreshHub();
        if (scopeRef.current.kind === "ark" && (tabRef.current === "cluster" || tabRef.current === "system")) {
          void refreshLogs();
        }
        if (scopeRef.current.kind === "ark" && (tabRef.current === "cluster" || tabRef.current === "guide" || tabRef.current === "system")) {
          void refreshClientInfo();
        }
        if (scopeRef.current.kind === "ark" && tabRef.current === "players") void refreshBackups();
      });
      es.addEventListener("settings", () => {
        void refreshSettings();
        void refreshStatus();
        setLiveTruthTick((n) => n + 1);
      });
      es.addEventListener("live_truth", () => {
        setLiveTruthTick((n) => n + 1);
      });
      es.addEventListener("tick", () => {
        if (document.hidden) return;
        void refreshStatus();
        if (scopeRef.current.kind === "hub") void refreshHub();
        if (scopeRef.current.kind === "ark" && (tabRef.current === "cluster" || tabRef.current === "system")) {
          void refreshLogs();
        }
        if (scopeRef.current.kind === "ark" && (tabRef.current === "cluster" || tabRef.current === "guide" || tabRef.current === "system")) {
          void refreshClientInfo();
        }
      });
    };
    const onVis = () => {
      if (document.hidden) {
        es?.close();
        es = null;
      } else {
        void refreshStatus();
        if (scopeRef.current.kind === "hub") void refreshHub();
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
  }, [signedOut, visitor, refreshStatus, refreshHub, refreshSettings, refreshClientInfo, refreshLogs, refreshBackups]);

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

  if (rent?.visitor) {
    return (
      <div className="min-h-screen bg-bg text-fg">
        <Toaster theme="dark" position="bottom-right" richColors closeButton toastOptions={{ style: { fontSize: "14px" } }} />
        <header className="sticky top-0 z-30 flex h-14 items-center gap-4 bg-bg px-4 md:px-10">
          <span className="text-lg font-extrabold">{SITE_NAME}</span>
          <span className="ml-auto hidden text-sm text-muted sm:inline">{rent.name}</span>
          <button type="button" onClick={() => void signOut()} className="ml-auto text-sm text-muted hover:text-fg sm:ml-0">
            Sign out
          </button>
        </header>
        <main>
          <GamesView rent={rent} onRefresh={refreshRent} />
        </main>
      </div>
    );
  }

  if (signedOut) {
    return (
      <div className="min-h-screen bg-bg bg-cover bg-center flex items-center justify-center p-4" style={{ backgroundImage: "url(/art/TheIsland.jpg)" }}>
        <Toaster theme="dark" position="bottom-right" richColors closeButton />
        <div className="w-full max-w-sm bg-bg/95 rounded-sm p-7 space-y-5">
          <div className="flex items-center gap-3">
            <div>
              <h1 className="text-2xl font-extrabold text-fg">{SITE_NAME}</h1>
              <p className="text-xs text-muted">{auth?.signups ? "Your own game server. Sign in or make an account." : "Approved Google accounts only"}</p>
            </div>
          </div>

          {auth?.google !== false && (
            <a href="/auth/google" className={buttonClass("primary", "md", "w-full h-10 text-sm")}>
              <svg width="16" height="16" viewBox="0 0 48 48" aria-hidden="true">
                <path fill="#EA4335" d="M24 9.5c3.54 0 6.71 1.22 9.21 3.6l6.85-6.85C35.9 2.38 30.47 0 24 0 14.62 0 6.51 5.38 2.56 13.22l7.98 6.19C12.43 13.72 17.74 9.5 24 9.5z" />
                <path fill="#4285F4" d="M46.98 24.55c0-1.57-.15-3.09-.38-4.55H24v9.02h12.94c-.58 2.96-2.26 5.48-4.78 7.18l7.73 6c4.51-4.18 7.09-10.36 7.09-17.65z" />
                <path fill="#FBBC05" d="M10.53 28.59c-.48-1.45-.76-2.99-.76-4.59s.27-3.14.76-4.59l-7.98-6.19C.92 16.46 0 20.12 0 24c0 3.88.92 7.54 2.56 10.78l7.97-6.19z" />
                <path fill="#34A853" d="M24 48c6.48 0 11.93-2.13 15.89-5.81l-7.73-6c-2.15 1.45-4.92 2.3-8.16 2.3-6.26 0-11.57-4.22-13.47-9.91l-7.98 6.19C6.51 42.62 14.62 48 24 48z" />
              </svg>
              Continue with Google
            </a>
          )}

          {auth?.signups && (
            <div className="grid grid-cols-4 gap-1">
              {GAMES.slice(0, 8).map((g) => (
                <img key={g.id} src={`/art/${g.art}-s.jpg`} alt={g.name} title={g.name} className="aspect-[460/215] w-full object-cover" />
              ))}
            </div>
          )}

          {auth?.test_signup && (
            <form
              onSubmit={async (e) => {
                e.preventDefault();
                try {
                  await post("/api/rent/test-signup", { name: loginName, email: loginPw });
                  await refreshRent();
                } catch (err) {
                  notify.err(err);
                }
              }}
              className="space-y-3 border-t border-line pt-3"
            >
              <p className="text-xs text-muted">Test sign-up (this copy only)</p>
              <Input value={loginName} onChange={(e) => setLoginName(e.target.value)} placeholder="Test name" aria-label="Test name" required />
              <Input type="email" value={loginPw} onChange={(e) => setLoginPw(e.target.value)} placeholder="Test email" aria-label="Test email" required />
              <button type="submit" className={buttonClass("secondary", "md", "w-full")}>
                Sign up
              </button>
            </form>
          )}

          {auth?.password && (
            <form
              onSubmit={async (e) => {
                e.preventDefault();
                try {
                  await post("/api/login", { name: loginName, password: loginPw });
                  setSignedOut(false);
                  await refreshStatus();
                  await refreshHub();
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

  const activePelicanServer =
    scope.kind === "server" ? hub?.servers.find((s) => s.identifier === scope.id) || null : null;
  const hasArk = status?.me.ark !== false;
  const at = (t: ArkTabId) => scope.kind === "ark" && tab === t;
  const MAIN: Array<{ label: string; on: boolean; go: () => void }> = [
    { label: "Play", on: scope.kind === "hub" || scope.kind === "server", go: goHub },
    ...(hasArk
      ? ([["players", "Players"], ["rates", "Settings"], ["mods", "Mods"], ["backups", "Backups"]] as const).map(([id, label]) => ({
          label,
          on: at(id),
          go: () => goArk(id),
        }))
      : []),
    ...(rent ? [{ label: "Games", on: scope.kind === "games", go: goGames }] : []),
    { label: rent?.all?.length ? `People (${rent.all.length})` : "People", on: scope.kind === "access", go: goAccess },
  ];
  const more = hasArk ? ARK_TABS.filter((t) => !["players", "rates", "mods", "backups"].includes(t.id)) : [];

  return (
    <div className="min-h-screen bg-bg text-fg">
      <Toaster theme="dark" position="bottom-right" richColors closeButton toastOptions={{ style: { fontSize: "14px" } }} />

      <header className="sticky top-0 z-30 bg-bg">
        <div className="flex flex-wrap items-center gap-x-8 px-4 md:h-14 md:flex-nowrap md:px-10">
          <button type="button" onClick={goHub} className="flex h-12 items-center text-lg font-extrabold text-fg md:h-14">
            {SITE_NAME}
          </button>
          <nav aria-label="Pages" className="order-3 -mx-4 flex w-[calc(100%+2rem)] flex-wrap px-2 md:order-none md:mx-0 md:w-auto md:flex-nowrap md:px-0">
            {MAIN.map((n) => (
              <button
                key={n.label}
                type="button"
                aria-current={n.on ? "page" : undefined}
                onClick={n.go}
                className={`h-10 shrink-0 border-b-[3px] px-2.5 text-[15px] font-semibold md:h-14 md:px-3 ${n.on ? "border-accent text-fg" : "border-transparent text-muted hover:text-fg"}`}
              >
                {n.label}
              </button>
            ))}
            {more.length > 0 && (
              <Select
                aria-label="More tools"
                value={more.some((t) => at(t.id)) ? tab : ""}
                onChange={(e) => goArk(e.target.value as ArkTabId)}
                className="ml-1 w-32 shrink-0 self-center"
              >
                <option value="" disabled>
                  More
                </option>
                {more.map((t) => (
                  <option key={t.id} value={t.id}>
                    {t.label}
                  </option>
                ))}
              </Select>
            )}
          </nav>
          <div className="ml-auto flex items-center gap-3 text-sm text-muted">
            <span className="hidden sm:inline">
              {status?.me.name} · {status?.me.role}
            </span>
            <button
              type="button"
              onClick={() => void signOut()}
              className="hover:text-fg"
            >
              Sign out
            </button>
          </div>
        </div>
        {scope.kind === "server" && (
          <nav aria-label="This server" className="no-scrollbar flex gap-1 overflow-x-auto border-t border-line px-2 md:px-8">
            <span className="self-center px-2 text-sm font-bold text-fg">{activePelicanServer?.name || "Game server"}</span>
            {SERVER_TABS.map(({ id, label }) => (
              <button
                key={id}
                type="button"
                onClick={() => switchServerTab(id)}
                className={`h-10 shrink-0 border-b-2 px-3 text-sm ${serverTab === id ? "border-accent text-fg" : "border-transparent text-muted hover:text-fg"}`}
              >
                {label}
              </button>
            ))}
          </nav>
        )}
      </header>

      <main className={scope.kind === "hub" || scope.kind === "games" ? "" : `mx-auto w-full px-4 pb-24 md:px-10 ${scope.kind === "ark" && tab === "rates" ? "max-w-[84rem] pt-0" : "max-w-6xl pt-5 md:pt-8"}`}>
        {!status ? (
          <div className="text-xs text-muted py-12 text-center">Connecting to your servers…</div>
        ) : scope.kind === "hub" || (scope.kind === "ark" && !hasArk) ? (
          <PlayView
            status={status}
            cfg={cfg}
            hub={hub}
            logs={logs}
            selected={expandedMap}
            onSelect={setExpandedMap}
            onRefresh={refreshStatus}
            onRefreshHub={refreshHub}
            onOpenServer={(id) => goServer(id, "console")}
            onOpenSettings={(m) => {
              setRatesScope(m);
              goArk("rates");
            }}
            onOpenPeople={goAccess}
          />
        ) : scope.kind === "games" ? (
          rent ? <GamesView rent={rent} onRefresh={refreshRent} /> : <p className="py-12 text-center text-muted">Sign-ups aren't open.</p>
        ) : scope.kind === "access" ? (
          <>
          {rent?.all && <ServerRequests asks={rent.all} onRefresh={refreshRent} />}
          <HubAccessView
            hub={hub}
            ark={status.me.ark !== false}
            arkName={status.join.name || "ARK cluster"}
            onOpenServerWhitelist={(id) => goServer(id, "whitelist")}
            onRefreshSettings={refreshSettings}
          />
          </>
        ) : scope.kind === "server" ? (
          <GameServerView
            key={scope.id}
            identifier={scope.id}
            tab={serverTab}
            owner={isOwner(status.me, scope.id)}
            manage={canManage(status.me, scope.id)}
            onDeleted={goHub}
            onRefreshHub={refreshHub}
          />
        ) : (
          <>
            {tab !== "rates" && <h1 className="mb-5 text-3xl font-extrabold text-fg">{ARK_TABS.find((t) => t.id === tab)?.label}</h1>}
            {tab === "cluster" ? (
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
                  switchArkTab("rates");
                }}
              />
            ) : tab === "live" ? (
              <LiveTruthView refreshTick={liveTruthTick} />
            ) : tab === "analytics" ? (
              <AnalyticsView />
            ) : tab === "dinos" ? (
              <DinosView status={status} />
            ) : tab === "guide" ? (
              <GuideView status={status} clientInfo={clientInfo} onJumpTab={(t) => switchArkTab(t)} />
            ) : tab === "performance" ? (
              <PerformanceView status={status} />
            ) : tab === "rates" ? (
              cfg ? (
                <RatesView
                  key={`${ratesScope}:${ratesSearch}`}
                  cfg={cfg}
                  owner={status.me.manage}
                  initialScope={ratesScope}
                  initialSearch={ratesSearch}
                  onRefreshSettings={refreshSettings}
                />
              ) : (
                <div className="text-xs text-muted py-8">Loading server settings…</div>
              )
            ) : tab === "mods" && cfg ? (
              <fieldset disabled={!status.me.manage} className="min-w-0">
                <ModsView cfg={cfg} status={status} owner={status.me.manage} onRefreshSettings={refreshSettings} />
              </fieldset>
            ) : tab === "players" || tab === "backups" ? (
              <PlayersBackupsView
                show={tab}
                status={status}
                backups={backups}
                onRefresh={refreshStatus}
                onRefreshBackups={refreshBackups}
              />
            ) : tab === "system" && cfg ? (
              <SystemView
                status={status}
                cfg={cfg}
                clientInfo={clientInfo}
                logs={logs}
                onRefresh={refreshStatus}
                onRefreshSettings={refreshSettings}
                onOpenAccess={goAccess}
              />
            ) : null}
          </>
        )}
      </main>

      <CommandPalette
        open={cmdOpen}
        onClose={() => setCmdOpen(false)}
        maps={status?.maps || []}
        catalog={cfg?.catalog || []}
        onJumpMap={(m) => {
          setExpandedMap(m);
          goArk("cluster");
        }}
        onJumpSetting={(name) => {
          setRatesScope("cluster");
          setRatesSearch(name);
          goArk("rates");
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
