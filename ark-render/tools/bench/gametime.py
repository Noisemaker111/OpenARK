#!/usr/bin/env python3
"""Reads a running map's clocks from its memory: world time (UWorld::TimeSeconds) and the
in-game day (AShooterGameState DayNumber, DayTime). The bench uses it to prove a tick-rate
change leaves the game's own clocks running at the same speed.
    sudo python3 tools/bench/gametime.py <map> [find]
`find` searches the game state for the day fields (their offset differs from Windows)."""
import struct, subprocess, sys

m = sys.argv[1]
# A testmap's bench name is test-<name> (lib.sh's map_pid finds it the same way).
if m.startswith("test-"):
    tm = m[5:]
    try:
        pid = int(open(f"/srv/ark/testmaps/{tm}/child.pid").read().strip())
    except OSError:
        pid = int(subprocess.check_output(["systemctl", "--user", "show", "-p", "MainPID", "--value", f"ark-test-{tm}"]).strip())
else:
    pid = int(subprocess.check_output(["systemctl", "show", "-p", "MainPID", "--value", f"ark-map@{m}"]).strip())
world = int(open(f"/srv/ark/bench/{m}.world").read().strip(), 16)
mem = open(f"/proc/{pid}/mem", "rb")

def read(addr, fmt):
    mem.seek(addr)
    return struct.unpack(fmt, mem.read(struct.calcsize(fmt)))[0]

WORLD_TIME = 0xAD0       # UWorld::TimeSeconds (Windows 0xAF0; Linux fields sit 0x20 lower here)
WORLD_GAMESTATE = 0x128  # UWorld::GameState
DAY = 0x590              # AShooterGameState::DayNumber, DayTime follows (Windows 0x598)
gs = read(world + WORLD_GAMESTATE, "<Q")

if len(sys.argv) > 2 and sys.argv[2] == "find":
    print(f"world {world:#x} time {read(world + WORLD_TIME, '<d'):.2f} s, game state {gs:#x}")
    for off in range(0x500, 0x640, 4):
        n, t = read(gs + off, "<i"), read(gs + off + 4, "<f")
        if 0 < n < 100000 and 0 <= t < 86400 and t != 0:
            print(f"  candidate +{off:#x}: day {n}, time {t:.1f}")
    sys.exit()

print(f"{read(world + WORLD_TIME, '<d'):.3f} {read(gs + DAY, '<i')} {read(gs + DAY + 4, '<f'):.3f}")
