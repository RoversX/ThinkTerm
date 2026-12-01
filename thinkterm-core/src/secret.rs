//! At-rest encryption for secrets stored by ThinkTerm.

use anyhow::{Context, Result};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use openssl::symm::{decrypt_aead, encrypt_aead, Cipher};
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

const MARKER: &str = "enc:v1:";
const IV_LEN: usize = 12;
const TAG_LEN: usize = 16;
const KEY_LEN: usize = 32;

fn key_path() -> Result<std::path::PathBuf> {
    Ok(crate::credential_data_dir()?.join("secret.key"))
}

/// The key, if one has been made. A file there that is not one -- cut short, damaged -- is an
/// error and is left as it is: another key in its place would leave every secret kept with it
/// (saved passwords, the tailnet's node keys, the WireGuard tunnels' private keys) unreadable
/// for good. A key is only ever written whole before it is put in place (`publish_key`), save
/// on a file system without links, where one being made can be read before its write ends: a
/// short one is read again up to `tries` times, 20 ms apart, before it counts as damaged. Only
/// a process that would make the key itself can meet one being made: one that sealed anything
/// was whole before.
fn load_key_at(path: &Path, tries: u32) -> Result<Option<[u8; KEY_LEN]>> {
    let mut tried = 0;
    loop {
        match fs::read(path) {
            Ok(bytes) if bytes.len() == KEY_LEN => {
                let mut key = [0u8; KEY_LEN];
                key.copy_from_slice(&bytes);
                return Ok(Some(key));
            }
            Ok(bytes) if bytes.len() < KEY_LEN && tried < tries => {
                tried += 1;
                std::thread::sleep(Duration::from_millis(20));
            }
            Ok(bytes) => anyhow::bail!(
                "{} holds {} bytes, not a key of {KEY_LEN}: it is left as it is, as a new key in \
                 its place would leave every secret kept with it unreadable",
                path.display(),
                bytes.len()
            ),
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err).with_context(|| format!("reading {}", path.display())),
        }
    }
}

/// How often a key being made beside this process is read again (see `load_key_at`).
const MAKING_TRIES: u32 = 10;

fn load_or_create_key_at(path: &Path) -> Result<[u8; KEY_LEN]> {
    if let Some(key) = load_key_at(path, MAKING_TRIES)? {
        return Ok(key);
    }
    let mut key = [0u8; KEY_LEN];
    openssl::rand::rand_bytes(&mut key).context("generate secret key")?;
    if publish_key(path, &key)? {
        return Ok(key);
    }
    // Another process made the first key at the same time, and put it there first: that one
    // is the key, for this process too.
    load_key_at(path, MAKING_TRIES)?
        .with_context(|| format!("{} went missing as it was made", path.display()))
}

/// Puts `key` at `path`, unless a key is there already (false then). It is written whole to a
/// file of its own, then linked into place, which fails where a file is rather than replace
/// it: two processes making the first key at once end up with the same one, and none reads a
/// key half written. Where the file system has no links it is made in place, never over one.
fn publish_key(path: &Path, key: &[u8; KEY_LEN]) -> Result<bool> {
    static MADE: AtomicU64 = AtomicU64::new(0);
    let dir = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    crate::create_private_dir(dir)?;
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = dir.join(format!(
        ".{name}.{}.{}.tmp",
        std::process::id(),
        MADE.fetch_add(1, Ordering::Relaxed)
    ));
    write_new_key_file(&tmp, key).with_context(|| format!("writing {}", tmp.display()))?;
    let linked = fs::hard_link(&tmp, path);
    let _ = fs::remove_file(&tmp);
    match linked {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == ErrorKind::AlreadyExists => Ok(false),
        Err(_) => match write_new_key_file(path, key) {
            Ok(()) => Ok(true),
            Err(err) if err.kind() == ErrorKind::AlreadyExists => Ok(false),
            Err(err) => Err(err).with_context(|| format!("creating {}", path.display())),
        },
    }
}

/// A new file at `path` holding `key`, only its owner's (on Windows the folder's: the local
/// half of the profile), on the disk before this returns. Never one that is there.
fn write_new_key_file(path: &Path, key: &[u8; KEY_LEN]) -> std::io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path)?;
    let written = file.write_all(key).and_then(|()| file.sync_all());
    if written.is_err() {
        drop(file);
        let _ = fs::remove_file(path);
    }
    written
}

pub fn is_encrypted(value: &str) -> bool {
    value.starts_with(MARKER)
}

pub fn encrypt(plaintext: &str) -> Result<String> {
    seal_with(plaintext, &key_path()?)
}

/// `encrypt`, with the key at `key_path`.
fn seal_with(plaintext: &str, key_path: &Path) -> Result<String> {
    let key = load_or_create_key_at(key_path)?;
    let mut iv = [0u8; IV_LEN];
    openssl::rand::rand_bytes(&mut iv).context("generate nonce")?;
    let mut tag = [0u8; TAG_LEN];
    let ciphertext = encrypt_aead(
        Cipher::aes_256_gcm(),
        &key,
        Some(&iv),
        &[],
        plaintext.as_bytes(),
        &mut tag,
    )
    .context("aes-256-gcm encrypt")?;
    let mut blob = Vec::with_capacity(IV_LEN + TAG_LEN + ciphertext.len());
    blob.extend_from_slice(&iv);
    blob.extend_from_slice(&tag);
    blob.extend_from_slice(&ciphertext);
    Ok(format!("{MARKER}{}", STANDARD.encode(&blob)))
}

/// `stored` opened, or None however it is not; see [`open`] to tell why.
pub fn decrypt(stored: &str) -> Option<String> {
    open(stored).ok().flatten()
}

/// `stored` opened with the key, told apart from why it is not:
/// - an error when the key cannot be read now -- a damaged key file, the disk -- which might
///   open it once that is put right: what keeps `stored` must keep it, not take it for gone;
/// - None when the key reads and does not open it (sealed with another), when there is no key
///   at all (the one it was sealed with is gone), and when `stored` is no sealed value: nothing
///   ever will.
pub fn open(stored: &str) -> Result<Option<String>> {
    open_with(stored, &key_path()?)
}

/// `open`, with the key at `key_path`. Opening never makes a key: there is nothing one made
/// now could open.
fn open_with(stored: &str, key_path: &Path) -> Result<Option<String>> {
    let Some(blob) = stored
        .strip_prefix(MARKER)
        .and_then(|sealed| STANDARD.decode(sealed).ok())
        .filter(|blob| blob.len() >= IV_LEN + TAG_LEN)
    else {
        return Ok(None);
    };
    let Some(key) = load_key_at(key_path, 0)? else {
        return Ok(None);
    };
    let (iv, rest) = blob.split_at(IV_LEN);
    let (tag, ciphertext) = rest.split_at(TAG_LEN);
    Ok(
        decrypt_aead(Cipher::aes_256_gcm(), &key, Some(iv), &[], ciphertext, tag)
            .ok()
            .and_then(|plaintext| String::from_utf8(plaintext).ok()),
    )
}

pub fn reveal(stored: &str) -> String {
    if is_encrypted(stored) {
        decrypt(stored).unwrap_or_default()
    } else {
        stored.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encrypted_marker_is_distinct_from_plaintext() {
        assert!(!is_encrypted("plain"));
        assert!(is_encrypted("enc:v1:anything"));
        assert_eq!(reveal("plain"), "plain");
    }

    #[test]
    fn a_key_is_made_once_whole_and_its_owners_alone() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("data").join("secret.key");
        let key = load_or_create_key_at(&path).unwrap();
        assert_eq!(fs::read(&path).unwrap(), key);
        assert_eq!(
            load_or_create_key_at(&path).unwrap(),
            key,
            "the same one after"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&path), 0o600);
            assert_eq!(mode(path.parent().unwrap()), 0o700);
        }
        // Nothing of its making is left beside it.
        let left: Vec<_> = fs::read_dir(path.parent().unwrap()).unwrap().collect();
        assert_eq!(left.len(), 1);
    }

    #[test]
    fn a_damaged_key_is_left_as_it_is() {
        let home = tempfile::tempdir().unwrap();
        for damaged in [&b"short"[..], &[7u8; KEY_LEN + 1][..]] {
            let path = home.path().join("secret.key");
            fs::write(&path, damaged).unwrap();
            let err = format!("{:#}", load_or_create_key_at(&path).unwrap_err());
            assert!(err.contains("left as it is"), "{err}");
            assert_eq!(fs::read(&path).unwrap(), damaged, "not replaced");
        }
    }

    #[test]
    fn processes_making_the_first_key_at_once_agree_on_one() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("secret.key");
        let start = std::sync::Arc::new(std::sync::Barrier::new(16));
        let keys: Vec<[u8; KEY_LEN]> = (0..16)
            .map(|_| {
                let (path, start) = (path.clone(), start.clone());
                std::thread::spawn(move || {
                    start.wait();
                    load_or_create_key_at(&path).unwrap()
                })
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .collect();
        assert!(keys.iter().all(|key| *key == keys[0]));
        assert_eq!(fs::read(&path).unwrap(), keys[0]);
    }

    #[test]
    fn reading_a_secret_makes_no_key() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("secret.key");
        let sealed = format!("{MARKER}{}", STANDARD.encode([0u8; IV_LEN + TAG_LEN + 4]));
        assert_eq!(open_with(&sealed, &path).unwrap(), None);
        assert!(!path.exists());
    }

    #[test]
    fn a_secret_whose_key_cannot_be_read_now_is_an_error_not_gone() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("secret.key");
        let sealed = seal_with("pw", &path).unwrap();
        assert_eq!(open_with(&sealed, &path).unwrap().as_deref(), Some("pw"));
        // Sealed with another key: it never opens.
        let other = home.path().join("other.key");
        assert_eq!(open_with(&seal_with("pw", &other).unwrap(), &path).unwrap(), None);
        // Damaged: an error, at once (no waiting for a key being made), the file as it was.
        let key = fs::read(&path).unwrap();
        fs::write(&path, &key[..KEY_LEN - 1]).unwrap();
        let started = std::time::Instant::now();
        assert!(open_with(&sealed, &path).is_err());
        assert!(started.elapsed() < Duration::from_millis(100));
        assert_eq!(fs::read(&path).unwrap(), &key[..KEY_LEN - 1]);
        // Put right, it opens again.
        fs::remove_file(&path).unwrap();
        fs::write(&path, &key).unwrap();
        assert_eq!(open_with(&sealed, &path).unwrap().as_deref(), Some("pw"));
        // Gone: nothing will open it.
        fs::remove_file(&path).unwrap();
        assert_eq!(open_with(&sealed, &path).unwrap(), None);
    }
}
