"""Second look at the change journal without admin rights: parent ids on create and rename, the cost of reading the whole journal once at
start, whether a file still held open from before is found that way, and the raw cost of listing folders with ids, sizes and times.
Writes only its own files under ./p2; removes nothing."""
import ctypes as C, ctypes.wintypes as W, os, struct, time, sys, statistics as st
k = C.WinDLL("kernel32", use_last_error=True)
k.CreateFileW.restype = W.HANDLE; k.CreateFileW.argtypes = [W.LPCWSTR, W.DWORD, W.DWORD, C.c_void_p, W.DWORD, W.DWORD, W.HANDLE]
k.DeviceIoControl.argtypes = [W.HANDLE, W.DWORD, C.c_void_p, W.DWORD, C.c_void_p, W.DWORD, C.POINTER(W.DWORD), C.c_void_p]
k.GetFileInformationByHandleEx.argtypes = [W.HANDLE, C.c_int, C.c_void_p, W.DWORD]
k.CloseHandle.argtypes = [W.HANDLE]
drive = os.path.splitdrive(os.path.abspath("."))[0]
h = k.CreateFileW(f"{drive}\\", 0x20, 7, None, 3, 0x02000000, None)
out = C.create_string_buffer(1 << 20); n = W.DWORD()
def ioctl(code, data=b"", size=1 << 20):
    if not k.DeviceIoControl(h, code, data, len(data), out, size, C.byref(n), None): raise OSError(C.get_last_error())
    return out.raw[:n.value]
q = ioctl(0x900F4); jid, first, nxt, low, mx, maxsize, delta = struct.unpack_from("<QqqqqQQ", q)
print(f"journal: {(nxt - first) / 1e6:.1f} MB held, limit {maxsize / 1e6:.0f} MB")
CLOSE = 0x80000000
def records(usn):
    while True:
        r = ioctl(0x903AB, struct.pack("<qIIQQQHH", usn, 0xFFFFFFFF, 0, 0, 0, jid, 2, 3))
        nx = struct.unpack_from("<q", r)[0]; at = 8
        while at < len(r):
            size, major = struct.unpack_from("<IH", r, at); w = 8 if major == 2 else 16
            fid = int.from_bytes(r[at + 8:at + 8 + w], "little"); par = int.from_bytes(r[at + 8 + w:at + 8 + 2 * w], "little")
            b = at + 8 + 2 * w; why = struct.unpack_from("<I", r, b + 16)[0]; nlen, noff = struct.unpack_from("<HH", r, b + 32)
            yield fid, par, why, r[at + noff:at + noff + nlen].decode("utf-16-le", "replace"); at += size
        if nx == usn or len(r) <= 8: return
        usn = nx
def now(): return struct.unpack_from("<Qqq", ioctl(0x900F4))[2]
os.makedirs("p2/sub", exist_ok=True)
here, sub = os.stat("p2").st_ino, os.stat("p2/sub").st_ino
tag = str(time.time_ns())
u = now(); open(f"p2/n{tag}", "w").close(); os.rename(f"p2/n{tag}", f"p2/sub/m{tag}")
for fid, par, why, name in records(u):
    if par in (here, sub): print("record:", hex(why), "parent", "p2" if par == here else "p2/sub", "name", repr(name)[:20])
f = open("p2/held.log", "ab", buffering=0); f.write(b"1")
t = time.perf_counter(); still = {}; count = 0
for fid, par, why, _ in records(first):
    count += 1
    if why & CLOSE: still.pop(fid, None)
    else: still[fid] = why
print(f"whole journal: {count} records in {(time.perf_counter() - t) * 1000:.0f} ms (parsed in Python), {len(still)} files not closed since their last change; held.log among them: {os.stat('p2/held.log').st_ino in still}")
usn, reads, t = first, 0, time.perf_counter()
while True:
    r = ioctl(0x903AB, struct.pack("<qIIQQQHH", usn, 0xFFFFFFFF, 0, 0, 0, jid, 2, 3)); nx = struct.unpack_from("<q", r)[0]; reads += 1
    if nx == usn or len(r) <= 8: break
    usn = nx
print(f"whole journal, raw reads only: {(time.perf_counter() - t) * 1000:.1f} ms in {reads} calls")
f.write(b"2"); s1 = os.stat("p2/held.log").st_size; s2 = [e.stat().st_size for e in os.scandir("p2") if e.name == "held.log"][0]
print("held open, size by asking the file:", s1, "and by listing the folder:", s2); f.close()
root = sys.argv[1]; dirs = [d for d, _, _ in os.walk(root)]; buf = C.create_string_buffer(65536)
def listing():
    for d in dirs:
        x = k.CreateFileW(d, 1, 7, None, 3, 0x02000000, None); cls = 11
        while k.GetFileInformationByHandleEx(x, cls, buf, 65536): cls = 10
        k.CloseHandle(x)
t = []
for _ in range(7): a = time.perf_counter(); listing(); t.append((time.perf_counter() - a) * 1000)
print(f"listing {len(dirs)} folders, {sum(len(f) for _, _, f in os.walk(root))} files, ids+sizes+times: {st.median(t):.1f} ms on one thread")
