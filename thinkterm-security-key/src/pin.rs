//! The PIN protocols (CTAP 2.1 §6.5): how a PIN reaches a security key
//! without crossing the cable in the clear, and how a request then proves
//! it was asked for with that PIN.

use aes::cipher::{Array, BlockCipherDecrypt, BlockCipherEncrypt, KeyInit};
use aes::Aes256;
use anyhow::{bail, Context, Result};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

/// One side of a PIN protocol run: this end's key agreement key, and the
/// secret it shares with the security key's.
pub struct PinSession {
    protocol: u8,
    /// What this end sends the key: its public key's x and y.
    pub public: ([u8; 32], [u8; 32]),
    shared: Vec<u8>,
}

impl PinSession {
    /// Agree on a secret with the security key, whose key agreement public
    /// key is `peer_x`, `peer_y`.
    pub fn new(protocol: u8, peer_x: &[u8], peer_y: &[u8]) -> Result<Self> {
        Self::with_secret(protocol, &random_secret(), peer_x, peer_y)
    }

    /// The same, with this end's key agreement key given: a security key
    /// in software takes its side of the protocol this way.
    pub(crate) fn with_secret(
        protocol: u8,
        secret: &p256::SecretKey,
        peer_x: &[u8],
        peer_y: &[u8],
    ) -> Result<Self> {
        if protocol != 1 && protocol != 2 {
            bail!("PIN protocol {protocol} is not supported");
        }
        let mut sec1 = vec![4u8];
        sec1.extend_from_slice(peer_x);
        sec1.extend_from_slice(peer_y);
        let peer = p256::PublicKey::from_sec1_bytes(&sec1)
            .context("the security key's agreement key is not on P-256")?;
        let z = p256::ecdh::diffie_hellman(secret.to_nonzero_scalar(), peer.as_affine());
        let z = z.raw_secret_bytes();
        let shared = match protocol {
            1 => Sha256::digest(z).to_vec(),
            _ => {
                let hkdf = hkdf::Hkdf::<Sha256>::new(Some(&[0u8; 32]), z);
                let mut shared = vec![0u8; 64];
                hkdf.expand(b"CTAP2 HMAC key", &mut shared[..32])
                    .expect("32 bytes is a valid HKDF length");
                hkdf.expand(b"CTAP2 AES key", &mut shared[32..])
                    .expect("32 bytes is a valid HKDF length");
                shared
            }
        };
        let point = secret.public_key().to_sec1_bytes();
        let mut x = [0u8; 32];
        let mut y = [0u8; 32];
        x.copy_from_slice(&point[1..33]);
        y.copy_from_slice(&point[33..65]);
        Ok(Self {
            protocol,
            public: (x, y),
            shared,
        })
    }

    pub fn protocol(&self) -> u8 {
        self.protocol
    }

    fn aes_key(&self) -> &[u8] {
        match self.protocol {
            1 => &self.shared,
            _ => &self.shared[32..],
        }
    }

    /// `data`, a whole number of AES blocks, encrypted for the key.
    pub fn encrypt(&self, data: &[u8]) -> Vec<u8> {
        match self.protocol {
            1 => cbc_encrypt(self.aes_key(), &[0u8; 16], data),
            _ => {
                let iv = crate::keyfile::random_bytes::<16>();
                let mut out = iv.to_vec();
                out.extend(cbc_encrypt(self.aes_key(), &iv, data));
                out
            }
        }
    }

    pub fn decrypt(&self, data: &[u8]) -> Result<Vec<u8>> {
        match self.protocol {
            1 => cbc_decrypt(self.aes_key(), &[0u8; 16], data),
            _ => {
                if data.len() < 16 {
                    bail!("short ciphertext");
                }
                let (iv, rest) = data.split_at(16);
                cbc_decrypt(self.aes_key(), iv, rest)
            }
        }
    }

    /// The PIN as the key compares it: the first 16 bytes of its SHA-256,
    /// encrypted.
    pub fn pin_hash_enc(&self, pin: &str) -> Vec<u8> {
        let hash = Sha256::digest(pin.as_bytes());
        self.encrypt(&hash[..16])
    }
}

/// A new P-256 key for one key agreement.
pub(crate) fn random_secret() -> p256::SecretKey {
    loop {
        let bytes = crate::keyfile::random_bytes::<32>();
        if let Ok(secret) = p256::SecretKey::from_slice(&bytes) {
            return secret;
        }
    }
}

/// Proof that a request is asked for by whoever has the PIN token.
pub fn authenticate(protocol: u8, token: &[u8], message: &[u8]) -> Vec<u8> {
    let mut mac = Hmac::<Sha256>::new_from_slice(token).expect("HMAC takes any key length");
    mac.update(message);
    let tag = mac.finalize().into_bytes();
    match protocol {
        1 => tag[..16].to_vec(),
        _ => tag.to_vec(),
    }
}

fn cbc_encrypt(key: &[u8], iv: &[u8], data: &[u8]) -> Vec<u8> {
    let cipher = Aes256::new_from_slice(key).expect("a 32-byte AES key");
    let mut previous = [0u8; 16];
    previous.copy_from_slice(iv);
    let mut out = Vec::with_capacity(data.len());
    for chunk in data.chunks(16) {
        let mut block = Array([0u8; 16]);
        for (i, byte) in chunk.iter().enumerate() {
            block[i] = byte ^ previous[i];
        }
        cipher.encrypt_block(&mut block);
        previous.copy_from_slice(&block);
        out.extend_from_slice(&block);
    }
    out
}

fn cbc_decrypt(key: &[u8], iv: &[u8], data: &[u8]) -> Result<Vec<u8>> {
    if !data.len().is_multiple_of(16) {
        bail!("ciphertext is not a whole number of blocks");
    }
    let cipher = Aes256::new_from_slice(key).expect("a 32-byte AES key");
    let mut previous = [0u8; 16];
    previous.copy_from_slice(iv);
    let mut out = Vec::with_capacity(data.len());
    for chunk in data.chunks(16) {
        let mut block = Array([0u8; 16]);
        block.copy_from_slice(chunk);
        cipher.decrypt_block(&mut block);
        for i in 0..16 {
            out.push(block[i] ^ previous[i]);
        }
        previous.copy_from_slice(chunk);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cbc_matches_the_nist_vector() {
        // NIST SP 800-38A F.2.5, CBC-AES256.Encrypt, first block.
        let key = hex("603deb1015ca71be2b73aef0857d77811f352c073b6108d72d9810a30914dff4");
        let iv = hex("000102030405060708090a0b0c0d0e0f");
        let plain = hex("6bc1bee22e409f96e93d7e117393172a");
        let cipher = cbc_encrypt(&key, &iv, &plain);
        assert_eq!(cipher, hex("f58c4c04d6e5f1ba779eabfb5f7bfbd6"));
        assert_eq!(cbc_decrypt(&key, &iv, &cipher).unwrap(), plain);
    }

    #[test]
    fn both_ends_agree_on_the_secret() {
        // The other end, as a security key would hold it.
        let key_secret = p256::SecretKey::from_slice(&[7u8; 32]).unwrap();
        let key_point = key_secret.public_key().to_sec1_bytes();
        for protocol in [1, 2] {
            let session = PinSession::new(protocol, &key_point[1..33], &key_point[33..]).unwrap();
            let mut ours = vec![4u8];
            ours.extend(session.public.0);
            ours.extend(session.public.1);
            let ours = p256::PublicKey::from_sec1_bytes(&ours).unwrap();
            let z = p256::ecdh::diffie_hellman(key_secret.to_nonzero_scalar(), ours.as_affine());
            let theirs = match protocol {
                1 => Sha256::digest(z.raw_secret_bytes()).to_vec(),
                _ => {
                    let hkdf = hkdf::Hkdf::<Sha256>::new(Some(&[0u8; 32]), z.raw_secret_bytes());
                    let mut shared = vec![0u8; 64];
                    hkdf.expand(b"CTAP2 HMAC key", &mut shared[..32]).unwrap();
                    hkdf.expand(b"CTAP2 AES key", &mut shared[32..]).unwrap();
                    shared
                }
            };
            assert_eq!(session.shared, theirs);
            let sealed = session.encrypt(&[5u8; 32]);
            assert_eq!(session.decrypt(&sealed).unwrap(), vec![5u8; 32]);
        }
    }

    #[test]
    fn protocol_one_proofs_are_sixteen_bytes() {
        assert_eq!(authenticate(1, &[1; 32], b"x").len(), 16);
        assert_eq!(authenticate(2, &[1; 32], b"x").len(), 32);
    }

    fn hex(text: &str) -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
            .collect()
    }
}
