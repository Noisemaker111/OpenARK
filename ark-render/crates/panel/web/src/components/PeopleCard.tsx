import { useCallback, useEffect, useState } from "react";
import { Copy, Link2, Trash2, UserPlus } from "lucide-react";
import type { HubOverviewResp, PeopleResp, Person, RoleName } from "../lib/types";
import { post } from "../lib/api";
import { notify, track } from "../lib/notify";
import { Button, Card, CardHeader, Empty, Input, Select } from "./ui";

const ROLES: Array<{ id: RoleName; can: string }> = [
  { id: "Helper", can: "Sees everything, kicks and messages players." },
  { id: "Manager", can: "Also changes settings and mods, restarts, bans, and backs up." },
  { id: "Owner", can: "Also deletes and restores backups, and decides who has access." },
];
const ALL = "*";

const roleOf = (p: Person): RoleName => (["Owner", "Manager", "Helper"] as const).find((r) => p.grants.some((g) => g.role === r)) ?? "Helper";
const serverOf = (p: Person) => p.grants.find((g) => g.server)?.server ?? ALL;

/** Who may manage the servers: add by name or email, send the link, change or remove. */
export function PeopleCard({ hub, arkName }: { hub: HubOverviewResp | null; arkName: string }) {
  const [data, setData] = useState<PeopleResp | null>(null);
  const [who, setWho] = useState("");
  const [email, setEmail] = useState("");
  const [role, setRole] = useState<RoleName>("Helper");
  const [server, setServer] = useState(ALL);
  const [link, setLink] = useState<{ name: string; url: string } | null>(null);
  const [removing, setRemoving] = useState<string | null>(null);

  const servers = [{ id: ALL, name: "All servers" }, { id: "ark", name: arkName }, ...(hub?.servers ?? []).map((s) => ({ id: s.identifier, name: s.name }))];
  const serverName = (id: string) => servers.find((s) => s.id === id)?.name ?? id;
  const grantsFor = (id: string) => (id === ALL ? {} : { servers: [id] });

  const load = useCallback(async () => {
    try {
      setData(await post<PeopleResp>("/api/v1/people"));
    } catch (e) {
      notify.err(e);
    }
  }, []);
  useEffect(() => {
    void load();
  }, [load]);

  const showLink = (name: string, path: string) => setLink({ name, url: `${window.location.origin}${path}` });
  const copy = (text: string) => void navigator.clipboard.writeText(text).then(() => notify.ok("Link copied"));

  const add = async (e: React.FormEvent) => {
    e.preventDefault();
    try {
      const r = await post<{ name: string; invite: string }>("/api/v1/people/add", { who, email: email || undefined, role, ...grantsFor(server) });
      showLink(r.name, r.invite);
      setWho("");
      setEmail("");
      await load();
    } catch (err) {
      notify.err(err);
    }
  };

  const change = (p: Person, nextRole: RoleName, nextServer: string) =>
    void track(
      `Changing ${p.name}…`,
      async () => {
        await post("/api/v1/people/set", { id: p.id, role: nextRole, ...grantsFor(nextServer) });
        await load();
      },
      `${p.name} is now ${nextRole}`,
    );

  const remove = (p: Person) => {
    if (removing !== p.id) return setRemoving(p.id);
    setRemoving(null);
    void track(
      `Removing ${p.name}…`,
      async () => {
        await post("/api/v1/people/remove", { id: p.id });
        await load();
      },
      { title: `Removed ${p.name}`, description: "They are signed out now." },
    );
  };

  const newLink = async (p: Person) => {
    try {
      const r = await post<{ invite: string }>("/api/v1/people/link", { id: p.id });
      showLink(p.name, r.invite);
      await load();
    } catch (err) {
      notify.err(err);
    }
  };

  return (
    <Card>
      <CardHeader title="Who can manage your servers" description="Add someone, choose what they may do, and send them the link. Joining the game is the friends list below." />
      {!data ? (
        <Empty>Loading people…</Empty>
      ) : (
        <div className="p-4 space-y-4">
          {data.can_change && (
            <form onSubmit={add} className="space-y-2">
              <div className="grid gap-2 sm:grid-cols-2">
                <Input value={who} onChange={(e) => setWho(e.target.value)} placeholder="Name or Google email" aria-label="Name or Google email" required />
                <Input type="email" value={email} onChange={(e) => setEmail(e.target.value)} placeholder="Their Google email (needed for Owner)" aria-label="Their Google email" />
              </div>
              <fieldset className="divide-y divide-line rounded-lg border border-line">
                <legend className="sr-only">What they may do</legend>
                {ROLES.map((r) => (
                  <label key={r.id} className="flex cursor-pointer items-start gap-2.5 px-3 py-2 text-xs">
                    <input type="radio" name="role" value={r.id} checked={role === r.id} onChange={() => setRole(r.id)} className="mt-0.5 accent-accent" />
                    <span className="w-16 shrink-0 font-medium text-fg">{r.id}</span>
                    <span className="text-muted">{r.can}</span>
                  </label>
                ))}
              </fieldset>
              <div className="flex flex-wrap items-center gap-2">
                <Select value={server} onChange={(e) => setServer(e.target.value)} className="w-48" aria-label="Which servers">
                  {servers.map((s) => (
                    <option key={s.id} value={s.id}>
                      {s.name}
                    </option>
                  ))}
                </Select>
                <Button type="submit" variant="primary">
                  <UserPlus className="w-3.5 h-3.5" />
                  Add and get link
                </Button>
              </div>
            </form>
          )}

          {link && (
            <div className="rounded-lg border border-accent/40 bg-surface-2/40 px-3.5 py-3 text-xs space-y-1.5">
              <div className="font-medium text-fg">Send this to {link.name}. It works once, for 7 days.</div>
              <div className="flex items-center gap-2">
                <code className="min-w-0 flex-1 truncate font-mono text-fg-2">{link.url}</code>
                <Button size="sm" onClick={() => copy(link.url)}>
                  <Copy className="w-3.5 h-3.5" />
                  Copy
                </Button>
              </div>
            </div>
          )}

          <div className="divide-y divide-line rounded-lg border border-line overflow-hidden">
            {data.people.map((p) => (
              <div key={p.id} className="px-3.5 py-2.5 flex flex-wrap items-center justify-between gap-2 text-xs">
                <div className="min-w-0">
                  <div className="font-medium text-fg truncate">
                    {p.name}
                    {p.you ? " (you)" : ""}
                  </div>
                  {data.can_change && (
                    <div className="text-[11px] text-subtle truncate">
                      {[p.email ?? "no email yet", p.invite_pending ? "invite not used yet" : "", p.added_by ? `added by ${p.added_by}` : ""].filter(Boolean).join(" · ")}
                    </div>
                  )}
                </div>
                {data.can_change && !p.you ? (
                  <div className="flex flex-wrap items-center gap-1.5">
                    <Select value={roleOf(p)} onChange={(e) => change(p, e.target.value as RoleName, serverOf(p))} className="w-28" aria-label={`Role of ${p.name}`}>
                      {ROLES.map((r) => (
                        <option key={r.id}>{r.id}</option>
                      ))}
                    </Select>
                    <Select value={serverOf(p)} onChange={(e) => change(p, roleOf(p), e.target.value)} className="w-40" aria-label={`Servers of ${p.name}`}>
                      {servers.map((s) => (
                        <option key={s.id} value={s.id}>
                          {s.name}
                        </option>
                      ))}
                    </Select>
                    <Button size="sm" variant="ghost" onClick={() => void newLink(p)}>
                      <Link2 className="w-3.5 h-3.5" />
                      New link
                    </Button>
                    <Button size="sm" variant={removing === p.id ? "danger-solid" : "ghost"} onClick={() => remove(p)} aria-label={`Remove ${p.name}`}>
                      <Trash2 className="w-3.5 h-3.5" />
                      {removing === p.id ? "Confirm" : "Remove"}
                    </Button>
                  </div>
                ) : (
                  <span className="text-muted">
                    {roleOf(p)} · {serverName(serverOf(p))}
                  </span>
                )}
              </div>
            ))}
          </div>
        </div>
      )}
    </Card>
  );
}
