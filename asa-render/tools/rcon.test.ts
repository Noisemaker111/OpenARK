// rcon.test.ts — Offline unit tests (incl. local loopback mock RCON server) for tools/rcon.ts.
import { describe, expect, test } from "bun:test";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import {
  decodeRconPackets,
  liveRconPassword,
  liveRconPasswordPath,
  DEFAULT_RCON_PORT,
  DEFAULT_SERVER_HOST,
  encodeRconPacket,
  parseHostPort,
  parseListPlayersOutput,
  parseRconArgs,
  RCON_TYPE_AUTH,
  RCON_TYPE_AUTH_RESPONSE,
  RCON_TYPE_EXECCOMMAND,
  RCON_TYPE_RESPONSE_VALUE,
  resolveGcpServerIp,
  sendRconCommand,
} from "./rcon";

describe("tools/rcon.ts", () => {
  test("encodes and decodes Source RCON packets cleanly (incl. fragmented buffers)", () => {
    const p1 = encodeRconPacket(1, RCON_TYPE_AUTH, "secret");
    const p2 = encodeRconPacket(2, RCON_TYPE_EXECCOMMAND, "ListPlayers");
    const combined = Buffer.concat([p1, p2]);
    // Split mid-packet to test partial buffering
    const partA = combined.subarray(0, p1.length + 5);
    const partB = combined.subarray(p1.length + 5);

    const d1 = decodeRconPackets(partA);
    expect(d1.packets).toEqual([{ id: 1, type: RCON_TYPE_AUTH, body: "secret" }]);
    expect(d1.rest.length).toBe(5);

    const d2 = decodeRconPackets(Buffer.concat([d1.rest, partB]));
    expect(d2.packets).toEqual([{ id: 2, type: RCON_TYPE_EXECCOMMAND, body: "ListPlayers" }]);
    expect(d2.rest.length).toBe(0);
  });

  test("defaults to bare-metal 147.135.6.166:27120 when --host is omitted and supports --vm legacy lookup", () => {
    const def = parseRconArgs(["ListPlayers"], { env: {} });
    expect(def.host).toBe(DEFAULT_SERVER_HOST);
    expect(def.host).toBe("147.135.6.166");
    expect(def.port).toBe(27120);
    expect(def.port).toBe(DEFAULT_RCON_PORT);
    expect(def.password).toBe("");
    expect(def.hostSource).toBe("default:bare-metal");
    expect(def.command).toBe("ListPlayers");

    const tmp = mkdtempSync(path.join(os.tmpdir(), "asa-rcon-test-"));
    try {
      const cachePath = path.join(tmp, "gcp-status.json");
      writeFileSync(
        cachePath,
        JSON.stringify({
          vms: [
            { name: "other-vm", ip: "1.2.3.4", status: "RUNNING" },
            { name: "ark-asa-server", ip: "35.212.87.112", status: "RUNNING" },
          ],
        }),
      );
      const res = resolveGcpServerIp(cachePath);
      expect(res.ip).toBe("35.212.87.112");

      const opts = parseRconArgs(["--vm", "ark-asa-server", "ListPlayers"], { cachePath, env: {} });
      expect(opts.host).toBe("35.212.87.112");
      expect(opts.port).toBe(DEFAULT_RCON_PORT);
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  test("parses explicit --host IP:port, --pass, and multi-word commands", () => {
    const opts = parseRconArgs(
      ["--host", "10.0.0.5:32330", "--pass", "pw123", "ServerChat", "hello", "world"],
      { env: {} },
    );
    expect(opts.host).toBe("10.0.0.5");
    expect(opts.port).toBe(32330);
    expect(opts.password).toBe("pw123");
    expect(opts.command).toBe("ServerChat hello world");
    expect(parseHostPort("147.135.6.166")).toEqual({ host: "147.135.6.166", port: 27120 });
  });

  test("parses ARK ListPlayers output into structured player records", () => {
    expect(parseListPlayersOutput("No Players Connected")).toEqual([]);
    expect(
      parseListPlayersOutput(
        "0. Jon, 0002f4b5802f4f83a856cba1ac06ed5f\n1. Alice, 0002abcd1234567890abcdef12345678\n",
      ),
    ).toEqual([
      { index: 0, name: "Jon", playerId: "0002f4b5802f4f83a856cba1ac06ed5f" },
      { index: 1, name: "Alice", playerId: "0002abcd1234567890abcdef12345678" },
    ]);
  });

  test("executes lock-free RCON round-trip and skips Keep Alive against local loopback mock server", async () => {
    const server = Bun.listen<{ buf: Buffer }>({
      hostname: "127.0.0.1",
      port: 0,
      socket: {
        open(sock) {
          sock.data = { buf: Buffer.alloc(0) };
        },
        data(sock, chunk) {
          sock.data.buf = Buffer.concat([sock.data.buf, Buffer.from(chunk)]);
          const { packets, rest } = decodeRconPackets(sock.data.buf);
          sock.data.buf = rest;
          for (const pkt of packets) {
            if (pkt.type === RCON_TYPE_AUTH) {
              const ok = pkt.body === "testpass";
              sock.write(encodeRconPacket(ok ? pkt.id : -1, RCON_TYPE_AUTH_RESPONSE, ""));
            } else if (pkt.type === RCON_TYPE_EXECCOMMAND) {
              sock.write(encodeRconPacket(pkt.id, RCON_TYPE_RESPONSE_VALUE, "Keep Alive"));
              sock.write(
                encodeRconPacket(
                  pkt.id,
                  RCON_TYPE_RESPONSE_VALUE,
                  "0. Jon, 0002f4b5802f4f83a856cba1ac06ed5f\n",
                ),
              );
            }
          }
        },
      },
    });

    try {
      const ok = await sendRconCommand({
        host: "127.0.0.1",
        port: server.port,
        password: "testpass",
        command: "ListPlayers",
        timeoutMs: 2_000,
      });
      expect(ok.reply).toBe("0. Jon, 0002f4b5802f4f83a856cba1ac06ed5f");
      expect(ok.ms).toBeLessThan(1000);

      await expect(
        sendRconCommand({
          host: "127.0.0.1",
          port: server.port,
          password: "wrong",
          command: "ListPlayers",
          timeoutMs: 2_000,
        }),
      ).rejects.toThrow(/authentication failed/i);
    } finally {
      server.stop(true);
    }
  });
});

describe("live RCON password stays out of Git", () => {
  test("env wins, then the operator secret file, else empty; empty refuses to connect", async () => {
    const dir = mkdtempSync(path.join(os.tmpdir(), "openark-secrets-"));
    try {
      expect(liveRconPassword({ OPENARK_SECRETS_DIR: dir })).toBe("");
      expect(liveRconPasswordPath({})).toBe("");
      expect(liveRconPassword({})).toBe("");

      writeFileSync(path.join(dir, "asa-rcon-password"), "  from-file-pw\n");
      expect(liveRconPasswordPath({ OPENARK_SECRETS_DIR: dir })).toBe(path.join(dir, "asa-rcon-password"));
      expect(liveRconPassword({ OPENARK_SECRETS_DIR: dir })).toBe("from-file-pw");
      expect(liveRconPassword({ OPENARK_SECRETS_DIR: dir, ASA_RCON_PASSWORD: "env-pw" })).toBe("env-pw");
      expect(parseRconArgs(["ListPlayers"], { env: { OPENARK_SECRETS_DIR: dir } }).password).toBe("from-file-pw");

      await expect(
        sendRconCommand({ host: "127.0.0.1", port: 1, password: "", command: "ListPlayers", timeoutMs: 200 }),
      ).rejects.toThrow(/no RCON password/);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});
