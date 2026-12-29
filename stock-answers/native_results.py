"""Named fields of fresh objects observed in native call arguments and results."""
from ark_image import BASE, HEAP, Unanswered
from script_questions import quoted


def return_tables(program):
    out = {}
    for name, places in program.a.by_name.items():
        if name.endswith("::`vftable'"):
            for r, _, k, _ in places:
                if k == "data":
                    out.setdefault(BASE+r, set()).add(name.rsplit("::", 1)[0])
    return out


def existing_object(frame, address, size):
    """Identify an indirect access after rollback, when only pre-call allocations remain."""
    a = frame.a
    for base, length, declared, _ in reversed(a.objects):
        if not (base <= address and address+size <= base+length):
            continue
        if (length < 8 or base in frame.level.objects or base in frame.roots
                or frame.labels.get(base, "").startswith("arg")
                or any(base == ptr for ptr, _, _ in frame.live_buffers.values())
                or not all(a.filled[base-HEAP:base-HEAP+8])):
            return
        # A shared vtable alone does not identify the owner. Require the
        # constructor's type or a unique PDB layout of the allocation's size.
        candidates = frame.p.return_tables.get(a.u64(base), ())
        if declared:
            if declared not in candidates:
                return
            candidates = (declared,)
        if not all(a.layouts.known(k) for k in candidates):
            return
        matches = [k for k in candidates if a.layouts.size(k) == length]
        if len(matches) != 1:
            return
        kind = matches[0]
        registered = kind == "UObject" or (0, "UObject") in a.layouts.of(kind)[2]
        if registered and (not a.classes.get(kind) or a.get(base, kind, "Class") != a.classes[kind]):
            return
        return base, length, kind, registered


def returned_fields(frame, raw, mark, written):
    """Require a fresh allocation and an exact base at offset zero.
    A folded table may represent several concrete types. All have to
    describe every store the same way, including the values in containers.
    """
    result = raw if frame.sig.result.endswith("*") else None
    output = []
    for ptr, length, _, _ in frame.a.objects[mark[1]:]:
        if (ptr, 8) not in written or ptr not in frame.labels or ptr in frame.trace.released:
            continue
        # The trace already names the address. Describe writes to it even if
        # the caller stores the pointer in a field instead of returning it.
        declared = frame.sig.result[:-1].strip() if ptr == result else ""
        output.extend(allocated_fields(frame, ptr, length, declared, written))
    return output


def allocated_fields(frame, raw, length, declared, written):
    a = frame.a
    table = a.u64(raw)
    candidates = frame.p.return_tables.get(table, ())
    if not all(a.layouts.known(k) for k in candidates):
        raise Unanswered("incomplete returned object layouts for " + declared)
    kinds = sorted(k for k in candidates if a.layouts.size(k) == length
                   and (not declared or k == declared or (0, declared) in a.layouts.of(k)[2]))
    if not kinds:
        return []
    label = frame.labels[raw]
    names = kinds if len(kinds) <= 2 else [min(kinds, key=len), "+" + str(len(kinds)-1)]
    output = [f".{label}.vftable=@table " + quoted("/".join(names)) + ";"]
    accesses = {(at, n) for at, n in written if raw <= at and at+n <= raw+length}
    seen = None
    for kind in kinds:
        fields = set()
        for at, size in accesses - {(raw, 8)}:
            overlaps = set(frame.fields(kind, at-raw, size))
            if any(not any(start <= i < start+n for _, start, n, *_ in overlaps)
                   for i in range(at-raw, at-raw+size)):
                raise Unanswered("unnamed store in returned " + kind)
            fields.update(overlaps)
        values = {}
        for name, offset, n, bit, count, t in sorted(fields):
            place = raw + offset
            if not all(a.filled[place-HEAP:place-HEAP+n]):
                raise Unanswered("partial field in returned " + kind + "." + name)
            if count:
                bits = int.from_bytes(a.read(place, n), "little") >> bit
                value = frame.describe(t, bits & ((1 << count)-1))
            elif n == 16 and (t == "FString" or t.startswith("TArray<")):
                value = frame.container_value(place, t)
            else:
                value = frame.aggregate(t, a.read(place, n))
            values[name, offset, n, bit, count] = value
        if seen is not None and seen != values:
            raise Unanswered("conflicting returned object layouts for " + declared)
        seen = values
    output.extend(f".{label}.{key[0]}={value}" for key, value in seen.items())
    frame.payloads.update(accesses)
    return output
