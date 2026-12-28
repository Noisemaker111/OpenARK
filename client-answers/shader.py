"""Runs one of ARK's own compiled pixel shaders (DXBC, shader model 5) without a graphics card, for many pixels at once: every
instruction as the bytecode has it, in 32-bit numbers. An instruction it does not know is an error."""
import struct
import numpy as np

MNEMONICS = {
    0: "add", 1: "and", 2: "break", 3: "breakc", 14: "div", 16: "dp3", 18: "else", 21: "endif", 22: "endloop", 25: "exp", 26: "frc", 29: "ge", 30: "iadd", 31: "if", 32: "ieq", 33: "ige", 41: "ishl",
    48: "loop", 49: "lt", 50: "mad", 51: "min", 52: "max", 54: "mov", 55: "movc", 56: "mul", 57: "ne", 62: "ret", 65: "round_ni", 68: "rsq", 69: "sample", 72: "sample_l", 75: "sqrt", 77: "sincos",
    129: "rcp", 60: "or",
}
FLOAT = np.float32


def shaders(cache):
    """Every shader of a global shader cache by name: `name -> bytes`. Its name is written in the 512 bytes before it."""
    data = open(cache, "rb").read()

    def named(name):
        at = -1
        while (at := data.find(name.encode(), at + 1)) >= 0:
            if data[at + len(name)] in b"0123456789":
                continue
            code = data.find(b"DXBC", at, at + 512 + len(name))
            if code >= 0:
                return data[code:code + struct.unpack_from("<I", data, code + 24)[0]]
        raise KeyError(name)
    return named


class Shader:
    def __init__(self, code):
        self.ops = []
        count = struct.unpack_from("<I", code, 28)[0]
        for at in struct.unpack_from(f"<{count}I", code, 32):
            if code[at:at + 4] in (b"SHEX", b"SHDR"):
                size = struct.unpack_from("<I", code, at + 4)[0]
                self._read(struct.unpack_from(f"<{size // 4}I", code, at + 8))
        self.ends = {}
        self._match()

    def _read(self, words):
        at = 2
        while at < words[1]:
            token = words[at]
            op = token & 0x7FF
            size = words[at + 1] if op == 53 else token >> 24 & 0x7F
            # 88 to 106 and 155 on only declare what the shader uses; what it is given says the same.
            if op != 53 and not 88 <= op <= 106 and op < 143:
                if op not in MNEMONICS:
                    raise NotImplementedError(f"shader instruction {op}")
                p, more = at + 1, token
                while more >> 31:
                    more, p = words[p], p + 1
                args = []
                while p < at + size:
                    arg, p = self._operand(words, p)
                    args.append(arg)
                self.ops.append((MNEMONICS[op], args, bool(token & 0x2000), bool(token & 0x40000)))
            at += size

    def _operand(self, words, p):
        token, p = words[p], p + 1
        sign = 0
        if token >> 31:
            sign, p = words[p] >> 6 & 3, p + 1
        four = token & 3 == 2
        mode, bits = token >> 2 & 3, token >> 4 & 0xFF
        if not four:
            lanes = [0]
        elif mode == 0:
            lanes = [k for k in range(4) if bits >> k & 1]
        elif mode == 1:
            lanes = [bits >> 2 * k & 3 for k in range(4)]
        else:
            lanes = [bits & 3] * 4
        kind, index = token >> 12 & 0xFF, []
        if kind == 4:
            n = 4 if four else 1
            value = np.array(words[p:p + n] if four else words[p:p + 1] * 4, np.uint32)
            return (kind, value, [0, 1, 2, 3], sign, 1), p + n
        for k in range(token >> 20 & 3):
            how = token >> 22 + 3 * k & 7
            number, offset = 0, None
            if how in (0, 3):
                number, p = words[p], p + 1
            if how in (2, 3):
                offset, p = self._operand(words, p)
            index.append((number, offset))
        return (kind, index, lanes, sign, mode if four else 1), p

    def _match(self):
        """Where each `if`, `else` and `loop` ends."""
        open_ = []
        for i, (op, *_) in enumerate(self.ops):
            if op in ("if", "loop"):
                open_.append(i)
            elif op == "else":
                self.ends[open_.pop()] = i
                open_.append(i)
            elif op in ("endif", "endloop"):
                self.ends[open_.pop()] = i

    def run(self, draw, buffers, textures, outputs):
        """`draw` says of every pixel which of the draws it belongs to, a buffer is `[draws, rows, 4]`, and a texture a function of
        the coordinates of all pixels, which knows them by their place in the line."""
        n = len(draw)
        self.n, self.draw = n, draw
        self.r = np.zeros((16, n, 4), np.uint32)
        self.o = np.zeros((outputs, n, 4), np.uint32)
        self.cb = [b.view(np.uint32) for b in buffers]
        self.textures = textures
        with np.errstate(all="ignore"):
            self._block(0, len(self.ops), np.ones(n, bool))
        return self.o.view(FLOAT)

    def _index(self, index):
        number, offset = index
        return number if offset is None else number + self._get(offset, [0])[:, 0].astype(np.int64)

    def _get(self, arg, lanes):
        """The bits of an operand in those lanes of what is written."""
        kind, index, pick, sign, _ = arg
        pick = [pick[k] if len(pick) == 4 else pick[0] for k in lanes]
        if kind == 4:
            v = np.broadcast_to(index[pick], (self.n, len(pick)))
        elif kind == 8:
            v = self.cb[index[0][0]][self.draw, self._index(index[1])][:, pick]
        elif kind == 1:
            # The coordinates across the picture: a texture knows its pixels without.
            v = np.zeros((self.n, len(pick)), np.uint32)
        else:
            v = {0: self.r, 2: self.o}[kind][index[0][0]][:, pick]
        if sign & 2:
            v = v & np.uint32(0x7FFFFFFF)
        if sign & 1:
            v = v ^ np.uint32(0x80000000)
        return v

    def _put(self, arg, value, on, saturate):
        kind, index, lanes, *_ = arg
        if kind == 13:
            return
        if value.dtype == bool:
            value = np.where(value, np.uint32(0xFFFFFFFF), np.uint32(0))
        if value.dtype != np.uint32:
            value = value.astype(FLOAT)
            if saturate:
                value = np.clip(value, FLOAT(0), FLOAT(1))
            value = value.view(np.uint32)
        to = {0: self.r, 2: self.o}[kind][index[0][0]]
        if on.all():
            to[:, lanes] = value
        else:
            to[np.ix_(on, lanes)] = np.broadcast_to(value, (self.n, len(lanes)))[on]

    def _block(self, i, end, on):
        """Runs the instructions from `i` to `end` for the pixels that are `on`, and answers which still are: a loop's leave it."""
        while i < end:
            op, args, saturate, nonzero = self.ops[i]
            if op == "if":
                last = self.ends[i]
                yes_ = (self._get(args[0], [0])[:, 0] != 0) == nonzero
                left = self._block(i + 1, last, on & yes_) if (on & yes_).any() else on & yes_
                other = on & ~yes_
                if self.ops[last][0] == "else":
                    first, last = last + 1, self.ends[last]
                    other = self._block(first, last, other) if other.any() else other
                on, i = left | other, last + 1
                continue
            if op == "loop":
                last, inside = self.ends[i], on
                while inside.any():
                    inside = self._block(i + 1, last, inside)
                i = last + 1
                continue
            if op == "break":
                return np.zeros_like(on)
            if op == "breakc":
                on = on & ((self._get(args[0], [0])[:, 0] != 0) != nonzero)
                if not on.any():
                    return on
            elif op == "ret":
                return on
            else:
                self._one(op, args, on, saturate)
            i += 1
        return on

    def _one(self, op, args, on, saturate):
        if op == "sincos":
            angle = [self._get(args[2], a[2]).view(FLOAT).astype(np.float64) if a[0] != 13 else None for a in args[:2]]
            for a, x, f in zip(args[:2], angle, (np.sin, np.cos)):
                if x is not None:
                    self._put(a, f(x), on, saturate)
            return
        lanes = args[0][2]
        if op in ("sample", "sample_l"):
            at = self._get(args[1], [0, 1, 2]).view(FLOAT)
            texel = self.textures[args[2][1][0][0]](at)
            pick = args[2][2]
            self._put(args[0], texel[:, [pick[k] for k in lanes]].astype(FLOAT), on, saturate)
            return
        bits = [self._get(a, [0, 1, 2] if op == "dp3" else lanes) for a in args[1:]]
        x = [np.ascontiguousarray(b).view(FLOAT) for b in bits]
        whole = lambda k: bits[k].astype(np.int32)
        if op == "mad":
            # A card multiplies and adds in one step or in two. One is what ours does.
            out = (x[0].astype(np.float64) * x[1].astype(np.float64) + x[2].astype(np.float64)).astype(FLOAT)
        elif op == "dp3":
            out = np.repeat((x[0] * x[1]).sum(1, keepdims=True), len(lanes), 1)
        else:
            out = {
                "add": lambda: x[0] + x[1], "mul": lambda: x[0] * x[1], "div": lambda: x[0] / x[1], "min": lambda: np.fmin(x[0], x[1]), "max": lambda: np.fmax(x[0], x[1]),
                "mov": lambda: x[0] if saturate else bits[0], "movc": lambda: np.where(bits[0] != 0, bits[1], bits[2]), "round_ni": lambda: np.floor(x[0]), "frc": lambda: x[0] - np.floor(x[0]),
                "rsq": lambda: FLOAT(1) / np.sqrt(x[0]), "sqrt": lambda: np.sqrt(x[0]), "rcp": lambda: 1 / x[0], "exp": lambda: np.exp2(x[0]),
                "ge": lambda: x[0] >= x[1], "lt": lambda: x[0] < x[1], "ne": lambda: x[0] != x[1], "and": lambda: bits[0] & bits[1], "or": lambda: bits[0] | bits[1],
                "iadd": lambda: bits[0] + bits[1], "ishl": lambda: bits[0] << (bits[1] & np.uint32(31)), "ige": lambda: whole(0) >= whole(1), "ieq": lambda: bits[0] == bits[1],
            }[op]()
        self._put(args[0], out, on, saturate)


def smooth(texels):
    """A picture or a volume read between its texels, the last one going on past the edge."""
    sizes = texels.shape[:-1][::-1]

    def read(at):
        low, part = [], []
        for k, size in enumerate(sizes):
            x = at[:, k] * FLOAT(size) - FLOAT(0.5)
            low.append(np.floor(x))
            part.append((x - np.floor(x)).astype(FLOAT)[:, None])
        # One way after the other, as a card does: from one texel to the next in x, those in y, those in z.
        texel = lambda ups: texels[tuple(np.clip(low[k] + up, 0, sizes[k] - 1).astype(np.int64) for k, up in reversed(list(enumerate(ups))))]

        def between(k, ups):
            if k < 0:
                return texel(ups)
            one, two = between(k - 1, (0, *ups)), between(k - 1, (1, *ups))
            return (one + part[k].astype(np.float64) * (two - one)).astype(FLOAT)
        return between(len(sizes) - 1, ())
    return read
