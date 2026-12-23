//! The one place HTTP clients get their TLS settings.

use std::sync::OnceLock;

/// A client builder that trusts only the Mozilla roots built into the binary,
/// so a static build works without a system trust store and every client
/// checks certificates the same way. Every HTTP client in the workspace
/// starts here.
pub fn http_client_builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder().tls_certs_only(bundled_roots().iter().cloned())
}

fn bundled_roots() -> &'static [reqwest::Certificate] {
    static ROOTS: OnceLock<Vec<reqwest::Certificate>> = OnceLock::new();
    ROOTS.get_or_init(|| {
        webpki_root_certs::TLS_SERVER_ROOT_CERTS
            .iter()
            .filter_map(|der| reqwest::Certificate::from_der(der).ok())
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_bundled_root_loads_and_a_client_builds() {
        assert_eq!(
            bundled_roots().len(),
            webpki_root_certs::TLS_SERVER_ROOT_CERTS.len()
        );
        assert!(http_client_builder().build().is_ok());
    }
}
