"""Export each TrueSky compute call of one stock capture for blood replay:
<out>/<seq>/manifest.txt + raw constant/texture bytes. usage: python -I export.py <scene> <out>"""
import sys, os, re, struct

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import census, fx, zipfile

FMT = {"R32G32B32A32_FLOAT": 16, "R32_FLOAT": 4, "R8G8B8A8_UNORM": 4, "R8G8B8A8_SNORM": 4, "R16G16B16A16_FLOAT": 8}


def main(scene, out):
    lib = census.library()
    z = zipfile.ZipFile(census.S + scene + ".zip")
    zn = {int(n): n for n in z.namelist() if n.isdigit()}
    xml = open(census.S + scene + ".zip.xml", encoding="utf-8", errors="replace").read().split("</chunk>")

    def rid(c, n):
        m = re.search(r'<ResourceId name="%s"[^>]*>(\d+)<' % n, c)
        return int(m.group(1)) if m else 0

    init, pitch, maps = {}, {}, {}
    for c in xml:
        m = re.search(r'<chunk[^>]*name="([^"]+)"', c)
        if not m:
            continue
        nm = m.group(1).split("::")[-1]
        if nm == "Initial Contents":
            r = rid(c, "id")
            b = re.findall(r"<buffer [^>]*>(\d+)<", c)
            if r and b:
                init[r] = z.read(zn[int(b[0])])
                rp = re.search(r'name="RowPitch"[^>]*>(\d+)<', c)
                dp = re.search(r'name="DepthPitch"[^>]*>(\d+)<', c)
                if rp:
                    pitch[r] = (int(rp.group(1)), int(dp.group(1)) if dp else 0)
        elif nm == "Unmap":
            r = rid(c, "pResource")
            b = re.search(r'<buffer name="MapWrittenData"[^>]*>(\d+)<', c)
            if b and r not in maps:
                maps[r] = z.read(zn[int(b.group(1))])

    def tight(d, r):
        w, h, dp, bpp = int(d["w"]), int(d["h"] or 1), int(d["d"] or 1), FMT[d["fmt"]]
        raw = init.get(r) or maps.get(r)
        if raw is None:
            return None
        row, depth = pitch.get(r, (w * bpp, w * bpp * h))
        depth = depth or row * h
        out_ = bytearray()
        for s in range(dp):
            for y in range(h):
                o = s * depth + y * row
                out_ += raw[o : o + w * bpp].ljust(w * bpp, b"\0")
        return bytes(out_)

    calls = census.main(scene)
    buffers = census_buffers(scene, z, zn, xml, rid)
    n = 0
    for k in calls:
        cs = k.get("stages", {}).get("CS")
        if not cs:
            continue
        name = cs["name"][0]
        d = os.path.join(out, "%d" % k["seq"])
        os.makedirs(d, exist_ok=True)
        lines = ["pass %s" % name, "groups %s %s %s" % tuple(k["args"]["ThreadGroupCount" + a] for a in "XYZ")]
        for bn, cb in cs["cb"].items():
            open(os.path.join(d, "cb%d.bin" % cb["slot"]), "wb").write(buffers[(k["seq"], cb["slot"])])
            lines.append("cb %d cb%d.bin" % (cb["slot"], cb["slot"]))
        for kind in ("tex", "uav"):
            for tn, (slot, desc) in cs[kind].items():
                if desc is None:
                    lines.append("%s %s - 1 1 %d R32G32B32A32_FLOAT" % (kind, tn, 1 if tn == "colourTexture" else 0))
                    continue
                if desc["fmt"] not in FMT:
                    lines.append("%s %s ? 0 0 0 %s" % (kind, tn, desc["fmt"]))
                    continue
                data = tight(desc, desc["res"])
                f = "-"
                if data is not None:
                    f = "%s.bin" % tn
                    open(os.path.join(d, f), "wb").write(data)
                lines.append("%s %s %s %d %d %d %s" % (kind, tn, f, int(desc["w"]), int(desc["h"] or 1), int(desc["d"] or 0), desc["fmt"]))
        open(os.path.join(d, "manifest.txt"), "w", newline="\n").write("\n".join(lines) + "\n")
        n += 1
    print("exported", n, "compute calls to", out)


def census_buffers(scene, z, zn, xml, rid):
    """(seq, cb slot) -> raw constant bytes at each TrueSky dispatch."""
    lib = census.library()
    data, shaders, cur_sh, cur_cb, out, seq = {}, {}, 0, {}, {}, 0
    for c in xml:
        m = re.search(r'<chunk[^>]*name="([^"]+)"', c)
        if not m:
            continue
        nm = m.group(1).split("::")[-1]
        if nm == "CreateComputeShader":
            b = re.search(r'<buffer name="pShaderBytecode"[^>]*>(\d+)<', c)
            shaders[rid(c, "pShader")] = z.read(zn[int(b.group(1))])
        elif nm == "CreateBuffer":
            b = re.search(r'<buffer name="InitialData"[^>]*>(\d+)<', c)
            if b:
                data[rid(c, "pBuffer")] = z.read(zn[int(b.group(1))])
        elif nm in ("Unmap", "UpdateSubresource"):
            r = rid(c, "pResource") or rid(c, "pDstResource")
            b = re.search(r'<buffer name="(?:MapWrittenData|Contents)"[^>]*>(\d+)<', c)
            if b:
                new = z.read(zn[int(b.group(1))])
                s = re.search(r'name="Byte offset to start of written data"[^>]*>(\d+)<', c)
                s = int(s.group(1)) if s else 0
                old = bytearray(data.get(r, b""))
                if len(old) < s + len(new):
                    old.extend(b"\0" * (s + len(new) - len(old)))
                old[s : s + len(new)] = new
                data[r] = bytes(old)
        elif nm == "CSSetShader":
            cur_sh = rid(c, "pShader")
        elif nm == "CSSetConstantBuffers":
            start = int(re.search(r'name="StartSlot"[^>]*>(\d+)<', c).group(1))
            a = re.search(r'<array name="ppConstantBuffers"[^>]*>(.*?)</array>', c, re.S).group(1)
            for i, v in enumerate(re.findall(r">(\d+)</ResourceId>|<null[^>]*/>", a)):
                cur_cb[start + i] = int(v or 0)
        elif nm.startswith("Draw") or nm.startswith("Dispatch") or nm in ("CopyResource", "CopySubresourceRegion", "ClearRenderTargetView", "ClearUnorderedAccessViewFloat", "GenerateMips"):
            seq += 1
            if nm == "Dispatch" and shaders.get(cur_sh) in lib:
                for slot, r in cur_cb.items():
                    out[(seq, slot)] = data.get(r, b"")
    return out


if __name__ == "__main__":
    main(sys.argv[1], sys.argv[2])
