// `rig.ts drive`: play the running rig ARK like a player, over one connection to the game's agent pipe
// (`\\.\pipe\openark-agent-<pid>`, one JSON line each way) instead of one OpenARK.exe process per call.
// The game answers on its next tick, so a step costs about a frame; the work in the game is microseconds
// (`tree` reports it as handled_us).
import { connect, type Socket } from "node:net";

export type AgentRequest = { op: string } & Record<string, unknown>;
export interface AgentResponse {
  ok: boolean;
  error?: string | null;
  text?: string | null;
  state?: unknown;
  ui?: unknown;
}

export const DRIVE_USAGE = `drive [--owner <who>] [--slot <slot>] [--json] tree | state | ui | act <step>...
  tree     screen, your inventory and the open remote one (item ids), hotbar, what you aim at (with its use menu), nearby dinos
  act      each step is one player action, in order, stopping at the first failure:
             inventory | access-inventory (F on the aimed target) | target | look-at:<dino or structure class>[:<level>] | look:<yaw>:<pitch>
             menu:<label> (pick that entry of the aimed target's radial/use menu; a miss lists the entries)
             key:<UE key>[:press|release] (F, I, E, One, SpaceBar, LeftMouseButton, ...)
             deposit:item=<name>|id=<a>:<b>,target=<class>[,qty=<n>][,equip=1] | withdraw:... | craft:item=<engram> (yours, or the open station's)
             level:<stat> | learn:<engram> (stock drops the craft of an unlearned engram; the tree lists learned ones)
             use:item=<name>|id=<a>:<b> (ARK's use on an item, in the open container if it is there, else yours)
             hotbar-assign:item=<name>|id=<a>:<b>,slot=<0-9> | hotbar:<0-9> | place:equip:item=<name> | place:confirm:item=<name>
             click:<button> | fill:<field>=<text> | close | wait:world|menu|pawn|loading_done|remote_inventory | sleep:<ms>
             console:<command> (what a player types in the console)
             any other \`game action\` name (jump, use, fire, reload, eat, drink, emote:<n>, ...)`;

const WAIT_MS = 30_000;

/** One `act` step as the request the game reads. */
export function stepRequest(step: string): AgentRequest {
  const colon = step.indexOf(":");
  const head = colon < 0 ? step : step.slice(0, colon);
  const rest = colon < 0 ? "" : step.slice(colon + 1);
  switch (head) {
    case "click":
      if (!rest) throw new Error("click needs a button: click:<button>");
      return { op: "ui_click", target: rest };
    case "learn":
      if (!rest) throw new Error("learn needs an engram: learn:Campfire");
      return { op: "learn_engram", name: rest };
    case "level":
      if (!rest) throw new Error("level needs a stat: level:weight");
      return { op: "level_up", stat: rest };
    case "fill": {
      const eq = rest.indexOf("=");
      if (eq <= 0) throw new Error("fill needs a field and text: fill:<field>=<text>");
      return { op: "ui_fill", field: rest.slice(0, eq), text: rest.slice(eq + 1) };
    }
    case "console":
      if (!rest) throw new Error("console needs a command: console:stat fps");
      return { op: "console", command: rest };
    case "close":
      return { op: "ui_close" };
    case "wait":
      if (!rest) throw new Error("wait needs a condition: wait:remote_inventory");
      return { op: "wait_for", what: rest, timeout_ms: WAIT_MS };
    case "look": {
      const [yaw, pitch = 0] = rest.split(":").map(Number);
      if (!rest || !Number.isFinite(yaw) || !Number.isFinite(pitch)) throw new Error("look needs degrees: look:<yaw>:<pitch>");
      return { op: "look", yaw, pitch };
    }
    case "sleep": {
      // Game time a player also waits (a swing's cooldown); nothing is sent.
      const ms = Number(rest);
      if (!(ms > 0 && ms <= WAIT_MS)) throw new Error(`sleep needs milliseconds up to ${WAIT_MS}: sleep:800`);
      return { op: "sleep", ms };
    }
    default:
      return { op: "action", name: step };
  }
}

/** A line-per-request client for one game's agent pipe. */
export async function openPipe(path: string): Promise<{ call: (req: AgentRequest) => Promise<AgentResponse>; close: () => void }> {
  const dial = () => new Promise<Socket>((res, rej) => {
    const s = connect(path);
    s.once("connect", () => res(s));
    s.once("error", rej);
  });
  // The game puts the pipe back up a moment after each caller leaves.
  let socket: Socket | undefined;
  for (const until = performance.now() + 3000; !socket;) {
    try {
      socket = await dial();
    } catch (e) {
      if (performance.now() > until) throw e;
      await Bun.sleep(20);
    }
  }
  let buf = "";
  let waiting: { res: (r: AgentResponse) => void; rej: (e: Error) => void } | null = null;
  const fail = (e: Error) => {
    waiting?.rej(e);
    waiting = null;
  };
  socket.setEncoding("utf8");
  socket.on("data", (d: string) => {
    buf += d;
    const nl = buf.indexOf("\n");
    if (nl < 0 || !waiting) return;
    const line = buf.slice(0, nl);
    buf = buf.slice(nl + 1);
    const w = waiting;
    waiting = null;
    try {
      w.res(JSON.parse(line) as AgentResponse);
    } catch {
      w.rej(new Error(`the game answered something that is not JSON: ${line.slice(0, 300)}`));
    }
  });
  socket.on("error", fail);
  socket.on("close", () => fail(new Error("the game closed the agent pipe (it exited or swapped its payload)")));
  return {
    call: (req) => new Promise((res, rej) => {
      waiting = { res, rej };
      socket.write(`${JSON.stringify(req)}\n`);
    }),
    close: () => void socket.end(),
  };
}

/** Run `drive <verb> ...` against the game with `pid`. Prints one result per step; returns the exit code. */
export async function drive(args: string[], pid: number, out: (s: string) => void = console.log, pipePath = `\\\\.\\pipe\\openark-agent-${pid}`): Promise<number> {
  const json = args.includes("--json");
  const [verb, ...steps] = args.filter((a) => a !== "--json");
  const requests: Array<[string, AgentRequest]> = verb === "tree" ? [["tree", { op: "action", name: "tree" }]]
    : verb === "state" ? [["state", { op: "state" }]]
    : verb === "ui" ? [["ui", { op: "ui" }]]
    : verb === "act" && steps.length ? steps.map((s) => [s, stepRequest(s)])
    : [];
  if (!requests.length) {
    out(`usage: bun tools/accept/rig.ts ${DRIVE_USAGE}`);
    return 2;
  }
  const pipe = await openPipe(pipePath).catch((e: Error) => {
    throw new Error(`no game is answering on ${pipePath} (${e.message}): \`bun tools/accept/rig.ts up --owner <who> --map TheIsland\` first`);
  });
  try {
    for (const [name, req] of requests) {
      if (req.op === "sleep") {
        await Bun.sleep(req.ms as number);
        continue;
      }
      const t0 = performance.now();
      const r = await pipe.call(req);
      const ms = Math.round((performance.now() - t0) * 10) / 10;
      const body = verb === "state" ? r.state : verb === "ui" ? r.ui : r.text;
      const text = typeof body === "string" ? body : JSON.stringify(body ?? null);
      if (verb !== "act") {
        if (!r.ok) {
          out(r.error ?? "failed");
          return 1;
        }
        out(json ? text : JSON.stringify(JSON.parse(text), null, 1));
      } else if (json) {
        out(JSON.stringify({ step: name, ms, ...r }));
      } else {
        out(`${r.ok ? "ok  " : "FAIL"} ${ms} ms  ${name}  ${r.ok ? (r.text ?? "") : (r.error ?? "")}`);
      }
      if (!r.ok) return 1;
    }
    return 0;
  } finally {
    pipe.close();
  }
}
