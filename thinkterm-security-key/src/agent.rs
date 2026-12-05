//! An SSH agent for one session's security keys. libssh signs only with
//! key files it can read or through an agent, so a session with security
//! keys points libssh here: this agent offers those keys, has the key sign
//! when one is chosen, and passes everything else on to the person's own
//! agent, whose keys are offered as before.

use crate::keyfile::SkKey;
use crate::wire::{Reader, Writer};
use crate::KeyError;
use std::collections::HashSet;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use wezterm_uds::{UnixListener, UnixStream};

const FAILURE: u8 = 5;
const REQUEST_IDENTITIES: u8 = 11;
const IDENTITIES_ANSWER: u8 = 12;
const SIGN_REQUEST: u8 = 13;
const SIGN_RESPONSE: u8 = 14;
const MAX_MESSAGE: usize = 256 * 1024;

/// A security key credential and the file it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentKey {
    /// Only its public key while `locked`.
    pub key: SkKey,
    pub path: PathBuf,
    /// The file is kept under a passphrase, which the signer asks for: its
    /// public key is offered meanwhile, read from outside the encryption.
    pub locked: bool,
}

/// Signs `data` with an agent key, asking the person whatever that takes.
pub type Signer = dyn Fn(&AgentKey, &[u8]) -> Result<Vec<u8>, KeyError> + Send + Sync;

/// The agent, listening while it lives.
pub struct SessionAgent {
    socket: PathBuf,
    dir: PathBuf,
    stop: Arc<AtomicBool>,
    accept: Option<std::thread::JoinHandle<()>>,
}

impl SessionAgent {
    /// Listen on a socket of its own, in a folder only this account can
    /// open, for `keys`, passing the rest on to the agent at `upstream`.
    pub fn start(
        keys: Vec<AgentKey>,
        upstream: Option<PathBuf>,
        signer: Arc<Signer>,
    ) -> io::Result<Self> {
        let dir = private_dir()?;
        let socket = dir.join("a");
        let listener = match UnixListener::bind(&socket) {
            Ok(listener) => listener,
            Err(err) => {
                let _ = std::fs::remove_dir(&dir);
                return Err(err);
            }
        };
        let stop = Arc::new(AtomicBool::new(false));
        let keys = Arc::new(keys);
        let accept = {
            let stop = Arc::clone(&stop);
            std::thread::Builder::new()
                .name("security key agent".into())
                .spawn(move || {
                    for client in listener.incoming() {
                        if stop.load(Ordering::SeqCst) {
                            break;
                        }
                        let Ok(client) = client else {
                            continue;
                        };
                        let keys = Arc::clone(&keys);
                        let upstream = upstream.clone();
                        let signer = Arc::clone(&signer);
                        let _ = std::thread::Builder::new()
                            .name("security key agent client".into())
                            .spawn(move || serve(client, &keys, upstream.as_deref(), &*signer));
                    }
                })?
        };
        Ok(Self {
            socket,
            dir,
            stop,
            accept: Some(accept),
        })
    }

    /// Where libssh reaches the agent: its `IdentityAgent`.
    pub fn socket(&self) -> &Path {
        &self.socket
    }
}

impl Drop for SessionAgent {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wakes the accept loop, which then sees the stop.
        let _ = UnixStream::connect(&self.socket);
        if let Some(accept) = self.accept.take() {
            let _ = accept.join();
        }
        let _ = std::fs::remove_file(&self.socket);
        let _ = std::fs::remove_dir(&self.dir);
    }
}

/// A new folder for the socket that only this account can open. Short,
/// since a socket path has about a hundred bytes on macOS.
fn private_dir() -> io::Result<PathBuf> {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|dir| dir.is_dir())
        .unwrap_or_else(std::env::temp_dir);
    for _ in 0..16 {
        let tag = u32::from_ne_bytes(crate::keyfile::random_bytes::<4>());
        let dir = base.join(format!("tt-sk-{tag:08x}"));
        #[allow(unused_mut)] // set only where folders have modes
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        match builder.create(&dir) {
            Ok(()) => return Ok(dir),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::other("no free folder name for the agent socket"))
}

fn read_message(stream: &mut UnixStream) -> io::Result<Option<Vec<u8>>> {
    let mut len = [0u8; 4];
    match stream.read_exact(&mut len) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(err) => return Err(err),
    }
    let len = u32::from_be_bytes(len) as usize;
    if len == 0 || len > MAX_MESSAGE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "agent message size",
        ));
    }
    let mut message = vec![0u8; len];
    stream.read_exact(&mut message)?;
    Ok(Some(message))
}

fn write_message(stream: &mut UnixStream, message: &[u8]) -> io::Result<()> {
    let mut framed = (message.len() as u32).to_be_bytes().to_vec();
    framed.extend_from_slice(message);
    stream.write_all(&framed)
}

/// The person's own agent, reached on first need.
struct Upstream<'a> {
    path: Option<&'a Path>,
    stream: Option<UnixStream>,
    offered: Option<HashSet<Vec<u8>>>,
}

impl Upstream<'_> {
    fn ask(&mut self, message: &[u8]) -> Option<Vec<u8>> {
        let path = self.path?;
        if self.stream.is_none() {
            self.stream = UnixStream::connect(path).ok();
        }
        let stream = self.stream.as_mut()?;
        let answer = write_message(stream, message)
            .and_then(|()| read_message(stream))
            .ok()
            .flatten();
        if answer.is_none() {
            self.stream = None;
            self.offered = None;
        }
        answer
    }

    fn identities(&mut self) -> Vec<(Vec<u8>, Vec<u8>)> {
        let Some(identities) = self
            .ask(&[REQUEST_IDENTITIES])
            .and_then(|answer| parse_identities(&answer))
        else {
            self.offered = None;
            return Vec::new();
        };
        self.offered = Some(identities.iter().map(|(blob, _)| blob.clone()).collect());
        identities
    }

    fn offered(&mut self, blob: &[u8]) -> bool {
        // A client may sign on a fresh connection without listing first.
        if self.offered.is_none() {
            self.identities();
        }
        self.offered
            .as_ref()
            .is_some_and(|keys| keys.contains(blob))
    }
}

fn serve(mut client: UnixStream, keys: &[AgentKey], upstream: Option<&Path>, signer: &Signer) {
    let mut upstream = Upstream {
        path: upstream,
        stream: None,
        offered: None,
    };
    while let Ok(Some(message)) = read_message(&mut client) {
        let answer = answer(&message, keys, &mut upstream, signer);
        if write_message(&mut client, &answer).is_err() {
            break;
        }
    }
}

/// libssh can stop after the first signing failure. Prefer confirmed
/// credentials, retaining configuration order among unknown ones. When
/// every token is absent, keep the keys so signing can prompt for one.
fn local_identities(
    keys: &[AgentKey],
    mut holds: impl FnMut(&SkKey) -> Option<bool>,
) -> Vec<&AgentKey> {
    let mut candidates: Vec<_> = keys
        .iter()
        .map(|key| {
            let held = if key.locked { None } else { holds(&key.key) };
            (key, held)
        })
        .collect();
    if candidates.iter().any(|(_, held)| *held != Some(false)) {
        candidates.retain(|(_, held)| *held != Some(false));
    }
    candidates.sort_by_key(|(_, held)| *held != Some(true));
    candidates.into_iter().map(|(key, _)| key).collect()
}

fn answer(message: &[u8], keys: &[AgentKey], upstream: &mut Upstream, signer: &Signer) -> Vec<u8> {
    match message[0] {
        REQUEST_IDENTITIES => {
            let mut identities = upstream.identities();
            let platform = crate::platform();
            for key in local_identities(keys, |key| platform.holds(key)) {
                let blob = key.key.public_blob();
                if !identities.iter().any(|(have, _)| *have == blob) {
                    let comment = key.path.display().to_string();
                    identities.push((blob, comment.into_bytes()));
                }
            }
            let mut writer = Writer::new();
            writer.u8(IDENTITIES_ANSWER).u32(identities.len() as u32);
            for (blob, comment) in &identities {
                writer.string(blob).string(comment);
            }
            writer.finish()
        }
        SIGN_REQUEST => {
            let mut reader = Reader::new(&message[1..]);
            let (Ok(blob), Ok(data)) = (reader.string(), reader.string()) else {
                return vec![FAILURE];
            };
            // An open file's credential before a locked copy of it; and a
            // locked one the person's own agent holds -- opened there
            // already -- is its to sign with, no passphrase asked.
            let ours = keys
                .iter()
                .filter(|key| key.key.public_blob() == blob)
                .min_by_key(|key| key.locked);
            if ours.is_none_or(|key| key.locked) && upstream.offered(blob) {
                if let Some(answer) = upstream.ask(message) {
                    if answer.first() == Some(&SIGN_RESPONSE) {
                        return answer;
                    }
                }
            }
            match ours {
                Some(key) => match signer(key, data) {
                    Ok(signature) => Writer::new().u8(SIGN_RESPONSE).string(signature).finish(),
                    Err(err) => {
                        log::warn!("security key {}: {err}", key.path.display());
                        vec![FAILURE]
                    }
                },
                None => vec![FAILURE],
            }
        }
        _ => upstream.ask(message).unwrap_or_else(|| vec![FAILURE]),
    }
}

fn parse_identities(answer: &[u8]) -> Option<Vec<(Vec<u8>, Vec<u8>)>> {
    let (&kind, rest) = answer.split_first()?;
    if kind != IDENTITIES_ANSWER {
        return None;
    }
    let mut reader = Reader::new(rest);
    let count = reader.u32().ok()? as usize;
    let mut identities = Vec::with_capacity(count.min(1024));
    for _ in 0..count {
        let blob = reader.string().ok()?.to_vec();
        let comment = reader.string().ok()?.to_vec();
        identities.push((blob, comment));
    }
    Some(identities)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keyfile::{SkAlgorithm, FLAG_USER_PRESENCE};
    use std::sync::Mutex;

    fn sk(tag: u8) -> AgentKey {
        let mut point = vec![4u8];
        point.extend([tag; 64]);
        AgentKey {
            key: SkKey {
                algorithm: SkAlgorithm::EcdsaP256,
                public: point,
                application: "ssh:".into(),
                flags: FLAG_USER_PRESENCE,
                key_handle: vec![tag; 16],
                comment: String::new(),
            },
            path: PathBuf::from(format!("/keys/{tag}")),
            locked: false,
        }
    }

    fn ask(socket: &Path, message: &[u8]) -> Vec<u8> {
        let mut stream = UnixStream::connect(socket).unwrap();
        write_message(&mut stream, message).unwrap();
        read_message(&mut stream).unwrap().unwrap()
    }

    /// The person's own agent, holding `held` alone, and how many signing
    /// requests it received (including any it could not answer).
    fn upstream_holding(held: Vec<u8>) -> (tempfile::TempDir, PathBuf, Arc<Mutex<u32>>) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent");
        let listener = UnixListener::bind(&path).unwrap();
        let signed = Arc::new(Mutex::new(0));
        let counted = Arc::clone(&signed);
        std::thread::spawn(move || {
            for client in listener.incoming() {
                let mut client = client.unwrap();
                while let Ok(Some(message)) = read_message(&mut client) {
                    let answer = match message[0] {
                        REQUEST_IDENTITIES => Writer::new()
                            .u8(IDENTITIES_ANSWER)
                            .u32(1)
                            .string(&held)
                            .string("theirs")
                            .finish(),
                        SIGN_REQUEST => {
                            *counted.lock().unwrap() += 1;
                            if Reader::new(&message[1..]).string().ok() == Some(&held[..]) {
                                Writer::new().u8(SIGN_RESPONSE).string("their sig").finish()
                            } else {
                                vec![FAILURE]
                            }
                        }
                        _ => vec![FAILURE],
                    };
                    write_message(&mut client, &answer).unwrap();
                }
            }
        });
        (dir, path, signed)
    }

    fn sign_request(blob: &[u8]) -> Vec<u8> {
        Writer::new()
            .u8(SIGN_REQUEST)
            .string(blob)
            .string("data")
            .u32(0)
            .finish()
    }

    #[test]
    fn a_locked_file_the_persons_agent_holds_is_its_to_sign_with() {
        let mut locked = sk(7);
        locked.locked = true;
        let other_locked = AgentKey {
            path: PathBuf::from("/keys/8"),
            ..{
                let mut key = sk(8);
                key.locked = true;
                key
            }
        };
        let (_dir, upstream, upstream_signed) = upstream_holding(locked.key.public_blob());
        let signed = Arc::new(Mutex::new(vec![]));
        let record = Arc::clone(&signed);
        let agent = SessionAgent::start(
            vec![locked.clone(), other_locked.clone()],
            Some(upstream),
            Arc::new(move |key: &AgentKey, _: &[u8]| {
                record.lock().unwrap().push(key.path.clone());
                Ok(b"our sig".to_vec())
            }),
        )
        .unwrap();
        // Opened in the person's agent already: no passphrase asked here.
        let answer = ask(agent.socket(), &sign_request(&locked.key.public_blob()));
        assert_eq!(
            answer,
            Writer::new().u8(SIGN_RESPONSE).string("their sig").finish()
        );
        assert_eq!(*upstream_signed.lock().unwrap(), 1);
        assert!(signed.lock().unwrap().is_empty());
        // One it does not hold is opened here.
        let answer = ask(
            agent.socket(),
            &sign_request(&other_locked.key.public_blob()),
        );
        assert_eq!(
            answer,
            Writer::new().u8(SIGN_RESPONSE).string("our sig").finish()
        );
        assert_eq!(*signed.lock().unwrap(), [PathBuf::from("/keys/8")]);
        assert_eq!(*upstream_signed.lock().unwrap(), 1);
        assert_eq!(ask(agent.socket(), &sign_request(b"unknown")), [FAILURE]);
        assert_eq!(*upstream_signed.lock().unwrap(), 1);
    }

    #[test]
    fn an_open_file_signs_before_a_locked_copy_of_it() {
        let mut locked = sk(3);
        locked.locked = true;
        locked.path = PathBuf::from("/keys/locked");
        let open = sk(3);
        let signed = Arc::new(Mutex::new(vec![]));
        let record = Arc::clone(&signed);
        let agent = SessionAgent::start(
            vec![locked, open],
            None,
            Arc::new(move |key: &AgentKey, _: &[u8]| {
                record.lock().unwrap().push((key.path.clone(), key.locked));
                Ok(b"our sig".to_vec())
            }),
        )
        .unwrap();
        ask(agent.socket(), &sign_request(&sk(3).key.public_blob()));
        assert_eq!(*signed.lock().unwrap(), [(PathBuf::from("/keys/3"), false)]);
    }

    #[test]
    fn configuration_order_breaks_ties_when_presence_is_unknown() {
        let keys = [
            AgentKey {
                locked: true,
                ..sk(1)
            },
            sk(2),
            sk(3),
        ];
        assert_eq!(
            local_identities(&keys, |_| None),
            [&keys[0], &keys[1], &keys[2]]
        );
        let offered = local_identities(&keys, |key| Some(key == &keys[2].key));
        assert_eq!(offered, [&keys[2], &keys[0]]);
        assert_eq!(
            local_identities(&keys[1..], |_| Some(false)),
            [&keys[1], &keys[2]]
        );
    }

    #[test]
    fn it_offers_its_keys_after_the_upstream_ones_and_signs_its_own() {
        // The person's own agent: one key, and a signature for it.
        let theirs = Writer::new()
            .string("ssh-ed25519")
            .string([5u8; 32])
            .finish();
        let upstream_keys = theirs.clone();
        let upstream_dir = tempfile::tempdir().unwrap();
        let upstream_path = upstream_dir.path().join("agent");
        let listener = UnixListener::bind(&upstream_path).unwrap();
        let upstream_signed = Arc::new(Mutex::new(0));
        let counted = Arc::clone(&upstream_signed);
        std::thread::spawn(move || {
            for client in listener.incoming() {
                let mut client = client.unwrap();
                while let Ok(Some(message)) = read_message(&mut client) {
                    let answer = match message[0] {
                        REQUEST_IDENTITIES => Writer::new()
                            .u8(IDENTITIES_ANSWER)
                            .u32(1)
                            .string(&upstream_keys)
                            .string("theirs")
                            .finish(),
                        SIGN_REQUEST => {
                            *counted.lock().unwrap() += 1;
                            Writer::new().u8(SIGN_RESPONSE).string("their sig").finish()
                        }
                        _ => vec![FAILURE],
                    };
                    write_message(&mut client, &answer).unwrap();
                }
            }
        });

        let ours = sk(1);
        let signed = Arc::new(Mutex::new(vec![]));
        let record = Arc::clone(&signed);
        let agent = SessionAgent::start(
            vec![ours.clone()],
            Some(upstream_path),
            Arc::new(move |key: &AgentKey, data: &[u8]| {
                record
                    .lock()
                    .unwrap()
                    .push((key.path.clone(), data.to_vec()));
                Ok(b"our sig".to_vec())
            }),
        )
        .unwrap();

        let answer = ask(agent.socket(), &[REQUEST_IDENTITIES]);
        let identities = parse_identities(&answer).unwrap();
        assert_eq!(identities.len(), 2);
        assert_eq!(identities[0].0, theirs);
        assert_eq!(identities[1].0, ours.key.public_blob());

        let sign = |blob: &[u8]| {
            Writer::new()
                .u8(SIGN_REQUEST)
                .string(blob)
                .string("data")
                .u32(0)
                .finish()
        };
        let answer = ask(agent.socket(), &sign(&ours.key.public_blob()));
        assert_eq!(
            answer,
            Writer::new().u8(SIGN_RESPONSE).string("our sig").finish()
        );
        assert_eq!(
            *signed.lock().unwrap(),
            [(PathBuf::from("/keys/1"), b"data".to_vec())]
        );

        let answer = ask(agent.socket(), &sign(&theirs));
        assert_eq!(
            answer,
            Writer::new().u8(SIGN_RESPONSE).string("their sig").finish()
        );
        assert_eq!(*upstream_signed.lock().unwrap(), 1);

        let socket = agent.socket().to_path_buf();
        drop(agent);
        assert!(!socket.exists());
        assert!(!socket.parent().unwrap().exists());
    }

    #[test]
    fn without_upstream_unknown_keys_and_requests_fail() {
        let agent = SessionAgent::start(
            vec![sk(2)],
            None,
            Arc::new(|_: &AgentKey, _: &[u8]| Err(KeyError::Cancelled)),
        )
        .unwrap();
        let identities = parse_identities(&ask(agent.socket(), &[REQUEST_IDENTITIES])).unwrap();
        assert_eq!(identities.len(), 1);
        let unknown = Writer::new()
            .u8(SIGN_REQUEST)
            .string("not ours")
            .string("data")
            .u32(0)
            .finish();
        assert_eq!(ask(agent.socket(), &unknown), [FAILURE]);
        // A key whose signing fails, here by being cancelled.
        let ours = Writer::new()
            .u8(SIGN_REQUEST)
            .string(sk(2).key.public_blob())
            .string("data")
            .u32(0)
            .finish();
        assert_eq!(ask(agent.socket(), &ours), [FAILURE]);
        assert_eq!(ask(agent.socket(), &[27]), [FAILURE]);
    }

    #[cfg(unix)]
    #[test]
    fn its_folder_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let agent = SessionAgent::start(
            vec![],
            None,
            Arc::new(|_: &AgentKey, _: &[u8]| Err(KeyError::Cancelled)),
        )
        .unwrap();
        let mode = std::fs::metadata(agent.socket().parent().unwrap())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o700);
    }
}
