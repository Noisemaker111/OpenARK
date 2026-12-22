import { useState } from "react";
import { Check, X } from "lucide-react";
import { post } from "../lib/api";
import { GAMES, gameById, type Game, type Rent } from "../lib/rent";
import { notify } from "../lib/notify";
import { Button, Input, inputClass } from "../components/ui";

const PLAYERS = ["1–4", "5–10", "11–20", "More than 20"];
const art = (g: Game) => `/art/${g.art}.jpg`;
const thumb = (g: Game) => `/art/${g.art}-s.jpg`;
const status = (g: Game) => (g.running ? "Running here now" : "Set up when you ask · not tried here yet");
const GROUPS = [
  { title: "Running today", note: "", games: GAMES.filter((g) => g.running) },
  { title: "Set up when you ask", note: "We haven't run any of these here yet.", games: GAMES.filter((g) => !g.running) },
];
const dot = (g: Game) => (g.running ? "bg-emerald-400" : "bg-amber-400");

/** Browse the games, see what a server comes with, and ask for one. Nothing is charged. */
export function GamesView({ rent, onRefresh }: { rent: Rent; onRefresh: () => Promise<void> }) {
  const [picked, setPicked] = useState("valheim");
  const [asking, setAsking] = useState(false);
  const game = gameById(picked) ?? GAMES[0];
  const asked = rent.mine.find((a) => a.game === game.id);

  const pick = (id: string) => {
    setPicked(id);
    window.scrollTo({ top: 0, behavior: "smooth" });
  };

  const cancel = async (id: string) => {
    try {
      await post("/api/rent/close", { id });
      await onRefresh();
    } catch (e) {
      notify.err(e);
    }
  };

  return (
    <div className="lg:grid lg:grid-cols-[minmax(0,1fr)_20rem]">
      <section data-art={art(game)} className="relative flex flex-col bg-surface bg-cover bg-center lg:min-h-[30rem]" style={{ backgroundImage: `url(${art(game)})`, backgroundPositionX: game.focus }}>
        <div className="flex min-w-0 flex-1 flex-col justify-end bg-gradient-to-t from-black/90 via-black/40 to-transparent px-4 pb-5 pt-32 md:px-10 md:pb-8">
          <h1 className="text-4xl font-extrabold leading-none text-white md:text-6xl">{game.name}</h1>
          <p className="mt-3 max-w-xl text-base text-white/90">{game.about}</p>
          <p className="mt-2 flex items-center gap-2 text-sm font-semibold text-white">
            <span className={`h-2.5 w-2.5 rounded-full ${dot(game)}`} />
            {status(game)}
          </p>
          <div className="mt-5 flex flex-wrap items-center gap-x-5 gap-y-2">
            {asked ? (
              <span className="inline-flex h-16 w-full items-center justify-center gap-2 rounded-sm border border-white/30 bg-black/60 text-lg font-bold text-white sm:w-72">
                <Check className="h-5 w-5" />
                You've asked for this
              </span>
            ) : (
              <button
                type="button"
                onClick={() => setAsking(true)}
                className="inline-flex h-16 w-full items-center justify-center rounded-sm text-2xl font-extrabold text-black hover:brightness-110 sm:w-72"
                style={{ background: game.colour }}
              >
                Request a server
              </button>
            )}
            <span className="text-sm text-white/80">Asking is free. Price not set yet.</span>
          </div>
        </div>
      </section>

      <aside className="bg-bg px-5 py-5">
        <h2 className="text-base font-bold text-fg">What you get</h2>
        <ul className="mt-2 space-y-2 text-sm text-fg-2">
          {[
            "Your own world, kept between sessions",
            "A page to start, stop and restart it",
            "Friends you add yourself with a link",
            "Backups you can make any time",
            ...(game.extra ? [game.extra] : []),
          ].map((line) => (
            <li key={line} className="flex gap-2">
              <Check className="mt-0.5 h-4 w-4 shrink-0" style={{ color: game.colour }} />
              {line}
            </li>
          ))}
        </ul>
        {!game.running && <p className="mt-3 text-sm text-muted">We haven't run a {game.name} server yet, so the first one is set up by hand and may take a while.</p>}
        <dl className="mt-5 border-t border-line pt-3 text-sm">
          <div className="flex justify-between gap-3">
            <dt className="text-muted">Price</dt>
            <dd className="font-semibold text-fg">Not set yet</dd>
          </div>
        </dl>
        {rent.mine.length > 0 && (
          <div className="mt-6">
            <h2 className="text-base font-bold text-fg">Your requests</h2>
            <ul className="mt-2 space-y-3">
              {rent.mine.map((a) => (
                <li key={a.id} className="flex items-start gap-3 text-sm">
                  <span className="min-w-0 flex-1">
                    <span className="block truncate font-semibold text-fg">{a.server_name}</span>
                    <span className="text-muted">
                      {gameById(a.game)?.name ?? a.game} · waiting for an answer
                    </span>
                  </span>
                  <button type="button" onClick={() => void cancel(a.id)} className="shrink-0 text-muted hover:text-fg">
                    Cancel
                  </button>
                </li>
              ))}
            </ul>
          </div>
        )}
      </aside>

      <nav aria-label="Games" className="bg-bg px-4 pb-16 pt-6 md:px-10 lg:col-span-2">
        {GROUPS.map((group) => (
          <div key={group.title} className="mb-8">
            <h2 className="text-xl font-extrabold text-fg">{group.title}</h2>
            {group.note && <p className="text-sm text-muted">{group.note}</p>}
            <div className="mt-3 grid grid-cols-2 gap-x-3 gap-y-4 sm:grid-cols-3 lg:grid-cols-4 xl:grid-cols-5">
              {group.games.map((g) => {
                const current = g.id === game.id;
                return (
                  <button key={g.id} type="button" aria-current={current ? "true" : undefined} onClick={() => pick(g.id)} className="group min-w-0 text-left">
                    <span
                      data-art={thumb(g)}
                      className="block aspect-[460/215] bg-surface bg-cover bg-center transition group-hover:brightness-110"
                      style={{ backgroundImage: `url(${thumb(g)})`, boxShadow: current ? `inset 0 -5px 0 ${g.colour}` : undefined }}
                    />
                    <span className={`mt-1.5 block truncate text-sm ${current ? "font-bold text-fg" : "text-fg-2"}`}>{g.name}</span>
                  </button>
                );
              })}
            </div>
          </div>
        ))}
      </nav>

      {asking && <AskModal game={game} email={rent.email} onClose={() => setAsking(false)} onSent={onRefresh} />}
    </div>
  );
}

function AskModal({ game, email, onClose, onSent }: { game: Game; email: string; onClose: () => void; onSent: () => Promise<void> }) {
  const [name, setName] = useState("");
  const [players, setPlayers] = useState(PLAYERS[0]);
  const [note, setNote] = useState("");
  const [sending, setSending] = useState(false);
  const [sent, setSent] = useState(false);

  const send = async (e: React.FormEvent) => {
    e.preventDefault();
    setSending(true);
    try {
      await post("/api/rent/request", { game: game.id, server_name: name, players, note });
      setSent(true);
      await onSent();
    } catch (err) {
      notify.err(err);
    } finally {
      setSending(false);
    }
  };

  return (
    <div className="fixed inset-0 z-50 flex items-end justify-center bg-black/75 sm:items-center sm:p-4" onClick={onClose}>
      <div role="dialog" aria-label={`Request a ${game.name} server`} className="max-h-[92dvh] w-full max-w-lg overflow-y-auto bg-surface" onClick={(e) => e.stopPropagation()}>
        <div className="relative h-32 bg-cover bg-center" style={{ backgroundImage: `url(${art(game)})`, backgroundPositionX: game.focus }}>
          <Button size="icon" variant="secondary" className="absolute right-3 top-3" onClick={onClose} aria-label="Close">
            <X className="h-4 w-4" />
          </Button>
        </div>
        {sent ? (
          <div className="space-y-3 p-5">
            <h2 className="text-2xl font-extrabold text-fg">Request sent</h2>
            <p className="text-sm text-fg-2">
              You asked for a {game.name} server called <strong>{name}</strong>. Jon will write to you at {email}. Nothing has been charged and nothing starts until you've agreed.
            </p>
            <Button variant="primary" className="!h-11 w-full !text-base" onClick={onClose}>
              Done
            </Button>
          </div>
        ) : (
          <form onSubmit={send} className="space-y-4 p-5">
            <h2 className="text-2xl font-extrabold text-fg">{game.name} server</h2>
            <label className="block text-sm font-semibold text-fg">
              Server name
              <Input aria-label="Server name" className="mt-1.5 !h-11 !text-base" value={name} onChange={(e) => setName(e.target.value)} maxLength={40} required autoFocus />
            </label>
            <div>
              <span className="text-sm font-semibold text-fg">How many people will play?</span>
              <div role="radiogroup" aria-label="How many people will play?" className="mt-1.5 grid grid-cols-2 gap-2 sm:grid-cols-4">
                {PLAYERS.map((p) => (
                  <button
                    key={p}
                    type="button"
                    role="radio"
                    aria-checked={players === p}
                    onClick={() => setPlayers(p)}
                    className={`h-11 rounded-sm border text-sm font-semibold ${players === p ? "border-accent bg-accent text-black" : "border-line-strong text-fg-2 hover:text-fg"}`}
                  >
                    {p}
                  </button>
                ))}
              </div>
            </div>
            <label className="block text-sm font-semibold text-fg">
              Anything else? <span className="font-normal text-muted">(mods you want, when you want to start)</span>
              <textarea className={`${inputClass} mt-1.5 !h-20 py-2 !text-sm`} value={note} onChange={(e) => setNote(e.target.value)} maxLength={500} />
            </label>
            <p className="text-sm text-muted">Price isn't set yet. Sending this doesn't charge you or commit you to anything.</p>
            <Button type="submit" variant="primary" disabled={sending || !name.trim()} className="!h-12 w-full !text-lg">
              Send request
            </Button>
          </form>
        )}
      </div>
    </div>
  );
}
