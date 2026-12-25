"""pe.py <exe>..: what Windows has to do with an exe before main: sections, DLLs it names, relocations, TLS callbacks, load flags, signature.
pe.py --unsign <in> <out>: a copy without its Authenticode signature, all else the same bytes.
pe.py --flags <DependentLoadFlags> aslr|noaslr <in> <out>: a copy with those two linker settings."""
import struct, sys
from pathlib import Path


class Pe:
    def __init__(s, path):
        s.b = b = Path(path).read_bytes(); s.path = path
        pe = struct.unpack_from("<I", b, 0x3C)[0]; s.opt = pe + 24
        n, optsize = struct.unpack_from("<H", b, pe + 6)[0], struct.unpack_from("<H", b, pe + 20)[0]
        s.sections = []
        for i in range(n):
            o = s.opt + optsize + 40 * i; vsize, va, raw, ptr = struct.unpack_from("<IIII", b, o + 8)
            s.sections.append((b[o:o + 8].rstrip(b"\0").decode(), va, vsize, ptr, raw))
        s.chars = struct.unpack_from("<H", b, s.opt + 70)[0]
        s.dirs = [struct.unpack_from("<II", b, s.opt + 112 + 8 * i) for i in range(16)]

    def at(s, rva):
        for _, va, vsize, ptr, raw in s.sections:
            if va <= rva < va + max(vsize, raw): return ptr + rva - va
        raise ValueError(hex(rva))

    def name(s, rva): o = s.at(rva); return s.b[o:s.b.index(b"\0", o)].decode()

    def thunks(s, rva):
        n = 0; o = s.at(rva); names = []
        while (v := struct.unpack_from("<Q", s.b, o + 8 * n)[0]):
            names.append(f"#{v & 0xffff}" if v >> 63 else s.name(v + 2)); n += 1
        return names

    def imports(s):
        out = {}; rva, size = s.dirs[1]
        if not size: return out
        o = s.at(rva)
        while (d := struct.unpack_from("<IIIII", s.b, o))[3]:
            out.setdefault(s.name(d[3]).lower(), []).extend(s.thunks(d[0] or d[4])); o += 20
        return out

    def delayed(s):
        rva, size = s.dirs[13]; out = []
        if not size: return out
        o = s.at(rva)
        while (d := struct.unpack_from("<8I", s.b, o))[1]: out.append(s.name(d[1]).lower()); o += 32
        return out

    def relocs(s):
        rva, size = s.dirs[5]; n = pages = 0
        if not size: return 0, 0
        o = end = s.at(rva); end += size
        while o < end:
            _, block = struct.unpack_from("<II", s.b, o)
            if not block: break
            n += (block - 8) // 2; pages += 1; o += block
        return n, pages

    def tls(s):
        rva, size = s.dirs[9]
        if not size: return "none"
        o = s.at(rva); start, end, _, cb = struct.unpack_from("<QQQQ", s.b, o); base = struct.unpack_from("<Q", s.b, s.opt + 24)[0]
        n = 0
        if cb:
            c = s.at(cb - base)
            while struct.unpack_from("<Q", s.b, c + 8 * n)[0]: n += 1
        return f"{end - start} bytes, {n} callbacks"

    def loadflag(s):
        rva, size = s.dirs[10]
        return hex(struct.unpack_from("<H", s.b, s.at(rva) + 78)[0]) if size else "no load config"


def unsign(src, dst):
    p = Pe(src); off, size = p.dirs[4]
    if not size: raise SystemExit(f"{src} has no signature")
    b = bytearray(p.b); struct.pack_into("<II", b, p.opt + 112 + 32, 0, 0)
    assert off + size >= len(b) - 16, "the signature is not at the end"
    Path(dst).write_bytes(b[:off])


def flags(load, aslr, src, dst):
    p = Pe(src); b = bytearray(p.b); struct.pack_into("<H", b, p.at(p.dirs[10][0]) + 78, int(load, 0))
    if aslr == "noaslr": struct.pack_into("<H", b, p.opt + 70, p.chars & ~0x60)
    Path(dst).write_bytes(b)


if __name__ == "__main__":
    if sys.argv[1] == "--unsign": unsign(*sys.argv[2:4]); raise SystemExit
    if sys.argv[1] == "--flags": flags(*sys.argv[2:6]); raise SystemExit
    for a in sys.argv[1:]:
        p = Pe(a); n, pages = p.relocs()
        print(f"## {a}\n{len(p.b):,} bytes; " + ", ".join(f"{name} {vsize / 1024:.0f}K" for name, _, vsize, _, _ in p.sections))
        print("imports: " + "; ".join(f"{d} ({len(f)}{': ' + ' '.join(f) if len(f) < 4 else ''})" for d, f in p.imports().items()))
        print(f"delayed: {p.delayed()}; relocations {n} on {pages} pages; tls {p.tls()}; DependentLoadFlags {p.loadflag()}; ASLR {bool(p.chars & 0x40)}; signature {p.dirs[4][1]} bytes")
