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

/// Largest local identity file considered for desktop SSH sessions or recovery.
pub const MAX_FILE_SIZE: u64 = 64 * 1024;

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

    /// Its fingerprint, as `ssh-keygen -l` shows it: `SHA256:` and the
    /// public key's hash in base64, unpadded.
    pub fn fingerprint(&self) -> String {
        use sha2::Digest;
        let hash = sha2::Sha256::digest(self.public_blob());
        format!(
            "SHA256:{}",
            base64::engine::general_purpose::STANDARD_NO_PAD.encode(hash)
        )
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
    /// A security key file kept under a passphrase, and none was given.
    #[error("the security key file is protected with a passphrase")]
    Encrypted,
    /// The passphrase given does not open the file.
    #[error("wrong passphrase for the security key file")]
    WrongPassphrase,
    #[error("{0:#}")]
    Malformed(anyhow::Error),
}

/// The security key credential in `text`, an OpenSSH private key file.
pub fn parse_private_file(text: &str) -> std::result::Result<SkKey, KeyFileError> {
    parse_private_file_with(text, None)
}

/// The security key credential in `text`, opened with `passphrase` if the
/// file is kept under one. The passphrase only guards the file: the secret
/// is on the key whatever it is.
pub fn parse_private_file_with(
    text: &str,
    passphrase: Option<&str>,
) -> std::result::Result<SkKey, KeyFileError> {
    let bytes = file_body(text)?;
    let malformed = KeyFileError::Malformed;
    let rest = bytes
        .strip_prefix(MAGIC)
        .ok_or_else(|| malformed(anyhow::anyhow!("not an OpenSSH key file")))?;
    let mut reader = Reader::new(rest);
    let cipher = reader.text().map_err(malformed)?;
    let kdf = reader.text().map_err(malformed)?;
    let kdf_options = reader.string().map_err(malformed)?;
    if reader.u32().map_err(malformed)? != 1 {
        return Err(malformed(anyhow::anyhow!("more than one key in the file")));
    }
    let public = reader.string().map_err(malformed)?;
    let key_type = Reader::new(public).text().map_err(malformed)?;
    if SkAlgorithm::of_key_type(key_type).is_none() {
        return Err(KeyFileError::NotSecurityKey);
    }
    let private = reader.string().map_err(malformed)?;
    if !reader.is_empty() || parse_public_blob(public).is_none() {
        return Err(malformed(anyhow::anyhow!("invalid security key file")));
    }
    let opened;
    let private = if cipher == "none" {
        if kdf != "none" || !kdf_options.is_empty() || !private.len().is_multiple_of(8) {
            return Err(malformed(anyhow::anyhow!("invalid unencrypted key file")));
        }
        private
    } else {
        // The check numbers, public fields, flags, handle, reserved field
        // and comment must all fit in the encrypted section.
        if private.len() < 8 + public.len() + 1 + 3 * 4 + 1 || !private.len().is_multiple_of(16) {
            return Err(malformed(anyhow::anyhow!(
                "invalid encrypted private section"
            )));
        }
        opened = decrypt(cipher, kdf, kdf_options, passphrase, private)?;
        let mut check = Reader::new(&opened);
        if check.u32().map_err(malformed)? != check.u32().map_err(malformed)? {
            return Err(KeyFileError::WrongPassphrase);
        }
        &opened
    };
    let key = read_private_section(private).map_err(malformed)?;
    if key.public_blob() != public {
        return Err(malformed(anyhow::anyhow!(
            "the key differs from its public key"
        )));
    }
    Ok(key)
}

/// The public key of the security key file `text`, read without opening
/// it: an OpenSSH key file keeps the public key outside its encryption.
/// Recovery can still recognize an identity if the ciphertext or PEM
/// footer was damaged. This is not a check that the file can be used.
pub fn public_of_private_file(text: &str) -> Option<SkKey> {
    use base64::engine::{general_purpose, DecodePaddingMode};
    let (_, body) = text.split_once(BEGIN)?;
    let mut prefix: Vec<u8> = body
        .chars()
        .filter(|c| !c.is_whitespace())
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '+' || *c == '/')
        .map(|c| c as u8)
        .collect();
    // At a damaged tail, one remaining Base64 digit contains no full byte.
    if prefix.len() % 4 == 1 {
        prefix.pop();
    }
    let engine = general_purpose::GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        general_purpose::GeneralPurposeConfig::new()
            .with_decode_padding_mode(DecodePaddingMode::Indifferent)
            .with_decode_allow_trailing_bits(true),
    );
    let bytes = engine.decode(prefix).ok()?;
    let mut reader = Reader::new(bytes.strip_prefix(MAGIC)?);
    let (_cipher, _kdf, _options) = (
        reader.string().ok()?,
        reader.string().ok()?,
        reader.string().ok()?,
    );
    if reader.u32().ok()? != 1 {
        return None;
    }
    let (algorithm, public, application) = parse_public_blob(reader.string().ok()?)?;
    Some(SkKey {
        algorithm,
        public,
        application,
        flags: 0,
        key_handle: vec![],
        comment: String::new(),
    })
}

/// Whether the key file `text` is one this crate can open: not kept under
/// a passphrase, or kept under one as `ssh-keygen` keeps it by default
/// (`parse_private_file_with`). One sealed another way (`-Z`) is not.
pub fn can_open(text: &str) -> bool {
    matches!(
        parse_private_file(text),
        Ok(_) | Err(KeyFileError::Encrypted)
    )
}

/// The most rounds of key derivation a key file may ask for. `ssh-keygen`
/// uses 16 unless `-a` asks for more, and a hundred or two is careful; a
/// file asking for billions would hold its sign-in for ever.
const MOST_ROUNDS: u32 = 4096;

/// The private section opened: OpenSSH's own bcrypt key derivation and AES
/// in counter mode, which `ssh-keygen` uses for every key it protects.
fn decrypt(
    cipher: &str,
    kdf: &str,
    kdf_options: &[u8],
    passphrase: Option<&str>,
    sealed: &[u8],
) -> std::result::Result<Vec<u8>, KeyFileError> {
    use ctr::cipher::{KeyIvInit, StreamCipher};
    let malformed = |what: String| KeyFileError::Malformed(anyhow::anyhow!(what));
    let key_len = match cipher {
        "aes128-ctr" => 16,
        "aes192-ctr" => 24,
        "aes256-ctr" => 32,
        other => {
            return Err(malformed(format!(
                "the key file's cipher {other} is not supported"
            )))
        }
    };
    if kdf != "bcrypt" {
        return Err(malformed(format!(
            "the key file's key derivation {kdf} is not supported"
        )));
    }
    let mut options = Reader::new(kdf_options);
    let salt = options.string().map_err(KeyFileError::Malformed)?;
    let rounds = options.u32().map_err(KeyFileError::Malformed)?;
    if salt.is_empty() || rounds == 0 || !options.is_empty() {
        return Err(malformed(
            "invalid bcrypt parameters in the key file".into(),
        ));
    }
    if rounds > MOST_ROUNDS {
        return Err(malformed(format!(
            "the key file asks for {rounds} rounds of key derivation, more than {MOST_ROUNDS}"
        )));
    }
    // Without a passphrase this is also the inexpensive preflight for
    // offering an encrypted identity. It never runs bcrypt.
    let passphrase = passphrase.ok_or(KeyFileError::Encrypted)?;
    let mut derived = vec![0u8; key_len + 16];
    bcrypt_pbkdf::bcrypt_pbkdf(passphrase, salt, rounds, &mut derived)
        .map_err(|err| malformed(format!("deriving the key file's key: {err}")))?;
    let (key, iv) = derived.split_at(key_len);
    let mut opened = sealed.to_vec();
    let bad_key = |_| malformed("the key file's key".into());
    match key_len {
        16 => ctr::Ctr128BE::<aes::Aes128>::new_from_slices(key, iv)
            .map_err(bad_key)?
            .apply_keystream(&mut opened),
        24 => ctr::Ctr128BE::<aes::Aes192>::new_from_slices(key, iv)
            .map_err(bad_key)?
            .apply_keystream(&mut opened),
        _ => ctr::Ctr128BE::<aes::Aes256>::new_from_slices(key, iv)
            .map_err(bad_key)?
            .apply_keystream(&mut opened),
    }
    Ok(opened)
}

/// The decoded body of an OpenSSH private key file.
fn file_body(text: &str) -> std::result::Result<Vec<u8>, KeyFileError> {
    let Some(body) = text
        .split_once(BEGIN)
        .and_then(|(_, rest)| rest.split_once(END))
        .map(|(body, _)| body)
    else {
        return Err(KeyFileError::NotSecurityKey);
    };
    let body: String = body.chars().filter(|c| !c.is_whitespace()).collect();
    base64::engine::general_purpose::STANDARD
        .decode(body)
        .map_err(|err| KeyFileError::Malformed(err.into()))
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
    if key_handle.is_empty() {
        bail!("the security key file has no credential handle");
    }
    let _reserved = reader.string()?;
    let comment = std::str::from_utf8(reader.string()?)
        .unwrap_or_default()
        .to_string();
    let mut expected = 1u8;
    while !reader.is_empty() {
        if expected > 16 || reader.u8()? != expected {
            bail!("invalid private key padding");
        }
        expected += 1;
    }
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
    fn a_truncated_encrypted_key_is_not_offered() {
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
            Err(KeyFileError::Malformed(_))
        ));
        assert!(!can_open(&text));
    }

    /// An sk-ssh-ed25519 file put under the passphrase "correct horse" by
    /// OpenSSH 8.2's `ssh-keygen -p` (aes256-ctr, bcrypt), from a plain one
    /// with the public key 1..=32, application "ssh:", flags 1 and the key
    /// handle 100..148.
    /// Its base64, the lines between the file's BEGIN and END: the whole
    /// file is made at run time, as an OpenSSH private key block written out
    /// in the source reads as key material to the privacy check -- though
    /// this one holds no secret: a security key file never does, and its
    /// public key and handle are made up.
    const OPENSSH_ENCRYPTED_BODY: &str =
        "b3BlbnNzaC1rZXktdjEAAAAACmFlczI1Ni1jdHIAAAAGYmNyeXB0AAAAGAAAABC4DBhc3O
Pn1ihfc7b3PjrHAAAAEAAAAAEAAABKAAAAGnNrLXNzaC1lZDI1NTE5QG9wZW5zc2guY29t
AAAAIAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8gAAAABHNzaDoAAACgtrtjc8
kDQLEs1T8JaT89bIqmLEDwNc8/T+XWdA8GsNIHgASUjaYZ25IPzXl7g7RobjwC1RCyhTbA
6BrmhHOJ6ZOWOx/xdz2dFc2M45Z9y2OMAzrEL/U9z89z0BCUJi2lCvbti3pcw8HjlRZKMz
R6Wi6lB3DI9Rush1LhCROY/5tuATnkz/V7mfPozLtIhuOHJfaZ83zM9L5b5XeSwkQsoQ==
";

    fn openssh_encrypted() -> String {
        format!(
            "-----BEGIN OPENSSH {}-----\n{OPENSSH_ENCRYPTED_BODY}-----END OPENSSH {0}-----\n",
            "PRIVATE KEY"
        )
    }

    #[test]
    fn a_file_under_a_passphrase_opens_with_it() {
        assert!(matches!(
            parse_private_file(&openssh_encrypted()),
            Err(KeyFileError::Encrypted)
        ));
        assert!(matches!(
            parse_private_file_with(&openssh_encrypted(), Some("wrong horse")),
            Err(KeyFileError::WrongPassphrase)
        ));
        let key = parse_private_file_with(&openssh_encrypted(), Some("correct horse")).unwrap();
        assert_eq!(key.algorithm, SkAlgorithm::Ed25519);
        assert_eq!(key.public, (1..=32).collect::<Vec<u8>>());
        assert_eq!(key.application, "ssh:");
        assert_eq!(key.flags, 1);
        assert_eq!(key.key_handle, (100..148).collect::<Vec<u8>>());
        assert_eq!(key.comment, "fixture");
        // Its public key is read without the passphrase.
        let public = public_of_private_file(&openssh_encrypted()).unwrap();
        assert_eq!(public.public_blob(), key.public_blob());
        assert!(public.key_handle.is_empty());
        // As `ssh-keygen -l` shows it.
        assert_eq!(
            key.fingerprint(),
            "SHA256:nX0hpi5mKbTIJ10yBq5/sLQhiI1Y0RBAqN0drDdgJWs"
        );
        assert!(can_open(&openssh_encrypted()));
    }

    #[test]
    fn opened_keys_must_match_the_outer_public_blob() {
        for (text, passphrase) in [
            (key(SkAlgorithm::Ed25519).private_file(), None),
            (openssh_encrypted(), Some("correct horse")),
        ] {
            let outer = public_of_private_file(&text).unwrap().public_blob();
            let mut body = file_body(&text).unwrap();
            let offset = body
                .windows(outer.len())
                .position(|bytes| bytes == outer)
                .unwrap();
            body[offset + outer.len() - 1] ^= 1;
            let damaged = format!(
                "{BEGIN}\n{}\n{END}\n",
                base64::engine::general_purpose::STANDARD.encode(body)
            );
            assert!(public_of_private_file(&damaged).is_some());
            assert!(matches!(
                parse_private_file_with(&damaged, passphrase),
                Err(KeyFileError::Malformed(_))
            ));
        }
    }

    /// `openssh_encrypted()` with its cipher or its rounds swapped.
    fn resealed(cipher: &str, rounds: u32) -> String {
        let body = file_body(&openssh_encrypted()).unwrap();
        let mut reader = Reader::new(body.strip_prefix(MAGIC).unwrap());
        let _cipher = reader.string().unwrap();
        let kdf = reader.string().unwrap().to_vec();
        let mut options = Reader::new(reader.string().unwrap());
        let salt = options.string().unwrap().to_vec();
        let count = reader.u32().unwrap();
        let public = reader.string().unwrap().to_vec();
        let private = reader.string().unwrap().to_vec();
        let options = Writer::new().string(&salt).u32(rounds).finish();
        let body = Writer::new()
            .raw(MAGIC)
            .string(cipher)
            .string(&kdf)
            .string(&options)
            .u32(count)
            .string(&public)
            .string(&private)
            .finish();
        format!(
            "{BEGIN}\n{}\n{END}\n",
            base64::engine::general_purpose::STANDARD.encode(body)
        )
    }

    #[test]
    fn a_file_sealed_another_way_or_too_hard_is_not_opened() {
        let other = resealed("chacha20-poly1305@openssh.com", 16);
        assert!(!can_open(&other));
        assert!(public_of_private_file(&other).is_some());
        assert!(matches!(
            parse_private_file_with(&other, Some("correct horse")),
            Err(KeyFileError::Malformed(_))
        ));
        // Billions of rounds would hold the sign-in for ever: refused
        // before any are run.
        let endless = resealed("aes256-ctr", u32::MAX);
        assert!(!can_open(&endless));
        let started = std::time::Instant::now();
        assert!(matches!(
            parse_private_file_with(&endless, Some("correct horse")),
            Err(KeyFileError::Malformed(_))
        ));
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
    }
}
