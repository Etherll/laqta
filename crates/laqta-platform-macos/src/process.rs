//! The processes of this machine, and its name.

use std::ffi::OsString;

/// Whether a process runs under `pid`. Where that can't be told it is taken to run.
pub fn alive(pid: u32) -> bool {
    let Ok(pid) = i32::try_from(pid) else { return true };
    // SAFETY: signal 0 only checks that the process exists.
    let found = unsafe { libc::kill(pid, 0) } == 0;
    found || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

/// Every process this user may read, with its command line. One whose arguments can't be read is left out.
pub fn running() -> Vec<(u32, Vec<OsString>)> {
    let size = argument_room();
    pids().into_iter().filter_map(|pid| Some((pid, arguments(pid, size)?))).collect()
}

/// Sends `pid` the interrupt Ctrl+C sends, which lets it finish its work.
pub fn interrupt(pid: u32) {
    if let Ok(pid) = i32::try_from(pid) {
        // SAFETY: `kill` takes plain numbers.
        unsafe { libc::kill(pid, libc::SIGINT) };
    }
}

/// The ids of the processes now running.
fn pids() -> Vec<u32> {
    // SAFETY: a null buffer asks only for the count.
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    let Ok(count) = usize::try_from(count) else { return Vec::new() };
    // Room for the ones started since.
    let mut buf: Vec<libc::c_int> = vec![0; count + 64];
    let bytes = libc::c_int::try_from(buf.len() * size_of::<libc::c_int>()).unwrap_or(libc::c_int::MAX);
    // SAFETY: `buf` holds `bytes` bytes, and the call writes at most that many.
    let found = unsafe { libc::proc_listallpids(buf.as_mut_ptr().cast(), bytes) };
    let Ok(found) = usize::try_from(found) else { return Vec::new() };
    buf.truncate(found);
    buf.into_iter().filter_map(|pid| u32::try_from(pid).ok()).filter(|pid| *pid != 0).collect()
}

/// The most bytes a command line and its environment take, from the kernel.
fn argument_room() -> usize {
    let mut mib = [libc::CTL_KERN, libc::KERN_ARGMAX];
    let mut max: libc::c_int = 0;
    let mut size = size_of::<libc::c_int>();
    // SAFETY: `max` and `size` are valid for writes, and `size` is the size of `max`.
    let rc = unsafe { libc::sysctl(mib.as_mut_ptr(), 2, (&raw mut max).cast(), &mut size, std::ptr::null_mut(), 0) };
    // 1 MiB is the usual value when it can't be read.
    if rc == 0 { usize::try_from(max).unwrap_or(1 << 20) } else { 1 << 20 }
}

/// The command line of `pid`, read into a buffer of `size` bytes. None for a process of another user.
fn arguments(pid: u32, size: usize) -> Option<Vec<OsString>> {
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, libc::c_int::try_from(pid).ok()?];
    let mut buf = vec![0u8; size];
    let mut len = buf.len();
    // SAFETY: `buf` is valid for `len` bytes, and the call writes at most that many and says how many in `len`.
    let rc = unsafe { libc::sysctl(mib.as_mut_ptr(), 3, buf.as_mut_ptr().cast(), &mut len, std::ptr::null_mut(), 0) };
    if rc != 0 {
        return None;
    }
    buf.truncate(len);
    crate::procargs::arguments(&buf)
}

/// The `Processes` port, through `libproc`, `sysctl` and signals.
#[derive(Debug, Default)]
pub struct MacProcesses;

impl laqta_ports::Processes for MacProcesses {
    fn alive(&self, pid: u32) -> bool {
        alive(pid)
    }
    fn running(&self) -> Result<Vec<(u32, Vec<OsString>)>, laqta_ports::PortError> {
        Ok(running())
    }
    fn interrupt(&self, pid: u32) -> Result<(), laqta_ports::PortError> {
        interrupt(pid);
        Ok(())
    }
}

/// The computer's name from the kernel.
pub fn computer_name() -> Option<String> {
    let mut buf = [0u8; 256];
    // SAFETY: `buf` is `buf.len()` bytes long, and a successful call leaves a NUL-terminated name in it.
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) };
    if rc != 0 {
        return None;
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    Some(String::from_utf8_lossy(&buf[..end]).into_owned()).filter(|name| !name.is_empty())
}
