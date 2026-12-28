import os, sys, traceback
out = open(r'<HOME>/.cache/oa-pass/snow_out.txt', 'w')
def say(*a):
    out.write(' '.join(str(x) for x in a) + '\n'); out.flush()
try:
    import renderdoc as rd
    x, y = [int(v) for v in open(r'<HOME>/.cache/oa-pass/snow_cfg.txt').read().split()]
    cap = rd.OpenCaptureFile()
    cap.OpenFile(os.path.expanduser('~/.openark/truth-captures/pure-stock-v1/snow.rdc'), '', None)
    res, ctl = cap.OpenCapture(rd.ReplayOptions(), None)
    acts = []
    def walk(a_):
        for a in a_:
            acts.append(a); walk(a.children)
    walk(ctl.GetRootActions())
    disp = [a.eventId for a in acts if tuple(a.dispatchDimension) == (120, 68, 1)]
    say('dispatches', disp)
    ctl.SetFrameEvent(disp[-1], True)
    tr = ctl.DebugThread((x // 16, y // 16, 0), (x % 16, y % 16, 0))
    def val(v):
        if v.members: return '[%d]' % len(v.members)
        return str([round(c, 5) for c in v.value.f32v[:4]])
    import struct
    st = ctl.GetPipelineState()
    blocks = {}
    for cb in tr.constantBlocks: blocks[cb.name] = cb
    def f4(m): return [round(c, 3) for c in m.value.f32v[:4]]
    def flat(ms):
        for m in ms:
            if m.members:
                for n in flat(m.members): yield n
            else: yield m
    allc = {n: list(flat(c.members)) for n, c in blocks.items()}
    say('blocks', {n: len(v) for n, v in allc.items()})
    cb0 = allc[[n for n in allc if 'cb0' in n or n.endswith('0')][0]]
    say('cb0', [list(m.value.u32v[:4]) for m in cb0])
    cb1 = allc[[n for n in allc if 'cb1' in n or n.endswith('1')][0]]
    for i in (43, 46, 47, 114, 115, 116, 117, 118, 119, 120, 121, 122, 123, 124, 125, 126, 127, 128, 129): say('cb1', i, f4(cb1[i]))
    cb2 = allc[[n for n in allc if 'cb2' in n or n.endswith('2')][0]]
    for i in range(int(cb0[1].value.u32v[0]) if False else 341):
        if cb2[i].value.f32v[3] == 0: continue
        say('cap', i, 'pos', f4(cb2[i]), 'p', f4(cb2[341 + i]), 'box', f4(cb2[2046 + i]), 'h', f4(cb2[2387 + i]))
    last = {}
    n = 0
    while n < 30000:
        states = ctl.ContinueDebug(tr.debugger)
        if not states: break
        for st_ in states:
            for c in st_.changes:
                a = c.after
                if a.name in ('r0', 'r2', 'r3', 'r4', 'r12'):
                    say('step', st_.nextInstruction, a.name, [round(v, 5) for v in a.value.f32v[:4]])
            n += 1
    ctl.Shutdown(); cap.Shutdown()
except Exception:
    say(traceback.format_exc())
say('done'); out.close()
os._exit(0)
