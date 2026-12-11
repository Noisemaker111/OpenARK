// vps-asa.test.ts — Offline unit tests for tools/vps-asa.ts (ports, systemd units, ASE isolation, CLI parsing).

import { describe, expect, test } from "bun:test";
import {
  ASA_MODSYNC_SERVICE,
  ASA_SERVER_SERVICE,
  ASE_LIVE_MAP_SERVICES,
  buildAsaServerUnit,
  buildLogCommand,
  buildModsyncServiceUnit,
  buildRemoteBareMetalProvisionScript,
  buildRestartCommand,
  buildStopServerScript,
  buildWatchRunSshArgv,
  DEFAULT_ASA_HOME,
  DEFAULT_VPS_HOST,
  parseVpsAsaArgs,
  REPO_ROOT,
  VPS_ASA_UFW_RULES,
} from "./vps-asa";

describe("tools/vps-asa.ts", () => {
  test("parseVpsAsaArgs defaults to bare-metal 147.135.6.166 non-colliding ASA ports", () => {
    const st = parseVpsAsaArgs(["status", "--json"], {});
    expect(st.cmd).toBe("status");
    expect(st.host).toBe(DEFAULT_VPS_HOST);
    expect(st.host).toBe("147.135.6.166");
    expect(st.gamePort).toBe(7877);
    expect(st.queryPort).toBe(27115);
    expect(st.rconPort).toBe(27120);
    expect(st.modsyncPort).toBe(8790);
    expect(st.serviceUser).toBe("asa");
    expect(st.asaHome).toBe(DEFAULT_ASA_HOME);
    expect(st.json).toBe(true);

    const rc = parseVpsAsaArgs(["rcon", "ServerChat", "hello", "bare-metal"], {});
    expect(rc.cmd).toBe("rcon");
    expect(rc.rconCommand).toBe("ServerChat hello bare-metal");

    const rs = parseVpsAsaArgs(["restart", "--service", "all"], {});
    expect(rs.restartTarget).toBe("all");

    const lg = parseVpsAsaArgs(["logs", "--source", "loader", "--lines", "40"], {});
    expect(lg.logSource).toBe("loader");
    expect(lg.logLines).toBe(40);

    const ms = parseVpsAsaArgs(["modsync", "manifest"], {});
    expect(ms.modsyncAction).toBe("manifest");

    expect(() => parseVpsAsaArgs(["rcon"], {})).toThrow();
    expect(() => parseVpsAsaArgs(["unknown"], {})).toThrow();
    expect(() => parseVpsAsaArgs(["status", "--port", "99999"], {})).toThrow();
  });

  test("UFW rules and ASA ports have ZERO collision with the 6 live ASE maps", () => {
    const asePorts = new Set([7777, 7778, 7783, 7784, 7785, 7786, 7787, 7788, 7791, 7792, 7795, 7796, 27015, 27018, 27019, 27020, 27022, 27024, 32330, 32333, 32334, 32335, 32337, 32339]);
    for (const asaPort of [7877, 7878, 27115, 27120, 8790]) {
      expect(asePorts.has(asaPort)).toBe(false);
    }
    expect(VPS_ASA_UFW_RULES.map((r) => r.portSpec)).toEqual([
      "7877:7878/udp",
      "27115/udp",
      "27120/tcp",
      "8790/tcp",
    ]);
    expect(ASE_LIVE_MAP_SERVICES.length).toBe(6);
  });

  test("systemd units enable hot-reload, ServerAdminPassword LAST, graceful ExecStop, and zero ASE interference", () => {
    const opts = parseVpsAsaArgs(["deploy"], { ASA_RCON_PASSWORD: "test-admin-pw" });
    const srvUnit = buildAsaServerUnit(opts);
    expect(srvUnit).toContain("User=asa");
    expect(srvUnit).toContain("WorkingDirectory=/srv/asa/server/ShooterGame/Binaries/Win64");
    expect(srvUnit).toContain("Environment=WINEDLLOVERRIDES=version=n,b");
    expect(srvUnit).toContain("Environment=ASA_ALLOW_LOCAL_MP=1");
    expect(srvUnit).toContain("Environment=ASA_HOTSWAP_WATCH=1");
    expect(srvUnit).toContain("Port=7877?QueryPort=27115?RCONEnabled=True?RCONPort=27120");
    // ServerAdminPassword must be the last query parameter in the ASA map URL
    expect(srvUnit).toMatch(/ServerAdminPassword=test-admin-pw"/);
    expect(srvUnit).toContain("ExecStop=/srv/asa/scripts/stop-server.sh");
    expect(srvUnit).not.toContain("ark-map@");
    expect(srvUnit).not.toContain("ark-panel");
    expect(srvUnit).not.toContain("vigild");

    const modUnit = buildModsyncServiceUnit(opts);
    expect(modUnit).toContain("User=asa");
    expect(modUnit).toContain("/srv/asa/bin/ark-modsync serve --mods-dir /srv/asa/mods --bind 0.0.0.0:8790 --game asa");

    const stopSh = buildStopServerScript("/srv/asa");
    expect(stopSh).toContain("/srv/asa/scripts/rcon.ts");
    expect(stopSh).toContain("save-and-exit");
  });

  test("buildWatchRunSshArgv, buildRestartCommand, buildLogCommand, and provision script respect box safety", () => {
    const opts = parseVpsAsaArgs(["deploy"], {});
    const sshArgv = buildWatchRunSshArgv(opts, "echo ok", { watchRunBin: "watch-run.exe" });
    expect(sshArgv[0]).toBe("watch-run.exe");
    expect(sshArgv[1]).toBe("ssh");
    expect(sshArgv).toContain("ubuntu@147.135.6.166");

    expect(buildRestartCommand("server")).toContain(ASA_SERVER_SERVICE);
    expect(buildRestartCommand("server")).not.toContain("ark-map@");
    expect(buildRestartCommand("modsync")).toContain(ASA_MODSYNC_SERVICE);
    expect(buildRestartCommand("all")).toContain(ASA_SERVER_SERVICE);
    expect(buildRestartCommand("all")).toContain(ASA_MODSYNC_SERVICE);

    expect(buildLogCommand({ asaHome: "/srv/asa", logSource: "ue", logLines: 50 })).toContain("ShooterGame.log");
    expect(buildLogCommand({ asaHome: "/srv/asa", logSource: "loader", logLines: 50 })).toContain("asa-loader.log");
    expect(buildLogCommand({ asaHome: "/srv/asa", logSource: "journal", logLines: 50 })).toContain(ASA_SERVER_SERVICE);
    expect(buildLogCommand({ asaHome: "/srv/asa", logSource: "modsync", logLines: 50 })).toContain(ASA_MODSYNC_SERVICE);

    const prov = buildRemoteBareMetalProvisionScript(opts, {
      loaderSha256: "a".repeat(64),
      payloadSha256: "b".repeat(64),
    });
    expect(prov).toContain("GE-Proton11-17");
    expect(prov).toContain("2430930");
    expect(prov).toContain("PRAGMA integrity_check;");
    expect(prov).not.toContain("systemctl restart ark-map");
    expect(prov).not.toContain("systemctl stop ark-map");

    // The generated script must parse, and wait on events (watch-run / inotify), never sleep.
    expect(() => new Bun.Transpiler({ loader: "ts" }).transformSync(prov)).not.toThrow();
    expect(prov).not.toMatch(/Bun\.sleep|setTimeout\(\s*\w+\s*,\s*\d/);
    expect(prov).toContain('"watch-run", "wait", "--log", UE_LOG');
    expect(prov).toContain("waitForLogAfter(UE_LOG, saveLogFrom, /World Save Complete/i");
  });

  test("CLI deploy --dry-run executes cleanly with exit 0", () => {
    const proc = Bun.spawnSync(["bun", "tools/vps-asa.ts", "deploy", "--dry-run"], {
      cwd: REPO_ROOT,
      stdout: "pipe",
      stderr: "pipe",
      env: { ...process.env, ASA_NO_ISSUE_LOG: "1" },
    });
    expect(proc.exitCode).toBe(0);
    const out = JSON.parse(new TextDecoder().decode(proc.stdout)) as {
      dryRun: boolean;
      host: string;
      touchesAseServices: boolean;
      ports: { gameUdp: number; queryUdp: number; rconTcp: number; modsyncTcp: number };
    };
    expect(out.dryRun).toBe(true);
    expect(out.host).toBe("147.135.6.166");
    expect(out.touchesAseServices).toBe(false);
    expect(out.ports).toEqual({ gameUdp: 7877, queryUdp: 27115, rconTcp: 27120, modsyncTcp: 8790 });
  });
});
