//! The files page: what is in a host's folders, what is in a file there,
//! and a copy of one for this device, over SFTP (`sftp`) on channels beside
//! the protocol's. They only look: nothing here changes anything on the
//! host. A file goes there as every upload does (`upload`), into the folder
//! on show.
//!
//! What the host's login may read is what the page shows. No path and no
//! name goes to the log.

use super::{bounded, client, timed_out, Cli, HostKeyCheck, Net, Side, TimedOut, STEP};
use crate::sftp::{within, Entry, Kind, Listed, Opened, Refusal, Sftp, Silent};
use anyhow::{Context, Result};
use futures::stream::{FuturesUnordered, StreamExt};
use russh::ChannelMsg;
use serde::Serialize;
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;
use thinkterm_agent_chat::view::{Chat, FileView};
use thinkterm_agent_chat::{Ev, FileShown, FILE_TEXT_SHOWN};
use thinkterm_proto::host::{clean_name, last_part, windows_path};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::sync::{Mutex, Notify};
use tokio::time::Instant;

/// The most of a folder that is shown.
const SHOWN_MOST: usize = 5_000;

/// How many asks go at once, each on a channel of its own: a folder is
/// looked at while a file comes. A host allows only so many channels
/// (`UPLOADS_AT_ONCE`).
const AT_ONCE: usize = 2;

/// How long a session is kept for the next ask once none uses it: opening
/// one takes several times as long as what is asked on it.
const KEPT_FOR: Duration = Duration::from_secs(60);

/// A file no larger than this is read at one go. Of a larger one this much
/// says what it is, and how much more of it there is any use for.
const SMALL: u64 = 64 << 10;
const SNIFFED: u64 = 8 << 10;

/// Pictures larger than this are not shown, as in a chat.
const PICTURE_MOST: u64 = 40 << 20;

/// The most read of a file that does not say how large it is, as the ones
/// under `/proc`, which say nothing at all.
const UNSIZED_MOST: u64 = 16 << 20;

/// Total path bytes for the nearest ancestors, before JSON encoding.
const PARENT_BYTES: usize = 256 << 10;

/// How often it is said how much of a file is here.
const TOLD_EVERY: Duration = Duration::from_millis(100);

/// The login's home, among the folders to list.
pub(crate) const HOME: &str = "~";

/// What the page asks (`Out::Files`), each under a number of the app's own,
/// which its answers come back under.
pub(crate) enum Ask {
    /// What is in the first of `folders` the host will list.
    List { request: u32, folders: Vec<String> },
    /// Only the folder returned by the mux for this tap.
    Terminal { request: u32, folder: tokio::sync::oneshot::Receiver<Option<String>> },
    /// What is in the file at `path`. A picture's own file goes into `into`,
    /// a folder the app made for it on this device.
    Read { request: u32, path: String, into: String },
    /// The file at `path`, whole, into `into`.
    Download { request: u32, path: String, into: String },
    /// Its answer is not wanted any more: what came of a file goes again.
    Cancel(u32),
}

impl Ask {
    pub(crate) fn request(&self) -> u32 {
        match self {
            Self::List { request, .. } | Self::Terminal { request, .. }
            | Self::Read { request, .. } | Self::Download { request, .. } => *request,
            Self::Cancel(request) => *request,
        }
    }
}

/// What came of an ask (`Net::Files`).
pub(crate) struct Said {
    request: u32,
    what: What,
}

enum What {
    Listed(Listing),
    /// What the file holds, and for a picture where its copy is.
    Shown { file: FileShown, saved: Option<String> },
    /// Where the copy is on this device.
    Saved(String),
    /// More of the file is on its way: this much is here, of so much, or of
    /// nobody knows how much (0).
    Coming { here: u64, size: u64 },
    /// Why there is no answer, in a word the apps have a sentence for:
    /// `missing`, `denied`, `no_terminal`, `off` (the host has no SFTP), `lost` (its
    /// connection), `full` (this device), `failed`.
    Failed(&'static str),
}

/// A folder as the page shows it.
struct Listing {
    path: String,
    entries: Vec<Entry>,
    cut: bool,
    /// Whether the host is a Windows computer; none where it is not known.
    windows: Option<bool>,
}

// What is on the host, and where, is the person's: not for a debug dump.
impl std::fmt::Debug for Said {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Said").field("request", &self.request).finish_non_exhaustive()
    }
}

/// The connection is gone, and the answer with it.
#[derive(Debug)]
struct Lost;

/// The host has no SFTP to offer, or what answers for it is something else.
#[derive(Debug)]
struct Off;

impl std::fmt::Display for Lost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the connection is gone")
    }
}

impl std::fmt::Display for Off {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the host offers no SFTP")
    }
}

impl std::error::Error for Lost {}
impl std::error::Error for Off {}

/// What went wrong, in the word the apps know it by.
fn word(err: &anyhow::Error) -> &'static str {
    let full = |err: &std::io::Error| {
        matches!(err.kind(), std::io::ErrorKind::StorageFull | std::io::ErrorKind::QuotaExceeded)
    };
    match err.downcast_ref::<Refusal>() {
        Some(Refusal::Missing) => return "missing",
        Some(Refusal::Denied) => return "denied",
        Some(_) => return "failed",
        None => {}
    }
    if err.is::<Lost>() || err.is::<Silent>() || timed_out(err) {
        "lost"
    } else if err.is::<Off>() {
        "off"
    } else if err.chain().filter_map(|cause| cause.downcast_ref()).any(full) {
        "full"
    } else {
        "failed"
    }
}

type Session = Rc<client::Handle<HostKeyCheck>>;
type Files = Sftp<russh::ChannelStream<client::Msg>>;

/// A session with the host's SFTP server that no ask uses now.
struct Kept {
    on: Session,
    files: Files,
    until: Instant,
}

/// The page's channels, run beside the protocol's and polled with it, as the
/// chats' are.
pub(super) async fn run_files(side: &Side, mut asks: UnboundedReceiver<Ask>, deliver: &dyn Fn(Net)) {
    let kept = RefCell::new(None::<Kept>);
    let mut waiting = VecDeque::<Ask>::new();
    let mut going = FuturesUnordered::new();
    let mut going_on = HashMap::<u32, Rc<Notify>>::new();
    loop {
        while going.len() < AT_ONCE {
            let Some(ask) = waiting.pop_front() else { break };
            let request = ask.request();
            let given_up = Rc::new(Notify::new());
            going_on.insert(request, Rc::clone(&given_up));
            let kept = &kept;
            going.push(async move {
                answer(side, kept, ask, deliver, &given_up).await;
                request
            });
        }
        let until = kept.borrow().as_ref().map(|kept| kept.until);
        tokio::select! {
            ask = asks.recv() => match ask {
                None => break,
                Some(Ask::Cancel(request)) => {
                    waiting.retain(|ask| ask.request() != request);
                    if let Some(given_up) = going_on.remove(&request) {
                        given_up.notify_one();
                    }
                }
                Some(ask) => waiting.push_back(ask),
            },
            Some(request) = going.next(), if !going.is_empty() => {
                going_on.remove(&request);
            }
            () = tokio::time::sleep_until(until.unwrap_or_else(Instant::now)), if until.is_some() => {
                kept.take();
            }
        }
    }
}

/// Answers one ask. `given_up` before it ends, its channel is closed with it,
/// and what came of a file is taken away.
async fn answer(side: &Side, kept: &RefCell<Option<Kept>>, ask: Ask, deliver: &dyn Fn(Net), given_up: &Notify) {
    let request = ask.request();
    let tell = |what| deliver(Net::Files(Said { request, what }));
    // Held while the host opens a channel: that is waited for all the same.
    // One opened for nobody stays until the connection ends, and a host
    // allows only so many.
    let opening = Mutex::new(());
    let what = tokio::select! {
        biased;
        () = async { drop((given_up.notified().await, opening.lock().await)) } => return,
        what = answered(side, kept, ask, &tell, &opening) => what,
    };
    let what = what.unwrap_or_else(|err| {
        let word = word(&err);
        log::info!("a files ask came to nothing: {word}");
        What::Failed(word)
    });
    tell(what);
}

async fn answered(
    side: &Side,
    kept: &RefCell<Option<Kept>>,
    ask: Ask,
    tell: &dyn Fn(What),
    opening: &Mutex<()>,
) -> Result<What> {
    // Do not open an SFTP channel until the mux confirms a directory.
    let ask = match ask {
        Ask::Terminal { request, folder } => {
            let path = bounded("asking for the terminal folder", folder).await.map_err(|_| Lost)?;
            let Some(path) = path.and_then(over_sftp) else {
                return Ok(What::Failed("no_terminal"));
            };
            Ask::List { request, folders: vec![path] }
        }
        other => other,
    };
    let one = kept.take();
    let one = one.and_then(|mut one| (side.still_on(Some(&one.on)) && one.files.still_idle()).then_some(one));
    let (session, ready) = match one {
        Some(Kept { on, files, .. }) => (on, Some(files)),
        None => (side.session().await.map_err(|err| err.context(Lost))?, None),
    };
    let work = async {
        let mut files = match ready {
            Some(files) => files,
            None => open(&session, opening).await?,
        };
        let what = match &ask {
            Ask::List { folders, .. } => list(side, &session, &mut files, folders).await,
            Ask::Read { path, into, .. } => read(side, &session, &mut files, path, into, tell).await,
            Ask::Download { path, into, .. } => download(&mut files, path, into, tell).await,
            Ask::Terminal { .. } | Ask::Cancel(_) => unreachable!("not an SFTP operation"),
        };
        if files.idle() && what.as_ref().err().is_none_or(|err| err.is::<Refusal>()) {
            let until = Instant::now() + KEPT_FOR;
            *kept.borrow_mut() = Some(Kept { on: Rc::clone(&session), files, until });
        }
        what
    };
    let what = tokio::select! {
        what = work => what,
        // Lost beside QUIC: the host it asked may no longer answer.
        () = side.gone(&session) => Err(Lost.into()),
    };
    side.came_to(&session, &what);
    if what.as_ref().is_err_and(|err| err.is::<Silent>()) {
        side.doubt(&session);
    }
    match what {
        Err(err) if !err.is::<Refusal>() && session.is_closed() => Err(err.context(Lost)),
        what => what,
    }
}

// russh closes a stream on drop, but not the raw channel used to negotiate
// the subsystem. Once there is one, `open` can be dropped at any await.
struct Opening(Option<russh::Channel<client::Msg>>);

impl Drop for Opening {
    fn drop(&mut self) {
        if let Some(channel) = self.0.take() {
            tokio::spawn(async move {
                let _ = channel.close().await;
            });
        }
    }
}

async fn open(session: &client::Handle<HostKeyCheck>, opening: &Mutex<()>) -> Result<Files> {
    let held = opening.lock().await;
    let channel = bounded("opening a channel", async {
        use russh::ChannelOpenFailure::{ConnectFailed, ResourceShortage};
        match session.channel_open_session().await {
            // Closing an idle chat and opening Files travel on separate queues.
            // Give the server one chance to finish releasing the session.
            Err(russh::Error::ChannelOpenFailure(ConnectFailed | ResourceShortage)) => {
                tokio::time::sleep(Duration::from_millis(150)).await;
                session.channel_open_session().await
            }
            other => other,
        }
    }).await?;
    let mut opening = Opening(Some(channel));
    drop(held);
    let channel = opening.0.as_mut().unwrap();
    bounded("asking for SFTP", channel.request_subsystem(true, "sftp")).await?;
    let offered = async {
        loop {
            match channel.wait().await {
                Some(ChannelMsg::Success) => return true,
                Some(ChannelMsg::WindowAdjusted { .. }) => {}
                _ => return false,
            }
        }
    };
    let offered = tokio::time::timeout(STEP, offered).await;
    if !offered.map_err(|_| anyhow::Error::new(TimedOut("asking for SFTP")))? {
        return Err(Off.into());
    }
    let stream = opening.0.take().unwrap().into_stream();
    match Sftp::start(stream).await {
        Err(err) if !err.is::<Silent>() => Err(err.context(Off)),
        started => started,
    }
}

async fn list(side: &Side, session: &Session, files: &mut Files, folders: &[String]) -> Result<What> {
    let mut refused = Refusal::Missing;
    for folder in folders {
        let path = match folder.as_str() {
            HOME => files.home().await?,
            path => whole(path),
        };
        let (listed, windows) = tokio::join!(files.list(&path, SHOWN_MOST), runs_windows(side, session));
        match listed {
            Ok(Listed { mut entries, cut }) => {
                in_order(&mut entries);
                return Ok(What::Listed(Listing { path, entries, cut, windows }));
            }
            Err(err) => match err.downcast_ref() {
                Some(refusal) => refused = *refusal,
                None => return Err(err),
            },
        }
    }
    Err(refused.into())
}

/// Only absolute paths on this host. `C:/src` is `/C:/src` to SFTP.
fn over_sftp(path: String) -> Option<String> {
    match path.as_bytes() {
        [b'/', b'/', ..] => None,
        [b'/', ..] => Some(path),
        [drive, b':', b'/', ..] if drive.is_ascii_alphabetic() => Some(format!("/{path}")),
        _ => None,
    }
}

/// `path` as a listing has it: no slash at its end but for a root's own, or
/// a Windows drive's, which without one is another folder.
fn whole(path: &str) -> String {
    match path.trim_end_matches('/') {
        "" => "/".into(),
        path if matches!(path.as_bytes(), [b'/', _, b':']) => format!("{path}/"),
        path => path.into(),
    }
}

/// Whether the host is a Windows computer: how its paths are written there,
/// and whether a file can be left in any of its folders. None where it does
/// not say.
async fn runs_windows(side: &Side, session: &Session) -> Option<bool> {
    side.commands(session).await.ok().map(|cli| matches!(cli, Some(Cli::Named)))
}

/// `path` as a person at the host writes it.
fn written(path: &str, windows: Option<bool>) -> String {
    windows_path(path).filter(|_| windows == Some(true)).unwrap_or_else(|| path.into())
}

/// Folders first, and each by its name as the desktop's file tree has them.
fn in_order(entries: &mut [Entry]) {
    entries.sort_by_cached_key(|entry| (entry.kind != Kind::Folder, entry.name.to_lowercase(), entry.name.clone()));
}

/// What is in the file at `path`: its text, or for a picture a copy of it.
/// A link may lead to a folder: then what is in that.
async fn read(
    side: &Side,
    session: &Session,
    files: &mut Files,
    path: &str,
    into: &str,
    tell: &dyn Fn(What),
) -> Result<What> {
    let there = files.look(path).await?;
    match there.kind.unwrap_or_default() {
        Kind::Folder => return list(side, session, files, &[path.to_string()]).await,
        Kind::File => {}
        Kind::Link | Kind::Other => return Err(Refusal::Other.into()),
    }
    let size = there.size.unwrap_or(0);
    let file = files.open(path).await?;
    let shown = read_open(files, &file, size, path, into, tell).await;
    let closed = files.close(file).await;
    let (mut shown, saved) = shown?;
    closed?;
    shown.path = written(path, runs_windows(side, session).await);
    Ok(What::Shown { file: shown, saved })
}

async fn read_open(
    files: &mut Files,
    file: &Opened,
    size: u64,
    path: &str,
    into: &str,
    tell: &dyn Fn(What),
) -> Result<(FileShown, Option<String>)> {
    let mut shown = FileShown { size, ..Default::default() };
    let mut head = Vec::new();
    let first = if (1..=SMALL).contains(&size) { size } else { SNIFFED };
    more(files, file, &mut head, first).await?;
    if is_picture(&head) {
        if size > PICTURE_MOST {
            shown.error = Some("too_big".into());
            return Ok((shown, None));
        }
        // Its own file is the picture: none is made of it here.
        shown.picture = Some(String::new());
        let saved = copy(files, file, size, &head, path, into, tell).await?;
        return Ok((shown, Some(saved)));
    }
    if head[..head.len().min(SNIFFED as usize)].contains(&0) {
        shown.error = Some("binary".into());
        return Ok((shown, None));
    }
    // A byte past what is shown says that there is more.
    let unsized_and_on = size == 0 && head.len() as u64 == first;
    if first < size || unsized_and_on {
        let most = FILE_TEXT_SHOWN as u64 + 1;
        more(files, file, &mut head, if unsized_and_on { most } else { most.min(size) }).await?;
    }
    shown.cut = head.len() > FILE_TEXT_SHOWN;
    shown.size = match shown.cut {
        true => size.max(head.len() as u64),
        false => head.len() as u64,
    };
    head.truncate(FILE_TEXT_SHOWN);
    shown.text = Some(text(head, shown.cut));
    shown.language = is_markdown(path).then(|| "markdown".into());
    Ok((shown, None))
}

/// Reads on in `file`, of which `bytes` is the start, until there are `most`
/// of them, or no more.
async fn more(files: &mut Files, file: &Opened, bytes: &mut Vec<u8>, most: u64) -> Result<()> {
    let from = bytes.len() as u64;
    let end = files
        .read(file, from, most, &mut |at, piece| {
            let (at, end) = (at as usize, at as usize + piece.len());
            if bytes.len() < end {
                bytes.resize(end, 0);
            }
            bytes[at..end].copy_from_slice(piece);
            Ok(())
        })
        .await?;
    bytes.truncate(end as usize);
    Ok(())
}

/// `bytes` as text; where they are `cut` short, not in the middle of a
/// character.
fn text(mut bytes: Vec<u8>, cut: bool) -> String {
    if let (true, Err(err)) = (cut, std::str::from_utf8(&bytes)) {
        if err.error_len().is_none() {
            bytes.truncate(err.valid_up_to());
        }
    }
    String::from_utf8(bytes).unwrap_or_else(|err| String::from_utf8_lossy(err.as_bytes()).into_owned())
}

/// Whether what begins with `head` is a picture both phones may know. One
/// they turn out not to is shown as what cannot be.
fn is_picture(head: &[u8]) -> bool {
    let brand = head.get(4..12).and_then(|brand| brand.strip_prefix(b"ftyp"));
    head.starts_with(b"\x89PNG\r\n\x1a\n")
        || head.starts_with(b"\xff\xd8\xff")
        || head.starts_with(b"GIF8")
        || (head.starts_with(b"RIFF") && head.get(8..12) == Some(b"WEBP"))
        || matches!(brand, Some(b"heic" | b"heix" | b"heim" | b"heis" | b"mif1" | b"avif"))
}

fn extension(name: &str) -> Option<String> {
    let (stem, extension) = name.rsplit_once('.')?;
    (!stem.is_empty()).then(|| extension.to_ascii_lowercase())
}

fn is_markdown(path: &str) -> bool {
    let extension = last_part(path).and_then(extension);
    matches!(extension.as_deref(), Some("md" | "markdown" | "mdown" | "mkd"))
}

fn has_a_pictures_name(name: &str) -> bool {
    let pictures = ["png", "jpg", "jpeg", "gif", "webp", "heic", "heif", "avif"];
    extension(name).is_some_and(|extension| pictures.contains(&extension.as_str()))
}

async fn download(files: &mut Files, path: &str, into: &str, tell: &dyn Fn(What)) -> Result<What> {
    let there = files.look(path).await?;
    if there.kind.unwrap_or_default() != Kind::File {
        return Err(Refusal::Other.into());
    }
    let file = files.open(path).await?;
    let saved = copy(files, &file, there.size.unwrap_or(0), &[], path, into, tell).await;
    let closed = files.close(file).await;
    let saved = saved?;
    closed?;
    Ok(What::Saved(saved))
}

/// A copy of `file`, which is at `path` on the host and begins with `head`,
/// in the folder `into` of this device; where it is there.
async fn copy(
    files: &mut Sftp<impl tokio::io::AsyncRead + tokio::io::AsyncWrite>,
    file: &Opened,
    size: u64,
    head: &[u8],
    path: &str,
    into: &str,
    tell: &dyn Fn(What),
) -> Result<String> {
    // Save a log up to the size of the opened file. An append after
    // FSTAT belongs to the next download. A preview with a prefix already
    // read and a file with no reliable size still need the EOF check.
    let snapshot = if size > 0 && head.is_empty() { files.size_of(file).await? } else { None };
    let limit = snapshot.unwrap_or(if size == 0 { UNSIZED_MOST } else { size });
    anyhow::ensure!(limit >= size && limit <= i64::MAX as u64, "invalid or reduced download size");
    let size = snapshot.unwrap_or(size);
    let mut saving = Saving::new(into, last_part(path).unwrap_or_default())?;
    saving.put(0, head)?;
    let mut here = head.len() as u64;
    tell(What::Coming { here, size });
    let mut told = Instant::now();
    let to = if snapshot.is_some() { limit } else { limit + 1 };
    let end = files
        .read(file, here, to, &mut |at, piece| {
            anyhow::ensure!(at + piece.len() as u64 <= limit, "download exceeds its size or limit");
            saving.put(at, piece)?;
            here += piece.len() as u64;
            if told.elapsed() >= TOLD_EVERY {
                told = Instant::now();
                tell(What::Coming { here, size });
            }
            Ok(())
        })
        .await?;
    anyhow::ensure!(here == end && (size == 0 || end == size), "incomplete download");
    saving.whole(end)
}

/// A file on its way onto this device: gone again unless it comes whole.
struct Saving {
    path: PathBuf,
    file: std::fs::File,
    /// Where in the file the next byte goes.
    at: u64,
    kept: bool,
}

impl Saving {
    /// `name`, the host's, is made one a file here may have, and one that
    /// reads as it is: the marks that turn writing round let a program's
    /// name end as a picture's does.
    fn new(into: &str, name: &str) -> Result<Self> {
        let turns = |c: &char| matches!(c, '\u{61c}' | '\u{200e}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
        let name: String = name.chars().filter(|c| !turns(c)).collect();
        let path = Path::new(into).join(clean_name(&name, false));
        let file = std::fs::OpenOptions::new().write(true).create_new(true).open(&path).context("making the copy")?;
        Ok(Self { path, file, at: 0, kept: false })
    }

    fn put(&mut self, at: u64, bytes: &[u8]) -> Result<()> {
        if at != self.at {
            self.file.seek(SeekFrom::Start(at)).context("writing the copy")?;
        }
        self.file.write_all(bytes).context("writing the copy")?;
        self.at = at + bytes.len() as u64;
        Ok(())
    }

    /// All `size` bytes are there: where they are.
    fn whole(mut self, size: u64) -> Result<String> {
        self.file.set_len(size).context("writing the copy")?;
        let path = self.path.to_str().context("the copy's path")?.to_string();
        self.kept = true;
        Ok(path)
    }
}

impl Drop for Saving {
    fn drop(&mut self) {
        if !self.kept {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// An answer as the apps read it: the number of its ask, and one of these.
#[derive(Default, Serialize)]
struct Answer<'a> {
    request: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    list: Option<Folder<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    file: Option<FileView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    saved: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    here: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    size: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'static str>,
}

#[derive(Serialize)]
struct Folder<'a> {
    /// Its path, to ask for it by.
    path: &'a str,
    /// Local to this app. Keep it with the path while the picker is open.
    connection: String,
    /// The same as a person at the host writes it.
    written: String,
    name: String,
    /// What the name of something in it is put after, for that one's path.
    within: String,
    /// The folders it is in, the nearest first.
    parents: Vec<Parent>,
    entries: Vec<Row<'a>>,
    /// There is more in it.
    cut: bool,
    /// Whether a file can be left in it (`Core::upload_file_to`): a Windows
    /// computer's ThinkTerm takes one into the uploads folder only.
    upload: bool,
}

#[derive(Serialize)]
struct Parent {
    name: String,
    path: String,
}

#[derive(Serialize)]
struct Row<'a> {
    name: &'a str,
    /// `folder`, `file`, `picture`, `link` (to what is not known), or
    /// `other`: nothing to open.
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    size: Option<String>,
}

impl<'a> Row<'a> {
    fn of(entry: &'a Entry) -> Self {
        let kind = match entry.kind {
            _ if !entry.whole => "other",
            Kind::Folder => "folder",
            Kind::File if has_a_pictures_name(&entry.name) => "picture",
            Kind::File => "file",
            Kind::Link => "link",
            Kind::Other => "other",
        };
        let size = entry.size.filter(|_| entry.kind == Kind::File).map(size_words);
        Self { name: &entry.name, kind, size }
    }
}

impl Said {
    /// As the apps read it (`Notify::on_published`, "files"). Made on the
    /// core's thread, a file laid out as the ones a chat shows.
    pub(crate) fn json(self, connection: Option<String>) -> String {
        let answer = Answer { request: self.request, ..Default::default() };
        let json = |answer: Answer| serde_json::to_string(&answer).unwrap_or_default();
        match self.what {
            What::Listed(listing) => match connection {
                Some(connection) => json(Answer { list: Some(listing.folder(connection)), ..answer }),
                None => json(Answer { error: Some("lost"), ..answer }),
            },
            What::Shown { file, saved } => {
                let mut layout = Chat::new(0, "");
                layout.apply(Ev::File { file });
                json(Answer { file: layout.take_files().pop(), saved, ..answer })
            }
            What::Saved(path) => json(Answer { saved: Some(path), ..answer }),
            What::Coming { here, size } => json(Answer { here: Some(here), size: Some(size), ..answer }),
            What::Failed(word) => json(Answer { error: Some(word), ..answer }),
        }
    }

    /// `request` came to nothing with its connection.
    pub(crate) fn lost(request: u32) -> Self {
        Self { request, what: What::Failed("lost") }
    }
}

impl Listing {
    fn folder(&self, connection: String) -> Folder<'_> {
        let name = |path: &str| last_part(path).unwrap_or("/").to_string();
        let mut parents = Vec::new();
        let mut remaining = PARENT_BYTES;
        let mut above = self.path.trim_end_matches('/');
        while let Some((folder, _)) = above.rsplit_once('/') {
            above = folder.trim_end_matches('/');
            // A remote home directory can contain thousands of components.
            let Some(left) = remaining.checked_sub(above.len().max(1)) else { break };
            remaining = left;
            let path = whole(above);
            parents.push(Parent { name: name(&path), path });
        }
        Folder {
            path: &self.path,
            connection,
            written: written(&self.path, self.windows),
            name: name(&self.path),
            within: within(&self.path, ""),
            parents,
            entries: self.entries.iter().map(Row::of).collect(),
            cut: self.cut,
            upload: self.windows == Some(false),
        }
    }
}

/// A file's size as a person reads it, as a chat's files have it.
fn size_words(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    let b = bytes as f64;
    if b < KB {
        format!("{bytes} B")
    } else if b < KB * KB {
        format!("{:.0} KB", b / KB)
    } else if b < KB * KB * KB {
        format!("{:.1} MB", b / KB / KB)
    } else {
        format!("{:.1} GB", b / KB / KB / KB)
    }
}

/// The page as the core keeps it: what it asked that is still to be
/// answered, and where it was.
#[derive(Default)]
pub(crate) struct Page {
    /// Each request under way, and the dial it went on.
    asked: HashMap<u32, u64>,
    /// A successful request can leave one reusable SFTP channel.
    idle_until: Option<Instant>,
    /// The terminal's folder as the page last opened.
    terminal: Option<String>,
    /// The folder it showed last.
    shown: Option<String>,
}

impl Page {
    /// A forgotten host key invalidates paths even if the terminal's cwd
    /// stays the same. Its live SFTP channel still counts against the limit.
    pub(crate) fn forget_folder(&mut self) {
        self.terminal = None;
        self.shown = None;
    }

    pub(crate) fn channels(&self, opening: bool) -> usize {
        // An idle channel can coexist with a long download. The next
        // request reuses that channel before opening another one.
        let extra = opening || self.idle_until.is_some_and(|until| until > Instant::now());
        (self.asked.len() + usize::from(extra)).min(AT_ONCE)
    }

    /// The folders to list as the page opens, the one in front being the
    /// first there is: where it was, unless the terminal, now in `terminal`,
    /// has gone to another folder since; the terminal's; the login's home.
    pub(crate) fn opens(&mut self, terminal: Option<String>) -> Vec<String> {
        if self.terminal != terminal {
            self.shown = None;
        }
        self.terminal = terminal.clone();
        self.shown.clone().into_iter().chain(terminal.and_then(over_sftp)).chain([HOME.to_string()]).collect()
    }

    /// `request` went out on `dial`.
    pub(crate) fn asked(&mut self, request: u32, dial: u64) {
        self.idle_until = None;
        self.asked.insert(request, dial);
    }

    /// `request` is not to be answered any more.
    pub(crate) fn forget(&mut self, request: u32) {
        self.asked.remove(&request);
    }

    /// Whether `said` is still waited for.
    pub(crate) fn takes(&mut self, said: &Said) -> bool {
        let waited_for = match &said.what {
            What::Coming { .. } => self.asked.contains_key(&said.request),
            _ => self.asked.remove(&said.request).is_some(),
        };
        if waited_for && !matches!(said.what, What::Coming { .. } | What::Failed("lost" | "off")) {
            self.idle_until = Some(Instant::now() + KEPT_FOR);
        }
        if let (true, What::Listed(listing)) = (waited_for, &said.what) {
            self.shown = Some(listing.path.clone());
        }
        waited_for
    }

    /// The requests that went with `dial`, or with every one.
    pub(crate) fn lost(&mut self, dial: Option<u64>) -> Vec<Said> {
        let gone: Vec<u32> = self
            .asked
            .iter()
            .filter(|(_, on)| dial.is_none_or(|dial| dial == **on))
            .map(|(request, _)| *request)
            .collect();
        gone.into_iter()
            .map(|request| {
                self.asked.remove(&request);
                Said::lost(request)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listing(path: &str, windows: Option<bool>, entries: Vec<Entry>) -> serde_json::Value {
        let listing = Listing { path: path.into(), entries, cut: false, windows };
        let said = Said { request: 7, what: What::Listed(listing) };
        serde_json::from_str(&said.json(Some("1:2".into()))).unwrap()
    }

    fn entry(name: &str, kind: Kind, size: u64) -> Entry {
        Entry { name: name.into(), whole: true, kind, size: Some(size) }
    }

    #[test]
    fn a_deep_home_only_copies_a_bounded_number_of_parent_bytes() {
        let path = "/a".repeat(1024);
        let told = listing(&path, None, vec![]);
        let parents = told["list"]["parents"].as_array().unwrap();
        assert_eq!(parents[0]["path"], &path[..path.len() - 2]);
        assert!(parents.iter().map(|p| p["path"].as_str().unwrap().len()).sum::<usize>() <= PARENT_BYTES);
    }

    #[tokio::test]
    async fn download_takes_a_bounded_snapshot_of_an_open_log() {
        for (opened, actual, expected) in [
            (Some(100), 125, Some(100)), // appended during the copy
            (Some(125), 125, Some(125)), // already larger when opened
            (Some(125), 110, None),      // truncated during the copy
            (Some(90), 90, None),        // shrank since the path was checked
            (None, 100, Some(100)),      // server lacks FSTAT
            (None, 125, None),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let content: Vec<u8> = (0..actual).collect();
            let (stream, _) = crate::sftp::tests::file_server(content.clone(), 13, opened);
            let mut files = Sftp::start(stream).await.unwrap();
            let file = files.open("/log").await.unwrap();
            let result = copy(&mut files, &file, 100, &[], "/log", dir.path().to_str().unwrap(), &|_| {}).await;
            if let Some(n) = expected {
                assert_eq!(std::fs::read(result.unwrap()).unwrap(), content[..n]);
            } else {
                assert!(result.is_err());
                assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
            }
        }
    }

    #[tokio::test]
    async fn only_complete_downloads_survive_including_at_the_unknown_size_limit() {
        for (size, actual, good) in [
            (100, 90, false), (100, 100, true), (100, 101, false), (10, 50, false),
            (0, UNSIZED_MOST, true), (0, UNSIZED_MOST + 1, false),
        ] {
            let here = tempfile::tempdir().unwrap();
            let (stream, _) = crate::sftp::tests::server_with(vec![1; actual as usize], 32 << 10);
            let mut files = Sftp::start(stream).await.unwrap();
            let file = files.open("/test").await.unwrap();
            let saved = copy(&mut files, &file, size, &[1; 10], "/test", here.path().to_str().unwrap(), &|_| {}).await;
            assert_eq!(saved.is_ok(), good, "{size} / {actual}");
            assert_eq!(std::fs::read_dir(here.path()).unwrap().count(), usize::from(good));
            if let Ok(path) = saved {
                assert_eq!(std::fs::metadata(path).unwrap().len(), actual);
            }
        }
    }

    #[test]
    fn a_folder_is_told_with_what_the_page_shows_of_it() {
        let mut entries = vec![
            entry("b.txt", Kind::File, 2048),
            entry("Zoo", Kind::Folder, 4096),
            entry("A.PNG", Kind::File, 10),
            entry("app", Kind::Folder, 4096),
            entry("socket", Kind::Other, 0),
            entry("gone", Kind::Link, 5),
            Entry { whole: false, ..entry("odd-\u{fffd}", Kind::File, 1) },
        ];
        in_order(&mut entries);
        let told = listing("/home/me/src", Some(false), entries);
        assert_eq!(told["request"], 7);
        let list = &told["list"];
        assert_eq!(list["connection"], "1:2");
        assert_eq!(
            (&list["path"], &list["written"], &list["name"], &list["within"], &list["upload"], &list["cut"]),
            (
                &"/home/me/src".into(),
                &"/home/me/src".into(),
                &"src".into(),
                &"/home/me/src/".into(),
                &true.into(),
                &false.into()
            )
        );
        assert_eq!(
            list["parents"],
            serde_json::json!([
                { "name": "me", "path": "/home/me" },
                { "name": "home", "path": "/home" },
                { "name": "/", "path": "/" },
            ])
        );
        assert_eq!(
            list["entries"],
            serde_json::json!([
                { "name": "app", "kind": "folder" },
                { "name": "Zoo", "kind": "folder" },
                { "name": "A.PNG", "kind": "picture", "size": "10 B" },
                { "name": "b.txt", "kind": "file", "size": "2 KB" },
                { "name": "gone", "kind": "link" },
                { "name": "odd-\u{fffd}", "kind": "other", "size": "1 B" },
                { "name": "socket", "kind": "other" },
            ])
        );

        let root = &listing("/", Some(false), vec![])["list"];
        assert_eq!((&root["name"], &root["within"], &root["parents"]), (&"/".into(), &"/".into(), &serde_json::json!([])));

        // As Windows writes it, and asked for as its SFTP server does; what
        // is not known to take a file is not offered as if it did.
        let there = &listing("/C:/Users/me", Some(true), vec![])["list"];
        assert_eq!((&there["written"], &there["name"], &there["upload"]), (&r"C:\Users\me".into(), &"me".into(), &false.into()));
        assert_eq!(
            there["parents"],
            serde_json::json!([
                { "name": "Users", "path": "/C:/Users" },
                { "name": "C:", "path": "/C:/" },
                { "name": "/", "path": "/" },
            ])
        );
        let drive = &listing("/C:/", Some(true), vec![])["list"];
        assert_eq!((&drive["written"], &drive["name"], &drive["within"]), (&r"C:\".into(), &"C:".into(), &"/C:/".into()));
        assert_eq!(listing("/home/me", None, vec![])["list"]["upload"], false);
    }

    /// A size reads the same in a folder as over the file it opens to.
    #[test]
    fn sizes_are_in_the_words_a_shown_file_has() {
        for size in [0, 1, 1023, 1024, 1536, 1_048_575, 1 << 20, 3 << 20, (1 << 30) - 1, 5 << 30, 1 << 42] {
            let file = FileShown { size, text: Some(String::new()), ..Default::default() };
            let said = Said { request: 1, what: What::Shown { file, saved: None } };
            let told: serde_json::Value = serde_json::from_str(&said.json(Some("1:2".into()))).unwrap();
            assert_eq!(told["file"]["size"], size_words(size), "{size}");
        }
    }

    #[test]
    fn what_a_file_is_is_told_by_its_start_and_its_name() {
        for head in [
            &b"\x89PNG\r\n\x1a\n...."[..],
            b"\xff\xd8\xff\xe0....",
            b"GIF89a....",
            b"RIFF\x10\0\0\0WEBPVP8 ",
            b"\0\0\0\x18ftypheic....",
            b"\0\0\0\x18ftypmif1....",
        ] {
            assert!(is_picture(head), "{head:?}");
        }
        for head in [&b""[..], b"GIF", b"RIFF\x10\0\0\0WAVEfmt ", b"\0\0\0\x18ftypisom....", b"BM is no bitmap", b"\0\0\0"] {
            assert!(!is_picture(head), "{head:?}");
        }
        assert!(is_markdown("/a/README.md") && is_markdown("/a/b.MarkDown"));
        assert!(!is_markdown("/a.md/notes.txt") && !is_markdown("/a/.md") && !is_markdown("/a/md"));
        assert!(has_a_pictures_name("a.b.JPG") && !has_a_pictures_name("jpg") && !has_a_pictures_name(".png"));
    }

    /// What a file is called there does not say where its copy goes here.
    #[test]
    fn a_copy_is_in_its_folder_whatever_the_host_calls_it() {
        let here = tempfile::tempdir().unwrap();
        let into = here.path().join("into");
        std::fs::create_dir(&into).unwrap();
        for name in ["", "..", "../out", "/out", "..\\out", "a\nb", ".hidden", "\u{202e}gpj.sh", &"x".repeat(400)] {
            let saving = Saving::new(into.to_str().unwrap(), name).unwrap_or_else(|err| panic!("{name:?}: {err:#}"));
            assert_eq!(saving.path.parent(), Some(into.as_path()), "{name:?}");
            let called = saving.path.file_name().unwrap().to_str().unwrap();
            assert!(!called.starts_with('.') && !called.contains(['\\', '\n', '\u{202e}']), "{called:?}");
        }
        assert_eq!(std::fs::read_dir(here.path()).unwrap().count(), 1);
    }

    #[test]
    fn text_is_not_cut_in_the_middle_of_a_character() {
        let bytes = "a\u{20ac}".as_bytes();
        assert_eq!(text(bytes[..3].to_vec(), true), "a");
        assert_eq!(text(bytes[..3].to_vec(), false), "a\u{fffd}");
        assert_eq!(text(bytes.to_vec(), true), "a\u{20ac}");
        assert_eq!(text(b"a\xffb".to_vec(), true), "a\u{fffd}b");
    }

    #[test]
    fn terminal_paths_are_absolute_and_local_to_the_host() {
        for path in ["", "~", "relative", "C:src", "//server/share", r"\\server\share"] {
            assert_eq!(over_sftp(path.into()), None);
        }
        assert_eq!(over_sftp("C:/".into()).as_deref(), Some("/C:/"));
        assert_eq!(over_sftp("/a %23".into()).as_deref(), Some("/a %23"));
    }

    #[test]
    fn the_page_opens_where_it_was_unless_the_terminal_has_moved() {
        let mut page = Page::default();
        let at = |path: &str| Some(path.to_string());
        let listed = |page: &mut Page, request, path: &str| {
            page.asked(request, 1);
            let what = What::Listed(Listing { path: path.into(), entries: vec![], cut: false, windows: None });
            assert!(page.takes(&Said { request, what }));
        };
        assert_eq!(page.opens(at("/src")), ["/src", "~"]);
        listed(&mut page, 1, "/src");
        listed(&mut page, 2, "/src/deep");
        assert_eq!(page.opens(at("/src")), ["/src/deep", "/src", "~"]);
        page.forget_folder();
        assert_eq!(page.opens(at("/src")), ["/src", "~"]);
        assert_eq!(page.channels(false), 1);
        listed(&mut page, 2, "/src/deep");
        assert_eq!(page.opens(at("/other")), ["/other", "~"]);
        assert_eq!(page.opens(None), ["~"]);
        assert_eq!(page.opens(at("C:/Users/me")), ["/C:/Users/me", "~"]);

        // An answer is taken once, and only while it is waited for.
        page.asked(3, 1);
        let coming = || Said { request: 3, what: What::Coming { here: 1, size: 2 } };
        assert!(page.takes(&coming()) && page.takes(&coming()));
        assert!(page.takes(&Said { request: 3, what: What::Saved("/x".into()) }));
        assert!(!page.takes(&coming()) && !page.takes(&Said::lost(3)));
        page.asked(4, 1);
        page.forget(4);
        assert!(!page.takes(&Said::lost(4)));

        // Those of one dial go with it, or all of them.
        (5..8).for_each(|request| page.asked(request, u64::from(request % 2)));
        let numbers = |said: Vec<Said>| {
            let mut numbers: Vec<_> = said.iter().map(|said| said.request).collect();
            numbers.sort();
            numbers
        };
        assert_eq!(numbers(page.lost(Some(1))), [5, 7]);
        assert_eq!(numbers(page.lost(Some(1))), [0u32; 0]);
        assert_eq!(numbers(page.lost(None)), [6]);
    }

    #[test]
    fn an_idle_channel_beside_a_download_counts_until_reused_or_expired() {
        let mut page = Page::default();
        page.asked(1, 1);
        page.asked(2, 1);
        assert!(page.takes(&Said { request: 2, what: What::Saved("copy".into()) }));
        assert_eq!(page.channels(false), 2);
        assert_eq!(page.channels(true), 2);
        page.asked(3, 1);
        page.forget(1);
        assert_eq!(page.channels(false), 1);
        assert!(page.takes(&Said { request: 3, what: What::Saved("copy".into()) }));
        assert_eq!(page.channels(false), 1);
        page.idle_until = Some(Instant::now());
        assert_eq!(page.channels(false), 0);
    }

    #[test]
    fn a_debug_dump_says_nothing_of_the_host() {
        let said = Said { request: 1, what: What::Saved("/private/name.txt".into()) };
        assert_eq!(format!("{:?}", Net::Files(said)), "Files(Said { request: 1, .. })");
    }
}

/// Against a host in this process, its SFTP OpenSSH's own server.
#[cfg(all(test, unix))]
mod host_tests {
    use super::*;
    use crate::ssh::jump_tests::{new_key, serve};
    use crate::ssh::{run, Auth, Out, SshParams};
    use russh::server::{Auth as Answer, ChannelOpenHandle, Msg, Session as Served};
    use russh::{Channel, ChannelId};
    use serde_json::Value;
    use std::future::Future;
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};

    /// What the host does when asked for SFTP.
    #[derive(Clone)]
    enum Offers {
        /// OpenSSH's server, begun in this folder.
        Server(PathBuf),
        /// Something that is none: a login's profile that prints.
        Chatter,
        Nothing,
        NoReply,
        /// The first channel after the page opens has to wait for a slot.
        Full(Arc<std::sync::atomic::AtomicBool>),
        /// Takes a while to open a channel, but for the terminal's.
        Late,
    }

    struct Host {
        offers: Offers,
        asked: Arc<AtomicUsize>,
        closed: Arc<AtomicUsize>,
        channels: HashMap<ChannelId, Channel<Msg>>,
    }

    fn server_program() -> Option<&'static str> {
        ["/usr/lib/openssh/sftp-server", "/usr/libexec/openssh/sftp-server", "/usr/libexec/sftp-server"]
            .into_iter()
            .find(|path| Path::new(path).exists())
    }

    impl russh::server::Handler for Host {
        type Error = anyhow::Error;
        async fn auth_password(&mut self, _: &str, _: &str) -> Result<Answer> {
            Ok(Answer::Accept)
        }
        async fn channel_open_session(&mut self, channel: Channel<Msg>, reply: ChannelOpenHandle, _: &mut Served) -> Result<()> {
            if let Offers::Full(busy) = &self.offers {
                if busy.swap(false, Ordering::SeqCst) {
                    reply.reject(russh::ChannelOpenFailure::ResourceShortage).await;
                    return Ok(());
                }
            }
            self.channels.insert(channel.id(), channel);
            if matches!(self.offers, Offers::Late) && self.asked.fetch_add(1, Ordering::SeqCst) > 0 {
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
            reply.accept().await;
            Ok(())
        }
        async fn channel_close(&mut self, id: ChannelId, _: &mut Served) -> Result<()> {
            if self.channels.remove(&id).is_some() {
                self.closed.fetch_add(1, Ordering::SeqCst);
            }
            Ok(())
        }
        async fn exec_request(&mut self, id: ChannelId, command: &[u8], session: &mut Served) -> Result<()> {
            session.channel_success(id)?;
            // The terminal's command gives back what it is sent.
            if command == b"the terminal" {
                let mut channel = self.channels.remove(&id).unwrap();
                tokio::spawn(async move {
                    while let Some(msg) = channel.wait().await {
                        if let ChannelMsg::Data { data } = msg {
                            let _ = channel.data(&data[..]).await;
                        }
                    }
                });
                return Ok(());
            }
            session.data(id, &b"Linux\n"[..])?;
            session.exit_status_request(id, 0)?;
            session.eof(id)?;
            session.close(id)?;
            Ok(())
        }
        async fn subsystem_request(&mut self, id: ChannelId, name: &str, session: &mut Served) -> Result<()> {
            assert_eq!(name, "sftp");
            self.asked.fetch_add(1, Ordering::SeqCst);
            match &self.offers {
                Offers::NoReply | Offers::Late => {}
                Offers::Nothing | Offers::Full(_) => session.channel_failure(id)?,
                Offers::Chatter => {
                    session.channel_success(id)?;
                    session.data(id, &b"Welcome back! You have mail.\n"[..])?;
                }
                Offers::Server(folder) => {
                    session.channel_success(id)?;
                    let (ours, theirs) = std::os::unix::net::UnixStream::pair()?;
                    let end = || Stdio::from(std::os::fd::OwnedFd::from(theirs.try_clone().unwrap()));
                    let mut child = Command::new(server_program().unwrap())
                        .args(["-R", "-p", "open,close,read,opendir,readdir,realpath,stat", "-d"])
                        .arg(folder)
                        .stdin(end())
                        .stdout(end())
                        .stderr(Stdio::null())
                        .spawn()?;
                    ours.set_nonblocking(true)?;
                    let mut ours = tokio::net::UnixStream::from_std(ours)?;
                    let mut channel = self.channels.remove(&id).unwrap().into_stream();
                    tokio::spawn(async move {
                        let _ = tokio::io::copy_bidirectional(&mut channel, &mut ours).await;
                        drop(ours);
                        let _ = child.wait();
                    });
                }
            }
            Ok(())
        }
    }

    /// The phone's end: what it asks, and what it hears.
    struct Phone {
        out: UnboundedSender<Out>,
        hears: UnboundedReceiver<Net>,
        /// What came for asks not waited for yet.
        kept: Vec<Value>,
        terminal: Vec<u8>,
        /// How often the host was asked for SFTP.
        asked: Arc<AtomicUsize>,
        closed: Arc<AtomicUsize>,
    }

    impl Phone {
        fn ask(&self, ask: Ask) {
            assert!(self.out.send(Out::Files(ask)).is_ok());
        }

        fn list(&self, request: u32, folders: &[&str]) {
            self.ask(Ask::List { request, folders: folders.iter().map(|folder| folder.to_string()).collect() });
        }

        async fn hear(&mut self) {
            match self.hears.recv().await.expect("the connection is up") {
                Net::Files(said) => self.kept.push(serde_json::from_str(&said.json(Some("1:2".into()))).unwrap()),
                Net::Data(data) => self.terminal.extend(data),
                _ => {}
            }
        }

        /// The next word on `request`.
        async fn next(&mut self, request: u32) -> Value {
            loop {
                if let Some(at) = self.kept.iter().position(|said| said["request"] == request) {
                    return self.kept.remove(at);
                }
                self.hear().await;
            }
        }

        /// What came of it in the end.
        async fn end(&mut self, request: u32) -> Value {
            loop {
                let said = self.next(request).await;
                if said.get("here").is_none() {
                    return said;
                }
            }
        }
    }

    /// Has `script` run on a phone connected to a host that offers `offers`.
    async fn meet<F: Future<Output = ()>>(offers: Offers, script: impl FnOnce(Phone) -> F) {
        let (key, print) = new_key();
        let asked = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&asked);
        let closed = Arc::new(AtomicUsize::new(0));
        let closes = Arc::clone(&closed);
        let host = move || Host {
            offers: offers.clone(), asked: Arc::clone(&count), closed: Arc::clone(&closes), channels: HashMap::new(),
        };
        let port = serve(key, host).await;
        let params = SshParams {
            request_id: "files".into(),
            host: "127.0.0.1".into(),
            port,
            user: "test".into(),
            auth: Auth::Password("test".into()),
            known_host: Some(print),
            remote_command: "the terminal".into(),
            keepalive_secs: 0,
            jump: None,
            other_addresses: Vec::new(),
            quic: false,
            quic_tailnet: false,
        };
        let (out, out_rx) = unbounded_channel();
        let (told, hears) = unbounded_channel();
        let deliver = |net| {
            let _ = told.send(net);
        };
        let phone = Phone { out, hears, kept: Vec::new(), terminal: Vec::new(), asked, closed };
        tokio::select! {
            ended = run(params, out_rx, &deliver) => panic!("the connection ended: {ended:?}"),
            () = script(phone) => {}
            () = tokio::time::sleep(Duration::from_secs(60)) => panic!("it takes too long"),
        }
    }

    fn text_of(file: &Value) -> String {
        let lines = file["lines"].as_array().unwrap();
        let line = |line: &Value| line.as_array().unwrap().iter().map(|run| run["t"].as_str().unwrap()).collect::<String>();
        lines.iter().map(line).collect::<Vec<_>>().join("\n")
    }

    #[tokio::test]
    async fn a_hosts_folders_and_files_are_shown() {
        if server_program().is_none() {
            eprintln!("untried: no sftp-server here");
            return;
        }
        let there = tempfile::tempdir().unwrap();
        let here = tempfile::tempdir().unwrap();
        let home = there.path().canonicalize().unwrap();
        let write = |name: &str, bytes: &[u8]| std::fs::write(home.join(name), bytes).unwrap();
        write("notes.txt", b"one\ntwo\n");
        write("README.md", b"# Title\n\nWords.");
        write("empty", b"");
        write("tool", b"\x7fELF\0\0\0");
        let picture = [&b"\x89PNG\r\n\x1a\n"[..], &vec![7; 300_000]].concat();
        write("shot.png", &picture);
        // Hardly there on the disk.
        write("poster.png", &picture);
        std::fs::File::options().write(true).open(home.join("poster.png")).unwrap().set_len(PICTURE_MOST + 1).unwrap();
        write("long.log", "0123456789abcde\n".repeat(40_000).as_bytes());
        std::fs::create_dir(home.join("src")).unwrap();
        std::os::unix::fs::symlink("src", home.join("to-src")).unwrap();
        let before = std::fs::read_dir(&home).unwrap().count();

        let path = |name: &str| home.join(name).to_str().unwrap().to_string();
        let into = here.path().to_str().unwrap().to_string();
        let read = |request, name: &str| Ask::Read { request, path: path(name), into: into.clone() };
        meet(Offers::Server(home.clone()), async |mut phone: Phone| {
            // An explicit terminal lookup never falls through to Home,
            // even when the host has an older mux or the folder is gone.
            let terminal = |request, directory| {
                let (send, folder) = tokio::sync::oneshot::channel();
                send.send(directory).unwrap();
                Ask::Terminal { request, folder }
            };
            phone.ask(terminal(20, None));
            assert_eq!(phone.end(20).await["error"], "no_terminal");
            assert_eq!(phone.asked.load(Ordering::SeqCst), 0);
            phone.ask(terminal(21, Some(path("gone"))));
            assert_eq!(phone.end(21).await["error"], "missing");
            phone.ask(terminal(22, Some(path("src"))));
            assert_eq!(phone.end(22).await["list"]["path"], path("src"));

            // The first folder that is there; then the login's home.
            phone.list(1, &["/not/there", &path("src")]);
            assert_eq!(phone.end(1).await["list"]["path"], path("src"));
            phone.list(2, &["/not/there", HOME]);
            let list = phone.end(2).await["list"].take();
            assert_eq!((&list["path"], &list["upload"]), (&home.to_str().unwrap().into(), &true.into()));
            let names: Vec<_> = list["entries"].as_array().unwrap().iter().map(|entry| entry["name"].as_str().unwrap()).collect();
            assert_eq!(names, ["src", "to-src", "empty", "long.log", "notes.txt", "poster.png", "README.md", "shot.png", "tool"]);
            phone.list(3, &["/not/there"]);
            assert_eq!(phone.end(3).await["error"], "missing");

            phone.ask(read(4, "notes.txt"));
            let said = phone.end(4).await;
            assert_eq!((&said["file"]["kind"], &said["file"]["size"]), (&"code".into(), &"8 B".into()));
            assert_eq!((text_of(&said["file"]), &said["file"]["path"]), ("one\ntwo".into(), &path("notes.txt").into()));
            phone.ask(read(5, "README.md"));
            assert_eq!(phone.end(5).await["file"]["kind"], "markdown");
            phone.ask(read(6, "empty"));
            assert_eq!(phone.end(6).await["file"]["size"], "0 B");
            phone.ask(read(7, "tool"));
            let said = phone.end(7).await;
            assert_eq!(said["file"]["kind"], "none");
            assert!(said["file"]["note"].is_string() && said.get("saved").is_none());
            // A long one: its start, and that there is more.
            phone.ask(read(8, "long.log"));
            let said = phone.end(8).await;
            assert_eq!((&said["file"]["size"], text_of(&said["file"]).len()), (&"625 KB".into(), FILE_TEXT_SHOWN - 1));
            assert!(said["file"]["note"].is_string());
            // A link to a folder is that folder.
            phone.ask(read(9, "to-src"));
            assert_eq!(phone.end(9).await["list"]["path"], path("to-src"));
            // A picture is its own file, here.
            phone.ask(read(10, "shot.png"));
            let said = phone.end(10).await;
            assert_eq!(said["file"]["kind"], "picture");
            assert!(std::fs::read(said["saved"].as_str().unwrap()).unwrap() == picture);
            // One too large to be shown does not come at all.
            phone.ask(read(11, "poster.png"));
            let said = phone.end(11).await;
            assert_eq!(said["file"]["kind"], "none");
            assert!(said["file"]["note"].is_string() && said.get("saved").is_none());
            // One session did for all of it.
            assert_eq!(phone.asked.load(Ordering::SeqCst), 1);
        })
        .await;
        assert_eq!(std::fs::read_dir(&home).unwrap().count(), before, "and nothing there has changed");
    }

    /// A file of `/proc` says it is empty.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_file_that_does_not_say_how_large_it_is_is_read_to_its_end() {
        if server_program().is_none() {
            return;
        }
        let here = tempfile::tempdir().unwrap();
        let into = here.path().to_str().unwrap().to_string();
        meet(Offers::Server("/".into()), async |mut phone: Phone| {
            phone.ask(Ask::Read { request: 1, path: "/proc/version".into(), into: into.clone() });
            let said = phone.end(1).await;
            assert_eq!(text_of(&said["file"]), std::fs::read_to_string("/proc/version").unwrap().trim_end());
            phone.ask(Ask::Download { request: 2, path: "/proc/version".into(), into: into.clone() });
            let said = phone.end(2).await;
            let saved = std::fs::read(said["saved"].as_str().unwrap()).unwrap();
            assert_eq!(saved, std::fs::read("/proc/version").unwrap());
        })
        .await;
    }

    #[tokio::test]
    async fn a_copy_comes_whole_beside_the_terminal_or_leaves_nothing() {
        if server_program().is_none() {
            return;
        }
        let there = tempfile::tempdir().unwrap();
        let here = tempfile::tempdir().unwrap();
        let home = there.path().canonicalize().unwrap();
        let content: Vec<u8> = (0..20_000_000u32).map(|at| (at.wrapping_mul(2_654_435_761) >> 24) as u8).collect();
        std::fs::write(home.join("-a (1)&b.bin"), &content).unwrap();
        // Hardly there, and far longer than the test.
        std::fs::File::create(home.join("endless")).unwrap().set_len(1 << 40).unwrap();
        let path = |name: &str| home.join(name).to_str().unwrap().to_string();
        let into = here.path().to_str().unwrap().to_string();
        let here_now = || std::fs::read_dir(here.path()).unwrap().count();
        meet(Offers::Server(home.clone()), async |mut phone: Phone| {
            phone.ask(Ask::Download { request: 1, path: path("-a (1)&b.bin"), into: into.clone() });
            let mut last = 0;
            let said = loop {
                let said = phone.next(1).await;
                let Some(here) = said.get("here").and_then(Value::as_u64) else { break said };
                assert!(here >= last && here <= content.len() as u64);
                assert_eq!(said["size"], content.len());
                last = here;
            };
            let saved = PathBuf::from(said["saved"].as_str().unwrap());
            assert_eq!(saved, here.path().join("-a (1)&b.bin"));
            assert!(std::fs::read(&saved).unwrap() == content);
            std::fs::remove_file(saved).unwrap();

            // While one comes, a folder is looked at and the terminal
            // answers; a third ask waits its turn.
            phone.ask(Ask::Download { request: 2, path: path("endless"), into: into.clone() });
            assert_eq!(phone.next(2).await["size"], 1u64 << 40);
            phone.list(3, &[HOME]);
            assert!(phone.end(3).await["list"].is_object());
            assert!(phone.out.send(Out::Bytes(b"typed".to_vec(), Default::default())).is_ok());
            while phone.terminal != b"typed" {
                phone.hear().await;
            }
            assert_eq!(here_now(), 1);

            // Let go of, it is gone here, and nothing more is said of it.
            phone.ask(Ask::Cancel(2));
            phone.list(4, &[HOME]);
            phone.end(4).await;
            phone.kept.clear();
            phone.list(5, &[HOME]);
            phone.end(5).await;
            assert!(phone.kept.iter().all(|said| said["request"] != 2), "{:?}", phone.kept);
            assert_eq!(here_now(), 0);

            // What is there already is not written over.
            std::fs::write(here.path().join("endless"), b"mine").unwrap();
            phone.ask(Ask::Download { request: 6, path: path("endless"), into: into.clone() });
            assert_eq!(phone.end(6).await["error"], "failed");
            assert_eq!(std::fs::read(here.path().join("endless")).unwrap(), b"mine");
            phone.ask(Ask::Download { request: 7, path: path("gone"), into: into.clone() });
            assert_eq!(phone.end(7).await["error"], "missing");
        })
        .await;
        // The connection's end is a copy's end too.
        assert_eq!(here_now(), 1);
    }

    #[tokio::test]
    async fn a_chat_channel_still_closing_does_not_prevent_sftp_negotiation() {
        let busy = Arc::new(std::sync::atomic::AtomicBool::new(false));
        meet(Offers::Full(busy.clone()), async |mut phone: Phone| {
            // Wait for the terminal and the initial icon probe.
            while !matches!(phone.hears.recv().await.unwrap(), Net::TabIcons(_)) {}
            busy.store(true, Ordering::SeqCst);
            phone.list(1, &[HOME]);
            // Reached the SFTP request on the second channel. A subsystem
            // refusal is final and should not itself be retried.
            assert_eq!(phone.end(1).await["error"], "off");
            assert!(!busy.load(Ordering::SeqCst));
            assert_eq!(phone.asked.load(Ordering::SeqCst), 1);
        }).await;
    }

    #[tokio::test]
    async fn a_host_without_sftp_is_said_to_have_none() {
        for offers in [Offers::Nothing, Offers::Chatter, Offers::NoReply, Offers::Late] {
            let cancel = matches!(offers, Offers::NoReply | Offers::Late);
            let asks = if matches!(offers, Offers::Late) { 2 } else { 1 };
            meet(offers, async |mut phone: Phone| {
                phone.list(1, &[HOME]);
                if cancel {
                    while phone.asked.load(Ordering::SeqCst) < asks {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    phone.ask(Ask::Cancel(1));
                } else {
                    assert_eq!(phone.end(1).await["error"], "off");
                }
                tokio::time::timeout(Duration::from_secs(5), async {
                    while phone.closed.load(Ordering::SeqCst) == 0 {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                }).await.expect("the failed SFTP channel was not closed");
                // The terminal is as it was.
                assert!(phone.out.send(Out::Bytes(b"typed".to_vec(), Default::default())).is_ok());
                while phone.terminal != b"typed" {
                    phone.hear().await;
                }
            })
            .await;
        }
    }
}
