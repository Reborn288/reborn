//! TLS client configuration shared by NNTP and HTTP clients.
//!
//! * Crypto provider: `ring` (portable, no C toolchain requirements beyond cc).
//! * On CPUs without hardware AES (e.g. Raspberry Pi 4 Cortex-A72), ChaCha20-Poly1305
//!   is prioritized ahead of AES-GCM for 3-5x faster TLS throughput.
//! * Certificate validation is **always** on. Default trust is the operating
//!   system store (rustls-platform-verifier), so corporate/user-installed CAs
//!   work as users expect.
//! * For self-hosted servers with a private CA, an extra CA in PEM format can
//!   be supplied; certificates are then validated against that CA only.
//!   There is deliberately no "accept invalid certificates"
//!   option anywhere in the code base.

use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject;
use rustls::{ClientConfig, RootCertStore};
use std::sync::Arc;

#[derive(Debug, thiserror::Error)]
pub enum TlsConfigError {
    #[error("invalid CA certificate PEM: {0}")]
    InvalidCa(String),
    #[error("TLS configuration error: {0}")]
    Rustls(#[from] rustls::Error),
}

fn has_hardware_aes() -> bool {
    #[cfg(target_arch = "aarch64")]
    {
        std::arch::is_aarch64_feature_detected!("aes")
    }
    #[cfg(target_arch = "x86_64")]
    {
        std::arch::is_x86_feature_detected!("aes")
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    {
        false
    }
}

fn build_crypto_provider(prefer_chacha20: bool) -> rustls::crypto::CryptoProvider {
    let mut provider = rustls::crypto::ring::default_provider();
    if prefer_chacha20 {
        provider.cipher_suites.sort_by_key(|cs| {
            use rustls::CipherSuite::*;
            match cs.suite() {
                TLS13_CHACHA20_POLY1305_SHA256 => 0,
                TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256 => 1,
                TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256 => 2,
                _ => 3,
            }
        });
        // Reordering is not enough: in TLS 1.3 many servers pick by their own
        // preference (AES-GCM first), so software AES would still be used.
        // Offering no TLS 1.3 AES-GCM suite forces ChaCha20-Poly1305 there.
        // TLS 1.2 AES suites stay as a fallback for legacy servers.
        provider.cipher_suites.retain(|cs| {
            !matches!(
                cs.suite(),
                rustls::CipherSuite::TLS13_AES_128_GCM_SHA256
                    | rustls::CipherSuite::TLS13_AES_256_GCM_SHA384
            )
        });
    }
    provider
}

pub fn crypto_provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(build_crypto_provider(!has_hardware_aes()))
}

/// Installs `ring` as the process-wide default provider (idempotent). Needed
/// by libraries that build their own rustls config (e.g. reqwest).
pub fn install_default_provider() {
    let _ = build_crypto_provider(!has_hardware_aes()).install_default();
}

/// Builds a validating client config. `extra_ca_pem`: optional private CA.
pub fn client_config(extra_ca_pem: Option<&[u8]>) -> Result<Arc<ClientConfig>, TlsConfigError> {
    let builder = ClientConfig::builder_with_provider(crypto_provider())
        .with_safe_default_protocol_versions()?;
    let config = match extra_ca_pem {
        None => {
            use rustls_platform_verifier::BuilderVerifierExt;
            builder.with_platform_verifier()?.with_no_client_auth()
        }
        Some(pem) => {
            let mut roots = RootCertStore::empty();
            let mut added = 0;
            for cert in CertificateDer::pem_slice_iter(pem) {
                let cert = cert.map_err(|e| TlsConfigError::InvalidCa(e.to_string()))?;
                roots
                    .add(cert)
                    .map_err(|e| TlsConfigError::InvalidCa(e.to_string()))?;
                added += 1;
            }
            if added == 0 {
                return Err(TlsConfigError::InvalidCa("no certificates found".into()));
            }
            builder.with_root_certificates(roots).with_no_client_auth()
        }
    };
    Ok(Arc::new(config))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chacha20_prioritized_without_hw_aes() {
        let p = build_crypto_provider(true);
        assert_eq!(
            p.cipher_suites[0].suite(),
            rustls::CipherSuite::TLS13_CHACHA20_POLY1305_SHA256
        );
        assert!(!p.cipher_suites.iter().any(|cs| matches!(
            cs.suite(),
            rustls::CipherSuite::TLS13_AES_128_GCM_SHA256
                | rustls::CipherSuite::TLS13_AES_256_GCM_SHA384
        )));
        // Hardware-AES hosts keep the stock suite list.
        let stock = rustls::crypto::ring::default_provider().cipher_suites.len();
        assert_eq!(build_crypto_provider(false).cipher_suites.len(), stock);
        assert_eq!(p.cipher_suites.len(), stock - 2);
    }
}
