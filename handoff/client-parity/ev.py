import os, sys, traceback
out = open(r'<HOME>/.cache/oa-pass/hist_out.txt', 'w')
def say(*a):
    out.write(' '.join(str(x) for x in a) + '\n'); out.flush()
try:
    import renderdoc as rd
    cap = rd.OpenCaptureFile()
    cap.OpenFile(os.path.expanduser('~/.openark/truth-captures/pure-stock-v1/underwater.rdc'), '', None)
    res, ctl = cap.OpenCapture(rd.ReplayOptions(), None)
    sf = ctl.GetStructuredFile()
    tex = {str(t.resourceId).split('::')[1]: t for t in ctl.GetTextures()}
    acts = []
    def walk(a_):
        for a in a_:
            acts.append(a); walk(a.children)
    walk(ctl.GetRootActions())
    for a in acts:
        if 6842 <= a.eventId <= 6945:
            ctl.SetFrameEvent(a.eventId, True)
            vals = []
            for i in ('87836', '88114'):
                t = tex[i]
                for x, y in ((500, 950), (900, 600)):
                    vals.append([round(c, 4) for c in ctl.PickPixel(t.resourceId, x, y, rd.Subresource(0, 0, 0), rd.CompType.Typeless).floatValue[:3]])
            say(a.eventId, a.GetName(sf)[:60], a.dispatchDimension, str(a.copyDestination), str(a.copySource), vals)
    ctl.Shutdown(); cap.Shutdown()
except Exception:
    say(traceback.format_exc())
say('done'); out.close()
os._exit(0)
