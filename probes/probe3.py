"""Does FSCTL_WRITE_USN_CLOSE_RECORD on a second handle make the next write through somebody else's open handle show in the journal again?
Which access does it need? Only touches its own file p3.log."""
import ctypes as C, ctypes.wintypes as W, os, struct, time, statistics as st
k = C.WinDLL("kernel32", use_last_error=True)
k.CreateFileW.restype = W.HANDLE; k.CreateFileW.argtypes = [W.LPCWSTR, W.DWORD, W.DWORD, C.c_void_p, W.DWORD, W.DWORD, W.HANDLE]
k.DeviceIoControl.argtypes = [W.HANDLE, W.DWORD, C.c_void_p, W.DWORD, C.c_void_p, W.DWORD, C.POINTER(W.DWORD), C.c_void_p]
k.CloseHandle.argtypes = [W.HANDLE]
drive = os.path.splitdrive(os.path.abspath("."))[0]
vol = k.CreateFileW(f"{drive}\\", 0x20, 7, None, 3, 0x02000000, None)
out = C.create_string_buffer(65536); n = W.DWORD()
def ioctl(h, code, data=b""):
    if not k.DeviceIoControl(h, code, data, len(data), out, 65536, C.byref(n), None): raise OSError(f"error {C.get_last_error()}")
    return out.raw[:n.value]
def state(): return struct.unpack_from("<Qqq", ioctl(vol, 0x900F4))
jid = state()[0]
def seen(usn, fid):
    r = ioctl(vol, 0x903AB, struct.pack("<qIIQQQHH", usn, 0xFFFFFFFF, 0, 0, 0, jid, 2, 3)); at, got = 8, []
    while at < len(r):
        size, major = struct.unpack_from("<IH", r, at); w = 8 if major == 2 else 16
        if int.from_bytes(r[at + 8:at + 8 + w], "little") == fid: got.append(hex(struct.unpack_from("<I", r, at + 8 + 2 * w + 16)[0]))
        at += size
    return got
f = open("p3.log", "ab", buffering=0); fid = os.fstat(f.fileno()).st_ino
def append(what):
    u = state()[2]; f.write(b"x"); print(f"{what:58} records: {seen(u, fid)}")
append("first append"); append("second append")
for name, access in (("read attributes", 0x80), ("read data", 0x1), ("write attributes", 0x100), ("write data", 0x2)):
    h = k.CreateFileW("p3.log", access, 7, None, 3, 0, None)
    try: ioctl(h, 0x900EF); print("close record with", name, "ok")
    except OSError as e: print("close record with", name, e)
    append(f"append after it ({name}), our handle still open"); k.CloseHandle(h); append("append after our handle is closed")
t = []
for _ in range(300):
    a = time.perf_counter_ns(); h = k.CreateFileW("p3.log", 0x80, 7, None, 3, 0, None)
    try: ioctl(h, 0x900EF)
    except OSError: pass
    k.CloseHandle(h); t.append((time.perf_counter_ns() - a) / 1000)
print(f"open + close record + close: {st.median(t):.0f} us")
st0 = os.stat("p3.log").st_mtime_ns; h = k.CreateFileW("p3.log", 0x80, 7, None, 3, 0, None)
try: ioctl(h, 0x900EF)
except OSError: pass
k.CloseHandle(h); print("file time unchanged by it:", os.stat("p3.log").st_mtime_ns == st0); f.close()
