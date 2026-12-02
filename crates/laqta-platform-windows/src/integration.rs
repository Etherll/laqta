//! Shell integration on Windows: the "Upload with Laqta" verbs under `HKCU\Software\Classes`,
//! the Send To script and the browser native-messaging host registrations. The text and file parts
//! build on every target and are tested on Linux with temp dirs; the registry calls are Windows-only.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

#[cfg(windows)]
use std::env;

use laqta_ports::PortError;
#[cfg(windows)]
use laqta_ports::ShellIntegration;
#[cfg(windows)]
use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
#[cfg(windows)]
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ, REG_VALUE_TYPE, RegCloseKey, RegCreateKeyExW,
    RegDeleteTreeW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
#[cfg(windows)]
use windows::core::PCWSTR;

/// The native-messaging host names the ShareX extension asks for, and the callers they accept, as on Linux and
/// macOS. Chrome and Firefox read different manifests, so each browser gets its own file.
const CHROME_HOST: &str = "com.getsharex.sharex";
const CHROME_MANIFEST: &str = "com.getsharex.sharex.json";
const CHROME_ORIGIN: &str = "chrome-extension://nlkoigbdolhchiicbonbihbphgamnaoc/";
const FIREFOX_HOST: &str = "ShareX";
const FIREFOX_MANIFEST: &str = "ShareX.json";
const FIREFOX_ID: &str = "firefox@getsharex.com";
/// What Laqta registered before; no extension asks for it.
#[cfg(windows)]
const OLD_HOST: &str = "com.laqta.nmh";
const OLD_MANIFESTS: [&str; 2] = ["com.laqta.nmh.json", "com.laqta.nmh.firefox.json"];
const SEND_TO_FILE: &str = "Laqta.cmd";
#[cfg(windows)]
const VERB: &str = "Upload with Laqta";

/// The Windows shell and browser registrations, below the roots they were built with. `software`
/// is the `HKCU` key above `Classes` and the browser host keys; the two directories hold the Send To
/// script and the host manifests.
#[cfg(windows)]
#[derive(Debug)]
pub struct WindowsShellIntegration {
    software: String,
    /// An error when its variable is unset. The methods that write to it report that before they write anything.
    send_to_dir: Result<PathBuf, PortError>,
    nmh_dir: Result<PathBuf, PortError>,
}

#[cfg(windows)]
impl Default for WindowsShellIntegration {
    fn default() -> Self {
        Self {
            software: "Software".to_owned(),
            send_to_dir: env_dir("APPDATA", r"Microsoft\Windows\SendTo"),
            nmh_dir: env_dir("LOCALAPPDATA", r"Laqta\nmh"),
        }
    }
}

/// `rest` under the directory `var` names. An unset or empty variable is an error that names it.
#[cfg(windows)]
fn env_dir(var: &str, rest: &str) -> Result<PathBuf, PortError> {
    let base = env::var_os(var).filter(|base| !base.is_empty()).ok_or_else(|| PortError::Failed(format!("{var} is not set")))?;
    Ok(PathBuf::from(base).join(rest))
}

/// The verb key for `target`: `*` for files, `Directory` for folders.
/// ShareX's file types that open in Laqta (imported): (extension, ProgID, description).
pub(crate) const FILE_TYPES: [(&str, &str, &str); 3] =
    [(".sxcu", "Laqta.sxcu", "Custom uploader"), (".sxie", "Laqta.sxie", "Image effect"), (".sxb", "Laqta.sxb", "ShareX backup")];

/// `HKCU\Software\Classes\<name>`.
fn class_key(software: &str, name: &str) -> String {
    format!(r"{software}\Classes\{name}")
}

fn verb_key(software: &str, target: &str) -> String {
    format!(r"{software}\Classes\{target}\shell\Laqta")
}

/// The native-messaging registration key of the host `name` for the browser whose vendor key is `vendor`.
fn host_key(software: &str, vendor: &str, name: &str) -> String {
    format!(r"{software}\{vendor}\NativeMessagingHosts\{name}")
}

/// The Send To script: starts Laqta with the selected paths. cmd wants CRLF line endings. cmd expands `%name%`
/// in a batch file, so each `%` in the executable path is doubled. `%*` stays as it is.
pub(crate) fn send_to_script(executable: &Path) -> String {
    let exe = executable.display().to_string().replace('%', "%%");
    format!("@start \"\" \"{exe}\" %*\r\n")
}

/// Writes the Send To script into `dir`.
fn write_send_to(dir: &Path, executable: &Path) -> Result<(), PortError> {
    write_text(&dir.join(SEND_TO_FILE), &send_to_script(executable))
}

/// Removes the Send To script from `dir`. A missing script is not an error.
fn remove_send_to(dir: &Path) -> Result<(), PortError> {
    let path = dir.join(SEND_TO_FILE);
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io_error(&path, e)),
    }
}

/// The program a command line starts, when it is quoted as Laqta writes it: `"C:\Laqta\laqta.exe" "%1"`.
pub(crate) fn quoted_program(command: &str) -> Option<PathBuf> {
    let (program, _) = command.strip_prefix('"')?.split_once('"')?;
    (!program.is_empty()).then(|| PathBuf::from(program))
}

/// The program `send_to_script` wrote into a script.
fn send_to_program(script: &str) -> Option<PathBuf> {
    let program = quoted_program(script.strip_prefix("@start \"\" ")?)?;
    Some(PathBuf::from(program.to_string_lossy().replace("%%", "%")))
}

/// The host program a manifest names.
fn manifest_program(manifest: &str) -> Option<PathBuf> {
    let text = manifest.lines().find_map(|line| line.trim_start().strip_prefix("\"path\": \""))?;
    let mut program = String::new();
    let mut chars = text.chars();
    loop {
        match chars.next()? {
            '"' => return Some(PathBuf::from(program)),
            '\\' => program.push(chars.next()?),
            other => program.push(other),
        }
    }
}

/// Whether `program` is a full path with no file behind it, in a folder that is there: the copy of
/// Laqta an entry was made by has been moved or removed. Without the folder it may be on a drive that
/// is not connected now.
pub(crate) fn is_gone(program: &Path) -> bool {
    program.is_absolute()
        && fs::metadata(program).is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
        && program.parent().is_some_and(Path::is_dir)
}

/// Rewrites the file at `path` when the program it names is gone. A missing file stays missing.
fn repair_text(path: &Path, program: impl Fn(&str) -> Option<PathBuf>, contents: impl Fn() -> String) -> Result<(), PortError> {
    match fs::read_to_string(path) {
        Ok(text) if program(&text).is_some_and(|program| is_gone(&program)) => write_text(path, &contents()),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io_error(path, e)),
    }
}

/// Points the Send To script in `dir` at `executable` when the program it starts is gone.
fn repair_send_to(dir: &Path, executable: &Path) -> Result<(), PortError> {
    repair_text(&dir.join(SEND_TO_FILE), send_to_program, || send_to_script(executable))
}

/// Points the host manifests in `dir` at `nmh` when the host they name is gone.
fn repair_host_manifests(dir: &Path, nmh: &Path) -> Result<(), PortError> {
    let chrome = repair_text(&dir.join(CHROME_MANIFEST), manifest_program, || chrome_manifest(nmh));
    chrome.and(repair_text(&dir.join(FIREFOX_MANIFEST), manifest_program, || firefox_manifest(nmh)))
}

/// Writes the Chrome and Firefox manifests into `dir`, returning their paths.
fn write_host_manifests(dir: &Path, nmh: &Path) -> Result<(PathBuf, PathBuf), PortError> {
    let chrome = dir.join(CHROME_MANIFEST);
    let firefox = dir.join(FIREFOX_MANIFEST);
    write_text(&chrome, &chrome_manifest(nmh))?;
    write_text(&firefox, &firefox_manifest(nmh))?;
    Ok((chrome, firefox))
}

fn chrome_manifest(nmh: &Path) -> String {
    manifest(nmh, CHROME_HOST, &format!("\"allowed_origins\": [{}]", json_string(CHROME_ORIGIN)))
}

fn firefox_manifest(nmh: &Path) -> String {
    manifest(nmh, FIREFOX_HOST, &format!("\"allowed_extensions\": [{}]", json_string(FIREFOX_ID)))
}

/// The manifest of the host `name`. A browser takes it only when `name` is the name it was asked for.
fn manifest(nmh: &Path, name: &str, allowed: &str) -> String {
    format!(
        "{{\n  \"name\": {},\n  \"description\": \"Laqta\",\n  \"path\": {},\n  \"type\": \"stdio\",\n  {allowed}\n}}\n",
        json_string(name),
        json_string(&nmh.display().to_string()),
    )
}

/// `text` as a JSON string literal, with quotes, backslashes and control characters escaped. Windows
/// paths need the backslashes doubled, or the browser rejects the manifest.
fn json_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if u32::from(c) < 0x20 => out.push_str(&format!("\\u{:04x}", u32::from(c))),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

/// Writes `contents` to `path`, creating its directory and replacing any file there.
fn write_text(path: &Path, contents: &str) -> Result<(), PortError> {
    if !path.is_absolute() {
        return Err(PortError::Unsupported(format!("{}: no user profile directory is set", path.display())));
    }
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| io_error(dir, e))?;
    }
    fs::write(path, contents).map_err(|e| io_error(path, e))
}

fn io_error(path: &Path, e: io::Error) -> PortError {
    if e.kind() == io::ErrorKind::PermissionDenied {
        PortError::PermissionDenied
    } else {
        PortError::Failed(format!("{}: {e}", path.display()))
    }
}

/// An open key under `HKCU`, closed on drop.
#[cfg(windows)]
pub(crate) struct OpenKey(HKEY);

#[cfg(windows)]
impl OpenKey {
    /// Opens `subkey` under `HKCU`, creating it and any missing parents.
    pub(crate) fn create(subkey: &str) -> Result<Self, PortError> {
        let path = wide(subkey);
        let mut key = HKEY(std::ptr::null_mut());
        // SAFETY: `path` is NUL-terminated and alive for the call; `key` receives the new handle,
        // which `Drop` closes.
        let status = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(path.as_ptr()),
                None,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_READ | KEY_WRITE,
                None,
                &mut key,
                None,
            )
        };
        status.ok().map_err(|e| registry("create", e))?;
        Ok(Self(key))
    }

    /// Opens `subkey` under `HKCU`, or returns None when it does not exist.
    pub(crate) fn open(subkey: &str) -> Result<Option<Self>, PortError> {
        let path = wide(subkey);
        let mut key = HKEY(std::ptr::null_mut());
        // SAFETY: as in `create`.
        let status = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(path.as_ptr()), None, KEY_READ | KEY_WRITE, &mut key) };
        if status == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        status.ok().map_err(|e| registry("open", e))?;
        Ok(Some(Self(key)))
    }

    /// Deletes `subkey` and everything under it. A missing key is not an error.
    pub(crate) fn delete_tree(subkey: &str) -> Result<(), PortError> {
        let path = wide(subkey);
        // SAFETY: `path` is NUL-terminated and alive for the call.
        let status = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(path.as_ptr())) };
        if status == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        status.ok().map_err(|e| registry("delete", e))
    }

    /// Whether the value `name` exists.
    pub(crate) fn has_value(&self, name: &str) -> Result<bool, PortError> {
        let name = wide(name);
        // SAFETY: `name` is NUL-terminated and alive for the call. Null data and size pointers only
        // ask whether the value exists.
        let status = unsafe { RegQueryValueExW(self.0, PCWSTR(name.as_ptr()), None, None, None, None) };
        if status == ERROR_FILE_NOT_FOUND {
            return Ok(false);
        }
        status.ok().map_err(|e| registry("query", e))?;
        Ok(true)
    }

    /// The REG_SZ value `name`, or the default value for `None`. Nothing when it is missing or of
    /// another type.
    pub(crate) fn get_string(&self, name: Option<&str>) -> Result<Option<String>, PortError> {
        let name = name.map(wide);
        let name_ptr = name.as_ref().map_or(PCWSTR::null(), |name| PCWSTR(name.as_ptr()));
        let (mut kind, mut size) = (REG_VALUE_TYPE::default(), 0u32);
        // SAFETY: `name_ptr` is null or points into `name`, which lives for the call. With no data
        // pointer the call only reports the type and the size in bytes.
        let status = unsafe { RegQueryValueExW(self.0, name_ptr, None, Some(&mut kind), None, Some(&mut size)) };
        if status == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        status.ok().map_err(|e| registry("query", e))?;
        if kind != REG_SZ {
            return Ok(None);
        }
        let mut bytes = vec![0u8; size as usize];
        // SAFETY: as above; `bytes` holds `size` bytes, the most the call writes.
        let status = unsafe { RegQueryValueExW(self.0, name_ptr, None, None, Some(bytes.as_mut_ptr()), Some(&mut size)) };
        status.ok().map_err(|e| registry("query", e))?;
        bytes.truncate(size as usize);
        let units: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|&pair| u16::from_le_bytes(pair)).collect();
        Ok(Some(String::from_utf16_lossy(&units).trim_end_matches('\0').to_owned()))
    }

    /// Sets the REG_SZ value `name`, or the default value for `None`.
    pub(crate) fn set_string(&self, name: Option<&str>, data: &str) -> Result<(), PortError> {
        let name = name.map(wide);
        let name_ptr = name.as_ref().map_or(PCWSTR::null(), |name| PCWSTR(name.as_ptr()));
        // REG_SZ data is UTF-16LE, terminating NUL included.
        let bytes: Vec<u8> = wide(data).iter().flat_map(|unit| unit.to_le_bytes()).collect();
        // SAFETY: `name_ptr` is null or points into `name`, which lives for the call; `bytes` holds
        // the data for the length it names.
        let status = unsafe { RegSetValueExW(self.0, name_ptr, None, REG_SZ, Some(bytes.as_slice())) };
        status.ok().map_err(|e| registry("set", e))
    }

    /// Deletes the value `name`. A missing value is not an error.
    pub(crate) fn delete_value(&self, name: &str) -> Result<(), PortError> {
        let name = wide(name);
        // SAFETY: `name` is NUL-terminated and alive for the call.
        let status = unsafe { RegDeleteValueW(self.0, PCWSTR(name.as_ptr())) };
        if status == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        status.ok().map_err(|e| registry("delete value", e))
    }
}

#[cfg(windows)]
impl Drop for OpenKey {
    fn drop(&mut self) {
        // SAFETY: the handle came from a successful open or create and is closed exactly once. A
        // failed close leaves nothing a caller could act on, so the status is dropped.
        let _ = unsafe { RegCloseKey(self.0) };
    }
}

/// `text` as NUL-terminated UTF-16, the form the registry and `PCWSTR` take.
#[cfg(windows)]
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
fn registry(action: &str, e: windows::core::Error) -> PortError {
    PortError::Failed(format!("registry {action}: {e}"))
}

#[cfg(windows)]
impl ShellIntegration for WindowsShellIntegration {
    fn is_installed(&self) -> Result<bool, PortError> {
        for target in ["*", "Directory"] {
            if OpenKey::open(&verb_key(&self.software, target))?.is_none() {
                return Ok(false);
            }
        }
        // The registry verbs are there; only the Send To file needs the folder.
        Ok(self.send_to_dir.clone()?.join(SEND_TO_FILE).is_file())
    }

    fn install(&self, executable: &Path) -> Result<(), PortError> {
        let send_to_dir = self.send_to_dir.clone()?;
        for target in ["*", "Directory"] {
            let key = verb_key(&self.software, target);
            let verb = OpenKey::create(&key)?;
            verb.set_string(None, VERB)?;
            verb.set_string(Some("Icon"), &executable.display().to_string())?;
            let command = OpenKey::create(&format!(r"{key}\command"))?;
            command.set_string(None, &format!("\"{}\" \"%1\"", executable.display()))?;
        }
        for (ext, prog_id, description) in FILE_TYPES {
            OpenKey::create(&class_key(&self.software, ext))?.set_string(None, prog_id)?;
            let class = class_key(&self.software, prog_id);
            OpenKey::create(&class)?.set_string(None, description)?;
            OpenKey::create(&format!(r"{class}\DefaultIcon"))?.set_string(None, &format!("\"{}\",0", executable.display()))?;
            OpenKey::create(&format!(r"{class}\shell\open\command"))?.set_string(None, &format!("\"{}\" \"%1\"", executable.display()))?;
        }
        write_send_to(&send_to_dir, executable)
    }

    /// The registry entries go first, whatever happens to the Send To folder: an uninstall with
    /// no `APPDATA` must not leave verbs and file types that point at a removed program.
    fn uninstall(&self) -> Result<(), PortError> {
        // Run every step even when one fails, then report the first failure.
        let mut steps: Vec<Result<(), PortError>> = Vec::new();
        for target in ["*", "Directory"] {
            steps.push(OpenKey::delete_tree(&verb_key(&self.software, target)));
        }
        for (ext, prog_id, _) in FILE_TYPES {
            // Leave an extension that another program has taken over.
            steps.push(match OpenKey::open(&class_key(&self.software, ext)) {
                Ok(Some(key)) => {
                    drop(key);
                    OpenKey::delete_tree(&class_key(&self.software, ext))
                }
                Ok(None) => Ok(()),
                Err(e) => Err(e),
            });
            steps.push(OpenKey::delete_tree(&class_key(&self.software, prog_id)));
        }
        steps.push(self.send_to_dir.clone().and_then(|dir| remove_send_to(&dir)));
        steps.into_iter().collect()
    }

    fn install_native_messaging(&self, nmh: &Path) -> Result<(), PortError> {
        let nmh_dir = self.nmh_dir.clone()?;
        if !nmh.is_absolute() {
            return Err(PortError::Failed(format!("the native host path must be absolute: {}", nmh.display())));
        }
        let (chrome, firefox) = write_host_manifests(&nmh_dir, nmh)?;
        register_host(&host_key(&self.software, r"Google\Chrome", CHROME_HOST), &chrome)?;
        register_host(&host_key(&self.software, "Mozilla", FIREFOX_HOST), &firefox)?;
        // The names an older Laqta registered go once the new ones are in place.
        remove_old_hosts(&self.software, &nmh_dir)
    }

    /// Run every step even when one fails, then report the first failure. An extension that another
    /// program has taken over stays with it: only Laqta's own keys are looked at.
    fn repair(&self, executable: &Path) -> Result<(), PortError> {
        let mut steps = Vec::new();
        for target in ["*", "Directory"] {
            let key = verb_key(&self.software, target);
            steps.push(repair_command(&key, "command", executable, |exe| (key.clone(), Some("Icon"), exe.display().to_string())));
        }
        for (_, prog_id, _) in FILE_TYPES {
            let key = class_key(&self.software, prog_id);
            steps.push(repair_command(&key, r"shell\open\command", executable, |exe| {
                (format!(r"{key}\DefaultIcon"), None, format!("\"{}\",0", exe.display()))
            }));
        }
        steps.push(self.send_to_dir.clone().and_then(|dir| repair_send_to(&dir, executable)));
        let nmh = executable.with_file_name("laqta-nmh.exe");
        if nmh.is_file() {
            steps.push(self.nmh_dir.clone().and_then(|dir| repair_host_manifests(&dir, &nmh)));
            // An install from before the ShareX names: register those, which also removes the old ones.
            steps.push(match OpenKey::open(&host_key(&self.software, r"Google\Chrome", OLD_HOST)) {
                Ok(Some(_)) => self.install_native_messaging(&nmh),
                Ok(None) => Ok(()),
                Err(e) => Err(e),
            });
        }
        steps.into_iter().collect()
    }
}

/// Points the command below `key` at `executable` when the program it starts is gone, and with it the
/// icon `icon` names as (key, value, data). A command that is not there stays away.
#[cfg(windows)]
fn repair_command(
    key: &str,
    command: &str,
    executable: &Path,
    icon: impl Fn(&Path) -> (String, Option<&'static str>, String),
) -> Result<(), PortError> {
    let Some(command) = OpenKey::open(&format!(r"{key}\{command}"))? else { return Ok(()) };
    if !command.get_string(None)?.as_deref().and_then(quoted_program).is_some_and(|program| is_gone(&program)) {
        return Ok(());
    }
    command.set_string(None, &format!("\"{}\" \"%1\"", executable.display()))?;
    let (key, value, data) = icon(executable);
    OpenKey::create(&key)?.set_string(value, &data)
}

#[cfg(windows)]
impl WindowsShellIntegration {
    /// Removes what `install_native_messaging` wrote: the two browser keys and the manifests. The
    /// uninstaller calls it, because the host program the manifests name is about to be deleted.
    pub fn remove_native_messaging(&self) -> Result<(), PortError> {
        OpenKey::delete_tree(&host_key(&self.software, r"Google\Chrome", CHROME_HOST))?;
        OpenKey::delete_tree(&host_key(&self.software, "Mozilla", FIREFOX_HOST))?;
        let dir = self.nmh_dir.clone()?;
        remove_files(&dir, &[CHROME_MANIFEST, FIREFOX_MANIFEST])?;
        remove_old_hosts(&self.software, &dir)
    }
}

/// Removes the browser keys and manifests of the host name an older Laqta registered.
#[cfg(windows)]
fn remove_old_hosts(software: &str, dir: &Path) -> Result<(), PortError> {
    OpenKey::delete_tree(&host_key(software, r"Google\Chrome", OLD_HOST))?;
    OpenKey::delete_tree(&host_key(software, "Mozilla", OLD_HOST))?;
    remove_files(dir, &OLD_MANIFESTS)
}

/// Removes each of `names` from `dir`. One that is not there is not an error.
fn remove_files(dir: &Path, names: &[&str]) -> Result<(), PortError> {
    for name in names {
        match fs::remove_file(dir.join(name)) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(PortError::Failed(format!("{name}: {e}"))),
        }
    }
    Ok(())
}

/// Points a browser's native-messaging key at its manifest.
#[cfg(windows)]
fn register_host(key: &str, manifest: &Path) -> Result<(), PortError> {
    OpenKey::create(key)?.set_string(None, &manifest.display().to_string())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use super::{
        FILE_TYPES, OLD_MANIFESTS, chrome_manifest, class_key, firefox_manifest, host_key, json_string, manifest_program, quoted_program,
        remove_files, remove_send_to, repair_host_manifests, repair_send_to, send_to_program, send_to_script, verb_key,
        write_host_manifests, write_send_to,
    };

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("laqta-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn registry_paths_sit_under_the_software_key() {
        assert_eq!(verb_key("Software", "*"), r"Software\Classes\*\shell\Laqta");
        assert_eq!(class_key("Software", ".sxcu"), r"Software\Classes\.sxcu");
        assert_eq!(FILE_TYPES.map(|t| t.0), [".sxcu", ".sxie", ".sxb"]);
        assert_eq!(verb_key("Software", "Directory"), r"Software\Classes\Directory\shell\Laqta");
        assert_eq!(
            host_key("Software", r"Google\Chrome", "com.getsharex.sharex"),
            r"Software\Google\Chrome\NativeMessagingHosts\com.getsharex.sharex"
        );
        assert_eq!(host_key("Software", "Mozilla", "ShareX"), r"Software\Mozilla\NativeMessagingHosts\ShareX");
    }

    #[test]
    fn json_string_doubles_windows_backslashes_and_escapes_quotes() {
        assert_eq!(json_string(r#"C:\a "b""#), r#""C:\\a \"b\"""#);
        assert_eq!(json_string("\u{1}"), r#""\u0001""#);
    }

    #[test]
    fn chrome_manifest_names_the_host_path_and_origin() {
        let text = chrome_manifest(Path::new(r"C:\Program Files\Laqta\nmh.exe"));
        assert!(text.contains("\"name\": \"com.getsharex.sharex\""));
        assert!(text.contains(r#""path": "C:\\Program Files\\Laqta\\nmh.exe""#));
        assert!(text.contains("\"allowed_origins\": [\"chrome-extension://nlkoigbdolhchiicbonbihbphgamnaoc/\"]"));
    }

    #[test]
    fn firefox_manifest_lists_the_addon_id_not_the_origin() {
        let text = firefox_manifest(Path::new(r"C:\Laqta\nmh.exe"));
        assert!(text.contains("\"name\": \"ShareX\""));
        assert!(text.contains("\"allowed_extensions\": [\"firefox@getsharex.com\"]"));
        assert!(!text.contains("allowed_origins"));
    }

    #[test]
    fn send_to_script_starts_laqta_with_the_selection_and_uses_crlf() {
        assert_eq!(send_to_script(Path::new(r"C:\Laqta\laqta.exe")), "@start \"\" \"C:\\Laqta\\laqta.exe\" %*\r\n");
    }

    #[test]
    fn send_to_script_doubles_percent_signs_in_the_path() {
        assert_eq!(send_to_script(Path::new(r"C:\50%off\laqta.exe")), "@start \"\" \"C:\\50%%off\\laqta.exe\" %*\r\n");
    }

    #[test]
    fn the_program_is_read_back_from_what_laqta_writes() {
        let exe = Path::new(r"C:\50%off\Laqta Apps\laqta.exe");
        assert_eq!(quoted_program(&format!("\"{}\" \"%1\"", exe.display())).as_deref(), Some(exe));
        assert_eq!(quoted_program(r"C:\Laqta\laqta.exe -silent"), None);
        assert_eq!(send_to_program(&send_to_script(exe)).as_deref(), Some(exe));
        assert_eq!(manifest_program(&chrome_manifest(exe)).as_deref(), Some(exe));
        assert_eq!(manifest_program(&firefox_manifest(exe)).as_deref(), Some(exe));
        assert_eq!(manifest_program("{}"), None);
    }

    /// Laqta was moved: the script and the manifests follow it, and only the ones that are there.
    #[test]
    fn files_whose_program_is_gone_are_repaired_and_others_are_kept() {
        let dir = scratch("integration-repair");
        fs::create_dir_all(&dir).expect("dir");
        let (exe, other) = (dir.join("laqta.exe"), dir.join("other.exe"));
        fs::write(&exe, "").expect("exe");
        fs::write(&other, "").expect("other");
        repair_send_to(&dir, &exe).expect("nothing there");
        repair_host_manifests(&dir, &exe).expect("nothing there");
        // Without its folder it may be on a drive that is not connected, so the script waits for it.
        let away = dir.join("drive").join("laqta.exe");
        write_send_to(&dir, &away).expect("send to");
        repair_send_to(&dir, &exe).expect("keep");
        assert_eq!(fs::read_to_string(dir.join("Laqta.cmd")).expect("script"), send_to_script(&away));
        remove_send_to(&dir).expect("remove");
        fs::create_dir_all(dir.join("old")).expect("old folder");
        assert!(!dir.join("Laqta.cmd").exists() && !dir.join("com.getsharex.sharex.json").exists());

        write_send_to(&dir, &dir.join("old").join("laqta.exe")).expect("send to");
        let (chrome, firefox) = write_host_manifests(&dir, &dir.join("old").join("nmh.exe")).expect("manifests");
        for program in [&exe, &other] {
            repair_send_to(&dir, program).expect("send to");
            repair_host_manifests(&dir, program).expect("manifests");
            assert_eq!(fs::read_to_string(dir.join("Laqta.cmd")).expect("script"), send_to_script(&exe));
            assert_eq!(fs::read_to_string(&chrome).expect("chrome"), chrome_manifest(&exe));
            assert_eq!(fs::read_to_string(&firefox).expect("firefox"), firefox_manifest(&exe));
        }
        let _ = fs::remove_dir_all(&dir);
    }

    /// The same in the registry, below a key of the test's own.
    #[cfg(windows)]
    #[test]
    fn registry_entries_whose_program_is_gone_are_repaired_and_others_are_kept() {
        use laqta_ports::ShellIntegration;

        use super::{OpenKey, WindowsShellIntegration};

        let dir = scratch("integration-registry");
        fs::create_dir_all(&dir).expect("dir");
        fs::create_dir_all(dir.join("old")).expect("old folder");
        let root = format!(r"Software\LaqtaTest-{}", std::process::id());
        let integration =
            WindowsShellIntegration { software: root.clone(), send_to_dir: Ok(dir.join("sendto")), nmh_dir: Ok(dir.join("nmh")) };
        let (exe, other) = (dir.join("laqta.exe"), dir.join("other.exe"));
        fs::write(&exe, "").expect("exe");
        fs::write(&other, "").expect("other");
        let read = |key: &str, name: Option<&str>| {
            OpenKey::open(&format!(r"{root}\Classes\{key}")).expect("open").and_then(|key| key.get_string(name).expect("read"))
        };
        // A failed run of a process with the same id may have left one.
        OpenKey::delete_tree(&root).expect("clean start");
        integration.repair(&exe).expect("nothing installed");
        assert!(OpenKey::open(&format!(r"{root}\Classes")).expect("open").is_none(), "repair installs nothing");

        integration.install(&dir.join("old").join("laqta.exe")).expect("install");
        // Another program took this extension over.
        OpenKey::create(&format!(r"{root}\Classes\.sxcu")).expect("ext").set_string(None, "Other.sxcu").expect("ext");
        for program in [&exe, &other] {
            integration.repair(program).expect("repair");
            let command = Some(format!("\"{}\" \"%1\"", exe.display()));
            for target in ["*", "Directory"] {
                assert_eq!(read(&format!(r"{target}\shell\Laqta\command"), None), command);
                assert_eq!(read(&format!(r"{target}\shell\Laqta"), Some("Icon")), Some(exe.display().to_string()));
            }
            for (_, prog_id, _) in FILE_TYPES {
                assert_eq!(read(&format!(r"{prog_id}\shell\open\command"), None), command);
                assert_eq!(read(&format!(r"{prog_id}\DefaultIcon"), None), Some(format!("\"{}\",0", exe.display())));
            }
            assert_eq!(read(".sxcu", None), Some("Other.sxcu".to_owned()));
            assert_eq!(fs::read_to_string(dir.join("sendto").join("Laqta.cmd")).expect("script"), send_to_script(&exe));
        }
        OpenKey::delete_tree(&root).expect("clean up");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn host_manifests_and_send_to_script_write_and_remove_idempotently() {
        let dir = scratch("integration-files");
        let exe = Path::new(r"C:\Laqta\laqta.exe");
        let (chrome, firefox) = write_host_manifests(&dir, exe).expect("manifests");
        assert_eq!((chrome.file_name(), firefox.file_name()), (Some("com.getsharex.sharex.json".as_ref()), Some("ShareX.json".as_ref())));
        // The manifests an older Laqta wrote go, and a second removal finds nothing to do.
        for old in OLD_MANIFESTS {
            fs::write(dir.join(old), "{}").expect("old manifest");
        }
        remove_files(&dir, &OLD_MANIFESTS).expect("remove old");
        remove_files(&dir, &OLD_MANIFESTS).expect("remove old again");
        assert!(OLD_MANIFESTS.iter().all(|old| !dir.join(old).exists()) && chrome.is_file());
        assert!(fs::read_to_string(&chrome).expect("chrome").contains("allowed_origins"));
        assert!(fs::read_to_string(&firefox).expect("firefox").contains("allowed_extensions"));
        write_send_to(&dir, exe).expect("send to");
        write_send_to(&dir, exe).expect("send to again");
        assert!(dir.join("Laqta.cmd").is_file());
        remove_send_to(&dir).expect("remove");
        remove_send_to(&dir).expect("remove again");
        assert!(!dir.join("Laqta.cmd").exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
