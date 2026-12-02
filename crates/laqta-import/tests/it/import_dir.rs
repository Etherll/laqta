#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};

use laqta_domain::action::Action;
use laqta_domain::hosts::{HostAccount, HostKind};
use laqta_domain::image::ImageFormat;
use laqta_domain::workflow::{AfterCaptureTasks, AfterUploadTasks, FileExistsAction};
use laqta_domain::{Key, KeyChord, Modifiers, Settings};
use laqta_import::{ImportError, ImportResult, import_dir};

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn base() -> Settings {
    Settings::default_for(PathBuf::from("/pictures"))
}

fn imported() -> ImportResult {
    import_dir(&fixtures(), base()).unwrap()
}

#[test]
fn hotkeys_become_workflows_with_actions_and_chords() {
    let result = imported();
    let workflows = &result.settings.workflows;
    assert_eq!(workflows.len(), 5);

    let actions: Vec<Action> = workflows.iter().map(|workflow| workflow.action).collect();
    assert_eq!(actions, vec![Action::PrintScreen, Action::RectangleRegion, Action::ActiveWindow, Action::ScreenRecorderGif, Action::Ocr]);

    let chords: Vec<Option<KeyChord>> = workflows.iter().map(|workflow| workflow.hotkey).collect();
    assert_eq!(
        chords,
        vec![
            Some(KeyChord::new(Modifiers::empty(), Key::PrintScreen)),
            Some(KeyChord::new(Modifiers::CTRL, Key::PrintScreen)),
            Some(KeyChord::new(Modifiers::ALT, Key::PrintScreen)),
            Some(KeyChord::new(Modifiers::CTRL | Modifiers::SHIFT, Key::Digit5)),
            Some(KeyChord::new(Modifiers::SUPER | Modifiers::CTRL | Modifiers::SHIFT, Key::S)),
        ]
    );

    let names: Vec<&str> = workflows.iter().map(|workflow| workflow.name.as_str()).collect();
    assert_eq!(names[0], "Capture entire screen");
    assert!(workflows.iter().all(|workflow| workflow.enabled));
    let ids: Vec<u32> = workflows.iter().map(|workflow| workflow.id.0).collect();
    assert_eq!(ids, vec![1, 2, 3, 4, 5]);
}

#[test]
fn sections_without_an_override_have_no_patch() {
    let result = imported();
    assert!(result.settings.workflows[0].patch.is_empty());
    assert!(result.settings.workflows[1].patch.is_empty());
    assert!(result.settings.workflows[4].patch.is_empty());
}

#[test]
fn use_default_false_becomes_a_patch_section() {
    let result = imported();
    let patch = &result.settings.workflows[2].patch;
    assert_eq!(patch.overridden_sections(), vec!["after_capture", "upload", "image", "naming"]);

    assert_eq!(
        patch.after_capture,
        Some(
            AfterCaptureTasks::COPY_IMAGE_TO_CLIPBOARD
                | AfterCaptureTasks::SHOW_BEFORE_UPLOAD_WINDOW
                | AfterCaptureTasks::UPLOAD_IMAGE_TO_HOST
        )
    );

    let image = patch.image.as_ref().unwrap();
    assert_eq!(image.format, ImageFormat::Jpeg);
    assert_eq!(image.jpeg_quality, 75);
    assert_eq!(image.auto_jpeg_above_bytes, None);
    assert_eq!(image.file_exists, FileExistsAction::Overwrite);

    let upload = patch.upload.as_ref().unwrap();
    assert_eq!(upload.image_destination, "custom:My host");
    assert_eq!(upload.text_destination, "sxcu:pastebin");
    assert_eq!(upload.file_destination, "ftp");
    assert_eq!(upload.url_shortener, "sxcu:is-gd");

    let naming = patch.naming.as_ref().unwrap();
    assert_eq!(naming.pattern, "%y%mo%d_%h%mi%s");
    assert_eq!(naming.window_pattern, "%pn_%y%mo%d_%h%mi%s");
}

#[test]
fn override_patch_resolves_against_the_effective_settings() {
    let result = imported();
    let effective = result.settings.task_settings(Some(result.settings.workflows[2].id));
    assert_eq!(effective.image.format, ImageFormat::Jpeg);
    assert_eq!(effective.upload.image_destination, "custom:My host");
    assert_eq!(effective.after_upload, AfterUploadTasks::COPY_URL_TO_CLIPBOARD | AfterUploadTasks::SHOW_QR_CODE);
}

#[test]
fn default_task_settings_are_mapped() {
    let result = imported();
    let defaults = &result.settings.defaults;
    assert_eq!(defaults.after_capture, AfterCaptureTasks::SAVE_IMAGE_TO_FILE | AfterCaptureTasks::COPY_IMAGE_TO_CLIPBOARD);
    assert_eq!(defaults.after_upload, AfterUploadTasks::COPY_URL_TO_CLIPBOARD | AfterUploadTasks::SHOW_QR_CODE);

    assert_eq!(defaults.upload.image_destination, "imgur");
    assert_eq!(defaults.upload.text_destination, "sxcu:pastebin");
    assert_eq!(defaults.upload.file_destination, "dropbox");
    assert_eq!(defaults.upload.url_shortener, "bitly");
    assert_eq!(defaults.upload.url_sharer, "tumblr");

    assert_eq!(defaults.image.format, ImageFormat::Png);
    assert_eq!(defaults.image.jpeg_quality, 90);
    assert_eq!(defaults.image.auto_jpeg_above_bytes, Some(2048 * 1024));
    assert_eq!(defaults.image.file_exists, FileExistsAction::AppendNumber);

    assert_eq!(defaults.capture.delay_ms, 500);
    assert!(defaults.capture.show_cursor);
    assert!(!defaults.capture.transparent_window);

    assert!(defaults.general.play_sound_after_capture);
    assert!(!defaults.general.play_sound_after_upload);

    assert_eq!(defaults.naming.pattern, "%y-%mo-%d_%h-%mi-%s");
    assert_eq!(defaults.naming.window_pattern, "%pn_%y-%mo-%d_%h-%mi-%s");
}

#[test]
fn application_settings_are_mapped() {
    let result = imported();
    if cfg!(windows) {
        assert_eq!(result.settings.screenshots_dir, PathBuf::from("D:\\Screenshots"));
    } else {
        assert!(result.settings.screenshots_dir.is_absolute(), "a Windows folder would keep the settings from being saved");
        assert!(result.warnings.iter().any(|w| w.contains("D:\\Screenshots")), "{:?}", result.warnings);
    }
    assert!(!result.settings.history.enabled);
}

#[test]
fn effect_presets_are_read_and_known_effects_kept() {
    let result = imported();
    assert_eq!(result.presets.len(), 1);
    let preset = &result.presets[0];
    assert_eq!(preset.name, "Warm");
    assert_eq!(preset.effects.len(), 2);
    assert_eq!(preset.effects[0].effect.name(), "Brightness");
    assert!(preset.effects[0].enabled);
    assert_eq!(preset.effects[1].effect.name(), "Sepia");
    assert!(!preset.effects[1].enabled);
    assert_eq!(result.settings.effect_presets, result.presets);
}

#[test]
fn custom_uploaders_hosts_and_secrets_are_mapped() {
    let result = imported();
    assert_eq!(result.custom_uploaders.len(), 1);
    let uploader: serde_json::Value = serde_json::from_str(&result.custom_uploaders[0]).unwrap();
    assert_eq!(uploader["Name"], "My host");
    assert_eq!(uploader["RequestURL"], "https://uploads.example.test/api/upload");

    let hosts = &result.settings.hosts;
    assert_eq!(hosts.iter().map(|host| host.kind).collect::<Vec<_>>(), vec![HostKind::Ftp, HostKind::S3, HostKind::Bitly]);

    let ftp = &hosts[0];
    assert_eq!(ftp.get("host"), "ftp.example.test");
    assert_eq!(ftp.get("port"), "21");
    assert_eq!(ftp.get("username"), "alice");
    assert_eq!(ftp.get("directory"), "shots");
    assert_eq!(ftp.get("url_base"), "https://files.example.test/shots");
    assert_eq!(ftp.get("tls"), "none");

    let s3 = &hosts[1];
    assert_eq!(s3.get("bucket"), "shots");
    assert_eq!(s3.get("region"), "eu-west-1");
    assert_eq!(s3.get("endpoint"), "s3.example.test");
    assert_eq!(s3.get("path_prefix"), "laqta/%y/");
    assert_eq!(s3.get("access_key_id"), "AKIAEXAMPLE");
    assert_eq!(s3.get("public_url_base"), "https://cdn.example.test");
    assert!(!s3.flag("use_path_style"));
    assert!(s3.flag("acl_public_read"));

    assert!(result.secrets.contains(&("laqta/ftp/password".to_owned(), "ftp-pass-plain".to_owned())));
    assert!(result.secrets.contains(&("laqta/bitly/access_token".to_owned(), "bitly-token-plain".to_owned())));
    assert_eq!(result.secrets.len(), 2, "the DPAPI-encrypted S3 secret must not be returned: {:?}", result.secrets);
}

#[test]
fn accounts_of_other_kinds_stay() {
    let mut before = base();
    let mut s3 = HostAccount::new(HostKind::S3);
    s3.values.insert("bucket".to_owned(), "mine".to_owned());
    before.hosts = vec![HostAccount::new(HostKind::Gist), s3];
    let result = import_dir(&fixtures(), before).unwrap();

    let kinds: Vec<HostKind> = result.settings.hosts.iter().map(|host| host.kind).collect();
    assert_eq!(kinds, [HostKind::Gist, HostKind::Ftp, HostKind::S3, HostKind::Bitly]);
    assert_eq!(result.settings.hosts[2].get("bucket"), "shots", "ShareX's account takes the place of the one of its kind");
}

#[test]
fn history_text_is_returned_verbatim() {
    let result = imported();
    let expected = std::fs::read_to_string(fixtures().join("History.json")).unwrap();
    assert_eq!(result.history_json.as_deref(), Some(expected.as_str()));
}

#[test]
fn unmappable_items_are_reported() {
    let result = imported();
    let warnings = result.warnings.join("\n");
    assert!(warnings.contains("SomeFutureEffect"), "{warnings}");
    assert!(warnings.contains("FTP account `Backup` skipped"), "{warnings}");
    assert!(warnings.contains("DPAPI"), "{warnings}");
    assert!(warnings.contains("the S3 secret access key"), "{warnings}");
}

#[test]
fn an_empty_folder_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let error = import_dir(dir.path(), base()).unwrap_err();
    assert!(matches!(error, ImportError::Invalid(_)), "{error}");
}

#[test]
fn bad_entries_are_skipped_and_reported() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("HotkeysConfig.json"),
        r#"{"Hotkeys": [
            {"HotkeyInfo": {"Hotkey": "Frob, Control"}, "TaskSettings": {"Job": "Ruler"}},
            {"HotkeyInfo": {"Hotkey": "F9"}, "TaskSettings": {"Job": "NoSuchTask"}},
            {"HotkeyInfo": {"Hotkey": "F10"}, "TaskSettings": {"Job": "Ruler"}},
            {"HotkeyInfo": {"Hotkey": "F10"}, "TaskSettings": {"Job": "Ruler"}}
        ]}"#,
    )
    .unwrap();
    let result = import_dir(dir.path(), base()).unwrap();
    assert_eq!(result.settings.workflows.len(), 3);
    assert_eq!(result.settings.workflows[0].hotkey, None);
    let warnings = result.warnings.join("\n");
    assert!(warnings.contains("Frob"), "{warnings}");
    assert!(warnings.contains("NoSuchTask"), "{warnings}");
    assert!(warnings.contains("F10") && warnings.contains("several tasks"), "{warnings}");
}

#[test]
fn a_byte_order_mark_is_ignored() {
    let dir = tempfile::tempdir().unwrap();
    let text = std::fs::read_to_string(fixtures().join("HotkeysConfig.json")).unwrap();
    std::fs::write(dir.path().join("HotkeysConfig.json"), format!("\u{feff}{text}")).unwrap();
    let result = import_dir(dir.path(), base()).unwrap();
    assert_eq!(result.settings.workflows.len(), 5);
}

#[test]
fn a_malformed_file_names_itself() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("ApplicationConfig.json"), "{ not json").unwrap();
    let error = import_dir(dir.path(), base()).unwrap_err();
    assert!(error.to_string().contains("ApplicationConfig.json"), "{error}");
}

#[test]
fn ftps_tls_mode_and_sftp_key_path_come_from_the_account() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("UploadersConfig.json"),
        r#"{"FTPAccountList": [
            {"Name": "Secure", "Protocol": "FTPS", "Host": "ftps.example.test", "Port": 990, "Username": "carol", "IsActive": true,
             "Password": "", "FTPSEncryption": "Implicit", "SubFolderPath": "", "HttpHomePath": "", "Keypath": ""},
            {"Name": "Keys", "Protocol": "SFTP", "Host": "sftp.example.test", "Port": 22, "Username": "dave",
             "Password": "", "Passphrase": "open sesame", "SubFolderPath": "up", "HttpHomePath": "", "Keypath": "/keys/id_ed25519"}
        ]}"#,
    )
    .unwrap();
    let result = import_dir(dir.path(), base()).unwrap();

    let ftp = result.settings.hosts.iter().find(|host| host.kind == HostKind::Ftp).unwrap();
    assert_eq!(ftp.get("host"), "ftps.example.test");
    assert_eq!(ftp.get("tls"), "implicit");
    assert!(ftp.flag("active"));

    let sftp = result.settings.hosts.iter().find(|host| host.kind == HostKind::Sftp).unwrap();
    assert_eq!(sftp.get("key_path"), "/keys/id_ed25519");
    assert_eq!(sftp.get("directory"), "up");

    // Empty passwords are not secrets.
    assert_eq!(result.secrets, [("laqta/sftp/key_passphrase".to_owned(), "open sesame".to_owned())]);
}

/// Each destination kind uploads with the FTP account its own `FTPSelected*` index points at.
#[test]
fn sftp_is_chosen_per_destination_kind() {
    let upload = |uploaders: &str, app: &str| {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("UploadersConfig.json"), uploaders).unwrap();
        std::fs::write(dir.path().join("ApplicationConfig.json"), app).unwrap();
        import_dir(dir.path(), base()).unwrap().settings.defaults.upload
    };
    let destinations = |image: &str, text: &str, file: &str| {
        format!(r#"{{"DefaultTaskSettings": {{"ImageDestination": "{image}", "TextDestination": "{text}", "FileDestination": "{file}"}}}}"#)
    };
    let two = r#"{"FTPSelectedImage": 0, "FTPSelectedText": 0, "FTPSelectedFile": 1, "FTPAccountList": [
        {"Name": "a", "Protocol": "FTP", "Host": "a.example"}, {"Name": "b", "Protocol": "SFTP", "Host": "b.example"}]}"#;

    let mixed = upload(two, &destinations("FTP", "FTP", "FTP"));
    assert_eq!(mixed.image_destination, "ftp");
    assert_eq!(mixed.text_destination, "ftp");
    assert_eq!(mixed.file_destination, "sftp");

    let follows_file = upload(two, &destinations("FileUploader", "FTP", "FTP"));
    assert_eq!(follows_file.image_destination, "sftp");

    let one = r#"{"FTPAccountList": [{"Name": "b", "Protocol": "SFTP", "Host": "b.example"}]}"#;
    let unset = upload(one, &destinations("FTP", "FTP", "FTP"));
    assert_eq!(
        [unset.image_destination, unset.text_destination, unset.file_destination],
        ["sftp".to_owned(), "sftp".to_owned(), "sftp".to_owned()]
    );
}

/// ShareX's links: `FTPAccount.GetUriPath`.
#[test]
fn an_ftp_accounts_links_start_as_in_sharex() {
    let link = |account: &str| {
        let dir = tempfile::tempdir().unwrap();
        let json = format!(r#"{{"FTPAccountList": [{{"Name": "A", "Host": "ftp.example.test", {account}}}]}}"#);
        std::fs::write(dir.path().join("UploadersConfig.json"), json).unwrap();
        let hosts = import_dir(dir.path(), base()).unwrap().settings.hosts;
        let ftp = hosts.iter().find(|host| host.kind == HostKind::Ftp).unwrap();
        (ftp.get("url_base").to_owned(), ftp.get("directory").to_owned())
    };
    let folder = "/shots/%y/".to_owned();
    assert_eq!(link(r#""SubFolderPath": "/shots/%y/""#), ("http://example.test/shots/%y".to_owned(), folder.clone()));
    assert_eq!(
        link(r#""SubFolderPath": "/shots/%y/", "HttpHomePath": "%host/files/", "BrowserProtocol": "https""#),
        ("https://ftp.example.test/files/shots/%y".to_owned(), folder.clone())
    );
    assert_eq!(
        link(r#""SubFolderPath": "/shots/%y/", "HttpHomePath": "cdn.test", "HttpHomePathAutoAddSubFolderPath": false"#),
        ("http://cdn.test".to_owned(), folder)
    );
}

/// ShareX leaves out a name that equals the host.
#[test]
fn a_custom_uploader_without_a_name_takes_its_hosts() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("UploadersConfig.json"),
        r#"{"CustomUploadersList": [{"RequestURL": "https://www.Files.example.test:8443/up?x=1"}], "CustomImageUploaderSelected": 0}"#,
    )
    .unwrap();
    std::fs::write(dir.path().join("ApplicationConfig.json"), r#"{"DefaultTaskSettings": {"ImageDestination": "CustomImageUploader"}}"#)
        .unwrap();
    let result = import_dir(dir.path(), base()).unwrap();
    assert_eq!(result.custom_uploaders.len(), 1);
    assert_eq!(result.settings.defaults.upload.image_destination, "custom:files.example.test");
    assert!(result.warnings.is_empty(), "{:?}", result.warnings);
}

#[test]
fn a_custom_destination_with_an_out_of_range_selection_keeps_the_default() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("UploadersConfig.json"),
        r#"{"CustomUploadersList": [{"Name": "Only", "RequestURL": "https://example.test"}], "CustomFileUploaderSelected": 4}"#,
    )
    .unwrap();
    std::fs::write(dir.path().join("ApplicationConfig.json"), r#"{"DefaultTaskSettings": {"FileDestination": "CustomFileUploader"}}"#)
        .unwrap();
    let result = import_dir(dir.path(), base()).unwrap();
    assert_eq!(result.custom_uploaders.len(), 1);
    assert_eq!(result.settings.defaults.upload.file_destination, "sxcu:uguu");
    assert!(result.warnings.iter().any(|warning| warning.contains("no custom uploader is selected")), "{:?}", result.warnings);
}

/// An imported account without a password must not inherit the password of the account it replaces.
#[test]
fn an_account_imported_without_a_password_clears_the_old_one() {
    let result = uploaders_only(r#"{"FTPAccountList": [{"Name": "A", "Host": "ftp.example.test", "Username": "u"}]}"#);
    assert!(result.stale_secrets.contains(&"laqta/ftp/password".to_owned()), "{:?}", result.stale_secrets);
    let with = uploaders_only(r#"{"FTPAccountList": [{"Name": "A", "Host": "ftp.example.test", "Password": "p"}]}"#);
    assert!(with.secrets.iter().any(|(key, _)| key == "laqta/ftp/password"));
    assert!(!with.stale_secrets.contains(&"laqta/ftp/password".to_owned()));
}

/// Imports a folder whose only file is `UploadersConfig.json` with this text.
fn uploaders_only(text: &str) -> ImportResult {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("UploadersConfig.json"), text).unwrap();
    import_dir(dir.path(), base()).unwrap()
}

fn host_of(result: &ImportResult, kind: HostKind) -> &HostAccount {
    result.settings.hosts.iter().find(|host| host.kind == kind).unwrap()
}

#[test]
fn a_nextcloud_account_is_imported() {
    let result = uploaders_only(
        r#"{"OwnCloudHost": "https://cloud.example.test", "OwnCloudUsername": "erin", "OwnCloudPassword": "nc-pass",
            "OwnCloudPath": "/Shots", "OwnCloudCreateShare": false, "OwnCloudDirectLink": true}"#,
    );
    let account = host_of(&result, HostKind::Nextcloud);
    assert_eq!(account.get("url"), "https://cloud.example.test");
    assert_eq!(account.get("username"), "erin");
    assert_eq!(account.get("directory"), "/Shots");
    assert_eq!(account.get("share"), "false");
    assert_eq!(account.get("direct_link"), "true");
    assert_eq!(result.secrets, [("laqta/nextcloud/app_password".to_owned(), "nc-pass".to_owned())]);
}

#[test]
fn an_e_mail_account_is_imported() {
    let result = uploaders_only(
        r#"{"EmailSmtpServer": "smtp.example.test", "EmailSmtpPort": 465, "EmailFrom": "erin@example.test", "EmailPassword": "mail-pass",
            "EmailAutomaticSendTo": "", "EmailLastTo": "last@example.test", "EmailDefaultSubject": "Shot %filename%"}"#,
    );
    let account = host_of(&result, HostKind::Smtp);
    assert_eq!(account.get("host"), "smtp.example.test");
    assert_eq!(account.get("port"), "465");
    assert_eq!(account.get("tls"), "tls");
    assert_eq!(account.get("username"), "erin@example.test");
    assert_eq!(account.get("from"), "erin@example.test");
    assert_eq!(account.get("to"), "last@example.test");
    assert_eq!(account.get("subject"), "Shot %filename%");
    assert_eq!(result.secrets, [("laqta/email/password".to_owned(), "mail-pass".to_owned())]);

    let result = uploaders_only(
        r#"{"EmailSmtpPort": 587, "EmailFrom": "erin@example.test", "EmailAutomaticSendTo": "to@example.test", "EmailLastTo": "last@example.test"}"#,
    );
    let account = host_of(&result, HostKind::Smtp);
    assert_eq!(account.get("tls"), "starttls");
    assert_eq!(account.get("to"), "to@example.test");
}

#[test]
fn an_azure_blob_account_is_imported() {
    let result = uploaders_only(
        r#"{"AzureStorageAccountName": "shotsacct", "AzureStorageAccountAccessKey": "azure-key", "AzureStorageContainer": "shots",
            "AzureStorageUploadPath": "/up/%y/", "AzureStorageCustomDomain": "https://cdn.example.test"}"#,
    );
    let account = host_of(&result, HostKind::AzureBlob);
    assert_eq!(account.get("account"), "shotsacct");
    assert_eq!(account.get("container"), "shots");
    assert_eq!(account.get("path_prefix"), "up/%y/");
    assert_eq!(account.get("public_url_base"), "https://cdn.example.test");
    assert_eq!(result.secrets, [("laqta/azure-blob/account_key".to_owned(), "azure-key".to_owned())]);
}

#[test]
fn a_backblaze_b2_account_is_imported() {
    let result = uploaders_only(
        r#"{"B2ApplicationKeyId": "0012ab", "B2ApplicationKey": "b2-key", "B2BucketName": "shots", "B2UploadPath": "laqta",
            "B2UseCustomUrl": true, "B2CustomUrl": "https://b2.example.test"}"#,
    );
    let account = host_of(&result, HostKind::BackblazeB2);
    assert_eq!(account.get("key_id"), "0012ab");
    assert_eq!(account.get("bucket"), "shots");
    assert_eq!(account.get("path_prefix"), "laqta/");
    assert_eq!(account.get("public_url_base"), "https://b2.example.test");
    assert_eq!(result.secrets, [("laqta/backblaze-b2/application_key".to_owned(), "b2-key".to_owned())]);

    let result = uploaders_only(
        r#"{"B2ApplicationKeyId": "0012ab", "B2BucketName": "shots", "B2UseCustomUrl": false, "B2CustomUrl": "https://b2.example.test"}"#,
    );
    assert_eq!(host_of(&result, HostKind::BackblazeB2).get("public_url_base"), "");
}

/// ShareX's defaults: the identifying fields are empty, and the e-mail sender is its placeholder.
#[test]
fn fresh_sharex_settings_add_none_of_the_new_accounts() {
    let result = uploaders_only(
        r#"{"OwnCloudHost": "", "OwnCloudUsername": "", "OwnCloudPath": "/Laqta", "OwnCloudCreateShare": true, "OwnCloudDirectLink": false,
            "EmailSmtpServer": "smtp.gmail.com", "EmailSmtpPort": 587, "EmailFrom": "...@gmail.com", "EmailPassword": "",
            "AzureStorageAccountName": "", "AzureStorageContainer": "", "B2ApplicationKeyId": "", "B2BucketName": "", "B2UseCustomUrl": false}"#,
    );
    let kinds: Vec<HostKind> = result.settings.hosts.iter().map(|host| host.kind).collect();
    for kind in [HostKind::Nextcloud, HostKind::Smtp, HostKind::AzureBlob, HostKind::BackblazeB2] {
        assert!(!kinds.contains(&kind), "{kind:?} must not be imported from defaults");
    }
    assert!(result.secrets.is_empty(), "{:?}", result.secrets);
}
