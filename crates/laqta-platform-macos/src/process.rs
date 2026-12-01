//! The processes of this machine, and its name.

/// Whether a process runs under `pid`. Where that can't be told it is taken to run.
pub fn alive(pid: u32) -> bool {
    let Ok(pid) = i32::try_from(pid) else { return true };
    // SAFETY: signal 0 only checks that the process exists.
    let found = unsafe { libc::kill(pid, 0) } == 0;
    found || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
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
