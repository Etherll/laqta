//! The background remover and image analyzer the app uses: the settings pick a local
//! model family or remove.bg, and the analyzer's endpoint and model, at each call.

use std::sync::{Arc, RwLock};

use laqta_domain::Bitmap;
use laqta_domain::settings::{BackgroundProvider, CloudOptions};
use laqta_ports::{BackgroundRemover, BoxFuture, ImageAnalyzer, PortError, SecretStore, Spawner};

pub type SharedCloudOptions = Arc<RwLock<CloudOptions>>;

/// Runs `work` on the compute pool (the codecs require it) and returns its result.
async fn compute<T: Send + 'static>(spawner: &Arc<dyn Spawner>, work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let slot = Arc::new(std::sync::Mutex::new(None));
    let out = slot.clone();
    spawner
        .run_compute(Box::new(move || {
            let v = work();
            if let Ok(mut s) = out.lock() {
                *s = Some(v);
            }
        }))
        .await;
    slot.lock().ok().and_then(|mut s| s.take())
}

fn codecs_encode(spawner: Arc<dyn Spawner>) -> laqta_cloud::Encode {
    Arc::new(move |b: Bitmap| {
        let spawner = spawner.clone();
        Box::pin(async move {
            compute(&spawner, move || laqta_imaging::png::encode_png(&b).map_err(|e| e.to_string()))
                .await
                .unwrap_or_else(|| Err("the compute pool stopped".into()))
        })
    })
}

fn codecs_decode(spawner: Arc<dyn Spawner>, codecs: laqta_imaging::Codecs) -> laqta_cloud::Decode {
    Arc::new(move |bytes: Vec<u8>| {
        let (spawner, codecs) = (spawner.clone(), codecs.clone());
        Box::pin(async move {
            compute(&spawner, move || codecs.decode(&bytes).map_err(|e| e.to_string()))
                .await
                .unwrap_or_else(|| Err("the compute pool stopped".into()))
        })
    })
}

pub struct Background {
    pub options: SharedCloudOptions,
    pub local: Arc<dyn BackgroundRemover>,
    pub remove_bg: laqta_cloud::RemoveBg,
}

impl Background {
    pub fn new(
        options: SharedCloudOptions,
        local: Arc<dyn BackgroundRemover>,
        secrets: Arc<dyn SecretStore>,
        spawner: Arc<dyn Spawner>,
        codecs: laqta_imaging::Codecs,
    ) -> Self {
        let remove_bg = laqta_cloud::RemoveBg::new(secrets, codecs_encode(spawner.clone()), codecs_decode(spawner, codecs));
        Background { options, local, remove_bg }
    }
}

impl BackgroundRemover for Background {
    fn remove(&self, image: Bitmap) -> BoxFuture<'_, Result<Bitmap, PortError>> {
        let provider = self.options.read().map(|o| o.background).unwrap_or_default();
        match provider {
            BackgroundProvider::Local => self.local.remove(image),
            BackgroundProvider::RemoveBg => self.remove_bg.remove(image),
        }
    }
}

pub struct Analyzer {
    pub options: SharedCloudOptions,
    pub secrets: Arc<dyn SecretStore>,
    pub spawner: Arc<dyn Spawner>,
}

impl ImageAnalyzer for Analyzer {
    fn analyze(&self, image: Bitmap, prompt: String) -> BoxFuture<'_, Result<String, PortError>> {
        let a = self.options.read().map(|o| o.analyzer.clone()).unwrap_or_default();
        let client = laqta_cloud::OpenAiCompatible {
            base_url: a.base_url,
            model: a.model,
            secrets: self.secrets.clone(),
            transport: laqta_cloud::http(),
            encode: codecs_encode(self.spawner.clone()),
        };
        Box::pin(async move { client.analyze(image, prompt).await })
    }

    /// Set up on purpose: a model, and either a stored key or a service on this computer. The default address is
    /// OpenAI's and the client sends images without a key, so the address alone does not count.
    fn configured(&self) -> bool {
        let a = self.options.read().map(|o| o.analyzer.clone()).unwrap_or_default();
        if a.base_url.trim().is_empty() || a.model.trim().is_empty() {
            return false;
        }
        let has_key = self.secrets.get(laqta_cloud::ANALYZER_KEY).ok().flatten().is_some_and(|k| !k.trim().is_empty());
        has_key || is_loopback(&a.base_url)
    }
}

/// Whether `url` names this computer: `localhost`, `127.0.0.1` or `::1`. Read with the parser the request itself uses
/// (`laqta-http` parses with `url`), so a host this check passes is the host the image goes to. An address with no
/// scheme is read here as `http`; the request refuses such an address, so nothing is sent to it either way.
fn is_loopback(url: &str) -> bool {
    let url = url.trim();
    let Some(parsed) = url::Url::parse(url).ok().filter(|u| u.has_host()).or_else(|| url::Url::parse(&format!("http://{url}")).ok()) else {
        return false;
    };
    match parsed.host() {
        Some(url::Host::Domain(name)) => name.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip == std::net::Ipv4Addr::LOCALHOST,
        Some(url::Host::Ipv6(ip)) => ip == std::net::Ipv6Addr::LOCALHOST,
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, RwLock};

    use laqta_domain::settings::CloudOptions;
    use laqta_ports::ImageAnalyzer;
    use laqta_ports::fakes::{FakeSecretStore, InlineSpawner};

    use super::{Analyzer, is_loopback};

    fn analyzer(base_url: &str, model: &str, key: Option<&str>) -> Analyzer {
        let mut options = CloudOptions::default();
        options.analyzer.base_url = base_url.into();
        options.analyzer.model = model.into();
        let secrets = FakeSecretStore::default();
        if let Some(key) = key {
            laqta_ports::SecretStore::set(&secrets, laqta_cloud::ANALYZER_KEY, key).expect("the fake store keeps it");
        }
        Analyzer { options: Arc::new(RwLock::new(options)), secrets: Arc::new(secrets), spawner: Arc::new(InlineSpawner::default()) }
    }

    #[test]
    fn images_go_out_only_to_a_keyed_service_or_this_computer() {
        let defaults = CloudOptions::default().analyzer;
        assert!(!analyzer(&defaults.base_url, &defaults.model, None).configured(), "the default OpenAI address with no key");
        assert!(!analyzer(&defaults.base_url, &defaults.model, Some("   ")).configured(), "a blank key is no key");
        assert!(analyzer(&defaults.base_url, &defaults.model, Some("sk-1")).configured());
        assert!(!analyzer(&defaults.base_url, "", Some("sk-1")).configured(), "no model");
        assert!(!analyzer("", "llava", Some("sk-1")).configured(), "no address");
        assert!(analyzer("http://localhost:11434/v1", "llava", None).configured(), "a local service needs no key");
    }

    #[test]
    fn only_this_computer_counts_as_loopback() {
        assert!(is_loopback("http://localhost:11434/v1"));
        assert!(is_loopback("http://127.0.0.1:1234/v1"));
        assert!(is_loopback("http://[::1]:8080/v1"));
        assert!(is_loopback("LOCALHOST"));
        assert!(!is_loopback("https://api.openai.com/v1"));
        assert!(!is_loopback("https://localhost.example.com/v1"));
        assert!(!is_loopback("http://user@evil.test/localhost"));
        // The request's own parser reads a backslash as a slash: the host here is evil.test.
        assert!(!is_loopback("http://evil.test\\@localhost/v1"));
        assert!(!is_loopback(""));
    }
}
