//! Shell integration on Linux: "Upload with Laqta" for the file managers, and the
//! browser native-messaging host manifests. Each root is a field, so tests point them at a temp
//! dir; `default()` uses the XDG data directory and the browsers' own locations.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use laqta_ports::{PortError, ShellIntegration};

use crate::autostart::{
    appimage, cannot_start, exec_value, io_error, is_gone, launcher, path_link_on_path, remove_if_exists, repair_file, with_program,
    write_file, xdg_dir,
};

/// The native-messaging host names the ShareX extension asks for, and the callers they accept. A browser finds a
/// manifest by a file name that is the host's name.
const CHROME_HOST: &str = "com.getsharex.sharex";
const CHROME_MANIFEST: &str = "com.getsharex.sharex.json";
const CHROME_ORIGIN: &str = "chrome-extension://nlkoigbdolhchiicbonbihbphgamnaoc/";
const FIREFOX_HOST: &str = "ShareX";
const FIREFOX_MANIFEST: &str = "ShareX.json";
const FIREFOX_ID: &str = "firefox@getsharex.com";
/// What Laqta wrote before; no extension asks for it.
const OLD_MANIFEST: &str = "com.laqta.nmh.json";

/// Named after the portal app id, so the visible entry and the portals' entry are one file.
const DESKTOP_FILE: &str = "io.github.etherll.Laqta.desktop";
const SERVICE_MENU_FILE: &str = "laqta-upload.desktop";
const SCRIPT_NAME: &str = "Upload with Laqta";

/// The Linux shell entries and browser host manifests, below the roots it was built with.
#[derive(Debug)]
pub struct LinuxShellIntegration {
    /// `$XDG_DATA_HOME`: holds `applications`, `kio/servicemenus` and `nautilus/scripts`.
    data_home: PathBuf,
    /// The `NativeMessagingHosts` directories of Chrome, Chromium and the browsers made from it.
    chromium_hosts: Vec<PathBuf>,
    /// Firefox's `native-messaging-hosts` directory.
    firefox_hosts: PathBuf,
}

impl Default for LinuxShellIntegration {
    fn default() -> Self {
        let home = std::env::home_dir().unwrap_or_default();
        Self {
            data_home: xdg_dir("XDG_DATA_HOME", ".local/share"),
            chromium_hosts: chromium_hosts(&home.join(".config")),
            firefox_hosts: home.join(".mozilla/native-messaging-hosts"),
        }
    }
}

/// The host directories below `config`: Chrome's and Chromium's always, the others' where that browser has run.
fn chromium_hosts(config: &Path) -> Vec<PathBuf> {
    let others = ["BraveSoftware/Brave-Browser", "microsoft-edge", "vivaldi"].into_iter().filter(|folder| config.join(folder).is_dir());
    ["google-chrome", "chromium"].into_iter().chain(others).map(|folder| config.join(folder).join("NativeMessagingHosts")).collect()
}

impl LinuxShellIntegration {
    /// The three file manager entries: the application's desktop file, the KDE service menu and the
    /// Nautilus script.
    fn entries(&self) -> [PathBuf; 4] {
        [
            self.data_home.join("applications").join(DESKTOP_FILE),
            self.data_home.join("kio").join("servicemenus").join(SERVICE_MENU_FILE),
            self.data_home.join("nautilus").join("scripts").join(SCRIPT_NAME),
            self.data_home.join("mime").join("packages").join(MIME_FILE),
        ]
    }

    /// Refreshes the MIME and desktop databases so the file types take effect. Best effort: the
    /// tools are optional and a missing one only delays the change until the next login.
    fn refresh_databases(&self) {
        for (tool, dir) in
            [("update-mime-database", self.data_home.join("mime")), ("update-desktop-database", self.data_home.join("applications"))]
        {
            let _ = std::process::Command::new(tool)
                .arg(&dir)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        }
    }
}

impl ShellIntegration for LinuxShellIntegration {
    fn is_installed(&self) -> Result<bool, PortError> {
        Ok(self.entries().iter().all(|path| path.is_file()))
    }

    fn install(&self, executable: &Path) -> Result<(), PortError> {
        let executable = &launcher(executable);
        let [desktop, service_menu, script, mime] = self.entries();
        write_file(&desktop, &desktop_file(executable), 0o644)?;
        write_file(&service_menu, &service_menu_file(executable), 0o755)?;
        write_file(&script, &nautilus_script(executable), 0o755)?;
        write_file(&mime, MIME_XML, 0o644)?;
        self.refresh_databases();
        Ok(())
    }

    fn uninstall(&self) -> Result<(), PortError> {
        for path in self.entries() {
            remove_if_exists(&path)?;
        }
        self.refresh_databases();
        Ok(())
    }

    fn install_native_messaging(&self, nmh: &Path) -> Result<(), PortError> {
        if !nmh.is_absolute() {
            return Err(PortError::Failed(format!("the native host path must be absolute: {}", nmh.display())));
        }
        let host = &self.native_host(nmh, appimage(nmh).as_deref())?;
        for (dir, file, manifest) in self.manifests() {
            write_file(&dir.join(file), &manifest(host), 0o644)?;
            remove_if_exists(&dir.join(OLD_MANIFEST))?;
        }
        Ok(())
    }

    fn repair(&self, executable: &Path) -> Result<(), PortError> {
        let program = &launcher(executable);
        let [desktop, service_menu, script, _] = self.entries();
        let fixed = [
            // The portals refuse Laqta while this one starts nothing, whatever the reason.
            repair_file(&desktop, 0o644, |text| with_program(text, program, cannot_start)),
            repair_file(&service_menu, 0o755, |text| with_program(text, program, is_gone)),
            repair_file(&script, 0o755, |text| is_gone(&script_program(text)?).then(|| nautilus_script(program))),
        ];
        if fixed.iter().any(|r| matches!(r, Ok(true))) {
            self.refresh_databases();
        }
        let nmh = executable.with_file_name("laqta-nmh");
        let hosts = if nmh.is_file() { self.repair_hosts(&nmh, appimage(&nmh).as_deref()) } else { Ok(()) };
        fixed.into_iter().find_map(Result::err).map_or(hosts, Err)
    }
}

impl LinuxShellIntegration {
    /// The host program a browser manifest names. One inside an AppImage is copied out, as its mount
    /// is gone once Laqta quits, with a link to the image beside it: the host starts the `laqta` in
    /// its own folder when none is running.
    fn native_host(&self, nmh: &Path, image: Option<&Path>) -> Result<PathBuf, PortError> {
        let Some(image) = image else {
            return Ok(path_link_on_path(nmh).unwrap_or_else(|| nmh.to_path_buf()));
        };
        let dir = self.copied_host_dir();
        let (host, link) = (dir.join("laqta-nmh"), dir.join("laqta"));
        std::fs::create_dir_all(&dir).map_err(|e| io_error(&dir, e))?;
        let program = std::fs::read(nmh).map_err(|e| io_error(nmh, e))?;
        if cannot_start(&host) || std::fs::read(&host).ok().as_ref() != Some(&program) {
            // Renamed into place: a browser may be running the old copy, which can't be written to.
            let new = dir.join(format!(".laqta-nmh.{}", std::process::id()));
            std::fs::write(&new, &program)
                .and_then(|()| std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o755)))
                .and_then(|()| std::fs::rename(&new, &host))
                .map_err(|e| {
                    let _ = std::fs::remove_file(&new);
                    io_error(&host, e)
                })?;
        }
        if std::fs::read_link(&link).ok().as_deref() != Some(image) {
            remove_if_exists(&link)?;
            std::os::unix::fs::symlink(image, &link).map_err(|e| io_error(&link, e))?;
        }
        Ok(host)
    }

    /// Each browser's host directory, its manifest's file name and the manifest for a host program.
    fn manifests(&self) -> impl Iterator<Item = (&PathBuf, &'static str, fn(&Path) -> String)> {
        let chromium = self.chromium_hosts.iter().map(|dir| (dir, CHROME_MANIFEST, chrome_manifest as fn(&Path) -> String));
        chromium.chain([(&self.firefox_hosts, FIREFOX_MANIFEST, firefox_manifest as fn(&Path) -> String)])
    }

    fn copied_host_dir(&self) -> PathBuf {
        self.data_home.join("Laqta").join("native-host")
    }

    /// Points the browser manifests whose host is gone at `nmh`, and brings a copied host up to date
    /// with the running version.
    fn repair_hosts(&self, nmh: &Path, image: Option<&Path>) -> Result<(), PortError> {
        let copied = self.copied_host_dir().join("laqta-nmh");
        // One manifest that can't be fixed must not keep the other browsers broken.
        let mut first_error = Ok(());
        for (dir, file, manifest) in self.manifests() {
            let path = dir.join(file);
            let old = dir.join(OLD_MANIFEST);
            if old.is_file() && !path.exists() {
                let renamed = self
                    .native_host(nmh, image)
                    .and_then(|host| write_file(&path, &manifest(&host), 0o644))
                    .and_then(|()| remove_if_exists(&old));
                first_error = first_error.and(renamed);
                continue;
            }
            let Some(named) = std::fs::read_to_string(&path).ok().as_deref().and_then(manifest_program) else { continue };
            // The copy starts the AppImage linked beside it; with that gone it can't start Laqta.
            let linked = std::fs::read_link(copied.with_file_name("laqta"));
            let left_behind = named == copied && image.is_none() && linked.map_or(true, |image| is_gone(&image));
            let repaired = if is_gone(&named) || in_appimage_mount(&named) || left_behind {
                self.native_host(nmh, image).and_then(|host| repair_file(&path, 0o644, |_| Some(manifest(&host))).map(|_| ()))
            } else if named == copied && image.is_some() {
                self.native_host(nmh, image).map(|_| ())
            } else {
                Ok(())
            };
            first_error = first_error.and(repaired);
        }
        first_error
    }
}

/// Whether `path` lies in the mount of an AppImage, which is gone once that program quits. It may
/// still be up: the copy an update replaced quits after the new one has started.
fn in_appimage_mount(path: &Path) -> bool {
    path.components().any(|part| part.as_os_str().to_string_lossy().starts_with(".mount_"))
}

/// `text` from its start up to the first `"` that is not escaped, with the escaping undone.
fn unquoted(text: &str) -> Option<String> {
    let mut out = String::new();
    let mut chars = text.chars();
    loop {
        match chars.next()? {
            '"' => return Some(out),
            '\\' => out.push(chars.next()?),
            other => out.push(other),
        }
    }
}

/// The program `nautilus_script` wrote into a script.
fn script_program(script: &str) -> Option<PathBuf> {
    script.lines().find_map(|line| line.strip_prefix("exec \"")).and_then(unquoted).map(PathBuf::from)
}

/// The host program a browser manifest names.
fn manifest_program(manifest: &str) -> Option<PathBuf> {
    manifest.lines().find_map(|line| line.trim_start().strip_prefix("\"path\": \"")).and_then(unquoted).map(PathBuf::from)
}

/// ShareX's file types (custom uploaders, image effects, backups), opened by Laqta to import them.
const MIME_FILE: &str = "laqta.xml";
const MIME_XML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<mime-info xmlns="http://www.freedesktop.org/standards/shared-mime-info">
  <mime-type type="application/x-sharex-custom-uploader">
    <comment>ShareX custom uploader</comment>
    <glob pattern="*.sxcu"/>
  </mime-type>
  <mime-type type="application/x-sharex-image-effect">
    <comment>ShareX image effect</comment>
    <glob pattern="*.sxie"/>
  </mime-type>
  <mime-type type="application/x-sharex-backup">
    <comment>ShareX backup</comment>
    <glob pattern="*.sxb"/>
  </mime-type>
</mime-info>
"#;
const MIME_TYPES: &str = "application/x-sharex-custom-uploader;application/x-sharex-image-effect;application/x-sharex-backup;";

/// The entry the packages install. The user's own hides it, so it says all that one does.
const PACKAGED: &str = include_str!("../../../packaging/linux/io.github.etherll.Laqta.desktop");

/// The application's desktop file. `Actions=upload` puts the upload action on the entry; the MIME
/// types open ShareX's files in Laqta.
fn desktop_file(executable: &Path) -> String {
    let exec = exec_value(executable, " %F");
    let mut entry = String::new();
    for line in PACKAGED.lines() {
        entry.push_str(&if line.starts_with("Exec=") { format!("Exec={exec}\n") } else { format!("{line}\n") });
    }
    entry + &format!("MimeType={MIME_TYPES}\nActions=upload;\n\n[Desktop Action upload]\nName=Upload with Laqta\nExec={exec}\n")
}

/// A KDE service menu for every file type. KDE only lists an executable service menu.
fn service_menu_file(executable: &Path) -> String {
    format!(
        "[Desktop Entry]\nType=Service\nServiceTypes=KonqPopupMenu/Plugin\nMimeType=all/allfiles;\nActions=upload;\n\n[Desktop Action upload]\nName=Upload with Laqta\nExec={}\n",
        exec_value(executable, " %F"),
    )
}

/// A Nautilus script. Nautilus passes the selection in `NAUTILUS_SCRIPT_SELECTED_FILE_PATHS`, one
/// path per line, and no arguments, so the script splits that list into the arguments when none
/// were given.
fn nautilus_script(executable: &Path) -> String {
    let lines = [
        "#!/bin/sh",
        "# Nautilus passes the selection in NAUTILUS_SCRIPT_SELECTED_FILE_PATHS, one path per line.",
        "set -f",
        "IFS='\n'",
        "if [ \"$#\" -eq 0 ]; then",
        "  set -- $NAUTILUS_SCRIPT_SELECTED_FILE_PATHS",
        "fi",
    ];
    let mut script = String::new();
    for line in lines {
        script.push_str(line);
        script.push('\n');
    }
    script.push_str(&format!("exec \"{}\" \"$@\"\n", sh_double_quoted(&executable.display().to_string())));
    script
}

/// `text` for use inside sh double quotes: `\`, `"`, `$` and backticks are escaped.
fn sh_double_quoted(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if matches!(ch, '\\' | '"' | '$' | '`') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

fn chrome_manifest(nmh: &Path) -> String {
    manifest(CHROME_HOST, nmh, &format!("\"allowed_origins\": [{}]", json_string(CHROME_ORIGIN)))
}

fn firefox_manifest(nmh: &Path) -> String {
    manifest(FIREFOX_HOST, nmh, &format!("\"allowed_extensions\": [{}]", json_string(FIREFOX_ID)))
}

fn manifest(name: &str, nmh: &Path, allowed: &str) -> String {
    format!(
        "{{\n  \"name\": {},\n  \"description\": \"Laqta\",\n  \"path\": {},\n  \"type\": \"stdio\",\n  {allowed}\n}}\n",
        json_string(name),
        json_string(&nmh.display().to_string()),
    )
}

/// `text` as a JSON string literal, with quotes, backslashes and control characters escaped.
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

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use laqta_ports::ShellIntegration;

    use super::{LinuxShellIntegration, chrome_manifest, desktop_file, firefox_manifest, json_string, nautilus_script, service_menu_file};
    use crate::autostart::write_file;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("laqta-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn rooted(dir: &Path) -> LinuxShellIntegration {
        LinuxShellIntegration {
            data_home: dir.join("share"),
            chromium_hosts: vec![dir.join("chrome"), dir.join("chromium")],
            firefox_hosts: dir.join("firefox"),
        }
    }

    #[test]
    fn install_writes_the_file_manager_entries_and_uninstall_removes_them() {
        let dir = scratch("integration-entries");
        let integration = rooted(&dir);
        let exe = Path::new("/opt/laqta/laqta");
        assert!(!integration.is_installed().expect("check"));
        integration.install(exe).expect("install");
        integration.install(exe).expect("install again");
        assert!(integration.is_installed().expect("check"));

        let desktop = fs::read_to_string(dir.join("share/applications/io.github.etherll.Laqta.desktop")).expect("desktop");
        assert!(desktop.contains("Actions=upload;\n"));
        assert!(desktop.contains("\nExec=\"/opt/laqta/laqta\" %F\n") && !desktop.contains("/usr/bin/laqta"), "{desktop}");
        assert!(desktop.contains("X-KDE-DBUS-Restricted-Interfaces=org.kde.KWin.ScreenShot2\n"), "{desktop}");
        assert!(desktop.contains("MimeType=application/x-sharex-custom-uploader;"));
        let mime = fs::read_to_string(dir.join("share/mime/packages/laqta.xml")).expect("mime");
        assert!(mime.contains("<glob pattern=\"*.sxb\"/>"));
        assert!(desktop.ends_with("[Desktop Action upload]\nName=Upload with Laqta\nExec=\"/opt/laqta/laqta\" %F\n"));
        let menu_path = dir.join("share/kio/servicemenus/laqta-upload.desktop");
        let menu = fs::read_to_string(&menu_path).expect("service menu");
        assert!(menu.contains("MimeType=all/allfiles;\n"));
        assert!(menu.ends_with("Exec=\"/opt/laqta/laqta\" %F\n"));
        let script_path = dir.join("share/nautilus/scripts/Upload with Laqta");
        for path in [&menu_path, &script_path] {
            let mode = fs::metadata(path).expect("metadata").permissions().mode();
            assert_eq!(mode & 0o777, 0o755);
        }

        integration.uninstall().expect("uninstall");
        assert!(!integration.is_installed().expect("check"));
        integration.uninstall().expect("uninstall again");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_other_chromium_browsers_get_a_host_where_they_have_run() {
        let dir = scratch("integration-browsers");
        fs::create_dir_all(dir.join("BraveSoftware/Brave-Browser")).expect("a Brave profile");
        let hosts = [
            dir.join("google-chrome/NativeMessagingHosts"),
            dir.join("chromium/NativeMessagingHosts"),
            dir.join("BraveSoftware/Brave-Browser/NativeMessagingHosts"),
        ];
        assert_eq!(super::chromium_hosts(&dir), hosts);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn native_messaging_writes_chrome_and_firefox_manifests() {
        let dir = scratch("integration-nmh");
        let integration = rooted(&dir);
        integration.install_native_messaging(Path::new("/opt/Laqta/nmh")).expect("register");
        for chrome in ["chrome", "chromium"] {
            let text = fs::read_to_string(dir.join(chrome).join("com.getsharex.sharex.json")).expect("chrome manifest");
            assert!(text.contains("\"name\": \"com.getsharex.sharex\""));
            assert!(text.contains("\"path\": \"/opt/Laqta/nmh\""));
            assert!(text.contains("\"allowed_origins\": [\"chrome-extension://nlkoigbdolhchiicbonbihbphgamnaoc/\"]"));
        }
        let firefox = fs::read_to_string(dir.join("firefox").join("ShareX.json")).expect("firefox manifest");
        assert!(firefox.contains("\"name\": \"ShareX\""));
        assert!(firefox.contains("\"allowed_extensions\": [\"firefox@getsharex.com\"]"));
        assert!(!firefox.contains("allowed_origins"));
        let _ = fs::remove_dir_all(&dir);
    }

    /// An AppImage's mount is gone once Laqta quits, so a manifest that names a host inside it breaks
    /// the browser extension at the next start.
    #[test]
    fn a_host_inside_an_appimage_is_copied_out_and_kept_up_to_date() {
        let dir = scratch("integration-appimage-host");
        let integration = rooted(&dir);
        let (nmh, image) = (dir.join(".mount_x/usr/bin/laqta-nmh"), dir.join("Laqta.AppImage"));
        write_file(&nmh, "v1", 0o755).expect("host");
        let host = integration.native_host(&nmh, Some(&image)).expect("copy");
        assert!(host.starts_with(dir.join("share")), "{}", host.display());
        assert_eq!(fs::metadata(&host).expect("metadata").permissions().mode() & 0o777, 0o755);
        assert_eq!(fs::read_link(host.with_file_name("laqta")).expect("link"), image);

        // An update, in a file of another name: the copy and the link follow.
        write_file(&dir.join("firefox/ShareX.json"), &firefox_manifest(&host), 0o644).expect("manifest");
        write_file(&nmh, "v2", 0o755).expect("host");
        let renamed = dir.join("Laqta-2.AppImage");
        integration.repair_hosts(&nmh, Some(&renamed)).expect("refresh");
        assert_eq!(fs::read_to_string(&host).expect("host"), "v2");
        assert_eq!(fs::read_link(host.with_file_name("laqta")).expect("link"), renamed);
        // Outside an AppImage the host itself is named.
        assert_eq!(integration.native_host(&nmh, None).expect("host"), nmh);
        let _ = fs::remove_dir_all(&dir);
    }

    /// The copy is kept for the AppImage only: once that is gone, a manifest goes back to the host
    /// that came with this Laqta. A host inside an AppImage's mount is never kept, mounted or not.
    #[test]
    fn a_manifest_follows_laqta_out_of_an_appimage() {
        let dir = scratch("integration-left-appimage");
        let integration = rooted(&dir);
        let (mounted, image) = (dir.join(".mount_x/usr/bin/laqta-nmh"), dir.join("Laqta.AppImage"));
        let (packaged, manifest) = (dir.join("usr/bin/laqta-nmh"), dir.join("firefox/ShareX.json"));
        for file in [&mounted, &image, &packaged] {
            write_file(file, "", 0o755).expect("program");
        }
        write_file(&manifest, &firefox_manifest(&mounted), 0o644).expect("manifest");
        integration.repair_hosts(&mounted, Some(&image)).expect("copy out of the mount");
        let copied = integration.copied_host_dir().join("laqta-nmh");
        assert_eq!(fs::read_to_string(&manifest).expect("manifest"), firefox_manifest(&copied));

        integration.repair_hosts(&packaged, None).expect("keep");
        assert_eq!(fs::read_to_string(&manifest).expect("manifest"), firefox_manifest(&copied), "the AppImage is still there");
        fs::remove_file(&image).expect("remove the AppImage");
        integration.repair_hosts(&packaged, None).expect("repair");
        assert_eq!(fs::read_to_string(&manifest).expect("manifest"), firefox_manifest(&packaged));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_manifest_that_cannot_be_fixed_does_not_hold_back_the_others() {
        let dir = scratch("integration-stuck-manifest");
        let integration = rooted(&dir);
        let (nmh, gone) = (dir.join("new/laqta-nmh"), dir.join("old/laqta-nmh"));
        write_file(&nmh, "", 0o755).expect("host");
        fs::create_dir_all(dir.join("old")).expect("old folder");
        // A link to a read-only file stands in for a managed dotfile. (Root writes it anyway.)
        let managed = dir.join("managed");
        write_file(&managed.join("m.json"), &chrome_manifest(&gone), 0o444).expect("managed");
        fs::create_dir_all(dir.join("chrome")).expect("chrome");
        std::os::unix::fs::symlink(managed.join("m.json"), dir.join("chrome/com.getsharex.sharex.json")).expect("link");
        write_file(&dir.join("firefox/ShareX.json"), &firefox_manifest(&gone), 0o644).expect("manifest");
        let _ = integration.repair_hosts(&nmh, None);
        assert_eq!(fs::read_to_string(dir.join("firefox/ShareX.json")).expect("firefox"), firefox_manifest(&nmh));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn repair_points_entries_whose_program_is_gone_at_this_one() {
        let dir = scratch("integration-repair");
        let integration = rooted(&dir);
        let (program, nmh) = (dir.join("new \"app\"/laqta"), dir.join("new \"app\"/laqta-nmh"));
        write_file(&program, "", 0o755).expect("program");
        write_file(&nmh, "", 0o755).expect("host");
        integration.repair(&program).expect("nothing installed");
        assert!(!dir.join("share").exists() && !dir.join("chrome").exists(), "repair installs nothing");

        let gone = dir.join("old/laqta");
        fs::create_dir_all(dir.join("old")).expect("old folder");
        integration.install(&gone).expect("install");
        write_file(&dir.join("chrome/com.getsharex.sharex.json"), &chrome_manifest(&dir.join("old/laqta-nmh")), 0o644).expect("manifest");
        integration.repair(&program).expect("repair");
        let [desktop, menu, script, _] = integration.entries();
        assert_eq!(fs::read_to_string(&desktop).expect("desktop"), desktop_file(&program));
        assert_eq!(fs::read_to_string(&menu).expect("menu"), service_menu_file(&program));
        assert_eq!(fs::read_to_string(&script).expect("script"), nautilus_script(&program));
        assert_eq!(fs::metadata(&script).expect("metadata").permissions().mode() & 0o777, 0o755);
        assert_eq!(fs::read_to_string(dir.join("chrome/com.getsharex.sharex.json")).expect("chrome"), chrome_manifest(&nmh));
        assert!(!dir.join("firefox").exists(), "only the manifests that are there");

        // Entries that work are left to the copy they start.
        let other = dir.join("other/laqta");
        write_file(&other, "", 0o755).expect("other");
        integration.repair(&other).expect("keep");
        assert_eq!(fs::read_to_string(&desktop).expect("desktop"), desktop_file(&program));
        assert_eq!(fs::read_to_string(&script).expect("script"), nautilus_script(&program));
        let _ = fs::remove_dir_all(&dir);
    }

    /// The name Laqta registered before is one no extension asks for.
    #[test]
    fn a_manifest_under_the_old_name_is_moved_to_the_extensions() {
        let dir = scratch("integration-old-name");
        let integration = rooted(&dir);
        let (program, nmh) = (dir.join("bin/laqta"), dir.join("bin/laqta-nmh"));
        write_file(&program, "", 0o755).expect("program");
        write_file(&nmh, "", 0o755).expect("host");
        write_file(&dir.join("firefox/com.laqta.nmh.json"), &firefox_manifest(&nmh), 0o644).expect("manifest");
        integration.repair(&program).expect("repair");
        assert_eq!(fs::read_to_string(dir.join("firefox/ShareX.json")).expect("firefox"), firefox_manifest(&nmh));
        assert!(!dir.join("firefox/com.laqta.nmh.json").exists());
        assert!(!dir.join("chrome").exists(), "only the browsers that had one");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn native_host_path_must_be_absolute() {
        let dir = scratch("integration-relative");
        assert!(rooted(&dir).install_native_messaging(Path::new("nmh")).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn json_string_escapes_quotes_backslashes_and_control_characters() {
        assert_eq!(json_string(r#"C:\a "b""#), r#""C:\\a \"b\"""#);
        assert_eq!(json_string("\u{1}"), r#""\u0001""#);
    }

    #[test]
    fn nautilus_script_uses_the_selection_when_nautilus_passes_no_arguments() {
        let dir = scratch("integration-nautilus");
        let path = dir.join("Upload with Laqta");
        write_file(&path, &nautilus_script(Path::new("/bin/echo")), 0o755).expect("write script");
        let run = |args: &[&str], selection: &str| {
            // A test thread that forks while the script is still open for writing holds that handle in
            // its child until the child's exec, and running the script fails with ETXTBSY meanwhile.
            let mut tries = 0;
            loop {
                match Command::new(&path).args(args).env("NAUTILUS_SCRIPT_SELECTED_FILE_PATHS", selection).output() {
                    Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy && tries < 50 => {
                        tries += 1;
                        std::thread::sleep(std::time::Duration::from_millis(20));
                    }
                    other => break other.expect("run script"),
                }
            }
        };
        let from_selection = run(&[], "/a b/c.png\n/d*.png\n");
        assert_eq!(String::from_utf8_lossy(&from_selection.stdout), "/a b/c.png /d*.png\n");
        let given = run(&["/given.png"], "/ignored.png\n");
        assert_eq!(String::from_utf8_lossy(&given.stdout), "/given.png\n");
        let _ = fs::remove_dir_all(&dir);
    }
}
