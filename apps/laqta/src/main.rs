// A GUI program on Windows: no console window opens with it (see `attach_parent_console`).
#![cfg_attr(windows, windows_subsystem = "windows")]
//! Composition root (ARCHITECTURE §2.5): parses the CLI, claims the single instance,
//! builds the runtime and ports, wires every entry point to `App::dispatch`, and runs GPUI.

mod blocking_pool;
mod cli;
mod cloud;
mod event_log;
mod fonts;
mod imports;
mod local_models;
mod logging;
mod media;
mod models;
mod name_counter;
mod notifier;
mod ocr;
mod recover;
mod requests;
mod spawner;
mod stubs;
mod updates;
mod uploads;
mod wiring;

use std::process::ExitCode;

fn main() -> ExitCode {
    append_packaged_tools_to_path();
    #[cfg(windows)]
    laqta_platform_windows::attach_parent_console();
    // The Windows installer (Velopack) runs the app with `--veloapp-install`, `--veloapp-updated`,
    // `--veloapp-obsolete` or `--veloapp-uninstall` and expects it to exit at once.
    if let Some(hook) = arguments().next().filter(|a| a.starts_with("--veloapp-")) {
        // On uninstall, remove the sign-in entry, the Explorer menu items and the browser host
        // registration, which all point at files the installer is about to delete.
        #[cfg(windows)]
        if hook == "--veloapp-uninstall" {
            let ports = laqta_platform_windows::ports();
            if let Err(e) = ports.autostart.set_enabled(false, std::path::Path::new("")) {
                eprintln!("laqta: {e}");
            }
            if let Err(e) = ports.integration.uninstall() {
                eprintln!("laqta: {e}");
            }
            if let Err(e) = laqta_platform_windows::remove_native_messaging() {
                eprintln!("laqta: {e}");
            }
            if let Err(e) = laqta_platform_windows::restore_print_screen_for_snipping() {
                eprintln!("laqta: {e}");
            }
        }
        let _ = hook;
        return ExitCode::SUCCESS;
    }
    let args = match cli::parse(arguments()) {
        Ok(cli::Command::Version) => {
            println!("laqta {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        Ok(cli::Command::Run(args)) => args,
        Err(msg) => {
            eprintln!("laqta: {msg}\n{}", cli::USAGE);
            return ExitCode::from(2);
        }
    };

    if args.startup_delay_secs > 0 {
        std::thread::sleep(std::time::Duration::from_secs(args.startup_delay_secs as u64));
    }
    // The pipe grants the current user (see `laqta_ipc::claim_for_user`), so a copy started without
    // administrator rights can still hand its request to one started with them.
    #[cfg(windows)]
    let user_sid = laqta_platform_windows::elevation::current_user_sid();
    #[cfg(not(windows))]
    let user_sid: Option<String> = None;
    let claim_instance = || if args.multi { None } else { Some(laqta_ipc::claim_for_user(user_sid.as_deref())) };
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut claim = claim_instance();
    // The copy that asked for administrator rights may still hold the endpoint for a moment while it
    // exits; the elevated copy waits for it instead of taking it for a running Laqta and quitting.
    #[cfg(windows)]
    if args.relaunched {
        for _ in 0..25 {
            if !matches!(claim, Some(Ok(laqta_ipc::Claim::Secondary(_)))) {
                break;
            }
            drop(claim.take());
            std::thread::sleep(std::time::Duration::from_millis(200));
            claim = claim_instance();
        }
    }
    // Only the copy that would serve the instance asks for administrator rights; one that forwards
    // its request to a running copy does not, so a shortcut or `--action` call raises no prompt.
    #[cfg(windows)]
    let mut elevation_note = None;
    // A staged backup lands first, so a run-as-administrator setting it brings is read below. Only the
    // copy that serves the instance applies it: a running copy has the files open, and a `-multi` copy
    // runs beside one.
    #[cfg(windows)]
    if matches!(claim, Some(Ok(laqta_ipc::Claim::Primary(_)))) {
        wiring::apply_staged_import(&args);
    }
    // A start that opens files or URLs keeps the user's rights: an elevated copy takes none from its
    // command line (another program may have written it), so it would drop them. The next plain start
    // asks for administrator rights.
    #[cfg(windows)]
    let opens_files = !args.import_uploaders.is_empty()
        || !args.import_effects.is_empty()
        || args.requests.iter().any(|request| !requests::allowed_when_elevated(request));
    #[cfg(windows)]
    if opens_files && should_run_as_admin(&args) {
        elevation_note = Some("this start opens files, so it runs without administrator rights".to_owned());
    }
    #[cfg(windows)]
    if !opens_files && matches!(claim, None | Some(Ok(laqta_ipc::Claim::Primary(_)))) && should_run_as_admin(&args) {
        // Let go of the endpoint first, so the elevated copy can claim it.
        drop(claim.take());
        let mut forward = without_startup_delay(arguments().collect());
        // Marks the elevated copy, so a copy that still reads as not elevated can't prompt again and again.
        forward.push("-Elevated".to_owned());
        match laqta_platform_windows::elevation::relaunch_elevated(&forward) {
            Ok(true) => return ExitCode::SUCCESS,
            Ok(false) => elevation_note = Some("administrator rights were declined; running without them".to_owned()),
            Err(e) => elevation_note = Some(format!("cannot start with administrator rights: {e}; running without them")),
        }
        claim = claim_instance();
    }
    let server = match claim {
        None => None,
        Some(Ok(laqta_ipc::Claim::Primary(server))) => Some(server),
        Some(Ok(laqta_ipc::Claim::Secondary(mut client))) => {
            // The running instance resolves paths against its own working directory, so make them absolute here.
            let absolute = |p: &std::path::PathBuf| std::path::absolute(p).unwrap_or_else(|_| p.clone());
            let mut forward: Vec<laqta_ipc::Request> =
                args.import_uploaders.iter().chain(&args.import_effects).map(|p| laqta_ipc::Request::Upload(absolute(p))).collect();
            forward.extend(args.requests.iter().map(|r| match r {
                laqta_ipc::Request::Upload(p) => laqta_ipc::Request::Upload(absolute(p)),
                laqta_ipc::Request::UploadMany(p) => laqta_ipc::Request::UploadMany(p.iter().map(absolute).collect()),
                laqta_ipc::Request::ActionFile(a, p) => laqta_ipc::Request::ActionFile(*a, absolute(p)),
                laqta_ipc::Request::UploadWith { workflow, path } => {
                    laqta_ipc::Request::UploadWith { workflow: workflow.clone(), path: absolute(path) }
                }
                other => other.clone(),
            }));
            if forward.is_empty() {
                println!("Laqta is already running");
                // Starting it again from the desktop asks for the window, as clicking the tray icon does. A
                // sign-in start (`-silent`) asks for nothing.
                if args.silent || args.autoclose {
                    return ExitCode::SUCCESS;
                }
                forward.push(laqta_ipc::Request::Action(laqta_domain::Action::OpenMainWindow));
            }
            let mut code = ExitCode::SUCCESS;
            for request in &requests::grouped(forward) {
                // One that fails doesn't hold back the rest.
                let mut sent = client.send_request(request);
                // A Laqta from before `uploads` refuses it as malformed: it takes the files one at a time.
                if let (Err(e), laqta_ipc::Request::UploadMany(paths)) = (&sent, request)
                    && e.contains("malformed request")
                {
                    // Each file on its own: one that fails doesn't hold back the rest either.
                    sent = Ok(());
                    for path in paths {
                        if let Err(e) = client.send_request(&laqta_ipc::Request::Upload(path.clone())) {
                            eprintln!("laqta: {}: {e}", path.display());
                            code = ExitCode::from(1);
                        }
                    }
                }
                if let Err(e) = sent {
                    eprintln!("laqta: {e}");
                    code = ExitCode::from(1);
                }
            }
            return code;
        }
        Some(Err(e)) => {
            eprintln!("laqta: cannot claim the single-instance endpoint: {e}");
            return ExitCode::from(1);
        }
    };

    let log_guard = logging::init(Some(log_dir(&args)));
    // A sandbox's folder goes at exit, its log among it.
    let sandbox = args.sandbox.then(|| wiring::data_dir(&args));
    #[cfg(windows)]
    if let Some(note) = elevation_note {
        tracing::warn!("{note}");
    }
    let code = match wiring::run(server, args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            tracing::error!("{msg}");
            eprintln!("laqta: {msg}");
            ExitCode::from(1)
        }
    };
    // The log file is closed first: Windows removes no folder with an open file in it.
    drop(log_guard);
    if let Some(dir) = sandbox {
        remove_sandbox(&dir);
    }
    code
}

/// Removes the sandbox's folder. A file still being closed holds it up on Windows, so it is tried a few times.
fn remove_sandbox(dir: &std::path::Path) {
    let mut tries = 0;
    loop {
        match std::fs::remove_dir_all(dir) {
            Ok(()) => return,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(_) if tries < 10 => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            Err(e) => {
                eprintln!("laqta: the sandbox folder {} was not removed: {e}", dir.display());
                return;
            }
        }
    }
}

/// The log folder: `logs` in the folder this copy keeps its data in, so a portable or sandboxed copy
/// keeps its logs with its data.
fn log_dir(args: &cli::Args) -> std::path::PathBuf {
    wiring::data_dir(args).join("logs")
}

/// Whether the settings ask for administrator rights that this process lacks. The settings are not
/// loaded yet, and loading them is the work this check comes before, so the file is read here. A
/// `-sandbox` run starts from defaults, so it never asks.
#[cfg(windows)]
fn should_run_as_admin(args: &cli::Args) -> bool {
    if args.sandbox || args.relaunched || laqta_platform_windows::elevation::is_elevated() {
        return false;
    }
    wiring::load_settings(&laqta_library::SettingsStore::new(wiring::data_dir(args))).run_as_admin
}

/// The arguments. Bytes that aren't text are replaced: such a file isn't found, but Laqta starts.
pub(crate) fn arguments() -> impl Iterator<Item = String> {
    std::env::args_os().skip(1).map(|arg| arg.to_string_lossy().into_owned())
}

/// The command line without `-StartupDelay <seconds>`: this copy already waited, and the elevated
/// one should not wait again.
#[cfg(any(windows, test))]
pub(crate) fn without_startup_delay(args: Vec<String>) -> Vec<String> {
    let mut kept = Vec::with_capacity(args.len());
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        if matches!(arg.to_ascii_lowercase().as_str(), "-startupdelay" | "--startup-delay") {
            args.next();
        } else {
            kept.push(arg);
        }
    }
    kept
}

/// Appends the folders of helper programs (FFmpeg, `pactl`) that a distribution package named at
/// build time in `LAQTA_TOOLS_PATH` to `PATH`, after the user's own folders, so a copy the user
/// installed still wins. It is built in rather than set by a wrapper script because the desktop
/// entries start `current_exe`, which under a wrapper is the unwrapped program.
fn append_packaged_tools_to_path() {
    let Some(tools) = option_env!("LAQTA_TOOLS_PATH").filter(|tools| !tools.is_empty()) else { return };
    let current = std::env::var_os("PATH").unwrap_or_default();
    let dirs = std::env::split_paths(&current).chain(std::env::split_paths(tools));
    if let Ok(path) = std::env::join_paths(dirs) {
        // SAFETY: called first thing in `main`, before any thread exists that could read the
        // environment concurrently.
        unsafe { std::env::set_var("PATH", path) };
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::{cli, log_dir, remove_sandbox, without_startup_delay};

    #[test]
    fn the_sandbox_folder_goes_with_its_log_and_a_missing_one_is_fine() {
        let dir = tempfile::tempdir().unwrap();
        let sandbox = dir.path().join("laqta-sandbox-1");
        std::fs::create_dir_all(sandbox.join("logs")).unwrap();
        std::fs::write(sandbox.join("logs").join("laqta.log"), "last lines").unwrap();
        remove_sandbox(&sandbox);
        assert!(!sandbox.exists());
        remove_sandbox(&sandbox);
    }

    #[test]
    fn the_elevated_copy_does_not_wait_again() {
        let args = |list: &[&str]| list.iter().map(|a| (*a).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            without_startup_delay(args(&["-silent", "-StartupDelay", "30", "--action", "open-settings"])),
            args(&["-silent", "--action", "open-settings"])
        );
        assert_eq!(without_startup_delay(args(&["--startup-delay", "5"])), args(&[]));
        assert_eq!(without_startup_delay(args(&["-silent"])), args(&["-silent"]));
    }

    #[test]
    fn logs_go_where_the_data_goes() {
        let exe = std::env::current_exe().unwrap();
        let portable = cli::Args { portable: true, ..Default::default() };
        assert!(log_dir(&portable).starts_with(exe.parent().unwrap().join("LaqtaData")));
        let sandbox = cli::Args { sandbox: true, ..Default::default() };
        assert!(log_dir(&sandbox).starts_with(std::env::temp_dir()));
        assert_eq!(log_dir(&cli::Args::default()), dirs::data_local_dir().unwrap().join("Laqta").join("logs"));
    }
}
