"""Can a program without admin rights read the NTFS change journal, fast, and does it show writes through an open handle, a hard link and
a mapped view? Reads the journal only; the only files it writes are its own, in the folder it is started in."""
import ctypes as C, ctypes.wintypes as W, os, struct, time, mmap, statistics as st
k = C.WinDLL("kernel32", use_last_error=True)
k.CreateFileW.restype = W.HANDLE; k.CreateFileW.argtypes = [W.LPCWSTR, W.DWORD, W.DWORD, C.c_void_p, W.DWORD, W.DWORD, W.HANDLE]
k.DeviceIoControl.argtypes = [W.HANDLE, W.DWORD, C.c_void_p, W.DWORD, C.c_void_p, W.DWORD, C.POINTER(W.DWORD), C.c_void_p]
QUERY, READ, READ_FREE, FILE_USN = 0x900F4, 0x900BB, 0x903AB, 0x900EB
REASON = {1: "OVERWRITE", 2: "EXTEND", 4: "TRUNCATE", 0x100: "CREATE", 0x200: "DELETE", 0x1000: "REN_OLD", 0x2000: "REN_NEW", 0x8000: "BASIC_INFO", 0x10000: "LINK", 0x80000000: "CLOSE"}
print("admin:", bool(C.windll.shell32.IsUserAnAdmin()))
drive = os.path.splitdrive(os.path.abspath("."))[0]
out = C.create_string_buffer(65536); n = W.DWORD()
def ioctl(h, code, data=b""):
    ok = k.DeviceIoControl(h, code, data, len(data), out, len(out), C.byref(n), None)
    return (out.raw[:n.value], 0) if ok else (None, C.get_last_error())
vol = None
for name, path, access, flags in (("root folder, FILE_TRAVERSE", f"{drive}\\", 0x20, 0x02000000), ("volume, no access", f"\\\\.\\{drive}", 0, 0), ("volume, FILE_TRAVERSE", f"\\\\.\\{drive}", 0x20, 0), ("volume, read", f"\\\\.\\{drive}", 0x80000000, 0)):
    h = k.CreateFileW(path, access, 7, None, 3, flags, None)
    if h in (None, W.HANDLE(-1).value): print(f"{name}: open error {C.get_last_error()}"); continue
    q, e = ioctl(h, QUERY)
    print(f"{name}: query", "ok" if q else f"error {e}", end="; ")
    if not q: print(); continue
    jid, first, nxt = struct.unpack_from("<Qqq", q)
    for what, code in (("read", READ), ("unprivileged read", READ_FREE)):
        r, e = ioctl(h, code, struct.pack("<qIIQQQHH", nxt, 0xFFFFFFFF, 0, 0, 0, jid, 2, 3)); print(what, "ok" if r else f"error {e}", end="; ")
        if r and not vol: vol = (h, code)
    print()
if not vol: raise SystemExit("no way in without admin rights")
h, code = vol; print("using", hex(code))
def now(): return struct.unpack_from("<Qqq", ioctl(h, QUERY)[0])[2]
def since(usn, limit=200):
    """{file id: [reasons]} and the next usn"""
    got = {}
    for _ in range(limit):
        r, e = ioctl(h, code, struct.pack("<qIIQQQHH", usn, 0xFFFFFFFF, 0, 0, 0, jid, 2, 3))
        if not r: raise OSError(e)
        nxt = struct.unpack_from("<q", r)[0]; at = 8
        while at < len(r):
            size, major = struct.unpack_from("<IH", r, at); idl = 8 if major == 2 else 16
            fid = int.from_bytes(r[at + 8:at + 8 + idl], "little"); why = struct.unpack_from("<I", r, at + 8 + 2 * idl + 16)[0]
            got.setdefault(fid, []).append("+".join(v for b, v in REASON.items() if why & b) or hex(why)); at += size
        if nxt == usn or len(r) <= 8: break
        usn = nxt
    return got, usn
def case(name, act, *files):
    u = now(); act(); t = time.perf_counter(); got, _ = since(u); ms = (time.perf_counter() - t) * 1000
    print(f"{name:46}", {f: got.get(os.stat(f).st_ino) for f in files}, f"{ms:.2f} ms, {sum(map(len, got.values()))} records on the drive")
open("a.txt", "w").write("one"); open("log.txt", "w").write("x")
if not os.path.exists("link.txt"): os.link("a.txt", "link.txt")
case("nothing", lambda: None, "a.txt")
case("write and close", lambda: open("a.txt", "a").write("two"), "a.txt")
case("write through a hard link", lambda: open("link.txt", "a").write("two"), "a.txt")
f = open("log.txt", "ab", buffering=0)
case("held open, first append", lambda: f.write(b"1"), "log.txt")
case("held open, second append", lambda: f.write(b"2"), "log.txt")
case("closed", f.close, "log.txt")
g = open("a.txt", "r+b"); m = mmap.mmap(g.fileno(), 0)
def poke(): m[0:1] = b"Z"
case("mapped, first write, not flushed", poke, "a.txt")
case("mapped, flushed", m.flush, "a.txt")
case("mapped, closed", lambda: (m.close(), g.close()), "a.txt")
t = []
for _ in range(400):
    u = now(); a = time.perf_counter_ns(); since(u, 1); t.append((time.perf_counter_ns() - a) / 1000)
print(f"asking 'did anything change?': median {st.median(t):.0f} us, p99 {sorted(t)[395]:.0f} us (from Python)")
