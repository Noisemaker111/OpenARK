"""The US keyboard of the client screen questions, shared with application startup."""
OTHERS = dict(zip((0xBA, 0xBB, 0xBC, 0xBD, 0xBE, 0xBF, 0xC0, 0xDB, 0xDC, 0xDD, 0xDE), map(ord, ";=,-./`[\\]'")))


def keyboard_character(a):
    code = a.arg(0)
    return code if 0x30 <= code <= 0x5A else OTHERS.get(code, 0)
