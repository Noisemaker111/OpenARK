import { useCallback, useEffect, useState } from "react";
import { ArrowRight, Plus, ShieldCheck, Trash2, UserPlus } from "lucide-react";
import type { HubOverviewResp, HubWhitelistResp } from "../lib/types";
import { api, post, put } from "../lib/api";
import { notify, track } from "../lib/notify";
import { Button, Card, CardHeader, Empty, Input, Select, Switch } from "../components/ui";

export function HubAccessView({
  hub,
  onOpenServerWhitelist,
  onRefreshSettings,
}: {
  hub: HubOverviewResp | null;
  onOpenServerWhitelist: (identifier: string) => void;
  onRefreshSettings: () => Promise<void>;
}) {
  const [data, setData] = useState<HubWhitelistResp | null>(null);
  const [loading, setLoading] = useState(true);

  // Gmail whitelist form
  const [emailInput, setEmailInput] = useState("");
  const [emailRole, setEmailRole] = useState<"friend" | "owner">("friend");

  // ARK Steam whitelist form
  const [steamInput, setSteamInput] = useState("");
  const [steamLabel, setSteamLabel] = useState("");
  const [addingSteam, setAddingSteam] = useState(false);

  const load = useCallback(async () => {
    try {
      const r = await api<HubWhitelistResp>("/api/hub/whitelist");
      setData(r);
    } catch (e) {
      notify.err(e);
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  if (loading || !data) {
    return <Empty>Loading access and whitelists…</Empty>;
  }

  const ownerEmails = data.owner_emails || [];
  const friendEmails = data.friend_emails || [];

  const saveEmails = async (nextOwners: string[], nextFriends: string[], nextAllowPw = data.allow_password_login) => {
    await post("/api/access", {
      owner_emails: nextOwners,
      friend_emails: nextFriends,
      allow_password_login: nextAllowPw,
    });
    await load();
    await onRefreshSettings();
  };

  const handleAddEmail = async (e: React.FormEvent) => {
    e.preventDefault();
    const em = emailInput.trim().toLowerCase();
    if (!em || !em.includes("@")) {
      notify.err("Enter a valid Google / Gmail address.");
      return;
    }
    const nextOwners = emailRole === "owner" ? Array.from(new Set([...ownerEmails, em])) : ownerEmails.filter((x) => x !== em);
    const nextFriends = emailRole === "friend" ? Array.from(new Set([...friendEmails, em])) : friendEmails.filter((x) => x !== em);
    setEmailInput("");
    void track(
      `Adding ${em}…`,
      () => saveEmails(nextOwners, nextFriends),
      `Whitelisted ${em} as ${emailRole}`,
    );
  };

  const handleRemoveEmail = (em: string, role: "owner" | "friend") => {
    const nextOwners = role === "owner" ? ownerEmails.filter((x) => x !== em) : ownerEmails;
    const nextFriends = role === "friend" ? friendEmails.filter((x) => x !== em) : friendEmails;
    void track(`Removing ${em}…`, () => saveEmails(nextOwners, nextFriends), `Removed ${em}`);
  };

  const handleToggleArkWhitelist = (next: boolean) => {
    void track(
      next ? "Enabling ARK whitelist…" : "Disabling ARK whitelist…",
      async () => {
        const r = await put<{ restart_needed?: boolean }>("/api/hub/whitelist/ark", { enabled: next });
        await load();
        return r;
      },
      (r) => ({
        title: next ? "ARK whitelist enabled" : "ARK whitelist disabled",
        description: r.restart_needed ? "Restart running ARK maps to enforce -exclusivejoin." : undefined,
      }),
    );
  };

  const handleAddSteam = async (e: React.FormEvent) => {
    e.preventDefault();
    const raw = steamInput.trim();
    if (!raw) return;
    setAddingSteam(true);
    try {
      await put("/api/hub/whitelist/ark", { add: raw, add_name: steamLabel.trim() || undefined });
      setSteamInput("");
      setSteamLabel("");
      await load();
      notify.ok("Player whitelisted for ARK", "Applied live to running maps and saved.");
    } catch (err) {
      notify.err(err);
    } finally {
      setAddingSteam(false);
    }
  };

  const handleQuickWhitelistOnline = (steamId: string, playerName: string) => {
    void track(
      `Whitelisting ${playerName}…`,
      async () => {
        await put("/api/hub/whitelist/ark", { add: steamId, add_name: playerName });
        await load();
      },
      `Whitelisted ${playerName}`,
    );
  };

  const handleRemoveSteam = (steamId: string, name: string) => {
    void track(
      `Removing ${name}…`,
      async () => {
        await put("/api/hub/whitelist/ark", { remove: steamId });
        await load();
      },
      `Removed ${name} from ARK whitelist`,
    );
  };

  const whitelistedIds = new Set(data.ark.entries.map((e) => e.steam_id));

  return (
    <div className="space-y-6">
      <div>
        <h1 className="text-lg font-semibold text-fg">Access & Whitelist</h1>
        <p className="text-xs text-muted mt-0.5">
          Control which Google accounts can sign into this website and which players can join your game servers.
        </p>
      </div>

      {/* 1. Google Sign-In Whitelist */}
      <Card>
        <CardHeader
          title="Google account whitelist (Website)"
          description="Only approved Gmail / Google accounts can sign into gameservers.noisemakerjon.com."
          actions={
            data.owner && (
              <div className="flex items-center gap-2 text-xs text-muted">
                <span>Password login</span>
                <Switch
                  checked={data.allow_password_login}
                  label="Allow legacy password sign-in"
                  onChange={(next) =>
                    void track(
                      "Updating sign-in policy…",
                      () => saveEmails(ownerEmails, friendEmails, next),
                      next ? "Password fallback enabled" : "Google Sign-In only",
                    )
                  }
                />
              </div>
            )
          }
        />

        {!data.owner ? (
          <Empty>Only the owner can edit the website Google account whitelist.</Empty>
        ) : (
          <div className="p-4 space-y-4">
            <form onSubmit={handleAddEmail} className="flex flex-wrap items-center gap-2">
              <Input
                type="email"
                value={emailInput}
                onChange={(e) => setEmailInput(e.target.value)}
                placeholder="friend@gmail.com"
                className="flex-1 min-w-[200px]"
                required
              />
              <Select value={emailRole} onChange={(e) => setEmailRole(e.target.value as "friend" | "owner")} className="w-32">
                <option value="friend">Friend</option>
                <option value="owner">Owner</option>
              </Select>
              <Button type="submit" variant="primary">
                <UserPlus className="w-3.5 h-3.5" />
                Add Gmail
              </Button>
            </form>

            <div className="divide-y divide-line rounded-lg border border-line overflow-hidden">
              {ownerEmails.map((em) => (
                <div key={`o:${em}`} className="px-3.5 py-2.5 flex items-center justify-between gap-3 text-xs bg-surface-2/40">
                  <div className="min-w-0 flex items-center gap-2">
                    <span className="font-medium text-fg truncate">{em}</span>
                    <span className="text-[11px] px-1.5 py-0.5 rounded bg-surface border border-line text-accent">Owner</span>
                  </div>
                  {ownerEmails.length > 1 && (
                    <Button size="sm" variant="ghost" onClick={() => handleRemoveEmail(em, "owner")} aria-label={`Remove ${em}`}>
                      <Trash2 className="w-3.5 h-3.5" />
                    </Button>
                  )}
                </div>
              ))}
              {friendEmails.map((em) => (
                <div key={`f:${em}`} className="px-3.5 py-2.5 flex items-center justify-between gap-3 text-xs">
                  <div className="min-w-0 flex items-center gap-2">
                    <span className="text-fg truncate">{em}</span>
                    <span className="text-[11px] px-1.5 py-0.5 rounded bg-surface-2 border border-line text-muted">Friend</span>
                  </div>
                  <Button size="sm" variant="ghost" onClick={() => handleRemoveEmail(em, "friend")} aria-label={`Remove ${em}`}>
                    <Trash2 className="w-3.5 h-3.5" />
                  </Button>
                </div>
              ))}
              {friendEmails.length === 0 && (
                <div className="px-3.5 py-3 text-xs text-subtle">No friends added yet. Add a Gmail above to invite someone.</div>
              )}
            </div>
          </div>
        )}
      </Card>

      {/* 2. ARK: Survival Evolved Steam Whitelist */}
      <Card>
        <CardHeader
          title="ARK: Survival Evolved whitelist (Steam)"
          description="Join address: play.ark.noisemakerjon.com:27015 · Uses ARK's PlayersExclusiveJoinList.txt and live RCON."
          actions={
            data.owner && (
              <div className="flex items-center gap-2 text-xs text-muted">
                <span>Whitelist only</span>
                <Switch
                  checked={data.ark.enabled}
                  label="Enforce ARK whitelist-only mode"
                  onChange={handleToggleArkWhitelist}
                />
              </div>
            )
          }
        />

        <div className="p-4 space-y-4">
          {data.owner && (
            <form onSubmit={handleAddSteam} className="grid sm:grid-cols-[1fr_180px_auto] gap-2">
              <Input
                value={steamInput}
                onChange={(e) => setSteamInput(e.target.value)}
                placeholder="SteamID64, steamcommunity.com/id/name, or profile URL"
                required
              />
              <Input
                value={steamLabel}
                onChange={(e) => setSteamLabel(e.target.value)}
                placeholder="Label (optional)"
              />
              <Button type="submit" variant="primary" disabled={addingSteam}>
                <Plus className="w-3.5 h-3.5" />
                {addingSteam ? "Looking up…" : "Add Steam player"}
              </Button>
            </form>
          )}

          {data.ark.online_players.length > 0 && data.owner && (
            <div className="flex flex-wrap items-center gap-2 text-xs">
              <span className="text-muted">Online now:</span>
              {data.ark.online_players.map((p) => {
                const already = whitelistedIds.has(p.id);
                return (
                  <Button
                    key={p.id}
                    size="sm"
                    variant="secondary"
                    disabled={already}
                    onClick={() => handleQuickWhitelistOnline(p.id, p.name)}
                  >
                    <ShieldCheck className="w-3.5 h-3.5" />
                    {already ? `${p.name} (whitelisted)` : `Whitelist ${p.name}`}
                  </Button>
                );
              })}
            </div>
          )}

          {data.ark.entries.length === 0 ? (
            <div className="rounded-lg border border-line px-4 py-5 text-center text-xs text-muted">
              No Steam players on the ARK whitelist yet. Add yourself and your friends before turning on Whitelist only.
            </div>
          ) : (
            <div className="divide-y divide-line rounded-lg border border-line overflow-hidden">
              {data.ark.entries.map((entry) => (
                <div key={entry.steam_id} className="px-3.5 py-2.5 flex items-center justify-between gap-3 text-xs">
                  <div className="min-w-0">
                    <span className="font-medium text-fg">{entry.name || entry.steam_id}</span>
                    <span className="ml-2 font-mono text-[11px] text-subtle">{entry.steam_id}</span>
                  </div>
                  {data.owner && (
                    <Button
                      size="sm"
                      variant="ghost"
                      onClick={() => handleRemoveSteam(entry.steam_id, entry.name || entry.steam_id)}
                      aria-label={`Remove ${entry.name || entry.steam_id}`}
                    >
                      <Trash2 className="w-3.5 h-3.5" />
                    </Button>
                  )}
                </div>
              ))}
            </div>
          )}
        </div>
      </Card>

      {/* 3. Other Game Servers Whitelists */}
      <Card>
        <CardHeader
          title="Other game server whitelists"
          description="Minecraft (usernames), Valheim (SteamID64), Factorio, and any other game you add each have their own Whitelist tab."
        />
        {!hub?.servers.length ? (
          <Empty>When you create a Minecraft, Valheim, Palworld, or Factorio server, its player whitelist will show up here too.</Empty>
        ) : (
          <div className="divide-y divide-line">
            {hub.servers.map((srv) => (
              <div key={srv.uuid} className="px-4 py-3 flex items-center justify-between gap-3 text-xs">
                <div className="min-w-0">
                  <div className="font-medium text-fg">
                    {srv.name} <span className="text-subtle font-normal">· {srv.egg_name}</span>
                  </div>
                  <div className="font-mono text-[11px] text-subtle mt-0.5">{srv.address}</div>
                </div>
                <Button size="sm" variant="secondary" onClick={() => onOpenServerWhitelist(srv.identifier)}>
                  Manage whitelist
                  <ArrowRight className="w-3.5 h-3.5" />
                </Button>
              </div>
            ))}
          </div>
        )}
      </Card>
    </div>
  );
}
