//! Addresses the user types: a host, an endpoint or a request URL, with or without a scheme.

/// `url`, with `https://` when it names no scheme, as ShareX reads a request URL. Empty stays empty.
pub(crate) fn with_scheme(url: String) -> String {
    let scheme = url.split_once("://").is_some_and(|(scheme, _)| scheme.chars().all(|c| c.is_ascii_alphanumeric()));
    if url.is_empty() || scheme { url } else { format!("https://{url}") }
}

#[cfg(test)]
mod tests {
    use super::with_scheme;

    #[test]
    fn a_scheme_less_address_gets_https_and_an_empty_one_stays_empty() {
        assert_eq!(with_scheme("example.test/up".into()), "https://example.test/up");
        assert_eq!(with_scheme("http://127.0.0.1:9000".into()), "http://127.0.0.1:9000");
        assert_eq!(with_scheme(String::new()), "");
    }
}
