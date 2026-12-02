//! Builds the upload registry: the bundled catalog, the user's `.sxcu` files and the native hosts.

use std::path::Path;
use std::sync::Arc;

use laqta_domain::hosts::HostAccount;
use laqta_ports::{Prompt, Rng, SecretStore, Shell};
use laqta_upload::native::{HostDeps, native_hosts};
use laqta_upload::registry::{Registry, custom_id};
use laqta_upload::uploaders::SharedRegistry;

/// OS randomness for PKCE verifiers and OAuth state.
#[derive(Debug)]
pub struct OsRng;

impl Rng for OsRng {
    fn next_u64(&self) -> u64 {
        let mut b = [0u8; 8];
        if let Err(e) = getrandom::fill(&mut b) {
            panic!("the OS entropy source (getrandom) is unavailable: {e}");
        }
        u64::from_le_bytes(b)
    }
}

/// The current time in Unix seconds: the clock of the hosts and of the name tokens.
fn unix_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

pub fn host_deps(secrets: Arc<dyn SecretStore>, shell: Arc<dyn Shell>) -> HostDeps {
    // The sign-in page's words are UI text, so they follow the language setting.
    let signed_in_text = Arc::new(|| laqta_ui::i18n::t("LaqtaSignedIn", "Back to Laqta. You can close this tab."));
    HostDeps { secrets, shell, csprng: Arc::new(OsRng), now_unix: Arc::new(unix_now), signed_in_text }
}

/// Replaces the native hosts with the ones `accounts` describe.
pub fn apply_accounts(registry: &SharedRegistry, accounts: &[HostAccount], deps: &HostDeps) {
    let hosts = native_hosts(accounts, deps);
    registry.update(|r| {
        r.remove_accounts();
        for d in hosts.destinations {
            r.add_destination(d);
        }
        for s in hosts.shorteners {
            r.add_shortener(s);
        }
    });
}

/// `<data>/uploaders/*.sxcu` are the user's custom uploaders.
pub fn registry(data: &Path, prompt: Arc<dyn Prompt>, rng: Arc<dyn Rng>) -> Arc<SharedRegistry> {
    laqta_upload::sxcu::set_host_info(crate::stubs::host_info());
    let mut reg = Registry::with_catalog(prompt, rng, Arc::new(unix_now));
    let dir = data.join("uploaders");
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for e in entries.flatten() {
            let p = e.path();
            if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("sxcu")) {
                match std::fs::read_to_string(&p).map_err(|e| e.to_string()).and_then(|j| reg.add_custom(&j).map_err(|e| e.to_string())) {
                    Ok(id) => tracing::info!(%id, "custom uploader loaded"),
                    Err(e) => tracing::warn!(path = %p.display(), "custom uploader rejected: {e}"),
                }
            }
        }
    }
    SharedRegistry::new(reg)
}

/// Registers a custom uploader and keeps a copy in `<data>/uploaders/<id>.sxcu`.
pub fn add_custom(registry: &SharedRegistry, dir: &Path, json: &str) -> Result<String, String> {
    let id = registry.update(|r| r.add_custom(json)).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let file: String =
        id.trim_start_matches("custom:").chars().map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
    std::fs::write(dir.join(format!("{file}.sxcu")), json).map_err(|e| e.to_string())?;
    Ok(id)
}

/// Takes a custom uploader out, and its file with it. A folder that is gone has no file to remove.
pub fn remove_custom(registry: &SharedRegistry, dir: &Path, id: &str) -> Result<(), String> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            registry.update(|r| r.remove_custom(id));
            return Ok(());
        }
        Err(e) => return Err(e.to_string()),
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let sxcu = path.extension().is_some_and(|x| x.eq_ignore_ascii_case("sxcu"));
        let named = || std::fs::read_to_string(&path).ok().and_then(|json| custom_id(&json).ok());
        if sxcu && named().is_some_and(|named| named == id) {
            std::fs::remove_file(&path).map_err(|e| e.to_string())?;
        }
    }
    registry.update(|r| r.remove_custom(id));
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use laqta_domain::hosts::HostKind;
    use laqta_ports::fakes::{CountingRng, FakePrompt, FakeSecretStore, FakeShell};

    use super::*;

    #[test]
    fn a_removed_custom_uploader_does_not_come_back() {
        let data = tempfile::tempdir().unwrap();
        let load = || registry(data.path(), Arc::new(FakePrompt::default()), Arc::new(CountingRng::default()));
        let dir = data.path().join("uploaders");
        let reg = load();
        let sxcu = |name: &str| {
            format!(
                r#"{{"Name":"{name}","DestinationType":"ImageUploader, URLShortener","RequestURL":"https://example.invalid","FileFormName":"f"}}"#
            )
        };
        add_custom(&reg, &dir, &sxcu("My host")).unwrap();
        add_custom(&reg, &dir, &sxcu("Other")).unwrap();
        // A file put there by hand has any name.
        std::fs::write(dir.join("copy.SXCU"), sxcu("My host")).unwrap();

        remove_custom(&reg, &dir, "custom:My host").unwrap();
        for reg in [reg, load()] {
            assert!(reg.update(|r| r.destination("custom:My host").is_none() && r.shortener("custom:My host").is_none()));
            assert!(reg.update(|r| r.destination("custom:Other").is_some()));
        }
        // With its folder gone, the uploader still goes.
        let reg = load();
        std::fs::remove_dir_all(&dir).unwrap();
        remove_custom(&reg, &dir, "custom:Other").unwrap();
        assert!(reg.update(|r| r.destination("custom:Other").is_none()));
    }

    #[test]
    fn a_removed_account_is_no_longer_a_destination() {
        let data = tempfile::tempdir().unwrap();
        let registry = registry(data.path(), Arc::new(FakePrompt::default()), Arc::new(CountingRng::default()));
        let deps = host_deps(Arc::new(FakeSecretStore::default()), Arc::new(FakeShell::default()));
        let ids = || registry.update(|r| r.destination_ids());
        apply_accounts(&registry, &[], &deps);
        let none = ids();

        apply_accounts(&registry, &[HostAccount::new(HostKind::S3), HostAccount::new(HostKind::Bitly)], &deps);
        assert!(registry.update(|r| r.destination("s3").is_some() && r.shortener("bitly").is_some()));

        apply_accounts(&registry, &[], &deps);
        assert!(registry.update(|r| r.shortener("bitly").is_none()));
        assert_eq!(ids(), none, "the bundled hosts and Imgur stay");
    }
}
