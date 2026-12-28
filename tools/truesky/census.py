"""Every TrueSky call in one stock capture, with named bindings and constant values.
usage: python -I census.py <scene> > out.txt   (also writes <scene>.json)"""
import sys, re, os, glob, zipfile, struct, json

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import fx

S = os.path.expanduser("~/.openark/truth-captures/pure-stock-v1/")
F = r"C:/Program Files (x86)/Steam/steamapps/common/ARK (Stream)/Engine/Binaries/ThirdParty/Simul/Win64/shaderbin/"
STG = {0: "PS", 1: "VS", 2: "GS", 3: "HS", 4: "DS", 5: "CS"}


def library():
    """DXBC bytes -> [file/group/technique/pass]"""
    lib = {}
    for f in sorted(glob.glob(F + "*.fxo")):
        d = open(f, "rb").read()
        try:
            e = fx.parse_fx(d)
        except Exception as ex:
            print("unparsed", f, ex, file=sys.stderr)
            continue
        for g, t, p, assigns in e["passes"]:
            for state, index, kind, init in assigns:
                if kind == 7:
                    o = e["u32"](init)
                    if not o:
                        continue
                    b = e["shader_at"](o)
                    if b[:4] == b"DXBC":
                        lib.setdefault(b, []).append("/".join(x for x in (os.path.basename(f)[:-4], g, t, p) if x))
    return lib


def main(scene):
    lib = library()
    z = zipfile.ZipFile(S + scene + ".zip")
    zn = {int(n): n for n in z.namelist() if n.isdigit()}
    blob = lambda i: z.read(zn[int(i)])
    xml = open(S + scene + ".zip.xml", encoding="utf-8", errors="replace").read().split("</chunk>")

    def rid(c, n):
        m = re.search(r'<ResourceId name="%s"[^>]*>(\d+)<' % n, c)
        return int(m.group(1)) if m else 0

    def arr(c, n):
        m = re.search(r'<array name="%s"[^>]*>(.*?)</array>' % n, c, re.S)
        if not m:
            return []
        return [int(x) for x in re.findall(r">(\d+)</ResourceId>|<null[^>]*/>", m.group(1)) if True for x in [x or "0"]]

    def num(c, n, d=0):
        m = re.search(r'name="%s"[^>]*>([\d.eE+-]+)<' % n, c)
        return float(m.group(1)) if m and ("." in m.group(1) or "e" in m.group(1)) else int(m.group(1)) if m else d

    def fields(c):
        d = {}
        for tag, n, attrs, v in re.findall(r'<(uint|int|float|bool|enum) name="([^"]+)"([^>]*)>([^<]*)<', c):
            s = re.search(r'string="([^"]*)"', attrs)
            d.setdefault(n, s.group(1) if s else v)
        return d

    res, views, shaders, states, data = {}, {}, {}, {}, {}
    version = {}  # resource -> list of producing seq
    cur = {k: {"sh": 0, "cb": {}, "srv": {}, "smp": {}} for k in ("VS", "PS", "CS", "GS")}
    om = {"rt": [], "ds": 0, "blend": 0, "depth": 0, "vp": None, "uav": {}, "vb": {}, "ib": 0, "topo": "", "layout": 0, "raster": 0}
    calls, seq = [], 0

    def bufdata(r):
        return data.get(r, b"")

    for c in xml:
        m = re.search(r'<chunk[^>]*name="([^"]+)"', c)
        if not m:
            continue
        nm = m.group(1).split("::")[-1]
        if nm.startswith("Create") and nm.endswith("Shader"):
            b = re.search(r'<buffer name="pShaderBytecode"[^>]*>(\d+)<', c)
            if b:
                shaders[rid(c, "pShader")] = blob(b.group(1))
        elif nm in ("CreateTexture2D", "CreateTexture3D", "CreateTexture1D", "CreateBuffer"):
            r = rid(c, "pTexture") or rid(c, "ppTexture2D") or rid(c, "pBuffer")
            res[r] = dict(fields(c), kind=nm[6:])
            b = re.findall(r'<buffer name="(?:InitialData|SubresourceContents)"[^>]*>(\d+)<', c)
            if b:
                data[r] = blob(b[0])
                res[r]["subs"] = [int(x) for x in b]
        elif nm in ("CreateShaderResourceView", "CreateUnorderedAccessView", "CreateRenderTargetView", "CreateDepthStencilView"):
            v = rid(c, "pView") or rid(c, "pRTView") or rid(c, "pSRView") or rid(c, "pUAView") or rid(c, "pDepthStencilView") or rid(c, "ppSRView")
            views[v] = (rid(c, "pResource"), fields(c))
        elif nm in ("CreateSamplerState", "CreateBlendState", "CreateDepthStencilState", "CreateRasterizerState"):
            r = rid(c, "pState") or rid(c, "pSamplerState") or rid(c, "pBlendState") or rid(c, "pDepthStencilState") or rid(c, "pRasterizerState")
            states[r] = fields(c)
        elif nm == "Initial Contents":
            r = rid(c, "id") or rid(c, "Id") or rid(c, "resourceId")
            b = re.findall(r"<buffer [^>]*>(\d+)<", c)
            if r and b:
                data[r] = blob(b[0])
        elif nm in ("Unmap", "UpdateSubresource"):
            r = rid(c, "pResource") or rid(c, "pDstResource")
            b = re.search(r'<buffer name="(?:MapWrittenData|Contents)"[^>]*>(\d+)<', c)
            if not b:
                continue
            new = blob(b.group(1))
            st = num(c, "Byte offset to start of written data")
            old = bytearray(data.get(r, b""))
            if len(old) < st + len(new):
                old.extend(b"\0" * (st + len(new) - len(old)))
            old[st : st + len(new)] = new
            data[r] = bytes(old)
        elif nm in ("VSSetShader", "PSSetShader", "CSSetShader", "GSSetShader"):
            cur[nm[:2]]["sh"] = rid(c, "pShader")
        elif re.match(r"(VS|PS|CS|GS)Set(ConstantBuffers|ShaderResources|Samplers)$", nm):
            key, an = {"ConstantBuffers": ("cb", "ppConstantBuffers"), "ShaderResources": ("srv", "ppShaderResourceViews"), "Samplers": ("smp", "ppSamplers")}[nm[5:]]
            start = num(c, "StartSlot")
            for i, v in enumerate(arr(c, an)):
                cur[nm[:2]][key][start + i] = v
        elif nm == "CSSetUnorderedAccessViews":
            start = num(c, "StartSlot")
            for i, v in enumerate(arr(c, "ppUnorderedAccessViews")):
                om["uav"][start + i] = v
        elif nm.startswith("OMSetRenderTargets"):
            om["rt"] = arr(c, "ppRenderTargetViews")
            om["ds"] = rid(c, "pDepthStencilView")
        elif nm == "OMSetBlendState":
            om["blend"] = rid(c, "pBlendState")
        elif nm == "OMSetDepthStencilState":
            om["depth"] = rid(c, "pDepthStencilState")
        elif nm == "RSSetState":
            om["raster"] = rid(c, "pRasterizerState")
        elif nm == "RSSetViewports":
            om["vp"] = [float(x) for x in re.findall(r"<float[^>]*>([^<]+)<", c)][:6]
        elif nm == "IASetVertexBuffers":
            start = num(c, "StartSlot")
            strides = [int(x) for x in re.findall(r">(\d+)<", (re.search(r'<array name="pStrides">(.*?)</array>', c, re.S) or [0, ""])[1])]
            offs = [int(x) for x in re.findall(r">(\d+)<", (re.search(r'<array name="pOffsets">(.*?)</array>', c, re.S) or [0, ""])[1])]
            for i, v in enumerate(arr(c, "ppVertexBuffers")):
                om["vb"][start + i] = (v, strides[i] if i < len(strides) else 0, offs[i] if i < len(offs) else 0)
        elif nm == "IASetIndexBuffer":
            om["ib"] = rid(c, "pIndexBuffer")
        elif nm == "IASetPrimitiveTopology":
            om["topo"] = fields(c).get("Topology", "")
        elif nm == "IASetInputLayout":
            om["layout"] = rid(c, "pInputLayout")
        elif nm.startswith("Draw") or nm.startswith("Dispatch") or nm in ("CopyResource", "CopySubresourceRegion", "ClearRenderTargetView", "ClearUnorderedAccessViewFloat", "GenerateMips"):
            seq += 1
            compute = nm.startswith("Dispatch")
            stages = ("CS",) if compute else ("VS", "PS") if nm.startswith("Draw") else ()
            ts = any(shaders.get(cur[s]["sh"]) in lib for s in stages)
            if not ts:
                if nm.startswith("Copy"):
                    calls.append(dict(seq=seq, call=nm, copy=[rid(c, "pDstResource"), rid(c, "pSrcResource")]))
                continue
            f = fields(c)
            call = dict(seq=seq, call=nm, args={k: v for k, v in f.items()}, stages={})
            for s in stages:
                dx = shaders.get(cur[s]["sh"])
                if dx is None:
                    continue
                cbs, rs = fx.rdef(dx)
                st = dict(name=lib.get(dx, ["ue4:%d" % cur[s]["sh"]]), cb={}, tex={}, smp={}, uav={})
                for rn, typ, dim, point, count in rs:
                    if typ == 0:
                        size, vs = cbs.get(rn, (0, []))
                        raw = bufdata(cur[s]["cb"].get(point, 0))
                        vals = {}
                        for vn, start, sz, used, vt in vs:
                            if not used:
                                continue
                            w = raw[start : start + sz]
                            w = w[: len(w) // 4 * 4]
                            fmt = "i" if vt == 2 else "I" if vt in (1, 19) else "f"
                            a = list(struct.unpack("<%d%s" % (len(w) // 4, fmt), w))
                            vals[vn] = [round(x, 7) if fmt == "f" else x for x in a[:64]]
                        st["cb"][rn] = dict(slot=point, size=size, vars=vals)
                    elif typ == 3:
                        sid = cur[s]["smp"].get(point, 0)
                        d = states.get(sid, {})
                        st["smp"][rn] = [point, d.get("Filter", "")[13:], d.get("AddressU", "")[27:], d.get("AddressV", "")[27:], d.get("AddressW", "")[27:]]
                    elif typ in (2, 5, 7):
                        st["tex"][rn] = [point, desc(cur[s]["srv"].get(point, 0), res, views)]
                    else:
                        st["uav"][rn] = [point, desc(om["uav"].get(point, 0), res, views)]
                call["stages"][s] = st
            if not compute:
                call["rt"] = [desc(v, res, views) for v in om["rt"] if v]
                call["ds"] = desc(om["ds"], res, views) if om["ds"] else None
                call["blend"] = states.get(om["blend"])
                call["depth"] = states.get(om["depth"])
                call["raster"] = states.get(om["raster"])
                call["vp"] = om["vp"]
                call["topo"] = om["topo"]
                vb = om["vb"].get(0)
                if vb:
                    call["vb"] = [vb[1], list(struct.unpack("<%df" % (min(len(bufdata(vb[0])), 256) // 4), bufdata(vb[0])[: min(len(bufdata(vb[0])), 256) // 4 * 4]))]
            calls.append(call)
    return calls


def desc(v, res, views):
    if not v:
        return None
    r, vf = views.get(v, (0, {}))
    d = res.get(r, {})
    return dict(res=r, kind=d.get("kind"), w=d.get("Width") or d.get("ByteWidth"), h=d.get("Height"), d=d.get("Depth"),
                fmt=vf.get("Format", d.get("Format", ""))[12:], mips=d.get("MipLevels"),
                slice=vf.get("FirstArraySlice") or vf.get("FirstWSlice"), mip=vf.get("MipSlice"))


if __name__ == "__main__":
    calls = main(sys.argv[1])
    json.dump(calls, open(os.path.join(os.path.dirname(os.path.abspath(__file__)), sys.argv[1] + ".json"), "w"))
    for k in calls:
        if "stages" not in k:
            continue
        a = k["args"]
        print("== %d %s %s" % (k["seq"], k["call"], " ".join("%s=%s" % (x, y) for x, y in a.items() if x not in ("Context",))))
        for s, st in k["stages"].items():
            print("  %s %s" % (s, st["name"][0]))
            for kind in ("tex", "uav"):
                for n, (p, d) in st[kind].items():
                    print("    %s%d %s %s" % (kind, p, n, d and "#%s %sx%sx%s %s%s" % (d["res"], d["w"], d["h"], d["d"], d["fmt"], " slice=%s" % d["slice"] if d["slice"] not in (None, "0") else "")))
            for n, v in st["smp"].items():
                print("    smp %s %s" % (n, v))
            for n, cb in st["cb"].items():
                print("    cb%d %s: %s" % (cb["slot"], n, "; ".join("%s=%s" % (vn, ",".join("%g" % x for x in val[:16]) + ("..." if len(val) > 16 else "")) for vn, val in cb["vars"].items())))
        if "rt" in k:
            print("  rt", [d and "#%s %sx%s %s" % (d["res"], d["w"], d["h"], d["fmt"]) for d in k["rt"]], "ds", k["ds"] and k["ds"]["res"], "vp", k["vp"], k["topo"][26:])
            if k["blend"]:
                print("  blend", {x: y for x, y in k["blend"].items() if x in ("BlendEnable", "SrcBlend", "DestBlend", "BlendOp", "RenderTargetWriteMask", "SrcBlendAlpha", "DestBlendAlpha")})
