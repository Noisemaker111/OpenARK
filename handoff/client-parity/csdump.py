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
    ctl.SetFrameEvent(6908, True)
    st = ctl.GetPipelineState()
    rf = st.GetShaderReflection(rd.ShaderStage.Compute)
    open(r'<HOME>/.cache/oa-pass/cs6908.dxbc','wb').write(bytes(rf.rawBytes))
    for u in st.GetReadOnlyResources(rd.ShaderStage.Compute):
        say('srv', int(u.access.index), str(u.descriptor.resource))
    for u in st.GetReadWriteResources(rd.ShaderStage.Compute):
        say('uav', int(u.access.index), str(u.descriptor.resource))
    ctl.Shutdown(); cap.Shutdown()
except Exception:
    say(traceback.format_exc())
say('done'); out.close()
os._exit(0)
