/// Installs the workspace's `ring` provider before constructing HTTP clients.
pub fn install_crypto_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}
