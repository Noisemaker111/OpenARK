import { useCallback, useEffect, useMemo, useState } from "react";
import {
  AlertTriangle,
  ArrowRight,
  Check,
  Copy,
  Eye,
  EyeOff,
  KeyRound,
  Plus,
  RotateCcw,
  Search,
  ShieldCheck,
  Trash2,
  UserPlus,
  Users,
} from "lucide-react";
import type { FriendEntry, FriendsResp, HubOverviewResp, HubWhitelistResp } from "../lib/types";
import { api, post, put } from "../lib/api";
import { notify, track } from "../lib/notify";
import { Button, Card, CardHeader, Empty, Input, Switch } from "../components/ui";
import { PeopleCard } from "../components/PeopleCard";

function formatShortDate(unixSec?: number | null): string {
  if (!unixSec) return "Never";
  const d = new Date(unixSec * 1000);
  const diffS = Math.floor(Date.now() / 1000) - unixSec;
  if (diffS >= 0 && diffS < 60) return "Just now";
  if (diffS >= 60 && diffS < 3600) return `${Math.floor(diffS / 60)}m ago`;
  if (diffS >= 3600 && diffS < 86400) return `${Math.floor(diffS / 3600)}h ago`;
  if (diffS >= 86400 && diffS < 7 * 86400) return `${Math.floor(diffS / 86400)}d ago`;
  return d.toLocaleDateString(undefined, { month: "short", day: "numeric", year: "numeric" });
}

export function HubAccessView({
  hub,
  ark,
  arkName,
  onOpenServerWhitelist,
  onRefreshSettings,
}: {
  hub: HubOverviewResp | null;
  ark: boolean;
  arkName: string;
  onOpenServerWhitelist: (identifier: string) => void;
  onRefreshSettings: () => Promise<void>;
}) {
  const [data, setData] = useState<HubWhitelistResp | null>(null);
  const [friends, setFriends] = useState<FriendsResp | null>(null);
  const [loading, setLoading] = useState(true);

  // Cluster friends list state
  const [friendSearch, setFriendSearch] = useState("");
  const [friendPlayerInput, setFriendPlayerInput] = useState("");
  const [friendNameInput, setFriendNameInput] = useState("");
  const [addingFriend, setAddingFriend] = useState(false);
  const [showPassword, setShowPassword] = useState(false);
  const [copiedPw, setCopiedPw] = useState(false);
  const [editingPw, setEditingPw] = useState(false);
  const [newPassword, setNewPassword] = useState("");

  // Legacy ARK exclusivejoin whitelist form
  const [steamInput, setSteamInput] = useState("");
  const [steamLabel, setSteamLabel] = useState("");
  const [addingSteam, setAddingSteam] = useState(false);

  const load = useCallback(async () => {
    if (!ark) return setLoading(false);
    try {
      const r = await api<HubWhitelistResp>("/api/hub/whitelist");
      setData(r);
      if (r.owner) {
        try {
          const f = await api<FriendsResp>("/api/friends");
          setFriends(f);
        } catch (e) {
          notify.err(e);
        }
      } else {
        setFriends(null);
      }
    } catch (e) {
      notify.err(e);
    } finally {
      setLoading(false);
    }
  }, [ark]);

  useEffect(() => {
    void load();
  }, [load]);

  const filteredFriends = useMemo(() => {
    const all = friends?.entries ?? [];
    const q = friendSearch.trim().toLowerCase();
    const match = (e: FriendEntry) =>
      !q || e.name.toLowerCase().includes(q) || e.steam_id.includes(q);
    return {
      allowed: all.filter((e) => e.status === "allowed" && match(e)),
      removed: all.filter((e) => e.status === "removed" && match(e)),
    };
  }, [friends, friendSearch]);

  if (!ark) {
    return (
      <div className="space-y-6">
        <h1 className="text-3xl font-extrabold text-fg">People</h1>
        <PeopleCard hub={hub} arkName={arkName} />
      </div>
    );
  }

  if (loading || !data) {
    return <Empty>Loading access and whitelists…</Empty>;
  }

  const handleAddFriend = async (e: React.FormEvent) => {
    e.preventDefault();
    const player = friendPlayerInput.trim();
    if (!player) return;
    setAddingFriend(true);
    try {
      await post("/api/friends/add", {
        player,
        name: friendNameInput.trim() || undefined,
      });
      setFriendPlayerInput("");
      setFriendNameInput("");
      await load();
      notify.ok("Friend added", "They can now join all 6 ARK maps without typing the password.");
    } catch (err) {
      notify.err(err);
    } finally {
      setAddingFriend(false);
    }
  };

  const handleQuickAddFriend = (steamId: string, name: string) => {
    void track(
      `Adding ${name}…`,
      async () => {
        await post("/api/friends/add", { player: steamId, name });
        await load();
      },
      `${name} added to ARK friends list`,
    );
  };

  const handleRemoveFriend = (entry: FriendEntry) => {
    void track(
      `Removing ${entry.name}…`,
      async () => {
        await post("/api/friends/remove", { steam_id: entry.steam_id });
        await load();
      },
      {
        title: `Removed ${entry.name}`,
        description: "They stay blocked even if their app still has the password saved, until you allow them again.",
      },
    );
  };

  const handleAllowFriendAgain = (entry: FriendEntry) => {
    void track(
      `Allowing ${entry.name}…`,
      async () => {
        await post("/api/friends/allow", { steam_id: entry.steam_id });
        await load();
      },
      `${entry.name} can join all 6 maps again without a password`,
    );
  };

  const handleCopyPassword = () => {
    const pw = friends?.server_password || "";
    if (!pw) return;
    navigator.clipboard.writeText(pw).then(() => {
      setCopiedPw(true);
      notify.ok("Copied one-time join password");
      setTimeout(() => setCopiedPw(false), 1600);
    });
  };

  const handleSaveJoinPassword = async (e: React.FormEvent) => {
    e.preventDefault();
    const next = newPassword.trim();
    if (next.includes(" ")) {
      notify.err("Join password cannot contain spaces.");
      return;
    }
    await track(
      "Updating join password…",
      async () => {
        await put("/api/settings", { game: { server_password: next } });
        setEditingPw(false);
        setNewPassword("");
        await load();
        await onRefreshSettings();
      },
      {
        title: next ? "Join password updated" : "Join password cleared",
        description: "Existing friends stay on the list. Running maps apply the new password on next handover/restart.",
      },
    );
  };

  const handleToggleArkWhitelist = (next: boolean) => {
    void track(
      next ? "Enabling ARK exclusivejoin…" : "Disabling ARK exclusivejoin…",
      async () => {
        const r = await put<{ restart_needed?: boolean }>("/api/hub/whitelist/ark", { enabled: next });
        await load();
        return r;
      },
      (r) => ({
        title: next ? "ARK exclusivejoin enabled" : "ARK exclusivejoin disabled",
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
      notify.ok("Player added to exclusivejoin", "Applied live to running maps and saved.");
    } catch (err) {
      notify.err(err);
    } finally {
      setAddingSteam(false);
    }
  };

  const handleRemoveSteam = (steamId: string, name: string) => {
    void track(
      `Removing ${name}…`,
      async () => {
        await put("/api/hub/whitelist/ark", { remove: steamId });
        await load();
      },
      `Removed ${name} from exclusivejoin`,
    );
  };

  const allowedFriendIds = new Set(
    (friends?.entries ?? []).filter((e) => e.status === "allowed").map((e) => e.steam_id),
  );

  const pad = "space-y-6";
  return (
    <div className={pad}>
      <div className="grid gap-x-12 gap-y-10 lg:grid-cols-[minmax(0,1fr)_minmax(0,1fr)] lg:items-start">
        <section>
          <h1 className="text-3xl font-extrabold text-fg">Add someone</h1>
          <p className="mb-4 mt-1 text-muted">They get a link, and only what you pick.</p>
          <PeopleCard hub={hub} arkName={arkName} />
        </section>

      {/* 1. ARK Cluster Friends List (Primary — Owner Only) */}
      <Card>
        <CardHeader
          title="Friends who can join"
          description="They type the password once, and every map lets them in after that."
          actions={
            data.owner && friends && (
              <div className="flex items-center gap-2 text-xs text-muted">
                <Users className="w-3.5 h-3.5 text-accent" />
                <span>
                  {friends.allowed_count} allowed
                  {friends.removed_count > 0 ? ` · ${friends.removed_count} removed` : ""}
                </span>
              </div>
            )
          }
        />

        {!data.owner ? (
          <Empty>Only server owners can view or manage the ARK friends list and join password.</Empty>
        ) : (
          <div className="p-4 space-y-4">
            {friends?.damaged && (
              <div className="rounded-lg border border-amber-500/40 bg-amber-500/10 px-3.5 py-2.5 text-xs text-amber-200 flex items-start gap-2.5">
                <AlertTriangle className="w-4 h-4 shrink-0 mt-0.5 text-amber-400" />
                <div>
                  <div className="font-medium">Friends list file could not be read</div>
                  <div className="text-amber-200/80 mt-0.5">
                    Servers have automatically fallen back to password-only mode so nobody with the password is locked out and strangers cannot get in.
                    {friends.damaged_error ? ` (${friends.damaged_error})` : ""}
                  </div>
                </div>
              </div>
            )}

            {/* One-time Join Password Strip */}
            <div className="rounded-lg border border-line bg-surface-2/40 px-3.5 py-3 space-y-2.5">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div className="min-w-0">
                  <div className="flex items-center gap-1.5 text-xs font-medium text-fg">
                    <KeyRound className="w-3.5 h-3.5 text-accent" />
                    One-time join password
                  </div>
                  <p className="text-[11px] text-subtle mt-0.5">
                    Give this to a new friend once. Changing it never removes friends already on the list.
                  </p>
                </div>
                <div className="flex flex-wrap items-center gap-2">
                  {friends?.server_password_set ? (
                    <>
                      <code className="px-2 py-1 rounded bg-surface border border-line text-xs font-mono text-fg">
                        {showPassword ? friends.server_password : "••••••••"}
                      </code>
                      <Button
                        size="sm"
                        variant="ghost"
                        onClick={() => setShowPassword((v) => !v)}
                        aria-label={showPassword ? "Hide join password" : "Show join password"}
                      >
                        {showPassword ? <EyeOff className="w-3.5 h-3.5" /> : <Eye className="w-3.5 h-3.5" />}
                      </Button>
                      <Button size="sm" variant="secondary" onClick={handleCopyPassword}>
                        {copiedPw ? <Check className="w-3.5 h-3.5" /> : <Copy className="w-3.5 h-3.5" />}
                        {copiedPw ? "Copied" : "Copy"}
                      </Button>
                    </>
                  ) : (
                    <span className="text-xs text-amber-300">No password set (open server)</span>
                  )}
                  <Button
                    size="sm"
                    variant="secondary"
                    onClick={() => {
                      setEditingPw((v) => !v);
                      setNewPassword(friends?.server_password || "");
                    }}
                  >
                    {editingPw ? "Cancel" : "Change"}
                  </Button>
                </div>
              </div>

              {editingPw && (
                <form onSubmit={handleSaveJoinPassword} className="flex flex-wrap items-center gap-2 pt-2 border-t border-line">
                  <Input
                    value={newPassword}
                    onChange={(e) => setNewPassword(e.target.value)}
                    placeholder="New join password (no spaces)"
                    className="flex-1 min-w-[200px]"
                  />
                  <Button type="submit" variant="primary" size="sm">
                    Save password
                  </Button>
                </form>
              )}
            </div>

            {/* Add friend ahead of time */}
            <form onSubmit={handleAddFriend} className="grid sm:grid-cols-[1fr_180px_auto] gap-2">
              <Input
                value={friendPlayerInput}
                onChange={(e) => setFriendPlayerInput(e.target.value)}
                placeholder="Add ahead of time: Steam profile URL, vanity name, or SteamID64"
                required
              />
              <Input
                value={friendNameInput}
                onChange={(e) => setFriendNameInput(e.target.value)}
                placeholder="Display name (optional)"
              />
              <Button type="submit" variant="primary" disabled={addingFriend}>
                <UserPlus className="w-3.5 h-3.5" />
                {addingFriend ? "Looking up…" : "Add friend"}
              </Button>
            </form>

            {/* Quick-add currently online players */}
            {friends && friends.online_players.length > 0 && (
              <div className="flex flex-wrap items-center gap-2 text-xs">
                <span className="text-muted">Online right now:</span>
                {friends.online_players.map((p) => {
                  const already = allowedFriendIds.has(p.id);
                  return (
                    <Button
                      key={`${p.map}:${p.id}`}
                      size="sm"
                      variant="secondary"
                      disabled={already}
                      onClick={() => handleQuickAddFriend(p.id, p.name)}
                    >
                      <ShieldCheck className="w-3.5 h-3.5" />
                      {already ? `${p.name} (on list)` : `Add ${p.name}`}
                    </Button>
                  );
                })}
              </div>
            )}

            {/* Search by name or SteamID */}
            <div className="relative">
              <Search className="w-3.5 h-3.5 text-subtle absolute left-3 top-1/2 -translate-y-1/2 pointer-events-none" />
              <Input
                value={friendSearch}
                onChange={(e) => setFriendSearch(e.target.value)}
                placeholder="Search friends by name or SteamID…"
                className="pl-8"
              />
            </div>

            {/* Allowed Friends Table */}
            {filteredFriends.allowed.length === 0 ? (
              <div className="rounded-lg border border-line px-4 py-5 text-center text-xs text-muted">
                {friendSearch.trim()
                  ? "No allowed friends match your search."
                  : "No friends on the list yet. Anyone who joins with the password is added here automatically, or add someone ahead of time above."}
              </div>
            ) : (
              <div className="divide-y divide-line rounded-lg border border-line overflow-hidden">
                {filteredFriends.allowed.map((entry) => (
                  <div key={entry.steam_id} className="px-3.5 py-2.5 flex flex-wrap items-center justify-between gap-3 text-xs">
                    <div className="min-w-0">
                      <div className="flex flex-wrap items-center gap-2">
                        <span className="font-medium text-fg">{entry.name}</span>
                        <span className="font-mono text-[11px] text-subtle">{entry.steam_id}</span>
                      </div>
                      <div className="text-[11px] text-subtle mt-0.5">
                        Added {formatShortDate(entry.added_at)}
                        {entry.added_by === "password"
                          ? entry.added_map
                            ? ` via password on ${entry.added_map}`
                            : " via password"
                          : ` by ${entry.added_by}`}
                        {" · "}
                        {entry.last_played_at
                          ? `Last played ${formatShortDate(entry.last_played_at)}${entry.last_map ? ` on ${entry.last_map}` : ""}`
                          : "Not joined yet"}
                      </div>
                    </div>
                    <Button
                      size="sm"
                      variant="ghost"
                      onClick={() => handleRemoveFriend(entry)}
                      aria-label={`Remove ${entry.name}`}
                    >
                      <Trash2 className="w-3.5 h-3.5" />
                      Remove
                    </Button>
                  </div>
                ))}
              </div>
            )}

            {/* Removed Friends Section */}
            {filteredFriends.removed.length > 0 && (
              <div className="space-y-2 pt-1">
                <div className="text-xs font-medium text-muted">
                  Removed ({filteredFriends.removed.length}) — blocked even with a saved password until allowed again
                </div>
                <div className="divide-y divide-line rounded-lg border border-line overflow-hidden bg-surface-2/25">
                  {filteredFriends.removed.map((entry) => (
                    <div key={entry.steam_id} className="px-3.5 py-2.5 flex flex-wrap items-center justify-between gap-3 text-xs">
                      <div className="min-w-0">
                        <div className="flex flex-wrap items-center gap-2">
                          <span className="font-medium text-muted line-through">{entry.name}</span>
                          <span className="font-mono text-[11px] text-subtle">{entry.steam_id}</span>
                        </div>
                        <div className="text-[11px] text-subtle mt-0.5">
                          Removed {formatShortDate(entry.removed_at)}
                          {entry.removed_by ? ` by ${entry.removed_by}` : ""}
                          {entry.last_played_at ? ` · Last played ${formatShortDate(entry.last_played_at)}` : ""}
                        </div>
                      </div>
                      <Button
                        size="sm"
                        variant="secondary"
                        onClick={() => handleAllowFriendAgain(entry)}
                      >
                        <RotateCcw className="w-3.5 h-3.5" />
                        Allow again
                      </Button>
                    </div>
                  ))}
                </div>
              </div>
            )}
          </div>
        )}
      </Card>

      </div>

      <details className="border-t border-line pt-3">
        <summary className="cursor-pointer text-sm font-semibold text-muted hover:text-fg">More options: exclusive join and other games</summary>
        <div className="mt-4 space-y-6">
      {/* 3. ARK ExclusiveJoin Override (Optional, Owner Only) */}
      {data.owner && (
        <Card>
          <CardHeader
            title="ARK Exclusive Join (Optional Lockout Mode)"
            description="Optional stock -exclusivejoin list (PlayersExclusiveJoinList.txt). Leave off for normal password-once-then-friends-list flow."
            actions={
              <div className="flex items-center gap-2 text-xs text-muted">
                <span>Exclusive only</span>
                <Switch
                  checked={data.ark.enabled}
                  label="Enforce ARK exclusive-join mode"
                  onChange={handleToggleArkWhitelist}
                />
              </div>
            }
          />

          <div className="p-4 space-y-4">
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
              <Button type="submit" variant="secondary" disabled={addingSteam}>
                <Plus className="w-3.5 h-3.5" />
                {addingSteam ? "Looking up…" : "Add to exclusivejoin"}
              </Button>
            </form>

            {data.ark.entries.length > 0 && (
              <div className="divide-y divide-line rounded-lg border border-line overflow-hidden">
                {data.ark.entries.map((entry) => (
                  <div key={entry.steam_id} className="px-3.5 py-2.5 flex items-center justify-between gap-3 text-xs">
                    <div className="min-w-0">
                      <span className="font-medium text-fg">{entry.name || entry.steam_id}</span>
                      <span className="ml-2 font-mono text-[11px] text-subtle">{entry.steam_id}</span>
                    </div>
                    <Button
                      size="sm"
                      variant="ghost"
                      onClick={() => handleRemoveSteam(entry.steam_id, entry.name || entry.steam_id)}
                      aria-label={`Remove ${entry.name || entry.steam_id}`}
                    >
                      <Trash2 className="w-3.5 h-3.5" />
                    </Button>
                  </div>
                ))}
              </div>
            )}
          </div>
        </Card>
      )}

      {/* 4. Other Game Servers Whitelists */}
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
      </details>
    </div>
  );
}
