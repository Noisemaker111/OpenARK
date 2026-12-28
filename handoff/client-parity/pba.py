import os, traceback, struct
out = open(r'<HOME>/.cache/oa-pass/pba_out.txt', 'w')
def say(*a):
    out.write(' '.join(str(x) for x in a) + '\n'); out.flush()
try:
    import renderdoc as rd
    cap = rd.OpenCaptureFile()
    cap.OpenFile(os.path.expanduser('~/.openark/truth-captures/pure-stock-v1/home-inventory.rdc'), '', None)
    res, ctl = cap.OpenCapture(rd.ReplayOptions(), None)
    acts = []
    def walk(a_):
        for a in a_:
            acts.append(a); walk(a.children)
    walk(ctl.GetRootActions())
    texs = {t.resourceId: t for t in ctl.GetTextures()}
    n = 0
    for a in acts[::-1]:
        if not (a.flags & rd.ActionFlags.Drawcall): continue
        ctl.SetFrameEvent(a.eventId, True)
        st = ctl.GetPipelineState()
        refl = st.GetShaderReflection(rd.ShaderStage.Pixel)
        if refl is None: continue
        sizes = [c.byteSize for c in refl.constantBlocks]
        if not (len(sizes) >= 3 and 96 in sizes and len(refl.readOnlyResources) == 3): continue
        say('draw', a.eventId, 'cbs', [(c.name, c.byteSize) for c in refl.constantBlocks])
        for i, c in enumerate(refl.constantBlocks):
            d = st.GetConstantBlock(rd.ShaderStage.Pixel, i, 0).descriptor
            b = ctl.GetBufferData(d.resource, d.byteOffset, c.byteSize)
            f = struct.unpack('%df' % (len(b) // 4), b)
            for r in range(len(f) // 4):
                row = [round(v, 4) for v in f[r*4:r*4+4]]
                if any(row): say(c.name, r, row)
        for r in st.GetReadOnlyResources(rd.ShaderStage.Pixel):
            t = texs.get(r.descriptor.resource)
            if t: say('tex', t.width, t.height, t.format.Name(), 'view', r.descriptor.format.Name(), 'mips', r.descriptor.firstMip, r.descriptor.numMips)
            if t and t.width>=256:
                rd_mm = ctl.GetMinMax(r.descriptor.resource, rd.Subresource(0,0,0), rd.CompType.Typeless)
                say(' minmax', [round(v,3) for v in rd_mm[0].floatValue], [round(v,3) for v in rd_mm[1].floatValue])
                rd.__dict__
                for px,py in ((100,100),(t.width//2,t.height//2),(300,200)): say(' px', (px,py), [round(v,3) for v in ctl.PickPixel(r.descriptor.resource, min(px,t.width-1), min(py,t.height-1), rd.Subresource(0,0,0), rd.CompType.Typeless).floatValue])
        bl = st.GetColorBlends()[0]
        say('blend', bl.enabled, bl.colorBlend.source, bl.colorBlend.destination)
        for o in st.GetOutputTargets()[:1]:
            t = texs.get(o.resource)
            if t: say('rt', t.width, t.height, t.format.Name())
        n += 1
        if n >= 2: break
    say('found', n)
    ctl.Shutdown(); cap.Shutdown()
except Exception:
    say(traceback.format_exc())
say('done'); out.close()
os._exit(0)
