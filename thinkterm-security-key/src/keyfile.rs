//! Security key "private" key files, as `ssh-keygen -t ecdsa-sk` and
//! `-t ed25519-sk` write them. The secret stays on the key: the file holds
//! the public key, the application it was made for and the key handle the
//! security key needs back to sign.

use crate::wire::{Reader, Writer};
use anyhow::{bail, Context, Result};
use base64::Engine;

const BEGIN: &str = "-----BEGIN OPENSSH PRIVATE KEY-----";
const END: &str = "-----END OPENSSH PRIVATE KEY-----";
const MAGIC: &[u8] = b"openssh-key-v1\0";

/// The key asks for a touch to sign (`SSH_SK_USER_PRESENCE_REQD`).
pub const FLAG_USER_PRESENCE: u8 = 0x01;
/// The key asks for its PIN, or a fingerprint, to sign
/// (`SSH_SK_USER_VERIFICATION_REQD`): made with `-O verify-required`.
pub const FLAG_USER_VERIFICATION: u8 = 0x04;
/// The credential is kept on the key itself (`SSH_SK_RESIDENT_KEY`).
pub const FLAG_RESIDENT: u8 = 0x20;

/// The algorithms a security key signs SSH sign-ins with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkAlgorithm {
    /// `sk-ecdsa-sha2-nistp256@openssh.com`: every FIDO key has it.
    EcdsaP256,
    /// `sk-ssh-ed25519@openssh.com`: newer keys.
    Ed25519,
}

impl SkAlgorithm {
    pub fn key_type(self) -> &'static str {
        match self {
            Self::EcdsaP256 => "sk-ecdsa-sha2-nistp256@openssh.com",
            Self::Ed25519 => "sk-ssh-ed25519@openssh.com",
        }
    }

    pub fn of_key_type(key_type: &str) -> Option<Self> {
        match key_type {
            "sk-ecdsa-sha2-nistp256@openssh.com" => Some(Self::EcdsaP256),
            "sk-ssh-ed25519@openssh.com" => Some(Self::Ed25519),
            _ => None,
        }
    }

    /// Its COSE algorithm number, as CTAP names it.
    pub fn cose(self) -> i64 {
        match self {
            Self::EcdsaP256 => -7,
            Self::Ed25519 => -8,
        }
    }
}

/// One security key credential, as its key file has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkKey {
    pub algorithm: SkAlgorithm,
    /// The public key: an uncompressed P-256 point, or 32 Ed25519 bytes.
    pub public: Vec<u8>,
    /// What the credential was made for: `ssh:` unless chosen otherwise.
    pub application: String,
    pub flags: u8,
    /// What the security key needs back to find its secret.
    pub key_handle: Vec<u8>,
    pub comment: String,
}

impl SkKey {
    /// The public key as the SSH wire format has it.
    pub fn public_blob(&self) -> Vec<u8> {
        let mut writer = Writer::new();
        writer.string(self.algorithm.key_type());
        if self.algorithm == SkAlgorithm::EcdsaP256 {
            writer.string("nistp256");
        }
        writer
            .string(&self.public)
            .string(&self.application)
            .finish()
    }

    /// The line for `authorized_keys`.
    pub fn public_line(&self) -> String {
        let encoded = base64::engine::general_purpose::STANDARD.encode(self.public_blob());
        if self.comment.is_empty() {
            format!("{} {encoded}", self.algorithm.key_type())
        } else {
            format!("{} {encoded} {}", self.algorithm.key_type(), self.comment)
        }
    }

    /// Whether signing needs the key's PIN.
    pub fn needs_verification(&self) -> bool {
        self.flags & FLAG_USER_VERIFICATION != 0
    }

    /// Whether signing needs a touch. Off only for keys made with
    /// `-O no-touch-required`, which the server must allow too.
    pub fn needs_presence(&self) -> bool {
        self.flags & FLAG_USER_PRESENCE != 0
    }

    /// The key file `ssh-keygen` would write for this credential.
    pub fn private_file(&self) -> String {
        let check = u32::from_ne_bytes(random_bytes::<4>());
        let mut private = Writer::new();
        private
            .u32(check)
            .u32(check)
            .string(self.algorithm.key_type());
        if self.algorithm == SkAlgorithm::EcdsaP256 {
            private.string("nistp256");
        }
        private
            .string(&self.public)
            .string(&self.application)
            .u8(self.flags)
            .string(&self.key_handle)
            .string([]) // reserved
            .string(&self.comment);
        let mut private = private.finish();
        // Padded to the cipher's block size, eight for "none".
        let mut pad = 1u8;
        while !private.len().is_multiple_of(8) {
            private.push(pad);
            pad += 1;
        }
        let body = Writer::new()
            .raw(MAGIC)
            .string("none")
            .string("none")
            .string([])
            .u32(1)
            .string(self.public_blob())
            .string(private)
            .finish();
        let encoded = base64::engine::general_purpose::STANDARD.encode(body);
        let mut text = String::from(BEGIN);
        text.push('\n');
        for line in encoded.as_bytes().chunks(70) {
            text.push_str(std::str::from_utf8(line).expect("base64 is ASCII"));
            text.push('\n');
        }
        text.push_str(END);
        text.push('\n');
        text
    }
}

/// Why a key file could not be read as a security key's.
#[derive(Debug, thiserror::Error)]
pub enum KeyFileError {
    /// An ordinary key, or not a key at all: not this crate's to sign with.
    #[error("not a security key")]
    NotSecurityKey,
    /// A security key file kept under a passphrase.
    #[error("the security key file is protected with a passphrase")]
    Encrypted,
    #[error("{0:#}")]
    Malformed(anyhow::Error),
}

/// The security key credential in `text`, an OpenSSH private key file.
pub fn parse_private_file(text: &str) -> std::result::Result<SkKey, KeyFileError> {
    let Some(body) = text
        .split_once(BEGIN)
        .and_then(|(_, rest)| rest.split_once(END))
        .map(|(body, _)| body)
    else {
        return Err(KeyFileError::NotSecurityKey);
    };
    let body: String = body.chars().filter(|c| !c.is_whitespace()).collect();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(body)
        .map_err(|err| KeyFileError::Malformed(err.into()))?;
    let malformed = KeyFileError::Malformed;
    let rest = bytes
        .strip_prefix(MAGIC)
        .ok_or_else(|| malformed(anyhow::anyhow!("not an OpenSSH key file")))?;
    let mut reader = Reader::new(rest);
    let cipher = reader.text().map_err(malformed)?;
    let _kdf = reader.string().map_err(malformed)?;
    let _kdf_options = reader.string().map_err(malformed)?;
    if reader.u32().map_err(malformed)? != 1 {
        return Err(malformed(anyhow::anyhow!("more than one key in the file")));
    }
    let public = reader.string().map_err(malformed)?;
    let key_type = Reader::new(public).text().map_err(malformed)?;
    if SkAlgorithm::of_key_type(key_type).is_none() {
        return Err(KeyFileError::NotSecurityKey);
    }
    if cipher != "none" {
        return Err(KeyFileError::Encrypted);
    }
    let private = reader.string().map_err(malformed)?;
    read_private_section(private).map_err(malformed)
}

fn read_private_section(private: &[u8]) -> Result<SkKey> {
    let mut reader = Reader::new(private);
    if reader.u32()? != reader.u32()? {
        bail!("the key file's check numbers differ");
    }
    let key_type = reader.text()?;
    let algorithm = SkAlgorithm::of_key_type(key_type).context("not a security key")?;
    if algorithm == SkAlgorithm::EcdsaP256 && reader.text()? != "nistp256" {
        bail!("an ECDSA security key on a curve other than P-256");
    }
    let public = reader.string()?.to_vec();
    let application = reader.text()?.to_string();
    let flags = reader.u8()?;
    let key_handle = reader.string()?.to_vec();
    let _reserved = reader.string()?;
    let comment = reader.text().unwrap_or_default().to_string();
    check_public(algorithm, &public)?;
    Ok(SkKey {
        algorithm,
        public,
        application,
        flags,
        key_handle,
        comment,
    })
}

fn check_public(algorithm: SkAlgorithm, public: &[u8]) -> Result<()> {
    match algorithm {
        SkAlgorithm::EcdsaP256 if public.len() == 65 && public[0] == 4 => Ok(()),
        SkAlgorithm::Ed25519 if public.len() == 32 => Ok(()),
        _ => bail!("a malformed public key"),
    }
}

/// The security key public key in `blob`, as the SSH wire format has it,
/// with what it was made for; `None` for any other kind of key.
pub fn parse_public_blob(blob: &[u8]) -> Option<(SkAlgorithm, Vec<u8>, String)> {
    let mut reader = Reader::new(blob);
    let algorithm = SkAlgorithm::of_key_type(reader.text().ok()?)?;
    if algorithm == SkAlgorithm::EcdsaP256 && reader.text().ok()? != "nistp256" {
        return None;
    }
    let public = reader.string().ok()?.to_vec();
    let application = reader.text().ok()?.to_string();
    check_public(algorithm, &public).ok()?;
    reader
        .is_empty()
        .then_some((algorithm, public, application))
}

pub(crate) fn random_bytes<const N: usize>() -> [u8; N] {
    let mut bytes = [0u8; N];
    getrandom::fill(&mut bytes).expect("the system has randomness");
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(algorithm: SkAlgorithm) -> SkKey {
        SkKey {
            algorithm,
            public: match algorithm {
                SkAlgorithm::EcdsaP256 => {
                    let mut point = vec![4u8];
                    point.extend([7u8; 64]);
                    point
                }
                SkAlgorithm::Ed25519 => vec![9u8; 32],
            },
            application: "ssh:".into(),
            flags: FLAG_USER_PRESENCE,
            key_handle: (0..64).collect(),
            comment: "me@desk".into(),
        }
    }

    #[test]
    fn a_written_key_file_reads_back() {
        for algorithm in [SkAlgorithm::EcdsaP256, SkAlgorithm::Ed25519] {
            let key = key(algorithm);
            let text = key.private_file();
            assert!(text.starts_with(BEGIN));
            assert_eq!(parse_private_file(&text).unwrap(), key);
            assert_eq!(
                parse_public_blob(&key.public_blob()),
                Some((algorithm, key.public.clone(), "ssh:".to_string()))
            );
        }
    }

    #[test]
    fn the_public_line_names_the_key_type() {
        let line = key(SkAlgorithm::Ed25519).public_line();
        assert!(line.starts_with("sk-ssh-ed25519@openssh.com AAAA"));
        assert!(line.ends_with(" me@desk"));
    }

    #[test]
    fn other_keys_are_not_security_keys() {
        assert!(matches!(
            parse_private_file("-----BEGIN RSA PRIVATE KEY-----\nAAAA\n"),
            Err(KeyFileError::NotSecurityKey)
        ));
        // An ordinary ed25519 key file.
        let public = Writer::new()
            .string("ssh-ed25519")
            .string([1u8; 32])
            .finish();
        let body = Writer::new()
            .raw(MAGIC)
            .string("none")
            .string("none")
            .string([])
            .u32(1)
            .string(public)
            .string([0u8; 8])
            .finish();
        let text = format!(
            "{BEGIN}\n{}\n{END}\n",
            base64::engine::general_purpose::STANDARD.encode(body)
        );
        assert!(matches!(
            parse_private_file(&text),
            Err(KeyFileError::NotSecurityKey)
        ));
    }

    #[test]
    fn an_encrypted_security_key_file_says_so() {
        let key = key(SkAlgorithm::EcdsaP256);
        let body = Writer::new()
            .raw(MAGIC)
            .string("aes256-ctr")
            .string("bcrypt")
            .string([0u8; 8])
            .u32(1)
            .string(key.public_blob())
            .string([0u8; 32])
            .finish();
        let text = format!(
            "{BEGIN}\n{}\n{END}\n",
            base64::engine::general_purpose::STANDARD.encode(body)
        );
        assert!(matches!(
            parse_private_file(&text),
            Err(KeyFileError::Encrypted)
        ));
    }
}
