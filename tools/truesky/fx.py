"""Parse an fx_5_0 effect (.fxo): group/technique/pass -> {stage: DXBC}, plus DXBC RDEF."""
import struct

STAGE_STATE = {}


def u32(d, o):
    return struct.unpack_from("<I", d, o)[0]


def cstr(d, o):
    return d[o : d.index(b"\0", o)].decode("ascii", "replace")


def parse_fx(d):
    h = struct.unpack_from("<23I", d, 0)
    (tag, ncb, nnum, nobj, pcb, pnum, pobj, ntech, cbun, nstr, nsrv, nds, nblend, nrast, nsamp, nrtv, ndsv,
     ntotsh, ninl, ngroups, nuav, niface, nifel) = h
    nclass = u32(d, 92)
    base = 96
    un = base
    p = base + cbun

    def rd():
        nonlocal p
        v = u32(d, p)
        p += 4
        return v

    def s(o):
        return cstr(d, un + o)

    def typ(o):
        a = un + o
        name, vt, elems = u32(d, a), u32(d, a + 4), u32(d, a + 8)
        obj = u32(d, a + 24) if vt == 2 else 0
        return s(name), vt, elems, obj

    def annotations():
        for _ in range(rd()):
            rd()
            _, vt, elems, obj = typ(rd())
            if vt == 2 and obj == 1:  # string
                for _i in range(max(elems, 1)):
                    rd()
            else:
                rd()

    states = {}

    def shader_at(o):
        a = un + o
        n = u32(d, a)
        return d[a + 4 : a + 4 + n]

    cbs = []
    for _ in range(ncb):
        name, size, flags, nvar, bind = rd(), rd(), rd(), rd(), rd()
        annotations()
        vs = []
        for _v in range(nvar):
            vn, vt, vsem, voff, vdef, vflags = [rd() for _k in range(6)]
            annotations()
            vs.append((s(vn), voff))
        cbs.append((s(name), size, vs))

    objs = []
    for _ in range(nobj):
        vn, vt, vsem, vbind = rd(), rd(), rd(), rd()
        tname, kind, elems, obj = typ(vt)
        n = max(elems, 1)
        # object types: 1 string, 2 blend, 3 depthstencil, 4 raster, 5 PS, 6 VS, 7 GS, 21 sampler (EObjectType)
        if obj == 1:
            for _i in range(n):
                rd()
        elif obj in (2, 3, 4, 21):
            for _i in range(n):
                na = rd()
                for _a in range(na):
                    states.setdefault(s(vn), []).append((rd(), rd(), rd(), rd()))
        elif obj in (5, 6):  # PS/VS (fx_4 style)
            for _i in range(n):
                rd()
        elif obj == 7:
            for _i in range(n):
                rd()
        elif obj == 8:
            for _i in range(n):
                rd(), rd()
        elif obj in (22, 23, 24):  # 4.0-profile gs/vs/ps variants
            for _i in range(n):
                rd()
        elif obj in (25, 26, 27, 28, 29, 30):  # 5_0 shaders: SBinaryShaderData5
            for _i in range(n):
                p_ = [rd() for _k in range(9)]
        annotations()
        objs.append((s(vn), tname, vbind, elems))

    for _ in range(niface):
        vn, vt, odef, flags = rd(), rd(), rd(), rd()
        annotations()

    passes = []
    for _g in range(ngroups):
        gname, gt = rd(), rd()
        annotations()
        for _t in range(gt):
            tname, np_ = rd(), rd()
            annotations()
            for _p in range(np_):
                pname, na = rd(), rd()
                annotations()
                assigns = []
                for _a in range(na):
                    state, index, kind, init = rd(), rd(), rd(), rd()
                    assigns.append((state, index, kind, init))
                passes.append((s(gname) if gname else "", s(tname), s(pname), assigns))
    return dict(cbs=cbs, objs=objs, passes=passes, unstructured=un, states=states, end=p, shader_at=shader_at, u32=lambda o: u32(d, un + o), s=s)


def chunks(dx):
    n = u32(dx, 28)
    out = {}
    for i in range(n):
        o = u32(dx, 32 + 4 * i)
        out[dx[o : o + 4].decode()] = dx[o + 8 : o + 8 + u32(dx, o + 4)]
    return out


def rdef(dx):
    r = chunks(dx)["RDEF"]
    ncb, ocb, nres, ores = struct.unpack_from("<4I", r, 0)
    stride = 40 if (u32(r, 16) >> 8) & 0xFF >= 5 else 24
    cbs = {}
    for i in range(ncb):
        name, nv, ov, size, flags, kind = struct.unpack_from("<6I", r, ocb + 24 * i)
        vs = []
        for j in range(nv):
            vn, start, sz, vflags, ot, od = struct.unpack_from("<6I", r, ov + stride * j)
            cls, vt, rows, cols, elems = struct.unpack_from("<5H", r, ot)
            vs.append((cstr(r, vn), start, sz, bool(vflags & 2), vt))
        cbs[cstr(r, name)] = (size, vs)
    res = []
    for i in range(nres):
        name, typ, ret, dim, ns, point, count, flags = struct.unpack_from("<8I", r, ores + 32 * i)
        res.append((cstr(r, name), typ, dim, point, count))
    return cbs, res
