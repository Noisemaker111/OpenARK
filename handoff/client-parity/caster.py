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
    tr = ctl.DebugPixel(500, 950, rd.DebugPixelInputs())
    n = 0
    while n < 4000:
        states = ctl.ContinueDebug(tr.debugger)
        if not states: break
        for s in states:
            for c in s.changes:
                a = c.after
                say('s', s.nextInstruction, a.name, [round(v, 5) for v in a.value.f32v[:4]])
            n += 1
    say('disasm')
    say(ctl.DisassembleShader(ctl.GetPipelineState().GetGraphicsPipelineObject(), ctl.GetPipelineState().GetShaderReflection(rd.ShaderStage.Pixel), ''))
    number = {a.eventId: i + 1 for i, a in enumerate(draws)}
    say('atlasdraws', [number[u.eventId] for u in ctl.GetUsage(atlas.resourceId) if u.eventId in number][:5])
    ctl.Shutdown(); cap.Shutdown()
except Exception:
    say(traceback.format_exc())
say('done'); out.close()
os._exit(0)
