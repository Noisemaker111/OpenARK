import { post } from "../lib/api";
import { gameById, type Ask } from "../lib/rent";
import { notify } from "../lib/notify";
import { Button, LinkButton } from "./ui";

/** New people asking for a server, for an Owner of everything. Answered by email. */
export function ServerRequests({ asks, onRefresh }: { asks: Ask[]; onRefresh: () => Promise<void> }) {
  if (asks.length === 0) return null;
  return (
    <section aria-label="Server requests" className="mb-10">
      <h2 className="text-xl font-extrabold text-fg">Server requests</h2>
      <ul className="mt-3 divide-y divide-line border-y border-line">
        {asks.map((a) => {
          const game = gameById(a.game);
          return (
            <li key={a.id} className="flex flex-wrap items-center gap-x-4 gap-y-2 py-3">
              {game && <img src={`/art/${game.art}-s.jpg`} alt="" className="h-14 w-30 object-cover" />}
              <div className="min-w-0 flex-1 basis-56 text-sm">
                <p className="font-semibold text-fg">
                  {a.server_name} · {game?.name ?? a.game}
                </p>
                <p className="text-muted">
                  {a.from} ({a.email}) · {a.players} players
                </p>
                {a.note && <p className="mt-1 whitespace-pre-wrap text-fg-2">{a.note}</p>}
              </div>
              <LinkButton variant="primary" href={`mailto:${a.email}?subject=${encodeURIComponent(`Your ${game?.name ?? "game"} server`)}`}>
                Reply by email
              </LinkButton>
              <Button
                onClick={async () => {
                  try {
                    await post("/api/rent/close", { id: a.id });
                    await onRefresh();
                  } catch (e) {
                    notify.err(e);
                  }
                }}
              >
                Clear
              </Button>
            </li>
          );
        })}
      </ul>
    </section>
  );
}
