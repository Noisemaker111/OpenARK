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
    for i in (43, 46, 47, 114, 129): say('cb1', i, f4(cb1[i]))
    cb2 = allc[[n for n in allc if 'cb2' in n or n.endswith('2')][0]]
    for i in range(int(cb0[1].value.u32v[0]) if False else 341):
        if cb2[i].value.f32v[3] == 0: continue
        say('cap', i, 'pos', f4(cb2[i]), 'p', f4(cb2[341 + i]), 'box', f4(cb2[2046 + i]), 'h', f4(cb2[2387 + i]))
    ctl.Shutdown(); cap.Shutdown()
except Exception:
    say(traceback.format_exc())
say('done'); out.close()
os._exit(0)
