"""Which cooked sky-light snapshots hold the SH rows stock bound for the snow view."""
import struct, math, glob

base = "C:/Program Files (x86)/Steam/steamapps/common/ARK (Stream)/ShooterGame/Content/reflectioncaptures/theisland/persistentlevel/dynamiccapturemanager1"
sp = math.sqrt(math.pi)
c0, c1, c3 = 1 / (2 * sp), math.sqrt(3) / (3 * sp), math.sqrt(5) / (16 * sp)


def rows(i):
    t = open(f"{base}/snapshot_{i}.uasset", "rb").read()[-148:]
    out = []
    for ch in range(3):
        v = struct.unpack_from("<9f", t, ch * 48)
        out.append([-c1 * v[3], -c1 * v[1], c1 * v[2], c0 * v[0] - c3 * v[6]])
    return out


want = {"A": [[-0.091, 0.162, 0.403, 0.831], [-0.104, 0.152, 0.494, 0.962], [-0.121, 0.072, 0.618, 1.057]],
        "B": [[0.018, 0.009, -0.022, 0.259], [0.012, 0.02, 0.029, 0.282], [-0.006, 0.003, 0.115, 0.285]]}
for k, w in want.items():
    err = sorted((max(abs(a - b) for r, s in zip(rows(i), w) for a, b in zip(r, s)), i) for i in range(32))
    print(k, "closest snapshots (error, index):", err[:3])
for i in range(32):
    print(i, "L0", [round(r[3], 3) for r in rows(i)])
