# Run inside qrenderdoc --python: what every stock draw did to chosen pixels of the HDR scene colour.
import os, sys, traceback
out = open(r'<HOME>/.cache/oa-pass/hist_out.txt', 'w')
def say(*a):
    out.write(' '.join(str(x) for x in a) + '\n'); out.flush()
try:
    import renderdoc as rd
    cfg = open(r'<HOME>/.cache/oa-pass/hist_cfg.txt').read().split()
    scene, anchor = cfg[0], int(cfg[1])
    pts = [tuple(map(int, p.split(','))) for p in cfg[2:]]
    cap = rd.OpenCaptureFile()
    cap.OpenFile(os.path.expanduser('~/.openark/truth-captures/pure-stock-v1/%s.rdc' % scene), '', None)
    res, ctl = cap.OpenCapture(rd.ReplayOptions(), None)
    say('open', res)
    draws = []
    def walk(acts):
        for a in acts:
            if a.flags & rd.ActionFlags.Drawcall: draws.append(a)
            walk(a.children)
    walk(ctl.GetRootActions())
    say('draws', len(draws))
    d = draws[anchor - 1]
    ctl.SetFrameEvent(d.eventId, True)
    st = ctl.GetPipelineState()
    sizes = {t.resourceId: (t.width, t.height, str(t.format.Name()), t.mips) for t in ctl.GetTextures()}
    say('indices', d.numIndices, 'instances', d.numInstances)
    for u in st.GetReadOnlyResources(rd.ShaderStage.Pixel):
        r = u.descriptor.resource
        if r in sizes: say('tex', int(u.access.index), sizes[r], str(r))
    for stage in (rd.ShaderStage.Vertex, rd.ShaderStage.Pixel):
        rf = st.GetShaderReflection(stage)
        import hashlib
        b = bytes(rf.rawBytes)
        h = 0xcbf29ce484222325
        for c in b: h = ((h ^ c) * 0x100000001b3) & 0xffffffffffffffff
        say(stage, '%016x' % h, len(b))
    import struct
    for i in range(4):
        try:
            cb = st.GetConstantBlock(rd.ShaderStage.Vertex, i, 0).descriptor
        except Exception as e:
            break
        data = ctl.GetBufferData(cb.resource, cb.byteOffset, 16*8)
        f = struct.unpack('<%df' % (len(data)//4), data)
        say('vscb', i, [[round(c,3) for c in f[4*k:4*k+4]] for k in range(len(f)//4)])
    import struct
    v0 = st.GetVBuffers()[0]; ib = st.GetIBuffer()
    data = ctl.GetBufferData(v0.resourceId, v0.byteOffset, 0)
    idx = ctl.GetBufferData(ib.resourceId, ib.byteOffset + d.indexOffset * ib.byteStride, d.numIndices * ib.byteStride)
    ids = struct.unpack('<%d%s' % (d.numIndices, 'H' if ib.byteStride == 2 else 'I'), idx)
    P = [struct.unpack_from('<3f', data, (i + d.baseVertex) * v0.byteStride) for i in ids]
    say('local min', [round(min(p[k] for p in P),1) for k in range(3)], 'max', [round(max(p[k] for p in P),1) for k in range(3)], 'verts', len(set(ids)))
    vb = st.GetVBuffers()
    say('stride', [v.byteStride for v in vb][:3])
    ctl.Shutdown(); cap.Shutdown()
except Exception:
    say(traceback.format_exc())
say('done'); out.close()
os._exit(0)
