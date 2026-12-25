//! qx's own standard handles, and the console's code page.

use std::ffi::c_void;

/// Make qx's own stdin/stdout/stderr non-inheritable, once at start-up: every child would otherwise
/// inherit them, and a daemon it starts (`start /b server`) would hold an MCP client's pipe open
/// after qx exits. `Stdio::inherit` still works: std hands the child its own duplicate.
pub fn seal_std_handles() {
    seal();
}

#[link(name = "kernel32")]
extern "system" {
    fn GetStdHandle(which: u32) -> *mut c_void;
    #[cfg(test)]
    fn GetHandleInformation(h: *mut c_void, flags: *mut u32) -> i32;
    fn SetHandleInformation(h: *mut c_void, mask: u32, flags: u32) -> i32;
    fn GetOEMCP() -> u32;
    fn GetConsoleOutputCP() -> u32;
    fn MultiByteToWideChar(page: u32, flags: u32, src: *const u8, src_len: i32, dst: *mut u16, dst_len: i32) -> i32;
}

const HANDLE_FLAG_INHERIT: u32 = 1;

pub fn seal() {
    for (_, which) in STD {
        if let Some(h) = handle(which) {
            // SAFETY: `h` is a live std handle; clearing a flag cannot invalidate it.
            unsafe { SetHandleInformation(h, HANDLE_FLAG_INHERIT, 0) };
        }
    }
}

/// Bytes in the console's output code page (qx's own console, else the system OEM page).
pub fn from_console_page(bytes: &[u8]) -> String {
    // SAFETY: no preconditions.
    let page = match unsafe { GetConsoleOutputCP() } {
        0 | 65001 => oem_code_page(),
        p => p,
    };
    let Ok(len) = i32::try_from(bytes.len()) else {
        return String::from_utf8_lossy(bytes).into_owned();
    };
    // SAFETY: a size query (null destination); `bytes` is valid for `len` bytes.
    let need = unsafe { MultiByteToWideChar(page, 0, bytes.as_ptr(), len, std::ptr::null_mut(), 0) };
    if need <= 0 {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    let mut wide = vec![0u16; need as usize];
    // SAFETY: `wide` holds exactly `need` u16s, the size the query returned.
    let got = unsafe { MultiByteToWideChar(page, 0, bytes.as_ptr(), len, wide.as_mut_ptr(), need) };
    if got <= 0 {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    String::from_utf16_lossy(&wide[..got as usize])
}

pub const STD: [(&str, u32); 3] = [("stdin", -10i32 as u32), ("stdout", -11i32 as u32), ("stderr", -12i32 as u32)];

pub fn handle(which: u32) -> Option<*mut c_void> {
    // SAFETY: GetStdHandle has no preconditions.
    let h = unsafe { GetStdHandle(which) };
    (!h.is_null() && h as isize != -1).then_some(h)
}

/// Each valid std handle and whether a child would inherit it.
#[cfg(test)]
pub fn inheritable() -> Vec<(&'static str, bool)> {
    STD.iter()
        .filter_map(|(name, which)| {
            let h = handle(*which)?;
            let mut flags = 0u32;
            // SAFETY: `h` is a live std handle and `flags` a valid out-pointer.
            (unsafe { GetHandleInformation(h, &mut flags) } != 0).then_some((*name, flags & 1 != 0))
        })
        .collect()
}

pub fn oem_code_page() -> u32 {
    // SAFETY: no preconditions.
    unsafe { GetOEMCP() }
}
