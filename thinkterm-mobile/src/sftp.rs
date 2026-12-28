//! The part of SFTP that looks: what the files page asks of a host's SFTP
//! server (`ssh::files`), over any stream to one. Version 3 of it, which
//! every server speaks (draft-ietf-secsh-filexfer-02).
//!
//! Nothing here changes anything on a host. Of the protocol's messages it
//! has those that list a folder, say what is at a path and read a file, and
//! a file is opened to be read and for nothing else: there is none here to
//! write, make, rename or remove anything with.
//!
//! What comes back is a stranger's word. Every length in it is held to what
//! is there, an answer to nothing asked ends the session, and no more is
//! kept than was asked for.

use anyhow::{anyhow, ensure, Context, Result};
use futures::FutureExt;
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadHalf, WriteHalf};
use tokio::time::Instant;

/// The messages sent: these, and no other.
const INIT: u8 = 1;
const OPEN: u8 = 3;
const CLOSE: u8 = 4;
const READ: u8 = 5;
const FSTAT: u8 = 8;
const OPENDIR: u8 = 11;
const READDIR: u8 = 12;
const REALPATH: u8 = 16;
const STAT: u8 = 17;

/// What comes back.
const VERSION: u8 = 2;
const STATUS: u8 = 101;
const HANDLE: u8 = 102;
const DATA: u8 = 103;
const NAME: u8 = 104;
const ATTRS: u8 = 105;

/// The version spoken.
const SPOKEN: u32 = 3;

/// How a file is opened (`SSH_FXF_READ`). The other ways, to write it, to
/// make it, to empty it, are not here.
const TO_READ: u32 = 1;

/// The longest message taken: OpenSSH's own bound.
const MESSAGE_MOST: usize = 256 << 10;

/// The most that waits to be looked at while a message is being sent, or for
/// its turn: more than all that is ever asked for at once.
const WAITING_MOST: usize = 4 << 20;

/// How much is taken off the stream at a time.
const TAKEN_AT_ONCE: usize = 32 << 10;

/// How long the server may say nothing at all while an answer is waited for.
const SILENCE: Duration = Duration::from_secs(15);

/// How many times a folder is asked for more of itself before the first of
/// it is there: its end is known a round sooner.
const READDIRS_AT_ONCE: usize = 4;

/// The most links of a folder that are followed, to show what is behind
/// them, and how long that may take: one may lead to a disk that is gone.
const LINKS_FOLLOWED: usize = 256;
const LINKS_WAIT: Duration = Duration::from_secs(3);

/// The longest name taken for one, and the most kept of a folder's: more than
/// thousands of real ones come to.
const NAME_MOST: usize = 4 << 10;
const NAMES_MOST: usize = 2 << 20;

const GARBLED: &str = "the SFTP server's answer is garbled";

/// What the host answered in place of what it was asked. The session goes
/// on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// There is no more of the folder or the file.
    End,
    /// Nothing is there.
    Missing,
    /// The login may not.
    Denied,
    /// For a reason this version of the protocol does not say.
    Other,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::End => "there is no more of it",
            Self::Missing => "nothing is there",
            Self::Denied => "the login may not",
            Self::Other => "the host would not",
        })
    }
}

impl std::error::Error for Refusal {}

/// The server said nothing for [`SILENCE`]: its host may be gone.
#[derive(Debug)]
pub(crate) struct Silent;

impl std::fmt::Display for Silent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the SFTP server stopped answering")
    }
}

impl std::error::Error for Silent {}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Kind {
    Folder,
    #[default]
    File,
    /// A link, to what is not known or not there.
    Link,
    /// A pipe, a socket, a device.
    Other,
}

/// What the host says of what is at a path.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Attrs {
    pub(crate) size: Option<u64>,
    /// None where the server does not say.
    pub(crate) kind: Option<Kind>,
}

impl Attrs {
    fn read(fields: &mut Fields<'_>) -> Result<Self> {
        let flags = fields.u32()?;
        let has = |flag: u32| flags & flag != 0;
        let size = has(0x1).then(|| fields.u64()).transpose()?;
        if has(0x2) {
            // Whose it is.
            fields.bytes(8)?;
        }
        let mode = has(0x4).then(|| fields.u32()).transpose()?;
        if has(0x8) {
            // When it was last read and written.
            fields.bytes(8)?;
        }
        if has(0x8000_0000) {
            // Each takes its lengths' room, so a count that is not true runs
            // out of the message.
            for _ in 0..fields.u32()? {
                fields.string()?;
                fields.string()?;
            }
        }
        let kind = mode.and_then(|mode| {
            Some(match mode & 0o170_000 {
                0o040_000 => Kind::Folder,
                0o100_000 => Kind::File,
                0o120_000 => Kind::Link,
                0 => return None,
                _ => Kind::Other,
            })
        });
        Ok(Self { size, kind })
    }
}

/// Something in a folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Entry {
    pub(crate) name: String,
    /// Whether the name is as the host has it. One that is not text is shown
    /// as well as it can be, and cannot be asked for.
    pub(crate) whole: bool,
    /// What is there; behind a link, what the link leads to.
    pub(crate) kind: Kind,
    pub(crate) size: Option<u64>,
}

/// What is in a folder, in the order the host has it.
#[derive(Debug, Default)]
pub(crate) struct Listed {
    pub(crate) entries: Vec<Entry>,
    /// There is more than was asked for.
    pub(crate) cut: bool,
}

/// `name`, of something in `folder`, as a path.
pub(crate) fn within(folder: &str, name: &str) -> String {
    format!("{}/{name}", folder.trim_end_matches('/'))
}

/// A file open on the host.
pub(crate) struct Opened(Vec<u8>);

/// A message, or part of one, taken from its front. Nothing is read past its
/// end, whatever the lengths in it say.
struct Fields<'a>(&'a [u8]);

impl<'a> Fields<'a> {
    fn bytes(&mut self, count: usize) -> Result<&'a [u8]> {
        let (bytes, left) = self.0.split_at_checked(count).ok_or_else(|| anyhow!(GARBLED))?;
        self.0 = left;
        Ok(bytes)
    }

    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_be_bytes(self.bytes(4)?.try_into()?))
    }

    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_be_bytes(self.bytes(8)?.try_into()?))
    }

    fn string(&mut self) -> Result<&'a [u8]> {
        let length = self.u32()? as usize;
        self.bytes(length)
    }
}

/// A message to the server, its number still to be given (`Sftp::ask`).
struct Message(Vec<u8>);

impl Message {
    fn new(kind: u8) -> Self {
        Self(vec![kind, 0, 0, 0, 0])
    }

    fn u32(mut self, value: u32) -> Self {
        self.0.extend_from_slice(&value.to_be_bytes());
        self
    }

    fn u64(mut self, value: u64) -> Self {
        self.0.extend_from_slice(&value.to_be_bytes());
        self
    }

    fn string(self, bytes: &[u8]) -> Self {
        let mut with = self.u32(bytes.len() as u32);
        with.0.extend_from_slice(bytes);
        with
    }
}

struct Answer {
    kind: u8,
    body: Vec<u8>,
}

impl Answer {
    /// What it holds, if it is a `kind`; the host's `Refusal` if it is one.
    fn holding(&self, kind: u8) -> Result<Fields<'_>> {
        let mut fields = Fields(&self.body);
        if self.kind == STATUS {
            return Err(anyhow::Error::new(match fields.u32()? {
                1 => Refusal::End,
                2 => Refusal::Missing,
                3 => Refusal::Denied,
                _ => Refusal::Other,
            }));
        }
        ensure!(self.kind == kind, GARBLED);
        Ok(fields)
    }
}

/// How much of a file is asked for at once.
///
/// What is on its way from the host stands before all else it sends, what
/// the terminal prints too. So no more is asked for than the line carries in
/// the time an answer takes, and in [`Pace::QUEUED`] besides: a fast line is
/// kept busy, and a slow one still answers a key.
struct Pace {
    /// How many bytes may be asked for and not here yet.
    window: usize,
    /// The least time an answer took to a message that asks for little.
    line: Duration,
    /// Since when `came` bytes have come: as many as the window, and what
    /// the line carries is known again.
    since: Option<Instant>,
    came: usize,
}

impl Pace {
    const QUEUED: Duration = Duration::from_millis(100);
    const LEAST: usize = 8 << 10;
    const FIRST: usize = 32 << 10;
    const MOST: usize = 1 << 20;

    fn new() -> Self {
        Self { window: Self::FIRST, line: Duration::MAX, since: None, came: 0 }
    }

    /// How much is asked for in one message: a small part of the window, for
    /// it not to be passed by much, and no more than every server gives.
    fn piece(&self) -> usize {
        (self.window / 8).min(32 << 10)
    }

    /// An answer that carries little took `took`.
    fn heard(&mut self, took: Duration) {
        self.line = self.line.min(took);
    }

    /// `bytes` of a file came at `now`.
    fn took(&mut self, bytes: usize, now: Instant) {
        let Some(since) = self.since else {
            self.since = Some(now);
            return;
        };
        self.came += bytes;
        if self.came < self.window {
            return;
        }
        let each_sec = self.came as f64 / now.duration_since(since).as_secs_f64().max(1e-6);
        let line = if self.line == Duration::MAX { Duration::ZERO } else { self.line };
        let carried = each_sec * (line + Self::QUEUED).as_secs_f64();
        // Twice as much at the most: a line not yet full carries more than
        // is known.
        self.window = (carried as usize).min(self.window * 2).clamp(Self::LEAST, Self::MOST);
        (self.since, self.came) = (Some(now), 0);
    }
}

/// A session with a host's SFTP server.
pub(crate) struct Sftp<S> {
    reader: ReadHalf<S>,
    writer: WriteHalf<S>,
    /// What came, looked at up to `looked`.
    inbox: Vec<u8>,
    looked: usize,
    next: u32,
    /// The numbers of the messages still to be answered; and those of them
    /// whose answer nobody waits for.
    asked: HashSet<u32>,
    let_go: HashSet<u32>,
    /// Answers that came while another was waited for.
    early: HashMap<u32, Answer>,
    pace: Pace,
}

impl<S: AsyncRead + AsyncWrite> Sftp<S> {
    /// Greets the server at the other end of `stream`.
    pub(crate) async fn start(stream: S) -> Result<Self> {
        let (reader, writer) = tokio::io::split(stream);
        let mut sftp = Self {
            reader,
            writer,
            inbox: Vec::new(),
            looked: 0,
            next: 0,
            asked: HashSet::new(),
            let_go: HashSet::new(),
            early: HashMap::new(),
            pace: Pace::new(),
        };
        let mut hello = Message::new(INIT);
        hello.0[1..].copy_from_slice(&SPOKEN.to_be_bytes());
        sftp.send(hello).await?;
        // The one answer with a version where the others have their number.
        let (version, hello) = sftp.message().await?;
        ensure!(hello.kind == VERSION && version >= SPOKEN, "no SFTP server answers");
        Ok(sftp)
    }

    /// Whether all it was asked is answered, and it can be asked something
    /// else.
    pub(crate) fn idle(&self) -> bool {
        self.asked.len() == self.let_go.len() && self.early.is_empty()
    }

    /// Whether it still can after a while unused: not where the host has
    /// ended it since, or said what it was not asked.
    pub(crate) fn still_idle(&mut self) -> bool {
        loop {
            match self.whole_message() {
                Ok(None) => {}
                Ok(Some((number, _))) if self.let_go.remove(&number) => {
                    self.asked.remove(&number);
                    continue;
                }
                _ => return false,
            }
            self.inbox.reserve(TAKEN_AT_ONCE);
            match self.reader.read_buf(&mut self.inbox).now_or_never() {
                None => return self.idle(),
                Some(Ok(count)) if count > 0 => {}
                Some(_) => return false,
            }
        }
    }

    /// The login's home, as a whole path.
    pub(crate) async fn home(&mut self) -> Result<String> {
        let answer = self.asked_and_answered(Message::new(REALPATH).string(b".")).await?;
        let mut fields = answer.holding(NAME)?;
        ensure!(fields.u32()? >= 1, GARBLED);
        let home = String::from_utf8(fields.string()?.to_vec()).context("the login's home")?;
        ensure!(home.starts_with('/') && !home.contains('\0'), GARBLED);
        Ok(home)
    }

    /// What is at `path`, behind a link what the link leads to.
    pub(crate) async fn look(&mut self, path: &str) -> Result<Attrs> {
        let answer = self.asked_and_answered(Message::new(STAT).string(path.as_bytes())).await?;
        Attrs::read(&mut answer.holding(ATTRS)?)
    }

    /// A size for the open file itself, if the server offers one.
    pub(crate) async fn size_of(&mut self, file: &Opened) -> Result<Option<u64>> {
        let answer = self.asked_and_answered(Message::new(FSTAT).string(&file.0)).await?;
        // Restricted OpenSSH servers can allow READ but deny FSTAT.
        // Use the original size and EOF check on those servers.
        let mut fields = match answer.holding(ATTRS) {
            Err(err) if matches!(err.downcast_ref(), Some(Refusal::Denied | Refusal::Other)) => return Ok(None),
            result => result?,
        };
        let attrs = Attrs::read(&mut fields)?;
        ensure!(attrs.kind.unwrap_or_default() == Kind::File, Refusal::Other);
        Ok(attrs.size)
    }

    /// What is in `folder`, at most `most` of it.
    pub(crate) async fn list(&mut self, folder: &str, most: usize) -> Result<Listed> {
        let answer = self.asked_and_answered(Message::new(OPENDIR).string(folder.as_bytes())).await?;
        let open = Opened(answer.holding(HANDLE)?.string()?.to_vec());
        let mut listed = Listed::default();
        // How many names came, those that are none too, and what is kept.
        let (mut seen, mut kept) = (0, 0);
        let (mut waiting, mut more) = (VecDeque::new(), true);
        loop {
            while more && waiting.len() < READDIRS_AT_ONCE {
                waiting.push_back(self.ask(Message::new(READDIR).string(&open.0)).await?);
            }
            let Some(number) = waiting.pop_front() else { break };
            let answer = self.answer_to(number).await?;
            if !more {
                continue;
            }
            match answer.holding(NAME) {
                Ok(mut names) => {
                    let count = names.u32()?;
                    // None at all would be asked for again for ever.
                    more = count > 0;
                    for _ in 0..count {
                        let (name, long) = (names.string()?, names.string()?);
                        let entry = entry(name, long, Attrs::read(&mut names)?);
                        seen += 1;
                        kept += entry.as_ref().map_or(0, |entry| entry.name.len());
                        // The folder itself and the one above it come too.
                        let full = entry.is_some() && listed.entries.len() >= most;
                        if full || seen > most + 2 || kept > NAMES_MOST {
                            (listed.cut, more) = (true, false);
                            break;
                        }
                        listed.entries.extend(entry);
                    }
                }
                Err(err) if err.downcast_ref() == Some(&Refusal::End) => more = false,
                Err(err) => return Err(err),
            }
        }
        self.close(open).await?;
        // One link that leads nowhere in time leaves the rest as they are.
        let _ = tokio::time::timeout(LINKS_WAIT, self.follow_links(folder, &mut listed.entries)).await;
        Ok(listed)
    }

    /// Says of each link among `entries`, in `folder`, what is behind it.
    async fn follow_links(&mut self, folder: &str, entries: &mut [Entry]) -> Result<()> {
        let links = entries.iter_mut().filter(|entry| entry.kind == Kind::Link && entry.whole);
        let mut waiting = Vec::new();
        for link in links.take(LINKS_FOLLOWED) {
            let path = within(folder, &link.name);
            waiting.push((self.ask(Message::new(STAT).string(path.as_bytes())).await?, link));
        }
        for (number, link) in waiting {
            let answer = self.answer_to(number).await?;
            // One that leads nowhere stays a link.
            let Ok(mut fields) = answer.holding(ATTRS) else { continue };
            let behind = Attrs::read(&mut fields)?;
            (link.kind, link.size) = (behind.kind.unwrap_or_default(), behind.size);
        }
        Ok(())
    }

    /// Opens the file at `path`, to be read. It must be known to be one
    /// (`look`): opening a pipe nobody writes to would never be answered.
    pub(crate) async fn open(&mut self, path: &str) -> Result<Opened> {
        let message = Message::new(OPEN).string(path.as_bytes()).u32(TO_READ).u32(0);
        let answer = self.asked_and_answered(message).await?;
        let open = answer.holding(HANDLE)?.string()?.to_vec();
        Ok(Opened(open))
    }

    /// Lets go of a file or a folder; the host's word on it is not waited
    /// for.
    pub(crate) async fn close(&mut self, open: Opened) -> Result<()> {
        let number = self.ask(Message::new(CLOSE).string(&open.0)).await?;
        self.let_go.insert(number);
        Ok(())
    }

    /// Reads `file` from `from` up to `to`, `take` being handed each piece
    /// and where in the file it belongs: not always in order. How far the
    /// file went: `to`, or less if it ends before.
    pub(crate) async fn read(
        &mut self,
        file: &Opened,
        from: u64,
        to: u64,
        take: &mut dyn FnMut(u64, &[u8]) -> Result<()>,
    ) -> Result<u64> {
        let (mut next, mut end) = (from, to);
        // The pieces asked for: where each begins and ends.
        let mut coming: HashMap<u32, (u64, u64)> = HashMap::new();
        let mut coming_bytes = 0;
        // What a piece that came short left.
        let mut left: Vec<(u64, u64)> = Vec::new();
        loop {
            while coming_bytes < self.pace.window {
                let (begin, until) = match left.pop() {
                    Some(piece) => piece,
                    None if next < end => {
                        let begin = next;
                        next = end.min(next + self.pace.piece() as u64);
                        (begin, next)
                    }
                    None => break,
                };
                let message = Message::new(READ).string(&file.0).u64(begin).u32((until - begin) as u32);
                coming.insert(self.ask(message).await?, (begin, until));
                coming_bytes += (until - begin) as usize;
            }
            if coming.is_empty() {
                return Ok(end);
            }
            let (number, answer) = self.answer().await?;
            let (begin, until) = coming.remove(&number).ok_or_else(|| anyhow!(GARBLED))?;
            coming_bytes -= (until - begin) as usize;
            match answer.holding(DATA) {
                Ok(mut fields) => {
                    let bytes = fields.string()?;
                    // None at all would be asked for again for ever.
                    ensure!(!bytes.is_empty() && bytes.len() as u64 <= until - begin, GARBLED);
                    take(begin, bytes)?;
                    self.pace.took(bytes.len(), Instant::now());
                    let came_to = begin + bytes.len() as u64;
                    if came_to < until {
                        left.push((came_to, until));
                    }
                }
                Err(err) if err.downcast_ref() == Some(&Refusal::End) => end = end.min(begin),
                Err(err) => return Err(err),
            }
        }
    }

    async fn asked_and_answered(&mut self, message: Message) -> Result<Answer> {
        let asked = Instant::now();
        let number = self.ask(message).await?;
        let answer = self.answer_to(number).await?;
        self.pace.heard(asked.elapsed());
        Ok(answer)
    }

    /// Sends `message`, and says which it is, for its answer.
    async fn ask(&mut self, mut message: Message) -> Result<u32> {
        let number = self.next;
        self.next = self.next.wrapping_add(1);
        message.0[1..5].copy_from_slice(&number.to_be_bytes());
        self.asked.insert(number);
        self.send(message).await?;
        Ok(number)
    }

    /// Sends a message, taking in what comes meanwhile: a channel nobody
    /// reads fills, and a full one stalls the whole connection, this message
    /// with it.
    async fn send(&mut self, message: Message) -> Result<()> {
        let mut bytes = (message.0.len() as u32).to_be_bytes().to_vec();
        bytes.extend_from_slice(&message.0);
        let mut left = &bytes[..];
        while !left.is_empty() {
            self.inbox.reserve(TAKEN_AT_ONCE);
            tokio::select! {
                biased;
                wrote = self.writer.write(left) => {
                    let wrote = wrote.context("writing to the SFTP server")?;
                    ensure!(wrote > 0, "the SFTP server is gone");
                    left = &left[wrote..];
                }
                read = self.reader.read_buf(&mut self.inbox) => {
                    ensure!(read.context("reading from the SFTP server")? > 0, "the SFTP server is gone");
                    ensure!(self.inbox.len() - self.looked <= WAITING_MOST, "the SFTP server said more than it was asked");
                }
                () = tokio::time::sleep(SILENCE) => return Err(anyhow::Error::new(Silent)),
            }
        }
        Ok(())
    }

    /// The answer to message `number`.
    async fn answer_to(&mut self, number: u32) -> Result<Answer> {
        loop {
            if let Some(answer) = self.early.remove(&number) {
                return Ok(answer);
            }
            let (came, answer) = self.answer().await?;
            self.early.insert(came, answer);
            let kept: usize = self.early.values().map(|answer| answer.body.len()).sum();
            ensure!(kept <= WAITING_MOST, "the SFTP server said more than it was asked");
        }
    }

    /// The next answer anybody waits for, and to which message it is.
    async fn answer(&mut self) -> Result<(u32, Answer)> {
        loop {
            let (number, answer) = self.message().await?;
            ensure!(self.asked.remove(&number), "the SFTP server answered what it was not asked");
            if !self.let_go.remove(&number) {
                return Ok((number, answer));
            }
        }
    }

    /// The next message that comes, whole, and its number.
    async fn message(&mut self) -> Result<(u32, Answer)> {
        loop {
            if let Some(message) = self.whole_message()? {
                return Ok(message);
            }
            self.inbox.reserve(TAKEN_AT_ONCE);
            let read = tokio::time::timeout(SILENCE, self.reader.read_buf(&mut self.inbox))
                .await
                .map_err(|_| anyhow::Error::new(Silent))?;
            ensure!(read.context("reading from the SFTP server")? > 0, "the SFTP server is gone");
        }
    }

    /// The first message in the inbox, if all of it is there.
    fn whole_message(&mut self) -> Result<Option<(u32, Answer)>> {
        let Some((length, rest)) = self.inbox[self.looked..].split_first_chunk() else {
            return Ok(None);
        };
        let length = u32::from_be_bytes(*length) as usize;
        // Its kind and its number are in every one.
        ensure!((5..=MESSAGE_MOST).contains(&length), GARBLED);
        let Some(message) = rest.get(..length) else {
            return Ok(None);
        };
        let mut fields = Fields(&message[1..]);
        let number = fields.u32()?;
        let answer = Answer { kind: message[0], body: fields.0.to_vec() };
        self.looked += 4 + length;
        // Moved up once at least half of it is done with, not at each
        // message.
        if self.looked * 2 >= self.inbox.len() {
            self.inbox.drain(..self.looked);
            self.looked = 0;
        }
        Ok(Some((number, answer)))
    }
}

/// Something in a folder as the host names it, `long` being its line of
/// `ls -l`. None for the folder itself, the one above it, and what is no
/// name: a path is made with it.
fn entry(name: &[u8], long: &[u8], attrs: Attrs) -> Option<Entry> {
    let no_name = name.is_empty() || name.len() > NAME_MOST || name.contains(&b'/') || name.contains(&0);
    if no_name || matches!(name, b"." | b"..") {
        return None;
    }
    // A server that leaves the kind out has it in the line.
    let kind = attrs.kind.unwrap_or(match long.first() {
        Some(b'd') => Kind::Folder,
        Some(b'l') => Kind::Link,
        Some(b'p' | b's' | b'c' | b'b') => Kind::Other,
        _ => Kind::File,
    });
    Some(Entry {
        name: String::from_utf8_lossy(name).into_owned(),
        whole: std::str::from_utf8(name).is_ok(),
        kind,
        size: attrs.size,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::io::DuplexStream;

    fn string(bytes: &[u8]) -> Vec<u8> {
        [&(bytes.len() as u32).to_be_bytes()[..], bytes].concat()
    }

    fn framed(kind: u8, number: u32, body: &[u8]) -> Vec<u8> {
        [&(body.len() as u32 + 5).to_be_bytes()[..], &[kind], &number.to_be_bytes()[..], body].concat()
    }

    fn status(number: u32, code: u32) -> Vec<u8> {
        framed(STATUS, number, &[&code.to_be_bytes()[..], &string(b"in words"), &string(b"en")].concat())
    }

    /// A size and a mode, as most servers say them.
    fn attrs(size: u64, mode: u32) -> Vec<u8> {
        [&0x5u32.to_be_bytes()[..], &size.to_be_bytes()[..], &mode.to_be_bytes()[..]].concat()
    }

    fn names(number: u32, entries: &[(&[u8], &str, Vec<u8>)]) -> Vec<u8> {
        let mut body = (entries.len() as u32).to_be_bytes().to_vec();
        for (name, long, attrs) in entries {
            body.extend([string(name), string(long.as_bytes()), attrs.clone()].concat());
        }
        framed(NAME, number, &body)
    }

    /// The messages a server got: the kind of each, and what is after its
    /// number.
    type Got = Arc<Mutex<Vec<(u8, Vec<u8>)>>>;

    /// A server that says to each message, by its kind, its number and what
    /// is after that, what `says` has for it.
    fn server(mut says: impl FnMut(u8, u32, &[u8]) -> Vec<u8> + Send + 'static) -> (DuplexStream, Got) {
        let (ours, mut theirs) = tokio::io::duplex(64 << 10);
        let got = Got::default();
        let log = got.clone();
        tokio::spawn(async move {
            while let Ok(length) = theirs.read_u32().await {
                let mut message = vec![0; length as usize];
                theirs.read_exact(&mut message).await.unwrap();
                let (kind, number) = (message[0], u32::from_be_bytes(message[1..5].try_into().unwrap()));
                log.lock().unwrap().push((kind, message[5..].to_vec()));
                let said = match kind {
                    INIT => framed(VERSION, number, b""),
                    _ => says(kind, number, &message[5..]),
                };
                if theirs.write_all(&said).await.is_err() {
                    return;
                }
            }
        });
        (ours, got)
    }

    /// One that has a file of `content`, and gives at most `at_once` of it
    /// to a question.
    pub(crate) fn server_with(content: Vec<u8>, at_once: usize) -> (DuplexStream, Got) {
        file_server(content, at_once, None)
    }

    pub(crate) fn file_server(content: Vec<u8>, at_once: usize, size_when_open: Option<u64>) -> (DuplexStream, Got) {
        server(move |kind, number, asked| match kind {
            OPEN => framed(HANDLE, number, &string(b"file")),
            FSTAT => {
                assert_eq!(Fields(asked).string().unwrap(), b"file");
                match size_when_open {
                    Some(size) => framed(ATTRS, number, &attrs(size, 0o100_644)),
                    None => status(number, 8),
                }
            }
            CLOSE => status(number, 0),
            READ => {
                let mut fields = Fields(asked);
                assert_eq!(fields.string().unwrap(), b"file");
                let (from, count) = (fields.u64().unwrap() as usize, fields.u32().unwrap() as usize);
                match content.get(from..) {
                    Some(rest) if !rest.is_empty() => {
                        framed(DATA, number, &string(&rest[..rest.len().min(count).min(at_once)]))
                    }
                    _ => status(number, 1),
                }
            }
            _ => panic!("a message of kind {kind}"),
        })
    }

    fn some_bytes(count: usize) -> Vec<u8> {
        (0..count as u32).map(|at| (at.wrapping_mul(2_654_435_761) >> 24) as u8).collect()
    }

    /// What `file` holds from its start up to `to`, however its pieces come.
    async fn whole<S: AsyncRead + AsyncWrite>(sftp: &mut Sftp<S>, file: &Opened, to: u64) -> Result<Vec<u8>> {
        let mut content = vec![0; to as usize];
        let end = sftp
            .read(file, 0, to, &mut |at, bytes| {
                content[at as usize..][..bytes.len()].copy_from_slice(bytes);
                Ok(())
            })
            .await?;
        content.truncate(end as usize);
        Ok(content)
    }

    #[tokio::test]
    async fn a_folder_is_what_the_host_has_in_it() {
        let mut round = 0;
        let (stream, got) = server(move |kind, number, asked| match kind {
            OPENDIR => framed(HANDLE, number, &string(b"folder")),
            READDIR => {
                round += 1;
                match round {
                    1 => names(
                        number,
                        &[
                            (b".", "drwxr-xr-x", attrs(4096, 0o040_755)),
                            (b"..", "drwxr-xr-x", attrs(4096, 0o040_755)),
                            (b"notes.txt", "-rw-r--r--", attrs(12, 0o100_644)),
                            (b"src", "drwxr-xr-x", attrs(4096, 0o040_755)),
                            // Not names: a path made with one leads elsewhere.
                            (b"", "-rw-r--r--", attrs(1, 0o100_644)),
                            (b"../../etc/passwd", "-rw-r--r--", attrs(1, 0o100_644)),
                            (b"nul\0", "-rw-r--r--", attrs(1, 0o100_644)),
                        ],
                    ),
                    2 => names(
                        number,
                        &[
                            (b"not-text-\xff", "-rw-r--r--", attrs(3, 0o100_644)),
                            (b"pipe", "prw-r--r--", attrs(0, 0o010_644)),
                            (b"to-src", "lrwxrwxrwx", attrs(3, 0o120_777)),
                            (b"to-nothing", "lrwxrwxrwx", attrs(3, 0o120_777)),
                            // From a server that says no more than the line.
                            (b"plain", "drwxr-xr-x", 0u32.to_be_bytes().to_vec()),
                        ],
                    ),
                    _ => status(number, 1),
                }
            }
            STAT if asked.ends_with(b"/home/me/to-src") => framed(ATTRS, number, &attrs(4096, 0o040_755)),
            STAT => status(number, 2),
            CLOSE => status(number, 0),
            _ => panic!("a message of kind {kind}"),
        });
        let mut sftp = Sftp::start(stream).await.unwrap();
        let listed = sftp.list("/home/me", 100).await.unwrap();
        let entries: Vec<_> = listed.entries.iter().map(|entry| (entry.name.as_str(), entry.kind, entry.whole)).collect();
        assert_eq!(
            entries,
            [
                ("notes.txt", Kind::File, true),
                ("src", Kind::Folder, true),
                ("not-text-\u{fffd}", Kind::File, false),
                ("pipe", Kind::Other, true),
                ("to-src", Kind::Folder, true),
                ("to-nothing", Kind::Link, true),
                ("plain", Kind::Folder, true),
            ]
        );
        assert_eq!(listed.entries[0].size, Some(12));
        assert!(!listed.cut);
        // The word on the folder let go of comes when it comes.
        assert!(sftp.idle());
        tokio::task::yield_now().await;
        assert!(got.lock().unwrap().iter().any(|(kind, _)| *kind == CLOSE));
        assert!(sftp.still_idle());
        assert!(sftp.asked.is_empty() && sftp.let_go.is_empty());
        assert!(sftp.look("/home/me/other").await.is_err());
        assert!(sftp.still_idle());
    }

    #[tokio::test]
    async fn a_session_the_host_ended_meanwhile_is_not_asked_again() {
        let (ours, mut theirs) = tokio::io::duplex(1 << 10);
        theirs.write_all(&framed(VERSION, 3, b"")).await.unwrap();
        let mut sftp = Sftp::start(ours).await.unwrap();
        assert!(sftp.still_idle());
        // A word nobody asked for, or none ever again.
        theirs.write_all(&status(5, 0)).await.unwrap();
        assert!(!sftp.still_idle());

        let (ours, mut theirs) = tokio::io::duplex(1 << 10);
        theirs.write_all(&framed(VERSION, 3, b"")).await.unwrap();
        let mut sftp = Sftp::start(ours).await.unwrap();
        drop(theirs);
        assert!(!sftp.still_idle());
    }

    #[tokio::test]
    async fn a_folder_too_large_is_cut_and_said_to_be() {
        let mut next = 0;
        let (stream, _) = server(move |kind, number, _| match kind {
            OPENDIR => framed(HANDLE, number, &string(b"folder")),
            READDIR if next < 100 => {
                next += 1;
                let named: Vec<String> = (0..10).map(|at| format!("{next}-{at}")).collect();
                let entries: Vec<_> =
                    named.iter().map(|name| (name.as_bytes(), "-rw-r--r--", attrs(1, 0o100_644))).collect();
                names(number, &entries)
            }
            READDIR => status(number, 1),
            _ => status(number, 0),
        });
        let mut sftp = Sftp::start(stream).await.unwrap();
        let listed = sftp.list("/", 25).await.unwrap();
        assert_eq!((listed.entries.len(), listed.cut), (25, true));
        assert!(sftp.idle());
    }

    /// Of a server that never says it was all, no more is kept than a page
    /// can show, and it is not asked for ever.
    #[tokio::test]
    async fn a_folder_without_an_end_is_given_one() {
        let long = "n".repeat(NAME_MOST);
        for (name, kept, cut) in [(None, 0, false), (Some("."), 0, true), (Some(&*long), NAMES_MOST / NAME_MOST, true)] {
            let name = name.map(str::to_string);
            let (stream, _) = server(move |kind, number, _| match kind {
                OPENDIR => framed(HANDLE, number, &string(b"folder")),
                READDIR => {
                    let entries: Vec<_> = name.iter().map(|name| (name.as_bytes(), "-", attrs(1, 0o100_644))).collect();
                    names(number, &entries)
                }
                _ => status(number, 0),
            });
            let mut sftp = Sftp::start(stream).await.unwrap();
            let listed = tokio::time::timeout(Duration::from_secs(20), sftp.list("/", 5_000)).await.unwrap().unwrap();
            assert_eq!((listed.entries.len(), listed.cut), (kept, cut));
            assert!(sftp.idle());
        }
    }

    /// The first is never answered; what comes for the others is held to a
    /// bound.
    #[tokio::test]
    async fn answers_that_wait_for_their_turn_do_not_pile_up() {
        let (stream, _) = server(|_, number, _| match number {
            0 => Vec::new(),
            _ => framed(ATTRS, number, &[0; MESSAGE_MOST - 5]),
        });
        let mut sftp = Sftp::start(stream).await.unwrap();
        for _ in 0..LINKS_FOLLOWED {
            sftp.ask(Message::new(STAT)).await.unwrap();
        }
        assert!(sftp.answer_to(0).await.err().unwrap().to_string().contains("more than it was asked"));
    }

    #[tokio::test]
    async fn only_so_many_links_of_a_folder_are_followed() {
        let mut listed = false;
        let (stream, got) = server(move |kind, number, _| match kind {
            OPENDIR => framed(HANDLE, number, &string(b"folder")),
            READDIR if !std::mem::replace(&mut listed, true) => {
                let named: Vec<String> = (0..LINKS_FOLLOWED + 10).map(|at| at.to_string()).collect();
                let entries: Vec<_> =
                    named.iter().map(|name| (name.as_bytes(), "lrwxrwxrwx", attrs(1, 0o120_777))).collect();
                names(number, &entries)
            }
            READDIR => status(number, 1),
            STAT => framed(ATTRS, number, &attrs(9, 0o100_644)),
            _ => status(number, 0),
        });
        let mut sftp = Sftp::start(stream).await.unwrap();
        let listed = sftp.list("/", 1000).await.unwrap();
        let links = listed.entries.iter().filter(|entry| entry.kind == Kind::Link).count();
        assert_eq!((listed.entries.len(), links), (LINKS_FOLLOWED + 10, 10));
        assert_eq!(got.lock().unwrap().iter().filter(|(kind, _)| *kind == STAT).count(), LINKS_FOLLOWED);
    }

    /// One link to a disk that is gone does not keep the folder back.
    #[tokio::test(start_paused = true)]
    async fn a_link_that_is_never_answered_for_stays_a_link() {
        let mut listed = false;
        let (stream, _) = server(move |kind, number, asked| match kind {
            OPENDIR => framed(HANDLE, number, &string(b"folder")),
            READDIR if !std::mem::replace(&mut listed, true) => names(
                number,
                &[
                    (b"good", "lrwxrwxrwx", attrs(3, 0o120_777)),
                    (b"stuck", "lrwxrwxrwx", attrs(3, 0o120_777)),
                ],
            ),
            READDIR => status(number, 1),
            STAT if asked.ends_with(b"/good") => framed(ATTRS, number, &attrs(9, 0o100_644)),
            STAT => Vec::new(),
            _ => status(number, 0),
        });
        let mut sftp = Sftp::start(stream).await.unwrap();
        let listed = sftp.list("/", 100).await.unwrap();
        let entries: Vec<_> = listed.entries.iter().map(|entry| (entry.name.as_str(), entry.kind, entry.size)).collect();
        assert_eq!(entries, [("good", Kind::File, Some(9)), ("stuck", Kind::Link, Some(3))]);
        assert!(!sftp.idle() && !sftp.still_idle(), "an answer may still come: not one to ask anything else");
    }

    #[tokio::test]
    async fn what_the_host_would_not_is_told_apart_and_does_not_end_the_session() {
        let mut codes = [2, 3, 4, 8, 99].into_iter();
        let (stream, _) = server(move |_, number, _| match codes.next() {
            Some(code) => status(number, code),
            None => framed(ATTRS, number, &attrs(7, 0o100_600)),
        });
        let mut sftp = Sftp::start(stream).await.unwrap();
        for refusal in [Refusal::Missing, Refusal::Denied, Refusal::Other, Refusal::Other, Refusal::Other] {
            let err = sftp.look("/there").await.unwrap_err();
            assert_eq!(err.downcast_ref(), Some(&refusal));
            assert!(sftp.idle());
        }
        assert_eq!(sftp.look("/there").await.unwrap(), Attrs { size: Some(7), kind: Some(Kind::File) });
    }

    /// The pieces of a file are put where they belong, whatever they come
    /// as: short, late, or one before another.
    #[tokio::test]
    async fn a_file_is_read_whole_from_pieces_of_any_kind() {
        for (size, at_once) in [(0, 1), (1, 1 << 20), (32 << 10, 1 << 20), ((1 << 20) + 17, 1 << 20), (300_000, 7_001)] {
            let content = some_bytes(size);
            let (stream, _) = server_with(content.clone(), at_once);
            let mut sftp = Sftp::start(stream).await.unwrap();
            let file = sftp.open("/file").await.unwrap();
            // Asked for past its end, as when it was larger a moment ago.
            assert_eq!(whole(&mut sftp, &file, size as u64 + 100_000).await.unwrap(), content, "{size} by {at_once}");
            sftp.close(file).await.unwrap();
            assert!(sftp.idle());
        }

        // Each two answers the other way round.
        let content = some_bytes(400_000);
        let has = content.clone();
        let mut held = None;
        let (stream, _) = server(move |kind, number, asked| match kind {
            READ => {
                let mut fields = Fields(asked);
                fields.string().unwrap();
                let (from, count) = (fields.u64().unwrap() as usize, fields.u32().unwrap() as usize);
                let last = from + count >= has.len();
                let said = framed(DATA, number, &string(&has[from..has.len().min(from + count)]));
                match held.take() {
                    Some(before) => [said, before].concat(),
                    None if last => said,
                    None => {
                        held = Some(said);
                        Vec::new()
                    }
                }
            }
            _ => framed(HANDLE, number, &string(b"file")),
        });
        let mut sftp = Sftp::start(stream).await.unwrap();
        let file = sftp.open("/file").await.unwrap();
        assert_eq!(whole(&mut sftp, &file, content.len() as u64).await.unwrap(), content);
    }

    /// Nothing a server says makes this wait for ever, take what is not
    /// there, or keep what was not asked for.
    #[tokio::test]
    async fn an_answer_that_cannot_be_right_ends_the_session() {
        let one = |body: &[u8]| [&1u32.to_be_bytes()[..], body].concat();
        let answers: Vec<(&str, u8, Vec<u8>)> = vec![
            ("no length", STAT, vec![0, 0, 0, 0]),
            ("a length with no room for a number", STAT, vec![0, 0, 0, 4, ATTRS, 0, 0, 0]),
            ("a length past any message's", STAT, (MESSAGE_MOST as u32 + 1).to_be_bytes().to_vec()),
            ("the largest length", STAT, u32::MAX.to_be_bytes().to_vec()),
            ("another's number", STAT, framed(ATTRS, 77, &attrs(1, 0o100_644))),
            ("another kind of answer", STAT, framed(DATA, 0, &string(b"text"))),
            ("fields cut off", STAT, framed(ATTRS, 0, &0x5u32.to_be_bytes())),
            ("an endless count of extras", STAT, framed(ATTRS, 0, &[0x8000_0000u32.to_be_bytes(), [255; 4]].concat())),
            ("a name past the message's end", REALPATH, framed(NAME, 0, &one(&5000u32.to_be_bytes()))),
            ("no name at all", REALPATH, framed(NAME, 0, &0u32.to_be_bytes())),
            ("a home that is no whole path", REALPATH, names(0, &[(b"here", "", attrs(1, 0o040_755))])),
        ];
        for (what, kind, answer) in answers {
            let (stream, _) = server(move |_, _, _| answer.clone());
            let mut sftp = Sftp::start(stream).await.unwrap();
            let asked = async {
                match kind {
                    STAT => sftp.look("/there").await.map(drop),
                    _ => sftp.home().await.map(drop),
                }
            };
            let answered = tokio::time::timeout(Duration::from_secs(5), asked).await;
            let err = answered.expect(what).expect_err(what);
            assert!(err.downcast_ref::<Refusal>().is_none(), "{what}: {err:#}");
        }

        // A file's pieces: with nothing in them, or more than was asked for.
        for piece in [Vec::new(), some_bytes(100)] {
            let (stream, _) = server(move |kind, number, _| match kind {
                READ => framed(DATA, number, &string(&piece)),
                _ => framed(HANDLE, number, &string(b"file")),
            });
            let mut sftp = Sftp::start(stream).await.unwrap();
            let file = sftp.open("/file").await.unwrap();
            assert!(whole(&mut sftp, &file, 50).await.is_err());
        }

        // One that talks on and on, and takes in nothing.
        let (ours, mut theirs) = tokio::io::duplex(1 << 10);
        tokio::spawn(async move {
            theirs.write_all(&framed(VERSION, 3, b"")).await.unwrap();
            while theirs.write_all(&[7; 1 << 10]).await.is_ok() {}
        });
        let mut sftp = Sftp::start(ours).await.unwrap();
        let long = "x".repeat(8 << 10);
        assert!(sftp.look(&long).await.is_err());
        assert!(sftp.inbox.len() <= WAITING_MOST + (1 << 20));
    }

    #[tokio::test(start_paused = true)]
    async fn a_server_that_says_nothing_is_given_up_on() {
        let (stream, _) = server(|_, _, _| Vec::new());
        let mut sftp = Sftp::start(stream).await.unwrap();
        let since = Instant::now();
        let err = sftp.look("/there").await.unwrap_err();
        assert!(err.is::<Silent>(), "{err:#}");
        assert_eq!(since.elapsed().as_secs(), SILENCE.as_secs());

        // One that does not take in what it is sent, either.
        let (ours, mut theirs) = tokio::io::duplex(64);
        theirs.write_all(&framed(VERSION, 3, b"")).await.unwrap();
        let mut sftp = Sftp::start(ours).await.unwrap();
        let err = sftp.look(&"x".repeat(1000)).await.unwrap_err();
        assert!(err.is::<Silent>(), "{err:#}");
        drop(theirs);
    }

    /// What `Pace` does with a line that carries `each_sec` bytes and takes
    /// `there_and_back` for a word and its answer: how much of the line a
    /// file of `size` bytes used, and the longest a key pressed after the
    /// first few seconds, once the line is known, would have waited behind
    /// it.
    fn over_a_line(each_sec: f64, there_and_back: Duration, size: usize) -> (f64, Duration) {
        let mut pace = Pace::new();
        pace.heard(there_and_back);
        let start = Instant::now();
        let (mut now, mut free) = (start, start);
        let (mut next, mut on_its_way) = (0, 0);
        let mut coming: VecDeque<(Instant, usize)> = VecDeque::new();
        let mut wait = Duration::ZERO;
        loop {
            while next < size && on_its_way < pace.window {
                let piece = pace.piece().min(size - next);
                // Sent once the line is free of what was asked for before.
                free = free.max(now + there_and_back) + Duration::from_secs_f64(piece as f64 / each_sec);
                coming.push_back((free, piece));
                (next, on_its_way) = (next + piece, on_its_way + piece);
            }
            if now > start + Duration::from_secs(5) {
                wait = wait.max(free.saturating_duration_since(now + there_and_back));
            }
            let Some((came, piece)) = coming.pop_front() else { break };
            now = came;
            on_its_way -= piece;
            pace.took(piece, now);
        }
        (size as f64 / each_sec / (now - start).as_secs_f64(), wait)
    }

    #[test]
    fn a_fast_line_is_kept_busy_and_a_slow_one_still_answers_a_key() {
        const MB: f64 = (1 << 20) as f64;
        // At home, in a city, across an ocean, a phone's outside, and one's
        // on a train.
        for (each_sec, there_and_back) in [(50.0 * MB, 2), (10.0 * MB, 30), (2.0 * MB, 180), (0.5 * MB, 60), (0.05 * MB, 300), (0.02 * MB, 500)] {
            let (used, waited) = over_a_line(each_sec, Duration::from_millis(there_and_back), (each_sec * 20.0) as usize);
            assert!(used > 0.85, "{each_sec} bytes a second, {there_and_back} ms: {used:.2} of the line used");
            assert!(
                waited < Duration::from_millis(200),
                "{each_sec} bytes a second, {there_and_back} ms: a key waits {waited:?}"
            );
        }
    }

    /// Against OpenSSH's own server, held to the messages that look: it is
    /// started to refuse any other, and to write nothing.
    #[cfg(unix)]
    #[tokio::test]
    async fn opensshs_server_is_read_with_nothing_but_the_messages_that_look() {
        use std::process::{Command, Stdio};

        let programs = ["/usr/lib/openssh/sftp-server", "/usr/libexec/openssh/sftp-server", "/usr/libexec/sftp-server"];
        let Some(program) = programs.into_iter().find(|path| std::path::Path::new(path).exists()) else {
            eprintln!("untried: no sftp-server here");
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        let content = some_bytes(5_000_001);
        std::fs::write(at("large"), &content).unwrap();
        std::fs::write(at("empty"), b"").unwrap();
        std::fs::create_dir(at("folder")).unwrap();
        for number in 0..700 {
            std::fs::write(at("folder").join(format!("file {number}")), b"x").unwrap();
        }
        std::os::unix::fs::symlink("folder", at("to-folder")).unwrap();
        std::os::unix::fs::symlink("nowhere", at("to-nothing")).unwrap();
        assert!(Command::new("mkfifo").arg(at("pipe")).status().unwrap().success());

        let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        let end = || Stdio::from(std::os::fd::OwnedFd::from(theirs.try_clone().unwrap()));
        let mut child = Command::new(program)
            .args(["-R", "-p", "open,close,read,opendir,readdir,realpath,stat,fstat", "-d"])
            .arg(dir.path())
            .stdin(end())
            .stdout(end())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        drop(theirs);
        ours.set_nonblocking(true).unwrap();
        let mut sftp = Sftp::start(tokio::net::UnixStream::from_std(ours).unwrap()).await.unwrap();

        let home = sftp.home().await.unwrap();
        assert_eq!(std::path::Path::new(&home), dir.path().canonicalize().unwrap());
        let mut listed = sftp.list(&home, 100).await.unwrap().entries;
        listed.sort_by(|a, b| a.name.cmp(&b.name));
        let entries: Vec<_> = listed.iter().map(|entry| (entry.name.as_str(), entry.kind)).collect();
        assert_eq!(
            entries,
            [
                ("empty", Kind::File),
                ("folder", Kind::Folder),
                ("large", Kind::File),
                ("pipe", Kind::Other),
                ("to-folder", Kind::Folder),
                ("to-nothing", Kind::Link),
            ]
        );
        let folder = sftp.list(&within(&home, "to-folder"), 10_000).await.unwrap();
        assert_eq!((folder.entries.len(), folder.cut), (700, false));

        for (name, content) in [("large", &content[..]), ("empty", b"")] {
            let path = within(&home, name);
            let attrs = sftp.look(&path).await.unwrap();
            assert_eq!(attrs, Attrs { size: Some(content.len() as u64), kind: Some(Kind::File) });
            let file = sftp.open(&path).await.unwrap();
            assert_eq!(sftp.size_of(&file).await.unwrap(), attrs.size);
            assert!(whole(&mut sftp, &file, content.len() as u64).await.unwrap() == content, "{name}");
            sftp.close(file).await.unwrap();
        }
        let err = sftp.look(&within(&home, "not-there")).await.unwrap_err();
        assert_eq!(err.downcast_ref(), Some(&Refusal::Missing));
        assert!(sftp.list(&within(&home, "large"), 10).await.is_err(), "a file is no folder");
        assert_eq!(sftp.look(&home).await.unwrap().kind, Some(Kind::Folder));

        drop(sftp);
        assert!(child.wait().unwrap().success());
    }
}
