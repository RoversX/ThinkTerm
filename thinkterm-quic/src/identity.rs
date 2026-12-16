//! The key pair each end of a connection proves itself with.

use anyhow::Context;
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
use rustls::sign::CertifiedKey;
use std::sync::Arc;

/// How long an Ed25519 public key is as a SubjectPublicKeyInfo: what a
/// raw-public-key handshake carries, and what the two ends pin.
pub const PUBLIC_KEY_LEN: usize = 44;

/// What every Ed25519 SubjectPublicKeyInfo starts with (RFC 8410 §4): the
/// algorithm, id-Ed25519, and the header of the bit string holding the 32
/// bytes of the key.
const ED25519_SPKI_PREFIX: [u8; 12] = [
    0x30, 0x2a, // SEQUENCE, 42 bytes
    0x30, 0x05, // SEQUENCE, 5 bytes: the algorithm
    0x06, 0x03, 0x2b, 0x65, 0x70, // OBJECT IDENTIFIER 1.3.101.112, id-Ed25519
    0x03, 0x21, 0x00, // BIT STRING, 33 bytes, no unused bits
];

/// Whether `key` is an Ed25519 public key as this crate's ends present
/// one: the only kind either end admits or pins.
pub fn is_public_key(key: &[u8]) -> bool {
    key.len() == PUBLIC_KEY_LEN && key.starts_with(&ED25519_SPKI_PREFIX)
}

/// An Ed25519 key pair, made in memory when it is first needed. The
/// private half is never written anywhere, and goes with the process.
#[derive(Clone)]
pub struct Identity {
    /// The key, as the handshake presents it: the public key in place of
    /// a certificate.
    certified: Arc<CertifiedKey>,
}

impl Identity {
    pub fn generate() -> anyhow::Result<Self> {
        // The document holding the private key is wiped when it drops;
        // rustls keeps its own copy, inside the signing key.
        let pkcs8 = aws_lc_rs::signature::Ed25519KeyPair::generate_pkcs8(
            &aws_lc_rs::rand::SystemRandom::new(),
        )
        .map_err(|_| anyhow::anyhow!("could not make a key for QUIC"))?;
        let key = rustls::crypto::aws_lc_rs::sign::any_eddsa_type(&PrivatePkcs8KeyDer::from(
            pkcs8.as_ref(),
        ))
        .context("loading the key made for QUIC")?;
        let public = key
            .public_key()
            .context("the key made for QUIC has no public half")?
            .as_ref()
            .to_vec();
        anyhow::ensure!(
            is_public_key(&public),
            "the key made for QUIC is not an Ed25519 key"
        );
        Ok(Self {
            certified: Arc::new(CertifiedKey::new(vec![CertificateDer::from(public)], key)),
        })
    }

    /// The public half, as the other end pins it.
    pub fn public_key(&self) -> &[u8] {
        self.certified.cert[0].as_ref()
    }

    pub(crate) fn certified(&self) -> Arc<CertifiedKey> {
        Arc::clone(&self.certified)
    }
}

/// The public half only: the private one is never shown.
impl std::fmt::Debug for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Identity")
            .field("public_key", &key_tail(self.public_key()))
            .finish()
    }
}

/// The last bytes of a key, enough to tell two apart in a log line.
pub fn key_tail(key: &[u8]) -> String {
    let tail = &key[key.len().saturating_sub(6)..];
    tail.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_made_key_is_an_ed25519_key_and_each_is_new() {
        let one = Identity::generate().unwrap();
        let two = Identity::generate().unwrap();
        assert!(is_public_key(one.public_key()));
        assert!(is_public_key(two.public_key()));
        assert_ne!(one.public_key(), two.public_key());
    }

    #[test]
    fn only_an_ed25519_key_of_the_right_length_passes() {
        let key = Identity::generate().unwrap().public_key().to_vec();
        assert!(is_public_key(&key));
        assert!(!is_public_key(&key[..43]));
        let mut longer = key.clone();
        longer.push(0);
        assert!(!is_public_key(&longer));
        // An X25519 key (OID 1.3.101.110) is the same length.
        let mut x25519 = key.clone();
        x25519[8] = 0x6e;
        assert!(!is_public_key(&x25519));
        assert!(!is_public_key(&[]));
    }

    #[test]
    fn the_private_key_is_not_shown() {
        let identity = Identity::generate().unwrap();
        let shown = format!("{identity:?}");
        assert!(shown.contains(&key_tail(identity.public_key())), "{shown}");
        assert!(shown.len() < 64, "{shown}");
    }
}
