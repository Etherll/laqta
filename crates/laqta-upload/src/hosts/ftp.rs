//! FTP through `suppaftp`'s blocking client, run on a short-lived thread so the upload future
//! never blocks an executor. Plain FTP, explicit FTPS (`AUTH TLS`) and implicit FTPS. TLS is rustls
//! with the platform verifier on Linux and native-tls (SChannel) on Windows (ADR 025). The password
//! is read from `SecretStore` under `laqta/ftp/password`.

use std::fmt;
use std::fs::File;
use std::io::{self, Cursor, Read};
use std::net::{TcpStream, ToSocketAddrs};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Poll, Waker};
use std::time::Duration;

use laqta_ports::upload::{Destination, ProgressCallback, SecretStore, UploadData, UploadError, UploadRequest, UploadResult};
use laqta_ports::{BoxFuture, PortError};
use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
use serde::{Deserialize, Serialize};
use suppaftp::types::FileType;
use suppaftp::{FtpError, FtpResult, FtpStream, ImplFtpStream, Mode, TlsConnector, TlsStream};

/// Where the password lives in `SecretStore`.
pub const PASSWORD_KEY: &str = "laqta/ftp/password";

const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const IO_TIMEOUT: Duration = Duration::from_secs(60);

pub(crate) const FTP_PORT: u16 = 21;
/// The port of implicit FTPS. A config still on the plain FTP port uses it instead.
pub(crate) const FTPS_IMPLICIT_PORT: u16 = 990;

/// FTP reply codes that matter to the upload.
const SERVICE_NOT_AVAILABLE: u32 = 421;
const NOT_LOGGED_IN: u32 = 530;
const NEED_ACCOUNT: u32 = 532;
const INSUFFICIENT_STORAGE: u32 = 452;
const EXCEEDED_STORAGE: u32 = 552;

/// The FTPS stream of this target. Explicit mode upgrades the control channel and implicit mode
/// starts with TLS, so both end up with this type.
#[cfg(not(windows))]
pub(crate) type TlsFtp = suppaftp::RustlsFtpStream;
#[cfg(windows)]
pub(crate) type TlsFtp = suppaftp::NativeTlsFtpStream;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FtpTls {
    #[default]
    None,
    /// FTPS, starting in clear text and upgraded with `AUTH TLS`.
    Explicit,
    /// FTPS over an implicit TLS port (990 when the config still has the plain FTP port 21).
    Implicit,
}

impl FtpTls {
    /// The mode the account field names, in any case. A word it doesn't know asks for TLS: reading it as "none"
    /// would send the password in clear text.
    pub fn from_setting(text: &str) -> Self {
        match text.trim().to_ascii_lowercase().as_str() {
            "" | "none" | "no" | "off" | "false" => FtpTls::None,
            "implicit" => FtpTls::Implicit,
            _ => FtpTls::Explicit,
        }
    }
}

/// One FTP destination.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FtpConfig {
    pub host: String,
    pub port: u16,
    pub username: String,
    /// Remote directory, created when missing. A leading `/` makes it absolute.
    pub directory: String,
    /// Base of the URL shared with users; the file name is appended.
    pub url_base: String,
    /// Passive data connections (the default). False uses active mode.
    #[serde(default = "default_passive")]
    pub passive: bool,
    #[serde(default)]
    pub tls: FtpTls,
}

fn default_passive() -> bool {
    true
}

/// The FTP destination.
#[derive(Clone)]
pub struct Ftp {
    config: FtpConfig,
    secrets: Arc<dyn SecretStore>,
}

impl Ftp {
    pub fn new(config: FtpConfig, secrets: Arc<dyn SecretStore>) -> Self {
        Ftp { config, secrets }
    }
}

impl fmt::Debug for Ftp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Ftp").field("config", &self.config).finish_non_exhaustive()
    }
}

impl Destination for Ftp {
    fn id(&self) -> &str {
        "ftp"
    }

    fn name(&self) -> &str {
        "FTP"
    }

    fn upload(&self, request: UploadRequest, progress: ProgressCallback) -> BoxFuture<'_, Result<UploadResult, UploadError>> {
        Box::pin(transfer(self.config.clone(), Arc::clone(&self.secrets), request, progress))
    }
}

async fn transfer(
    config: FtpConfig,
    secrets: Arc<dyn SecretStore>,
    request: UploadRequest,
    progress: ProgressCallback,
) -> Result<UploadResult, UploadError> {
    let name = leaf_name(&request.file_name)?.to_owned();
    let password = read_secret(secrets.as_ref(), PASSWORD_KEY)?.unwrap_or_default();

    let url = file_url(&config.url_base, &name);
    let stopped = Arc::new(AtomicBool::new(false));
    let _stop_on_drop = StopOnDrop(Arc::clone(&stopped));
    let job = move || put(&config, &password, &name, request.data, progress, &stopped);
    on_worker(job).await??;
    Ok(UploadResult { url, ..UploadResult::default() })
}

/// Sets its flag when dropped: held by the upload's future, so dropping the future tells the worker.
struct StopOnDrop(Arc<AtomicBool>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// The URL that users see for a file: the base plus the encoded file name. None without a base.
pub fn file_url(url_base: &str, name: &str) -> Option<String> {
    let base = url_base.trim();
    let encoded = utf8_percent_encode(name, SEGMENT);
    (!base.is_empty()).then(|| format!("{}/{encoded}", crate::address::with_scheme(base.to_owned()).trim_end_matches('/')))
}

/// Characters that stay literal in a URL path segment.
const SEGMENT: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'%')
    .add(b'<')
    .add(b'>')
    .add(b'?')
    .add(b'[')
    .add(b'\\')
    .add(b']')
    .add(b'^')
    .add(b'`')
    .add(b'{')
    .add(b'|')
    .add(b'}');

/// The blocking part: connect, secure the connection when configured, then transfer.
fn put(
    config: &FtpConfig,
    password: &str,
    name: &str,
    data: UploadData,
    progress: ProgressCallback,
    stopped: &AtomicBool,
) -> Result<(), UploadError> {
    match config.tls {
        FtpTls::None => {
            let ftp: FtpStream = open_control(tcp_connect(config)?)?;
            transfer_over(ftp, config, password, name, data, progress, stopped)
        }
        FtpTls::Explicit => {
            // Built before the connection, so a broken TLS setup fails without touching the server.
            let connector = connector()?;
            let ftp: TlsFtp = open_control(tcp_connect(config)?)?;
            let ftp = ftp.into_secure(connector, &config.host).map_err(ftp_error)?;
            transfer_over(ftp, config, password, name, data, progress, stopped)
        }
        FtpTls::Implicit => {
            let connector = TimedTls(connector()?);
            let port = if config.port == FTP_PORT { FTPS_IMPLICIT_PORT } else { config.port };
            let ftp = TlsFtp::connect_secure_implicit((config.host.as_str(), port), connector, &config.host).map_err(ftp_error)?;
            transfer_over(ftp, config, password, name, data, progress, stopped)
        }
    }
}

/// Logs in, enters the directory and stores the file over an open control connection. Plain and
/// TLS connections share this.
fn transfer_over<T>(
    mut ftp: ImplFtpStream<T>,
    config: &FtpConfig,
    password: &str,
    name: &str,
    data: UploadData,
    progress: ProgressCallback,
    stopped: &AtomicBool,
) -> Result<(), UploadError>
where
    T: TlsStream + Send + 'static,
{
    ftp.login(config.username.as_str(), password).map_err(ftp_error)?;
    ftp.set_mode(if config.passive { Mode::Passive } else { Mode::Active });
    enter_directory(&mut ftp, &config.directory)?;
    // ASCII mode rewrites LF to CRLF, which corrupts binary files.
    ftp.transfer_type(FileType::Binary).map_err(ftp_error)?;
    match data {
        UploadData::Bytes(bytes) => {
            let total = bytes.len() as u64;
            store(&mut ftp, name, Cursor::new(bytes), total, progress, stopped)?;
        }
        UploadData::Path(path) => {
            let file = File::open(&path).map_err(|error| unreadable(&path, &error))?;
            let total = file.metadata().map_err(|error| unreadable(&path, &error))?.len();
            store(&mut ftp, name, file, total, progress, stopped)?;
        }
    }
    // The file is stored. A failed QUIT changes nothing for the user.
    let _ = ftp.quit();
    Ok(())
}

fn store<T>(
    ftp: &mut ImplFtpStream<T>,
    name: &str,
    source: impl Read,
    total: u64,
    progress: ProgressCallback,
    stopped: &AtomicBool,
) -> Result<(), UploadError>
where
    T: TlsStream + Send + 'static,
{
    if stopped.load(Ordering::SeqCst) {
        return Err(UploadError::Cancelled);
    }
    let mut reader = Counting { inner: source, sent: 0, total, progress, stopped, started: false };
    let stored = ftp.put_file(name, &mut reader);
    if stored.is_err() && stopped.load(Ordering::SeqCst) {
        // Only a STOR the server accepted left a file here. A refused one leaves an older file of this name alone.
        if reader.started {
            let _ = ftp.rm(name);
        }
        let _ = ftp.quit();
        return Err(UploadError::Cancelled);
    }
    stored.map(|_| ()).map_err(ftp_error)
}

/// Reports bytes read from the source to the caller's progress callback, and ends when the upload is stopped.
struct Counting<'a, R> {
    inner: R,
    sent: u64,
    total: u64,
    progress: ProgressCallback,
    stopped: &'a AtomicBool,
    /// Set by the first read, which only happens once the server has accepted STOR.
    started: bool,
}

impl<R: Read> Read for Counting<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.started = true;
        if self.stopped.load(Ordering::SeqCst) {
            // `io::copy` reads on after an `Interrupted`.
            return Err(io::Error::other("the upload was stopped"));
        }
        let read = self.inner.read(buf)?;
        self.sent += read as u64;
        (self.progress)(self.sent, Some(self.total));
        Ok(read)
    }
}

/// Opens the TCP connection, trying each resolved address within the connect timeout.
pub(crate) fn tcp_connect(config: &FtpConfig) -> Result<TcpStream, UploadError> {
    let addresses = (config.host.as_str(), config.port)
        .to_socket_addrs()
        .map_err(|error| UploadError::Network(format!("cannot resolve {}: {error}", config.host)))?;
    let mut last_error = None;
    for address in addresses {
        match TcpStream::connect_timeout(&address, CONNECT_TIMEOUT) {
            Ok(stream) => return Ok(stream),
            Err(error) => last_error = Some(error),
        }
    }
    let reason = last_error.map_or_else(|| "no address found".to_owned(), |error| error.to_string());
    Err(UploadError::Network(format!("cannot connect to {}:{}: {reason}", config.host, config.port)))
}

/// Sets timeouts before the greeting is read, so a silent server cannot hold the thread.
pub(crate) fn open_control<T>(stream: TcpStream) -> Result<ImplFtpStream<T>, UploadError>
where
    T: TlsStream + Send + 'static,
{
    set_io_timeouts(&stream).map_err(|error| UploadError::Network(error.to_string()))?;
    ImplFtpStream::connect_with_stream(stream).map_err(ftp_error)
}

fn set_io_timeouts(stream: &TcpStream) -> io::Result<()> {
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))
}

/// Puts the IO timeouts on the socket before the handshake. `connect_secure_implicit` opens the
/// socket and runs the handshake itself, so the timeouts have to be set here.
#[derive(Debug)]
pub(crate) struct TimedTls<C>(pub(crate) C);

impl<C> TlsConnector for TimedTls<C>
where
    C: TlsConnector + Send + Sync + 'static,
{
    type Stream = C::Stream;

    fn connect(&self, domain: &str, stream: TcpStream) -> FtpResult<Self::Stream> {
        set_io_timeouts(&stream).map_err(FtpError::ConnectionError)?;
        self.0.connect(domain, stream)
    }
}

/// The rustls connector: the platform verifier on the explicit AWS-LC provider, so the
/// certificate check uses the OS trust store and no other provider is picked up by accident.
#[cfg(not(windows))]
pub(crate) fn connector() -> Result<suppaftp::RustlsConnector, UploadError> {
    use rustls::ClientConfig;
    use rustls::crypto::aws_lc_rs::default_provider;
    use rustls_platform_verifier::BuilderVerifierExt;

    let config = ClientConfig::builder_with_provider(Arc::new(default_provider()))
        .with_safe_default_protocol_versions()
        .and_then(|builder| builder.with_platform_verifier())
        .map(|builder| builder.with_no_client_auth())
        .map_err(|error| UploadError::Network(format!("TLS setup: {error}")))?;
    Ok(suppaftp::RustlsConnector::from(Arc::new(config)))
}

/// The native-tls connector: SChannel, which checks certificates against the Windows trust store.
#[cfg(windows)]
pub(crate) fn connector() -> Result<suppaftp::NativeTlsConnector, UploadError> {
    let connector = native_tls::TlsConnector::new().map_err(|error| UploadError::Network(format!("TLS setup: {error}")))?;
    Ok(suppaftp::NativeTlsConnector::from(connector))
}

/// `mkdir -p`: enters each segment, creating it when `CWD` fails. A failed `MKD` is ignored (the
/// directory may exist already), so the `CWD` after it reports the real error.
fn enter_directory<T>(ftp: &mut ImplFtpStream<T>, directory: &str) -> Result<(), UploadError>
where
    T: TlsStream + Send + 'static,
{
    if directory.starts_with('/') {
        ftp.cwd("/").map_err(ftp_error)?;
    }
    for part in directory.split('/').filter(|part| !part.is_empty() && *part != ".") {
        if ftp.cwd(part).is_err() {
            let _ = ftp.mkdir(part);
        }
        ftp.cwd(part).map_err(ftp_error)?;
    }
    Ok(())
}

fn leaf_name(name: &str) -> Result<&str, UploadError> {
    let plain = !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\']) && !name.chars().any(char::is_control);
    if plain { Ok(name) } else { Err(UploadError::Unsupported(format!("{name:?} is not a plain file name"))) }
}

fn read_secret(store: &dyn SecretStore, key: &str) -> Result<Option<String>, UploadError> {
    store.get(key).map_err(|error| match error {
        PortError::Unsupported(message) => UploadError::Unsupported(message),
        PortError::PermissionDenied => UploadError::Auth("the credential store denied access".to_owned()),
        PortError::Cancelled => UploadError::Cancelled,
        other => UploadError::Auth(other.to_string()),
    })
}

fn unreadable(path: &std::path::Path, error: &io::Error) -> UploadError {
    UploadError::Unsupported(format!("cannot read {}: {error}", path.display()))
}

pub(crate) fn ftp_error(error: FtpError) -> UploadError {
    match error {
        FtpError::ConnectionError(error) => network_error(error.to_string()),
        FtpError::SecureError(message) => network_error(format!("TLS: {message}")),
        FtpError::UnexpectedResponse(response) => {
            let code = response.status.code();
            let message = format!("FTP {code}: {}", String::from_utf8_lossy(&response.body).trim());
            match code {
                NOT_LOGGED_IN | NEED_ACCOUNT => UploadError::Auth(message),
                INSUFFICIENT_STORAGE | EXCEEDED_STORAGE => UploadError::Quota(message),
                SERVICE_NOT_AVAILABLE => UploadError::Network(message),
                _ => UploadError::BadResponse(message),
            }
        }
        other => UploadError::BadResponse(other.to_string()),
    }
}

/// A transport or TLS failure. A refused certificate is `Auth`, because the same server refuses it
/// again on every retry.
fn network_error(message: String) -> UploadError {
    if message.to_ascii_lowercase().contains("certificate") { UploadError::Auth(message) } else { UploadError::Network(message) }
}

/// Runs blocking `work` on its own thread and resolves with its result on any executor. A panic
/// in `work` becomes `BadResponse`, which is not retried.
pub(crate) async fn on_worker<R, F>(work: F) -> Result<R, UploadError>
where
    R: Send + 'static,
    F: FnOnce() -> R + Send + 'static,
{
    let slot = Arc::new(Mutex::new(Slot { value: None, waker: None }));
    let writer = Arc::clone(&slot);
    std::thread::spawn(move || {
        let value = catch_unwind(AssertUnwindSafe(work));
        let waker = {
            let mut slot = lock(&writer);
            slot.value = Some(value);
            slot.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    });
    let outcome = std::future::poll_fn(|cx| {
        let mut slot = lock(&slot);
        match slot.value.take() {
            Some(value) => Poll::Ready(value),
            None => {
                slot.waker = Some(cx.waker().clone());
                Poll::Pending
            }
        }
    })
    .await;
    outcome.map_err(|_| UploadError::BadResponse("the FTP worker thread panicked".to_owned()))
}

struct Slot<R> {
    value: Option<std::thread::Result<R>>,
    waker: Option<Waker>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn a_tls_word_in_any_case_never_means_clear_text() {
        for (text, expected) in
            [("", FtpTls::None), ("None", FtpTls::None), ("Explicit", FtpTls::Explicit), (" IMPLICIT ", FtpTls::Implicit)]
        {
            assert_eq!(FtpTls::from_setting(text), expected, "{text:?}");
        }
        assert_eq!(FtpTls::from_setting("ftps"), FtpTls::Explicit);
    }

    #[test]
    fn a_refused_certificate_is_auth_and_other_tls_failures_are_network() {
        let refused = network_error("TLS: invalid peer certificate: UnknownIssuer".to_owned());
        assert!(matches!(refused, UploadError::Auth(_)), "{refused:?}");

        let failed = network_error("TLS: received fatal alert: HandshakeFailure".to_owned());
        assert!(matches!(failed, UploadError::Network(_)), "{failed:?}");
    }

    /// A server for one upload: answers each command, reads the data until it ends, and returns the commands.
    /// With `refuse`, it sets that flag when STOR arrives and answers STOR with 550.
    fn server(refuse: Option<Arc<AtomicBool>>) -> (u16, std::thread::JoinHandle<Vec<String>>) {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;

        let control = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = control.local_addr().unwrap().port();
        let thread = std::thread::spawn(move || {
            let data = TcpListener::bind("127.0.0.1:0").unwrap();
            let at = data.local_addr().unwrap().port();
            let (mut stream, _) = control.accept().unwrap();
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            stream.write_all(b"220 ready\r\n").unwrap();
            let mut commands = Vec::new();
            while let Some(Ok(line)) = lines.next() {
                let word = line.split(' ').next().unwrap_or_default().to_owned();
                let reply = match word.as_str() {
                    "USER" => "331 password".to_owned(),
                    "PASS" => "230 in".to_owned(),
                    "PASV" => format!("227 here (127,0,0,1,{},{})", at >> 8, at & 0xff),
                    "EPSV" => format!("229 here (|||{at}|)"),
                    "STOR" => match &refuse {
                        Some(flag) => {
                            flag.store(true, Ordering::SeqCst);
                            "550 refused".to_owned()
                        }
                        None => {
                            stream.write_all(b"150 go on\r\n").unwrap();
                            io::copy(&mut data.accept().unwrap().0, &mut io::sink()).unwrap();
                            "226 stored".to_owned()
                        }
                    },
                    "DELE" => "250 deleted".to_owned(),
                    "QUIT" => "221 bye".to_owned(),
                    _ => "200 ok".to_owned(),
                };
                commands.push(line);
                stream.write_all(format!("{reply}\r\n").as_bytes()).unwrap();
                if word == "QUIT" {
                    break;
                }
            }
            commands
        });
        (port, thread)
    }

    fn upload(stop_after: u64, refuse: bool) -> (Result<(), UploadError>, Vec<String>, u64) {
        let stopped = Arc::new(AtomicBool::new(false));
        let (port, server) = server(refuse.then(|| Arc::clone(&stopped)));
        let config = FtpConfig {
            host: "127.0.0.1".into(),
            port,
            username: "user".into(),
            directory: String::new(),
            url_base: String::new(),
            passive: true,
            tls: FtpTls::None,
        };
        let read = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let (flag, seen) = (Arc::clone(&stopped), Arc::clone(&read));
        let progress: ProgressCallback = Arc::new(move |sent, _| {
            seen.store(sent, Ordering::SeqCst);
            flag.store(sent >= stop_after, Ordering::SeqCst);
        });
        let done = put(&config, "secret", "a.png", UploadData::Bytes(vec![7; 1 << 20]), progress, &stopped);
        (done, server.join().unwrap(), read.load(Ordering::SeqCst))
    }

    #[test]
    fn a_stopped_upload_sends_no_more_and_leaves_no_part_of_the_file() {
        let (done, commands, sent) = upload(1, false);
        assert!(matches!(done, Err(UploadError::Cancelled)), "{done:?}");
        assert!(sent < 1 << 20, "{sent}");
        assert_eq!(commands[commands.len() - 2..], ["DELE a.png", "QUIT"], "{commands:?}");

        let (done, commands, sent) = upload(u64::MAX, false);
        done.unwrap();
        assert_eq!(sent, 1 << 20);
        assert!(!commands.iter().any(|command| command.starts_with("DELE")), "{commands:?}");
    }

    #[test]
    fn a_stop_while_the_server_refuses_the_file_removes_nothing() {
        let (done, commands, sent) = upload(u64::MAX, true);
        assert!(matches!(done, Err(UploadError::Cancelled)), "{done:?}");
        assert_eq!(sent, 0);
        assert!(!commands.iter().any(|command| command.starts_with("DELE")), "{commands:?}");
    }

    #[test]
    fn the_tls_connector_builds_on_this_target() {
        assert!(connector().is_ok());
    }
}
