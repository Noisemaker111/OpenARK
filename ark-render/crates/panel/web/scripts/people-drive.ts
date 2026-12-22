// The People page, for real: starts a dev panel, then in a hidden Chrome the owner adds people, each
// opens their link and tries things, and the owner removes one. Pictures and a pass/fail list come out.
//   bun scripts/people-drive.ts <ark binary> <output folder> [panel.json to copy, secrets already removed] [status.json]
// A status.json ({maps, installed, join} from a real panel) is shown in place of the dev panel's stopped maps.
// Safe on a machine that hosts real maps: its own folder and port, and it cannot reach systemd.
import { chmodSync, mkdirSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const [bin, out = "shots", from, statusFrom] = process.argv.slice(2);
const shown = statusFrom ? readFileSync(statusFrom, "utf8") : "";
mkdirSync(out, { recursive: true });

const dir = mkdtempSync(join(tmpdir(), "people-"));
const PORT = 18000 + Math.floor(Math.random() * 1000);
const BASE = `http://127.0.0.1:${PORT}`;
const SECRETS = ["fakejoinpw", "fakeadminpw"];
const cfgPath = join(dir, "panel.json");
// The panel finds these by name, so stand-ins first on PATH keep it away from the machine's real units.
const stubs = join(dir, "stubs");
mkdirSync(stubs);
for (const name of ["systemctl", "sudo", "journalctl", "watch-run"]) {
  writeFileSync(join(stubs, name), "#!/bin/sh\nexit 1\n");
  chmodSync(join(stubs, name), 0o755);
}
const env = { ...process.env, ARK_CONFIG: cfgPath, PATH: `${stubs}:${process.env.PATH}` };
if (!from) Bun.spawnSync([bin, "init", join(dir, "ark"), "localhost"], { env });
const cfg = JSON.parse(readFileSync(from ?? cfgPath, "utf8"));
Object.assign(cfg, { listen: `127.0.0.1:${PORT}`, public_host: "localhost", ark_dir: join(dir, "ark"), steamcmd: join(dir, "steamcmd.sh"), allow_password_login: false, roles_on: true, signups_on: true });
if (!from) Object.assign(cfg, { owner_emails: ["owner@dev.test"], friend_emails: ["friend@dev.test"] });
Object.assign(cfg.game, { server_password: SECRETS[0], admin_password: SECRETS[1] });
mkdirSync(join(dir, "ark"), { recursive: true });
writeFileSync(cfgPath, JSON.stringify(cfg));

const panel = Bun.spawn([bin, "serve"], { env, stdout: "pipe", stderr: "inherit" });
// Keep reading after it is up: a closed pipe would panic the panel on its next line.
await new Promise<void>((up) => void (async () => {
  for await (const chunk of panel.stdout) if (new TextDecoder().decode(chunk).includes("ark panel on")) up();
})());

const chrome = process.env.CHROME ?? "google-chrome";
const browser = Bun.spawn([chrome, "--headless=new", "--no-sandbox", "--hide-scrollbars", "--mute-audio", "--remote-debugging-port=0", `--user-data-dir=${mkdtempSync(join(tmpdir(), "chrome-"))}`, "about:blank"], { stdout: "ignore", stderr: "pipe" });
let step = "starting";
let failed = 0;
const finish = (code: number) => {
  browser.kill();
  panel.kill();
  process.exit(code);
};
let onScreen = async () => "";
setTimeout(async () => {
  console.error(`gave up after 90 s at: ${step}\n${errors.join("\n")}\non screen:\n${(await onScreen()).slice(0, 1500)}`);
  finish(2);
}, 90_000);

const wsUrl = await new Promise<string>((done, fail) => {
  let said = "";
  void (async () => {
    for await (const chunk of browser.stderr) {
      if (said.length < 20_000) said += new TextDecoder().decode(chunk);
      const hit = /DevTools listening on (ws:\S+)/.exec(said);
      if (hit) done(hit[1]);
    }
    fail(new Error(`Chrome did not start: ${said}`));
  })();
});
const ws = new WebSocket(wsUrl);
await new Promise((r) => (ws.onopen = r));
let seq = 0;
const waiting = new Map<number, (v: any) => void>();
const loads = new Map<string, () => void>();
const errors: string[] = [];
ws.onmessage = (e) => {
  const m = JSON.parse(String(e.data));
  if (m.id) waiting.get(m.id)?.(m.result ?? m.error);
  else if (m.method === "Page.loadEventFired") loads.get(m.sessionId)?.();
  else if (m.method === "Runtime.exceptionThrown") errors.push(`${step}: ${m.params.exceptionDetails.exception?.description ?? m.params.exceptionDetails.text}`);
};
const send = (method: string, params: object = {}, sessionId?: string) =>
  new Promise<any>((r) => {
    waiting.set(++seq, r);
    ws.send(JSON.stringify({ id: seq, method, params, sessionId }));
  });

/** One person: their own cookies, their own window. */
async function person(width: number, height: number, asSite = false) {
  const size = (w: number, h: number) => ((width = w), (height = h), s("Emulation.setDeviceMetricsOverride", { width: w, height: h, deviceScaleFactor: w < 600 ? 2 : 1, mobile: w < 600 }));
  const { browserContextId } = await send("Target.createBrowserContext");
  const { targetId } = await send("Target.createTarget", { url: "about:blank", browserContextId });
  const { sessionId } = await send("Target.attachToTarget", { targetId, flatten: true });
  const s = (method: string, params: object = {}) => send(method, params, sessionId);
  await s("Page.enable");
  await s("Runtime.enable");
  if (shown) {
    await s("Page.addScriptToEvaluateOnNewDocument", {
      source: `{ const real = window.fetch; window.fetch = async (url, opts) => { const r = await real(url, opts);
        if (url !== '/api/status' || !r.ok || window.__raw) return r;
        return new Response(JSON.stringify({ ...await r.json(), ...${shown} }), { status: 200 }); }; }`,
    });
  }
  // The sign-in page as the real site would show it: Google, and no test form.
  if (asSite) {
    await s("Page.addScriptToEvaluateOnNewDocument", {
      source: `{ const real = window.fetch; window.fetch = async (url, opts) => { const r = await real(url, opts);
        return url === '/api/auth/info' ? new Response(JSON.stringify({ ...await r.json(), google: true, test_signup: false })) : r; }; }`,
    });
  }
  await size(width, height);
  const js = async (expression: string) => {
    const r = await s("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true });
    if (r.exceptionDetails) errors.push(`${step}: script: ${r.exceptionDetails.exception?.description}`);
    return r.result?.value;
  };
  /** Waits for the page itself to say so; no timers. */
  const until = (test: string) =>
    (onScreen = async () => `waiting for ${test}\n${await js("'TOAST ' + (document.querySelector('[data-sonner-toaster]')?.innerText) + '\\nFORM ' + [...document.querySelectorAll('form input, form select')].map(e => e.value + ' valid=' + e.checkValidity()).join(', ') + '\\n' + document.body.innerText")}`) &&
    js(`new Promise(done => { const ok = () => { try { return ${test} } catch { return false } };
      if (ok()) return done(true);
      new MutationObserver((_, o) => { if (ok()) { o.disconnect(); done(true) } }).observe(document, { childList: true, subtree: true, characterData: true, attributes: true }) })`);
  const text = (t: string) => until(`document.body.innerText.includes(${JSON.stringify(t)})`);
  const go = async (path: string) => {
    // A change of only the #part loads nothing, so start from a blank page.
    const blank = new Promise<void>((r) => loads.set(sessionId, r));
    await s("Page.navigate", { url: "about:blank" });
    await blank;
    const loaded = new Promise<void>((r) => loads.set(sessionId, r));
    await s("Page.navigate", { url: path.startsWith("http") ? path : BASE + path });
    await loaded;
  };
  const click = async (label: string) => {
    const find = `[...document.querySelectorAll('button,a')].find(b => b.offsetParent && b.textContent.trim().startsWith(${JSON.stringify(label)}))`;
    await until(`!!${find}`);
    await js(`${find}.click()`);
  };
  const fill = async (label: string, value: string) => {
    await until(`!!document.querySelector('[aria-label=${JSON.stringify(label)}]')`);
    await js(`(() => { const e = document.querySelector('[aria-label=${JSON.stringify(label)}]');
      Object.getOwnPropertyDescriptor(Object.getPrototypeOf(e), 'value').set.call(e, ${JSON.stringify(value)});
      e.dispatchEvent(new Event(e.tagName === 'SELECT' ? 'change' : 'input', { bubbles: true })) })()`);
  };
  const call = (method: string, path: string, body?: object) =>
    js(`fetch(${JSON.stringify(path)}, { method: ${JSON.stringify(method)}, headers: { 'X-Ark-Panel': '1', 'content-type': 'application/json' }${body ? `, body: ${JSON.stringify(JSON.stringify(body))}` : ""} })
      .then(async r => ({ status: r.status, body: await r.text() }))`) as Promise<{ status: number; body: string }>;
  const shot = async (name: string, screenOnly = false) => {
    await js(`Promise.all([...[...document.images].map(i => (i.loading = 'eager', i.decode().catch(() => {}))),
      ...[...document.querySelectorAll('[data-art]')].map(e => new Promise(r => { const i = new Image(); i.onload = i.onerror = r; i.src = e.dataset.art }))])
      .then(() => document.fonts.ready).then(() => new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r))))`);
    const page = await js(`({ w: document.documentElement.scrollWidth, h: document.documentElement.scrollHeight })`);
    if (page.w > width) check(`${name}: nothing scrolls sideways`, false, `${page.w}px`);
    const png = await s("Page.captureScreenshot", { format: "png", captureBeyondViewport: true, clip: { x: 0, y: 0, width, height: screenOnly ? height : Math.max(height, page.h), scale: 1 } });
    await Bun.write(join(out, `${name}.png`), Buffer.from(png.data, "base64"));
  };
  const buttons = () => js(`[...document.querySelectorAll('button,a')].filter(b => b.offsetParent && !b.matches(':disabled')).map(b => b.textContent.trim()).filter(Boolean)`) as Promise<string[]>;
  return { size, go, click, fill, text, until, js, call, shot, buttons };
}

function check(what: string, ok: boolean, saw: unknown = "") {
  if (!ok) failed++;
  console.log(`${ok ? "ok  " : "FAIL"} ${what}${ok ? "" : ` (${String(saw).slice(0, 200)})`}`);
}

const token = readFileSync(join(dir, "ark", ".token"), "utf8").trim();
const asCommand = async (path: string, body: object = {}) =>
  (await fetch(BASE + path, { method: "POST", headers: { authorization: `Bearer ${token}`, "content-type": "application/json" }, body: JSON.stringify(body) })).json() as Promise<any>;

step = "owner signs in";
const people = await asCommand("/api/v1/people");
const me = people.people.find((p: any) => p.grants.some((g: any) => g.role === "Owner"));
const owner = await person(1440, 900);
await owner.go((await asCommand("/api/v1/people/link", { id: me.id })).invite);
await owner.shot("1-invite");
await owner.click("Accept and sign in");
await owner.text("Playing now");
await owner.shot("2-owner-home");
const ownerHome = await owner.buttons();
if (shown) check("owner can join, restart and stop from the list", ["Play", "Restart", "Stop"].every((w) => ownerHome.includes(w)), ownerHome.join(", "));
await owner.size(390, 844);
await owner.shot("2b-owner-home-phone");
await owner.size(1440, 900);

const add = async (name: string, role: string) => {
  step = `owner adds ${name}`;
  await owner.go("/access");
  await owner.text("Add someone");
  await owner.fill("Name or Google email", name);
  await owner.click(role);
  await owner.click("Add and get link");
  await owner.text(`Send this to ${name}`);
  return (await owner.js(`document.querySelector('code.font-mono').textContent`)) as string;
};
const samLink = await add("Sam", "Manager");
const kitLink = await add("Kit", "Helper");
await owner.shot("3-owner-people");
// What the owner's pages read, for shots.ts to replay without a server.
const fixtures: Record<string, unknown> = {};
for (const path of ["/api/status", "/api/me", "/api/auth/info", "/api/settings", "/api/hub/overview", "/api/hub/whitelist", "/api/friends", "/api/backups", "/api/logs", "/api/client/info", "/api/v1/people", "/api/diagnostics"]) {
  const r = await owner.call(path === "/api/v1/people" ? "POST" : "GET", path);
  if (r.status === 200) fixtures[path] = JSON.parse(r.body);
}
writeFileSync(join(out, "fixtures.json"), JSON.stringify(fixtures));
await owner.size(390, 844);
await owner.shot("3b-owner-people-phone");
await owner.size(1440, 900);

step = "Sam signs in";
const sam = await person(1440, 900);
await sam.go(new URL(samLink).pathname);
await sam.click("Accept and sign in");
await sam.text("Sam");
await sam.shot("4-manager-home");
await sam.go("/access");
await sam.text("People");
await sam.shot("5-manager-people");
check("Manager gets no add-a-person form", !(await sam.buttons()).some((b) => b.startsWith("Add and get link")));
await sam.go("/");
await sam.text("Playing now");
await sam.shot("6-manager-play");
const saved = await sam.call("PUT", "/api/settings", { game: { max_players: 12 } });
check("Manager changes a setting", saved.status === 200, `${saved.status} ${saved.body}`);
check("Manager cannot add a person", (await sam.call("POST", "/api/v1/people/add", { who: "Eve", role: "Manager" })).status === 403);
check("Manager cannot use the admin console", (await sam.call("POST", "/api/console", { text: "DestroyWildDinos" })).status === 403);
check("Manager cannot restore a backup", (await sam.call("POST", "/api/backups/x/restore", {})).status === 403);
for (const path of ["/api/status", "/api/settings", "/api/diagnostics", "/api/logs"]) {
  const r = await sam.call("GET", path);
  check(`no password in ${path} for a Manager`, !SECRETS.some((x) => r.body.includes(x)), r.status);
}

step = "Kit signs in on a phone";
const kit = await person(390, 844);
await kit.go(new URL(kitLink).pathname);
await kit.click("Accept and sign in");
await kit.text("Playing now");
await kit.shot("7-helper-phone-home");
const pressed = (await kit.buttons()).filter((b) => /^(Start|Stop|Restart|Save|Back up|Update|Wipe|Ban)/.test(b));
check("Helper is offered no server controls", pressed.length === 0, pressed.join(", "));
for (const [tab, heading] of [["rates", "Settings for every map"], ["mods", "Mods"], ["players", "Players"], ["backups", "Backups"], ["system", "System"]]) {
  step = `Helper opens ${tab}`;
  await kit.go(`/ark#${tab}`);
  await kit.text(heading);
  await kit.shot(`8-helper-phone-${tab.toLowerCase()}`);
  const changes = (await kit.buttons()).filter((b) => /^(Save|Update|Add$|Keep both|Hide vanilla|Start|Stop|Restart|Ban|Back up)/.test(b));
  check(`Helper can press nothing that changes things on ${tab}`, changes.length === 0, changes.join(", "));
}
check("Helper cannot change a setting", (await kit.call("PUT", "/api/settings", { game: { max_players: 3 } })).status === 403);
check("Helper may message players", (await kit.call("POST", "/api/v1/say", { message: "hi" })).status !== 403);

step = "owner removes Sam";
await owner.go("/access");
await owner.text("Sam");
await owner.js(`document.querySelector('[aria-label="Change Sam"]').click()`);
await owner.until(`!!document.querySelector('[aria-label="Remove Sam"]')`);
for (const label of ["Remove Sam", "Remove Sam"]) await owner.js(`document.querySelector('[aria-label=${JSON.stringify(label)}]').click()`);
await owner.until(`!document.querySelector('[aria-label="Change Sam"]')`);
await owner.shot("9-owner-after-remove");
const after = await sam.call("GET", "/api/status");
check("removed person is refused at once", after.status === 401, after.status);
await sam.go("/");
await sam.text("Approved");
await sam.shot("10-removed");
await sam.go(new URL(samLink).pathname);
check("a used link is dead", !(await sam.buttons()).includes("Accept and sign in"));

for (const [width, height, at] of [[1440, 900, "desktop"], [390, 844, "phone"]] as const) {
  step = `a new person, ${at}`;
  const look = await person(width, height, true);
  await look.go("/");
  await look.text("Continue with Google");
  await look.shot(`new-1-sign-in-${at}`);
  const nina = await person(width, height);
  await nina.go("/");
  await nina.fill("Test name", at === "desktop" ? "Nina" : "Omar");
  await nina.fill("Test email", `${at}@dev.test`);
  await nina.click("Sign up");
  await nina.text("Running today");
  await nina.shot(`new-2-games-${at}`);
  await nina.click("Terraria");
  await nina.until(`document.querySelector('h1').textContent === 'Terraria'`);
  await nina.js(`window.scrollTo(0, 0)`);
  await nina.shot(`new-3-picked-${at}`, true);
  await nina.click("Request a server");
  await nina.fill("Server name", at === "desktop" ? "Nina's caves" : "Friday crew");
  await nina.click("5–10");
  await nina.shot(`new-4-ask-${at}`, true);
  await nina.click("Send request");
  await nina.text("Request sent");
  await nina.shot(`new-5-sent-${at}`, true);
  await nina.click("Done");
  await nina.text("Your requests");
  await nina.shot(`new-6-waiting-${at}`);
  for (const path of ["/api/status", "/api/me", "/api/settings", "/api/hub/overview"]) {
    const r = await nina.call("GET", path);
    check(`a new person gets nothing from ${path}`, r.status === 401, r.status);
  }
  check("a new person cannot start a map", (await nina.call("POST", "/api/map/TheIsland/start", {})).status === 401);
}
step = "owner reads the requests";
await owner.go("/access");
await owner.text("Server requests");
await owner.until(`!!document.querySelector('[aria-label="Change Kit"]')`);
await owner.shot("new-7-owner-requests-desktop", true);
await owner.size(390, 844);
await owner.shot("new-7-owner-requests-phone", true);
await owner.size(1440, 900);
await owner.go("/games");
await owner.text("Running today");
await owner.shot("new-8-owner-games-desktop");

check("no page crashed", errors.length === 0, errors.join(" | "));
console.log(failed ? `${failed} failed` : "all passed");
finish(failed ? 1 : 0);
