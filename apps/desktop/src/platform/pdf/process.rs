//! Cross-platform child process supervisor with guaranteed kill+reap on Drop
//! and OS-specific resident memory queries (macOS `proc_pid_rusage`, Linux
//! `/proc/<pid>/statm`, Windows `K32GetProcessMemoryInfo` + Job Object cap).
use std::io;

#[cfg(unix)]
mod imp {
    use super::*;
    use std::process::Child;

    pub(crate) struct WorkerProcess(Child);

    impl WorkerProcess {
        pub(crate) fn from_child(child: Child) -> Self {
            Self(child)
        }

        pub(crate) fn try_wait(&mut self) -> io::Result<Option<i32>> {
            Ok(self.0.try_wait()?.map(|status| status.code().unwrap_or(-1)))
        }

        pub(crate) fn memory_bytes(&self) -> io::Result<u64> {
            query_memory(self.0.id())
        }
    }

    impl Drop for WorkerProcess {
        fn drop(&mut self) {
            if !matches!(self.0.try_wait(), Ok(Some(_))) {
                let _ = self.0.kill();
            }
            let _ = self.0.wait();
        }
    }

    #[cfg(target_os = "macos")]
    fn query_memory(pid: u32) -> io::Result<u64> {
        #[repr(C)]
        #[derive(Default)]
        struct Usage {
            uuid: [u8; 16],
            counters: [u64; 6],
            resident: u64,
            footprint: u64,
            times: [u64; 2],
        }
        unsafe extern "C" {
            fn proc_pid_rusage(pid: i32, flavor: i32, usage: *mut Usage) -> i32;
        }
        let mut usage = Usage::default();
        // SAFETY: RUSAGE_INFO_V0 writes exactly the Darwin SDK structure above.
        if unsafe { proc_pid_rusage(pid as i32, 0, &mut usage) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(usage.resident.max(usage.footprint))
    }

    #[cfg(target_os = "linux")]
    fn query_memory(pid: u32) -> io::Result<u64> {
        let statm = std::fs::read_to_string(format!("/proc/{pid}/statm"))?;
        let rss_pages: u64 = statm
            .split_ascii_whitespace()
            .nth(1)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing statm rss"))?
            .parse()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid statm rss"))?;
        unsafe extern "C" {
            fn sysconf(name: i32) -> isize;
        }
        // Linux _SC_PAGESIZE = 30.
        // SAFETY: sysconf(_SC_PAGESIZE) is a pure read-only query.
        let page_size = unsafe { sysconf(30) };
        if page_size <= 0 {
            return Err(io::Error::last_os_error());
        }
        rss_pages
            .checked_mul(page_size as u64)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "rss overflow"))
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    fn query_memory(_pid: u32) -> io::Result<u64> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use crate::platform::pdf::channel::OwnedHandle;
    use windows_sys::Win32::{
        Foundation::{ERROR_ACCESS_DENIED, GetLastError, HANDLE, WAIT_OBJECT_0},
        System::Threading::{GetExitCodeProcess, TerminateProcess, WaitForSingleObject},
    };

    const ABORTED: u32 = 1067;

    #[repr(C)]
    #[derive(Default)]
    struct ProcessMemoryCounters {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn K32GetProcessMemoryInfo(
            process: HANDLE,
            counters: *mut ProcessMemoryCounters,
            cb: u32,
        ) -> i32;
    }

    pub(crate) struct WorkerProcess {
        process: Option<OwnedHandle>,
        _job: Option<OwnedHandle>,
        ac_cleanup: Option<Box<dyn std::any::Any + Send + Sync>>,
        exit_code: Option<i32>,
    }

    impl WorkerProcess {
        pub(crate) fn from_handles(
            process: OwnedHandle,
            job: Option<OwnedHandle>,
            ac_cleanup: Option<Box<dyn std::any::Any + Send + Sync>>,
            _pid: u32,
        ) -> Self {
            Self {
                process: Some(process),
                _job: job,
                ac_cleanup,
                exit_code: None,
            }
        }

        pub(crate) fn try_wait(&mut self) -> io::Result<Option<i32>> {
            if let Some(code) = self.exit_code {
                return Ok(Some(code));
            }
            let Some(process) = self.process.as_ref() else {
                return Ok(Some(ABORTED as i32));
            };
            // SAFETY: non-blocking wait on owned process handle.
            if unsafe { WaitForSingleObject(process.raw(), 0) } == WAIT_OBJECT_0 {
                let mut code: u32 = 1;
                // SAFETY: process has exited; query its exit code.
                if unsafe { GetExitCodeProcess(process.raw(), &mut code) } == 0 {
                    return Err(io::Error::last_os_error());
                }
                self.exit_code = Some(code as i32);
                return Ok(Some(code as i32));
            }
            Ok(None)
        }

        pub(crate) fn memory_bytes(&self) -> io::Result<u64> {
            let Some(process) = self.process.as_ref() else {
                return Err(io::ErrorKind::BrokenPipe.into());
            };
            let mut counters = ProcessMemoryCounters {
                cb: std::mem::size_of::<ProcessMemoryCounters>() as u32,
                ..Default::default()
            };
            // SAFETY: counters struct matches PROCESS_MEMORY_COUNTERS ABI.
            if unsafe { K32GetProcessMemoryInfo(process.raw(), &mut counters, counters.cb) } == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(counters.working_set_size.max(counters.pagefile_usage) as u64)
        }
    }

    impl Drop for WorkerProcess {
        fn drop(&mut self) {
            if !matches!(self.try_wait(), Ok(Some(_)))
                && let Some(process) = self.process.as_ref()
            {
                // SAFETY: terminate and wait on owned process handle.
                let ok = unsafe { TerminateProcess(process.raw(), ABORTED) };
                if ok == 0 {
                    let err = unsafe { GetLastError() };
                    if err == ERROR_ACCESS_DENIED {
                        unsafe {
                            WaitForSingleObject(process.raw(), 1000);
                        }
                    }
                } else {
                    unsafe {
                        WaitForSingleObject(process.raw(), 3000);
                    }
                }
            }
            // Close process & job handles BEFORE revoking disposable NTFS ACEs,
            // freeing the SID, and deleting the AppContainer profile.
            self.process = None;
            self._job = None;
            self.ac_cleanup = None;
        }
    }
}

pub(crate) use imp::WorkerProcess;
