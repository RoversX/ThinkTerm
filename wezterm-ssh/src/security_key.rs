//! Sign-in with FIDO2 security keys (`sk-ecdsa`, `sk-ed25519`) for libssh
//! sessions. libssh signs only with key files it can read or through an
//! agent, so a session that has security key files starts an agent of its
//! own for them (`thinkterm_security_key::agent`), which also passes the
//! person's own agent through, and points libssh at it.

use crate::config::ConfigMap;
use crate::session::SessionEvent;
use smol::channel::Sender;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock};
use thinkterm_security_key::agent::{AgentKey, SessionAgent};
use thinkterm_security_key::{KeyError, KeyFileError, Prompt, PromptStatus};

pub use thinkterm_security_key::{
    KeyError as SecurityKeyError, Prompt as SecurityKeyPrompt, PromptStatus as SecurityKeyStatus,
};

/// What a security key is asked to sign for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecurityKeyUse {
    /// The host signed in to, as the session's configuration names it.
    pub host: String,
    /// The key file's name.
    pub key: String,
}

type PromptFactory = Box<dyn Fn(&SecurityKeyUse) -> Box<dyn Prompt> + Send + Sync>;
static PROMPTS: OnceLock<PromptFactory> = OnceLock::new();

/// Show what security keys ask for `factory`'s way from now on: the
/// desktop's card. Without one, a session says it as banner lines and
/// cannot take a PIN. Only the first factory is kept.
pub fn on_security_key_prompt(
    factory: impl Fn(&SecurityKeyUse) -> Box<dyn Prompt> + Send + Sync + 'static,
) {
    if PROMPTS.set(Box::new(factory)).is_err() {
        log::warn!("a security key prompt is already set");
    }
}

/// The default key files of security keys, as OpenSSH has them.
const DEFAULT_FILES: [&str; 2] = ["id_ecdsa_sk", "id_ed25519_sk"];

fn expand(file: &str, home: Option<&Path>) -> PathBuf {
    match (file.strip_prefix("~/"), home) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => PathBuf::from(file),
    }
}

/// The security key credential in the key file at `path`, if it is one.
pub(crate) fn read_key(path: &Path) -> Option<AgentKey> {
    let metadata = std::fs::metadata(path).ok()?;
    // A key file is a few kilobytes at most.
    if !metadata.is_file() || metadata.len() > 64 * 1024 {
        return None;
    }
    let text = std::fs::read_to_string(path).ok()?;
    match thinkterm_security_key::parse_private_file(&text) {
        Ok(key) => Some(AgentKey {
            key,
            path: path.to_path_buf(),
        }),
        Err(KeyFileError::Encrypted) => {
            log::warn!(
                "{}: security key files kept under a passphrase are not supported yet",
                path.display()
            );
            None
        }
        Err(KeyFileError::NotSecurityKey) => None,
        Err(err) => {
            log::warn!("{}: {err}", path.display());
            None
        }
    }
}

/// Whether the key file at `path` is a security key's, which only this
/// module's agent can sign with.
pub(crate) fn is_security_key_file(path: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(path) else {
        return false;
    };
    matches!(
        thinkterm_security_key::parse_private_file(&text),
        Ok(_) | Err(KeyFileError::Encrypted)
    )
}

/// The security key credentials `config` offers: its identity files that
/// are a security key's, then OpenSSH's default ones, which are tried for
/// every host like the agent's keys, unless only the configured identities
/// may be.
pub(crate) fn keys_for(config: &ConfigMap) -> Vec<AgentKey> {
    let home = dirs_next::home_dir();
    let mut paths: Vec<PathBuf> = config
        .get("identityfile")
        .map(|files| crate::config::split_file_list(files))
        .unwrap_or_default()
        .iter()
        .map(|file| expand(file, home.as_deref()))
        .collect();
    let identities_only = config
        .get("identitiesonly")
        .is_some_and(|v| v.eq_ignore_ascii_case("yes"));
    if let (Some(home), false) = (&home, identities_only) {
        for name in DEFAULT_FILES {
            paths.push(home.join(".ssh").join(name));
        }
    }
    let mut keys: Vec<AgentKey> = vec![];
    for path in paths {
        if keys.iter().any(|key| key.path == path) {
            continue;
        }
        if let Some(key) = read_key(&path) {
            keys.push(key);
        }
    }
    keys
}

/// The security key files a session with `config` signs in with, through
/// its own agent, in the order it offers them.
pub fn security_key_files(config: &ConfigMap) -> Vec<PathBuf> {
    keys_for(config).into_iter().map(|key| key.path).collect()
}

/// Security key prompts said through the session's events, where no
/// desktop shows them.
struct EventPrompt {
    tx: Sender<SessionEvent>,
    about: SecurityKeyUse,
}

impl Prompt for EventPrompt {
    fn status(&mut self, status: PromptStatus) {
        let line = match status {
            PromptStatus::InsertKey => format!(
                "Plug in the security key for {} to sign in to {}",
                self.about.key, self.about.host
            ),
            PromptStatus::TouchKey(name) => {
                format!("Touch {name} to sign in to {}", self.about.host)
            }
        };
        let _ = self.tx.try_send(SessionEvent::Banner(Some(line)));
    }

    fn pin(&mut self, _retries: Option<u32>, _wrong: bool) -> Option<String> {
        // Not as a password prompt: a stored password answers those by
        // itself, and would spend the key's PIN tries.
        let _ = self.tx.try_send(SessionEvent::Banner(Some(format!(
            "{} needs its PIN, which only the ThinkTerm desktop app can ask for",
            self.about.key
        ))));
        None
    }

    fn cancelled(&self) -> bool {
        false
    }

    fn failed(&mut self, error: &KeyError) {
        if !matches!(error, KeyError::Cancelled) {
            let _ = self.tx.try_send(SessionEvent::Banner(Some(format!(
                "{}: {error}",
                self.about.key
            ))));
        }
    }
}

/// The agent a session keeps for its security keys while it lasts.
pub(crate) struct SecurityKeyAgent {
    /// Listening as long as this is kept.
    _agent: SessionAgent,
    /// The key files it serves, which libssh is not given as files.
    pub paths: Vec<PathBuf>,
    /// The key file that signed the sign-in, once one has.
    pub signed_with: Arc<Mutex<Option<PathBuf>>>,
    /// The person's own agent, which the session's passes through.
    pub upstream: Option<PathBuf>,
}

impl crate::sessioninner::SessionInner {
    /// Start the agent for this session's security keys, if it has any,
    /// and have libssh use it. Agent forwarding still hands the host the
    /// person's own agent (`forwarded_agent`).
    pub(crate) fn start_security_key_agent(&mut self) {
        if self.security_key_agent.is_some() {
            return;
        }
        let keys = keys_for(&self.config);
        if keys.is_empty() {
            return;
        }
        let host = self
            .config
            .get(crate::DIALED_AS)
            .or_else(|| self.config.get("hostname"))
            .cloned()
            .unwrap_or_default();
        let upstream = self.identity_agent().map(PathBuf::from);
        let kept_upstream = upstream.clone();
        let tx = self.tx_event.clone();
        let signed_with = Arc::new(Mutex::new(None));
        let record = Arc::clone(&signed_with);
        let declined = Arc::clone(&self.security_key_declined);
        let signer = move |key: &AgentKey, data: &[u8]| -> Result<Vec<u8>, KeyError> {
            let about = SecurityKeyUse {
                host: host.clone(),
                key: key
                    .path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            };
            let mut prompt: Box<dyn Prompt> = match PROMPTS.get() {
                Some(factory) => factory(&about),
                None => Box::new(EventPrompt {
                    tx: tx.clone(),
                    about,
                }),
            };
            match thinkterm_security_key::platform().sign(&key.key, data, &mut *prompt) {
                Ok(signature) => {
                    *record.lock().unwrap_or_else(|e| e.into_inner()) = Some(key.path.clone());
                    Ok(signature)
                }
                Err(err) => {
                    prompt.failed(&err);
                    // For whoever made the session: a sign-in that then
                    // fails is not to be made again by itself. The key not
                    // coming is not the person's answer: they may be away,
                    // and a reconnect asks them again.
                    if !matches!(err, KeyError::NoKey | KeyError::Timeout) {
                        declined.store(true, Ordering::SeqCst);
                    }
                    Err(err)
                }
            }
        };
        let paths = keys.iter().map(|key| key.path.clone()).collect();
        match SessionAgent::start(keys, upstream, Arc::new(signer)) {
            Ok(agent) => {
                let socket = agent.socket().to_string_lossy().into_owned();
                self.config.insert("identityagent".to_string(), socket);
                self.security_key_agent = Some(SecurityKeyAgent {
                    _agent: agent,
                    paths,
                    signed_with,
                    upstream: kept_upstream,
                });
            }
            Err(err) => log::error!("starting the security key agent: {err:#}"),
        }
    }

    /// Whether libssh should be given the key file at `file` itself: not
    /// a security key's this session's agent serves.
    pub(crate) fn file_for_libssh(&self, file: &str) -> bool {
        let Some(agent) = &self.security_key_agent else {
            return true;
        };
        let path = expand(file, dirs_next::home_dir().as_deref());
        !agent.paths.contains(&path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use thinkterm_security_key::{SkAlgorithm, SkKey};

    fn write_key(dir: &Path, name: &str) -> PathBuf {
        let mut point = vec![4u8];
        point.extend([3u8; 64]);
        let key = SkKey {
            algorithm: SkAlgorithm::EcdsaP256,
            public: point,
            application: "ssh:".into(),
            flags: 1,
            key_handle: vec![1, 2, 3],
            comment: String::new(),
        };
        let path = dir.join(name);
        std::fs::write(&path, key.private_file()).unwrap();
        path
    }

    #[test]
    fn identity_files_that_are_security_keys_are_offered_once() {
        let dir = tempfile::tempdir().unwrap();
        let sk = write_key(dir.path(), "yubi");
        let plain = dir.path().join("id_rsa");
        std::fs::write(&plain, "-----BEGIN RSA PRIVATE KEY-----\nAAAA\n").unwrap();
        let mut config = ConfigMap::new();
        config.insert(
            "identityfile".into(),
            format!("{} {} {}", plain.display(), sk.display(), sk.display()),
        );
        config.insert("identitiesonly".into(), "yes".into());
        let keys = keys_for(&config);
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].path, sk);
        assert!(is_security_key_file(&sk));
        assert!(!is_security_key_file(&plain));
    }
}
