//! Safe wrappers over the few syscalls the camera apps need, so app crates
//! can stay `#![forbid(unsafe_code)]`.
use std::fs::File;
use std::io::{self, Read};
use std::os::fd::RawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::time::Duration;

// ───────────────────────────── poll ─────────────────────────────

/// One fd to wait on for readability. `fd < 0` is ignored (as in poll(2)).
#[derive(Debug, Clone, Copy)]
pub struct PollFd {
    pub fd: RawFd,
    pub readable: bool,
}

impl PollFd {
    pub fn new(fd: RawFd) -> Self {
        Self {
            fd,
            readable: false,
        }
    }
    pub fn none() -> Self {
        Self {
            fd: -1,
            readable: false,
        }
    }
}

/// Wait until any fd is readable or `timeout_ms` passes. EINTR → Ok(0).
pub fn poll_readable(fds: &mut [PollFd], timeout_ms: i32) -> io::Result<usize> {
    let mut raw: Vec<libc::pollfd> = fds
        .iter()
        .map(|f| libc::pollfd {
            fd: f.fd,
            events: libc::POLLIN,
            revents: 0,
        })
        .collect();
    // SAFETY: `raw` is a valid array of `raw.len()` pollfds for the call.
    let n = unsafe { libc::poll(raw.as_mut_ptr(), raw.len() as libc::nfds_t, timeout_ms) };
    if n < 0 {
        let e = io::Error::last_os_error();
        return if e.kind() == io::ErrorKind::Interrupted {
            Ok(0)
        } else {
            Err(e)
        };
    }
    for (f, r) in fds.iter_mut().zip(&raw) {
        f.readable = r.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0;
    }
    Ok(n as usize)
}

// ──────────────────────────── signals ───────────────────────────

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_stop(_: libc::c_int) {
    STOP.store(true, Ordering::SeqCst);
}

/// Route SIGINT/SIGTERM to a flag so the app shuts down through its RAII
/// teardown instead of dying mid-pipeline. Returns the flag.
pub fn stop_flag() -> &'static AtomicBool {
    // SAFETY: the handler only stores to an atomic (async-signal-safe).
    unsafe {
        libc::signal(
            libc::SIGINT,
            on_stop as extern "C" fn(libc::c_int) as libc::sighandler_t,
        );
        libc::signal(
            libc::SIGTERM,
            on_stop as extern "C" fn(libc::c_int) as libc::sighandler_t,
        );
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
    &STOP
}

// ──────────────────────────── CPU time ──────────────────────────

/// CPU time consumed by this process (all threads).
pub fn process_cpu_time() -> Duration {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: valid out-pointer.
    unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut ts) };
    Duration::new(ts.tv_sec as u64, ts.tv_nsec as u32)
}

// ──────────────────────────── filesystems ───────────────────────

/// Size and free space of the filesystem holding a path, in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FsSpace {
    pub total: u64,
    /// Available to unprivileged writers (`f_bavail`).
    pub avail: u64,
}

/// `statvfs(2)` on `path`.
pub fn fs_space(path: &std::path::Path) -> io::Result<FsSpace> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path has a NUL byte"))?;
    // SAFETY: an all-zero statvfs is a valid value of a plain C struct.
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c` is a valid NUL-terminated string and `st` a valid out-pointer.
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let frsize = if st.f_frsize != 0 { st.f_frsize } else { st.f_bsize } as u64;
    Ok(FsSpace { total: st.f_blocks as u64 * frsize, avail: st.f_bavail as u64 * frsize })
}

// ─────────────────────── getrandom backend ──────────────────────

static URANDOM: OnceLock<io::Result<File>> = OnceLock::new();

/// Call once from `main` so the linker keeps the getrandom backend symbol.
pub fn link_entropy() {}

fn fill(buf: &mut [u8]) -> io::Result<()> {
    match URANDOM.get_or_init(|| File::open("/dev/urandom")) {
        Ok(f) => (&*f).read_exact(buf),
        Err(e) => Err(io::Error::new(e.kind(), "open /dev/urandom")),
    }
}

/// getrandom 0.3/0.4 custom backend (`--cfg getrandom_backend="custom"`).
/// Linux 3.10 predates getrandom(2); /dev/urandom never blocks.
///
/// # Safety
/// Called by getrandom with a valid, writable `dest` of `len` bytes.
#[no_mangle]
pub unsafe extern "Rust" fn __getrandom_v03_custom(
    dest: *mut u8,
    len: usize,
) -> Result<(), getrandom::Error> {
    // SAFETY: getrandom guarantees dest..dest+len is valid and writable.
    let buf = unsafe { std::slice::from_raw_parts_mut(dest, len) };
    fill(buf).map_err(|_| getrandom::Error::UNSUPPORTED)
}

// ───────────────────────── single instance ──────────────────────

/// An exclusive `flock` held for the life of the process.
///
/// Ordering trick: the kernel closes a dying process's files in fd order and
/// a vendor driver may still be releasing the ISP when an earlier fd closes.
/// [`InstanceLock::outlive_hardware`] moves the lock to a high fd so it is
/// released only after the hardware fds (opened earlier, lower numbers).
pub struct InstanceLock {
    fd: RawFd,
}

impl InstanceLock {
    /// Take the lock, waiting up to `wait` for a previous holder to exit.
    pub fn acquire(path: &str, wait: Duration) -> io::Result<InstanceLock> {
        use std::os::fd::IntoRawFd;
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path)?;
        let fd = file.into_raw_fd();
        let deadline = std::time::Instant::now() + wait;
        loop {
            // SAFETY: fd is a valid open file we own.
            if unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) } == 0 {
                return Ok(InstanceLock { fd });
            }
            let e = io::Error::last_os_error();
            if e.raw_os_error() != Some(libc::EWOULDBLOCK) || std::time::Instant::now() >= deadline
            {
                // SAFETY: we own fd.
                unsafe { libc::close(fd) };
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    format!("{path}: another instance is running ({e})"),
                ));
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// Re-home the lock at fd ≥ 1000 (see type docs). Call after the hardware is open.
    pub fn outlive_hardware(&mut self) -> io::Result<()> {
        // SAFETY: F_DUPFD_CLOEXEC on an fd we own; the lock follows the open file description.
        let high = unsafe { libc::fcntl(self.fd, libc::F_DUPFD_CLOEXEC, 1000) };
        if high < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: closing our original fd; `high` keeps the description (and lock) alive.
        unsafe { libc::close(self.fd) };
        self.fd = high;
        Ok(())
    }
}

impl Drop for InstanceLock {
    fn drop(&mut self) {
        // SAFETY: we own fd.
        unsafe { libc::close(self.fd) };
    }
}
