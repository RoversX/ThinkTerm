//! A security key's assertion as the SSH signature a server checks
//! (OpenSSH's PROTOCOL.u2f): the server signs nothing itself, it checks
//! the key's signature over SHA-256(application) | flags | counter |
//! SHA-256(the data to sign).

use crate::ctap::Assertion;
use crate::keyfile::{SkAlgorithm, SkKey};
use crate::wire::Writer;
use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};

/// The SSH signature blob for `key`'s assertion.
pub fn ssh_signature(key: &SkKey, assertion: &Assertion) -> Result<Vec<u8>> {
    let auth_data = &assertion.auth_data;
    if auth_data.len() < 37 {
        bail!("the security key's authenticator data is too short");
    }
    if auth_data[..32] != Sha256::digest(key.application.as_bytes())[..] {
        bail!("the security key signed for another application");
    }
    if auth_data.len() != 37 {
        // Extensions were signed too, and the SSH signature has no room
        // for them: the server could not check it.
        bail!("the security key added extensions to its signature");
    }
    let flags = auth_data[32];
    let counter = u32::from_be_bytes([auth_data[33], auth_data[34], auth_data[35], auth_data[36]]);
    let signature = match key.algorithm {
        SkAlgorithm::EcdsaP256 => {
            let (r, s) = der_ecdsa(&assertion.signature)?;
            Writer::new().mpint(r).mpint(s).finish()
        }
        SkAlgorithm::Ed25519 => {
            if assertion.signature.len() != 64 {
                bail!("an Ed25519 signature is 64 bytes");
            }
            assertion.signature.clone()
        }
    };
    Ok(Writer::new()
        .string(key.algorithm.key_type())
        .string(signature)
        .u8(flags)
        .u32(counter)
        .finish())
}

/// The r and s of a DER ECDSA signature: SEQUENCE { INTEGER, INTEGER }.
fn der_ecdsa(der: &[u8]) -> Result<(&[u8], &[u8])> {
    let mut rest = der;
    let body = der_take(&mut rest, 0x30).context("not a DER sequence")?;
    if !rest.is_empty() {
        bail!("bytes after the signature");
    }
    let mut body = body;
    let r = der_take(&mut body, 0x02).context("no r")?;
    let s = der_take(&mut body, 0x02).context("no s")?;
    if !body.is_empty() {
        bail!("bytes after s");
    }
    Ok((r, s))
}

fn der_take<'a>(rest: &mut &'a [u8], tag: u8) -> Option<&'a [u8]> {
    let (&found, after) = rest.split_first()?;
    if found != tag {
        return None;
    }
    let (&first, mut after) = after.split_first()?;
    let len = match first {
        len @ 0..=0x7f => len as usize,
        0x81 => {
            let (&len, tail) = after.split_first()?;
            after = tail;
            len as usize
        }
        _ => return None,
    };
    let value = after.get(..len)?;
    *rest = &after[len..];
    Some(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keyfile::FLAG_USER_PRESENCE;
    use crate::wire::Reader;

    fn key(algorithm: SkAlgorithm) -> SkKey {
        SkKey {
            algorithm,
            public: vec![],
            application: "ssh:".into(),
            flags: FLAG_USER_PRESENCE,
            key_handle: vec![],
            comment: String::new(),
        }
    }

    fn auth_data(application: &str, flags: u8, counter: u32) -> Vec<u8> {
        let mut data = Sha256::digest(application.as_bytes()).to_vec();
        data.push(flags);
        data.extend(counter.to_be_bytes());
        data
    }

    #[test]
    fn an_ecdsa_assertion_becomes_mpints_flags_and_counter() {
        // r with its top bit set keeps a zero ahead of it; s is short.
        let der = [
            0x30, 0x0A, 0x02, 0x03, 0x00, 0x80, 0x01, 0x02, 0x03, 0x05, 0x06, 0x07,
        ];
        let blob = ssh_signature(
            &key(SkAlgorithm::EcdsaP256),
            &Assertion {
                auth_data: auth_data("ssh:", 0x01, 42),
                signature: der.to_vec(),
            },
        )
        .unwrap();
        let mut reader = Reader::new(&blob);
        assert_eq!(reader.text().unwrap(), "sk-ecdsa-sha2-nistp256@openssh.com");
        let inner = reader.string().unwrap();
        assert_eq!(inner, [0, 0, 0, 3, 0, 0x80, 1, 0, 0, 0, 3, 5, 6, 7]);
        assert_eq!(reader.u8().unwrap(), 0x01);
        assert_eq!(reader.u32().unwrap(), 42);
        assert!(reader.is_empty());
    }

    #[test]
    fn a_signature_for_another_application_is_refused() {
        let result = ssh_signature(
            &key(SkAlgorithm::Ed25519),
            &Assertion {
                auth_data: auth_data("https://example.com", 0x01, 1),
                signature: vec![0; 64],
            },
        );
        assert!(result.is_err());
    }

    #[test]
    fn signed_extensions_are_refused() {
        let mut data = auth_data("ssh:", 0x81, 1);
        data.extend([0xA0]);
        let result = ssh_signature(
            &key(SkAlgorithm::Ed25519),
            &Assertion {
                auth_data: data,
                signature: vec![0; 64],
            },
        );
        assert!(result.is_err());
    }
}
