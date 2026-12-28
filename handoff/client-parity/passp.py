import os, traceback
out = open(r'<HOME>/.cache/oa-pass/pass_out.txt', 'w')
def say(*a):
    out.write(' '.join(str(x) for x in a) + '\n'); out.flush()
try:
    import renderdoc as rd
    cap = rd.OpenCaptureFile()
    cap.OpenFile(os.path.expanduser('~/.openark/truth-captures/pure-stock-v1/creatures.rdc'), '', None)
    res, ctl = cap.OpenCapture(rd.ReplayOptions(), None)
    tex = [t for t in ctl.GetTextures() if t.width == 1920 and t.height == 1080 and str(t.format.Name()) == 'R16G16B16A16_FLOAT']
    acts = []
    def walk(a_):
        for a in a_:
            acts.append(a); walk(a.children)
    walk(ctl.GetRootActions())
    start = [a.eventId for a in acts if tuple(a.dispatchDimension) == (120, 68, 1)][-1]
    last = {}
    for a in acts:
        if a.eventId < start - 200 or a.eventId > start + 6000: continue
        if not (a.flags & (rd.ActionFlags.Drawcall | rd.ActionFlags.Dispatch)): continue
        ctl.SetFrameEvent(a.eventId, True)
        for t in tex:
            v = [[round(c, 4) for c in ctl.PickPixel(t.resourceId, PX, PY, rd.Subresource(0, 0, 0), rd.CompType.Typeless).floatValue[:3]] for PX, PY in ((250, 150), (1010, 300), (820, 820))]
            if last.get(t.resourceId) != v:
                say(a.eventId, str(t.resourceId).split('::')[1], v); last[t.resourceId] = v
    ctl.Shutdown(); cap.Shutdown()
except Exception:
    say(traceback.format_exc())
say('done'); out.close()
os._exit(0)
