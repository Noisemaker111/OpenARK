import os, sys, traceback
out = open(r'<HOME>/.cache/oa-pass/dbg_out.txt', 'w')
def say(*a):
    out.write(' '.join(str(x) for x in a) + '\n'); out.flush()
try:
    import renderdoc as rd
    x, y = [int(v) for v in open(r'<HOME>/.cache/oa-pass/dbg_cfg.txt').read().split()]
    cap = rd.OpenCaptureFile()
    cap.OpenFile(os.path.expanduser('~/.openark/truth-captures/pure-stock-v1/underwater.rdc'), '', None)
    res, ctl = cap.OpenCapture(rd.ReplayOptions(), None)
    ctl.SetFrameEvent(6908, True)
    tr = ctl.DebugThread((x // 16, y // 16, 0), (x % 16, y % 16, 0))
    def val(v):
        if v.members: return '[%d]' % len(v.members)
        return str([round(c, 5) for c in v.value.f32v[:4]])
    for cb in tr.constantBlocks:
        for m in cb.members:
            if m.name in ('cb0[0]', 'cb0[3]', 'cb0[5]', 'cb1[46]', 'cb1[47]', 'cb1[114]', 'cb1[129]') or m.name.startswith('cb0['):
                say('CB', cb.name, m.name, val(m), list(m.value.u32v[:4]))
            for n in m.members:
                if n.name.split('[')[-1] in ('46]', '114]', '129]') : say('CB', n.name, val(n))
    n = 0
    while n < 20000:
        states = ctl.ContinueDebug(tr.debugger)
        if not states: break
        for s in states:
            for c in s.changes:
                a = c.after
                if a.name.startswith('r'):
                    say(s.nextInstruction, a.name, val(a))
            n += 1
    ctl.FreeTrace(tr)
    ctl.Shutdown(); cap.Shutdown()
except Exception:
    say(traceback.format_exc())
say('done'); out.close()
os._exit(0)
