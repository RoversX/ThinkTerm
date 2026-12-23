//! The port the bridge listens on for Claude Code's mod on Windows, where a
//! mod is not known to reach a Unix socket. Only this computer reaches it.
//! There is a socket beside it for all that: Claude Code sends a request to a
//! port of this computer's through the proxy it is told to use, if any, and
//! one to a socket never. The mod takes the one that answers, and with a
//! proxy the socket alone.
//!
//! All of this computer reaches the port, other people on it too, and once a
//! bridge is gone any of them can listen where it did. So:
//!
//! - nothing said in the chat is in a request to the port. The mod leaves it
//!   in a file beside the port's own, which only this person reads, and says
//!   that it is there ([`left`]). Whoever listens instead learns no more;
//! - each side shows the other that it has the key, which is in the port's
//!   file, whichever way they talk. A request carries a word, another each
//!   time, and an HMAC-SHA256 of it and of what is asked; its answer one of
//!   that word and of what is answered. A request without it is read no
//!   further than its head and told nothing, and an answer without it is not
//!   heeded.
//!
//! The key itself never goes over either.

use super::claude::LEFT;
use super::private;
use anyhow::{Context, Result};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::fs::File;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
#[cfg(windows)]
use uds_windows::{UnixListener, UnixStream};

/// The most connections held at a time that have not shown the key.
pub(super) const STRANGERS: usize = 32;
/// How long one may take to: all of its head.
pub(super) const SHOWN_WITHIN: Duration = Duration::from_secs(5);
/// How long all of a request's body may take after it.
pub(super) const TOLD_WITHIN: Duration = Duration::from_secs(60);

/// What the two sides show each other that they have.
pub(super) struct Key([u8; 32]);

impl Key {
    fn new() -> Result<Self> {
        let mut key = [0; 32];
        getrandom::fill(&mut key)
            .map_err(|err| anyhow::anyhow!("no randomness for a key: {err}"))?;
        Ok(Self(key))
    }

    /// Over what `who` says: a line each for them, for the word and for the
    /// rest, and none of the first two has a line's end in it.
    fn over(&self, who: &str, word: &str, said: &str) -> Hmac<Sha256> {
        let mut mac =
            Hmac::<Sha256>::new_from_slice(&self.0).expect("HMAC takes a key of any length");
        for part in [who, "\n", word, "\n", said] {
            mac.update(part.as_bytes());
        }
        mac
    }

    /// Whether `shown` is what the mod shows with a request that has `word`
    /// and asks `asked` ("GET /ops?ack=1"). How long that takes to say tells
    /// nothing of what would be right.
    pub(super) fn admits(&self, shown: &str, word: &str, asked: &str) -> bool {
        let right = self.over("mod", word, asked);
        hex::decode(shown).is_ok_and(|shown| right.verify_slice(&shown).is_ok())
    }

    /// What the mod shows, and the key as a file has it: the mod's side, for
    /// tests.
    #[cfg(test)]
    pub(super) fn shown(&self, word: &str, asked: &str) -> String {
        hex::encode(self.over("mod", word, asked).finalize().into_bytes())
    }

    #[cfg(test)]
    pub(super) fn read(file: &Path) -> (u16, PathBuf, Self) {
        let said: serde_json::Value =
            serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
        let key = hex::decode(said["key"].as_str().unwrap()).unwrap();
        let socket = said["socket"].as_str().unwrap_or_default().into();
        (
            said["port"].as_u64().unwrap() as u16,
            socket,
            Self(key.try_into().unwrap()),
        )
    }

    /// What shows the mod, which gave `word`, that the bridge answers this.
    pub(super) fn proof(&self, word: &str, status: u16, body: &str) -> String {
        let right = self.over("bridge", word, &format!("{status}\n{body}"));
        hex::encode(right.finalize().into_bytes())
    }
}

/// What the mod left beside the port's `file`, which it calls `name`: read
/// once, and taken away. None for more than `most`.
pub(super) fn left(file: &Path, name: &str, most: usize) -> io::Result<Option<Vec<u8>>> {
    // No more than a name: one beside this file and none elsewhere.
    let plain = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'-';
    if name.is_empty() || name.len() > 64 || !name.bytes().all(plain) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let file = file.with_extension(format!("{name}{LEFT}"));
    let mut said = Vec::new();
    let read = File::open(&file).and_then(|file| file.take(most as u64 + 1).read_to_end(&mut said));
    let _ = std::fs::remove_file(&file);
    read.map(|read| (read <= most).then_some(said))
}

/// The port and the socket, listened on.
pub(super) struct Door {
    pub(super) port: TcpListener,
    pub(super) at: SocketAddr,
    /// None where the system has no such sockets, or its path is too long.
    pub(super) socket: Option<(UnixListener, PathBuf)>,
    pub(super) key: Key,
}

impl Door {
    /// Listens on a port the system picks and on a socket beside `file`,
    /// which is left to say where they are, and the key.
    pub(super) fn open(file: &Path) -> Result<Self> {
        let key = Key::new()?;
        let port =
            TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).context("listening on this computer")?;
        let at = port
            .local_addr()
            .context("asking for the port listened on")?;
        // Not named as a socket on its own is, which is asked for no key.
        let path = file.with_extension(SOCKET);
        let _ = std::fs::remove_file(&path);
        let socket = match UnixListener::bind(&path) {
            Ok(socket) => Some((socket, path)),
            Err(err) => {
                log::debug!("claude chat: no socket beside the port: {err}");
                None
            }
        };
        let said = serde_json::json!({
            "port": at.port(),
            "socket": socket.as_ref().map(|(_, path)| path.display().to_string()),
            "key": hex::encode(key.0),
        });
        let left = private::write(file, said.to_string().as_bytes())
            .with_context(|| format!("writing {}", file.display()));
        if let (Err(_), Some((_, path))) = (&left, &socket) {
            let _ = std::fs::remove_file(path);
        }
        left.map(|()| Self {
            port,
            at,
            socket,
            key,
        })
    }
}

/// How the socket beside a port's file is named: as it is, but for this.
pub(super) const SOCKET: &str = "unix";

/// A connection, whichever way it came.
pub(super) trait Connection: Read + Write + Sized {
    /// Another hold of the same one.
    fn again(&self) -> io::Result<Self>;
    /// How long a read of it, and a write to it, may wait.
    fn read_within(&self, wait: Duration) -> io::Result<()>;
    fn write_within(&self, wait: Duration) -> io::Result<()>;
}

macro_rules! connections {
    ($($kind:ty)*) => {
        $(impl Connection for $kind {
            fn again(&self) -> io::Result<Self> {
                self.try_clone()
            }
            fn read_within(&self, wait: Duration) -> io::Result<()> {
                self.set_read_timeout(Some(wait))
            }
            fn write_within(&self, wait: Duration) -> io::Result<()> {
                self.set_write_timeout(Some(wait))
            }
        })*
    };
}

connections!(TcpStream UnixStream);

/// How many connections there are that have not shown the key.
#[derive(Default)]
pub(super) struct Strangers(Arc<AtomicUsize>);

/// One of them, until this is dropped.
pub(super) struct Stranger(Arc<AtomicUsize>);

impl Strangers {
    /// Counts one more: none past the most there may be.
    pub(super) fn one_more(&self) -> Option<Stranger> {
        let more = |now| (now < STRANGERS).then_some(now + 1);
        self.0
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, more)
            .ok()?;
        Some(Stranger(self.0.clone()))
    }
}

impl Drop for Stranger {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// A connection read until a set time, however little comes at a time.
pub(super) struct Until<S> {
    stream: S,
    until: Instant,
}

impl<S: Connection> Until<S> {
    pub(super) fn new(stream: S, wait: Duration) -> Self {
        Self {
            stream,
            until: Instant::now() + wait,
        }
    }

    /// Gives it `wait` from now on.
    pub(super) fn wait(&mut self, wait: Duration) {
        self.until = Instant::now() + wait;
    }
}

impl<S: Connection> Read for Until<S> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let left = self.until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        self.stream.read_within(left)?;
        self.stream.read(buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_shows_what_it_is_and_nothing_else_does() {
        // As another implementation makes them of the bytes 0 to 31.
        let key = Key(std::array::from_fn(|at| at as u8));
        let asked = "GET /ops?copy=a&ack=1";
        let shown = "4c60a11014b49a38769015d061520a8f0432f8c29762a9a687a4c269c2919062";
        assert!(key.admits(shown, "00ff", asked) && key.shown("00ff", asked) == shown);
        assert_eq!(
            key.proof("00ff", 200, r#"{"ops":[]}"#),
            "960dffc6e8862bdbcd248d168ab38756d810621ba3b85d068f3fc3a0a36615b3"
        );
        // It is good for that request alone, and no proof is it, whatever
        // word is asked for.
        for (word, asked) in [
            ("00fe", asked),
            ("", asked),
            ("00ff", "GET /ops?copy=a&ack=2"),
        ] {
            assert!(!key.admits(shown, word, asked), "{word} {asked}");
        }
        for word in ["", "mod", "00ff", "mod\n00ff"] {
            assert!(
                !key.admits(&key.proof(word, 200, "{}"), "00ff", asked),
                "{word}"
            );
        }
        for other in [
            "",
            "00",
            "zz",
            &shown[1..],
            &format!("{shown}00"),
            &hex::encode(key.0),
            &"0".repeat(64),
        ] {
            assert!(!key.admits(other, "00ff", asked), "{other}");
        }
        let other = Key::new().unwrap();
        assert!(!other.admits(shown, "00ff", asked));
        assert_ne!(other.0, Key::new().unwrap().0);
        // Nor is one proof another answer's.
        assert_ne!(key.proof("00ff", 200, "{}"), key.proof("00ff", 403, "{}"));
        assert_ne!(key.proof("00ff", 200, "{}"), key.proof("00ff", 200, "[]"));
    }

    #[test]
    fn what_is_left_beside_the_port_is_read_once_and_from_nowhere_else() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("claude-1-2.port");
        let beside = dir.path().join("claude-1-2.abc-7.ev");
        std::fs::write(&beside, "said").unwrap();
        assert_eq!(left(&file, "abc-7", 4).unwrap().unwrap(), b"said");
        assert!(!beside.exists());
        assert!(left(&file, "abc-7", 4).is_err());
        // Too much: taken away, and not taken in.
        std::fs::write(&beside, "said!").unwrap();
        assert!(left(&file, "abc-7", 4).unwrap().is_none());
        assert!(!beside.exists());
        std::fs::create_dir(dir.path().join("claude-1-2.a")).unwrap();
        for (name, named) in [
            ("", "claude-1-2..ev"),
            ("../b", "b.ev"),
            ("a/../../b", "b.ev"),
            (r"a\b", r"claude-1-2.a\b.ev"),
            ("a.b", "claude-1-2.a.b.ev"),
            (&"a".repeat(65), "b.ev"),
        ] {
            let other = dir.path().join(named);
            std::fs::write(&other, "other").unwrap();
            assert!(left(&file, name, 9).is_err(), "{name}");
            assert!(other.exists(), "{name}");
            std::fs::remove_file(&other).unwrap();
        }
    }

    #[test]
    fn the_file_says_where_and_only_this_computer_reaches_it() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("claude-1-2.port");
        let door = Door::open(&file).unwrap();
        assert!(door.at.ip().is_loopback());
        let (port, socket, key) = Key::read(&file);
        assert_eq!((port, key.0), (door.at.port(), door.key.0));
        // Its socket is no name of one that asks for no key.
        assert!(!socket.to_string_lossy().ends_with(".sock"));
        assert_eq!(door.socket.as_ref().map(|(_, path)| path), Some(&socket));
        assert!(UnixStream::connect(&socket).is_ok());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        // One that left its socket behind is no hindrance.
        drop(door);
        let door = Door::open(&file).unwrap();
        assert!(door.socket.is_some());
        // A socket's path that is too long: the port alone.
        let deep = dir.path().join("a".repeat(100));
        std::fs::create_dir(&deep).unwrap();
        let door = Door::open(&deep.join("a.port")).unwrap();
        assert!(
            door.socket.is_none()
                && std::fs::read_to_string(deep.join("a.port"))
                    .unwrap()
                    .contains(r#""socket":null"#)
        );
        // Where the file cannot be left, nothing listens, nor is left.
        assert!(Door::open(&dir.path().join("none").join("a.port")).is_err());
        let taken = dir.path().join("taken.port");
        std::fs::create_dir_all(taken.join("in it")).unwrap();
        assert!(Door::open(&taken).is_err());
        assert!(!dir.path().join("taken.unix").exists());
    }

    #[test]
    fn strangers_are_few_at_a_time() {
        let strangers = Strangers::default();
        let mut held: Vec<Stranger> = (0..STRANGERS)
            .map(|_| strangers.one_more().unwrap())
            .collect();
        assert!(strangers.one_more().is_none());
        held.pop();
        assert!(strangers.one_more().is_some());
        let last = strangers.one_more();
        assert!(last.is_some() && strangers.one_more().is_none());
    }

    #[test]
    fn a_connection_that_drips_is_not_waited_on_for_longer() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut other = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (stream, _) = listener.accept().unwrap();
        let drip = std::thread::spawn(move || {
            // Something every so often, well within any one read's wait.
            while other.write_all(b"x").is_ok() {
                std::thread::sleep(Duration::from_millis(20));
            }
        });
        let began = Instant::now();
        let mut until = Until::new(stream, Duration::from_millis(300));
        let err = std::io::copy(&mut until, &mut io::sink()).unwrap_err();
        assert!(
            matches!(
                err.kind(),
                io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
            ),
            "{err}"
        );
        assert!((Duration::from_millis(250)..Duration::from_secs(5)).contains(&began.elapsed()));
        until.wait(Duration::from_secs(5));
        assert_eq!(until.read(&mut [0; 1]).unwrap(), 1);
        drop(until);
        drip.join().unwrap();
    }
}
