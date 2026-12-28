import os, traceback, struct
out = open(r'<HOME>/.cache/oa-pass/af_out.txt', 'w')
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
    n = 0
    for a in acts:
        if not (a.flags & rd.ActionFlags.Drawcall) or a.numIndices > 6: continue
        ctl.SetFrameEvent(a.eventId, False)
        st = ctl.GetPipelineState()
        refl = st.GetShaderReflection(rd.ShaderStage.Pixel)
        if refl is None: continue
        ro = [texs.get(r.descriptor.resource) for r in st.GetReadOnlyResources(rd.ShaderStage.Pixel)]
        if not any(t and t.depth > 8 and t.width >= 32 and t.height >= 32 for t in ro): continue
        say('draw', a.eventId, 'tex', [(t.width, t.height, t.depth) for t in ro if t], 'cbs', [c.byteSize for c in refl.constantBlocks])
        ctl.SetFrameEvent(a.eventId, True)
        st = ctl.GetPipelineState()
        for i, c in enumerate(refl.constantBlocks):
            d = st.GetConstantBlock(rd.ShaderStage.Pixel, i, 0).descriptor
            b = ctl.GetBufferData(d.resource, d.byteOffset, c.byteSize)
            f = struct.unpack('%df' % (len(b) // 4), b)
            for r in range(min(len(f) // 4, 140)):
                row = [round(v, 5) for v in f[r*4:r*4+4]]
                if any(row): say(c.name, r, row)
        bl = st.GetColorBlends()[0]
        say('blend', bl.enabled, bl.colorBlend.source, bl.colorBlend.destination)
        n += 1
        if n >= 3: break
    say('found', n)
    ctl.Shutdown(); cap.Shutdown()
except Exception:
    say(traceback.format_exc())
say('done'); out.close()
os._exit(0)
