"""Read the native class function tables by running the game's own registration code."""
from bisect import bisect_right
import struct

import ark_image as image
import engine_calls
from ark_image import BASE, Unanswered


def registrations():
    from registry import Registry
    registry = Registry()
    a = registry.a
    classes = {}
    for kind, cls in registry.all_classes().items():
        functions = []
        for child in registry.fields(cls):
            if registry.kind(child) != "Function":
                continue
            values = {key: a.get(child, "UFunction", key) for key in
                      ("ObjectFlags", "FunctionFlags", "ParmsSize", "NumParms", "ReturnValueOffset", "PropertiesSize", "Func")}
            if a.get(child, "UFunction", "Outer") != cls or a.u32(child + a.layouts.field("UFunction", "Script")[0] + 8):
                raise Unanswered("unexpected registration for " + kind + "::" + registry.name(child))
            functions.append((registry.name(child), values))
        classes[kind] = functions
    return classes


class Functions:
    """Rebuild only the registered fields in the watched heap. Leave any others unreadable."""

    def __init__(self, a):
        self.labels = {}
        self.classes = {}
        self.methods = {}
        self.parameters = {}
        self.start = a.top
        functions = image.cached("native-registrations", registrations)
        offset, size, *_ = a.layouts.field("UClass", "FuncMap")
        for kind, entries in functions.items():
            cls = engine_calls.class_of(a, kind)
            self.classes[cls] = kind
            self.methods[cls] = [name for name, _ in entries]
            self.labels[cls+offset] = "map " + kind
            a.set(cls, "UClass", "FuncMap", bytes(size))
            for name, values in entries:
                label = kind + "::" + name
                f = a.alloc(a.layouts.size("UFunction"), "UFunction", note=label, zero=False)
                self.labels[f] = "function " + label
                if values["ParmsSize"]:
                    self.parameters[f] = (f"{kind[1:]}_event{name}_Parms", values["ParmsSize"])
                a.write(f, struct.pack("<Q", BASE + a.by_mangled["??_7UFunction@@6B@"]))
                for key, value in values.items():
                    a.set(f, "UFunction", key, value)
                a.set(f, "UFunction", "Outer", cls)
                a.set(f, "UFunction", "Class", engine_calls.class_of(a, "UFunction"))
                a.set(f, "UFunction", "Name", engine_calls.name_bytes(a, name))
                a.set(f, "UFunction", "Script", bytes(16))
                a.call("UClass::AddFunctionToFunctionMap", cls, f)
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

    def contains(self, at, size):
        if self.start <= at and at+size <= self.end:
            return True
        index = bisect_right(self.bases, at) - 1
        return index >= 0 and at+size <= self.bases[index]+self.size

    def map_pointer(self, at):
        index = bisect_right(self.bases, at) - 1
        if index >= 0:
            base = self.bases[index]
            offset = at - base - self.offset
            if 0 <= offset < self.extent:
                return self.labels[base+self.offset] + (f"+{offset}" if offset else "")

    def arguments(self, frame, function, at):
        """Decode an event's input block from the generated parameter layout, excluding return storage."""
        if not at or function not in self.parameters:
            return ""
        kind, size = self.parameters[function]
        a = frame.a
        if not a.layouts.known(kind) or a.layouts.size(kind) != size:
            raise Unanswered("missing event layout " + kind)
        if not image.STACK <= at <= image.STACK + image.STACK_SIZE - size:
            raise Unanswered("event arguments outside stack " + kind)
        values = []
        for name, offset, n, bit, count, t in frame.fields(kind, 0, size):
            if name == "ReturnValue":
                continue
            data = a.read(at+offset, n)
            if count:
                data = ((int.from_bytes(data, "little") >> bit) & ((1 << count)-1)).to_bytes(frame.size(t), "little")
            values.append(name + "=" + frame.aggregate(t, data))
        return "{" + ",".join(values) + "}"
