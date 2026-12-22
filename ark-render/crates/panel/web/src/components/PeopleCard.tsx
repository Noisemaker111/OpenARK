import { useCallback, useEffect, useState } from "react";
import { Copy, Link2, Trash2 } from "lucide-react";
import type { HubOverviewResp, PeopleResp, Person, RoleName } from "../lib/types";
import { post } from "../lib/api";
import { notify, track } from "../lib/notify";
import { Button, Empty, Input, Select } from "./ui";

const ROLES: Array<{ id: RoleName; can: string }> = [
  { id: "Helper", can: "Watch, kick and message" },
  { id: "Manager", can: "Settings, mods, restarts, bans" },
  { id: "Owner", can: "Everything, including who has access" },
];
const ALL = "*";

const roleOf = (p: Person): RoleName => (["Owner", "Manager", "Helper"] as const).find((r) => p.grants.some((g) => g.role === r)) ?? "Helper";
const serverOf = (p: Person) => p.grants.find((g) => g.server)?.server ?? ALL;

/** Who may run the servers. Adding someone is a name, what they can do, and the link. */
export function PeopleCard({ hub, arkName }: { hub: HubOverviewResp | null; arkName: string }) {
  const [data, setData] = useState<PeopleResp | null>(null);
  const [who, setWho] = useState("");
  const [email, setEmail] = useState("");
  const [role, setRole] = useState<RoleName>("Helper");
  const [server, setServer] = useState(ALL);
  const [link, setLink] = useState<{ name: string; url: string } | null>(null);
  const [editing, setEditing] = useState<string | null>(null);
  const [removing, setRemoving] = useState(false);

  const servers = [{ id: ALL, name: "All servers" }, { id: "ark", name: arkName }, ...(hub?.servers ?? []).map((s) => ({ id: s.identifier, name: s.name }))];
  const serverName = (id: string) => servers.find((s) => s.id === id)?.name ?? id;
  const grantsFor = (id: string) => (id === ALL ? {} : { servers: [id] });
  const manyServers = (hub?.servers.length ?? 0) > 0;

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
    if (!removing) return setRemoving(true);
    setRemoving(false);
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

  if (!data) return <Empty>Loading people…</Empty>;

  return (
    <div>
      {data.can_change && (
        <form onSubmit={add} className="space-y-3">
          <Input value={who} onChange={(e) => setWho(e.target.value)} placeholder="Their name or Google email" aria-label="Name or Google email" required className="!h-12 !text-base" />
          <div role="radiogroup" aria-label="What they may do" className="grid gap-1 sm:grid-cols-3">
            {ROLES.map((r) => (
              <button
                key={r.id}
                type="button"
                role="radio"
                aria-checked={role === r.id}
                onClick={() => setRole(r.id)}
                className={`rounded-sm px-3 py-2.5 text-left ${role === r.id ? "bg-fg text-bg" : "bg-surface text-fg hover:bg-hover"}`}
              >
                <span className="block text-base font-bold">{r.id}</span>
                <span className={`block text-sm leading-snug ${role === r.id ? "text-bg/70" : "text-muted"}`}>{r.can}</span>
              </button>
            ))}
          </div>
          {role === "Owner" && <Input type="email" value={email} onChange={(e) => setEmail(e.target.value)} placeholder="An owner signs in with this Google email" aria-label="Their Google email" />}
          <div className="flex flex-wrap items-center gap-2">
            {manyServers && (
              <Select value={server} onChange={(e) => setServer(e.target.value)} className="w-52" aria-label="Which servers">
                {servers.map((s) => (
                  <option key={s.id} value={s.id}>
                    {s.name}
                  </option>
                ))}
              </Select>
            )}
            <Button type="submit" variant="primary" className="!h-11 !px-6 !text-base">
              Add and get link
            </Button>
          </div>
        </form>
      )}

      {link && (
        <div className="mt-4 border-l-4 border-accent bg-surface px-4 py-3">
          <div className="text-base font-bold text-fg">Send this to {link.name}</div>
          <p className="text-sm text-muted">It works once, for 7 days.</p>
          <div className="mt-2 flex items-center gap-2">
            <code className="min-w-0 flex-1 truncate font-mono text-xs text-fg-2">{link.url}</code>
            <Button variant="primary" onClick={() => copy(link.url)}>
              <Copy className="h-3.5 w-3.5" />
              Copy link
            </Button>
          </div>
        </div>
      )}

      <ul className="mt-6 divide-y divide-line">
        {data.people.map((p) => (
          <li key={p.id} className="py-3">
            <div className="flex items-center gap-3">
              <div className="min-w-0 flex-1">
                <div className="truncate text-base font-semibold text-fg">
                  {p.name}
                  {p.you ? " (you)" : ""}
                </div>
                <div className="truncate text-sm text-muted">
                  {[roleOf(p), manyServers ? serverName(serverOf(p)) : "", p.invite_pending ? "link not used yet" : ""].filter(Boolean).join(" · ")}
                </div>
              </div>
              {data.can_change && !p.you && (
                <Button
                  variant="ghost"
                  aria-expanded={editing === p.id}
                  aria-label={`Change ${p.name}`}
                  onClick={() => {
                    setRemoving(false);
                    setEditing((cur) => (cur === p.id ? null : p.id));
                  }}
                >
                  {editing === p.id ? "Done" : "Change"}
                </Button>
              )}
            </div>
            {editing === p.id && data.can_change && !p.you && (
              <div className="mt-2 flex flex-wrap items-center gap-2">
                <Select value={roleOf(p)} onChange={(e) => change(p, e.target.value as RoleName, serverOf(p))} className="w-32" aria-label={`Role of ${p.name}`}>
                  {ROLES.map((r) => (
                    <option key={r.id}>{r.id}</option>
                  ))}
                </Select>
                {manyServers && (
                  <Select value={serverOf(p)} onChange={(e) => change(p, roleOf(p), e.target.value)} className="w-44" aria-label={`Servers of ${p.name}`}>
                    {servers.map((s) => (
                      <option key={s.id} value={s.id}>
                        {s.name}
                      </option>
                    ))}
                  </Select>
                )}
                <Button variant="ghost" onClick={() => void newLink(p)}>
                  <Link2 className="h-3.5 w-3.5" />
                  New link
                </Button>
                <Button variant={removing ? "danger-solid" : "ghost"} onClick={() => remove(p)} aria-label={`Remove ${p.name}`}>
                  <Trash2 className="h-3.5 w-3.5" />
                  {removing ? "Really remove" : "Remove"}
                </Button>
              </div>
            )}
          </li>
        ))}
      </ul>
    </div>
  );
}
