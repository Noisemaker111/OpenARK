"""Run ARK's built-in headless rendering module and its command list startup."""
from collections import Counter
from capstone import x86
from ark_image import BASE, Unanswered
from engine_calls import name_index


def resources(p):
    """The resource list starts empty before any render resources are registered.
    Both initialization passes must load their head from the same static pointer.
    """
    r, size, _ = p.variants("FNullDynamicRHI::Init")[0]
    reads = Counter()
    for op in p.md.disasm(p.a.read(BASE+r, size), BASE+r):
        if op.mnemonic == "mov" and op.operands[1].type == x86.X86_OP_MEM:
            src = op.operands[1]
            if src.size == 8 and src.mem.base == x86.X86_REG_RIP:
                reads[op.address + op.size + src.mem.disp] += 1
    heads = [at for at, n in reads.items() if n == 2 and p.a.unset_from <= at < p.a.unset_to]
    if len(heads) != 1 or p.a.u64(heads[0]):
        raise Unanswered("cannot identify an empty render resource list")
    return heads[0]


def start(frame):
    p, a = frame.p, frame.a
    frame.budget = 500000
    kind = "FRHICommandListExecutor"
    executor = BASE + a.rva("GRHICommandList")
    size = a.layouts.size(kind)
    if not any(n == size and k == "data" for _, n, k, _ in a.by_name["GRHICommandList"]):
        raise Unanswered("command executor layout mismatch")
    # Startup constructs two embedded lists. Each constructor increments the
    # counters that precede them, before there is a graphics driver.
    for flag in ("GIsRHIInitialized", "GIsConsoleServer", "GUsingNullRHI", "GRHISupportsRHIThread"):
        if flag in a.by_name:
            a.set_global(flag, bytes(1))
    for ptr in ("GDynamicRHI", "GRenderingThread", "GRHIThread", "RenderThreadSublistDispatchTask"):
        if ptr in a.by_name:
            a.set_global(ptr, bytes(8))
    if "GMinClipZ" in a.by_name:
        a.set_global("GMinClipZ", bytes(4))
    a.write(executor, bytes(size))
    init = "`dynamic initializer for 'GRHICommandList''"
    a.call(init)
    a.initialised.add(a.rva(init))
    module = "FNullDynamicRHIModule"
    registrar = "FStaticallyLinkedModuleRegistrant<" + module + ">"
    owner = a.alloc(a.layouts.size(registrar), registrar)
    driver = a.call(registrar+"::InitializeModule", owner)
    if not driver or a.u64(driver) != BASE + a.table_of(module):
        raise Unanswered("null driver module failed to load")
    a.write(resources(p), bytes(8))

    def load(ark):
        if ark.arg(0) != name_index(ark, "NullDrv"):
            raise Unanswered("unexpected graphics module")
        return driver

    before = len(a.replaced)
    try:
        a.answer("FModuleManager::LoadModuleChecked<IDynamicRHIModule>", load)
        a.call("InitNullRHI")
    finally:
        a.put_back(before)
        a.uc.ctl_flush_tb()
    obj = a.u64(BASE + a.rva("GDynamicRHI"))
    offset, = {i for i, base in a.layouts.of("FNullDynamicRHI")[2] if base == "IRHICommandContext"}
    context = obj + offset
    immediate = executor + a.layouts.field(kind, "CommandListImmediate")[0]
    if (not obj or not a.read(BASE+a.rva("GUsingNullRHI"), 1)[0]
            or a.get(immediate, "FRHICommandListBase", "Context") != context
            or a.name_of(a.u64(context)) != "FNullDynamicRHI::`vftable'"):
        raise Unanswered("headless context not installed")
    for init in (
        "`dynamic initializer for 'GWhiteTexture''",
        "`dynamic initializer for 'GWhiteTextureCube''",
        "`dynamic initializer for 'GRenderTargetPool''",
        "`dynamic initializer for 'GDistanceFieldVolumeTextureAtlas''",
    ):
        if init in a.by_name:
            rva = a.rva(init)
            if rva not in a.initialised:
                a.call(BASE + rva)
                a.initialised.add(rva)
    return context


def command_type(p, owner):
    """Require the template and the erased command base at the start of the payload."""
    from native_program import layout_key
    template = layout_key(owner.replace("___ptr64", "").replace("_", " "))
    payload = template[len("FRHICommand<"):-1]
    matches = []
    for kind in p.layout_aliases.get(payload, ()):
        if not p.a.layouts.known(kind):
            continue
        bases = {layout_key(k) for i, k in p.a.layouts.of(kind)[2] if not i}
        if {template, "FRHICommandBase"} <= bases:
            matches.append(kind)
    if len(matches) != 1:
        raise Unanswered("ambiguous or missing command payload for " + owner)
    return matches[0]
