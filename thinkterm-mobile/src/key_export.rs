//! A host's private key handed out as a file: the host editor's Export.
//! The phones ask for their owner's own check first and write the file
//! where the owner picks; this says what the file is and makes its text.

use russh::keys::ssh_key::{Algorithm, LineEnding, PrivateKey};
use thinkterm_security_key::{KeyFileError, SkAlgorithm};

/// What the export of a private key starts from.
#[derive(uniffi::Record, Debug, PartialEq, Eq)]
pub struct KeyExport {
    /// The name its file is offered under: OpenSSH's own for a key of its
    /// kind, then the host's, as the phone keeps a key for each host
    /// ("id_ed25519_web").
    pub file_name: String,
    /// Locked with a passphrase already: it goes out as kept.
    pub locked: bool,
    /// A security key's file, which names a credential the security key
    /// keeps: it goes out as kept, and signs only with that key at hand.
    pub security_key: bool,
}

/// What exporting `pem`, the key a host signs in with, starts from.
/// `passphrase` is the key's own, if it has one, and `host` the host's
/// name. None when the text is not a key this app reads.
#[uniffi::export]
pub fn key_export(pem: String, passphrase: Option<String>, host: String) -> Option<KeyExport> {
    let facts = facts(&kept(&pem), passphrase.as_deref().filter(|p| !p.is_empty()))?;
    Some(KeyExport {
        file_name: file_name(facts.kind, &host),
        locked: facts.locked,
        security_key: facts.security_key,
    })
}

/// The exported file's text: the key as kept or, given `lock_with`,
/// locked with it the way ssh-keygen locks a key (OpenSSH's format,
/// bcrypt and AES-256-CTR). Only an open key that is not a security key's
/// is locked here. None for text that is not a key, and, given
/// `lock_with`, for a key that is locked already or a security key's.
#[uniffi::export]
pub fn export_ssh_key(
    pem: String,
    passphrase: Option<String>,
    lock_with: Option<String>,
) -> Option<String> {
    let text = kept(&pem);
    let facts = facts(&text, passphrase.as_deref().filter(|p| !p.is_empty()))?;
    let Some(lock_with) = lock_with.filter(|p| !p.is_empty()) else {
        return Some(text);
    };
    if facts.locked || facts.security_key {
        return None;
    }
    // OpenSSH's own format is read as it is, whatever kind of key this
    // build signs with; the others are opened as a sign-in opens them.
    let key = match PrivateKey::from_openssh(&text) {
        Ok(key) => key,
        Err(_) => russh::keys::decode_secret_key(&text, None).ok()?,
    };
    let locked = key
        .encrypt(
            &mut crate::SysRng(ring::rand::SystemRandom::new()),
            lock_with.as_bytes(),
        )
        .ok()?;
    Some(locked.to_openssh(LineEnding::LF).ok()?.to_string())
}

/// The key's text as a file has it: what was pasted around it gone, `\n`
/// at each line's end, the last one too, which OpenSSH wants.
fn kept(pem: &str) -> String {
    let mut text = pem.trim().replace("\r\n", "\n");
    text.push('\n');
    text
}

struct Facts {
    kind: &'static str,
    locked: bool,
    security_key: bool,
}

fn facts(text: &str, passphrase: Option<&str>) -> Option<Facts> {
    // A security key's file says what it is outside its lock.
    match thinkterm_security_key::parse_private_file_with(text, None) {
        Ok(key) => {
            return Some(Facts {
                kind: security_key_kind(key.algorithm),
                locked: false,
                security_key: true,
            })
        }
        Err(KeyFileError::Encrypted) => {
            let key = crate::security_key::public_of(text)?;
            return Some(Facts {
                kind: security_key_kind(key.algorithm),
                locked: true,
                security_key: true,
            });
        }
        Err(KeyFileError::NotSecurityKey) => {}
        Err(_) => return None,
    }
    // So does OpenSSH's own format, for any key.
    if let Ok(key) = PrivateKey::from_openssh(text) {
        return Some(Facts {
            kind: kind(&key.algorithm()),
            locked: key.is_encrypted(),
            security_key: false,
        });
    }
    // The others (PKCS#1, PKCS#8, PuTTY's) are known once opened: one that
    // opens only with its passphrase is locked.
    if let Ok(key) = russh::keys::decode_secret_key(text, None) {
        return Some(Facts {
            kind: kind(&key.algorithm()),
            locked: false,
            security_key: false,
        });
    }
    if let Some(key) = passphrase.and_then(|p| russh::keys::decode_secret_key(text, Some(p)).ok()) {
        return Some(Facts {
            kind: kind(&key.algorithm()),
            locked: true,
            security_key: false,
        });
    }
    // Locked, and not by a passphrase saved here (none was, or it has
    // changed since): still a key, its kind as its text says outside the
    // lock, and it goes out as kept.
    locked_kind(text).map(|kind| Facts {
        kind,
        locked: true,
        security_key: false,
    })
}

/// A locked key of the older formats' kind, as its text says outside its
/// lock ("key" where it does not say); None for text that is no such key.
fn locked_kind(text: &str) -> Option<&'static str> {
    let pem = |label: &str| text.contains(&format!("-----BEGIN {label}-----"));
    if text.contains("Proc-Type: 4,ENCRYPTED") {
        return Some(if pem("RSA PRIVATE KEY") {
            "rsa"
        } else if pem("EC PRIVATE KEY") {
            "ecdsa"
        } else if pem("DSA PRIVATE KEY") {
            "dsa"
        } else {
            "key"
        });
    }
    if pem("ENCRYPTED PRIVATE KEY") {
        return Some("key");
    }
    // PuTTY's names its kind on its first line, and its lock on another.
    let first = text.lines().next()?;
    let (_, algorithm) = first.strip_prefix("PuTTY-User-Key-File-")?.split_once(": ")?;
    let lock = text.lines().find_map(|line| line.strip_prefix("Encryption: "))?;
    (lock.trim() != "none").then(|| match algorithm.trim() {
        "ssh-ed25519" => "ed25519",
        "ssh-rsa" => "rsa",
        "ssh-dss" => "dsa",
        a if a.starts_with("ecdsa-") => "ecdsa",
        _ => "key",
    })
}

/// The part of OpenSSH's file names (`id_ed25519`) that names the kind.
fn kind(algorithm: &Algorithm) -> &'static str {
    match algorithm {
        Algorithm::Ed25519 => "ed25519",
        Algorithm::Ecdsa { .. } => "ecdsa",
        Algorithm::Rsa { .. } => "rsa",
        Algorithm::Dsa => "dsa",
        Algorithm::SkEd25519 => "ed25519_sk",
        Algorithm::SkEcdsaSha2NistP256 => "ecdsa_sk",
        _ => "key",
    }
}

fn security_key_kind(algorithm: SkAlgorithm) -> &'static str {
    match algorithm {
        SkAlgorithm::Ed25519 => "ed25519_sk",
        SkAlgorithm::EcdsaP256 => "ecdsa_sk",
    }
}

/// OpenSSH's name for a key of `kind`, then `host`'s: letters and digits
/// of any script, "_" and "." kept, every other run of characters one
/// "-", and at most 40 characters of it.
fn file_name(kind: &str, host: &str) -> String {
    let mut name = String::new();
    for c in host.chars() {
        if c.is_alphanumeric() || c == '_' || c == '.' {
            name.push(c);
        } else if !name.ends_with('-') {
            name.push('-');
        }
    }
    let edge = |c: char| c == '-' || c == '.';
    let name: String = name.trim_start_matches(edge).chars().take(40).collect();
    match name.trim_end_matches(edge) {
        "" => format!("id_{kind}"),
        name => format!("id_{kind}_{name}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use thinkterm_security_key::SkKey;

    const PASSPHRASE: &str = "correct horse battery staple";

    fn generated() -> String {
        crate::generate_ssh_key("someone@example".into())
            .unwrap()
            .private_pem
    }

    fn public_of(text: &str, passphrase: Option<&str>) -> String {
        russh::keys::decode_secret_key(text, passphrase)
            .unwrap()
            .public_key()
            .to_openssh()
            .unwrap()
    }

    /// Standard base64, padded, on one line: a PEM body short enough for it.
    fn base64(bytes: &[u8]) -> String {
        const DIGITS: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for chunk in bytes.chunks(3) {
            let n = chunk
                .iter()
                .enumerate()
                .fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
            for i in 0..4 {
                out.push(if i <= chunk.len() {
                    DIGITS[(n >> (18 - 6 * i) & 63) as usize] as char
                } else {
                    '='
                });
            }
        }
        out
    }

    fn security_key_file() -> String {
        SkKey {
            algorithm: SkAlgorithm::Ed25519,
            public: vec![0x11; 32],
            application: "ssh:".into(),
            flags: 1,
            key_handle: vec![42; 16],
            comment: "work".into(),
        }
        .private_file()
    }

    #[test]
    fn an_open_key_goes_out_as_kept() {
        let pem = generated();
        assert_eq!(
            key_export(pem.clone(), None, "web".into()),
            Some(KeyExport {
                file_name: "id_ed25519_web".into(),
                locked: false,
                security_key: false
            })
        );
        assert_eq!(export_ssh_key(pem.clone(), None, None), Some(pem.clone()));
        // An empty passphrase is none.
        assert_eq!(
            export_ssh_key(pem.clone(), Some(String::new()), Some(String::new())),
            Some(pem)
        );
    }

    #[test]
    fn a_pasted_key_goes_out_as_a_file_has_it() {
        let pem = generated();
        let pasted = format!("  \r\n{}\r\n\r\n", pem.trim_end().replace('\n', "\r\n"));
        assert_eq!(export_ssh_key(pasted, None, None), Some(pem));
    }

    #[test]
    fn a_passphrase_locks_the_file_as_ssh_keygen_does() {
        let pem = generated();
        let locked = export_ssh_key(pem.clone(), None, Some(PASSPHRASE.into())).unwrap();
        assert!(locked.starts_with("-----BEGIN OPENSSH PRIVATE KEY-----\n"));
        assert!(locked.ends_with("-----END OPENSSH PRIVATE KEY-----\n"));
        let parsed = PrivateKey::from_openssh(&locked).unwrap();
        assert!(parsed.is_encrypted());
        assert_eq!(parsed.cipher(), russh::keys::ssh_key::Cipher::Aes256Ctr);
        assert!(matches!(
            parsed.kdf(),
            russh::keys::ssh_key::Kdf::Bcrypt { rounds: 16, .. }
        ));
        // The same key inside, which opens with the passphrase alone.
        assert_eq!(public_of(&locked, Some(PASSPHRASE)), public_of(&pem, None));
        assert!(russh::keys::decode_secret_key(&locked, None).is_err());
        assert!(russh::keys::decode_secret_key(&locked, Some("wrong")).is_err());
        assert_eq!(
            key_export(locked, None, "web".into()),
            Some(KeyExport {
                file_name: "id_ed25519_web".into(),
                locked: true,
                security_key: false
            })
        );
    }

    #[test]
    fn an_older_format_s_locked_key_without_its_passphrase_goes_out_as_kept() {
        let pem = "-----BEGIN RSA PRIVATE KEY-----\nProc-Type: 4,ENCRYPTED\n\
            DEK-Info: AES-128-CBC,00112233445566778899AABBCCDDEEFF\n\nAAAA\n\
            -----END RSA PRIVATE KEY-----\n";
        let locked = KeyExport { file_name: "id_rsa_web".into(), locked: true, security_key: false };
        assert_eq!(key_export(pem.into(), None, "web".into()), Some(locked));
        // A passphrase saved that no longer opens it says no more.
        assert!(key_export(pem.into(), Some("stale".into()), "web".into()).unwrap().locked);
        assert_eq!(export_ssh_key(pem.into(), None, None), Some(pem.into()));
        assert_eq!(export_ssh_key(pem.into(), None, Some("another".into())), None);
        let pkcs8 = "-----BEGIN ENCRYPTED PRIVATE KEY-----\nAAAA\n-----END ENCRYPTED PRIVATE KEY-----\n";
        assert_eq!(key_export(pkcs8.into(), None, "web".into()).unwrap().file_name, "id_key_web");
        let putty = "PuTTY-User-Key-File-3: ssh-ed25519\nEncryption: aes256-cbc\nComment: work\n";
        assert_eq!(key_export(putty.into(), None, "web".into()).unwrap().file_name, "id_ed25519_web");
        let open_putty = "PuTTY-User-Key-File-3: ssh-ed25519\nEncryption: none\nComment: work\n";
        assert_eq!(key_export(open_putty.into(), None, "web".into()), None, "open, but not readable here");
        assert_eq!(key_export("not a key".into(), None, "web".into()), None);
    }

    #[test]
    fn a_locked_key_goes_out_as_kept_and_is_not_locked_again() {
        let locked = export_ssh_key(generated(), None, Some(PASSPHRASE.into())).unwrap();
        assert_eq!(
            export_ssh_key(locked.clone(), None, None),
            Some(locked.clone())
        );
        assert_eq!(
            export_ssh_key(locked.clone(), Some(PASSPHRASE.into()), None),
            Some(locked.clone())
        );
        assert_eq!(
            export_ssh_key(locked, Some(PASSPHRASE.into()), Some("another".into())),
            None
        );
    }

    #[test]
    fn a_key_in_another_format_is_locked_in_openssh_s() {
        use ring::signature::KeyPair;
        let rng = ring::rand::SystemRandom::new();
        let der = ring::signature::Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        let pair = ring::signature::Ed25519KeyPair::from_pkcs8(der.as_ref()).unwrap();
        let pem = format!(
            "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n",
            base64(der.as_ref())
        );
        assert_eq!(
            key_export(pem.clone(), None, String::new()),
            Some(KeyExport {
                file_name: "id_ed25519".into(),
                locked: false,
                security_key: false
            })
        );
        assert_eq!(export_ssh_key(pem.clone(), None, None), Some(pem.clone()));
        let locked = export_ssh_key(pem, None, Some(PASSPHRASE.into())).unwrap();
        let opened = russh::keys::decode_secret_key(&locked, Some(PASSPHRASE)).unwrap();
        let Some(public) = opened.public_key().key_data().ed25519() else {
            panic!("not an ed25519 key: {:?}", opened.algorithm());
        };
        assert_eq!(public.as_ref(), pair.public_key().as_ref());
    }

    #[test]
    fn a_security_key_file_goes_out_as_kept() {
        let pem = security_key_file();
        assert_eq!(
            key_export(pem.clone(), None, "lab".into()),
            Some(KeyExport {
                file_name: "id_ed25519_sk_lab".into(),
                locked: false,
                security_key: true
            })
        );
        assert_eq!(export_ssh_key(pem.clone(), None, None), Some(pem.clone()));
        assert_eq!(export_ssh_key(pem, None, Some(PASSPHRASE.into())), None);
    }

    #[test]
    fn text_that_is_not_a_key_is_not_exported() {
        for text in [
            "",
            "hello",
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIBE= someone@example",
        ] {
            assert_eq!(key_export(text.into(), None, "web".into()), None, "{text}");
            assert_eq!(export_ssh_key(text.into(), None, None), None, "{text}");
        }
    }

    #[test]
    fn the_file_is_named_for_the_kind_and_the_host() {
        assert_eq!(file_name("ed25519", "web"), "id_ed25519_web");
        assert_eq!(file_name("rsa", "Build Box #2"), "id_rsa_Build-Box-2");
        assert_eq!(file_name("ecdsa", "192.0.2.10"), "id_ecdsa_192.0.2.10");
        assert_eq!(file_name("ed25519", "Büro"), "id_ed25519_Büro");
        assert_eq!(
            file_name("ed25519", "../etc/passwd"),
            "id_ed25519_etc-passwd"
        );
        assert_eq!(file_name("ed25519", " / "), "id_ed25519");
        assert_eq!(file_name("ed25519", ""), "id_ed25519");
        assert_eq!(
            file_name("ed25519", &"a".repeat(60)),
            format!("id_ed25519_{}", "a".repeat(40))
        );
        assert_eq!(
            file_name("ed25519", &format!("{}-b", "a".repeat(39))),
            format!("id_ed25519_{}", "a".repeat(39))
        );
    }
}
