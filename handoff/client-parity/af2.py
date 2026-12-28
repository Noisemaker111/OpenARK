import os, traceback, struct
out = open(r'<HOME>/.cache/oa-pass/af2_out.txt', 'w')
def say(*a):
    out.write(' '.join(str(x) for x in a) + '\n'); out.flush()
try:
    import renderdoc as rd
    cap = rd.OpenCaptureFile()
    cap.OpenFile(os.path.expanduser('~/.openark/truth-captures/pure-stock-v1/creatures.rdc'), '', None)
    res, ctl = cap.OpenCapture(rd.ReplayOptions(), None)
    acts = []
    def walk(a_):
        for a in a_:
            acts.append(a); walk(a.children)
    walk(ctl.GetRootActions())
    texs = {t.resourceId: t for t in ctl.GetTextures()}
    lut=[t for t in texs.values() if (t.width,t.height) in ((256,64),(64,16),(256,128),(2048,128),(1024,256))]
    say('luts', [(str(t.resourceId), t.width, t.height, t.depth, t.format.Name(), [(u.eventId, str(u.usage)) for u in ctl.GetUsage(t.resourceId)][:6]) for t in lut])
    say('vols', [(str(t.resourceId), t.width, t.height, t.depth, t.format.Name(), sorted(set(str(u.usage) for u in ctl.GetUsage(t.resourceId))), [u.eventId for u in ctl.GetUsage(t.resourceId)][:5]) for t in texs.values() if t.depth > 8])
    ctl.Shutdown(); cap.Shutdown()
except Exception:
    say(traceback.format_exc())
say('done'); out.close()
os._exit(0)
