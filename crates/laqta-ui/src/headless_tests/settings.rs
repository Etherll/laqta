//! The settings window's path rows: Browse asks the `Prompt` port for a folder.

use std::path::PathBuf;
use std::sync::Arc;

use gpui::{Modifiers, TestAppContext, VisualTestContext};
use laqta_ports::fakes::FakePrompt;

use super::{QueuedSpawner, install, services};

#[gpui::test]
fn browse_asks_the_folder_picker(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let prompt = Arc::new(FakePrompt::default());
    prompt.folders.lock().unwrap().push_back(Ok(PathBuf::from("/picked/Shots")));
    let mut ui = services(QueuedSpawner::default(), dir.path());
    ui.prompt = prompt.clone();
    install(cx, ui);
    cx.update(crate::settings_window::open);
    let window = *cx.windows().last().expect("the settings window");
    let mut vcx = VisualTestContext::from_window(window, cx);
    vcx.update(|window, cx| window.draw(cx).clear(cx));
    vcx.run_until_parked();

    let bounds = vcx.debug_bounds("dir-browse").expect("the Browse button of the screenshots folder");
    vcx.simulate_click(bounds.center(), Modifiers::default());
    vcx.run_until_parked();

    assert!(prompt.folders.lock().unwrap().is_empty(), "Browse asked the port for a folder");
}

/// Opens the settings window, with the app's first-run settings changed by `tweak` as the
/// defaults, and draws it once.
fn open_with_defaults(cx: &mut TestAppContext, tweak: impl FnOnce(&mut laqta_domain::Settings)) -> (VisualTestContext, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let mut defaults = laqta_domain::Settings::default_for(dir.path().to_path_buf());
    tweak(&mut defaults);
    let mut ui = services(QueuedSpawner::default(), dir.path());
    ui.default_settings = Arc::new(move || defaults.clone());
    install(cx, ui);
    cx.update(crate::settings_window::open);
    let window = *cx.windows().last().expect("the settings window");
    let mut vcx = VisualTestContext::from_window(window, cx);
    vcx.update(|window, cx| window.draw(cx).clear(cx));
    vcx.run_until_parked();
    (vcx, dir)
}

fn draw(vcx: &mut VisualTestContext) {
    vcx.update(|window, cx| window.draw(cx).clear(cx));
    vcx.run_until_parked();
}

#[gpui::test]
fn a_changed_switch_offers_its_reset_and_the_page_reset(cx: &mut TestAppContext) {
    // The app's settings keep history on; these defaults have it off, so the row differs.
    let (mut vcx, _dir) = open_with_defaults(cx, |d| d.history.enabled = false);
    assert!(vcx.debug_bounds("page-reset").is_some(), "General differs from its defaults");
    let reset = vcx.debug_bounds("history-reset").expect("the history row's reset button");

    vcx.simulate_click(reset.center(), Modifiers::default());
    draw(&mut vcx);

    assert!(vcx.debug_bounds("history-reset").is_none(), "the row is back at its default");
}

#[gpui::test]
fn closing_asks_about_unsaved_changes_only(cx: &mut TestAppContext) {
    let (mut vcx, _dir) = open_with_defaults(cx, |d| d.history.enabled = false);
    let window = vcx.update(|window, _| window.window_handle());
    assert!(vcx.simulate_close(), "nothing to lose, so it closes");
    assert!(!vcx.has_pending_prompt());

    let reset = vcx.debug_bounds("history-reset").expect("the history row's reset button");
    vcx.simulate_click(reset.center(), Modifiers::default());
    draw(&mut vcx);
    assert!(!vcx.simulate_close(), "the change holds the window open");
    vcx.run_until_parked();
    vcx.simulate_prompt_answer("Cancel");
    vcx.run_until_parked();
    assert!(vcx.windows().contains(&window), "Cancel keeps the settings open");

    assert!(!vcx.simulate_close());
    vcx.run_until_parked();
    vcx.simulate_prompt_answer("Save");
    vcx.run_until_parked();
    assert!(!vcx.windows().contains(&window), "Save closes it");
}

#[gpui::test]
fn settings_at_their_defaults_show_no_reset(cx: &mut TestAppContext) {
    let (mut vcx, _dir) = open_with_defaults(cx, |_| {});
    draw(&mut vcx);
    for id in ["page-reset", "history-reset", "toast-ms-reset", "toast-pos-reset", "theme-reset", "dir-browse-reset"] {
        assert!(vcx.debug_bounds(id).is_none(), "{id} shows at the defaults");
    }
}

#[gpui::test]
fn a_changed_field_and_choice_offer_their_resets(cx: &mut TestAppContext) {
    use laqta_domain::settings::Theme;
    // Both rows are near the top of the page, so their buttons are inside the test window on every
    // platform (the window's size is the platform's default).
    let (mut vcx, _dir) = open_with_defaults(cx, |d| {
        d.screenshots_dir = d.screenshots_dir.join("elsewhere");
        d.theme = if d.theme == Theme::Dark { Theme::Light } else { Theme::Dark };
    });
    draw(&mut vcx);
    let choice = vcx.debug_bounds("theme-reset").expect("the theme choice's reset button");
    vcx.simulate_click(choice.center(), Modifiers::default());
    draw(&mut vcx);
    assert!(vcx.debug_bounds("theme-reset").is_none(), "the choice is back at its default");

    let field = vcx.debug_bounds("dir-browse-reset").expect("the folder field's reset button");
    vcx.simulate_click(field.center(), Modifiers::default());
    draw(&mut vcx);
    assert!(vcx.debug_bounds("dir-browse-reset").is_none(), "the field shows its default text");
}

/// On a platform whose window can't see some keys (Windows: Print Screen, media keys), recording a
/// shortcut also starts the system key hook, and a chord from the hook ends the recording.
#[gpui::test]
fn a_chord_from_the_key_hook_ends_the_recording(cx: &mut TestAppContext) {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    use laqta_domain::{Key, KeyChord, Modifiers as Mods};
    use laqta_ports::{ChordCallback, KeyRecording};

    struct Stopped(Arc<AtomicBool>);
    impl Drop for Stopped {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let sink: Arc<Mutex<Option<ChordCallback>>> = Arc::default();
    let stopped = Arc::new(AtomicBool::new(false));
    let mut ui = services(QueuedSpawner::default(), dir.path());
    ui.record_keys = Some({
        let (sink, stopped) = (sink.clone(), stopped.clone());
        Arc::new(move |on_chord| {
            *sink.lock().unwrap() = Some(on_chord);
            Some(KeyRecording::new(Stopped(stopped.clone())))
        })
    });
    install(cx, ui);
    cx.update(crate::settings_window::open);
    let window = *cx.windows().last().expect("the settings window");
    let mut vcx = VisualTestContext::from_window(window, cx);
    draw(&mut vcx);
    let nav = vcx.debug_bounds("nav-Shortcuts").expect("the Shortcuts page in the sidebar");
    vcx.simulate_click(nav.center(), Modifiers::default());
    draw(&mut vcx);
    let chip = vcx.debug_bounds("wf-key-0").expect("the first shortcut's key");
    vcx.simulate_click(chip.center(), Modifiers::default());
    draw(&mut vcx);

    let on_chord = sink.lock().unwrap().clone().expect("recording started the key hook");
    on_chord(KeyChord { modifiers: Mods::CTRL, key: Key::PrintScreen });
    draw(&mut vcx);
    assert!(stopped.load(Ordering::SeqCst), "the recorded chord ended the recording and its hook");
}

/// Switching to another app in the middle of a recording gives the global shortcuts back.
#[gpui::test]
fn leaving_the_window_ends_the_shortcut_recording(cx: &mut TestAppContext) {
    use std::sync::atomic::{AtomicBool, Ordering};

    let dir = tempfile::tempdir().unwrap();
    let held = Arc::new(AtomicBool::new(false));
    let mut ui = services(QueuedSpawner::default(), dir.path());
    ui.hold_hotkeys = Arc::new({
        let held = held.clone();
        move |hold| held.store(hold, Ordering::SeqCst)
    });
    install(cx, ui);
    cx.update(crate::settings_window::open);
    let window = *cx.windows().last().expect("the settings window");
    let mut vcx = VisualTestContext::from_window(window, cx);
    vcx.update(|window, _| window.activate_window());
    draw(&mut vcx);
    let nav = vcx.debug_bounds("nav-Shortcuts").expect("the Shortcuts page in the sidebar");
    vcx.simulate_click(nav.center(), Modifiers::default());
    draw(&mut vcx);
    let chip = vcx.debug_bounds("wf-key-0").expect("the first shortcut's key");
    vcx.simulate_click(chip.center(), Modifiers::default());
    draw(&mut vcx);
    assert!(held.load(Ordering::SeqCst), "shortcuts are off while recording");

    vcx.deactivate_window();
    vcx.run_until_parked();
    assert!(!held.load(Ordering::SeqCst));
}

/// A shortcut with its own copy of a page's settings is named under that page's header, since
/// changes on the page don't reach it (ADR 008).
#[gpui::test]
fn a_page_names_the_shortcuts_that_override_it(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let ui = services(QueuedSpawner::default(), dir.path());
    let mut settings = ui.app.settings();
    let mut general = settings.defaults.general.clone();
    general.toast.duration_ms += 1000;
    settings.workflows[1].patch.general = Some(general);
    ui.app.set_settings(settings);
    install(cx, ui);
    cx.update(crate::settings_window::open);
    let window = *cx.windows().last().expect("the settings window");
    let mut vcx = VisualTestContext::from_window(window, cx);
    draw(&mut vcx);
    assert!(vcx.debug_bounds("override-note").is_some(), "General names the overriding shortcut");
}

#[gpui::test]
fn a_page_with_no_overrides_has_no_note(cx: &mut TestAppContext) {
    let (mut vcx, _dir) = open_with_defaults(cx, |_| {});
    draw(&mut vcx);
    assert!(vcx.debug_bounds("override-note").is_none());
}

/// The Recording page draws for every format and kind of quality, and shows only the fields they use.
#[gpui::test]
fn the_recording_page_draws_for_every_format_and_quality(cx: &mut TestAppContext) {
    use laqta_domain::record::{Quality, QualityLevel, VideoCodec};
    let qualities = [Quality::Level(QualityLevel::High), Quality::Crf(20), Quality::Default, Quality::Bitrate(4000)];
    for codec in VideoCodec::ALL {
        for quality in qualities {
            let dir = tempfile::tempdir().unwrap();
            let mut settings = laqta_domain::Settings::default_for(dir.path().to_path_buf());
            let r = &mut settings.defaults.recording;
            if codec.is_animation() {
                r.gif_codec = codec;
            } else {
                r.codec = codec;
            }
            r.quality = quality;
            let ui = services(QueuedSpawner::default(), dir.path());
            ui.app.set_settings(settings);
            install(cx, ui);
            cx.update(crate::settings_window::open);
            let window = *cx.windows().last().expect("the settings window");
            let mut vcx = VisualTestContext::from_window(window, cx);
            draw(&mut vcx);
            let nav = vcx.debug_bounds("nav-Recording").expect("the Recording page's entry");
            vcx.simulate_click(nav.center(), Modifiers::default());
            draw(&mut vcx);
            // Each is off its default, so a row that shows has its reset button.
            for (id, shown) in [
                ("rec-quality-reset", true),
                ("rec-crf-reset", quality == Quality::Crf(20)),
                ("rec-bitrate-reset", quality == Quality::Bitrate(4000)),
            ] {
                assert_eq!(vcx.debug_bounds(id).is_some(), shown, "{id} with {codec:?} {quality:?}");
            }
            vcx.update(|window, _| window.remove_window());
            vcx.run_until_parked();
        }
    }
}

/// Removing an account keeps what was typed in the others: their fields are made again from the draft.
#[gpui::test]
fn removing_an_account_keeps_the_text_typed_in_another(cx: &mut TestAppContext) {
    use laqta_domain::hosts::{HostAccount, HostKind};
    let dir = tempfile::tempdir().unwrap();
    let mut ui = services(QueuedSpawner::default(), dir.path());
    let saved = Arc::new(std::sync::Mutex::new(Vec::new()));
    ui.save_settings = {
        let saved = saved.clone();
        Arc::new(move |settings| {
            *saved.lock().unwrap() = settings.hosts;
            Ok(())
        })
    };
    let mut settings = ui.app.settings();
    settings.hosts = vec![HostAccount::new(HostKind::Imgur), HostAccount::new(HostKind::SharedFolder)];
    ui.app.set_settings(settings);
    install(cx, ui);
    cx.update(crate::settings_window::open);
    let window = *cx.windows().last().expect("the settings window");
    let mut vcx = VisualTestContext::from_window(window, cx);
    // Tall enough to show the accounts, below everything else on the page.
    vcx.simulate_resize(gpui::size(gpui::px(1100.), gpui::px(3000.)));
    draw(&mut vcx);
    let nav = vcx.debug_bounds("nav-Uploads").expect("the Uploads page's entry");
    vcx.simulate_click(nav.center(), Modifiers::default());
    draw(&mut vcx);
    let row = vcx.debug_bounds("host-shared-folder-directory").expect("the folder field");
    vcx.simulate_click(gpui::point(row.right() - gpui::px(60.), row.center().y), Modifiers::default());
    vcx.simulate_input("/mnt/shots");
    draw(&mut vcx);

    let remove = vcx.debug_bounds("host-rm-0").expect("Imgur's Remove button");
    vcx.simulate_click(remove.center(), Modifiers::default());
    draw(&mut vcx);
    assert!(vcx.debug_bounds("host-rm-1").is_none(), "one account is left");
    let save = vcx.debug_bounds("save").expect("the Save button");
    vcx.simulate_click(save.center(), Modifiers::default());
    draw(&mut vcx);

    let hosts = saved.lock().unwrap().clone();
    assert_eq!(hosts.len(), 1);
    assert_eq!(hosts[0].get("directory"), "/mnt/shots");
}

/// A password typed in an account that is then removed never reaches the keyring, and one typed in
/// another account is kept until Save stores it.
#[gpui::test]
fn a_removed_account_stores_no_password(cx: &mut TestAppContext) {
    use laqta_domain::hosts::{HostAccount, HostKind};
    let dir = tempfile::tempdir().unwrap();
    let mut ui = services(QueuedSpawner::default(), dir.path());
    let secrets = Arc::new(laqta_ports::fakes::FakeSecretStore::default());
    ui.secrets = secrets.clone();
    ui.save_settings = Arc::new(|_| Ok(()));
    let mut settings = ui.app.settings();
    settings.hosts = vec![HostAccount::new(HostKind::Ftp), HostAccount::new(HostKind::Sftp)];
    ui.app.set_settings(settings);
    install(cx, ui);
    cx.update(crate::settings_window::open);
    let window = *cx.windows().last().expect("the settings window");
    let mut vcx = VisualTestContext::from_window(window, cx);
    vcx.simulate_resize(gpui::size(gpui::px(1100.), gpui::px(4000.)));
    draw(&mut vcx);
    let nav = vcx.debug_bounds("nav-Uploads").expect("the Uploads page's entry");
    vcx.simulate_click(nav.center(), Modifiers::default());
    draw(&mut vcx);
    for (selector, text) in [("host-ftp-password", "ftp-pw"), ("host-sftp-password", "sftp-pw")] {
        let row = vcx.debug_bounds(selector).expect("a password field");
        vcx.simulate_click(gpui::point(row.right() - gpui::px(60.), row.center().y), Modifiers::default());
        vcx.simulate_input(text);
        draw(&mut vcx);
    }

    let remove = vcx.debug_bounds("host-rm-0").expect("FTP's Remove button");
    vcx.simulate_click(remove.center(), Modifiers::default());
    draw(&mut vcx);
    assert!(secrets.secrets.lock().unwrap().is_empty(), "nothing is stored before Save");
    let save = vcx.debug_bounds("save").expect("the Save button");
    vcx.simulate_click(save.center(), Modifiers::default());
    draw(&mut vcx);

    let stored = secrets.secrets.lock().unwrap().clone();
    assert_eq!(stored.get("laqta/sftp/password").map(String::as_str), Some("sftp-pw"));
    assert!(!stored.contains_key("laqta/ftp/password"), "the removed account's password is gone with it");
}

/// Start saves the page first, so a page that can't be saved starts nothing.
#[gpui::test]
fn timed_capture_does_not_start_on_settings_that_were_not_saved(cx: &mut TestAppContext) {
    use std::sync::atomic::{AtomicBool, Ordering};

    let dir = tempfile::tempdir().unwrap();
    let mut ui = services(QueuedSpawner::default(), dir.path());
    let (fails, started) = (Arc::new(AtomicBool::new(true)), Arc::new(AtomicBool::new(false)));
    ui.save_settings = Arc::new({
        let fails = fails.clone();
        move |_| if fails.load(Ordering::SeqCst) { Err("the disk is full".into()) } else { Ok(()) }
    });
    ui.dispatch = Arc::new({
        let started = started.clone();
        move |_| started.store(true, Ordering::SeqCst)
    });
    install(cx, ui);
    cx.update(crate::settings_window::open);
    let window = *cx.windows().last().expect("the settings window");
    let mut vcx = VisualTestContext::from_window(window, cx);
    vcx.simulate_resize(gpui::size(gpui::px(1100.), gpui::px(3000.)));
    draw(&mut vcx);
    let nav = vcx.debug_bounds("nav-Automation").expect("the Automation page's entry");
    vcx.simulate_click(nav.center(), Modifiers::default());
    draw(&mut vcx);
    for (failing, starts) in [(true, false), (false, true)] {
        fails.store(failing, Ordering::SeqCst);
        let start = vcx.debug_bounds("auto-toggle").expect("the Start button");
        vcx.simulate_click(start.center(), Modifiers::default());
        draw(&mut vcx);
        assert_eq!(started.load(Ordering::SeqCst), starts);
    }
}
