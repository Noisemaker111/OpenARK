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
    acts = []
    def walk2(a_):
        for a in a_:
            acts.append(a); walk2(a.children)
    walk2(ctl.GetRootActions())
    ctl.SetFrameEvent([a.eventId for a in acts if tuple(a.dispatchDimension) == (120, 68, 1)][-1], True)
    sizes = {t.resourceId: (t.width, t.height, str(t.format.Name())) for t in ctl.GetTextures()}
    for u in ctl.GetPipelineState().GetReadOnlyResources(rd.ShaderStage.Compute):
        r = u.descriptor.resource
        if r not in sizes: continue
        w, h, fmt = sizes[r]
        vals = []
        for x, y in pts:
            v = ctl.PickPixel(r, int(x * w / 1920), int(y * h / 1080), rd.Subresource(0, 0, 0), rd.CompType.Typeless).floatValue
            vals.append([round(c, 4) for c in v])
        say(int(u.access.index), w, h, fmt, int(str(r).split('::')[1]), vals)
    ctl.Shutdown(); cap.Shutdown()
except Exception:
    say(traceback.format_exc())
say('done'); out.close()
os._exit(0)
