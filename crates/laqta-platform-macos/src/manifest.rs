//! Browser native-messaging manifests: their folders and contents. Pure.
//!
//! The host names and the allowed caller ids are the ShareX extension's, as in the Linux adapter, so that
//! extension reaches Laqta.

use std::path::{Path, PathBuf};

/// The native-messaging host names the ShareX extension asks for, and the callers they accept. A browser looks
/// for `<host name>.json` in its folder.
const CHROME_HOST: &str = "com.getsharex.sharex";
const CHROME_MANIFEST: &str = "com.getsharex.sharex.json";
const CHROME_ORIGIN: &str = "chrome-extension://nlkoigbdolhchiicbonbihbphgamnaoc/";
const FIREFOX_HOST: &str = "ShareX";
const FIREFOX_MANIFEST: &str = "ShareX.json";
const FIREFOX_ID: &str = "firefox@getsharex.com";
/// What Laqta wrote before; no extension asks for it.
const OLD_MANIFEST: &str = "com.laqta.nmh.json";

/// The data folder of each Chromium-based browser below `~/Library/Application Support`. The
/// browser creates it on first run, and looks for hosts in its `NativeMessagingHosts` subfolder.
const CHROMIUM_FOLDERS: [&str; 5] = ["Google/Chrome", "Chromium", "Microsoft Edge", "BraveSoftware/Brave-Browser", "Vivaldi"];

/// Firefox reads hosts from `Mozilla/NativeMessagingHosts` but keeps its profiles in `Firefox`.
const FIREFOX_HOSTS_FOLDER: &str = "Mozilla/NativeMessagingHosts";
const FIREFOX_PROFILE_FOLDER: &str = "Firefox";

fn support_dir(home: &Path) -> PathBuf {
    home.join("Library").join("Application Support")
}

/// The `NativeMessagingHosts` folders of Chrome, Chromium, Edge, Brave, Vivaldi and Firefox
/// (in that order) below `home`.
pub(crate) fn browser_dirs(home: &Path) -> Vec<PathBuf> {
    let support = support_dir(home);
    let mut dirs: Vec<PathBuf> = CHROMIUM_FOLDERS.iter().map(|folder| support.join(folder).join("NativeMessagingHosts")).collect();
    dirs.push(support.join(FIREFOX_HOSTS_FOLDER));
    dirs
}

/// The manifest files to write for `nmh`, as (path, contents), for the browsers that have been
/// run on this Mac: `exists` says whether a folder is there. Writing for a browser that was never
/// installed would only leave stray folders behind.
pub(crate) fn manifest_files(home: &Path, nmh: &Path, exists: impl Fn(&Path) -> bool) -> Vec<(PathBuf, String)> {
    let mut dirs = browser_dirs(home);
    // `browser_dirs` ends with Firefox's folder.
    let firefox = dirs.pop();
    let mut files = Vec::new();
    for dir in dirs {
        if dir.parent().is_some_and(&exists) {
            files.push((dir.join(CHROME_MANIFEST), chromium_manifest(nmh)));
        }
    }
    if let Some(dir) = firefox {
        let run = dir.parent().is_some_and(&exists) || exists(&support_dir(home).join(FIREFOX_PROFILE_FOLDER));
        if run {
            files.push((dir.join(FIREFOX_MANIFEST), firefox_manifest(nmh)));
        }
    }
    files
}

/// Where an older Laqta wrote its manifests, under the host name no extension asks for.
pub(crate) fn old_manifests(home: &Path) -> Vec<PathBuf> {
    browser_dirs(home).into_iter().map(|dir| dir.join(OLD_MANIFEST)).collect()
}

/// Whether macOS runs the app from a read-only copy at a random path, as it does with one opened
/// straight from a download. The path is gone once the app quits.
pub(crate) fn is_translocated(program: &Path) -> bool {
    program.components().any(|part| part.as_os_str() == "AppTranslocation")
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

/// The manifests already there whose host is gone, as (path, contents) that name `nmh` instead.
/// `read` gives a file's text and `gone` says whether a program was moved or removed.
pub(crate) fn stale_manifests(
    home: &Path,
    nmh: &Path,
    read: impl Fn(&Path) -> Option<String>,
    gone: impl Fn(&Path) -> bool,
) -> Vec<(PathBuf, String)> {
    // Every folder counts as used here: only manifests that are there are looked at.
    let files = manifest_files(home, nmh, |_| true).into_iter();
    let stale = |program: PathBuf| is_translocated(&program) || gone(&program);
    files.filter(|(path, _)| read(path).as_deref().and_then(manifest_program).is_some_and(stale)).collect()
}

/// The manifest Chromium-based browsers read: callers are named by extension origin.
pub(crate) fn chromium_manifest(nmh: &Path) -> String {
    manifest(nmh, CHROME_HOST, &format!("\"allowed_origins\": [{}]", json_string(CHROME_ORIGIN)))
}

/// The manifest Firefox reads: callers are named by extension id.
pub(crate) fn firefox_manifest(nmh: &Path) -> String {
    manifest(nmh, FIREFOX_HOST, &format!("\"allowed_extensions\": [{}]", json_string(FIREFOX_ID)))
}

fn manifest(nmh: &Path, name: &str, allowed: &str) -> String {
    format!(
        "{{\n  \"name\": {},\n  \"description\": \"Laqta\",\n  \"path\": {},\n  \"type\": \"stdio\",\n  {allowed}\n}}\n",
        json_string(name),
        json_string(&nmh.to_string_lossy()),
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
    use std::collections::HashSet;
    use std::path::{Path, PathBuf};

    use super::{
        browser_dirs, chromium_manifest, firefox_manifest, is_translocated, json_string, manifest_files, old_manifests, stale_manifests,
    };

    const HOME: &str = "/Users/ana";
    const SUPPORT: &str = "/Users/ana/Library/Application Support";

    #[test]
    fn browser_dirs_list_the_six_browsers_under_application_support() {
        let dirs = browser_dirs(Path::new(HOME));
        let expected: Vec<PathBuf> = [
            "Google/Chrome/NativeMessagingHosts",
            "Chromium/NativeMessagingHosts",
            "Microsoft Edge/NativeMessagingHosts",
            "BraveSoftware/Brave-Browser/NativeMessagingHosts",
            "Vivaldi/NativeMessagingHosts",
            "Mozilla/NativeMessagingHosts",
        ]
        .iter()
        .map(|rest| Path::new(SUPPORT).join(rest))
        .collect();
        assert_eq!(dirs, expected);
    }

    #[test]
    fn chromium_manifest_names_the_host_and_the_extension_origin() {
        let text = chromium_manifest(Path::new("/Applications/Laqta.app/Contents/MacOS/laqta-nmh"));
        assert_eq!(
            text,
            "{\n  \"name\": \"com.getsharex.sharex\",\n  \"description\": \"Laqta\",\n  \"path\": \"/Applications/Laqta.app/Contents/MacOS/laqta-nmh\",\n  \"type\": \"stdio\",\n  \"allowed_origins\": [\"chrome-extension://nlkoigbdolhchiicbonbihbphgamnaoc/\"]\n}\n"
        );
    }

    #[test]
    fn firefox_manifest_names_the_host_and_the_extension_id() {
        let text = firefox_manifest(Path::new("/opt/nmh"));
        assert_eq!(
            text,
            "{\n  \"name\": \"ShareX\",\n  \"description\": \"Laqta\",\n  \"path\": \"/opt/nmh\",\n  \"type\": \"stdio\",\n  \"allowed_extensions\": [\"firefox@getsharex.com\"]\n}\n"
        );
        assert!(!text.contains("allowed_origins"));
    }

    #[test]
    fn a_path_with_quotes_and_backslashes_is_escaped() {
        let text = chromium_manifest(Path::new(r#"/Volumes/a "b"/c\d/nmh"#));
        assert!(text.contains(r#""path": "/Volumes/a \"b\"/c\\d/nmh","#), "{text}");
        assert_eq!(json_string(r#"a"b\c"#), r#""a\"b\\c""#);
        assert_eq!(json_string("tab\tnl\n\u{1}"), r#""tab\u0009nl\u000a\u0001""#);
        assert_eq!(json_string("Zoë/日本"), "\"Zoë/日本\"");
    }

    #[test]
    fn manifests_are_written_only_for_browsers_that_have_been_run() {
        let present: HashSet<PathBuf> = [format!("{SUPPORT}/Google/Chrome"), format!("{SUPPORT}/Vivaldi"), format!("{SUPPORT}/Firefox")]
            .into_iter()
            .map(PathBuf::from)
            .collect();
        let files = manifest_files(Path::new(HOME), Path::new("/opt/nmh"), |dir| present.contains(dir));
        let paths: Vec<&Path> = files.iter().map(|(path, _)| path.as_path()).collect();
        assert_eq!(
            paths,
            [
                Path::new("/Users/ana/Library/Application Support/Google/Chrome/NativeMessagingHosts/com.getsharex.sharex.json"),
                Path::new("/Users/ana/Library/Application Support/Vivaldi/NativeMessagingHosts/com.getsharex.sharex.json"),
                Path::new("/Users/ana/Library/Application Support/Mozilla/NativeMessagingHosts/ShareX.json"),
            ]
        );
        assert_eq!(files[0].1, chromium_manifest(Path::new("/opt/nmh")));
        assert_eq!(files[2].1, firefox_manifest(Path::new("/opt/nmh")));
    }

    #[test]
    fn only_manifests_whose_host_is_gone_are_rewritten() {
        let nmh = Path::new("/Applications/Laqta.app/Contents/MacOS/laqta-nmh");
        let moved = Path::new("/private/var/folders/x/T/AppTranslocation/1B2/d/Laqta.app/Contents/MacOS/laqta-nmh");
        assert!(is_translocated(moved) && !is_translocated(nmh));
        let chrome = PathBuf::from(format!("{SUPPORT}/Google/Chrome/NativeMessagingHosts/com.getsharex.sharex.json"));
        let vivaldi = PathBuf::from(format!("{SUPPORT}/Vivaldi/NativeMessagingHosts/com.getsharex.sharex.json"));
        let firefox = PathBuf::from(format!("{SUPPORT}/Mozilla/NativeMessagingHosts/ShareX.json"));
        let read = |path: &Path| match path {
            // Still mounted, but gone once the app quits.
            p if p == chrome => Some(chromium_manifest(moved)),
            p if p == vivaldi => Some(chromium_manifest(Path::new("/opt/works \"here\"/nmh"))),
            p if p == firefox => Some(firefox_manifest(Path::new("/Users/ana/Old/Laqta.app/nmh"))),
            _ => None,
        };
        let gone = |program: &Path| program == Path::new("/Users/ana/Old/Laqta.app/nmh");
        assert_eq!(
            stale_manifests(Path::new(HOME), nmh, read, gone),
            [(chrome.clone(), chromium_manifest(nmh)), (firefox.clone(), firefox_manifest(nmh))]
        );
    }

    #[test]
    fn no_browser_means_no_manifests() {
        assert!(manifest_files(Path::new(HOME), Path::new("/opt/nmh"), |_| false).is_empty());
    }

    #[test]
    fn firefox_counts_as_run_when_only_the_mozilla_folder_exists() {
        let mozilla = PathBuf::from(format!("{SUPPORT}/Mozilla"));
        let files = manifest_files(Path::new(HOME), Path::new("/opt/nmh"), |dir| dir == mozilla);
        assert_eq!(files.len(), 1);
        assert!(files[0].0.ends_with("Mozilla/NativeMessagingHosts/ShareX.json"));
    }

    #[test]
    fn the_old_manifests_are_looked_for_in_every_browser_folder() {
        assert_eq!(
            old_manifests(Path::new("/Users/me")),
            [
                "/Users/me/Library/Application Support/Google/Chrome/NativeMessagingHosts/com.laqta.nmh.json",
                "/Users/me/Library/Application Support/Chromium/NativeMessagingHosts/com.laqta.nmh.json",
                "/Users/me/Library/Application Support/Microsoft Edge/NativeMessagingHosts/com.laqta.nmh.json",
                "/Users/me/Library/Application Support/BraveSoftware/Brave-Browser/NativeMessagingHosts/com.laqta.nmh.json",
                "/Users/me/Library/Application Support/Vivaldi/NativeMessagingHosts/com.laqta.nmh.json",
                "/Users/me/Library/Application Support/Mozilla/NativeMessagingHosts/com.laqta.nmh.json",
            ]
            .map(PathBuf::from)
        );
    }
}
