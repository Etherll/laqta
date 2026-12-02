use std::path::Path;
use std::process::{Command, Stdio};

use std::time::Duration;

use ashpd::zbus::Connection;
use futures_lite::future;
use laqta_ports::{PortError, Shell};

/// How long the file manager may take to show a file.
const SHOW_BUDGET: Duration = Duration::from_secs(5);

/// Opens paths with `xdg-open`.
#[derive(Debug)]
pub struct XdgShell;

fn run_program(program: &Path, args: &[String]) -> laqta_ports::BoxFuture<'static, Result<i32, PortError>> {
    let mut cmd = Command::new(program);
    cmd.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    Box::pin(blocking::unblock(move || {
        let status = cmd.status().map_err(|e| PortError::Failed(format!("{}: {e}", cmd.get_program().to_string_lossy())))?;
        Ok(status.code().unwrap_or(-1))
    }))
}

/// Calls `ShowItems`, which opens the file's folder with the file selected.
async fn show_in_file_manager(conn: &Connection, path: &Path) -> Result<(), PortError> {
    conn.call_method(
        Some("org.freedesktop.FileManager1"),
        "/org/freedesktop/FileManager1",
        Some("org.freedesktop.FileManager1"),
        "ShowItems",
        &(vec![file_uri(path)], ""),
    )
    .await
    .map(|_| ())
    .map_err(|e| PortError::Failed(e.to_string()))
}

/// The `file://` address of `path`, its special characters percent-encoded.
fn file_uri(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt as _;
    let mut uri = String::from("file://");
    for &byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'.' | b'_' | b'~') {
            uri.push(char::from(byte));
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    uri
}

impl Shell for XdgShell {
    /// Linux has no console window to hide, so the `hidden` flag is ignored.
    fn run(&self, program: &Path, args: &[String], _: bool) -> laqta_ports::BoxFuture<'_, Result<i32, PortError>> {
        run_program(program, args)
    }

    fn open_url(&self, url: &str) -> Result<(), PortError> {
        self.open_path(Path::new(url))
    }

    /// Asks the file manager to select the file, in the background: one that has to start first can take seconds.
    /// With no file manager on the bus, opens the folder.
    fn reveal(&self, path: &Path) -> Result<(), PortError> {
        let path = path.to_owned();
        blocking::unblock(move || {
            let show = async {
                let conn = Connection::session().await.map_err(|e| PortError::Failed(e.to_string()))?;
                show_in_file_manager(&conn, &path).await
            };
            if let Err(e) = future::block_on(future::or(show, async {
                async_io::Timer::after(SHOW_BUDGET).await;
                Err(PortError::Failed("no answer in time".into()))
            })) {
                tracing::info!("the file manager can't show the file ({e}); opening its folder");
                if let Err(e) = XdgShell.open_path(path.parent().unwrap_or(&path)) {
                    tracing::warn!("cannot open the folder: {e}");
                }
            }
        })
        .detach();
        Ok(())
    }

    /// CUPS `lp` to the default printer.
    fn print(&self, path: &Path) -> Result<(), PortError> {
        let out = Command::new("lp")
            .arg("--")
            .arg(path)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| PortError::Unsupported(format!("lp (CUPS) is not available: {e}")))?;
        if out.status.success() { Ok(()) } else { Err(PortError::Failed(String::from_utf8_lossy(&out.stderr).trim().to_owned())) }
    }

    fn open_path(&self, path: &Path) -> Result<(), PortError> {
        let mut child = Command::new("xdg-open")
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| PortError::Unsupported(format!("xdg-open: {e}")))?;
        // Reap it in the background so no zombie is left.
        std::thread::Builder::new()
            .name("laqta-xdg-open".into())
            .spawn(move || {
                let _ = child.wait();
            })
            .map(|_| ())
            .map_err(|e| PortError::Failed(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_address_encodes_what_a_uri_reserves() {
        assert_eq!(file_uri(Path::new("/home/me/a, b 100%#é.png")), "file:///home/me/a%2C%20b%20100%25%23%C3%A9.png");
        for path in ["/tmp/a;b?c&d.png", "/tmp/スクリーン ショット.png", "/a-b_c.d~e"] {
            assert_eq!(crate::wayland::capture_portal::file_path(&file_uri(Path::new(path))).as_deref(), Some(Path::new(path)));
        }
    }
}
