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
    import struct
    st = ctl.GetPipelineState()
    cb = st.GetConstantBlock(rd.ShaderStage.Pixel, 0, 0).descriptor
    data = ctl.GetBufferData(cb.resource, cb.byteOffset, 16 * 32)
    f = struct.unpack('<%df' % (len(data) // 4), data)
    for k in range(len(f) // 4):
        if any(f[4*k:4*k+4]): say('cb0', k, [round(c, 5) for c in f[4*k:4*k+4]])
    for i in (1,):
        say('blend', str([(b.enabled, b.writeMask, str(b.colorBlend.operation)) for b in st.GetColorBlends()][:2]))
    ctl.Shutdown(); cap.Shutdown()
except Exception:
    say(traceback.format_exc())
say('done'); out.close()
os._exit(0)
