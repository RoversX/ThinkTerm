//! How a session signed in, as its user is shown it: which way, and which
//! key where that can be told. This is not evidence for any grant -- that
//! is [`crate::AuthenticationInfo`] -- and nothing here changes how a
//! session authenticates: what is not certain is left out, not guessed.

use crate::authentication::AuthenticationMethod;
use crate::config::ConfigMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// The address a session's configuration was built for, as its owner
/// named it. A sign-in is reported only for a session whose configuration
/// has one, and with it, for the owner to tell its hosts apart.
pub const DIALED_AS: &str = "wezterm_ssh_dialed_as";

/// The key a key step signed with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginKey {
    /// A key file, read and signed with here.
    File(PathBuf),
    /// One of the SSH agent's keys; with the file that holds the same key,
    /// where one of those that could have been tried does.
    Agent(Option<PathBuf>),
    /// A security key, with the key file that names its credential.
    SecurityKey(PathBuf),
}

/// One session's sign-in.
#[derive(Clone, PartialEq, Eq)]
pub struct Login {
    /// The session configuration's [`DIALED_AS`].
    pub dialed_as: String,
    /// Catalog records may share a login address, even the account.
    pub saved_host_id: Option<String>,
    /// The verified server key on this connection, for display only.
    pub host_fingerprint: Option<String>,
    /// The account signed in to.
    pub user: String,
    /// The steps that succeeded or partially succeeded, in order, as
    /// [`crate::AuthenticationInfo::methods`] has them.
    pub methods: Vec<AuthenticationMethod>,
    /// The key, where a key step succeeded and which one did is certain.
    pub key: Option<LoginKey>,
}

impl std::fmt::Debug for Login {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.debug_struct("Login")
            .field("methods", &self.methods)
            .finish_non_exhaustive()
    }
}

type Observer = Box<dyn Fn(&Login) + Send + Sync>;
static OBSERVER: OnceLock<Observer> = OnceLock::new();

/// Have `observer` told of each sign-in from now on, on the session's own
/// thread, so it must not block. Only the first observer is kept.
pub fn on_login(observer: impl Fn(&Login) + Send + Sync + 'static) {
    if OBSERVER.set(Box::new(observer)).is_err() {
        log::warn!("an SSH sign-in observer is already set");
    }
}

pub(crate) fn observed() -> bool {
    OBSERVER.get().is_some()
}

pub(crate) fn report(login: &Login) {
    if let Some(observer) = OBSERVER.get() {
        observer(login);
    }
}

/// What a session's key step came to, as far as it is known when it ends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum KeyStep {
    /// libssh's automatic key step succeeded, which does not say with what.
    /// `prompted` are the files a passphrase was asked for during it, in
    /// order.
    Automatic { prompted: Vec<PathBuf> },
    /// The key is known.
    Known(LoginKey),
}

/// A key file the automatic key step may have tried, as far as it can be
/// read here without its passphrase.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Candidate {
    pub path: PathBuf,
    /// Its public key, as the SSH wire format has it, where the file or its
    /// `.pub` says.
    pub public: Option<Vec<u8>>,
    /// Whether it signs without a passphrase, so without a prompt.
    pub unlocked: bool,
}

/// Which key the automatic key step signed with, where that is certain.
///
/// The step tries the agent's keys first, then each candidate in order;
/// a locked candidate asks for its passphrase before it signs. So after a
/// prompt, it signed with the file last prompted for, unless an unlocked
/// file after it could have signed instead once that one failed. Without a
/// prompt, it signed with an agent key or an unlocked file: certain only
/// where those come to one key, or the agent's alone.
///
/// `agent` are the keys the agent offers, `None` where that is not known.
/// With `identities_only`, it offers only those a candidate holds too.
pub(crate) fn identify_key(
    candidates: &[Candidate],
    prompted: &[PathBuf],
    agent: Option<&[Vec<u8>]>,
    identities_only: bool,
) -> Option<LoginKey> {
    if let Some(last) = prompted.last() {
        let at = candidates.iter().position(|c| &c.path == last)?;
        if candidates[at + 1..].iter().any(|c| c.unlocked) {
            return None;
        }
        return Some(LoginKey::File(last.clone()));
    }

    let agent: Vec<&Vec<u8>> = agent?
        .iter()
        .filter(|key| {
            !identities_only || candidates.iter().any(|c| c.public.as_ref() == Some(*key))
        })
        .collect();
    let unlocked: Vec<&Candidate> = candidates.iter().filter(|c| c.unlocked).collect();
    // The file holding `key`, among all candidates: an agent key is most
    // often a file's, added to the agent.
    let file_of = |key: &Vec<u8>| {
        candidates
            .iter()
            .find(|c| c.public.as_ref() == Some(key))
            .map(|c| c.path.clone())
    };

    match (agent.as_slice(), unlocked.as_slice()) {
        ([], []) => None,
        ([key], []) => Some(LoginKey::Agent(file_of(key))),
        (_, []) => Some(LoginKey::Agent(None)),
        ([], [first, rest @ ..]) => {
            let one_key = rest
                .iter()
                .all(|c| c.public.is_some() && c.public == first.public);
            one_key.then(|| LoginKey::File(first.path.clone()))
        }
        (keys, [first, rest @ ..]) => {
            // Several ways, one key: the agent's way is tried first.
            let key = first.public.as_ref()?;
            let one_key = keys.iter().all(|k| *k == key)
                && rest.iter().all(|c| c.public.as_ref() == Some(key));
            one_key.then(|| LoginKey::Agent(Some(first.path.clone())))
        }
    }
}

/// The key files a session with `config` would try, in order, of those
/// there now; after the agent's keys, where there is an agent.
pub fn key_files_tried(config: &ConfigMap) -> Vec<PathBuf> {
    let home = dirs_next::home_dir();
    let paths = if crate::config::ssh_backend(config) == "ssh2" {
        // ssh2 tries the files given, in their order, and no others.
        config
            .get("identityfile")
            .map(|files| crate::config::split_file_list(files))
            .unwrap_or_default()
            .iter()
            .map(|file| expand_home(file, home.as_deref()))
            .collect()
    } else {
        candidate_paths(config, home.as_deref())
    };
    // A security key's file is signed with through the session's agent,
    // never as a file.
    paths
        .into_iter()
        .filter(|path| path.is_file() && !crate::security_key::is_security_key_file(path))
        .collect()
}

fn expand_home(file: &str, home: Option<&Path>) -> PathBuf {
    match (file.strip_prefix("~/"), home) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => PathBuf::from(file),
    }
}

/// The key files the automatic key step may try, in the order it tries
/// them: each `identityfile` in the order the config gives (sessioninner.rs
/// hands them to libssh so), then libssh's own defaults; files that are not
/// there are skipped.
pub(crate) fn candidate_paths(config: &ConfigMap, home: Option<&Path>) -> Vec<PathBuf> {
    let expand = |file: &str| expand_home(file, home);
    let mut paths: Vec<PathBuf> = config
        .get("identityfile")
        .map(|files| crate::config::split_file_list(files))
        .unwrap_or_default()
        .iter()
        .map(|file| expand(file))
        .collect();
    if let Some(home) = home {
        for name in ["id_ed25519", "id_ecdsa", "id_rsa"] {
            paths.push(home.join(".ssh").join(name));
        }
    }
    let mut seen = std::collections::HashSet::new();
    paths.retain(|path| seen.insert(path.clone()));
    paths
}

/// The public key of the key file at `path`, as the SSH wire format has
/// it: from its `.pub`, as the automatic key step reads it, or else from
/// the file itself, which in the OpenSSH format keeps it unencrypted.
pub(crate) fn public_key_of(path: &Path) -> Option<Vec<u8>> {
    let mut pub_path = path.as_os_str().to_owned();
    pub_path.push(".pub");
    if let Ok(text) = std::fs::read_to_string(&pub_path) {
        return public_key_line(&text);
    }
    let text = std::fs::read_to_string(path).ok()?;
    openssh_private_public_key(&text)
}

/// The big-endian number in the first four bytes of `bytes`.
fn be_u32(bytes: &[u8]) -> Option<u32> {
    let four = bytes.get(..4)?;
    Some(u32::from_be_bytes([four[0], four[1], four[2], four[3]]))
}

/// The SSH wire-format string at the front of `rest`, taken off it.
fn take_string<'a>(rest: &mut &'a [u8]) -> Option<&'a [u8]> {
    let len = be_u32(rest)? as usize;
    let value = rest.get(4..4usize.checked_add(len)?)?;
    *rest = &rest[4 + len..];
    Some(value)
}

/// The key in an `authorized_keys`-style line: `type base64 [comment]`.
fn public_key_line(text: &str) -> Option<Vec<u8>> {
    use base64::Engine;
    let line = text.lines().find(|line| !line.trim().is_empty())?;
    let encoded = line.split_whitespace().nth(1)?;
    base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .ok()
}

/// The public key an OpenSSH-format private key keeps ahead of its
/// (possibly encrypted) private part.
fn openssh_private_public_key(text: &str) -> Option<Vec<u8>> {
    use base64::Engine;
    const BEGIN: &str = "-----BEGIN OPENSSH PRIVATE KEY-----";
    const END: &str = "-----END OPENSSH PRIVATE KEY-----";
    let body = text.split_once(BEGIN)?.1.split_once(END)?.0;
    let body: String = body.chars().filter(|c| !c.is_whitespace()).collect();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(body)
        .ok()?;
    let mut rest = bytes.strip_prefix(b"openssh-key-v1\0")?;
    let _cipher = take_string(&mut rest)?;
    let _kdf = take_string(&mut rest)?;
    let _kdf_options = take_string(&mut rest)?;
    if be_u32(rest)? != 1 {
        return None;
    }
    rest = &rest[4..];
    take_string(&mut rest).map(<[u8]>::to_vec)
}

/// The keys the SSH agent at `socket` offers, as the SSH wire format has
/// them. `None` where that cannot be told: the agent did not answer, or
/// answered something else.
#[cfg(unix)]
pub(crate) fn agent_keys(socket: Option<&str>) -> Option<Vec<Vec<u8>>> {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    const REQUEST_IDENTITIES: u8 = 11;
    const IDENTITIES_ANSWER: u8 = 12;
    const MAX_ANSWER: usize = 256 * 1024;
    const MAX_KEYS: usize = 1024;

    let Some(socket) = socket.filter(|s| !s.is_empty()) else {
        // No agent: the key step had none to try.
        return Some(vec![]);
    };
    let Ok(mut stream) = UnixStream::connect(socket) else {
        // Not there now, nor, most likely, moments ago for the key step.
        return Some(vec![]);
    };
    stream.set_read_timeout(Some(Duration::from_secs(1))).ok()?;
    stream
        .set_write_timeout(Some(Duration::from_secs(1)))
        .ok()?;
    stream.write_all(&[0, 0, 0, 1, REQUEST_IDENTITIES]).ok()?;
    let mut len = [0u8; 4];
    stream.read_exact(&mut len).ok()?;
    let len = u32::from_be_bytes(len) as usize;
    if len == 0 || len > MAX_ANSWER {
        return None;
    }
    let mut answer = vec![0u8; len];
    stream.read_exact(&mut answer).ok()?;
    let (&kind, mut rest) = answer.split_first()?;
    if kind != IDENTITIES_ANSWER {
        return None;
    }
    let count = be_u32(rest)? as usize;
    if count > MAX_KEYS {
        return None;
    }
    rest = &rest[4..];
    let mut keys = Vec::with_capacity(count);
    for _ in 0..count {
        let key = take_string(&mut rest)?.to_vec();
        let _comment = take_string(&mut rest)?;
        keys.push(key);
    }
    Some(keys)
}

/// Not asked here: an agent is not told apart from none.
#[cfg(not(unix))]
pub(crate) fn agent_keys(socket: Option<&str>) -> Option<Vec<Vec<u8>>> {
    socket
        .filter(|s| !s.is_empty())
        .map_or(Some(vec![]), |_| None)
}

impl crate::sessioninner::SessionInner {
    /// Tell the observer, if there is one, how this session signed in.
    pub(crate) fn report_login(&self) {
        if !observed() {
            return;
        }
        let Some(dialed_as) = self.config.get(DIALED_AS) else {
            return;
        };
        let Some(info) = self.authentication.get() else {
            return;
        };
        let key = match &self.key_step {
            None => None,
            Some(KeyStep::Known(key)) => Some(key.clone()),
            Some(KeyStep::Automatic { prompted }) => self.automatic_key(prompted),
        };
        report(&Login {
            dialed_as: dialed_as.clone(),
            saved_host_id: self.config.get(crate::SAVED_HOST_ID).cloned(),
            host_fingerprint: self.verified_host_key.clone(),
            user: self.config.get("user").cloned().unwrap_or_default(),
            methods: info.methods().to_vec(),
            key,
        });
    }

    #[cfg(feature = "libssh-rs")]
    fn automatic_key(&self, prompted: &[PathBuf]) -> Option<LoginKey> {
        let home = dirs_next::home_dir();
        let candidates: Vec<Candidate> = candidate_paths(&self.config, home.as_deref())
            .into_iter()
            // A security key's file is never tried as a file: its agent
            // signs, and says so.
            .filter(|path| path.is_file() && !crate::security_key::is_security_key_file(path))
            .map(|path| Candidate {
                public: public_key_of(&path),
                unlocked: path
                    .to_str()
                    .is_some_and(|p| libssh_rs::SshKey::from_privkey_file(p, None).is_ok()),
                path,
            })
            .collect();
        // Through the session's own security key agent, only the person's
        // agent's keys can have signed: a security key that did says so.
        let agent = match &self.security_key_agent {
            Some(sk) => agent_keys(sk.upstream.as_deref().and_then(|p| p.to_str())),
            None => agent_keys(self.identity_agent().as_deref()),
        };
        let identities_only = crate::config::option_is_yes(&self.config, "identitiesonly");
        identify_key(&candidates, prompted, agent.as_deref(), identities_only)
    }

    #[cfg(not(feature = "libssh-rs"))]
    fn automatic_key(&self, _prompted: &[PathBuf]) -> Option<LoginKey> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(n: u8) -> Vec<u8> {
        vec![0, 0, 0, 1, n]
    }

    fn file(path: &str, public: Option<u8>, unlocked: bool) -> Candidate {
        Candidate {
            path: PathBuf::from(path),
            public: public.map(key),
            unlocked,
        }
    }

    #[test]
    fn the_file_last_prompted_for_signed_when_no_unlocked_file_follows() {
        let files = [
            file("/k/id_rsa", Some(1), true),
            file("/k/id_ed25519", Some(2), false),
            file("/k/id_ecdsa", Some(3), false),
        ];
        let prompted = [PathBuf::from("/k/id_ed25519")];
        assert_eq!(
            identify_key(&files, &prompted, None, false),
            Some(LoginKey::File(PathBuf::from("/k/id_ed25519")))
        );
    }

    #[test]
    fn an_unlocked_file_after_the_prompt_leaves_it_open() {
        let files = [
            file("/k/id_ed25519", Some(2), false),
            file("/k/id_rsa", Some(1), true),
        ];
        let prompted = [PathBuf::from("/k/id_ed25519")];
        assert_eq!(identify_key(&files, &prompted, Some(&[]), false), None);
    }

    #[test]
    fn a_prompt_for_a_file_not_among_the_candidates_says_nothing() {
        let files = [file("/k/id_rsa", Some(1), true)];
        let prompted = [PathBuf::from("/elsewhere/key")];
        assert_eq!(identify_key(&files, &prompted, Some(&[]), false), None);
    }

    #[test]
    fn without_a_prompt_or_an_agent_one_unlocked_file_signed() {
        let files = [
            file("/k/id_ed25519", Some(2), true),
            file("/k/id_rsa", Some(1), false),
        ];
        assert_eq!(
            identify_key(&files, &[], Some(&[]), false),
            Some(LoginKey::File(PathBuf::from("/k/id_ed25519")))
        );
    }

    #[test]
    fn two_unlocked_keys_cannot_be_told_apart() {
        let files = [
            file("/k/id_ed25519", Some(2), true),
            file("/k/id_rsa", Some(1), true),
        ];
        assert_eq!(identify_key(&files, &[], Some(&[]), false), None);
        // The same key under two names is one key.
        let files = [
            file("/k/id_ed25519", Some(2), true),
            file("/k/copy", Some(2), true),
        ];
        assert_eq!(
            identify_key(&files, &[], Some(&[]), false),
            Some(LoginKey::File(PathBuf::from("/k/id_ed25519")))
        );
    }

    #[test]
    fn an_unknown_agent_leaves_a_silent_step_open() {
        let files = [file("/k/id_ed25519", Some(2), true)];
        assert_eq!(identify_key(&files, &[], None, false), None);
    }

    #[test]
    fn the_agent_alone_signed_when_no_file_is_unlocked() {
        let files = [file("/k/id_ed25519", Some(2), false)];
        assert_eq!(
            identify_key(&files, &[], Some(&[key(2)]), false),
            Some(LoginKey::Agent(Some(PathBuf::from("/k/id_ed25519"))))
        );
        assert_eq!(
            identify_key(&files, &[], Some(&[key(9)]), false),
            Some(LoginKey::Agent(None))
        );
        assert_eq!(
            identify_key(&files, &[], Some(&[key(2), key(9)]), false),
            Some(LoginKey::Agent(None))
        );
    }

    #[test]
    fn an_agent_and_an_unlocked_file_are_one_only_with_one_key() {
        let files = [file("/k/id_ed25519", Some(2), true)];
        assert_eq!(
            identify_key(&files, &[], Some(&[key(2)]), false),
            Some(LoginKey::Agent(Some(PathBuf::from("/k/id_ed25519"))))
        );
        assert_eq!(identify_key(&files, &[], Some(&[key(9)]), false), None);
    }

    #[test]
    fn identities_only_hides_the_agent_keys_no_file_holds() {
        let files = [file("/k/id_ed25519", Some(2), true)];
        assert_eq!(
            identify_key(&files, &[], Some(&[key(9)]), true),
            Some(LoginKey::File(PathBuf::from("/k/id_ed25519")))
        );
    }

    #[test]
    fn candidates_are_in_libssh_order_without_repeats() {
        let mut config = ConfigMap::new();
        config.insert(
            "identityfile".into(),
            "/h/.ssh/id_dsa /h/.ssh/id_ecdsa /h/.ssh/id_ed25519 /h/.ssh/id_rsa".into(),
        );
        let paths = candidate_paths(&config, Some(Path::new("/h")));
        let names: Vec<_> = paths
            .iter()
            .map(|p| p.file_name().unwrap().to_str().unwrap())
            .collect();
        assert_eq!(names, ["id_dsa", "id_ecdsa", "id_ed25519", "id_rsa"]);

        let mut config = ConfigMap::new();
        config.insert("identityfile".into(), "~/keys/work".into());
        let paths = candidate_paths(&config, Some(Path::new("/h")));
        assert_eq!(paths[0], PathBuf::from("/h/keys/work"));
        assert_eq!(paths[1], PathBuf::from("/h/.ssh/id_ed25519"));
    }

    #[test]
    fn public_keys_come_from_a_pub_line_or_an_openssh_private_key() {
        use base64::Engine;
        let blob = b"\0\0\0\x0bssh-ed25519\0\0\0\x20abcdefghijklmnopqrstuvwxyz012345".to_vec();
        let encoded = base64::engine::general_purpose::STANDARD.encode(&blob);
        assert_eq!(
            public_key_line(&format!("ssh-ed25519 {encoded} me@there\n")),
            Some(blob.clone())
        );

        // An encrypted OpenSSH key: the public key is readable regardless.
        let mut file = b"openssh-key-v1\0".to_vec();
        for field in [&b"aes256-ctr"[..], b"bcrypt", b"\0\0\0\x10salt-and-rounds"] {
            file.extend((field.len() as u32).to_be_bytes());
            file.extend(field);
        }
        file.extend(1u32.to_be_bytes());
        file.extend((blob.len() as u32).to_be_bytes());
        file.extend(&blob);
        file.extend(b"\0\0\0\x08private!");
        let body = base64::engine::general_purpose::STANDARD.encode(&file);
        let text = format!(
            "-----BEGIN OPENSSH PRIVATE KEY-----\n{}\n{}\n-----END OPENSSH PRIVATE KEY-----\n",
            &body[..40],
            &body[40..]
        );
        assert_eq!(openssh_private_public_key(&text), Some(blob));
        assert_eq!(
            openssh_private_public_key("-----BEGIN RSA PRIVATE KEY-----"),
            None
        );
    }
}
