//! Kills a server together with everything it started.

use tokio::process::{Child, Command};

pub(crate) fn isolate(command: &mut Command) {
    #[cfg(unix)]
    command.process_group(0);
    #[cfg(not(unix))]
    let _ = command;
}

/// Force-kills the whole tree when dropped, including when a task holding it is aborted.
pub(crate) struct ProcessTree {
    #[cfg(unix)]
    pgid: Option<i32>,
    #[cfg(windows)]
    job: Option<Job>,
}

impl ProcessTree {
    pub fn attach(child: &Child) -> Self {
        #[cfg(not(any(unix, windows)))]
        let _ = child;
        Self {
            #[cfg(unix)]
            pgid: child.id().and_then(|pid| i32::try_from(pid).ok()),
            #[cfg(windows)]
            job: Job::attach(child),
        }
    }

    /// Asks the tree to exit. Windows has no such signal for a job.
    pub fn terminate(&self) {
        #[cfg(unix)]
        self.signal(15);
    }

    pub fn kill(&self) {
        #[cfg(unix)]
        self.signal(9);
        #[cfg(windows)]
        if let Some(job) = &self.job {
            job.terminate();
        }
    }

    #[cfg(unix)]
    fn signal(&self, signal: i32) {
        unsafe extern "C" {
            fn kill(pid: i32, sig: i32) -> i32;
        }
        if let Some(pgid) = self.pgid.filter(|pgid| *pgid > 1) {
            // SAFETY: kill takes plain integers and does not dereference pointers.
            unsafe {
                kill(-pgid, signal);
            }
        }
    }
}

impl Drop for ProcessTree {
    fn drop(&mut self) {
        self.kill();
    }
}

#[cfg(windows)]
struct Job(windows_sys::Win32::Foundation::HANDLE);

// SAFETY: a job handle may be used from any thread.
#[cfg(windows)]
unsafe impl Send for Job {}
// SAFETY: the calls made on it are thread-safe.
#[cfg(windows)]
unsafe impl Sync for Job {}

#[cfg(windows)]
impl Job {
    fn attach(child: &Child) -> Option<Self> {
        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        };
        let handle = child.raw_handle()?;
        // SAFETY: all pointers reference local values that outlive each call.
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return None;
            }
            let job = Self(job);
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let configured = SetInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const std::ffi::c_void,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            (configured != 0 && AssignProcessToJobObject(job.0, handle) != 0).then_some(job)
        }
    }

    fn terminate(&self) {
        // SAFETY: the handle is valid until drop.
        unsafe {
            windows_sys::Win32::System::JobObjects::TerminateJobObject(self.0, 1);
        }
    }
}

#[cfg(windows)]
impl Drop for Job {
    fn drop(&mut self) {
        // SAFETY: the job handle is owned by this struct and closed once.
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.0);
        }
    }
}
