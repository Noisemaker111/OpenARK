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
    tgt = [t.resourceId for t in ctl.GetTextures() if str(t.resourceId).endswith("::88012")][0]
    number = {a.eventId: i + 1 for i, a in enumerate(draws)}
    say('anchor eid', d.eventId, 'target', tgt)
    for x, y in pts:
        say('== pixel', x, y)
        for m in ctl.PixelHistory(tgt, x, y, rd.Subresource(0, 0, 0), rd.CompType.Typeless):
            if not m.Passed(): continue
            f = lambda v: [round(c, 4) for c in v.floatValue[:3]]
            say(number.get(m.eventId, 'eid%d' % m.eventId), 'out', f(m.shaderOut.col), 'post', f(m.postMod.col))
    ctl.Shutdown(); cap.Shutdown()
except Exception:
    say(traceback.format_exc())
say('done'); out.close()
os._exit(0)
