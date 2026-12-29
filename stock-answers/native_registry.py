"""Read the native class function tables by running the game's own registration code."""
from bisect import bisect_right
import struct

import ark_image as image
import engine_calls
from ark_image import BASE, Unanswered
from native_interfaces import interface_table


class Structs:
    """Give every referenced struct one index, including parents and nested fields.
    Only vtables refer to the shared image. No address in the registration heap is reusable."""
    def __init__(self, registry):
        self.registry = registry
        self.indices = {0: None}
        self.entries = []
        self.uses = {}

    def index(self, ptr):
        if ptr in self.indices:
            return self.indices[ptr]
        index = self.indices[ptr] = len(self.entries)
        self.entries.append(None)
        registry = self.registry
        a = registry.a
        script, ops = "UScriptStruct", "UScriptStruct::ICppStructOps"
        fields = {key: a.get(ptr, script, key) for key in
                  ("PropertiesSize", "MinAlignment", "StructFlags", "bPrepareCppStructOpsCompleted")}
        cpp = a.get(ptr, script, "CppStructOps")
        operation = None
        if cpp:
            operation = (a.u64(cpp), {k: a.get(cpp, ops, k) for k in ("Size", "Alignment")})
        table = a.u64(ptr)
        if not BASE <= table < image.TRAPS or (operation and not BASE <= operation[0] < image.TRAPS):
            raise Unanswered("unresolved struct operation table for " + registry.name(ptr))
        parent = self.index(a.get(ptr, script, "SuperStruct"))
        children = properties(registry, ptr, self, index)
        self.entries[index] = registry.name(ptr), table, fields, operation, parent, children
        return index


def properties(registry, function, structs=None, owner=None):
    """Keep property links by index, never copy pointers between emulator heaps."""
    a = registry.a
    props = registry.fields(function)
    index = {p: i+1 for i, p in enumerate(props)}
    index[0] = 0
    # An array element is owned by the array property, outside the Children list.
    # Use the same local property indices for both directions of the link.
    extra = {}
    if structs is not None:
        for p in props:
            if registry.kind(p) != "ArrayProperty":
                continue
            inner = a.get(p, "UArrayProperty", "Inner")
            if not inner:
                continue
            if inner in index or a.get(inner, "UProperty", "Outer") != p:
                raise Unanswered("inconsistent inner property for " + registry.name(p))
            props.append(inner)
            index[inner] = len(props)
            extra.setdefault(p, {})["Inner"] = index[inner]
            extra[inner] = {"Outer": index[p]}
    # Inherited struct property links can point into the parent. Only restore the
    # declared children and Next chain here. Other links remain unreadable.
    script = isinstance(owner, int)
    heads = ("Children",) if script else ("Children", "FirstPropertyToInit", "PropertyLink", "DestructorLink", "RefLink", "PostConstructLink")
    chains = ("Next",) if script else ("Next", "PropertyLinkNext", "DestructorLinkNext", "NextRef", "PostConstructLinkNext")
    links = {k: index[a.get(function, "UScriptStruct" if script else "UFunction", k)] for k in heads}
    values = []
    for p in props:
        kind = "U" + registry.kind(p)
        data = {k: a.get(p, kind, k) for k in
                ("ObjectFlags", "PropertyFlags", "Offset_Internal", "ArrayDim", "ElementSize", "RepIndex")}
        if kind == "UStructProperty" and structs is not None:
            ptr = a.get(p, kind, "Struct")
            if ptr:
                structs.uses.setdefault(owner, {})[len(values)] = structs.index(ptr)
        if kind == "UBoolProperty":
            for key in ("ByteOffset", "ByteMask", "FieldMask", "FieldSize"):
                data[key] = a.get(p, kind, key)
        chain = extra.get(p, {})
        if "Outer" not in chain:
            chain.update({k: index[a.get(p, kind, k)] for k in chains})
        values.append((registry.name(p), kind, a.u64(p), data, chain))
    return links, values


def restore_interfaces(a, rows):
    """Rebuild in the watched registry region. Leave padding and excess capacity unreadable."""
    kind = "FImplementedInterface"
    stride = a.layouts.size(kind)
    for name, (entries, capacity) in rows.items():
        data = a.alloc(capacity * stride, note=name + ".Interfaces", zero=False) if capacity else 0
        for index, (target, offset, script) in enumerate(entries):
            item = data + index * stride
            a.set(item, kind, "Class", a.classes[target])
            a.set(item, kind, "PointerOffset", offset)
            a.set(item, kind, "bImplementedByK2", script)
        a.set(a.classes[name], "UClass", "Interfaces", struct.pack("<Qii", data, len(entries), capacity))


def registrations(with_structs=False):
    from registry import Registry
    registry = Registry()
    a = registry.a
    classes = {}
    structs = Structs(registry) if with_structs else None
    incomplete = []
    registered = registry.all_classes()
    for kind, cls in registered.items():
        if with_structs:
            for link in ("PropertyLink", "PostConstructLink", "DestructorLink", "RefLink"):
                if a.get(cls, "UClass", link):
                    incomplete.append((kind, link))
        functions = []
        for child in registry.fields(cls):
            if registry.kind(child) != "Function":
                continue
            values = {key: a.get(child, "UFunction", key) for key in
                      ("ObjectFlags", "FunctionFlags", "ParmsSize", "NumParms", "ReturnValueOffset", "PropertiesSize", "Func")}
            # A null parent is a real result of registration. Never carry a
            # non-null address into a different heap.
            if with_structs and not a.get(child, "UFunction", "SuperStruct"):
                values["SuperStruct"] = 0
            if a.get(child, "UFunction", "Outer") != cls or a.u32(child + a.layouts.field("UFunction", "Script")[0] + 8):
                raise Unanswered("unexpected registration for " + kind + "::" + registry.name(child))
            name = registry.name(child)
            props = properties(registry, child, structs, kind + "::" + name)
            functions.append((name, values, props))
        classes[kind] = functions
    return (classes, structs.entries, structs.uses, incomplete, interface_table(a, registered)) if with_structs else classes


class Functions:
    """Rebuild only the registered fields in the watched heap. Leave any others unreadable."""

    def __init__(self, a):
        # The engine's weak references consult the chunk installed by
        # engine_calls._object_list. Keep it separate from class metadata.
        objects = BASE + a.rva("GUObjectArray") + a.layouts.field("FUObjectArray", "ObjObjects")[0]
        self.chunks = a.get(objects, "FChunkedFixedUObjectArray", "Objects")
        self.slot_size = a.layouts.size("FUObjectItem")
        self.slot_fields = {a.layouts.field("FUObjectItem", k)[:2] for k in ("Object", "SerialNumber")}
        self.labels = {}
        self.classes = {}
        self.methods = {}
        self.parameters = {}
        self.void_functions = {}
        self.no_result = (1 << (8 * a.layouts.field("UFunction", "ReturnValueOffset")[1])) - 1
        self.invoke = BASE + a.rva("UFunction::Invoke")
        self.start = a.top
        functions, structs, uses, self.incomplete, interfaces = image.cached("native-registered-interfaces", lambda: registrations(True))
        offset, size, *_ = a.layouts.field("UClass", "FuncMap")
        pending = []
        for kind, entries in functions.items():
            cls = engine_calls.class_of(a, kind)
            self.classes[cls] = kind
            self.methods[cls] = [name for name, _, _ in entries]
            self.labels[cls+offset] = "map " + kind
            a.set(cls, "UClass", "FuncMap", bytes(size))
            for name, values, (links, props) in entries:
                label = kind + "::" + name
                f = a.alloc(a.layouts.size("UFunction"), "UFunction", note=label, zero=False)
                self.labels[f] = "function " + label
                if values["ReturnValueOffset"] == self.no_result:
                    self.void_functions[f] = values["ParmsSize"]
                if values["ParmsSize"]:
                    self.parameters[f] = (f"{kind[1:]}_event{name}_Parms", values["ParmsSize"])
                a.write(f, struct.pack("<Q", BASE + a.by_mangled["??_7UFunction@@6B@"]))
                for key, value in values.items():
                    a.set(f, "UFunction", key, value)
                a.set(f, "UFunction", "Outer", cls)
                a.set(f, "UFunction", "Class", engine_calls.class_of(a, "UFunction"))
                a.set(f, "UFunction", "Name", engine_calls.name_bytes(a, name))
                a.set(f, "UFunction", "Script", bytes(16))
                pending.append((f, label, label, links, props))
                a.call("UClass::AddFunctionToFunctionMap", cls, f)
        restore_interfaces(a, interfaces)
        # All structs must have storage before fields can point at them.
        layouts = []
        for index, (name, table, fields, operation, parent, children) in enumerate(structs):
            script, ops = "UScriptStruct", "UScriptStruct::ICppStructOps"
            at = a.alloc(a.layouts.size(script), script, name, zero=False)
            layouts.append(at)
            pending.append((at, name, index, *children))
            self.labels[at] = "struct " + name
            a.write(at, struct.pack("<Q", table))
            for key, value in fields.items():
                a.set(at, script, key, value)
            cpp = 0
            if operation:
                vtable, data = operation
                cpp = a.alloc(a.layouts.size(ops), ops, name, zero=False)
                self.labels[cpp] = "struct operations " + name
                a.write(cpp, struct.pack("<Q", vtable))
                for key, value in data.items():
                    a.set(cpp, ops, key, value)
            a.set(at, script, "CppStructOps", cpp)
        for at, (_, _, _, _, parent, _) in zip(layouts, structs):
            a.set(at, "UScriptStruct", "SuperStruct", 0 if parent is None else layouts[parent])
        # Register properties after all the names in the function maps. This keeps
        # their name indices and hence the lookup bucket order independent of the properties.
        for f, label, owner, links, props in pending:
            addresses = [0] + [a.alloc(a.layouts.size(t), t, label+"."+field, zero=False)
                               for field, t, *_ in props]
            for at, (field, t, table, data, chain) in zip(addresses[1:], props):
                # The array and its inner property share their registered name.
                self.labels[at] = (self.labels[addresses[chain["Outer"]]] + ".Inner" if "Outer" in chain
                                   else "property " + label + "." + field)
                a.write(at, struct.pack("<Q", table))
                a.set(at, t, "Class", engine_calls.class_of(a, t))
                a.set(at, t, "Name", engine_calls.name_bytes(a, field))
                if "Outer" not in chain:
                    a.set(at, t, "Outer", f)
                for key, value in data.items():
                    a.set(at, t, key, value)
                for key, i in chain.items():
                    a.set(at, t, key, addresses[i])
            for index, struct_id in uses.get(owner, {}).items():
                a.set(addresses[index+1], "UStructProperty", "Struct", layouts[struct_id])
            for key, i in links.items():
                a.set(f, "UScriptStruct" if isinstance(owner, int) else "UFunction", key, addresses[i])
        # Publish each uniquely owned StaticClass slot, as registration does before any event.
        for cls, kind in self.classes.items():
            for rva in a.class_pointers.get(kind, ()):
                if a.class_kept_at.get(BASE + rva) == kind:
                    a.write(BASE + rva, struct.pack("<Q", cls))
        self.end = a.top
        self.size = a.layouts.size("UClass")
        self.bases = sorted(self.classes)
        self.offset, self.extent = offset, size
        for name in ("UObject::FindFunctionChecked", "UClass::FindFunctionByName", "UObject::ProcessEvent", "AActor::ProcessEvent"):
            r, first = a.first_bytes[name]
            a.uc.mem_write(BASE+r, first[:5])
            del a.first_bytes[name]
        a.uc.ctl_flush_tb()
        # No package is being post-loaded and the collector is not running during a question.
        for name in ("GIsRoutingPostLoad", "GIsGarbageCollecting", "GAllowActorScriptExecutionInEditor"):
            a.set_global(name, b"\0")

    def registered_read(self, frame, at, size):
        """Only the directory and an intact slot for a known input object.
        A stale serial, missing object or changed slot still needs a frame."""
        a = frame.a
        if a.u64(self.chunks) != a.object_slots:
            return False
        if at == self.chunks and size == 8:
            return True
        index, offset = divmod(at - a.object_slots, self.slot_size)
        if not 0 < index < engine_calls.OBJECT_SLOTS or (offset, size) not in self.slot_fields:
            return False
        slot = at - offset
        obj = a.get(slot, "FUObjectItem", "Object")
        if not obj or not (obj in frame.labels or obj in self.classes or frame.level and obj in frame.level.objects):
            return False
        return (a.get(slot, "FUObjectItem", "SerialNumber") == index
                and a.get(obj, "UObject", "InternalIndex") == index)

    def contains(self, at, size):
        if self.start <= at and at+size <= self.end:
            return True
        index = bisect_right(self.bases, at) - 1
        return index >= 0 and at+size <= self.bases[index]+self.size

    def map_offset(self, at):
        """Class-relative address inside a registered UClass's own function map."""
        index = bisect_right(self.bases, at) - 1
        if index >= 0:
            offset = at - self.bases[index]
            if self.offset <= offset < self.offset + self.extent:
                return offset

    def map_pointer(self, at):
        if (offset := self.map_offset(at)) is not None:
            delta = offset - self.offset
            return self.labels[at-delta] + (f"+{delta}" if delta else "")

    def empty_result(self, a, target, slot, value, dispatch):
        """A void event passes its return sentinel relative to the original argument block."""
        if slot not in (2, 3) or value < self.no_result:
            return False
        at = a.arg(slot-1)
        if not image.STACK <= at <= image.STACK + image.STACK_SIZE - a.layouts.size("FFrame"):
            return False
        node = a.get(at, "FFrame", "Node")
        if node not in self.void_functions:
            return False
        size = self.void_functions[node]
        locals_at = a.get(at, "FFrame", "Locals")
        if size:
            if not dispatch or dispatch[-1][1] != node:
                return False
            params = dispatch[-1][2]
            end = image.STACK + image.STACK_SIZE
            if not all(image.STACK <= p <= end - size for p in (params, locals_at)):
                return False
            if value != params + self.no_result:
                return False
        elif locals_at or value != self.no_result:
            return False
        if slot == 3:
            return target == self.invoke and a.arg(0) == node
        return target == a.get(node, "UFunction", "Func")

    def arguments(self, frame, function, at):
        """Decode an event's input block from the generated parameter layout, excluding return storage."""
        if not at or function not in self.parameters:
            return ""
        kind, size = self.parameters[function]
        a = frame.a
        if not a.layouts.known(kind) or a.layouts.size(kind) < size:
            raise Unanswered("missing event layout " + kind)
        if not image.STACK <= at <= image.STACK + image.STACK_SIZE - size:
            raise Unanswered("event arguments outside stack " + kind)
        values = []
        for name, offset, n, bit, count, t in frame.fields(kind, 0, size):
            if name == "ReturnValue":
                continue
            if offset+n > size:
                raise Unanswered("event field outside parameter block " + kind + "." + name)
            data = a.read(at+offset, n)
            if count:
                data = ((int.from_bytes(data, "little") >> bit) & ((1 << count)-1)).to_bytes(frame.size(t), "little")
            values.append(name + "=" + frame.aggregate(t, data))
        return "{" + ",".join(values) + "}"


def event_startup(program):
    """Prepare a quiescent event stack and run Invoke's guarded local name initializer in the image."""
    from capstone import x86
    import unicorn
    a = program.a

    def body(name):
        r, size, _ = program.variants(name)[0]
        return list(program.md.disasm(a.read(BASE+r, size), BASE+r))

    def global_at(op):
        if any(arg.type == x86.X86_OP_MEM and arg.mem.base == x86.X86_REG_RIP for arg in op.operands):
            return op.address + op.size + op.disp

    # The unnamed nesting counter is incremented on entry and decremented on return.
    ops = body("UObject::ProcessEvent")
    counters = [{global_at(op) for op in ops if op.mnemonic == ins and op.operands[0].size == 4}
                for ins in ("inc", "dec")]
    depth, = (counters[0] & counters[1]) - {None}
    a.write(depth, bytes(4))
    for name in ("GFullStackTrace", "GShouldOverrideProgressBarPercent"):
        a.set_global(name, bytes(1))

    size, = {size for _, size, kind, _ in a.by_name["GScriptStack"] if kind == "data" and size}
    a.set_global("GScriptStack", bytes(size))

    ops = body("UFunction::Invoke")
    branch = next(op for op in ops if op.mnemonic == "jne")
    end = branch.operands[0].imm
    prefix = [op for op in ops if op.address < end]
    calls = [op for op in prefix if op.mnemonic == "call"]
    stores = {global_at(op) for op in prefix if op.mnemonic == "mov" and op.operands[0].type == x86.X86_OP_MEM}
    loads = {global_at(op) for op in prefix if op.mnemonic == "mov" and op.operands[1].type == x86.X86_OP_MEM}
    direct = len(calls) == 1 and calls[0].operands[0].imm-BASE in {r for r, _, _ in program.variants("FName::Init")}
    # The server inlines FName::Init, testing the same table flag in its guarded block.
    inline = any(op.mnemonic == "cmp" and global_at(op) == BASE+engine_calls.NAMES_READY for op in prefix)
    if not direct and not inline:
        raise Unanswered("unknown event initializer")
    guard, = (stores & loads) - {None}
    a.write(guard, bytes(4))
    # Inlined initialization can jump past the two loads of the already-cached value.
    if prefix[-1].mnemonic == "jmp" and prefix[-1].operands[0].type == x86.X86_OP_IMM:
        end = prefix[-1].operands[0].imm
    arrived = False

    def initialized(uc, *_):
        nonlocal arrived
        arrived = True
        uc.emu_stop()

    stop = a.uc.hook_add(unicorn.UC_HOOK_CODE, initialized, begin=end, end=end)
    try:
        a.call("UFunction::Invoke")
    finally:
        a.uc.hook_del(stop)
        a.uc.ctl_flush_tb()
    if not arrived or not a.u32(guard):
        raise Unanswered("event initializer did not run")
    return depth
