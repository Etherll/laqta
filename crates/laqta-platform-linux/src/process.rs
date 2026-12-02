//! The processes of this machine, and its name.

use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt as _;

/// Whether a process runs under `pid`. Where that can't be told it is taken to run.
pub fn alive(pid: u32) -> bool {
    let Ok(pid) = i32::try_from(pid) else { return true };
    // SAFETY: signal 0 only checks that the process exists.
    let found = unsafe { libc::kill(pid, 0) } == 0;
    found || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

/// The running processes whose command line can be read, each with its program and arguments.
pub fn running() -> Vec<(u32, Vec<OsString>)> {
    let pids = std::fs::read_dir("/proc").into_iter().flatten().flatten();
    pids.filter_map(|entry| {
        let pid = entry.file_name().to_str()?.parse().ok()?;
        let line = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
        let args = line.split(|byte| *byte == 0).map(|arg| OsString::from_vec(arg.to_vec()));
        Some((pid, args.collect()))
    })
    .collect()
}

/// Sends `pid` the interrupt Ctrl+C sends, which lets it finish its work.
pub fn interrupt(pid: u32) {
    if let Ok(pid) = i32::try_from(pid) {
        // SAFETY: `kill` takes plain numbers.
        unsafe { libc::kill(pid, libc::SIGINT) };
    }
}

/// The `Processes` port, through `/proc` and signals.
#[derive(Debug, Default)]
pub struct LinuxProcesses;

impl laqta_ports::Processes for LinuxProcesses {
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

/// The computer's name: the kernel's, or else the one in `/etc/hostname`.
pub fn computer_name() -> Option<String> {
    let name = |path| std::fs::read_to_string(path).ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
    name("/proc/sys/kernel/hostname").or_else(|| name("/etc/hostname"))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn a_process_is_alive_listed_and_ends_at_an_interrupt() {
        let mut child = std::process::Command::new("sleep").arg("60").spawn().unwrap();
        let pid = child.id();
        assert!(alive(pid));
        // The child may not have become `sleep` yet.
        let listed = || running().into_iter().any(|(p, args)| p == pid && args.get(1).is_some_and(|arg| arg == "60"));
        assert!((0..100).any(|_| listed() || {
            std::thread::sleep(std::time::Duration::from_millis(20));
            false
        }));
        interrupt(pid);
        assert!(!child.wait().unwrap().success());
        assert!(!alive(pid));
    }

    #[test]
    fn this_computer_has_a_name() {
        assert!(!computer_name().unwrap().is_empty());
    }
}
