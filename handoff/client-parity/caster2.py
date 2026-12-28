import os, traceback
out = open(r'<HOME>/.cache/oa-pass/cast_out.txt', 'w')
def say(*a):
    out.write(' '.join(str(x) for x in a) + '\n'); out.flush()
try:
    import renderdoc as rd
    cap = rd.OpenCaptureFile()
    cap.OpenFile(os.path.expanduser('~/.openark/truth-captures/pure-stock-v1/underwater.rdc'), '', None)
    res, ctl = cap.OpenCapture(rd.ReplayOptions(), None)
    draws = []
    def walk(acts):
        for a in acts:
            if a.flags & rd.ActionFlags.Drawcall: draws.append(a)
            walk(a.children)
    walk(ctl.GetRootActions())
    d = draws[1249 - 1]
    ctl.SetFrameEvent(d.eventId, True)
    atlas = [t for t in ctl.GetTextures() if str(t.resourceId).endswith('::84780')][0]
    number = {a.eventId: i + 1 for i, a in enumerate(draws)}
    for m in ctl.PixelHistory(atlas.resourceId, 988, 451, rd.Subresource(0, 0, 0), rd.CompType.Typeless):
        if not m.Passed() or m.eventId not in number: continue
        n = number[m.eventId]
        say(n, 'eid', m.eventId, 'depth', round(m.postMod.depth, 5))
    last = None
    for m in ctl.PixelHistory(atlas.resourceId, 988, 451, rd.Subresource(0, 0, 0), rd.CompType.Typeless):
        if m.Passed() and m.eventId in number: last = m.eventId
    ctl.SetFrameEvent(last, True)
    d = draws[number[last] - 1]
    say('caster', number[last], 'indices', d.numIndices, 'instances', d.numInstances)
    st = ctl.GetPipelineState()
    import struct
    for i in range(3):
        cb = st.GetConstantBlock(rd.ShaderStage.Vertex, i, 0).descriptor
        data = ctl.GetBufferData(cb.resource, cb.byteOffset, 16 * 12)
        f = struct.unpack('<%df' % (len(data) // 4), data)
        say('vscb', i, [[round(c, 2) for c in f[4*k:4*k+4]] for k in range(len(f) // 4)])
    ctl.Shutdown(); cap.Shutdown()
except Exception:
    say(traceback.format_exc())
say('done'); out.close()
os._exit(0)
