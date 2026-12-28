import { useCallback, useEffect, useState } from "react";
import { AlertTriangle, CheckCircle2, RefreshCw } from "lucide-react";
import { api, post } from "../lib/api";
import { track } from "../lib/notify";
import { Button, Card, CardHeader } from "../components/ui";

interface Difference {
  map: string;
  what: string;
  file: string;
  game: string;
  fix: "live" | "mods" | "changeover" | "start" | "stop" | "look" | "build";
}

const FIX: Record<Difference["fix"], string> = {
  live: "changes in the running game",
  mods: "mounts or drops while people play",
  changeover: "needs the map changed over; players stay on",
  start: "starts the map",
  stop: "saves and stops the map",
  look: "sends the settings again and looks",
  build: "the server takes that build by itself",
};

/** What the running game does not have as the server file says, read from the game itself. */
export function ServerFileView({ refreshTick, canApply }: { refreshTick: number; canApply: boolean }) {
  const [found, setFound] = useState<Difference[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const look = useCallback(async () => {
    try {
      setFound((await api<{ differences: Difference[] }>("/api/plan")).differences);
      setError(null);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  }, []);
  useEffect(() => void look(), [look, refreshTick]);

  const apply = () =>
    track("Making the game match the file…", () => post<{ note: string; jobs: number[] }>("/api/apply").finally(look), (r) => ({
      title: r.jobs.length ? "Settings are live; maps are changing over" : "The game matches the file",
      description: r.note,
    }));

  return (
    <Card>
      <CardHeader
        title="Running game against the server file"
        actions={
          <>
            {canApply && !!found?.length && (
              <Button variant="primary" onClick={() => void apply()}>
                Make it match
              </Button>
            )}
            <Button onClick={() => void look()}>
              <RefreshCw className="h-3.5 w-3.5" /> Look again
            </Button>
          </>
        }
      />
      {error ? (
        <p className="px-4 py-6 text-sm text-fg">{error}</p>
      ) : !found ? (
        <p className="px-4 py-6 text-sm text-muted">Reading the running maps…</p>
      ) : found.length === 0 ? (
        <p className="flex items-center gap-2 px-4 py-6 text-sm text-fg">
          <CheckCircle2 className="h-4 w-4 text-accent" /> Every setting, mod and map is what the file says.
        </p>
      ) : (
        <ul className="divide-y divide-line">
          {found.map((d) => (
            <li key={`${d.map}:${d.what}`} className="flex items-start gap-3 px-4 py-3 text-sm">
              <AlertTriangle className="mt-0.5 h-4 w-4 shrink-0 text-muted" />
              <div>
                <p className="text-fg">
                  {d.map}: {d.what} is {d.game}
                  {d.file && `, the file says ${d.file}`}
                </p>
                <p className="text-xs text-muted">{FIX[d.fix]}</p>
              </div>
            </li>
          ))}
        </ul>
      )}
    </Card>
  );
}
