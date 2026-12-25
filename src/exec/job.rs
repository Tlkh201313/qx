//! A job object that holds a child's process tree.

use std::ffi::c_void;
use std::os::windows::io::AsRawHandle;

type Handle = *mut c_void;

#[link(name = "kernel32")]
extern "system" {
    fn CreateJobObjectW(attrs: *mut c_void, name: *const u16) -> Handle;
    fn AssignProcessToJobObject(job: Handle, process: Handle) -> i32;
    fn TerminateJobObject(job: Handle, code: u32) -> i32;
    fn SetInformationJobObject(job: Handle, class: i32, info: *const c_void, len: u32) -> i32;
    fn CloseHandle(h: Handle) -> i32;
}

const EXTENDED_LIMIT_INFORMATION: i32 = 9;
const KILL_ON_JOB_CLOSE: u32 = 0x2000;

/// JOBOBJECT_EXTENDED_LIMIT_INFORMATION; only `limit_flags` is ever set.
#[repr(C)]
#[derive(Default)]
struct ExtendedLimits {
    per_process_time: i64,
    per_job_time: i64,
    limit_flags: u32,
    min_working_set: usize,
    max_working_set: usize,
    active_process_limit: u32,
    affinity: usize,
    priority_class: u32,
    scheduling_class: u32,
    io: [u64; 6],
    process_memory: usize,
    job_memory: usize,
    peak_process_memory: usize,
    peak_job_memory: usize,
}

/// Best-effort process-tree container. If qx itself dies mid-command (client closed, killed),
/// closing the job kills the tree; `release` lifts that once the command ended on its own, so a
/// background process the command left running on purpose is not disturbed.
pub struct Job(Handle);

// A job handle is a kernel handle, valid on any thread; a parked PowerShell's job moves to the caller's.
unsafe impl Send for Job {}

impl Job {
    pub fn assign(child: &std::process::Child) -> Option<Job> {
        unsafe {
            let job = CreateJobObjectW(std::ptr::null_mut(), std::ptr::null());
            if job.is_null() {
                return None;
            }
            if AssignProcessToJobObject(job, child.as_raw_handle() as Handle) == 0 {
                CloseHandle(job);
                return None;
            }
            let job = Job(job);
            job.set_flags(KILL_ON_JOB_CLOSE);
            Some(job)
        }
    }

    fn set_flags(&self, flags: u32) {
        let info = ExtendedLimits { limit_flags: flags, ..Default::default() };
        unsafe {
            SetInformationJobObject(
                self.0,
                EXTENDED_LIMIT_INFORMATION,
                &info as *const _ as *const c_void,
                std::mem::size_of::<ExtendedLimits>() as u32,
            );
        }
    }

    pub fn release(&self) {
        self.set_flags(0);
    }

    pub fn terminate(&self, code: u32) {
        unsafe {
            TerminateJobObject(self.0, code);
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}
