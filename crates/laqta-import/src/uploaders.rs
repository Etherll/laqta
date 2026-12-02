//! `UploadersConfig.json`: custom uploaders (`.sxcu`), host accounts, their secrets and the custom
//! uploader each custom destination uses.

use laqta_domain::hosts::{HostAccount, HostKind};

use crate::dpapi;
use crate::jobs::CustomKind;
use crate::json::{self, Object};

/// The custom uploader each custom destination uses, by name.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Selections {
    image: Option<String>,
    text: Option<String>,
    file: Option<String>,
    url_shortener: Option<String>,
    url_sharer: Option<String>,
    /// Whether the FTP account ShareX selects for images, text or files is an SFTP one, which is a kind of its own
    /// in Laqta.
    pub(crate) sftp_image: bool,
    pub(crate) sftp_text: bool,
    pub(crate) sftp_file: bool,
}

impl Selections {
    pub(crate) fn get(&self, kind: CustomKind) -> Option<&str> {
        match kind {
            CustomKind::Image => self.image.as_deref(),
            CustomKind::Text => self.text.as_deref(),
            CustomKind::File => self.file.as_deref(),
            CustomKind::UrlShortener => self.url_shortener.as_deref(),
            CustomKind::UrlSharer => self.url_sharer.as_deref(),
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct Uploaders {
    /// `.sxcu` documents as JSON text.
    pub custom: Vec<String>,
    pub hosts: Vec<HostAccount>,
    pub secrets: Vec<(String, String)>,
    pub selections: Selections,
}

pub(crate) fn read(root: &Object, warnings: &mut Vec<String>) -> Uploaders {
    let mut out = Uploaders::default();

    // Indexes into the list stay aligned with ShareX's selection indexes, so skipped entries keep a slot.
    let mut names = Vec::new();
    for (index, item) in json::list(root, "CustomUploadersList").iter().enumerate() {
        match item.as_object().and_then(uploader_name) {
            Some(name) => {
                out.custom.push(item.to_string());
                names.push(name);
            }
            None => {
                names.push(String::new());
                warnings.push(format!("UploadersConfig.json custom uploader {} has no name or address; skipped", index + 1));
            }
        }
    }
    out.selections = Selections {
        image: selected(root, "Image", &names),
        text: selected(root, "Text", &names),
        file: selected(root, "File", &names),
        url_shortener: selected(root, "URLShortener", &names),
        url_sharer: selected(root, "URLSharingService", &names),
        sftp_image: false,
        sftp_text: false,
        sftp_file: false,
    };

    if json::text(root, "ImgurAccountType").is_some_and(|kind| kind.eq_ignore_ascii_case("User")) {
        warnings.push("the Imgur account login is not transferred; uploads to Imgur are anonymous in Laqta".to_owned());
    }
    if let Some(client_id) = json::text(root, "ImgurClientID") {
        out.hosts.push(account(HostKind::Imgur, &[("client_id", client_id)]));
    }

    read_ftp_accounts(root, &mut out, warnings);

    if let Some(s3) = json::sub(root, "AmazonS3Settings") {
        read_s3(s3, &mut out, warnings);
    }
    read_nextcloud(root, &mut out, warnings);
    read_smtp(root, &mut out, warnings);
    read_azure_blob(root, &mut out, warnings);
    read_backblaze_b2(root, &mut out, warnings);

    if let Some(token) = json::sub(root, "BitlyOAuth2Info").and_then(|info| json::text(info, "AccessToken")) {
        let account = HostAccount::new(HostKind::Bitly);
        if let Some(plain) = reveal(token, "the Bitly access token", warnings) {
            out.secrets.push((account.secret_key("access_token"), plain));
            out.hosts.push(account);
        }
    }

    for key in ["DropboxOAuth2Info", "GoogleDriveOAuth2Info", "OneDriveOAuth2Info"] {
        if json::sub(root, key).is_some_and(|info| json::text(info, "AccessToken").is_some() || json::text(info, "RefreshToken").is_some())
        {
            warnings.push(format!("{key}: the sign-in is not transferred; sign in again in Laqta"));
        }
    }
    if json::list(root, "LocalhostAccountList").iter().any(|item| item.is_object()) {
        warnings.push("LocalhostAccountList is not imported; set the shared folder in Laqta".to_owned());
    }
    out
}

/// A custom uploader's name. ShareX leaves `Name` out when it equals the host of `RequestURL`; the upload registry
/// names the file by that host too.
fn uploader_name(object: &Object) -> Option<String> {
    if let Some(name) = json::text(object, "Name").map(str::trim).filter(|name| !name.is_empty()) {
        return Some(name.to_owned());
    }
    // The registry reads a link with no scheme as https, so the host is found the same way here.
    let url = json::text(object, "RequestURL")?;
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next()?;
    let host = authority.rsplit('@').next()?.split(':').next()?.to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    (!host.is_empty()).then(|| host.to_owned())
}

/// The name of the custom uploader a slot selected. The name is stored as text when ShareX wrote it that
/// way. Otherwise the slot holds an index into the uploader list, which ShareX writes even when it is 0.
fn selected(root: &Object, slot: &str, names: &[String]) -> Option<String> {
    if let Some(name) = json::text(root, &format!("Custom{slot}UploaderSelectedName")) {
        return Some(name.to_owned());
    }
    let keys = [format!("Custom{slot}UploaderSelected"), format!("Custom{slot}UploaderSelectedIndex"), format!("Custom{slot}Selected")];
    let index = keys.iter().find_map(|key| json::number(root, key))?;
    let index = usize::try_from(index as i64).ok()?;
    names.get(index).filter(|name| !name.is_empty()).cloned()
}

/// The TLS mode of an FTPS account: `FTPSEncryption` when ShareX wrote it. Otherwise the port decides,
/// because 990 is the implicit-TLS port.
fn tls_mode(object: &Object, protocol: &str) -> &'static str {
    if !protocol.eq_ignore_ascii_case("FTPS") {
        return "none";
    }
    let mode = json::text(object, "FTPSEncryption").unwrap_or("");
    let implicit = if mode.is_empty() {
        json::number(object, "Port").map(|port| port.round() as u32) == Some(990)
    } else {
        mode.eq_ignore_ascii_case("Implicit")
    };
    if implicit { "implicit" } else { "explicit" }
}

/// ShareX allows many FTP accounts; Laqta has one per kind, because its secret keys have no account
/// index. The account ShareX selects for images, text or files is taken first. Then the first FTP account
/// and the first SFTP account in the list are taken.
fn read_ftp_accounts(root: &Object, out: &mut Uploaders, warnings: &mut Vec<String>) {
    let mut ftp_taken = false;
    let mut sftp_taken = false;
    let accounts = json::list(root, "FTPAccountList");
    // Each kind uploads with the account its own key points at. ShareX takes the first one when the index is absent
    // or out of range.
    let is_sftp = |key: &str| {
        let index = json::number(root, key).filter(|index| *index >= 0.0 && (*index as usize) < accounts.len());
        let index = index.map_or(0, |index| index as usize);
        accounts
            .get(index)
            .and_then(|item| item.as_object())
            .and_then(|object| json::text(object, "Protocol"))
            .is_some_and(|protocol| protocol.eq_ignore_ascii_case("SFTP"))
    };
    out.selections.sftp_image = is_sftp("FTPSelectedImage");
    out.selections.sftp_text = is_sftp("FTPSelectedText");
    out.selections.sftp_file = is_sftp("FTPSelectedFile");
    let selected = ["FTPSelectedImage", "FTPSelectedText", "FTPSelectedFile"]
        .iter()
        .find_map(|key| json::number(root, key))
        .filter(|index| *index >= 0.0 && (*index as usize) < accounts.len())
        .map(|index| index as usize);
    let order = selected.into_iter().chain((0..accounts.len()).filter(|index| Some(*index) != selected));
    for item in order.map(|index| &accounts[index]) {
        let Some(object) = item.as_object() else {
            warnings.push("an FTP account is not an object; skipped".to_owned());
            continue;
        };
        let name = json::text(object, "Name").unwrap_or("(unnamed)");
        let protocol = json::text(object, "Protocol").unwrap_or("FTP");
        let kind = if protocol.eq_ignore_ascii_case("SFTP") { HostKind::Sftp } else { HostKind::Ftp };
        let taken = if kind == HostKind::Sftp { &mut sftp_taken } else { &mut ftp_taken };
        if std::mem::replace(taken, true) {
            warnings.push(format!("FTP account `{name}` skipped: Laqta keeps one {} account", kind.label()));
            continue;
        }
        if !matches!(protocol.to_ascii_uppercase().as_str(), "FTP" | "FTPS" | "SFTP") {
            warnings.push(format!("FTP account `{name}` has protocol `{protocol}`; treated as FTP"));
        }
        let mut account = HostAccount::new(kind);
        set(&mut account, "host", json::text(object, "Host"));
        if let Some(port) = json::number(object, "Port").filter(|port| (1.0..=65535.0).contains(port)) {
            account.values.insert("port".to_owned(), (port as u32).to_string());
        }
        set(&mut account, "username", json::text(object, "Username"));
        let folder = json::text(object, "SubFolderPath").map(|path| path.replace("%host", account.get("host")));
        let link = ftp_link(object, account.get("host"), folder.as_deref().unwrap_or(""));
        if json::flag(object, "HttpHomePathNoExtension") == Some(true) || link.contains('?') {
            warnings.push(format!("the links of FTP account `{name}` are made another way in Laqta; check its URL base"));
        }
        set(&mut account, "directory", folder.as_deref());
        set(&mut account, "url_base", Some(&link));
        if kind == HostKind::Sftp {
            set(&mut account, "key_path", json::text(object, "Keypath").or_else(|| json::text(object, "KeyPath")));
            let passphrase = json::text(object, "Passphrase")
                .and_then(|stored| reveal(stored, &format!("the key passphrase of SFTP account `{name}`"), warnings));
            if let Some(plain) = passphrase {
                out.secrets.push((account.secret_key("key_passphrase"), plain));
            }
        } else {
            account.values.insert("tls".to_owned(), tls_mode(object, protocol).to_owned());
            if json::flag(object, "IsActive") == Some(true) {
                account.values.insert("active".to_owned(), "true".to_owned());
            }
        }
        let password =
            json::text(object, "Password").and_then(|stored| reveal(stored, &format!("the password of FTP account `{name}`"), warnings));
        if let Some(plain) = password {
            out.secrets.push((account.secret_key("password"), plain));
        }
        out.hosts.push(account);
    }
}

/// What ShareX's links of an FTP account start with (`FTPAccount.GetUriPath`).
fn ftp_link(object: &Object, host: &str, folder: &str) -> String {
    let home = json::text(object, "HttpHomePath").map(|path| path.replace("%host", host)).filter(|path| !path.is_empty());
    let home = home.unwrap_or_else(|| host.strip_prefix("ftp.").unwrap_or(host).to_owned());
    // A whole link is no home path in ShareX; it says what is wanted all the same.
    if home.is_empty() || home.contains("://") {
        return home;
    }
    let scheme = json::text(object, "BrowserProtocol").unwrap_or("http").to_ascii_lowercase();
    let folder = if json::flag(object, "HttpHomePathAutoAddSubFolderPath") == Some(false) { "" } else { folder.trim_matches('/') };
    let slash = if folder.is_empty() { "" } else { "/" };
    format!("{scheme}://{}{slash}{folder}", home.trim_end_matches('/'))
}

fn read_s3(object: &Object, out: &mut Uploaders, warnings: &mut Vec<String>) {
    let access_key = json::text(object, "AccessKeyID");
    let secret_key = json::text(object, "SecretAccessKey");
    let bucket = json::text(object, "Bucket");
    if access_key.is_none() && secret_key.is_none() && bucket.is_none() {
        return;
    }
    let mut account = HostAccount::new(HostKind::S3);
    set(&mut account, "endpoint", json::text(object, "Endpoint"));
    set(&mut account, "region", json::text(object, "Region"));
    set(&mut account, "bucket", bucket);
    // ShareX's prefix is a folder. Laqta's goes before the name as written.
    set(&mut account, "path_prefix", json::text(object, "ObjectPrefix").and_then(folder_prefix).as_deref());
    set(&mut account, "access_key_id", access_key);
    // ShareX uses the custom domain only while `UseCustomCNAME` is on. A file without the switch keeps the domain.
    if json::flag(object, "UseCustomCNAME") == Some(false) {
        // `HostAccount::new` fills every field with its default, so the stored domain is dropped, not left empty.
        account.values.remove("public_url_base");
    } else {
        set(&mut account, "public_url_base", json::text(object, "CustomDomain"));
    }
    if let Some(path_style) = json::flag(object, "UsePathStyle") {
        account.values.insert("use_path_style".to_owned(), path_style.to_string());
    }
    if let Some(public_acl) = json::flag(object, "SetPublicACL") {
        account.values.insert("acl_public_read".to_owned(), public_acl.to_string());
    }
    let secret = secret_key.and_then(|stored| reveal(stored, "the S3 secret access key", warnings));
    if let Some(plain) = secret {
        out.secrets.push((account.secret_key("secret_access_key"), plain));
    }
    out.hosts.push(account);
}

/// ShareX's own-cloud account. It needs a server and a user name.
fn read_nextcloud(root: &Object, out: &mut Uploaders, warnings: &mut Vec<String>) {
    let (Some(url), Some(username)) = (json::text(root, "OwnCloudHost"), json::text(root, "OwnCloudUsername")) else {
        return;
    };
    let mut account = HostAccount::new(HostKind::Nextcloud);
    set(&mut account, "url", Some(url));
    set(&mut account, "username", Some(username));
    set(&mut account, "directory", json::text(root, "OwnCloudPath"));
    if let Some(share) = json::flag(root, "OwnCloudCreateShare") {
        account.values.insert("share".to_owned(), share.to_string());
    }
    if let Some(direct_link) = json::flag(root, "OwnCloudDirectLink") {
        account.values.insert("direct_link".to_owned(), direct_link.to_string());
    }
    let password =
        json::text(root, "OwnCloudPassword").and_then(|stored| reveal(stored, "the password of the Nextcloud account", warnings));
    if let Some(plain) = password {
        out.secrets.push((account.secret_key("app_password"), plain));
    }
    out.hosts.push(account);
}

/// ShareX's e-mail account. It needs a sender, and ShareX's placeholder sender does not count.
fn read_smtp(root: &Object, out: &mut Uploaders, warnings: &mut Vec<String>) {
    let Some(from) = json::text(root, "EmailFrom").filter(|from| *from != "...@gmail.com") else {
        return;
    };
    let mut account = HostAccount::new(HostKind::Smtp);
    set(&mut account, "host", json::text(root, "EmailSmtpServer"));
    let port = json::number(root, "EmailSmtpPort").filter(|port| (1.0..=65535.0).contains(port)).map(|port| port as u32);
    if let Some(port) = port {
        account.values.insert("port".to_owned(), port.to_string());
    }
    // Port 465 is implicit TLS. Other ports use STARTTLS, which is the default.
    if port == Some(465) {
        account.values.insert("tls".to_owned(), "tls".to_owned());
    }
    set(&mut account, "username", Some(from));
    set(&mut account, "from", Some(from));
    set(&mut account, "to", json::text(root, "EmailAutomaticSendTo").or_else(|| json::text(root, "EmailLastTo")));
    set(&mut account, "subject", json::text(root, "EmailDefaultSubject"));
    let password = json::text(root, "EmailPassword").and_then(|stored| reveal(stored, "the password of the e-mail account", warnings));
    if let Some(plain) = password {
        out.secrets.push((account.secret_key("password"), plain));
    }
    out.hosts.push(account);
}

/// ShareX's Azure Blob account. It needs a storage account and a container.
fn read_azure_blob(root: &Object, out: &mut Uploaders, warnings: &mut Vec<String>) {
    let (Some(name), Some(container)) = (json::text(root, "AzureStorageAccountName"), json::text(root, "AzureStorageContainer")) else {
        return;
    };
    let mut account = HostAccount::new(HostKind::AzureBlob);
    set(&mut account, "account", Some(name));
    set(&mut account, "container", Some(container));
    set(&mut account, "path_prefix", json::text(root, "AzureStorageUploadPath").and_then(folder_prefix).as_deref());
    set(&mut account, "public_url_base", json::text(root, "AzureStorageCustomDomain"));
    let key = json::text(root, "AzureStorageAccountAccessKey")
        .and_then(|stored| reveal(stored, "the account key of the Azure Blob account", warnings));
    if let Some(plain) = key {
        out.secrets.push((account.secret_key("account_key"), plain));
    }
    out.hosts.push(account);
}

/// ShareX's Backblaze B2 account. It needs a key ID and a bucket.
fn read_backblaze_b2(root: &Object, out: &mut Uploaders, warnings: &mut Vec<String>) {
    let (Some(key_id), Some(bucket)) = (json::text(root, "B2ApplicationKeyId"), json::text(root, "B2BucketName")) else {
        return;
    };
    let mut account = HostAccount::new(HostKind::BackblazeB2);
    set(&mut account, "key_id", Some(key_id));
    set(&mut account, "bucket", Some(bucket));
    set(&mut account, "path_prefix", json::text(root, "B2UploadPath").and_then(folder_prefix).as_deref());
    // ShareX uses the custom URL only while `B2UseCustomUrl` is on.
    if json::flag(root, "B2UseCustomUrl") == Some(true) {
        set(&mut account, "public_url_base", json::text(root, "B2CustomUrl"));
    }
    let key =
        json::text(root, "B2ApplicationKey").and_then(|stored| reveal(stored, "the application key of the Backblaze B2 account", warnings));
    if let Some(plain) = key {
        out.secrets.push((account.secret_key("application_key"), plain));
    }
    out.hosts.push(account);
}

/// A folder prefix as Laqta keeps it: the slashes trimmed, then one trailing slash. Blank stays absent.
fn folder_prefix(prefix: &str) -> Option<String> {
    let folder = prefix.trim_matches('/');
    (!folder.is_empty()).then(|| format!("{folder}/"))
}

fn account(kind: HostKind, values: &[(&str, &str)]) -> HostAccount {
    let mut account = HostAccount::new(kind);
    for (key, value) in values {
        account.values.insert((*key).to_owned(), (*value).to_owned());
    }
    account
}

fn set(account: &mut HostAccount, key: &str, value: Option<&str>) {
    if let Some(value) = value {
        account.values.insert(key.to_owned(), value.to_owned());
    }
}

/// The plain text of a ShareX secret. A DPAPI blob is decrypted on Windows only. Elsewhere, or when it
/// cannot be decrypted, the secret is reported and left out.
fn reveal(stored: &str, what: &str, warnings: &mut Vec<String>) -> Option<String> {
    let Some(blob) = dpapi::blob_of(stored) else {
        return Some(stored.to_owned());
    };
    let plain = dpapi::unprotect(&blob).and_then(|bytes| String::from_utf8(bytes).ok());
    if plain.is_none() {
        warnings.push(format!("{what} is encrypted with DPAPI and cannot be read here; enter it again in Laqta"));
    }
    plain
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn selection_by_name_or_index() {
        let root: Object = serde_json::from_str(
            r#"{"CustomImageUploaderSelected": 1, "CustomTextUploaderSelectedName": "Named", "CustomURLShortenerSelected": 0}"#,
        )
        .unwrap();
        let names = vec!["First".to_owned(), "Second".to_owned()];
        assert_eq!(selected(&root, "Image", &names), Some("Second".to_owned()));
        assert_eq!(selected(&root, "Text", &names), Some("Named".to_owned()));
        assert_eq!(selected(&root, "URLShortener", &names), Some("First".to_owned()));
        assert_eq!(selected(&root, "File", &names), None);
    }

    #[test]
    fn ftps_mode_comes_from_the_setting_or_the_port() {
        let object = |text: &str| -> Object { serde_json::from_str(text).unwrap() };
        assert_eq!(tls_mode(&object(r#"{"FTPSEncryption": "Implicit", "Port": 21}"#), "FTPS"), "implicit");
        assert_eq!(tls_mode(&object(r#"{"FTPSEncryption": "Explicit", "Port": 990}"#), "FTPS"), "explicit");
        assert_eq!(tls_mode(&object(r#"{"Port": 990}"#), "FTPS"), "implicit");
        assert_eq!(tls_mode(&object(r#"{"Port": 21}"#), "FTPS"), "explicit");
        assert_eq!(tls_mode(&object(r#"{"Port": 990}"#), "FTP"), "none");
    }
}
