"""Named fields of newly allocated objects returned by native calls."""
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


def returned_fields(frame, raw, mark, written):
    """Require a fresh allocation and an exact base at offset zero.
    A folded table may represent several concrete types. All have to
    describe every store the same way, including the values in containers.
    """
    a = frame.a
    if not frame.sig.result.endswith("*") or not raw or (raw, 8) not in written:
        return []
    length = next((n for ptr, n, _, _ in a.objects[mark[1]:] if ptr == raw), 0)
    if not length:
        return []
    table = a.u64(raw)
    declared = frame.sig.result[:-1].strip()
    candidates = frame.p.return_tables.get(table, ())
    if not all(a.layouts.known(k) for k in candidates):
        raise Unanswered("incomplete returned object layouts for " + declared)
    kinds = sorted(k for k in candidates if a.layouts.size(k) == length
                   and (k == declared or (0, declared) in a.layouts.of(k)[2]))
    if not kinds:
        return []
    label = frame.labels[raw]
    names = kinds if len(kinds) <= 2 else [min(kinds, key=len), "+" + str(len(kinds)-1)]
    output = [f".{label}.vftable=@table " + quoted("/".join(names)) + ";"]
    accesses = {(at, n) for at, n in written if raw <= at < raw+length}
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
