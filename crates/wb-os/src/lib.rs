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
    let mut stack = [libc::pollfd { fd: -1, events: libc::POLLIN, revents: 0 }; 8];
    let mut heap = Vec::new();
    let raw: &mut [libc::pollfd] = if fds.len() <= stack.len() {
        for (dst, src) in stack.iter_mut().zip(fds.iter()) {
            dst.fd = src.fd;
            dst.events = libc::POLLIN;
            dst.revents = 0;
        }
        &mut stack[..fds.len()]
    } else {
        heap.extend(fds.iter().map(|f| libc::pollfd {
            fd: f.fd,
            events: libc::POLLIN,
            revents: 0,
        }));
        &mut heap
    };
    // SAFETY: `raw` is a valid slice of `raw.len()` pollfds for the call.
    let n = unsafe { libc::poll(raw.as_mut_ptr(), raw.len() as libc::nfds_t, timeout_ms) };
    if n < 0 {
        let e = io::Error::last_os_error();
        return if e.kind() == io::ErrorKind::Interrupted {
            Ok(0)
        } else {
            Err(e)
        };
    }
    for (f, r) in fds.iter_mut().zip(raw.iter()) {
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

// ──────────────────────────── sockets ───────────────────────────

/// Ask for a `SO_SNDBUF` of `bytes` (the kernel caps it at `net.core.wmem_max`
/// and doubles it for bookkeeping); returns what the socket actually got.
/// The 160 KB default overflowed on 1080p keyframe bursts to several viewers:
/// the kernel counted tens of thousands of SndbufErrors (silently lost packets).
pub fn set_send_buffer(fd: RawFd, bytes: usize) -> io::Result<usize> {
    set_sock_buffer(fd, libc::SO_SNDBUF, bytes)
}

/// Ask for a `SO_RCVBUF` of `bytes`; returns what the socket actually got.
pub fn set_recv_buffer(fd: RawFd, bytes: usize) -> io::Result<usize> {
    set_sock_buffer(fd, libc::SO_RCVBUF, bytes)
}

fn set_sock_buffer(fd: RawFd, opt: libc::c_int, bytes: usize) -> io::Result<usize> {
    let want: libc::c_int = bytes.min(libc::c_int::MAX as usize) as libc::c_int;
    // SAFETY: `fd` is a socket the caller owns; we pass a valid c_int and its size.
    let r = unsafe {
        libc::setsockopt(fd, libc::SOL_SOCKET, opt, &want as *const libc::c_int as *const libc::c_void, std::mem::size_of::<libc::c_int>() as libc::socklen_t)
    };
    if r != 0 {
        return Err(io::Error::last_os_error());
    }
    let mut got: libc::c_int = 0;
    let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
    // SAFETY: valid out-pointers for a c_int and its length.
    let r = unsafe { libc::getsockopt(fd, libc::SOL_SOCKET, opt, &mut got as *mut libc::c_int as *mut libc::c_void, &mut len) };
    if r != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(got.max(0) as usize)
}

// ──────────────────────────── threads ───────────────────────────

/// Set the calling thread's Linux per-thread nice value (-20..=19).
pub fn set_thread_nice(nice: i32) {
    // SAFETY: plain syscalls on the calling thread's own id; no pointers.
    unsafe {
        let tid = libc::syscall(libc::SYS_gettid) as libc::id_t;
        libc::setpriority(libc::PRIO_PROCESS, tid, nice.clamp(-20, 19));
    }
}

/// Raise the calling thread's CPU priority (nice -5) so the real-time media
/// loop wins the single core over recording, signaling, IVS and background jobs.
pub fn raise_thread_priority() {
    set_thread_nice(-5);
}

/// Lower the calling thread's CPU priority (Linux per-thread nice, +10), for
/// background work that must not compete with the media loop on a single core.
pub fn lower_thread_priority() {
    set_thread_nice(10);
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

// ──────────────────── allocation-failure probe ──────────────────

/// Global allocator that refuses absurd requests (≥ [`HUGE_ALLOC`]) and, before
/// refusing, logs the raw call stack and the executable's load address to
/// stderr. Rust then aborts as it would have anyway ("memory allocation of N
/// bytes failed"), but the addresses can be resolved on the host with
/// `addr2line -e <unstripped build> <addr - base>`. Install from an app:
/// `#[global_allocator] static A: wb_os::ProbeAlloc = wb_os::ProbeAlloc;`
#[derive(Debug)]
pub struct ProbeAlloc;

/// No single allocation on a 64 MB camera is legitimately this large.
pub const HUGE_ALLOC: usize = 256 << 20;

static PROBE_REPORTED: AtomicBool = AtomicBool::new(false);

// SAFETY: forwards to the system allocator unchanged, except that oversized
// requests return null, which GlobalAlloc permits for any failure.
unsafe impl std::alloc::GlobalAlloc for ProbeAlloc {
    unsafe fn alloc(&self, l: std::alloc::Layout) -> *mut u8 {
        if l.size() >= HUGE_ALLOC {
            probe_report(l.size());
            return std::ptr::null_mut();
        }
        // SAFETY: same contract as ours.
        unsafe { std::alloc::System.alloc(l) }
    }
    unsafe fn alloc_zeroed(&self, l: std::alloc::Layout) -> *mut u8 {
        if l.size() >= HUGE_ALLOC {
            probe_report(l.size());
            return std::ptr::null_mut();
        }
        // SAFETY: same contract as ours.
        unsafe { std::alloc::System.alloc_zeroed(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: std::alloc::Layout) {
        // SAFETY: `p` came from System via alloc/alloc_zeroed/realloc above.
        unsafe { std::alloc::System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: std::alloc::Layout, new_size: usize) -> *mut u8 {
        if new_size >= HUGE_ALLOC {
            probe_report(new_size);
            return std::ptr::null_mut();
        }
        // SAFETY: same contract as ours; `p` came from System.
        unsafe { std::alloc::System.realloc(p, l, new_size) }
    }
}

type UnwindCtx = std::ffi::c_void;
extern "C" {
    fn _Unwind_Backtrace(trace: extern "C" fn(*mut UnwindCtx, *mut std::ffi::c_void) -> i32, arg: *mut std::ffi::c_void) -> i32;
    fn _Unwind_GetIP(ctx: *mut UnwindCtx) -> usize;
}

struct Frames {
    ips: [usize; 40],
    n: usize,
}

extern "C" fn probe_frame(ctx: *mut UnwindCtx, arg: *mut std::ffi::c_void) -> i32 {
    // SAFETY: `arg` is the `Frames` passed by probe_report, alive for the walk;
    // `ctx` is the unwinder's context for this frame.
    let f = unsafe { &mut *(arg as *mut Frames) };
    if f.n < f.ips.len() {
        // SAFETY: `ctx` is the live unwind context the unwinder passed to this callback.
        f.ips[f.n] = unsafe { _Unwind_GetIP(ctx) };
        f.n += 1;
        0 // _URC_NO_REASON: keep going
    } else {
        5 // _URC_END_OF_STACK
    }
}

/// Log once per process (the report itself allocates, but only small amounts).
fn probe_report(size: usize) {
    if PROBE_REPORTED.swap(true, Ordering::SeqCst) {
        return;
    }
    let mut frames = Frames { ips: [0; 40], n: 0 };
    // SAFETY: the callback only writes into `frames`, which outlives the call.
    unsafe { _Unwind_Backtrace(probe_frame, &mut frames as *mut Frames as *mut std::ffi::c_void) };
    // Load base of our own executable: the first mapping of it in /proc/self/maps.
    let exe = std::fs::read_link("/proc/self/exe").ok();
    let base = std::fs::read_to_string("/proc/self/maps").ok().and_then(|maps| {
        let exe = exe.as_ref()?.to_str()?.to_owned();
        maps.lines()
            .find(|l| l.ends_with(&exe))
            .and_then(|l| usize::from_str_radix(l.split('-').next()?, 16).ok())
    });
    let base = base.unwrap_or(0);
    let rel: Vec<String> = frames.ips[..frames.n]
        .iter()
        .map(|&ip| format!("{:#x}", ip.wrapping_sub(base)))
        .collect();
    eprintln!("[E] wb_os::alloc: refusing a {size}-byte allocation; exe base {base:#x}; stack (exe-relative): {}", rel.join(" "));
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
