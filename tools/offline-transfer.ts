// Offline differential for one recorded remote-inventory round trip.
// The plan (item, quantity, container actor/class/location, initial slot and
// receipt flags) is derived from the decoded recording. The Rust adapter
// (`offline_effects --transfer` example) receives only those identities, boots the
// restored fixture, and drives the real transfer handlers. This module then
// compares the decoded Rust transfer effects and the adapter's authoritative
// stack states (before/each control/after, plus saved ownership) against the
// stock receipts. Exit 0 observed match, 1 difference, 2 incomplete/error.
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { buildOffline, itemId, objectId } from "./offline-effects.ts";
import { inventoryReference, restoreInputs } from "./offline-inventory.ts";
import { recordingEvidence } from "./recording-evidence.ts";

const root = resolve(import.meta.dir, "..");
const toRemote = "ServerTransferToRemoteInventory", fromRemote = "ServerTransferFromRemoteInventory";
const transferEvents = ["ClientUpdateItemQuantity", "ClientRemoveActorItem", "ClientAddActorItem"];

type Row = {
  line?: number; dir: string; kind: string; name?: string; class?: string; guid?: number;
  args?: Record<string, unknown>; detail?: string;
};
export type TransferPlan = {
  survivor: string;
  itemID: [number, number]; quantity: number; actorClass: string; inventoryClass: string;
  location: [number, number, number]; itemPath: string; initialSlot: number; pawnClass: string;
  remoteItems: string[];
  deposit: NonNullable<ReturnType<typeof recordingEvidence>["evidence"]["deposit"]["receipts"][number]>;
  withdraw: NonNullable<ReturnType<typeof recordingEvidence>["evidence"]["withdraw"]["receipts"][number]>;
};

function parseRows(text: string): Row[] {
  return text.split("\n").flatMap((line, i) => {
    if (!line.trim()) return [];
    const e = JSON.parse(line) as Row;
    return [{ ...e, line: i + 1 }];
  });
}

function refDetail(row: Row, guid: number) {
  const hex = new RegExp(`(?:^|;)ref:${guid}=([0-9a-f]+)`, "i").exec(row.detail ?? "")?.[1];
  if (!hex) throw Error(`Missing inventory reference at line ${row.line}`);
  const bytes = Buffer.from(hex, "hex");
  if (bytes.length < 9) throw Error(`Malformed inventory reference at line ${row.line}`);
  const actorGuid = bytes.readUInt32LE(0), len = bytes.readUInt32LE(4);
  if (bytes.length !== 8 + len || bytes[8 + len - 1] !== 0) throw Error(`Malformed inventory reference at line ${row.line}`);
  return { actorGuid, name: bytes.toString("utf8", 8, 8 + len - 1) };
}

export function transferPlan(text: string): TransferPlan {
  const { evidence } = recordingEvidence(text);
  if (evidence.roundTrips.length !== 1 || evidence.deposit.receipts.length !== 1 ||
      evidence.withdraw.receipts.length !== 1)
    throw Error("Need exactly one deposited and withdrawn full-stack round trip in the recording");
  const rows = parseRows(text);
  const at = (line: number) => rows.find(e => e.line === line);
  const depositRow = at(evidence.deposit.receipts[0].request), withdrawRow = at(evidence.withdraw.receipts[0].request);
  if (!depositRow || !withdrawRow) throw Error("Transfer request rows missing");
  const id = itemId(depositRow.args?.itemID);
  if (itemId(withdrawRow.args?.itemID) !== id) throw Error("Round trip items differ");
  const [lo, hi] = id.split(" ").map(Number) as [number, number];
  const quantity = depositRow.args?.requestedQuantity;
  if (withdrawRow.args?.requestedQuantity !== quantity || typeof quantity !== "number" ||
      !Number.isInteger(quantity) || quantity < 1)
    throw Error("Round trip quantities differ or are invalid");
  // The adapter speaks only the plain full-stack form observed here.
  if (depositRow.args?.bAlsoTryToEqup !== false || withdrawRow.args?.bEquipItem !== false ||
      withdrawRow.args?.ToSlotIndex !== -1)
    throw Error("Unsupported transfer flags in recording");
  const remote = objectId(depositRow.args?.inventoryComp);
  if (objectId(withdrawRow.args?.inventoryComp) !== remote) throw Error("Round trip containers differ");
  const ref = refDetail(depositRow, remote);
  const inventoryClass = ref.name.replace(/\d+$/, "");
  if (!inventoryClass) throw Error("Missing container inventory class in recording");
  const spawnRow = rows.find(e => e.dir === "S2C" && e.kind === "spawn" && e.guid === ref.actorGuid);
  const loc = /loc=\[([-\d.]+),([-\d.]+),([-\d.]+)\]/.exec(spawnRow?.detail ?? "");
  if (!spawnRow?.class || !loc) throw Error("Container actor spawn missing from recording");
  const possession = rows.find(e => e.dir === "C2S" && e.kind === "rpc" && e.name === "ServerAcknowledgePossession");
  const pawn = possession ? objectId(possession.args?.P) : 0;
  const pawnClass = rows.find(e => e.dir === "S2C" && e.kind === "spawn" && e.guid === pawn)?.class;
  if (!pawnClass) throw Error("Possessed pawn spawn missing from recording");
  const { stock, survivor } = inventoryReference(text);
  const initial = stock.snapshots.flatMap(s => s.items).find(i => i.id === id);
  if (!initial) throw Error("Transferred stack missing from the initial inventory snapshots");
  const initialSlot = Number(initial.fields.slot_index);
  if (!Number.isInteger(initialSlot) || initialSlot < 1 || evidence.withdraw.receipts[0].restoredSlot !== initialSlot)
    throw Error("Withdrawn stack does not restore its initial slot in the recording");
  // The container's own snapshot (viewed before the deposit) names which
  // saved bin this is when several share a class and location.
  const viewRow = rows.find(e => e.dir === "C2S" && e.kind === "rpc" && e.name === "ServerActorViewRemoteInventory" &&
    e.line !== undefined && e.line < depositRow.line! && objectId(e.args?.InventoryComp) === remote);
  const remoteItems: string[] = [];
  if (viewRow) {
    let open = false;
    for (const e of rows) {
      if (!e.line || e.line <= viewRow.line! || e.line >= depositRow.line!) continue;
      if (e.name === "ClientStartReceivingActorItems" && objectId(e.args?.forInventory) === remote &&
          e.args?.bEquippedItems === false) open = true;
      else if (open && e.name === "ClientAddActorItem" && objectId(e.args?.forInventory) === remote)
        remoteItems.push(itemId(e.args?.ItemInfo));
      else if (open && e.name === "ClientFinishedReceivingActorItems" && e.args?.bEquippedItems === false) break;
    }
  }
  return {
    survivor, itemID: [lo, hi], quantity, actorClass: spawnRow.class, inventoryClass,
    location: loc.slice(1).map(Number) as [number, number, number],
    itemPath: initial.fields.path.toLowerCase(), initialSlot, pawnClass, remoteItems,
    deposit: evidence.deposit.receipts[0], withdraw: evidence.withdraw.receipts[0],
  };
}

type Phase = { events: Row[] };
export function compareTransfer(plan: TransferPlan, output: string) {
  const problems: string[] = [];
  const header = (re: RegExp) => re.exec(output)?.slice(1).map(Number);
  const survivor = /^survivor (\d+)\r?$/m.exec(output)?.[1];
  const pawn = header(/^pawn (\d+)\r?$/m)?.[0];
  const inv = header(/^inventory (\d+) (\d+)\r?$/m);
  const box = header(/^container (\d+) (\d+) (\d+)\r?$/m);
  if (!survivor || survivor!==plan.survivor || !pawn || !inv || !box || !output.trimEnd().endsWith("\ndrained"))
    throw Error("Rust replay header missing or replay did not drain");
  const [controller, ownInv] = inv;
  const [, remoteInv] = box;
  const phases = new Map<string, Phase>();
  let current: Phase = { events: [] };
  const states = new Map<string, number[]>();
  const saved = new Map<string, string[]>();
  for (const line of output.split("\n")) {
    if (line.startsWith("event ")) {
      if (!current) throw Error("Replay event before first phase");
      current.events.push(JSON.parse(line.slice(6)));
    } else if (line.startsWith("end ")) {
      const name = line.slice(4).trim();
      if (phases.has(name)) throw Error("Duplicate replay phase " + name);
      phases.set(name, current ?? { events: [] });
      current = { events: [] };
    } else if (line.startsWith("state ")) {
      const f = line.split(" ");
      states.set(f[1], [Number(f[2]), Number(f[3])]);
      const cls = plan.itemPath.split(".").at(-1)?.toLowerCase();
      if ((f[2] !== "0" && f[4]?.toLowerCase() !== cls) || (f[3] !== "0" && f[5]?.toLowerCase() !== cls))
        problems.push(`state ${f[1]} names a different stack class`);
    } else if (line.startsWith("saved ")) {
      const f = line.split(" ");
      saved.set(f[1], f.slice(2));
    }
  }
  const idText = plan.itemID.join(" ");
  const forItem = (e: Row) => {
    try {
      const raw = e.name === "ClientAddActorItem" ? e.args?.ItemInfo : e.args?.ItemId;
      return itemId(raw) === idText;
    } catch { return false; }
  };
  const itemField = (info: unknown, field: string) =>
    new RegExp(`${field}: ([^,]+),`).exec(String(info))?.[1];
  const checkSequence = (phase: string, receipt: TransferPlan["deposit"], source: number, dest: number, restored?: number) => {
    const events = (phases.get(phase)?.events ?? []).filter(e => transferEvents.includes(e.name ?? "") && forItem(e));
    const names = events.map(e => e.name);
    const expected = [
      ...(receipt.zeroed ? ["ClientUpdateItemQuantity"] : []),
      "ClientRemoveActorItem", "ClientAddActorItem", ...(restored ? ["ClientAddActorItem"] : []),
    ];
    if (JSON.stringify(names) !== JSON.stringify(expected)) {
      problems.push(`${phase} wire sequence ${JSON.stringify(names)} != stock ${JSON.stringify(expected)}`);
      return;
    }
    let at = 0;
    if (receipt.zeroed) {
      const zero = events[at++];
      if (objectId(zero.args?.forInventory) !== source || zero.args?.ItemQuantity !== 0)
        problems.push(`${phase} zeroed quantity names the wrong inventory or count`);
    }
    const removed = events[at++];
    if (objectId(removed.args?.forInventory) !== source || removed.args?.showHUDMessage !== receipt.removeNotice)
      problems.push(`${phase} removal names the wrong inventory or notice flag`);
    const added = events[at++];
    const checkAdd = (e: Row, slot: number) => {
      if (objectId(e.args?.forInventory) !== dest || e.args?.ShowHUDNotification !== receipt.addNotice ||
          e.args?.bEquipItem !== receipt.equipped)
        problems.push(`${phase} addition names the wrong inventory or flags`);
      // Same quantity encoding as the stock receipts: the wire value is one
      // less than the requested stack size (recording-evidence's count rule).
      if (itemId(e.args?.ItemInfo) !== idText || Number(itemField(e.args?.ItemInfo, "slot_index")) !== slot ||
          Number(itemField(e.args?.ItemInfo, "item_quantity")) !== plan.quantity - 1)
        problems.push(`${phase} addition ItemInfo identity, slot or quantity differs`);
      if (/(?:^|;)item_path=([^;]+)/.exec(e.detail ?? "")?.[1]?.toLowerCase() !== plan.itemPath)
        problems.push(`${phase} addition ItemInfo path differs`);
      if (e.guid !== controller) problems.push(`${phase} addition arrived on the wrong controller`);
    };
    checkAdd(added, 0);
    if (restored) {
      const second = events[at];
      checkAdd(second, restored);
      if (String(second.args?.ItemInfo) !== String(added.args?.ItemInfo).replace(", slot_index: 0,", `, slot_index: ${restored},`))
        problems.push(`${phase} restored-slot addition differs beyond the slot`);
    }
  };
  const expectState = (phase: string, own: number, remote: number) => {
    const s = states.get(phase);
    if (!s || s[0] !== own || s[1] !== remote || s[0] + s[1] !== plan.quantity)
      problems.push(`state ${phase} is ${JSON.stringify(s)}, expected own=${own} remote=${remote} conserved`);
  };
  for (const phase of ["initial", "open", "control-withdraw-before-deposit", "control-unknown-remote"])
    expectState(phase, plan.quantity, 0);
  expectState("deposit", 0, plan.quantity);
  expectState("control-deposit-again", 0, plan.quantity);
  expectState("withdraw", plan.quantity, 0);
  expectState("control-withdraw-again", plan.quantity, 0);
  for (const phase of ["control-withdraw-before-deposit", "control-unknown-remote", "control-deposit-again", "control-withdraw-again"]) {
    const leaked = (phases.get(phase)?.events ?? []).filter(e => transferEvents.includes(e.name ?? "") && forItem(e));
    if (leaked.length) problems.push(`control ${phase} emitted ${leaked.length} transfer events for the stack`);
  }
  checkSequence("deposit", plan.deposit, ownInv, remoteInv);
  checkSequence("withdraw", plan.withdraw, remoteInv, ownInv, plan.withdraw.restoredSlot);
  const savedDeposit = saved.get("deposit"), savedWithdraw = saved.get("withdraw");
  if (!savedDeposit || savedDeposit[0] !== plan.actorClass || Number(savedDeposit[1]) !== plan.quantity || savedDeposit[2] !== "1")
    problems.push(`saved deposit owner is ${JSON.stringify(savedDeposit)}, expected the container with one bag link`);
  if (!savedWithdraw || savedWithdraw[0] !== plan.pawnClass || Number(savedWithdraw[1]) !== plan.quantity || savedWithdraw[2] !== "1")
    problems.push(`saved withdraw owner is ${JSON.stringify(savedWithdraw)}, expected the survivor pawn with one bag link`);
  return { status: problems.length ? "different" : "observed-match", problems, states: Object.fromEntries(states), saved: Object.fromEntries(saved) };
}

export async function offlineTransfer(args: string[], onReport?: (file: string) => void, prepared?: string) {
  const begin = performance.now();
  const { text, fixture } = restoreInputs(args, "inventory");
  const plan = transferPlan(text);
  const ref = inventoryReference(text);
  const base = join(root, "target", "offline-effects");
  mkdirSync(base, { recursive: true });
  const dir = mkdtempSync(join(base, "transfer-"));
  let binary = prepared;
  let output = "";
  const scratch = join(dir, "scratch");
  const digest = (data: string | Buffer) => new Bun.CryptoHasher("sha256").update(data).digest("hex");
  let adapter: string;
  try {
    binary ??= buildOffline(dir);
    adapter=digest(readFileSync(binary));
    mkdirSync(join(scratch, "config"), { recursive: true });
    writeFileSync(join(scratch, "fixture.ark"), fixture.save);
    writeFileSync(join(scratch, "survivor.arkprofile"), fixture.profile);
    if (fixture.gameIni) writeFileSync(join(scratch, "config", "Game.ini"), fixture.gameIni);
    if (fixture.actorDefaults) writeFileSync(join(scratch, "config", "actor-defaults.tsv"), fixture.actorDefaults);
    const spec = [
      ["container", plan.actorClass, plan.inventoryClass, ...plan.location,
        plan.remoteItems.length ? plan.remoteItems.map(s => s.replace(" ", ":")).join(",") : "-"].join(" "),
      ["item", ...plan.itemID, plan.quantity].join(" "),
    ].join("\n") + "\n";
    const stdin = join(scratch, "inputs.txt"), stdout = join(dir, "rust.txt");
    writeFileSync(stdin, spec);
    const replay = Bun.spawn([binary, "--transfer", fixture.content,
      ...(fixture.supplement ? ["--supplement", fixture.supplement] : []), ...ref.mods],
      { cwd: scratch, stdin: Bun.file(stdin), stdout: Bun.file(stdout), stderr: "pipe", timeout: 180000,
        env: { ...process.env, OPENARK_NO_STEAM_MASTER: "1", OPENARK_PHYSICS_CACHE_DIR: join(base, "physics") } });
    const [code, stderr] = await Promise.all([replay.exited, new Response(replay.stderr).text()]);
    if (code !== 0) throw Error("Rust transfer replay failed (boundary): " + stderr.slice(-800));
    output = readFileSync(stdout, "utf8");
    if (digest(readFileSync(binary))!==adapter) throw Error("Transfer adapter changed during replay");
  } catch (err) {
    writeFileSync(join(dir, "report.json"), JSON.stringify({ status: "incomplete", plan, error: String(err) }, null, 2) + "\n");
    onReport?.(join(dir, "report.json"));
    throw err;
  } finally {
    rmSync(scratch, { recursive: true, force: true });
  }
  const result = compareTransfer(plan, output);
  const scope = "One recorded full-stack deposit/withdraw round trip through the real Rust transfer handlers on the restored fixture. " +
    "Wire receipts, live stack conservation (including wrong-owner and unknown-remote controls) and saved ownership after each move. " +
    "ServerActorViewRemoteInventory snapshot RPC and split/merged stacks are not replayed.";
  const report = { scope, plan, ...result, capture: digest(text), adapter, responseHash:digest(output),
    save:digest(fixture.save),profile:digest(fixture.profile),gameIni:fixture.gameIni && digest(fixture.gameIni),
    actorDefaults:fixture.actorDefaults && digest(fixture.actorDefaults),
    totalMs: performance.now() - begin };
  writeFileSync(join(dir, "report.json"), JSON.stringify(report, null, 2) + "\n");
  onReport?.(join(dir, "report.json"));
  console.log(result.status, result.problems, scope);
  console.log("report", join(dir, "report.json"));
  return result.status === "different" ? 1 : 0;
}

if (import.meta.main) {
  try {
    process.exit(await offlineTransfer(process.argv.slice(2)));
  } catch (err) {
    console.error(String(err));
    process.exit(2);
  }
}
